//! PV2: run after the default, payroll and payroll_calculation walkthroughs.
//! Real page commands, operator jobs and optional Finance event delivery.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_module_registry::{
    contributions::{Route, ROUTES},
    Catalog, Services,
};
use bilibi_queue::{Config, Executor};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    download::{DownloadRequest, DownloadService},
    page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService},
};
use serde_json::{json, Value};
use std::{collections::HashMap, ops::Deref, sync::Arc, time::Duration};

struct Session {
    scope: Scope,
    token: String,
}
impl Deref for Session {
    type Target = Scope;
    fn deref(&self) -> &Self::Target {
        &self.scope
    }
}
async fn sign_in(
    db: &mut bilibi_database::Db,
    services: &Services,
    email: &str,
) -> Result<Session> {
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|_| Error::Invalid)?;
    let conn = db.get().await?;
    let scope = users.sessions.check(&**conn, &login.token).await?;
    Ok(Session {
        scope,
        token: login.token,
    })
}

fn prove(label: &str, condition: bool) -> Result<()> {
    if !condition {
        eprintln!("PV2 failed: {label}");
        return Err(Error::Internal);
    }
    println!("PV2 proved: {label}");
    Ok(())
}

async fn update(
    db: &mut bilibi_database::Db,
    page: &mut dyn LiveState<Scope, Error>,
    actor: &Session,
    event: Value,
) -> Result<String> {
    Ok(page
        .update(LiveRequest {
            db,
            scope: &actor.scope,
            credential: &actor.token,
            input: LiveInput::Event(&event),
        })
        .await?
        .html)
}

#[tokio::main]
async fn main() -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool =
        bilibi_database_pool::pool(&std::env::var("DATABASE_URL").map_err(|_| Error::Invalid)?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    let catalog = Catalog::discover(&modules)?;
    let mut services = Services::default();
    bilibi_people_walkthrough::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let client = bilibi_walkthrough_fixture::checking().await?;
    prove(
        "only an installed disposable walkthrough is used",
        client
            .query_opt(
                "SELECT u.id FROM users u JOIN user_identities i ON i.id = u.identity_id WHERE u.tenant_id = 1 AND u.id = 1 AND i.email = 'manager@example.test'",
                &[],
            )
            .await?
            .is_some(),
    )?;
    let admin = sign_in(db, &services, "admin@example.test").await?;
    let manager = sign_in(db, &services, "manager@example.test").await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in grants.vocabulary().capabilities.keys() {
        if key.starts_with("people.") {
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    key,
                    Some(bilibi_authz::grants::Direct::Allow(
                        bilibi_authz::Reach::All,
                    )),
                )
                .await?;
        }
    }
    let profile: i64 = client
        .query_one("SELECT id FROM people_skill_profiles WHERE tenant_id=1 AND company_id=1 ORDER BY id LIMIT 1", &[])
        .await?
        .get(0);
    let query = HashMap::from([("company_id".into(), "1".into())]);
    let mut worker_jobs = Vec::new();
    for entry in catalog.entries::<Route>(ROUTES)? {
        let route = entry.get::<Route>()?;
        if !(route.path.starts_with("/people/training/")
            || route.path.starts_with("/people/skills")
            || route.path.starts_with("/people/payroll/")
            || route.path.starts_with("/people/performance")
            || route.path.starts_with("/people/progression")
            || matches!(
                route.path,
                "/people/attendance/my"
                    | "/people/leave/my"
                    | "/people/leave/policies"
                    | "/people/claims"
            ))
        {
            continue;
        }
        // Only a route with an id in its path takes one: a list page reads an
        // id as the record to open.
        let path = if route.path.contains("{id}") {
            HashMap::from([("id".into(), profile.to_string())])
        } else {
            HashMap::new()
        };
        let pages = services.get::<PageService<Scope, Error>>(route.service)?;
        let mut page = pages
            .0
            .mount(PageRequest {
                db,
                operation: route.operation,
                scope: Some(&manager),
                path: &path,
                query: &query,
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        let html = page
            .update(LiveRequest {
                db,
                scope: &manager.scope,
                credential: &manager.token,
                input: LiveInput::Refresh,
            })
            .await?
            .html;
        prove(
            &format!("{} mounts with real records", route.path),
            !html.is_empty(),
        )?;
        let command = match route.path {
            "/people/leave/policies" => Some((
                "carry_forward",
                "confirm_action",
                "people-leave/carry-forward",
            )),
            "/people/skills/policy" => {
                Some(("run_reminders", "confirm", "people-skills/reminders"))
            }
            _ => None,
        };
        if let Some((event, confirm, worker)) = command {
            // The last leave year that has ended: the company's leave year
            // need not start in January, so last calendar year may still run.
            let leave = services.get::<bilibi_people_leave::Leave>(bilibi_people_leave::SERVICE)?;
            let today = leave.today(db, &manager, 1).await;
            let rules = leave.rules(db, &manager, 1).await;
            let year = match (today, rules) {
                (Ok(today), Ok(rules)) => rules.leave_year(today) - 1,
                _ => return Err(Error::Internal),
            };
            let before: i64 = client
                .query_one(
                    "SELECT coalesce(max(id),0) FROM base_queue_jobs WHERE tenant_id=1",
                    &[],
                )
                .await?
                .get(0);
            update(
                db,
                &mut *page,
                &manager,
                json!({"type":event,"from_year":year.to_string()}),
            )
            .await?;
            let html = update(db, &mut *page, &manager, json!({"type":confirm})).await?;
            prove(
                &format!("{worker} page reports queued"),
                html.contains("queued"),
            )?;
            let job = client.query_one("SELECT id,actor_id,worker_id FROM base_queue_jobs WHERE tenant_id=1 AND id>$1 ORDER BY id DESC LIMIT 1", &[&before]).await?;
            prove(
                &format!("{worker} retains the enqueuing account"),
                job.get::<_, i64>(1) == 1 && job.get::<_, String>(2) == worker,
            )?;
            worker_jobs.push(job.get::<_, i64>(0));
        }
    }
    prove(
        "both workers were queued through their pages",
        worker_jobs.len() == 2,
    )?;

    // Export through the registered transport, then revoke access with the
    // same old scope. Download links never preserve an obsolete grant.
    let batch: i64 = client.query_one("SELECT id FROM people_claim_handoff_batches WHERE tenant_id=1 AND company_id=1 ORDER BY id LIMIT 1", &[]).await?.get(0);
    let files = services.get::<DownloadService<Scope, Error>>("people/claims.downloads")?;
    let path = HashMap::from([
        ("company_id".into(), "1".into()),
        ("id".into(), batch.to_string()),
    ]);
    let download = async |db: &mut bilibi_database::Db| {
        files
            .0
            .serve(DownloadRequest {
                db,
                operation: "handoff_export",
                scope: &manager,
                path: &path,
                query: &query,
            })
            .await
    };
    let csv = download(db).await?;
    prove(
        "CSV transport uses private attachment headers",
        csv.headers()
            .contains(&("cache-control", "private, no-store".into()))
            && csv
                .headers()
                .contains(&("x-content-type-options", "nosniff".into()))
            && !csv.bytes.is_empty(),
    )?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_people_claims::REIMBURSE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let refused = download(db).await;
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_people_claims::REIMBURSE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    prove(
        "CSV refuses a grant revoked after its link was rendered",
        matches!(refused, Err(Error::Forbidden)),
    )?;

    let finance = modules.iter().any(|m| m.id == "finance/payroll");
    if finance {
        grants
            .set_system(
                db,
                &admin,
                "domain-events",
                "events.delivery.deliver",
                Some(true),
            )
            .await?;
    }
    if finance {
        // A running app may have attempted delivery before the operator
        // enabled the system principal. Replay requeues those real facts.
        services
            .get::<bilibi_base::events::Events>(bilibi_base::events::SERVICE)?
            .replay(
                db,
                &admin,
                "finance/payroll.people",
                bilibi_base::events::ReplayFrom::Event(1),
                1000,
            )
            .await?;
    }
    drop(client);
    let executor = Executor::from_services(
        &services,
        &pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(100),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(180),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(executor.run(shutdown));
    // The preceding Payroll proof creates more than 1,000 employees. Leave
    // checks each eligible employee, and replay may await an expired lease.
    let completed = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let c = db.get().await?;
            let jobs: i64 = c.query_one("SELECT count(*) FROM base_queue_jobs WHERE tenant_id=1 AND id=ANY($1) AND state='completed'", &[&worker_jobs]).await?.get(0);
            let pending: i64 = if finance {
                c.query_one("SELECT count(*) FROM base_events_deliveries d JOIN base_events e ON e.id=d.event_id WHERE e.tenant_id=1 AND d.subscriber='finance/payroll.people' AND d.delivered_at IS NULL", &[]).await?.get(0)
            } else { 0 };
            if jobs == 2 && pending == 0 { return Ok::<_,Error>(()); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await;
    let _ = stop.send(true);
    task.await.map_err(|_| Error::Internal)??;
    completed.map_err(|_| Error::Internal)??;
    prove("both page-queued workers completed as their operator", true)?;
    if finance {
        let c = db.get().await?;
        for name in [
            "people/payroll.run_approved",
            "people/claims.request_approved",
            "people/claims.request_reimbursed",
        ] {
            let delivered: i64 = c.query_one("SELECT count(*) FROM base_events e JOIN base_events_deliveries d ON d.event_id=e.id WHERE e.tenant_id=1 AND e.name=$1 AND e.version=1 AND d.subscriber='finance/payroll.people' AND d.delivered_at IS NOT NULL", &[&name]).await?.get(0);
            prove(
                &format!("{name} outbox committed and delivered to Finance"),
                delivered > 0,
            )?;
        }
    } else {
        println!("PV2: Finance is absent; mount it and repeat for delivery proof.");
    }
    Ok(())
}
