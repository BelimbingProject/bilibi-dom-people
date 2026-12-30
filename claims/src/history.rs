//! The History of the claim pages.
use crate::{
    agent::{facade, refusal},
    operations_web, setup_web, APPROVE, CURRENCIES_KEY, MANAGE, REIMBURSE, SUBMIT,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, CompanyPage, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

bilibi_authz::page_history!(
    "people/claims",
    operations_web::SERVICE,
    ["list"],
    Shows::None("Each claim opens a page with History.")
);
bilibi_authz::page_history!(
    "people/claims",
    operations_web::SERVICE,
    ["record"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(claim(page)),
            hidden: &[
                "approval_pending",
                "approval_request",
                "approval_round",
                "claim_policy_id",
                "claim_type_id",
                "decided_by_actor_id",
                "employee_id",
                "handoff_batch_id",
                "reimbursed_by_actor_id",
                "submitted_by_actor_id",
                "withdrawn_by_actor_id",
            ],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "people/claims",
    setup_web::SERVICE,
    ["setup"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: MANAGE,
            parts: &[Part::new(&[MANAGE], SETUP).settings(&[(CURRENCIES_KEY, "Claim currencies")])],
            hidden: &["assignment_id", "category_id", "claim_type_id"],
        },
        query: &["company_id"],
    }
);

const TYPE_NAME: &str = "(SELECT t.code || ' · ' || t.name FROM people_claim_catalog_types t \
    WHERE t.id=r.claim_type_id)";
const SETUP: &[Rows] = &[
    Rows::new(
        "people_claim_catalog_group",
        "people_claim_catalog_groups",
        "Category",
        "r.code || ' · ' || r.name",
    ),
    Rows::new(
        "people_claim_catalog_type",
        "people_claim_catalog_types",
        "Claim type",
        "r.code || ' · ' || r.name",
    ),
    Rows::new(
        "people_claim_policy_version",
        "people_claim_policy_versions",
        "Policy",
        TYPE_NAME,
    )
    .added(),
    Rows::new(
        "people_claim_employee_enrolment",
        "people_claim_employee_enrolments",
        "Assignment",
        "r.code || ' · ' || r.name",
    ),
    Rows::new(
        "people_claim_assignment_type",
        "people_claim_assignment_types",
        "Assigned claim type",
        TYPE_NAME,
    )
    .added(),
    Rows::new(
        "people_claim_assignment_employee",
        "people_claim_assignment_employees",
        "Assigned employee",
        "(SELECT a.name FROM people_claim_employee_enrolments a WHERE a.id=r.assignment_id)",
    )
    .about("r.employee_id")
    .added(),
    // A member that was taken off an assignment.
    Rows::new(
        "people_claim_assignment_type",
        "people_claim_employee_enrolments",
        "Assigned claim type",
        "r.name",
    )
    .parts("assignment_id", &[]),
    Rows::new(
        "people_claim_assignment_employee",
        "people_claim_employee_enrolments",
        "Assigned employee",
        "r.name",
    )
    .parts("assignment_id", &[]),
];

/// The claim, when the page's own read opens it: the claimant's, or one in
/// the reviewer's reach.
async fn claim(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("id") else {
        return Ok(vec![]);
    };
    if !page.may_edit(&[SUBMIT, APPROVE, REIMBURSE]).await? {
        return Ok(vec![]);
    }
    let reviewer = page.holds(&[APPROVE]).await?;
    Ok(facade()
        .map_err(operation_error)?
        .requests(
            page.db,
            page.scope,
            page.company,
            reviewer,
            "",
            None,
            Some(id),
        )
        .await
        .map_err(|error| operation_error(refusal(error)))?
        .iter()
        .map(|row| record("people_claim_submission", row.request.id, "Claim", &[]))
        .collect())
}
