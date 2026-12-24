//! PV3: real People approvals for the Finance FY1 composition walkthrough.
//! Mirrors Bilimbi's Payroll and Claims facade workflows; no Finance dependency.
use bilibi_affiliation::{AffiliationInput, AffiliationService, EffectiveDates, OrganisationId};
use bilibi_authz::grants::Grants;
use bilibi_module_registry::Services;
use bilibi_people_claims::{
    Approval, Claims, NewCategory, NewClaimType, NewPolicy, NewRequest, Reimbursement,
};
use bilibi_people_organisation::{NewAssignment, NewPosition, NewVersion, Organisation};
use bilibi_people_payroll::{NewClassification, NewContribution, NewItem, NewPeriod, Payroll};
use bilibi_people_reference_data::{NewEntry, ReferenceData};
use bilibi_people_workforce::{NewEmployment, Workforce};
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_tenancy::{Authentication, Scope};
use jiff::civil::date;
use std::sync::Arc;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> Outcome<()> {
    // The caller chooses the book currency. It is company data, not a default.
    let currency = std::env::args()
        .nth(1)
        .ok_or("pass the disposable Finance book's currency")?;
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    let mut services = Services::default();
    bilibi_people_walkthrough::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    // Currencies are Platform reference data, which a seed installs.
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let client = bilibi_walkthrough_fixture::checking().await?;
    let admin = bilibi_people_walkthrough::seat_administrator(db, &services, &client).await?;
    let manager = auth.authenticate(&**client, 1, 1, "PV3".into()).await?;
    for key in grants.vocabulary().capabilities.keys() {
        if key.starts_with("people.") {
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
    }
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    if std::env::args().nth(2).as_deref() == Some("directory") {
        let employees = workforce
            .employees(&**db.get().await?, &admin, 1)
            .await?
            .require_current()?;
        let supervisor = employees
            .iter()
            .find(|e| e.employee_number == "PV3-001")
            .ok_or("create the composition source records first")?
            .reference
            .stable_id
            .parse()?;
        companion(db, &services, &workforce, &admin, supervisor).await?;
        return Ok(());
    }
    services
        .get::<ReferenceData>(bilibi_people_reference_data::SERVICE)?
        .create_entry(
            db,
            &admin,
            1,
            &NewEntry::new("employment_type", "pv3_type", "Composition proof type"),
        )
        .await?;
    let employee = workforce
        .create_employment(
            db,
            &admin,
            1,
            &NewEmployment::new(1, 1, "PV3-001", "pv3_type", "active"),
        )
        .await?;
    companion(db, &services, &workforce, &admin, employee.id).await?;
    let organisation = services.get::<Organisation>(bilibi_people_organisation::SERVICE)?;
    let position = organisation
        .create_position(db, &manager, 1, &NewPosition::new("PV3-position"))
        .await?;
    organisation
        .record_version(
            db,
            &manager,
            1,
            position.id,
            &NewVersion {
                version: 1,
                title: "Composition position".into(),
                effective_from: date(2026, 1, 1),
                effective_to: None,
            },
        )
        .await?;
    organisation
        .assign(
            db,
            &manager,
            1,
            position.id,
            &NewAssignment {
                employee_id: employee.id,
                kind: "substantive".into(),
                effective_from: date(2026, 1, 1),
                effective_to: None,
            },
        )
        .await?;
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    payroll
        .put_settings(
            db,
            &manager,
            1,
            "composition proof",
            std::slice::from_ref(&currency),
        )
        .await?;
    let classification = payroll
        .create_classification(
            db,
            &manager,
            1,
            &NewClassification {
                code: "pv3_class".into(),
                name: "Composition classification".into(),
                effective_from: date(2026, 1, 1),
                effective_to: None,
            },
        )
        .await?;
    let item = payroll
        .create_item(
            db,
            &manager,
            1,
            &NewItem {
                code: "pv3_item".into(),
                name: "Composition earning".into(),
                classification_id: classification.id,
                currency: currency.clone(),
                amount: "12.345678".parse()?,
                effective_from: date(2026, 1, 1),
                effective_to: None,
            },
        )
        .await?;
    let period = payroll
        .create_period(
            db,
            &manager,
            1,
            &NewPeriod {
                code: "FY1-run".into(),
                starts_on: date(2026, 1, 1),
                ends_on: date(2026, 1, 31),
                pay_on: date(2026, 1, 31),
            },
        )
        .await?;
    let run = payroll
        .freeze_setup(db, &manager, 1, period.id, &currency)
        .await?;
    payroll
        .intake(
            db,
            &manager,
            1,
            run.id,
            &NewContribution {
                employee_id: employee.id,
                item_id: item.id,
                source_key: "pv3:earning".into(),
                evidence: "walkthrough/pv3".into(),
                on_date: date(2026, 1, 15),
                units: "1.234567".parse()?,
                direction: "earning".into(),
            },
        )
        .await?;
    payroll.lock_run(db, &manager, 1, run.id).await?;
    payroll.calculate(db, &manager, 1, run.id).await?;
    payroll
        .approve_run(
            db,
            &admin,
            1,
            run.id,
            "Independently checked for composition",
        )
        .await?;

    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    claims
        .put_currencies(db, &manager, 1, std::slice::from_ref(&currency))
        .await?;
    let category = claims
        .create_category(
            db,
            &manager,
            1,
            &NewCategory {
                code: "pv3_category".into(),
                name: "Composition category".into(),
            },
        )
        .await?;
    let kind = claims
        .create_claim_type(
            db,
            &manager,
            1,
            &NewClaimType {
                category_id: category.id,
                code: "pv3_claim".into(),
                name: "Composition claim".into(),
                receipt_requirement: "never".into(),
                eligibility: None,
            },
        )
        .await?;
    claims
        .create_policy(
            db,
            &manager,
            1,
            &NewPolicy {
                claim_type_id: kind.id,
                effective_from: date(2026, 1, 1),
                effective_to: None,
                currency: currency.clone(),
                per_claim_limit: None,
                monthly_limit: None,
                yearly_limit: None,
                receipt_threshold: None,
            },
        )
        .await?;
    for day in 1..=3 {
        let request = claims
            .submit_request(
                db,
                &manager,
                1,
                &NewRequest {
                    claim_type_id: kind.id,
                    incurred_on: date(2026, 1, day),
                    amount: "80.00".parse()?,
                    currency: currency.clone(),
                    description: Some(format!("Composition expense {day}")),
                    receipt_number: None,
                    confirm_duplicate: false,
                },
            )
            .await?;
        claims
            .approve_request(db, &admin, 1, request.id, &Approval::default())
            .await?;
        if day == 3 {
            claims
                .reimburse_request(
                    db,
                    &admin,
                    1,
                    request.id,
                    &Reimbursement {
                        payment_reference: Some("PV3-payment".into()),
                    },
                )
                .await?;
        }
    }
    println!("PV3: employment, exact payroll approval, three claim approvals and reimbursement committed through People facades");
    Ok(())
}

async fn companion(
    db: &mut bilibi_database::Db,
    services: &Services,
    workforce: &Workforce,
    admin: &Scope,
    supervisor: i64,
) -> Outcome<()> {
    let client = db.get().await?;
    let employees = workforce
        .employees(&**client, admin, 1)
        .await?
        .require_current()?;
    if employees.iter().any(|e| e.employee_number == "PV3-002") {
        return Ok(());
    }
    let person = services
        .get::<PersonService>(bilibi_person::SERVICE)?
        .create(
            db,
            admin,
            &PersonInput {
                name: "Composition employee".into(),
                kind: PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await?;
    let affiliation = services
        .get::<AffiliationService>(bilibi_affiliation::SERVICE)?
        .create(
            db,
            admin,
            &AffiliationInput {
                person_id: person.id,
                organisation_id: OrganisationId::new(1)?,
                title: None,
                work_email: None,
                work_phone: None,
                dates: EffectiveDates::new(None, None)?,
            },
        )
        .await?;
    workforce
        .create_employment(
            db,
            admin,
            1,
            &NewEmployment {
                supervisor_employment_id: Some(supervisor),
                ..NewEmployment::new(
                    person.id.get(),
                    affiliation.id.get(),
                    "PV3-002",
                    "pv3_type",
                    "active",
                )
            },
        )
        .await?;
    println!("PV3: second working employee and supervisor link created through Core and Workforce");
    Ok(())
}
