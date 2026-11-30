//! PG2 disposable page proof. Business records and grants use their owners.
use bilibi_affiliation::{AffiliationInput, AffiliationService, EffectiveDates, OrganisationId};
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_performance as pm;
use bilibi_people_progression as pg;
use bilibi_people_skills as sk;
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_tenancy::Authentication;
use bilibi_user::UserService;
use std::sync::Arc;

pub async fn run(url: &str, command: &str) -> Result<()> {
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    services.provide(
        "bootstrap.independent",
        std::sync::Arc::new(pool.independent()),
    )?;
    services.provide(
        "bootstrap.background",
        std::sync::Arc::new(pool.background()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }
    let client = db.get().await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let admin = auth
        .authenticate(&**client, 1, 4, "walkthrough".into())
        .await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    match command {
        "prepare" => {
            // Viewer has an own-company affiliation but no People employment.
            // This keeps read-only history and missing-employment proofs separate.
            let persons = services.get::<PersonService>(bilibi_person::SERVICE)?;
            let person = persons
                .create(
                    db,
                    &admin,
                    &PersonInput {
                        name: "PG2 policy reader".into(),
                        kind: PersonKind::Human,
                        email: None,
                        phone: None,
                    },
                )
                .await
                .map_err(|_| Error::Internal)?;
            let affiliations = services.get::<AffiliationService>(bilibi_affiliation::SERVICE)?;
            let affiliation = affiliations
                .create(
                    db,
                    &admin,
                    &AffiliationInput {
                        person_id: person.id,
                        organisation_id: OrganisationId::new(1).map_err(|_| Error::Invalid)?,
                        title: None,
                        work_email: None,
                        work_phone: None,
                        dates: EffectiveDates::new(None, None).map_err(|_| Error::Invalid)?,
                    },
                )
                .await?;
            crate::give_staff_desk(
                db,
                services.get::<UserService>("core/user.accounts")?.as_ref(),
                &admin,
                2,
                affiliation.affiliation.person_id,
                affiliation.affiliation.organisation_id,
            )
            .await
            .map_err(|_| Error::Internal)?;
            for cap in [
                pg::POLICY_VIEW,
                pg::POLICY_MANAGE,
                pg::SELF_VIEW,
                pm::SELF_VIEW,
                sk::SELF_VIEW,
            ] {
                grants
                    .set_direct(
                        db,
                        &admin,
                        1,
                        cap,
                        Some(bilibi_authz::grants::Direct::Allow(
                            bilibi_authz::Reach::All,
                        )),
                    )
                    .await?;
            }
            for cap in [pg::SELF_VIEW, pm::SELF_VIEW, sk::SELF_VIEW] {
                grants
                    .set_direct(
                        db,
                        &admin,
                        3,
                        cap,
                        Some(bilibi_authz::grants::Direct::Allow(
                            bilibi_authz::Reach::All,
                        )),
                    )
                    .await?;
            }
            grants
                .set_direct(
                    db,
                    &admin,
                    2,
                    pg::POLICY_VIEW,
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
                    pg::POLICY_MANAGE,
                    Some(bilibi_authz::grants::Direct::Deny),
                )
                .await?;
            println!(
                "PG2 prepared: manager can draft and publish, viewer has read-only history, staff can read both standing sections; no progression policies yet."
            );
        }
        "revoke-manage" | "restore-manage" => {
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    pg::POLICY_MANAGE,
                    Some(if command == "restore-manage" {
                        bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
                    } else {
                        bilibi_authz::grants::Direct::Deny
                    }),
                )
                .await?;
            println!("PG2 manager policy management: {command}");
        }
        "both" | "performance-only" | "progression-only" | "neither" => {
            grants
                .set_direct(
                    db,
                    &admin,
                    3,
                    pg::SELF_VIEW,
                    Some(if matches!(command, "both" | "progression-only") {
                        bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
                    } else {
                        bilibi_authz::grants::Direct::Deny
                    }),
                )
                .await?;
            grants
                .set_direct(
                    db,
                    &admin,
                    3,
                    pm::SELF_VIEW,
                    Some(if matches!(command, "both" | "performance-only") {
                        bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
                    } else {
                        bilibi_authz::grants::Direct::Deny
                    }),
                )
                .await?;
            println!("PG2 staff standing permissions: {command}");
        }
        "deny-evidence" | "restore-evidence" => {
            grants
                .set_direct(
                    db,
                    &admin,
                    3,
                    sk::SELF_VIEW,
                    Some(if command == "restore-evidence" {
                        bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All)
                    } else {
                        bilibi_authz::grants::Direct::Deny
                    }),
                )
                .await?;
            println!("PG2 staff competency evidence permission: {command}");
        }
        "unlinked" => {
            for cap in [pg::SELF_VIEW, pm::SELF_VIEW] {
                grants
                    .set_direct(
                        db,
                        &admin,
                        2,
                        cap,
                        Some(bilibi_authz::grants::Direct::Allow(
                            bilibi_authz::Reach::All,
                        )),
                    )
                    .await?;
            }
            println!("PG2 viewer can open standing but has no employment.");
        }
        "history" => {
            let manager = auth
                .authenticate(&**client, 1, 1, "walkthrough".into())
                .await?;
            let progression = services.get::<pg::Progression>(pg::SERVICE)?;
            for version in 1..=26 {
                progression
                    .draft(
                        db,
                        &manager,
                        1,
                        &pg::DraftInput {
                            code: "pg2_history".into(),
                            version,
                            name: format!("PG2 history version {version}"),
                            effective_from: "2020-01-01".into(),
                            profile: None,
                            performance: Some(pg::PerformanceRule {
                                periods: vec![pg::Period {
                                    start: "2020-01-01".into(),
                                    end: "2020-01-31".into(),
                                }],
                                accepted_outcomes: vec!["Corrected outcome".into()],
                                missing_evidence: pg::MissingEvidence::Unknown,
                            }),
                        },
                    )
                    .await
                    .map_err(|_| Error::Internal)?;
            }
            println!("PG2 recorded 26 history drafts through Progression for pagination proof.");
        }
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

walkthrough_command!("progression-pages", |url, argument| async move {
    run(url, argument.unwrap_or("prepare")).await
});
