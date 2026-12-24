//! Reviewed learning currencies, budgets, team plans and evaluation writes shared by pages and AI Connect.
use crate::learning_agent::{allow, facade, parse, refusal, visible};
use crate::{
    EvaluationCriterion, EvaluationKind, EvaluationSettings, NewBudgetPolicy, NewEvaluationPolicy,
    NewLearningPlan, NewLearningPlanItem, BUDGETS_MANAGE, BUDGETS_VIEW, EFFECTIVENESS_ANSWER,
    EFFECTIVENESS_SUMMARY_VIEW, EFFECTIVENESS_VIEW, EVALUATION_POLICY_MANAGE,
    EVALUATION_REMINDERS_MANAGE, EVALUATION_SUBMIT, MODULE, PLANS_APPROVE, PLANS_SUBMIT,
    PLANS_VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrenciesInput {
    company_id: i64,
    currencies: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetCreateInput {
    company_id: i64,
    currency: String,
    effective_from: String,
    effective_to: String,
    amount: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetSupersedeInput {
    company_id: i64,
    budget_id: i64,
    effective_from: String,
    effective_to: String,
    amount: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanCreateInput {
    company_id: i64,
    plan: NewLearningPlan,
    items: Vec<NewLearningPlanItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanAmendInput {
    company_id: i64,
    plan_id: i64,
    plan: NewLearningPlan,
    items: Vec<NewLearningPlanItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanDecideInput {
    company_id: i64,
    plan_id: i64,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalSettingsInput {
    company_id: i64,
    evaluation_days: Option<i32>,
    checkpoints: Option<Vec<i32>>,
    reminder_days: Option<i32>,
    minimum_cohort: Option<i32>,
    report_months: Option<i32>,
    report_grace_days: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalPolicyInput {
    company_id: i64,
    effective_from: String,
    effective_to: String,
    criteria: Vec<EvaluationCriterion>,
    effectiveness_criteria: Vec<EvaluationCriterion>,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareReviewsInput {
    company_id: i64,
    session_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompanyInput {
    company_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerEvalInput {
    company_id: i64,
    review_id: i64,
    values: Value,
    reason: String,
}

struct GovernanceWrite {
    action: &'static str,
    capability: &'static str,
}

impl WriteHandler for GovernanceWrite {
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
                "currencies" => parse::<CurrenciesInput>(value)?.company_id,
                "budget_create" => parse::<BudgetCreateInput>(value)?.company_id,
                "budget_supersede" => parse::<BudgetSupersedeInput>(value)?.company_id,
                "plan_create" => parse::<PlanCreateInput>(value)?.company_id,
                "plan_amend" => parse::<PlanAmendInput>(value)?.company_id,
                "plan_submit" | "plan_cancel" | "plan_approve" | "plan_reject" => {
                    parse::<PlanDecideInput>(value)?.company_id
                }
                "eval_settings" => parse::<EvalSettingsInput>(value)?.company_id,
                "eval_policy" => parse::<EvalPolicyInput>(value)?.company_id,
                "eval_prepare" => parse::<PrepareReviewsInput>(value)?.company_id,
                "eval_reminders" | "eval_freeze" => parse::<CompanyInput>(value)?.company_id,
                "eval_answer" | "eff_answer" => parse::<AnswerEvalInput>(value)?.company_id,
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
            let training = facade()?;
            match self.action {
                "currencies" => {
                    let input: CurrenciesInput = parse(value)?;
                    let saved = training
                        .put_learning_currencies_in(tx, scope, input.company_id, &input.currencies)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"currencies": saved}).into())
                }
                "budget_create" => {
                    let input: BudgetCreateInput = parse(value)?;
                    let row = training
                        .put_budget_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            None,
                            &NewBudgetPolicy {
                                currency: input.currency,
                                effective_from: input.effective_from,
                                effective_to: input.effective_to,
                                amount: input.amount,
                                reason: input.reason,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, BUDGETS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "budget_supersede" => {
                    let input: BudgetSupersedeInput = parse(value)?;
                    let row = training
                        .put_budget_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            Some(input.budget_id),
                            &NewBudgetPolicy {
                                currency: String::new(),
                                effective_from: input.effective_from,
                                effective_to: input.effective_to,
                                amount: input.amount,
                                reason: input.reason,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, BUDGETS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "plan_create" => {
                    let input: PlanCreateInput = parse(value)?;
                    let row = training
                        .put_learning_plan_in(
                            tx,
                            scope,
                            input.company_id,
                            None,
                            &input.plan,
                            &input.items,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, PLANS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "plan_amend" => {
                    let input: PlanAmendInput = parse(value)?;
                    let row = training
                        .put_learning_plan_in(
                            tx,
                            scope,
                            input.company_id,
                            Some(input.plan_id),
                            &input.plan,
                            &input.items,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, PLANS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "plan_submit" | "plan_cancel" | "plan_approve" | "plan_reject" => {
                    let input: PlanDecideInput = parse(value)?;
                    let action = match self.action {
                        "plan_submit" => "submit",
                        "plan_cancel" => "cancel",
                        "plan_approve" => "approve",
                        _ => "reject",
                    };
                    let row = training
                        .decide_learning_plan_in(
                            tx,
                            scope,
                            input.company_id,
                            input.plan_id,
                            action,
                            &input.reason,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, input.company_id, PLANS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "eval_settings" => {
                    let input: EvalSettingsInput = parse(value)?;
                    let saved = training
                        .put_evaluation_settings_in(
                            tx,
                            scope,
                            input.company_id,
                            &EvaluationSettings {
                                evaluation_days: input.evaluation_days,
                                checkpoints: input.checkpoints,
                                reminder_days: input.reminder_days,
                                minimum_cohort: input.minimum_cohort,
                                report_months: input.report_months,
                                report_grace_days: input.report_grace_days,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"company_id": input.company_id, "outcome": "saved"});
                    visible(
                        tx,
                        scope,
                        input.company_id,
                        EFFECTIVENESS_VIEW,
                        saved,
                        receipt,
                    )
                    .await
                    .map(Into::into)
                }
                "eval_policy" => {
                    let input: EvalPolicyInput = parse(value)?;
                    let row = training
                        .publish_evaluation_policy_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewEvaluationPolicy {
                                effective_from: input.effective_from,
                                effective_to: input.effective_to,
                                criteria: input.criteria,
                                effectiveness_criteria: input.effectiveness_criteria,
                                reason: input.reason,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(
                        tx,
                        scope,
                        input.company_id,
                        EFFECTIVENESS_VIEW,
                        row,
                        receipt,
                    )
                    .await
                    .map(Into::into)
                }
                "eval_prepare" => {
                    let input: PrepareReviewsInput = parse(value)?;
                    let (res, changed) = training
                        .prepare_evaluation_reviews_in(
                            tx,
                            scope,
                            input.company_id,
                            input.session_id,
                            Timestamp::now(),
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"prepared": res.reviews.len(), "unknown": res.unknown, "changed": changed});
                    let mut out = visible(
                        tx,
                        scope,
                        input.company_id,
                        EFFECTIVENESS_VIEW,
                        res,
                        receipt,
                    )
                    .await?;
                    out["changed"] = json!(changed);
                    Ok(out.into())
                }
                "eval_reminders" => {
                    let input: CompanyInput = parse(value)?;
                    let res = training
                        .evaluation_reminders_in(tx, scope, input.company_id, None)
                        .await
                        .map_err(refusal)?;
                    let changed = res.created > 0;
                    let mut out = json!(res);
                    out["changed"] = json!(changed);
                    Ok(out.into())
                }
                "eval_freeze" => {
                    let input: CompanyInput = parse(value)?;
                    let res = training
                        .freeze_effectiveness_summaries_in(tx, scope, input.company_id, None)
                        .await
                        .map_err(refusal)?;
                    let changed = res.frozen > 0;
                    let receipt = json!({"frozen": res.frozen, "changed": changed});
                    let mut out = visible(
                        tx,
                        scope,
                        input.company_id,
                        EFFECTIVENESS_SUMMARY_VIEW,
                        res,
                        receipt,
                    )
                    .await?;
                    out["changed"] = json!(changed);
                    Ok(out.into())
                }
                "eval_answer" | "eff_answer" => {
                    let input: AnswerEvalInput = parse(value)?;
                    let kind = if self.action == "eval_answer" {
                        EvaluationKind::Evaluation
                    } else {
                        EvaluationKind::Effectiveness
                    };
                    let row = training
                        .answer_evaluation_in(
                            tx,
                            scope,
                            input.company_id,
                            input.review_id,
                            &input.values,
                            &input.reason,
                            Some(kind),
                        )
                        .await
                        .map_err(refusal)?;
                    Ok(json!(row).into())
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
fn budget_create_schema() -> Value {
    json!({"type":"object","required":["company_id","currency","effective_from","effective_to","amount","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "currency":{"type":"string","maxLength":3},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"},
        "amount":{"type":"string","maxLength":40},
        "reason":{"type":"string","maxLength":4000}
    }})
}
fn budget_supersede_schema() -> Value {
    json!({"type":"object","required":["company_id","budget_id","effective_from","effective_to","amount","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "budget_id":{"type":"integer","minimum":1,"description":"From people.training.budget.list."},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"},
        "amount":{"type":"string","maxLength":40},
        "reason":{"type":"string","maxLength":4000}
    }})
}
fn plan_body_schema() -> Value {
    json!({"type":"object","required":["period_start","period_end","objectives","reason"],"properties":{
        "period_start":{"type":"string","format":"date"},
        "period_end":{"type":"string","format":"date"},
        "objectives":{"type":"string","maxLength":4000},
        "reason":{"type":"string","maxLength":4000}
    }})
}
fn plan_items_schema() -> Value {
    json!({"type":"array","items":{"type":"object","required":["need","expected_result","target_cohort","responsible_owner","intended_timing","evaluation_approach"],"properties":{
        "request_id":{"type":"integer","minimum":1,"nullable":true,"description":"An approved request from people.training.request.list."},
        "need":{"type":"string","maxLength":4000},
        "expected_result":{"type":"string","maxLength":4000},
        "target_cohort":{"type":"string","maxLength":4000},
        "responsible_owner":{"type":"string","maxLength":4000},
        "intended_timing":{"type":"string","maxLength":4000},
        "evaluation_approach":{"type":"string","maxLength":4000}
    }}})
}
fn plan_create_schema() -> Value {
    json!({"type":"object","required":["company_id","plan","items"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "plan":plan_body_schema(),
        "items":plan_items_schema()
    }})
}
fn plan_amend_schema() -> Value {
    json!({"type":"object","required":["company_id","plan_id","plan","items"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "plan_id":{"type":"integer","minimum":1,"description":"From people.training.plan.list."},
        "plan":plan_body_schema(),
        "items":plan_items_schema()
    }})
}
fn plan_decide_schema() -> Value {
    json!({"type":"object","required":["company_id","plan_id","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "plan_id":{"type":"integer","minimum":1,"description":"From people.training.plan.list."},
        "reason":{"type":"string","maxLength":4000}
    }})
}
fn eval_settings_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "evaluation_days":{"type":"integer","nullable":true},
        "checkpoints":{"type":"array","items":{"type":"integer"},"nullable":true},
        "reminder_days":{"type":"integer","nullable":true},
        "minimum_cohort":{"type":"integer","nullable":true},
        "report_months":{"type":"integer","nullable":true},
        "report_grace_days":{"type":"integer","nullable":true}
    }})
}
fn criterion_schema() -> Value {
    json!({"type":"object","required":["code","label","minimum","maximum"],"properties":{
        "code":{"type":"string","maxLength":64},
        "label":{"type":"string","maxLength":200},
        "minimum":{"type":"integer"},
        "maximum":{"type":"integer"}
    }})
}
fn eval_policy_schema() -> Value {
    json!({"type":"object","required":["company_id","effective_from","effective_to","criteria","effectiveness_criteria","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"},
        "criteria":{"type":"array","items":criterion_schema()},
        "effectiveness_criteria":{"type":"array","items":criterion_schema()},
        "reason":{"type":"string","maxLength":4000}
    }})
}
fn prepare_reviews_schema() -> Value {
    json!({"type":"object","required":["company_id","session_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "session_id":{"type":"integer","minimum":1,"description":"From people.training.attendance.list."}
    }})
}
fn company_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1}
    }})
}
fn answer_schema() -> Value {
    json!({"type":"object","required":["company_id","review_id","values","reason"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "review_id":{"type":"integer","minimum":1,"description":"From people.training.my.get, or people.training.effectiveness.get for a direct report."},
        "values":{"type":"object","additionalProperties":true,"x-bilibi-literal-json":true},
        "reason":{"type":"string","maxLength":4000}
    }})
}

macro_rules! gov_op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["training", "learning"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&GovernanceWrite {
                action: $action,
                capability: $cap,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/training.governance_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::governance::PLANS,
            crate::agent_reads::governance::BUDGETS,
            crate::agent_reads::governance::EFFECTIVENESS,
            crate::agent_reads::governance::INSIGHTS,
            gov_op!("people.training.learning.currencies.replace", "Replace learning currencies", "currencies", BUDGETS_MANAGE, currencies_schema),
            gov_op!("people.training.budget.create", "Create a training budget policy", "budget_create", BUDGETS_MANAGE, budget_create_schema),
            gov_op!("people.training.budget.supersede", "Supersede a training budget policy", "budget_supersede", BUDGETS_MANAGE, budget_supersede_schema),
            gov_op!("people.training.plan.create", "Create a team learning plan", "plan_create", PLANS_SUBMIT, plan_create_schema),
            gov_op!("people.training.plan.amend", "Amend a team learning plan", "plan_amend", PLANS_SUBMIT, plan_amend_schema),
            gov_op!("people.training.plan.submit", "Submit a team learning plan", "plan_submit", PLANS_SUBMIT, plan_decide_schema),
            gov_op!("people.training.plan.cancel", "Cancel a team learning plan", "plan_cancel", PLANS_SUBMIT, plan_decide_schema),
            gov_op!("people.training.plan.approve", "Approve a team learning plan", "plan_approve", PLANS_APPROVE, plan_decide_schema),
            gov_op!("people.training.plan.reject", "Reject a team learning plan", "plan_reject", PLANS_APPROVE, plan_decide_schema),
            gov_op!("people.training.evaluation.settings.replace", "Replace evaluation settings", "eval_settings", EVALUATION_POLICY_MANAGE, eval_settings_schema),
            gov_op!("people.training.evaluation.policy.publish", "Publish an evaluation policy", "eval_policy", EVALUATION_POLICY_MANAGE, eval_policy_schema),
            gov_op!("people.training.evaluation.reviews.prepare", "Prepare session evaluation reviews", "eval_prepare", EVALUATION_REMINDERS_MANAGE, prepare_reviews_schema),
            gov_op!("people.training.evaluation.reminders.refresh", "Refresh evaluation reminder worklist", "eval_reminders", EVALUATION_REMINDERS_MANAGE, company_schema),
            gov_op!("people.training.effectiveness.freeze", "Freeze effectiveness summaries", "eval_freeze", EVALUATION_REMINDERS_MANAGE, company_schema),
            gov_op!("people.training.evaluation.answer", "Answer a training evaluation", "eval_answer", EVALUATION_SUBMIT, answer_schema),
            gov_op!("people.training.effectiveness.answer", "Answer a direct report effectiveness review", "eff_answer", EFFECTIVENESS_ANSWER, answer_schema),
        ],
        guides: &[],
    })
}
