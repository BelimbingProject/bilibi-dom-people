//! Transaction-scoped write helpers on [`Skills`], shared by the direct
//! facade methods in `crate` and the shared operation handlers.
use crate::{
    catalog, policy, positions, profiles, scales, validate, Category, CategoryRevision, Direction,
    Item, ItemInput, Level, NewCategory, NewProfile, NewProfileVersion, NewScale, NewSkill, Policy,
    PolicyChanges, PositionOption, Profile, ProfileChanges, Result, Scale, Selector, Skill,
    SkillRevision, Skills, SkillsError, Target, CATALOG_MANAGE, POLICY_MANAGE, PROFILES_PUBLISH,
};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use jiff::civil::Date;

impl Skills {
    pub(crate) async fn create_category_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewCategory,
    ) -> Result<Category> {
        let valid = validate::new_category(new)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        catalog::insert_category(&mut write, &valid).await
    }

    pub(crate) async fn update_category_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        category_id: i64,
        revision: &CategoryRevision,
    ) -> Result<Category> {
        let valid = validate::category_revision(revision)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let current = catalog::lock_category(&write, category_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        catalog::update_category(&mut write, current, valid).await
    }

    pub(crate) async fn set_category_active_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        category_id: i64,
        active: bool,
    ) -> Result<(Category, bool)> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let current = catalog::lock_category(&write, category_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if !active && catalog::has_active_skills(&write, current.id).await? {
            return Err(SkillsError::CategoryInUse);
        }
        if current.active == active {
            return Ok((current, false));
        }
        let category = catalog::set_category_active(&mut write, current, active).await?;
        Ok((category, true))
    }

    pub(crate) async fn create_skill_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewSkill,
    ) -> Result<Skill> {
        let valid = validate::new_skill(new)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        catalog::require_category(&write, valid.category_id, true).await?;
        catalog::insert_skill(&mut write, &valid).await
    }

    pub(crate) async fn update_skill_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        skill_id: i64,
        revision: &SkillRevision,
    ) -> Result<Skill> {
        let valid = validate::skill_revision(revision)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let current = catalog::lock_skill(&write, skill_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        catalog::require_category(&write, valid.category_id, current.active).await?;
        catalog::update_skill(&mut write, current, valid).await
    }

    pub(crate) async fn set_skill_active_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        skill_id: i64,
        active: bool,
    ) -> Result<(Skill, bool)> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let current = catalog::lock_skill(&write, skill_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if active {
            catalog::require_category(&write, current.category_id, true).await?;
        }
        if current.active == active {
            return Ok((current, false));
        }
        let skill = catalog::set_skill_active(&mut write, current, active).await?;
        Ok((skill, true))
    }

    pub(crate) async fn create_scale_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewScale,
    ) -> Result<Scale> {
        let valid = validate::new_scale(new)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        if scales::code_exists(&write, &valid.code).await? {
            return Err(SkillsError::CodeExists);
        }
        scales::insert(&mut write, &valid.code, &valid.name, 1).await
    }

    pub(crate) async fn new_scale_version_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
    ) -> Result<Scale> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let source = scales::get(&write, scale_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if scales::open_draft(&write, &source.code).await? {
            return Err(SkillsError::DraftExists);
        }
        let version = scales::next_version(&write, &source.code).await?;
        let draft = scales::insert(&mut write, &source.code, &source.name, version).await?;
        let levels = scales::levels_of(write.sql(), source.id).await?;
        scales::copy_levels(&mut write, draft, &levels).await
    }

    pub(crate) async fn rename_scale_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
        name: &str,
    ) -> Result<Scale> {
        let name = validate::name(name)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = scales::lock_draft(&write, scale_id).await?;
        scales::rename(&mut write, draft, name).await
    }

    pub(crate) async fn put_scale_level_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
        level: &Level,
    ) -> Result<Level> {
        let valid = validate::level(level)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = scales::lock_draft(&write, scale_id).await?;
        scales::put_level(&mut write, &draft, valid).await
    }

    pub(crate) async fn delete_scale_level_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
        level: i32,
    ) -> Result<()> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = scales::lock_draft(&write, scale_id).await?;
        scales::delete_level(&mut write, &draft, level).await
    }

    pub(crate) async fn publish_scale_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
    ) -> Result<Scale> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = scales::lock_draft(&write, scale_id).await?;
        let levels = scales::levels_of(write.sql(), draft.id).await?;
        if !validate::publishable_levels(&levels) {
            return Err(SkillsError::InvalidLevels);
        }
        let previous = scales::lock_published(&write, &draft.code).await?;
        scales::publish(&mut write, draft, levels, previous).await
    }

    pub(crate) async fn retire_scale_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
    ) -> Result<Scale> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let scale = scales::lock(&write, scale_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if scale.status != "published" {
            return Err(SkillsError::NotPublished);
        }
        scales::retire(&mut write, scale).await
    }

    pub(crate) async fn discard_scale_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        scale_id: i64,
    ) -> Result<()> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = scales::lock_draft(&write, scale_id).await?;
        if profiles::uses_scale(&write, draft.id).await? {
            return Err(SkillsError::ScaleInUse);
        }
        let levels = scales::levels_of(write.sql(), draft.id).await?;
        scales::discard(&mut write, draft, levels).await
    }

    pub(crate) async fn create_profile_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewProfile,
    ) -> Result<Profile> {
        let valid = validate::new_profile(new)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let scale = scales::require_published(&write, valid.scale_id).await?;
        if profiles::code_exists(&write, &valid.code).await? {
            return Err(SkillsError::CodeExists);
        }
        profiles::insert(&mut write, &valid.code, &valid.name, 1, scale.id).await
    }

    pub(crate) async fn update_profile_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        changes: &ProfileChanges,
    ) -> Result<(Profile, bool)> {
        let name = changes.name.as_deref().map(validate::name).transpose()?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let scale_id = match changes.scale_id {
            Some(scale_id) => {
                let scale = scales::require_published(&write, scale_id).await?;
                let levels = scales::level_numbers(write.sql(), scale.id).await?;
                let items = profiles::items(write.sql(), draft.id).await?;
                if items
                    .iter()
                    .any(|item| !levels.contains(&item.required_level))
                {
                    return Err(SkillsError::LevelNotOnScale);
                }
                Some(scale.id)
            }
            None => None,
        };
        if name.is_none() && scale_id.is_none() {
            return Ok((draft, false));
        }
        let profile = profiles::update(&mut write, draft, name, scale_id).await?;
        Ok((profile, true))
    }

    pub(crate) async fn new_profile_version_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
    ) -> Result<NewProfileVersion> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let source = profiles::lock(&write, profile_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if profiles::open_draft(&write, &source.code).await? {
            return Err(SkillsError::DraftExists);
        }
        let items = profiles::items(write.sql(), source.id).await?;
        let selectors = profiles::selectors(write.sql(), source.id).await?;
        let (scale_id, missing_levels) =
            scales::current_scale(&write, source.scale_id, &items).await?;
        let version = profiles::next_version(&write, &source.code).await?;
        let draft =
            profiles::insert(&mut write, &source.code, &source.name, version, scale_id).await?;
        let profile = profiles::copy_children(&mut write, draft, &items, &selectors).await?;
        Ok(NewProfileVersion {
            profile,
            missing_levels,
        })
    }

    pub(crate) async fn put_item_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        input: &ItemInput,
    ) -> Result<Item> {
        let valid = validate::item(input)?;
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        match catalog::get_skill(&write, valid.skill_id).await? {
            Some(skill) if skill.active => {}
            _ => return Err(SkillsError::SkillUnavailable),
        }
        if !scales::level_numbers(write.sql(), draft.scale_id)
            .await?
            .contains(&valid.required_level)
        {
            return Err(SkillsError::LevelNotOnScale);
        }
        let items = profiles::items(write.sql(), draft.id).await?;
        profiles::put_item(&mut write, &draft, &items, valid).await
    }

    pub(crate) async fn remove_item_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        item_id: i64,
    ) -> Result<()> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let items = profiles::items(write.sql(), draft.id).await?;
        if !items.iter().any(|item| item.id == item_id) {
            return Err(SkillsError::NotFound);
        }
        profiles::remove_item(&mut write, &draft, items, item_id).await
    }

    pub(crate) async fn move_item_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        item_id: i64,
        direction: Direction,
    ) -> Result<bool> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let mut items = profiles::items(write.sql(), draft.id).await?;
        let index = items
            .iter()
            .position(|item| item.id == item_id)
            .ok_or(SkillsError::NotFound)?;
        let target = match direction {
            Direction::Up => index.checked_sub(1),
            Direction::Down => Some(index + 1).filter(|target| *target < items.len()),
        };
        let Some(target) = target else {
            return Ok(false);
        };
        items.swap(index, target);
        profiles::resequence(&mut write, &draft, items).await?;
        Ok(true)
    }

    pub(crate) async fn add_selector_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        target: Target,
        check_position: bool,
    ) -> Result<Selector> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        if check_position {
            if let Target::Position(position_id) = target {
                let options =
                    positions::options(&self.workforce, write.sql().into(), scope, company_id)
                        .await?;
                if !options.iter().any(|option| option.id == position_id) {
                    return Err(SkillsError::PositionUnavailable);
                }
            }
        }
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let (selector_type, position_id) = match target {
            Target::Company => ("company", None),
            Target::Position(id) => ("position", Some(id)),
        };
        let existing = profiles::selectors(write.sql(), draft.id).await?;
        if existing
            .iter()
            .any(|selector| selector.selector_type != selector_type)
        {
            return Err(SkillsError::MixedSelectors);
        }
        if existing.iter().any(|selector| {
            selector.selector_type == selector_type && selector.position_id == position_id
        }) {
            return Err(SkillsError::DuplicateSelector);
        }
        profiles::insert_selector(&mut write, &draft, selector_type, position_id).await
    }

    pub(crate) async fn remove_selector_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        selector_id: i64,
    ) -> Result<()> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let selector = profiles::selectors(write.sql(), draft.id)
            .await?
            .into_iter()
            .find(|selector| selector.id == selector_id)
            .ok_or(SkillsError::NotFound)?;
        profiles::remove_selector(&mut write, &draft, selector).await
    }

    pub(crate) async fn discard_profile_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
    ) -> Result<()> {
        let mut write = self.guard_in(tx, scope, company_id, CATALOG_MANAGE).await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let items = profiles::items(write.sql(), draft.id).await?;
        let selectors = profiles::selectors(write.sql(), draft.id).await?;
        profiles::discard(&mut write, draft, items, selectors).await
    }

    pub(crate) async fn publish_profile_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        effective_from: Date,
        known_positions: Option<&[PositionOption]>,
    ) -> Result<Profile> {
        let mut write = self
            .guard_in(tx, scope, company_id, PROFILES_PUBLISH)
            .await?;
        let draft = profiles::lock_draft(&write, profile_id).await?;
        let items = profiles::items(write.sql(), draft.id).await?;
        let selectors = profiles::selectors(write.sql(), draft.id).await?;
        let fetched_positions = if known_positions.is_none()
            && selectors
                .iter()
                .any(|selector| selector.position_id.is_some())
        {
            Some(
                positions::options(&self.workforce, write.sql().into(), scope, company_id)
                    .await
                    .map_err(|_| SkillsError::PositionUnavailable)?,
            )
        } else {
            None
        };
        let resolved_positions = known_positions.or(fetched_positions.as_deref());
        profiles::validate_publishable(&write, &draft, &items, &selectors, resolved_positions)
            .await?;
        if !profiles::after_code_history(&write, &draft.code, effective_from).await? {
            return Err(SkillsError::NotAfterLatest);
        }
        if profiles::overlapping(&write, &draft, &selectors, effective_from).await? {
            return Err(SkillsError::OverlappingProfile);
        }
        let previous = profiles::lock_published(&write, &draft.code).await?;
        profiles::publish(&mut write, draft, previous, effective_from).await
    }

    pub(crate) async fn retire_profile_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        profile_id: i64,
        effective_to: Date,
    ) -> Result<Profile> {
        let mut write = self
            .guard_in(tx, scope, company_id, PROFILES_PUBLISH)
            .await?;
        let profile = profiles::lock(&write, profile_id)
            .await?
            .ok_or(SkillsError::NotFound)?;
        if profile.status != "published" {
            return Err(SkillsError::NotPublished);
        }
        if profile
            .effective_from
            .is_some_and(|from| effective_to < from)
        {
            return Err(SkillsError::InvalidDate);
        }
        profiles::retire(&mut write, profile, effective_to).await
    }

    pub(crate) async fn put_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        changes: &PolicyChanges,
    ) -> Result<Policy> {
        policy::validate(changes)?;
        let write = self.guard_in(tx, scope, company_id, POLICY_MANAGE).await?;
        policy::put(&self.settings, write.tx, scope, company_id, changes).await?;
        policy::get(&self.settings, write.sql(), scope, company_id).await
    }
}
