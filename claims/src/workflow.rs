//! Claims workflows, mirroring Bilimbi.People.Claims. The facade is the only door.
use crate::{
    authorization, catalog, company, money, policies, requests, writable, Approval, Claims,
    ClaimsError, FieldError, NewRequest, QueueClaim, Reimbursement, Rejection, Request,
    RequestEvent, Result, Tx, APPROVE, REIMBURSE, SUBMIT,
};
use bilibi_database::Db;
use bilibi_database::Error;
use bilibi_events::NewEvent;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::json;
use tokio_postgres::GenericClient;

pub const REQUEST_APPROVED: &str = "people/claims.request_approved";
pub const REQUEST_REIMBURSED: &str = "people/claims.request_reimbursed";

impl Claims {
    /// Self-service: resolve the signed-in employee on every read.
    pub async fn self_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<Request>> {
        let client = db.get().await.map_err(Error::from)?;

        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SUBMIT)
            .await?;
        requests::of_employee(&**client, scope.tenant(), company_id, me.employee_id).await
    }
    /// Other employees' claims require APPROVE and current team reach.
    pub async fn employee_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
    ) -> Result<Vec<Request>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, APPROVE).await?;
        if !self
            .workforce
            .team_contains(&**client, scope, company_id, employee_id)
            .await?
        {
            return Err(ClaimsError::NotFound);
        }
        let employees = self
            .workforce
            .employees_at_any_status(&**client, scope, company_id, Some(&[employee_id]))
            .await?;
        if employees.value.unwrap_or_default().is_empty() {
            return Err(ClaimsError::NotFound);
        }
        requests::of_employee(&**client, scope.tenant(), company_id, employee_id).await
    }
    pub async fn request_events(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
        request_id: i64,
    ) -> Result<Vec<RequestEvent>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, APPROVE).await?;
        if !self
            .workforce
            .team_contains(&**client, scope, company_id, employee_id)
            .await?
        {
            return Err(ClaimsError::NotFound);
        }
        self.history_of(&**client, scope, company_id, employee_id, request_id)
            .await
    }
    pub async fn self_request_events(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Vec<RequestEvent>> {
        let client = db.get().await.map_err(Error::from)?;

        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SUBMIT)
            .await?;
        self.history_of(&**client, scope, company_id, me.employee_id, request_id)
            .await
    }
    async fn history_of(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employee: i64,
        id: i64,
    ) -> Result<Vec<RequestEvent>> {
        let request = requests::find(client, scope.tenant(), company, id, false).await?;
        if request.employee_id != employee {
            return Err(ClaimsError::NotFound);
        }
        Ok(client.query("SELECT id,from_status,to_status,actor_id,reason,to_char(occurred_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS occurred_at FROM people_claim_request_events WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3 ORDER BY id", &[&scope.tenant(),&company,&id]).await.map_err(Error::from)?.iter().map(|r| RequestEvent{id:r.get("id"),from_status:r.get("from_status"),to_status:r.get("to_status"),actor_id:r.get("actor_id"),reason:r.get("reason"),occurred_at:r.get("occurred_at")}).collect())
    }
    /// Submit under Company → Employment locks, including the account-link reproof.
    pub async fn submit_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewRequest,
    ) -> Result<Request> {
        let client = db.get_mut().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, SUBMIT).await?;
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.claims.submit_request"),
            )
            .await?;
        let saved = self
            .submit_request_in(&mut tx, scope, company_id, input, None)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }
    pub(super) async fn submit_request_in(
        &self,
        tx: &mut Tx<'_>,
        scope: &Scope,
        company_id: i64,
        input: &NewRequest,
        expected_review: Option<bool>,
    ) -> Result<Request> {
        if scope.impersonator().is_some() {
            return Err(ClaimsError::Unauthorized);
        }
        writable(tx.sql(), scope, company_id).await?;
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SUBMIT)
            .await?;
        let input = self.checked_request(tx.sql(), scope, input).await?;
        let claim_type =
            catalog::lock_claim_type(tx.sql(), scope.tenant(), company_id, input.claim_type_id)
                .await?
                .ok_or(ClaimsError::ClaimTypeUnavailable)?;
        let category =
            catalog::find_category(tx.sql(), scope.tenant(), company_id, claim_type.category_id)
                .await?
                .ok_or(ClaimsError::ClaimTypeUnavailable)?;
        if !claim_type.active || !category.active {
            return Err(ClaimsError::ClaimTypeUnavailable);
        }
        if claim_type.eligibility == "assigned_only"
            && !crate::assignments::assigned_type_ids(
                tx.sql(),
                scope.tenant(),
                company_id,
                me.employee_id,
                input.incurred_on,
            )
            .await?
            .contains(&claim_type.id)
        {
            return Err(ClaimsError::ClaimTypeNotAssigned);
        }
        if input.incurred_on > self.company_today(tx.sql(), scope, company_id).await? {
            return Err(ClaimsError::FutureIncurredOn);
        }
        let policy = policies::list(tx.sql(), scope.tenant(), company_id)
            .await?
            .into_iter()
            .find(|p| {
                p.claim_type_id == claim_type.id
                    && p.effective_from <= input.incurred_on
                    && p.effective_to.is_none_or(|to| to >= input.incurred_on)
            })
            .ok_or(ClaimsError::NoEffectivePolicy)?;
        if input.currency != policy.currency
            || !self
                .company_currencies(tx.sql(), scope, company_id)
                .await?
                .contains(&input.currency)
        {
            return Err(ClaimsError::CurrencyNotAllowed);
        }
        let receipt_required = claim_type.receipt_requirement == "always"
            || (claim_type.receipt_requirement == "above_threshold"
                && policy
                    .receipt_threshold
                    .is_some_and(|threshold| input.amount > threshold));
        if receipt_required && input.receipt_number.is_none() {
            return Err(ClaimsError::ReceiptRequired);
        }
        submission_limits(tx.sql(), scope, company_id, me.employee_id, &input, &policy).await?;
        let confirmed = duplicates(tx.sql(), scope, company_id, me.employee_id, &input).await?;
        let review = self
            .requires_approval_on(tx.sql(), scope, company_id)
            .await?;
        if expected_review.is_some_and(|expected| expected != review) {
            return Err(ClaimsError::ApprovalModeChanged);
        }
        if review {
            let submitted = requests::insert_submitted(
                tx,
                scope,
                company_id,
                me.employee_id,
                policy.id,
                input,
                confirmed,
            )
            .await?;
            let wf_id = crate::approval::submit_in(
                tx,
                scope,
                &self.workflow,
                submitted.id,
                submitted.approval_round,
            )
            .await?;
            requests::bind_workflow(tx, scope.tenant(), company_id, submitted, wf_id).await
        } else {
            let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
            let saved = requests::insert_approved(
                tx,
                scope,
                (company_id, me.employee_id, policy.id),
                input,
                confirmed,
                actor_name,
            )
            .await?;
            self.publish_claim(tx, scope, company_id, &saved).await?;
            Ok(saved)
        }
    }

    pub async fn withdraw_request(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        let client = db.get_mut().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, SUBMIT).await?;
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.claims.withdraw_request"),
            )
            .await?;
        let saved = self
            .withdraw_request_in(&mut tx, scope, company_id, request_id)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }
    pub(super) async fn withdraw_request_in(
        &self,
        tx: &mut Tx<'_>,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Request> {
        writable(tx.sql(), scope, company_id).await?;
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SUBMIT)
            .await?;
        let old = requests::find(tx.sql(), scope.tenant(), company_id, request_id, true).await?;
        if old.employee_id != me.employee_id {
            return Err(ClaimsError::NotFound);
        }
        if old.status != "submitted" {
            return Err(ClaimsError::NotWithdrawable);
        }
        if old.approval_pending {
            if scope.impersonator().is_some() {
                return Err(ClaimsError::Unauthorized);
            }
            let wf_id = old.approval_request.ok_or(ClaimsError::NotWithdrawable)?;
            let history = self
                .workflow
                .approval_history_on(tx.sql(), scope, wf_id, 0, 1)
                .await?;
            if !history.can_recall {
                return Err(ClaimsError::NotWithdrawable);
            }
            self.workflow
                .recall_approval_in(
                    tx,
                    scope,
                    wf_id,
                    history.request.version,
                    "Claim withdrawn.",
                )
                .await?;
            return requests::find(tx.sql(), scope.tenant(), company_id, request_id, false).await;
        }
        let mut new = old.clone();
        new.status = "withdrawn".into();
        new.withdrawn_by_actor_id = Some(scope.user());
        let saved =
            requests::transition(tx, scope.tenant(), company_id, old, new, scope.user(), None)
                .await?;
        Ok(saved)
    }

    pub async fn approve_request(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        input: &Approval,
    ) -> Result<Request> {
        self.decide(db, scope, company_id, request_id, Decision::Approve(input))
            .await
    }
    pub async fn reject_request(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        input: &Rejection,
    ) -> Result<Request> {
        self.decide(db, scope, company_id, request_id, Decision::Reject(input))
            .await
    }
    pub async fn reimburse_request(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        request_id: i64,
        input: &Reimbursement,
    ) -> Result<crate::PaymentReceipt> {
        self.decide(
            db,
            scope,
            company_id,
            request_id,
            Decision::Reimburse(input),
        )
        .await
        .map(crate::PaymentReceipt::individual)
    }
    async fn decide(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: Decision<'_>,
    ) -> Result<Request> {
        let (capability, _from, action) = match decision {
            Decision::Approve(_) => (APPROVE, "submitted", "people.claims.approve_request"),
            Decision::Reject(_) => (APPROVE, "submitted", "people.claims.reject_request"),
            Decision::Reimburse(_) => (REIMBURSE, "approved", "people.claims.reimburse_request"),
        };
        let client = db.get_mut().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, capability).await?;
        let mut tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        let saved = self
            .decide_in(&mut tx, scope, company_id, id, decision)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }
    pub(super) async fn decide_in(
        &self,
        tx: &mut Tx<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: Decision<'_>,
    ) -> Result<Request> {
        if matches!(decision, Decision::Reimburse(_)) && scope.impersonator().is_some() {
            return Err(ClaimsError::Unauthorized);
        }
        let (capability, from, _action) = match decision {
            Decision::Approve(_) => (APPROVE, "submitted", "people.claims.approve_request"),
            Decision::Reject(_) => (APPROVE, "submitted", "people.claims.reject_request"),
            Decision::Reimburse(_) => (REIMBURSE, "approved", "people.claims.reimburse_request"),
        };
        writable(tx.sql(), scope, company_id).await?;
        authorization::authorize(tx.sql(), scope, company_id, capability).await?;
        let unlocked = requests::find(tx.sql(), scope.tenant(), company_id, id, false).await?;
        let legacy_review = matches!(decision, Decision::Approve(_) | Decision::Reject(_));
        let payment = if legacy_review {
            self.refuse_own(tx, scope, company_id, &unlocked, capability)
                .await?;
            if unlocked.status != from
                || unlocked.approval_pending
                || unlocked.approval_request.is_some()
            {
                return Err(ClaimsError::NotDecidable);
            }
            None
        } else {
            if unlocked.status != from {
                return Err(ClaimsError::NotDecidable);
            }
            let requires_approval = self
                .requires_approval_on(tx.sql(), scope, company_id)
                .await?;
            let self_paid = self
                .prove_payer(tx, scope, company_id, &unlocked, requires_approval)
                .await?;
            let payer = self.account_name(tx.sql(), scope, scope.user()).await?;
            Some((payer, self_paid))
        };
        let old = requests::find(tx.sql(), scope.tenant(), company_id, id, true).await?;
        if old.status != from
            || (legacy_review && (old.approval_pending || old.approval_request.is_some()))
        {
            return Err(ClaimsError::NotDecidable);
        }
        let places = self.places(tx.sql(), scope, &old.currency).await?;
        let mut new = decision.apply(&old, scope.user(), places)?;
        if let Some((payer, self_paid)) = payment {
            new.reimbursed_by_name = Some(payer);
            new.self_paid = Some(self_paid);
        } else {
            new.decided_by_name = Some(self.account_name(tx.sql(), scope, scope.user()).await?);
        }
        let saved =
            requests::transition(tx, scope.tenant(), company_id, old, new, scope.user(), None)
                .await?;
        if saved.status != "rejected" {
            self.publish_claim(tx, scope, company_id, &saved).await?;
        }
        Ok(saved)
    }
    pub(super) async fn prove_payer(
        &self,
        tx: &Tx<'_>,
        scope: &Scope,
        company: i64,
        request: &Request,
        requires_approval: bool,
    ) -> Result<bool> {
        let linked = self
            .workforce
            .owns_employee(tx, scope, company, request.employee_id, REIMBURSE)
            .await?;
        let self_paid = request.is_own(scope.user(), linked.then_some(request.employee_id));
        if self_paid {
            if !request.allows_self_payment(requires_approval) {
                return Err(ClaimsError::OwnClaim);
            }
            let me = self
                .workforce
                .lock_self_employee(tx, scope, company, REIMBURSE)
                .await?;
            if me.employee_id != request.employee_id {
                return Err(ClaimsError::OwnClaim);
            }
        }
        Ok(self_paid)
    }

    pub(crate) async fn refuse_own(
        &self,
        tx: &Tx<'_>,
        scope: &Scope,
        company: i64,
        request: &Request,
        capability: &str,
    ) -> Result<()> {
        let linked = self
            .workforce
            .owns_employee(tx, scope, company, request.employee_id, capability)
            .await?;
        if request.submitted_by_actor_id == scope.user() || linked {
            return Err(ClaimsError::OwnClaim);
        }
        if !self
            .workforce
            .team_contains(tx.sql(), scope, company, request.employee_id)
            .await?
        {
            return Err(ClaimsError::NotFound);
        }
        Ok(())
    }
    pub(crate) async fn publish_claim(
        &self,
        tx: &mut Tx<'_>,
        scope: &Scope,
        company: i64,
        request: &Request,
    ) -> Result<()> {
        let facts = tx
            .sql()
            .query_one(
                "SELECT c.code, to_char(r.approval_date, 'YYYY-MM-DD') AS approval_date
                 FROM people_claim_submissions r
                 JOIN people_claim_catalog_types t
                   ON t.tenant_id=r.tenant_id AND t.company_id=r.company_id AND t.id=r.claim_type_id
                 JOIN people_claim_catalog_groups c
                   ON c.tenant_id=t.tenant_id AND c.company_id=t.company_id AND c.id=t.category_id
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
                &[&scope.tenant(), &company, &request.id],
            )
            .await
            .map_err(Error::from)?;
        let category: String = facts.get("code");
        let approval_date: String = facts.get("approval_date");
        let name = if request.status == "approved" {
            REQUEST_APPROVED
        } else {
            REQUEST_REIMBURSED
        };
        let mut payload = json!({"company_id":company,"claim_id":request.id,"reference":format!("CLM-{}",request.id),"currency":request.currency,"approved_amount":money::text(request.approved_amount),"approval_date":approval_date,"category_code":category});
        if request.status == "reimbursed" {
            payload["reimbursed_at"] = json!(request.reimbursed_at);
            payload["payment_reference"] = json!(request.payment_reference);
        }
        self.events
            .record(
                tx,
                NewEvent {
                    name,
                    subject: &format!("claim:{}", request.id),
                    key: &format!("claim:{}:{}", request.id, request.status),
                    payload,
                },
            )
            .await?;
        Ok(())
    }
    /// The one claims read. Mine is resolved from the signed-in employee;
    /// team visibility always requires APPROVE, independently of payment rights.
    pub async fn requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        team: bool,
        status: &str,
        employee_id: Option<i64>,
        request_id: Option<i64>,
    ) -> Result<Vec<QueueClaim>> {
        let client = db.get().await.map_err(Error::from)?;
        self.requests_on(
            &**client,
            scope,
            company_id,
            team,
            status,
            employee_id,
            request_id,
        )
        .await
    }

    pub(super) async fn requests_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        team: bool,
        status: &str,
        employee_id: Option<i64>,
        request_id: Option<i64>,
    ) -> Result<Vec<QueueClaim>> {
        if !status.is_empty() && !crate::REQUEST_STATUSES.contains(&status) {
            return Err(ClaimsError::Invalid(vec![FieldError::new(
                "status",
                "is invalid",
            )]));
        }
        let employee = if team {
            authorization::authorize(client, scope, company_id, APPROVE).await?;
            employee_id
        } else {
            let me = self.self_employee(client, scope, company_id).await?;
            if employee_id.is_some_and(|id| id != me.id) {
                return Err(ClaimsError::NotFound);
            }
            Some(me.id)
        };
        let mut subjects = None;
        if team {
            subjects = self.workforce.team_ids(client, scope, company_id).await?;
            // A record link has no audience. A reviewer may also open their
            // own record through the same link with current self-service access.
            if let (Some(ids), Some(_)) = (&mut subjects, request_id) {
                if let Ok(me) = self
                    .workforce
                    .authorize_self(client, scope, company_id, SUBMIT)
                    .await
                {
                    ids.push(me.employee_id);
                }
            }
        }
        let order = if status == "submitted" { "ASC" } else { "DESC" };
        let limit = if team { " LIMIT 500" } else { "" };
        let rows = client.query(&format!("SELECT {} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND ($3='' OR r.status=$3) AND ($4::bigint IS NULL OR r.employee_id=$4) AND ($5::bigint IS NULL OR r.id=$5) AND ($6::bigint[] IS NULL OR r.employee_id=ANY($6)) ORDER BY r.id {order}{limit}", requests::COLUMNS), &[&scope.tenant(), &company_id, &status, &employee, &request_id, &subjects]).await.map_err(Error::from)?;
        let requests = rows
            .iter()
            .map(requests::read)
            .collect::<bilibi_database::Result<Vec<_>>>()?;
        self.decorate(client, scope, company_id, requests).await
    }
    /// Employees a reviewer may select independently of the bounded queue.
    pub async fn request_employees(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        status: &str,
    ) -> Result<Vec<crate::AssignableEmployee>> {
        if !status.is_empty() && !crate::REQUEST_STATUSES.contains(&status) {
            return Err(ClaimsError::Invalid(vec![FieldError::new(
                "status",
                "is invalid",
            )]));
        }
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, APPROVE).await?;
        let team = self
            .workforce
            .team_ids(&**client, scope, company_id)
            .await?;
        let employee_ids: Vec<i64> = client
            .query(
                "SELECT DISTINCT employee_id FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND ($3='' OR status=$3) AND ($4::bigint[] IS NULL OR employee_id=ANY($4)) ORDER BY employee_id",
                &[&scope.tenant(), &company_id, &status, &team],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(|row| row.get(0))
            .collect();
        self.employee_options(&**client, scope, company_id, Some(&employee_ids))
            .await
    }
    pub(crate) async fn decorate(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        requests: Vec<Request>,
    ) -> Result<Vec<QueueClaim>> {
        let ids: Vec<_> = requests
            .iter()
            .map(|r| r.employee_id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut employees = Vec::new();
        for page in ids.chunks(crate::MEMBER_LIMIT) {
            employees.extend(
                self.workforce
                    .employees_at_any_status(client, scope, company, Some(page))
                    .await?
                    .require_current()
                    .map_err(|_| ClaimsError::EmployeeNotFound)?,
            );
        }
        let types = catalog::claim_types(client, scope.tenant(), company).await?;
        let categories = catalog::categories(client, scope.tenant(), company).await?;
        requests
            .into_iter()
            .map(|request| {
                let employee = employees
                    .iter()
                    .find(|e| e.reference.stable_id == request.employee_id.to_string());
                let kind = types
                    .iter()
                    .find(|t| t.id == request.claim_type_id)
                    .ok_or(ClaimsError::ClaimTypeNotFound)?;
                let category = categories
                    .iter()
                    .find(|c| c.id == kind.category_id)
                    .ok_or(ClaimsError::CategoryNotFound)?;
                Ok(QueueClaim {
                    employee_number: employee.map(|e| e.employee_number.clone()),
                    employee_name: employee.map(|e| e.display_name.clone()),
                    category_name: category.name.clone(),
                    claim_type_code: kind.code.clone(),
                    claim_type_name: kind.name.clone(),
                    request,
                })
            })
            .collect()
    }
    /// Payroll configuration read: live source types incurred in the inclusive period.
    pub async fn requested_claim_type_ids(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        from: Date,
        to: Date,
    ) -> Result<Vec<i64>> {
        let client = db.get().await.map_err(Error::from)?;
        self.requested_claim_type_ids_on(&**client, scope, company_id, from, to)
            .await
    }

    pub async fn requested_claim_type_ids_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        from: Date,
        to: Date,
    ) -> Result<Vec<i64>> {
        company(client, scope, company_id).await?;
        Ok(client.query("SELECT DISTINCT claim_type_id FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND status NOT IN ('withdrawn','rejected') AND incurred_on BETWEEN $3::text::date AND $4::text::date ORDER BY claim_type_id", &[&scope.tenant(),&company_id,&from.to_string(),&to.to_string()]).await.map_err(Error::from)?.iter().map(|r|r.get(0)).collect())
    }
}

pub(crate) enum Decision<'a> {
    Approve(&'a Approval),
    Reject(&'a Rejection),
    Reimburse(&'a Reimbursement),
}
impl Decision<'_> {
    /// `places` are the claim currency's decimals; only a typed approved
    /// amount is checked against them.
    pub(crate) fn apply(
        self,
        old: &Request,
        actor: i64,
        places: Option<bilibi_currency::Places>,
    ) -> Result<Request> {
        let mut new = old.clone();
        let mut errors = Vec::new();
        match self {
            Self::Approve(input) => {
                // The claimed amount is already on record, so approving it
                // whole is not a new figure, however finely it was claimed.
                let typed = input.approved_amount.filter(|typed| *typed != old.amount);
                // A legacy code Core does not know still has the column's
                // limit of four decimals.
                let places = places.unwrap_or(bilibi_currency::Places::UNIT_PRICE);
                let amount = match typed {
                    None => old.amount,
                    Some(typed) => money::validate_amount(
                        &mut errors,
                        "approved_amount",
                        Some(typed),
                        money::Min::Positive,
                        places,
                    )
                    .unwrap_or(typed),
                };
                let reason = requests::optional_text(
                    &mut errors,
                    "decision_reason",
                    input.decision_reason.as_deref(),
                    500,
                );
                if amount > old.amount {
                    errors.push(FieldError::new(
                        "approved_amount",
                        "must not exceed the claimed amount",
                    ));
                }
                if amount < old.amount && reason.is_none() {
                    errors.push(FieldError::new(
                        "decision_reason",
                        "is required when approving less than claimed",
                    ));
                }
                new.status = "approved".into();
                new.approved_amount = Some(amount);
                new.decision_reason = reason;
                new.decided_by_actor_id = Some(actor);
            }
            Self::Reject(input) => {
                let reason = requests::optional_text(
                    &mut errors,
                    "decision_reason",
                    Some(&input.decision_reason),
                    500,
                );
                if reason.is_none() {
                    errors.push(FieldError::new("decision_reason", "can't be blank"));
                }
                new.status = "rejected".into();
                new.decision_reason = reason;
                new.decided_by_actor_id = Some(actor);
            }
            Self::Reimburse(input) => {
                new.payment_reference = requests::optional_text(
                    &mut errors,
                    "payment_reference",
                    input.payment_reference.as_deref(),
                    100,
                );
                new.status = "reimbursed".into();
                new.reimbursed_by_actor_id = Some(actor);
            }
        }
        if errors.is_empty() {
            Ok(new)
        } else {
            Err(ClaimsError::Invalid(errors))
        }
    }
}
pub(crate) fn reimbursement(old: &Request, actor: i64, input: &Reimbursement) -> Result<Request> {
    Decision::Reimburse(input).apply(old, actor, None)
}

async fn submission_limits(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    employee: i64,
    input: &NewRequest,
    policy: &crate::Policy,
) -> Result<()> {
    if policy
        .per_claim_limit
        .is_some_and(|limit| input.amount > limit)
    {
        return Err(ClaimsError::PerClaimLimitExceeded);
    }
    // Compare in SQL NUMERIC: a sum can exceed rust_decimal's range even
    // though every individual stored value fits. Approved amounts replace claimed.
    let row=client.query_one("SELECT COALESCE(sum(COALESCE(approved_amount,amount)) FILTER (WHERE date_trunc('month',incurred_on)=date_trunc('month',$6::text::date)),0)+$7 > $8 AS month_exceeded,COALESCE(sum(COALESCE(approved_amount,amount)),0)+$7 > $9 AS year_exceeded FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND claim_type_id=$4 AND currency=$5 AND status NOT IN ('withdrawn','rejected') AND date_trunc('year',incurred_on)=date_trunc('year',$6::text::date)", &[&scope.tenant(),&company,&employee,&input.claim_type_id,&input.currency,&input.incurred_on.to_string(),&input.amount,&policy.monthly_limit,&policy.yearly_limit]).await.map_err(Error::from)?;
    if row.get::<_, Option<bool>>("month_exceeded") == Some(true) {
        return Err(ClaimsError::MonthlyLimitExceeded);
    }
    if row.get::<_, Option<bool>>("year_exceeded") == Some(true) {
        return Err(ClaimsError::YearlyLimitExceeded);
    }
    Ok(())
}
async fn duplicates(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    employee: i64,
    input: &NewRequest,
) -> Result<bool> {
    let row=client.query_one("SELECT EXISTS (SELECT 1 FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND status NOT IN ('withdrawn','rejected') AND receipt_number=$4) AS receipt, EXISTS (SELECT 1 FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND status NOT IN ('withdrawn','rejected') AND claim_type_id=$5 AND currency=$6 AND incurred_on=$7::text::date AND amount=$8) AS shape", &[&scope.tenant(),&company,&employee,&input.receipt_number,&input.claim_type_id,&input.currency,&input.incurred_on.to_string(),&input.amount]).await.map_err(Error::from)?;
    if row.get::<_, bool>("receipt") {
        return Err(ClaimsError::DuplicateReceipt);
    }
    if row.get::<_, bool>("shape") {
        if input.confirm_duplicate {
            return Ok(true);
        }
        return Err(ClaimsError::PossibleDuplicate);
    }
    Ok(false)
}
