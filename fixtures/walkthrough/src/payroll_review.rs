//! Exercise the same one-step independent rule an upgraded company receives.
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_payroll::{Decision, Payroll};
use bilibi_tenancy::Scope;
use bilibi_workflow::{ActionRequest, Engine};
use serde_json::json;

const CASE: &str = "people.payroll.run";

pub(super) async fn upgrade(db: &mut Db, scope: &Scope) -> Result<()> {
    db.get_mut().await?.query_one("SELECT base_workflow_install_approval_policy($1,$2,$3,'people.payroll.approve','Prior payroll approvals',true)", &[&scope.tenant(),&crate::COMPANY,&CASE]).await?;
    Ok(())
}

pub(super) async fn vote(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    run: i64,
    approve: bool,
    reason: &str,
) -> Result<Decision> {
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let request = payroll
        .run_output(db, actor, crate::COMPANY, run)
        .await
        .map_err(|_| Error::Internal)?
        .calculation
        .and_then(|c| c.approval_request)
        .ok_or(Error::NotFound)?;
    let item = engine.approval_detail(db, actor, request).await?;
    let mut vote = ActionRequest::new(
        "people.payroll.run.decide",
        format!(
            "payroll-proof:{request}:{}:{approve}:{reason}",
            actor.user()
        ),
        item.subject_version,
    );
    vote.payload = json!({"request":request,"stage":"review","seat":"reviewer","version":item.request.version,"routing_version":item.request.routing_version,"approve":approve,"reason":reason,"input":{}});
    engine.execute_action(db, actor, CASE, run, vote).await?;
    payroll
        .run_output(db, actor, crate::COMPANY, run)
        .await
        .map_err(|_| Error::Internal)?
        .decision
        .ok_or(Error::Internal)
}
