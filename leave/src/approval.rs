//! Workflow owns company leave approval rules, routing and votes. Leave owns
//! balance cover, date-slot reservations and the ledger.
use crate::{Leave, LeaveError, APPROVAL_MANAGE, MODULE, REQUESTS_APPROVE, SELF_VIEW};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::{AccountIdentity, Authentication, Scope};
use bilibi_workflow::{
    ApprovalAccess, ApprovalAdapter, ApprovalCase, ApprovalDecisionAction, ApprovalFact,
    ApprovalFactKind, ApprovalIdentities, ApprovalMode, ApprovalOutcome, ApprovalPolicy,
    ApprovalSeat, ApprovalSelector, ApprovalStage, ApprovalSubject, ApprovalSummary, Load,
    Operation, OwnerFuture, Request, Subject, SubjectAdapter,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use tokio_postgres::Transaction;

pub(crate) const CASE_KEY: &str = "people.leave.request";
const LEAVE_CASE: ApprovalCase = ApprovalCase {
    key: CASE_KEY,
    label: "Leave request",
    subject: CASE_KEY,
    process: CASE_KEY,
    decisions: &[ApprovalDecisionAction {
        label: "Leave approval",
        key: "people.leave.request.decide",
        capability: REQUESTS_APPROVE,
        contract: "people.leave.request.decide",
    }],
    default_policy,
    recall_capability: SELF_VIEW,
    delegation_capability: REQUESTS_APPROVE,
    policy_capability: APPROVAL_MANAGE,
    review_capability: APPROVAL_MANAGE,
    policy_contract: "people.leave.request.rules",
    recall_contract: "people.leave.request.recall",
    delegation_contract: "people.leave.request.delegate",
    revoke_contract: "people.leave.request.revoke",
    review_contract: "people.leave.request.review",
    facts: &[
        ("leave_type", ApprovalFactKind::Code),
        ("quantity", ApprovalFactKind::Decimal),
    ],
    relationships: &[],
    required_capabilities: &[REQUESTS_APPROVE],
    distinct_stages: false,
    approval_reason: false,
    reason_characters: 500,
    reason_bytes: 2000,
    allow_preparer: false,
    delegation: false,
    forbid_impersonation: true,
    step_up: None,
};

fn default_policy(case: &ApprovalCase) -> ApprovalPolicy {
    ApprovalPolicy {
        stages: vec![ApprovalStage {
            key: "review".into(),
            label: "Review".into(),
            mode: ApprovalMode::All,
            seats: vec![ApprovalSeat {
                key: "reviewer".into(),
                label: "Reviewer".into(),
                capability: REQUESTS_APPROVE.into(),
                selector: ApprovalSelector::Capability,
                delegation: case.delegation,
                reminder_hours: None,
                escalation_hours: None,
                escalation: None,
            }],
        }],
        rules: vec![],
        distinct_stages: case.distinct_stages,
        approval_reason: case.approval_reason,
        allow_preparer: false,
    }
}

bilibi_people_workforce::declare_approval_case_with_reads!(
    contracts,
    "people/leave",
    LEAVE_CASE,
    policy: "people.leave.request.rules",
    recall: "people.leave.request.recall",
    delegation: "people.leave.request.delegate",
    revoke: "people.leave.request.revoke",
    review: "people.leave.request.review",
    step_up: &[],
    decision_input: || json!({"type": "object", "properties": {}}),
    reads: [crate::agent_reads::WAITING],
    decisions: [(
        DECIDE,
        "people.leave.request.decide",
        "people.leave.request.decide",
        "people.leave.requests.approve"
    )]
);

inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_workflow::CONTRIBUTIONS,
        "people/leave.request.subject",
        bilibi_module_registry::Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &bilibi_workflow::Contribution::Subject {
            key: CASE_KEY,
            aliases: &[],
            adapter: &Requests,
        },
    )
}

pub(super) fn bind(
    leave: Arc<Leave>,
    authentication: Arc<Authentication>,
) -> bilibi_module_registry::Result<()> {
    let engine = leave.workflow.clone();
    engine.bind_approval_case(
        MODULE,
        CASE_KEY,
        Arc::new(Reviews {
            leave,
            authentication,
        }),
    )?;
    contracts::bind(engine)
}

struct Requests;

fn fact_i64(subject: &Subject, key: &str) -> Result<i64> {
    subject.facts[key].as_i64().ok_or(Error::Invalid)
}

pub(crate) fn refusal(error: LeaveError) -> Error {
    match error {
        LeaveError::Unauthorized | LeaveError::CompanyArchived | LeaveError::SelfApproval => {
            Error::Forbidden
        }
        LeaveError::NotFound => Error::NotFound,
        LeaveError::NoteRequired | LeaveError::InvalidDecision => Error::Invalid,
        LeaveError::Failed(error) => error,
        _ => Error::Conflict,
    }
}

async fn load(sql: &Transaction<'_>, tenant: i64, id: i64, mode: Load) -> Result<Subject> {
    let lock = if matches!(mode, Load::Lock) {
        " FOR UPDATE OF a"
    } else {
        ""
    };
    let row = sql
        .query_opt(
            &format!(
                "SELECT a.company_id, a.employee_id, a.requested_by_user_id, a.decided_by_user_id,
                        a.status, a.approval_round, a.approval_pending
                   FROM people_leave_applications a
                  WHERE a.tenant_id = $1 AND a.id = $2{lock}"
            ),
            &[&tenant, &id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Subject {
        id,
        tenant,
        status: row.get("status"),
        version: row.get("approval_round"),
        facts: json!({
            "company": row.get::<_, i64>("company_id"),
            "employee_id": row.get::<_, i64>("employee_id"),
            "requested_by": row.get::<_, i64>("requested_by_user_id"),
            "decided_by": row.get::<_, Option<i64>>("decided_by_user_id"),
            "pending": row.get::<_, bool>("approval_pending"),
        }),
    })
}

async fn authorize_active(
    sql: &Transaction<'_>,
    scope: &Scope,
    company: i64,
    keys: &[&str],
) -> Result<()> {
    let mut last = Error::Forbidden;
    for key in keys {
        match authorization::authorize_company(sql, scope, company, key).await {
            Ok(summary) if !summary.archived => return Ok(()),
            Ok(_) => return Err(Error::Forbidden),
            Err(error) => last = refusal(error.into()),
        }
    }
    Err(last)
}

async fn authorize_any(
    sql: &Transaction<'_>,
    scope: &Scope,
    company: i64,
    keys: &[&str],
) -> Result<()> {
    let mut last = Error::Forbidden;
    for key in keys {
        match authorization::authorize(sql, scope, company, key).await {
            Ok(_) => return Ok(()),
            Err(error) => last = refusal(error.into()),
        }
    }
    Err(last)
}

impl SubjectAdapter for Requests {
    fn maintenance_load<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        id: i64,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(load(sql, scope.tenant(), id, Load::Lock))
    }
    fn load<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        id: i64,
        mode: Load,
    ) -> OwnerFuture<'a, Subject> {
        Box::pin(load(sql, scope.tenant(), id, mode))
    }
    fn authorize<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        op: Operation,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            if scope.impersonator().is_some()
                || scope.principal().is_some()
                || !matches!(
                    op,
                    Operation::Read
                        | Operation::ExecuteAction
                        | Operation::StartRun
                        | Operation::ReadRun
                        | Operation::ReconcileRun
                        | Operation::CompleteWork
                )
            {
                return Err(Error::Forbidden);
            }
            let company = fact_i64(subject, "company")?;
            authorize_any(
                sql,
                scope,
                company,
                &[REQUESTS_APPROVE, SELF_VIEW, APPROVAL_MANAGE],
            )
            .await
        })
    }
    fn persist<'a>(
        &'a self,
        _: &'a Transaction<'_>,
        _: &'a Scope,
        _: &'a Subject,
        _: &'a str,
        _: &'a Request,
    ) -> OwnerFuture<'a, Vec<Change>> {
        Box::pin(async { Err(Error::Forbidden) })
    }
}

struct Reviews {
    leave: Arc<Leave>,
    authentication: Arc<Authentication>,
}

fn open(subject: &Subject, pending: bool) -> Result<()> {
    if subject.status != "pending" || subject.facts["pending"] != pending {
        return Err(Error::Conflict);
    }
    Ok(())
}

impl Reviews {
    async fn owns(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        subject: &Subject,
    ) -> Result<bool> {
        let employee = fact_i64(subject, "employee_id")?;
        let requester = fact_i64(subject, "requested_by")?;
        match self
            .leave
            .workforce
            .authorize_self(sql, scope, company, SELF_VIEW)
            .await
        {
            Ok(me) => Ok(me.employee_id == employee),
            Err(
                bilibi_people_workforce::WorkforceError::Unauthorized
                | bilibi_people_workforce::WorkforceError::NotFound
                | bilibi_people_workforce::WorkforceError::NotLinked,
            ) => Ok(requester == scope.user()
                && authorization::allowed(sql, scope, company, SELF_VIEW).await),
            Err(error) => Err(refusal(error.into())),
        }
    }

    async fn routing(&self, sql: &Transaction<'_>, subject: &Subject) -> Result<ApprovalSubject> {
        let company = fact_i64(subject, "company")?;
        let employee_id = fact_i64(subject, "employee_id")?;
        let requested_by = fact_i64(subject, "requested_by")?;
        let row = sql
            .query_one(
                "SELECT t.code, a.quantity::numeric(10,2)::text
                   FROM people_leave_applications a
                   JOIN people_leave_catalog_types t
                     ON t.tenant_id = a.tenant_id AND t.company_id = a.company_id AND t.id = a.leave_type_id
                  WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.id = $3",
                &[&subject.tenant, &company, &subject.id],
            )
            .await?;
        let person = self
            .leave
            .workforce
            .employee_person(sql, subject.tenant, company, employee_id)
            .await
            .map_err(|e| refusal(e.into()))?
            .ok_or(Error::NotFound)?;
        let mut preparers = ApprovalIdentities::default();
        preparers.accounts.insert(requested_by);
        let mut beneficiaries = ApprovalIdentities::default();
        beneficiaries.people.insert(person);
        Ok(ApprovalSubject {
            company,
            revision: subject.version.to_string(),
            facts: BTreeMap::from([
                (
                    "leave_type".into(),
                    ApprovalFact::Code { value: row.get(0) },
                ),
                (
                    "quantity".into(),
                    ApprovalFact::Decimal { value: row.get(1) },
                ),
            ]),
            preparers,
            beneficiaries,
            label: format!("Leave request #{}", subject.id),
            url: format!("/people/leave/requests/{}?company_id={company}", subject.id),
            summary: vec![],
        })
    }

    async fn reaches(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        account: i64,
        employee: i64,
    ) -> Result<bool> {
        let other = match self
            .authentication
            .authenticate(sql, scope.tenant(), account, String::new())
            .await
        {
            Ok(other) => other,
            Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        };
        match authorization::authorize_company(sql, &other, company, REQUESTS_APPROVE).await {
            Ok(summary) => Ok(!summary.archived
                && self
                    .leave
                    .workforce
                    .team_contains(sql, &other, company, employee)
                    .await
                    .map_err(|e| refusal(e.into()))?),
            Err(
                bilibi_people_workforce::WorkforceError::Unauthorized
                | bilibi_people_workforce::WorkforceError::NotFound,
            ) => Ok(false),
            Err(error) => Err(refusal(error.into())),
        }
    }
}

impl ApprovalAdapter for Reviews {
    fn optional_approval(&self, case: &str) -> bool {
        case == CASE_KEY
    }
    fn authorize_company<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        company: i64,
        access: ApprovalAccess,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            match access {
                ApprovalAccess::Read => {
                    authorize_any(
                        sql,
                        scope,
                        company,
                        &[REQUESTS_APPROVE, SELF_VIEW, APPROVAL_MANAGE],
                    )
                    .await
                }
                ApprovalAccess::Submit => {
                    authorize_active(
                        sql,
                        scope,
                        company,
                        &[SELF_VIEW, REQUESTS_APPROVE, APPROVAL_MANAGE],
                    )
                    .await
                }
                ApprovalAccess::Recall => {
                    let summary = authorization::authorize_company(sql, scope, company, SELF_VIEW)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    if summary.archived {
                        return Err(Error::Forbidden);
                    }
                    Ok(())
                }
                ApprovalAccess::Delegate => Err(Error::Forbidden),
                ApprovalAccess::Decide => {
                    let summary =
                        authorization::authorize_company(sql, scope, company, REQUESTS_APPROVE)
                            .await
                            .map_err(|e| refusal(e.into()))?;
                    if summary.archived {
                        return Err(Error::Forbidden);
                    }
                    Ok(())
                }
                ApprovalAccess::Policy | ApprovalAccess::Review => {
                    let summary =
                        authorization::authorize_company(sql, scope, company, APPROVAL_MANAGE)
                            .await
                            .map_err(|e| refusal(e.into()))?;
                    if summary.archived {
                        return Err(Error::Forbidden);
                    }
                    Ok(())
                }
            }
        })
    }
    fn inspect<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        access: ApprovalAccess,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(async move {
            let company = fact_i64(subject, "company")?;
            self.authorize_company(sql, scope, company, access).await?;
            let own = self.owns(sql, scope, company, subject).await?;
            match access {
                ApprovalAccess::Submit => {
                    let summary = authorization::authorize_company(sql, scope, company, SELF_VIEW)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    if summary.archived || !own {
                        return Err(Error::Forbidden);
                    }
                    open(subject, false)?;
                }
                ApprovalAccess::Recall => {
                    if !own {
                        return Err(Error::Forbidden);
                    }
                    open(subject, true)?;
                }
                ApprovalAccess::Decide => {
                    if !self
                        .leave
                        .workforce
                        .team_contains(sql, scope, company, fact_i64(subject, "employee_id")?)
                        .await
                        .map_err(|e| refusal(e.into()))?
                    {
                        return Err(Error::Forbidden);
                    }
                    open(subject, true)?;
                }
                ApprovalAccess::Read => {
                    let reviewer =
                        authorization::allowed(sql, scope, company, REQUESTS_APPROVE).await;
                    let manager =
                        authorization::allowed(sql, scope, company, APPROVAL_MANAGE).await;
                    if !own
                        && !manager
                        && (!reviewer
                            || !self
                                .leave
                                .workforce
                                .team_contains(
                                    sql,
                                    scope,
                                    company,
                                    fact_i64(subject, "employee_id")?,
                                )
                                .await
                                .map_err(|e| refusal(e.into()))?)
                    {
                        return Err(Error::Forbidden);
                    }
                }
                _ => {}
            }
            let mut facts = self.routing(sql, subject).await?;
            if matches!(access, ApprovalAccess::Read) {
                if !own && subject.status != "pending" {
                    // Decided leave records stay private to their employee; return
                    // reviewers to the company queue instead of a 404 link.
                    facts.url = format!("/people/leave/requests?company_id={company}");
                }
                let decided_by = subject.facts["decided_by"].as_i64();
                if own || subject.status == "pending" || decided_by == Some(scope.user()) {
                    facts.summary = self
                        .leave
                        .approval_summary_on(sql, scope, company, subject.id)
                        .await
                        .map_err(refusal)?;
                }
            }
            Ok(facts)
        })
    }
    fn cover_candidate<'a>(
        &'a self,
        _: &'a Transaction<'_>,
        _: &'a Scope,
        _: i64,
        _: i64,
        _: &'a AccountIdentity,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn candidate<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        target: i64,
        account: i64,
        _: &'a AccountIdentity,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(async move {
            if target != fact_i64(subject, "company")? {
                return Ok(false);
            }
            self.reaches(
                sql,
                scope,
                target,
                account,
                fact_i64(subject, "employee_id")?,
            )
            .await
        })
    }
    fn maintenance<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        _: &'a bilibi_authz::SystemScope,
        subject: &'a Subject,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(self.routing(sql, subject))
    }
    fn relationship<'a>(
        &'a self,
        _: &'a Transaction<'_>,
        _: &'a Scope,
        _: &'a Subject,
        _: &'a str,
        _: i64,
    ) -> OwnerFuture<'a, bool> {
        Box::pin(async { Err(Error::Invalid) })
    }
    fn authorize_control<'a>(
        &'a self,
        _: &'a Transaction<'_>,
        _: &'a Scope,
        _: &'a Subject,
        _: &'a str,
        _: &'a str,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async { Err(Error::Forbidden) })
    }
    fn validate_saved<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        _: &'a Scope,
        subject: &'a Subject,
        ids: &'a ApprovalIdentities,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            open(subject, true)?;
            let routed = self.routing(sql, subject).await?;
            if routed.preparers.overlaps(ids) || routed.beneficiaries.overlaps(ids) {
                return Err(Error::Forbidden);
            }
            Ok(())
        })
    }
    fn apply_in<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        subject: &'a Subject,
        outcome: ApprovalOutcome,
        reason: &'a str,
        _: &'a Value,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            open(subject, true)?;
            self.leave
                .apply_review(
                    tx,
                    scope,
                    fact_i64(subject, "company")?,
                    subject.id,
                    outcome,
                    reason,
                )
                .await
                .map_err(refusal)
        })
    }
}

pub(crate) fn summary_items(
    employee: String,
    leave_type: String,
    dates: String,
    quantity: String,
    reason: Option<String>,
) -> Vec<ApprovalSummary> {
    let mut items = vec![
        ApprovalSummary {
            label: "Employee".into(),
            value: employee,
        },
        ApprovalSummary {
            label: "Leave type".into(),
            value: leave_type,
        },
        ApprovalSummary {
            label: "Dates".into(),
            value: dates,
        },
        ApprovalSummary {
            label: "Quantity".into(),
            value: quantity,
        },
    ];
    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
        items.push(ApprovalSummary {
            label: "Reason".into(),
            value: reason,
        });
    }
    items
}
