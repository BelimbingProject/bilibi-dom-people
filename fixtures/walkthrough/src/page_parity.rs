//! Both doors of one migrated write: the browser contract and the Agent API
//! operation save the same skills policy and the same operation history.
//! A caller without the live capability is refused and leaves both unchanged.
use bilibi_agent::{
    code_challenge, AgentAccess, AgentClaims, AuthorizeParams, ClientRegistration, CodeExchange,
    OAuthError,
};
use bilibi_agent_api::plans::{CommitReview, PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Error, Result};
use bilibi_people_skills::{Skills, POLICY_MANAGE};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::UserService;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

const KEY: &str = "people.skills.policy.update";
const PAGE: &str = "people/skills.action-policy-pages";

const RESOURCE: &str = "https://bilibi.localhost/mcp";
const CALLBACK: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

pub(super) struct AgentAuthority<'a> {
    access: &'a AgentAccess,
    claims: AgentClaims,
}
impl PlanAuthority for AgentAuthority<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            let scope = self
                .access
                .prove(tx, &self.claims, true, "people-page-parity", None)
                .await
                .map_err(|error| match error {
                    OAuthError::Other(error) => error,
                    _ => Error::Unauthorized,
                })?;
            Ok(PlanIdentity {
                scope,
                credential_binding: format!("agent-connection:{}", self.claims.connection),
            })
        })
    }
}

fn fail(error: impl std::fmt::Display) -> Error {
    eprintln!("page parity: {error}");
    Error::Invalid
}

fn refused(error: &bilibi_agent_api::Error) -> bool {
    match error {
        bilibi_agent_api::Error::Forbidden
        | bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => true,
        bilibi_agent_api::Error::PlanRejected(results) => {
            results[0]["key"] == KEY && results[0]["error"]["code"] == "missing_capability"
        }
        _ => false,
    }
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

async fn due_days(skills: &Skills, db: &bilibi_database::Db, scope: &Scope) -> Result<i64> {
    Ok(skills
        .policy(db, scope, crate::COMPANY)
        .await
        .map_err(fail)?
        .reassessment_due_days)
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
    days: i64,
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
                event: "save_policy",
                contract: KEY,
            },
            json!({"company_id": crate::COMPANY, "reassessment_due_days": days}),
        )
        .await
}

pub(super) async fn agent_grant<'a>(
    db: &mut bilibi_database::Db,
    access: &'a AgentAccess,
    browser: &Scope,
) -> Result<(AgentAuthority<'a>, Scope)> {
    let client = access
        .register_client(
            db,
            &ClientRegistration {
                client_name: Some("People parity walkthrough".into()),
                redirect_uris: vec![CALLBACK.into()],
                token_endpoint_auth_method: None,
                grant_types: None,
                response_types: None,
                scope: None,
            },
        )
        .await
        .map_err(fail)?;
    let client_id = client["client_id"]
        .as_str()
        .ok_or_else(|| fail("no OAuth client ID"))?;
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let params = AuthorizeParams {
        client_id: client_id.into(),
        redirect_uri: CALLBACK.into(),
        response_type: "code".into(),
        resource: RESOURCE.into(),
        scope: None,
        code_challenge: code_challenge(&verifier),
        code_challenge_method: "S256".into(),
        state: None,
    };
    let code = access
        .authorize(db, browser, &params, RESOURCE)
        .await
        .map_err(fail)?;
    let tokens = access
        .exchange_code(
            db,
            &CodeExchange {
                code,
                client_id: client_id.into(),
                redirect_uri: CALLBACK.into(),
                code_verifier: verifier,
                resource: RESOURCE.into(),
            },
            RESOURCE,
        )
        .await
        .map_err(fail)?;
    let claims = access
        .authenticate(db, &tokens.access_token, Some(RESOURCE))
        .await
        .map_err(fail)?;
    let scope = access
        .seal(db, &claims, "people-page-parity", None)
        .await
        .map_err(fail)?;
    Ok((AgentAuthority { access, claims }, scope))
}

async fn agent_write(
    db: &mut bilibi_database::Db,
    plans: &Plans,
    authority: &AgentAuthority<'_>,
    days: i64,
) -> std::result::Result<Value, bilibi_agent_api::Error> {
    let scope = authority
        .access
        .seal(db, &authority.claims, "people-page-parity", None)
        .await
        .map_err(fail)?;
    plans
        .commit_with_review(
            db,
            &scope,
            authority,
            &[PlannedOperation {
                key: KEY.into(),
                input: json!({"company_id": crate::COMPANY, "reassessment_due_days": days}),
            }],
            CommitReview::Standard,
        )
        .await
}

async fn prove_write(
    db: &mut bilibi_database::Db,
    skills: &Skills,
    scope: &Scope,
    door: &str,
    written: i64,
    before: i64,
) -> Result<()> {
    let saved = due_days(skills, db, scope).await?;
    let audits = history(db).await?;
    println!("{door}: reassessment_due_days={saved} history={audits}");
    if saved != written || audits != before + 1 {
        return Err(fail(format!("{door} record or history diverged")));
    }
    Ok(())
}

pub(super) async fn run(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    admin: &Scope,
) -> Result<()> {
    println!("\n== page parity: skills policy through both doors");
    let users = services.get::<UserService>("core/user.accounts")?;
    let skills = services.get::<Skills>(bilibi_people_skills::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let access = services.get::<AgentAccess>("core/agent.grants")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let (scope, token) = session(db, &users, "manager@example.test").await?;
    let (agent, _) = agent_grant(db, &access, &scope).await?;
    let original = due_days(&skills, db, &scope).await?;
    let browser_before = history(db).await?;
    browser_write(db, services, &scope, &token, 21)
        .await
        .map_err(fail)?;
    prove_write(db, &skills, &scope, "browser contract", 21, browser_before).await?;
    let agent_before = history(db).await?;
    agent_write(db, &plans, &agent, 28).await.map_err(fail)?;
    prove_write(db, &skills, &scope, "agent operation", 28, agent_before).await?;
    grants
        .set_direct(db, admin, crate::MANAGER, POLICY_MANAGE, Some(Direct::Deny))
        .await?;
    let before_refusal = (due_days(&skills, db, &scope).await?, history(db).await?);
    let browser_refusal = browser_write(db, services, &scope, &token, 35).await;
    let agent_refusal = agent_write(db, &plans, &agent, 35).await;
    let after_refusal = (due_days(&skills, db, &scope).await?, history(db).await?);
    grants
        .set_direct(db, admin, crate::MANAGER, POLICY_MANAGE, None)
        .await?;
    let browser_refused = browser_refusal.as_ref().is_err_and(refused);
    let agent_refused = agent_refusal.as_ref().is_err_and(refused);
    println!("missing capability: browser={browser_refusal:?} agent={agent_refusal:?}");
    if !browser_refused || !agent_refused || after_refusal != before_refusal {
        return Err(fail("a caller without the capability wrote or was allowed"));
    }
    browser_write(db, services, &scope, &token, original)
        .await
        .map_err(fail)?;
    let restored = due_days(&skills, db, &scope).await?;
    if restored != original {
        return Err(fail("skills policy was not restored"));
    }
    users.logout(db, &token, &scope.csrf).await?;
    println!("page parity proved: both doors match, and a missing capability writes nothing");
    Ok(())
}

walkthrough_step!("page_parity", after = [], |ctx| async move {
    crate::page_parity::run(&mut ctx.db, &ctx.services, &ctx.admin).await?;
    Ok(())
});

walkthrough_command!("page-parity", |url, _argument| async move {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = crate::pool(url)?;
    let mut db = pool.open();
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(&mut db, &modules).await?;
    bilibi_walkthrough_fixture::install(&mut db).await?;
    bilibi_walkthrough_fixture::set_instance_role(&db, "development").await?;
    let mut services = bilibi_module_registry::Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide(
        "bootstrap.composition",
        std::sync::Arc::new(bilibi_web::composition()),
    )?;
    services.install(&modules)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(&mut db).await?;
    let authentication =
        services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    let (admin, role) = {
        let client = db.get().await?;
        let admin = authentication
            .authenticate(&**client, crate::TENANT, crate::ADMIN, "page parity".into())
            .await?;
        let role = crate::tenant_owner_role(&**client, &admin).await?;
        (admin, role)
    };
    grants
        .assign_role(&mut db, &admin, crate::MANAGER, role, true)
        .await?;
    run(&mut db, &services, &admin).await
});
