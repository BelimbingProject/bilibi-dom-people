//! PW2 running-system proofs through Workforce and Base Ports.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_workforce::{
    EmploymentChange, NewEmployment, Workforce, DIRECTORY_PORT, EMPLOYMENT_VIEW, SETTINGS_MANAGE,
};
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::Scope;
use serde_json::json;
use std::sync::Arc;

async fn sign_in(db: &mut bilibi_database::Db, services: &Services, email: &str) -> Result<Scope> {
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|_| Error::Invalid)?;
    let conn = db.get().await?;
    users.sessions.check(&**conn, &login.token).await
}

fn prove(ok: bool, label: &str) -> Result<()> {
    if !ok {
        eprintln!("PW2 FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("PW2 proved: {label}");
    Ok(())
}
fn saved<T, E: std::fmt::Display>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|e| {
        eprintln!("PW2 unexpected refusal: {e}");
        Error::Internal
    })
}

pub(super) async fn run(url: &str, action: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    if action == "setup" {
        bilibi_database::migrate(db, &modules).await?;
        bilibi_walkthrough_fixture::install(db).await?;
    }
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let c = bilibi_walkthrough_fixture::checking().await?;
    if action == "setup" {
        // The directory port and the company chooser answer only for an
        // account with a desk: the viewer at Company 001, the administrator
        // also at Company 002 where it employs someone, and the manager also
        // where it switches and archives below.
        let binder = crate::seat_administrator(db, &services, &c).await?;
        crate::seat_account(db, &services, &c, &binder, 2, "PW2 viewer", 1, "PW2").await?;
        let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
        for company in [2, 3, 4] {
            users
                .set_desk(db, &binder, company, crate::MANAGER, true)
                .await?;
        }
        users
            .set_desk(db, &binder, crate::OTHER_COMPANY, crate::ADMIN, true)
            .await?;
    }
    let admin = sign_in(db, &services, "admin@example.test").await?;
    let manager = sign_in(db, &services, "manager@example.test").await?;
    let viewer = sign_in(db, &services, "viewer@example.test").await?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    match action {
        "revoke" | "restore" => {
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    SETTINGS_MANAGE,
                    Some(if action == "restore" {
                        bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
                    } else {
                        bilibi_authz::grants::Direct::Deny
                    }),
                )
                .await?;
            println!("PW2 changed manager settings grant: {action}");
            return Ok(());
        }
        "archive" => {
            saved(
                services
                    .get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?
                    .archive_company(db, &admin, 4, Some("PW2 mounted-page proof"))
                    .await,
            )?;
            println!("PW2 archived company 4 through Core");
            return Ok(());
        }
        "setup" => (),
        _ => return Err(Error::Invalid),
    }
    for key in [
        SETTINGS_MANAGE,
        EMPLOYMENT_VIEW,
        bilibi_company::TENANT_WIDE,
        bilibi_affiliation::contributions::LIST,
    ] {
        grants
            .set_direct(
                db,
                &admin,
                1,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let first = saved(
        workforce
            .create_employment(
                db,
                &admin,
                1,
                &NewEmployment::new(1, 1, "PW2-001", "fixture_type", "active"),
            )
            .await,
    )?;
    let people = services.get::<bilibi_person::PersonService>(bilibi_person::SERVICE)?;
    let affiliations =
        services.get::<bilibi_affiliation::AffiliationService>(bilibi_affiliation::SERVICE)?;
    let mut employees = Vec::new();
    for n in 2..=3 {
        let person = saved(
            people
                .create(
                    db,
                    &admin,
                    &bilibi_person::PersonInput {
                        name: format!("PW2 employee {n}"),
                        kind: bilibi_person::PersonKind::Human,
                        email: None,
                        phone: None,
                    },
                )
                .await,
        )?;
        let affiliation = affiliations
            .create(
                db,
                &admin,
                &bilibi_affiliation::AffiliationInput {
                    person_id: person.id,
                    organisation_id: bilibi_party_ids::OrganisationId::new(1)
                        .map_err(|_| Error::Invalid)?,
                    title: None,
                    work_email: Some(format!("pw2-{n}@example.test")),
                    work_phone: None,
                    dates: bilibi_affiliation::EffectiveDates::new(None, None)
                        .map_err(|_| Error::Invalid)?,
                },
            )
            .await?;
        employees.push((person.id.get(), affiliation.id.get()));
    }
    let second = saved(
        workforce
            .create_employment(
                db,
                &admin,
                1,
                &NewEmployment {
                    supervisor_employment_id: Some(first.id),
                    ..NewEmployment::new(
                        employees[0].0,
                        employees[0].1,
                        "PW2-002",
                        "fixture_type",
                        "probation",
                    )
                },
            )
            .await,
    )?;
    saved(
        workforce
            .create_employment(
                db,
                &admin,
                2,
                &NewEmployment::new(2, 2, "PW2-OTHER", "fixture_type", "active"),
            )
            .await,
    )?;
    let ports = services.get::<Ports>(bilibi_ports::SERVICE)?;
    let company = ports
        .call_json(
            &**c,
            &manager,
            DIRECTORY_PORT,
            json!({"read":"company","company_id":1}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    prove(
        company["value"]["platform_company_id"] == 1
            && company["value"]["workforce_company_id"] == 1,
        "company identity keeps both axes",
    )?;
    let start = json!({"read":"employees","company_id":1,"page_size":1,"cursor":null});
    let page = ports
        .call_json(&**c, &manager, DIRECTORY_PORT, start.clone())
        .await
        .map_err(|_| Error::Internal)?;
    prove(
        page["snapshot"] == true
            && page["employees"].as_array().is_some_and(|r| r.len() == 1)
            && page["next_cursor"].is_string(),
        "one-row SQL page has a continuation and snapshot marker",
    )?;
    let cursor = page["next_cursor"].clone();
    saved(
        workforce
            .create_employment(
                db,
                &admin,
                1,
                &NewEmployment::new(
                    employees[1].0,
                    employees[1].1,
                    "PW2-003",
                    "fixture_type",
                    "active",
                ),
            )
            .await,
    )?;
    saved(
        workforce
            .update_employment(
                db,
                &admin,
                1,
                first.id,
                &EmploymentChange {
                    employee_number: Some("PW2-ZZZ".into()),
                    ..EmploymentChange::at(first.version)
                },
            )
            .await,
    )?;
    let next = ports
        .call_json(
            &**c,
            &manager,
            DIRECTORY_PORT,
            json!({"read":"employees","company_id":1,"page_size":1,"cursor":cursor}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    prove(next["watermark"] == page["watermark"] && next["high_water_id"] == page["high_water_id"] && next["next_cursor"].is_null()
        && next["employees"][0]["reference"]["stable_id"].as_str().and_then(|s| s.parse::<i64>().ok()) == Some(second.id)
        && next["employees"][0]["supervisor_reference"]["stable_id"].as_str().and_then(|s| s.parse::<i64>().ok()) == Some(first.id), "renumbering and new rows cannot move the immutable keyset; watermark and supervisor survive")?;
    prove(
        next["employees"][0]["email"] == "pw2-2@example.test",
        "Core supplies the work email",
    )?;
    // Change a Core contact on the caller's audited transaction, then roll it
    // back. The port must see the pending owner write without another rental.
    let mutations = services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
    let contact_client = db.get_mut().await?;
    let mut contact_tx = mutations
        .begin(
            contact_client,
            admin.mutation_context("people.workforce.directory_visibility_proof"),
        )
        .await?;
    let affiliation_id =
        bilibi_party_ids::AffiliationId::new(second.affiliation_id).map_err(|_| Error::Invalid)?;
    let affiliation =
        bilibi_affiliation::identity::read(contact_tx.sql(), &admin, affiliation_id).await?;
    let mut contact = affiliation.affiliation;
    contact.work_email = Some("pw2-pending@example.test".into());
    bilibi_affiliation::identity::update(
        &mut contact_tx,
        &admin,
        affiliation_id,
        &bilibi_affiliation::Update {
            version: affiliation.version,
            affiliation: contact,
        },
    )
    .await?;
    let pending = ports
        .call_json(
            &contact_tx,
            &admin,
            DIRECTORY_PORT,
            json!({"read":"employees","company_id":1}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    prove(
        pending["employees"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["email"] == "pw2-pending@example.test")
        }),
        "port sees pending Core contact changes on the caller's transaction",
    )?;
    contact_tx.rollback().await?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            bilibi_affiliation::contributions::LIST,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let hidden = ports
        .call_json(
            &**c,
            &viewer,
            DIRECTORY_PORT,
            json!({"read":"employees","company_id":1}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    prove(
        hidden["employees"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|r| r["email"].is_null())),
        "Core contact permissions are preserved",
    )?;
    for bad in [
        json!({"read":"employees","company_id":1,"page_size":0}),
        json!({"read":"employees","company_id":1,"page_size":1001}),
        json!({"read":"employees","company_id":1,"page_size":2,"cursor":cursor}),
        json!({"read":"employees","company_id":2,"page_size":1,"cursor":cursor}),
        json!({"read":"employees","company_id":1,"cursor":"broken"}),
        json!({"read":"company","company_id":1,"actor_id":4}),
    ] {
        prove(
            matches!(
                ports.call_json(&**c, &manager, DIRECTORY_PORT, bad).await,
                Err(PortError::Refused(Error::Invalid))
            ),
            "malformed requests and mismatched scans refuse",
        )?;
    }
    prove(
        ports
            .call_json(
                &**c,
                &manager,
                DIRECTORY_PORT,
                json!({"read":"company","company_id":100}),
            )
            .await
            .is_err(),
        "another tenant's company refuses",
    )?;
    saved(
        workforce
            .put_working_statuses(db, &admin, 1, &["active".into()])
            .await,
    )?;
    prove(
        ports
            .call_json(
                &**c,
                &manager,
                DIRECTORY_PORT,
                json!({"read":"employees","company_id":1,"page_size":1,"cursor":cursor}),
            )
            .await
            .is_err(),
        "changed working statuses invalidate an unfinished scan",
    )?;
    saved(
        workforce
            .put_working_statuses(db, &admin, 1, &["probation".into(), "active".into()])
            .await,
    )?;
    let org = services
        .get::<bilibi_people_organisation::Organisation>(bilibi_people_organisation::SERVICE)?;
    for code in ["pw2-position-one", "pw2-position-two"] {
        saved(
            org.create_position(
                db,
                &admin,
                1,
                &bilibi_people_organisation::NewPosition::new(code),
            )
            .await,
        )?;
    }
    let positions = ports
        .call_json(
            &**c,
            &manager,
            DIRECTORY_PORT,
            json!({"read":"positions","company_id":1,"as_of":"2026-10-24","page_size":1}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    let continued = ports.call_json(&**c, &manager, DIRECTORY_PORT, json!({"read":"positions","company_id":1,"as_of":"2026-10-24","page_size":1,"cursor":positions["next_cursor"]})).await.map_err(|_| Error::Internal)?;
    prove(
        positions["positions"]
            .as_array()
            .is_some_and(|r| r.len() == 1)
            && continued["positions"]
                .as_array()
                .is_some_and(|r| r.len() == 1)
            && continued["next_cursor"].is_null()
            && positions["watermark"] == continued["watermark"],
        "Organisation pages pass through with one observation watermark",
    )?;
    saved(
        services
            .get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?
            .archive_company(db, &admin, 3, Some("PW2 archive refusal proof"))
            .await,
    )?;
    prove(
        matches!(
            ports
                .call_json(
                    &**c,
                    &manager,
                    DIRECTORY_PORT,
                    json!({"read":"company","company_id":3})
                )
                .await,
            Err(PortError::Refused(Error::NotFound))
        ),
        "directory refuses an archived company",
    )?;
    println!("PW2 directory proof complete.");
    Ok(())
}

walkthrough_command!("workforce-settings", |url, argument| async move {
    run(url, argument.unwrap_or("setup")).await
});
