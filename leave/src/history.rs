//! The History of the leave pages.
use crate::{
    agent::{facade, refusal},
    policy_web, web, POLICIES_MANAGE, REQUESTS_APPROVE, REQUEST_BACKDATE_DAYS_KEY, SELF_VIEW,
    WORKING_WEEKDAYS_KEY, YEAR_START_MONTH_KEY,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, CompanyPage, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

bilibi_authz::page_history!(
    "people/leave",
    web::PAGES,
    ["my", "requests"],
    Shows::None("Each leave request opens a page with History.")
);
bilibi_authz::page_history!(
    "people/leave",
    web::PAGES,
    ["record"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(request(page)),
            hidden: &[
                "approval_pending",
                "approval_request",
                "approval_round",
                "decided_by_user_id",
                "employee_id",
                "leave_type_id",
                "legacy_review_required",
            ],
        },
        query: &["company_id"],
    }
);
bilibi_authz::page_history!(
    "people/leave",
    policy_web::SERVICE,
    ["policies"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: POLICIES_MANAGE,
            parts: &[Part::new(&[POLICIES_MANAGE], POLICIES).settings(&[
                (YEAR_START_MONTH_KEY, "Leave year starts in month"),
                (WORKING_WEEKDAYS_KEY, "Working weekdays"),
                (REQUEST_BACKDATE_DAYS_KEY, "Days a request may be backdated"),
            ])],
            hidden: &[
                "employee_id",
                "entry_key",
                "leave_type_id",
                "policy_version",
                "source",
            ],
        },
        query: &["company_id"],
    }
);

const TYPE_NAME: &str =
    "(SELECT t.name FROM people_leave_catalog_types t WHERE t.id=r.leave_type_id)";
const POLICIES: &[Rows] = &[
    Rows::new(
        "people_leave_catalog_type",
        "people_leave_catalog_types",
        "Leave type",
        "r.code || ' · ' || r.name",
    ),
    Rows::new(
        "people_leave_policy",
        "people_leave_policies",
        "Policy",
        TYPE_NAME,
    )
    .added(),
    // The balance entries this page saves. A request saves its own, and the
    // request's page tells that story.
    Rows::new(
        "people_leave_ledger_entry",
        "people_leave_ledger_entries",
        "Leave balance",
        TYPE_NAME,
    )
    .about("r.employee_id")
    .only("r.source<>'request'")
    .latest("r.id")
    .added(),
];

/// The request, when the page's own read opens it: the employee's own, or one
/// in the approver's reach.
async fn request(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("id") else {
        return Ok(vec![]);
    };
    if !page.may_edit(&[SELF_VIEW, REQUESTS_APPROVE]).await? {
        return Ok(vec![]);
    }
    let found = facade()
        .map_err(operation_error)?
        .request(page.db, page.scope, page.company, id)
        .await
        .map_err(|error| operation_error(refusal(error)))?;
    Ok(vec![record(
        "people_leave_application",
        found.request.id,
        "Leave request",
        &[],
    )])
}
