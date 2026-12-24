//! The Courses, Sessions, Attendance records and Passport pages.
use super::STAMPS;
use crate::{
    learning_agent::{facade, refusal},
    TrainingError, COURSES_VIEW, MODULE, PASSPORT_GENERATE, PASSPORT_TEAM_VIEW, RECORDS_MANAGE,
    RECORDS_VIEW, RECORDS_WORKSPACE_VIEW, SESSIONS_MANAGE, SESSIONS_VIEW,
};
use crate::{EmployeeOption, PassportAudience, Training};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::{Db, Error};
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, tz::TimeZone, Timestamp, ToSpan};
use serde_json::{json, Value};
use std::collections::HashMap;

static COURSES_READ: PageRead = PageRead::new(MODULE, courses);
static SESSIONS_READ: PageRead = PageRead::new(MODULE, sessions);
static ATTENDANCE_READ: PageRead = PageRead::new(MODULE, attendance);
static TEAM_READ: PageRead = PageRead::new(MODULE, team);

pub(crate) const COURSES: Operation = Operation {
    key: "people.training.course.list",
    title: "Training courses",
    summary: "A company's training courses, active or not, by name.",
    keywords: &["training", "course", "catalog", "class"],
    capability: COURSES_VIEW,
    input: || {
        page::paged_input(json!({
            "active": {"type": "boolean", "description": "Only active courses, or only inactive ones."},
            "query": page::query("Part of a course's code or name."),
        }))
    },
    output: || {
        page::returns_rows("Courses: {id, company_id, company, code, name, description, active, expected_version}. expected_version goes with people.training.course.update.")
    },
    handler: Handler::Read(&COURSES_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const SESSIONS: Operation = Operation {
    key: "people.training.session.list",
    title: "Training sessions and events",
    summary: "The training sessions between two days, this month when left out, with the company's events and the courses a new event can use.",
    keywords: &["training", "session", "event", "calendar", "schedule", "upcoming", "class"],
    capability: SESSIONS_VIEW,
    input: || page::input(json!({
        "from": page::date("First day. The first of this month when left out."),
        "to": page::date("Last day. The end of the month of from when left out; at most a year of days."),
        "course_id": page::id("Only this course."),
        "event_id": page::id("Only this event."),
    })),
    output: || page::returns("company_id, time_zone the days are counted in, from, to, sessions [{id, event_id, event, course_id, course, name, capacity, time_zone, starts_local, ends_local, starts_at, ends_at}], events [{id, course_id, course_name, name, capacity}] and courses [{id, name}], null without permission to manage sessions. At most 500 sessions."),
    handler: Handler::Read(&SESSIONS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const ATTENDANCE: Operation = Operation {
    key: "people.training.attendance.list",
    title: "Training attendance records",
    summary: "Sessions to record attendance for. Name a session to also get who attended, with every correction, and who can be recorded.",
    keywords: &["training", "attendance", "attended", "absent", "session", "record", "evidence"],
    capability: RECORDS_VIEW,
    input: || page::paged_input(json!({
        "session_id": page::id("This session, with its attendance."),
        "attendance_id": page::id("With session_id: also the PDF evidence of this attendance record."),
        "from": page::date("Only sessions on or after this day."),
        "to": page::date("Only sessions on or before this day."),
        "query": page::query("Part of a session's name."),
    })),
    output: || page::returns("company_id, sessions [{id, event_id, name, capacity, time_zone, starts_at, ends_at}] newest first, of session_count (page and page_size apply to sessions); with session_id also attendance [{id, employee_id, employee, revision, status, reason, inserted_at, current}], employees [{id, name}] that can be recorded, and with attendance_id evidence [{artifact_id, inserted_at, path}]. employee and employees need permission to manage records. retention_holds lists documents that could not be deleted, null without permission."),
    handler: Handler::Read(&ATTENDANCE_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const TEAM: Operation = Operation {
    key: "people.training.team_passport.list",
    title: "Training passports of my direct reports",
    summary: "The training records of each person who reports directly to the signed-in person.",
    keywords: &[
        "training",
        "passport",
        "team",
        "direct report",
        "attended",
        "records",
    ],
    capability: PASSPORT_TEAM_VIEW,
    input: || {
        page::paged_input(json!({
            "employee_id": page::id("Only this direct report."),
            "query": page::query("Part of an employee's name or number."),
        }))
    },
    output: || {
        page::returns_rows("Employees: {employee_id, employee, company_id, company, total, records [{course, session, ends_at, status, revision, evidence}], next}. evidence counts the PDFs held. records has the newest 100 of total. next names people.training.passport.generate, sent with audience team.")
    },
    handler: Handler::Read(&TEAM_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn courses<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, COURSES_VIEW).await?;
        let courses = facade()?
            .courses(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut rows = page::rows(&courses);
        for (row, course) in rows.iter_mut().zip(&courses) {
            row["expected_version"] = json!(course.edit_version());
        }
        page::without(&mut rows, &STAMPS);
        page::without(&mut rows, &["platform_company_id"]);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["active"]);
        page::search(&mut rows, input, &["code", "name"]);
        Ok(page::paged(rows, input))
    })
}

fn day(input: &Value, field: &str) -> bilibi_agent_api::Result<Option<Date>> {
    input[field]
        .as_str()
        .map(|text| text.parse().map_err(|_| Error::Invalid.into()))
        .transpose()
}

fn sessions<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = PageCompany::of(db, scope, input, SESSIONS_VIEW).await?;
        let id = company.id();
        let from = day(input, "from")?.unwrap_or_else(|| {
            Timestamp::now()
                .to_zoned(TimeZone::UTC)
                .date()
                .first_of_month()
        });
        let to = day(input, "to")?.unwrap_or_else(|| from.last_of_month());
        let until = to.checked_add(1.day()).map_err(|_| Error::Invalid)?;
        let read = async {
            let (starts, ends, zone) = training
                .company_day_bounds(db, scope, id, from, until)
                .await?;
            let choices = if training.allowed(db, scope, id, SESSIONS_MANAGE).await {
                Some(training.event_courses(db, scope, id).await?)
            } else {
                None
            };
            Ok::<_, TrainingError>((
                training.calendar(db, scope, id, starts, ends).await?,
                training.events(db, scope, id).await?,
                choices,
                zone,
            ))
        };
        let (found, events, choices, zone) = read.await.map_err(refusal)?;
        let mut rows = page::rows(&found);
        for (row, session) in rows.iter_mut().zip(&found) {
            if let Some(event) = events.iter().find(|event| event.id == session.event_id) {
                row["event"] = json!(event.name);
                row["course_id"] = json!(event.course_id);
                row["course"] = json!(event.course_name);
            }
            // The wall clock people were invited for, as session.create takes it.
            let local = |at: Timestamp| {
                at.in_tz(&session.time_zone)
                    .map(|at| at.strftime("%Y-%m-%dT%H:%M").to_string())
                    .ok()
            };
            row["starts_local"] = json!(local(session.starts_at));
            row["ends_local"] = json!(local(session.ends_at));
        }
        let mut events = page::rows(&events);
        for rows in [&mut rows, &mut events] {
            page::without(rows, &STAMPS);
            page::without(rows, &["platform_company_id"]);
            page::keep(rows, input, &["course_id"]);
        }
        page::keep(&mut rows, input, &["event_id"]);
        if let Some(event) = input["event_id"].as_i64() {
            events.retain(|row| row["id"] == event);
        }
        Ok(company.head(json!({
            "time_zone": zone,
            "from": from.to_string(),
            "to": to.to_string(),
            "sessions": rows,
            "events": events,
            "courses": choices,
        })))
    })
}

fn attendance<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = PageCompany::of(db, scope, input, RECORDS_WORKSPACE_VIEW).await?;
        let id = company.id();
        let sessions = training.sessions(db, scope, id).await.map_err(refusal)?;
        let mut rows = page::rows(&sessions);
        page::without(&mut rows, &STAMPS);
        page::without(&mut rows, &["platform_company_id"]);
        // starts_at and ends_at are UTC instants; a day bound compares by date.
        for (field, keeps) in [("from", "ends_at"), ("to", "starts_at")] {
            if let Some(bound) = input[field].as_str() {
                rows.retain(|row| {
                    let on = row[keeps].as_str().and_then(|at| at.get(..10));
                    on.is_none_or(|on| {
                        if field == "from" {
                            on >= bound
                        } else {
                            on <= bound
                        }
                    })
                });
            }
        }
        page::search(&mut rows, input, &["name"]);
        let holds = if training
            .allowed(db, scope, id, crate::RETENTION_MANAGE)
            .await
        {
            let holds = training.purge_holds(db, scope, id).await.map_err(refusal)?;
            Some(
                holds
                    .iter()
                    .map(|hold| {
                        json!({"artifact_id": hold.metadata.id, "attempts": hold.attempts, "last_error": hold.last_error})
                    })
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };
        let mut answer = json!({"retention_holds": holds});
        if let Some(session) = input["session_id"].as_i64() {
            rows.retain(|row| row["id"] == session);
            if rows.is_empty() {
                return Err(bilibi_agent_api::Error::NotFound);
            }
            let (attendance, employees) =
                session_attendance(training, db, scope, id, session).await?;
            answer["attendance"] = json!(attendance);
            answer["employees"] = json!(employees);
            if let Some(fact) = input["attendance_id"].as_i64() {
                let known = answer["attendance"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["id"] == fact));
                if !known {
                    return Err(bilibi_agent_api::Error::NotFound);
                }
                let evidence = training
                    .evidence(db, scope, id, fact)
                    .await
                    .map_err(refusal)?;
                answer["evidence"] = evidence
                    .iter()
                    .map(|file| {
                        json!({
                            "artifact_id": file.artifact_id,
                            "inserted_at": file.inserted_at,
                            "path": format!("/people/training/evidence/{id}/{}", file.artifact_id),
                        })
                    })
                    .collect();
            }
        }
        answer["session_count"] = json!(rows.len());
        answer["sessions"] = json!(page::window(rows, input));
        Ok(company.head(answer))
    })
}

/// A session's attendance, newest revision of each employee first. Only a
/// person who records attendance sees names, as on the page.
async fn session_attendance(
    training: &Training,
    db: &Db,
    scope: &Scope,
    company: i64,
    session: i64,
) -> bilibi_agent_api::Result<(Vec<Value>, Option<Vec<EmployeeOption>>)> {
    let history = training
        .history(db, scope, company, session)
        .await
        .map_err(refusal)?;
    let mut rows = page::rows(&history);
    let mut last = None;
    for (row, fact) in rows.iter_mut().zip(&history) {
        row["current"] = json!(last != Some(fact.employee_id));
        last = Some(fact.employee_id);
    }
    let mut employees = None;
    if training.allowed(db, scope, company, RECORDS_MANAGE).await {
        let known = training
            .participation_employees(db, scope, company)
            .await
            .map_err(refusal)?;
        let names = known.iter().map(|e| (e.id, e.name.clone())).collect();
        page::name(&mut rows, "employee_id", "employee", &names);
        employees = Some(known);
    }
    page::without(&mut rows, &STAMPS);
    page::without(
        &mut rows,
        &["platform_company_id", "session_id", "import_key"],
    );
    Ok((rows, employees))
}

/// One employee's passport records as the Passport pages show them.
pub(super) async fn passport(
    training: &Training,
    db: &Db,
    scope: &Scope,
    company: i64,
    audience: PassportAudience,
    employee: i64,
) -> bilibi_agent_api::Result<Value> {
    let newest = HashMap::from([("perPage".to_owned(), "100".to_owned())]);
    let passport = training
        .passport(db, scope, company, audience, employee, &newest)
        .await
        .map_err(refusal)?;
    let mut records = page::rows(&passport.page.entries);
    for (row, entry) in records.iter_mut().zip(&passport.page.entries) {
        row["evidence"] = json!(entry.evidence.len());
    }
    page::without(&mut records, &["fact_id", "employee_id"]);
    let next: &[&str] = if training
        .allowed(db, scope, company, PASSPORT_GENERATE)
        .await
    {
        &["people.training.passport.generate"]
    } else {
        &[]
    };
    Ok(json!({"total": passport.page.total_entries, "records": records, "next": next}))
}

fn team<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = training
            .workforce
            .own_company(db, scope, input, PASSPORT_TEAM_VIEW)
            .await?;
        let id = company.id();
        let directory = training
            .passport_employees(db, scope, id, PassportAudience::Team)
            .await
            .map_err(refusal)?;
        let mut rows: Vec<_> = directory
            .employees
            .iter()
            .map(|employee| {
                json!({
                    "employee_id": employee.reference.stable_id.parse::<i64>().ok(),
                    "employee": format!("{} ({})", employee.display_name, employee.employee_number),
                })
            })
            .collect();
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["employee_id"]);
        page::search(&mut rows, input, &["employee"]);
        let total = rows.len();
        // Only the employees on this page cost a passport read.
        let mut rows = page::window(rows, input);
        for row in &mut rows {
            let Some(employee) = row["employee_id"].as_i64() else {
                continue;
            };
            let records =
                passport(training, db, scope, id, PassportAudience::Team, employee).await?;
            if let (Value::Object(row), Value::Object(records)) = (row, records) {
                row.extend(records);
            }
        }
        Ok(page::shown(rows, total, input))
    })
}
