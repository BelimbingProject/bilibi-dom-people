//! Direct approval of a missed punch saved before Workflow rounds existed.
use crate::{
    access, adjustments, clock, rules,
    workflow::{action, decode},
    Attendance, AttendanceError as Refusal, ClockInput, EventType, Result, ADJUSTMENTS_APPROVE,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "approve" => Ok(Self::Approve),
            "reject" => Ok(Self::Reject),
            _ => Err(Refusal::InvalidDecision),
        }
    }
}

fn prepared(decision: Decision, note: Option<&str>) -> Result<(&'static str, Option<String>)> {
    let note = note
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    if note.as_ref().is_some_and(|text| text.chars().count() > 500) {
        return Err(Refusal::NoteTooLong);
    }
    let status = match decision {
        Decision::Approve => "approved",
        Decision::Reject => {
            if note.is_none() {
                return Err(Refusal::NoteRequired);
            }
            "rejected"
        }
    };
    Ok((status, note))
}

impl Attendance {
    /// Approve or reject a pending punch that has no Workflow round.
    pub async fn decide_adjustment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: Decision,
        note: Option<&str>,
    ) -> Result<adjustments::AdjustmentRequest> {
        prepared(decision, note)?;
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.attendance.decide_adjustment"),
            )
            .await?;
        let saved = self
            .decide_adjustment_in(&mut tx, scope, company_id, id, decision, note)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }

    pub(crate) async fn decide_adjustment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: Decision,
        note: Option<&str>,
    ) -> Result<adjustments::AdjustmentRequest> {
        if scope.impersonator().is_some() {
            return Err(Refusal::Unauthorized);
        }
        let (status, note) = prepared(decision, note)?;
        crate::workflow::lock(tx, scope, company_id, ADJUSTMENTS_APPROVE).await?;
        let subject: i64 = tx
            .sql()
            .query_opt(
                adjustments::REQUEST_SUBJECT,
                &[&scope.tenant(), &company_id, &id],
            )
            .await
            .map_err(Error::from)?
            .ok_or(Refusal::NotFound)?
            .get(0);
        if !self
            .workforce
            .team_contains(tx.sql(), scope, company_id, subject)
            .await?
        {
            return Err(Refusal::NotFound);
        }
        let own_employee = self
            .workforce
            .owns_employee(tx, scope, company_id, subject, ADJUSTMENTS_APPROVE)
            .await?;
        let old = adjustments::request(tx, scope, company_id, id).await?;
        let req: adjustments::AdjustmentRequest = decode(old.clone())?;
        if req.status != "pending" || req.approval_pending || req.approval_request.is_some() {
            return Err(Refusal::NotPending);
        }
        if req.requested_by_user_id == scope.user() || own_employee {
            return Err(Refusal::SelfApproval);
        }
        self.record_decision(tx, scope, company_id, old, &req, status, note)
            .await
    }

    pub(crate) async fn record_decision(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        old: serde_json::Value,
        req: &adjustments::AdjustmentRequest,
        status: &'static str,
        note: Option<String>,
    ) -> Result<adjustments::AdjustmentRequest> {
        let event = if status == "approved" {
            access::require_employee(
                &self.workforce,
                tx.sql(),
                scope,
                company_id,
                req.employee_id,
            )
            .await
            .map_err(|e| match e {
                Refusal::NotFound => Refusal::EmployeeUnavailable,
                other => other,
            })?;
            let company =
                access::current_company(&self.workforce, tx.sql(), scope, company_id).await?;
            let rules = rules::read(tx.sql(), &self.settings, scope, &company).await?;
            let input = ClockInput::new(
                format!("request:{}", req.id),
                EventType::parse(&req.event_type).ok_or(Refusal::InvalidEvent)?,
                clock::ADJUSTMENT_SOURCE,
                req.proposed_at.parse().map_err(|_| Refusal::InvalidTime)?,
            );
            let event = clock::normalize(&input, &rules.timezone)?;
            Some(
                clock::write(
                    tx,
                    scope,
                    company_id,
                    req.employee_id,
                    event,
                    None,
                    rules.max_shift_hours,
                )
                .await?
                .event
                .id,
            )
        } else {
            None
        };
        let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
        let saved = adjustments::update_request(
            tx,
            scope,
            company_id,
            old,
            status,
            Some(actor_name),
            note,
            event,
        )
        .await?;
        action(
            tx,
            scope,
            if status == "approved" {
                "people.attendance.adjustment_approved"
            } else {
                "people.attendance.adjustment_rejected"
            },
            json!({
                "company_id": company_id,
                "request_id": saved.id,
                "employee_id": saved.employee_id,
                "event_type": saved.event_type,
                "proposed_at": saved.proposed_at,
                "applied_clock_event_id": saved.applied_clock_event_id,
            }),
        )
        .await?;
        Ok(saved)
    }
}
