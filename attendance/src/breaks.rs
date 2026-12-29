//! Correct one unmatched break on a closed shift, in either clock convention.
use crate::{pay_time::worked, AttendanceError, DayStatus, EventType, Result};
use bilibi_database::Error;
use jiff::{civil::Date, Timestamp};
use tokio_postgres::GenericClient;

pub(crate) fn punch_label(kind: &str) -> &'static str {
    match kind {
        "in" => "Clock in",
        "out" => "Clock out",
        "break_in" => "Break in",
        "break_out" => "Break out",
        _ => "Unknown punch",
    }
}

// Each complete pair contributes one of each, whichever came first.
fn opposite(shift: &[String]) -> Option<EventType> {
    let mut balance = 0;
    for kind in shift {
        match kind.as_str() {
            "break_in" => balance += 1,
            "break_out" => balance -= 1,
            _ => (),
        }
    }
    match balance {
        1 => Some(EventType::BreakOut),
        -1 => Some(EventType::BreakIn),
        _ => None,
    }
}

pub(crate) fn missing(events: &[String]) -> Option<EventType> {
    events.split_inclusive(|k| k == "out").find_map(|shift| {
        if shift.first()?.as_str() != "in" || shift.last()?.as_str() != "out" {
            return None;
        }
        opposite(shift)
    })
}

/// Use the recorded shift's day even after midnight. Check under the company
/// lock at submission and again at approval in case a device caught up.
pub(crate) async fn correction_day(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    employee: i64,
    kind: EventType,
    at: Timestamp,
) -> Result<Date> {
    let rows = client
        .query(
            "SELECT to_char(d.on_date,'YYYY-MM-DD'),
                array_agg(f.event_type::text ORDER BY f.occurred_at,f.id),
                array_agg(extract(epoch FROM f.occurred_at)::bigint ORDER BY f.occurred_at,f.id)
         FROM people_attendance_daily_summaries d JOIN people_attendance_clock_facts f
           ON f.tenant_id=d.tenant_id AND f.company_id=d.company_id AND f.day_id=d.id
         WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.employee_id=$3
           AND f.removed_by_change_id IS NULL
           AND d.status='exception_pending' AND d.first_in_at < $4::text::timestamptz
           AND d.last_out_at > $4::text::timestamptz GROUP BY d.id",
            &[&tenant, &company, &employee, &at.to_string()],
        )
        .await
        .map_err(Error::from)?;
    let mut matched = None;
    for row in rows {
        let events: Vec<String> = row.get(1);
        let seconds: Vec<i64> = row.get(2);
        let mut start = 0;
        for shift in events.split_inclusive(|k| k == "out") {
            let times = &seconds[start..start + shift.len()];
            start += shift.len();
            let t = at.as_second();
            if times[0] >= t
                || times[shift.len() - 1] <= t
                || times.contains(&t)
                || opposite(shift) != Some(kind)
            {
                continue;
            }
            let mut proposed: Vec<_> = shift
                .iter()
                .map(String::as_str)
                .zip(times.iter().copied())
                .collect();
            proposed.insert(times.partition_point(|&s| s < t), (kind.as_str(), t));
            if worked(proposed.into_iter(), None, |_| {}).0 == DayStatus::ReadyForReview {
                if matched.is_some() {
                    return Err(AttendanceError::UnmatchedBreak);
                }
                matched = Some(row.get::<_, &str>(0).parse().map_err(|_| Error::Internal)?);
            }
        }
    }
    matched.ok_or(AttendanceError::UnmatchedBreak)
}
