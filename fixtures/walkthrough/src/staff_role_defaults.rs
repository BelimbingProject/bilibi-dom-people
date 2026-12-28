//! Staff role defaults proof: built-in `Staff` keeps own leave and claims,
//! loses leave/claim approvals and reading others' claims, sees who can
//! approve, and existing installations upgrade cleanly without losing
//! approvers or records.
use bilibi_affiliation::{AffiliationInput, AffiliationService, EffectiveDates};
use bilibi_agent_api::Registry;
use bilibi_authz::{
    grants::{CreatedRole, Direct, Grants},
    roles::NewRole,
    Reach,
};
use bilibi_base::records::{Access as RecordAccess, Records};
use bilibi_database::{Db, Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_people_claims::{
    Approval as ClaimApproval, Claims, ClaimsError, NewCategory, NewClaimType,
    NewPolicy as NewClaimPolicy, NewRequest as NewClaim,
};
use bilibi_people_leave::{
    Leave, LeaveError, NewEntry, NewLeaveType, NewRequest as NewLeaveRequest,
};
use bilibi_people_workforce::{NewEmployment, Workforce, PEOPLE_MANAGER_ROLE};
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use bilibi_user::{InvitationInput, UserService};
use jiff::{civil::date, ToSpan};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};

const PASSWORD: &str = "bilibi-dev";

pub(super) fn fail(step: impl std::fmt::Display) -> Error {
    eprintln!("staff-role-defaults FAILED: {step}");
    Error::Invalid
}

pub(super) fn check(ok: bool, label: impl std::fmt::Display) -> Result<()> {
    if ok {
        println!("staff-role-defaults proved: {label}");
        Ok(())
    } else {
        Err(fail(label))
    }
}

pub(super) async fn role_id(db: &Db, tenant: i64, code: &str) -> Result<i64> {
    let client = db.get().await?;
    Ok(client
        .query_one(
            "SELECT id FROM roles WHERE tenant_id = $1 AND code = $2",
            &[&tenant, &code],
        )
        .await?
        .get(0))
}

pub(super) async fn invited_user(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    company: i64,
    name: &str,
    email: &str,
) -> Result<i64> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let mailer = services.get::<bilibi_mail::Mailer>(bilibi_mail::SERVICE)?;
    let mailbox = mailer
        .dev_mailbox()
        .ok_or_else(|| fail("BILIBI_MAIL_DIR dev mailbox required"))?;
    let before = mailbox.entries().map_err(|_| Error::Internal)?.len();
    let staff_role_id = role_id(db, admin.tenant(), bilibi_authz::STAFF_ROLE).await?;
    let invitation = users
        .invite_member(
            db,
            admin,
            &InvitationInput {
                name: name.into(),
                email: email.into(),
                roles: vec![staff_role_id],
                companies: vec![company],
            },
        )
        .await
        .map_err(|e| fail(format!("invite {email}: {e:?}")))?;
    for _ in 0..50 {
        let entries = mailbox.entries().map_err(|_| Error::Internal)?;
        if entries.len() > before {
            let wire = mailbox
                .read(&entries.first().ok_or(Error::Internal)?.id)
                .map_err(|_| Error::Internal)?;
            let message = bilibi_mail::parse(wire.as_bytes(), &bilibi_mail::ParseLimits::default())
                .map_err(|_| Error::Internal)?
                .text
                .ok_or(Error::Internal)?;
            let token = message
                .lines()
                .find(|line| line.starts_with("http"))
                .and_then(|link| link.rsplit('/').next())
                .filter(|token| token.len() == 64)
                .ok_or(Error::Internal)?;
            let accepted = users
                .accept_new_member_invitation(db, token, PASSWORD)
                .await
                .map_err(|e| fail(format!("accept {email}: {e}")))?;
            return (accepted == invitation.user)
                .then_some(accepted)
                .ok_or(Error::Internal);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(fail(format!("invitation mail for {email} did not arrive")))
}

#[allow(clippy::too_many_arguments)]
async fn employ_user(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    company: i64,
    name: &str,
    email: &str,
    number: &str,
    supervisor: Option<i64>,
) -> Result<(i64, i64)> {
    let persons = services.get::<PersonService>(bilibi_person::SERVICE)?;
    let affiliations = services.get::<AffiliationService>("core/affiliation.affiliations")?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let person = persons
        .create(
            db,
            admin,
            &PersonInput {
                name: name.into(),
                kind: PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(|e| fail(format!("person {name}: {e:?}")))?;
    let org = OrganisationId::new(company).map_err(fail)?;
    let affiliation = affiliations
        .create(
            db,
            admin,
            &AffiliationInput {
                person_id: person.id,
                organisation_id: org,
                title: None,
                work_email: Some(email.into()),
                work_phone: None,
                dates: EffectiveDates::new(None, None).map_err(fail)?,
            },
        )
        .await
        .map_err(|e| fail(format!("affiliation {name}: {e:?}")))?;
    let user_id = invited_user(db, services, admin, company, name, email).await?;
    users
        .link_person(db, admin, user_id, person.id)
        .await
        .map_err(|e| fail(format!("link_person {name}: {e:?}")))?;
    match users.set_desk(db, admin, company, user_id, true).await {
        Ok(_) | Err(Error::Refused(_)) => {}
        Err(err) => return Err(err),
    }
    let mut emp_input = NewEmployment::new(
        person.id.get(),
        affiliation.id.get(),
        number,
        "employment",
        "active",
    );
    emp_input.supervisor_employment_id = supervisor;
    let emp = workforce
        .create_employment(db, admin, company, &emp_input)
        .await
        .map_err(|e| fail(format!("employment {name}: {e}")))?;
    Ok((user_id, emp.id))
}

pub(super) async fn login_scope(db: &mut Db, services: &Services, email: &str) -> Result<Scope> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, PASSWORD)
        .await
        .map_err(|e| fail(format!("login {email}: {e}")))?;
    let client = db.get().await?;
    users.sessions.check(&**client, &login.token).await
}

async fn render_page(
    db: &mut Db,
    services: &Services,
    service: &str,
    operation: &'static str,
    scope: &Scope,
    path: &HashMap<String, String>,
    query: &HashMap<String, String>,
) -> Result<String> {
    let pages = services.get::<PageService<Scope, Error>>(service)?;
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path,
            query,
            body: &[],
            framed: false,
        })
        .await?
        .html)
}

async fn next_monday_and_tuesday(
    leave: &Leave,
    db: &Db,
    scope: &Scope,
    company: i64,
) -> Result<(jiff::civil::Date, jiff::civil::Date)> {
    let today = leave.today(db, scope, company).await.map_err(fail)?;
    let mut monday = today.checked_add(7.days()).map_err(fail)?;
    loop {
        let next = monday.tomorrow().map_err(fail)?;
        if monday.weekday().to_monday_one_offset() == 1 && next.year() == monday.year() {
            return Ok((monday, next));
        }
        monday = next;
    }
}

async fn run_proof(url: &str) -> Result<()> {
    let (mail_dir, clean_mail) = match std::env::var_os("BILIBI_MAIL_DIR") {
        Some(dir) => (std::path::PathBuf::from(dir), false),
        None => {
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let dir = base.join(format!("bilibi-staff-role-mail-{}", std::process::id()));
            std::fs::create_dir_all(&dir).map_err(|_| Error::Internal)?;
            std::env::set_var("BILIBI_MAIL_DIR", &dir);
            (dir, true)
        }
    };

    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;

    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;

    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    let admin = auth
        .authenticate(&**client, 1, 4, "staff-role-defaults".into())
        .await?;
    let tenant_owner_id = role_id(db, 1, "tenant_owner").await?;
    grants
        .assign_role(db, &admin, 4, tenant_owner_id, true)
        .await?;
    let company = 1_i64;
    services
        .get::<UserService>("core/user.accounts")?
        .set_desk(db, &admin, company, admin.user(), true)
        .await?;
    let admin = auth
        .authenticate(&**client, 1, 4, "staff-role-defaults".into())
        .await?;

    let (dana_user, _dana_emp) = employ_user(
        db,
        &services,
        &admin,
        company,
        "Dana Admin",
        "dana.admin@example.test",
        "SRD-001",
        None,
    )
    .await?;
    let (ada_user, ada_emp) = employ_user(
        db,
        &services,
        &admin,
        company,
        "Ada Manager",
        "ada.manager@example.test",
        "SRD-002",
        None,
    )
    .await?;
    let (pat_user, _pat_emp) = employ_user(
        db,
        &services,
        &admin,
        company,
        "Pat HR",
        "pat.hr@example.test",
        "SRD-003",
        None,
    )
    .await?;
    let (_sam_user, sam_emp) = employ_user(
        db,
        &services,
        &admin,
        company,
        "Sam Staff",
        "sam.staff@example.test",
        "SRD-004",
        Some(ada_emp),
    )
    .await?;

    let tenant_admin_id = role_id(db, 1, "tenant_admin").await?;
    let people_manager_id = role_id(db, 1, PEOPLE_MANAGER_ROLE).await?;
    let staff_role_id = role_id(db, 1, "staff").await?;

    grants
        .assign_role(db, &admin, dana_user, tenant_admin_id, true)
        .await?;
    grants
        .assign_role(db, &admin, ada_user, people_manager_id, true)
        .await?;

    // Custom HR role + direct grant to verify upgrade reconciliation preserves both.
    let custom_hr_id = match grants
        .create_role_with_capabilities(
            db,
            &admin,
            &NewRole {
                company_id: Some(company),
                name: "Custom HR".into(),
                code: "hr_custom".into(),
                description: "Company custom HR role".into(),
            },
            &[
                bilibi_people_leave::REQUESTS_APPROVE.into(),
                bilibi_people_claims::APPROVE.into(),
            ],
        )
        .await?
    {
        CreatedRole::Created(id) => id,
        CreatedRole::Refused(err) => return Err(fail(format!("create custom HR role: {err:?}"))),
    };
    grants
        .assign_role(db, &admin, pat_user, custom_hr_id, true)
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            pat_user,
            bilibi_people_claims::REIMBURSE,
            Some(Direct::Allow(Reach::All)),
        )
        .await?;

    let ada = login_scope(db, &services, "ada.manager@example.test").await?;
    let dana = login_scope(db, &services, "dana.admin@example.test").await?;

    // Create existing leave and claim records as Tenant Admin before simulating upgrade reconciliation.
    let leave = services.get::<Leave>(bilibi_people_leave::SERVICE)?;
    let leave_type = leave
        .create_type(
            db,
            &dana,
            company,
            &NewLeaveType::new("annual-srd", "Annual leave", "day"),
        )
        .await
        .map_err(|e| fail(format!("create_type: {e}")))?;
    let (monday, tuesday) = next_monday_and_tuesday(&leave, db, &dana, company).await?;
    for (emp_id, key) in [(ada_emp, "ada-open"), (sam_emp, "sam-open")] {
        leave
            .record_entry(
                db,
                &dana,
                company,
                emp_id,
                &NewEntry {
                    leave_type_id: leave_type.id,
                    entry_type: "opening".into(),
                    quantity: Decimal::from(15),
                    occurred_on: monday,
                    source: "srd-proof".into(),
                    entry_key: key.into(),
                    note: Some("Opening balance".into()),
                },
            )
            .await
            .map_err(|e| fail(format!("record_entry {key}: {e}")))?;
    }

    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    claims
        .put_currencies(db, &dana, company, &["USD".into()])
        .await
        .map_err(|e| fail(format!("put_currencies: {e}")))?;
    let category = claims
        .create_category(
            db,
            &dana,
            company,
            &NewCategory {
                code: "travel-srd".into(),
                name: "Travel".into(),
            },
        )
        .await
        .map_err(|e| fail(format!("create_category: {e}")))?;
    let claim_type = claims
        .create_claim_type(
            db,
            &dana,
            company,
            &NewClaimType {
                category_id: category.id,
                code: "taxi-srd".into(),
                name: "Taxi".into(),
                receipt_requirement: "never".into(),
                eligibility: None,
            },
        )
        .await
        .map_err(|e| fail(format!("create_claim_type: {e}")))?;
    claims
        .create_policy(
            db,
            &dana,
            company,
            &NewClaimPolicy {
                claim_type_id: claim_type.id,
                effective_from: date(2025, 1, 1),
                effective_to: None,
                currency: "USD".into(),
                per_claim_limit: None,
                monthly_limit: None,
                yearly_limit: None,
                receipt_threshold: None,
            },
        )
        .await
        .map_err(|e| fail(format!("create_policy: {e}")))?;

    crate::leave_review::upgrade(db, 1, company).await?;
    crate::claim_review::publish(db, &services, "dana.admin@example.test", PASSWORD, company)
        .await?;
    let mut ada_leave_req = NewLeaveRequest::new(leave_type.id, monday, "ada-pending-leave");
    ada_leave_req.reason = Some("Manager conference".into());
    let ada_leave = leave
        .submit_request(db, &ada, company, &ada_leave_req)
        .await
        .map_err(|e| fail(format!("ada submit_leave: {e}")))?;

    let ada_claim = claims
        .submit_request(
            db,
            &ada,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 10),
                amount: Decimal::new(4800, 2),
                currency: "USD".into(),
                description: Some("Airport taxi".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(|e| fail(format!("ada submit_claim 1: {e}")))?;
    let ada_approved_claim = claims
        .submit_request(
            db,
            &ada,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 11),
                amount: Decimal::new(2500, 2),
                currency: "USD".into(),
                description: Some("Client visit".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(|e| fail(format!("ada submit_claim 2: {e}")))?;
    crate::claim_review::vote(
        db,
        &services,
        &dana,
        company,
        ada_approved_claim.id,
        true,
        "",
        None,
    )
    .await?;
    let engine = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
    let wf = ada_approved_claim.approval_request.ok_or(Error::NotFound)?;
    let before = engine.approval_history(db, &dana, wf, 0, 1).await?;
    check(
        before.request.id == wf && !before.events.is_empty() && !before.summary.is_empty(),
        "A Claims reviewer can read the request, its events and the expense summary",
    )?;
    grants
        .set_direct(
            db,
            &admin,
            dana_user,
            bilibi_people_claims::APPROVE,
            Some(Direct::Deny),
        )
        .await?;
    check(
        matches!(
            engine.approval_history(db, &dana, wf, 0, 1).await,
            Err(Error::Forbidden)
        ),
        "A rule manager loses access to the request and all approval events when review access is revoked",
    )?;
    engine
        .approval_policy(db, &dana, crate::claim_review::CASE, company)
        .await?;
    grants
        .set_direct(db, &admin, dana_user, bilibi_people_claims::APPROVE, None)
        .await?;
    let existing_batch = claims
        .create_handoff_batch(db, &dana, company, "USD")
        .await
        .map_err(|e| fail(format!("dana create_handoff_batch: {e}")))?;

    // 1. Simulate pre-upgrade Staff grants in role_capabilities, then run Grants::reconcile.
    let removed_from_staff = [
        bilibi_people_leave::REQUESTS_APPROVE,
        bilibi_people_claims::APPROVE,
        bilibi_people_claims::REIMBURSE,
        "people.claims.followup.view",
        "people.claims.followup.manage",
        bilibi_people_leave::POLICIES_MANAGE,
        bilibi_people_claims::MANAGE,
    ];
    {
        let conn = db.get().await?;
        for cap in removed_from_staff {
            conn.execute(
                "INSERT INTO role_capabilities(tenant_id, role_id, capability) VALUES (1, $1, $2) ON CONFLICT DO NOTHING",
                &[&staff_role_id, &cap],
            )
            .await?;
            conn.execute(
                "DELETE FROM role_capabilities WHERE tenant_id = 1 AND role_id = ANY($1) AND capability = $2",
                &[&[tenant_admin_id, people_manager_id].as_slice(), &cap],
            )
            .await?;
        }
    }
    let sam_pre = login_scope(db, &services, "sam.staff@example.test").await?;
    {
        let conn = db.get().await?;
        check(
            bilibi_authz::holds(&**conn, &sam_pre, bilibi_people_claims::APPROVE).await?,
            "pre-upgrade simulation gave Staff people.claims.approve",
        )?;
    }

    grants.reconcile(db).await?;

    crate::leave_review::upgrade(db, 1, company).await?;
    crate::claim_review::publish(db, &services, "dana.admin@example.test", PASSWORD, company)
        .await?;
    let sam = login_scope(db, &services, "sam.staff@example.test").await?;
    let ada = login_scope(db, &services, "ada.manager@example.test").await?;
    let dana = login_scope(db, &services, "dana.admin@example.test").await?;
    let pat = login_scope(db, &services, "pat.hr@example.test").await?;

    {
        let conn = db.get().await?;
        for cap in removed_from_staff {
            check(
                !bilibi_authz::holds(&**conn, &sam, cap).await?,
                format!("after reconcile Staff no longer holds {cap}"),
            )?;
            check(
                bilibi_authz::holds(&**conn, &ada, cap).await?
                    == matches!(
                        cap,
                        bilibi_people_leave::REQUESTS_APPROVE | bilibi_people_claims::APPROVE
                    ),
                format!("People manager has only review duties among the former grants ({cap})"),
            )?;
            check(
                bilibi_authz::holds(&**conn, &dana, cap).await?,
                format!("Tenant Admin holds {cap} so no company loses its approver"),
            )?;
        }
        check(
            bilibi_authz::holds(&**conn, &pat, bilibi_people_leave::REQUESTS_APPROVE).await?
                && bilibi_authz::holds(&**conn, &pat, bilibi_people_claims::APPROVE).await?
                && bilibi_authz::holds(&**conn, &pat, bilibi_people_claims::REIMBURSE).await?,
            "custom HR role and direct grant survive reconcile untouched",
        )?;
        check(
            bilibi_authz::holds(&**conn, &dana, bilibi_people_leave::APPROVAL_MANAGE).await?
                && !bilibi_authz::holds(&**conn, &ada, bilibi_people_leave::APPROVAL_MANAGE)
                    .await?
                && !bilibi_authz::holds(&**conn, &sam, bilibi_people_leave::APPROVAL_MANAGE)
                    .await?
                && bilibi_authz::holds(&**conn, &dana, bilibi_people_claims::APPROVAL_MANAGE)
                    .await?
                && !bilibi_authz::holds(&**conn, &ada, bilibi_people_claims::APPROVAL_MANAGE)
                    .await?
                && !bilibi_authz::holds(&**conn, &sam, bilibi_people_claims::APPROVAL_MANAGE)
                    .await?,
            "only Tenant Owner and Tenant Admin hold leave and claims approval.manage by default",
        )?;
        check(
            bilibi_authz::holds(&**conn, &ada, "workflow.approvals.view").await?
                && bilibi_authz::holds(&**conn, &dana, "workflow.approvals.view").await?,
            "People manager and Tenant Admin hold workflow.approvals.view to open Workflow leave requests and rules",
        )?;
        check(
            bilibi_authz::holds_owner_authority(&**conn, &dana, ada_user).await?,
            "Tenant Admin alone cannot take over a manager's development duties",
        )?;
    }

    crate::job_roles::prove(db, &services, &admin, &sam, &ada, sam_emp, ada_emp).await?;
    // 2. Staff keeps own leave & claims and sees who can approve.
    let mut sam_leave_req = NewLeaveRequest::new(leave_type.id, monday, "sam-pending-leave");
    sam_leave_req.reason = Some("Family errand".into());
    let sam_leave = leave
        .submit_request(db, &sam, company, &sam_leave_req)
        .await
        .map_err(fail)?;
    let sam_cancel_req = NewLeaveRequest::new(leave_type.id, tuesday, "sam-cancel-leave");
    let sam_cancelled = leave
        .submit_request(db, &sam, company, &sam_cancel_req)
        .await
        .map_err(fail)?;
    leave
        .cancel_request(db, &sam, company, sam_cancelled.id)
        .await
        .map_err(fail)?;
    check(true, "Staff submits and cancels own leave requests")?;

    let sam_claim = claims
        .submit_request(
            db,
            &sam,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 12),
                amount: Decimal::new(1950, 2),
                currency: "USD".into(),
                description: Some("Metro ticket".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(fail)?;
    let sam_withdrawn = claims
        .submit_request(
            db,
            &sam,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 13),
                amount: Decimal::new(800, 2),
                currency: "USD".into(),
                description: Some("Bus ticket".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(fail)?;
    claims
        .withdraw_request(db, &sam, company, sam_withdrawn.id)
        .await
        .map_err(fail)?;
    check(true, "Staff submits and withdraws own claims")?;

    // AI Connect my.get reads include approvers with direct supervisor Ada Manager first.
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let my_leave = registry
        .read(db, &sam, "people.leave.my.get", &json!({}))
        .await
        .map_err(fail)?["result"]
        .clone();
    let leave_approvers: Vec<&str> = my_leave["approvers"]
        .as_array()
        .ok_or_else(|| fail("people.leave.my.get missing approvers"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    check(
        leave_approvers.first() == Some(&"Ada Manager")
            && leave_approvers.contains(&"Dana Admin")
            && !leave_approvers.contains(&"Pat HR")
            && !leave_approvers.contains(&"Sam Staff"),
        format!(
            "people.leave.my.get ranks supervisor first and excludes self: {leave_approvers:?}"
        ),
    )?;

    let my_claims = registry
        .read(db, &sam, "people.claims.my.get", &json!({}))
        .await
        .map_err(fail)?["result"]
        .clone();
    check(
        my_claims["claims"].as_array().is_some_and(|claims| {
            claims
                .iter()
                .any(|claim| claim["id"] == sam_claim.id && claim["status"] == "submitted")
        }) && my_claims.get("approvers").is_none(),
        "Claims Mine shows the pending claim without a company-wide reviewer list",
    )?;

    // Rendered HTML of Leave and Claims pages shows who can approve and hides dead controls.
    let empty_map = HashMap::new();
    let company_query = HashMap::from([("company_id".into(), company.to_string())]);
    let my_leave_html = render_page(
        db,
        &services,
        "people/leave.pages",
        "my",
        &sam,
        &empty_map,
        &empty_map,
    )
    .await?;
    check(
        my_leave_html.contains("Ada Manager")
            && my_leave_html.contains("can approve leave requests."),
        "My leave HTML shows who can approve leave requests",
    )?;

    let leave_record_path = HashMap::from([("id".into(), sam_leave.id.to_string())]);
    let sam_leave_record_html = render_page(
        db,
        &services,
        "people/leave.pages",
        "record",
        &sam,
        &leave_record_path,
        &company_query,
    )
    .await?;
    check(
        sam_leave_record_html.contains("Can approve")
            && sam_leave_record_html.contains("Ada Manager")
            && !sam_leave_record_html.contains("leave-record-approve"),
        "Pending leave record HTML shows Can approve fact without decision forms for Staff",
    )?;

    let claims_list_html = render_page(
        db,
        &services,
        "people/claims.pages",
        "list",
        &sam,
        &empty_map,
        &empty_map,
    )
    .await?;
    check(
        !claims_list_html.contains("can approve claims.")
            && !claims_list_html.contains("claims-audience"),
        "Claims list omits the company-wide reviewer list and the single-option Audience filter",
    )?;

    let claim_record_path = HashMap::from([("id".into(), sam_claim.id.to_string())]);
    let sam_claim_record_html = render_page(
        db,
        &services,
        "people/claims.pages",
        "record",
        &sam,
        &claim_record_path,
        &company_query,
    )
    .await?;
    check(
        !sam_claim_record_html.contains("Can approve")
            && !sam_claim_record_html.contains("event=\"approve\""),
        "Pending claim record omits unverified reviewer names and decision controls for Staff",
    )?;

    // 3. Staff cannot approve leave/claims or read others' claims through any door.
    check(
        matches!(
            leave.pending_requests(db, &sam, company).await,
            Err(LeaveError::Unauthorized)
        ),
        "Staff cannot read pending leave queue",
    )?;
    check(
        matches!(
            crate::leave_review::vote(db, &services, &sam, company, ada_leave.id, true, "").await,
            Err(Error::Forbidden)
        ),
        "Staff cannot approve another employee's leave request",
    )?;
    check(
        leave
            .request(db, &sam, company, ada_leave.id)
            .await
            .is_err(),
        "Staff cannot open another employee's pending leave record",
    )?;
    check(
        matches!(
            claims
                .requests(db, &sam, company, true, "", None, None)
                .await,
            Err(ClaimsError::Unauthorized)
        ),
        "Staff cannot list team claims",
    )?;
    check(
        claims
            .requests(db, &sam, company, false, "", None, Some(ada_claim.id))
            .await
            .map_err(fail)?
            .is_empty(),
        "Staff own-claims read ignores another employee's claim id",
    )?;
    let forged_claim_path = HashMap::from([("id".into(), ada_claim.id.to_string())]);
    check(
        matches!(
            render_page(
                db,
                &services,
                "people/claims.pages",
                "record",
                &sam,
                &forged_claim_path,
                &company_query,
            )
            .await,
            Err(Error::NotFound)
        ),
        "Staff forged /people/claims/{other_id} returns NotFound",
    )?;
    check(
        matches!(
            claims.employee_requests(db, &sam, company, ada_emp).await,
            Err(ClaimsError::Unauthorized)
        ),
        "Staff cannot call employee_requests for another employee",
    )?;
    check(
        matches!(
            claims
                .approve_request(db, &sam, company, ada_claim.id, &ClaimApproval::default())
                .await,
            Err(ClaimsError::Unauthorized)
        ) && matches!(
            crate::claim_review::vote(db, &services, &sam, company, ada_claim.id, true, "", None)
                .await,
            Err(Error::Forbidden)
        ),
        "Staff cannot approve another employee's claim",
    )?;
    check(
        matches!(
            claims
                .handoff_export(db, &sam, company, existing_batch.id)
                .await,
            Err(ClaimsError::Unauthorized)
        ),
        "Staff cannot export hand-off batch CSV containing other people's claims",
    )?;
    for key in [
        "people.leave.request.list",
        "people.claims.request.list",
        "people.claims.handoff.list",
    ] {
        check(
            registry.read(db, &sam, key, &json!({})).await.is_err(),
            format!("AI Connect refuses {key} for Staff"),
        )?;
    }
    let records = services.get::<Records>(bilibi_base::records::SERVICE)?;
    let claim_kind = records
        .kind("people.claims.request")
        .ok_or_else(|| fail("missing people.claims.request record kind"))?;
    {
        let conn = db.get().await?;
        let access = claim_kind
            .owner
            .authorize(&**conn, &sam, &ada_approved_claim.id.to_string())
            .await?;
        check(
            access == RecordAccess::Forbidden,
            "Base Records / Grid follow-up access to another employee's claim is Forbidden for Staff",
        )?;
    }

    // 4. People manager sees Audience selector, reads team queues, cannot decide an own request, and approves Staff's leave & claim.
    check(
        leave
            .request(db, &pat, company, sam_leave.id)
            .await
            .is_err()
            && claims
                .requests(db, &pat, company, true, "", None, Some(sam_claim.id))
                .await
                .map_err(fail)?
                .is_empty()
            && matches!(
                engine
                    .approval_history(
                        db,
                        &pat,
                        sam_claim.approval_request.ok_or(Error::NotFound)?,
                        0,
                        1
                    )
                    .await,
                Err(Error::Forbidden)
            ),
        "A reviewer outside the reporting line cannot see the leave, claim or Workflow history",
    )?;
    let team_query = HashMap::from([("audience".into(), "team".into())]);
    let manager_claims_html = render_page(
        db,
        &services,
        "people/claims.pages",
        "list",
        &ada,
        &empty_map,
        &team_query,
    )
    .await?;
    check(
        manager_claims_html.contains("claims-audience"),
        "People manager sees Audience (Mine / Team) filter on Claims",
    )?;
    check(
        manager_claims_html.contains(&format!(
            "href=\"/people/claims/{}?company_id={company}\"",
            sam_claim.id
        )) && !manager_claims_html.contains(&format!("href=\"/people/claims/{}\"", sam_claim.id)),
        "The team queue links to the pending claim through its claim cell",
    )?;
    let ada_own_claim_path = HashMap::from([("id".into(), ada_claim.id.to_string())]);
    let ada_own_claim_html = render_page(
        db,
        &services,
        "people/claims.pages",
        "record",
        &ada,
        &ada_own_claim_path,
        &company_query,
    )
    .await?;
    check(
        !ada_own_claim_html.contains("Can approve")
            && !ada_own_claim_html.contains("event=\"approve\""),
        "A manager cannot decide their own claim and sees no unverified reviewer names",
    )?;
    let actionable = render_page(
        db,
        &services,
        "people/claims.pages",
        "record",
        &ada,
        &claim_record_path,
        &company_query,
    )
    .await?;
    check(
        actionable.contains("Approve") && actionable.contains("Reject"),
        "The reviewer can decide the employee's claim on its record",
    )?;

    crate::leave_review::vote(
        db,
        &services,
        &ada,
        company,
        sam_leave.id,
        true,
        "Enjoy your day off",
    )
    .await?;
    let decided_leave = leave
        .request(db, &sam, company, sam_leave.id)
        .await
        .map_err(fail)?;
    check(
        decided_leave.request.status == "approved"
            && decided_leave.request.decided_by_name.as_deref() == Some("Ada Manager"),
        "People manager approves Staff's leave request",
    )?;
    crate::leave_review::withdraw(db, &services, "dana.admin@example.test", PASSWORD, company)
        .await?;
    let direct_html = render_page(
        db,
        &services,
        "people/leave.pages",
        "my",
        &sam,
        &empty_map,
        &empty_map,
    )
    .await?;
    let direct_leave = leave
        .submit_request(
            db,
            &sam,
            company,
            &NewLeaveRequest::new(leave_type.id, tuesday, "sam-direct-leave"),
        )
        .await
        .map_err(fail)?;
    check(
        direct_leave.status == "booked"
            && direct_leave.decided_by_name.as_deref() == Some("Sam Staff")
            && direct_html.contains("Book leave")
            && !direct_html.contains("can approve leave requests."),
        "withdrawn rule lets Staff book leave directly without approver noise",
    )?;
    crate::claim_review::vote(db, &services, &ada, company, sam_claim.id, true, "", None).await?;
    let decided_claim = claims
        .self_requests(db, &sam, company)
        .await
        .map_err(fail)?
        .into_iter()
        .find(|r| r.id == sam_claim.id)
        .ok_or(Error::NotFound)?;
    check(
        decided_claim.status == "approved"
            && decided_claim.decided_by_name.as_deref() == Some("Ada Manager"),
        "People manager approves Staff's claim",
    )?;
    crate::claim_review::withdraw(db, &services, "dana.admin@example.test", PASSWORD, company)
        .await?;
    let direct_claim_html = render_page(
        db,
        &services,
        "people/claims.pages",
        "list",
        &sam,
        &empty_map,
        &empty_map,
    )
    .await?;
    let direct_claim = claims
        .submit_request(
            db,
            &sam,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 14),
                amount: Decimal::new(1200, 2),
                currency: "USD".into(),
                description: Some("Direct fare".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(fail)?;
    check(
        direct_claim.status == "approved"
            && direct_claim.decided_by_name.as_deref() == Some("Sam Staff")
            && direct_claim_html.contains("Record claim")
            && !direct_claim_html.contains("can approve claims."),
        "withdrawn rule lets Staff record claims directly without approver noise",
    )?;
    check(
        matches!(
            claims
                .handoff_export(db, &ada, company, existing_batch.id)
                .await,
            Err(ClaimsError::Unauthorized)
        ),
        "People manager cannot export the payment batch",
    )?;
    let csv = claims
        .handoff_export(db, &dana, company, existing_batch.id)
        .await
        .map_err(fail)?;
    check(
        csv.content.contains("Ada Manager"),
        "An authorized payer exports the hand-off batch",
    )?;

    if clean_mail {
        let _ = std::fs::remove_dir_all(&mail_dir);
    }
    println!("staff-role-defaults: ALL CHECKS PASSED");
    Ok(())
}

async fn seed_browser(url: &str) -> Result<()> {
    if let Some(dir) = std::env::var_os("BILIBI_MAIL_DIR") {
        let _ = std::fs::create_dir_all(dir);
    }
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;

    let admin = login_scope(db, &services, "ai@agent.my").await?;
    let company = admin
        .current_company()
        .ok_or_else(|| fail("ai@agent.my has no current company"))?
        .get();
    crate::job_roles::operators(db, &services, &admin, company).await?;
    let existing_ada: Option<(i64, i64)> = {
        let conn = db.get().await?;
        let user = conn
            .query_opt(
                "SELECT u.id, u.person_id FROM users u JOIN user_identities i ON i.id = u.identity_id WHERE u.tenant_id = $1 AND i.email = 'ada.manager@example.test' AND u.deleted_at IS NULL",
                &[&admin.tenant()],
            )
            .await?;
        if let Some(row) = user {
            let uid: i64 = row.get(0);
            let pid: i64 = row.get(1);
            let aff: i64 = conn
                .query_one(
                    "SELECT id FROM person_affiliations WHERE tenant_id = $1 AND person_id = $2 AND organisation_id = $3",
                    &[&admin.tenant(), &pid, &company],
                )
                .await?
                .get(0);
            let emp = match conn
                .query_opt(
                    "SELECT id FROM people_workforce_employments WHERE tenant_id = $1 AND company_id = $2 AND person_id = $3",
                    &[&admin.tenant(), &company, &pid],
                )
                .await?
            {
                Some(r) => r.get(0),
                None => {
                    services
                        .get::<Workforce>(bilibi_people_workforce::SERVICE)?
                        .create_employment(
                            db,
                            &admin,
                            company,
                            &NewEmployment::new(pid, aff, "E-101", "employment", "active"),
                        )
                        .await
                        .map_err(fail)?
                        .id
                }
            };
            Some((uid, emp))
        } else {
            None
        }
    };
    let (ada_user, ada_emp) = match existing_ada {
        Some(pair) => pair,
        None => {
            employ_user(
                db,
                &services,
                &admin,
                company,
                "Ada Manager",
                "ada.manager@example.test",
                "E-101",
                None,
            )
            .await?
        }
    };
    let (_sam_user, sam_emp) = employ_user(
        db,
        &services,
        &admin,
        company,
        "Sam Staff",
        "sam.staff@example.test",
        "E-102",
        Some(ada_emp),
    )
    .await?;
    let people_manager_id = role_id(db, admin.tenant(), PEOPLE_MANAGER_ROLE).await?;
    grants
        .assign_role(db, &admin, ada_user, people_manager_id, true)
        .await?;

    let manager = login_scope(db, &services, "ada.manager@example.test").await?;
    crate::job_roles::propose(db, &services, &manager, company, sam_emp).await?;
    let leave = services.get::<Leave>(bilibi_people_leave::SERVICE)?;
    let leave_type = leave
        .create_type(
            db,
            &admin,
            company,
            &NewLeaveType::new("annual", "Annual leave", "day"),
        )
        .await
        .map_err(fail)?;
    let (monday, _) = next_monday_and_tuesday(&leave, db, &admin, company).await?;
    for (emp_id, key) in [(ada_emp, "ada-open"), (sam_emp, "sam-open")] {
        leave
            .record_entry(
                db,
                &admin,
                company,
                emp_id,
                &NewEntry {
                    leave_type_id: leave_type.id,
                    entry_type: "opening".into(),
                    quantity: Decimal::from(14),
                    occurred_on: monday,
                    source: "browser-seed".into(),
                    entry_key: key.into(),
                    note: Some("Annual entitlement".into()),
                },
            )
            .await
            .map_err(fail)?;
    }

    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    claims
        .put_currencies(db, &admin, company, &["USD".into()])
        .await
        .map_err(fail)?;
    let category = claims
        .create_category(
            db,
            &admin,
            company,
            &NewCategory {
                code: "travel".into(),
                name: "Travel".into(),
            },
        )
        .await
        .map_err(fail)?;
    let claim_type = claims
        .create_claim_type(
            db,
            &admin,
            company,
            &NewClaimType {
                category_id: category.id,
                code: "taxi".into(),
                name: "Taxi".into(),
                receipt_requirement: "never".into(),
                eligibility: None,
            },
        )
        .await
        .map_err(fail)?;
    claims
        .create_policy(
            db,
            &admin,
            company,
            &NewClaimPolicy {
                claim_type_id: claim_type.id,
                effective_from: date(2025, 1, 1),
                effective_to: None,
                currency: "USD".into(),
                per_claim_limit: None,
                monthly_limit: None,
                yearly_limit: None,
                receipt_threshold: None,
            },
        )
        .await
        .map_err(fail)?;

    crate::leave_review::upgrade(db, 1, company).await?;
    crate::claim_review::publish(db, &services, "ai@agent.my", PASSWORD, company).await?;
    let sam = login_scope(db, &services, "sam.staff@example.test").await?;
    let mut leave_req = NewLeaveRequest::new(leave_type.id, monday, "sam-browser-leave");
    leave_req.reason = Some("Dentist appointment".into());
    let sam_leave = leave
        .submit_request(db, &sam, company, &leave_req)
        .await
        .map_err(fail)?;
    let sam_claim = claims
        .submit_request(
            db,
            &sam,
            company,
            &NewClaim {
                claim_type_id: claim_type.id,
                incurred_on: date(2026, 2, 12),
                amount: Decimal::new(2450, 2),
                currency: "USD".into(),
                description: Some("Client site taxi".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(fail)?;
    println!(
        "Browser seed ready: {}",
        json!({
            "company": company,
            "ada_user": ada_user,
            "sam_leave_id": sam_leave.id,
            "sam_claim_id": sam_claim.id,
        })
    );
    Ok(())
}

walkthrough_command!("staff-role-defaults", |url, argument| async move {
    match argument {
        Some("browser") => seed_browser(url).await,
        _ => run_proof(url).await,
    }
});
