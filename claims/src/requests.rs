//! Request records, validation and persistence, mirroring Bilimbi Claims.Request.
use crate::{
    approval::CASE_KEY, assignments, authorization, money, policies, workflow::Decision, writable,
    Claims, ClaimsError, FieldError, OpenClaimType, Result, SelfEmployee, Tx, APPROVE,
};
use bilibi_database::{Change, Db, Error};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::Scope;
use bilibi_workflow::{ApprovalOutcome, ApprovalSummary};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_postgres::{GenericClient, Row, Transaction};

#[derive(Clone, Debug)]
pub struct NewRequest {
    pub claim_type_id: i64,
    pub incurred_on: Date,
    pub amount: Decimal,
    pub currency: String,
    pub description: Option<String>,
    pub receipt_number: Option<String>,
    pub confirm_duplicate: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Approval {
    /// Absent means the full claimed amount.
    pub approved_amount: Option<Decimal>,
    pub decision_reason: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Rejection {
    pub decision_reason: String,
}
#[derive(Clone, Debug, Default)]
pub struct Reimbursement {
    pub payment_reference: Option<String>,
}

/// Stored facts; timestamps are ISO 8601 UTC text, amounts exact decimals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Request {
    pub id: i64,
    pub employee_id: i64,
    pub claim_type_id: i64,
    pub claim_policy_id: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub incurred_on: Date,
    pub amount: Decimal,
    pub currency: String,
    pub description: Option<String>,
    pub receipt_number: Option<String>,
    pub status: String,
    pub duplicate_confirmed: bool,
    pub submitted_by_actor_id: i64,
    pub submitted_at: String,
    pub withdrawn_by_actor_id: Option<i64>,
    pub withdrawn_at: Option<String>,
    pub approved_amount: Option<Decimal>,
    pub decided_by_actor_id: Option<i64>,
    pub decided_by_name: Option<String>,
    pub decided_at: Option<String>,
    pub decision_reason: Option<String>,
    pub reimbursed_by_actor_id: Option<i64>,
    pub reimbursed_by_name: Option<String>,
    pub self_paid: Option<bool>,
    pub reimbursed_at: Option<String>,
    pub payment_reference: Option<String>,
    pub handoff_batch_id: Option<i64>,
    pub approval_request: Option<i64>,
    pub approval_pending: bool,
    pub approval_round: i64,
}
impl Request {
    pub(crate) fn is_own(&self, actor: i64, linked_employee: Option<i64>) -> bool {
        self.submitted_by_actor_id == actor || linked_employee == Some(self.employee_id)
    }

    pub(super) fn payment_summary(&self) -> Value {
        json!({"id":self.id,"amount":self.approved_amount,"currency":self.currency})
    }

    pub(crate) fn allows_self_payment(&self, requires_approval: bool) -> bool {
        !requires_approval && self.recorded_directly()
    }

    // A pre-Workflow decision also has round zero, but had a separate reviewer.
    pub(crate) fn recorded_directly(&self) -> bool {
        self.approval_round == 0
            && self.decided_by_actor_id == Some(self.submitted_by_actor_id)
            && self.decided_by_name.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RequestEvent {
    pub id: i64,
    pub from_status: Option<String>,
    pub to_status: String,
    pub actor_id: i64,
    pub reason: Option<String>,
    pub occurred_at: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct QueueClaim {
    #[serde(flatten)]
    pub request: Request,
    pub employee_number: Option<String>,
    pub employee_name: Option<String>,
    pub category_name: String,
    pub claim_type_code: String,
    pub claim_type_name: String,
}

pub(crate) const WRITE_TIME: &str = "date_trunc('second',statement_timestamp() AT TIME ZONE 'UTC')";

pub(crate) const COLUMNS: &str = "r.id,r.employee_id,r.claim_type_id,r.claim_policy_id, \
 to_char(r.incurred_on,'YYYY-MM-DD') AS expense_date,r.amount,r.currency,r.description, \
 r.receipt_number,r.status,r.duplicate_confirmed,r.submitted_by_actor_id, \
 to_char(r.submitted_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS submission_time, \
 r.withdrawn_by_actor_id,to_char(r.withdrawn_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS withdrawal_time, \
 r.approved_amount,r.decided_by_actor_id,r.decided_by_name,to_char(r.decided_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS decision_time, \
 r.decision_reason,r.reimbursed_by_actor_id,r.reimbursed_by_name,r.self_paid,to_char(r.reimbursed_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS reimbursement_time, \
 r.payment_reference,r.handoff_batch_id,r.approval_request,r.approval_pending,r.approval_round";
pub(crate) fn read(row: &Row) -> bilibi_database::Result<Request> {
    Ok(Request {
        id: row.get("id"),
        employee_id: row.get("employee_id"),
        claim_type_id: row.get("claim_type_id"),
        claim_policy_id: row.get("claim_policy_id"),
        incurred_on: row
            .get::<_, String>("expense_date")
            .parse()
            .map_err(|_| Error::Internal)?,
        amount: row.get("amount"),
        currency: row.get("currency"),
        description: row.get("description"),
        receipt_number: row.get("receipt_number"),
        status: row.get("status"),
        duplicate_confirmed: row.get("duplicate_confirmed"),
        submitted_by_actor_id: row.get("submitted_by_actor_id"),
        submitted_at: row.get("submission_time"),
        withdrawn_by_actor_id: row.get("withdrawn_by_actor_id"),
        withdrawn_at: row.get("withdrawal_time"),
        approved_amount: row.get("approved_amount"),
        decided_by_actor_id: row.get("decided_by_actor_id"),
        decided_by_name: row.get("decided_by_name"),
        decided_at: row.get("decision_time"),
        decision_reason: row.get("decision_reason"),
        reimbursed_by_actor_id: row.get("reimbursed_by_actor_id"),
        reimbursed_by_name: row.get("reimbursed_by_name"),
        self_paid: row.get("self_paid"),
        reimbursed_at: row.get("reimbursement_time"),
        payment_reference: row.get("payment_reference"),
        handoff_batch_id: row.get("handoff_batch_id"),
        approval_request: row.get("approval_request"),
        approval_pending: row.get("approval_pending"),
        approval_round: row.get("approval_round"),
    })
}
pub(crate) async fn find(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
    lock: bool,
) -> Result<Request> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let row = client.query_opt(&format!("SELECT {COLUMNS} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3{suffix}"), &[&tenant,&company,&id]).await.map_err(Error::from)?.ok_or(ClaimsError::NotFound)?;
    Ok(read(&row)?)
}
pub(crate) async fn of_employee(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    employee: i64,
) -> Result<Vec<Request>> {
    client.query(&format!("SELECT {COLUMNS} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.employee_id=$3 ORDER BY r.incurred_on DESC,r.id DESC"), &[&tenant,&company,&employee]).await.map_err(Error::from)?.iter().map(|r| read(r).map_err(Into::into)).collect()
}
pub(crate) fn optional_text(
    errors: &mut Vec<FieldError>,
    field: &'static str,
    value: Option<&str>,
    max: usize,
) -> Option<String> {
    let value = value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if value.as_ref().is_some_and(|s| s.chars().count() > max) {
        errors.push(FieldError::new(
            field,
            format!("should be at most {max} character(s)"),
        ));
    }
    value
}
/// Without `places` only the shape is checked; [`Claims::checked_request`](crate::Claims)
/// is the full check.
pub(crate) fn validate(
    input: &NewRequest,
    places: Option<bilibi_currency::Places>,
) -> Result<NewRequest> {
    let mut input = input.clone();
    let mut errors = Vec::new();
    if input.claim_type_id <= 0 {
        errors.push(FieldError::new("claim_type_id", "can't be blank"));
    }
    input.currency =
        crate::text_field(&mut errors, "currency", &input.currency, 3).to_ascii_uppercase();
    if !input.currency.is_empty() && !crate::currency_shaped(&input.currency) {
        errors.push(FieldError::new("currency", "has invalid format"));
    }
    input.description = optional_text(
        &mut errors,
        "description",
        input.description.as_deref(),
        500,
    );
    let receipt = input.receipt_number.as_ref().map(|s| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase()
    });
    input.receipt_number = optional_text(&mut errors, "receipt_number", receipt.as_deref(), 100);
    match places {
        Some(places) => {
            if let Some(amount) = money::validate_amount(
                &mut errors,
                "amount",
                Some(input.amount),
                money::Min::Positive,
                places,
            ) {
                input.amount = amount;
            }
        }
        None => money::validate_bounds(&mut errors, "amount", input.amount, money::Min::Positive),
    }
    if errors.is_empty() {
        Ok(input)
    } else {
        Err(ClaimsError::Invalid(errors))
    }
}

pub(crate) async fn insert_submitted(
    tx: &mut Tx<'_>,
    scope: &Scope,
    company: i64,
    employee: i64,
    policy: i64,
    input: NewRequest,
    confirmed: bool,
) -> Result<Request> {
    let (tenant, actor) = (scope.tenant(), scope.user());
    Ok(tx.mutate(move |sql| Box::pin(async move {
        let row = sql.query_one(&format!("INSERT INTO people_claim_submissions AS r (tenant_id,company_id,employee_id,claim_type_id,claim_policy_id,incurred_on,amount,currency,description,receipt_number,status,duplicate_confirmed,submitted_by_actor_id,submitted_at,approval_round) VALUES ($1,$2,$3,$4,$5,$6::text::date,$7,$8,$9,$10,'submitted',$11,$12,date_trunc('second',now() AT TIME ZONE 'UTC'),1) RETURNING {COLUMNS}"), &[&tenant,&company,&employee,&input.claim_type_id,&policy,&input.incurred_on.to_string(),&input.amount,&input.currency,&input.description,&input.receipt_number,&confirmed,&actor]).await?;
        let request = read(&row)?;
        let mut changes = vec![Change{kind:"people_claim_submission".into(),id:request.id,old:json!({}),new:json!(request)}];
        changes.push(history(sql,tenant,company,&request,None,actor,&request.submitted_at).await?);
        Ok((request,changes))
    })).await?)
}

pub(crate) async fn insert_approved(
    tx: &mut Tx<'_>,
    scope: &Scope,
    (company, employee, policy): (i64, i64, i64),
    input: NewRequest,
    confirmed: bool,
    actor_name: String,
) -> Result<Request> {
    let (tenant, actor) = (scope.tenant(), scope.user());
    Ok(tx.mutate(move |sql| Box::pin(async move {
        let row = sql.query_one(&format!("INSERT INTO people_claim_submissions AS r (tenant_id,company_id,employee_id,claim_type_id,claim_policy_id,incurred_on,amount,currency,description,receipt_number,status,duplicate_confirmed,submitted_by_actor_id,submitted_at,approved_amount,decided_by_actor_id,decided_by_name,decided_at,approval_round,approval_pending,inserted_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6::text::date,$7,$8,$9,$10,'approved',$11,$12,{WRITE_TIME},$7,$12,$13,{WRITE_TIME},0,false,{WRITE_TIME},{WRITE_TIME}) RETURNING {COLUMNS}"), &[&tenant,&company,&employee,&input.claim_type_id,&policy,&input.incurred_on.to_string(),&input.amount,&input.currency,&input.description,&input.receipt_number,&confirmed,&actor,&actor_name]).await?;
        let request = read(&row)?;
        let mut changes = vec![Change{kind:"people_claim_submission".into(),id:request.id,old:json!({}),new:json!(request)}];
        changes.push(history(sql,tenant,company,&request,None,actor,&request.submitted_at).await?);
        Ok((request,changes))
    })).await?)
}

pub(crate) async fn bind_workflow(
    tx: &mut Tx<'_>,
    tenant: i64,
    company: i64,
    old: Request,
    wf_id: i64,
) -> Result<Request> {
    Ok(tx.mutate(move |sql| Box::pin(async move {
        let row = sql.query_one(&format!("UPDATE people_claim_submissions AS r SET approval_request=$4,approval_pending=true,updated_at=date_trunc('second',now() AT TIME ZONE 'UTC') WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3 RETURNING {COLUMNS}"), &[&tenant,&company,&old.id,&wf_id]).await?;
        let updated = read(&row)?;
        Ok((updated.clone(), vec![Change{kind:"people_claim_submission".into(),id:updated.id,old:json!(old),new:json!(updated)}]))
    })).await?)
}

pub(crate) async fn transition(
    tx: &mut Tx<'_>,
    tenant: i64,
    company: i64,
    old: Request,
    new: Request,
    actor: i64,
    batch_paid_at: Option<String>,
) -> Result<Request> {
    Ok(tx.mutate(move |sql| Box::pin(async move {
        let row = sql.query_one(&format!("UPDATE people_claim_submissions AS r SET status=$4::text,withdrawn_by_actor_id=$5,withdrawn_at=CASE WHEN $4::text='withdrawn' THEN operation.occurred_at ELSE withdrawn_at END,approved_amount=$6,decided_by_actor_id=$7,decided_at=CASE WHEN $4::text IN ('approved','rejected') THEN operation.occurred_at ELSE decided_at END,decision_reason=$8,reimbursed_by_actor_id=$9,reimbursed_at=CASE WHEN $4::text='reimbursed' THEN operation.occurred_at ELSE reimbursed_at END,payment_reference=$10,decided_by_name=$11,approval_pending=$12,reimbursed_by_name=$13,self_paid=$14,updated_at=operation.occurred_at FROM (SELECT COALESCE($15::text::timestamp, CASE WHEN $4::text IN ('approved','reimbursed') THEN {WRITE_TIME} ELSE date_trunc('second',now() AT TIME ZONE 'UTC') END) AS occurred_at) operation WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3 RETURNING {COLUMNS}, to_char(r.updated_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS operation_time"), &[&tenant,&company,&old.id,&new.status,&new.withdrawn_by_actor_id,&new.approved_amount,&new.decided_by_actor_id,&new.decision_reason,&new.reimbursed_by_actor_id,&new.payment_reference,&new.decided_by_name,&new.approval_pending,&new.reimbursed_by_name,&new.self_paid,&batch_paid_at]).await?;
        let updated = read(&row)?;
        let mut changes = vec![Change{kind:"people_claim_submission".into(),id:updated.id,old:json!(old),new:json!(updated)}];
        changes.push(history(sql,tenant,company,&updated,Some(old.status),actor,row.get("operation_time")).await?);
        Ok((updated,changes))
    })).await?)
}

impl Claims {
    /// The working employee the scope's signed-in actor is linked to in the
    /// company, resolved now, once the actor holds `people.claims.submit`
    /// there (Bilimbi `self_service_employee/2`).
    pub async fn self_service_employee(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<SelfEmployee> {
        let client = db.get().await.map_err(Error::from)?;
        self.self_service_employee_on(&**client, scope, company_id)
            .await
    }

    pub(crate) async fn self_service_employee_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<SelfEmployee> {
        self.self_employee(client, scope, company_id).await
    }

    /// Claim types open today for the actor's own linked employee
    /// (`people.claims.submit`); see [`Claims::open_claim_types`].
    pub async fn self_open_claim_types(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<OpenClaimType>> {
        let client = db.get().await.map_err(Error::from)?;
        self.self_open_claim_types_on(&**client, scope, company_id)
            .await
    }

    pub(crate) async fn self_open_claim_types_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<OpenClaimType>> {
        let employee = self.self_employee(client, scope, company_id).await?;
        let on_date = self.company_today(client, scope, company_id).await?;
        let assigned = assignments::assigned_type_ids(
            client,
            scope.tenant(),
            company_id,
            employee.id,
            on_date,
        )
        .await?;
        policies::open_types(client, scope.tenant(), company_id, on_date, Some(&assigned)).await
    }

    pub(crate) async fn account_name(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        id: i64,
    ) -> Result<String> {
        let principal = PrincipalRef::new(PrincipalKind::User, id).map_err(|_| Error::Invalid)?;
        Ok(self
            .principals
            .rank(client, scope, &[principal], &Query::default())
            .await
            .map_err(|_| Error::Internal)?
            .label(principal))
    }

    pub(crate) async fn requires_approval_on(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company_id: i64,
    ) -> Result<bool> {
        Ok(self
            .workflow
            .optional_approval_submission_policy_on(sql, scope, CASE_KEY, company_id)
            .await?
            .is_some())
    }

    /// Whether expense claim submissions in `company_id` currently route through
    /// a published Base Workflow rule.
    pub async fn requires_approval(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<bool> {
        let client = db.get_mut_to_read().await.map_err(Error::from)?;
        let tx = client.transaction().await.map_err(Error::from)?;
        let requires = self.requires_approval_on(&tx, scope, company_id).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok(requires)
    }

    // A payer without submission or review rights can still settle their own
    // direct expenses. Do not expose the team queue or other personal history.
    pub(super) async fn own_payments(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<QueueClaim>> {
        let client = db.get_mut_to_read().await.map_err(Error::from)?;
        let tx = client.transaction().await.map_err(Error::from)?;
        let rows = self.own_payments_on(&tx, scope, company, None).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok(rows)
    }

    pub(super) async fn own_payments_on(
        &self,
        sql: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
    ) -> Result<Vec<QueueClaim>> {
        authorization::authorize(sql, scope, company, crate::REIMBURSE).await?;
        if scope.impersonator().is_some() {
            return Ok(vec![]);
        }
        let employee = match self.workforce.self_employee(sql, scope, company).await {
            Ok(me) => me.employee_id,
            Err(
                bilibi_people_workforce::WorkforceError::NotLinked
                | bilibi_people_workforce::WorkforceError::NotFound,
            ) => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        if self.requires_approval_on(sql, scope, company).await? {
            return Ok(vec![]);
        }
        let rows = sql
            .query(
                &format!(
                    "SELECT {COLUMNS} FROM people_claim_submissions r
            WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.employee_id=$3
              AND ($4::bigint IS NULL OR r.id=$4)
              AND r.status='approved'
            ORDER BY r.id DESC"
                ),
                &[&scope.tenant(), &company, &employee, &id],
            )
            .await
            .map_err(Error::from)?;
        let mut requests = rows
            .iter()
            .map(read)
            .collect::<bilibi_database::Result<Vec<_>>>()?;
        requests.retain(Request::recorded_directly);
        self.decorate(sql, scope, company, requests).await
    }

    pub(crate) async fn approval_vote_target(
        &self,
        db: &mut Db,
        scope: &Scope,
        wf_id: i64,
    ) -> Option<ApprovalVoteTarget> {
        let item = self.workflow.approval_detail(db, scope, wf_id).await.ok()?;
        let seat = item.seats.first()?.clone();
        let stage = item.request.stages.get(item.request.stage_index)?;
        // Workflow applies the owner's amount only on the last vote. For
        // unanimous seats count the votes on this step, not earlier steps.
        let final_vote = if item.request.stage_index + 1 != item.request.stages.len() {
            false
        } else if stage.mode == bilibi_workflow::ApprovalMode::Any || stage.seats.len() == 1 {
            true
        } else {
            let mut after = 0;
            let mut votes = 0;
            loop {
                let history = self
                    .workflow
                    .approval_history(db, scope, wf_id, after, 100)
                    .await
                    .ok()?;
                if history.request.version != item.request.version {
                    return None;
                }
                votes += history
                    .events
                    .iter()
                    .filter(|e| e["event"] == "decision" && e["detail"]["stage"] == stage.key)
                    .count();
                let Some(next) = history.next_cursor else {
                    break;
                };
                after = next;
            }
            votes + 1 == stage.seats.len()
        };
        Some(ApprovalVoteTarget {
            final_vote,
            request: item.request.id,
            version: item.request.version,
            subject_version: item.subject_version,
            routing_version: item.request.routing_version,
            stage: stage.key.clone(),
            seat,
            seats: item.seats,
            reason_required: item.approval_reason_required,
        })
    }

    pub(crate) async fn claim_summary_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Vec<ApprovalSummary>> {
        let request = find(client, scope.tenant(), company_id, id, false).await?;
        let decorated = self
            .decorate(client, scope, company_id, vec![request])
            .await?;
        let row = decorated.into_iter().next().ok_or(ClaimsError::NotFound)?;
        let mut items = vec![
            ApprovalSummary {
                label: "Employee".into(),
                value: row
                    .employee_name
                    .unwrap_or_else(|| format!("#{}", row.request.employee_id)),
            },
            ApprovalSummary {
                label: "Claim type".into(),
                value: format!("{} ({})", row.claim_type_name, row.category_name),
            },
            ApprovalSummary {
                label: "Expense date".into(),
                value: row.request.incurred_on.to_string(),
            },
            ApprovalSummary {
                label: "Amount".into(),
                value: format!("{} {}", row.request.amount, row.request.currency),
            },
        ];
        if let Some(receipt) = row.request.receipt_number.filter(|s| !s.is_empty()) {
            items.push(ApprovalSummary {
                label: "Receipt".into(),
                value: receipt,
            });
        }
        if let Some(description) = row.request.description.filter(|s| !s.is_empty()) {
            items.push(ApprovalSummary {
                label: "Description".into(),
                value: description,
            });
        }
        Ok(items)
    }

    pub(crate) async fn apply_review_in(
        &self,
        tx: &mut Tx<'_>,
        scope: &Scope,
        (company_id, id): (i64, i64),
        outcome: ApprovalOutcome,
        reason: &str,
        input: &Value,
    ) -> Result<()> {
        writable(tx.sql(), scope, company_id).await?;
        match outcome {
            ApprovalOutcome::Recalled => {
                let me = self
                    .workforce
                    .lock_self_employee(tx, scope, company_id, crate::SUBMIT)
                    .await?;
                let old = find(tx.sql(), scope.tenant(), company_id, id, true).await?;
                if old.employee_id != me.employee_id {
                    return Err(ClaimsError::NotFound);
                }
                if old.status != "submitted" || !old.approval_pending {
                    return Err(ClaimsError::NotWithdrawable);
                }
                let mut new = old.clone();
                new.status = "withdrawn".into();
                new.withdrawn_by_actor_id = Some(scope.user());
                new.approval_pending = false;
                transition(tx, scope.tenant(), company_id, old, new, scope.user(), None).await?;
                Ok(())
            }
            ApprovalOutcome::Approved | ApprovalOutcome::Rejected => {
                authorization::authorize(tx.sql(), scope, company_id, APPROVE).await?;
                let unlocked = find(tx.sql(), scope.tenant(), company_id, id, false).await?;
                self.refuse_own(tx, scope, company_id, &unlocked, APPROVE)
                    .await?;
                if unlocked.status != "submitted" {
                    return Err(ClaimsError::NotDecidable);
                }
                let old = find(tx.sql(), scope.tenant(), company_id, id, true).await?;
                if old.status != "submitted" {
                    return Err(ClaimsError::NotDecidable);
                }
                let places = self.places(tx.sql(), scope, &old.currency).await?;
                let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
                let mut new = match outcome {
                    ApprovalOutcome::Approved => {
                        let approved_amount = match input.get("approved_amount") {
                            Some(Value::String(raw)) => {
                                Some(Decimal::from_str_exact(raw.trim()).map_err(|_| {
                                    ClaimsError::Invalid(vec![FieldError::new(
                                        "approved_amount",
                                        "is invalid",
                                    )])
                                })?)
                            }
                            Some(_) => {
                                return Err(ClaimsError::Invalid(vec![FieldError::new(
                                    "approved_amount",
                                    "is invalid",
                                )]))
                            }
                            None => None,
                        };
                        let decision_reason =
                            (!reason.trim().is_empty()).then(|| reason.trim().to_owned());
                        Decision::Approve(&Approval {
                            approved_amount,
                            decision_reason,
                        })
                        .apply(&old, scope.user(), places)?
                    }
                    ApprovalOutcome::Rejected => Decision::Reject(&Rejection {
                        decision_reason: reason.to_owned(),
                    })
                    .apply(&old, scope.user(), places)?,
                    ApprovalOutcome::Recalled => unreachable!(),
                };
                new.decided_by_name = Some(actor_name);
                new.approval_pending = false;
                let saved =
                    transition(tx, scope.tenant(), company_id, old, new, scope.user(), None)
                        .await?;
                if saved.status == "approved" {
                    self.publish_claim(tx, scope, company_id, &saved).await?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct ApprovalVoteTarget {
    pub(crate) final_vote: bool,
    pub(crate) request: i64,
    pub(crate) version: i64,
    pub(crate) subject_version: i64,
    pub(crate) routing_version: i64,
    pub(crate) stage: String,
    pub(crate) seat: String,
    pub(crate) seats: Vec<String>,
    pub(crate) reason_required: bool,
}
async fn history(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    request: &Request,
    from: Option<String>,
    actor: i64,
    occurred_at: &str,
) -> bilibi_database::Result<Change> {
    let reason = if from.as_deref() == Some("submitted") && request.status != "withdrawn" {
        request.decision_reason.clone()
    } else {
        None
    };
    let row = sql.query_one("INSERT INTO people_claim_request_events (tenant_id,company_id,request_id,from_status,to_status,actor_id,reason,occurred_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::timestamp) RETURNING id,to_char(occurred_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS occurred_at", &[&tenant,&company,&request.id,&from,&request.status,&actor,&reason,&occurred_at]).await?;
    Ok(Change {
        kind: "people_claim_request_event".into(),
        id: row.get("id"),
        old: json!({}),
        new: json!({"request_id":request.id,"from_status":from,"to_status":request.status,"actor_id":actor,"reason":reason,"occurred_at":row.get::<_,String>("occurred_at")}),
    })
}
