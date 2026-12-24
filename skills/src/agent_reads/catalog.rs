//! The Skills catalog and requirement profile pages.
use super::permitted;
use crate::{
    agent::{facade, refusal},
    SkillsError, CATALOG_MANAGE, CATALOG_VIEW, MODULE, PROFILES_PUBLISH,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

static CATALOG_READ: PageRead = PageRead::new(MODULE, catalog);
static PROFILE_READ: PageRead = PageRead::new(MODULE, profile);

pub(crate) const CATALOG: Operation = Operation {
    key: "people.skills.catalog.get",
    title: "Skills, categories, scales and requirement profiles",
    summary: "A company's skill categories, skills, proficiency scales with their levels, and requirement profiles.",
    keywords: &["skills", "skill", "catalog", "category", "scale", "level", "profile", "requirement"],
    capability: CATALOG_VIEW,
    input: || page::input(json!({
        "active": {"type": "boolean", "description": "Only active categories and skills, or only inactive ones."},
        "status": page::one_of(&["draft", "published", "retired"]),
        "query": page::query("Part of a code or name."),
    })),
    output: || page::returns("company_id, categories [{id, code, name, description, active}], skills [{id, category_id, category, code, name, definition, evidence_guide, critical, reassessment_months, active}], scales [{id, code, name, version, status, levels [{level, name, anchor, authority}]}] and profiles [{id, code, name, version, status, scale_id, scale, effective_from, effective_to}]. active narrows categories and skills; status narrows scales and profiles. people.skills.profile.get has a profile's requirements."),
    handler: Handler::Read(&CATALOG_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(crate) const PROFILE: Operation = Operation {
    key: "people.skills.profile.get",
    title: "Read a skill requirement profile",
    summary: "One requirement profile: the skills and levels it asks for, the positions it applies to, and what can be done with it now.",
    keywords: &["skills", "profile", "requirement", "level", "position", "weight"],
    capability: CATALOG_VIEW,
    input: || {
        let mut schema = page::input(json!({
            "profile_id": page::id("From people.skills.catalog.get."),
        }));
        schema["required"] = json!(["profile_id"]);
        schema
    },
    output: || page::returns("company_id, id, code, name, version, status, scale_id, scale, effective_from, effective_to, items [{id, skill_id, skill, sequence, required_level, criticality, weight_percent, mandatory, evidence_standard}], selectors [{id, selector_type, position_id, position}], positions [{id, code, title}] that can be chosen, null when they cannot be read, and next."),
    handler: Handler::Read(&PROFILE_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn catalog<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let company = PageCompany::of(db, scope, input, CATALOG_VIEW).await?;
        let id = company.id();
        let read = async {
            Ok::<_, SkillsError>((
                skills.list_categories(db, scope, id).await?,
                skills.list_skills(db, scope, id).await?,
                skills.list_scales(db, scope, id).await?,
                skills.list_profiles(db, scope, id).await?,
            ))
        };
        let (categories, known, scales, profiles) = read.await.map_err(refusal)?;
        let category_names = categories.iter().map(|c| (c.id, c.name.clone())).collect();
        let scale_names = scales.iter().map(|s| (s.id, s.name.clone())).collect();
        let mut categories = page::rows(&categories);
        let mut known = page::rows(&known);
        page::name(&mut known, "category_id", "category", &category_names);
        let mut scales = page::rows(&scales);
        let mut profiles = page::rows(&profiles);
        page::name(&mut profiles, "scale_id", "scale", &scale_names);
        for rows in [&mut categories, &mut known] {
            page::keep(rows, input, &["active"]);
            page::search(rows, input, &["code", "name"]);
        }
        for rows in [&mut scales, &mut profiles] {
            page::keep(rows, input, &["status"]);
            page::search(rows, input, &["code", "name"]);
        }
        Ok(company.head(json!({
            "categories": categories,
            "skills": known,
            "scales": scales,
            "profiles": profiles,
        })))
    })
}

fn profile<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let skills = facade()?;
        let id = input["profile_id"]
            .as_i64()
            .ok_or(bilibi_database::Error::Invalid)?;
        for company in page::companies(db, scope, input, CATALOG_VIEW).await? {
            let found = match skills.get_profile(db, scope, company.id, id).await {
                Ok(found) => found,
                Err(SkillsError::NotFound) => continue,
                Err(error) => return Err(refusal(error)),
            };
            let read = async {
                Ok::<_, SkillsError>((
                    skills.list_skills(db, scope, company.id).await?,
                    skills.list_scales(db, scope, company.id).await?,
                ))
            };
            let (known, scales) = read.await.map_err(refusal)?;
            // The page shows the profile without targets when they cannot be read.
            let positions = permitted(skills.position_options(db, scope, company.id).await)?;
            let mut rows = vec![json!(found)];
            let scale_names: BTreeMap<_, _> =
                scales.iter().map(|s| (s.id, s.name.clone())).collect();
            page::name(&mut rows, "scale_id", "scale", &scale_names);
            page::of_company(&mut rows, &company);
            let mut answer = rows.remove(0);
            if let Some(items) = answer["items"].as_array_mut() {
                let names = known.iter().map(|s| (s.id, s.name.clone())).collect();
                page::name(items, "skill_id", "skill", &names);
            }
            if let Some(selectors) = answer["selectors"].as_array_mut() {
                let found = positions.iter().flatten();
                let names = found.map(|p| (p.id, p.title.clone())).collect();
                page::name(selectors, "position_id", "position", &names);
            }
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            let can = |capability| authorization::allowed(&**client, scope, company.id, capability);
            let mut next = vec![];
            let status = found.profile.status.as_str();
            if can(CATALOG_MANAGE).await {
                match status {
                    "draft" => next.extend([
                        "people.skills.profile.update",
                        "people.skills.profile.item.put",
                        "people.skills.profile.item.remove",
                        "people.skills.profile.item.move",
                        "people.skills.profile.selector.add",
                        "people.skills.profile.selector.remove",
                        "people.skills.profile.discard",
                    ]),
                    "published" => next.push("people.skills.profile.new_version"),
                    _ => {}
                }
            }
            if can(PROFILES_PUBLISH).await {
                match status {
                    "draft" => next.push("people.skills.profile.publish"),
                    "published" => next.push("people.skills.profile.retire"),
                    _ => {}
                }
            }
            answer["positions"] = json!(positions);
            answer["next"] = json!(next);
            return Ok(answer.into());
        }
        Err(bilibi_agent_api::Error::NotFound)
    })
}
