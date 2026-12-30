//! The History of a company's People references.
use crate::{contributions::PAGES, MANAGE};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{OwnRead, Page, Part, Rows},
    Result,
};

bilibi_authz::page_history!(
    "people/reference_data",
    PAGES,
    ["references"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(references(page)),
            hidden: &["entry_id"],
        },
        query: &[],
    }
);

/// A saved reference never changes; the page adds to the list.
const REFERENCES: &[Rows] = &[
    Rows::new(
        "people_reference_data_entry",
        "people_reference_data_entries",
        "Reference",
        "r.code || ' · ' || r.label",
    )
    .added(),
    Rows::new(
        "people_reference_data_alias",
        "people_reference_data_aliases",
        "Alias",
        "(SELECT e.label FROM people_reference_data_entries e WHERE e.id=r.entry_id)",
    )
    .added(),
    Rows::new(
        "people_reference_data_calendar_exception",
        "people_reference_data_calendar_overrides",
        "Calendar exception",
        "to_char(r.on_date, 'YYYY-MM-DD')",
    )
    .added(),
];

/// The company in the address. The page without one only chooses a company.
async fn references(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if page.id("company_id").is_none() {
        return Ok(vec![]);
    }
    page.parts(MANAGE, &[Part::new(&[MANAGE], REFERENCES)])
        .await
}
