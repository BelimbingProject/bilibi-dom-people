//! Employee scope for roster work and approvals. The operation must still
//! authorize its own capability. Writes resolve this under the company lock.
use crate::{authorization, Result, Workforce, WorkforceError, COMPANY_WIDE};
use bilibi_tenancy::Scope;
use tokio_postgres::GenericClient;

impl Workforce {
    /// Bind the result before limiting a queue or locking a publication batch.
    /// None allows the whole company. An unlinked manager has an empty team.
    pub async fn team_ids(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Option<Vec<i64>>> {
        if authorization::allowed(client, scope, company, COMPANY_WIDE).await {
            return Ok(None);
        }
        let manager = match self.self_employee(client, scope, company).await {
            Ok(me) => me.employee_id,
            Err(WorkforceError::NotLinked | WorkforceError::NotFound) => return Ok(Some(vec![])),
            Err(error) => return Err(error),
        };
        let statuses = self.working_statuses_of(client, scope, company).await?;
        let rows = client
            .query(
                "SELECT id FROM people_workforce_employments
             WHERE tenant_id=$1 AND company_id=$2 AND supervisor_employment_id=$3
               AND status=ANY($4) AND id<>$3 ORDER BY id",
                &[&scope.tenant(), &company, &manager, &statuses],
            )
            .await
            .map_err(bilibi_database::Error::from)?;
        Ok(Some(rows.iter().map(|row| row.get(0)).collect()))
    }

    /// The same reach for a single record, including Workflow candidates.
    pub async fn team_contains(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employee: i64,
    ) -> Result<bool> {
        Ok(self
            .team_ids(client, scope, company)
            .await?
            .is_none_or(|ids| ids.binary_search(&employee).is_ok()))
    }
}
