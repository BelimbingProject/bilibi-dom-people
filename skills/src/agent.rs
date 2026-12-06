//! Shared helpers for Bilimbi Skills operations used by PK4–PK6 and AI Connect.
use crate::{FieldError, Skills, SkillsError};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, MutationTransaction};
use bilibi_people_workforce::{authorization, Freshness, NotCurrent};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Skills>> = OnceLock::new();

pub(super) fn bind(facade: Arc<Skills>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate skills operation binding".into())
    })
}

pub(super) fn facade() -> bilibi_agent_api::Result<&'static Skills> {
    FACADE.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

pub(super) fn parse<T: DeserializeOwned>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid.into())
}

pub(super) fn parse_date(raw: &str, field: &'static str) -> bilibi_agent_api::Result<Date> {
    raw.trim().parse::<Date>().map_err(|_| {
        refusal(SkillsError::Invalid(vec![FieldError::new(
            field,
            "is invalid",
        )]))
    })
}

pub(super) fn parse_opt_date(
    raw: Option<&str>,
    field: &'static str,
) -> bilibi_agent_api::Result<Option<Date>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(value) => parse_date(value, field).map(Some),
    }
}

pub(super) async fn allow(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    authorization::authorize_company_proof(client, scope, company_id, capability)
        .await
        .map_err(SkillsError::from)
        .map_err(refusal)?;
    Ok(())
}

pub(super) async fn visible(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    view_capability: &str,
    row: impl serde::Serialize,
    receipt: Value,
) -> bilibi_agent_api::Result<Value> {
    if authorization::allowed(tx.sql(), scope, company_id, view_capability).await {
        Ok(json!(row))
    } else {
        Ok(receipt)
    }
}

pub(super) async fn visible_changed(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    view_capability: &str,
    row: impl serde::Serialize,
    receipt: Value,
    changed: bool,
) -> bilibi_agent_api::Result<Value> {
    let mut out = visible(tx, scope, company_id, view_capability, row, receipt).await?;
    out["changed"] = json!(changed);
    Ok(out)
}

pub(super) fn refusal(e: SkillsError) -> bilibi_agent_api::Error {
    match e {
        SkillsError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        SkillsError::NotFound => bilibi_agent_api::Error::NotFound,
        SkillsError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        SkillsError::Failed(err) => err.into(),
        SkillsError::NotCurrent(freshness) => {
            let msg = SkillsError::NotCurrent(freshness).to_string();
            bilibi_agent_api::Error::InvalidInput(BTreeMap::from([("workforce".into(), vec![msg])]))
        }
        SkillsError::Invalid(errors) => {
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
            "skills".into(),
            vec![other.to_string()],
        )])),
    }
}

fn field_name(key: &str) -> &'static str {
    match key {
        "code" => "code",
        "name" => "name",
        "description" => "description",
        "category_id" => "category_id",
        "definition" => "definition",
        "evidence_guide" => "evidence_guide",
        "reassessment_months" => "reassessment_months",
        "level" => "level",
        "anchor" => "anchor",
        "authority" => "authority",
        "scale_id" => "scale_id",
        "skill_id" => "skill_id",
        "required_level" => "required_level",
        "criticality" => "criticality",
        "weight_percent" => "weight_percent",
        "evidence_standard" => "evidence_standard",
        "effective_from" => "effective_from",
        "effective_to" => "effective_to",
        "employee_id" => "employee_id",
        "assessed_level" => "assessed_level",
        "evidence" => "evidence",
        "assessed_on" => "assessed_on",
        "valid_until" => "valid_until",
        "method" => "method",
        "notes" => "notes",
        "request_key" => "request_key",
        "supersedes_assessment_id" => "supersedes_assessment_id",
        "source" | "source_type" => "source",
        "assessment_id" => "assessment_id",
        "starting_level" => "starting_level",
        "target_level" => "target_level",
        "manual_reason" | "reason" => "manual_reason",
        "action_type_id" => "action_type_id",
        "owner_employee_id" => "owner_employee_id",
        "coordinator_employee_id" => "coordinator_employee_id",
        "provider_employee_id" => "provider_employee_id",
        "provider_name" => "provider_name",
        "objective" => "objective",
        "intervention" => "intervention",
        "expected_evidence" => "expected_evidence",
        "next_steps" => "next_steps",
        "start_on" => "start_on",
        "due_on" => "due_on",
        "reassessment_due_on" => "reassessment_due_on",
        _ => "skills",
    }
}

pub(crate) fn page_error(e: bilibi_agent_api::Error) -> SkillsError {
    match e {
        bilibi_agent_api::Error::Forbidden => SkillsError::Unauthorized,
        bilibi_agent_api::Error::NotFound => SkillsError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => SkillsError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::NotFound) => SkillsError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            SkillsError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => SkillsError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => {
            if let Some(messages) = fields.get("workforce") {
                if let Some(msg) = messages.first() {
                    return SkillsError::NotCurrent(NotCurrent(Freshness::Unavailable(
                        msg.clone(),
                    )));
                }
            }
            let candidates = [
                SkillsError::CodeExists,
                SkillsError::DraftExists,
                SkillsError::NotDraft,
                SkillsError::NotPublished,
                SkillsError::InvalidLevels,
                SkillsError::ScaleInUse,
                SkillsError::ScaleUnavailable,
                SkillsError::CategoryInUse,
                SkillsError::CategoryUnavailable,
                SkillsError::SkillUnavailable,
                SkillsError::LevelNotOnScale,
                SkillsError::NoItems,
                SkillsError::NoSelectors,
                SkillsError::WeightsNot100,
                SkillsError::PositionUnavailable,
                SkillsError::MixedSelectors,
                SkillsError::DuplicateSelector,
                SkillsError::NotAfterLatest,
                SkillsError::OverlappingProfile,
                SkillsError::InvalidDate,
                SkillsError::Ambiguous,
                SkillsError::InvalidPolicy,
                SkillsError::OutOfReach,
                SkillsError::SelfAssessment,
                SkillsError::SelfApproval,
                SkillsError::NoRequirement,
                SkillsError::AssessmentSkillUnavailable,
                SkillsError::AssessmentLevelNotOnScale,
                SkillsError::KeyConflict,
                SkillsError::FutureAssessment,
                SkillsError::InvalidValidity,
                SkillsError::NotSupersedable,
                SkillsError::NotOriginalAssessor,
                SkillsError::AlreadySuperseded,
                SkillsError::NotPending,
                SkillsError::NotVerified,
                SkillsError::NoteRequired,
                SkillsError::Unavailable,
                SkillsError::SelfRequest,
                SkillsError::NoScore,
                SkillsError::AlreadyOpen,
                SkillsError::ReasonRequired,
                SkillsError::EvidenceRequired,
                SkillsError::TypeUnavailable,
                SkillsError::ProviderRequired,
                SkillsError::EmployeeUnavailable,
                SkillsError::AlreadyProposed,
                SkillsError::NotActionable,
                SkillsError::AssessmentNotCurrent,
                SkillsError::InvalidTransition,
                SkillsError::NotProposed,
                SkillsError::NotAReassessment,
                SkillsError::InvalidAction,
            ];
            if let Some(messages) = fields.get("skills") {
                if let Some(msg) = messages.first() {
                    for candidate in candidates {
                        if candidate.to_string() == *msg {
                            return candidate;
                        }
                    }
                    return SkillsError::Invalid(vec![FieldError::new("skills", msg.clone())]);
                }
            }
            let mut out = Vec::new();
            for (k, msgs) in fields {
                let field = field_name(&k);
                for msg in msgs {
                    out.push(FieldError::new(field, msg));
                }
            }
            if out.is_empty() {
                SkillsError::InvalidAction
            } else {
                SkillsError::Invalid(out)
            }
        }
        _ => SkillsError::InvalidAction,
    }
}
