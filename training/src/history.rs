//! The History of the training pages.
use crate::{
    governance::CURRENCIES_KEY,
    learning_agent::{facade, refusal},
    web_catalog, web_effectiveness, web_learning, web_records, LearningAudience, BUDGETS_MANAGE,
    BUDGETS_VIEW, COURSES_MANAGE, COURSES_VIEW, EFFECTIVENESS_VIEW, EVALUATION_POLICY_MANAGE,
    EVIDENCE_MANAGE, PLANS_APPROVE, PLANS_SUBMIT, RECORDS_MANAGE, RECORDS_VIEW, REQUESTS_APPROVE,
    REQUESTS_RECOMMEND, REQUESTS_REVIEW, REQUESTS_SUBMIT, REQUESTS_VIEW, SESSIONS_MANAGE,
    SESSIONS_VIEW,
};
use bilibi_authz::history::{Shows, TrailSet};
use bilibi_people_workforce::{
    history::{record, CompanyPage, OwnRead, Page, Part, Rows},
    operation_error, Result,
};

const COMPANY: &[&str] = &["company_id"];
const PLAN_HIDDEN: &[&str] = &[
    "manager_employee_id",
    "plan_id",
    "prior_plan_id",
    "request_id",
];

bilibi_authz::page_history!(
    "people/training",
    web_catalog::PAGES,
    ["courses"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: COURSES_VIEW,
            parts: &[Part::new(
                &[COURSES_MANAGE],
                &[Rows::new(
                    "people_training_course",
                    "people_training_courses",
                    "Course",
                    "r.code || ' · ' || r.name",
                )],
            )],
            hidden: &[],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_catalog::PAGES,
    ["sessions"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: SESSIONS_VIEW,
            parts: &[Part::new(
                &[SESSIONS_MANAGE],
                &[
                    Rows::new(
                        "people_training_event",
                        "people_training_events",
                        "Event",
                        "r.name",
                    )
                    .added(),
                    Rows::new(
                        "people_training_session_run",
                        "people_training_session_runs",
                        "Session",
                        "r.name",
                    )
                    .added(),
                ],
            )],
            hidden: &["course_id", "event_id"],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_records::PAGES,
    ["records"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: RECORDS_VIEW,
            parts: &[
                Part::new(
                    &[RECORDS_MANAGE],
                    &[Rows::new(
                        "people_training_attendance_fact",
                        "people_training_attendance_facts",
                        "Attendance",
                        SESSION_NAME,
                    )
                    .about("r.employee_id")
                    .added()],
                ),
                Part::new(
                    &[EVIDENCE_MANAGE],
                    &[Rows::new(
                        "people_training_evidence",
                        "(SELECT e.*, f.employee_id, f.session_id FROM people_training_evidence e \
                          JOIN people_training_attendance_facts f ON f.id=e.fact_id)",
                        "Evidence",
                        SESSION_NAME,
                    )
                    .about("r.employee_id")
                    .added()],
                ),
            ],
            hidden: &["employee_id", "import_key", "session_id"],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_records::PAGES,
    ["my", "team"],
    Shows::None("Shows attendance and evidence, which are recorded on Training records.")
);
bilibi_authz::page_history!(
    "people/training",
    web_learning::PAGES,
    ["requests"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(request(page)),
            hidden: &["budget_policy_id", "course_id", "employee_id", "request_id"],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_learning::PAGES,
    ["plans"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(plans(page, LearningAudience::Team, PLANS_SUBMIT)),
            hidden: PLAN_HIDDEN,
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_learning::PAGES,
    ["plan-reviews"],
    Shows::Owner {
        owner: &OwnRead {
            read: |page| Box::pin(plans(page, LearningAudience::Hr, PLANS_APPROVE)),
            hidden: PLAN_HIDDEN,
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_learning::PAGES,
    ["budgets"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: BUDGETS_VIEW,
            parts: &[Part::new(
                &[BUDGETS_MANAGE],
                &[Rows::new(
                    "people_training_budget_policy",
                    "people_training_budget_policies",
                    "Budget",
                    "r.currency || ' · ' || to_char(r.effective_from, 'YYYY-MM-DD')",
                )
                .added()],
            )
            .settings(&[(CURRENCIES_KEY, "Learning currencies")])],
            hidden: &["supersedes_id"],
        },
        query: COMPANY,
    }
);
bilibi_authz::page_history!(
    "people/training",
    web_effectiveness::PAGES,
    ["effectiveness"],
    Shows::Owner {
        owner: &CompanyPage {
            opens: EFFECTIVENESS_VIEW,
            parts: &[Part::new(
                &[EVALUATION_POLICY_MANAGE],
                &[Rows::new(
                    "people_training_evaluation_policy",
                    "people_training_evaluation_policies",
                    "Evaluation policy",
                    "'version ' || r.version",
                )
                .added()],
            )
            .settings(&[
                (
                    "people.training.evaluation.evaluation_days",
                    "Evaluation due days"
                ),
                (
                    "people.training.evaluation.reminder_days",
                    "Evaluation reminder lead"
                ),
                (
                    "people.training.evaluation.minimum_cohort",
                    "Effectiveness disclosure minimum",
                ),
                (
                    "people.training.evaluation.report_months",
                    "Effectiveness reporting period",
                ),
                (
                    "people.training.evaluation.report_grace_days",
                    "Effectiveness answer grace",
                ),
                (
                    "people.training.evaluation.checkpoints",
                    "Effectiveness checkpoints",
                ),
            ])],
            hidden: &[],
        },
        query: COMPANY,
    }
);

const SESSION_NAME: &str =
    "(SELECT s.name FROM people_training_session_runs s WHERE s.id=r.session_id)";

/// The open request, when one of the reader's registers holds it. The list
/// has no History: each request opens a page with History.
async fn request(page: Page<'_>) -> Result<Vec<TrailSet>> {
    let Some(id) = page.id("id") else {
        return Ok(vec![]);
    };
    if !page
        .may_edit(&[
            REQUESTS_SUBMIT,
            REQUESTS_RECOMMEND,
            REQUESTS_REVIEW,
            REQUESTS_APPROVE,
        ])
        .await?
    {
        return Ok(vec![]);
    }
    let training = facade().map_err(operation_error)?;
    for (audience, opens) in [
        (LearningAudience::SelfService, REQUESTS_SUBMIT),
        (LearningAudience::Hr, REQUESTS_VIEW),
        (LearningAudience::Team, REQUESTS_RECOMMEND),
    ] {
        if !page.holds(&[opens]).await? {
            continue;
        }
        match training
            .learning_request(page.db, page.scope, page.company, id, audience)
            .await
        {
            Ok(row) => {
                return Ok(vec![
                    record("people_training_need", row.id, "Request", &[]),
                    TrailSet::new("people_training_need_decision", "Decision", &["action"])
                        .holding("request_id", row.id),
                ])
            }
            Err(crate::TrainingError::Failed(error)) => return Err(error.into()),
            Err(_) => {}
        }
    }
    Ok(vec![])
}

/// The plans of the page's own register. An amended plan is a new version, so
/// it counts as a change.
async fn plans(
    page: Page<'_>,
    audience: LearningAudience,
    edits: &'static str,
) -> Result<Vec<TrailSet>> {
    if !page.may_edit(&[edits]).await? {
        return Ok(vec![]);
    }
    let rows = facade()
        .map_err(operation_error)?
        .learning_plans(page.db, page.scope, page.company, audience)
        .await
        .map_err(|error| operation_error(refusal(error)))?;
    let names = page
        .labels(rows.iter().map(|row| row.manager_employee_id).collect())
        .await?;
    // Newest first, as the register lists them.
    Ok(rows
        .iter()
        .take(200)
        .flat_map(|row| {
            let manager = names
                .get(&row.manager_employee_id)
                .map_or("", String::as_str);
            let version = format!("version {}", row.version);
            let name = [manager, row.period_start.as_str(), version.as_str()];
            let plan = record("people_training_team_plan", row.id, "Plan", &name);
            let part = |kind: &str, heading: &str, field: &str| {
                let mut set = TrailSet::new(kind, "", &[field]).holding("plan_id", row.id);
                set.title = std::iter::once(heading)
                    .chain(name.into_iter().filter(|part| !part.is_empty()))
                    .collect::<Vec<_>>()
                    .join(" · ");
                set
            };
            [
                if row.version > 1 {
                    plan.overriding()
                } else {
                    plan
                },
                part("people_training_team_plan_item", "Plan item", "need"),
                part("people_training_plan_decision", "Decision", "action"),
            ]
        })
        .collect())
}
