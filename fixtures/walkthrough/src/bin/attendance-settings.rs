//! PA3 browser fixture and permission changes on a disposable database.
//! Run `attendance-settings seed`, then open the four settings routes.
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_attendance::{ALLOWANCES_MANAGE, RULES_MANAGE};
use bilibi_tenancy::Authentication;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| Error::Invalid)?;
    let mode = std::env::args().nth(1).unwrap_or_else(|| "seed".into());
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    if mode == "seed" {
        bilibi_database::migrate(db, &modules).await?;
        bilibi_walkthrough_fixture::install(db).await?;
    }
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
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let client = db.get().await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let admin = auth
        .authenticate(&**client, 1, 4, "pa3-fixture".into())
        .await?;
    let grants = services.get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    match mode.as_str() {
        "seed" | "restore" => {
            for capability in [RULES_MANAGE, ALLOWANCES_MANAGE] {
                grants
                    .set_direct(
                        db,
                        &admin,
                        1,
                        capability,
                        Some(bilibi_authz::grants::Direct::Allow(
                            bilibi_authz::Reach::All,
                        )),
                    )
                    .await?;
            }
            // The contractor is linked to Company 002 and proves the tab is withheld independently.
            grants
                .set_direct(
                    db,
                    &admin,
                    7,
                    RULES_MANAGE,
                    Some(bilibi_authz::grants::Direct::Allow(
                        bilibi_authz::Reach::All,
                    )),
                )
                .await?;
            grants
                .set_direct(
                    db,
                    &admin,
                    7,
                    ALLOWANCES_MANAGE,
                    Some(bilibi_authz::grants::Direct::Deny),
                )
                .await?;
        }
        "revoke" => {
            for capability in [RULES_MANAGE, ALLOWANCES_MANAGE] {
                grants
                    .set_direct(
                        db,
                        &admin,
                        1,
                        capability,
                        Some(bilibi_authz::grants::Direct::Deny),
                    )
                    .await?;
            }
        }
        "archive-company-two" => {
            services
                .get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?
                .archive_company(db, &admin, 2, Some("PA3 archived-company browser proof"))
                .await
                .map_err(|_| Error::Invalid)?;
        }
        _ => return Err(Error::Invalid),
    }
    println!("PA3 fixture {mode}: manager has both settings permissions; contractor has rules only (except while revoked).");
    Ok(())
}
