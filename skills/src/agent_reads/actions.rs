//! The Development actions and Skills policy pages.
use crate::{
    access,
    agent::{facade, refusal},
    Action, ActionGroup, SkillsError, ACTIONS_APPROVE, ACTIONS_MANAGE, ACTIONS_UPDATE,
    ACTIONS_VIEW, MODULE, POLICY_MANAGE, REASSESSMENTS_EXECUTE, REASSESSMENTS_SUBMIT,
    REMINDERS_SEND,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

static ACTIONS_READ: PageRead = PageRead::new(MODULE, list);
static PLANNING_READ: PageRead =
    PageRead::opened_by(MODULE, "people.skills.action.propose", planning);
static POLICY_READ: PageRead = PageRead::opened_by(MODULE, "people.skills.policy.update", policy);

pub(crate) const ACTIONS: Operation = Operation {
    key: "people.skills.action.list",
    title: "Development actions",
    summary: "Development actions the signed-in person can see, open ones unless group says closed, with what they can do next on each.",
    keywords: &["skills", "development", "action", "waiting", "approve", "overdue", "history", "owner"],
    capability: ACTIONS_VIEW,
    input: || page::paged_input(json!({
        "group": page::one_of(&["open", "closed"]),
        "mine": {"type": "boolean", "description": "true for only the actions this person owns."},
        "action_id": page::id("Only this action, open or closed, with its history."),
        "employee_id": page::id("Only actions for this employee."),
        "skill_id": page::id("Only this skill."),
        "status": page::query("Only this status, for example proposed for what waits for approval."),
        "due_by": page::date("Only actions due on or before this day."),
        "query": page::query("Part of an employee's or a skill's name, or of the objective."),
    })),
    output: || page::returns_rows("Actions: {id, company_id, company, employee_id, employee_name, skill_id, skill_name, action_type_id, type_name, status, objective, intervention, expected_evidence, owner_employee_id, owner_name, coordinator_name, provider_name, starting_level, target_level, start_on, due_on, reassessments [{id, assessed_on, assessed_level}], next}, and history [{event_type, from_status, to_status, comment, evidence, inserted_at}] when action_id is given."),
    handler: Handler::Read(&ACTIONS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const PLANNING: Operation = Operation {
    key: "people.skills.action_planning.get",
    title: "Choices for a development action",
    summary: "The action types, employees and skills a new development action is made from. Gaps to close are in people.skills.gap.list.",
    keywords: &["skills", "development", "action", "propose", "type", "owner", "coordinator"],
    capability: ACTIONS_MANAGE,
    input: || page::input(json!({})),
    output: || page::returns("company_id, action_types [{id, code, name, requires_provider}], employees [{id, name}] and skills [{id, code, name}]."),
    handler: Handler::Read(&PLANNING_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const POLICY: Operation = Operation {
    key: "people.skills.policy.get",
    title: "Skills policy, action types and reminders",
    summary: "A company's skills policy values, development action types, waiting reassessments, and the reminders due and sent.",
    keywords: &["skills", "policy", "reminder", "action type", "reassessment", "settings"],
    capability: POLICY_MANAGE,
    input: || page::input(json!({})),
    output: || page::returns("company_id, policy {reassessment_due_days, default_reassessment_months, reminder_window_days, backup_minimum, multiplier_critical, multiplier_essential, multiplier_development}, action_types [{id, code, name, requires_provider, active}], reassessments, reminders_due and reminders_sent. The last three are null without their own permission."),
    handler: Handler::Read(&POLICY_READ),
    channels: Channels::Every,
    step_up: &[],
};

/// The operations open on an action now, as its page offers them. A manager
/// uses the managed key; an owner without that permission uses their own.
fn next(action: &Action, approves: bool, manages: bool, owns: bool) -> Vec<&'static str> {
    let mut next = vec![];
    if approves && action.status == "proposed" {
        next.push("people.skills.action.approve");
    }
    if !manages && !owns {
        return next;
    }
    let pick = |managed, own| if manages { managed } else { own };
    let status = action.status.as_str();
    if ["not_started", "scheduled", "on_hold"].contains(&status) {
        next.push(pick(
            "people.skills.action.start_managed",
            "people.skills.action.start",
        ));
    }
    if ["not_started", "scheduled", "in_progress"].contains(&status) {
        next.push(pick(
            "people.skills.action.hold_managed",
            "people.skills.action.hold",
        ));
    }
    if ["not_started", "scheduled", "in_progress", "on_hold"].contains(&status) {
        next.push(pick(
            "people.skills.action.complete_managed",
            "people.skills.action.complete",
        ));
    }
    if status == "pending_reassessment" {
        next.push(pick(
            "people.skills.action.link_managed",
            "people.skills.action.link",
        ));
    }
    if !["completed", "cancelled"].contains(&status) {
        next.push(pick(
            "people.skills.action.cancel_managed",
            "people.skills.action.cancel",
        ));
    }
    next
}

fn list<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = PageCompany::of(db, scope, input, ACTIONS_VIEW).await?;
        let id = company.id();
        let wanted = input["action_id"].as_i64();
        let groups: &[ActionGroup] = match (wanted, input["group"].as_str()) {
            (Some(_), _) => &[ActionGroup::Open, ActionGroup::Closed],
            (None, Some("closed")) => &[ActionGroup::Closed],
            (None, _) => &[ActionGroup::Open],
        };
        let mut found = Vec::new();
        for group in groups {
            let rows = if input["mine"] == true {
                skills.owned_actions(db, scope, id, *group).await
            } else {
                skills.list_actions(db, scope, id, *group).await
            };
            found.extend(rows.map_err(refusal)?);
        }
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let can = |capability| authorization::allowed(&**client, scope, id, capability);
        let approves = can(ACTIONS_APPROVE).await;
        let manages = can(ACTIONS_MANAGE).await;
        let updates = can(ACTIONS_UPDATE).await;
        let own = skills
            .workforce
            .linked_employee(&**client, scope, id)
            .await
            .map_err(|error| refusal(error.into()))?;
        let mut rows = page::rows(&found);
        for (row, view) in rows.iter_mut().zip(&found) {
            let action = &view.action;
            let decides = approves
                && !access::concerns(scope, own, action.employee_id, action.created_by_user_id);
            let owns = updates && own == Some(action.owner_employee_id);
            row["next"] = json!(next(action, decides, manages, owns));
        }
        page::without(&mut rows, &["approved_by_user_id", "created_by_user_id"]);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["employee_id", "skill_id", "status"]);
        rows.retain(|row| {
            wanted.is_none_or(|id| row["id"] == id)
                && input["due_by"]
                    .as_str()
                    .is_none_or(|by| row["due_on"].as_str().is_some_and(|due| due <= by))
        });
        page::search(
            &mut rows,
            input,
            &["employee_name", "skill_name", "objective"],
        );
        if let (Some(action), Some(row)) = (wanted, rows.first_mut()) {
            let events = skills
                .action_events(db, scope, id, action)
                .await
                .map_err(refusal)?;
            let mut history = page::rows(&events);
            page::without(&mut history, &["action_id", "actor_user_id"]);
            row["history"] = json!(history);
        }
        Ok(page::paged(rows, input))
    })
}

fn planning<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        // The page itself opens with the view permission.
        let company = PageCompany::of(db, scope, input, ACTIONS_VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, SkillsError>((
                skills.action_people(db, scope, id).await?,
                skills.list_action_types(db, scope, id).await?,
                skills.list_skills(db, scope, id).await?,
            ))
        };
        let (employees, types, known) = read.await.map_err(refusal)?;
        let types: Vec<_> = types.into_iter().filter(|kind| kind.active).collect();
        let known: Vec<_> = known
            .iter()
            .filter(|skill| skill.active)
            .map(|skill| json!({"id": skill.id, "code": skill.code, "name": skill.name}))
            .collect();
        Ok(company.head(json!({
            "action_types": types,
            "employees": employees,
            "skills": known,
        })))
    })
}

fn policy<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = PageCompany::of(db, scope, input, POLICY_MANAGE).await?;
        let id = company.id();
        let read = async {
            Ok::<_, SkillsError>((
                skills.policy(db, scope, id).await?,
                skills.list_action_types(db, scope, id).await?,
            ))
        };
        let (policy, types) = read.await.map_err(refusal)?;
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let can = |capability| authorization::allowed(&**client, scope, id, capability);
        let mut reassessments = None;
        if can(REASSESSMENTS_SUBMIT).await || can(REASSESSMENTS_EXECUTE).await {
            let found = skills
                .pending_reassessments(db, scope, id)
                .await
                .map_err(refusal)?;
            let mut rows = page::rows(&found);
            page::without(&mut rows, &["requested_by_user_id", "performed_by_user_id"]);
            reassessments = Some(rows);
        }
        let (mut due, mut sent) = (None, None);
        if can(REMINDERS_SEND).await {
            due = Some(
                skills
                    .due_reminders(db, scope, id, None)
                    .await
                    .map_err(refusal)?,
            );
            sent = Some(
                skills
                    .reminder_ledger(db, scope, id, 300)
                    .await
                    .map_err(refusal)?,
            );
        }
        Ok(company.head(json!({
            "policy": policy,
            "action_types": types,
            "reassessments": reassessments,
            "reminders_due": due,
            "reminders_sent": sent,
        })))
    })
}
