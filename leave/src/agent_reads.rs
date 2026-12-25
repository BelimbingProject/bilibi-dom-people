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

const REQUEST_STATUSES: [&str; 4] = ["pending", "approved", "rejected", "cancelled"];
/// Who stored a request, which no Leave page names.
const STAMPS: [&str; 3] = [
    "requested_by_user_id",
    "decided_by_user_id",
    "cancelled_by_user_id",
];

static MY_READ: PageRead = PageRead::new(MODULE, my);
static WAITING_READ: PageRead =
    PageRead::opened_by(MODULE, "people.leave.request.approve", waiting);
static POLICY_READ: PageRead =
    PageRead::opened_by(MODULE, "people.leave.policy.type.create", policies);

pub(super) const MY: Operation = Operation {
    key: "people.leave.my.get",
    title: "My leave: balances, types and requests",
    summary: "The signed-in person's leave balances, the leave types they can ask for, their requests and this year's balance history. Read it before applying for leave or cancelling a request.",
    keywords: &["leave", "balance", "days", "left", "annual", "apply", "holiday", "vacation", "time off", "my"],
    capability: SELF_VIEW,
    input: || page::input(json!({
        "status": page::one_of(&REQUEST_STATUSES),
        "leave_type_id": page::id("Only this leave type."),
    })),
    output: || page::returns("company_id, leave_year and its dates, balances [{leave_type: {id, code, name, unit, paid, balance_required, status}, available, balance, pending, taken, entitlement, ...}], requests [{id, leave_type_id, leave_type, starts_on, ends_on, day_part, quantity, unit, status, reason, decision_note, next}] (latest 50), entries and approvers (names of people who can approve leave requests in this company). people.leave.request.submit takes leave_type.id of an active type. next lists the operations open on a request now."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const WAITING: Operation = Operation {
    key: "people.leave.request.list",
    title: "Leave requests waiting for approval",
    summary: "Leave requests the signed-in person can approve or reject, in every company they approve for, earliest start first.",
    keywords: &["leave", "request", "pending", "waiting", "approval", "approve", "team", "who is away"],
    capability: REQUESTS_APPROVE,
    input: || page::paged_input(json!({
        "employee_id": page::id("Only this employee."),
        "leave_type_id": page::id("Only this leave type."),
        "from": page::date("Only leave ending on or after this day."),
        "to": page::date("Only leave starting on or before this day."),
        "query": page::query("Part of an employee's name or number."),
    })),
    output: || page::returns_rows("Requests: {id, company_id, company, employee_id, employee_name, leave_type_id, leave_type, starts_on, ends_on, day_part, quantity, unit, reason, status, next}. id is the request_id to decide on. next is empty on the person's own request, which someone else decides. Earliest starts_on first across companies. Covers only the 200 earliest-starting pending requests of each company."),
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
                leave.self_summary(db, scope, id, None).await?,
                leave.self_requests(db, scope, id).await?,
                leave.today(db, scope, id).await?,
                leave.list_types(db, scope, id).await?,
            ))
        };
        let (summary, requests, today, types) = read.await.map_err(refusal)?;
        let own = own_employee(leave, db, scope, id).await?;
        let approvers = {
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
        };
        let names = type_names(&types);
        let mut rows = page::rows(&requests);
        for (row, request) in rows.iter_mut().zip(&requests) {
            row["next"] = if request.cancellable(today) {
                json!(["people.leave.request.cancel"])
            } else {
                json!([])
            };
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
            let requests = leave
                .pending_requests(db, scope, company.id)
                .await
                .map_err(refusal)?;
            if requests.is_empty() {
                continue;
            }
            let types = leave
                .list_types(db, scope, company.id)
                .await
                .map_err(refusal)?;
            let own = own_employee(leave, db, scope, company.id).await?;
            let mut rows = page::rows(&requests);
            for (row, pending) in rows.iter_mut().zip(&requests) {
                row["next"] = if pending.request.decidable_by(scope.user(), own) {
                    json!([
                        "people.leave.request.approve",
                        "people.leave.request.reject"
                    ])
                } else {
                    json!([])
                };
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

/// The employee the account is linked to, who never decides their own leave.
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
