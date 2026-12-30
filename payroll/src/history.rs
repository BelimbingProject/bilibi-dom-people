//! The History of the payroll pages.
//!
//! Payroll refuses a session that acts for somebody else and an archived
//! company, so every page asks Payroll before it lists anything.
use crate::{
    agent::facade, store::Kind, web, ATTENDANCE_MAPPINGS_MANAGE, COUNTRY_KEY, CURRENCIES_KEY,
    MANAGE, VIEW,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

bilibi_authz::page_history!(
    "people/payroll",
    web::PAGES,
    ["setup"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(setup(page)),
            // Locking belongs to Runs, and a snapshot is a whole document.
            hidden: &[
                "classification_id",
                "employee_id",
                "item_id",
                "locked_at",
                "locked_by_actor_id",
                "period_id",
                "snapshot",
            ],
        },
        query: &["company_id"],
    }
);
bilibi_authz::page_history!(
    "people/payroll",
    web::PAGES,
    ["attendance_mappings"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(attendance_mappings(page)),
            hidden: &["item_id"],
        },
        query: &["company_id"],
    }
);
bilibi_authz::page_history!(
    "people/payroll",
    web::RUN_PAGES,
    ["runs"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(run(page)),
            // The frozen snapshots are whole documents, not changes.
            hidden: &[
                "approval_pending",
                "approval_request",
                "approval_round",
                "artifact_id",
                "employee_id",
                "evidence",
                "item_id",
                "legacy_review_required",
                "locked_by_actor_id",
                "period_id",
                "run_id",
                "snapshot",
                "source_key",
            ],
        },
        query: &["company_id", "run_id"],
    }
);

const ITEM_NAME: &str = "(SELECT i.name FROM people_payroll_items i WHERE i.id=r.item_id)";
/// Setup records are only ever added, each from a date.
const SETUP: &[Rows] = &[
    setup_rows(
        Kind::Classification,
        "Classification",
        "r.code || ' · ' || r.name",
    ),
    setup_rows(Kind::Item, "Pay item", "r.code || ' · ' || r.name"),
    setup_rows(Kind::Period, "Pay period", "r.code"),
    setup_rows(Kind::Mapping, "Pay item mapping", ITEM_NAME),
    setup_rows(Kind::EmployeeRate, "Employee rate", ITEM_NAME).about("r.employee_id"),
    Rows::new(
        Kind::Run.table(),
        Kind::Run.table(),
        "Payroll run",
        "(SELECT p.code FROM people_payroll_pay_windows p WHERE p.id=r.period_id)",
    )
    .added(),
];
const RUN: &[Rows] = &[
    Rows::new(
        Kind::Contribution.table(),
        Kind::Contribution.table(),
        "Pay entry",
        "(SELECT i.name FROM people_payroll_items i WHERE i.id=r.item_id) || ' · ' || \
         to_char(r.on_date, 'YYYY-MM-DD')",
    )
    .about("r.employee_id")
    .within("r.run_id")
    .added(),
    Rows::new(
        Kind::Calculation.table(),
        Kind::Calculation.table(),
        "Calculation",
        "''",
    )
    .within("r.run_id"),
    Rows::new(
        Kind::Decision.table(),
        Kind::Decision.table(),
        "Decision",
        "''",
    )
    .within("r.run_id")
    .added(),
    Rows::new(
        Kind::Document.table(),
        Kind::Document.table(),
        "Document",
        "''",
    )
    .about("r.employee_id")
    .within("r.run_id")
    .added(),
];

const fn setup_rows(kind: Kind, title: &'static str, name: &'static str) -> Rows {
    Rows::new(kind.table(), kind.table(), title, name).added()
}

/// Whether Payroll opens the page and lets the reader edit it.
async fn admits(page: Page<'_>, opens: &str, edits: &str) -> Result<bool> {
    Ok(facade()
        .map_err(operation_error)?
        .allowed(page.db, page.scope, page.company, opens)
        .await
        && page.may_edit(&[edits]).await?)
}

async fn setup(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if !admits(page, VIEW, MANAGE).await? {
        return Ok(vec![]);
    }
    let mut sets = page
        .parts(
            VIEW,
            &[Part::new(&[MANAGE], SETUP).settings(&[
                (COUNTRY_KEY, "Payroll country"),
                (CURRENCIES_KEY, "Payroll currencies"),
            ])],
        )
        .await?;
    // The page keeps the elected schedule from a reader who may only view pay.
    if page.holds(&[MANAGE]).await? {
        sets.extend(
            page.parts(
                VIEW,
                &[Part::new(&[MANAGE], &[])
                    .settings(&[(crate::schedule::KEY, "Statutory schedule")])],
            )
            .await?,
        );
    }
    Ok(sets)
}

async fn attendance_mappings(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if !admits(page, ATTENDANCE_MAPPINGS_MANAGE, ATTENDANCE_MAPPINGS_MANAGE).await? {
        return Ok(vec![]);
    }
    page.rows(
        &[setup_rows(
            Kind::AttendanceMapping,
            "Attendance mapping",
            "r.attendance_rule_code || ' · ' || \
             (SELECT i.name FROM people_payroll_items i WHERE i.id=r.item_id)",
        )],
        None,
    )
    .await
}

/// The open run. The list of runs has nothing to edit.
async fn run(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("run_id") else {
        return Ok(vec![]);
    };
    if !admits(page, VIEW, MANAGE).await? {
        return Ok(vec![]);
    }
    let run = facade()
        .map_err(operation_error)?
        .run(page.db, page.scope, page.company, id)
        .await
        .map_err(|error| operation_error(crate::agent::refusal(error)))?;
    let mut sets = vec![record(Kind::Run.table(), run.id, "Payroll run", &[])];
    sets.extend(page.within(RUN, run.id).await?);
    Ok(sets)
}
