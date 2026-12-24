//! What the Performance pages show, as AI Connect reads. The facade reads
//! already withhold what a page withholds: a person's own unreleased review,
//! and other authors' records without the approving permission.
use crate::{
    agent::{facade, refusal},
    PageOptions, Performance, PerformanceError, PlanningChoices, Review, DESCRIPTIONS_MANAGE,
    KPIS_APPROVE, KPIS_REVIEW, KPIS_SUBMIT, MODULE, REVIEWS_APPROVE, REVIEWS_SUBMIT, SELF_VIEW,
    VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

/// Who wrote a record and when, which the pages do not show.
const STAMPS: [&str; 6] = [
    "actor_user_id",
    "published_by_user_id",
    "reviewed_by_user_id",
    "released_by_user_id",
    "inserted_at",
    "updated_at",
];
const REVIEW_STATUSES: [&str; 2] = ["draft", "released"];
const TARGET_STATUSES: [&str; 3] = ["proposed", "reviewed", "published"];
const DESCRIPTION_STATUSES: [&str; 2] = ["draft", "published"];

static MY_READ: PageRead = PageRead::new(MODULE, my);
static REVIEWS_READ: PageRead = PageRead::new(MODULE, reviews);
static REVIEW_READ: PageRead = PageRead::new(MODULE, review);
static TARGETS_READ: PageRead = PageRead::new(MODULE, targets);
static DESCRIPTIONS_READ: PageRead = PageRead::new(MODULE, descriptions);
static PLANNING_READ: PageRead = PageRead::new(MODULE, planning);

pub(super) const MY: Operation = Operation {
    key: "people.performance.my.get",
    title: "My performance: released reviews and targets",
    summary: "The signed-in person's released performance reviews with their evidence, targets and responses, and the targets communicated to them.",
    keywords: &["performance", "my", "review", "appraisal", "target", "kpi", "response"],
    capability: SELF_VIEW,
    input: || page::input(json!({"page": {"type": "integer", "minimum": 1}})),
    output: || page::returns("company_id, reviews {rows [{id, period_start, period_end, outcome, rationale, released_at, observations, targets, responses, next}], total, page, page_size} newest first, and targets [{id, definition_id, target, period_start, period_end, effective_from}]. next names people.performance.response.record while the person has not responded."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const REVIEWS: Operation = Operation {
    key: "people.performance.review.list",
    title: "Performance reviews I wrote or can release",
    summary:
        "Performance reviews the signed-in person wrote, and drafts waiting for them to release.",
    keywords: &[
        "performance",
        "review",
        "appraisal",
        "waiting",
        "pending",
        "release",
        "approve",
        "draft",
    ],
    capability: VIEW,
    input: || {
        page::paged_input(json!({
            "status": page::one_of(&REVIEW_STATUSES),
            "employee_id": page::id("Only this employee."),
            "from": page::date("Only review periods ending on or after this day."),
            "to": page::date("Only review periods starting on or before this day."),
            "query": page::query("Part of an employee's name."),
        }))
    },
    output: || {
        page::returns_rows("Reviews: {id, company_id, company, employee_id, employee, description_id, period_start, period_end, cutoff_at, outcome, rationale, version, supersedes_id, status, released_at, next}. next names people.performance.review.release only on a draft someone else wrote.")
    },
    handler: Handler::Read(&REVIEWS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const REVIEW: Operation = Operation {
    key: "people.performance.review.get",
    title: "Read a performance review",
    summary: "One performance review with the evidence and targets it rests on and the employee's responses.",
    keywords: &["performance", "review", "appraisal", "evidence", "response", "read"],
    capability: VIEW,
    input: || {
        let mut schema = page::input(json!({
            "id": page::id("From people.performance.review.list."),
        }));
        schema["required"] = json!(["id"]);
        schema
    },
    output: || page::returns("The review as in people.performance.review.list, with observations [{id, window_start, window_end, evidence, source_reference, source_version}], targets [{id, definition_id, target, period_start, period_end}] and responses [{response}]."),
    handler: Handler::Read(&REVIEW_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const TARGETS: Operation = Operation {
    key: "people.performance.target.list",
    title: "Performance targets, waiting or communicated",
    summary: "KPI targets the signed-in person proposed, can review or can communicate, and the communicated targets of their direct reports.",
    keywords: &["performance", "target", "kpi", "waiting", "pending", "review", "publish", "goal"],
    capability: VIEW,
    input: || page::paged_input(json!({
        "status": page::one_of(&TARGET_STATUSES),
        "employee_id": page::id("Only this employee."),
        "from": page::date("Only target periods ending on or after this day."),
        "to": page::date("Only target periods starting on or before this day."),
        "query": page::query("Part of an employee's name."),
    })),
    output: || page::returns_rows("Targets: {id, company_id, company, employee_id, employee, definition_id, definition, target, period_start, period_end, effective_from, version, supersedes_id, change_reason, confidential, status, review_note, next}. definition is the measure's name, given to people who may define measures. The latest 100 of a company."),
    handler: Handler::Read(&TARGETS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const DESCRIPTIONS: Operation = Operation {
    key: "people.performance.description.list",
    title: "Position descriptions",
    summary: "Published position descriptions, and drafts for people who manage them.",
    keywords: &[
        "performance",
        "description",
        "position",
        "job description",
        "duties",
        "draft",
    ],
    capability: VIEW,
    input: || {
        page::paged_input(json!({
            "status": page::one_of(&DESCRIPTION_STATUSES),
            "position_id": page::id("Only this position."),
            "query": page::query("Part of a code or a position's title."),
        }))
    },
    output: || {
        page::returns_rows("Descriptions: {id, company_id, company, code, version, position_id, position, position_version, effective_from, effective_to, purpose, responsibilities, duties, authority, qualifications, competency_links, status, published_at, next}. The latest 100 of a company.")
    },
    handler: Handler::Read(&DESCRIPTIONS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const PLANNING: Operation = Operation {
    key: "people.performance.planning.get",
    title: "What a performance review or target is made from",
    summary: "The choices for performance work: the person's direct reports, measures, evidence they recorded, positions and skill profiles. One read before proposing a target, recording evidence or drafting a review.",
    keywords: &["performance", "planning", "kpi", "measure", "definition", "evidence", "observation", "report"],
    capability: VIEW,
    input: || page::input(json!({"employee_id": page::id("Only evidence about this employee.")})),
    output: || page::returns("company_id, employees [{id, name}] (direct reports), definitions [{id, code, version, name, purpose, unit, measure, direction, ...}], observations [{id, employee_id, employee, window_start, window_end, evidence, source_reference, source_version, supersedes_id, next}], positions [{id, name, version}] and profiles [{id, code, name, version}]. Targets and descriptions have their own lists."),
    handler: Handler::Read(&PLANNING_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let company = performance
            .workforce
            .own_company(db, scope, input, SELF_VIEW)
            .await?;
        let options = PageOptions {
            page: input["page"].as_i64().unwrap_or(1),
            page_size: 10,
        };
        let records = performance
            .my_records(db, scope, company.id(), options)
            .await
            .map_err(refusal)?;
        let mut reviews = page::rows(&records.reviews.rows);
        for (row, review) in reviews.iter_mut().zip(&records.reviews.rows) {
            let answered = review
                .responses
                .iter()
                .any(|response| response.actor_user_id == scope.user());
            row["next"] = if answered {
                json!([])
            } else {
                json!(["people.performance.response.record"])
            };
            trim_detail(row);
        }
        page::without(&mut reviews, &STAMPS);
        let mut targets = page::rows(&records.targets);
        page::without(&mut targets, &STAMPS);
        Ok(company.head(json!({
            "reviews": {
                "rows": reviews,
                "total": records.reviews.total,
                "page": records.reviews.page,
                "page_size": records.reviews.page_size,
            },
            "targets": targets,
        })))
    })
}
fn trim_detail(review: &mut Value) {
    for part in ["observations", "targets", "responses"] {
        if let Some(rows) = review[part].as_array_mut() {
            page::without(rows, &STAMPS);
        }
    }
}

/// What the signed-in person may do in a company, as the page asks it.
struct Held<'a>(&'a Performance, &'a Db, &'a Scope, i64);
impl Held<'_> {
    async fn allows(&self, capability: &str) -> bool {
        self.0.allowed(self.1, self.2, self.3, capability).await
    }
}

/// `correctable`: the author may still correct it, as no correction exists and
/// the employee reports to them.
fn review_next(status: &str, mine: bool, correctable: bool, approves: bool) -> Vec<&'static str> {
    match status {
        "draft" if approves && !mine => vec!["people.performance.review.release"],
        "released" if correctable => vec!["people.performance.review.correct"],
        _ => vec![],
    }
}

/// Every review the person wrote, corrections included.
async fn authored(
    performance: &Performance,
    db: &Db,
    scope: &Scope,
    company: i64,
) -> Result<Vec<Review>, PerformanceError> {
    let mut found = Vec::new();
    for number in 1.. {
        let options = PageOptions {
            page: number,
            page_size: 100,
        };
        let page = performance.reviews(db, scope, company, options).await?;
        let last = number * page.page_size >= page.total;
        found.extend(page.rows);
        if last {
            break;
        }
    }
    Ok(found)
}

fn reports(choices: &PlanningChoices, employee: i64) -> bool {
    choices.employees.iter().any(|report| report.id == employee)
}

fn reviews<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let read = async {
            let planning = performance.planning_records(db, scope, id).await?;
            let choices = performance.planning_choices(db, scope, id).await?;
            let mut found = planning.drafts;
            found.extend(authored(performance, db, scope, id).await?);
            // A draft its own author could release is in both lists.
            found.sort_by_key(|review| std::cmp::Reverse(review.id));
            found.dedup_by_key(|review| review.id);
            Ok::<_, PerformanceError>((found, choices))
        };
        let (found, choices) = read.await.map_err(refusal)?;
        let held = Held(performance, db, scope, id);
        let submits = held.allows(REVIEWS_SUBMIT).await;
        let approves = held.allows(REVIEWS_APPROVE).await;
        let mut rows = page::rows(&found);
        for (row, review) in rows.iter_mut().zip(&found) {
            let mine = review.actor_user_id == scope.user();
            let correctable = submits
                && mine
                && reports(&choices, review.employee_id)
                && !found.iter().any(|r| r.supersedes_id == Some(review.id));
            row["next"] = json!(review_next(&review.status, mine, correctable, approves));
        }
        page::name(&mut rows, "employee_id", "employee", &choices.names);
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status", "employee_id"]);
        page::during(&mut rows, input, "period_start", "period_end");
        page::search(&mut rows, input, &["employee"]);
        Ok(page::paged(rows, input))
    })
}

fn review<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let id = input["id"]
            .as_i64()
            .ok_or(bilibi_database::Error::Invalid)?;
        for company in page::companies(db, scope, input, VIEW).await? {
            let found = match performance.review(db, scope, company.id, id).await {
                Ok(found) => found,
                Err(PerformanceError::NotFound) => continue,
                Err(error) => return Err(refusal(error)),
            };
            let choices = performance
                .planning_choices(db, scope, company.id)
                .await
                .map_err(refusal)?;
            let held = Held(performance, db, scope, company.id);
            let mine = found.review.actor_user_id == scope.user();
            let mut correctable = mine
                && found.review.status == "released"
                && reports(&choices, found.review.employee_id)
                && held.allows(REVIEWS_SUBMIT).await;
            if correctable {
                correctable = !authored(performance, db, scope, company.id)
                    .await
                    .map_err(refusal)?
                    .iter()
                    .any(|review| review.supersedes_id == Some(id));
            }
            let mut row = json!(found);
            row["next"] = json!(review_next(
                &found.review.status,
                mine,
                correctable,
                held.allows(REVIEWS_APPROVE).await,
            ));
            trim_detail(&mut row);
            let mut rows = vec![row];
            page::name(&mut rows, "employee_id", "employee", &choices.names);
            page::without(&mut rows, &STAMPS);
            page::of_company(&mut rows, &company);
            return Ok(rows.remove(0).into());
        }
        Err(bilibi_agent_api::Error::NotFound)
    })
}

fn targets<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, PerformanceError>((
                performance.planning_records(db, scope, id).await?,
                performance.planning_choices(db, scope, id).await?,
            ))
        };
        let (planning, choices) = read.await.map_err(refusal)?;
        let reports: Vec<_> = choices.employees.iter().map(|report| report.id).collect();
        let mut found = planning.targets;
        found.extend(choices.targets);
        found.sort_by_key(|target| std::cmp::Reverse(target.id));
        found.dedup_by_key(|target| target.id);
        let held = Held(performance, db, scope, id);
        let submits = held.allows(KPIS_SUBMIT).await;
        let checks = held.allows(KPIS_REVIEW).await;
        let publishes = held.allows(KPIS_APPROVE).await;
        let superseded: Vec<_> = found.iter().filter_map(|t| t.supersedes_id).collect();
        let mut rows = page::rows(&found);
        for (row, target) in rows.iter_mut().zip(&found) {
            let mine = target.actor_user_id == scope.user();
            row["next"] = match target.status.as_str() {
                "proposed" if checks && !mine => json!(["people.performance.target.review"]),
                "reviewed" if publishes && !mine && !target.confidential => {
                    json!(["people.performance.target.publish"])
                }
                "published"
                    if submits
                        && reports.contains(&target.employee_id)
                        && !superseded.contains(&target.id) =>
                {
                    json!(["people.performance.target.amend"])
                }
                _ => json!([]),
            };
        }
        page::name(&mut rows, "employee_id", "employee", &choices.names);
        page::name(
            &mut rows,
            "definition_id",
            "definition",
            &planning
                .definitions
                .iter()
                .map(|definition| (definition.id, definition.name.clone()))
                .collect(),
        );
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status", "employee_id"]);
        page::during(&mut rows, input, "period_start", "period_end");
        page::search(&mut rows, input, &["employee"]);
        Ok(page::paged(rows, input))
    })
}

fn descriptions<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, PerformanceError>((
                performance.planning_records(db, scope, id).await?,
                performance.planning_choices(db, scope, id).await?,
            ))
        };
        let (planning, choices) = read.await.map_err(refusal)?;
        let manages = performance
            .allowed(db, scope, id, DESCRIPTIONS_MANAGE)
            .await;
        let mut rows = page::rows(&planning.descriptions);
        for row in &mut rows {
            row["next"] = if manages && row["status"] == "draft" {
                json!(["people.performance.description.publish"])
            } else {
                json!([])
            };
        }
        page::name(
            &mut rows,
            "position_id",
            "position",
            &choices
                .positions
                .iter()
                .map(|position| (position.id, position.name.clone()))
                .collect(),
        );
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status", "position_id"]);
        page::search(&mut rows, input, &["code", "position"]);
        Ok(page::paged(rows, input))
    })
}

fn planning<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let performance = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, PerformanceError>((
                performance.planning_records(db, scope, id).await?,
                performance.planning_choices(db, scope, id).await?,
            ))
        };
        let (planning, choices) = read.await.map_err(refusal)?;
        let submits = performance.allowed(db, scope, id, REVIEWS_SUBMIT).await;
        let mut definitions = page::rows(&planning.definitions);
        page::without(&mut definitions, &STAMPS);
        let superseded: Vec<_> = planning
            .observations
            .iter()
            .filter_map(|observation| observation.supersedes_id)
            .collect();
        let mut observations = page::rows(&planning.observations);
        for (row, observation) in observations.iter_mut().zip(&planning.observations) {
            row["next"] = if submits
                && reports(&choices, observation.employee_id)
                && !superseded.contains(&observation.id)
            {
                json!(["people.performance.observation.correct"])
            } else {
                json!([])
            };
        }
        page::name(&mut observations, "employee_id", "employee", &choices.names);
        page::without(&mut observations, &STAMPS);
        page::keep(&mut observations, input, &["employee_id"]);
        Ok(company.head(json!({
            "employees": choices.employees,
            "definitions": definitions,
            "observations": observations,
            "positions": choices.positions,
            "profiles": choices.profiles,
        })))
    })
}
