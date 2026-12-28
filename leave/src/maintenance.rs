//! Queue fences the actor and lease. Keep each company's changes together,
//! under the same locks as requests, grants and carry-forward.
use crate::{
    entries, ledger, Date, Error, Leave, LeaveError, MutationTransaction, Result, Scope, MODULE,
};
use bilibi_database::{Change, Db};
use bilibi_events::{Event, Handoff, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, CAPABILITY_POLICIES,
    HANDLERS, WORKERS,
};
use bilibi_schedule::{
    worker, Definition, Misfire, Overlap, Reach, Schedule, DEFINITIONS, EXECUTE, TENANT_POLICY,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) const SERVICE: &str = "people/leave.maintenance";
pub(super) const RECOUNT_SERVICE: &str = "people/leave.recount";
pub(super) const PRINCIPAL: &str = "leave-calendar";
pub(super) const RECOUNT: &str = "people.leave.calendar.recount";
const WORKER: &str = "people-leave/entitlements";
const CALENDAR: &str = "people-leave/recount";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

fn empty(args: Value) -> bilibi_database::Result<Value> {
    if args == json!({}) {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}
inventory::submit! {Contribution::new(WORKERS,WORKER,provenance!(),&Worker{max_attempts:5,validate:|args|worker::validate(args,empty)})}
inventory::submit! {Contribution::new(HANDLERS,WORKER,provenance!(),&HandlerBinding{service:SERVICE,capability:EXECUTE})}
inventory::submit! {Contribution::new(CAPABILITY_POLICIES,WORKER,provenance!(),&TENANT_POLICY)}
inventory::submit! {Contribution::new(DEFINITIONS,SERVICE,provenance!(),&Definition{
    name:"Grant leave and check holidays",expression:"17 * * * *",timezone:"Etc/UTC",
    task_name:"Leave balances",worker:WORKER,args:||json!({}),overlap:Overlap::Forbid,misfire:Misfire::Coalesce,
    reach:Reach::EachTenant,owner_route:Some("/people/leave/policies"),
})}
inventory::submit! {Contribution::new(WORKERS,CALENDAR,provenance!(),&Worker{max_attempts:5,validate:|args|{
    if args["calendar"].as_str().is_some_and(|s|!s.is_empty() && s.len()<=64) {Ok(args)} else {Err(Error::Invalid)}
}})}
inventory::submit! {Contribution::new(HANDLERS,CALENDAR,provenance!(),&HandlerBinding{service:RECOUNT_SERVICE,capability:RECOUNT})}
inventory::submit! {Contribution::new(SUBSCRIBERS,"people/leave.calendar",provenance!(),&Subscriber{
    events:&[On{event:bilibi_work_calendar::CHANGED,versions:&[1]}], handler:&CalendarChange,
})}

struct CalendarChange;
impl Subscribe for CalendarChange {
    fn handle<'a>(
        &'a self,
        _: &'a tokio_postgres::Transaction<'_>,
        _: &'a bilibi_authz::SystemScope,
        _: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async { Ok(vec![]) })
    }
    fn handoff(&self, event: &Event, _: &[Change]) -> Option<Handoff> {
        Some(Handoff {
            worker: CALENDAR,
            principal: PRINCIPAL,
            args: json!({"calendar":event.payload["calendar"]}),
        })
    }
}

pub(super) struct Hourly(pub Arc<Leave>, pub Arc<Schedule>);
pub(super) struct Recount(pub Arc<Leave>);
impl Handler for Hourly {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(self.1.run(db, execution, args, async |db, _| {
            self.0.maintain(db, execution, None).await
        }))
    }
}
impl Handler for Recount {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            let Some(code) = args["calendar"].as_str() else {
                return Outcome::Cancel("invalid_calendar");
            };
            if execution.scope().and_then(Scope::principal) != Some(PRINCIPAL) {
                return Outcome::Cancel("not_authorized");
            }
            self.0.maintain(db, execution, Some(code)).await
        })
    }
}

impl Leave {
    async fn maintain(&self, db: &mut Db, execution: &Execution, code: Option<&str>) -> Outcome {
        let Some(scope) = execution.scope() else {
            return Outcome::Cancel("not_authorized");
        };
        let companies = {
            let Ok(client) = db.get().await else {
                return Outcome::Retry("database_unavailable");
            };
            client
                .query(
                    "SELECT DISTINCT company_id FROM people_leave_application_dates
                 WHERE tenant_id=$1 AND active AND on_date>=base_company_today($1,company_id)
                 UNION SELECT company_id FROM people_leave_policies WHERE tenant_id=$1 AND $2",
                    &[&scope.tenant(), &code.is_none()],
                )
                .await
        };
        let Ok(rows) = companies else {
            return Outcome::Retry("companies_unavailable");
        };
        let mut outcome = Outcome::Completed;
        for row in rows {
            match self
                .maintain_company(db, execution, scope, row.get(0), code)
                .await
            {
                Ok(()) | Err(LeaveError::CompanyArchived | LeaveError::NotFound) => (),
                Err(err) => {
                    bilibi_module_registry::server_log!(Error, "leave maintenance: {err}");
                    outcome = Outcome::Retry("leave_unavailable");
                }
            }
        }
        outcome
    }

    async fn maintain_company(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        company: i64,
        code: Option<&str>,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = execution.begin(client, "people.leave.maintenance").await?;
        entries::serialize(tx.sql(), scope, company).await?;
        bilibi_company::require_writable(tx.sql(), scope, company, true).await?;
        if let Some(code) = code {
            if self
                .calendar_code(tx.sql(), scope, company)
                .await?
                .as_deref()
                != Some(code)
            {
                return Ok(());
            }
        }
        let target = self.current_company(tx.sql(), scope, company).await?;
        let today = self.today_on(tx.sql(), scope, &target).await?;
        let rules = self.read_rules(tx.sql(), scope, &target).await?;
        let mut changed = false;
        let year = rules.leave_year(today);
        if code.is_none() {
            let (_, last) = rules.year_range(year)?;
            let through = year + i32::from(last.duration_since(today).as_secs() < 60 * 86400);
            for y in year..=through {
                let plan = self
                    .plan_grants(tx.sql(), scope, company, y, rules, None)
                    .await?;
                changed |= plan.apply(&mut tx, scope, company).await?.granted > 0;
            }
        }
        // Also catch changes to the default and legacy People exceptions,
        // neither of which publishes a Work calendar event.
        let settings = self.read_request_rules(tx.sql(), scope, &target).await?;
        let rows = tx
            .sql()
            .query(
                "SELECT DISTINCT a.leave_year FROM people_leave_applications a
             WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.ends_on>=$3::text::date
               AND a.status IN ('pending','approved','booked') AND a.quantity>0",
                &[&scope.tenant(), &company, &today.to_string()],
            )
            .await
            .map_err(Error::from)?;
        for row in rows {
            let (first, last) = rules.year_range(row.get(0))?;
            let from = first.max(today);
            if from > last {
                continue;
            }
            let working = self
                .working_days(tx.sql(), scope, company, &settings, from, last)
                .await?;
            let dates: Vec<_> = working.iter().map(Date::to_string).collect();
            let releases=tx.sql().query(
                "SELECT request_id, array_agg(id ORDER BY id) FROM people_leave_application_dates
                 WHERE tenant_id=$1 AND company_id=$2 AND active
                   AND on_date BETWEEN $3::text::date AND $4::text::date
                   AND NOT (on_date=ANY($5::text[]::date[]))
                 GROUP BY request_id ORDER BY request_id",
                &[&scope.tenant(),&company,&from.to_string(),&last.to_string(),&dates],
            ).await.map_err(Error::from)?;
            for row in releases {
                release(&mut tx, scope, company, row.get(0), row.get(1)).await?;
                changed = true;
            }
        }
        if changed {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(())
    }
}

// Only release dates the employee actually reserved. A calendar change
// must never silently take new days from someone or create overlapping slots.
async fn release(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    slots: Vec<i64>,
) -> Result<()> {
    let tenant = scope.tenant();
    let request = crate::request_reads::lock(tx.sql(), scope, company, id).await?;
    let first = slots[0];
    let previous = request.quantity;
    let credit=tx.mutate(move |sql|Box::pin(async move {
        let mut changes=vec![];
        let mut credit=crate::Decimal::ZERO;
        for row in sql.query(
            "WITH before AS (SELECT id,to_jsonb(d) AS old FROM people_leave_application_dates d
               WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3 AND id=ANY($4) AND active)
             UPDATE people_leave_application_dates d SET active=false FROM before b
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=b.id
             RETURNING d.id,b.old,to_jsonb(d) AS new,d.quantity",
            &[&tenant,&company,&id,&slots],
        ).await? {
            credit+=row.get::<_,crate::Decimal>("quantity");
            changes.push(Change{kind:"people_leave_application_date".into(),id:row.get("id"),old:row.get("old"),new:row.get("new")});
        }
        let new=previous-credit;
        sql.query_one("UPDATE people_leave_applications SET quantity=$4,updated_at=now() AT TIME ZONE 'UTC'
                       WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status IN ('pending','approved','booked') RETURNING id",
            &[&tenant,&company,&id,&new]).await?;
        changes.push(Change{kind:"people_leave_application".into(),id,old:json!({"quantity":previous.to_string()}),new:json!({"quantity":new.to_string()})});
        Ok((credit,changes))
    })).await?;
    if request.status != "pending" {
        ledger::insert(
            tx,
            tenant,
            company,
            vec![ledger::NewRow {
                employee_id: request.employee_id,
                leave_type_id: request.leave_type_id,
                leave_year: request.leave_year,
                entry_type: "cancelled".into(),
                quantity: credit,
                unit: request.unit,
                policy_id: None,
                policy_version: None,
                occurred_on: request.starts_on,
                source: "request".into(),
                entry_key: format!("calendar:{id}:{first}"),
                actor_user_id: scope.actor().user(),
                note: Some("Non-working dates removed".into()),
            }],
        )
        .await?;
    }
    Ok(())
}
