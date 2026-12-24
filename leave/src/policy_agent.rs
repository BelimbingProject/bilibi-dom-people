//! Reviewed leave-policy writes. The policies page and AI Connect both call
//! these operations; each commit rechecks the capability on the plan's transaction.
use crate::{
    policy_commands::Applied, LeaveError, NewLeaveType, NewPolicy, RequestRules, MODULE,
    POLICIES_MANAGE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn refusal(error: LeaveError) -> bilibi_agent_api::Error {
    match error {
        LeaveError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        LeaveError::NotFound => bilibi_agent_api::Error::NotFound,
        LeaveError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        LeaveError::Failed(error) => error.into(),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            kind(&other).into(),
            vec![other.to_string()],
        )])),
    }
}

fn kind(error: &LeaveError) -> &'static str {
    match error {
        LeaveError::YearInUse => "year_in_use",
        LeaveError::NotAfterLatest => "not_after_latest",
        LeaveError::GrantedAfterEffectiveDate => "granted_after",
        LeaveError::InvalidRules => "invalid_rules",
        LeaveError::InvalidRequestRules => "invalid_request_rules",
        LeaveError::InvalidStatus => "invalid_status",
        LeaveError::InvalidPolicy => "invalid_policy",
        LeaveError::InvalidYear => "invalid_year",
        LeaveError::InvalidCarryForward => "invalid_carry_forward",
        LeaveError::Invalid(_) => "invalid_type",
        _ => "policy",
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> LeaveError {
    match error {
        bilibi_agent_api::Error::Forbidden => LeaveError::Unauthorized,
        bilibi_agent_api::Error::NotFound => LeaveError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => LeaveError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            LeaveError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => LeaveError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => {
            match fields.keys().next().map(String::as_str) {
                Some("year_in_use") => LeaveError::YearInUse,
                Some("not_after_latest") => LeaveError::NotAfterLatest,
                Some("granted_after") => LeaveError::GrantedAfterEffectiveDate,
                Some("invalid_rules") => LeaveError::InvalidRules,
                Some("invalid_request_rules") => LeaveError::InvalidRequestRules,
                Some("invalid_status") => LeaveError::InvalidStatus,
                Some("invalid_year") => LeaveError::InvalidYear,
                Some("invalid_carry_forward") => LeaveError::InvalidCarryForward,
                Some("invalid_policy") => LeaveError::InvalidPolicy,
                Some("invalid_type") => LeaveError::Invalid(vec![]),
                _ => LeaveError::InvalidPolicy,
            }
        }
        _ => LeaveError::Failed(Error::Internal),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

async fn allow(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> bilibi_agent_api::Result<()> {
    let connection = client.sql_client().await?;
    authorization::authorize(connection, scope, company_id, POLICIES_MANAGE)
        .await
        .map_err(LeaveError::from)
        .map_err(refusal)?;
    Ok(())
}

fn decimal(value: &str) -> bilibi_agent_api::Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| refusal(LeaveError::InvalidPolicy))
}

fn date(value: &str) -> bilibi_agent_api::Result<Date> {
    value
        .parse()
        .map_err(|_| refusal(LeaveError::InvalidPolicy))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct YearInput {
    company_id: i64,
    year_start_month: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesInput {
    company_id: i64,
    working_weekdays: Vec<i32>,
    backdate_days: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeInput {
    company_id: i64,
    code: String,
    name: String,
    unit: String,
    paid: bool,
    balance_required: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionInput {
    company_id: i64,
    leave_type_id: i64,
    effective_from: String,
    entitlement: String,
    #[serde(default)]
    carry_forward_cap: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantInput {
    company_id: i64,
    leave_year: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CarryInput {
    company_id: i64,
    from_year: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusInput {
    company_id: i64,
    type_id: i64,
    status: String,
}

struct PolicyWrite(&'static str);
impl WriteHandler for PolicyWrite {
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
            let company_id = value
                .get("company_id")
                .and_then(Value::as_i64)
                .ok_or(Error::Invalid)?;
            allow(client, scope, company_id).await?;
            match self.0 {
                "year" => {
                    let input: YearInput = parse(value)?;
                    if !(1..=12).contains(&input.year_start_month) {
                        return Err(refusal(LeaveError::InvalidRules));
                    }
                }
                "rules" => {
                    let input: RulesInput = parse(value)?;
                    if input.working_weekdays.is_empty()
                        || !input
                            .working_weekdays
                            .iter()
                            .all(|day| (1..=7).contains(day))
                        || !(0..=366).contains(&input.backdate_days)
                    {
                        return Err(refusal(LeaveError::InvalidRequestRules));
                    }
                }
                "type" => {
                    let _: TypeInput = parse(value)?;
                }
                "version" => {
                    let input: VersionInput = parse(value)?;
                    date(&input.effective_from)?;
                    decimal(&input.entitlement)?;
                    if let Some(cap) = &input.carry_forward_cap {
                        decimal(cap)?;
                    }
                }
                "grant" => {
                    let input: GrantInput = parse(value)?;
                    if !crate::GRANT_YEARS.contains(&input.leave_year) {
                        return Err(refusal(LeaveError::InvalidYear));
                    }
                }
                "carry" => {
                    let input: CarryInput = parse(value)?;
                    if input.company_id <= 0 || !(1900..=9997).contains(&input.from_year) {
                        return Err(refusal(LeaveError::InvalidCarryForward));
                    }
                }
                "status" => {
                    let input: StatusInput = parse(value)?;
                    if !crate::TYPE_STATUSES.contains(&input.status.as_str()) {
                        return Err(refusal(LeaveError::InvalidStatus));
                    }
                }
                _ => return Err(Error::Invalid.into()),
            }
            Ok(json!({"company_id": company_id}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let leave = crate::agent::facade()?;
            match self.0 {
                "year" => {
                    let input: YearInput = parse(value)?;
                    let applied = leave
                        .put_rules_in(tx, scope, input.company_id, input.year_start_month)
                        .await
                        .map_err(refusal)?;
                    let (rules, changed) = match applied {
                        Applied::Wrote(rules) => (rules, true),
                        Applied::Unchanged(rules) => (rules, false),
                    };
                    Ok(
                        json!({"year_start_month": rules.year_start_month, "changed": changed})
                            .into(),
                    )
                }
                "rules" => {
                    let input: RulesInput = parse(value)?;
                    let saved = leave
                        .put_request_rules_in(
                            tx,
                            scope,
                            input.company_id,
                            &RequestRules {
                                working_weekdays: input.working_weekdays,
                                backdate_days: input.backdate_days,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(saved).into())
                }
                "type" => {
                    let input: TypeInput = parse(value)?;
                    let leave_type = leave
                        .create_type_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewLeaveType {
                                code: input.code,
                                name: input.name,
                                unit: input.unit,
                                paid: input.paid,
                                balance_required: input.balance_required,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(leave_type).into())
                }
                "version" => {
                    let input: VersionInput = parse(value)?;
                    let policy = leave
                        .add_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            input.leave_type_id,
                            &NewPolicy {
                                effective_from: date(&input.effective_from)?,
                                entitlement: decimal(&input.entitlement)?,
                                carry_forward_cap: input
                                    .carry_forward_cap
                                    .as_deref()
                                    .map(decimal)
                                    .transpose()?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(policy).into())
                }
                "grant" => {
                    let input: GrantInput = parse(value)?;
                    let applied = leave
                        .grant_entitlements_in(tx, scope, input.company_id, input.leave_year)
                        .await
                        .map_err(refusal)?;
                    let (counts, changed) = match applied {
                        Applied::Wrote(counts) => (counts, true),
                        Applied::Unchanged(counts) => (counts, false),
                    };
                    Ok(json!({
                        "granted": counts.granted,
                        "existing": counts.existing,
                        "closed": counts.closed,
                        "changed": changed
                    })
                    .into())
                }
                "carry" => {
                    let input: CarryInput = parse(value)?;
                    let job = leave
                        .enqueue_carry_forward_in(tx, scope, input.company_id, input.from_year)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"job_id": job.id()}).into())
                }
                "status" => {
                    let input: StatusInput = parse(value)?;
                    let leave_type = leave
                        .set_type_status_in(
                            tx,
                            scope,
                            input.company_id,
                            input.type_id,
                            &input.status,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(leave_type).into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn year_schema() -> Value {
    json!({"type":"object","required":["company_id","year_start_month"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "year_start_month":{"type":"integer","minimum":1,"maximum":12}
    }})
}
fn rules_schema() -> Value {
    json!({"type":"object","required":["company_id","working_weekdays","backdate_days"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "working_weekdays":{"type":"array","items":{"type":"integer","minimum":1,"maximum":7}},
        "backdate_days":{"type":"integer","minimum":0,"maximum":366}
    }})
}
fn type_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name","unit","paid","balance_required"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":40},
        "name":{"type":"string","maxLength":120},
        "unit":{"type":"string","enum":["day","hour"]},
        "paid":{"type":"boolean"},
        "balance_required":{"type":"boolean"}
    }})
}
fn version_schema() -> Value {
    json!({"type":"object","required":["company_id","leave_type_id","effective_from","entitlement"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "leave_type_id":{"type":"integer","minimum":1,"description":"From types in people.leave.policy.get."},
        "effective_from":{"type":"string","format":"date"},
        "entitlement":{"type":"string","maxLength":16},
        "carry_forward_cap":{"type":"string","maxLength":16}
    }})
}
fn grant_schema() -> Value {
    json!({"type":"object","required":["company_id","leave_year"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "leave_year":{"type":"integer","minimum":1900,"maximum":9998}
    }})
}
fn carry_schema() -> Value {
    json!({"type":"object","required":["company_id","from_year"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "from_year":{"type":"integer","minimum":1900,"maximum":9997}
    }})
}
fn status_schema() -> Value {
    json!({"type":"object","required":["company_id","type_id","status"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "type_id":{"type":"integer","minimum":1,"description":"From types in people.leave.policy.get."},
        "status":{"type":"string","enum":["active","archived"]}
    }})
}

macro_rules! policy_op {
    ($key:literal, $title:literal, $action:literal, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["leave", "policy"],
            capability: POLICIES_MANAGE,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&PolicyWrite($action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/leave.policy_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::POLICY,
            policy_op!("people.leave.policy.year.replace", "Replace the leave year start month", "year", year_schema),
            policy_op!("people.leave.policy.request_rules.replace", "Replace leave request rules", "rules", rules_schema),
            policy_op!("people.leave.policy.type.create", "Add a leave type", "type", type_schema),
            policy_op!("people.leave.policy.version.add", "Add a leave policy version", "version", version_schema),
            policy_op!("people.leave.policy.entitlements.grant", "Grant leave entitlements", "grant", grant_schema),
            policy_op!("people.leave.policy.carry_forward.enqueue", "Queue leave carry-forward", "carry", carry_schema),
            policy_op!("people.leave.policy.type.status", "Change a leave type's status", "status", status_schema),
        ],
        guides: &[],
    })
}
