//! Only time needed to pay selected employees, on the caller's transaction.
use crate::{shifts, Attendance, AttendanceError, Result, TIME_VIEW};
use bilibi_database::Error;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

#[derive(Clone, Copy)]
pub enum TimeSource {
    Clock,
    Roster { hourly: bool },
}

pub struct PayDay {
    pub employee_id: i64,
    pub on_date: String,
    pub source_id: i64,
    /// Missing for an incomplete day. Never silently treat it as zero pay.
    pub minutes: Option<i32>,
}

impl Attendance {
    pub async fn pay_days_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employees: &[i64],
        period: (Date, Date),
        source: TimeSource,
    ) -> Result<Vec<PayDay>> {
        authorization::authorize(client, scope, company, TIME_VIEW).await?;
        let working = self
            .workforce
            .working_dates(client, scope, company, employees, period)
            .await?;
        if working.len() != employees.len() {
            return Err(AttendanceError::NotFound);
        }
        let (query, templates) = match source {
            TimeSource::Clock => (CLOCK, vec![]),
            TimeSource::Roster { .. } => (ROSTER, shifts::list(client, scope, company).await?),
        };
        let rows = client
            .query(
                query,
                &[
                    &scope.tenant(),
                    &company,
                    &employees,
                    &period.0.to_string(),
                    &period.1.to_string(),
                ],
            )
            .await
            .map_err(Error::from)?;
        let mut days = Vec::new();
        let mut intervals = BTreeMap::<i64, Vec<(i64, i64, usize)>>::new();
        for row in rows {
            let employee_id = row.get(0);
            let day = days.len();
            let minutes = match source {
                TimeSource::Roster { hourly } => {
                    let template: i64 = row.get(3);
                    let shift = templates
                        .iter()
                        .find(|s| s.id == template)
                        .ok_or(Error::Internal)?;
                    let duration = shift.span_minutes();
                    if hourly {
                        let local_day = i64::from(row.get::<_, i32>(4));
                        let start = local_day * 1440 + i64::from(shift.start_minute);
                        intervals.entry(employee_id).or_default().push((
                            start,
                            start + i64::from(duration),
                            day,
                        ));
                    }
                    Some(duration - shift.break_length_minutes())
                }
                TimeSource::Clock => worked(
                    &row.get::<_, Vec<String>>(3),
                    &row.get::<_, Vec<i64>>(4),
                    row.get(5),
                    day,
                    intervals.entry(employee_id).or_default(),
                ),
            };
            days.push(PayDay {
                employee_id,
                on_date: row.get(1),
                source_id: row.get(2),
                minutes,
            });
        }
        for spans in intervals.values_mut() {
            spans.sort_unstable();
            let mut furthest: Option<(i64, usize)> = None;
            for &(start, end, day) in spans.iter() {
                if let Some((last_end, last_day)) = furthest {
                    if start < last_end {
                        days[day].minutes = None;
                        days[last_day].minutes = None;
                    }
                    if end <= last_end {
                        continue;
                    }
                }
                furthest = Some((end, day));
            }
        }
        days.into_iter()
            .filter_map(|day| {
                let date = match day.on_date.parse::<Date>() {
                    Ok(date) => date,
                    Err(_) => return Some(Err(Error::Internal.into())),
                };
                working[&day.employee_id].contains(&date).then_some(Ok(day))
            })
            .collect()
    }
}

fn worked(
    events: &[String],
    seconds: &[i64],
    ready: bool,
    day: usize,
    spans: &mut Vec<(i64, i64, usize)>,
) -> Option<i32> {
    let mut shift_start = None;
    let mut work_start = None;
    let mut pause = None;
    let mut total = 0;
    let mut valid = ready;
    for (kind, &at) in events.iter().zip(seconds) {
        match kind.as_str() {
            "in" => {
                valid &= shift_start.is_none();
                shift_start.get_or_insert(at);
                work_start = Some(at);
                pause = None;
            }
            "out" => {
                if let Some(start) = shift_start.take().filter(|start| at > *start) {
                    spans.push((start, at, day));

                    if let Some(from) = work_start {
                        total += at - from;
                    } else {
                        valid = false;
                    }
                } else {
                    valid = false;
                }
                work_start = None;
                pause = None;
            }
            "break_in" | "break_out" if shift_start.is_some() => match (work_start, pause) {
                (Some(from), None) => {
                    total += at - from;
                    work_start = None;
                    pause = Some(kind);
                }
                (None, Some(first)) if first != kind => {
                    pause = None;
                    work_start = Some(at);
                }
                _ => valid = false,
            },
            _ => valid = false,
        }
    }
    if let Some(start) = shift_start {
        // Even an unfinished day proves a span up to its last punch.
        // Include that span in overlap detection across the period boundary.
        if let Some(&end) = seconds.last().filter(|&&at| at > start) {
            spans.push((start, end, day));
        }
        return None;
    }
    if !valid || total <= 0 {
        return None;
    }
    i32::try_from(total / 60).ok()
}

const ROSTER: &str =
    "SELECT employee_id, to_char(on_date,'YYYY-MM-DD'), id, published_shift_template_id,
       on_date - $4::text::date
    FROM people_attendance_roster_entries
    WHERE tenant_id=$1 AND company_id=$2 AND employee_id=ANY($3) AND published_kind='shift'
      AND on_date BETWEEN $4::text::date - 1 AND $5::text::date + 1 ORDER BY employee_id,on_date";
const CLOCK: &str = "SELECT d.employee_id, to_char(d.on_date,'YYYY-MM-DD'), d.id,
    array_agg(f.event_type::text ORDER BY f.occurred_at,f.id),
    array_agg(extract(epoch FROM f.occurred_at)::bigint ORDER BY f.occurred_at,f.id),
    d.status='ready_for_review'
    FROM people_attendance_daily_summaries d JOIN people_attendance_clock_facts f
      ON f.tenant_id=d.tenant_id AND f.company_id=d.company_id AND f.day_id=d.id
    WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.employee_id=ANY($3)
      AND d.on_date BETWEEN $4::text::date - 1 AND $5::text::date + 1
    GROUP BY d.id ORDER BY d.employee_id,d.on_date";
