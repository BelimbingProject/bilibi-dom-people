//! Reviewed write for a company's working statuses. The page and AI Connect
//! both call this operation; the commit uses the Workforce facade on the
//! plan's transaction.
use crate::{
    Employment, FieldError, NewEmployment, Workforce, WorkforceError, EMPLOYMENT_MANAGE,
    EMPLOYMENT_VIEW, MODULE, SETTINGS_MANAGE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Workforce>> = OnceLock::new();

pub(super) fn bind(facade: Arc<Workforce>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Workforce operation binding".into(),
        )
    })
}

fn facade() -> bilibi_agent_api::Result<&'static Workforce> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

fn refusal(error: WorkforceError) -> bilibi_agent_api::Error {
    match error {
        WorkforceError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        WorkforceError::NotFound => bilibi_agent_api::Error::NotFound,
        WorkforceError::InvalidStatuses => {
            bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
                "statuses".into(),
                vec!["Choose at least one employee status.".into()],
            )]))
        }
        WorkforceError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        WorkforceError::Failed(error) => error.into(),
        WorkforceError::Invalid(errors) => {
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
            "workforce".into(),
            vec![other.to_string()],
        )])),
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> WorkforceError {
    match error {
        bilibi_agent_api::Error::Forbidden => WorkforceError::Unauthorized,
        bilibi_agent_api::Error::NotFound => WorkforceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => WorkforceError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::NotFound) => WorkforceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            WorkforceError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => WorkforceError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => from_fields(fields),
        _ => WorkforceError::Failed(Error::Internal),
    }
}

fn from_fields(fields: BTreeMap<String, Vec<String>>) -> WorkforceError {
    if fields.len() == 1 && fields.contains_key("statuses") {
        return WorkforceError::InvalidStatuses;
    }
    let sentences = [
        WorkforceError::DuplicateAffiliation,
        WorkforceError::AffiliationMismatch,
        WorkforceError::NotHuman,
        WorkforceError::Stale,
        WorkforceError::NotLinked,
        WorkforceError::InvalidOptions,
        WorkforceError::Unavailable,
        WorkforceError::InvalidCursor,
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
    WorkforceError::Invalid(
        fields
            .into_iter()
            .flat_map(|(field, messages)| {
                let field = field_name(&field);
                messages
                    .into_iter()
                    .map(move |message| FieldError::new(field, message))
            })
            .collect(),
    )
}

fn field_name(field: &str) -> &'static str {
    match field {
        "affiliation_id" => "affiliation_id",
        "department_id" => "department_id",
        "employee_number" => "employee_number",
        "employment_end" => "employment_end",
        "employment_start" => "employment_start",
        "employment_type" => "employment_type",
        "field" => "field",
        "person_id" => "person_id",
        "status" => "status",
        "supervisor_employment_id" => "supervisor_employment_id",
        _ => "workforce",
    }
}

/// Record text stays out of an AI result unless the caller holds employment view.
async fn visible(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    row: &Employment,
) -> Value {
    if !crate::authorization::allowed(tx.sql(), scope, company, EMPLOYMENT_VIEW).await {
        return json!({"id": row.id});
    }
    let mut detail = json!({
        "id": row.id,
        "employee_number": row.employee_number,
        "employment_type": row.employment_type,
        "status": row.status,
        "employment_start": row.employment_start.map(|date| date.to_string()),
        "employment_end": row.employment_end.map(|date| date.to_string()),
        "supervisor_employment_id": row.supervisor_employment_id,
        "version": row.version,
    });
    if crate::authorization::allowed(tx.sql(), scope, company, "admin.company.view").await {
        detail["department_id"] = json!(row.department_id);
    }
    detail
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| {
        bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "workforce".into(),
            vec!["is invalid".into()],
        )]))
    })
}

fn optional_date(
    field: &'static str,
    value: Option<String>,
) -> Result<Option<Date>, WorkforceError> {
    match value {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => text
            .parse::<Date>()
            .map(Some)
            .map_err(|_| WorkforceError::Invalid(vec![FieldError::new(field, "is invalid")])),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    company_id: i64,
    statuses: Vec<String>,
}

fn input(value: &Value) -> bilibi_agent_api::Result<Input> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

struct Replace;
impl WriteHandler for Replace {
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
            let input = input(value)?;
            let connection = client.sql_client().await?;
            crate::authorization::authorize(connection, scope, input.company_id, SETTINGS_MANAGE)
                .await
                .map_err(refusal)?;
            let saved = crate::normalize_statuses(&input.statuses).map_err(refusal)?;
            Ok(json!({"company_id": input.company_id, "statuses": saved}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = input(value)?;
            let saved = facade()?
                .put_working_statuses_in(tx, scope, input.company_id, &input.statuses)
                .await
                .map_err(refusal)?;
            Ok(json!({"company_id": input.company_id, "statuses": saved}).into())
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    company_id: i64,
    person_id: i64,
    affiliation_id: i64,
    #[serde(default)]
    employee_number: Option<String>,
    employment_type: String,
    status: String,
    #[serde(default)]
    employment_start: Option<String>,
    #[serde(default)]
    employment_end: Option<String>,
    #[serde(default)]
    supervisor_employment_id: Option<i64>,
}
impl CreateBody {
    fn employment(&self) -> Result<NewEmployment, WorkforceError> {
        let mut errors = Vec::new();
        let start = match optional_date("employment_start", self.employment_start.clone()) {
            Ok(date) => date,
            Err(WorkforceError::Invalid(found)) => {
                errors.extend(found);
                None
            }
            Err(error) => return Err(error),
        };
        let end = match optional_date("employment_end", self.employment_end.clone()) {
            Ok(date) => date,
            Err(WorkforceError::Invalid(found)) => {
                errors.extend(found);
                None
            }
            Err(error) => return Err(error),
        };
        if !errors.is_empty() {
            return Err(WorkforceError::Invalid(errors));
        }
        let mut new = NewEmployment::new(
            self.person_id,
            self.affiliation_id,
            self.employee_number.clone().unwrap_or_default(),
            self.employment_type.clone(),
            self.status.clone(),
        );
        if self
            .employee_number
            .as_deref()
            .is_none_or(|number| number.trim().is_empty())
        {
            new.employee_number = None;
        }
        new.employment_start = start;
        new.employment_end = end;
        new.supervisor_employment_id = self.supervisor_employment_id;
        Ok(new)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateBody {
    company_id: i64,
    employee_id: i64,
    version: i64,
    field: String,
    value: String,
}

struct CreateEmployment;
impl WriteHandler for CreateEmployment {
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
            let body = parse::<CreateBody>(value)?;
            let connection = client.sql_client().await?;
            crate::authorization::authorize(connection, scope, body.company_id, EMPLOYMENT_MANAGE)
                .await
                .map_err(refusal)?;
            crate::authorization::authorize_workspace_employment(
                connection,
                scope,
                body.company_id,
                false,
                false,
            )
            .await
            .map_err(refusal)?;
            Ok(json!({"company_id": body.company_id}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let body = parse::<CreateBody>(value)?;
            let new = body.employment().map_err(refusal)?;
            let row = facade()?
                .create_employment_in(tx, scope, body.company_id, &new, true)
                .await
                .map_err(refusal)?;
            Ok(visible(tx, scope, body.company_id, &row).await.into())
        })
    }
}

struct UpdateEmployment;
impl WriteHandler for UpdateEmployment {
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
            let body = parse::<UpdateBody>(value)?;
            let connection = client.sql_client().await?;
            crate::authorization::authorize(connection, scope, body.company_id, EMPLOYMENT_MANAGE)
                .await
                .map_err(refusal)?;
            crate::authorization::authorize_workspace_employment(
                connection,
                scope,
                body.company_id,
                true,
                body.field == "department_id",
            )
            .await
            .map_err(refusal)?;
            Ok(json!({"company_id": body.company_id}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let body = parse::<UpdateBody>(value)?;
            let change = crate::employments::field_change(&body.field, &body.value, body.version)
                .map_err(refusal)?;
            let row = facade()?
                .update_employment_in(tx, scope, body.company_id, body.employee_id, &change, true)
                .await
                .map_err(refusal)?;
            Ok(visible(tx, scope, body.company_id, &row).await.into())
        })
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "statuses"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "statuses": {
                "type": "array",
                "items": {"type": "string", "enum": ["pending", "probation", "active", "inactive", "terminated"]}
            }
        }
    })
}

fn output() -> Value {
    json!({"type": "object"})
}
fn employment_create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "person_id", "affiliation_id", "employment_type", "status"],
        "properties": {
            "company_id": {"type": "integer"},
            "person_id": {"type": "integer"},
            "affiliation_id": {"type": "integer"},
            "employee_number": {"type": "string", "nullable": true},
            "employment_type": {"type": "string"},
            "status": {"type": "string"},
            "employment_start": {"type": "string", "nullable": true},
            "employment_end": {"type": "string", "nullable": true},
            "supervisor_employment_id": {"type": "integer", "nullable": true}
        }
    })
}
fn employment_update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "version", "field", "value"],
        "properties": {
            "company_id": {"type": "integer"},
            "employee_id": {"type": "integer"},
            "version": {"type": "integer"},
            "field": {"type": "string"},
            "value": {"type": "string"}
        }
    })
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/workforce.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            Operation {
                key: "people.workforce.working_statuses.replace",
                title: "Replace working statuses",
                summary: "Replace the employment statuses a company counts as working staff.",
                keywords: &["workforce", "working", "status", "employee"],
                capability: SETTINGS_MANAGE,
                input: schema,
                output,
                handler: Handler::SafeWrite(&Replace),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.workforce.employment.create",
                title: "Create employment",
                summary: "Create an employment from a person and their affiliation with the company; the employee number is generated when omitted.",
                keywords: &["workforce", "employment", "employee", "create"],
                capability: EMPLOYMENT_MANAGE,
                input: employment_create_schema,
                output,
                handler: Handler::SafeWrite(&CreateEmployment),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.workforce.employment.update",
                title: "Update employment",
                summary: "Change one employment field at the version the caller read.",
                keywords: &["workforce", "employment", "employee", "update"],
                capability: EMPLOYMENT_MANAGE,
                input: employment_update_schema,
                output,
                handler: Handler::SafeWrite(&UpdateEmployment),
                channels: Channels::Every,
                step_up: &[],
            },
        ],
        guides: &[],
    })
}
