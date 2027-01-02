//! Reviewed attendance settings writes. The settings pages and AI Connect both call these.
use crate::{
    agent_operations::attendance, AttendanceError, NewAllowanceRule, NewClockingLocation,
    NewShiftTemplate, RuleChanges, ALLOWANCES_MANAGE, MODULE, RULES_MANAGE,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{authorization, FieldError};
use bilibi_tenancy::Scope;
use jiff::civil::{Date, Time};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn refusal(error: AttendanceError) -> bilibi_agent_api::Error {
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

pub(super) fn page_error(error: bilibi_agent_api::Error) -> AttendanceError {
    match error {
        bilibi_agent_api::Error::Forbidden => AttendanceError::Unauthorized,
        bilibi_agent_api::Error::NotFound => AttendanceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => AttendanceError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            AttendanceError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => AttendanceError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => {
            for candidate in [
                AttendanceError::CompanyArchived,
                AttendanceError::EffectivePeriodOverlap,
                AttendanceError::InvalidRules,
                AttendanceError::InvalidEndDate,
                AttendanceError::InvalidStatus,
                AttendanceError::NotFound,
            ] {
                if fields
                    .values()
                    .flatten()
                    .any(|message| *message == candidate.to_string())
                {
                    return candidate;
                }
            }
            AttendanceError::Invalid(
                fields
                    .into_iter()
                    .flat_map(|(field, messages)| {
                        messages
                            .into_iter()
                            .map(move |message| FieldError::new(field_name(&field), message))
                    })
                    .collect(),
            )
        }
        _ => AttendanceError::Failed(Error::Internal),
    }
}

fn field_name(key: &str) -> &'static str {
    match key {
        "code" => "code",
        "name" => "name",
        "starts_at" => "starts_at",
        "ends_at" => "ends_at",
        "break_minutes" => "break_minutes",
        "break_window" => "break_window",
        "break_window_start" => "break_window_start",
        "break_window_end" => "break_window_end",
        "latitude" => "latitude",
        "longitude" => "longitude",
        "radius_meters" => "radius_meters",
        "unit" => "unit",
        "value" => "value",
        "currency" => "currency",
        "effective_from" => "effective_from",
        "effective_until" => "effective_until",
        "timezone" => "timezone",
        "company_id" => "company_id",
        "clocking_location_id" => "clocking_location_id",
        _ => "attendance",
    }
}

pub(super) fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

pub(super) async fn allow(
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

pub(super) fn date(field: &'static str, value: &str) -> bilibi_agent_api::Result<Date> {
    value.parse().map_err(|_| {
        refusal(AttendanceError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

fn clock(field: &'static str, value: &str) -> bilibi_agent_api::Result<Time> {
    value.parse().map_err(|_| {
        refusal(AttendanceError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

pub(super) fn money(field: &'static str, value: &str) -> bilibi_agent_api::Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| {
        refusal(AttendanceError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesInput {
    company_id: i64,
    timezone: String,
    self_clock_enabled: bool,
    max_shift_hours: i64,
    location_required: bool,
    adjustment_window_days: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShiftInput {
    company_id: i64,
    code: String,
    name: String,
    starts_at: String,
    ends_at: String,
    break_minutes: i32,
    #[serde(default)]
    break_window_start: Option<String>,
    #[serde(default)]
    break_window_end: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShiftUpdateInput {
    company_id: i64,
    id: i64,
    code: String,
    name: String,
    starts_at: String,
    ends_at: String,
    break_minutes: i32,
    #[serde(default)]
    break_window_start: Option<String>,
    #[serde(default)]
    break_window_end: Option<String>,
}

/// Build the template the commit writes, validating it as the commit does.
fn shift_template(input: &ShiftInput) -> bilibi_agent_api::Result<NewShiftTemplate> {
    shift_values(
        &input.code,
        &input.name,
        &input.starts_at,
        &input.ends_at,
        input.break_minutes,
        input.break_window_start.as_deref(),
        input.break_window_end.as_deref(),
    )
}

fn shift_update_template(input: &ShiftUpdateInput) -> bilibi_agent_api::Result<NewShiftTemplate> {
    shift_values(
        &input.code,
        &input.name,
        &input.starts_at,
        &input.ends_at,
        input.break_minutes,
        input.break_window_start.as_deref(),
        input.break_window_end.as_deref(),
    )
}

fn shift_values(
    code: &str,
    name: &str,
    starts_at: &str,
    ends_at: &str,
    break_minutes: i32,
    break_window_start: Option<&str>,
    break_window_end: Option<&str>,
) -> bilibi_agent_api::Result<NewShiftTemplate> {
    let template = NewShiftTemplate {
        code: code.to_owned(),
        name: name.to_owned(),
        starts_at: clock("starts_at", starts_at)?,
        ends_at: clock("ends_at", ends_at)?,
        break_minutes,
        break_window: break_window(break_window_start, break_window_end)?,
    };
    crate::shifts::validate(&template)
        .map_err(AttendanceError::Invalid)
        .map_err(refusal)?;
    Ok(template)
}

/// A break window is both ends or neither, and must sit inside the shift.
fn break_window(
    start: Option<&str>,
    end: Option<&str>,
) -> bilibi_agent_api::Result<Option<(Time, Time)>> {
    match (start, end) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) => Ok(Some((
            clock("break_window_start", start)?,
            clock("break_window_end", end)?,
        ))),
        _ => Err(refusal(AttendanceError::Invalid(vec![FieldError::new(
            "break_window",
            "must have both a start and an end",
        )]))),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationInput {
    company_id: i64,
    code: String,
    name: String,
    latitude: String,
    longitude: String,
    radius_meters: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowanceInput {
    company_id: i64,
    code: String,
    name: String,
    unit: String,
    value: String,
    currency: String,
    effective_from: String,
    #[serde(default)]
    effective_until: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusInput {
    company_id: i64,
    id: i64,
    status: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndInput {
    company_id: i64,
    id: i64,
    effective_until: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireInput {
    company_id: i64,
    id: i64,
}

impl LocationInput {
    fn location(&self) -> bilibi_agent_api::Result<NewClockingLocation> {
        Ok(NewClockingLocation {
            code: self.code.clone(),
            name: self.name.clone(),
            latitude: money("latitude", &self.latitude)?,
            longitude: money("longitude", &self.longitude)?,
            radius_meters: self.radius_meters,
        })
    }
}
impl AllowanceInput {
    fn allowance(&self) -> bilibi_agent_api::Result<NewAllowanceRule> {
        Ok(NewAllowanceRule {
            code: self.code.clone(),
            name: self.name.clone(),
            unit: self.unit.clone(),
            value: money("value", &self.value)?,
            currency: self.currency.clone(),
            effective_from: date("effective_from", &self.effective_from)?,
            effective_until: self
                .effective_until
                .as_deref()
                .map(|end| date("effective_until", end))
                .transpose()?,
        })
    }
}
impl RulesInput {
    fn changes(&self) -> RuleChanges {
        RuleChanges {
            timezone: Some(self.timezone.clone()),
            self_clock_enabled: Some(self.self_clock_enabled),
            max_shift_hours: Some(self.max_shift_hours),
            location_required: Some(self.location_required),
            adjustment_window_days: Some(self.adjustment_window_days),
        }
    }
}
struct SettingsWrite {
    action: &'static str,
    capability: &'static str,
}
impl WriteHandler for SettingsWrite {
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
        Some(CreatedRecord {
            kind: match self.action {
                "shift" => "shift_template",
                "location" => "clocking_location",
                "allowance" => "allowance_rule",
                _ => return None,
            },
            id_pointer: "/id",
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = value
                .get("company_id")
                .and_then(Value::as_i64)
                .filter(|id| *id > 0)
                .ok_or(Error::Invalid)?;
            allow(client, scope, company_id, self.capability).await?;
            // Echo the fields the commit will save, in their saved form.
            let mut planned = match self.action {
                "rules" => {
                    let input: RulesInput = parse(value)?;
                    crate::rules::validate(&input.changes()).map_err(refusal)?;
                    json!({
                        "timezone": input.timezone,
                        "self_clock_enabled": input.self_clock_enabled,
                        "max_shift_hours": input.max_shift_hours,
                        "location_required": input.location_required,
                        "adjustment_window_days": input.adjustment_window_days,
                    })
                }
                "shift" => {
                    let input: ShiftInput = parse(value)?;
                    let template = shift_template(&input)?;
                    crate::shifts::check_code(
                        client.sql_client().await?,
                        scope.tenant(),
                        company_id,
                        template.code.trim(),
                    )
                    .await
                    .map_err(refusal)?;
                    json!({
                        "code": template.code.trim(),
                        "name": template.name.trim(),
                        "starts_at": template.starts_at.to_string(),
                        "ends_at": template.ends_at.to_string(),
                        "break_minutes": template.break_minutes,
                        "break_window": template.break_window.map(|(from, to)| format!("{from}–{to}")),
                    })
                }
                "shift_update" => {
                    let input: ShiftUpdateInput = parse(value)?;
                    let template = shift_update_template(&input)?;
                    json!({
                        "id": input.id,
                        "code": template.code.trim(),
                        "name": template.name.trim(),
                        "starts_at": template.starts_at.to_string(),
                        "ends_at": template.ends_at.to_string(),
                        "break_minutes": template.break_minutes,
                        "break_window": template.break_window.map(|(from, to)| format!("{from}–{to}")),
                    })
                }
                "location" => {
                    let input: LocationInput = parse(value)?;
                    let location = crate::locations::validate(&input.location()?)
                        .map_err(AttendanceError::Invalid)
                        .map_err(refusal)?;
                    crate::locations::check_code(
                        client.sql_client().await?,
                        scope.tenant(),
                        company_id,
                        &location.code,
                    )
                    .await
                    .map_err(refusal)?;
                    json!({"code":location.code,"name":location.name,"latitude":location.latitude.to_string(),"longitude":location.longitude.to_string(),"radius_meters":location.radius_meters})
                }
                "allowance" => {
                    let input: AllowanceInput = parse(value)?;
                    let rule = input.allowance()?;
                    let (code, name, unit, currency) =
                        crate::allowances::validate(&rule).map_err(refusal)?;
                    json!({"code":code,"name":name,"unit":unit,"currency":currency,"value":rule.value.to_string(),"effective_from":rule.effective_from.to_string(),"effective_until":rule.effective_until.map(|d|d.to_string())})
                }
                "shift_status" | "location_status" => {
                    let input: StatusInput = parse(value)?;
                    json!({"id": input.id, "status": input.status})
                }
                "allowance_end" => {
                    let input: EndInput = parse(value)?;
                    json!({"id": input.id, "effective_until": date("effective_until", &input.effective_until)?.to_string()})
                }
                "allowance_retire" => {
                    let input: RetireInput = parse(value)?;
                    json!({"id": input.id})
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
                "rules" => {
                    let input: RulesInput = parse(value)?;
                    let changes = input.changes();
                    facade
                        .put_rules_in(tx, scope, input.company_id, &changes)
                        .await
                        .map_err(refusal)?;
                    let company = crate::access::current_company(
                        &facade.workforce,
                        tx.sql(),
                        scope,
                        input.company_id,
                    )
                    .await
                    .map_err(refusal)?;
                    let rules = crate::rules::read(tx.sql(), &facade.settings, scope, &company)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({
                        "timezone": rules.timezone,
                        "self_clock_enabled": rules.self_clock_enabled,
                        "max_shift_hours": rules.max_shift_hours,
                        "location_required": rules.location_required,
                        "adjustment_window_days": rules.adjustment_window_days
                    })
                    .into())
                }
                "shift" => {
                    let input: ShiftInput = parse(value)?;
                    let template = facade
                        .create_shift_template_in(
                            tx,
                            scope,
                            input.company_id,
                            &shift_template(&input)?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(template).into())
                }
                "shift_update" => {
                    let input: ShiftUpdateInput = parse(value)?;
                    let template = facade
                        .update_shift_template_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            &shift_update_template(&input)?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(template).into())
                }
                "shift_status" => {
                    let input: StatusInput = parse(value)?;
                    let template = facade
                        .set_shift_template_status_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            &input.status,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(template).into())
                }
                "location" => {
                    let input: LocationInput = parse(value)?;
                    let location = facade
                        .create_clocking_location_in(
                            tx,
                            scope,
                            input.company_id,
                            &input.location()?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(location).into())
                }
                "location_status" => {
                    let input: StatusInput = parse(value)?;
                    let location = facade
                        .set_clocking_location_status_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            &input.status,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(location).into())
                }
                "allowance" => {
                    let input: AllowanceInput = parse(value)?;
                    let rule = facade
                        .create_allowance_rule_in(tx, scope, input.company_id, &input.allowance()?)
                        .await
                        .map_err(refusal)?;
                    Ok(json!(rule).into())
                }
                "allowance_end" => {
                    let input: EndInput = parse(value)?;
                    let rule = facade
                        .end_allowance_rule_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            date("effective_until", &input.effective_until)?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(rule).into())
                }
                "allowance_retire" => {
                    let input: RetireInput = parse(value)?;
                    let rule = facade
                        .retire_allowance_rule_in(tx, scope, input.company_id, input.id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!(rule).into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({"type":"object","required":required,"properties":properties,"additionalProperties":false})
}

macro_rules! settings_op {
    ($key:literal, $title:literal, $action:literal, $capability:expr, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["attendance", "settings"],
            capability: $capability,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&SettingsWrite {
                action: $action,
                capability: $capability,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

fn rules_schema() -> Value {
    object(
        &[
            "company_id",
            "timezone",
            "self_clock_enabled",
            "max_shift_hours",
            "location_required",
            "adjustment_window_days",
        ],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "timezone":{"type":"string","maxLength":80},
            "self_clock_enabled":{"type":"boolean"},
            "max_shift_hours":{"type":"integer","minimum":1,"maximum":24},
            "location_required":{"type":"boolean"},
            "adjustment_window_days":{"type":"integer","minimum":1,"maximum":366}
        }),
    )
}
fn shift_schema() -> Value {
    object(
        &[
            "company_id",
            "code",
            "name",
            "starts_at",
            "ends_at",
            "break_minutes",
        ],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "code":{"type":"string","maxLength":40},
            "name":{"type":"string","maxLength":120},
            "starts_at":{"type":"string","maxLength":8},
            "ends_at":{"type":"string","maxLength":8},
            "break_minutes":{"type":"integer","minimum":0},
            "break_window_start":{"type":"string","maxLength":8,"description":"Optional start of a flexible break window; give both ends and break_minutes 0."},
            "break_window_end":{"type":"string","maxLength":8,"description":"Optional end of a flexible break window."}
        }),
    )
}
fn shift_update_schema() -> Value {
    object(
        &[
            "company_id",
            "id",
            "code",
            "name",
            "starts_at",
            "ends_at",
            "break_minutes",
        ],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"The shift template to rewrite; rostered days keep it."},
            "code":{"type":"string","maxLength":40},
            "name":{"type":"string","maxLength":120},
            "starts_at":{"type":"string","maxLength":8},
            "ends_at":{"type":"string","maxLength":8},
            "break_minutes":{"type":"integer","minimum":0},
            "break_window_start":{"type":"string","maxLength":8},
            "break_window_end":{"type":"string","maxLength":8}
        }),
    )
}
fn location_schema() -> Value {
    object(
        &[
            "company_id",
            "code",
            "name",
            "latitude",
            "longitude",
            "radius_meters",
        ],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "code":{"type":"string","maxLength":40},
            "name":{"type":"string","maxLength":120},
            "latitude":{"type":"string","maxLength":40},
            "longitude":{"type":"string","maxLength":40},
            "radius_meters":{"type":"integer","minimum":1,"maximum":100000}
        }),
    )
}
fn allowance_schema() -> Value {
    object(
        &[
            "company_id",
            "code",
            "name",
            "unit",
            "value",
            "currency",
            "effective_from",
        ],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "code":{"type":"string","maxLength":40},
            "name":{"type":"string","maxLength":120},
            "unit":{"type":"string","maxLength":32},
            "value":{"type":"string","maxLength":16},
            "currency":{"type":"string","maxLength":3},
            "effective_from":{"type":"string","format":"date"},
            "effective_until":{"type":"string","format":"date"}
        }),
    )
}
fn status_schema() -> Value {
    object(
        &["company_id", "id", "status"],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"From people.attendance.settings.get, or people.attendance.allowance.list for an allowance."},
            "status":{"type":"string","enum":["active","retired"]}
        }),
    )
}
fn end_schema() -> Value {
    object(
        &["company_id", "id", "effective_until"],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"From people.attendance.settings.get, or people.attendance.allowance.list for an allowance."},
            "effective_until":{"type":"string","format":"date"}
        }),
    )
}
fn retire_schema() -> Value {
    object(
        &["company_id", "id"],
        json!({
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"From people.attendance.settings.get, or people.attendance.allowance.list for an allowance."}
        }),
    )
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/attendance.settings_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::SETTINGS,
            crate::agent_reads::ALLOWANCES,
            settings_op!("people.attendance.rules.replace", "Replace attendance rules", "rules", RULES_MANAGE, rules_schema),
            settings_op!("people.attendance.shift.create", "Add a shift template", "shift", RULES_MANAGE, shift_schema),
            settings_op!("people.attendance.shift.update", "Edit a shift template", "shift_update", RULES_MANAGE, shift_update_schema),
            settings_op!("people.attendance.shift.status", "Set a shift template status", "shift_status", RULES_MANAGE, status_schema),
            settings_op!("people.attendance.location.create", "Add a clocking location", "location", RULES_MANAGE, location_schema),
            settings_op!("people.attendance.location.status", "Set a clocking location status", "location_status", RULES_MANAGE, status_schema),
            settings_op!("people.attendance.allowance.create", "Add an allowance rule", "allowance", ALLOWANCES_MANAGE, allowance_schema),
            settings_op!("people.attendance.allowance.end", "End an allowance rule", "allowance_end", ALLOWANCES_MANAGE, end_schema),
            settings_op!("people.attendance.allowance.retire", "Retire an allowance rule", "allowance_retire", ALLOWANCES_MANAGE, retire_schema),
        ],
        guides: &[],
    })
}
