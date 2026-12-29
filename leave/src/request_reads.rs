//! Read-side queries, balance summaries and Workflow routing facts for Leave requests.
use crate::requests::{read, COLUMNS};
use crate::{
    authorization, ledger, types, Company, Date, Decimal, Error, Leave, LeaveError,
    MutationTransaction, PendingRequest, Request, Result, Scope, SelfSummary, REQUESTS_APPROVE,
    SELF_VIEW,
};
use bilibi_database::{Change, Db};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
use bilibi_workflow::ApprovalSummary;
use jiff::Timestamp;
use serde_json::json;
use tokio_postgres::GenericClient;

pub(super) struct TeamQuery<'a> {
    pub status: &'a str,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub limit: i64,
    pub offset: i64,
}
impl Default for TeamQuery<'_> {
    fn default() -> Self {
        Self {
            status: "pending",
            from: None,
            to: None,
            limit: 200,
            offset: 0,
        }
    }
}

impl Leave {
    pub(super) async fn notify_booking(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        request: &Request,
        kind: &str,
    ) -> Result<()> {
        let accounts = self
            .workforce
            .approver_accounts(
                tx.sql(),
                scope,
                company,
                REQUESTS_APPROVE,
                Some(scope.user()),
                Some(request.employee_id),
            )
            .await?;
        let mut recipients = Vec::new();
        for (id, _) in accounts {
            if self
                .reaches(tx.sql(), scope, company, id, request.employee_id)
                .await?
            {
                recipients.push(id);
            }
        }
        if recipients.is_empty() {
            return Ok(());
        }
        let employee = self
            .current_employee(tx.sql(), scope, company, request.employee_id)
            .await?;
        let title = format!(
            "Leave booked for {}",
            employee.display_name.chars().take(220).collect::<String>()
        );
        let notice = bilibi_notifications::Notice::new(title)
            .body(format!("{kind} · {}", crate::web::dates(request)))
            .url(format!(
                "/people/leave/requests/{}?company_id={company}",
                request.id
            ));
        for batch in recipients.chunks(bilibi_notifications::MAX_RECIPIENTS) {
            self.notices.notify(tx, scope, batch, &notice).await?;
        }
        Ok(())
    }

    pub(super) async fn account_name(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        id: i64,
    ) -> Result<String> {
        let principal = PrincipalRef::new(PrincipalKind::User, id).map_err(|_| Error::Invalid)?;
        Ok(self
            .directory
            .rank(client, scope, &[principal], &Query::default())
            .await
            .map_err(|_| Error::Internal)?
            .label(principal))
    }

    async fn hydrate_names(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        requests: &mut [Request],
    ) -> Result<()> {
        for req in requests {
            if req.decided_by_name.is_none() {
                if let Some(uid) = req.decided_by_user_id {
                    req.decided_by_name = Some(self.account_name(client, scope, uid).await?);
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn approval_policy_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
    ) -> Result<i64> {
        let policy = self
            .workflow
            .optional_approval_submission_policy_on(
                sql,
                scope,
                crate::approval::CASE_KEY,
                company_id,
            )
            .await?;
        Ok(policy.map_or(0, |(id, _)| id))
    }

    pub(crate) async fn requires_approval(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<bool> {
        let client = db.get_mut_to_read().await.map_err(Error::from)?;
        let tx = client.transaction().await.map_err(Error::from)?;
        let policy = self.approval_policy_on(&tx, scope, company_id).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok(policy != 0)
    }

    pub(crate) async fn approval_summary_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        request_id: i64,
    ) -> Result<Vec<ApprovalSummary>> {
        let row = client
            .query_opt(
                &format!("SELECT {COLUMNS} FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND id=$3"),
                &[&scope.tenant(), &company_id, &request_id],
            )
            .await
            .map_err(Error::from)?
            .ok_or(LeaveError::NotFound)?;
        let request = read(&row)?;
        let employee = match self
            .workforce
            .employees_by_ids(client, scope, company_id, &[request.employee_id])
            .await
        {
            Ok(res) => res
                .value
                .unwrap_or_default()
                .into_iter()
                .find(|e| e.reference.stable_id == request.employee_id.to_string())
                .map(|e| format!("{} ({})", e.display_name, e.employee_number)),
            Err(_) => None,
        }
        .unwrap_or_else(|| format!("Employee #{}", request.employee_id));
        let leave_type = types::list(client, scope.tenant(), company_id)
            .await?
            .into_iter()
            .find(|t| t.id == request.leave_type_id)
            .map(|t| t.name)
            .unwrap_or_else(|| format!("Type #{}", request.leave_type_id));
        Ok(crate::approval::summary_items(
            employee,
            leave_type,
            crate::web::dates(&request),
            format!(
                "{} {}",
                crate::web::quantity(request.quantity),
                crate::web::unit(&request.unit)
            ),
            request.reason,
        ))
    }

    /// Today's date in the company's configured `localization.timezone`.
    pub async fn today(&self, db: &Db, scope: &Scope, company_id: i64) -> Result<Date> {
        let client = db.get().await.map_err(Error::from)?;
        let company = self.current_company(&**client, scope, company_id).await?;
        self.today_on(&**client, scope, &company).await
    }
    pub(super) async fn today_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: &Company,
    ) -> Result<Date> {
        let resolved = self
            .settings
            .get(
                client,
                scope,
                crate::target(company.platform_company_id)?,
                bilibi_datetime::TIMEZONE_KEY,
            )
            .await?;
        let zone = resolved
            .value
            .as_str()
            .unwrap_or(bilibi_datetime::DEFAULT_TIMEZONE);
        Ok(Timestamp::now()
            .in_tz(zone)
            .map_err(|_| LeaveError::Unavailable)?
            .date())
    }
    /// Balances and ledger of the account's currently linked employee.
    pub async fn self_summary(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        on: Option<Date>,
    ) -> Result<SelfSummary> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        self.self_summary_on(&**client, scope, company_id, on).await
    }

    pub(super) async fn self_summary_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        on: Option<Date>,
    ) -> Result<SelfSummary> {
        let me = self
            .workforce
            .authorize_self(client, scope, company_id, SELF_VIEW)
            .await?;
        let company = self.current_company(client, scope, company_id).await?;
        let rules = self.read_rules(client, scope, &company).await?;
        let year = rules.leave_year(match on {
            Some(date) => date,
            None => self.today_on(client, scope, &company).await?,
        });
        let (starts_on, ends_on) = rules.year_range(year)?;
        Ok(SelfSummary {
            leave_year: year,
            starts_on,
            ends_on,
            balances: self
                .balances_on(client, scope, company_id, me.employee_id, year)
                .await?,
            entries: self
                .entries_on(client, scope, company_id, me.employee_id, year)
                .await?,
        })
    }
    /// Latest 50 own requests, newest start first. Resolves the link again.
    pub async fn self_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<Request>> {
        let client = db.get().await.map_err(Error::from)?;
        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SELF_VIEW)
            .await?;
        let mut requests = client
            .query(
                &format!("SELECT {COLUMNS} FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 ORDER BY starts_on DESC, id DESC LIMIT 50"),
                &[&scope.tenant(), &company_id, &me.employee_id],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(read)
            .collect::<Result<Vec<_>>>()?;
        self.hydrate_names(&**client, scope, &mut requests).await?;
        Ok(requests)
    }
    /// One leave request home. Self ownership is resolved anew for every read.
    pub async fn request(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<PendingRequest> {
        let client = db.get().await.map_err(Error::from)?;
        self.request_on(&**client, scope, company_id, id).await
    }

    pub(super) async fn request_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<PendingRequest> {
        let reviewer =
            match authorization::authorize(client, scope, company_id, REQUESTS_APPROVE).await {
                Ok(_) => true,
                Err(crate::WorkforceError::Unauthorized | crate::WorkforceError::NotFound) => false,
                Err(error) => return Err(error.into()),
            };
        let owner = match self
            .workforce
            .authorize_self(client, scope, company_id, SELF_VIEW)
            .await
        {
            Ok(employee) => Some(employee.employee_id),
            Err(
                crate::WorkforceError::Unauthorized
                | crate::WorkforceError::NotFound
                | crate::WorkforceError::NotLinked,
            ) if reviewer => None,
            Err(error) => return Err(error.into()),
        };
        let row = client
            .query_opt(
                &format!("SELECT {COLUMNS} FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND (employee_id=$4 OR $5)"),
                &[&scope.tenant(), &company_id, &id, &owner, &reviewer],
            )
            .await
            .map_err(Error::from)?
            .ok_or(LeaveError::NotFound)?;
        let mut request = vec![read(&row)?];
        let subject = request[0].employee_id;
        if owner != Some(subject)
            && !self
                .workforce
                .team_contains(client, scope, company_id, subject)
                .await?
        {
            return Err(LeaveError::NotFound);
        }
        self.hydrate_names(client, scope, &mut request).await?;
        let request = request.pop().ok_or(Error::Internal)?;
        self.current_company(client, scope, company_id).await?;
        let employees = self
            .workforce
            .employees_by_ids(client, scope, company_id, &[request.employee_id])
            .await?
            .require_current()
            .map_err(|e| LeaveError::NotCurrent(e.0))?;
        let employee_name = employees
            .iter()
            .find(|e| e.reference.stable_id == request.employee_id.to_string())
            .map(|e| format!("{} ({})", e.display_name, e.employee_number));
        Ok(PendingRequest {
            request,
            employee_name,
        })
    }
    /// Pending requests (at most 200), earliest start first, for an approver.
    pub async fn pending_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<PendingRequest>> {
        Ok(self
            .team_requests(db, scope, company_id, &TeamQuery::default())
            .await?
            .0)
    }

    pub(super) async fn team_requests(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &TeamQuery<'_>,
    ) -> Result<(Vec<PendingRequest>, u64)> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, REQUESTS_APPROVE).await?;
        self.current_company(&**client, scope, company_id).await?;
        let team = self
            .workforce
            .team_ids(&**client, scope, company_id)
            .await?;
        let rows=client.query(
            &format!("SELECT {COLUMNS},count(*) OVER() AS total FROM people_leave_applications a
              WHERE tenant_id=$1 AND company_id=$2 AND ($3::bigint[] IS NULL OR employee_id=ANY($3))
                AND (status=$4 OR ($4='away' AND status IN ('approved','booked'))
                     OR ($4='open' AND (status='pending' OR (status IN ('approved','booked') AND ends_on>=base_company_today($1,$2) AND quantity>0))))
                AND ($5::text IS NULL OR ends_on>=$5::text::date)
                AND ($6::text IS NULL OR starts_on<=$6::text::date)
                AND ($4<>'away' OR EXISTS (
                    SELECT 1 FROM people_leave_application_dates d WHERE d.tenant_id=$1 AND d.company_id=$2
                     AND d.request_id=a.id AND d.active AND d.on_date>=coalesce($5::text::date,base_company_today($1,$2))
                     AND ($6::text IS NULL OR d.on_date<=$6::text::date)))
              ORDER BY (status='pending') DESC,starts_on,id LIMIT $7 OFFSET $8"),
            &[&scope.tenant(),&company_id,&team,&query.status,&query.from.map(|v|v.to_string()),
              &query.to.map(|v|v.to_string()),&query.limit,&query.offset],
        ).await.map_err(Error::from)?;
        let total = rows.first().map_or(0, |r| r.get::<_, i64>("total") as u64);
        let requests: Vec<Request> = rows.iter().map(read).collect::<Result<_>>()?;
        let mut ids: Vec<i64> = requests.iter().map(|r| r.employee_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let employees = self
            .workforce
            .employees_by_ids(&**client, scope, company_id, &ids)
            .await?
            .require_current()
            .map_err(|e| LeaveError::NotCurrent(e.0))?;
        Ok((
            requests
                .into_iter()
                .map(|request| {
                    let employee_name = employees
                        .iter()
                        .find(|e| e.reference.stable_id == request.employee_id.to_string())
                        .map(|e| format!("{} ({})", e.display_name, e.employee_number));
                    PendingRequest {
                        request,
                        employee_name,
                    }
                })
                .collect(),
            total,
        ))
    }
    /// Pending, booked or approved type IDs overlapping the inclusive Payroll window.
    pub async fn requested_type_ids(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        from: Date,
        to: Date,
    ) -> Result<Vec<i64>> {
        let client = db.get().await.map_err(Error::from)?;
        self.requested_type_ids_on(&**client, scope, company_id, from, to)
            .await
    }

    pub async fn requested_type_ids_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        from: Date,
        to: Date,
    ) -> Result<Vec<i64>> {
        self.current_company(client, scope, company_id).await?;
        Ok(client
            .query(
                "SELECT DISTINCT leave_type_id FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND status IN ('pending','booked','approved') AND starts_on <= $4::text::date AND ends_on >= $3::text::date ORDER BY leave_type_id",
                &[&scope.tenant(), &company_id, &from.to_string(), &to.to_string()],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }
}

pub(super) async fn lock(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Request> {
    let row = client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE"),
            &[&scope.tenant(), &company, &id],
        )
        .await
        .map_err(Error::from)?
        .ok_or(LeaveError::NotFound)?;
    read(&row)
}

pub(super) async fn link_workflow(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    request: &mut Request,
    wf_request: Option<i64>,
    pending: bool,
) -> Result<()> {
    let (tenant, id, round) = (scope.tenant(), request.id, request.approval_round);
    let old = json!({
        "approval_request": request.approval_request,
        "approval_pending": request.approval_pending,
        "approval_round": round,
    });
    tx.mutate(move |sql| {
        Box::pin(async move {
            if sql
                .execute(
                    "UPDATE people_leave_applications SET approval_request=$4, approval_pending=$5, updated_at=now() AT TIME ZONE 'UTC' WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND approval_pending<>$5",
                    &[&tenant, &company, &id, &wf_request, &pending],
                )
                .await?
                != 1
            {
                return Err(Error::Conflict);
            }
            let new = json!({
                "approval_request": wf_request,
                "approval_pending": pending,
                "approval_round": round,
            });
            Ok((
                (),
                vec![Change {
                    kind: "people_leave_application".into(),
                    id,
                    old,
                    new,
                }],
            ))
        })
    })
    .await?;
    request.approval_request = wf_request;
    request.approval_pending = pending;
    Ok(())
}

pub(super) async fn covered(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    (company, employee): (i64, i64),
    leave_type: &crate::LeaveType,
    year: i32,
    quantity: Decimal,
    except: i64,
) -> Result<()> {
    if !leave_type.balance_required {
        return Ok(());
    }
    let row = client
        .query_one(
            "SELECT (SELECT coalesce(sum(quantity),0) FROM people_leave_ledger_entries WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND leave_type_id=$4 AND leave_year=$5) - (SELECT coalesce(sum(quantity),0) FROM people_leave_applications WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND leave_type_id=$4 AND leave_year=$5 AND status='pending' AND id<>$6) AS available",
            &[&scope.tenant(), &company, &employee, &leave_type.id, &year, &except],
        )
        .await
        .map_err(Error::from)?;
    if row.get::<_, Decimal>("available") < quantity {
        Err(LeaveError::InsufficientBalance)
    } else {
        Ok(())
    }
}

pub(super) async fn write_entry(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    request: &Request,
    kind: &str,
    quantity: Decimal,
) -> Result<()> {
    ledger::insert(
        tx,
        scope.tenant(),
        company,
        vec![ledger::NewRow {
            employee_id: request.employee_id,
            leave_type_id: request.leave_type_id,
            leave_year: request.leave_year,
            entry_type: kind.into(),
            quantity,
            unit: request.unit.clone(),
            policy_id: None,
            policy_version: None,
            occurred_on: request.starts_on,
            source: "request".into(),
            entry_key: format!("{kind}:{}", request.id),
            actor_user_id: scope.actor().user(),
            note: None,
        }],
    )
    .await?;
    Ok(())
}

pub(super) async fn event(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    request: &Request,
    from: Option<&str>,
    actor: i64,
    note: Option<&str>,
) -> bilibi_database::Result<Change> {
    let row = client
        .query_one(
            "INSERT INTO people_leave_request_events (tenant_id,company_id,request_id,from_status,to_status,actor_user_id,note,occurred_at) VALUES ($1,$2,$3,$4,$5,$6,$7,clock_timestamp()) RETURNING id,to_jsonb(people_leave_request_events) AS facts",
            &[&tenant, &company, &request.id, &from, &request.status, &actor, &note],
        )
        .await?;
    Ok(Change {
        kind: "people_leave_request_event".into(),
        id: row.get("id"),
        old: json!({}),
        new: row.get("facts"),
    })
}

pub(super) async fn transition(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    before: Request,
    status: &str,
    decided_by_name: Option<String>,
    note: Option<String>,
) -> Result<Request> {
    let tenant = scope.tenant();
    let actor = scope.actor().user();
    let status = status.to_owned();
    let round =
        before.approval_round + i64::from(status == "cancelled" && before.status == "pending");
    Ok(tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = if status == "cancelled" {
                    sql.query_one(
                        &format!(
                            "UPDATE people_leave_applications
                                SET status=$4, cancelled_by_user_id=$5, cancelled_at=clock_timestamp(),
                                    approval_pending=false, approval_round=$6, updated_at=now() AT TIME ZONE 'UTC'
                              WHERE tenant_id=$1 AND company_id=$2 AND id=$3
                              RETURNING {COLUMNS}"
                        ),
                        &[&tenant, &company, &before.id, &status, &actor, &round],
                    )
                    .await?
                } else {
                    sql.query_one(
                        &format!(
                            "UPDATE people_leave_applications
                                SET status=$4, decided_by_user_id=$5, decided_by_name=$6,
                                    decided_at=clock_timestamp(), decision_note=$7,
                                    approval_pending=false, updated_at=now() AT TIME ZONE 'UTC'
                              WHERE tenant_id=$1 AND company_id=$2 AND id=$3
                              RETURNING {COLUMNS}"
                        ),
                        &[
                            &tenant,
                            &company,
                            &before.id,
                            &status,
                            &actor,
                            &decided_by_name,
                            &note,
                        ],
                    )
                    .await?
                };
                let after = read(&row).map_err(|_| Error::Internal)?;
                let mut changes = vec![Change {
                    kind: "people_leave_application".into(),
                    id: after.id,
                    old: json!(before),
                    new: json!(after),
                }];
                if status == "cancelled" || status == "rejected" {
                    let rows = sql
                        .query(
                            "WITH previous AS (SELECT id,to_jsonb(d) AS old FROM people_leave_application_dates d WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3 AND active), updated AS (UPDATE people_leave_application_dates d SET active=false FROM previous p WHERE d.id=p.id AND d.tenant_id=$1 AND d.company_id=$2 RETURNING d.id,to_jsonb(d) AS new,p.old) SELECT * FROM updated",
                            &[&tenant, &company, &after.id],
                        )
                        .await?;
                    for row in rows {
                        changes.push(Change {
                            kind: "people_leave_application_date".into(),
                            id: row.get("id"),
                            old: row.get("old"),
                            new: row.get("new"),
                        });
                    }
                }
                changes.push(
                    event(
                        sql,
                        tenant,
                        company,
                        &after,
                        Some(&before.status),
                        actor,
                        note.as_deref(),
                    )
                    .await?,
                );
                Ok((after, changes))
            })
        })
        .await?)
}
