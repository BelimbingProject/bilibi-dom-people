//! Shared development-action, policy and reminder write operations for PK6.
use crate::actions::Progress;
use crate::agent::{
    allow, facade, parse, parse_date, parse_opt_date, refusal, visible, visible_changed,
};
use crate::{
    policy, ActionInput, ActionPlan, ActionSource, NewActionType, PolicyChanges, SkillsError,
    ACTIONS_APPROVE, ACTIONS_MANAGE, ACTIONS_UPDATE, ACTIONS_VIEW, CATALOG_MANAGE, MODULE,
    POLICY_MANAGE, REMINDERS_SEND,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{Channel, Scope};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateActionTypeInput {
    company_id: i64,
    code: String,
    name: String,
    #[serde(default)]
    requires_provider: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetActionTypeActiveInput {
    company_id: i64,
    action_type_id: i64,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeActionInput {
    company_id: i64,
    source_type: String,
    #[serde(default)]
    assessment_id: Option<i64>,
    #[serde(default)]
    employee_id: Option<i64>,
    #[serde(default)]
    skill_id: Option<i64>,
    #[serde(default)]
    starting_level: Option<i32>,
    #[serde(default)]
    target_level: Option<i32>,
    #[serde(default)]
    criticality: Option<String>,
    #[serde(default)]
    mandatory: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
    action_type_id: i64,
    owner_employee_id: i64,
    coordinator_employee_id: i64,
    #[serde(default)]
    provider_employee_id: Option<i64>,
    #[serde(default)]
    provider_name: Option<String>,
    objective: String,
    intervention: String,
    expected_evidence: String,
    #[serde(default)]
    next_steps: Option<String>,
    #[serde(default)]
    start_on: Option<String>,
    #[serde(default)]
    due_on: Option<String>,
    request_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionIdInput {
    company_id: i64,
    action_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionReasonInput {
    company_id: i64,
    action_id: i64,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompleteActionInput {
    company_id: i64,
    action_id: i64,
    evidence: String,
    reassessment_due_on: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkActionInput {
    company_id: i64,
    action_id: i64,
    assessment_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatePolicyInput {
    company_id: i64,
    #[serde(default)]
    reassessment_due_days: Option<i64>,
    #[serde(default)]
    default_reassessment_months: Option<i64>,
    #[serde(default)]
    reminder_window_days: Option<i64>,
    #[serde(default)]
    backup_minimum: Option<i64>,
    #[serde(default)]
    multiplier_critical: Option<i64>,
    #[serde(default)]
    multiplier_essential: Option<i64>,
    #[serde(default)]
    multiplier_development: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompanyInput {
    company_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryRemindersInput {
    company_id: i64,
    #[serde(default)]
    as_of: Option<String>,
}

fn to_action_input(i: ProposeActionInput) -> bilibi_agent_api::Result<ActionInput> {
    let source = match i.source_type.as_str() {
        "assessment" => {
            let id = i.assessment_id.filter(|v| *v > 0).ok_or_else(|| {
                refusal(SkillsError::Invalid(vec![crate::FieldError::new(
                    "assessment_id",
                    "is invalid",
                )]))
            })?;
            ActionSource::Assessment(id)
        }
        "manual" => ActionSource::Manual {
            employee_id: i.employee_id.unwrap_or_default(),
            skill_id: i.skill_id.unwrap_or_default(),
            starting_level: i.starting_level.unwrap_or(-1),
            target_level: i.target_level.unwrap_or(-1),
            criticality: i.criticality.unwrap_or_default(),
            mandatory: i.mandatory.unwrap_or(false),
            reason: i.reason.unwrap_or_default(),
        },
        _ => return Err(Error::Invalid.into()),
    };
    Ok(ActionInput {
        source,
        plan: ActionPlan {
            action_type_id: i.action_type_id,
            owner_employee_id: i.owner_employee_id,
            coordinator_employee_id: i.coordinator_employee_id,
            provider_employee_id: i.provider_employee_id,
            provider_name: i.provider_name,
            objective: i.objective,
            intervention: i.intervention,
            expected_evidence: i.expected_evidence,
            next_steps: i.next_steps,
            start_on: parse_opt_date(i.start_on.as_deref(), "start_on")?,
            due_on: parse_opt_date(i.due_on.as_deref(), "due_on")?,
        },
        request_key: i.request_key,
    })
}

fn to_policy_changes(i: &UpdatePolicyInput) -> PolicyChanges {
    PolicyChanges {
        reassessment_due_days: i.reassessment_due_days,
        default_reassessment_months: i.default_reassessment_months,
        reminder_window_days: i.reminder_window_days,
        backup_minimum: i.backup_minimum,
        multiplier_critical: i.multiplier_critical,
        multiplier_essential: i.multiplier_essential,
        multiplier_development: i.multiplier_development,
    }
}

struct ActionPolicyWrite {
    action: &'static str,
    capability: &'static str,
}

impl WriteHandler for ActionPolicyWrite {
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
                "create_action_type" => {
                    let i: CreateActionTypeInput = parse(value)?;
                    let _ = (&i.code, &i.name);
                    i.company_id
                }
                "set_action_type_active" => parse::<SetActionTypeActiveInput>(value)?.company_id,
                "propose_action" => {
                    let i: ProposeActionInput = parse(value)?;
                    let company_id = i.company_id;
                    let _ = to_action_input(i)?;
                    company_id
                }
                "approve_action" | "start_action" | "start_action_managed" => {
                    parse::<ActionIdInput>(value)?.company_id
                }
                "hold_action"
                | "hold_action_managed"
                | "cancel_action"
                | "cancel_action_managed" => {
                    let i: ActionReasonInput = parse(value)?;
                    if i.reason.trim().is_empty() {
                        return Err(refusal(SkillsError::ReasonRequired));
                    }
                    i.company_id
                }
                "complete_action" | "complete_action_managed" => {
                    let i: CompleteActionInput = parse(value)?;
                    if i.evidence.trim().is_empty() {
                        return Err(refusal(SkillsError::EvidenceRequired));
                    }
                    parse_date(&i.reassessment_due_on, "reassessment_due_on")?;
                    i.company_id
                }
                "link_action" | "link_action_managed" => {
                    parse::<LinkActionInput>(value)?.company_id
                }
                "update_policy" => {
                    let i: UpdatePolicyInput = parse(value)?;
                    policy::validate(&to_policy_changes(&i)).map_err(refusal)?;
                    i.company_id
                }
                "enqueue_reminders" => {
                    let i: CompanyInput = parse(value)?;
                    if i.company_id <= 0 {
                        return Err(refusal(SkillsError::InvalidReminders));
                    }
                    i.company_id
                }
                "retry_reminders" => {
                    let i: RetryRemindersInput = parse(value)?;
                    parse_opt_date(i.as_of.as_deref(), "as_of")?;
                    i.company_id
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
                "create_action_type" => {
                    let i: CreateActionTypeInput = parse(value)?;
                    let row = skills
                        .create_action_type_in(
                            tx,
                            scope,
                            i.company_id,
                            &NewActionType {
                                code: i.code,
                                name: i.name,
                                requires_provider: i.requires_provider,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(row).into())
                }
                "set_action_type_active" => {
                    let i: SetActionTypeActiveInput = parse(value)?;
                    let (row, changed) = skills
                        .set_action_type_active_in(
                            tx,
                            scope,
                            i.company_id,
                            i.action_type_id,
                            i.active,
                        )
                        .await
                        .map_err(refusal)?;
                    let mut out = json!(row);
                    out["changed"] = json!(changed);
                    Ok(out.into())
                }
                "propose_action" => {
                    let i: ProposeActionInput = parse(value)?;
                    let company_id = i.company_id;
                    let input = to_action_input(i)?;
                    let (row, replay) = skills
                        .propose_action_in(tx, scope, company_id, &input)
                        .await
                        .map_err(refusal)?;
                    let changed = !replay;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": outcome});
                    visible_changed(tx, scope, company_id, ACTIONS_VIEW, row, receipt, changed)
                        .await
                        .map(Into::into)
                }
                "approve_action" => {
                    let i: ActionIdInput = parse(value)?;
                    let row = skills
                        .approve_action_in(tx, scope, i.company_id, i.action_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, ACTIONS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "start_action" | "start_action_managed" => {
                    let i: ActionIdInput = parse(value)?;
                    let row = skills
                        .progress_action_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.action_id,
                            Progress::Start,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "outcome": "saved"}).into())
                }
                "hold_action" | "hold_action_managed" => {
                    let i: ActionReasonInput = parse(value)?;
                    let row = skills
                        .progress_action_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.action_id,
                            Progress::Hold(&i.reason),
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "outcome": "saved"}).into())
                }
                "complete_action" | "complete_action_managed" => {
                    let i: CompleteActionInput = parse(value)?;
                    let due = parse_date(&i.reassessment_due_on, "reassessment_due_on")?;
                    let row = skills
                        .progress_action_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.action_id,
                            Progress::Complete(&i.evidence, due),
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "outcome": "saved"}).into())
                }
                "cancel_action" | "cancel_action_managed" => {
                    let i: ActionReasonInput = parse(value)?;
                    let row = skills
                        .progress_action_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.action_id,
                            Progress::Cancel(&i.reason),
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "outcome": "saved"}).into())
                }
                "link_action" | "link_action_managed" => {
                    let i: LinkActionInput = parse(value)?;
                    let row = skills
                        .link_action_reassessment_in(
                            tx,
                            scope,
                            i.company_id,
                            self.capability,
                            i.action_id,
                            i.assessment_id,
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": row.id, "status": row.status, "closure": row.closure, "outcome": "saved"}).into())
                }
                "update_policy" => {
                    let i: UpdatePolicyInput = parse(value)?;
                    let resolved = skills
                        .put_policy_in(tx, scope, i.company_id, &to_policy_changes(&i))
                        .await
                        .map_err(refusal)?;
                    Ok(json!(resolved).into())
                }
                "enqueue_reminders" => {
                    let i: CompanyInput = parse(value)?;
                    let job = skills
                        .enqueue_reminders_in(tx, scope, i.company_id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"job_id": job.id(), "outcome": "queued"}).into())
                }
                "retry_reminders" => {
                    let i: RetryRemindersInput = parse(value)?;
                    let as_of = parse_opt_date(i.as_of.as_deref(), "as_of")?;
                    let counts = skills
                        .retry_reminders_in(tx, scope, i.company_id, as_of)
                        .await
                        .map_err(refusal)?;
                    let changed = counts.sent > 0 || counts.failed > 0;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    Ok(json!({
                        "sent": counts.sent,
                        "failed": counts.failed,
                        "changed": changed,
                        "outcome": outcome,
                    })
                    .into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

const ENQUEUE_CHANNELS: Channels = Channels::Only {
    channels: &[Channel::Web, Channel::Api, Channel::Mcp],
    reason: "Queuing skill reminders requires an interactive operator or explicit request, not a background job.",
};

fn create_action_type_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":80},
        "name":{"type":"string","maxLength":160},
        "requires_provider":{"type":"boolean"}
    }})
}
fn set_action_type_active_schema() -> Value {
    json!({"type":"object","required":["company_id","action_type_id","active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "action_type_id":{"type":"integer","minimum":1,"description":"From people.skills.action_planning.get."},
        "active":{"type":"boolean"}
    }})
}
fn propose_action_schema() -> Value {
    json!({"type":"object","required":["company_id","source_type","action_type_id","owner_employee_id","coordinator_employee_id","objective","intervention","expected_evidence","request_key"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "source_type":{"type":"string","enum":["assessment","manual"]},
        "assessment_id":{"type":"integer","minimum":1,"nullable":true},
        "employee_id":{"type":"integer","minimum":1,"nullable":true},
        "skill_id":{"type":"integer","minimum":1,"nullable":true},
        "starting_level":{"type":"integer","minimum":0,"maximum":20,"nullable":true},
        "target_level":{"type":"integer","minimum":0,"maximum":20,"nullable":true},
        "criticality":{"type":"string","enum":["critical","essential","development"],"nullable":true},
        "mandatory":{"type":"boolean","nullable":true},
        "reason":{"type":"string","maxLength":1000,"nullable":true},
        "action_type_id":{"type":"integer","minimum":1,"description":"From people.skills.action_planning.get."},
        "owner_employee_id":{"type":"integer","minimum":1},
        "coordinator_employee_id":{"type":"integer","minimum":1},
        "provider_employee_id":{"type":"integer","minimum":1,"nullable":true},
        "provider_name":{"type":"string","maxLength":160,"nullable":true},
        "objective":{"type":"string","maxLength":2000},
        "intervention":{"type":"string","maxLength":2000},
        "expected_evidence":{"type":"string","maxLength":2000},
        "next_steps":{"type":"string","maxLength":2000,"nullable":true},
        "start_on":{"type":"string","format":"date","nullable":true},
        "due_on":{"type":"string","format":"date","nullable":true},
        "request_key":{"type":"string","maxLength":160}
    }})
}
fn action_id_schema() -> Value {
    json!({"type":"object","required":["company_id","action_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "action_id":{"type":"integer","minimum":1,"description":"From people.skills.action.list."}
    }})
}
fn action_reason_schema() -> Value {
    json!({"type":"object","required":["company_id","action_id","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "action_id":{"type":"integer","minimum":1,"description":"From people.skills.action.list."},
        "reason":{"type":"string","maxLength":2000}
    }})
}
fn complete_action_schema() -> Value {
    json!({"type":"object","required":["company_id","action_id","evidence","reassessment_due_on"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "action_id":{"type":"integer","minimum":1,"description":"From people.skills.action.list."},
        "evidence":{"type":"string","maxLength":2000},
        "reassessment_due_on":{"type":"string","format":"date"}
    }})
}
fn link_action_schema() -> Value {
    json!({"type":"object","required":["company_id","action_id","assessment_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "action_id":{"type":"integer","minimum":1,"description":"From people.skills.action.list."},
        "assessment_id":{"type":"integer","minimum":1}
    }})
}
fn update_policy_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "reassessment_due_days":{"type":"integer","nullable":true},
        "default_reassessment_months":{"type":"integer","nullable":true},
        "reminder_window_days":{"type":"integer","nullable":true},
        "backup_minimum":{"type":"integer","nullable":true},
        "multiplier_critical":{"type":"integer","nullable":true},
        "multiplier_essential":{"type":"integer","nullable":true},
        "multiplier_development":{"type":"integer","nullable":true}
    }})
}
fn company_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1}
    }})
}
fn retry_reminders_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "as_of":{"type":"string","format":"date","nullable":true}
    }})
}

macro_rules! op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident) => {
        op!($key, $title, $action, $cap, $schema, Channels::Every)
    };
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident, $channels:expr) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["skills", "actions"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&ActionPolicyWrite {
                action: $action,
                capability: $cap,
            }),
            channels: $channels,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/skills.action_policy_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::actions::ACTIONS,
            crate::agent_reads::actions::PLANNING,
            crate::agent_reads::actions::POLICY,
            op!("people.skills.action_type.create", "Create a development action type", "create_action_type", CATALOG_MANAGE, create_action_type_schema),
            op!("people.skills.action_type.set_active", "Activate or deactivate a development action type", "set_action_type_active", CATALOG_MANAGE, set_action_type_active_schema),
            op!("people.skills.action.propose", "Propose a development action", "propose_action", ACTIONS_MANAGE, propose_action_schema),
            op!("people.skills.action.approve", "Approve a proposed development action", "approve_action", ACTIONS_APPROVE, action_id_schema),
            op!("people.skills.action.start", "Start your owned development action", "start_action", ACTIONS_UPDATE, action_id_schema),
            op!("people.skills.action.start_managed", "Start a development action", "start_action_managed", ACTIONS_MANAGE, action_id_schema),
            op!("people.skills.action.hold", "Put your owned development action on hold", "hold_action", ACTIONS_UPDATE, action_reason_schema),
            op!("people.skills.action.hold_managed", "Put a development action on hold", "hold_action_managed", ACTIONS_MANAGE, action_reason_schema),
            op!("people.skills.action.complete", "Complete your owned development action", "complete_action", ACTIONS_UPDATE, complete_action_schema),
            op!("people.skills.action.complete_managed", "Complete a development action", "complete_action_managed", ACTIONS_MANAGE, complete_action_schema),
            op!("people.skills.action.cancel", "Cancel your owned development action", "cancel_action", ACTIONS_UPDATE, action_reason_schema),
            op!("people.skills.action.cancel_managed", "Cancel a development action", "cancel_action_managed", ACTIONS_MANAGE, action_reason_schema),
            op!("people.skills.action.link", "Link a finalised reassessment to your action", "link_action", ACTIONS_UPDATE, link_action_schema),
            op!("people.skills.action.link_managed", "Link a finalised reassessment to an action", "link_action_managed", ACTIONS_MANAGE, link_action_schema),
            op!("people.skills.policy.update", "Update skills policy settings", "update_policy", POLICY_MANAGE, update_policy_schema),
            op!("people.skills.reminders.enqueue", "Queue due skill reminders", "enqueue_reminders", REMINDERS_SEND, company_schema, ENQUEUE_CHANNELS),
            op!("people.skills.reminders.retry", "Retry failed skill reminders", "retry_reminders", REMINDERS_SEND, retry_reminders_schema),
        ],
        guides: &[],
    })
}
