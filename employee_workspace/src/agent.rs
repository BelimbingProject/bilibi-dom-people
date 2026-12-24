//! Reviewed employee-workspace writes. The page and AI Connect both call these
//! operations. The commit runs the facade on the plan's transaction.
use crate::{
    EmployeeWorkspace, NewChangeRequest, NewSavedView, WorkspaceError, MANAGE, MODULE, REVIEW, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{FieldError, WorkforceError};
use bilibi_tenancy::Scope;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<EmployeeWorkspace>> = OnceLock::new();

pub(super) fn bind(facade: Arc<EmployeeWorkspace>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Employee Workspace operation binding".into(),
        )
    })
}

pub(super) fn facade() -> bilibi_agent_api::Result<&'static EmployeeWorkspace> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

pub(super) fn refusal(error: WorkspaceError) -> bilibi_agent_api::Error {
    match error {
        WorkspaceError::Workforce(WorkforceError::Unauthorized) => {
            bilibi_agent_api::Error::Forbidden
        }
        WorkspaceError::Workforce(WorkforceError::NotFound) => bilibi_agent_api::Error::NotFound,
        WorkspaceError::Workforce(WorkforceError::CompanyArchived) => {
            bilibi_agent_api::Error::Backend(Error::Conflict)
        }
        WorkspaceError::Workforce(WorkforceError::Failed(error)) => error.into(),
        WorkspaceError::Workforce(WorkforceError::Invalid(errors)) => fields(errors),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "employee".into(),
            vec![other.to_string()],
        )])),
    }
}

fn fields(errors: Vec<FieldError>) -> bilibi_agent_api::Error {
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for error in errors {
        fields
            .entry(error.field.to_owned())
            .or_default()
            .push(error.message);
    }
    bilibi_agent_api::Error::InvalidInput(fields)
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> WorkspaceError {
    match error {
        bilibi_agent_api::Error::Forbidden => WorkforceError::Unauthorized.into(),
        bilibi_agent_api::Error::NotFound => WorkforceError::NotFound.into(),
        bilibi_agent_api::Error::Backend(Error::Conflict) => WorkforceError::CompanyArchived.into(),
        bilibi_agent_api::Error::Backend(Error::NotFound) => WorkforceError::NotFound.into(),
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            WorkforceError::Unauthorized.into()
        }
        bilibi_agent_api::Error::Backend(error) => WorkforceError::Failed(error).into(),
        bilibi_agent_api::Error::InvalidInput(fields) => from_fields(fields),
        _ => WorkforceError::Failed(Error::Internal).into(),
    }
}

fn from_fields(fields: BTreeMap<String, Vec<String>>) -> WorkspaceError {
    let sentences = [
        WorkspaceError::AlreadyReviewed,
        WorkspaceError::InvalidReview,
        WorkspaceError::Stale,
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
    if fields
        .values()
        .flatten()
        .any(|message| *message == WorkforceError::Stale.to_string())
    {
        return WorkforceError::Stale.into();
    }
    WorkspaceError::Workforce(WorkforceError::Invalid(
        fields
            .into_iter()
            .flat_map(|(field, messages)| {
                let field = field_name(&field);
                messages
                    .into_iter()
                    .map(move |message| FieldError::new(field, message))
            })
            .collect(),
    ))
}

fn field_name(field: &str) -> &'static str {
    match field {
        "field" => "field",
        "name" => "name",
        "notes" => "notes",
        "proposed_value" => "proposed_value",
        "reason" => "reason",
        "search" => "search",
        "status" => "status",
        "work_arrangement" => "work_arrangement",
        "work_location" => "work_location",
        _ => "employee",
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| {
        bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "employee".into(),
            vec!["is invalid".into()],
        )]))
    })
}

async fn shown(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    row: impl serde::Serialize,
) -> Value {
    if bilibi_people_workforce::authorization::allowed(tx.sql(), scope, company, VIEW).await {
        json!(row)
    } else {
        json!({"id": id})
    }
}

async fn company_only(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> bilibi_agent_api::Result<Value> {
    let connection = client.sql_client().await?;
    crate::authorize_write(connection, scope, company, capability)
        .await
        .map_err(refusal)?;
    Ok(json!({"company_id": company}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldBody {
    company_id: i64,
    employee_id: i64,
    version: i64,
    field: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestBody {
    company_id: i64,
    employee_id: i64,
    field: String,
    proposed_value: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewBody {
    company_id: i64,
    employee_id: i64,
    request_id: i64,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewBody {
    company_id: i64,
    name: String,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteBody {
    company_id: i64,
    id: i64,
}

#[derive(Clone, Copy)]
enum Action {
    Profile,
    Access,
    Request,
    Review,
    SaveView,
    DeleteView,
}
impl Action {
    fn capability(self) -> &'static str {
        match self {
            Action::Review => REVIEW,
            Action::SaveView | Action::DeleteView => VIEW,
            _ => MANAGE,
        }
    }
}

struct WorkspaceWrite(Action);
impl WriteHandler for WorkspaceWrite {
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
            let company = value
                .get("company_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
                        "company_id".into(),
                        vec!["is invalid".into()],
                    )]))
                })?;
            company_only(client, scope, company, self.0.capability())
                .await
                .map(Into::into)
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = facade()?;
            let result = match self.0 {
                Action::Profile => {
                    let body = parse::<FieldBody>(value)?;
                    let row = owner
                        .update_work_profile_in(
                            tx,
                            scope,
                            body.company_id,
                            body.employee_id,
                            body.version,
                            &body.field,
                            &body.value,
                        )
                        .await
                        .map_err(refusal)?;
                    shown(tx, scope, body.company_id, body.employee_id, row).await
                }
                Action::Access => {
                    let body = parse::<FieldBody>(value)?;
                    let row = owner
                        .update_access_in(
                            tx,
                            scope,
                            body.company_id,
                            body.employee_id,
                            body.version,
                            &body.field,
                            &body.value,
                        )
                        .await
                        .map_err(refusal)?;
                    shown(tx, scope, body.company_id, body.employee_id, row).await
                }
                Action::Request => {
                    let body = parse::<RequestBody>(value)?;
                    let request = NewChangeRequest {
                        field: body.field,
                        proposed_value: body.proposed_value,
                        reason: body.reason,
                    };
                    let row = owner
                        .request_change_in(tx, scope, body.company_id, body.employee_id, &request)
                        .await
                        .map_err(refusal)?;
                    shown(tx, scope, body.company_id, row.id, row).await
                }
                Action::Review => {
                    let body = parse::<ReviewBody>(value)?;
                    let row = owner
                        .review_change_in(
                            tx,
                            scope,
                            body.company_id,
                            body.employee_id,
                            body.request_id,
                            &body.status,
                        )
                        .await
                        .map_err(refusal)?;
                    shown(tx, scope, body.company_id, row.id, row).await
                }
                Action::SaveView => {
                    let body = parse::<ViewBody>(value)?;
                    let view = NewSavedView {
                        name: body.name,
                        search: body.search,
                        status: body.status,
                    };
                    let row = owner
                        .save_view_in(tx, scope, body.company_id, &view)
                        .await
                        .map_err(refusal)?;
                    shown(tx, scope, body.company_id, row.id, row).await
                }
                Action::DeleteView => {
                    let body = parse::<DeleteBody>(value)?;
                    owner
                        .delete_view_in(tx, scope, body.company_id, body.id)
                        .await
                        .map_err(refusal)?;
                    json!({"id": body.id})
                }
            };
            Ok(result.into())
        })
    }
}

fn output() -> Value {
    json!({"type": "object"})
}
fn field_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "version", "field", "value"],
        "properties": {
            "company_id": {"type": "integer"},
            "employee_id": {"type": "integer"},
            "version": {"type": "integer", "description": "The version of this part in people.employee_workspace.employee.get."},
            "field": {"type": "string"},
            "value": {"type": "string"}
        }
    })
}
fn request_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "field", "proposed_value"],
        "properties": {
            "company_id": {"type": "integer"},
            "employee_id": {"type": "integer"},
            "field": {"type": "string"},
            "proposed_value": {"type": "string"},
            "reason": {"type": "string", "nullable": true}
        }
    })
}
fn review_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "employee_id", "request_id", "status"],
        "properties": {
            "company_id": {"type": "integer"},
            "employee_id": {"type": "integer"},
            "request_id": {"type": "integer", "description": "From change_requests in people.employee_workspace.employee.get."},
            "status": {"type": "string"}
        }
    })
}
fn view_schema() -> Value {
    let statuses: Vec<_> = std::iter::once("")
        .chain(bilibi_people_workforce::EMPLOYEE_STATUSES)
        .collect();
    json!({
        "type": "object",
        "required": ["company_id", "name"],
        "properties": {
            "company_id": {"type": "integer"},
            "name": {"type": "string"},
            "search": {"type": "string", "nullable": true},
            "status": {"type": "string", "enum": statuses, "nullable": true}
        }
    })
}
fn delete_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id"],
        "properties": {
            "company_id": {"type": "integer"},
            "id": {"type": "integer"}
        }
    })
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/employee_workspace.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::LIST,
            crate::agent_reads::GET,
            crate::agent_reads::VIEWS,
            Operation {
                key: "people.employee_workspace.profile.update",
                title: "Update work profile",
                summary: "Change one work-profile field at the version the caller read.",
                keywords: &["employee", "profile", "location", "notes"],
                capability: MANAGE,
                input: field_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::Profile)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.employee_workspace.access.update",
                title: "Update portal access",
                summary: "Change portal eligibility or its reason at the version the caller read.",
                keywords: &["employee", "portal", "access"],
                capability: MANAGE,
                input: field_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::Access)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.employee_workspace.change.request",
                title: "Request a profile change",
                summary: "Record a proposal to change an identity fact. Approval does not edit Core.",
                keywords: &["employee", "change", "request"],
                capability: MANAGE,
                input: request_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::Request)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.employee_workspace.change.review",
                title: "Review a profile change",
                summary: "Approve or reject one pending profile-change request.",
                keywords: &["employee", "change", "review"],
                capability: REVIEW,
                input: review_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::Review)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.employee_workspace.view.save",
                title: "Save an employee view",
                summary: "Save the signed-in account's employee-list search and status.",
                keywords: &["employee", "view", "search"],
                capability: VIEW,
                input: view_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::SaveView)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.employee_workspace.view.delete",
                title: "Delete an employee view",
                summary: "Delete one saved employee-list view owned by the signed-in account.",
                keywords: &["employee", "view", "delete"],
                capability: VIEW,
                input: delete_schema,
                output,
                handler: Handler::SafeWrite(&WorkspaceWrite(Action::DeleteView)),
                channels: Channels::Every,
                step_up: &[],
            },
        ],
        guides: &[],
    })
}
