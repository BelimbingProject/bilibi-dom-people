//! Shared assessment and reassessment write operations for PK5 and PK6.
use crate::agent::{allow, facade, parse, parse_opt_date, refusal, visible, visible_changed};
use crate::{
    actions, assessments, AssessmentInput, ReviewDecision, SkillsError, ASSESSMENTS_APPROVE,
    ASSESSMENTS_MANAGE, ASSESSMENTS_REVIEW, ASSESSMENTS_SUBMIT, ASSESSMENTS_VIEW, MODULE,
    REASSESSMENTS_EXECUTE, REASSESSMENTS_SUBMIT,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitAssessmentInput {
    company_id: i64,
    employee_id: i64,
    skill_id: i64,
    assessed_level: i32,
    evidence: String,
    #[serde(default)]
    assessed_on: Option<String>,
    #[serde(default)]
    valid_until: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    request_key: String,
    #[serde(default)]
    supersedes_assessment_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssessmentIdInput {
    company_id: i64,
    assessment_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReturnAssessmentInput {
    company_id: i64,
    assessment_id: i64,
    note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestReassessmentInput {
    company_id: i64,
    employee_id: i64,
    skill_id: i64,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReassessmentIdInput {
    company_id: i64,
    request_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerformReassessmentInput {
    company_id: i64,
    request_id: i64,
    assessed_level: i32,
    evidence: String,
    #[serde(default)]
    assessed_on: Option<String>,
    #[serde(default)]
    valid_until: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

fn to_assessment_input(i: SubmitAssessmentInput) -> bilibi_agent_api::Result<AssessmentInput> {
    Ok(AssessmentInput {
        employee_id: i.employee_id,
        skill_id: i.skill_id,
        assessed_level: i.assessed_level,
        evidence: i.evidence,
        assessed_on: parse_opt_date(i.assessed_on.as_deref(), "assessed_on")?,
        valid_until: parse_opt_date(i.valid_until.as_deref(), "valid_until")?,
        method: i.method,
        notes: i.notes,
        request_key: i.request_key,
        supersedes_assessment_id: i.supersedes_assessment_id,
    })
}

fn to_perform_input(i: PerformReassessmentInput) -> bilibi_agent_api::Result<AssessmentInput> {
    Ok(AssessmentInput {
        assessed_level: i.assessed_level,
        evidence: i.evidence,
        assessed_on: parse_opt_date(i.assessed_on.as_deref(), "assessed_on")?,
        valid_until: parse_opt_date(i.valid_until.as_deref(), "valid_until")?,
        method: i.method,
        notes: i.notes,
        ..AssessmentInput::default()
    })
}

struct AssessmentWrite {
    action: &'static str,
    capability: &'static str,
}

impl WriteHandler for AssessmentWrite {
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
            let company_id = match self.action {
                "submit_assessment" => {
                    let i: SubmitAssessmentInput = parse(value)?;
                    let company_id = i.company_id;
                    let input = to_assessment_input(i)?;
                    let today =
                        assessments::today(client.sql_client().await?, scope.tenant(), company_id)
                            .await?;
                    assessments::normalize(&input, today).map_err(refusal)?;
                    company_id
                }
                "verify_assessment" | "finalize_assessment" => {
                    parse::<AssessmentIdInput>(value)?.company_id
                }
                "return_assessment" => {
                    let i: ReturnAssessmentInput = parse(value)?;
                    assessments::note(Some(&i.note), ReviewDecision::Return).map_err(refusal)?;
                    i.company_id
                }
                "request_reassessment" => {
                    let i: RequestReassessmentInput = parse(value)?;
                    if i.reason.trim().is_empty() {
                        return Err(refusal(SkillsError::ReasonRequired));
                    }
                    actions::text(&i.reason, 1000, true).map_err(refusal)?;
                    if i.employee_id <= 0 || i.skill_id <= 0 {
                        return Err(refusal(SkillsError::InvalidAssessment));
                    }
                    i.company_id
                }
                "cancel_reassessment" | "cancel_reassessment_managed" => {
                    parse::<ReassessmentIdInput>(value)?.company_id
                }
                "perform_reassessment" => {
                    let i: PerformReassessmentInput = parse(value)?;
                    let company_id = i.company_id;
                    let req_id = i.request_id;
                    if req_id <= 0 {
                        return Err(refusal(SkillsError::NotFound));
                    }
                    let mut input = to_perform_input(i)?;
                    input.employee_id = 1;
                    input.skill_id = 1;
                    input.request_key = format!("reassessment:{req_id}");
                    let today =
                        assessments::today(client.sql_client().await?, scope.tenant(), company_id)
                            .await?;
                    assessments::normalize(&input, today).map_err(refusal)?;
                    allow(client, scope, company_id, ASSESSMENTS_SUBMIT).await?;
                    company_id
                }
                _ => return Err(Error::Invalid.into()),
            };
            allow(client, scope, company_id, self.capability).await?;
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
            let skills = facade()?;
            match self.action {
                "submit_assessment" => {
                    let i: SubmitAssessmentInput = parse(value)?;
                    let company_id = i.company_id;
                    let input = to_assessment_input(i)?;
                    let (row, replay) = skills
                        .submit_assessment_in(tx, scope, company_id, &input)
                        .await
                        .map_err(refusal)?;
                    let changed = !replay;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": outcome});
                    visible_changed(
                        tx,
                        scope,
                        company_id,
                        ASSESSMENTS_VIEW,
                        row,
                        receipt,
                        changed,
                    )
                    .await
                    .map(Into::into)
                }
                "verify_assessment" => {
                    let i: AssessmentIdInput = parse(value)?;
                    let row = skills
                        .review_assessment_in(
                            tx,
                            scope,
                            i.company_id,
                            i.assessment_id,
                            ReviewDecision::Verify,
                            None,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, ASSESSMENTS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "return_assessment" => {
                    let i: ReturnAssessmentInput = parse(value)?;
                    let row = skills
                        .review_assessment_in(
                            tx,
                            scope,
                            i.company_id,
                            i.assessment_id,
                            ReviewDecision::Return,
                            Some(&i.note),
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, ASSESSMENTS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "finalize_assessment" => {
                    let i: AssessmentIdInput = parse(value)?;
                    let row = skills
                        .finalize_assessment_in(tx, scope, i.company_id, i.assessment_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, ASSESSMENTS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "request_reassessment" => {
                    let i: RequestReassessmentInput = parse(value)?;
                    let row = skills
                        .request_reassessment_in(
                            tx,
                            scope,
                            i.company_id,
                            i.employee_id,
                            i.skill_id,
                            &i.reason,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, ASSESSMENTS_MANAGE, row, receipt)
                        .await
                        .map(Into::into)
                }
                "cancel_reassessment" | "cancel_reassessment_managed" => {
                    let i: ReassessmentIdInput = parse(value)?;
                    let row = skills
                        .cancel_reassessment_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.request_id,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "outcome": "saved"}).into())
                }
                "perform_reassessment" => {
                    let i: PerformReassessmentInput = parse(value)?;
                    let company_id = i.company_id;
                    let request_id = i.request_id;
                    let input = to_perform_input(i)?;
                    let performed = skills
                        .perform_reassessment_in(tx, scope, company_id, request_id, &input)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({
                        "request_id": performed.request.id,
                        "assessment_id": performed.assessment.id,
                        "outcome": "saved",
                    });
                    visible(tx, scope, company_id, ASSESSMENTS_VIEW, performed, receipt)
                        .await
                        .map(Into::into)
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn submit_schema() -> Value {
    json!({"type":"object","required":["company_id","employee_id","skill_id","assessed_level","evidence","request_key"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "employee_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment_planning.get."},
        "skill_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment_planning.get."},
        "assessed_level":{"type":"integer","minimum":0,"maximum":20},
        "evidence":{"type":"string","maxLength":4000},
        "assessed_on":{"type":"string","format":"date","nullable":true},
        "valid_until":{"type":"string","format":"date","nullable":true},
        "method":{"type":"string","maxLength":160,"nullable":true},
        "notes":{"type":"string","maxLength":2000,"nullable":true},
        "request_key":{"type":"string","maxLength":160},
        "supersedes_assessment_id":{"type":"integer","minimum":1,"nullable":true}
    }})
}
fn assessment_id_schema() -> Value {
    json!({"type":"object","required":["company_id","assessment_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "assessment_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment.list."}
    }})
}
fn return_schema() -> Value {
    json!({"type":"object","required":["company_id","assessment_id","note"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "assessment_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment.list."},
        "note":{"type":"string","maxLength":2000}
    }})
}
fn request_reassessment_schema() -> Value {
    json!({"type":"object","required":["company_id","employee_id","skill_id","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "employee_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment_planning.get."},
        "skill_id":{"type":"integer","minimum":1,"description":"From people.skills.assessment_planning.get."},
        "reason":{"type":"string","maxLength":1000}
    }})
}
fn reassessment_id_schema() -> Value {
    json!({"type":"object","required":["company_id","request_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1,"description":"A reassessment from people.skills.assessment_planning.get."}
    }})
}
fn perform_reassessment_schema() -> Value {
    json!({"type":"object","required":["company_id","request_id","assessed_level","evidence"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "request_id":{"type":"integer","minimum":1,"description":"A reassessment from people.skills.assessment_planning.get."},
        "assessed_level":{"type":"integer","minimum":0,"maximum":20},
        "evidence":{"type":"string","maxLength":4000},
        "assessed_on":{"type":"string","format":"date","nullable":true},
        "valid_until":{"type":"string","format":"date","nullable":true},
        "method":{"type":"string","maxLength":160,"nullable":true},
        "notes":{"type":"string","maxLength":2000,"nullable":true}
    }})
}

macro_rules! op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["skills", "assessments"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&AssessmentWrite {
                action: $action,
                capability: $cap,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/skills.assessment_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::assessments::MY,
            crate::agent_reads::assessments::ASSESSMENTS,
            crate::agent_reads::assessments::GAPS,
            crate::agent_reads::assessments::PLANNING,
            op!("people.skills.assessment.submit", "Submit a skill assessment", "submit_assessment", ASSESSMENTS_SUBMIT, submit_schema),
            op!("people.skills.assessment.verify", "Verify a pending skill assessment", "verify_assessment", ASSESSMENTS_REVIEW, assessment_id_schema),
            op!("people.skills.assessment.return", "Return a pending skill assessment", "return_assessment", ASSESSMENTS_REVIEW, return_schema),
            op!("people.skills.assessment.finalize", "Finalise a verified skill assessment", "finalize_assessment", ASSESSMENTS_APPROVE, assessment_id_schema),
            op!("people.skills.reassessment.request", "Request a skill reassessment", "request_reassessment", REASSESSMENTS_SUBMIT, request_reassessment_schema),
            op!("people.skills.reassessment.cancel", "Cancel your skill reassessment request", "cancel_reassessment", REASSESSMENTS_SUBMIT, reassessment_id_schema),
            op!("people.skills.reassessment.cancel_managed", "Cancel a skill reassessment request", "cancel_reassessment_managed", REASSESSMENTS_EXECUTE, reassessment_id_schema),
            op!("people.skills.reassessment.perform", "Perform a pending skill reassessment", "perform_reassessment", REASSESSMENTS_EXECUTE, perform_reassessment_schema),
        ],
        guides: &[],
    })
}
