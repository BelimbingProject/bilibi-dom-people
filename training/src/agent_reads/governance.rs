//! The Team plans, Plan reviews, Budgets, Effectiveness and Insights pages.
use super::requests::{history, next, no_team, registers, shown, waiting};
use crate::web_learning::Task;
use crate::{
    learning_agent::{facade, refusal},
    EvaluationKind, LearningKind, PassportAudience, Training, TrainingError, BUDGETS_MANAGE,
    BUDGETS_VIEW, EFFECTIVENESS_ANSWER, EFFECTIVENESS_SUMMARY_VIEW, EFFECTIVENESS_VIEW,
    EVALUATION_POLICY_MANAGE, INSIGHTS_VIEW, MODULE, PLANS_SUBMIT, RECORDS_VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture, SIGNED_IN};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use jiff::{tz::TimeZone, Timestamp};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

static PLANS_READ: PageRead = PageRead::new(MODULE, plans);
static BUDGETS_READ: PageRead = PageRead::new(MODULE, budgets);
static EFFECTIVENESS_READ: PageRead = PageRead::new(MODULE, effectiveness);
static INSIGHTS_READ: PageRead = PageRead::new(MODULE, insights);

pub(crate) const PLANS: Operation = Operation {
    key: "people.training.plan.list",
    title: "Team learning plans",
    summary: "The signed-in person's own team learning plans, drafts included, and for HR every submitted plan. Set waiting to true for the ones this person can act on now.",
    keywords: &["training", "learning", "plan", "team", "waiting", "approval", "approve"],
    capability: SIGNED_IN,
    input: || page::paged_input(json!({
        "waiting": {"type": "boolean", "description": "true for plans this person can submit, cancel or decide now."},
        "status": page::one_of(&["draft", "submitted", "approved", "rejected", "cancelled", "superseded"]),
        "from": page::date("Only plans still running on or after this day."),
        "to": page::date("Only plans starting on or before this day."),
    })),
    output: || page::returns_rows("Plans: {id, company_id, company, version, manager_employee_id, period_start, period_end, objectives, status, reason, prior_plan_id, items [{request_id, need, expected_result, target_cohort, responsible_owner, intended_timing, evaluation_approach}], history [{action, from_status, to_status, reason, inserted_at}], next}. id is the plan_id to decide on. Newest first across companies."),
    handler: Handler::Read(&PLANS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const BUDGETS: Operation = Operation {
    key: "people.training.budget.list",
    title: "Training budgets and currencies",
    summary: "A company's training budgets with what is committed and what remains, and the currencies learning requests can use.",
    keywords: &["training", "learning", "budget", "currency", "remaining", "committed", "policy"],
    capability: BUDGETS_VIEW,
    input: || page::input(json!({
        "currency": page::query("Only this currency code."),
        "from": page::date("Only budgets still running on or after this day."),
        "to": page::date("Only budgets starting on or before this day."),
    })),
    output: || page::returns("company_id, currencies, and budgets [{id, currency, effective_from, effective_to, amount, committed, remaining, reason, supersedes_id, superseded_by, next}]."),
    handler: Handler::Read(&BUDGETS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const EFFECTIVENESS: Operation = Operation {
    key: "people.training.effectiveness.get",
    title: "Training effectiveness: reviews, results and policy",
    summary: "Effectiveness reviews of the signed-in person's direct reports, summarised results, and the evaluation settings and policies.",
    keywords: &["training", "effectiveness", "evaluation", "review", "waiting", "criteria", "policy", "result"],
    capability: EFFECTIVENESS_VIEW,
    input: || page::input(json!({
        "waiting": {"type": "boolean", "description": "true for only the reviews still to answer."},
    })),
    output: || page::returns("company_id, reviews [{id, employee_id, employee, session_id, due_on, checkpoint_days, criteria, answer, next}] whose id is the review_id to answer, summaries [{period_start, period_end, status, groups}], settings, policies [{id, version, effective_from, effective_to, criteria, effectiveness_criteria, evaluation_days, checkpoints, reminder_days, reason}] and next_period_start. Each part is null without its own permission."),
    handler: Handler::Read(&EFFECTIVENESS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const INSIGHTS: Operation = Operation {
    key: "people.training.insight.get",
    title: "Training insights by course",
    summary: "How many employees attended or missed each course in a period. Name a course to see its attendance rows, with permission to view records.",
    keywords: &["training", "insight", "report", "attendance", "course", "statistics", "absent"],
    capability: INSIGHTS_VIEW,
    input: || page::input(json!({
        "from": page::date("With permission to view records only. First day. 1 January when left out."),
        "to": page::date("With permission to view records only. Last day. Today when left out; at most a year after from."),
        "period_start": page::date("Without permission to view records only: the first day of a period in periods. The newest when left out."),
        "course_id": page::id("The attendance rows of this course."),
        "page": {"type": "integer", "minimum": 1, "description": "100 rows a page."},
    })),
    output: || page::returns("company_id, from and to (the first and last day counted), periods [{period_start, period_end}] when only those can be read, page, total, and courses [{course_id, course, employees, confirmed, absent, suppressed}] or, with course_id, attendance [{session_id, session, employee_id, ends_at, course, status}]. A null count is hidden because too few people are behind it."),
    handler: Handler::Read(&INSIGHTS_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn plan_key(action: &str, _: &str) -> &'static str {
    match action {
        "submit" => "people.training.plan.submit",
        "cancel" => "people.training.plan.cancel",
        "approve" => "people.training.plan.approve",
        _ => "people.training.plan.reject",
    }
}

fn plans<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let mut all: BTreeMap<i64, Value> = BTreeMap::new();
        for (company, task) in registers(db, scope, input, [Task::Plans, Task::PlanReviews]).await?
        {
            let id = company.id;
            let audience = task.audience();
            let found = match training.learning_plans(db, scope, id, audience).await {
                Ok(found) => found,
                Err(error) if no_team(&error) => continue,
                Err(error) => return Err(refusal(error)),
            };
            let ids: Vec<_> = found.iter().map(|plan| plan.id).collect();
            let histories = training
                .learning_histories(db, scope, id, LearningKind::Plan, &ids, audience)
                .await
                .map_err(refusal)?;
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            let own = training
                .workforce
                .linked_employee(&**client, scope, id)
                .await
                .map_err(|error| refusal(error.into()))?;
            let mut rows = shown(&found);
            page::of_company(&mut rows, &company);
            for (mut row, plan) in rows.into_iter().zip(&found) {
                if all.contains_key(&plan.id) {
                    continue;
                }
                let mine =
                    plan.actor_user_id == scope.user() || own == Some(plan.manager_employee_id);
                let mut steps = if mine && task == Task::PlanReviews {
                    vec![]
                } else {
                    next(training, db, scope, id, task, &plan.status, plan_key).await
                };
                if task == Task::Plans
                    && plan.status == "approved"
                    && training.allowed(db, scope, id, PLANS_SUBMIT).await
                {
                    steps.push("people.training.plan.amend");
                }
                let mut items = shown(&plan.items);
                page::without(&mut items, &["id", "plan_id"]);
                row["items"] = json!(items);
                row["history"] = json!(history(&histories, plan.id));
                row["next"] = json!(steps);
                all.insert(plan.id, row);
            }
        }
        let mut rows: Vec<_> = all.into_values().rev().collect();
        page::without(&mut rows, &["plan_key"]);
        page::keep(&mut rows, input, &["status"]);
        page::during(&mut rows, input, "period_start", "period_end");
        waiting(&mut rows, input);
        Ok(page::paged(rows, input))
    })
}

fn budgets<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = PageCompany::of(db, scope, input, BUDGETS_VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, TrainingError>((
                training.learning_budgets(db, scope, id).await?,
                training.learning_currencies(db, scope, id).await?,
            ))
        };
        let (budgets, currencies) = read.await.map_err(refusal)?;
        let manages = training.allowed(db, scope, id, BUDGETS_MANAGE).await;
        let mut rows = shown(&budgets);
        for (row, budget) in rows.iter_mut().zip(&budgets) {
            row["next"] = if manages && budget.superseded_by.is_none() {
                json!(["people.training.budget.supersede"])
            } else {
                json!([])
            };
        }
        page::keep(&mut rows, input, &["currency"]);
        page::during(&mut rows, input, "effective_from", "effective_to");
        Ok(company.head(json!({"currencies": currencies, "budgets": rows})))
    })
}

/// The evaluation reviews a person answers, oldest due first as the page.
pub(super) async fn reviews(
    training: &Training,
    db: &Db,
    scope: &Scope,
    company: i64,
    kind: EvaluationKind,
) -> Result<Vec<Value>, TrainingError> {
    let tasks = training
        .evaluation_reviews(db, scope, company, kind)
        .await?;
    let answers = match kind {
        EvaluationKind::Evaluation => "people.training.evaluation.answer",
        EvaluationKind::Effectiveness => "people.training.effectiveness.answer",
    };
    let mut rows = shown(&tasks);
    for (row, task) in rows.iter_mut().zip(&tasks) {
        row["answer"] = json!(task
            .answer
            .as_ref()
            .map(|answer| json!({"values": answer.values, "reason": answer.reason})));
        row["next"] = if task.answer.is_none() {
            json!([answers])
        } else {
            json!([])
        };
    }
    page::without(
        &mut rows,
        &["policy_id", "fact_id", "kind", "inserted_at", "reminder"],
    );
    Ok(rows)
}

/// A part closed to the person, by permission or for want of an employee
/// record, is `None`; any other failure is the read's own.
fn permitted<T>(part: Result<T, TrainingError>) -> bilibi_agent_api::Result<Option<T>> {
    match part {
        Ok(found) => Ok(Some(found)),
        Err(TrainingError::Unauthorized | TrainingError::AttendanceEmployeeUnavailable) => Ok(None),
        Err(error) => Err(refusal(error)),
    }
}

fn effectiveness<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = PageCompany::of(db, scope, input, EFFECTIVENESS_VIEW).await?;
        let id = company.id();
        let mut answer = json!({
            "reviews": null, "summaries": null, "settings": null, "policies": null,
            "next_period_start": null,
        });
        if training.allowed(db, scope, id, EFFECTIVENESS_ANSWER).await {
            let kind = EvaluationKind::Effectiveness;
            // Without an employee record there is no team to review, and the
            // rest of the page still opens.
            if let Some(mut rows) = permitted(reviews(training, db, scope, id, kind).await)? {
                let team = training
                    .passport_employees(db, scope, id, PassportAudience::Team)
                    .await;
                let team = permitted(team)?.map_or_else(Vec::new, |found| found.employees);
                let names = team
                    .into_iter()
                    .filter_map(|e| Some((e.reference.stable_id.parse().ok()?, e.display_name)))
                    .collect();
                page::name(&mut rows, "employee_id", "employee", &names);
                waiting(&mut rows, input);
                answer["reviews"] = json!(rows);
            }
        }
        if training
            .allowed(db, scope, id, EFFECTIVENESS_SUMMARY_VIEW)
            .await
        {
            let summaries = training
                .effectiveness_summary(db, scope, id)
                .await
                .map_err(refusal)?;
            let mut rows = shown(&summaries);
            for (row, summary) in rows.iter_mut().zip(&summaries) {
                // Too few people are behind a suppressed result to show it.
                let mut groups = Vec::new();
                if summary.status != "suppressed" {
                    groups.clone_from(&summary.groups.items);
                }
                for group in groups.iter_mut().filter(|g| g.status == "suppressed") {
                    group.criteria.clear();
                }
                row["groups"] = json!(groups);
            }
            page::without(&mut rows, &["id", "minimum_cohort", "inserted_at"]);
            answer["summaries"] = json!(rows);
        }
        if training
            .allowed(db, scope, id, EVALUATION_POLICY_MANAGE)
            .await
        {
            let read = async {
                Ok::<_, TrainingError>((
                    training.evaluation_settings(db, scope, id).await?,
                    training.evaluation_policies(db, scope, id).await?,
                ))
            };
            let (settings, policies) = read.await.map_err(refusal)?;
            let mut rows = shown(&policies);
            for (row, policy) in rows.iter_mut().zip(&policies) {
                row["criteria"] = json!(policy.criteria.items);
                row["effectiveness_criteria"] = json!(policy.effectiveness_criteria.items);
                row["checkpoints"] = json!(policy.checkpoints.days);
            }
            page::without(&mut rows, &["inserted_at"]);
            answer["settings"] = json!(settings);
            answer["policies"] = json!(rows);
            answer["next_period_start"] =
                match training.effectiveness_period_start(db, scope, id).await {
                    Ok(start) => json!(start),
                    Err(TrainingError::EffectivenessReportNotConfigured) => Value::Null,
                    Err(error) => return Err(refusal(error)),
                };
        }
        Ok(company.head(answer))
    })
}

fn insights<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = PageCompany::of(db, scope, input, INSIGHTS_VIEW).await?;
        let id = company.id();
        let records = training.allowed(db, scope, id, RECORDS_VIEW).await;
        let (unused, instead): (&[&str], _) = if records {
            (&["period_start"], "Use from and to to choose the dates.")
        } else {
            (
                &["from", "to"],
                "Use period_start to choose one of the periods.",
            )
        };
        let refused: BTreeMap<_, _> = unused
            .iter()
            .filter(|field| !input[**field].is_null())
            .map(|field| ((*field).to_owned(), vec![instead.to_owned()]))
            .collect();
        if !refused.is_empty() {
            return Err(bilibi_agent_api::Error::InvalidInput(refused));
        }
        let mut query = HashMap::from([
            ("perPage".to_owned(), "100".to_owned()),
            (
                "page".to_owned(),
                input["page"].as_u64().unwrap_or(1).to_string(),
            ),
        ]);
        let mut periods = None;
        let (from, to) = if records {
            let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
            let text = |field: &str, default: String| {
                input[field].as_str().map(str::to_owned).unwrap_or(default)
            };
            let from = text("from", format!("{}-01-01", today.year()));
            let to = text("to", today.to_string());
            query.insert("from".to_owned(), from.clone());
            query.insert("until".to_owned(), to.clone());
            (Some(from), Some(to))
        } else {
            let known = training
                .learning_insight_periods(db, scope, id)
                .await
                .map_err(refusal)?;
            let asked = input["period_start"].as_str();
            let used = known
                .iter()
                .find(|period| asked.is_none_or(|start| period.period_start == start));
            let from = used.map(|period| period.period_start.clone());
            let to = used.map(|period| period.period_end.clone());
            query.insert("period".to_owned(), from.clone().unwrap_or_default());
            periods = Some(known);
            (from, to)
        };
        let mut answer = json!({"from": from, "to": to, "periods": periods});
        if let Some(course) = input["course_id"].as_i64() {
            let found = training
                .learning_insight_drill(db, scope, id, course, &query)
                .await
                .map_err(refusal)?;
            answer["page"] = json!(found.page);
            answer["total"] = json!(found.total_entries);
            answer["attendance"] = json!(found.entries);
        } else {
            let found = training
                .learning_insights(db, scope, id, &query)
                .await
                .map_err(refusal)?;
            answer["page"] = json!(found.page);
            answer["total"] = json!(found.total_entries);
            answer["courses"] = json!(found.entries);
        }
        Ok(company.head(answer))
    })
}
