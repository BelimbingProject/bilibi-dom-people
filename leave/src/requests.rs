//! Bilimbi `Leave.Requests`: counted dates, reservations and transitions.
use crate::request_reads::{covered, event, link_workflow, lock, transition, write_entry};
use crate::{
    authorization, input, ledger, policies, types, Balance, Date, Decimal, Error, Leave,
    LeaveError, LedgerEntry, MutationTransaction, Result, Scope, REQUESTS_APPROVE, SELF_VIEW,
};
use bilibi_database::{Change, Db};
use bilibi_workflow::ApprovalOutcome;
use serde::Serialize;
use serde_json::json;
use tokio_postgres::Row;

/// A self-service request. Full days may span up to 366 dates; the other
/// parts cover one date. Hours use hundredths, above zero and at most 24.
#[derive(Clone, Debug)]
pub struct NewRequest {
    pub leave_type_id: i64,
    pub starts_on: Date,
    pub ends_on: Date,
    pub day_part: String,
    pub hours: Option<Decimal>,
    pub reason: Option<String>,
    pub request_key: String,
}
impl NewRequest {
    pub fn new(leave_type_id: i64, starts_on: Date, request_key: impl Into<String>) -> Self {
        Self {
            leave_type_id,
            starts_on,
            ends_on: starts_on,
            day_part: "full".into(),
            hours: None,
            reason: None,
            request_key: request_key.into(),
        }
    }
}

/// A request's saved facts (Bilimbi `request_view`); timestamps are UTC.
#[derive(Clone, Debug, Serialize)]
pub struct Request {
    #[serde(skip)]
    pub(crate) legacy_review_required: bool,
    #[serde(skip)]
    pub(crate) approval_round: i64,
    pub approval_request: Option<i64>,
    pub approval_pending: bool,
    pub decided_by_name: Option<String>,
    pub id: i64,
    pub employee_id: i64,
    pub leave_type_id: i64,
    pub leave_year: i32,
    #[serde(serialize_with = "crate::as_text")]
    pub starts_on: Date,
    #[serde(serialize_with = "crate::as_text")]
    pub ends_on: Date,
    pub day_part: String,
    #[serde(serialize_with = "crate::as_text")]
    pub quantity: Decimal,
    pub unit: String,
    pub status: String,
    pub reason: Option<String>,
    pub requested_by_user_id: i64,
    pub decided_by_user_id: Option<i64>,
    pub decided_at: Option<String>,
    pub decision_note: Option<String>,
    pub cancelled_by_user_id: Option<i64>,
    pub cancelled_at: Option<String>,
    pub inserted_at: String,
}
impl Request {
    /// Whether its employee can still cancel it, as My leave offers.
    pub(crate) fn cancellable(&self, today: Date, user: i64) -> bool {
        if self.approval_pending && self.requested_by_user_id != user {
            return false;
        }
        self.status == "pending"
            || matches!(self.status.as_str(), "approved" | "booked") && self.starts_on > today
    }
}

/// An approver's bounded queue row, including the Workforce display name.
#[derive(Clone, Debug, Serialize)]
pub struct PendingRequest {
    #[serde(flatten)]
    pub request: Request,
    pub employee_name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SelfSummary {
    pub leave_year: i32,
    #[serde(serialize_with = "crate::as_text")]
    pub starts_on: Date,
    #[serde(serialize_with = "crate::as_text")]
    pub ends_on: Date,
    pub balances: Vec<Balance>,
    pub entries: Vec<LedgerEntry>,
}

pub(super) const COLUMNS: &str = "id, employee_id, leave_type_id, leave_year,
    to_char(starts_on, 'YYYY-MM-DD') AS starts_on, to_char(ends_on, 'YYYY-MM-DD') AS ends_on,
    day_part, quantity, unit, status, reason, requested_by_user_id, decided_by_user_id,
    decided_by_name, approval_request, approval_pending, approval_round, legacy_review_required,
    to_char(decided_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS decided_at,
    decision_note, cancelled_by_user_id,
    to_char(cancelled_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS cancelled_at,
    to_char(inserted_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS inserted_at";

pub(super) fn read(row: &Row) -> Result<Request> {
    Ok(Request {
        legacy_review_required: row.get("legacy_review_required"),
        approval_round: row.get("approval_round"),
        approval_request: row.get("approval_request"),
        approval_pending: row.get("approval_pending"),
        decided_by_name: row.get("decided_by_name"),
        id: row.get("id"),
        employee_id: row.get("employee_id"),
        leave_type_id: row.get("leave_type_id"),
        leave_year: row.get("leave_year"),
        starts_on: policies::date(row, "starts_on")?.ok_or(Error::Internal)?,
        ends_on: policies::date(row, "ends_on")?.ok_or(Error::Internal)?,
        day_part: row.get("day_part"),
        quantity: row.get("quantity"),
        unit: row.get("unit"),
        status: row.get("status"),
        reason: row.get("reason"),
        requested_by_user_id: row.get("requested_by_user_id"),
        decided_by_user_id: row.get("decided_by_user_id"),
        decided_at: row.get("decided_at"),
        decision_note: row.get("decision_note"),
        cancelled_by_user_id: row.get("cancelled_by_user_id"),
        cancelled_at: row.get("cancelled_at"),
        inserted_at: row.get("inserted_at"),
    })
}

pub(super) struct SubmittedRequest {
    pub request: Request,
    pub created: bool,
}

impl Leave {
    /// Books leave directly when the company has no published leave approval
    /// rule, or submits the request to Workflow when a rule is published.
    /// Identical key replays return the saved request without new audit rows.
    pub async fn submit_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewRequest,
    ) -> Result<Request> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin(client, scope, company_id, "people.leave.submit_request")
            .await?;
        let result = self
            .submit_request_in(&mut tx, scope, company_id, None, new)
            .await?;
        if result.created {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(result.request)
    }
    pub(super) async fn check_team_employee(
        &self,
        sql: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employee: i64,
    ) -> Result<()> {
        authorization::authorize(sql, scope, company, REQUESTS_APPROVE).await?;
        if !self
            .workforce
            .team_contains(sql, scope, company, employee)
            .await?
        {
            return Err(LeaveError::NotFound);
        }
        if self.workforce.linked_employee(sql, scope, company).await? == Some(employee) {
            return Err(LeaveError::SelfApproval);
        }
        Ok(())
    }
    pub(super) async fn submit_request_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        for_employee: Option<i64>,
        new: &NewRequest,
    ) -> Result<SubmittedRequest> {
        if scope.impersonator().is_some() {
            return Err(LeaveError::Unauthorized);
        }
        crate::entries::serialize(tx.sql(), scope, company_id).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true).await?;
        let new = normalize(new)?;
        let employee_id = if let Some(id) = for_employee {
            self.check_team_employee(tx.sql(), scope, company_id, id)
                .await?;
            self.workforce
                .lock_working_employee(tx, scope, company_id, id)
                .await?;
            if self
                .workforce
                .owns_employee(tx, scope, company_id, id, REQUESTS_APPROVE)
                .await?
            {
                return Err(LeaveError::SelfApproval);
            }
            id
        } else {
            self.workforce
                .lock_self_employee(tx, scope, company_id, SELF_VIEW)
                .await?
                .employee_id
        };
        let tenant = scope.tenant();
        if let Some(row) = tx
            .sql()
            .query_opt(
                &format!("SELECT {COLUMNS} FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND request_key=$4"),
                &[&tenant, &company_id, &employee_id, &new.request_key],
            )
            .await
            .map_err(Error::from)?
        {
            let mut existing = read(&row)?;
            if existing.leave_type_id != new.leave_type_id
                || existing.starts_on != new.starts_on
                || existing.ends_on != new.ends_on
                || existing.day_part != new.day_part
                || existing.reason != new.reason
                || (new.hours.is_some_and(|h| h != existing.quantity) && !tx.sql().query_one(
                    "SELECT EXISTS(SELECT 1 FROM people_leave_application_dates WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3 AND quantity=$4)",
                    &[&tenant,&company_id,&existing.id,&new.hours],
                ).await.map_err(Error::from)?.get::<_,bool>(0))
            {
                return Err(LeaveError::RequestKeyConflict);
            }
            if existing.decided_by_name.is_none() {
                if let Some(uid) = existing.decided_by_user_id {
                    existing.decided_by_name = Some(self.account_name(tx.sql(), scope, uid).await?);
                }
            }
            return Ok(SubmittedRequest {
                request: existing,
                created: false,
            });
        }
        let leave_type = types::lock_active(tx.sql(), tenant, company_id, new.leave_type_id)
            .await?
            .ok_or(LeaveError::NotFound)?;
        if (leave_type.unit == "hour") != (new.day_part == "hours") {
            return Err(LeaveError::InvalidRequest);
        }
        let company = self.current_company(tx.sql(), scope, company_id).await?;
        let rules = self.read_rules(tx.sql(), scope, &company).await?;
        let request_rules = self.read_request_rules(tx.sql(), scope, &company).await?;
        let today = self.today_on(tx.sql(), scope, &company).await?;
        let year = rules.leave_year(new.starts_on);
        if rules.leave_year(new.ends_on) != year {
            return Err(LeaveError::SpansLeaveYears);
        }
        if new.starts_on.duration_since(today).as_secs() / 86400
            < -i64::from(request_rules.backdate_days)
        {
            return Err(LeaveError::TooFarBack);
        }
        if ledger::closed(
            tx.sql(),
            tenant,
            company_id,
            employee_id,
            leave_type.id,
            year,
        )
        .await?
        {
            return Err(LeaveError::YearClosed);
        }
        let days = self
            .count_days(tx.sql(), scope, company_id, &request_rules, &new)
            .await?;
        for day in &days {
            if tx
                .sql()
                .query_opt(
                    "SELECT id FROM people_leave_application_dates WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND active AND on_date=$4::text::date AND ((am AND $5) OR (pm AND $6)) LIMIT 1",
                    &[&tenant, &company_id, &employee_id, &day.on_date.to_string(), &day.am, &day.pm],
                )
                .await
                .map_err(Error::from)?
                .is_some()
            {
                return Err(LeaveError::OverlappingRequest);
            }
        }
        let quantity: Decimal = days.iter().map(|d| d.quantity).sum();
        let current = rules.leave_year(today);
        let mut plan = crate::grants::Grants::default();
        if (current..=current + 1).contains(&year) {
            plan = self
                .plan_grants(
                    tx.sql(),
                    scope,
                    company_id,
                    year,
                    rules,
                    Some(&[employee_id]),
                )
                .await?;
            plan.rows.retain(|r| r.leave_type_id == leave_type.id);
        }
        let credit = plan.rows.first().map_or(Decimal::ZERO, |r| r.quantity);
        covered(
            tx.sql(),
            scope,
            (company_id, employee_id),
            &leave_type,
            year,
            quantity - credit,
            0,
        )
        .await?;
        let direct = for_employee.is_some()
            || self.approval_policy_on(tx.sql(), scope, company_id).await? == 0;
        let actor = scope.actor().user();
        plan.apply(tx, scope, company_id).await?;
        let actor_name = if direct {
            Some(self.account_name(tx.sql(), scope, actor).await?)
        } else {
            None
        };
        let mut request = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = if let Some(name) = &actor_name {
                        sql.query_one(
                            &format!(
                                "INSERT INTO people_leave_applications
                                    (tenant_id, company_id, employee_id, leave_type_id, leave_year, starts_on, ends_on,
                                     day_part, quantity, unit, status, reason, request_key, requested_by_user_id,
                                     decided_by_user_id, decided_by_name, decided_at)
                                 VALUES ($1,$2,$3,$4,$5,$6::text::date,$7::text::date,$8,$9,$10,'booked',$11,$12,$13,$13,$14,clock_timestamp())
                                 RETURNING {COLUMNS}"
                            ),
                            &[
                                &tenant,
                                &company_id,
                                &employee_id,
                                &leave_type.id,
                                &year,
                                &new.starts_on.to_string(),
                                &new.ends_on.to_string(),
                                &new.day_part,
                                &quantity,
                                &leave_type.unit,
                                &new.reason,
                                &new.request_key,
                                &actor,
                                name,
                            ],
                        )
                        .await?
                    } else {
                        sql.query_one(
                            &format!(
                                "INSERT INTO people_leave_applications
                                    (tenant_id, company_id, employee_id, leave_type_id, leave_year, starts_on, ends_on,
                                     day_part, quantity, unit, status, reason, request_key, requested_by_user_id)
                                 VALUES ($1,$2,$3,$4,$5,$6::text::date,$7::text::date,$8,$9,$10,'pending',$11,$12,$13)
                                 RETURNING {COLUMNS}"
                            ),
                            &[
                                &tenant,
                                &company_id,
                                &employee_id,
                                &leave_type.id,
                                &year,
                                &new.starts_on.to_string(),
                                &new.ends_on.to_string(),
                                &new.day_part,
                                &quantity,
                                &leave_type.unit,
                                &new.reason,
                                &new.request_key,
                                &actor,
                            ],
                        )
                        .await?
                    };
                    let request = read(&row).map_err(|_| Error::Internal)?;
                    let mut changes = vec![Change {
                        kind: "people_leave_application".into(),
                        id: request.id,
                        old: json!({}),
                        new: json!(request),
                    }];
                    for day in days {
                        let row = sql
                            .query_one(
                                "INSERT INTO people_leave_application_dates (tenant_id,company_id,employee_id,request_id,on_date,am,pm,quantity,active) VALUES ($1,$2,$3,$4,$5::text::date,$6,$7,$8,true) RETURNING id,to_jsonb(people_leave_application_dates) AS facts",
                                &[&tenant, &company_id, &employee_id, &request.id, &day.on_date.to_string(), &day.am, &day.pm, &day.quantity],
                            )
                            .await?;
                        changes.push(Change {
                            kind: "people_leave_application_date".into(),
                            id: row.get("id"),
                            old: json!({}),
                            new: row.get("facts"),
                        });
                    }
                    changes.push(event(sql, tenant, company_id, &request, None, actor, None).await?);
                    Ok((request, changes))
                })
            })
            .await?;
        if direct {
            write_entry(tx, scope, company_id, &request, "taken", -request.quantity).await?;
            if for_employee.is_none() {
                self.notify_booking(tx, scope, company_id, &request, &leave_type.name)
                    .await?;
            }
        } else {
            let key = format!("leave:{}:{}", request.id, request.approval_round);
            let wf_id = self
                .workflow
                .submit_approval_in(
                    tx,
                    scope,
                    crate::approval::CASE_KEY,
                    request.id,
                    &key,
                    request.approval_request,
                )
                .await?;
            link_workflow(tx, scope, company_id, &mut request, Some(wf_id), true).await?;
        }
        Ok(SubmittedRequest {
            request,
            created: true,
        })
    }

    /// Sends a pre-upgrade unlinked pending leave request into Workflow under
    /// the company's current approval rule. Refused when no rule is published
    /// so withdrawing a rule never releases a pre-upgrade submission silently.
    pub async fn send_legacy_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin(client, scope, company_id, "people.leave.send_request")
            .await?;
        let request = self
            .send_legacy_request_in(&mut tx, scope, company_id, request_id)
            .await?;
        tx.commit().await?;
        Ok(request)
    }

    pub(super) async fn send_legacy_request_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        if scope.impersonator().is_some() {
            return Err(LeaveError::Unauthorized);
        }
        crate::entries::serialize(tx.sql(), scope, company_id).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true).await?;
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        let mut request = lock(tx.sql(), scope, company_id, request_id).await?;
        if request.employee_id != me.employee_id {
            return Err(LeaveError::NotFound);
        }
        if request.status != "pending" {
            return Err(LeaveError::NotPending);
        }
        if request.approval_pending {
            return Ok(request);
        }
        let policy = self.approval_policy_on(tx.sql(), scope, company_id).await?;
        if policy == 0 {
            return Err(if request.legacy_review_required {
                LeaveError::LegacyReviewRequired
            } else {
                LeaveError::NotPending
            });
        }
        let key = format!("leave:{}:{}", request.id, request.approval_round);
        let wf_id = self
            .workflow
            .submit_approval_in(
                tx,
                scope,
                crate::approval::CASE_KEY,
                request.id,
                &key,
                request.approval_request,
            )
            .await?;
        link_workflow(tx, scope, company_id, &mut request, Some(wf_id), true).await?;
        Ok(request)
    }

    pub(super) async fn apply_review(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        outcome: ApprovalOutcome,
        reason: &str,
    ) -> Result<()> {
        crate::entries::serialize(tx.sql(), scope, company_id).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true).await?;
        let note =
            input::optional_text(Some(reason), 500).map_err(|_| LeaveError::InvalidDecision)?;
        if outcome == ApprovalOutcome::Recalled {
            let me = self
                .workforce
                .lock_self_employee(tx, scope, company_id, SELF_VIEW)
                .await?;
            let request = lock(tx.sql(), scope, company_id, request_id).await?;
            if request.employee_id != me.employee_id {
                return Err(LeaveError::NotFound);
            }
            if request.status != "pending" || !request.approval_pending {
                return Err(LeaveError::NotPending);
            }
            transition(tx, scope, company_id, request, "cancelled", None, note).await?;
            return Ok(());
        }
        authorization::authorize(tx.sql(), scope, company_id, REQUESTS_APPROVE).await?;
        let request = lock(tx.sql(), scope, company_id, request_id).await?;
        if request.requested_by_user_id == scope.actor().user() {
            return Err(LeaveError::SelfApproval);
        }
        match self
            .workforce
            .linked_employee(tx.sql(), scope, company_id)
            .await
        {
            Ok(Some(id)) if id == request.employee_id => return Err(LeaveError::SelfApproval),
            Ok(_) | Err(crate::WorkforceError::NotLinked) => (),
            Err(e) => return Err(e.into()),
        }
        if !self
            .workforce
            .team_contains(tx.sql(), scope, company_id, request.employee_id)
            .await?
        {
            return Err(LeaveError::NotFound);
        }
        if request.status != "pending" || !request.approval_pending {
            return Err(LeaveError::NotPending);
        }
        if outcome == ApprovalOutcome::Rejected && note.is_none() {
            return Err(LeaveError::NoteRequired);
        }
        if outcome == ApprovalOutcome::Approved {
            self.current_employee(tx.sql(), scope, company_id, request.employee_id)
                .await
                .map_err(|e| match e {
                    LeaveError::NotCurrent(_) | LeaveError::NotFound => {
                        LeaveError::EmployeeUnavailable
                    }
                    e => e,
                })?;
            let leave_type =
                types::lock_active(tx.sql(), scope.tenant(), company_id, request.leave_type_id)
                    .await?
                    .ok_or(LeaveError::LeaveTypeUnavailable)?;
            if ledger::closed(
                tx.sql(),
                scope.tenant(),
                company_id,
                request.employee_id,
                request.leave_type_id,
                request.leave_year,
            )
            .await?
            {
                return Err(LeaveError::YearClosed);
            }
            covered(
                tx.sql(),
                scope,
                (company_id, request.employee_id),
                &leave_type,
                request.leave_year,
                request.quantity,
                request.id,
            )
            .await?;
            write_entry(tx, scope, company_id, &request, "taken", -request.quantity).await?;
        }
        let actor_name = self
            .account_name(tx.sql(), scope, scope.actor().user())
            .await?;
        transition(
            tx,
            scope,
            company_id,
            request,
            if outcome == ApprovalOutcome::Approved {
                "approved"
            } else {
                "rejected"
            },
            Some(actor_name),
            note,
        )
        .await?;
        Ok(())
    }

    /// Cancels one's own pending Workflow request by recalling the waiting
    /// round when this account opened it, a pre-upgrade pending request with
    /// no Workflow round, or booked/approved leave before its start.
    /// Cancelling booked or approved leave restores balance.
    pub async fn cancel_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin(client, scope, company_id, "people.leave.cancel_request")
            .await?;
        let result = self
            .cancel_request_in(&mut tx, scope, company_id, request_id)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn cancel_request_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        if scope.impersonator().is_some() {
            return Err(LeaveError::Unauthorized);
        }
        crate::entries::serialize(tx.sql(), scope, company_id).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true).await?;
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        let request = lock(tx.sql(), scope, company_id, request_id).await?;
        if request.employee_id != me.employee_id {
            return Err(LeaveError::NotFound);
        }
        match request.status.as_str() {
            "pending" => {
                if request.approval_pending {
                    let Some(wf_id) = request.approval_request else {
                        return Err(LeaveError::NotCancellable);
                    };
                    let history = self
                        .workflow
                        .approval_history_on(tx.sql(), scope, wf_id, 0, 1)
                        .await?;
                    if history.request.state != "awaiting"
                        || history.request.initiator != scope.user()
                    {
                        return Err(LeaveError::NotCancellable);
                    }
                    self.workflow
                        .recall_approval_in(
                            tx,
                            scope,
                            wf_id,
                            history.request.version,
                            "Leave request cancelled.",
                        )
                        .await?;
                    return lock(tx.sql(), scope, company_id, request_id).await;
                }
            }
            "approved" | "booked" => {
                let company = self.current_company(tx.sql(), scope, company_id).await?;
                if request.starts_on <= self.today_on(tx.sql(), scope, &company).await? {
                    return Err(LeaveError::NotCancellable);
                }
                if ledger::closed(
                    tx.sql(),
                    scope.tenant(),
                    company_id,
                    request.employee_id,
                    request.leave_type_id,
                    request.leave_year,
                )
                .await?
                {
                    return Err(LeaveError::YearClosed);
                }
                write_entry(
                    tx,
                    scope,
                    company_id,
                    &request,
                    "cancelled",
                    request.quantity,
                )
                .await?;
            }
            _ => return Err(LeaveError::NotCancellable),
        }
        transition(tx, scope, company_id, request, "cancelled", None, None).await
    }
}

pub(super) fn normalize(new: &NewRequest) -> Result<NewRequest> {
    let span = new.ends_on.duration_since(new.starts_on).as_secs() / 86400;
    if new.leave_type_id <= 0
        || !(0..366).contains(&span)
        || !["full", "am", "pm", "hours"].contains(&new.day_part.as_str())
        || (new.day_part != "full" && span != 0)
        || !(1..=160).contains(&new.request_key.len())
    {
        return Err(LeaveError::InvalidRequest);
    }
    let hours = if new.day_part == "hours" {
        Some(
            new.hours
                .and_then(input::bounded_quantity)
                .filter(|h| *h > Decimal::ZERO && *h <= Decimal::from(24))
                .ok_or(LeaveError::InvalidRequest)?,
        )
    } else {
        None
    };
    Ok(NewRequest {
        hours,
        reason: input::optional_text(new.reason.as_deref(), 500)
            .map_err(|_| LeaveError::InvalidRequest)?,
        ..new.clone()
    })
}
