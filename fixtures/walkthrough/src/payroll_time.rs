//! Worked-time fixtures for the payroll-runs page and operation walkthrough.
use bilibi_database::{Db, Error, Result};
use bilibi_people_attendance::{Attendance, ClockInput, EventType, NewShiftTemplate, RosterValue};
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
    for month in [3, 4] {
        for (day, clock, event) in [
            (10, "09:00", EventType::In),
            (10, "12:00", EventType::BreakIn),
            (10, "12:30", EventType::BreakOut),
            (10, "17:00", EventType::Out),
            (12, "09:00", EventType::In),
            (12, "09:02", EventType::Out),
        ] {
            let at = format!("2040-{month:02}-{day}T{clock}:00Z");
            attendance
                .record_clock(
                    db,
                    manager,
                    1,
                    employee,
                    &ClockInput::new(&at, event, "proof", at.parse().map_err(failure)?),
                )
                .await
                .map_err(failure)?;
        }
    }
    Ok(())
}
