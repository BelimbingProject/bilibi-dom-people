//! PA5: disposable records for roster publication and adjustment decisions.
use super::*;
use bilibi_people_attendance::{
    Attendance, EventType, NewAdjustment, NewShiftTemplate, RosterValue, RuleChanges,
    ADJUSTMENTS_APPROVE, APPROVAL_MANAGE, ROSTER_MANAGE, RULES_MANAGE, SELF_VIEW,
};
fn failed(error: impl Display) -> Error {
    eprintln!("PA5 fixture: {error}");
    Error::Internal
}
pub(super) async fn run(url: &str) -> Result<()> {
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
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    // Use the installed services once: agent bindings refuse a second bootstrap.
    // Production seeds store the Dev role needed for this HTTP-only proof.
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let c = bilibi_walkthrough_fixture::checking().await?;
    // The administrator employs people at both companies, so it needs a desk
    // at each.
    let admin = crate::seat_administrator(db, &services, &c).await?;
    services
        .get::<UserService>("core/user.accounts")?
        .set_desk(db, &admin, OTHER_COMPANY, ADMIN, true)
        .await?;
    for key in [
        APPROVAL_MANAGE,
        ROSTER_MANAGE,
        bilibi_people_workforce::COMPANY_WIDE,
        ADJUSTMENTS_APPROVE,
        RULES_MANAGE,
        SELF_VIEW,
        "workflow.approvals.view",
    ] {
        grants
            .set_direct(
                db,
                &admin,
                MANAGER,
                key,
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
            STAFF,
            SELF_VIEW,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    let workforce = services.get::<Workforce>(SERVICE)?;
    let manager_employee = workforce
        .create_employment(
            db,
            &admin,
            COMPANY,
            &NewEmployment::new(
                MANAGER_PERSON,
                MANAGER_AFFILIATION,
                "PA5-001",
                "employment",
                "active",
            ),
        )
        .await
        .map_err(failed)?;
    workforce
        .create_employment(
            db,
            &admin,
            OTHER_COMPANY,
            &NewEmployment::new(
                CONTRACTOR_PERSON,
                CONTRACTOR_AFFILIATION,
                "PA5-003",
                "employment",
                "active",
            ),
        )
        .await
        .map_err(failed)?;
    let person = services
        .get::<PersonService>(bilibi_person::SERVICE)?
        .create(
            db,
            &admin,
            &PersonInput {
                name: "PA5 Staff".into(),
                kind: PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(failed)?;
    let affiliation = services
        .get::<AffiliationService>(bilibi_affiliation::SERVICE)?
        .create(
            db,
            &admin,
            &AffiliationInput {
                person_id: person.id,
                organisation_id: OrganisationId::new(COMPANY).map_err(|_| Error::Invalid)?,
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
        STAFF,
        affiliation.affiliation.person_id,
        affiliation.affiliation.organisation_id,
    )
    .await
    .map_err(failed)?;
    let staff_employee = workforce
        .create_employment(
            db,
            &admin,
            COMPANY,
            &NewEmployment::new(
                person.id.get(),
                affiliation.id.get(),
                "PA5-002",
                "employment",
                "active",
            ),
        )
        .await
        .map_err(failed)?;
    let manager = auth
        .authenticate(&**c, TENANT, MANAGER, "walkthrough".into())
        .await?;
    let staff = auth
        .authenticate(&**c, TENANT, STAFF, "walkthrough".into())
        .await?;
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    attendance
        .put_rules(
            db,
            &manager,
            COMPANY,
            &RuleChanges {
                timezone: Some("Etc/UTC".into()),
                adjustment_window_days: Some(7),
                ..Default::default()
            },
        )
        .await
        .map_err(failed)?;
    let shift = attendance
        .create_shift_template(
            db,
            &manager,
            COMPANY,
            &NewShiftTemplate {
                code: "PA5-DAY".into(),
                name: "PA5 day shift".into(),
                starts_at: jiff::civil::time(8, 0, 0, 0),
                ends_at: jiff::civil::time(17, 0, 0, 0),
                break_minutes: 60,
                break_window: None,
            },
        )
        .await
        .map_err(failed)?;
    let today = jiff::Timestamp::now().to_zoned(crate::zone()).date();
    attendance
        .plan_roster_entry(
            db,
            &manager,
            COMPANY,
            manager_employee.id,
            today,
            RosterValue::Rest,
        )
        .await
        .map_err(failed)?;
    attendance
        .plan_roster_entry(
            db,
            &manager,
            COMPANY,
            staff_employee.id,
            today,
            RosterValue::Shift(shift.id),
        )
        .await
        .map_err(failed)?;
    // The missing return belongs to the previous night's closed shift.
    let night = today
        .checked_sub(jiff::Span::new().days(3))
        .map_err(failed)?;
    let next = night.tomorrow().map_err(failed)?;
    for (day, time, kind) in [
        (night, "22:00", EventType::In),
        (next, "00:30", EventType::BreakOut),
        (next, "06:00", EventType::Out),
    ] {
        let at = format!("{day}T{time}:00Z");
        attendance
            .record_clock(
                db,
                &manager,
                COMPANY,
                staff_employee.id,
                &ClockInput::new(&at, kind, "proof", at.parse().map_err(failed)?),
            )
            .await
            .map_err(failed)?;
    }
    let days = attendance
        .self_days(db, &staff, COMPANY)
        .await
        .map_err(failed)?;
    if !days
        .iter()
        .any(|d| d.on_date == night && d.missing_break == Some(EventType::BreakIn))
    {
        return Err(failed("Missing return punch not identified"));
    }
    let correction = attendance
        .submit_adjustment(
            db,
            &staff,
            COMPANY,
            &NewAdjustment {
                request_key: "pa5-break".into(),
                event_type: EventType::BreakIn,
                local_at: format!("{next}T01:00"),
                reason: "Returned from break".into(),
            },
        )
        .await
        .map_err(failed)?;
    let days = attendance
        .self_days(db, &staff, COMPANY)
        .await
        .map_err(failed)?;
    if correction.status != "recorded"
        || !days
            .iter()
            .any(|d| d.on_date == night && d.worked_minutes == 450 && d.missing_break.is_none())
    {
        return Err(failed(
            "Break correction did not update the overnight shift",
        ));
    }
    crate::attendance_review::publish(
        db,
        &services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        COMPANY,
    )
    .await?;
    let yesterday = today.yesterday().map_err(|_| Error::Invalid)?;
    for (scope, key, clock, event_type) in [
        (&manager, "pa5-manager", "08:00", EventType::In),
        (&staff, "pa5-staff-in", "08:00", EventType::In),
        (&staff, "pa5-staff-out", "17:00", EventType::Out),
    ] {
        attendance
            .submit_adjustment(
                db,
                scope,
                COMPANY,
                &NewAdjustment {
                    request_key: key.into(),
                    event_type,
                    local_at: format!("{yesterday}T{clock}"),
                    reason: format!("PA5 browser proof {key}"),
                },
            )
            .await
            .map_err(failed)?;
    }
    println!(
        "PA5 browser fixture ready: company 1, week from {today}; manager and staff have two drafts and three pending requests. Manager can plan and decide; admin can independently decide the manager request; viewer has neither permission."
    );
    Ok(())
}

walkthrough_command!("attendance-pages", |url, _argument| async move {
    run(url).await
});
