//! The Learning requests page: a person's own learning, and the requests
//! they recommend, review or approve.
use super::{catalog, STAMPS};
use crate::{
    governance::learning_employee_error,
    learning_agent::{decision_key, facade, refusal},
    web_learning::{Task, LEARNING_VIEW},
    LearningHistories, LearningKind, TrainingError, MODULE, REQUESTS_SUBMIT,
};
use crate::{EvaluationKind, PassportAudience, Training, EVALUATION_SUBMIT, PASSPORT_MY_VIEW};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture, SIGNED_IN};
use bilibi_database::Db;
use bilibi_people_workforce::{
    page_read::{self as page, PageRead},
    CompanySummary, WorkforceError,
};
use bilibi_tenancy::Scope;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

static MY_READ: PageRead = PageRead::new(MODULE, my);
static REQUESTS_READ: PageRead = PageRead::new(MODULE, requests);

pub(crate) const STATUSES: [&str; 7] = [
    "draft",
    "pending_hod",
    "pending_hr",
    "pending_approval",
    "approved",
    "rejected",
    "cancelled",
];

pub(crate) const MY: Operation = Operation {
    key: "people.training.my.get",
    title: "My learning: requests, evaluations and training record",
    summary: "The signed-in person's learning requests with their history, the evaluations they still have to answer, and the training they attended.",
    keywords: &["training", "learning", "my", "request", "evaluation", "passport", "attended", "course"],
    capability: LEARNING_VIEW,
    input: || page::input(json!({"status": page::one_of(&STATUSES)})),
    output: || page::returns("company_id, employee_id, requests [{id, course_id, need, objective, expected_result, proposed_on, estimated_cost, currency, status, approved_cost, history, next}], evaluations [{id, session_id, due_on, checkpoint_days, criteria, answer, next}] whose id is the review_id to answer, and passport {total, records, next}. Each part is null without its own permission. status narrows requests."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const REQUESTS: Operation = Operation {
    key: "people.training.request.list",
    title: "Learning requests of other people",
    summary: "Submitted learning requests of the signed-in person's team, or of the whole company for HR. Set waiting to true for the ones this person decides now.",
    keywords: &["training", "learning", "request", "waiting", "approval", "approve", "recommend", "review", "team"],
    capability: SIGNED_IN,
    input: || page::paged_input(json!({
        "waiting": {"type": "boolean", "description": "true for requests this person can decide now."},
        "status": page::one_of(&STATUSES[1..]),
        "request_id": page::id("Only this request."),
        "employee_id": page::id("Only this employee."),
        "query": page::query("Part of an employee's name or number, or of the need."),
    })),
    output: || page::returns_rows("Requests: {id, company_id, company, employee_id, employee, course_id, need, objective, expected_result, proposed_on, estimated_cost, currency, status, approved_cost, history [{action, from_status, to_status, reason, inserted_at}], next}. id is the request_id to decide on. next is empty on the person's own request, which someone else decides. Newest first across companies."),
    handler: Handler::Read(&REQUESTS_READ),
    channels: Channels::Every,
    step_up: &[],
};

impl Training {
    /// "Name (number)" of the employees a register names, whatever their
    /// status now; "Employee 7" when Workforce cannot name one.
    pub(crate) async fn learner_names(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        ids: impl Iterator<Item = i64>,
    ) -> bilibi_database::Result<BTreeMap<i64, String>> {
        let mut names: BTreeMap<_, _> = ids.map(|id| (id, format!("Employee {id}"))).collect();
        let ids: Vec<_> = names.keys().copied().collect();
        let client = db.get().await?;
        for ids in ids.chunks(bilibi_people_workforce::LOOKUP_LIMIT) {
            let Ok(read) = self
                .workforce
                .employees_at_any_status(&**client, scope, company, Some(ids))
                .await
            else {
                continue;
            };
            for employee in read.require_current().unwrap_or_default() {
                if let Ok(id) = employee.reference.stable_id.parse() {
                    let label = format!("{} ({})", employee.display_name, employee.employee_number);
                    names.insert(id, label);
                }
            }
        }
        Ok(names)
    }
}

/// The company and audience of each register page open to the person: the
/// pages say who may open them, so one read serves all of them.
pub(super) async fn registers(
    db: &Db,
    scope: &Scope,
    input: &Value,
    tasks: [Task; 2],
) -> bilibi_agent_api::Result<Vec<(CompanySummary, Task)>> {
    let client = db.get().await.map_err(bilibi_database::Error::from)?;
    let named = input["company_id"].as_i64();
    let mut open = Vec::new();
    for task in tasks {
        match page::record_companies(&**client, scope, task.cap(), named).await {
            Ok(companies) => open.extend(companies.into_iter().map(|company| (company, task))),
            Err(WorkforceError::Unauthorized) => {}
            Err(error) => return Err(refusal(error.into())),
        }
    }
    if open.is_empty() {
        return Err(bilibi_agent_api::Error::Forbidden);
    }
    Ok(open)
}

/// Whether a register is closed only because the account has no team in it.
pub(super) fn no_team(error: &TrainingError) -> bool {
    matches!(
        error,
        TrainingError::EmployeeUnavailable | TrainingError::OutsideTeam
    )
}

/// The steps the page offers on a record, as operation keys.
pub(super) async fn next(
    training: &Training,
    db: &Db,
    scope: &Scope,
    company: i64,
    task: Task,
    status: &str,
    key: fn(&str, &str) -> &'static str,
) -> Vec<&'static str> {
    let mut next = Vec::new();
    for (_, action, capability) in task.steps(status) {
        if training.allowed(db, scope, company, capability).await {
            next.push(key(action, capability));
        }
    }
    next
}

/// A record's decisions, without the ids it is already filed under.
pub(super) fn history(histories: &LearningHistories, id: i64) -> Vec<Value> {
    let mut rows = histories
        .get(&id)
        .map(|decisions| page::rows(decisions))
        .unwrap_or_default();
    page::without(&mut rows, &STAMPS);
    page::without(&mut rows, &["id", "company_id", "request_id", "plan_id"]);
    rows
}

/// Rows without the stored fields the pages leave out.
pub(super) fn shown<T: Serialize>(records: &[T]) -> Vec<Value> {
    let mut rows = page::rows(records);
    page::without(&mut rows, &STAMPS);
    page::without(&mut rows, &["company_id"]);
    rows
}

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        let company = training
            .workforce
            .own_company(db, scope, input, LEARNING_VIEW)
            .await?;
        let id = company.id();
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let me = training
            .workforce
            .self_employee(&**client, scope, id)
            .await
            .map_err(|error| refusal(learning_employee_error(error)))?
            .employee_id;
        let submits = training.allowed(db, scope, id, REQUESTS_SUBMIT).await;
        let mut requests = None;
        if submits {
            let audience = Task::My.audience();
            let found = training
                .learning_requests(db, scope, id, audience)
                .await
                .map_err(refusal)?;
            let ids: Vec<_> = found.iter().map(|request| request.id).collect();
            let histories = training
                .learning_histories(db, scope, id, LearningKind::Request, &ids, audience)
                .await
                .map_err(refusal)?;
            let mut rows = shown(&found);
            for (row, request) in rows.iter_mut().zip(&found) {
                row["history"] = json!(history(&histories, request.id));
                row["next"] = json!(
                    next(
                        training,
                        db,
                        scope,
                        id,
                        Task::My,
                        &request.status,
                        decision_key
                    )
                    .await
                );
            }
            page::without(&mut rows, &["employee_id"]);
            page::keep(&mut rows, input, &["status"]);
            requests = Some(rows);
        }
        let mut evaluations = None;
        if submits && training.allowed(db, scope, id, EVALUATION_SUBMIT).await {
            evaluations = Some(
                super::governance::reviews(training, db, scope, id, EvaluationKind::Evaluation)
                    .await
                    .map_err(refusal)?,
            );
        }
        let mut passport = None;
        if training.allowed(db, scope, id, PASSPORT_MY_VIEW).await {
            let audience = PassportAudience::SelfService;
            passport = Some(catalog::passport(training, db, scope, id, audience, me).await?);
        }
        Ok(company.head(json!({
            "employee_id": me,
            "requests": requests,
            "evaluations": evaluations,
            "passport": passport,
        })))
    })
}

fn requests<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let training = facade()?;
        // A person on both pages decides a request on the first that has it.
        let mut all: BTreeMap<i64, Value> = BTreeMap::new();
        for (company, task) in registers(db, scope, input, [Task::Team, Task::Requests]).await? {
            let id = company.id;
            let audience = task.audience();
            let found = match training.learning_requests(db, scope, id, audience).await {
                Ok(found) => found,
                Err(error) if no_team(&error) => continue,
                Err(error) => return Err(refusal(error)),
            };
            let ids: Vec<_> = found.iter().map(|request| request.id).collect();
            let histories = training
                .learning_histories(db, scope, id, LearningKind::Request, &ids, audience)
                .await
                .map_err(refusal)?;
            let names = training
                .learner_names(db, scope, id, found.iter().map(|r| r.employee_id))
                .await?;
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            let own = training
                .workforce
                .linked_employee(&**client, scope, id)
                .await
                .map_err(|error| refusal(error.into()))?;
            let mut rows = shown(&found);
            page::name(&mut rows, "employee_id", "employee", &names);
            page::of_company(&mut rows, &company);
            for (mut row, request) in rows.into_iter().zip(&found) {
                let decides =
                    request.actor_user_id != scope.user() && own != Some(request.employee_id);
                let steps = if decides {
                    let status = &request.status;
                    next(training, db, scope, id, task, status, decision_key).await
                } else {
                    vec![]
                };
                if let Some(seen) = all.get_mut(&request.id) {
                    if let Some(next) = seen["next"].as_array_mut() {
                        next.extend(steps.into_iter().map(Value::from));
                    }
                    continue;
                }
                row["history"] = json!(history(&histories, request.id));
                row["next"] = json!(steps);
                all.insert(request.id, row);
            }
        }
        // Newest first, as the page lists them.
        let mut rows: Vec<_> = all.into_values().rev().collect();
        page::keep(&mut rows, input, &["status", "employee_id"]);
        if let Some(request) = input["request_id"].as_i64() {
            rows.retain(|row| row["id"] == request);
        }
        waiting(&mut rows, input);
        page::search(&mut rows, input, &["employee", "need"]);
        Ok(page::paged(rows, input))
    })
}

/// Keeps what the person can act on, or the rest, when `waiting` is given.
pub(super) fn waiting(rows: &mut Vec<Value>, input: &Value) {
    if let Some(waiting) = input["waiting"].as_bool() {
        rows.retain(|row| {
            row["next"]
                .as_array()
                .is_some_and(|next| next.iter().all(|step| step == "people.training.plan.amend"))
                != waiting
        });
    }
}
