//! Shared catalog, proficiency-scale and requirement-profile write operations.
use crate::agent::{allow, facade, parse, parse_date, refusal, visible, visible_changed};
use crate::{
    validate, Direction, ItemInput, Level, NewCategory, NewProfile, NewScale, NewSkill,
    ProfileChanges, SkillsError, Target, CATALOG_MANAGE, CATALOG_VIEW, MODULE, PROFILES_PUBLISH,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCategoryInput {
    company_id: i64,
    code: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CategoryActiveInput {
    company_id: i64,
    category_id: i64,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSkillInput {
    company_id: i64,
    category_id: i64,
    code: String,
    name: String,
    definition: String,
    #[serde(default)]
    evidence_guide: Option<String>,
    #[serde(default)]
    critical: bool,
    #[serde(default)]
    reassessment_months: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillActiveInput {
    company_id: i64,
    skill_id: i64,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateScaleInput {
    company_id: i64,
    code: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScaleIdInput {
    company_id: i64,
    scale_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutLevelInput {
    company_id: i64,
    scale_id: i64,
    level: i32,
    name: String,
    anchor: String,
    authority: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteLevelInput {
    company_id: i64,
    scale_id: i64,
    level: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProfileInput {
    company_id: i64,
    code: String,
    name: String,
    scale_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateProfileInput {
    company_id: i64,
    profile_id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    scale_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileIdInput {
    company_id: i64,
    profile_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutItemInput {
    company_id: i64,
    profile_id: i64,
    skill_id: i64,
    required_level: i32,
    criticality: String,
    weight_percent: String,
    #[serde(default)]
    mandatory: bool,
    #[serde(default)]
    evidence_standard: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveItemInput {
    company_id: i64,
    profile_id: i64,
    item_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveItemInput {
    company_id: i64,
    profile_id: i64,
    item_id: i64,
    direction: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddSelectorInput {
    company_id: i64,
    profile_id: i64,
    target_type: String,
    #[serde(default)]
    position_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveSelectorInput {
    company_id: i64,
    profile_id: i64,
    selector_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishProfileInput {
    company_id: i64,
    profile_id: i64,
    effective_from: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireProfileInput {
    company_id: i64,
    profile_id: i64,
    effective_to: String,
}

fn direction(raw: &str) -> bilibi_agent_api::Result<Direction> {
    match raw {
        "up" => Ok(Direction::Up),
        "down" => Ok(Direction::Down),
        _ => Err(Error::Invalid.into()),
    }
}

fn selector_target(input: &AddSelectorInput) -> bilibi_agent_api::Result<Target> {
    match (input.target_type.as_str(), input.position_id) {
        ("company", None) => Ok(Target::Company),
        ("position", Some(id)) if id > 0 => Ok(Target::Position(id)),
        _ => Err(refusal(SkillsError::PositionUnavailable)),
    }
}

struct CatalogWrite {
    action: &'static str,
    capability: &'static str,
}

impl WriteHandler for CatalogWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = match self.action {
                "create_category" => {
                    let i: CreateCategoryInput = parse(value)?;
                    validate::new_category(&NewCategory {
                        code: i.code,
                        name: i.name,
                        description: i.description,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "set_category_active" => parse::<CategoryActiveInput>(value)?.company_id,
                "create_skill" => {
                    let i: CreateSkillInput = parse(value)?;
                    validate::new_skill(&NewSkill {
                        category_id: i.category_id,
                        code: i.code,
                        name: i.name,
                        definition: i.definition,
                        evidence_guide: i.evidence_guide,
                        critical: i.critical,
                        reassessment_months: i.reassessment_months,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "set_skill_active" => parse::<SkillActiveInput>(value)?.company_id,
                "create_scale" => {
                    let i: CreateScaleInput = parse(value)?;
                    validate::new_scale(&NewScale {
                        code: i.code,
                        name: i.name,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "scale_new_version" | "publish_scale" | "retire_scale" | "discard_scale" => {
                    parse::<ScaleIdInput>(value)?.company_id
                }
                "put_level" => {
                    let i: PutLevelInput = parse(value)?;
                    validate::level(&Level {
                        level: i.level,
                        name: i.name,
                        anchor: i.anchor,
                        authority: i.authority,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "delete_level" => parse::<DeleteLevelInput>(value)?.company_id,
                "create_profile" => {
                    let i: CreateProfileInput = parse(value)?;
                    validate::new_profile(&NewProfile {
                        code: i.code,
                        name: i.name,
                        scale_id: i.scale_id,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "update_profile" => {
                    let i: UpdateProfileInput = parse(value)?;
                    if let Some(name) = i.name.as_deref() {
                        validate::name(name).map_err(refusal)?;
                    }
                    i.company_id
                }
                "new_profile_version" | "discard_profile" => {
                    parse::<ProfileIdInput>(value)?.company_id
                }
                "put_item" => {
                    let i: PutItemInput = parse(value)?;
                    let weight_percent =
                        i.weight_percent.trim().parse::<Decimal>().map_err(|_| {
                            refusal(SkillsError::Invalid(vec![crate::FieldError::new(
                                "weight_percent",
                                "must be a number from 0 to 100 with at most two decimal places",
                            )]))
                        })?;
                    validate::item(&ItemInput {
                        skill_id: i.skill_id,
                        required_level: i.required_level,
                        criticality: i.criticality,
                        weight_percent,
                        mandatory: i.mandatory,
                        evidence_standard: i.evidence_standard,
                    })
                    .map_err(refusal)?;
                    i.company_id
                }
                "remove_item" => parse::<RemoveItemInput>(value)?.company_id,
                "move_item" => {
                    let i: MoveItemInput = parse(value)?;
                    direction(&i.direction)?;
                    i.company_id
                }
                "add_selector" => {
                    let i: AddSelectorInput = parse(value)?;
                    selector_target(&i)?;
                    i.company_id
                }
                "remove_selector" => parse::<RemoveSelectorInput>(value)?.company_id,
                "publish_profile" => {
                    let i: PublishProfileInput = parse(value)?;
                    parse_date(&i.effective_from, "effective_from")?;
                    i.company_id
                }
                "retire_profile" => {
                    let i: RetireProfileInput = parse(value)?;
                    parse_date(&i.effective_to, "effective_to")?;
                    i.company_id
                }
                _ => return Err(Error::Invalid.into()),
            };
            allow(client, scope, company_id, self.capability).await?;
            Ok(json!({"company_id": company_id}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let skills = facade()?;
            match self.action {
                "create_category" => {
                    let i: CreateCategoryInput = parse(value)?;
                    let row = skills
                        .create_category_in(
                            tx,
                            scope,
                            i.company_id,
                            &NewCategory {
                                code: i.code,
                                name: i.name,
                                description: i.description,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "set_category_active" => {
                    let i: CategoryActiveInput = parse(value)?;
                    let (row, changed) = skills
                        .set_category_active_in(tx, scope, i.company_id, i.category_id, i.active)
                        .await
                        .map_err(refusal)?;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    let receipt = json!({"id": row.id, "active": row.active, "outcome": outcome});
                    visible_changed(tx, scope, i.company_id, CATALOG_VIEW, row, receipt, changed)
                        .await
                        .map(Into::into)
                }
                "create_skill" => {
                    let i: CreateSkillInput = parse(value)?;
                    let row = skills
                        .create_skill_in(
                            tx,
                            scope,
                            i.company_id,
                            &NewSkill {
                                category_id: i.category_id,
                                code: i.code,
                                name: i.name,
                                definition: i.definition,
                                evidence_guide: i.evidence_guide,
                                critical: i.critical,
                                reassessment_months: i.reassessment_months,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "set_skill_active" => {
                    let i: SkillActiveInput = parse(value)?;
                    let (row, changed) = skills
                        .set_skill_active_in(tx, scope, i.company_id, i.skill_id, i.active)
                        .await
                        .map_err(refusal)?;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    let receipt = json!({"id": row.id, "active": row.active, "outcome": outcome});
                    visible_changed(tx, scope, i.company_id, CATALOG_VIEW, row, receipt, changed)
                        .await
                        .map(Into::into)
                }
                "create_scale" => {
                    let i: CreateScaleInput = parse(value)?;
                    let row = skills
                        .create_scale_in(
                            tx,
                            scope,
                            i.company_id,
                            &NewScale {
                                code: i.code,
                                name: i.name,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "scale_new_version" => {
                    let i: ScaleIdInput = parse(value)?;
                    let row = skills
                        .new_scale_version_in(tx, scope, i.company_id, i.scale_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "version": row.version, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "put_level" => {
                    let i: PutLevelInput = parse(value)?;
                    let row = skills
                        .put_scale_level_in(
                            tx,
                            scope,
                            i.company_id,
                            i.scale_id,
                            &Level {
                                level: i.level,
                                name: i.name,
                                anchor: i.anchor,
                                authority: i.authority,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt =
                        json!({"scale_id": i.scale_id, "level": row.level, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "delete_level" => {
                    let i: DeleteLevelInput = parse(value)?;
                    skills
                        .delete_scale_level_in(tx, scope, i.company_id, i.scale_id, i.level)
                        .await
                        .map_err(refusal)?;
                    Ok(
                        json!({"scale_id": i.scale_id, "level": i.level, "outcome": "deleted"})
                            .into(),
                    )
                }
                "publish_scale" => {
                    let i: ScaleIdInput = parse(value)?;
                    let row = skills
                        .publish_scale_in(tx, scope, i.company_id, i.scale_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "retire_scale" => {
                    let i: ScaleIdInput = parse(value)?;
                    let row = skills
                        .retire_scale_in(tx, scope, i.company_id, i.scale_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "discard_scale" => {
                    let i: ScaleIdInput = parse(value)?;
                    skills
                        .discard_scale_in(tx, scope, i.company_id, i.scale_id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": i.scale_id, "outcome": "deleted"}).into())
                }
                "create_profile" => {
                    let i: CreateProfileInput = parse(value)?;
                    let row = skills
                        .create_profile_in(
                            tx,
                            scope,
                            i.company_id,
                            &NewProfile {
                                code: i.code,
                                name: i.name,
                                scale_id: i.scale_id,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "update_profile" => {
                    let i: UpdateProfileInput = parse(value)?;
                    let (row, changed) = skills
                        .update_profile_in(
                            tx,
                            scope,
                            i.company_id,
                            i.profile_id,
                            &ProfileChanges {
                                name: i.name,
                                scale_id: i.scale_id,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    let receipt = json!({"id": row.id, "outcome": outcome});
                    visible_changed(tx, scope, i.company_id, CATALOG_VIEW, row, receipt, changed)
                        .await
                        .map(Into::into)
                }
                "new_profile_version" => {
                    let i: ProfileIdInput = parse(value)?;
                    let row = skills
                        .new_profile_version_in(tx, scope, i.company_id, i.profile_id)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({
                        "id": row.profile.profile.id,
                        "missing_levels": row.missing_levels,
                        "outcome": "saved",
                    });
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "put_item" => {
                    let i: PutItemInput = parse(value)?;
                    let weight_percent =
                        i.weight_percent.trim().parse::<Decimal>().map_err(|_| {
                            refusal(SkillsError::Invalid(vec![crate::FieldError::new(
                                "weight_percent",
                                "must be a number from 0 to 100 with at most two decimal places",
                            )]))
                        })?;
                    let row = skills
                        .put_item_in(
                            tx,
                            scope,
                            i.company_id,
                            i.profile_id,
                            &ItemInput {
                                skill_id: i.skill_id,
                                required_level: i.required_level,
                                criticality: i.criticality,
                                weight_percent,
                                mandatory: i.mandatory,
                                evidence_standard: i.evidence_standard,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "remove_item" => {
                    let i: RemoveItemInput = parse(value)?;
                    skills
                        .remove_item_in(tx, scope, i.company_id, i.profile_id, i.item_id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"profile_id": i.profile_id, "item_id": i.item_id, "outcome": "deleted"}).into())
                }
                "move_item" => {
                    let i: MoveItemInput = parse(value)?;
                    let changed = skills
                        .move_item_in(
                            tx,
                            scope,
                            i.company_id,
                            i.profile_id,
                            i.item_id,
                            direction(&i.direction)?,
                        )
                        .await
                        .map_err(refusal)?;
                    let outcome = if changed { "saved" } else { "unchanged" };
                    Ok(json!({
                        "profile_id": i.profile_id,
                        "item_id": i.item_id,
                        "changed": changed,
                        "outcome": outcome,
                    })
                    .into())
                }
                "add_selector" => {
                    let i: AddSelectorInput = parse(value)?;
                    let target = selector_target(&i)?;
                    let row = skills
                        .add_selector_in(tx, scope, i.company_id, i.profile_id, target, true)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "remove_selector" => {
                    let i: RemoveSelectorInput = parse(value)?;
                    skills
                        .remove_selector_in(tx, scope, i.company_id, i.profile_id, i.selector_id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"profile_id": i.profile_id, "selector_id": i.selector_id, "outcome": "deleted"}).into())
                }
                "discard_profile" => {
                    let i: ProfileIdInput = parse(value)?;
                    skills
                        .discard_profile_in(tx, scope, i.company_id, i.profile_id)
                        .await
                        .map_err(refusal)?;
                    Ok(json!({"id": i.profile_id, "outcome": "deleted"}).into())
                }
                "publish_profile" => {
                    let i: PublishProfileInput = parse(value)?;
                    let effective_from = parse_date(&i.effective_from, "effective_from")?;
                    let row = skills
                        .publish_profile_in(
                            tx,
                            scope,
                            i.company_id,
                            i.profile_id,
                            effective_from,
                            None,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "retire_profile" => {
                    let i: RetireProfileInput = parse(value)?;
                    let effective_to = parse_date(&i.effective_to, "effective_to")?;
                    let row = skills
                        .retire_profile_in(tx, scope, i.company_id, i.profile_id, effective_to)
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "status": row.status, "outcome": "saved"});
                    visible(tx, scope, i.company_id, CATALOG_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

fn create_category_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":64},
        "name":{"type":"string","maxLength":160},
        "description":{"type":"string","maxLength":2000,"nullable":true}
    }})
}
fn category_active_schema() -> Value {
    json!({"type":"object","required":["company_id","category_id","active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "category_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "active":{"type":"boolean"}
    }})
}
fn create_skill_schema() -> Value {
    json!({"type":"object","required":["company_id","category_id","code","name","definition"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "category_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "code":{"type":"string","maxLength":64},
        "name":{"type":"string","maxLength":160},
        "definition":{"type":"string","maxLength":4000},
        "evidence_guide":{"type":"string","maxLength":4000,"nullable":true},
        "critical":{"type":"boolean"},
        "reassessment_months":{"type":"integer","nullable":true}
    }})
}
fn skill_active_schema() -> Value {
    json!({"type":"object","required":["company_id","skill_id","active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "skill_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "active":{"type":"boolean"}
    }})
}
fn create_scale_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":64},
        "name":{"type":"string","maxLength":160}
    }})
}
fn scale_id_schema() -> Value {
    json!({"type":"object","required":["company_id","scale_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "scale_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."}
    }})
}
fn put_level_schema() -> Value {
    json!({"type":"object","required":["company_id","scale_id","level","name","anchor","authority"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "scale_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "level":{"type":"integer","minimum":0,"maximum":20},
        "name":{"type":"string","maxLength":160},
        "anchor":{"type":"string","maxLength":2000},
        "authority":{"type":"string","maxLength":1000}
    }})
}
fn delete_level_schema() -> Value {
    json!({"type":"object","required":["company_id","scale_id","level"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "scale_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "level":{"type":"integer","minimum":0,"maximum":20}
    }})
}
fn create_profile_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name","scale_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":64},
        "name":{"type":"string","maxLength":160},
        "scale_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."}
    }})
}
fn update_profile_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "name":{"type":"string","maxLength":160,"nullable":true},
        "scale_id":{"type":"integer","minimum":1,"nullable":true,"description":"From people.skills.catalog.get."}
    }})
}
fn profile_id_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."}
    }})
}
fn put_item_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","skill_id","required_level","criticality","weight_percent"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "skill_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "required_level":{"type":"integer","minimum":0,"maximum":20},
        "criticality":{"type":"string","enum":["critical","essential","development"]},
        "weight_percent":{"type":"string","maxLength":40},
        "mandatory":{"type":"boolean"},
        "evidence_standard":{"type":"string","maxLength":2000,"nullable":true}
    }})
}
fn remove_item_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","item_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "item_id":{"type":"integer","minimum":1}
    }})
}
fn move_item_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","item_id","direction"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "item_id":{"type":"integer","minimum":1},
        "direction":{"type":"string","enum":["up","down"]}
    }})
}
fn add_selector_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","target_type"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "target_type":{"type":"string","enum":["company","position"]},
        "position_id":{"type":"integer","minimum":1,"nullable":true}
    }})
}
fn remove_selector_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","selector_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "selector_id":{"type":"integer","minimum":1}
    }})
}
fn publish_profile_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "effective_from":{"type":"string","format":"date"}
    }})
}
fn retire_profile_schema() -> Value {
    json!({"type":"object","required":["company_id","profile_id","effective_to"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "profile_id":{"type":"integer","minimum":1,"description":"From people.skills.catalog.get."},
        "effective_to":{"type":"string","format":"date"}
    }})
}

macro_rules! op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["skills"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&CatalogWrite {
                action: $action,
                capability: $cap,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/skills.catalog_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::catalog::CATALOG,
            crate::agent_reads::catalog::PROFILE,
            op!("people.skills.category.create", "Create a skill category", "create_category", CATALOG_MANAGE, create_category_schema),
            op!("people.skills.category.set_active", "Activate or deactivate a skill category", "set_category_active", CATALOG_MANAGE, category_active_schema),
            op!("people.skills.skill.create", "Create a skill", "create_skill", CATALOG_MANAGE, create_skill_schema),
            op!("people.skills.skill.set_active", "Activate or deactivate a skill", "set_skill_active", CATALOG_MANAGE, skill_active_schema),
            op!("people.skills.scale.create", "Create a proficiency scale draft", "create_scale", CATALOG_MANAGE, create_scale_schema),
            op!("people.skills.scale.new_version", "Draft a new version of a proficiency scale", "scale_new_version", CATALOG_MANAGE, scale_id_schema),
            op!("people.skills.scale.level.put", "Save a proficiency scale level", "put_level", CATALOG_MANAGE, put_level_schema),
            op!("people.skills.scale.level.delete", "Delete a proficiency scale level", "delete_level", CATALOG_MANAGE, delete_level_schema),
            op!("people.skills.scale.publish", "Publish a proficiency scale draft", "publish_scale", CATALOG_MANAGE, scale_id_schema),
            op!("people.skills.scale.retire", "Retire a published proficiency scale", "retire_scale", CATALOG_MANAGE, scale_id_schema),
            op!("people.skills.scale.discard", "Discard a proficiency scale draft", "discard_scale", CATALOG_MANAGE, scale_id_schema),
            op!("people.skills.profile.create", "Create a requirement profile draft", "create_profile", CATALOG_MANAGE, create_profile_schema),
            op!("people.skills.profile.update", "Update a requirement profile draft", "update_profile", CATALOG_MANAGE, update_profile_schema),
            op!("people.skills.profile.new_version", "Draft a new version of a requirement profile", "new_profile_version", CATALOG_MANAGE, profile_id_schema),
            op!("people.skills.profile.item.put", "Save a profile skill requirement", "put_item", CATALOG_MANAGE, put_item_schema),
            op!("people.skills.profile.item.remove", "Remove a profile skill requirement", "remove_item", CATALOG_MANAGE, remove_item_schema),
            op!("people.skills.profile.item.move", "Reorder a profile skill requirement", "move_item", CATALOG_MANAGE, move_item_schema),
            op!("people.skills.profile.selector.add", "Add a profile target selector", "add_selector", CATALOG_MANAGE, add_selector_schema),
            op!("people.skills.profile.selector.remove", "Remove a profile target selector", "remove_selector", CATALOG_MANAGE, remove_selector_schema),
            op!("people.skills.profile.discard", "Discard a requirement profile draft", "discard_profile", CATALOG_MANAGE, profile_id_schema),
            op!("people.skills.profile.publish", "Publish a requirement profile draft", "publish_profile", PROFILES_PUBLISH, publish_profile_schema),
            op!("people.skills.profile.retire", "Retire a published requirement profile", "retire_profile", PROFILES_PUBLISH, retire_profile_schema),
        ],
        guides: &[],
    })
}
