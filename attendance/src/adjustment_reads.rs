//! Read-side queries, Workflow policy presence and summaries for missed-punch adjustments.
use crate::{
    access,
    adjustments::{AdjustmentRequest, PendingAdjustment},
    workflow::decode,
    Attendance, AttendanceError as Refusal, Result, ADJUSTMENTS_APPROVE, SELF_VIEW,
};
use bilibi_database::{Db, Error};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::Scope;
use bilibi_workflow::ApprovalSummary;
use jiff::Timestamp;
use tokio_postgres::GenericClient;

pub(crate) fn proposed_time_text(proposed_at: &str, timezone: &str) -> String {
    proposed_at
        .parse::<Timestamp>()
        .map(|at| {
            bilibi_datetime::DisplayContext {
                mode: bilibi_datetime::Mode::Company,
                timezone: timezone.to_owned(),
                ..bilibi_datetime::DisplayContext::anonymous()
            }
            .render(
                at,
                bilibi_datetime::Format::DateTime,
                bilibi_datetime::Precision::Minute,
            )
            .text
        })
        .unwrap_or_else(|_| proposed_at.to_owned())
}

impl Attendance {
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
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
    ) -> Result<bool> {
        Ok(self
            .workflow
            .optional_approval_submission_policy_on(
                sql,
                scope,
                crate::approval::CASE_KEY,
                company_id,
            )
            .await?
            .is_some())
    }

    /// Whether missed-punch submissions in `company_id` currently route through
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

    pub(crate) async fn adjustment_summary_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Vec<ApprovalSummary>> {
        let row = client
            .query_opt(FIND_REQUEST, &[&scope.tenant(), &company_id, &id])
            .await
            .map_err(Error::from)?
            .ok_or(Refusal::NotFound)?;
        let req: AdjustmentRequest = decode(row.get(0))?;
        let employee = match self
            .workforce
            .employees_by_ids(client, scope, company_id, &[req.employee_id])
            .await
        {
            Ok(res) => res
                .value
                .unwrap_or_default()
                .into_iter()
                .find(|e| e.reference.stable_id == req.employee_id.to_string())
                .map(|e| format!("{} ({})", e.display_name, e.employee_number)),
            Err(_) => None,
        }
        .unwrap_or_else(|| format!("Employee #{}", req.employee_id));
        let time = proposed_time_text(&req.proposed_at, &req.timezone);
        Ok(crate::approval::summary_items(
            employee,
            &req.event_type,
            time,
            req.reason,
        ))
    }

    pub(crate) async fn own_pending_adjustment_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<AdjustmentRequest> {
        let me = self
            .workforce
            .self_employee(client, scope, company_id)
            .await?;
        let row = client
            .query_opt(FIND_REQUEST, &[&scope.tenant(), &company_id, &id])
            .await
            .map_err(Error::from)?
            .ok_or(Refusal::NotFound)?;
        let req: AdjustmentRequest = decode(row.get(0))?;
        if req.employee_id != me.employee_id {
            return Err(Refusal::NotFound);
        }
        if req.status != "pending"
            || (req.approval_pending && req.requested_by_user_id != scope.user())
        {
            return Err(Refusal::NotPending);
        }
        Ok(req)
    }

    /// The signed-in employee's 20 newest requests.
    pub async fn self_adjustments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<AdjustmentRequest>> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SELF_VIEW)
            .await?;
        let mut requests: Vec<AdjustmentRequest> = client
            .query(
                SELF_REQUESTS,
                &[&scope.tenant(), &company_id, &me.employee_id],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| decode(r.get(0)))
            .collect::<Result<_>>()?;
        for req in &mut requests {
            if req.decided_by_name.is_none() {
                if let Some(uid) = req.decided_by_user_id {
                    req.decided_by_name = Some(self.account_name(&**client, scope, uid).await?);
                }
            }
        }
        Ok(requests)
    }

    /// The 200 oldest proposed times, for an authorized approver.
    pub async fn pending_adjustments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<PendingAdjustment>> {
        let c = db.get().await.map_err(Error::from)?;
        let requests: Vec<AdjustmentRequest> = {
            bilibi_people_workforce::authorization::authorize(
                &**c,
                scope,
                company_id,
                ADJUSTMENTS_APPROVE,
            )
            .await?;
            access::current_company(&self.workforce, &**c, scope, company_id).await?;
            let team = self.workforce.team_ids(&**c, scope, company_id).await?;
            c.query(PENDING_REQUESTS, &[&scope.tenant(), &company_id, &team])
                .await
                .map_err(Error::from)?
                .into_iter()
                .map(|r| decode(r.get(0)))
                .collect::<Result<_>>()?
        };
        let mut ids: Vec<_> = requests.iter().map(|r| r.employee_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let employees = self
            .workforce
            .employees_by_ids(&**c, scope, company_id, &ids)
            .await?
            .require_current()?;
        Ok(requests
            .into_iter()
            .map(|request| {
                let employee_name = employees
                    .iter()
                    .find(|e| e.reference.stable_id == request.employee_id.to_string())
                    .map(|e| format!("{} ({})", e.display_name, e.employee_number));
                PendingAdjustment {
                    request,
                    employee_name,
                }
            })
            .collect())
    }
}

const FIND_REQUEST: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND id=$3",
);

const SELF_REQUESTS: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND employee_id=$3 ORDER BY inserted_at DESC,id DESC LIMIT 20",
);

const PENDING_REQUESTS: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND ($3::bigint[] IS NULL OR employee_id=ANY($3)) AND status='pending' ORDER BY proposed_at,id LIMIT 200",
);
