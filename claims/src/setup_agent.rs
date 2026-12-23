//! Reviewed claim setup writes. The setup page and AI Connect both call these.
use crate::{
    setup_commands::Applied, ClaimsError, NewAssignment, NewCategory, NewClaimType, NewPolicy,
    MANAGE, MODULE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{authorization, FieldError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn applied_result<T: serde::Serialize>(applied: Applied<T>) -> Value {
    let (row, changed) = match applied {
        Applied::Wrote(row) => (row, true),
        Applied::Unchanged(row) => (row, false),
    };
    let mut result = json!(row);
    result["changed"] = json!(changed);
    result
}

fn refusal(error: ClaimsError) -> bilibi_agent_api::Error {
    match error {
        ClaimsError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        ClaimsError::NotFound => bilibi_agent_api::Error::NotFound,
        ClaimsError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        ClaimsError::Failed(error) => error.into(),
        ClaimsError::Invalid(errors) => {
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
            "claim".into(),
            vec![other.to_string()],
        )])),
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> ClaimsError {
    match error {
        bilibi_agent_api::Error::Forbidden => ClaimsError::Unauthorized,
        bilibi_agent_api::Error::NotFound => ClaimsError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => ClaimsError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            ClaimsError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => ClaimsError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => {
            for candidate in [
                ClaimsError::CompanyArchived,
                ClaimsError::OverlappingPolicy,
                ClaimsError::RequestsAfterEnd,
                ClaimsError::AlreadyEnded,
                ClaimsError::InvalidCurrencies,
                ClaimsError::CategoryNotFound,
                ClaimsError::ClaimTypeNotFound,
                ClaimsError::EmployeeNotFound,
                ClaimsError::NotFound,
            ] {
                if fields
                    .values()
                    .flatten()
                    .any(|message| *message == candidate.to_string())
                {
                    return candidate;
                }
            }
            ClaimsError::Invalid(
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
        _ => ClaimsError::Failed(Error::Internal),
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
    authorization::authorize(connection, scope, company_id, MANAGE)
        .await
        .map_err(ClaimsError::from)
        .map_err(refusal)?;
    Ok(())
}

fn date(field: &'static str, value: &str) -> bilibi_agent_api::Result<Date> {
    value.parse().map_err(|_| {
        refusal(ClaimsError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

fn money(field: &'static str, value: &str) -> bilibi_agent_api::Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| {
        refusal(ClaimsError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

fn field_name(key: &str) -> &'static str {
    match key {
        "code" => "code",
        "name" => "name",
        "category_id" => "category_id",
        "receipt_requirement" => "receipt_requirement",
        "eligibility" => "eligibility",
        "effective_from" => "effective_from",
        "effective_to" => "effective_to",
        "currency" => "currency",
        "per_claim_limit" => "per_claim_limit",
        "monthly_limit" => "monthly_limit",
        "yearly_limit" => "yearly_limit",
        "receipt_threshold" => "receipt_threshold",
        "amount" => "amount",
        "currencies" => "currencies",
        "claim_type_ids" => "claim_type_ids",
        "employee_ids" => "employee_ids",
        _ => "claim",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrenciesInput {
    company_id: i64,
    currencies: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CategoryInput {
    company_id: i64,
    code: String,
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveInput {
    company_id: i64,
    id: i64,
    active: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimTypeInput {
    company_id: i64,
    category_id: i64,
    code: String,
    name: String,
    receipt_requirement: String,
    #[serde(default)]
    eligibility: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignmentInput {
    company_id: i64,
    code: String,
    name: String,
    effective_from: String,
    #[serde(default)]
    effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MembersInput {
    company_id: i64,
    assignment_id: i64,
    claim_type_ids: Vec<i64>,
    employee_ids: Vec<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyInput {
    company_id: i64,
    claim_type_id: i64,
    effective_from: String,
    #[serde(default)]
    effective_to: Option<String>,
    currency: String,
    #[serde(default)]
    per_claim_limit: Option<String>,
    #[serde(default)]
    monthly_limit: Option<String>,
    #[serde(default)]
    yearly_limit: Option<String>,
    #[serde(default)]
    receipt_threshold: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndInput {
    company_id: i64,
    id: i64,
    effective_to: String,
}

struct SetupWrite(&'static str);
impl WriteHandler for SetupWrite {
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
                "currencies" => {
                    let _: CurrenciesInput = parse(value)?;
                }
                "category" => {
                    let _: CategoryInput = parse(value)?;
                }
                "category_active" | "type_active" => {
                    let _: ActiveInput = parse(value)?;
                }
                "claim_type" => {
                    let _: ClaimTypeInput = parse(value)?;
                }
                "assignment" => {
                    let input: AssignmentInput = parse(value)?;
                    date("effective_from", &input.effective_from)?;
                    if let Some(end) = &input.effective_to {
                        date("effective_to", end)?;
                    }
                }
                "members" => {
                    let _: MembersInput = parse(value)?;
                }
                "policy" => {
                    let input: PolicyInput = parse(value)?;
                    date("effective_from", &input.effective_from)?;
                    if let Some(end) = &input.effective_to {
                        date("effective_to", end)?;
                    }
                    let places = crate::agent::facade()?
                        .places(client.sql_client().await?, scope, &input.currency)
                        .await
                        .map_err(refusal)?;
                    let mut errors = Vec::new();
                    for (field, amount) in [
                        ("per_claim_limit", &input.per_claim_limit),
                        ("monthly_limit", &input.monthly_limit),
                        ("yearly_limit", &input.yearly_limit),
                        ("receipt_threshold", &input.receipt_threshold),
                    ] {
                        if let Some(amount) = amount {
                            let amount = money(field, amount)?;
                            if let Some(places) = places {
                                crate::money::validate_amount(
                                    &mut errors,
                                    field,
                                    Some(amount),
                                    crate::money::Min::Zero,
                                    places,
                                );
                            }
                        }
                    }
                    if !errors.is_empty() {
                        return Err(refusal(ClaimsError::Invalid(errors)));
                    }
                }
                "end_policy" | "end_assignment" => {
                    let input: EndInput = parse(value)?;
                    date("effective_to", &input.effective_to)?;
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
            let claims = crate::agent::facade()?;
            match self.0 {
                "currencies" => {
                    let input: CurrenciesInput = parse(value)?;
                    let saved = claims
                        .put_currencies_in(tx, scope, input.company_id, &input.currencies)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"currencies": saved}).into())
                }
                "category" => {
                    let input: CategoryInput = parse(value)?;
                    let category = claims
                        .create_category_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewCategory {
                                code: input.code,
                                name: input.name,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(category).into())
                }
                "category_active" => {
                    let input: ActiveInput = parse(value)?;
                    let applied = claims
                        .set_category_active_in(tx, scope, input.company_id, input.id, input.active)
                        .await
                        .map_err(refusal)?;
                    Ok(applied_result(applied).into())
                }
                "claim_type" => {
                    let input: ClaimTypeInput = parse(value)?;
                    let claim_type = claims
                        .create_claim_type_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewClaimType {
                                category_id: input.category_id,
                                code: input.code,
                                name: input.name,
                                receipt_requirement: input.receipt_requirement,
                                eligibility: input.eligibility,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(claim_type).into())
                }
                "type_active" => {
                    let input: ActiveInput = parse(value)?;
                    let applied = claims
                        .set_claim_type_active_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            input.active,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(applied_result(applied).into())
                }
                "assignment" => {
                    let input: AssignmentInput = parse(value)?;
                    let assignment = claims
                        .create_assignment_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewAssignment {
                                code: input.code,
                                name: input.name,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: input
                                    .effective_to
                                    .as_deref()
                                    .map(|end| date("effective_to", end))
                                    .transpose()?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(assignment).into())
                }
                "members" => {
                    let input: MembersInput = parse(value)?;
                    let applied = claims
                        .set_assignment_members_in(
                            tx,
                            scope,
                            input.company_id,
                            input.assignment_id,
                            &input.claim_type_ids,
                            &input.employee_ids,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(applied_result(applied).into())
                }
                "policy" => {
                    let input: PolicyInput = parse(value)?;
                    let policy = claims
                        .create_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewPolicy {
                                claim_type_id: input.claim_type_id,
                                effective_from: date("effective_from", &input.effective_from)?,
                                effective_to: input
                                    .effective_to
                                    .as_deref()
                                    .map(|end| date("effective_to", end))
                                    .transpose()?,
                                currency: input.currency,
                                per_claim_limit: input
                                    .per_claim_limit
                                    .as_deref()
                                    .map(|amount| money("per_claim_limit", amount))
                                    .transpose()?,
                                monthly_limit: input
                                    .monthly_limit
                                    .as_deref()
                                    .map(|amount| money("monthly_limit", amount))
                                    .transpose()?,
                                yearly_limit: input
                                    .yearly_limit
                                    .as_deref()
                                    .map(|amount| money("yearly_limit", amount))
                                    .transpose()?,
                                receipt_threshold: input
                                    .receipt_threshold
                                    .as_deref()
                                    .map(|amount| money("receipt_threshold", amount))
                                    .transpose()?,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(policy).into())
                }
                "end_policy" => {
                    let input: EndInput = parse(value)?;
                    let policy = claims
                        .end_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            date("effective_to", &input.effective_to)?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(policy).into())
                }
                "end_assignment" => {
                    let input: EndInput = parse(value)?;
                    let assignment = claims
                        .end_assignment_in(
                            tx,
                            scope,
                            input.company_id,
                            input.id,
                            date("effective_to", &input.effective_to)?,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(assignment).into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn currencies_schema() -> Value {
    json!({"type":"object","required":["company_id","currencies"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "currencies":{"type":"array","items":{"type":"string","maxLength":3}}
    }})
}
fn category_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "name":{"type":"string","maxLength":120}
    }})
}
fn active_schema() -> Value {
    json!({"type":"object","required":["company_id","id","active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "id":{"type":"integer","minimum":1},
        "active":{"type":"boolean"}
    }})
}
fn claim_type_schema() -> Value {
    json!({"type":"object","required":["company_id","category_id","code","name","receipt_requirement"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "category_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "name":{"type":"string","maxLength":120},
        "receipt_requirement":{"type":"string","enum":["always","above_threshold","never"]},
        "eligibility":{"type":"string","enum":["all_employees","assigned_only"]}
    }})
}
fn assignment_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "name":{"type":"string","maxLength":120},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
fn members_schema() -> Value {
    let ids = json!({"type":"array","items":{"type":"integer","minimum":1}});
    json!({"type":"object","required":["company_id","assignment_id","claim_type_ids","employee_ids"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "assignment_id":{"type":"integer","minimum":1},
        "claim_type_ids":ids,
        "employee_ids":ids
    }})
}
fn policy_schema() -> Value {
    json!({"type":"object","required":["company_id","claim_type_id","effective_from","currency"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "claim_type_id":{"type":"integer","minimum":1},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"},
        "currency":{"type":"string","maxLength":3},
        "per_claim_limit":{"type":"string","maxLength":16},
        "monthly_limit":{"type":"string","maxLength":16},
        "yearly_limit":{"type":"string","maxLength":16},
        "receipt_threshold":{"type":"string","maxLength":16}
    }})
}
fn end_schema() -> Value {
    json!({"type":"object","required":["company_id","id","effective_to"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "id":{"type":"integer","minimum":1},
        "effective_to":{"type":"string","format":"date"}
    }})
}

macro_rules! setup_op {
    ($key:literal, $title:literal, $action:literal, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["claim", "setup"],
            capability: MANAGE,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&SetupWrite($action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/claims.setup_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            setup_op!("people.claims.currencies.replace", "Replace claim currencies", "currencies", currencies_schema),
            setup_op!("people.claims.category.create", "Add a claim category", "category", category_schema),
            setup_op!("people.claims.category.active", "Set a claim category active", "category_active", active_schema),
            setup_op!("people.claims.claim_type.create", "Add a claim type", "claim_type", claim_type_schema),
            setup_op!("people.claims.claim_type.active", "Set a claim type active", "type_active", active_schema),
            setup_op!("people.claims.assignment.create", "Add a claim assignment", "assignment", assignment_schema),
            setup_op!("people.claims.assignment.members.replace", "Replace claim assignment members", "members", members_schema),
            setup_op!("people.claims.policy.create", "Add a claim policy", "policy", policy_schema),
            setup_op!("people.claims.policy.end", "End a claim policy", "end_policy", end_schema),
            setup_op!("people.claims.assignment.end", "End a claim assignment", "end_assignment", end_schema),
        ],
        guides: &[],
    })
}
