//! Workflow owns company missed-punch approval rules and votes when enabled.
//! Attendance owns the adjustment window, idempotent keys and clock projection.
use crate::{Attendance, AttendanceError, ADJUSTMENTS_APPROVE, APPROVAL_MANAGE, MODULE, SELF_VIEW};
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

pub(crate) const CASE_KEY: &str = "people.attendance.adjustment";
const ADJUSTMENT_CASE: ApprovalCase = ApprovalCase {
    key: CASE_KEY,
    label: "Attendance adjustment",
    subject: CASE_KEY,
    process: CASE_KEY,
    decisions: &[ApprovalDecisionAction {
        label: "Attendance adjustment approval",
        key: "people.attendance.adjustment.decide",
        capability: ADJUSTMENTS_APPROVE,
        contract: "people.attendance.adjustment.decide",
    }],
    default_policy,
    recall_capability: SELF_VIEW,
    delegation_capability: ADJUSTMENTS_APPROVE,
    policy_capability: APPROVAL_MANAGE,
    review_capability: APPROVAL_MANAGE,
    policy_contract: "people.attendance.adjustment.rules",
    recall_contract: "people.attendance.adjustment.recall",
    delegation_contract: "people.attendance.adjustment.delegate",
    revoke_contract: "people.attendance.adjustment.revoke",
    review_contract: "people.attendance.adjustment.review",
    facts: &[("event_type", ApprovalFactKind::Code)],
    relationships: &[],
    required_capabilities: &[ADJUSTMENTS_APPROVE],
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
                capability: ADJUSTMENTS_APPROVE.into(),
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
    "people/attendance",
    ADJUSTMENT_CASE,
    policy: "people.attendance.adjustment.rules",
    recall: "people.attendance.adjustment.recall",
    delegation: "people.attendance.adjustment.delegate",
    revoke: "people.attendance.adjustment.revoke",
    review: "people.attendance.adjustment.review",
    step_up: &[],
    decision_input: || json!({"type": "object", "properties": {}}),
    reads: [crate::agent_reads::WAITING],
    decisions: [(
        DECIDE,
        "people.attendance.adjustment.decide",
        "people.attendance.adjustment.decide",
        "people.attendance.adjustments.approve"
    )]
);

inventory::submit! {
    bilibi_module_registry::Contribution::new(
        bilibi_workflow::CONTRIBUTIONS,
        "people/attendance.adjustment.subject",
        bilibi_module_registry::Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &bilibi_workflow::Contribution::Subject {
            key: CASE_KEY,
            aliases: &[],
            adapter: &Adjustments,
        },
    )
}

pub(super) fn bind(
    attendance: Arc<Attendance>,
    authentication: Arc<Authentication>,
) -> bilibi_module_registry::Result<()> {
    let engine = attendance.workflow.clone();
    engine.bind_approval_case(
        MODULE,
        CASE_KEY,
        Arc::new(Reviews {
            attendance,
            authentication,
        }),
    )?;
    contracts::bind(engine)
}

struct Adjustments;

fn fact_i64(subject: &Subject, key: &str) -> Result<i64> {
    subject.facts[key].as_i64().ok_or(Error::Invalid)
}

pub(crate) fn refusal(error: AttendanceError) -> Error {
    match error {
        AttendanceError::Unauthorized
        | AttendanceError::CompanyArchived
        | AttendanceError::SelfApproval => Error::Forbidden,
        AttendanceError::NotFound => Error::NotFound,
        AttendanceError::NoteRequired
        | AttendanceError::NoteTooLong
        | AttendanceError::InvalidDecision => Error::Invalid,
        AttendanceError::Failed(error) => error,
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
                "SELECT r.company_id, r.employee_id, r.requested_by_user_id, r.decided_by_user_id,
                        r.event_type, r.status, r.approval_round, r.approval_pending
                 FROM people_attendance_corrections r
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
            "requested_by": row.get::<_, i64>("requested_by_user_id"),
            "decided_by": row.get::<_, Option<i64>>("decided_by_user_id"),
            "event_type": row.get::<_, String>("event_type"),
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

impl SubjectAdapter for Adjustments {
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
                &[ADJUSTMENTS_APPROVE, SELF_VIEW, APPROVAL_MANAGE],
                !matches!(op, Operation::Read | Operation::ReadRun),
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

pub(crate) async fn submit_in(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    engine: &bilibi_workflow::Engine,
    id: i64,
    round: i64,
) -> Result<i64> {
    let key = format!("attendance:{id}:{round}");
    engine
        .submit_approval_in(tx, scope, CASE_KEY, id, &key, None)
        .await
}

fn open(subject: &Subject, pending: bool) -> Result<()> {
    if subject.status == "pending"
        && subject.version >= 1
        && subject.facts["pending"].as_bool() == Some(pending)
    {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

struct Reviews {
    attendance: Arc<Attendance>,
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
        let requested_by = fact_i64(subject, "requested_by")?;
        if requested_by == scope.user() {
            return Ok(true);
        }
        let linked = self
            .attendance
            .workforce
            .linked_employee(sql, scope, company)
            .await
            .map_err(|e| refusal(e.into()))?;
        Ok(linked == Some(employee_id))
    }

    async fn routing(&self, sql: &Transaction<'_>, subject: &Subject) -> Result<ApprovalSubject> {
        let company = fact_i64(subject, "company")?;
        let employee_id = fact_i64(subject, "employee_id")?;
        let requested_by = fact_i64(subject, "requested_by")?;
        let event_type = subject.facts["event_type"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        let person = self
            .attendance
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
            facts: BTreeMap::from([(
                "event_type".into(),
                ApprovalFact::Code { value: event_type },
            )]),
            preparers,
            beneficiaries,
            label: format!("Attendance adjustment #{}", subject.id),
            url: format!("/people/attendance/approvals?company_id={company}"),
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
        match authorization::authorize_company(sql, &other, company, ADJUSTMENTS_APPROVE).await {
            Ok(summary) => Ok(!summary.archived
                && self
                    .attendance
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
                        &[ADJUSTMENTS_APPROVE, SELF_VIEW, APPROVAL_MANAGE],
                        false,
                    )
                    .await
                }
                // Policy presence checks via `optional_approval_submission_policy_on` pass
                // `ApprovalAccess::Submit`; actual submission also runs `inspect(Submit)`,
                // which enforces `SELF_VIEW` and ownership.
                ApprovalAccess::Submit => {
                    authorize_any(
                        sql,
                        scope,
                        company,
                        &[SELF_VIEW, ADJUSTMENTS_APPROVE, APPROVAL_MANAGE],
                        true,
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
                ApprovalAccess::Decide | ApprovalAccess::Delegate => {
                    let summary =
                        authorization::authorize_company(sql, scope, company, ADJUSTMENTS_APPROVE)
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
                        .attendance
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
                        authorization::allowed(sql, scope, company, ADJUSTMENTS_APPROVE).await;
                    let manager =
                        authorization::allowed(sql, scope, company, APPROVAL_MANAGE).await;
                    if !own
                        && !manager
                        && (!reviewer
                            || !self
                                .attendance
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
                let decided_by = subject.facts["decided_by"].as_i64();
                if own || subject.status == "pending" || decided_by == Some(scope.user()) {
                    facts.summary = self
                        .attendance
                        .adjustment_summary_on(sql, scope, company, subject.id)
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
            self.attendance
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
    event_type: &str,
    time: String,
    reason: String,
) -> Vec<ApprovalSummary> {
    vec![
        ApprovalSummary {
            label: "Employee".into(),
            value: employee,
        },
        ApprovalSummary {
            label: "Clock event".into(),
            value: if event_type == "in" {
                "Clock in".into()
            } else {
                "Clock out".into()
            },
        },
        ApprovalSummary {
            label: "Proposed time".into(),
            value: time,
        },
        ApprovalSummary {
            label: "Reason".into(),
            value: reason,
        },
    ]
}
