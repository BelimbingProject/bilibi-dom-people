//! The History of the attendance pages.
use crate::{
    agent_operations::attendance, settings_web, time_clocks_web, web, ADJUSTMENTS_APPROVE,
    ADJUSTMENT_WINDOW_KEY, ALLOWANCES_MANAGE, CLOCKS_MANAGE, LOCATION_REQUIRED_KEY, MAX_SHIFT_KEY,
    PUNCHES_MANAGE, ROSTER_MANAGE, RULES_MANAGE, SELF_CLOCK_KEY, SELF_VIEW, TIMEZONE_KEY,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_database::Error;
use bilibi_people_workforce::{
    history::{record, CompanyPage, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

const COMPANY: &[&str] = &["company_id"];
const CORRECTION: &str = "people_attendance_correction";
const ROSTER: &str = "people_attendance_roster_entry";

bilibi_authz::page_history!(
    "people/attendance",
    settings_web::PAGES,
    ["rules"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: RULES_MANAGE,
            parts: &[Part::new(&[RULES_MANAGE], &[]).settings(&[
                (TIMEZONE_KEY, "Attendance time zone"),
                (SELF_CLOCK_KEY, "Employee clocking"),
                (MAX_SHIFT_KEY, "Longest shift in hours"),
                (LOCATION_REQUIRED_KEY, "Clocking location required"),
                (ADJUSTMENT_WINDOW_KEY, "Adjustment window in days"),
            ])],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    settings_web::PAGES,
    ["shifts"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: RULES_MANAGE,
            parts: &[Part::new(
                &[RULES_MANAGE],
                &[Rows::new(
                    "people_attendance_shift_definition",
                    "people_attendance_shift_definitions",
                    "Shift",
                    "r.code || ' · ' || r.name",
                )],
            )],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    settings_web::PAGES,
    ["locations"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: RULES_MANAGE,
            parts: &[Part::new(
                &[RULES_MANAGE],
                &[Rows::new(
                    "people_attendance_clocking_location",
                    "people_attendance_clocking_locations",
                    "Clocking location",
                    "r.code || ' · ' || r.name",
                )],
            )],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    settings_web::PAGES,
    ["allowances"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: ALLOWANCES_MANAGE,
            parts: &[Part::new(
                &[ALLOWANCES_MANAGE],
                &[Rows::new(
                    "people_attendance_allowance_policy",
                    "people_attendance_allowance_policies",
                    "Allowance rule",
                    "r.code || ' · ' || r.name || ' · ' || to_char(r.effective_from, 'YYYY-MM-DD')",
                )],
            )],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    time_clocks_web::PAGES,
    ["clocks"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: CLOCKS_MANAGE,
            parts: &[Part::new(
                &[CLOCKS_MANAGE],
                &[Rows::new(
                    "people_attendance_time_clock",
                    "people_attendance_time_clocks",
                    "Time clock",
                    "r.name",
                )],
            )],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    web::PAGES,
    ["rosters"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(roster(page)),
            hidden: &[
                "employee_id",
                "published_by_user_id",
                "published_shift",
                "published_shift_template_id",
                "published_timezone",
                "revision",
                "updated_by_user_id",
            ],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    web::PAGES,
    ["approvals"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: ADJUSTMENTS_APPROVE,
            parts: &[Part::new(&[ADJUSTMENTS_APPROVE], &[CORRECTIONS]).team()],
            hidden: CORRECTION_HIDDEN,
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    web::PAGES,
    ["punches"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(punches(page)),
            hidden: &[
                "clocking_location_id",
                "day_id",
                "employee_id",
                "event_key",
                "latitude",
                "longitude",
                "on_date",
                "removed_by_change_id",
                "time_clock_employee_number",
                "time_clock_id",
            ],
        },
        query: &["company_id", "employee_id", "date"],
    }
);
bilibi_authz::page_history!(
    "people/attendance",
    web::my::PAGES,
    ["my"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(own_requests(page)),
            hidden: CORRECTION_HIDDEN,
        },
        query: &[],
    }
);

const CORRECTIONS: Rows = Rows::new(
    CORRECTION,
    "people_attendance_corrections",
    "Missed punch",
    "to_char(r.on_date, 'YYYY-MM-DD')",
)
.about("r.employee_id");
/// The heading names the employee and the entry names who decided.
const CORRECTION_HIDDEN: &[&str] = &[
    "applied_clock_event_id",
    "approval_pending",
    "approval_request",
    "approval_round",
    "decided_by_user_id",
    "employee_id",
    "requested_by_user_id",
];

/// The planner's team. An entry that was taken off the roster has no row any
/// more, so the employee and date in the change name it.
async fn roster(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if !page.may_edit(&[ROSTER_MANAGE]).await? || !page.holds(&[ROSTER_MANAGE]).await? {
        return Ok(vec![]);
    }
    let client = page.db.get().await.map_err(Error::from)?;
    let team = attendance()
        .map_err(operation_error)?
        .workforce
        .team_ids(&**client, page.scope, page.company)
        .await?;
    let entries = Rows::new(
        ROSTER,
        "people_attendance_roster_entries",
        "Roster",
        "to_char(r.on_date, 'YYYY-MM-DD')",
    )
    .about("r.employee_id")
    .says(&["company_id", "employee_id", "on_date"])
    .added();
    let mut sets = page.rows(&[entries], team.as_deref()).await?;
    let gone = || {
        TrailSet::new(ROSTER, "Roster", &["on_date"])
            .holding("company_id", page.company)
            .overriding()
    };
    let (everyone, planned) = match team {
        Some(team) => (false, team),
        None => (true, planned(&page).await?),
    };
    sets.extend(page.labels(planned).await?.into_iter().map(|(id, name)| {
        let mut set = gone().holding("employee_id", id);
        set.title = format!("Roster · {name}");
        set
    }));
    // An employee with no other entry left goes without a name.
    if everyone {
        sets.push(gone());
    }
    Ok(sets)
}

/// The employees planned last, for the names of entries that are gone.
async fn planned(page: &Page<'_>) -> Result<Vec<i64>> {
    let client = page.db.get().await.map_err(Error::from)?;
    Ok(client
        .query(
            "SELECT employee_id FROM people_attendance_roster_entries \
             WHERE tenant_id=$1 AND company_id=$2 GROUP BY 1 ORDER BY max(updated_at) DESC LIMIT 200",
            &[&page.scope.tenant(), &page.company],
        )
        .await
        .map_err(Error::from)?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// The corrections of the one day the page shows, and the punches they moved.
async fn punches(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let (Some(employee), Some(date)) = (
        page.id("employee_id"),
        page.value("date").and_then(|date| date.parse().ok()),
    ) else {
        return Ok(vec![]);
    };
    if !page.may_edit(&[PUNCHES_MANAGE]).await? {
        return Ok(vec![]);
    }
    let client = page.db.get().await.map_err(Error::from)?;
    let day = attendance()
        .map_err(operation_error)?
        .punch_day_on(&**client, page.scope, page.company, employee, date, false)
        .await
        .map_err(|error| operation_error(crate::settings_agent::refusal(error)))?;
    let Some(row) = client
        .query_opt(
            "SELECT id FROM people_attendance_daily_summaries \
             WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND on_date=$4::text::date",
            &[
                &page.scope.tenant(),
                &page.company,
                &employee,
                &date.to_string(),
            ],
        )
        .await
        .map_err(Error::from)?
    else {
        return Ok(vec![]);
    };
    let id: i64 = row.get(0);
    let mut sets = vec![
        TrailSet::new("people_attendance_punch_change", "Correction", &[])
            .holding("day_id", id)
            .overriding(),
        record("people_attendance_daily_summary", id, "Worked time", &[]),
    ];
    sets.extend(day.punches.iter().map(|punch| {
        record(
            "people_attendance_clock_fact",
            punch.id,
            crate::breaks::punch_label(punch.event_type.as_str()),
            &[],
        )
    }));
    Ok(sets)
}

/// The signed-in employee's own requests, as the page lists them.
async fn own_requests(page: Page<'_>) -> Result<Vec<TrailSet>> {
    if !page.may_edit(&[SELF_VIEW]).await? {
        return Ok(vec![]);
    }
    Ok(attendance()
        .map_err(operation_error)?
        .self_adjustments(page.db, page.scope, page.company)
        .await
        .map_err(|error| operation_error(crate::settings_agent::refusal(error)))?
        .iter()
        .map(|request| record(CORRECTION, request.id, "Missed punch", &[&request.on_date]))
        .collect())
}
