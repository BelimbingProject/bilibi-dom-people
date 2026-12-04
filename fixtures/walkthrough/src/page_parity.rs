//! Both doors of one migrated write: the browser contract and the Agent API
//! operation save the same working statuses and the same operation history.
//! A caller without the live capability is refused and leaves both unchanged.
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Error, Result};
use bilibi_people_workforce::{Workforce, SETTINGS_MANAGE};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::UserService;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

const KEY: &str = "people.workforce.working_statuses.replace";
const PAGE: &str = "people/workforce.pages";

struct Browser<'a> {
    users: &'a UserService,
    token: &'a str,
}
impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.users.sessions.hold(tx, self.token).await?,
                credential_binding: format!("page-parity:{}", self.token),
            })
        })
    }
}

fn fail(error: impl std::fmt::Display) -> Error {
    eprintln!("page parity: {error}");
    Error::Invalid
}

fn refused(error: &bilibi_agent_api::Error) -> bool {
    matches!(
        error,
        bilibi_agent_api::Error::Forbidden
            | bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized)
    )
}

async fn session(
    db: &mut bilibi_database::Db,
    users: &UserService,
    email: &str,
) -> Result<(Scope, String)> {
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(fail)?;
    let client = db.get().await?;
    let scope = users.sessions.check(&**client, &login.token).await?;
    Ok((scope, login.token))
}

async fn statuses(
    workforce: &Workforce,
    db: &bilibi_database::Db,
    scope: &Scope,
) -> Result<Vec<String>> {
    let read = workforce
        .working_statuses(&**db.get().await?, scope, crate::COMPANY)
        .await
        .map_err(fail)?;
    read.value
        .ok_or_else(|| fail("working statuses were unavailable"))
}

async fn history(db: &bilibi_database::Db) -> Result<i64> {
    let count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_actions WHERE tenant_id = 1 AND event = $1",
            &[&KEY],
        )
        .await?
        .get(0);
    Ok(count)
}

async fn browser_write(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    token: &str,
    statuses: &[&str],
) -> std::result::Result<Value, bilibi_agent_api::Error> {
    let contracts = services
        .get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)
        .map_err(|_| bilibi_agent_api::Error::UnknownOperation)?;
    contracts
        .submit(
            db,
            &bilibi_agent_api::page::Call {
                scope,
                credential: token,
                service: PAGE,
                event: "save_statuses",
                contract: KEY,
            },
            json!({"company_id": crate::COMPANY, "statuses": statuses}),
        )
        .await
}

async fn agent_write(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    users: &UserService,
    scope: &Scope,
    token: &str,
    statuses: &[&str],
) -> std::result::Result<Value, bilibi_agent_api::Error> {
    let plans = services
        .get::<Plans>("base/agent_api.plans")
        .map_err(|_| bilibi_agent_api::Error::UnknownOperation)?;
    let authority = Browser { users, token };
    plans
        .commit(
            db,
            scope,
            &authority,
            &[PlannedOperation {
                key: KEY.into(),
                input: json!({"company_id": crate::COMPANY, "statuses": statuses}),
            }],
        )
        .await
}

async fn prove_write(
    db: &mut bilibi_database::Db,
    workforce: &Workforce,
    scope: &Scope,
    door: &str,
    written: &[&str],
    before: i64,
) -> Result<()> {
    let saved = statuses(workforce, db, scope).await?;
    let audits = history(db).await?;
    let expected: Vec<String> = written.iter().map(|status| (*status).to_owned()).collect();
    println!("{door}: statuses={saved:?} history={audits}");
    if saved != expected || audits != before + 1 {
        return Err(fail(format!("{door} record or history diverged")));
    }
    Ok(())
}

pub(super) async fn run(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    admin: &Scope,
) -> Result<()> {
    println!("\n== page parity: working statuses through both doors");
    let users = services.get::<UserService>("core/user.accounts")?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let (scope, token) = session(db, &users, "admin@example.test").await?;
    let original = statuses(&workforce, db, &scope).await?;
    let browser_before = history(db).await?;
    browser_write(db, services, &scope, &token, &["active"])
        .await
        .map_err(fail)?;
    prove_write(
        db,
        &workforce,
        &scope,
        "browser contract",
        &["active"],
        browser_before,
    )
    .await?;
    let agent_before = history(db).await?;
    agent_write(
        db,
        services,
        &users,
        &scope,
        &token,
        &["probation", "active"],
    )
    .await
    .map_err(fail)?;
    prove_write(
        db,
        &workforce,
        &scope,
        "agent operation",
        &["probation", "active"],
        agent_before,
    )
    .await?;
    grants
        .set_direct(
            db,
            admin,
            crate::MANAGER,
            SETTINGS_MANAGE,
            Some(Direct::Deny),
        )
        .await?;
    let (manager, manager_token) = session(db, &users, "manager@example.test").await?;
    let before_refusal = (statuses(&workforce, db, &scope).await?, history(db).await?);
    let browser_refusal =
        browser_write(db, services, &manager, &manager_token, &["terminated"]).await;
    let agent_refusal = agent_write(
        db,
        services,
        &users,
        &manager,
        &manager_token,
        &["terminated"],
    )
    .await;
    let after_refusal = (statuses(&workforce, db, &scope).await?, history(db).await?);
    grants
        .set_direct(db, admin, crate::MANAGER, SETTINGS_MANAGE, None)
        .await?;
    let browser_refused = browser_refusal.as_ref().is_err_and(refused);
    let agent_refused = agent_refusal.as_ref().is_err_and(refused);
    println!("missing capability: browser={browser_refusal:?} agent={agent_refusal:?}");
    if !browser_refused || !agent_refused || after_refusal != before_refusal {
        return Err(fail("a caller without the capability wrote or was allowed"));
    }
    let restore: Vec<&str> = original.iter().map(String::as_str).collect();
    browser_write(db, services, &scope, &token, &restore)
        .await
        .map_err(fail)?;
    let restored = statuses(&workforce, db, &scope).await?;
    if restored != original {
        return Err(fail("working statuses were not restored"));
    }
    users.logout(db, &token, &scope.csrf).await?;
    users.logout(db, &manager_token, &manager.csrf).await?;
    println!("page parity proved: both doors match, and a missing capability writes nothing");
    Ok(())
}

walkthrough_step!("page_parity", after = [], |ctx| async move {
    crate::page_parity::run(&mut ctx.db, &ctx.services, &ctx.admin).await?;
    Ok(())
});
