//! One-door proof on a disposable database, after `bilibi-web migrate` and `bilibi-web seed`.
//! Creates its own people and records through the public owners; no fixture accounts.
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_workforce::{NewEmployment, Workforce};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::{InvitationInput, UserService};
use jiff::ToSpan;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_postgres::Transaction;

struct Browser<'a> {
    users: &'a UserService,
    token: &'a str,
}
impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.users.sessions.hold(tx, self.token).await?,
                credential_binding: format!("one-door:{}", self.token),
            })
        })
    }
}
fn fail(e: impl std::fmt::Display) -> Error {
    eprintln!("one-door proof: {e}");
    Error::Invalid
}
async fn invited_account(
    db: &mut bilibi_database::Db,
    services: &Services,
    users: &UserService,
    admin: &Scope,
    name: &str,
    email: &str,
) -> Result<i64> {
    let mailer = services.get::<bilibi_mail::Mailer>(bilibi_mail::SERVICE)?;
    let mailbox = mailer.dev_mailbox().ok_or(Error::Invalid)?;
    let before = mailbox.entries().map_err(|_| Error::Internal)?.len();
    let invitation = users
        .invite_member(
            db,
            admin,
            &InvitationInput {
                name: name.into(),
                email: email.into(),
                roles: Vec::new(),
                companies: Vec::new(),
            },
        )
        .await
        .map_err(fail)?;
    for _ in 0..50 {
        let entries = mailbox.entries().map_err(|_| Error::Internal)?;
        if entries.len() > before {
            let wire = mailbox
                .read(&entries.first().ok_or(Error::Internal)?.id)
                .map_err(|_| Error::Internal)?;
            // The stored mail is multipart, so its link wraps until decoded.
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
                .accept_new_member_invitation(db, token, "bilibi-dev")
                .await
                .map_err(fail)?;
            return (accepted == invitation.user)
                .then_some(accepted)
                .ok_or(Error::Internal);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(Error::Internal)
}
async fn operation(
    db: &mut bilibi_database::Db,
    services: &Services,
    email: &str,
    key: &str,
    input: Value,
) -> Result<()> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users.login(db, email, "bilibi-dev").await.map_err(fail)?;
    let client = db.get().await?;
    let scope = users.sessions.check(&**client, &login.token).await?;
    let authority = Browser {
        users: &users,
        token: &login.token,
    };
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let operations = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let preview = plans
        .preview(db, &authority, &operations)
        .await
        .map_err(fail)?;
    if preview["valid"] != true {
        return Err(fail(format!("{key}: invalid preview")));
    }
    plans
        .commit(db, &scope, &authority, &operations)
        .await
        .map_err(fail)?;
    println!("agent preview and commit passed: {key}");
    Ok(())
}
async fn account(
    db: &mut bilibi_database::Db,
    services: &Services,
    admin: &Scope,
    company: i64,
    name: &str,
    email: &str,
    number: &str,
    supervisor: Option<i64>,
) -> Result<(i64, i64)> {
    let persons = services.get::<bilibi_person::PersonService>(bilibi_person::SERVICE)?;
    let person = persons
        .create(
            db,
            admin,
            &bilibi_person::PersonInput {
                name: name.into(),
                kind: bilibi_person::PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(fail)?;
    let affiliations =
        services.get::<bilibi_affiliation::AffiliationService>("core/affiliation.affiliations")?;
    let affiliation = affiliations
        .create(
            db,
            admin,
            &bilibi_affiliation::AffiliationInput {
                person_id: person.id,
                organisation_id: bilibi_party_ids::OrganisationId::new(company).map_err(fail)?,
                title: None,
                work_email: None,
                work_phone: None,
                dates: bilibi_affiliation::EffectiveDates::new(None, None).map_err(fail)?,
            },
        )
        .await
        .map_err(fail)?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let user = invited_account(db, services, &users, admin, name, email).await?;
    users
        .link_person(db, admin, user, person.id)
        .await
        .map_err(fail)?;
    users
        .set_desk(db, admin, company, person.id.get(), true)
        .await?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let mut input = NewEmployment::new(
        person.id.get(),
        affiliation.id.get(),
        number,
        "employment",
        "active",
    );
    input.supervisor_employment_id = supervisor;
    let employment = workforce
        .create_employment(db, admin, company, &input)
        .await
        .map_err(fail)?;
    Ok((user, employment.id))
}
async fn login_scope(
    db: &mut bilibi_database::Db,
    services: &Services,
    email: &str,
) -> Result<Scope> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users.login(db, email, "bilibi-dev").await.map_err(fail)?;
    let client = db.get().await?;
    users.sessions.check(&**client, &login.token).await
}
async fn services(pool: &bilibi_database_pool::Pool) -> Result<Services> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    crate::provide_database(&mut services, pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    Ok(services)
}
async fn run(url: &str) -> Result<()> {
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let services = services(&pool).await?;
    let admin = login_scope(db, &services, "ai@agent.my").await?;
    let companies = services.get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?;
    let company = match companies
        .create_company(
            db,
            &admin,
            &bilibi_company::NewCompany {
                name: "One-door proof".into(),
                code: Some("onedoor-proof".into()),
                status: Some("active".into()),
                ..Default::default()
            },
        )
        .await?
    {
        bilibi_company::CreateOutcome::Created(c) => c.id,
        bilibi_company::CreateOutcome::Refused(e) => return Err(fail(format!("company: {e:?}"))),
    };
    services
        .get::<UserService>("core/user.accounts")?
        .set_desk(
            db,
            &admin,
            company,
            admin.actor().person().ok_or(Error::Invalid)?.get(),
            true,
        )
        .await?;
    let (manager_id, manager_employee) = account(
        db,
        &services,
        &admin,
        company,
        "One-door reviewer",
        "onedoor-reviewer@example.test",
        "OD-REVIEW",
        None,
    )
    .await?;
    let (staff_id, staff_employee) = account(
        db,
        &services,
        &admin,
        company,
        "One-door employee",
        "onedoor-employee@example.test",
        "OD-STAFF",
        Some(manager_employee),
    )
    .await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in bilibi_people_workforce::CAPABILITIES
        .into_iter()
        .chain(bilibi_people_claims::CAPABILITIES)
        .chain(bilibi_people_training::CAPABILITIES)
        .chain(bilibi_people_leave::CAPABILITIES)
        .chain(["workflow.approvals.view"])
    {
        grants
            .set_direct(
                db,
                &admin,
                manager_id,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    for key in [
        bilibi_people_workforce::EMPLOYMENT_VIEW,
        bilibi_people_claims::SUBMIT,
        bilibi_people_training::LEARNING_VIEW,
        bilibi_people_training::REQUESTS_SUBMIT,
        bilibi_people_leave::SELF_VIEW,
    ] {
        grants
            .set_direct(
                db,
                &admin,
                staff_id,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let manager = login_scope(db, &services, "onedoor-reviewer@example.test").await?;
    let staff = login_scope(db, &services, "onedoor-employee@example.test").await?;
    let claims = services.get::<bilibi_people_claims::Claims>(bilibi_people_claims::SERVICE)?;
    claims
        .put_currencies(db, &admin, company, &["USD".into()])
        .await
        .map_err(fail)?;
    let category = claims
        .create_category(
            db,
            &admin,
            company,
            &bilibi_people_claims::NewCategory {
                code: "onedoor".into(),
                name: "Proof expenses".into(),
            },
        )
        .await
        .map_err(fail)?;
    let kind = claims
        .create_claim_type(
            db,
            &admin,
            company,
            &bilibi_people_claims::NewClaimType {
                category_id: category.id,
                code: "onedoor".into(),
                name: "Proof claim".into(),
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
            &bilibi_people_claims::NewPolicy {
                claim_type_id: kind.id,
                effective_from: "2026-01-01".parse().map_err(fail)?,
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
    operation(db, &services, "onedoor-employee@example.test", "people.claims.request.submit", json!({"company_id":company,"claim_type_id":kind.id,"requires_approval":false,"incurred_on":"2026-10-29","amount":"5","currency":"USD","description":"Direct claim proof"})).await?;
    let direct_claim = claims
        .self_requests(db, &staff, company)
        .await
        .map_err(fail)?
        .into_iter()
        .next()
        .ok_or(Error::NotFound)?;
    if direct_claim.status != "approved" || direct_claim.decided_by_name.is_none() {
        return Err(fail("Direct claim recording without rule failed"));
    }
    operation(db, &services, "onedoor-reviewer@example.test", "people.claims.request.submit", json!({"company_id":company,"claim_type_id":kind.id,"requires_approval":false,"incurred_on":"2026-10-29","amount":"8","currency":"USD","description":"Direct self-reimburse proof"})).await?;
    let own_direct = claims
        .self_requests(db, &manager, company)
        .await
        .map_err(fail)?[0]
        .id;
    operation(
        db,
        &services,
        "onedoor-reviewer@example.test",
        "people.claims.request.reimburse",
        json!({"company_id":company,"request_id":own_direct,"payment_reference":"OD-self-paid"}),
    )
    .await?;
    crate::claim_review::publish(
        db,
        &services,
        "onedoor-reviewer@example.test",
        "bilibi-dev",
        company,
    )
    .await?;
    for amount in ["10", "20", "30"] {
        operation(db, &services,"onedoor-employee@example.test","people.claims.request.submit",json!({"company_id":company,"claim_type_id":kind.id,"requires_approval":true,"incurred_on":"2026-10-30","amount":amount,"currency":"USD","description":"One-door proof"})).await?;
    }
    let own = claims
        .self_requests(db, &staff, company)
        .await
        .map_err(fail)?;
    let paid = own[0].id;
    let withdrawn = own[1].id;
    let pending_claim = own[2].id;
    let waiting_claims = services
        .get::<bilibi_agent_api::Registry>("base/agent_api.registry")?
        .read(
            db,
            &manager,
            "people.claims.request.list",
            &json!({"company_id": company, "status": "submitted"}),
        )
        .await
        .map_err(fail)?["result"]
        .clone();
    let claim_approval = waiting_claims
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == paid))
        .map(|r| &r["approval"])
        .ok_or(Error::NotFound)?;
    operation(
        db,
        &services,
        "onedoor-reviewer@example.test",
        "people.claims.request.decide",
        json!({
            "request": claim_approval["request"],
            "stage": claim_approval["stage"],
            "seat": claim_approval["seat"],
            "version": claim_approval["version"],
            "subject_version": claim_approval["subject_version"],
            "routing_version": claim_approval["routing_version"],
            "key": "onedoor-claim-decide",
            "approve": true,
            "reason": "One-door proof",
            "input": {},
        }),
    )
    .await?;
    operation(
        db,
        &services,
        "onedoor-reviewer@example.test",
        "people.claims.request.reimburse",
        json!({"company_id":company,"request_id":paid,"payment_reference":"OD-paid"}),
    )
    .await?;
    operation(
        db,
        &services,
        "onedoor-employee@example.test",
        "people.claims.request.withdraw",
        json!({"company_id":company,"request_id":withdrawn}),
    )
    .await?;
    operation(db, &services,"onedoor-reviewer@example.test","people.claims.request.submit",json!({"company_id":company,"claim_type_id":kind.id,"requires_approval":true,"incurred_on":"2026-10-30","amount":"40","currency":"USD"})).await?;
    let manager_claim = claims
        .self_requests(db, &manager, company)
        .await
        .map_err(fail)?[0]
        .id;
    if !claims
        .requests(db, &staff, company, false, "", None, Some(manager_claim))
        .await
        .map_err(fail)?
        .is_empty()
        || claims
            .requests(db, &staff, company, true, "", None, None)
            .await
            .is_ok()
    {
        return Err(fail("Claims privacy failed"));
    }
    for offset in 0_i64..501 {
        claims
            .submit_request(
                db,
                &staff,
                company,
                &bilibi_people_claims::NewRequest {
                    claim_type_id: kind.id,
                    incurred_on: "2026-10-30".parse().map_err(fail)?,
                    amount: rust_decimal::Decimal::from(1_000 + offset),
                    currency: "USD".into(),
                    description: Some(format!("Claim history {offset}")),
                    receipt_number: None,
                    confirm_duplicate: false,
                },
            )
            .await
            .map_err(fail)?;
    }
    let mine = claims
        .requests(db, &staff, company, false, "", None, None)
        .await
        .map_err(fail)?;
    let team = claims
        .requests(db, &manager, company, true, "", None, None)
        .await
        .map_err(fail)?;
    let employees = claims
        .request_employees(db, &manager, company, "")
        .await
        .map_err(fail)?;
    if mine.len() != 505
        || team.len() != 500
        || team.iter().any(|row| row.request.id == manager_claim)
        || !employees
            .iter()
            .any(|employee| employee.id == manager_employee)
    {
        return Err(fail("Claims history or employee filter window failed"));
    }
    let training =
        services.get::<bilibi_people_training::Training>(bilibi_people_training::SERVICE)?;
    training
        .put_learning_currencies(db, &admin, company, &["USD".into()])
        .await
        .map_err(fail)?;
    training
        .create_budget_policy(
            db,
            &admin,
            company,
            &bilibi_people_training::NewBudgetPolicy {
                currency: "USD".into(),
                effective_from: "2026-01-01".into(),
                effective_to: "2026-12-31".into(),
                amount: "1000".into(),
                reason: "Proof budget".into(),
            },
        )
        .await
        .map_err(fail)?;
    for need in ["Agent learning proof", "Browser learning proof"] {
        operation(db, &services,"onedoor-employee@example.test","people.training.request.create",json!({"company_id":company,"request":{"need":need,"objective":"Learn the workflow","expected_result":"Complete the proof","proposed_on":"2026-11-20","estimated_cost":"10","currency":"USD"}})).await?;
    }
    let requests = training
        .learning_requests(
            db,
            &staff,
            company,
            bilibi_people_training::LearningAudience::SelfService,
        )
        .await
        .map_err(fail)?;
    let learning = requests
        .iter()
        .find(|r| r.need == "Agent learning proof")
        .ok_or(Error::NotFound)?
        .id;
    for (email, key) in [
        ("onedoor-employee@example.test", "submit"),
        ("onedoor-reviewer@example.test", "recommend"),
        ("ai@agent.my", "review"),
        ("ai@agent.my", "approve"),
    ] {
        operation(
            db,
            &services,
            email,
            &format!("people.training.request.{key}"),
            json!({"company_id":company,"request_id":learning,"reason":"One-door agent proof"}),
        )
        .await?;
    }
    if training
        .learning_requests(
            db,
            &staff,
            company,
            bilibi_people_training::LearningAudience::Hr,
        )
        .await
        .is_ok()
    {
        return Err(fail("Learning privacy failed"));
    }
    let leave = services.get::<bilibi_people_leave::Leave>(bilibi_people_leave::SERVICE)?;
    let leave_type = leave
        .create_type(
            db,
            &admin,
            company,
            &bilibi_people_leave::NewLeaveType::new("onedoor", "Proof leave", "day"),
        )
        .await
        .map_err(fail)?;
    // A leave request may start only so far back, so ask for the first Monday,
    // Tuesday and Wednesday a week or more away that share a leave year.
    let today = leave.today(db, &staff, company).await.map_err(fail)?;
    let mut monday = today.checked_add(7.days()).map_err(fail)?;
    loop {
        let end = monday.checked_add(2.days()).map_err(fail)?;
        if monday.weekday().to_monday_one_offset() == 1 && end.year() == monday.year() {
            break;
        }
        monday = monday.tomorrow().map_err(fail)?;
    }
    let tuesday = monday.tomorrow().map_err(fail)?;
    let wednesday = tuesday.tomorrow().map_err(fail)?;
    let (agent_date, browser_date, direct_date) = (
        monday.to_string(),
        tuesday.to_string(),
        wednesday.to_string(),
    );
    leave
        .record_entry(
            db,
            &admin,
            company,
            staff_employee,
            &bilibi_people_leave::NewEntry {
                leave_type_id: leave_type.id,
                entry_type: "opening".into(),
                quantity: rust_decimal::Decimal::from(20),
                occurred_on: monday,
                source: "onedoor-proof".into(),
                entry_key: "staff-opening".into(),
                note: Some("Proof balance".into()),
            },
        )
        .await
        .map_err(fail)?;
    operation(
        db,
        &services,
        "onedoor-employee@example.test",
        "people.leave.request.submit",
        json!({"company_id":company,"leave_type_id":leave_type.id,"starts_on":direct_date,"ends_on":direct_date,"request_key":"direct-leave","reason":"Direct leave proof"}),
    )
    .await?;
    let direct_booked = leave
        .self_requests(db, &staff, company)
        .await
        .map_err(fail)?
        .into_iter()
        .find(|r| r.starts_on == wednesday)
        .ok_or(Error::NotFound)?;
    if direct_booked.status != "booked" || direct_booked.decided_by_name.is_none() {
        return Err(fail("Direct leave booking without rule failed"));
    }
    crate::leave_review::upgrade(db, 1, company).await?;
    for (date, key) in [
        (&agent_date, "agent-leave"),
        (&browser_date, "browser-leave"),
    ] {
        operation(db, &services,"onedoor-employee@example.test","people.leave.request.submit",json!({"company_id":company,"leave_type_id":leave_type.id,"starts_on":date,"ends_on":date,"request_key":key,"reason":"One-door leave proof"})).await?;
    }
    operation(db, &services,"onedoor-employee@example.test","people.leave.request.submit",json!({"company_id":company,"leave_type_id":leave_type.id,"starts_on":agent_date,"ends_on":agent_date,"request_key":"agent-leave","reason":"One-door leave proof"})).await?;
    let requests = leave
        .self_requests(db, &staff, company)
        .await
        .map_err(fail)?;
    let agent_leave = requests
        .iter()
        .find(|r| r.starts_on == monday)
        .ok_or(Error::NotFound)?
        .id;
    let browser_leave = requests
        .iter()
        .find(|r| r.starts_on == tuesday)
        .ok_or(Error::NotFound)?
        .id;
    let replayed = leave
        .submit_request(
            db,
            &staff,
            company,
            &bilibi_people_leave::NewRequest {
                leave_type_id: leave_type.id,
                starts_on: monday,
                ends_on: monday,
                day_part: "full".into(),
                hours: None,
                reason: Some("One-door leave proof".into()),
                request_key: "agent-leave".into(),
            },
        )
        .await
        .map_err(fail)?;
    if replayed.id != agent_leave {
        return Err(fail("Leave request replay failed"));
    }
    let waiting = services
        .get::<bilibi_agent_api::Registry>("base/agent_api.registry")?
        .read(
            db,
            &manager,
            "people.leave.request.list",
            &json!({"company_id": company}),
        )
        .await
        .map_err(fail)?["result"]
        .clone();
    let approval = waiting
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == agent_leave))
        .map(|r| &r["approval"])
        .ok_or(Error::NotFound)?;
    operation(
        db,
        &services,
        "onedoor-reviewer@example.test",
        "people.leave.request.decide",
        json!({
            "request": approval["request"],
            "stage": approval["stage"],
            "seat": approval["seat"],
            "version": approval["version"],
            "subject_version": approval["subject_version"],
            "routing_version": approval["routing_version"],
            "key": "onedoor-leave-decide",
            "approve": true,
            "reason": "One-door proof",
            "input": {},
        }),
    )
    .await?;
    if leave
        .request(db, &manager, company, agent_leave)
        .await
        .is_ok()
        || leave
            .request(db, &staff, company, agent_leave)
            .await
            .map_err(fail)?
            .request
            .status
            != "approved"
        || leave
            .request(db, &manager, company, browser_leave)
            .await
            .map_err(fail)?
            .request
            .status
            != "pending"
    {
        return Err(fail("Leave owner or pending-reviewer visibility failed"));
    }
    operation(
        db,
        &services,
        "onedoor-employee@example.test",
        "people.leave.request.cancel",
        json!({"company_id":company,"request_id":agent_leave}),
    )
    .await?;
    if leave
        .request(db, &staff, company, agent_leave)
        .await
        .map_err(fail)?
        .request
        .status
        != "cancelled"
        || leave
            .request(db, &manager, company, agent_leave)
            .await
            .is_ok()
    {
        return Err(fail("Leave decided history privacy failed"));
    }
    println!(
        "One-door proof ready: {}",
        json!({"company":company,"staff":staff_id,"reviewer":manager_id,"pending_claim":pending_claim,"claim_of_reviewer":manager_claim,"learning_request":learning,"pending_leave":browser_leave})
    );
    Ok(())
}
walkthrough_command!("one-door", |url, _argument| async move { run(url).await });
