//! What the Leave pages show, as AI Connect reads.
use crate::{
    agent::{facade, refusal},
    Leave, LeaveType, MODULE, POLICIES_MANAGE, REQUESTS_APPROVE, SELF_VIEW, TYPE_STATUSES,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const REQUEST_STATUSES: [&str; 5] = ["pending", "booked", "approved", "rejected", "cancelled"];
/// Who stored a request, which no Leave page names.
const STAMPS: [&str; 3] = [
    "requested_by_user_id",
    "decided_by_user_id",
    "cancelled_by_user_id",
];

static MY_READ: PageRead = PageRead::new(MODULE, my);
static WAITING_READ: PageRead = PageRead::opened_by(MODULE, "people.leave.request.decide", waiting);
static POLICY_READ: PageRead =
    PageRead::opened_by(MODULE, "people.leave.policy.type.create", policies);

pub(super) const MY: Operation = Operation {
    key: "people.leave.my.get",
    title: "My leave: balances, types and requests",
    summary: "Your leave balances, eligible leave types, approval mode, requests and balance history for booking or cancelling leave.",
    keywords: &["leave", "balance", "days", "left", "annual", "apply", "book", "holiday", "vacation", "time off", "my"],
    capability: SELF_VIEW,
    input: || page::input(json!({
        "status": page::one_of(&REQUEST_STATUSES),
        "on": page::date("Show balances for the leave year containing this date."),
        "leave_type_id": page::id("Only this leave type."),
    })),
    output: || page::returns("company_id, requires_approval, leave_year and its dates, balances [{leave_type: {id, code, name, unit, paid, balance_required, status}, available, balance, pending, taken, entitlement, ...}], requests [{id, leave_type_id, leave_type, starts_on, ends_on, day_part, quantity, unit, status, reason, decision_note, decided_by_name, approval_request, approval_pending, next}] (latest 50), entries and approvers (names of people who can approve leave requests when approval is on). people.leave.request.submit books leave directly when requires_approval is false, or submits to Workflow when true."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const WAITING: Operation = Operation {
    key: "people.leave.request.list",
    title: "Team leave",
    summary: "Leave within your team, pending by default. Choose away for booked and approved working dates.",
    keywords: &[
        "leave",
        "request",
        "pending",
        "waiting",
        "approval",
        "approve",
        "team",
        "who is away",
    ],
    capability: REQUESTS_APPROVE,
    input: || {
        page::paged_input(json!({
            "status": page::one_of(&["pending","booked","approved","rejected","cancelled","away"]),
            "employee_id": page::id("Only this employee."),
            "leave_type_id": page::id("Only this leave type."),
            "from": page::date("Only leave ending on or after this day."),
            "to": page::date("Only leave starting on or before this day."),
            "query": page::query("Part of an employee's name or number."),
        }))
    },
    output: || {
        page::returns_rows("Requests: {id, company_id, company, employee_id, employee_name, leave_type_id, leave_type, starts_on, ends_on, day_part, quantity, unit, reason, status, approval_request, approval, next}. When next offers people.leave.request.decide, approval supplies request, version, subject_version, routing_version, stage, seat, seats and reason_required for that decision. Earliest starts_on first across companies. Covers the 200 earliest-starting matching requests of each company.")
    },
    handler: Handler::Read(&WAITING_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const POLICY: Operation = Operation {
    key: "people.leave.policy.get",
    title: "Leave policies, types and rules",
    summary: "A company's leave types, entitlement versions, leave year, working days, backdating limit and carry-forward results.",
    keywords: &["leave", "policy", "type", "entitlement", "carry forward", "setup", "rules"],
    capability: POLICIES_MANAGE,
    input: || page::input(json!({
        "status": page::one_of(&TYPE_STATUSES),
        "leave_type_id": page::id("Only this leave type."),
    })),
    output: || page::returns("company_id, year_start_month, current_leave_year, working_weekdays (1 is Monday), backdate_days, types [{id, code, name, unit, paid, balance_required, status}], policies [{id, leave_type_id, leave_type, version, effective_from, effective_to, entitlement, carry_forward_cap}], carried_forward_count from last year and carry_forward_skipped {total, skips}."),
    handler: Handler::Read(&POLICY_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn type_names(types: &[LeaveType]) -> BTreeMap<i64, String> {
    types
        .iter()
        .map(|kind| (kind.id, kind.name.clone()))
        .collect()
}

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let leave = facade()?;
        let company = leave
            .workforce
            .own_company(db, scope, input, SELF_VIEW)
            .await?;
        let id = company.id();
        let read = async {
            Ok::<_, crate::LeaveError>((
                leave
                    .self_summary(
                        db,
                        scope,
                        id,
                        input["on"].as_str().and_then(|v| v.parse().ok()),
                    )
                    .await?,
                leave.self_requests(db, scope, id).await?,
                leave.today(db, scope, id).await?,
                leave.list_types(db, scope, id).await?,
                leave.requires_approval(db, scope, id).await?,
            ))
        };
        let (summary, requests, today, types, requires_approval) = read.await.map_err(refusal)?;
        let own = own_employee(leave, db, scope, id).await?;
        let approvers = if requires_approval {
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            leave
                .workforce
                .approvers(
                    &**client,
                    scope,
                    id,
                    REQUESTS_APPROVE,
                    Some(scope.user()),
                    own,
                )
                .await
                .map_err(|error| refusal(error.into()))?
        } else {
            Vec::new()
        };
        let names = type_names(&types);
        let mut rows = page::rows(&requests);
        for (row, request) in rows.iter_mut().zip(&requests) {
            let mut next = Vec::new();
            if request.status == "pending" && !request.approval_pending && requires_approval {
                next.push("people.leave.request.send");
            }
            if request.cancellable(today, scope.user()) {
                next.push("people.leave.request.cancel");
            }
            row["next"] = json!(next);
        }
        page::without(&mut rows, &STAMPS);
        page::name(&mut rows, "leave_type_id", "leave_type", &names);
        page::keep(&mut rows, input, &["status", "leave_type_id"]);
        let mut entries = page::rows(&summary.entries);
        page::name(&mut entries, "leave_type_id", "leave_type", &names);
        page::keep(&mut entries, input, &["leave_type_id"]);
        let wanted = input["leave_type_id"].as_i64();
        let balances: Vec<_> = summary
            .balances
            .iter()
            .filter(|balance| wanted.is_none_or(|id| balance.leave_type.id == id))
            .collect();
        Ok(company.head(json!({
            "requires_approval": requires_approval,
            "leave_year": summary.leave_year,
            "starts_on": summary.starts_on.to_string(),
            "ends_on": summary.ends_on.to_string(),
            "balances": balances,
            "requests": rows,
            "entries": entries,
            "approvers": approvers,
        })))
    })
}

fn waiting<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let leave = facade()?;
        let mut all = Vec::new();
        for company in page::companies(db, scope, input, REQUESTS_APPROVE).await? {
            let (requests, _) = leave
                .team_requests(
                    db,
                    scope,
                    company.id,
                    &crate::request_reads::TeamQuery {
                        status: input["status"].as_str().unwrap_or("pending"),
                        from: input["from"].as_str().and_then(|v| v.parse().ok()),
                        to: input["to"].as_str().and_then(|v| v.parse().ok()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(refusal)?;
            if requests.is_empty() {
                continue;
            }
            let types = leave
                .list_types(db, scope, company.id)
                .await
                .map_err(refusal)?;
            let mut rows = page::rows(&requests);
            for (row, pending) in rows.iter_mut().zip(&requests) {
                let detail = match pending.request.approval_request {
                    Some(wf_id) if pending.request.approval_pending => {
                        leave.workflow.approval_detail(db, scope, wf_id).await.ok()
                    }
                    _ => None,
                };
                if let Some((item, seat)) = detail.and_then(|item| {
                    let seat = item.seats.first()?.clone();
                    Some((item, seat))
                }) {
                    let stage = item
                        .request
                        .stages
                        .get(item.request.stage_index)
                        .map_or("", |s| s.key.as_str());
                    row["approval"] = json!({
                        "request": item.request.id,
                        "version": item.request.version,
                        "subject_version": item.subject_version,
                        "routing_version": item.request.routing_version,
                        "stage": stage,
                        "seat": seat,
                        "seats": item.seats,
                        "reason_required": item.approval_reason_required,
                    });
                    row["next"] = json!(["people.leave.request.decide"]);
                } else {
                    row["approval"] = Value::Null;
                    row["next"] = json!([]);
                }
            }
            page::name(
                &mut rows,
                "leave_type_id",
                "leave_type",
                &type_names(&types),
            );
            page::without(&mut rows, &STAMPS);
            page::of_company(&mut rows, &company);
            all.extend(rows);
        }
        page::keep(&mut all, input, &["employee_id", "leave_type_id"]);
        page::during(&mut all, input, "starts_on", "ends_on");
        page::search(&mut all, input, &["employee_name"]);
        all.sort_by(|a, b| a["starts_on"].as_str().cmp(&b["starts_on"].as_str()));
        Ok(page::paged(all, input))
    })
}

async fn own_employee(
    leave: &Leave,
    db: &Db,
    scope: &Scope,
    company: i64,
) -> bilibi_agent_api::Result<Option<i64>> {
    let client = db.get().await.map_err(bilibi_database::Error::from)?;
    leave
        .workforce
        .linked_employee(&**client, scope, company)
        .await
        .map_err(|error| refusal(error.into()))
}

fn policies<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let leave = facade()?;
        let company = PageCompany::of(db, scope, input, POLICIES_MANAGE).await?;
        let id = company.id();
        let read = async {
            let rules = leave.rules(db, scope, id).await?;
            let year = rules.leave_year(leave.today(db, scope, id).await?);
            Ok::<_, crate::LeaveError>((
                rules,
                year,
                leave.request_rules(db, scope, id).await?,
                leave.list_types(db, scope, id).await?,
                leave.list_policies(db, scope, id).await?,
                leave.carried_forward_count(db, scope, id, year - 1).await?,
                leave.carry_forward_skipped(db, scope, id).await?,
            ))
        };
        let (rules, year, request_rules, types, versions, carried, skipped) =
            read.await.map_err(refusal)?;
        let mut policies = page::rows(&versions);
        page::name(
            &mut policies,
            "leave_type_id",
            "leave_type",
            &type_names(&types),
        );
        page::keep(&mut policies, input, &["leave_type_id"]);
        let wanted = input["leave_type_id"].as_i64();
        let mut kinds = page::rows(&types);
        kinds.retain(|kind| wanted.is_none_or(|id| kind["id"] == id));
        page::keep(&mut kinds, input, &["status"]);
        Ok(company.head(json!({
            "year_start_month": rules.year_start_month,
            "current_leave_year": year,
            "working_weekdays": request_rules.working_weekdays,
            "backdate_days": request_rules.backdate_days,
            "types": kinds,
            "policies": policies,
            "carried_forward_count": carried,
            "carry_forward_skipped": skipped,
        })))
    })
}
