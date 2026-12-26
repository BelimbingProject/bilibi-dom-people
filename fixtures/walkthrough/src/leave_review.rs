//! Exercise the Leave approval rule an upgraded or configured company publishes.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_user::UserService;
use bilibi_workflow::{ActionRequest, Engine};
use serde_json::json;

pub(crate) const CASE: &str = "people.leave.request";

pub(crate) async fn upgrade(db: &mut Db, tenant: i64, company: i64) -> Result<()> {
    db.get_mut()
        .await?
        .query_one(
            "SELECT base_workflow_install_approval_policy($1,$2,$3,'people.leave.requests.approve','Prior leave approvals',false)",
            &[&tenant, &company, &CASE],
        )
        .await?;
    Ok(())
}

pub(crate) async fn publish(
    db: &mut Db,
    services: &Services,
    email: &str,
    password: &str,
    company: i64,
) -> Result<()> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, password)
        .await
        .map_err(|_| Error::Invalid)?;
    let scope = {
        let conn = db.get().await?;
        users.sessions.check(&**conn, &login.token).await?
    };
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let (expected, default_policy) = match engine.approval_policy(db, &scope, CASE, company).await {
        Ok((id, policy)) => (id, policy),
        Err(Error::NotFound) => (
            0,
            bilibi_workflow::ApprovalPolicy {
                stages: vec![bilibi_workflow::ApprovalStage {
                    key: "review".into(),
                    label: "Review".into(),
                    mode: bilibi_workflow::ApprovalMode::All,
                    seats: vec![bilibi_workflow::ApprovalSeat {
                        key: "reviewer".into(),
                        label: "Reviewer".into(),
                        capability: bilibi_people_leave::REQUESTS_APPROVE.into(),
                        selector: bilibi_workflow::ApprovalSelector::Capability,
                        delegation: false,
                        reminder_hours: None,
                        escalation_hours: None,
                        escalation: None,
                    }],
                }],
                rules: vec![],
                distinct_stages: false,
                approval_reason: false,
                allow_preparer: false,
            },
        ),
        Err(error) => return Err(error),
    };
    let policy = serde_json::to_string(&default_policy).map_err(|_| Error::Internal)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts
        .submit(
            db,
            &Call {
                scope: &scope,
                credential: &login.token,
                service: "base/workflow.approval-pages",
                event: "approval.people.leave.request.rules",
                contract: "people.leave.request.rules",
            },
            json!({
                "company": company,
                "expected": expected,
                "policy": policy,
                "reason": "Enable independent leave approval",
            }),
        )
        .await
        .map(|_| ())
        .map_err(|_| Error::Internal)
}

pub(crate) async fn withdraw(
    db: &mut Db,
    services: &Services,
    email: &str,
    password: &str,
    company: i64,
) -> Result<()> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, password)
        .await
        .map_err(|_| Error::Invalid)?;
    let scope = {
        let conn = db.get().await?;
        users.sessions.check(&**conn, &login.token).await?
    };
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let (policy, _) = engine.approval_policy(db, &scope, CASE, company).await?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts
        .submit(
            db,
            &Call {
                scope: &scope,
                credential: &login.token,
                service: "base/workflow.approval-pages",
                event: "approval.people.leave.request.rules",
                contract: "people.leave.request.rules",
            },
            json!({
                "company": company,
                "expected": policy,
                "withdraw": true,
                "reason": "New leave requests book directly",
            }),
        )
        .await
        .map(|_| ())
        .map_err(|_| Error::Internal)
}

pub(crate) async fn vote(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
    leave_id: i64,
    approve: bool,
    reason: &str,
) -> Result<()> {
    let row = db
        .get()
        .await?
        .query_opt(
            "SELECT a.approval_request, a.approval_round, r.version, r.routing_version
               FROM people_leave_applications a
               JOIN base_workflow_approval_requests r
                 ON r.tenant_id = a.tenant_id AND r.id = a.approval_request
              WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.id = $3",
            &[&actor.tenant(), &company, &leave_id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    let wf_request: i64 = row.get(0);
    let subject_version: i64 = row.get(1);
    let version: i64 = row.get(2);
    let routing_version: i64 = row.get(3);
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mut vote = ActionRequest::new(
        "people.leave.request.decide",
        format!(
            "leave-proof:{wf_request}:{}:{approve}:{reason}",
            actor.user()
        ),
        subject_version,
    );
    vote.payload = json!({
        "request": wf_request,
        "stage": "review",
        "seat": "reviewer",
        "version": version,
        "routing_version": routing_version,
        "approve": approve,
        "reason": reason,
        "input": {},
    });
    engine
        .execute_action(db, actor, CASE, leave_id, vote)
        .await?;
    Ok(())
}
