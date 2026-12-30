//! The History of the Organisation page.
use crate::{contributions::PAGES, MANAGE, VIEW};
use bilibi_authz::history::Shows;
use bilibi_people_workforce::history::{CompanyPage, Part, Rows};

/// A position names no tenant of its own; its company does.
const POSITIONS: &str = "(SELECT p.*, c.tenant_id FROM people_positions p \
    JOIN companies c ON c.id=p.company_id)";

bilibi_authz::page_history!(
    "people/organisation",
    PAGES,
    ["explorer"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: VIEW,
            parts: &[Part::new(
                &[MANAGE],
                &[
                    Rows::new("people_position", POSITIONS, "Position", "r.code"),
                    Rows::new(
                        "people_position_revision",
                        POSITIONS,
                        "Position title",
                        "r.code",
                    )
                    .latest("r.id")
                    .parts("position_id", &[]),
                    Rows::new(
                        "people_position_placement",
                        "(SELECT a.*, p.company_id, c.tenant_id FROM people_position_placements a \
                          JOIN people_positions p ON p.id=a.position_id \
                          JOIN companies c ON c.id=p.company_id)",
                        "Assignment",
                        "(SELECT p.code FROM people_positions p WHERE p.id=r.position_id)",
                    )
                    .about("r.employee_id")
                    .says(&["position_id"])
                    // A placement ends in place and keeps no time of saving.
                    .latest("coalesce(r.effective_to, r.effective_from)")
                    .added(),
                ],
            )],
            hidden: &["employee_id"],
        },
        query: &["company_id"],
    }
);
