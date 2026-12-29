//! What the Claims pages show, as AI Connect reads.
use crate::{
    agent::{facade, refusal},
    ClaimsError, QueueClaim, APPROVE, MANAGE, MODULE, REIMBURSE, REQUEST_STATUSES, SUBMIT,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

static MY_READ: PageRead = PageRead::opened_by(MODULE, "people.claims.request.submit", my);
static TEAM_READ: PageRead = PageRead::opened_by(MODULE, "people.claims.request.decide", team);
static HANDOFF_READ: PageRead =
    PageRead::opened_by(MODULE, "people.claims.handoff.create", handoff);
static SETUP_READ: PageRead = PageRead::opened_by(MODULE, "people.claims.category.create", setup);

pub(super) const MY: Operation = Operation {
    key: "people.claims.my.get",
    title: "My expense claims and what I can claim",
    summary: "Your open claim types, limits, receipt rules, approval mode and submitted expenses.",
    keywords: &[
        "claim",
        "expense",
        "receipt",
        "reimburse",
        "my",
        "claim type",
        "limit",
        "travel",
        "meal",
    ],
    capability: SUBMIT,
    input: || {
        page::input(json!({
            "status": page::one_of(&REQUEST_STATUSES),
            "claim_type_id": page::id("Only this claim type."),
            "incurred_on": page::date("Expense date for claim types and limits. Defaults to today."),
            "from": page::date("Only claims incurred on or after this day."),
            "to": page::date("Only claims incurred on or before this day."),
        }))
    },
    output: || {
        page::returns("company_id, requires_approval, employee {id, display_name, employee_number}, claim_types [{id, code, name, category_name, receipt_requirement, policy: {currency, per_claim_limit, monthly_limit, yearly_limit, receipt_threshold}}], claims [{id, claim_type_id, claim_type_name, incurred_on, amount, currency, description, receipt_number, status, approved_amount, decided_by_name, decision_reason, reimbursed_at, reimbursed_by_name, self_paid, approval_request, approval_pending, next}]. Pass requires_approval to people.claims.request.submit. False records the expense directly and true sends it for approval.")
    },
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const TEAM: Operation = Operation {
    key: "people.claims.request.list",
    title: "Team expense claims, waiting for approval or decided",
    summary: "Team expense claims across companies you review, with pending approvals and items ready for reimbursement.",
    keywords: &["claim", "expense", "pending", "waiting", "approval", "approve", "team", "reimburse"],
    capability: APPROVE,
    input: || page::paged_input(json!({
        "status": page::one_of(&REQUEST_STATUSES),
        "employee_id": page::id("Only this employee."),
        "claim_type_id": page::id("Only this claim type."),
        "from": page::date("Only claims incurred on or after this day."),
        "to": page::date("Only claims incurred on or before this day."),
        "query": page::query("Part of an employee's name or number, a receipt number or a description."),
    })),
    output: || page::returns_rows("Claims: {id, company_id, company, employee_id, employee_name, employee_number, claim_type_id, claim_type_name, category_name, incurred_on, amount, currency, description, receipt_number, duplicate_confirmed, status, approved_amount, decided_by_name, decision_reason, reimbursed_at, reimbursed_by_name, self_paid, handoff_batch_id, approval_request, approval, next}. When next offers people.claims.request.decide, approval supplies request, version, subject_version, routing_version, stage, seat, seats, reason_required and final_vote (only on the final vote, optional input.approved_amount approves a lower amount when paired with reason)."),
    handler: Handler::Read(&TEAM_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const HANDOFF: Operation = Operation {
    key: "people.claims.handoff.list",
    title: "Claims waiting for payment and payment batches",
    summary: "Approved claims waiting for hand-off by currency and recorded payment batches.",
    keywords: &[
        "claim",
        "batch",
        "hand-off",
        "payment",
        "reimburse",
        "approved",
        "finance",
    ],
    capability: REIMBURSE,
    input: || page::input(json!({"currency": page::query("Only this three-letter currency.")})),
    output: || {
        page::returns("company_id, own_payments [{id, amount, currency, next}] for people.claims.request.reimburse, waiting [{currency, request_count, total_amount}] for people.claims.handoff.create, and batches [{id, currency, unpaid_count, unpaid_total, created_at}]. Pass unpaid_count and unpaid_total to people.claims.handoff.reimburse for a positive balance. people.claims.request.list has the claims in them.")
    },
    handler: Handler::Read(&HANDOFF_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const SETUP: Operation = Operation {
    key: "people.claims.setup.get",
    title: "Claim setup: types, policies and assignments",
    summary: "Claim currencies, categories, types, dated policies and employee assignments for a company.",
    keywords: &["claim", "setup", "category", "type", "policy", "limit", "assignment", "currency"],
    capability: MANAGE,
    input: || page::input(json!({"claim_type_id": page::id("Only this claim type, its policies and its assignments.")})),
    output: || page::returns("company_id, currencies, categories [{id, code, name, active}], claim_types [{id, category_id, category, code, name, receipt_requirement, eligibility, active}], policies [{id, claim_type_id, claim_type, effective_from, effective_to, currency, per_claim_limit, monthly_limit, yearly_limit, receipt_threshold}], assignments [{id, code, name, effective_from, effective_to, claim_type_ids, employee_ids}] and employees [{id, employee_number, name}] who can be assigned."),
    handler: Handler::Read(&SETUP_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let claims = facade()?;
        let company = claims
            .workforce
            .own_company(db, scope, input, SUBMIT)
            .await?;
        let id = company.id();
        let status = input["status"].as_str().unwrap_or("");
        let incurred_on = input["incurred_on"]
            .as_str()
            .map(str::parse)
            .transpose()
            .map_err(|_| bilibi_database::Error::Invalid)?;
        let read = async {
            Ok::<_, ClaimsError>((
                claims.self_service_employee(db, scope, id).await?,
                {
                    let client = db.get().await.map_err(bilibi_database::Error::from)?;
                    claims
                        .self_open_claim_types_on(&**client, scope, id, incurred_on)
                        .await?
                },
                claims
                    .requests(db, scope, id, false, status, None, None)
                    .await?,
                claims.requires_approval(db, scope, id).await?,
            ))
        };
        let (employee, open, requests, requires_approval) = read.await.map_err(refusal)?;
        let pays = {
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            authorization::allowed(&**client, scope, id, REIMBURSE).await
        };
        let mut rows = claim_rows(&requests, |claim| {
            if claim.request.status == "submitted"
                && (!claim.request.approval_pending || scope.impersonator().is_none())
            {
                vec!["people.claims.request.withdraw"]
            } else if pays
                && claim.request.status == "approved"
                && claim.request.allows_self_payment(requires_approval)
                && scope.impersonator().is_none()
            {
                vec!["people.claims.request.reimburse"]
            } else {
                vec![]
            }
        });
        page::keep(&mut rows, input, &["claim_type_id"]);
        page::during(&mut rows, input, "incurred_on", "incurred_on");
        Ok(company.head(json!({
            "requires_approval": requires_approval,
            "employee": employee,
            "claim_types": open,
            "claims": rows,
        })))
    })
}

fn team<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let claims = facade()?;
        let status = input["status"].as_str().unwrap_or("");
        let mut all = Vec::new();
        for company in page::companies(db, scope, input, APPROVE).await? {
            let requests = claims
                .requests(
                    db,
                    scope,
                    company.id,
                    true,
                    status,
                    input["employee_id"].as_i64(),
                    None,
                )
                .await
                .map_err(refusal)?;
            if requests.is_empty() {
                continue;
            }
            let requires_approval = claims
                .requires_approval(db, scope, company.id)
                .await
                .map_err(refusal)?;
            let (own, pays, payment_employee) = {
                let client = db.get().await.map_err(bilibi_database::Error::from)?;
                let own = claims
                    .workforce
                    .linked_employee(&**client, scope, company.id)
                    .await
                    .map_err(|error| refusal(error.into()))?;
                let pays = scope.impersonator().is_none()
                    && authorization::allowed(&**client, scope, company.id, REIMBURSE).await;
                let payment_employee = if pays && own.is_some() && !requires_approval {
                    claims
                        .workforce
                        .self_employee(&**client, scope, company.id)
                        .await
                        .ok()
                        .map(|employee| employee.employee_id)
                } else {
                    None
                };
                (own, pays, payment_employee)
            };
            let mut rows = claim_rows(&requests, |_| vec![]);
            for (row, claim) in rows.iter_mut().zip(&requests) {
                let is_own = claim.request.is_own(scope.user(), own);
                row["approval"] = Value::Null;
                if !is_own && claim.request.status == "submitted" && claim.request.approval_pending
                {
                    row["approval_candidate"] = json!(claim.request.approval_request);
                }
                row["next"] = match claim.request.status.as_str() {
                    "submitted"
                        if !claim.request.approval_pending
                            && claim.request.approval_request.is_none()
                            && !is_own =>
                    {
                        json!([
                            "people.claims.request.approve",
                            "people.claims.request.reject",
                        ])
                    }
                    "approved"
                        if pays
                            && (!is_own
                                || (payment_employee == Some(claim.request.employee_id)
                                    && claim.request.allows_self_payment(requires_approval))) =>
                    {
                        json!(["people.claims.request.reimburse"])
                    }
                    _ => json!([]),
                };
            }
            page::of_company(&mut rows, &company);
            all.extend(rows);
        }
        page::keep(&mut all, input, &["claim_type_id"]);
        page::during(&mut all, input, "incurred_on", "incurred_on");
        page::search(
            &mut all,
            input,
            &[
                "employee_name",
                "employee_number",
                "receipt_number",
                "description",
            ],
        );
        all.sort_by_key(|row| row["id"].as_i64());
        if status != "submitted" {
            all.reverse();
        }
        let total = all.len();
        let mut rows = page::window(all, input);
        for row in &mut rows {
            let candidate = row
                .as_object_mut()
                .and_then(|fields| fields.remove("approval_candidate"));
            if let Some(id) = candidate.and_then(|id| id.as_i64()) {
                if let Some(target) = claims.approval_vote_target(db, scope, id).await {
                    row["approval"] = json!({
                        "request": target.request,
                        "version": target.version,
                        "subject_version": target.subject_version,
                        "routing_version": target.routing_version,
                        "stage": target.stage,
                        "seat": target.seat,
                        "seats": target.seats,
                        "reason_required": target.reason_required,
                        "final_vote": target.final_vote,
                    });
                    row["next"] = json!(["people.claims.request.decide"]);
                }
            }
        }
        Ok(page::shown(rows, total, input))
    })
}

fn claim_rows(
    claims: &[QueueClaim],
    next: impl Fn(&QueueClaim) -> Vec<&'static str>,
) -> Vec<Value> {
    let mut rows = page::rows(claims);
    for (row, claim) in rows.iter_mut().zip(claims) {
        row["next"] = json!(next(claim));
    }
    page::without(
        &mut rows,
        &[
            "submitted_by_actor_id",
            "decided_by_actor_id",
            "withdrawn_by_actor_id",
            "reimbursed_by_actor_id",
        ],
    );
    rows
}

fn handoff<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let claims = facade()?;
        let company = PageCompany::of(db, scope, input, REIMBURSE).await?;
        let read = async {
            Ok::<_, ClaimsError>((
                claims.handoff_waiting(db, scope, company.id()).await?,
                claims.handoff_payments(db, scope, company.id()).await?,
            ))
        };
        let (waiting, batches) = read.await.map_err(refusal)?;
        let mut waiting = page::rows(&waiting);
        let mut batches = page::rows(&batches);
        page::keep(&mut waiting, input, &["currency"]);
        page::keep(&mut batches, input, &["currency"]);
        let own = claims
            .own_payments(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut payments: Vec<_> = own
            .iter()
            .map(|claim| {
                let mut row = claim.request.payment_summary();
                row["next"] = json!(["people.claims.request.reimburse"]);
                row
            })
            .collect();
        page::keep(&mut payments, input, &["currency"]);
        Ok(company.head(json!({"waiting": waiting, "batches": batches, "own_payments": payments})))
    })
}

fn setup<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let claims = facade()?;
        let company = PageCompany::of(db, scope, input, MANAGE).await?;
        let id = company.id();
        let read = async {
            Ok::<_, ClaimsError>((
                claims.currencies(db, scope, id).await?,
                claims.categories(db, scope, id).await?,
                claims.claim_types(db, scope, id).await?,
                claims.policies(db, scope, id).await?,
                claims.assignments(db, scope, id).await?,
                claims.assignable_employees(db, scope, id).await?,
            ))
        };
        let (currencies, categories, types, policies, assignments, employees) =
            read.await.map_err(refusal)?;
        let wanted = input["claim_type_id"].as_i64();
        let mut kinds = page::rows(&types);
        page::name(
            &mut kinds,
            "category_id",
            "category",
            &categories.iter().map(|c| (c.id, c.name.clone())).collect(),
        );
        kinds.retain(|kind| wanted.is_none_or(|id| kind["id"] == id));
        let mut policies = page::rows(&policies);
        page::name(
            &mut policies,
            "claim_type_id",
            "claim_type",
            &types.iter().map(|t| (t.id, t.name.clone())).collect(),
        );
        page::keep(&mut policies, input, &["claim_type_id"]);
        let assignments: Vec<_> = assignments
            .into_iter()
            .filter(|row| wanted.is_none_or(|id| row.claim_type_ids.contains(&id)))
            .collect();
        Ok(company.head(json!({
            "currencies": currencies,
            "categories": categories,
            "claim_types": kinds,
            "policies": policies,
            "assignments": assignments,
            "employees": employees,
        })))
    })
}
