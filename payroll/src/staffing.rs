//! Who in the workspace can run payroll. A run takes two people: one prepares
//! it and another approves it. When nobody is left to do one half, the people
//! who give roles find it on their To do list and the run says so.
use crate::{Payroll, Result, RunOutput, APPROVE, MANAGE};
use bilibi_authz::roles::UPDATE as GIVE_ROLES;
use bilibi_database::{Db, Error};
use bilibi_notifications::{TodoFuture, TodoItem, TodoList, TodoSource};
use bilibi_tenancy::{Authentication, Scope};
use std::sync::Arc;
use tokio_postgres::Client;

/// Where a person with role administration gives someone the Payroll role.
pub(crate) const GIVE_ROLE_PATH: &str = "/users";
/// Holders read per permission; one other person is enough.
const HOLDERS: i64 = 200;

async fn live_holders(
    authentication: &Authentication,
    client: &Client,
    scope: &Scope,
    capability: &str,
) -> std::result::Result<Vec<i64>, Error> {
    let holders = bilibi_authz::holders(client, scope.tenant(), capability, HOLDERS).await?;
    authentication.live_staff(client, scope, &holders).await
}

/// Whether the signed-in person may give the Payroll role: giving a role
/// takes role administration and every permission it grants.
pub(crate) async fn may_give_role(
    client: &Client,
    scope: &Scope,
) -> std::result::Result<bool, Error> {
    Ok(bilibi_authz::holds(client, scope, GIVE_ROLES).await?
        && bilibi_authz::holds(client, scope, APPROVE).await?)
}

/// Whether this person prepared any part of the run, so cannot approve it.
/// Display only: `decide_run` excludes the same people inside its transaction.
pub(crate) fn prepared_by(output: &RunOutput, person: i64) -> bool {
    output.run.created_by_actor_id == person
        || output.run.locked_by_actor_id == Some(person)
        || output
            .calculation
            .as_ref()
            .is_some_and(|calculation| calculation.created_by_actor_id == person)
        || output
            .contributions
            .iter()
            .any(|contribution| contribution.created_by_actor_id == person)
}

impl Payroll {
    /// Whether anyone who did not prepare this run can approve it.
    pub(crate) async fn has_approver(
        &self,
        db: &Db,
        scope: &Scope,
        output: &RunOutput,
    ) -> Result<bool> {
        let client = &db.get().await.map_err(Error::from)?;
        let approvers = live_holders(&self.authentication, client, scope, APPROVE).await?;
        Ok(approvers
            .into_iter()
            .any(|person| !prepared_by(output, person)))
    }
}

/// Asks the people who give roles to give the Payroll role, while the
/// workspace has pay periods and no two people who can finish a run.
pub(crate) struct Staffing(pub(crate) Arc<Authentication>);
impl TodoSource for Staffing {
    fn read<'a>(&'a self, db: &'a mut Db, scope: &'a Scope) -> TodoFuture<'a> {
        Box::pin(async move {
            let client = &db.get().await?;
            // The bell asks on every page, so most readers stop at one query.
            if !may_give_role(client, scope).await? {
                return Ok(TodoList::default());
            }
            let in_use: bool = client
                .query_one(
                    "SELECT EXISTS(SELECT 1 FROM people_payroll_pay_windows WHERE tenant_id=$1)",
                    &[&scope.tenant()],
                )
                .await?
                .get(0);
            if !in_use {
                return Ok(TodoList::default());
            }
            let preparers = live_holders(&self.0, client, scope, MANAGE).await?;
            let approvers = live_holders(&self.0, client, scope, APPROVE).await?;
            if preparers
                .iter()
                .any(|preparer| approvers.iter().any(|approver| approver != preparer))
            {
                return Ok(TodoList::default());
            }
            Ok(TodoList {
                label: "Payroll".into(),
                items: vec![TodoItem {
                    title: "Give another person the Payroll role to approve runs".into(),
                    url: GIVE_ROLE_PATH.into(),
                    overdue: false,
                }],
                count: 1,
                more: false,
                see_all: None,
            })
        })
    }
}
