//! Reviewed writes for working statuses and employments. Pages and AI Connect
//! share these operations; commits run through the Workforce facade on the
//! plan's transaction.
mod employment;
mod reads;

use crate::{
    Employment, FieldError, Workforce, WorkforceError, EMPLOYEE_STATUSES, EMPLOYMENT_MANAGE,
    EMPLOYMENT_VIEW, MODULE, SETTINGS_MANAGE,
};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use employment::{CreateEmployment, UpdateEmployment};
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

pub(crate) fn facade() -> bilibi_agent_api::Result<&'static Workforce> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

pub(crate) fn refusal(error: WorkforceError) -> bilibi_agent_api::Error {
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
pub(crate) async fn visible(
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
        "company_id": row.platform_company_id,
        "person_id": row.person_id,
        "affiliation_id": row.affiliation_id,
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

pub(crate) fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| {
        bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "workforce".into(),
            vec!["is invalid".into()],
        )]))
    })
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

fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "statuses"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "statuses": {
                "type": "array",
                "items": {"type": "string", "enum": EMPLOYEE_STATUSES}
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
        "required": ["company_id", "employment_type", "status"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "person_id": {
                "type": "integer",
                "minimum": 1,
                "nullable": true,
                "description": "Person ID, or {\"$ref\":\"N.id\"} from an earlier core.affiliation.contact.create or core.person.create step. When affiliation_id is omitted, Workforce resolves the person's linked affiliation at this company."
            },
            "affiliation_id": {
                "type": "integer",
                "minimum": 1,
                "nullable": true,
                "description": "Optional affiliation ID at this company, or {\"$ref\":\"N.id\"} from an earlier core.affiliation.create step. Omit when person_id has a single available linked affiliation at this company."
            },
            "employee_number": {
                "type": "string",
                "maxLength": 255,
                "nullable": true,
                "description": "Optional company-unique employee number. Generated as E-NNNNNN when omitted."
            },
            "employment_type": {
                "type": "string",
                "maxLength": 255,
                "description": "Active employment_type code for the company (check with people.reference_data.entry.list or create one with people.reference_data.entry.create)."
            },
            "status": {"type": "string", "enum": EMPLOYEE_STATUSES},
            "employment_start": {"type": "string", "format": "date", "nullable": true},
            "employment_end": {"type": "string", "format": "date", "nullable": true},
            "supervisor_employment_id": {
                "type": "integer",
                "minimum": 1,
                "nullable": true,
                "description": "Optional working supervisor employment ID, or {\"$ref\":\"N.id\"} from an earlier people.workforce.employment.create step."
            }
        }
    })
}

fn employment_update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "version", "field", "value"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "employee_id": {"type": "integer", "minimum": 1, "description": "From people.employee_workspace.employee.list."},
            "version": {"type": "integer", "description": "employment.version in people.employee_workspace.employee.get."},
            "field": {"type": "string"},
            "value": {"type": "string"}
        }
    })
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/workforce.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            reads::SETTINGS,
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
                summary: "Create an employment for a person affiliated with the company; resolves affiliation_id from person_id when omitted and generates employee_number when omitted.",
                keywords: &["workforce", "employment", "employee", "create", "hire a new employee", "onboard new staff", "someone joins the company"],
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
        guides: &[Guide {
            key: "people.workforce.employment",
            title: "Create and update employments",
            summary: "Check or create employment types, chain contact and employment creation in one plan via $ref, and update employment fields.",
            keywords: &["workforce", "employment", "employee", "employment_type", "affiliation", "contact"],
            capability: EMPLOYMENT_MANAGE,
            body: include_str!("../../employment-guide.md"),
        }],
    })
}
