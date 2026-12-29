//! Only time needed to pay selected employees, on the caller's transaction.
use crate::{access, rules, shifts, Attendance, AttendanceError, DayStatus, Result, TIME_VIEW};
use bilibi_database::Error;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::{
    civil::Date,
    tz::{AmbiguousOffset, TimeZone},
};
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
    pub spans: Vec<(i64, i64)>,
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
        let (query, roster) = match source {
            TimeSource::Clock => (CLOCK, None),
            TimeSource::Roster { hourly } => {
                let target =
                    access::current_company(&self.workforce, client, scope, company).await?;
                let rules = rules::read(client, &self.settings, scope, &target).await?;
                let zone =
                    TimeZone::get(&rules.timezone).map_err(|_| AttendanceError::InvalidRules)?;
                (
                    ROSTER,
                    Some((shifts::list(client, scope, company).await?, zone, hourly)),
                )
            }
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
            let on_date: String = row.get(1);
            let date = on_date.parse::<Date>().map_err(|_| Error::Internal)?;
            let payable = working[&employee_id].contains(&date);
            let mut spans = Vec::new();
            let minutes = match &roster {
                Some((templates, zone, hourly)) => {
                    let template: i64 = row.get(3);
                    let shift = templates
                        .iter()
                        .find(|s| s.id == template)
                        .ok_or(Error::Internal)?;
                    let duration = shift.span_minutes();
                    // Resolve neighbours too. The hourly overlap check and the
                    // spans saved on earnings must use exactly the same instants.
                    roster_span(date, shift.start_minute, duration, zone).map(|(start, end)| {
                        spans.push((start, end));
                        if *hourly {
                            intervals
                                .entry(employee_id)
                                .or_default()
                                .push((start, end, day));
                        }
                        duration - shift.break_length_minutes()
                    })
                }
                None => {
                    let events: Vec<String> = row.get(3);
                    let seconds: Vec<i64> = row.get(4);
                    // The stored status retains the shift limit in force when recorded.
                    let (status, minutes) = worked(
                        events.iter().map(String::as_str).zip(seconds),
                        None,
                        |span| spans.push(span),
                    );
                    intervals
                        .entry(employee_id)
                        .or_default()
                        .extend(spans.iter().map(|&(start, end)| (start, end, day)));
                    (row.get::<_, bool>(5) && status == DayStatus::ReadyForReview)
                        .then_some(minutes)
                }
            };
            days.push((
                payable,
                PayDay {
                    employee_id,
                    on_date,
                    source_id: row.get(2),
                    minutes,
                    spans,
                },
            ));
        }
        for spans in intervals.values_mut() {
            spans.sort_unstable();
            let mut furthest: Option<(i64, usize)> = None;
            for &(start, end, day) in spans.iter() {
                if let Some((last_end, last_day)) = furthest {
                    if start < last_end {
                        days[day].1.minutes = None;
                        days[last_day].1.minutes = None;
                    }
                    if end <= last_end {
                        continue;
                    }
                }
                furthest = Some((end, day));
            }
        }
        Ok(days
            .into_iter()
            .filter_map(|(payable, day)| payable.then_some(day))
            .collect())
    }
}

/// A shift swallowed by a clock change has no span. Keep the day for
/// review so payroll can still choose punches instead of the published shift.
fn roster_span(date: Date, start: i32, duration: i32, zone: &TimeZone) -> Option<(i64, i64)> {
    let timestamp = |minute: i32| {
        let (date, minute) = if minute >= 1440 {
            (date.tomorrow().ok()?, minute - 1440)
        } else {
            (date, minute)
        };
        let local = date.at((minute / 60) as i8, (minute % 60) as i8, 0, 0);
        let at = zone.to_ambiguous_timestamp(local);
        // In a gap, stop at the jump itself, regardless of its size.
        // In a repeated hour keep the earlier occurrence as before.
        let instant = match at.offset() {
            AmbiguousOffset::Gap { .. } => zone.following(at.earlier().ok()?).next()?.timestamp(),
            _ => at.compatible().ok()?,
        };
        Some(instant.as_second())
    };
    let (start, end) = (timestamp(start)?, timestamp(start + duration)?);
    (start < end).then_some((start, end))
}

/// Count work between punches, but keep whole shifts (including pauses)
/// for overlap checks. A clock may send either break direction first.
pub(super) fn worked<'a>(
    punches: impl Iterator<Item = (&'a str, i64)>,
    max_shift_seconds: Option<i64>,
    mut span: impl FnMut((i64, i64)),
) -> (DayStatus, i32) {
    let mut shift_start = None;
    let mut work_start = None;
    let mut pause = None;
    let mut total = 0;
    let mut valid = true;
    let mut last = None;
    for (kind, at) in punches {
        last = Some(at);
        match kind {
            "in" => {
                valid &= shift_start.is_none();
                shift_start.get_or_insert(at);
                work_start = Some(at);
                pause = None;
            }
            "out" => {
                if let Some(start) = shift_start.take().filter(|start| at > *start) {
                    span((start, at));
                    valid &= max_shift_seconds.is_none_or(|limit| at - start <= limit);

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
        if let Some(end) = last.filter(|&at| at > start) {
            span((start, end));
        }
        if valid {
            return (DayStatus::InProgress, 0);
        }
    } else if valid && total > 0 {
        if let Ok(minutes) = i32::try_from(total / 60) {
            return (DayStatus::ReadyForReview, minutes);
        }
    }
    (DayStatus::ExceptionPending, 0)
}

const ROSTER: &str =
    "SELECT employee_id, to_char(on_date,'YYYY-MM-DD'), id, published_shift_template_id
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
