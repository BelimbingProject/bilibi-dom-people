//! PT6 running-system proof: real page mounts, facade writes and current grants.
use crate::{ADMIN, COMPANY, MANAGER, TENANT, VIEWER};
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_training::{
    NewCourse, NewEvent, NewSession, Training, COURSES_MANAGE, COURSES_VIEW, SESSIONS_VIEW,
};
use bilibi_tenancy::{Authentication, Scope};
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

async fn send(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    actor: &Session,
    event: Value,
) -> Result<LiveBody> {
    state
        .update(LiveRequest {
            db,
            scope: &actor.scope,
            credential: &actor.token,
            input: LiveInput::Event(&event),
        })
        .await
}
fn prove(condition: bool, description: &str) -> Result<()> {
    if !condition {
        eprintln!("PT6 proof failed: {description}");
        return Err(Error::Internal);
    }
    println!("PT6 proved: {description}");
    Ok(())
}
pub(crate) async fn run(
    db: &mut bilibi_database::Db,
    services: &Services,
    admin: &Scope,
    _manager: &Scope,
) -> Result<()> {
    let manager = &sign_in(db, services, "manager@example.test").await?;
    let training = services.get::<Training>(bilibi_people_training::SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("people/training.catalog_pages")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    let viewer = &crate::seat_account(
        db,
        services,
        &client,
        admin,
        VIEWER,
        "PT6 catalog reader",
        COMPANY,
        "walkthrough",
    )
    .await?;
    for cap in [COURSES_VIEW, SESSIONS_VIEW] {
        grants
            .set_direct(
                db,
                admin,
                VIEWER,
                cap,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let path = HashMap::new();
    let query = HashMap::from([("company_id".into(), COMPANY.to_string())]);
    macro_rules! request {
        ($operation:literal, $scope:expr, $query:expr) => {
            PageRequest {
                db,
                operation: $operation,
                scope: Some($scope),
                path: &path,
                query: $query,
                body: &[],
                framed: false,
            }
        };
    }
    let mut courses = pages
        .0
        .mount(request!("courses", manager, &query))
        .await?
        .ok_or(Error::Internal)?;
    send(db, &mut *courses, manager, json!({"type":"open_course"})).await?;
    let invalid = send(
        db,
        &mut *courses,
        manager,
        json!({"type":"create_course","course[code]":"invalid code","course[name]":""}),
    )
    .await?;
    prove(
        invalid.html.contains("catalog-errors") && invalid.html.contains("course-modal"),
        "invalid course keeps dialog and field summary",
    )?;
    let description = "Detailed description ".repeat(100);
    let added=send(db, &mut *courses, manager, json!({"type":"create_course","course[code]":"pt6-page-course","course[name]":"Page catalog proof","course[description]":description})).await?;
    prove(
        added.html.contains("Course added."),
        "course dialog creates through facade",
    )?;
    let course = training
        .courses(db, manager, COMPANY)
        .await
        .map_err(|_| Error::Internal)?
        .into_iter()
        .find(|c| c.code == "pt6-page-course")
        .ok_or(Error::Internal)?;
    prove(
        course.description.as_deref() == Some(description.as_str()),
        "description longer than 1 KiB is preserved",
    )?;
    let old_version = course.edit_version();
    let saved=send(db, &mut *courses, manager, json!({"type":"save_course_field","id":course.id.to_string(),"field":"name","value":"Renamed page course","version":old_version})).await?;
    prove(
        saved.html.contains("Saved"),
        "inline name commits with field outcome",
    )?;
    let stale=send(db, &mut *courses, manager, json!({"type":"save_course_field","id":course.id.to_string(),"field":"name","value":"Stale draft","version":old_version})).await?;
    prove(
        stale
            .html
            .contains("Someone else changed this. Reload and try again."),
        "stale inline draft is refused under the course lock",
    )?;
    let changed = send(
        db,
        &mut *courses,
        manager,
        json!({"type":"set_active","value":format!("{}:false",course.id)}),
    )
    .await?;
    prove(
        changed.html.contains("Course updated.")
            && training
                .courses(db, manager, COMPANY)
                .await
                .map_err(|_| Error::Internal)?
                .iter()
                .find(|c| c.id == course.id)
                .is_some_and(|c| !c.active),
        "course deactivation follows Bilimbi's one-click workflow",
    )?;
    send(
        db,
        &mut *courses,
        manager,
        json!({"type":"set_active","value":format!("{}:false",course.id)}),
    )
    .await?;
    prove(
        training
            .courses(db, manager, COMPANY)
            .await
            .map_err(|_| Error::Internal)?
            .iter()
            .find(|c| c.id == course.id)
            .is_some_and(|c| !c.active),
        "repeated intent retains its requested status",
    )?;
    send(
        db,
        &mut *courses,
        manager,
        json!({"type":"set_active","value":format!("{}:true",course.id)}),
    )
    .await?;
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            COURSES_MANAGE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let refused = send(
        db,
        &mut *courses,
        manager,
        json!({"type":"create_course","course[code]":"revoked","course[name]":"Revoked"}),
    )
    .await?;
    let not_written = training
        .courses(db, manager, COMPANY)
        .await
        .map_err(|_| Error::Internal)?
        .iter()
        .all(|c| c.code != "revoked");
    prove(
        refused
            .html
            .contains("You do not have permission to change this company")
            && refused.html.contains("Read-only access")
            && not_written,
        "revoked grant refuses the next event and keeps the live page",
    )?;
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            COURSES_MANAGE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    for n in 0..28 {
        training
            .create_course(
                db,
                manager,
                COMPANY,
                &NewCourse {
                    code: format!("pt6-page-{n:02}"),
                    name: format!("Page proof {n:02}"),
                    description: None,
                },
            )
            .await
            .map_err(|_| Error::Internal)?;
    }
    let second = send(
        db,
        &mut *courses,
        manager,
        json!({"type":"page","page":"2"}),
    )
    .await?;
    prove(
        second.query.get("page").map(String::as_str) == Some("2"),
        "course pagination round-trips in the URL",
    )?;
    let readonly = pages.0.render(request!("courses", viewer, &query)).await?;
    prove(
        readonly.html.contains("Read-only access")
            && !readonly.html.contains("data-event=\"open_course\""),
        "reader sees catalog with withheld controls",
    )?;
    let event = training
        .create_event(
            db,
            manager,
            COMPANY,
            &NewEvent {
                course_id: course.id,
                name: "Calendar page proof".into(),
                capacity: 8,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let zone = training
        .company_zone(db, manager, COMPANY)
        .await
        .map_err(|_| Error::Internal)?;
    let month = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::get(&zone).map_err(|_| Error::Invalid)?)
        .date()
        .first_of_month();
    training
        .create_session(
            db,
            manager,
            COMPANY,
            &NewSession {
                event_id: event.id,
                name: "Midnight boundary proof".into(),
                capacity: 8,
                time_zone: zone,
                starts_local: format!("{month}T23:00"),
                ends_local: format!(
                    "{}T00:00",
                    month
                        .checked_add(jiff::Span::new().days(1))
                        .map_err(|_| Error::Invalid)?
                ),
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let calendar_query = HashMap::from([
        ("company_id".into(), COMPANY.to_string()),
        ("date".into(), month.to_string()),
        ("view".into(), "calendar".into()),
    ]);
    let mut sessions = pages
        .0
        .mount(request!("sessions", manager, &calendar_query))
        .await?
        .ok_or(Error::Internal)?;
    let calendar = sessions
        .update(LiveRequest {
            db,
            scope: &manager.scope,
            credential: &manager.token,
            input: LiveInput::Refresh,
        })
        .await?;
    prove(
        calendar.html.matches("Midnight boundary proof").count() == 1,
        "exclusive midnight end appears on exactly one calendar day",
    )?;
    prove(
        calendar.query.get("view").map(String::as_str) == Some("calendar")
            && calendar.query.get("date") == Some(&month.to_string()),
        "calendar month and mode survive canonical URL state",
    )?;
    send(db, &mut *sessions, manager, json!({"type":"open_session"})).await?;
    let excessive=send(db, &mut *sessions, manager, json!({"type":"create_session","entry[event_id]":event.id.to_string(),"entry[name]":"Too many","entry[capacity]":"9","entry[time_zone]":"UTC","entry[starts_local]":format!("{month}T10:00"),"entry[ends_local]":format!("{month}T11:00")})).await?;
    prove(
        excessive
            .html
            .contains("Session capacity cannot exceed event capacity.")
            && excessive.html.contains("session-modal"),
        "capacity refusal preserves session dialog",
    )?;
    println!(
        "PT6 browser ready: manager can edit catalog and schedule; viewer can read both pages."
    );
    Ok(())
}

/// Run only the Training catalog and its pages on a disposable database.
/// Other slices' date-sensitive proofs must not gate a catalog page check.
async fn standalone(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }
    services
        .get::<Grants>("base/authz.grants")?
        .reconcile(db)
        .await?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let admin = auth
        .authenticate(&**client, TENANT, ADMIN, "walkthrough".into())
        .await?;
    let manager = auth
        .authenticate(&**client, TENANT, MANAGER, "walkthrough".into())
        .await?;
    let viewer = auth
        .authenticate(&**client, TENANT, VIEWER, "walkthrough".into())
        .await?;
    crate::training::run(db, &services, &client, &admin, &manager, &viewer).await?;
    run(db, &services, &admin, &manager).await
}

walkthrough_step!(
    "training_catalog_pages",
    after = ["training_evaluation"],
    |ctx| async move {
        // PT6: catalog page events and browser records, after other slices' grant proofs.
        crate::training_catalog_pages::run(&mut ctx.db, &ctx.services, &ctx.admin, &ctx.manager)
            .await?;
        Ok(())
    }
);

walkthrough_command!("training-catalog-pages", |url, _argument| async move {
    standalone(url).await
});
