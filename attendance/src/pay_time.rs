//! Only time needed to pay selected employees, on the caller's transaction.
use crate::{shifts, Attendance, AttendanceError, Result, TIME_VIEW};
use bilibi_database::Error;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use tokio_postgres::GenericClient;

#[derive(Clone, Copy)]
pub enum TimeSource {
    Clock,
    Roster,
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
            .working_employee_ids_on(client, scope, company, employees)
            .await?
            .require_current()?;
        if working.len() != employees.len() {
            return Err(AttendanceError::NotFound);
        }
        let (query, templates) = match source {
            TimeSource::Clock => (CLOCK, vec![]),
            TimeSource::Roster => (ROSTER, shifts::list(client, scope, company).await?),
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
        rows.into_iter()
            .map(|row| {
                let minutes = match source {
                    TimeSource::Roster => {
                        let template: i64 = row.get(3);
                        let shift = templates
                            .iter()
                            .find(|s| s.id == template)
                            .ok_or(Error::Internal)?;
                        Some(shift.span_minutes() - shift.break_length_minutes())
                    }
                    TimeSource::Clock if row.get::<_, bool>(3) => {
                        worked(&row.get::<_, Vec<String>>(4), &row.get::<_, Vec<i64>>(5))
                    }
                    TimeSource::Clock => None,
                };
                Ok(PayDay {
                    employee_id: row.get(0),
                    on_date: row.get(1),
                    source_id: row.get(2),
                    minutes: minutes.filter(|m| *m > 0),
                })
            })
            .collect()
    }
}

// The day summary spans first in to last out. Do not pay gaps between
// shifts or paired breaks. Incomplete or ambiguous sequences need review.
fn worked(events: &[String], seconds: &[i64]) -> Option<i32> {
    let mut start = None;
    let mut pause = None;
    let mut total = 0;
    for (kind, &at) in events.iter().zip(seconds) {
        match (kind.as_str(), start, pause) {
            ("in", None, None) => start = Some(at),
            ("out", Some(from), None) if at > from => {
                total += at - from;
                start = None;
            }
            ("break_in" | "break_out", Some(from), None) => {
                total += at - from;
                start = None;
                pause = Some(kind);
            }
            ("break_in" | "break_out", None, Some(first)) if first != kind => {
                pause = None;
                start = Some(at);
            }
            _ => return None,
        }
    }
    if start.is_some() || pause.is_some() {
        return None;
    }
    i32::try_from(total / 60).ok()
}

const ROSTER: &str =
    "SELECT employee_id, to_char(on_date,'YYYY-MM-DD'), id, published_shift_template_id
    FROM people_attendance_roster_entries
    WHERE tenant_id=$1 AND company_id=$2 AND employee_id=ANY($3) AND published_kind='shift'
      AND on_date BETWEEN $4::text::date AND $5::text::date ORDER BY employee_id,on_date";
const CLOCK: &str = "SELECT d.employee_id, to_char(d.on_date,'YYYY-MM-DD'), d.id,
    d.status='ready_for_review', array_agg(f.event_type::text ORDER BY f.occurred_at,f.id),
    array_agg(extract(epoch FROM f.occurred_at)::bigint ORDER BY f.occurred_at,f.id)
    FROM people_attendance_daily_summaries d JOIN people_attendance_clock_facts f
      ON f.tenant_id=d.tenant_id AND f.company_id=d.company_id AND f.day_id=d.id
    WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.employee_id=ANY($3)
      AND d.on_date BETWEEN $4::text::date AND $5::text::date
    GROUP BY d.id ORDER BY d.employee_id,d.on_date";
