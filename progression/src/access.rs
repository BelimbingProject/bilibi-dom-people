//! Bilimbi Progression authorization, report reach and owner projections.
use crate::{Progression, ProgressionError as E, Result, Write};
use bilibi_database::Db;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use tokio_postgres::{Client, GenericClient};

impl Progression {
    pub async fn allowed(&self, db: &Db, scope: &Scope, company: i64, capability: &str) -> bool {
        let Ok(client) = db.get().await else {
            return false;
        };
        authorization::allowed(&**client, scope, company, capability).await
    }
    pub(crate) async fn authorize(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        capability: &str,
    ) -> Result<()> {
        authorization::authorize(client, scope, company, capability).await?;
        self.workforce
            .company(client, scope, company)
            .await?
            .require_current()?;
        Ok(())
    }
    pub(crate) async fn authorize_policy_write(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<()> {
        authorization::authorize(client, scope, company, crate::POLICY_VIEW).await?;
        self.authorize(client, scope, company, crate::POLICY_MANAGE)
            .await
    }
    pub(crate) async fn begin<'a>(
        &self,
        client: &'a mut Client,
        scope: &Scope,
        company: i64,
        action: &str,
    ) -> Result<bilibi_database::MutationTransaction<'a>> {
        self.authorize_policy_write(&*client, scope, company)
            .await?;
        if scope.impersonator().is_some() {
            return Err(E::ImpersonationRefused);
        }
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context(format!("people.progression.{action}")),
            )
            .await?;
        self.guard(&mut tx, scope, company).await?;
        Ok(tx)
    }
    /// The company lock and a fresh capability check on the caller's transaction.
    pub(crate) async fn guard(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
    ) -> Result<()> {
        if scope.impersonator().is_some() {
            return Err(E::ImpersonationRefused);
        }
        bilibi_company::require_writable(tx.sql(), scope, company, true).await?;
        self.authorize_policy_write(tx.sql(), scope, company)
            .await?;
        Ok(())
    }
}

pub(crate) fn write<'a, 'b>(
    tx: &'a mut bilibi_database::MutationTransaction<'b>,
    scope: &Scope,
    company: i64,
) -> Write<'a, 'b> {
    Write {
        tx,
        tenant: scope.tenant(),
        company,
        actor: scope.user(),
    }
}
