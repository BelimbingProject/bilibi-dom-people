//! Reviewed performance writes. The page and AI Connect both call these operations.
//! The commit runs the Performance facade on the plan's transaction.
use crate::agent_input::*;
use crate::{
    Performance, PerformanceError, DESCRIPTIONS_MANAGE, KPIS_APPROVE, KPIS_REVIEW, KPIS_SUBMIT,
    MODULE, REVIEWS_APPROVE, REVIEWS_SUBMIT, SELF_VIEW, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{FieldError, Freshness, NotCurrent};
use bilibi_tenancy::Scope;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Performance>> = OnceLock::new();

pub(super) fn bind(facade: Arc<Performance>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Performance operation binding".into(),
        )
    })
}

pub(super) fn facade() -> bilibi_agent_api::Result<&'static Performance> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

pub(super) fn refusal(error: PerformanceError) -> bilibi_agent_api::Error {
    match error {
        PerformanceError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        PerformanceError::NotFound => bilibi_agent_api::Error::NotFound,
        PerformanceError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        PerformanceError::Failed(error) => error.into(),
        PerformanceError::Invalid(errors) => {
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
            "performance".into(),
            vec![other.to_string()],
        )])),
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> PerformanceError {
    match error {
        bilibi_agent_api::Error::Forbidden => PerformanceError::Unauthorized,
        bilibi_agent_api::Error::NotFound => PerformanceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => PerformanceError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::NotFound) => PerformanceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            PerformanceError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => PerformanceError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => from_fields(fields),
        _ => PerformanceError::Failed(Error::Internal),
    }
}

fn from_fields(fields: BTreeMap<String, Vec<String>>) -> PerformanceError {
    let sentences = [
        PerformanceError::ImpersonationRefused,
        PerformanceError::OutOfReach,
        PerformanceError::Unavailable,
        PerformanceError::ProfileUnavailable,
        PerformanceError::PositionVersionUnavailable,
        PerformanceError::PositionUnavailable,
        PerformanceError::OverlappingDescription,
        PerformanceError::AssignmentUnavailable,
        PerformanceError::DescriptionUnavailable,
        PerformanceError::SelfApproval,
        PerformanceError::NotPublishable,
        PerformanceError::EvidenceRequired,
        PerformanceError::EvidenceOutsideWindow,
        PerformanceError::TargetUnavailable,
        PerformanceError::FutureCutoff,
        PerformanceError::AlreadyCorrected,
        PerformanceError::InvalidDates,
        PerformanceError::ReasonRequired,
        PerformanceError::NotAuthor,
        PerformanceError::InvariantRefused,
        PerformanceError::NotCurrent(NotCurrent(Freshness::Unavailable(String::new()))),
        PerformanceError::NotPending,
        PerformanceError::NotReleased,
        PerformanceError::RubricRequired,
        PerformanceError::InvalidEvidence,
        PerformanceError::InvalidOptions,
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
    PerformanceError::Invalid(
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
        "authority" => "authority",
        "calculation_version" => "calculation_version",
        "change_reason" => "change_reason",
        "code" => "code",
        "company_id" => "company_id",
        "competency_links" => "competency_links",
        "confidential" => "confidential",
        "cutoff_at" => "cutoff_at",
        "definition_id" => "definition_id",
        "description_id" => "description_id",
        "direction" => "direction",
        "duties" => "duties",
        "effective_from" => "effective_from",
        "effective_to" => "effective_to",
        "employee_id" => "employee_id",
        "evidence" => "evidence",
        "id" => "id",
        "interpretation" => "interpretation",
        "measure" => "measure",
        "name" => "name",
        "note" => "note",
        "observation_ids" => "observation_ids",
        "outcome" => "outcome",
        "period_end" => "period_end",
        "period_start" => "period_start",
        "position_id" => "position_id",
        "position_version" => "position_version",
        "precision" => "precision",
        "purpose" => "purpose",
        "qualifications" => "qualifications",
        "rationale" => "rationale",
        "reason" => "reason",
        "response" => "response",
        "responsibilities" => "responsibilities",
        "rubric" => "rubric",
        "source_reference" => "source_reference",
        "source_version" => "source_version",
        "target" => "target",
        "target_ids" => "target_ids",
        "unit" => "unit",
        "values" => "values",
        "version" => "version",
        "window_end" => "window_end",
        "window_start" => "window_start",
        _ => "performance",
    }
}

/// Record text stays out of an AI result unless the caller holds the page's view grant.
async fn visible(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    view: &str,
    row: impl serde::Serialize,
) -> Value {
    let detail = json!(row);
    if bilibi_people_workforce::authorization::allowed(tx.sql(), scope, company, view).await {
        detail
    } else {
        json!({"id": detail.get("id").cloned().unwrap_or(Value::Null)})
    }
}

fn parse<T: DeserializeOwned>(value: &Value) -> bilibi_agent_api::Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| {
        bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "performance".into(),
            vec!["is invalid".into()],
        )]))
    })
}

#[derive(Clone, Copy)]
enum Action {
    DraftDescription,
    PublishDescription,
    DefineKpi,
    ProposeTarget,
    AmendTarget,
    ReviewTarget,
    PublishTarget,
    RecordObservation,
    CorrectObservation,
    DraftReview,
    CorrectReview,
    ReleaseReview,
    RecordResponse,
}
impl Action {
    fn capability(self) -> &'static str {
        match self {
            Self::DraftDescription | Self::PublishDescription => DESCRIPTIONS_MANAGE,
            Self::DefineKpi | Self::ProposeTarget | Self::AmendTarget => KPIS_SUBMIT,
            Self::ReviewTarget => KPIS_REVIEW,
            Self::PublishTarget => KPIS_APPROVE,
            Self::RecordObservation
            | Self::CorrectObservation
            | Self::DraftReview
            | Self::CorrectReview => REVIEWS_SUBMIT,
            Self::ReleaseReview => REVIEWS_APPROVE,
            Self::RecordResponse => SELF_VIEW,
        }
    }
}

struct PerformanceWrite(Action);
impl WriteHandler for PerformanceWrite {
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
                .ok_or_else(|| {
                    bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
                        "company_id".into(),
                        vec!["is invalid".into()],
                    )]))
                })?;
            let connection = client.sql_client().await?;
            facade()?
                .authorize_write(connection, scope, company_id, self.0.capability())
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
            let performance = facade()?;
            let output = match self.0 {
                Action::DraftDescription => {
                    let body: DescriptionBody = parse(value)?;
                    let row = performance
                        .draft_description_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::PublishDescription => {
                    let body: IdBody = parse(value)?;
                    let row = performance
                        .publish_description_in(tx, scope, body.company_id, body.id)
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::DefineKpi => {
                    let body: DefinitionBody = parse(value)?;
                    let row = performance
                        .define_kpi_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::ProposeTarget => {
                    let body: TargetBody = parse(value)?;
                    let row = performance
                        .propose_target_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::AmendTarget => {
                    let body: AmendBody = parse(value)?;
                    let row = performance
                        .amend_target_in(tx, scope, body.company_id, body.id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::ReviewTarget => {
                    let body: NoteBody = parse(value)?;
                    let row = performance
                        .review_target_in(tx, scope, body.company_id, body.id, &body.note)
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::PublishTarget => {
                    let body: IdBody = parse(value)?;
                    let row = performance
                        .publish_target_in(tx, scope, body.company_id, body.id)
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::RecordObservation => {
                    let body: ObservationBody = parse(value)?;
                    let row = performance
                        .record_observation_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::CorrectObservation => {
                    let body: ObservationCorrectionBody = parse(value)?;
                    let row = performance
                        .correct_observation_in(tx, scope, body.company_id, body.id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::DraftReview => {
                    let body: ReviewBody = parse(value)?;
                    let row = performance
                        .draft_review_in(tx, scope, body.company_id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::CorrectReview => {
                    let body: ReviewCorrectionBody = parse(value)?;
                    let row = performance
                        .correct_review_in(tx, scope, body.company_id, body.id, &body.input())
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::ReleaseReview => {
                    let body: IdBody = parse(value)?;
                    let row = performance
                        .release_review_in(tx, scope, body.company_id, body.id)
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, VIEW, row).await
                }
                Action::RecordResponse => {
                    let body: ResponseBody = parse(value)?;
                    let row = performance
                        .respond_in(tx, scope, body.company_id, body.id, &body.response)
                        .await
                        .map_err(refusal)?;
                    visible(tx, scope, body.company_id, SELF_VIEW, row).await
                }
            };
            Ok(output.into())
        })
    }
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/performance.operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::MY,
            crate::agent_reads::REVIEWS,
            crate::agent_reads::REVIEW,
            crate::agent_reads::TARGETS,
            crate::agent_reads::DESCRIPTIONS,
            crate::agent_reads::PLANNING,
            Operation { key: "people.performance.description.draft", title: "Draft a position description", summary: "Record an immutable position description draft.", keywords: &["performance", "description"], capability: DESCRIPTIONS_MANAGE, input: description_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::DraftDescription)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.description.publish", title: "Publish a position description", summary: "Publish a draft position description.", keywords: &["performance", "description"], capability: DESCRIPTIONS_MANAGE, input: id_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::PublishDescription)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.kpi.define", title: "Define a performance measure", summary: "Record a KPI definition.", keywords: &["performance", "kpi"], capability: KPIS_SUBMIT, input: definition_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::DefineKpi)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.target.propose", title: "Propose a performance target", summary: "Propose a KPI target for a direct report.", keywords: &["performance", "target"], capability: KPIS_SUBMIT, input: target_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::ProposeTarget)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.target.amend", title: "Amend a performance target", summary: "Correct a published KPI target with a new proposal.", keywords: &["performance", "target"], capability: KPIS_SUBMIT, input: amend_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::AmendTarget)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.target.review", title: "Review a performance target", summary: "Record an independent review of a proposed target.", keywords: &["performance", "target"], capability: KPIS_REVIEW, input: note_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::ReviewTarget)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.target.publish", title: "Communicate a performance target", summary: "Communicate a reviewed target to the employee.", keywords: &["performance", "target"], capability: KPIS_APPROVE, input: id_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::PublishTarget)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.observation.record", title: "Record performance evidence", summary: "Record evidence about a direct report.", keywords: &["performance", "evidence"], capability: REVIEWS_SUBMIT, input: observation_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::RecordObservation)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.observation.correct", title: "Correct performance evidence", summary: "Correct evidence the same author recorded.", keywords: &["performance", "evidence"], capability: REVIEWS_SUBMIT, input: observation_correction_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::CorrectObservation)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.review.draft", title: "Draft a performance review", summary: "Draft a review pinned to evidence and communicated targets.", keywords: &["performance", "review"], capability: REVIEWS_SUBMIT, input: review_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::DraftReview)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.review.correct", title: "Correct a performance review", summary: "Correct a released review with a new draft version.", keywords: &["performance", "review"], capability: REVIEWS_SUBMIT, input: review_correction_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::CorrectReview)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.review.release", title: "Release a performance review", summary: "Release a draft review to the employee.", keywords: &["performance", "review"], capability: REVIEWS_APPROVE, input: id_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::ReleaseReview)), channels: Channels::Every, step_up: &[] },
            Operation { key: "people.performance.response.record", title: "Record a performance response", summary: "Record the employee's response to a released review.", keywords: &["performance", "response"], capability: SELF_VIEW, input: response_schema, output: || json!({"type": "object"}), handler: Handler::SafeWrite(&PerformanceWrite(Action::RecordResponse)), channels: Channels::Every, step_up: &[] },
        ],
        guides: &[],
    })
}
