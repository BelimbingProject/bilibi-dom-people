//! More waiting reassessment requests than one page holds, against a freshly
//! created disposable database: `bilibi-people-walkthrough reassessment-queue`.
//! The Assessments page reaches every one by paging, sorting and search, and
//! opens on the most overdue. The records stay for a browser check.
use bilibi_affiliation::{AffiliationInput, AffiliationService, EffectiveDates, OrganisationId};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Error, Result};
use bilibi_people_skills::{
    AssessmentInput, ItemInput, Level, NewCategory, NewProfile, NewScale, NewSkill, ReviewDecision,
    Skills, Target, CAPABILITIES,
};
use bilibi_people_workforce::{NewEmployment, Workforce};
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, fmt::Debug};

const COMPANY: i64 = crate::COMPANY;
const FIRST_NAMES: [&str; 8] = [
    "Aisha", "Daniel", "Farid", "Grace", "Hana", "Kumar", "Lina", "Marcus",
];
const LAST_NAMES: [&str; 4] = ["Abdullah", "Lim", "Raj", "Wong"];
const SKILLS: [&str; 8] = [
    "Chemical handling",
    "Confined space entry",
    "Fire warden",
    "First aid",
    "Forklift operation",
    "Lockout and tagout",
    "Machine setup",
    "Quality inspection",
];
const REASONS: [&str; 4] = [
    "Certificate check due.",
    "Observe after coaching.",
    "Annual refresher.",
    "Follow up on the audit finding.",
];
/// Requests whose due date the proof moves into the past.
const OVERDUE: usize = 12;

fn must<T, E: Debug>(value: std::result::Result<T, E>) -> Result<T> {
    value.map_err(|error| {
        eprintln!("reassessment queue proof: {error:?}");
        Error::Internal
    })
}
fn proof(label: &str, holds: bool) -> Result<()> {
    if holds {
        println!("reassessment queue {label}: proved");
        Ok(())
    } else {
        eprintln!("reassessment queue {label}: FAILED");
        Err(Error::Internal)
    }
}
async fn event(
    db: &mut bilibi_database::Db,
    page: &mut Box<dyn LiveState<Scope, Error>>,
    scope: &Scope,
    payload: Value,
) -> Result<String> {
    Ok(page
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: LiveInput::Event(&payload),
        })
        .await?
        .html)
}

walkthrough_command!("reassessment-queue", |url, _argument| async move {
    let mut ctx = crate::workforce::prepare(url).await?;
    let services = &ctx.services;
    let db = &mut ctx.db;
    let (admin, manager) = (ctx.admin.clone(), ctx.manager.clone());
    let grants = services.get::<Grants>("base/authz.grants")?;
    for capability in CAPABILITIES {
        grants
            .set_direct(
                db,
                &admin,
                crate::MANAGER,
                capability,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }
    let persons = services.get::<PersonService>(bilibi_person::SERVICE)?;
    let affiliations = services.get::<AffiliationService>(bilibi_affiliation::SERVICE)?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let skills = services.get::<Skills>(bilibi_people_skills::SERVICE)?;

    let mut employees = Vec::new();
    for (n, (first, last)) in FIRST_NAMES
        .iter()
        .flat_map(|first| LAST_NAMES.iter().map(move |last| (first, last)))
        .enumerate()
    {
        let person = must(
            persons
                .create(
                    db,
                    &admin,
                    &PersonInput {
                        name: format!("{first} {last}"),
                        kind: PersonKind::Human,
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
        let employment = must(
            workforce
                .create_employment(
                    db,
                    &manager,
                    COMPANY,
                    &NewEmployment::new(
                        person.id.get(),
                        affiliation.id.get(),
                        format!("R-{:03}", n + 1),
                        "full_time",
                        "active",
                    ),
                )
                .await,
        )?;
        employees.push((format!("{first} {last}"), employment.id));
    }
    let category = must(
        skills
            .create_category(
                db,
                &admin,
                COMPANY,
                &NewCategory {
                    code: "site-safety".into(),
                    name: "Site safety".into(),
                    description: None,
                },
            )
            .await,
    )?;
    let mut skill_ids = Vec::new();
    for (n, name) in SKILLS.iter().enumerate() {
        let skill = must(
            skills
                .create_skill(
                    db,
                    &admin,
                    COMPANY,
                    &NewSkill {
                        category_id: category.id,
                        code: format!("site-{}", n + 1),
                        name: (*name).into(),
                        definition: format!("{name} on site."),
                        evidence_guide: None,
                        critical: false,
                        reassessment_months: None,
                    },
                )
                .await,
        )?;
        skill_ids.push((*name, skill.id));
    }

    // An assessment needs a published required level for its skill.
    let scale = must(
        skills
            .create_scale(
                db,
                &admin,
                COMPANY,
                &NewScale {
                    code: "site".into(),
                    name: "Site scale".into(),
                },
            )
            .await,
    )?;
    for (level, name) in ["None", "Learning", "Working", "Independent"]
        .iter()
        .enumerate()
    {
        must(
            skills
                .put_scale_level(
                    db,
                    &admin,
                    COMPANY,
                    scale.id,
                    &Level {
                        level: level as i32,
                        name: (*name).into(),
                        anchor: format!("{name} at the task."),
                        authority: "Site supervisor".into(),
                    },
                )
                .await,
        )?;
    }
    must(skills.publish_scale(db, &admin, COMPANY, scale.id).await)?;
    let profile = must(
        skills
            .create_profile(
                db,
                &admin,
                COMPANY,
                &NewProfile {
                    code: "site-crew".into(),
                    name: "Site crew".into(),
                    scale_id: scale.id,
                },
            )
            .await,
    )?;
    for (_, skill) in &skill_ids {
        must(
            skills
                .put_item(
                    db,
                    &admin,
                    COMPANY,
                    profile.id,
                    &ItemInput {
                        skill_id: *skill,
                        required_level: 3,
                        criticality: "essential".into(),
                        weight_percent: Decimal::new(1250, 2),
                        mandatory: true,
                        evidence_standard: None,
                    },
                )
                .await,
        )?;
    }
    must(
        skills
            .add_selector(db, &admin, COMPANY, profile.id, Target::Company)
            .await,
    )?;
    must(
        skills
            .publish_profile(db, &admin, COMPANY, profile.id, date(2020, 1, 1))
            .await,
    )?;

    // A request needs a current score, so each pair is assessed and finalised.
    let today = jiff::Zoned::now().date();
    let mut requests = Vec::new();
    for (name, employee) in &employees {
        for (skill_name, skill) in &skill_ids {
            let assessment = must(
                skills
                    .submit_assessment(
                        db,
                        &admin,
                        COMPANY,
                        &AssessmentInput {
                            employee_id: *employee,
                            skill_id: *skill,
                            assessed_level: 2,
                            assessed_on: Some(today),
                            evidence: "Observed on site.".into(),
                            request_key: format!("queue-{employee}-{skill}"),
                            ..AssessmentInput::default()
                        },
                    )
                    .await,
            )?;
            must(
                skills
                    .review_assessment(
                        db,
                        &manager,
                        COMPANY,
                        assessment.id,
                        ReviewDecision::Verify,
                        None,
                    )
                    .await,
            )?;
            must(
                skills
                    .finalize_assessment(db, &manager, COMPANY, assessment.id)
                    .await,
            )?;
            let request = must(
                skills
                    .request_reassessment(
                        db,
                        &manager,
                        COMPANY,
                        *employee,
                        *skill,
                        REASONS[requests.len() % REASONS.len()],
                    )
                    .await,
            )?;
            requests.push((request.id, name.clone(), *skill_name));
        }
    }
    let total = requests.len();
    proof("more requests than the old limit of 200", total > 200)?;

    // The owner dates every new request ahead and a due date never changes, so
    // the proof lifts that guard on its disposable database to date the queue:
    // the first few overdue, then one day apart.
    {
        let client = bilibi_walkthrough_fixture::checking().await?;
        client
            .batch_execute(&format!(
                "BEGIN; ALTER TABLE people_skill_reassessment_requests DISABLE TRIGGER people_skill_reassessment_requests_guard; \
                 UPDATE people_skill_reassessment_requests r SET due_on = current_date - {OVERDUE} + q.n::int FROM (SELECT id, row_number() OVER (ORDER BY id) - 1 AS n FROM people_skill_reassessment_requests WHERE status = 'pending') q WHERE r.id = q.id; \
                 ALTER TABLE people_skill_reassessment_requests ENABLE TRIGGER people_skill_reassessment_requests_guard; COMMIT"
            ))
            .await?;
    }
    let waiting = must(skills.pending_reassessments(db, &manager, COMPANY).await)?;
    proof("the list holds every request", waiting.len() == total)?;

    let pages = services.get::<PageService<Scope, Error>>("people/skills.assessment-pages")?;
    let path = HashMap::new();
    let query = HashMap::from([("company_id".into(), COMPANY.to_string())]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "assessments",
            scope: Some(&manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let dom = |id: i64| format!("id=\"reassessment-{id}\"");
    let (first, last) = (&requests[0], &requests[total - 1]);
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"requests_page", "page":"1"}),
    )
    .await?;
    proof(
        "the page opens on the most overdue request",
        html.contains(&format!("of {total} results"))
            && html.contains(&dom(first.0))
            && html.contains("Overdue")
            && !html.contains(&dom(last.0)),
    )?;
    let last_page = total.div_ceil(25).to_string();
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"requests_page", "page":last_page}),
    )
    .await?;
    proof(
        "paging reaches the last request",
        html.contains(&dom(last.0)) && !html.contains(&dom(first.0)),
    )?;
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"requests_grid", "op":"sort", "sort":"due"}),
    )
    .await?;
    proof(
        "sorting by due date turns the order round",
        html.contains(&dom(last.0)) && !html.contains(&dom(first.0)),
    )?;
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"requests_filters", "filters[search]":format!("{} ", last.1)}),
    )
    .await?;
    proof(
        "search finds a request beyond the first 200",
        html.contains(&dom(last.0)) && !html.contains(&dom(first.0)),
    )?;
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"start_perform", "id":last.0.to_string()}),
    )
    .await?;
    proof(
        "Perform opens for a request beyond the first 200",
        html.contains("id=\"perform-reassessment\"") && html.contains(last.2),
    )?;
    event(db, &mut page, &manager, json!({"type":"dismiss_perform"})).await?;
    let html = event(
        db,
        &mut page,
        &manager,
        json!({"type":"requests_filters", "filters[search]":"no such request"}),
    )
    .await?;
    proof(
        "a search with no match says so",
        html.contains("No request matches your search."),
    )?;
    println!("Sign in as manager@example.test and open /people/skills/assessments.");
    Ok(())
});
