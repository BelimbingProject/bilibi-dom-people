//! Reviewed payroll writes. The pages and AI Connect both call these operations.
//! The commit runs the Payroll facade on the plan's transaction.
use crate::agent_input::*;
use crate::store::{self, Kind};
use crate::{
    Applied, Classification, EmployeeRate, Item, NewAttendanceAllowanceMapping, NewClassification,
    NewContribution, NewEmployeeRate, NewItem, NewMapping, NewPeriod, Payroll, PayrollError, Run,
    APPROVE, ATTENDANCE_MAPPINGS_MANAGE, MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{
    plans::PlanAuthority, Channels, CreatedRecord, Definitions, Guide, Handler, Operation,
    OperationClient, OperationFuture, PrepareFuture, ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{FieldError, Freshness};
use bilibi_tenancy::{Channel, Scope};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Payroll>> = OnceLock::new();

pub(super) fn bind(facade: Arc<Payroll>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate Payroll operation binding".into())
    })
}

fn facade() -> bilibi_agent_api::Result<&'static Payroll> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

fn refusal(error: PayrollError) -> bilibi_agent_api::Error {
    match error {
        PayrollError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        PayrollError::NotFound => bilibi_agent_api::Error::NotFound,
        PayrollError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        PayrollError::Failed(error) => error.into(),
        PayrollError::Invalid(errors) => {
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
            "payroll".into(),
            vec![other.to_string()],
        )])),
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> PayrollError {
    match error {
        bilibi_agent_api::Error::Forbidden => PayrollError::Unauthorized,
        bilibi_agent_api::Error::NotFound => PayrollError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => PayrollError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::NotFound) => PayrollError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            PayrollError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => PayrollError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => from_fields(fields),
        _ => PayrollError::Failed(Error::Internal),
    }
}

fn from_fields(fields: BTreeMap<String, Vec<String>>) -> PayrollError {
    let sentences = [
        PayrollError::Unauthorized,
        PayrollError::NotFound,
        PayrollError::CompanyArchived,
        PayrollError::OverlappingVersion,
        PayrollError::Locked,
        PayrollError::InvalidSettings,
        PayrollError::InvalidItem,
        PayrollError::InvalidMapping,
        PayrollError::InvalidAttendanceMapping,
        PayrollError::NotCurrent(Freshness::Unavailable(String::new())),
        PayrollError::RunUnavailable,
        PayrollError::UnknownCurrency,
        PayrollError::IntakeUnavailable,
        PayrollError::ReplayConflict,
        PayrollError::SourceNotMapped,
        PayrollError::AllowanceNotMapped,
        PayrollError::DirectionConflict,
        PayrollError::RunNotLocked,
        PayrollError::NoContributions,
        PayrollError::EmployeeNotFound,
        PayrollError::InvalidDecision,
        PayrollError::NotDecidable,
        PayrollError::DecimalRange,
        PayrollError::ApprovalTooLarge,
        PayrollError::InvalidDocument,
        PayrollError::ArtifactPolicy,
    ];
    for candidate in sentences {
        if fields
            .values()
            .flatten()
            .any(|message| *message == candidate.to_string())
        {
            return candidate;
        }
    }
    PayrollError::Invalid(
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

fn field_name(key: &str) -> &'static str {
    match key {
        "amount" => "amount",
        "attendance_rule_code" => "attendance_rule_code",
        "classification_id" => "classification_id",
        "code" => "code",
        "company_id" => "company_id",
        "country" => "country",
        "currencies" => "currencies",
        "currency" => "currency",
        "direction" => "direction",
        "effective_from" => "effective_from",
        "effective_to" => "effective_to",
        "employee_id" => "employee_id",
        "ends_on" => "ends_on",
        "evidence" => "evidence",
        "item_id" => "item_id",
        "rate" => "rate",
        "mapping_source" => "mapping_source",
        "name" => "name",
        "on_date" => "on_date",
        "outcome" => "outcome",
        "pay_on" => "pay_on",
        "period_id" => "period_id",
        "reason" => "reason",
        "run_id" => "run_id",
        "source_key" => "source_key",
        "source_kind" => "source_kind",
        "starts_on" => "starts_on",
        "units" => "units",
        _ => "payroll",
    }
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

fn date(field: &'static str, value: &str) -> bilibi_agent_api::Result<Date> {
    value.parse().map_err(|_| {
        refusal(PayrollError::Invalid(vec![FieldError::new(
            field,
            "must be a valid date",
        )]))
    })
}

fn end_date(value: &Option<String>) -> bilibi_agent_api::Result<Option<Date>> {
    match value.as_deref() {
        Some(text) if !text.is_empty() => date("effective_to", text).map(Some),
        _ => Ok(None),
    }
}

fn amount(value: &str) -> bilibi_agent_api::Result<Decimal> {
    value
        .parse()
        .map_err(|_| refusal(PayrollError::InvalidItem))
}

fn units(value: &str) -> bilibi_agent_api::Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| {
        refusal(PayrollError::Invalid(vec![FieldError::new(
            "units",
            "must be an exact decimal",
        )]))
    })
}

async fn allow(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    let connection = client.sql_client().await?;
    facade()?
        .authorize(connection, scope, company, capability)
        .await
        .map_err(refusal)?;
    Ok(())
}

fn contribution(
    employee_id: i64,
    item_id: i64,
    source_key: String,
    evidence: String,
    on_date: &str,
    units_text: &str,
    direction: String,
) -> bilibi_agent_api::Result<NewContribution> {
    Ok(NewContribution {
        employee_id,
        item_id,
        source_key,
        evidence,
        on_date: date("on_date", on_date)?,
        units: units(units_text)?,
        direction,
    })
}

/// What a plan or list shows about a frozen run without its whole snapshot.
fn run_plan(run: &Run) -> Value {
    let period = &run.snapshot["period"];
    json!({
        "run_id": run.id,
        "period_id": run.period_id,
        "period_code": period["code"],
        "starts_on": period["starts_on"],
        "ends_on": period["ends_on"],
        "pay_on": period["pay_on"],
        "country": run.country,
        "currency": run.currency,
        "locked": run.locked_at.is_some(),
        "locked_at": run.locked_at,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompanyInput {
    company_id: i64,
}

struct ListRuns;
impl ReadHandler for ListRuns {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = parse::<CompanyInput>(value)?;
            allow(client, scope, input.company_id, VIEW).await?;
            let connection = client.sql_client().await?;
            let runs = facade()?
                .runs_on(connection, scope, input.company_id)
                .await
                .map_err(refusal)?;
            let output: Vec<Value> = runs.iter().map(run_plan).collect();
            Ok(json!(output).into())
        })
    }
}

struct ListEmployeeRates;
impl ReadHandler for ListEmployeeRates {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = parse::<CompanyInput>(value)?;
            allow(client, scope, input.company_id, VIEW).await?;
            let connection = client.sql_client().await?;
            let rates = facade()?
                .employee_rates_on(connection, scope, input.company_id)
                .await
                .map_err(refusal)?;
            Ok(json!(rates).into())
        })
    }
}

struct GetRun;
impl ReadHandler for GetRun {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = parse::<RunInput>(value)?;
            allow(client, scope, input.company_id, VIEW).await?;
            let connection = client.sql_client().await?;
            let run = facade()?
                .run_on(connection, scope, input.company_id, input.run_id)
                .await
                .map_err(refusal)?;
            Ok(json!(run).into())
        })
    }
}

fn saved<T: serde::Serialize>(applied: Applied<T>, id: impl FnOnce(&T) -> i64) -> (Value, Value) {
    let (row, changed) = match applied {
        Applied::Wrote(row) => (row, true),
        Applied::Unchanged(row) => (row, false),
    };
    let receipt = json!({"id": id(&row), "outcome": if changed { "saved" } else { "unchanged" }});
    let mut result = json!(row);
    result["changed"] = json!(changed);
    (result, receipt)
}

async fn visible(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    row: impl serde::Serialize,
    receipt: Value,
) -> Result<Value, bilibi_agent_api::Error> {
    if facade()?
        .authorize(tx.sql(), scope, company, VIEW)
        .await
        .is_ok()
    {
        Ok(json!(row))
    } else {
        Ok(receipt)
    }
}

struct PayrollWrite {
    action: &'static str,
    capability: &'static str,
}
impl WriteHandler for PayrollWrite {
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
        let kind = match self.action {
            "settings" | "lock" => return None,
            "classification" => "payroll_classification",
            "item" => "payroll_item",
            "period" => "payroll_period",
            "employee_rate" => "payroll_employee_rate",
            "mapping" => "payroll_mapping",
            "attendance" => "payroll_attendance_mapping",
            "freeze" => "payroll_run",
            "calculate" => "payroll_calculation",
            "approve" | "reject" => "payroll_decision",
            "intake" | "intake_mapped" | "intake_attendance" => "payroll_contribution",
            _ => return None,
        };
        Some(CreatedRecord {
            kind,
            id_pointer: "/id",
        })
    }
    /// Only the plain catalog creates are bulk import targets; a frozen run,
    /// a calculation and a decision are steps, not rows to import.
    fn creates_import_target(&self) -> bool {
        !matches!(self.action, "freeze" | "calculate" | "approve" | "reject")
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            // Parse every field the commit reads, then echo the row it would save
            // and check the referenced records exist. Previews only read.
            let (company_id, mut planned) = match self.action {
                "settings" => {
                    let input = parse::<SettingsInput>(value)?;
                    (
                        input.company_id,
                        json!({"country": input.country, "currencies": input.currencies}),
                    )
                }
                "classification" => {
                    let input = parse::<VersionInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "code": input.code,
                            "name": input.name,
                            "effective_from": date("effective_from", &input.effective_from)?.to_string(),
                            "effective_to": end_date(&input.effective_to)?.map(|d| d.to_string()),
                        }),
                    )
                }
                "item" => {
                    let input = parse::<ItemInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "code": input.code,
                            "name": input.name,
                            "classification_id": input.classification_id,
                            "currency": input.currency,
                            "amount": amount(&input.amount)?.to_string(),
                            "effective_from": date("effective_from", &input.effective_from)?.to_string(),
                            "effective_to": end_date(&input.effective_to)?.map(|d| d.to_string()),
                        }),
                    )
                }
                "period" => {
                    let input = parse::<PeriodInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "code": input.code,
                            "starts_on": date("starts_on", &input.starts_on)?.to_string(),
                            "ends_on": date("ends_on", &input.ends_on)?.to_string(),
                            "pay_on": date("pay_on", &input.pay_on)?.to_string(),
                        }),
                    )
                }
                "employee_rate" => {
                    let input = parse::<EmployeeRateInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "employee_id": input.employee_id,
                            "item_id": input.item_id,
                            "rate": amount(&input.rate)?.to_string(),
                            "effective_from": date("effective_from", &input.effective_from)?.to_string(),
                            "effective_to": end_date(&input.effective_to)?.map(|d| d.to_string()),
                        }),
                    )
                }
                "mapping" => {
                    let input = parse::<MappingInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "source_kind": input.source_kind,
                            "source_key": input.source_key,
                            "item_id": input.item_id,
                            "effective_from": date("effective_from", &input.effective_from)?.to_string(),
                            "effective_to": end_date(&input.effective_to)?.map(|d| d.to_string()),
                        }),
                    )
                }
                "attendance" => {
                    let input = parse::<AttendanceInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "attendance_rule_code": input.attendance_rule_code,
                            "item_id": input.item_id,
                            "effective_from": date("effective_from", &input.effective_from)?.to_string(),
                            "effective_to": end_date(&input.effective_to)?.map(|d| d.to_string()),
                        }),
                    )
                }
                "freeze" => {
                    let input = parse::<FreezeInput>(value)?;
                    (
                        input.company_id,
                        json!({"period_id": input.period_id, "currency": input.currency}),
                    )
                }
                "lock" | "calculate" => {
                    let input = parse::<RunInput>(value)?;
                    (input.company_id, json!({"run_id": input.run_id}))
                }
                "approve" | "reject" => {
                    let input = parse::<DecideInput>(value)?;
                    (
                        input.company_id,
                        json!({
                            "run_id": input.run_id,
                            "reason": input.reason,
                            "outcome": if self.action == "approve" { "approved" } else { "rejected" },
                        }),
                    )
                }
                "intake" => {
                    let input = parse::<IntakeInput>(value)?;
                    let units = units(&input.units)?.to_string();
                    (
                        input.company_id,
                        json!({
                            "run_id": input.run_id,
                            "contribution": {
                                "employee_id": input.employee_id,
                                "item_id": input.item_id,
                                "source_key": input.source_key,
                                "evidence": input.evidence,
                                "on_date": date("on_date", &input.on_date)?.to_string(),
                                "units": units,
                                "direction": input.direction,
                            },
                        }),
                    )
                }
                "intake_mapped" => {
                    let input = parse::<MappedInput>(value)?;
                    let units = units(&input.units)?.to_string();
                    (
                        input.company_id,
                        json!({
                            "run_id": input.run_id,
                            "contribution": {
                                "employee_id": input.employee_id,
                                "source_kind": input.source_kind,
                                "mapping_source": input.mapping_source,
                                "source_key": input.source_key,
                                "evidence": input.evidence,
                                "on_date": date("on_date", &input.on_date)?.to_string(),
                                "units": units,
                                "direction": input.direction,
                            },
                        }),
                    )
                }
                "intake_attendance" => {
                    let input = parse::<AllowanceInput>(value)?;
                    let units = units(&input.units)?.to_string();
                    (
                        input.company_id,
                        json!({
                            "run_id": input.run_id,
                            "contribution": {
                                "employee_id": input.employee_id,
                                "mapping_source": input.mapping_source,
                                "source_key": input.source_key,
                                "evidence": input.evidence,
                                "on_date": date("on_date", &input.on_date)?.to_string(),
                                "units": units,
                                "direction": input.direction,
                            },
                        }),
                    )
                }
                _ => return Err(Error::Invalid.into()),
            };
            allow(client, scope, company_id, self.capability).await?;
            let connection = client.sql_client().await?;
            let payroll = facade()?;
            planned["company_id"] = json!(company_id);
            match self.action {
                "freeze" => {
                    let period_id = planned["period_id"].as_i64().ok_or(Error::Invalid)?;
                    let currency = planned["currency"]
                        .as_str()
                        .ok_or(Error::Invalid)?
                        .to_owned();
                    let (country, currencies) = payroll
                        .configuration(connection, scope, company_id)
                        .await
                        .map_err(refusal)?;
                    if country.trim().is_empty() || !currencies.contains(&currency) {
                        return Err(refusal(PayrollError::RunUnavailable));
                    }
                    payroll
                        .places(connection, scope, &currency)
                        .await
                        .map_err(refusal)?;
                    let runs = payroll
                        .runs_on(connection, scope, company_id)
                        .await
                        .map_err(refusal)?;
                    if runs
                        .iter()
                        .any(|r| r.period_id == period_id && r.currency == currency)
                    {
                        return Err(refusal(PayrollError::RunUnavailable));
                    }
                    planned["period"] = json!(payroll
                        .period_on(connection, scope, company_id, period_id)
                        .await
                        .map_err(refusal)?);
                    planned["country"] = json!(country);
                }
                "lock" | "calculate" | "approve" | "reject" | "intake" | "intake_mapped"
                | "intake_attendance" => {
                    let run_id = planned["run_id"].as_i64().ok_or(Error::Invalid)?;
                    let run = payroll
                        .run_on(connection, scope, company_id, run_id)
                        .await
                        .map_err(refusal)?;
                    planned["run"] = run_plan(&run);
                }
                "item" => {
                    let id = planned["classification_id"]
                        .as_i64()
                        .ok_or(Error::Invalid)?;
                    let found: Option<Classification> =
                        store::get(connection, scope, company_id, Kind::Classification, id)
                            .await
                            .map_err(refusal)?;
                    if found.is_none() {
                        return Err(refusal(PayrollError::InvalidItem));
                    }
                }
                "mapping" => {
                    let id = planned["item_id"].as_i64().ok_or(Error::Invalid)?;
                    let found: Option<Item> =
                        store::get(connection, scope, company_id, Kind::Item, id)
                            .await
                            .map_err(refusal)?;
                    if found.is_none() {
                        return Err(refusal(PayrollError::InvalidMapping));
                    }
                }
                "employee_rate" => {
                    let id = planned["item_id"].as_i64().ok_or(Error::Invalid)?;
                    let employee = planned["employee_id"].as_i64().ok_or(Error::Invalid)?;
                    let from = planned["effective_from"]
                        .as_str()
                        .ok_or(Error::Invalid)?
                        .to_owned();
                    let to = planned["effective_to"].as_str().map(str::to_owned);
                    let found: Option<Item> =
                        store::get(connection, scope, company_id, Kind::Item, id)
                            .await
                            .map_err(refusal)?;
                    if found.is_none() {
                        return Err(refusal(PayrollError::InvalidItem));
                    }
                    let existing: Vec<EmployeeRate> =
                        store::list(connection, scope, company_id, Kind::EmployeeRate)
                            .await
                            .map_err(refusal)?;
                    // A superseded open-ended version is allowed; any other overlap is not.
                    if existing.iter().any(|r| {
                        r.employee_id == employee
                            && r.item_id == id
                            && crate::input::overlaps(
                                &from,
                                to.as_deref(),
                                &r.effective_from,
                                r.effective_to.as_deref(),
                            )
                            && !(r.effective_to.is_none()
                                && r.effective_from.as_str() < from.as_str())
                    }) {
                        return Err(refusal(PayrollError::OverlappingVersion));
                    }
                }
                "attendance" => {
                    let id = planned["item_id"].as_i64().ok_or(Error::Invalid)?;
                    let found: Option<Item> =
                        store::get(connection, scope, company_id, Kind::Item, id)
                            .await
                            .map_err(refusal)?;
                    if found.is_none() {
                        return Err(refusal(PayrollError::InvalidAttendanceMapping));
                    }
                }
                _ => {}
            }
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
            let payroll = facade()?;
            match self.action {
                "settings" => {
                    let input = parse::<SettingsInput>(value)?;
                    payroll
                        .put_settings_in(
                            tx,
                            scope,
                            input.company_id,
                            &input.country,
                            &input.currencies,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"company_id": input.company_id}).into())
                }
                "classification" => {
                    let input = parse::<VersionInput>(value)?;
                    let row = payroll
                        .create_classification_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewClassification {
                                code: input.code,
                                name: input.name,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: end_date(&input.effective_to)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "item" => {
                    let input = parse::<ItemInput>(value)?;
                    let row = payroll
                        .create_item_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewItem {
                                code: input.code,
                                name: input.name,
                                classification_id: input.classification_id,
                                currency: input.currency,
                                amount: amount(&input.amount)?,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: end_date(&input.effective_to)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "employee_rate" => {
                    let input = parse::<EmployeeRateInput>(value)?;
                    let row = payroll
                        .create_employee_rate_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewEmployeeRate {
                                employee_id: input.employee_id,
                                item_id: input.item_id,
                                rate: amount(&input.rate)?,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: end_date(&input.effective_to)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "period" => {
                    let input = parse::<PeriodInput>(value)?;
                    let row = payroll
                        .create_period_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewPeriod {
                                code: input.code,
                                starts_on: date("starts_on", &input.starts_on)?,
                                ends_on: date("ends_on", &input.ends_on)?,
                                pay_on: date("pay_on", &input.pay_on)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "mapping" => {
                    let input = parse::<MappingInput>(value)?;
                    let row = payroll
                        .create_mapping_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewMapping {
                                source_kind: input.source_kind,
                                source_key: input.source_key,
                                item_id: input.item_id,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: end_date(&input.effective_to)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "attendance" => {
                    let input = parse::<AttendanceInput>(value)?;
                    let row = payroll
                        .create_attendance_allowance_mapping_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewAttendanceAllowanceMapping {
                                attendance_rule_code: input.attendance_rule_code,
                                item_id: input.item_id,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: end_date(&input.effective_to)?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(row).into())
                }
                "freeze" => {
                    let input = parse::<FreezeInput>(value)?;
                    let row = payroll
                        .freeze_setup_in(
                            tx,
                            scope,
                            input.company_id,
                            input.period_id,
                            &input.currency,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "lock" => {
                    let input = parse::<RunInput>(value)?;
                    let row = payroll
                        .lock_run_in(tx, scope, input.company_id, input.run_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "calculate" => {
                    let input = parse::<RunInput>(value)?;
                    let row = payroll
                        .calculate_in(tx, scope, input.company_id, input.run_id)
                        .await
                        .map_err(refusal)?;
                    let (row, receipt) = saved(row, |row| row.id);
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "approve" | "reject" => {
                    let input = parse::<DecideInput>(value)?;
                    let row = payroll
                        .decide_run_in(
                            tx,
                            scope,
                            input.company_id,
                            input.run_id,
                            if self.action == "approve" {
                                "approved"
                            } else {
                                "rejected"
                            },
                            &input.reason,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": row.outcome});
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "intake" => {
                    let input = parse::<IntakeInput>(value)?;
                    let row = contribution(
                        input.employee_id,
                        input.item_id,
                        input.source_key,
                        input.evidence,
                        &input.on_date,
                        &input.units,
                        input.direction,
                    )?;
                    let applied = payroll
                        .intake_in(tx, scope, input.company_id, input.run_id, &row)
                        .await
                        .map_err(refusal)?;
                    let (row, receipt) = saved(applied, |row| row.id);
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "intake_mapped" => {
                    let input = parse::<MappedInput>(value)?;
                    let row = contribution(
                        input.employee_id,
                        0,
                        input.source_key,
                        input.evidence,
                        &input.on_date,
                        &input.units,
                        input.direction,
                    )?;
                    let applied = payroll
                        .intake_mapped_in(
                            tx,
                            scope,
                            input.company_id,
                            input.run_id,
                            &input.source_kind,
                            &input.mapping_source,
                            &row,
                        )
                        .await
                        .map_err(refusal)?;
                    let (row, receipt) = saved(applied, |row| row.id);
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                "intake_attendance" => {
                    let input = parse::<AllowanceInput>(value)?;
                    let row = contribution(
                        input.employee_id,
                        0,
                        input.source_key,
                        input.evidence,
                        &input.on_date,
                        &input.units,
                        input.direction,
                    )?;
                    let applied = payroll
                        .intake_attendance_in(
                            tx,
                            scope,
                            input.company_id,
                            input.run_id,
                            &input.mapping_source,
                            &row,
                        )
                        .await
                        .map_err(refusal)?;
                    let (row, receipt) = saved(applied, |row| row.id);
                    visible(tx, scope, input.company_id, row, receipt)
                        .await
                        .map(Into::into)
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

struct DocumentWrite {
    kind: &'static str,
}

impl DocumentWrite {
    fn target(&self, value: &Value) -> bilibi_agent_api::Result<(i64, i64, Option<i64>)> {
        if self.kind == "report" {
            let input = parse::<RunInput>(value)?;
            Ok((input.company_id, input.run_id, None))
        } else {
            let input = parse::<PayslipInput>(value)?;
            Ok((input.company_id, input.run_id, Some(input.employee_id)))
        }
    }
}

impl WriteHandler for DocumentWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn prepares(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company_id, run_id, employee_id) = self.target(value)?;
            allow(client, scope, company_id, MANAGE).await?;
            facade()?
                .preview_document(client, scope, company_id, run_id, self.kind, employee_id)
                .await
                .map_err(refusal)?;
            Ok(json!({
                "company_id": company_id,
                "run_id": run_id,
                "kind": self.kind,
                "employee_id": employee_id,
            })
            .into())
        })
    }
    fn prepare<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        value: &'a Value,
        _authority: &'a dyn PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let (company_id, run_id, employee_id) = self.target(value)?;
            let artifact_id = facade()?
                .prepare_document(db, scope, company_id, run_id, self.kind, employee_id)
                .await
                .map_err(refusal)?;
            Ok(Some(json!({ "artifact_id": artifact_id })))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, scope, value, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company_id, run_id, employee_id) = self.target(value)?;
            let artifact_id = prepared
                .and_then(|v| v.get("artifact_id"))
                .and_then(Value::as_str)
                .ok_or(bilibi_agent_api::Error::ChannelNotAllowed)?;
            let doc = facade()?
                .record_document_in(
                    tx,
                    scope,
                    company_id,
                    run_id,
                    self.kind,
                    employee_id,
                    artifact_id,
                )
                .await
                .map_err(refusal)?;
            Ok(json!(doc).into())
        })
    }
}

const DOCUMENT_CHANNELS: Channels = Channels::Only {
    channels: &[Channel::Web, Channel::Api, Channel::Mcp],
    reason: "Generating a payroll PDF reserves an Artifact outside the write transaction before linking provenance.",
};

fn company_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}})
}

macro_rules! payroll_op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident, $step_up:expr) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["payroll"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&PayrollWrite {
                action: $action,
                capability: $cap,
            }),
            channels: Channels::Every,
            step_up: $step_up,
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/payroll.operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            payroll_op!("people.payroll.settings.replace", "Replace payroll settings", "settings", MANAGE, settings_schema, &[]),
            payroll_op!("people.payroll.classification.create", "Add a pay classification", "classification", MANAGE, version_schema, &[]),
            payroll_op!("people.payroll.item.create", "Add a pay item", "item", MANAGE, item_schema, &[]),
            Operation {
                key: "people.payroll.employee_rate.list",
                title: "List employee pay rates",
                summary: "List a company's per-employee pay rates with their items and effective dates.",
                keywords: &["payroll", "employee", "rate", "salary", "history"],
                capability: VIEW,
                input: company_schema,
                output: || json!({"type": "array", "description": "Rate versions in stable id order: {id, employee_id, item_id, rate, effective_from, effective_to}."}),
                handler: Handler::Read(&ListEmployeeRates),
                channels: Channels::Every,
                step_up: &[],
            },
            payroll_op!("people.payroll.employee_rate.create", "Add an employee pay rate", "employee_rate", MANAGE, employee_rate_schema, &[]),
            payroll_op!("people.payroll.period.create", "Add a pay period", "period", MANAGE, period_schema, &[]),
            payroll_op!("people.payroll.mapping.create", "Add a pay-item mapping", "mapping", MANAGE, mapping_schema, &[]),
            payroll_op!("people.payroll.attendance_mapping.create", "Add an attendance pay-item mapping", "attendance", ATTENDANCE_MAPPINGS_MANAGE, attendance_schema, &[]),
            Operation {
                key: "people.payroll.run.list",
                title: "List payroll runs",
                summary: "List a company's frozen payroll runs with their period, currency and lock state.",
                keywords: &["payroll", "run", "list", "period", "setup"],
                capability: VIEW,
                input: company_schema,
                output: || json!({"type": "array", "description": "Runs in stable id order: {run_id, period_id, period_code, starts_on, ends_on, pay_on, country, currency, locked, locked_at}."}),
                handler: Handler::Read(&ListRuns),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.payroll.run.get",
                title: "Read a payroll run",
                summary: "Read one frozen payroll run, its snapshot and lock state.",
                keywords: &["payroll", "run", "read", "detail", "snapshot"],
                capability: VIEW,
                input: run_schema,
                output: || json!({"type": "object", "description": "The run: id, period_id, country, currency, snapshot, locked_at and locked_by_actor_id."}),
                handler: Handler::Read(&GetRun),
                channels: Channels::Every,
                step_up: &[],
            },
            payroll_op!("people.payroll.run.create", "Create a payroll run", "freeze", MANAGE, freeze_schema, &[]),
            payroll_op!("people.payroll.run.freeze", "Freeze a payroll run", "freeze", MANAGE, freeze_schema, &[]),
            payroll_op!("people.payroll.run.lock", "Lock a payroll run", "lock", MANAGE, run_schema, &[crate::STEP_UP_LOCK]),
            payroll_op!("people.payroll.run.calculate", "Calculate a payroll run", "calculate", MANAGE, run_schema, &[]),
            payroll_op!("people.payroll.run.approve", "Approve a payroll run", "approve", APPROVE, decide_schema, &[crate::STEP_UP_APPROVE]),
            payroll_op!("people.payroll.run.reject", "Reject a payroll run", "reject", APPROVE, decide_schema, &[]),
            payroll_op!("people.payroll.run.intake", "Record a payroll contribution", "intake", MANAGE, intake_schema, &[]),
            payroll_op!("people.payroll.run.intake_mapped", "Record a mapped payroll contribution", "intake_mapped", MANAGE, mapped_schema, &[]),
            payroll_op!("people.payroll.run.intake_attendance", "Record an attendance allowance contribution", "intake_attendance", MANAGE, allowance_intake_schema, &[]),
            Operation {
                key: "people.payroll.report.generate",
                title: "Generate a payroll report",
                summary: "Generate a payroll report PDF for an approved payroll run.",
                keywords: &["payroll", "report", "pdf", "document"],
                capability: MANAGE,
                input: run_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&DocumentWrite { kind: "report" }),
                channels: DOCUMENT_CHANNELS,
                step_up: &[],
            },
            Operation {
                key: "people.payroll.payslip.generate",
                title: "Generate a payroll payslip",
                summary: "Generate a payroll payslip PDF for one employee on an approved payroll run.",
                keywords: &["payroll", "payslip", "pdf", "document"],
                capability: MANAGE,
                input: payslip_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&DocumentWrite { kind: "payslip" }),
                channels: DOCUMENT_CHANNELS,
                step_up: &[],
            },
        ],
        guides: &[Guide {
            key: "people.payroll",
            title: "Payroll runs",
            summary: "Set up pay definitions, create a run for a period, record contributions, calculate, get it approved and produce payslips.",
            keywords: &["payroll", "run", "salary", "payslip", "contribution", "calculate", "approve"],
            capability: VIEW,
            body: include_str!("../guide.md"),
        }],
    })
}
