//! Reviewed roster, self-service and approval writes. Pages and AI Connect call these.
use crate::{
    agent_operations::attendance, AttendanceError, Decision, EventType, NewAdjustment, RosterValue,
    ADJUSTMENTS_APPROVE, MODULE, ROSTER_MANAGE, SELF_VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{authorization, FieldError};
use bilibi_tenancy::{Channel, Scope};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn refusal(error: AttendanceError) -> bilibi_agent_api::Error {
    match error {
        AttendanceError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        AttendanceError::NotFound => bilibi_agent_api::Error::NotFound,
        AttendanceError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        AttendanceError::Failed(error) => error.into(),
        AttendanceError::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for error in errors {
                fields
                    .entry(error.field.to_owned())
                    .or_default()
                    .push(error.message);
            }
            bilibi_agent_api::Error::InvalidInput(fields)
        }
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "attendance".into(),
            vec![other.to_string()],
        )])),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

async fn allow(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    let connection = client.sql_client().await?;
    authorization::authorize(connection, scope, company_id, capability)
        .await
        .map_err(AttendanceError::from)
        .map_err(refusal)?;
    Ok(())
}

fn company_id(value: &Value) -> bilibi_agent_api::Result<i64> {
    value
        .get("company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or(Error::Invalid.into())
}

fn date(field: &'static str, value: &str) -> bilibi_agent_api::Result<Date> {
    value.parse().map_err(|_| {
        refusal(AttendanceError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

fn decimal(field: &'static str, value: &str) -> bilibi_agent_api::Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| {
        refusal(AttendanceError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

fn punch(value: &str) -> bilibi_agent_api::Result<EventType> {
    EventType::parse(value)
        .filter(|kind| matches!(kind, EventType::In | EventType::Out))
        .ok_or_else(|| refusal(AttendanceError::InvalidEvent))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanInput {
    company_id: i64,
    employee_id: i64,
    on_date: String,
    kind: String,
    #[serde(default)]
    shift_template_id: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishInput {
    company_id: i64,
    from: String,
    to: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkEntryInput {
    employee_id: i64,
    on_date: String,
    kind: String,
    #[serde(default)]
    shift_template_id: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkPlanInput {
    company_id: i64,
    entries: Vec<BulkEntryInput>,
}
/// At most this many employee days in one bulk plan.
const MAX_BULK_ROSTER: usize = 100;

fn bulk_entries(input: &BulkPlanInput) -> bilibi_agent_api::Result<Vec<(i64, Date, RosterValue)>> {
    if input.entries.is_empty() || input.entries.len() > MAX_BULK_ROSTER {
        return Err(refusal(AttendanceError::Invalid(vec![FieldError::new(
            "entries",
            "must hold 1 to 100 employee days",
        )])));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut entries = Vec::with_capacity(input.entries.len());
    for entry in &input.entries {
        if entry.employee_id <= 0 {
            return Err(refusal(AttendanceError::Invalid(vec![FieldError::new(
                "employee_id",
                "must be a positive employment id",
            )])));
        }
        let on_date = date("on_date", &entry.on_date)?;
        if !seen.insert((entry.employee_id, on_date)) {
            return Err(refusal(AttendanceError::Invalid(vec![FieldError::new(
                "entries",
                "must not repeat an employee day",
            )])));
        }
        entries.push((
            entry.employee_id,
            on_date,
            roster_value(&entry.kind, entry.shift_template_id)?,
        ));
    }
    Ok(entries)
}

/// The planned roster value as the commit will store it.
fn roster_json(value: RosterValue) -> Value {
    match value {
        RosterValue::Shift(id) => json!({"kind": "shift", "shift_template_id": id}),
        RosterValue::Rest => json!({"kind": "rest"}),
        RosterValue::None => json!({"kind": "none"}),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockBody {
    company_id: i64,
    event_type: String,
    event_key: String,
    #[serde(default)]
    latitude: Option<String>,
    #[serde(default)]
    longitude: Option<String>,
}
impl ClockBody {
    fn coordinates(&self) -> bilibi_agent_api::Result<(Option<Decimal>, Option<Decimal>)> {
        let latitude = self
            .latitude
            .as_deref()
            .map(|v| decimal("latitude", v))
            .transpose()?;
        let longitude = self
            .longitude
            .as_deref()
            .map(|v| decimal("longitude", v))
            .transpose()?;
        Ok((latitude, longitude))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitBody {
    company_id: i64,
    request_key: String,
    event_type: String,
    local_at: String,
    reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelBody {
    company_id: i64,
    id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideBody {
    company_id: i64,
    id: i64,
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

impl SubmitBody {
    fn adjustment(self) -> bilibi_agent_api::Result<NewAdjustment> {
        Ok(NewAdjustment {
            request_key: self.request_key,
            event_type: EventType::parse(&self.event_type)
                .ok_or_else(|| refusal(AttendanceError::InvalidEvent))?,
            local_at: self.local_at,
            reason: self.reason,
        })
    }
}
fn roster_value(
    kind: &str,
    shift_template_id: Option<i64>,
) -> bilibi_agent_api::Result<RosterValue> {
    let field = match (kind, shift_template_id) {
        ("none", None) => return Ok(RosterValue::None),
        ("rest", None) => return Ok(RosterValue::Rest),
        ("shift", Some(id)) if id > 0 => return Ok(RosterValue::Shift(id)),
        ("none" | "rest" | "shift", _) => "shift_template_id",
        _ => "kind",
    };
    Err(refusal(AttendanceError::Invalid(vec![FieldError::new(
        field,
        "is invalid",
    )])))
}

fn span(from: Date, to: Date) -> bilibi_agent_api::Result<()> {
    let days = to
        .since(from)
        .map_err(|_| refusal(AttendanceError::InvalidPeriod))?
        .get_days()
        + 1;
    crate::rosters::period(from, days).map_err(refusal)?;
    Ok(())
}

struct WorkflowWrite {
    action: &'static str,
    capability: &'static str,
}
impl WriteHandler for WorkflowWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn creates(&self) -> Option<CreatedRecord> {
        let (kind, id_pointer) = match self.action {
            "plan" => ("roster_entry", "/entry/id"),
            "clock" => ("clock_event", "/id"),
            "submit" => ("adjustment_request", "/id"),
            _ => return None,
        };
        Some(CreatedRecord { kind, id_pointer })
    }
    fn creates_import_target(&self) -> bool {
        self.action == "plan"
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = company_id(value)?;
            allow(client, scope, company_id, self.capability).await?;
            let mut planned = match self.action {
                "plan" => {
                    let input: PlanInput = parse(value)?;
                    let on_date = date("on_date", &input.on_date)?;
                    let shift = roster_value(&input.kind, input.shift_template_id)?;
                    attendance()?
                        .check_roster_targets(
                            client.sql_client().await?,
                            scope,
                            company_id,
                            &[(input.employee_id, on_date, shift)],
                        )
                        .await
                        .map_err(refusal)?;
                    let roster = roster_json(shift);
                    json!({"employee_id": input.employee_id, "on_date": on_date.to_string(), "roster": roster})
                }
                "plan_bulk" => {
                    let input: BulkPlanInput = parse(value)?;
                    let entries = bulk_entries(&input)?;
                    attendance()?
                        .check_roster_targets(
                            client.sql_client().await?,
                            scope,
                            company_id,
                            &entries,
                        )
                        .await
                        .map_err(refusal)?;
                    json!({
                        "count": entries.len(),
                        "entries": entries
                            .iter()
                            .map(|(employee, on_date, value)| json!({
                                "employee_id": employee,
                                "on_date": on_date.to_string(),
                                "roster": roster_json(*value),
                            }))
                            .collect::<Vec<_>>(),
                    })
                }
                "publish" => {
                    let input: PublishInput = parse(value)?;
                    let from = date("from", &input.from)?;
                    let to = date("to", &input.to)?;
                    span(from, to)?;
                    let team = attendance()?
                        .workforce
                        .team_ids(client.sql_client().await?, scope, company_id)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    let count = crate::rosters::pending_count(
                        client.sql_client().await?,
                        scope,
                        company_id,
                        from,
                        to,
                        team,
                    )
                    .await
                    .map_err(refusal)?;
                    json!({"from": from.to_string(), "to": to.to_string(),"count":count})
                }
                "clock" => {
                    let input: ClockBody = parse(value)?;
                    let event_type = punch(&input.event_type)?;
                    let (latitude, longitude) = input.coordinates()?;
                    if scope.impersonator().is_some() || scope.channel() == Channel::Job {
                        return Err(refusal(AttendanceError::SelfClockUnavailable));
                    }
                    let connection = client.sql_client().await?;
                    let facade = attendance()?;
                    let employee = facade
                        .workforce
                        .self_employee(connection, scope, company_id)
                        .await
                        .map_err(AttendanceError::from)
                        .map_err(refusal)?;
                    let (_, location, _) = facade
                        .prepare_self_clock(
                            connection,
                            scope,
                            company_id,
                            event_type,
                            &input.event_key,
                            latitude,
                            longitude,
                        )
                        .await
                        .map_err(refusal)?;
                    json!({
                        "employee_id": employee.employee_id,
                        "event_type": event_type.as_str(),
                        "event_key": input.event_key,
                        "latitude": latitude.map(|value| value.to_string()),
                        "longitude": longitude.map(|value| value.to_string()),
                        "clocking_location_id": location,
                    })
                }
                "submit" => {
                    if scope.impersonator().is_some() {
                        return Err(refusal(AttendanceError::Unauthorized));
                    }
                    let input: SubmitBody = parse(value)?;
                    let facade = attendance()?;
                    let c = client.sql_client().await?;
                    let me = facade
                        .workforce
                        .self_employee(c, scope, company_id)
                        .await
                        .map_err(AttendanceError::from)
                        .map_err(refusal)?;
                    let new = input.adjustment()?;
                    let (_, _, rules, reason) = facade
                        .adjustment_values(c, scope, company_id, &new)
                        .await
                        .map_err(refusal)?;
                    json!({"employee_id":me.employee_id,"event_type": new.event_type.as_str(), "request_key": new.request_key, "local_at": new.local_at,"timezone":rules.timezone, "reason": reason})
                }
                "cancel" => {
                    if scope.impersonator().is_some() {
                        return Err(refusal(AttendanceError::Unauthorized));
                    }
                    let input: CancelBody = parse(value)?;
                    let connection = client.sql_client().await?;
                    let req = attendance()?
                        .own_pending_adjustment_on(connection, scope, company_id, input.id)
                        .await
                        .map_err(refusal)?;
                    json!({
                        "id": req.id,
                        "event_type": req.event_type,
                        "proposed_at": req.proposed_at,
                        "on_date": req.on_date,
                    })
                }
                "decide_legacy" => {
                    if scope.impersonator().is_some() {
                        return Err(refusal(AttendanceError::Unauthorized));
                    }
                    let input: DecideBody = parse(value)?;
                    let decision = Decision::parse(&input.decision).map_err(refusal)?;
                    if matches!(decision, Decision::Reject)
                        && input
                            .note
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                    {
                        return Err(refusal(AttendanceError::NoteRequired));
                    }
                    if input
                        .note
                        .as_deref()
                        .is_some_and(|text| text.trim().chars().count() > 500)
                    {
                        return Err(refusal(AttendanceError::NoteTooLong));
                    }
                    json!({"id": input.id, "decision": decision.as_str(), "note": input.note})
                }
                _ => return Err(Error::Invalid.into()),
            };
            planned["company_id"] = json!(company_id);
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
            let facade = attendance()?;
            match self.action {
                "plan" => {
                    let input: PlanInput = parse(value)?;
                    let applied = facade
                        .plan_roster_entry_in(
                            tx,
                            scope,
                            input.company_id,
                            input.employee_id,
                            date("on_date", &input.on_date)?,
                            roster_value(&input.kind, input.shift_template_id)?,
                        )
                        .await
                        .map_err(refusal)?;
                    let (entry, changed) = match applied {
                        crate::rosters::Applied::Wrote(entry) => (entry, true),
                        crate::rosters::Applied::Unchanged(entry) => (entry, false),
                    };
                    Ok(json!({"entry": entry, "changed": changed}).into())
                }
                "plan_bulk" => {
                    let input: BulkPlanInput = parse(value)?;
                    let entries = bulk_entries(&input)?;
                    let applied = facade
                        .plan_roster_entries_in(tx, scope, input.company_id, &entries)
                        .await
                        .map_err(refusal)?;
                    let mut planned = Vec::with_capacity(applied.len());
                    for ((employee, on_date, _), applied) in entries.iter().zip(applied) {
                        let (entry, changed) = match applied {
                            crate::rosters::Applied::Wrote(entry) => (entry, true),
                            crate::rosters::Applied::Unchanged(entry) => (entry, false),
                        };
                        planned.push(json!({
                            "employee_id": employee,
                            "on_date": on_date.to_string(),
                            "entry": entry,
                            "changed": changed,
                        }));
                    }
                    Ok(json!({"entries": planned}).into())
                }
                "publish" => {
                    let input: PublishInput = parse(value)?;
                    let from = date("from", &input.from)?;
                    let to = date("to", &input.to)?;
                    let count = facade
                        .publish_roster_in(tx, scope, input.company_id, from, to)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"count": count}).into())
                }
                "clock" => {
                    let input: ClockBody = parse(value)?;
                    let (latitude, longitude) = input.coordinates()?;
                    let recorded = facade
                        .self_clock_in(
                            tx,
                            scope,
                            input.company_id,
                            punch(&input.event_type)?,
                            &input.event_key,
                            latitude,
                            longitude,
                        )
                        .await
                        .map_err(refusal)?;
                    let mut result = json!(recorded.event);
                    result["changed"] = json!(recorded.changed);
                    Ok(result.into())
                }
                "submit" => {
                    let input: SubmitBody = parse(value)?;
                    let applied = facade
                        .submit_adjustment_in(tx, scope, input.company_id, &input.adjustment()?)
                        .await
                        .map_err(refusal)?;
                    let (saved, changed) = match applied {
                        crate::adjustments::Applied::Wrote(saved) => (saved, true),
                        crate::adjustments::Applied::Unchanged(saved) => (saved, false),
                    };
                    let mut result = json!(saved);
                    result["changed"] = json!(changed);
                    Ok(result.into())
                }
                "cancel" => {
                    let input: CancelBody = parse(value)?;
                    let saved = facade
                        .cancel_adjustment_in(tx, scope, input.company_id, input.id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!(saved).into())
                }
                "decide_legacy" => {
                    let input: DecideBody = parse(value)?;
                    let saved = facade
                        .decide_adjustment_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            Decision::parse(&input.decision).map_err(refusal)?,
                            input.note.as_deref(),
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(saved).into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({
        "type": "object",
        "required": required,
        "properties": properties,
        "additionalProperties": false
    })
}

macro_rules! workflow_op {
    ($key:literal, $title:literal, $action:literal, $capability:expr, $schema:ident, $channels:expr $(, say: [$($say:literal),+])?) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["attendance" $(, $($say),+)?],
            capability: $capability,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&WorkflowWrite {
                action: $action,
                capability: $capability,
            }),
            channels: $channels,
            step_up: &[],
        }
    };
}

fn plan_schema() -> Value {
    object(
        &["company_id", "employee_id", "on_date", "kind"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "employee_id": {"type": "integer", "minimum": 1, "description": "From people.attendance.roster.get."},
            "on_date": {"type": "string", "format": "date"},
            "kind": {"type": "string", "enum": ["none", "rest", "shift"]},
            "shift_template_id": {"type": "integer", "minimum": 1, "description": "Required for a shift; from people.attendance.roster.get. Omit for rest or none."}
        }),
    )
}
fn bulk_plan_schema() -> Value {
    object(
        &["company_id", "entries"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "entries": {
                "type": "array",
                "description": "Employee days to plan in one transaction (1 to 100); each employee day appears once.",
                "items": {
                    "type": "object",
                    "required": ["employee_id", "on_date", "kind"],
                    "properties": {
                        "employee_id": {"type": "integer", "minimum": 1, "description": "From people.attendance.roster.get."},
                        "on_date": {"type": "string", "format": "date"},
                        "kind": {"type": "string", "enum": ["none", "rest", "shift"]},
                        "shift_template_id": {"type": "integer", "minimum": 1, "description": "Required for a shift. Omit for rest or none."}
                    }
                }
            }
        }),
    )
}
fn publish_schema() -> Value {
    object(
        &["company_id", "from", "to"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "from": {"type": "string", "format": "date"},
            "to": {"type": "string", "format": "date"}
        }),
    )
}
fn clock_schema() -> Value {
    object(
        &["company_id", "event_type", "event_key"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "event_type": {"type": "string", "enum": ["in", "out"]},
            "event_key": {"type": "string", "maxLength": 160},
            "latitude": {"type": "string", "maxLength": 40},
            "longitude": {"type": "string", "maxLength": 40}
        }),
    )
}
fn submit_schema() -> Value {
    object(
        &[
            "company_id",
            "request_key",
            "event_type",
            "local_at",
            "reason",
        ],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "request_key": {"type": "string", "maxLength": 160},
            "event_type": {"type": "string", "enum": ["in", "out", "break_in", "break_out"]},
            "local_at": {"type": "string", "maxLength": 32},
            "reason": {"type": "string", "maxLength": 500}
        }),
    )
}
fn decide_legacy_schema() -> Value {
    object(
        &["company_id", "id", "decision"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1, "description": "From people.attendance.adjustment.list."},
            "decision": {"type": "string", "enum": ["approve", "reject"]},
            "note": {"type": "string", "maxLength": 500}
        }),
    )
}
fn cancel_schema() -> Value {
    object(
        &["company_id", "id"],
        json!({
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1, "description": "From people.attendance.my.get."}
        }),
    )
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/attendance.workflow_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::MY,
            crate::agent_reads::ROSTER,
            workflow_op!("people.attendance.roster.plan", "Plan a roster entry", "plan", ROSTER_MANAGE, plan_schema, Channels::Every),
            workflow_op!("people.attendance.roster.publish", "Publish a roster period", "publish", ROSTER_MANAGE, publish_schema, Channels::Every),
            workflow_op!("people.attendance.roster.plan_bulk", "Plan many roster entries", "plan_bulk", ROSTER_MANAGE, bulk_plan_schema, Channels::Every, say: ["who works next week", "plan shifts"]),
            workflow_op!("people.attendance.self.clock", "Record a self clock event", "clock", SELF_VIEW, clock_schema, Channels::Only {
                channels: &[Channel::Web, Channel::Api, Channel::Mcp],
                reason: "Self clocking requires an interactive request.",
            }, say: ["clock in or out", "start work"]),
            workflow_op!("people.attendance.adjustment.submit", "Record a missed punch", "submit", SELF_VIEW, submit_schema, Channels::Every, say: ["forgot to clock in", "fix my time"]),
            workflow_op!("people.attendance.adjustment.cancel", "Cancel an adjustment request", "cancel", SELF_VIEW, cancel_schema, Channels::Every),
            workflow_op!("people.attendance.adjustment.decide_legacy", "Approve or reject a missed punch saved before Workflow.", "decide_legacy", ADJUSTMENTS_APPROVE, decide_legacy_schema, Channels::Every),
        ],
        guides: &[bilibi_agent_api::Guide {
            key: "people.attendance.self",
            title: "Clock in or out",
            summary: "Clock in or out for yourself.",
            keywords: &["attendance", "clock", "clock-in", "clock-out"],
            capability: SELF_VIEW,
            body: "Use people.attendance.self.clock to clock in or out for yourself. Send the company, punch type and a fresh event key. Reuse that key only when retrying the same punch. If the company requires a clocking location, send your current coordinates as decimal strings. For a missed punch, use people.attendance.adjustment.submit with local_at in the attendance time zone. If the time occurs twice, include the chosen UTC offset.",
        }],
    })
}
