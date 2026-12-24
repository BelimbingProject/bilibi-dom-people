//! PW2 running-system proofs through Workforce, Base Ports and live page events.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_workforce::{
    EmploymentChange, NewEmployment, Workforce, DIRECTORY_PORT, EMPLOYMENT_VIEW, SETTINGS_MANAGE,
};
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::{json, Value};
use std::{collections::HashMap, ops::Deref, sync::Arc};

struct Session {
    scope: Scope,
    token: String,
}
impl Deref for Session {
    type Target = Scope;
    fn deref(&self) -> &Self::Target {
        &self.scope
    }
}
async fn sign_in(
    db: &mut bilibi_database::Db,
    services: &Services,
    email: &str,
) -> Result<Session> {
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|_| Error::Invalid)?;
    let conn = db.get().await?;
    let scope = users.sessions.check(&**conn, &login.token).await?;
    Ok(Session {
        scope,
        token: login.token,
    })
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
async fn event(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    actor: &Session,
    payload: Value,
) -> Result<LiveBody> {
    state
        .update(LiveRequest {
            db,
            scope: &actor.scope,
            credential: &actor.token,
            input: LiveInput::Event(&payload),
        })
        .await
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
        // account with a desk: the administrator and the viewer at Company
        // 001, the manager also where it switches and archives below.
        let binder = crate::seat_administrator(db, &services, &c).await?;
        crate::seat_account(db, &services, &c, &binder, 2, "PW2 viewer", 1, "PW2").await?;
        let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
        for company in [2, 3, 4] {
            users
                .set_desk(db, &binder, company, crate::MANAGER_PERSON, true)
                .await?;
        }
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
    let third = saved(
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

    let pages = services.get::<PageService<Scope, Error>>("people/workforce.pages")?;
    let empty = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "settings",
            scope: Some(&manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let body = event(db, &mut *state, &manager, json!({"type":"save_statuses"})).await?;
    prove(
        body.html.contains("Choose at least one employee status."),
        "empty selection is a recoverable refusal",
    )?;
    let body = event(
        db,
        &mut *state,
        &manager,
        json!({"type":"save_statuses","company_id":"2","statuses[active]":"true"}),
    )
    .await?;
    prove(
        body.html.contains("Working statuses saved.")
            && body.html.contains("workforce-employment-counts")
            && body.html.contains("Terminated")
            && body.query.get("company_id").is_some_and(|id| id == "1"),
        "status save and counts table retain server-owned company selection",
    )?;
    let body = event(
        db,
        &mut *state,
        &manager,
        json!({"type":"counts_grid","op":"zoom_preset","preset":"compact"}),
    )
    .await?;
    prove(
        body.html.contains("Working statuses saved."),
        "table events retain success flash",
    )?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            SETTINGS_MANAGE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let body = event(
        db,
        &mut *state,
        &manager,
        json!({"type":"save_statuses","statuses[terminated]":"true"}),
    )
    .await?;
    prove(
        body.html.contains("Working statuses could not be saved.")
            && saved(workforce.working_statuses(&**c, &admin, 1).await)?.value
                == Some(vec!["active".into()]),
        "revoked settings grant refuses the next live event",
    )?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            SETTINGS_MANAGE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    saved(
        workforce
            .put_working_statuses(db, &admin, 1, &["probation".into(), "active".into()])
            .await,
    )?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            SETTINGS_MANAGE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            bilibi_company::TENANT_WIDE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    // The viewer can save settings but has no grant for private employment counts.
    let body = pages
        .0
        .render(PageRequest {
            db,
            operation: "settings",
            scope: Some(&viewer),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?;
    prove(
        !body.html.contains("workforce-employment-counts")
            && body.html.contains("workforce-settings-form"),
        "employment counts require their own read grant",
    )?;
    event(
        db,
        &mut *state,
        &manager,
        json!({"type":"select_company","company_id":"3"}),
    )
    .await?;
    saved(
        services
            .get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?
            .archive_company(db, &admin, 3, Some("PW2 archive refusal proof"))
            .await,
    )?;
    let archived = event(
        db,
        &mut *state,
        &manager,
        json!({"type":"save_statuses","statuses[active]":"true"}),
    )
    .await?;
    prove(
        archived
            .html
            .contains("Working statuses could not be saved.")
            && !archived.html.contains("workforce-settings-form"),
        "a company archived after selection refuses the next save",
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
    // More concurrent renders than the pool can serve at once must finish:
    // an access-check rental cannot be held while the facade rents another.
    let mut loads = tokio::task::JoinSet::new();
    for _ in 0..40 {
        let pages = pages.clone();
        let scope = manager.clone();
        let mut work = pool.open();
        loads.spawn(async move {
            let empty = HashMap::new();
            pages
                .0
                .render(PageRequest {
                    db: &mut work,
                    operation: "settings",
                    scope: Some(&scope),
                    path: &empty,
                    query: &empty,
                    body: &[],
                    framed: false,
                })
                .await
                .map(|body| body.html.contains("workforce-settings-form"))
                .unwrap_or(false)
        });
    }
    let concurrent = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut completed = 0;
        while let Some(result) = loads.join_next().await {
            if result.unwrap_or(false) {
                completed += 1;
            }
        }
        completed == 40
    })
    .await
    .unwrap_or(false);
    loads.abort_all();
    prove(
        concurrent,
        "40 parallel settings renders complete within the pool limit",
    )?;
    let _ = third;
    println!("PW2 browser fixture ready: admin@example.test, manager@example.test and viewer@example.test; password bilibi-dev.");
    Ok(())
}

walkthrough_command!("workforce-settings", |url, argument| async move {
    run(url, argument.unwrap_or("setup")).await
});
