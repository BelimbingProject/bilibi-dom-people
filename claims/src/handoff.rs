//! Per-currency hand-off and RFC 4180 export (Bilimbi Claims and Claims.Csv).
use crate::{
    authorization,
    requests::{self, WRITE_TIME},
    workflow, writable, Claims, ClaimsError, FieldError, QueueClaim, Reimbursement, Request,
    Result, APPROVE, REIMBURSE,
};
use bilibi_database::{Change, Db, Error};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaymentReceipt {
    pub id: i64,
    pub paid_count: usize,
    pub total_amount: Decimal,
    pub currency: String,
}

impl PaymentReceipt {
    pub(super) fn individual(claim: Request) -> Self {
        Self {
            id: claim.id,
            paid_count: 1,
            // An approved amount is mandatory on paid claims.
            total_amount: claim.approved_amount.unwrap_or(claim.amount),
            currency: claim.currency,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HandoffBatch {
    pub id: i64,
    pub currency: String,
    pub request_count: i32,
    pub total_amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_actor_id: Option<i64>,
    pub created_at: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct HandoffPayment {
    pub id: i64,
    pub currency: String,
    pub unpaid_count: i32,
    pub unpaid_total: Decimal,
    pub created_at: String,
}

pub(super) fn confirm_balance(
    expected: Option<(i32, Decimal)>,
    count: i32,
    total: Decimal,
) -> Result<()> {
    if expected.is_some_and(|balance| balance != (count, total)) {
        return Err(ClaimsError::BatchBalanceChanged);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HandoffWaiting {
    pub currency: String,
    pub request_count: i64,
    pub total_amount: Decimal,
}
#[derive(Clone, Debug)]
pub struct HandoffExport {
    pub filename: String,
    pub content: String,
}
const BATCH_COLUMNS:&str="id,currency,request_count,total_amount,created_by_actor_id,to_char(created_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at";
fn read_batch(row: &tokio_postgres::Row) -> HandoffBatch {
    HandoffBatch {
        id: row.get("id"),
        currency: row.get("currency"),
        request_count: row.get("request_count"),
        total_amount: row.get("total_amount"),
        created_by_actor_id: row.get("created_by_actor_id"),
        created_at: row.get("created_at"),
    }
}
// Company-wide reviewers and payers can see totals. This does not grant team
// claim access, and exporting the underlying rows still requires REIMBURSE.
async fn authorize_totals(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company: i64,
) -> Result<()> {
    if !authorization::allowed(client, scope, company, REIMBURSE).await {
        authorization::authorize(client, scope, company, APPROVE).await?;
        authorization::authorize(
            client,
            scope,
            company,
            bilibi_people_workforce::COMPANY_WIDE,
        )
        .await?;
    }
    Ok(())
}
impl Claims {
    pub async fn handoff_waiting(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<HandoffWaiting>> {
        let client = db.get().await.map_err(Error::from)?;
        self.handoff_waiting_on(&**client, scope, company_id).await
    }

    pub(super) async fn handoff_waiting_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<HandoffWaiting>> {
        authorize_totals(client, scope, company_id).await?;
        Ok(client.query("SELECT currency,count(*) AS count,sum(approved_amount) AS total FROM people_claim_submissions WHERE tenant_id=$1 AND company_id=$2 AND status='approved' AND handoff_batch_id IS NULL GROUP BY currency ORDER BY currency", &[&scope.tenant(),&company_id]).await.map_err(Error::from)?.iter().map(|r|HandoffWaiting{currency:r.get("currency"),request_count:r.get("count"),total_amount:r.get("total")}).collect())
    }
    /// Every approved, unbatched claim in exactly one currency. Company lock
    /// serializes hand-off, decisions and reimbursement, including empty queues.
    pub async fn create_handoff_batch(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        currency: &str,
    ) -> Result<HandoffBatch> {
        let client = db.get_mut().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, REIMBURSE).await?;
        let currency = currency.trim().to_ascii_uppercase();
        if !crate::currency_shaped(&currency) {
            return Err(ClaimsError::InvalidCurrency);
        }
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.claims.create_handoff_batch"),
            )
            .await?;
        let result = self
            .create_handoff_batch_in(&mut tx, scope, company_id, &currency)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn create_handoff_batch_in(
        &self,
        tx: &mut crate::Tx<'_>,
        scope: &Scope,
        company_id: i64,
        currency: &str,
    ) -> Result<HandoffBatch> {
        let currency = currency.trim().to_ascii_uppercase();
        if !crate::currency_shaped(&currency) {
            return Err(ClaimsError::InvalidCurrency);
        }
        writable(tx.sql(), scope, company_id).await?;
        authorization::authorize(tx.sql(), scope, company_id, REIMBURSE).await?;
        let rows=tx.sql().query(&format!("SELECT {} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.status='approved' AND r.handoff_batch_id IS NULL AND r.currency=$3 ORDER BY r.id FOR UPDATE",requests::COLUMNS), &[&scope.tenant(),&company_id,&currency]).await.map_err(Error::from)?;
        let claims = rows
            .iter()
            .map(requests::read)
            .collect::<bilibi_database::Result<Vec<_>>>()?;
        if claims.is_empty() {
            return Err(ClaimsError::NothingToHandOff);
        }
        let total = claims
            .iter()
            .try_fold(Decimal::ZERO, |sum, r| {
                sum.checked_add(r.approved_amount.unwrap_or_default())
            })
            .ok_or_else(total_too_large)?;
        let mut errors = Vec::new();
        // A sum of recorded amounts, so only its bounds are left to check.
        crate::money::validate_bounds(
            &mut errors,
            "total_amount",
            total,
            crate::money::Min::Positive,
        );
        if !errors.is_empty() {
            return Err(ClaimsError::Invalid(errors));
        }
        let count = i32::try_from(claims.len()).map_err(|_| total_too_large())?;
        let (tenant, actor) = (scope.tenant(), scope.user());
        let batch=tx.mutate(move |sql|Box::pin(async move {
            let row=sql.query_one(&format!("INSERT INTO people_claim_handoff_batches (tenant_id,company_id,currency,request_count,total_amount,created_by_actor_id,created_at) VALUES ($1,$2,$3,$4,$5,$6,{WRITE_TIME}) RETURNING {BATCH_COLUMNS}"), &[&tenant,&company_id,&currency,&count,&total,&actor]).await?;
            let batch=read_batch(&row);
            let mut changes=vec![Change{kind:"people_claim_handoff_batch".into(),id:batch.id,old:json!({}),new:json!(batch)}];
            for old in claims {
                let row=sql.query_one(&format!("UPDATE people_claim_submissions AS r SET handoff_batch_id=$4,updated_at=$5::text::timestamp WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3 RETURNING {}",requests::COLUMNS), &[&tenant,&company_id,&old.id,&batch.id,&batch.created_at]).await?;
                let updated=requests::read(&row)?;
                changes.push(Change{kind:"people_claim_submission".into(),id:old.id,old:json!(old),new:json!(updated)});
            }
            Ok((batch,changes))
        })).await?;
        Ok(batch)
    }
    pub async fn handoff_batches(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<HandoffBatch>> {
        let client = db.get().await.map_err(Error::from)?;
        Ok(handoff_rows(&**client, scope, company_id, None)
            .await?
            .iter()
            .map(read_batch)
            .collect())
    }

    pub(super) async fn handoff_payments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<HandoffPayment>> {
        let client = db.get().await.map_err(Error::from)?;
        self.handoff_payments_on(&**client, scope, company_id, None)
            .await
    }

    pub(super) async fn handoff_payments_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        batch_id: Option<i64>,
    ) -> Result<Vec<HandoffPayment>> {
        Ok(handoff_rows(client, scope, company_id, batch_id)
            .await?
            .iter()
            .map(|row| HandoffPayment {
                id: row.get("id"),
                currency: row.get("currency"),
                unpaid_count: row.get("unpaid_count"),
                unpaid_total: row.get("unpaid_total"),
                created_at: row.get("created_at"),
            })
            .collect())
    }
    /// Re-read stored facts and current statuses; owner reauthorizes each export.
    pub async fn handoff_export(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        batch_id: i64,
    ) -> Result<HandoffExport> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, REIMBURSE).await?;
        if client.query_opt("SELECT id FROM people_claim_handoff_batches WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&scope.tenant(),&company_id,&batch_id]).await.map_err(Error::from)?.is_none() {return Err(ClaimsError::NotFound);}
        let rows=client.query(&format!("SELECT {} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.handoff_batch_id=$3 ORDER BY r.id",requests::COLUMNS), &[&scope.tenant(),&company_id,&batch_id]).await.map_err(Error::from)?;
        let requests = rows
            .iter()
            .map(requests::read)
            .collect::<bilibi_database::Result<Vec<_>>>()?;
        let rows = self
            .decorate(&**client, scope, company_id, requests)
            .await?;
        Ok(HandoffExport {
            filename: format!("claim-handoff-{batch_id}.csv"),
            content: csv(batch_id, &rows),
        })
    }
    /// Prove payment eligibility for every outstanding claim before writing any payment.
    pub async fn reimburse_batch(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        batch_id: i64,
        input: &Reimbursement,
    ) -> Result<PaymentReceipt> {
        let client = db.get_mut().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, REIMBURSE).await?;
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.claims.reimburse_batch"),
            )
            .await?;
        let result = self
            .reimburse_batch_in(&mut tx, scope, company_id, batch_id, input, None)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn reimburse_batch_in(
        &self,
        tx: &mut crate::Tx<'_>,
        scope: &Scope,
        company_id: i64,
        batch_id: i64,
        input: &Reimbursement,
        expected: Option<(i32, Decimal)>,
    ) -> Result<PaymentReceipt> {
        if scope.impersonator().is_some() {
            return Err(ClaimsError::Unauthorized);
        }
        writable(tx.sql(), scope, company_id).await?;
        authorization::authorize(tx.sql(), scope, company_id, REIMBURSE).await?;
        if tx.sql().query_opt("SELECT id FROM people_claim_handoff_batches WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&scope.tenant(),&company_id,&batch_id]).await.map_err(Error::from)?.is_none() {return Err(ClaimsError::NotFound);}
        let rows=tx.sql().query(&format!("SELECT {} FROM people_claim_submissions r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.handoff_batch_id=$3 AND r.status='approved' ORDER BY r.id",requests::COLUMNS), &[&scope.tenant(),&company_id,&batch_id]).await.map_err(Error::from)?;
        let claims = rows
            .iter()
            .map(requests::read)
            .collect::<bilibi_database::Result<Vec<_>>>()?;
        if claims.is_empty() {
            return Err(ClaimsError::NothingToReimburse);
        }
        let requires_approval = self
            .requires_approval_on(tx.sql(), scope, company_id)
            .await?;
        let mut payments = Vec::with_capacity(claims.len());
        for claim in claims {
            let self_paid = self
                .prove_payer(tx, scope, company_id, &claim, requires_approval)
                .await?;
            payments.push((claim.id, self_paid));
        }
        let payer = self.account_name(tx.sql(), scope, scope.user()).await?;
        let mut prepared = Vec::with_capacity(payments.len());
        for (id, self_paid) in payments {
            let locked = requests::find(tx.sql(), scope.tenant(), company_id, id, true).await?;
            let mut new = workflow::reimbursement(&locked, scope.user(), input)?;
            new.reimbursed_by_name = Some(payer.clone());
            new.self_paid = Some(self_paid);
            prepared.push((locked, new));
        }
        let total_amount = prepared
            .iter()
            .try_fold(Decimal::ZERO, |total, (_, claim)| {
                Ok::<_, Error>(total + claim.approved_amount.ok_or(Error::Internal)?)
            })?;
        confirm_balance(
            expected,
            i32::try_from(prepared.len()).map_err(|_| total_too_large())?,
            total_amount,
        )?;
        let receipt = PaymentReceipt {
            id: batch_id,
            paid_count: prepared.len(),
            total_amount,
            currency: prepared
                .first()
                .ok_or(ClaimsError::NothingToReimburse)?
                .0
                .currency
                .clone(),
        };
        let paid_at: String = tx
            .sql()
            .query_one(
                &format!("SELECT to_char({WRITE_TIME}, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"),
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        for (old, new) in prepared {
            let saved = requests::transition(
                tx,
                scope.tenant(),
                company_id,
                old,
                new,
                scope.user(),
                Some(paid_at.clone()),
            )
            .await?;
            self.publish_claim(tx, scope, company_id, &saved).await?;
        }
        Ok(receipt)
    }
}
async fn handoff_rows(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    batch_id: Option<i64>,
) -> Result<Vec<tokio_postgres::Row>> {
    authorize_totals(client, scope, company_id).await?;
    let reviewer = authorization::allowed(client, scope, company_id, APPROVE).await
        && authorization::allowed(
            client,
            scope,
            company_id,
            bilibi_people_workforce::COMPANY_WIDE,
        )
        .await;
    Ok(client
        .query(
            "SELECT b.id, b.currency, CASE WHEN $3 THEN b.request_count ELSE due.request_count END AS request_count,
                CASE WHEN $3 THEN b.total_amount ELSE due.total_amount END AS total_amount,
                due.request_count AS unpaid_count, due.total_amount AS unpaid_total,
                CASE WHEN $3 THEN b.created_by_actor_id END AS created_by_actor_id,
                to_char(b.created_at,'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at
         FROM people_claim_handoff_batches b
         CROSS JOIN LATERAL (
             SELECT count(*)::integer AS request_count,
                    coalesce(sum(r.approved_amount), 0) AS total_amount
             FROM people_claim_submissions r
             WHERE (r.tenant_id,r.company_id,r.handoff_batch_id)=(b.tenant_id,b.company_id,b.id)
               AND r.status='approved'
         ) due
         WHERE b.tenant_id=$1 AND b.company_id=$2 AND ($4::bigint IS NULL OR b.id=$4)
           AND ($3 OR $4 IS NOT NULL OR due.request_count > 0)
         ORDER BY b.id DESC LIMIT 500",
            &[&scope.tenant(), &company_id, &reviewer, &batch_id],
        )
        .await
        .map_err(Error::from)?)
}
fn total_too_large() -> ClaimsError {
    ClaimsError::Invalid(vec![FieldError::new("total_amount", "is too large")])
}
const HEADERS:&str="batch_id,claim_id,employee_number,employee_name,category,claim_type_code,claim_type_name,incurred_on,currency,claimed_amount,approved_amount,receipt_number,description,status,approved_at,reimbursed_at,payment_reference\r\n";
fn csv(batch: i64, rows: &[QueueClaim]) -> String {
    let mut out = HEADERS.to_owned();
    for row in rows {
        let r = &row.request;
        let values = [
            batch.to_string(),
            r.id.to_string(),
            row.employee_number.clone().unwrap_or_default(),
            row.employee_name.clone().unwrap_or_default(),
            row.category_name.clone(),
            row.claim_type_code.clone(),
            row.claim_type_name.clone(),
            r.incurred_on.to_string(),
            r.currency.clone(),
            r.amount.to_string(),
            r.approved_amount.map(|v| v.to_string()).unwrap_or_default(),
            r.receipt_number.clone().unwrap_or_default(),
            r.description.clone().unwrap_or_default(),
            r.status.clone(),
            r.decided_at
                .as_deref()
                .unwrap_or_default()
                .trim_end_matches('Z')
                .to_owned(),
            r.reimbursed_at
                .as_deref()
                .unwrap_or_default()
                .trim_end_matches('Z')
                .to_owned(),
            r.payment_reference.clone().unwrap_or_default(),
        ];
        out.push_str(&values.iter().map(|s| cell(s)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}
fn cell(value: &str) -> String {
    // Also neutralise formulas hidden after leading whitespace. Prefix before
    // RFC 4180 quoting, so a quote cannot turn the apostrophe into syntax.
    let dangerous = value.starts_with(['=', '+', '-', '@', '\t', '\r', '\n'])
        || value.trim_start().starts_with(['=', '+', '-', '@']);
    let value = if dangerous {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}
