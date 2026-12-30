//! The History of the employee pages.
use crate::{
    agent::{facade, refusal},
    contributions::PAGES,
    MANAGE, REVIEW,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, OwnRead, Page, Rows},
    operation_error, Result, EMPLOYMENT_MANAGE, EMPLOYMENT_VIEW,
};

bilibi_authz::page_history!(
    "people/employee_workspace",
    PAGES,
    ["employees"],
    Shows::None("Each employee opens a page with History.")
);
bilibi_authz::page_history!(
    "people/employee_workspace",
    PAGES,
    ["employee"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(employee(page)),
            hidden: &[
                "affiliation_id",
                "employee_id",
                "metadata",
                "person_id",
                "requested_by_actor_id",
                "reviewed_by_actor_id",
            ],
        },
        query: &["company_id"],
    }
);

const FACTS: &[Rows] = &[
    Rows::new(
        "people_employee_workspace_profile",
        "people_employee_workspace_profiles",
        "Work profile",
        "''",
    )
    .within("r.employee_id")
    .added(),
    Rows::new(
        "people_employee_access",
        "people_employee_accesses",
        "Portal access",
        "''",
    )
    .within("r.employee_id")
    .added(),
];
const REQUESTS: &[Rows] = &[Rows::new(
    "people_employee_change_request",
    "people_employee_change_requests",
    "Change request",
    "''",
)
.within("r.employee_id")];

/// Each card of the page to whoever may edit it, for an employee the page's
/// own read opens.
async fn employee(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("id") else {
        return Ok(vec![]);
    };
    facade()
        .map_err(operation_error)?
        .employee(page.db, page.scope, page.company, id)
        .await
        .map_err(|error| operation_error(refusal(error)))?;
    let mut sets = Vec::new();
    // The page itself withholds employment facts without this permission.
    if page.holds(&[EMPLOYMENT_VIEW]).await? && page.may_edit(&[EMPLOYMENT_MANAGE]).await? {
        sets.push(record("people_workforce_employment", id, "Employment", &[]));
    }
    if page.may_edit(&[MANAGE]).await? {
        sets.extend(page.within(FACTS, id).await?);
    }
    if page.may_edit(&[MANAGE, REVIEW]).await? {
        sets.extend(page.within(REQUESTS, id).await?);
    }
    Ok(sets)
}
