//! The My skills and Assessments pages. The facade limits every row to the
//! employees within the signed-in person's reach.
use super::permitted;
use crate::{
    agent::{facade, refusal},
    AssessmentFilters, SkillsError, ASSESSMENTS_SUBMIT, ASSESSMENTS_VIEW, MODULE,
    REASSESSMENTS_EXECUTE, REASSESSMENTS_SUBMIT, SELF_VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const STAMPS: [&str; 5] = [
    "assessor_user_id",
    "reviewed_by_user_id",
    "finalized_by_user_id",
    "requested_by_user_id",
    "performed_by_user_id",
];

static MY_READ: PageRead = PageRead::new(MODULE, my);
static ASSESSMENTS_READ: PageRead = PageRead::new(MODULE, list);
static GAPS_READ: PageRead = PageRead::new(MODULE, gaps);
static PLANNING_READ: PageRead = PageRead::new(MODULE, planning);

pub(crate) const MY: Operation = Operation {
    key: "people.skills.my.get",
    title: "My skills: levels, gaps and development actions",
    summary: "The signed-in person's assessed skills with required levels and gaps, their development actions, reassessments to come and reminders.",
    keywords: &["skills", "my", "level", "gap", "development", "reassessment", "reminder", "certificate"],
    capability: SELF_VIEW,
    input: || page::input(json!({})),
    output: || page::returns("company_id, employee_id, scores [{skill_id, skill_code, skill_name, current_level, required_level, gap, criticality, mandatory, assessed_on, valid_until, next_due_on, state}], actions [{id, skill_id, skill_name, status, objective, starting_level, target_level, start_on, due_on, ...}], reassessments [{id, skill_id, skill_name, due_on}] and reminders [{id, rule, skill_id, due_on, sent_at}], null without a company account."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const ASSESSMENTS: Operation = Operation {
    key: "people.skills.assessment.list",
    title: "Skill assessments, waiting or decided",
    summary: "Skill assessments of the employees the signed-in person can see. Set waiting to true for the ones that need this person now.",
    keywords: &["skills", "assessment", "waiting", "pending", "review", "verify", "finalise", "finalize", "returned"],
    capability: ASSESSMENTS_VIEW,
    input: || page::paged_input(json!({
        "waiting": {"type": "boolean", "description": "true for assessments this person can verify, finalise or correct now."},
        "status": page::one_of(&["pending_review", "verified", "returned", "finalized"]),
        "employee_id": page::id("Only this employee."),
        "skill_id": page::id("Only this skill."),
        "from": page::date("Only assessments made on or after this day."),
        "to": page::date("Only assessments made on or before this day."),
        "query": page::query("Part of an employee's or a skill's name."),
    })),
    output: || page::returns_rows("Assessments: {id, company_id, company, employee_id, employee_name, skill_id, skill_code, skill_name, assessed_level, required_level, gap, criticality, evidence, notes, assessed_on, valid_until, status, review_note, supersedes_assessment_id, next}. id is the assessment_id to decide on. next names people.skills.assessment.submit on a returned one the person can correct: send its id as supersedes_assessment_id. Covers the newest 200 that match status, employee_id and skill_id, and those waiting; from, to and query search only within them."),
    handler: Handler::Read(&ASSESSMENTS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const GAPS: Operation = Operation {
    key: "people.skills.gap.list",
    title: "Skill gaps",
    summary: "Employees whose assessed level is below what their position requires, mandatory and highest priority first.",
    keywords: &["skills", "gap", "below", "training need", "critical", "expired", "overdue"],
    capability: ASSESSMENTS_VIEW,
    input: || page::paged_input(json!({
        "employee_id": page::id("Only this employee."),
        "skill_id": page::id("Only this skill."),
        "criticality": page::one_of(&["critical", "essential", "development"]),
        "mandatory": {"type": "boolean", "description": "Only mandatory requirements, or only optional ones."},
        "state": page::one_of(&["current", "overdue", "expired"]),
        "query": page::query("Part of an employee's or a skill's name."),
    })),
    output: || page::returns_rows("Gaps: {assessment_id, company_id, company, employee_id, employee_name, skill_id, skill_code, skill_name, current_level, required_level, gap, criticality, mandatory, priority_score, assessed_on, valid_until, next_due_on, state}. assessment_id starts a development action with people.skills.action.propose. At most 500 in a company."),
    handler: Handler::Read(&GAPS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const PLANNING: Operation = Operation {
    key: "people.skills.assessment_planning.get",
    title: "Who and what to assess",
    summary: "The employees the signed-in person can assess, the active skills, reassessments waiting to be done, and critical skills with too few competent people.",
    keywords: &["skills", "assessment", "assess", "reassessment", "coverage", "backup", "planning"],
    capability: ASSESSMENTS_VIEW,
    input: || page::input(json!({
        "employee_id": page::id("Only reassessments of this employee."),
        "skill_id": page::id("Only reassessments of this skill."),
    })),
    output: || page::returns("company_id, employees [{id, name}], skills [{id, code, name}], reassessments [{id, employee_id, employee_name, skill_id, skill_name, reason, due_on, next}] whose id is the request_id to perform or cancel, and coverage [{skill_id, code, name, holders, minimum, covered}]. employees, reassessments and coverage are each null without their permission."),
    handler: Handler::Read(&PLANNING_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = skills
            .workforce
            .own_company(db, scope, input, SELF_VIEW)
            .await?;
        let id = company.id();
        let standing = skills.standing(db, scope, id).await.map_err(refusal)?;
        let inbox = permitted(skills.reminder_inbox(db, scope, id, 100).await)?;
        let reminders = inbox.map(|inbox| {
            let mut rows = page::rows(&inbox);
            page::without(
                &mut rows,
                &["recipient_user_id", "period_key", "state", "failure"],
            );
            rows
        });
        let mut answer = json!(standing);
        answer["reminders"] = json!(reminders);
        Ok(company.head(answer))
    })
}

fn list<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = PageCompany::of(db, scope, input, ASSESSMENTS_VIEW).await?;
        let id = company.id();
        let filters = AssessmentFilters {
            status: input["status"].as_str().map(str::to_owned),
            employee_id: input["employee_id"].as_i64(),
            skill_id: input["skill_id"].as_i64(),
        };
        let read = async {
            Ok::<_, SkillsError>((
                skills.assessment_queue(db, scope, id).await?,
                skills.list_assessments(db, scope, id, &filters).await?,
            ))
        };
        let (queue, register) = read.await.map_err(refusal)?;
        // Who the person can submit for, as the submit itself requires.
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let mut submits_for = Vec::new();
        if authorization::allowed(&**client, scope, id, ASSESSMENTS_SUBMIT).await {
            let found = skills.assessable(db, scope, id).await.map_err(refusal)?;
            submits_for.extend(found.iter().map(|employee| employee.id));
        }
        let mut open: BTreeMap<i64, Vec<&str>> = BTreeMap::new();
        let mut waiting = Vec::new();
        for (part, next) in [
            (
                &queue.review,
                vec![
                    "people.skills.assessment.verify",
                    "people.skills.assessment.return",
                ],
            ),
            (&queue.finalize, vec!["people.skills.assessment.finalize"]),
        ] {
            for view in part {
                open.insert(view.assessment.id, next.clone());
                waiting.push(view.clone());
            }
        }
        for view in &queue.returned {
            if submits_for.contains(&view.assessment.employee_id) {
                open.insert(view.assessment.id, vec!["people.skills.assessment.submit"]);
                waiting.push(view.clone());
            }
        }
        // The register holds the newest 200; what waits can be older.
        let mut views = match input["waiting"].as_bool() {
            Some(true) => waiting,
            Some(false) => register,
            None => {
                let mut all = register;
                all.extend(waiting);
                all.sort_by_key(|view| std::cmp::Reverse(view.assessment.id));
                all.dedup_by_key(|view| view.assessment.id);
                all
            }
        };
        if input["waiting"] == false {
            views.retain(|view| !open.contains_key(&view.assessment.id));
        }
        let mut rows = page::rows(&views);
        for (row, view) in rows.iter_mut().zip(&views) {
            row["next"] = json!(open.get(&view.assessment.id).cloned().unwrap_or_default());
        }
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status", "employee_id", "skill_id"]);
        page::during(&mut rows, input, "assessed_on", "assessed_on");
        page::search(&mut rows, input, &["employee_name", "skill_name"]);
        Ok(page::paged(rows, input))
    })
}

fn gaps<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, ASSESSMENTS_VIEW).await?;
        let gaps = facade()?
            .gaps(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut rows = page::rows(&gaps);
        page::without(&mut rows, &["id"]);
        page::of_company(&mut rows, &company.company);
        page::keep(
            &mut rows,
            input,
            &[
                "employee_id",
                "skill_id",
                "criticality",
                "mandatory",
                "state",
            ],
        );
        page::search(&mut rows, input, &["employee_name", "skill_name"]);
        Ok(page::paged(rows, input))
    })
}

fn planning<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = PageCompany::of(db, scope, input, ASSESSMENTS_VIEW).await?;
        let id = company.id();
        let known: Vec<_> = skills
            .list_skills(db, scope, id)
            .await
            .map_err(refusal)?
            .iter()
            .filter(|skill| skill.active)
            .map(|skill| json!({"id": skill.id, "code": skill.code, "name": skill.name}))
            .collect();
        // Each needs its own permission; the page leaves out what is refused.
        let employees = permitted(skills.assessable(db, scope, id).await)?;
        let requests = permitted(skills.pending_reassessments(db, scope, id).await)?;
        let today = {
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            crate::assessments::today(&**client, scope.tenant(), id).await?
        };
        let coverage = permitted(skills.coverage(db, scope, id, today).await)?;
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let performs = authorization::allowed(&**client, scope, id, REASSESSMENTS_EXECUTE).await;
        let requested = authorization::allowed(&**client, scope, id, REASSESSMENTS_SUBMIT).await;
        // Performing also submits an assessment, of a working employee other
        // than the person.
        let mut performs_for = Vec::new();
        if performs && authorization::allowed(&**client, scope, id, ASSESSMENTS_SUBMIT).await {
            let own = skills
                .workforce
                .linked_employee(&**client, scope, id)
                .await
                .map_err(|error| refusal(error.into()))?;
            let working = skills
                .workforce
                .employees(&**client, scope, id)
                .await
                .map_err(SkillsError::from)
                .and_then(|read| Ok(read.require_current()?))
                .map_err(refusal)?;
            performs_for.extend(
                working
                    .iter()
                    .filter_map(|employee| employee.reference.stable_id.parse::<i64>().ok())
                    .filter(|employee| own != Some(*employee)),
            );
        }
        let rows = requests.map(|requests| {
            let mut rows = page::rows(&requests);
            for (row, view) in rows.iter_mut().zip(&requests) {
                let mut next = vec![];
                if performs_for.contains(&view.request.employee_id) {
                    next.push("people.skills.reassessment.perform");
                }
                if performs {
                    next.push("people.skills.reassessment.cancel_managed");
                } else if requested && view.request.requested_by_user_id == scope.user() {
                    next.push("people.skills.reassessment.cancel");
                }
                row["next"] = json!(next);
            }
            page::without(&mut rows, &STAMPS);
            page::keep(&mut rows, input, &["employee_id", "skill_id"]);
            rows
        });
        Ok(company.head(json!({
            "employees": employees,
            "skills": known,
            "reassessments": rows,
            "coverage": coverage,
        })))
    })
}
