//! The History of the skills pages.
use crate::{
    agent::{facade, refusal},
    pk4, pk5, pk6, policy, ActionGroup, AssessmentFilters, ACTIONS_APPROVE, ACTIONS_MANAGE,
    ACTIONS_UPDATE, ACTIONS_VIEW, ASSESSMENTS_APPROVE, ASSESSMENTS_REVIEW, ASSESSMENTS_SUBMIT,
    CATALOG_MANAGE, CATALOG_VIEW, POLICY_MANAGE, PROFILES_PUBLISH, REASSESSMENTS_EXECUTE,
    REASSESSMENTS_SUBMIT,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, CompanyPage, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

const COMPANY: &[&str] = &["company_id"];
const ITEM: &str = "people_skill_profile_item";
const SELECTOR: &str = "people_skill_profile_selector";
const SKILL_NAME: &str = "(SELECT k.name FROM people_skills k WHERE k.id=r.skill_id)";

bilibi_authz::page_history!(
    "people/skills",
    pk4::PAGES,
    ["catalog"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: CATALOG_VIEW,
            parts: &[Part::new(
                &[CATALOG_MANAGE],
                &[
                    Rows::new(
                        "people_skill_category",
                        "people_skill_categories",
                        "Category",
                        "r.code || ' · ' || r.name",
                    ),
                    Rows::new(
                        "people_skill",
                        "people_skills",
                        "Skill",
                        "r.code || ' · ' || r.name",
                    ),
                    Rows::new(
                        "people_skill_scale",
                        "people_skill_scales",
                        "Scale",
                        "r.code || ' · version ' || r.version",
                    ),
                    Rows::new(
                        "people_skill_scale_level",
                        "people_skill_scales",
                        "Scale level",
                        "r.code || ' · version ' || r.version",
                    )
                    .parts("scale_id", &["name"]),
                ],
            )],
            hidden: &["category_id"],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/skills",
    pk4::PAGES,
    ["profile"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(profile(page)),
            hidden: &["scale_id", "skill_id"],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/skills",
    pk6::PAGES,
    ["policy"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: POLICY_MANAGE,
            parts: &[
                Part::new(&[POLICY_MANAGE], &[]).settings(&[
                    setting(policy::REASSESSMENT_DUE_DAYS),
                    setting(policy::DEFAULT_REASSESSMENT_MONTHS),
                    setting(policy::REMINDER_WINDOW_DAYS),
                    setting(policy::BACKUP_MINIMUM),
                    setting(policy::MULTIPLIER_CRITICAL),
                    setting(policy::MULTIPLIER_ESSENTIAL),
                    setting(policy::MULTIPLIER_DEVELOPMENT),
                ]),
                Part::new(
                    &[CATALOG_MANAGE],
                    &[Rows::new(
                        "people_skill_action_type",
                        "people_skill_action_types",
                        "Action type",
                        "r.code || ' · ' || r.name",
                    )],
                ),
            ],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/skills",
    pk6::PAGES,
    ["actions"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(actions(page)),
            hidden: &[
                "action_type_id",
                "approved_by_user_id",
                "employee_id",
                "employee_name",
                "post_assessment_id",
                "skill_id",
                "source_assessment_id",
            ],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/skills",
    pk5::PAGES,
    ["assessments"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(assessments(page)),
            hidden: &[
                "assessment_id",
                "assessor_user_id",
                "cancelled_by_user_id",
                "employee_id",
                "finalized_by_user_id",
                "performed_by_user_id",
                "profile_id",
                "requested_by_user_id",
                "reviewed_by_user_id",
                "scale_id",
                "skill_id",
                "supersedes_assessment_id",
            ],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/skills",
    pk5::PAGES,
    ["my"],
    Shows::None("Shows the employee's own levels, which others record on Assessments.")
);

const fn setting(key: policy::Key) -> (&'static str, &'static str) {
    (key.key, key.label)
}

/// One profile version with the skills and positions it holds, those taken
/// out of a draft included.
async fn profile(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("id") else {
        return Ok(vec![]);
    };
    if !page.may_edit(&[CATALOG_MANAGE, PROFILES_PUBLISH]).await? {
        return Ok(vec![]);
    }
    let found = facade()
        .map_err(operation_error)?
        .get_profile(page.db, page.scope, page.company, id)
        .await
        .map_err(|error| operation_error(refusal(error)))?;
    let id = found.profile.id;
    let mut sets = vec![record("people_skill_profile", id, "Profile", &[])];
    sets.extend(
        page.within(
            &[Rows::new(
                ITEM,
                "people_skill_profile_items",
                "Required skill",
                SKILL_NAME,
            )
            .within("r.profile_id")
            .says(&["profile_id"])
            .added()],
            id,
        )
        .await?,
    );
    sets.push(
        TrailSet::new(ITEM, "Required skill", &[])
            .holding("profile_id", id)
            .overriding(),
    );
    sets.push(
        TrailSet::new(SELECTOR, "Applies to", &[])
            .holding("profile_id", id)
            .overriding(),
    );
    Ok(sets)
}

/// The actions the page lists: within reach for a manager or approver, owned
/// ones for the person doing them.
async fn actions(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let skills = facade().map_err(operation_error)?;
    let refused = |error| operation_error(refusal(error));
    if !page.holds(&[ACTIONS_VIEW]).await? {
        return Ok(vec![]);
    }
    let wide = page.may_edit(&[ACTIONS_MANAGE, ACTIONS_APPROVE]).await?;
    if !wide && !page.holds(&[ACTIONS_UPDATE]).await? {
        return Ok(vec![]);
    }
    let mut sets = Vec::new();
    for group in [ActionGroup::Open, ActionGroup::Closed] {
        let rows = if wide {
            skills
                .list_actions(page.db, page.scope, page.company, group)
                .await
        } else {
            skills
                .owned_actions(page.db, page.scope, page.company, group)
                .await
        }
        .map_err(refused)?;
        sets.extend(rows.iter().map(|row| {
            record(
                "people_skill_action",
                row.action.id,
                "Action",
                &[
                    &row.action.employee_name,
                    row.skill_name.as_deref().unwrap_or(""),
                ],
            )
        }));
    }
    Ok(sets)
}

/// The assessments in the register and the reader's queues, and the pending
/// reassessment requests.
async fn assessments(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let skills = facade().map_err(operation_error)?;
    let refused = |error| operation_error(refusal(error));
    let mut sets = Vec::new();
    if page
        .may_edit(&[ASSESSMENTS_SUBMIT, ASSESSMENTS_REVIEW, ASSESSMENTS_APPROVE])
        .await?
    {
        let mut rows = skills
            .list_assessments(
                page.db,
                page.scope,
                page.company,
                &AssessmentFilters::default(),
            )
            .await
            .map_err(refused)?;
        let queue = skills
            .assessment_queue(page.db, page.scope, page.company)
            .await
            .map_err(refused)?;
        rows.extend(queue.review);
        rows.extend(queue.finalize);
        rows.extend(queue.returned);
        rows.sort_by_key(|row| row.assessment.id);
        rows.dedup_by_key(|row| row.assessment.id);
        sets.extend(rows.iter().map(|row| {
            record(
                "people_skill_assessment",
                row.assessment.id,
                "Assessment",
                &[&row.employee_name, row.skill_name.as_deref().unwrap_or("")],
            )
        }));
    }
    if page
        .holds(&[REASSESSMENTS_EXECUTE, REASSESSMENTS_SUBMIT])
        .await?
    {
        sets.extend(
            skills
                .pending_reassessments(page.db, page.scope, page.company)
                .await
                .map_err(refused)?
                .iter()
                .map(|row| {
                    record(
                        "people_skill_reassessment_request",
                        row.request.id,
                        "Reassessment request",
                        &[&row.employee_name, row.skill_name.as_deref().unwrap_or("")],
                    )
                }),
        );
    }
    Ok(sets)
}
