//! Worked-time fixtures for the payroll-runs page and operation walkthrough.
use bilibi_database::{Db, Error, Result};
use bilibi_people_attendance::{
    Attendance, ClockInput, DayStatus, EventType, NewShiftTemplate, RosterValue, RuleChanges,
    TimeSource,
};
use bilibi_people_payroll::{NewEmployeeRate, Payroll};
use bilibi_tenancy::Scope;
use jiff::civil::{date, time};

fn failure(e: impl std::fmt::Display) -> Error {
    eprintln!("Payroll time: {e}");
    Error::Internal
}

pub(super) async fn prepare(
    db: &mut Db,
    manager: &Scope,
    attendance: &Attendance,
    payroll: &Payroll,
    employee: i64,
    item: i64,
) -> Result<()> {
    // First, while the employee has no other days.
    running_split_shift(db, manager, attendance, employee).await?;
    spring_forward(db, manager, attendance, employee).await?;
    attendance
        .put_rules(
            db,
            manager,
            1,
            &RuleChanges {
                timezone: Some("UTC".into()),
                max_shift_hours: Some(12),
                ..Default::default()
            },
        )
        .await
        .map_err(failure)?;
    let shift = attendance
        .create_shift_template(
            db,
            manager,
            1,
            &NewShiftTemplate {
                code: "night".into(),
                name: "Night shift".into(),
                starts_at: time(22, 0, 0, 0),
                ends_at: time(6, 0, 0, 0),
                break_minutes: 30,
                break_window: None,
            },
        )
        .await
        .map_err(failure)?;
    for month in [3, 5, 6] {
        let first = date(2040, month, 10);
        for (day, value) in [
            (10, RosterValue::Shift(shift.id)),
            (11, RosterValue::Rest),
            (12, RosterValue::Shift(shift.id)),
        ] {
            attendance
                .plan_roster_entry(db, manager, 1, employee, date(2040, month, day), value)
                .await
                .map_err(failure)?;
        }
        // The third day is a draft. A pending edit never replaces the published shift.
        attendance
            .publish_roster(db, manager, 1, first, date(2040, month, 11))
            .await
            .map_err(failure)?;
        attendance
            .plan_roster_entry(db, manager, 1, employee, first, RosterValue::Rest)
            .await
            .map_err(failure)?;
    }
    let early = attendance
        .create_shift_template(
            db,
            manager,
            1,
            &NewShiftTemplate {
                code: "early".into(),
                name: "Early shift".into(),
                starts_at: time(5, 0, 0, 0),
                ends_at: time(13, 0, 0, 0),
                break_minutes: 0,
                break_window: None,
            },
        )
        .await
        .map_err(failure)?;
    let may_end = date(2040, 5, 31);
    let june_start = date(2040, 6, 1);
    for (day, template) in [(may_end, shift.id), (june_start, early.id)] {
        attendance
            .plan_roster_entry(db, manager, 1, employee, day, RosterValue::Shift(template))
            .await
            .map_err(failure)?;
    }
    attendance
        .publish_roster(db, manager, 1, may_end, june_start)
        .await
        .map_err(failure)?;
    for day in [may_end, june_start] {
        attendance
            .plan_roster_entry(db, manager, 1, employee, day, RosterValue::None)
            .await
            .map_err(failure)?;
    }
    let july_end = date(2040, 7, 31);
    let august_start = date(2040, 8, 1);
    attendance
        .plan_roster_entry(
            db,
            manager,
            1,
            employee,
            july_end,
            RosterValue::Shift(shift.id),
        )
        .await
        .map_err(failure)?;
    attendance
        .publish_roster(db, manager, 1, july_end, july_end)
        .await
        .map_err(failure)?;
    for (day, value) in [
        (july_end, RosterValue::Rest),
        (august_start, RosterValue::Shift(early.id)),
    ] {
        attendance
            .plan_roster_entry(db, manager, 1, employee, day, value)
            .await
            .map_err(failure)?;
    }
    let after_employment = date(2040, 6, 13);
    attendance
        .plan_roster_entry(
            db,
            manager,
            1,
            employee,
            after_employment,
            RosterValue::Shift(shift.id),
        )
        .await
        .map_err(failure)?;
    attendance
        .publish_roster(db, manager, 1, after_employment, after_employment)
        .await
        .map_err(failure)?;
    // Two minutes at 0.15/hour is exactly 0.005, paid as 0.01. Pricing
    // rounded decimal hours instead would give 0.00499995, paid as zero.
    payroll
        .create_employee_rate(
            db,
            manager,
            1,
            &NewEmployeeRate {
                employee_id: employee,
                item_id: item,
                rate: "0.15".parse().map_err(failure)?,
                effective_from: date(2040, 4, 12),
                effective_to: Some(date(2040, 4, 12)),
            },
        )
        .await
        .map_err(failure)?;
    for (at, event) in [
        ("2040-03-10T09:00:00Z", EventType::In),
        // The device sends the end first. Pair by punch time in either convention.
        ("2040-03-10T12:30:00Z", EventType::BreakOut),
        ("2040-03-10T12:00:00Z", EventType::BreakIn),
        ("2040-03-10T17:00:00Z", EventType::Out),
        // Overlaps the end of the previous night's published shift.
        ("2040-03-11T05:00:00Z", EventType::In),
        ("2040-03-11T07:00:00Z", EventType::Out),
        ("2040-03-12T09:00:00Z", EventType::In),
        ("2040-03-12T09:02:00Z", EventType::Out),
        ("2040-04-10T06:00:00Z", EventType::In),
        ("2040-04-10T08:00:00Z", EventType::BreakIn),
        ("2040-04-10T08:30:00Z", EventType::BreakOut),
        ("2040-04-10T10:30:00Z", EventType::Out),
        ("2040-04-10T22:30:00Z", EventType::In),
        ("2040-04-11T02:00:00Z", EventType::Out),
        ("2040-04-12T09:00:00Z", EventType::In),
        ("2040-04-12T09:02:00Z", EventType::Out),
        ("2040-05-31T22:00:00Z", EventType::In),
        ("2040-06-01T06:00:00Z", EventType::Out),
        ("2040-06-01T05:00:00Z", EventType::In),
        ("2040-06-01T13:00:00Z", EventType::Out),
        ("2040-08-01T07:00:00Z", EventType::In),
        ("2040-08-01T15:00:00Z", EventType::Out),
        ("2040-09-01T09:00:00Z", EventType::In),
        ("2040-09-01T12:00:00Z", EventType::BreakOut),
        ("2040-09-01T17:00:00Z", EventType::Out),
        // Both 40-second segments count before truncating to whole minutes.
        ("2040-09-02T09:00:00Z", EventType::In),
        ("2040-09-02T09:00:40Z", EventType::BreakOut),
        ("2040-09-02T10:00:00Z", EventType::BreakIn),
        ("2040-09-02T10:00:40Z", EventType::Out),
        // One shift of a split day, then a day with one shift, past the limit.
        ("2040-09-03T00:00:00Z", EventType::In),
        ("2040-09-03T13:00:00Z", EventType::Out),
        ("2040-09-03T14:00:00Z", EventType::In),
        ("2040-09-03T15:00:00Z", EventType::Out),
        ("2040-09-04T00:00:00Z", EventType::In),
        ("2040-09-04T13:00:00Z", EventType::Out),
    ] {
        attendance
            .record_clock(
                db,
                manager,
                1,
                employee,
                &ClockInput::new(at, event, "proof", at.parse().map_err(failure)?),
            )
            .await
            .map_err(failure)?;
    }
    // Save days as the first-in to last-out measure did, then upgrade them.
    // April's split day spans 20 hours, over the 12 hour limit.
    let client = db.get().await?;
    client
        .execute(
            "UPDATE people_attendance_daily_summaries
             SET status='exception_pending', worked_minutes=0
             WHERE employee_id=$1 AND on_date IN ('2040-04-10','2040-09-03','2040-09-04')",
            &[&employee],
        )
        .await?;
    client
        .batch_execute(include_str!(
            "../../../attendance/migrations/010-split-shift-days.sql"
        ))
        .await?;
    // A later, shorter rule must not invalidate April's completed shifts.
    attendance
        .put_rules(
            db,
            manager,
            1,
            &RuleChanges {
                max_shift_hours: Some(2),
                ..Default::default()
            },
        )
        .await
        .map_err(failure)?;
    let days = attendance
        .list_days(db, manager, 1, employee)
        .await
        .map_err(failure)?;
    let pay = attendance
        .pay_days_on(
            &**db.get().await?,
            manager,
            1,
            &[employee],
            (date(2040, 3, 1), date(2040, 9, 4)),
            TimeSource::Clock,
        )
        .await
        .map_err(failure)?;
    for (day, expected) in [
        (date(2040, 3, 10), Some(450)),
        (date(2040, 4, 10), Some(450)), // split overnight shift with a break
        (date(2040, 9, 1), None),
        (date(2040, 9, 2), Some(1)),
        (date(2040, 9, 3), None),
        (date(2040, 9, 4), None),
    ] {
        let summary = days
            .iter()
            .find(|d| d.on_date == day)
            .ok_or(Error::NotFound)?;
        let paid = pay
            .iter()
            .find(|d| d.on_date == day.to_string())
            .ok_or(Error::NotFound)?;
        let status = if expected.is_some() {
            DayStatus::ReadyForReview
        } else {
            DayStatus::ExceptionPending
        };
        if summary.status != status
            || summary.worked_minutes != i64::from(expected.unwrap_or_default())
            || paid.minutes != expected
        {
            return Err(failure(format!(
                "Unexpected attendance or payroll minutes on {day}"
            )));
        }
    }
    println!("proved: days and payroll agree on breaks, split shifts and daily rounding");
    Ok(())
}

/// The limit applies to the running shift, not the day's first clock-in.
async fn running_split_shift(
    db: &mut Db,
    manager: &Scope,
    attendance: &Attendance,
    employee: i64,
) -> Result<()> {
    let now = jiff::Timestamp::now();
    // A zone where it is now about noon keeps every punch on one day.
    let east = 12 - i64::from(now.to_zoned(jiff::tz::TimeZone::UTC).hour());
    attendance
        .put_rules(
            db,
            manager,
            1,
            &RuleChanges {
                timezone: Some(format!("Etc/GMT{:+}", -east)),
                max_shift_hours: Some(4),
                ..Default::default()
            },
        )
        .await
        .map_err(failure)?;
    for (hours_ago, event) in [(6, EventType::In), (5, EventType::Out), (2, EventType::In)] {
        let at = now
            .checked_sub(jiff::Span::new().hours(hours_ago))
            .map_err(failure)?;
        attendance
            .record_clock(
                db,
                manager,
                1,
                employee,
                &ClockInput::new(format!("running-{hours_ago}"), event, "proof", at),
            )
            .await
            .map_err(failure)?;
    }
    for (max_shift_hours, expected) in
        [(4, DayStatus::InProgress), (1, DayStatus::ExceptionPending)]
    {
        attendance
            .put_rules(
                db,
                manager,
                1,
                &RuleChanges {
                    max_shift_hours: Some(max_shift_hours),
                    ..Default::default()
                },
            )
            .await
            .map_err(failure)?;
        let days = attendance
            .list_days(db, manager, 1, employee)
            .await
            .map_err(failure)?;
        if days.len() != 1 || days[0].status != expected {
            return Err(failure("Unexpected status for a running split shift"));
        }
    }
    println!("proved: a running split shift is measured from its own clock-in");
    Ok(())
}

async fn spring_forward(
    db: &mut Db,
    manager: &Scope,
    attendance: &Attendance,
    employee: i64,
) -> Result<()> {
    attendance
        .put_rules(
            db,
            manager,
            1,
            &RuleChanges {
                timezone: Some("America/New_York".into()),
                ..Default::default()
            },
        )
        .await
        .map_err(failure)?;
    let sat = date(2041, 3, 9);
    let sun = date(2041, 3, 10);
    for (day, code, starts_at, ends_at) in [
        (sat, "overnight", time(22, 0, 0, 0), time(2, 30, 0, 0)),
        (sun, "morning", time(3, 0, 0, 0), time(11, 0, 0, 0)),
        (sun, "skipped", time(2, 15, 0, 0), time(3, 0, 0, 0)),
    ] {
        let shift = attendance
            .create_shift_template(
                db,
                manager,
                1,
                &NewShiftTemplate {
                    code: code.into(),
                    name: code.into(),
                    starts_at,
                    ends_at,
                    break_minutes: 0,
                    break_window: None,
                },
            )
            .await
            .map_err(failure)?;
        attendance
            .plan_roster_entry(db, manager, 1, employee, day, RosterValue::Shift(shift.id))
            .await
            .map_err(failure)?;
        attendance
            .publish_roster(db, manager, 1, day, day)
            .await
            .map_err(failure)?;
        if day == sat {
            // Sunday's publication must leave Saturday on its old hours and break.
            attendance
                .update_shift_template(
                    db,
                    manager,
                    1,
                    shift.id,
                    &NewShiftTemplate {
                        code: code.into(),
                        name: code.into(),
                        starts_at: time(23, 0, 0, 0),
                        ends_at: time(4, 0, 0, 0),
                        break_minutes: 30,
                        break_window: None,
                    },
                )
                .await
                .map_err(failure)?;
            continue;
        }
        if code == "skipped" {
            // The company moves after publication. Both saved days still use New York.
            attendance
                .put_rules(
                    db,
                    manager,
                    1,
                    &RuleChanges {
                        timezone: Some("UTC".into()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(failure)?;
        }
        let jump = "2041-03-10T07:00:00Z"
            .parse::<jiff::Timestamp>()
            .map_err(failure)?
            .as_second();
        for (from, to) in [(sat, sun), (sat, sat), (sun, sun)] {
            let days = attendance
                .pay_days_on(
                    &**db.get().await?,
                    manager,
                    1,
                    &[employee],
                    (from, to),
                    TimeSource::Roster { hourly: true },
                )
                .await
                .map_err(failure)?;
            if days.len() != (if from == to { 1 } else { 2 }) {
                return Err(failure("Lost a published shift at the clock change"));
            }
            for paid in days {
                let ok = if paid.on_date == sat.to_string() {
                    paid.minutes == Some(270) && paid.spans == [(jump - 4 * 3600, jump)]
                } else if code == "morning" {
                    paid.minutes == Some(480) && paid.spans == [(jump, jump + 8 * 3600)]
                } else {
                    paid.minutes.is_none() && paid.spans.is_empty()
                };
                if !ok {
                    return Err(failure(format!("Unexpected shift on {}", paid.on_date)));
                }
            }
        }
    }
    println!(
        "proved: shifts meet at the clock change and a skipped shift stays visible for review"
    );
    Ok(())
}
