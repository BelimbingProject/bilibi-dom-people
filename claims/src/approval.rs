//! Workflow owns optional company claim approval rules, routing and votes.
//! Claims owns receipts, limits, partial amounts, events and payment hand-off.
use crate::{Claims, ClaimsError, APPROVAL_MANAGE, APPROVE, MODULE, REIMBURSE, SUBMIT};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::{AccountIdentity, Authentication, Scope};
use bilibi_workflow::{
    ApprovalAccess, ApprovalAdapter, ApprovalCase, ApprovalDecisionAction, ApprovalIdentities,
    ApprovalMode, ApprovalOutcome, ApprovalPolicy, ApprovalSeat, ApprovalSelector, ApprovalStage,
    ApprovalSubject, Load, Operation, OwnerFuture, Request, Subject, SubjectAdapter,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use tokio_postgres::Transaction;

pub(crate) const CASE_KEY: &str = "people.claims.request";

const CLAIMS_CASE: ApprovalCase = ApprovalCase {
    key: CASE_KEY,
    label: "Expense claim",
    subject: CASE_KEY,
    process: CASE_KEY,
    decisions: &[ApprovalDecisionAction {
        label: "Claim approval",
        key: "people.claims.request.decide",
        capability: APPROVE,
        contract: "people.claims.request.decide",
    }],
    default_policy,
    recall_capability: SUBMIT,
    delegation_capability: APPROVE,
    policy_capability: APPROVAL_MANAGE,
    review_capability: APPROVAL_MANAGE,
    policy_contract: "people.claims.request.rules",
    recall_contract: "people.claims.request.recall",
    delegation_contract: "people.claims.request.delegate",
    revoke_contract: "people.claims.request.revoke",
    review_contract: "people.claims.request.review",
    facts: &[],
    relationships: &[],
    required_capabilities: &[APPROVE],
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
                capability: APPROVE.into(),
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
    "people/claims",
    CLAIMS_CASE,
    policy: "people.claims.request.rules",
    recall: "people.claims.request.recall",
    step_up: &[],
    decision_input: || json!({
        "type": "object",
        "properties": {
            "approved_amount": { "type": "string", "description": "Only on the final vote. Give a reason to approve less than claimed." }
        }
    }),
    reads: [crate::agent_reads::TEAM],
    decisions: [(
        DECIDE,
        "people.claims.request.decide",
        "people.claims.request.decide",
        "people.claims.approve"
    )]
);

inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_workflow::CONTRIBUTIONS,
        "people/claims.request.subject",
        bilibi_module_registry::Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &bilibi_workflow::Contribution::Subject {
            key: CASE_KEY,
            aliases: &[],
            adapter: &Submissions,
        },
    )
}

pub(super) fn bind(
    claims: Arc<Claims>,
    authentication: Arc<Authentication>,
) -> bilibi_module_registry::Result<()> {
    let engine = claims.workflow.clone();
    engine.bind_approval_case(
        MODULE,
        CASE_KEY,
        Arc::new(Reviews {
            claims,
            authentication,
        }),
    )?;
    contracts::bind(engine)
}

struct Submissions;

fn fact_i64(subject: &Subject, key: &str) -> Result<i64> {
    subject.facts[key].as_i64().ok_or(Error::Invalid)
}

pub(crate) fn refusal(error: ClaimsError) -> Error {
    match error {
        ClaimsError::Unauthorized
        | ClaimsError::CompanyArchived
        | ClaimsError::OwnClaim
        | ClaimsError::NotLinked => Error::Forbidden,
        ClaimsError::NotFound => Error::NotFound,
        ClaimsError::Invalid(_) => Error::Invalid,
        ClaimsError::Failed(error) => error,
        _ => Error::Conflict,
    }
}

async fn load(sql: &Transaction<'_>, tenant: i64, id: i64, mode: Load) -> Result<Subject> {
    let lock = if matches!(mode, Load::Lock) {
        " FOR UPDATE OF r"
    } else {
        ""
    };
    let row = sql
        .query_opt(
            &format!(
                "SELECT r.company_id, r.employee_id, r.submitted_by_actor_id,
                        r.status, r.approval_round, r.approval_pending
                 FROM people_claim_submissions r
                 WHERE r.tenant_id = $1 AND r.id = $2{lock}"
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
            "submitted_by": row.get::<_, i64>("submitted_by_actor_id"),
            "pending": row.get::<_, bool>("approval_pending"),
        }),
    })
}

async fn authorize_any(
    sql: &Transaction<'_>,
    scope: &Scope,
    company: i64,
    capabilities: &[&str],
    require_writable: bool,
) -> Result<()> {
    let mut not_found = false;
    let mut archived = false;
    for capability in capabilities {
        match authorization::authorize_company(sql, scope, company, capability).await {
            Ok(summary) if !require_writable || !summary.archived => return Ok(()),
            Ok(_) => archived = true,
            Err(bilibi_people_workforce::WorkforceError::Unauthorized) => {}
            Err(bilibi_people_workforce::WorkforceError::NotFound) => not_found = true,
            Err(error) => return Err(refusal(error.into())),
        }
    }
    Err(if archived {
        Error::Forbidden
    } else if not_found {
        Error::NotFound
    } else {
        Error::Forbidden
    })
}

impl SubjectAdapter for Submissions {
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
        Box::pin(async move {
            // Match facade writes: serialize the company before locking a claim.
            // Maintenance only locks the subject and never applies a business decision.
            if matches!(mode, Load::Lock) {
                let current = load(sql, scope.tenant(), id, Load::Read).await?;
                let company = fact_i64(&current, "company")?;
                crate::writable(sql, scope, company)
                    .await
                    .map_err(refusal)?;
                let locked = load(sql, scope.tenant(), id, mode).await?;
                if fact_i64(&locked, "company")? != company {
                    return Err(Error::Conflict);
                }
                return Ok(locked);
            }
            load(sql, scope.tenant(), id, mode).await
        })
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
            if matches!(op, Operation::Read | Operation::ReadRun) {
                authorize_any(sql, scope, company, &[APPROVE, SUBMIT], false).await
            } else {
                authorize_any(
                    sql,
                    scope,
                    company,
                    &[APPROVE, SUBMIT, APPROVAL_MANAGE],
                    true,
                )
                .await
            }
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

pub(crate) async fn submit_in(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    engine: &bilibi_workflow::Engine,
    id: i64,
    round: i64,
) -> Result<i64> {
    let key = format!("claims:{id}:{round}");
    engine
        .submit_approval_in(tx, scope, CASE_KEY, id, &key, None)
        .await
}

fn open(subject: &Subject, pending: bool) -> Result<()> {
    if subject.status == "submitted"
        && subject.version >= 1
        && subject.facts["pending"].as_bool() == Some(pending)
    {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

struct Reviews {
    claims: Arc<Claims>,
    authentication: Arc<Authentication>,
}

impl Reviews {
    async fn owns(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        subject: &Subject,
    ) -> Result<bool> {
        let employee_id = fact_i64(subject, "employee_id")?;
        let linked = self
            .claims
            .workforce
            .linked_employee(sql, scope, company)
            .await
            .map_err(|e| refusal(e.into()))?;
        Ok(linked == Some(employee_id))
    }

    async fn routing(&self, sql: &Transaction<'_>, subject: &Subject) -> Result<ApprovalSubject> {
        let company = fact_i64(subject, "company")?;
        let employee_id = fact_i64(subject, "employee_id")?;
        let submitted_by = fact_i64(subject, "submitted_by")?;
        let person = self
            .claims
            .workforce
            .employee_person(sql, subject.tenant, company, employee_id)
            .await
            .map_err(|e| refusal(e.into()))?
            .ok_or(Error::NotFound)?;
        let mut preparers = ApprovalIdentities::default();
        preparers.accounts.insert(submitted_by);
        let mut beneficiaries = ApprovalIdentities::default();
        beneficiaries.people.insert(person);
        Ok(ApprovalSubject {
            company,
            revision: subject.version.to_string(),
            facts: BTreeMap::new(),
            preparers,
            beneficiaries,
            label: format!("Claim #{}", subject.id),
            url: format!("/people/claims/{}?company_id={company}", subject.id),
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
        match authorization::authorize_company(sql, &other, company, APPROVE).await {
            Ok(summary) => Ok(!summary.archived
                && self
                    .claims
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
    fn recall_by_person(&self, case: &str) -> bool {
        case == CASE_KEY
    }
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
                    authorize_any(sql, scope, company, &[APPROVE, SUBMIT], false).await
                }
                ApprovalAccess::Submit => {
                    authorize_any(
                        sql,
                        scope,
                        company,
                        &[SUBMIT, APPROVE, REIMBURSE, APPROVAL_MANAGE],
                        true,
                    )
                    .await
                }
                ApprovalAccess::Recall => {
                    let summary = authorization::authorize_company(sql, scope, company, SUBMIT)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    if summary.archived {
                        return Err(Error::Forbidden);
                    }
                    Ok(())
                }
                ApprovalAccess::Delegate => Err(Error::Forbidden),
                ApprovalAccess::Decide => {
                    let summary = authorization::authorize_company(sql, scope, company, APPROVE)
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
            match access {
                ApprovalAccess::Submit => {
                    let summary = authorization::authorize_company(sql, scope, company, SUBMIT)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    if summary.archived || !self.owns(sql, scope, company, subject).await? {
                        return Err(Error::Forbidden);
                    }
                    open(subject, false)?;
                }
                ApprovalAccess::Recall => {
                    if scope.impersonator().is_some()
                        || !self.owns(sql, scope, company, subject).await?
                    {
                        return Err(Error::Forbidden);
                    }
                    open(subject, true)?;
                }
                ApprovalAccess::Decide => {
                    if !self
                        .claims
                        .workforce
                        .team_contains(sql, scope, company, fact_i64(subject, "employee_id")?)
                        .await
                        .map_err(|e| refusal(e.into()))?
                    {
                        return Err(Error::Forbidden);
                    }
                    open(subject, true)?;
                }
                ApprovalAccess::Read
                    if !authorization::allowed(sql, scope, company, APPROVE).await
                        || !self
                            .claims
                            .workforce
                            .team_contains(sql, scope, company, fact_i64(subject, "employee_id")?)
                            .await
                            .map_err(|e| refusal(e.into()))? =>
                {
                    let me = self
                        .claims
                        .workforce
                        .authorize_self(sql, scope, company, SUBMIT)
                        .await
                        .map_err(|e| refusal(e.into()))?;
                    if me.employee_id != fact_i64(subject, "employee_id")? {
                        return Err(Error::Forbidden);
                    }
                }
                _ => {}
            }
            let mut facts = self.routing(sql, subject).await?;
            if matches!(access, ApprovalAccess::Read) {
                facts.summary = self
                    .claims
                    .claim_summary_on(sql, scope, company, subject.id)
                    .await
                    .map_err(refusal)?;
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
        input: &'a Value,
    ) -> OwnerFuture<'a, ()> {
        Box::pin(async move {
            open(subject, true)?;
            self.claims
                .apply_review_in(
                    tx,
                    scope,
                    (fact_i64(subject, "company")?, subject.id),
                    outcome,
                    reason,
                    input,
                )
                .await
                .map_err(refusal)
        })
    }
}
