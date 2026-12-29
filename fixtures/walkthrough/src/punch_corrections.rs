//! Correcting another employee's punches: the Punches page on a fresh
//! disposable database, through the signed-in accounts' own events.
use crate::{Context, COMPANY};
use bilibi_database::{Error, Result};
use bilibi_people_attendance::{
    Attendance, AttendanceError, ClockInput, EventType, PunchCorrection, PunchDay, PunchProblem,
    RuleChanges,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::{civil::date, Timestamp};
use serde_json::{json, Value};
use std::collections::HashMap;

fn prove(label: &str, yes: bool) -> Result<()> {
    if !yes {
        eprintln!("FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("proved: {label}");
    Ok(())
}

fn must<T>(result: std::result::Result<T, AttendanceError>) -> Result<T> {
    result.map_err(|error| {
        eprintln!("Attendance: {error}");
        Error::Internal
    })
}

async fn send(
    context: &mut Context,
    page: &mut dyn LiveState<Scope, Error>,
    credential: &str,
    event: Value,
) -> Result<String> {
    Ok(page
        .update(LiveRequest {
            db: &mut context.db,
            scope: &context.manager,
            credential,
            input: LiveInput::Event(&event),
        })
        .await?
        .html)
}

/// The counted punches of one kind, oldest first.
fn counted(day: &PunchDay, kind: EventType) -> Vec<i64> {
    day.punches
        .iter()
        .filter(|p| p.removed.is_none() && p.event_type == kind)
        .map(|p| p.id)
        .collect()
}

async fn run(context: &mut Context) -> Result<()> {
    let attendance = context
        .services
        .get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    let users = context
        .services
        .get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(
            &mut context.db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let token = login.token;
    let manager = context.manager.clone();
    let viewer = context.viewer.clone();
    let employee = context.staff_employment.id;
    let own = context.manager_employment.id;
    must(
        attendance
            .put_rules(
                &mut context.db,
                &manager,
                COMPANY,
                &RuleChanges {
                    timezone: Some("Asia/Kuala_Lumpur".into()),
                    ..Default::default()
                },
            )
            .await,
    )?;
    // A day the employee clocked in and never clocked out.
    let day = date(2026, 11, 2);
    let clocked: Timestamp = "2026-11-02T01:00:00Z"
        .parse()
        .map_err(|_| Error::Internal)?;
    let clock_in = ClockInput::new("punch-proof-in", EventType::In, "web", clocked);
    must(
        attendance
            .record_clock(&mut context.db, &manager, COMPANY, employee, &clock_in)
            .await,
    )?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, day)
            .await,
    )?;
    prove(
        "the day says what payroll cannot use",
        read.problems == vec![PunchProblem::NoClockOut] && read.punches.len() == 1,
    )?;
    prove(
        "an account without the permission cannot read another employee's punches",
        matches!(
            attendance
                .punch_day(&mut context.db, &viewer, COMPANY, employee, day)
                .await,
            Err(AttendanceError::Unauthorized)
        ),
    )?;

    let pages = context
        .services
        .get::<PageService<Scope, Error>>("people/attendance.pages")?;
    let query = HashMap::from([
        ("company_id".to_owned(), COMPANY.to_string()),
        ("employee_id".to_owned(), employee.to_string()),
        ("date".to_owned(), day.to_string()),
        (
            "return_to".to_owned(),
            "//elsewhere.example/steal".to_owned(),
        ),
    ]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db: &mut context.db,
            operation: "punches",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let html = page
        .update(LiveRequest {
            db: &mut context.db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?
        .html;
    prove(
        "the page shows the problem and never offers another site as the way back",
        html.contains("A clock out is missing.") && !html.contains("elsewhere.example"),
    )?;
    send(context, &mut *page, &token, json!({"type":"open_add"})).await?;
    let mut add = json!({"type":"save_punch","punch[event_type]":"out","punch[time]":"18:00","punch[reason]":" "});
    let blank = send(context, &mut *page, &token, add.clone()).await?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, day)
            .await,
    )?;
    prove(
        "a correction needs a reason and writes nothing without one",
        read.punches.len() == 1 && !blank.contains("Punch added."),
    )?;
    add["punch[reason]"] = json!("Forgot to clock out");
    let added = send(context, &mut *page, &token, add).await?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, day)
            .await,
    )?;
    prove(
        "an added clock out completes the day and says who added it and why",
        added.contains("Punch added.")
            && added.contains("Forgot to clock out")
            && read.problems.is_empty()
            && read.worked_minutes == Some(540),
    )?;

    let out = counted(&read, EventType::Out)[0];
    send(
        context,
        &mut *page,
        &token,
        json!({"type":"open_change","id":out.to_string()}),
    )
    .await?;
    let changed = send(context, &mut *page, &token, json!({"type":"save_punch","punch[event_type]":"out","punch[time]":"17:30","punch[reason]":"Left at half past five"})).await?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, day)
            .await,
    )?;
    prove(
        "a changed punch keeps the original",
        changed.contains("Punch changed.")
            && changed.contains("Clock out (replaced)")
            && read.punches.len() == 3
            && read.worked_minutes == Some(510)
            && read
                .punches
                .iter()
                .any(|p| p.id == out && p.removed.as_ref().is_some_and(|n| n.replaced)),
    )?;

    let punched_in = counted(&read, EventType::In)[0];
    send(
        context,
        &mut *page,
        &token,
        json!({"type":"open_remove","id":punched_in.to_string()}),
    )
    .await?;
    let removed = send(
        context,
        &mut *page,
        &token,
        json!({"type":"save_punch","punch[reason]":"Clocked in at the wrong terminal"}),
    )
    .await?;
    let resent = must(
        attendance
            .record_clock(&mut context.db, &manager, COMPANY, employee, &clock_in)
            .await,
    )?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, day)
            .await,
    )?;
    prove(
        "a removed punch stays on record, and a clock that sends it again does not bring it back",
        removed.contains("Punch removed.")
            && removed.contains("Clock in (removed)")
            && resent.id == punched_in
            && counted(&read, EventType::In).is_empty()
            && read.problems.contains(&PunchProblem::NoClockIn),
    )?;

    // A night shift: a clock out earlier than the clock in is the next morning.
    let night = date(2026, 11, 4);
    let started: Timestamp = "2026-11-04T14:00:00Z"
        .parse()
        .map_err(|_| Error::Internal)?;
    let night_in = PunchCorrection {
        company_id: COMPANY,
        employee_id: employee,
        date: night,
        remove_punch_id: None,
        add: Some((EventType::In, "2026-11-04T22:00".into())),
        reason: "Terminal was off".into(),
        request_key: "punch-proof-night".into(),
    };
    let first = must(
        attendance
            .correct_punches(&mut context.db, &manager, &night_in)
            .await,
    )?;
    let again = must(
        attendance
            .correct_punches(&mut context.db, &manager, &night_in)
            .await,
    )?;
    let mut altered = night_in.clone();
    altered.reason = "Something else".into();
    prove(
        "a repeated correction is recorded once, and its key cannot be reused",
        first == again
            && matches!(
                attendance
                    .correct_punches(&mut context.db, &manager, &altered)
                    .await,
                Err(AttendanceError::RequestKeyConflict)
            ),
    )?;
    let query = HashMap::from([
        ("company_id".to_owned(), COMPANY.to_string()),
        ("employee_id".to_owned(), employee.to_string()),
        ("date".to_owned(), night.to_string()),
    ]);
    page.update(LiveRequest {
        db: &mut context.db,
        scope: &manager,
        credential: &token,
        input: LiveInput::Params(&query),
    })
    .await?;
    send(context, &mut *page, &token, json!({"type":"open_add"})).await?;
    let morning = send(context, &mut *page, &token, json!({"type":"save_punch","punch[event_type]":"out","punch[time]":"06:00","punch[reason]":"Terminal was off"})).await?;
    let read = must(
        attendance
            .punch_day(&mut context.db, &manager, COMPANY, employee, night)
            .await,
    )?;
    prove(
        "a night shift's clock out lands on the next morning",
        morning.contains("06:00, 5 Nov 2026")
            && read.problems.is_empty()
            && read.worked_minutes == Some(480)
            && read.punches.iter().any(|p| {
                p.event_type == EventType::In
                    && p.occurred_at
                        .parse::<Timestamp>()
                        .is_ok_and(|at| at == started)
            }),
    )?;

    let early = PunchCorrection {
        date: date(2026, 9, 1),
        add: Some((EventType::In, "2026-09-01T09:00".into())),
        request_key: "punch-proof-early".into(),
        ..night_in.clone()
    };
    prove(
        "no punch can be added for a day before the employee started",
        matches!(
            attendance
                .correct_punches(&mut context.db, &manager, &early)
                .await,
            Err(AttendanceError::NotEmployed)
        ),
    )?;

    // Own punches need someone else once the company reviews missed punches.
    let mine = PunchCorrection {
        employee_id: own,
        request_key: "punch-proof-own".into(),
        add: Some((EventType::In, "2026-11-02T09:00".into())),
        date: day,
        ..night_in.clone()
    };
    must(
        attendance
            .correct_punches(&mut context.db, &manager, &mine)
            .await,
    )?;
    prove(
        "without review of missed punches, an account may correct its own",
        true,
    )?;
    crate::attendance_review::publish(
        &mut context.db,
        &context.services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        COMPANY,
    )
    .await?;
    let mine_again = PunchCorrection {
        request_key: "punch-proof-own-reviewed".into(),
        add: Some((EventType::Out, "2026-11-02T17:00".into())),
        ..mine
    };
    prove(
        "with review on, someone else has to change your own punches",
        matches!(
            attendance
                .correct_punches(&mut context.db, &manager, &mine_again)
                .await,
            Err(AttendanceError::OwnPunches)
        ),
    )?;
    Ok(())
}

walkthrough_command!("punch-corrections", |url, _argument| async move {
    let mut context = crate::workforce::prepare(url).await?;
    run(&mut context).await
});
