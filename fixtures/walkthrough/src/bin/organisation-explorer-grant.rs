//! PO2 two-session browser proof: after the disposable People walkthrough,
//! revoke or restore the manager's manage grant through Authz while their
//! Organisation page stays open. Never use against a real installation.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_organisation::MANAGE;
use bilibi_tenancy::Authentication;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let enabled = match std::env::args().nth(1).as_deref() {
        Some("revoke") => false,
        Some("restore") => true,
        _ => return Err(Error::Invalid),
    };
    let url = std::env::var("DATABASE_URL").map_err(|_| Error::Invalid)?;
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    bilibi_web::verify_composition(db).await?;
    // Refuse any database that does not have this walkthrough's cast.
    let client = db.get().await?;
    let fixture: bool = client.query_one(
        "SELECT EXISTS(SELECT 1 FROM users WHERE tenant_id=1 AND id=1 AND email='manager@example.test') AND EXISTS(SELECT 1 FROM users WHERE tenant_id=1 AND id=4 AND email='admin@example.test')",
        &[],
    ).await?.get(0);
    if !fixture {
        return Err(Error::Invalid);
    }
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    services.provide(
        "bootstrap.independent",
        std::sync::Arc::new(pool.independent()),
    )?;
    services.provide(
        "bootstrap.background",
        std::sync::Arc::new(pool.background()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    // Match the existing disposable walkthrough's explicit Dev setup.
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }
    let admin = services
        .get::<Authentication>("base/tenancy.authentication")?
        .authenticate(&**client, 1, 4, "organisation-explorer-proof".into())
        .await?;
    services
        .get::<Grants>("base/authz.grants")?
        .set_direct(
            db,
            &admin,
            1,
            MANAGE,
            Some(if enabled {
                bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
            } else {
                bilibi_authz::grants::Direct::Deny
            }),
        )
        .await?;
    println!(
        "Manager's Organisation manage grant: {}",
        if enabled { "restored" } else { "revoked" }
    );
    Ok(())
}
