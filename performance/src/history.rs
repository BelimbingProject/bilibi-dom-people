//! The History of the performance pages.
use crate::{
    agent::{facade, refusal},
    contributions::PAGES,
    tables::Table,
    PageOptions, Review, DESCRIPTIONS_MANAGE, KPIS_APPROVE, KPIS_REVIEW, KPIS_SUBMIT,
    REVIEWS_APPROVE, REVIEWS_SUBMIT, SELF_VIEW,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_database::Error;
use bilibi_people_workforce::{
    history::{record, OwnRead, Page, Rows},
    operation_error, Result,
};

/// What the page shows by name or not at all.
const HIDDEN: &[&str] = &[
    "definition_id",
    "definition_version",
    "description_id",
    "employee_id",
    "position_version",
    "published_by_user_id",
    "released_by_user_id",
    "review_id",
    "reviewed_by_user_id",
    "supersedes_id",
];

bilibi_authz::page_history!(
    "people/performance",
    PAGES,
    ["reviews"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(planning(page)),
            hidden: HIDDEN,
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "people/performance",
    PAGES,
    ["my"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(own_responses(page)),
            hidden: HIDDEN,
        },
        query: &[],
    }
);

/// A later version changes what an earlier one said, so it counts as a change.
fn version(set: TrailSet, later: bool) -> TrailSet {
    if later {
        set.overriding()
    } else {
        set
    }
}

/// The records the page lists for this reader, each to whoever may edit that
/// kind. Never a record about the reader before it is released.
async fn planning(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let performance = facade().map_err(operation_error)?;
    let refused = |error| operation_error(refusal(error));
    let written = performance
        .reviews(
            page.db,
            page.scope,
            page.company,
            PageOptions {
                page: 1,
                page_size: 100,
            },
        )
        .await
        .map_err(refused)?;
    let planned = performance
        .planning_records(page.db, page.scope, page.company)
        .await
        .map_err(refused)?;
    let reviews: Vec<&Review> = written
        .rows
        .iter()
        .chain(&planned.drafts)
        .chain(&planned.prior_reviews)
        .collect();
    let names = page
        .labels(
            reviews
                .iter()
                .map(|row| row.employee_id)
                .chain(planned.targets.iter().map(|row| row.employee_id))
                .chain(planned.observations.iter().map(|row| row.employee_id))
                .collect(),
        )
        .await?;
    let name = |id: i64| names.get(&id).map_or("", String::as_str);
    let mut sets = Vec::new();
    if page.may_edit(&[REVIEWS_SUBMIT, REVIEWS_APPROVE]).await? {
        sets.extend(reviews.iter().map(|row| {
            version(
                record(
                    Table::Review.name(),
                    row.id,
                    "Review",
                    &[name(row.employee_id), &row.period_end],
                ),
                row.supersedes_id.is_some(),
            )
        }));
    }
    if page.may_edit(&[REVIEWS_SUBMIT]).await? {
        sets.extend(planned.observations.iter().map(|row| {
            version(
                record(
                    Table::Observation.name(),
                    row.id,
                    "Evidence",
                    &[name(row.employee_id), &row.window_end],
                ),
                row.supersedes_id.is_some(),
            )
        }));
    }
    if page
        .may_edit(&[KPIS_SUBMIT, KPIS_REVIEW, KPIS_APPROVE])
        .await?
    {
        sets.extend(planned.targets.iter().map(|row| {
            version(
                record(
                    Table::Target.name(),
                    row.id,
                    "Target",
                    &[name(row.employee_id), &row.period_end],
                ),
                row.supersedes_id.is_some(),
            )
        }));
    }
    if page.may_edit(&[KPIS_SUBMIT]).await? {
        sets.extend(planned.definitions.iter().map(|row| {
            version(
                record(Table::Definition.name(), row.id, "Measure", &[&row.name]),
                row.version > 1,
            )
        }));
    }
    if page.may_edit(&[DESCRIPTIONS_MANAGE]).await? {
        sets.extend(planned.descriptions.iter().map(|row| {
            version(
                record(
                    Table::Description.name(),
                    row.id,
                    "Position description",
                    &[&row.code],
                ),
                row.version > 1,
            )
        }));
    }
    Ok(sets)
}

const RESPONSES: &[Rows] = &[Rows::new(
    Table::Response.name(),
    Table::Response.name(),
    "Response to review",
    "(SELECT to_char(v.period_end, 'YYYY-MM-DD') FROM people_performance_appraisals v \
     WHERE v.id=r.review_id)",
)
.within("r.employee_id")
.added()];

/// The employee's own responses. What a review said before it was released is
/// not the employee's to see.
async fn own_responses(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if !page.holds(&[SELF_VIEW]).await? {
        return Ok(vec![]);
    }
    let own = {
        let client = page.db.get().await.map_err(Error::from)?;
        facade()
            .map_err(operation_error)?
            .workforce
            .self_employee(&**client, page.scope, page.company)
            .await?
            .employee_id
    };
    page.within(RESPONSES, own).await
}
