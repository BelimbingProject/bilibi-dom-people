//! Workflow owns the rule, review and votes. Payroll owns the immutable result
//! and emits its settlement event in the same transaction as the final vote.
use crate::{
    contributions::RULES, Payroll, PayrollError, APPROVE, MANAGE, MODULE, STEP_UP_APPROVE, VIEW,
};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::{AccountIdentity, Authentication, Scope};
use bilibi_workflow::{
    ApprovalAccess, ApprovalAdapter, ApprovalCase, ApprovalDecisionAction, ApprovalIdentities,
    ApprovalMode, ApprovalOutcome, ApprovalPolicy, ApprovalSeat, ApprovalSelector, ApprovalStage,
    ApprovalSubject, Load, Operation, OwnerFuture, Request, Subject, SubjectAdapter,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_postgres::Transaction;

pub(super) const CASE_KEY: &str = "people.payroll.run";
const PAYROLL_CASE: ApprovalCase = ApprovalCase {
    key: CASE_KEY,
    label: "Payroll run",
    subject: CASE_KEY,
    process: CASE_KEY,
    decisions: &[ApprovalDecisionAction {
        label: "Payroll approval",
        key: "people.payroll.run.decide",
        capability: APPROVE,
        contract: "people.payroll.run.decide",
    }],
    default_policy,
    recall_capability: MANAGE,
    delegation_capability: APPROVE,
    policy_capability: RULES,
    review_capability: RULES,
    policy_contract: "people.payroll.run.rules",
    recall_contract: "people.payroll.run.recall",
    delegation_contract: "people.payroll.run.delegate",
    revoke_contract: "people.payroll.run.revoke",
    review_contract: "people.payroll.run.review",
    facts: &[],
    relationships: &[],
    required_capabilities: &[APPROVE],
    distinct_stages: true,
    approval_reason: false,
    reason_characters: 500,
    reason_bytes: 2000,
    allow_preparer: false,
    delegation: false,
    forbid_impersonation: true,
    step_up: Some(STEP_UP_APPROVE),
};
fn default_policy(_: &ApprovalCase) -> ApprovalPolicy {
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
                delegation: false,
                reminder_hours: None,
                escalation_hours: None,
                escalation: None,
            }],
        }],
        rules: vec![],
        distinct_stages: true,
        approval_reason: false,
        allow_preparer: false,
    }
}
bilibi_workflow::declare_approval_case!(contracts,"people/payroll", PAYROLL_CASE,
    policy:"people.payroll.run.rules", recall:"people.payroll.run.recall",
    delegation:"people.payroll.run.delegate", revoke:"people.payroll.run.revoke",
    review:"people.payroll.run.review", step_up:&[STEP_UP_APPROVE],
    decision_input: || json!({"type":"object","properties":{}}),
    decisions:[(DECIDE,"people.payroll.run.decide","people.payroll.run.decide","people.payroll.approve")]);

inventory::submit! { bilibi_module_registry::Contribution::new(
bilibi_workflow::CONTRIBUTIONS, "people/payroll.run.subject",
bilibi_module_registry::Provenance { module: MODULE, source:file!(),line:line!() },
&bilibi_workflow::Contribution::Subject { key:CASE_KEY, aliases:&[],adapter:&Runs }) }

pub(super) fn bind(
    payroll: Arc<Payroll>,
    authentication: Arc<Authentication>,
) -> bilibi_module_registry::Result<()> {
    let engine = payroll.workflow.clone();
    engine.bind_approval_case(
        MODULE,
        CASE_KEY,
        Arc::new(Reviews {
            payroll,
            authentication,
        }),
    )?;
    contracts::bind(engine)
}

struct Runs;
fn company(subject: &Subject) -> Result<i64> {
    subject.facts["company"].as_i64().ok_or(Error::Invalid)
}
async fn load(sql: &Transaction<'_>, tenant: i64, id: i64, mode: Load) -> Result<Subject> {
    let lock = if matches!(mode, Load::Lock) {
        " FOR UPDATE OF r"
    } else {
        ""
    };
    let row=sql.query_opt(&format!("SELECT r.company_id,c.approval_round,c.approval_pending,d.outcome
        FROM people_payroll_setup_snapshots r
        JOIN people_payroll_calculations c ON (c.tenant_id,c.company_id,c.run_id)=(r.tenant_id,r.company_id,r.id)
        LEFT JOIN people_payroll_decisions d ON (d.tenant_id,d.company_id,d.run_id)=(r.tenant_id,r.company_id,r.id)
        WHERE r.tenant_id=$1 AND r.id=$2{lock}"), &[&tenant,&id]).await?.ok_or(Error::NotFound)?;
    Ok(Subject {
        id,
        tenant,
        status: row
            .get::<_, Option<String>>("outcome")
            .unwrap_or_else(|| "calculated".into()),
        version: row.get("approval_round"),
        facts: json!({"company":row.get::<_,i64>("company_id"),
            "pending":row.get::<_,bool>("approval_pending")}),
    })
}
fn refusal(e: PayrollError) -> Error {
    match e {
        PayrollError::Unauthorized | PayrollError::CompanyArchived => Error::Forbidden,
        PayrollError::NotFound => Error::NotFound,
        PayrollError::Failed(error) => error,
        _ => Error::Conflict,
    }
}
impl SubjectAdapter for Runs {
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
            crate::authorization::authorize(sql, scope, company(subject)?, VIEW)
                .await
                .map_err(|e| refusal(e.into()))?;
            Ok(())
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
    payroll: Arc<Payroll>,
    authentication: Arc<Authentication>,
}
async fn routing(sql: &Transaction<'_>, subject: &Subject) -> Result<ApprovalSubject> {
    let company = company(subject)?;
    let mut preparers = ApprovalIdentities::default();
    for row in sql.query("SELECT created_by_actor_id FROM people_payroll_setup_snapshots WHERE tenant_id=$1 AND company_id=$2 AND id=$3
        UNION SELECT locked_by_actor_id FROM people_payroll_setup_snapshots WHERE tenant_id=$1 AND company_id=$2 AND id=$3
        UNION SELECT created_by_actor_id FROM people_payroll_calculations WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3
        UNION SELECT created_by_actor_id FROM people_payroll_contributions WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3",
        &[&subject.tenant,&company,&subject.id]).await? {
        preparers.accounts.insert(row.get(0));
    }
    Ok(ApprovalSubject {
        company,
        // Each run has one immutable calculation. Only recall starts a new revision.
        revision: subject.version.to_string(),
        facts: Default::default(),
        preparers,
        beneficiaries: Default::default(),
        label: format!("Payroll run #{}", subject.id),
        url: format!(
            "/people/payroll/runs?company_id={company}&run_id={}",
            subject.id
        ),
        summary: vec![],
    })
}
fn open(subject: &Subject, pending: bool) -> Result<()> {
    if subject.status != "calculated" || subject.facts["pending"] != pending {
        return Err(Error::Conflict);
    }
    Ok(())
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
            let cap = match access {
                ApprovalAccess::Read => VIEW,
                ApprovalAccess::Submit | ApprovalAccess::Recall => MANAGE,
                ApprovalAccess::Decide => APPROVE,
                ApprovalAccess::Policy | ApprovalAccess::Review => RULES,
                ApprovalAccess::Delegate => return Err(Error::Forbidden),
            };
            self.payroll
                .authorize(sql, scope, company, cap)
                .await
                .map_err(refusal)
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
            self.authorize_company(sql, scope, company(subject)?, access)
                .await?;
            match access {
                ApprovalAccess::Submit => open(subject, false)?,
                ApprovalAccess::Decide | ApprovalAccess::Recall => open(subject, true)?,
                _ => {}
            }
            let mut facts = routing(sql, subject).await?;
            if matches!(access, ApprovalAccess::Read) {
                // Only the authorized detail read needs amounts. Never put pay
                // in the notification label or background routing facts.
                let row=sql.query_one("SELECT r.snapshot->'period'->>'code',r.currency,c.snapshot->'result'->'totals'
                    FROM people_payroll_setup_snapshots r JOIN people_payroll_calculations c
                    ON (c.tenant_id,c.company_id,c.run_id)=(r.tenant_id,r.company_id,r.id)
                    WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
                    &[&scope.tenant(),&facts.company,&subject.id]).await?;
                let net = crate::calculation::net_pay(&row.get(2)).map_err(refusal)?;
                facts.summary = vec![
                    bilibi_workflow::ApprovalSummary {
                        label: "Pay period".into(),
                        value: row.get(0),
                    },
                    bilibi_workflow::ApprovalSummary {
                        label: "Net pay".into(),
                        value: format!("{} {net}", row.get::<_, String>(1)),
                    },
                ];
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
            if target != company(subject)? {
                return Ok(false);
            }
            let other = match self
                .authentication
                .authenticate(sql, scope.tenant(), account, String::new())
                .await
            {
                Ok(other) => other,
                Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => return Ok(false),
                Err(e) => return Err(e),
            };
            for key in [VIEW, APPROVE] {
                match self
                    .payroll
                    .authorize(sql, &other, target, key)
                    .await
                    .map_err(refusal)
                {
                    Ok(()) => {}
                    Err(Error::Forbidden | Error::NotFound) => return Ok(false),
                    Err(e) => return Err(e),
                }
            }
            Ok(true)
        })
    }
    fn maintenance<'a>(
        &'a self,
        sql: &'a Transaction<'_>,
        _: &'a bilibi_authz::SystemScope,
        subject: &'a Subject,
    ) -> OwnerFuture<'a, ApprovalSubject> {
        Box::pin(routing(sql, subject))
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
            if routing(sql, subject).await?.preparers.overlaps(ids) {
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
            self.payroll
                .apply_review(tx, scope, company(subject)?, subject.id, outcome, reason)
                .await
                .map_err(refusal)
        })
    }
}
