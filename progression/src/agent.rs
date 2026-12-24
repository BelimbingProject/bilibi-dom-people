//! Reviewed writes for progression policy drafts and publication.
//! The page and AI Connect both call these operations.
use crate::{
    DraftInput, PerformanceRule, ProfilePin, Progression, ProgressionError, MODULE, POLICY_MANAGE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Progression>> = OnceLock::new();

pub(super) fn bind(facade: Arc<Progression>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Progression operation binding".into(),
        )
    })
}

pub(super) fn facade() -> bilibi_agent_api::Result<&'static Progression> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

pub(super) fn refusal(error: ProgressionError) -> bilibi_agent_api::Error {
    match error {
        ProgressionError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        ProgressionError::NotFound => bilibi_agent_api::Error::NotFound,
        ProgressionError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        ProgressionError::Failed(error) => error.into(),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            kind(&other).into(),
            vec![other.to_string()],
        )])),
    }
}

fn kind(error: &ProgressionError) -> &'static str {
    match error {
        ProgressionError::InvalidPolicy => "invalid_policy",
        ProgressionError::InvalidRules => "invalid_rules",
        ProgressionError::ProfileUnavailable => "profile_unavailable",
        ProgressionError::VersionOrder => "version_order",
        ProgressionError::EffectiveOrder => "effective_order",
        ProgressionError::InvariantRefused => "invariant_refused",
        ProgressionError::AlreadyPublished => "already_published",
        ProgressionError::ImpersonationRefused => "impersonation_refused",
        ProgressionError::EmployeeUnavailable => "employee_unavailable",
        ProgressionError::NoPublishedPolicy => "no_published_policy",
        ProgressionError::InvalidOptions => "invalid_options",
        ProgressionError::NotCurrent(_) => "not_current",
        ProgressionError::Skills(_) => "skills",
        ProgressionError::Performance(_) => "performance",
        ProgressionError::Unauthorized
        | ProgressionError::NotFound
        | ProgressionError::CompanyArchived
        | ProgressionError::Failed(_) => "policy",
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> ProgressionError {
    match error {
        bilibi_agent_api::Error::Forbidden => ProgressionError::Unauthorized,
        bilibi_agent_api::Error::NotFound => ProgressionError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => ProgressionError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            ProgressionError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => ProgressionError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => {
            let key = fields.keys().next().map(String::as_str).unwrap_or("");
            match key {
                "invalid_policy" => ProgressionError::InvalidPolicy,
                "invalid_rules" => ProgressionError::InvalidRules,
                "profile_unavailable" => ProgressionError::ProfileUnavailable,
                "version_order" => ProgressionError::VersionOrder,
                "effective_order" => ProgressionError::EffectiveOrder,
                "invariant_refused" => ProgressionError::InvariantRefused,
                "already_published" => ProgressionError::AlreadyPublished,
                "impersonation_refused" => ProgressionError::ImpersonationRefused,
                "employee_unavailable" => ProgressionError::EmployeeUnavailable,
                "no_published_policy" => ProgressionError::NoPublishedPolicy,
                "invalid_options" => ProgressionError::InvalidOptions,
                _ => ProgressionError::InvalidPolicy,
            }
        }
        _ => ProgressionError::Failed(Error::Internal),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftBody {
    company_id: i64,
    code: String,
    version: i32,
    name: String,
    effective_from: String,
    #[serde(default)]
    profile: Option<ProfilePin>,
    #[serde(default)]
    performance: Option<PerformanceRule>,
}
impl DraftBody {
    fn input(&self) -> DraftInput {
        DraftInput {
            code: self.code.clone(),
            version: self.version,
            name: self.name.clone(),
            effective_from: self.effective_from.clone(),
            profile: self.profile.clone(),
            performance: self.performance.clone(),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishBody {
    company_id: i64,
    policy_id: i64,
}

enum Action {
    Draft,
    Publish,
}
struct Write(Action);
impl WriteHandler for Write {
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
            let company_id = match self.0 {
                Action::Draft => {
                    let body: DraftBody = serde_json::from_value(value.clone())
                        .map_err(|_| bilibi_agent_api::Error::InvalidInput(field("policy")))?;
                    crate::validate::draft(&body.input()).map_err(refusal)?;
                    body.company_id
                }
                Action::Publish => {
                    let body: PublishBody = serde_json::from_value(value.clone())
                        .map_err(|_| bilibi_agent_api::Error::InvalidInput(field("policy_id")))?;
                    if body.policy_id <= 0 {
                        return Err(bilibi_agent_api::Error::InvalidInput(field("policy_id")));
                    }
                    body.company_id
                }
            };
            if company_id <= 0 {
                return Err(bilibi_agent_api::Error::InvalidInput(field("company_id")));
            }
            let connection = client.sql_client().await?;
            facade()?
                .authorize_policy_write(connection, scope, company_id)
                .await
                .map_err(refusal)?;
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
            let progression = facade()?;
            let output = match self.0 {
                Action::Draft => {
                    let body: DraftBody = serde_json::from_value(value.clone())
                        .map_err(|_| bilibi_agent_api::Error::InvalidInput(field("policy")))?;
                    let policy = progression
                        .draft_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    json!({"id": policy.id, "code": policy.code, "version": policy.version, "status": policy.status})
                }
                Action::Publish => {
                    let body: PublishBody = serde_json::from_value(value.clone())
                        .map_err(|_| bilibi_agent_api::Error::InvalidInput(field("policy_id")))?;
                    let policy = progression
                        .publish_in(tx, scope, body.company_id, body.policy_id)
                        .await
                        .map_err(refusal)?;
                    json!({"id": policy.id, "code": policy.code, "version": policy.version, "status": policy.status})
                }
            };
            Ok(output.into())
        })
    }
}

fn field(name: &str) -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([(name.into(), vec!["is invalid".into()])])
}

fn draft_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "code", "version", "name", "effective_from"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "code": {"type": "string", "maxLength": 100},
            "version": {"type": "integer", "minimum": 1},
            "name": {"type": "string", "maxLength": 200},
            "effective_from": {"type": "string", "format": "date"},
            "profile": {
                "type": "object",
                "required": ["id", "version"],
                "properties": {
                    "id": {"type": "integer", "minimum": 1},
                    "version": {"type": "integer", "minimum": 1}
                }
            },
            "performance": {
                "type": "object",
                "required": ["periods", "accepted_outcomes", "missing_evidence"],
                "properties": {
                    "periods": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["start", "end"],
                            "properties": {
                                "start": {"type": "string", "format": "date"},
                                "end": {"type": "string", "format": "date"}
                            }
                        }
                    },
                    "accepted_outcomes": {"type": "array", "items": {"type": "string", "maxLength": 80}},
                    "missing_evidence": {"type": "string", "enum": ["unknown", "not_met"]}
                }
            }
        }
    })
}
fn publish_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "policy_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "policy_id": {"type": "integer", "minimum": 1, "description": "From people.progression.policy.list."}
        }
    })
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/progression.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::MY,
            crate::agent_reads::POLICIES,
            Operation {
                key: "people.progression.policy.draft",
                title: "Record a progression policy draft",
                summary: "Record a progression policy draft from a published profile or a performance period.",
                keywords: &["progression", "policy"],
                capability: POLICY_MANAGE,
                input: draft_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&Write(Action::Draft)),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "people.progression.policy.publish",
                title: "Publish a progression policy",
                summary: "Publish a draft progression policy version.",
                keywords: &["progression", "policy"],
                capability: POLICY_MANAGE,
                input: publish_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&Write(Action::Publish)),
                channels: Channels::Every,
                step_up: &[],
            },
        ],
        guides: &[],
    })
}
