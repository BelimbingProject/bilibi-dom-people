//! The Punches page's read and its one correction. The page and AI Connect
//! both call these operations.
use crate::{
    agent_operations::attendance, settings_agent::refusal, AttendanceError, EventType,
    PunchCorrection, MODULE, PUNCHES_MANAGE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CorrectBody {
    company_id: i64,
    employee_id: i64,
    date: String,
    #[serde(default)]
    remove_punch_id: Option<i64>,
    #[serde(default)]
    event_type: Option<String>,
    #[serde(default)]
    local_at: Option<String>,
    reason: String,
    request_key: String,
}

fn correction(value: &Value) -> bilibi_agent_api::Result<PunchCorrection> {
    let body: CorrectBody = serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
    let add = match (body.event_type.as_deref(), body.local_at) {
        (None, None) => None,
        (Some(kind), Some(at)) => Some((
            EventType::parse(kind).ok_or_else(|| refusal(AttendanceError::InvalidEvent))?,
            at,
        )),
        _ => return Err(refusal(AttendanceError::InvalidEvent)),
    };
    Ok(PunchCorrection {
        company_id: body.company_id,
        employee_id: body.employee_id,
        date: day(&body.date)?,
        remove_punch_id: body.remove_punch_id,
        add,
        reason: body.reason,
        request_key: body.request_key,
    })
}

fn day(value: &str) -> bilibi_agent_api::Result<Date> {
    value
        .parse()
        .map_err(|_| bilibi_agent_api::invalid("date", "Enter a valid date."))
}

struct Correct;
impl WriteHandler for Correct {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = correction(value)?;
            let facade = attendance()?;
            let connection = client.sql_client().await?;
            authorization::authorize(connection, scope, input.company_id, PUNCHES_MANAGE)
                .await
                .map_err(|error| refusal(error.into()))?;
            let mut planned = json!({
                "company_id": input.company_id,
                "employee_id": input.employee_id,
                "date": input.date.to_string(),
                "request_key": input.request_key,
            });
            if facade
                .recorded_change(connection, scope, &input)
                .await
                .map_err(refusal)?
                .is_some()
            {
                planned["changed"] = json!(false);
                return Ok(planned.into());
            }
            let proven = facade
                .prove_correction(connection, scope, &input)
                .await
                .map_err(refusal)?;
            planned["employee"] = json!(proven.employee);
            planned["timezone"] = json!(proven.timezone);
            planned["reason"] = json!(proven.reason);
            planned["removes"] = json!(proven.removed.map(
                |(kind, at)| json!({"event_type": kind.as_str(), "occurred_at": at.to_string()})
            ));
            planned["adds"] = json!(proven.event.map(
                |event| json!({"event_type": event.event_type.as_str(), "occurred_at": event.occurred_at.to_string()})
            ));
            Ok(planned.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = correction(value)?;
            let applied = attendance()?
                .correct_punches_in(tx, scope, &input)
                .await
                .map_err(refusal)?;
            let (id, changed) = match applied {
                crate::adjustments::Applied::Wrote(id) => (id, true),
                crate::adjustments::Applied::Unchanged(id) => (id, false),
            };
            Ok(json!({"id": id, "changed": changed}).into())
        })
    }
}

static DAY_READ: PageRead =
    PageRead::opened_by(MODULE, "people.attendance.punch.correct", read_day);

fn read_day<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, PUNCHES_MANAGE).await?;
        let employee = input["employee_id"].as_i64().ok_or(Error::Invalid)?;
        let date = day(input["date"].as_str().unwrap_or_default())?;
        let read = attendance()?
            .punch_day(db, scope, company.id(), employee, date)
            .await
            .map_err(refusal)?;
        Ok(company.head(json!(read)))
    })
}

fn read_schema() -> Value {
    let mut schema = page::input(json!({
        "employee_id": page::id("The employment id, as People lists it."),
        "date": page::date("The attendance day."),
    }));
    schema["required"] = json!(["employee_id", "date"]);
    schema
}

fn correct_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "date", "reason", "request_key"],
        "additionalProperties": false,
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "employee_id": {"type": "integer", "minimum": 1},
            "date": {"type": "string", "format": "date", "description": "The attendance day being corrected."},
            "remove_punch_id": {"type": "integer", "minimum": 1, "description": "A punch from people.attendance.punch.list. Send it with event_type and local_at to change that punch."},
            "event_type": {"type": "string", "enum": ["in", "out", "break_in", "break_out"], "description": "The punch to add, with local_at."},
            "local_at": {"type": "string", "maxLength": 32, "description": "Attendance local time, such as 2026-03-12T18:00; a night shift may end on the next day."},
            "reason": {"type": "string", "maxLength": 500},
            "request_key": {"type": "string", "maxLength": 150, "description": "A fresh key; reuse it only to retry the same correction."}
        }
    })
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/attendance.punch_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            Operation {
                key: "people.attendance.punch.list",
                title: "One employee's punches on one day",
                summary: "An employee's punches on a day, removed ones included, and why payroll cannot use the day.",
                keywords: &["attendance", "punch", "clock", "payroll", "check the punches", "timesheet", "missing clock out"],
                capability: PUNCHES_MANAGE,
                input: read_schema,
                output: || page::returns("company_id, employee_id, employee_name, employee_number, on_date, timezone, punches [{id, event_type, occurred_at, source, time_clock, added {by, reason, replaced}, removed {by, reason, replaced}}], problems (sentences; empty when payroll can use the day), worked_minutes, rostered, requests (the employee's waiting missed-punch requests) and own_punches_locked."),
                handler: Handler::Read(&DAY_READ),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.attendance.punch.correct",
                title: "Correct an employee's punch",
                summary: "Add, change or remove one of an employee's punches with a reason, keeping the original.",
                keywords: &["attendance", "punch", "correct", "fix", "payroll", "clock out", "clock in", "timesheet"],
                capability: PUNCHES_MANAGE,
                input: correct_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&Correct),
                channels: Channels::Every,
                step_up: &[],
            },
        ],
        guides: &[],
    })
}
