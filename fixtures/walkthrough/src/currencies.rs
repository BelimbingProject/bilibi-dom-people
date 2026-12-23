//! Core's ISO 4217 list, installed as `bilibi-web seed-production` does: money
//! takes its decimals from it (ADR 48), so a proof with money needs it.
use bilibi_database::{Db, Result};
use bilibi_module_registry::Services;

pub(crate) async fn seed(db: &mut Db, services: &Services) -> Result<()> {
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, services).await?;
    Ok(())
}
