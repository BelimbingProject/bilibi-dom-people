//! Issue #89 verification: Attendance roster/self-clock fixes and shared operations via browser + AI Connect.
use super::{ADMIN, COMPANY, MANAGER, TENANT};
use bilibi_agent::{
    code_challenge, AgentAccess, AgentClaims, AuthorizeParams, ClientRegistration, CodeExchange,
    OAuthError,
};
use bilibi_agent_api::plans::{CommitReview, PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Error, MutationBoundary, Result};
use bilibi_party_ids::{OrganisationId, PersonId};
use bilibi_people_attendance::{
    Attendance, AttendanceError, ClockInput, EventType, NewShiftTemplate, RosterValue, RuleChanges,
    ADJUSTMENTS_APPROVE, CLOCKS_MANAGE, CLOCK_RECORD, ROSTER_MANAGE, RULES_MANAGE, SELF_VIEW,
};
use bilibi_people_payroll::{
    NewClassification, NewContribution, NewItem, NewPeriod, Payroll, MANAGE,
};
use bilibi_people_skills::{Skills, CATALOG_MANAGE};
use bilibi_people_training::COURSES_MANAGE;
use bilibi_people_workforce::{NewEmployment, Workforce};
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_user::UserService;
use jiff::civil::{date, time};
use rust_decimal::Decimal;
use serde_json::json;
use std::{os::unix::fs::PermissionsExt, sync::Arc, time::Duration};
use tokio_postgres::Transaction;

const RESOURCE: &str = "https://bilibi.localhost/mcp";
const CALLBACK: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

fn must<T, E: std::fmt::Display>(step: &str, r: std::result::Result<T, E>) -> Result<T> {
    r.map_err(|e| {
        eprintln!("issue-89 {step} failed: {e}");
        Error::Internal
    })
}

fn check(label: &str, ok: bool) -> Result<()> {
    if !ok {
        eprintln!("issue-89 FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("issue-89 proved: {label}");
    Ok(())
}

struct AgentAuthority<'a> {
    access: &'a AgentAccess,
    claims: AgentClaims,
}

impl PlanAuthority for AgentAuthority<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            let scope = self
                .access
                .prove(tx, &self.claims, true, "people-issue-89", None)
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

async fn sign_in(
    db: &mut bilibi_database::Db,
    users: &UserService,
    email: &str,
) -> Result<(Scope, String)> {
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|e| {
            eprintln!("issue-89 sign_in({email}) failed: {e:?}");
            Error::Invalid
        })?;
    let conn = db.get().await?;
    let scope = users.sessions.check(&**conn, &login.token).await?;
    Ok((scope, login.token))
}

fn trace<T>(label: &str, r: Result<T>) -> Result<T> {
    r.map_err(|e| {
        eprintln!("issue-89 {label} failed: {e:?}");
        e
    })
}

pub(super) async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = super::pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    trace("migrate", bilibi_database::migrate(db, &modules).await)?;
    trace(
        "fixture install",
        bilibi_walkthrough_fixture::install(db).await,
    )?;
    trace(
        "set_instance_role",
        bilibi_walkthrough_fixture::set_instance_role(db, "development").await,
    )?;

    let mut services = bilibi_module_registry::Services::default();
    super::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    trace(
        "seeds::run",
        bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await,
    )?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    trace("reconcile", grants.reconcile(db).await)?;

    let client = bilibi_walkthrough_fixture::checking().await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let admin = trace(
        "auth admin",
        auth.authenticate(&**client, TENANT, ADMIN, "issue-89".into())
            .await,
    )?;
    let role = trace(
        "tenant_owner_role",
        super::tenant_owner_role(&**client, &admin).await,
    )?;
    trace(
        "assign_role manager",
        grants.assign_role(db, &admin, MANAGER, role, true).await,
    )?;
    trace(
        "assign_role admin",
        grants.assign_role(db, &admin, ADMIN, role, true).await,
    )?;
    let staff_role = bilibi_authz::staff_roles(&**client, &admin)
        .await?
        .into_iter()
        .find(|(_, name)| name == "Staff")
        .map(|(id, _)| id)
        .ok_or(Error::NotFound)?;
    grants
        .assign_role(db, &admin, super::STAFF, staff_role, true)
        .await?;
    let staff = auth
        .authenticate(&**client, TENANT, super::STAFF, "issue-89".into())
        .await?;
    check(
        "Staff can use self-service attendance",
        bilibi_authz::holds(&**client, &staff, SELF_VIEW).await?,
    )?;
    check(
        "Staff neither sets up time clocks nor records as one",
        !bilibi_authz::holds(&**client, &staff, CLOCKS_MANAGE).await?
            && !bilibi_authz::holds(&**client, &staff, CLOCK_RECORD).await?,
    )?;
    for capability in [
        RULES_MANAGE,
        ADJUSTMENTS_APPROVE,
        bilibi_people_leave::POLICIES_MANAGE,
    ] {
        check(
            "Staff keeps attendance and leave administration",
            bilibi_authz::holds(&**client, &staff, capability).await?,
        )?;
    }
    for cap in [
        bilibi_people_workforce::EMPLOYMENT_MANAGE,
        bilibi_people_workforce::EMPLOYMENT_VIEW,
        ROSTER_MANAGE,
        RULES_MANAGE,
        SELF_VIEW,
        CLOCKS_MANAGE,
        CLOCK_RECORD,
        MANAGE,
        bilibi_people_payroll::VIEW,
        bilibi_people_payroll::APPROVE,
        COURSES_MANAGE,
        CATALOG_MANAGE,
        bilibi_people_skills::CATALOG_VIEW,
        bilibi_people_training::COURSES_VIEW,
    ] {
        grants
            .set_direct(
                db,
                &admin,
                MANAGER,
                cap,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
        grants
            .set_direct(
                db,
                &admin,
                ADMIN,
                cap,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }

    let users = services.get::<UserService>("core/user.accounts")?;
    let persons = services.get::<PersonService>(bilibi_person::SERVICE)?;
    let admin_person = persons
        .create(
            db,
            &admin,
            &PersonInput {
                name: "Issue 89 Administrator".into(),
                kind: PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(|e| {
            eprintln!("issue-89 admin_person create failed: {e:?}");
            Error::Invalid
        })?;
    let binder = auth
        .authenticate(&**client, TENANT, 6, "issue-89".into())
        .await?;
    let company_org = OrganisationId::new(COMPANY).map_err(|_| Error::Invalid)?;
    super::give_staff_desk(db, &users, &binder, ADMIN, admin_person.id, company_org).await?;
    let manager_person = PersonId::new(super::MANAGER_PERSON).map_err(|_| Error::Invalid)?;
    super::give_staff_desk(db, &users, &binder, MANAGER, manager_person, company_org).await?;
    let admin = auth
        .authenticate(&**client, TENANT, ADMIN, "issue-89".into())
        .await?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let emp = must(
        "create_employment",
        workforce
            .create_employment(
                db,
                &admin,
                COMPANY,
                &NewEmployment::new(
                    super::MANAGER_PERSON,
                    super::MANAGER_AFFILIATION,
                    "E-89-001",
                    "employment",
                    "active",
                ),
            )
            .await,
    )?;
    let (manager, token) = sign_in(db, &users, "manager@example.test").await?;

    // 1. Attendance: retired shift template refusal & empty cell clear no-op.
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    must(
        "put_rules",
        attendance
            .put_rules(
                db,
                &manager,
                COMPANY,
                &RuleChanges {
                    timezone: Some("Etc/UTC".into()),
                    self_clock_enabled: Some(true),
                    ..Default::default()
                },
            )
            .await,
    )?;
    let shift = must(
        "create_shift_template",
        attendance
            .create_shift_template(
                db,
                &manager,
                COMPANY,
                &NewShiftTemplate {
                    code: "S89".into(),
                    name: "Shift 89".into(),
                    starts_at: time(9, 0, 0, 0),
                    ends_at: time(17, 0, 0, 0),
                    break_minutes: 60,
                    break_window: None,
                },
            )
            .await,
    )?;
    let d1 = date(2040, 4, 1);
    let d2 = date(2040, 4, 2);
    must(
        "plan_roster_entry",
        attendance
            .plan_roster_entry(
                db,
                &manager,
                COMPANY,
                emp.id,
                d1,
                RosterValue::Shift(shift.id),
            )
            .await,
    )?;
    must(
        "retire shift",
        attendance
            .set_shift_template_status(db, &manager, COMPANY, shift.id, "retired")
            .await,
    )?;
    let retired_resubmit = attendance
        .plan_roster_entry(
            db,
            &manager,
            COMPANY,
            emp.id,
            d1,
            RosterValue::Shift(shift.id),
        )
        .await;
    check(
        "resubmitting a retired shift template refuses instead of shortcutting",
        matches!(retired_resubmit, Err(AttendanceError::ShiftUnavailable)),
    )?;
    let empty_clear = attendance
        .plan_roster_entry(db, &manager, COMPANY, emp.id, d2, RosterValue::None)
        .await;
    check(
        "clearing an empty roster cell remains a clean no-op",
        matches!(empty_clear, Ok(None)),
    )?;

    // 2. Attendance: self-clock retry across second boundary preserves original instant.
    let first = attendance
        .self_clock(
            db,
            &manager,
            COMPANY,
            EventType::In,
            "self-89-key",
            None,
            None,
        )
        .await
        .map_err(|e| {
            eprintln!("self_clock failed: {e}");
            Error::Internal
        })?;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let replay = attendance
        .self_clock(
            db,
            &manager,
            COMPANY,
            EventType::In,
            "self-89-key",
            None,
            None,
        )
        .await
        .map_err(|e| {
            eprintln!("self_clock replay failed: {e}");
            Error::Internal
        })?;
    check(
        "self-clock replay at a later second returns the stored instant",
        replay.id == first.id && replay.occurred_at == first.occurred_at,
    )?;
    let mismatch = attendance
        .self_clock(
            db,
            &manager,
            COMPANY,
            EventType::Out,
            "self-89-key",
            None,
            None,
        )
        .await;
    check(
        "self-clock replay with different punch type refuses as EventKeyConflict",
        matches!(mismatch, Err(AttendanceError::EventKeyConflict)),
    )?;
    let later = first
        .occurred_at
        .checked_add(jiff::Span::new().seconds(5))
        .map_err(|_| Error::Invalid)?;
    let device_mismatch = attendance
        .record_clock(
            db,
            &manager,
            COMPANY,
            emp.id,
            &ClockInput::new("dev-89-key", EventType::In, "terminal", first.occurred_at),
        )
        .await
        .map_err(|_| Error::Internal)?;
    let device_conflict = attendance
        .record_clock(
            db,
            &manager,
            COMPANY,
            emp.id,
            &ClockInput::new("dev-89-key", EventType::In, "terminal", later),
        )
        .await;
    check(
        "device clock replay keeps comparing exact instant",
        device_mismatch.id > 0 && matches!(device_conflict, Err(AttendanceError::EventKeyConflict)),
    )?;

    // 3. Payroll PDF, Training, and Skills shared operations via AI Connect & PageContracts.
    let root =
        std::path::PathBuf::from(std::env::var("BILIBI_ISSUE89_OUT").map_err(|_| Error::Invalid)?);
    std::fs::create_dir_all(&root).map_err(|_| Error::Internal)?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
        .map_err(|_| Error::Internal)?;
    {
        let c = db.get_mut().await?;
        let mut tx = services
            .get::<MutationBoundary>("base/database.mutations")?
            .begin(c, admin.mutation_context("walkthrough.issue89.storage"))
            .await?;
        for (key, value) in [
            ("artifacts.storage_root", json!(root.to_string_lossy())),
            ("artifacts.retention_days", json!(30)),
        ] {
            services
                .get::<Settings>("base/settings.store")?
                .put(&mut tx, &admin, Target::Global, key, value)
                .await?;
        }
        tx.commit().await?;
    }

    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    must(
        "put_settings",
        payroll
            .put_settings(db, &manager, COMPANY, "issue89", &["MYR".into()])
            .await,
    )?;
    let class = must(
        "create_classification",
        payroll
            .create_classification(
                db,
                &manager,
                COMPANY,
                &NewClassification {
                    code: "c89".into(),
                    name: "Class 89".into(),
                    effective_from: date(2091, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let item = must(
        "create_item",
        payroll
            .create_item(
                db,
                &manager,
                COMPANY,
                &NewItem {
                    code: "i89".into(),
                    name: "Item 89".into(),
                    classification_id: class.id,
                    currency: "MYR".into(),
                    amount: Decimal::from_str_exact("10.00").map_err(|_| Error::Invalid)?,
                    effective_from: date(2091, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let period = must(
        "create_period",
        payroll
            .create_period(
                db,
                &manager,
                COMPANY,
                &NewPeriod {
                    code: "p89".into(),
                    starts_on: date(2091, 1, 1),
                    ends_on: date(2091, 1, 31),
                    pay_on: date(2091, 1, 31),
                },
            )
            .await,
    )?;
    let run = must(
        "freeze_setup",
        payroll
            .freeze_setup(db, &manager, COMPANY, period.id, "MYR")
            .await,
    )?;
    must(
        "intake",
        payroll
            .intake(
                db,
                &manager,
                COMPANY,
                run.id,
                &NewContribution {
                    source_key: "k89".into(),
                    employee_id: emp.id,
                    item_id: item.id,
                    on_date: date(2091, 1, 15),
                    units: Decimal::from(1),
                    direction: "earning".into(),
                    evidence: "proof".into(),
                },
            )
            .await,
    )?;
    must(
        "lock_run",
        payroll.lock_run(db, &manager, COMPANY, run.id).await,
    )?;
    must(
        "calculate",
        payroll.calculate(db, &manager, COMPANY, run.id).await,
    )?;
    must(
        "approve_run",
        payroll
            .approve_run(db, &admin, COMPANY, run.id, "Issue 89")
            .await,
    )?;

    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts
        .submit(
            db,
            &bilibi_agent_api::page::Call {
                scope: &manager,
                credential: &token,
                service: "people/payroll.run_pages",
                event: "generate_report",
                contract: "people.payroll.report.generate",
            },
            json!({"company_id": COMPANY, "run_id": run.id}),
        )
        .await
        .map_err(|e| {
            eprintln!("generate_report via PageContracts failed: {e:?}");
            Error::Internal
        })?;

    let access = services.get::<AgentAccess>("core/agent.grants")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let reg = access
        .register_client(
            db,
            &ClientRegistration {
                client_name: Some("Issue 89 walkthrough".into()),
                redirect_uris: vec![CALLBACK.into()],
                token_endpoint_auth_method: None,
                grant_types: None,
                response_types: None,
                scope: None,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let client_id = reg["client_id"].as_str().ok_or(Error::Internal)?;
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let code = access
        .authorize(
            db,
            &manager,
            &AuthorizeParams {
                client_id: client_id.into(),
                redirect_uri: CALLBACK.into(),
                response_type: "code".into(),
                resource: RESOURCE.into(),
                scope: None,
                code_challenge: code_challenge(&verifier),
                code_challenge_method: "S256".into(),
                state: None,
            },
            RESOURCE,
        )
        .await
        .map_err(|_| Error::Internal)?;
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
        .map_err(|_| Error::Internal)?;
    let claims = access
        .authenticate(db, &tokens.access_token, Some(RESOURCE))
        .await
        .map_err(|_| Error::Internal)?;
    let authority = AgentAuthority {
        access: &access,
        claims,
    };
    let agent_scope = authority
        .access
        .seal(db, &authority.claims, "people-issue-89", None)
        .await
        .map_err(|_| Error::Internal)?;
    let clock_before = jiff::Timestamp::now().as_second();
    let clock = must(
        "self clock via AI Connect",
        plans
            .commit_with_review(
                db,
                &agent_scope,
                &authority,
                &[PlannedOperation {
                    key: "people.attendance.self.clock".into(),
                    input: json!({"company_id": COMPANY, "event_type": "out", "event_key": "self-89-agent"}),
                }],
                CommitReview::Standard,
            )
            .await,
    )?;
    let clock_event = &clock["results"][0]["result"]["result"];
    let clock_time: jiff::Timestamp = clock_event["occurred_at"]
        .as_str()
        .ok_or(Error::Invalid)?
        .parse()
        .map_err(|_| Error::Invalid)?;
    check(
        "AI Connect records self clocking at the server's current time",
        clock_event["source"] == "web"
            && (clock_before..=jiff::Timestamp::now().as_second())
                .contains(&clock_time.as_second()),
    )?;
    let device = plans
        .commit_with_review(
            db,
            &agent_scope,
            &authority,
            &[PlannedOperation {
                key: "people.attendance.clock.record".into(),
                input: json!({"company_id": COMPANY, "employee_id": emp.id, "event_type": "break_in", "event_key": "dev-89-agent", "source": "terminal", "occurred_at": first.occurred_at.to_string()}),
            }],
            CommitReview::Standard,
        )
        .await;
    check(
        "AI Connect has no operation that records a punch for an employee, even with every grant",
        matches!(device, Err(bilibi_agent_api::Error::UnknownOperation)),
    )?;
    plans
        .commit_with_review(
            db,
            &agent_scope,
            &authority,
            &[PlannedOperation {
                key: "people.attendance.time_clock.create".into(),
                input: json!({"company_id": COMPANY, "name": "Gate 89"}),
            }],
            CommitReview::Standard,
        )
        .await
        .map_err(|e| {
            eprintln!("time clock through AI Connect failed: {e:?}");
            Error::Internal
        })?;
    let clocks = must(
        "list time clocks",
        attendance.time_clocks(&**client, &manager, COMPANY).await,
    )?;
    check(
        "an administrator's AI adds a time clock",
        clocks.iter().any(|clock| clock.name == "Gate 89"),
    )?;
    for op in [
        PlannedOperation {
            key: "people.payroll.payslip.generate".into(),
            input: json!({"company_id": COMPANY, "run_id": run.id, "employee_id": emp.id}),
        },
        PlannedOperation {
            key: "people.training.course.create".into(),
            input: json!({"company_id": COMPANY, "code": "c89", "name": "Course 89"}),
        },
        PlannedOperation {
            key: "people.skills.category.create".into(),
            input: json!({"company_id": COMPANY, "code": "cat89", "name": "Category 89"}),
        },
    ] {
        plans
            .commit_with_review(db, &agent_scope, &authority, &[op], CommitReview::Standard)
            .await
            .map_err(|e| {
                eprintln!("agent operation failed: {e:?}");
                Error::Internal
            })?;
    }

    let out = payroll
        .run_output(db, &manager, COMPANY, run.id)
        .await
        .map_err(|_| Error::Internal)?;
    let skills = services.get::<Skills>(bilibi_people_skills::SERVICE)?;
    let cats = skills
        .list_categories(db, &manager, COMPANY)
        .await
        .map_err(|_| Error::Internal)?;
    check(
        "payroll report + payslip generated via browser contract + AI Connect, skills category created",
        out.documents.len() == 2 && cats.iter().any(|c| c.code == "cat89"),
    )?;
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

walkthrough_command!("issue-89", |url, _arg| async move { run(url).await });
