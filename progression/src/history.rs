//! The History of the progression pages.
use crate::{contributions::PAGES, POLICY_MANAGE, POLICY_VIEW};
use bilibi_authz::history::Shows;
use bilibi_people_workforce::history::{CompanyPage, Part, Rows};

bilibi_authz::page_history!(
    "people/progression",
    PAGES,
    ["policies"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: POLICY_VIEW,
            parts: &[Part::new(
                &[POLICY_MANAGE],
                &[Rows::new(
                    "people_progression_policy_versions",
                    "people_progression_policy_versions",
                    "Policy",
                    "r.code || ' · ' || r.name || ' · version ' || r.version",
                )
                .added()],
            )],
            hidden: &["published_by_user_id"],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "people/progression",
    PAGES,
    ["my"],
    Shows::None("Shows the employee's standing. Nothing is edited here.")
);
