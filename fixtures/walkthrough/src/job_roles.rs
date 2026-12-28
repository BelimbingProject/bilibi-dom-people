//! Built-in job assignments in the staff-role-defaults journey.
use crate::staff_role_defaults::{check, fail, invited_user, login_scope, role_id};
use bilibi_agent_api::Registry;
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Result};
use bilibi_module_registry::Services;
use bilibi_people_attendance::{Attendance, AttendanceError, RosterValue};
use bilibi_people_claims::{Claims, ClaimsError};
use bilibi_people_leave::{Leave, LeaveError, NewLeaveType};
use bilibi_people_payroll::{Payroll, PayrollError};
use bilibi_people_performance::{DefinitionInput, Performance, PerformanceError, TargetInput};
use bilibi_people_workforce::{Workforce, WorkforceError, HR_ROLE};
use bilibi_tenancy::Scope;
use serde_json::json;

pub(super) async fn operators(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    company: i64,
) -> Result<(Scope, Scope)> {
    let grants = services.get::<Grants>("base/authz.grants")?;
    for (name, email, code) in [
        ("Robin Records", "records@example.test", HR_ROLE),
        ("Perry Pay", "pay@example.test", "payroll"),
    ] {
        let user = invited_user(db, services, admin, company, name, email).await?;
        let role = role_id(db, admin.tenant(), code).await?;
        grants.assign_role(db, admin, user, role, true).await?;
    }
    Ok((
        login_scope(db, services, "records@example.test").await?,
        login_scope(db, services, "pay@example.test").await?,
    ))
}

pub(super) async fn propose(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    company: i64,
    employee_id: i64,
) -> Result<i64> {
    let performance = services.get::<Performance>(bilibi_people_performance::SERVICE)?;
    let definition = performance
        .define_kpi(
            db,
            manager,
            company,
            &DefinitionInput {
                code: "responses".into(),
                version: 1,
                name: "Customer replies".into(),
                purpose: "Reply within a day".into(),
                unit: "Percent".into(),
                measure: "Replies within a day".into(),
                source_reference: "support:inbox".into(),
                calculation_version: "1".into(),
                direction: "higher".into(),
                rubric: None,
                precision: 1,
                interpretation: "Share of replies sent within a day".into(),
            },
        )
        .await
        .map_err(fail)?;
    let target = performance
        .propose_target(
            db,
            manager,
            company,
            &TargetInput {
                definition_id: definition.id,
                employee_id,
                target: "95 percent".into(),
                period_start: "2027-01-01".into(),
                period_end: "2027-03-31".into(),
                effective_from: "2027-01-01".into(),
                confidential: false,
            },
        )
        .await
        .map_err(fail)?;
    check(
        matches!(
            performance
                .review_target(db, manager, company, target.id, "Ready")
                .await,
            Err(PerformanceError::SelfApproval)
        ),
        "A manager proposes a target for a report but cannot review their own proposal",
    )?;
    Ok(target.id)
}

pub(super) async fn prove(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    staff: &Scope,
    manager: &Scope,
    report: i64,
    manager_id: i64,
) -> Result<()> {
    let company = 1;
    let (hr, pay) = operators(db, services, admin, company).await?;
    let target = propose(db, services, manager, company, report).await?;
    services
        .get::<Performance>(bilibi_people_performance::SERVICE)?
        .review_target(db, &hr, company, target, "Agreed for the quarter")
        .await
        .map_err(fail)?;
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    let leave = services.get::<Leave>(bilibi_people_leave::SERVICE)?;
    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let conn = bilibi_walkthrough_fixture::checking().await?;
    let staff_role = role_id(db, admin.tenant(), bilibi_authz::STAFF_ROLE).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .assign_role(db, admin, crate::VIEWER, staff_role, true)
        .await?;
    let deskless = services
        .get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?
        .authenticate(&**conn, admin.tenant(), crate::VIEWER, "people-jobs".into())
        .await?;
    check(
        deskless.current_company().is_none()
            && bilibi_authz::holds(&**conn, &deskless, bilibi_people_attendance::SELF_VIEW).await?
            && !bilibi_authz::holds(&**conn, &deskless, bilibi_people_payroll::VIEW).await?
            && matches!(
                attendance.self_days(db, &deskless, company).await,
                Err(AttendanceError::Unauthorized)
            ),
        "Staff alone grants neither payroll nor access to a company without a desk",
    )?;
    let mut actual = conn.query(
        "SELECT capability FROM role_capabilities WHERE tenant_id=$1 AND role_id=$2 AND capability LIKE 'people.%'",
        &[&admin.tenant(), &staff_role],
    ).await?.iter().map(|row| row.get::<_, String>(0)).collect::<Vec<_>>();
    actual.sort();
    check(
        actual
            == [
                "people.attendance.self.view",
                "people.claims.submit",
                "people.leave.self.view",
                "people.performance.self.view",
                "people.progression.self.view",
                "people.skills.self.view",
                "people.training.evaluation.submit",
                "people.training.learning.view",
                "people.training.passport.generate",
                "people.training.passport.my.view",
                "people.training.records.workspace.view",
                "people.training.requests.submit",
            ],
        format!("Reconciled Staff has exactly the twelve self-service rights: {actual:?}"),
    )?;
    attendance
        .self_days(db, staff, company)
        .await
        .map_err(fail)?;
    check(
        matches!(
            attendance.self_days(db, &hr, company).await,
            Err(AttendanceError::NotLinked)
        ),
        "An unlinked account cannot use another employee's attendance",
    )?;
    for actor in [staff, manager, &hr] {
        check(
            matches!(
                payroll.runs(db, actor, company).await,
                Err(PayrollError::Unauthorized)
            ) && registry
                .read(db, actor, "people.payroll.run.list", &json!({}))
                .await
                .is_err(),
            "Only the assigned payroll operator can read pay runs by facade or agent",
        )?;
    }
    payroll.runs(db, &pay, company).await.map_err(fail)?;
    registry
        .read(db, &pay, "people.payroll.run.list", &json!({}))
        .await
        .map_err(fail)?;
    let cover = NewLeaveType::new("cover", "Cover", "day");
    for actor in [staff, manager, &pay] {
        let private = workforce.employment(&**conn, actor, company, report).await;
        let policy = leave.create_type(db, actor, company, &cover).await;
        check(matches!(private, Err(WorkforceError::Unauthorized))
            && matches!(policy, Err(LeaveError::Unauthorized)),
            "Staff, managers and payroll operators cannot inspect private employment or change leave policy")?;
    }
    workforce
        .employment(&**conn, &hr, company, report)
        .await
        .map_err(fail)?
        .require_current()
        .map_err(fail)?;
    leave
        .create_type(db, &hr, company, &cover)
        .await
        .map_err(fail)?;
    let queue = claims.employee_requests(db, &hr, company, report).await;
    check(
        matches!(queue, Err(ClaimsError::Unauthorized))
            && !bilibi_authz::holds(&**conn, &hr, "people.training.requests.approve").await?
            && !bilibi_authz::holds(&**conn, &hr, "people.training.retention.manage").await?
            && !bilibi_authz::holds(&**conn, &hr, "people.employees.review").await?,
        "HR maintains records and policy without claim review, budget approval, evidence purge or approving employee changes",
    )?;
    grants
        .assign_role(db, admin, hr.user(), staff_role, false)
        .await?;
    let effectiveness = registry
        .read(db, &hr, "people.training.effectiveness.get", &json!({}))
        .await
        .map_err(fail)?;
    registry
        .read(db, &hr, "people.training.attendance.list", &json!({}))
        .await
        .map_err(fail)?;
    check(
        effectiveness["result"]["reviews"].is_null()
            && effectiveness["result"]["settings"].is_object()
            && effectiveness["result"]["summaries"].is_array()
            && bilibi_authz::holds(
                &**conn,
                &hr,
                bilibi_people_training::RECORDS_WORKSPACE_VIEW,
            )
            .await?
            && !bilibi_authz::holds(
                &**conn,
                &hr,
                bilibi_people_training::EFFECTIVENESS_ANSWER,
            )
            .await?,
        "HR reaches training records and effectiveness policy without Staff or manager answer rights",
    )?;
    grants
        .assign_role(db, admin, manager.user(), staff_role, false)
        .await?;
    let manager_records_workspace = bilibi_authz::holds(
        &**conn,
        manager,
        bilibi_people_training::RECORDS_WORKSPACE_VIEW,
    )
    .await?;
    grants
        .assign_role(db, admin, manager.user(), staff_role, true)
        .await?;
    check(
        manager_records_workspace,
        "People manager reaches the training records workspace without Staff",
    )?;
    let day = jiff::civil::date(2027, 1, 4);
    for actor in [staff, &hr, &pay] {
        check(
            matches!(
                attendance.roster(db, actor, company, day, 1, None).await,
                Err(AttendanceError::Unauthorized)
            ),
            "Other jobs cannot inspect the team roster",
        )?;
    }
    attendance
        .plan_roster_entry(db, admin, company, manager_id, day, RosterValue::Rest)
        .await
        .map_err(fail)?;
    attendance
        .plan_roster_entry(db, manager, company, report, day, RosterValue::Rest)
        .await
        .map_err(fail)?;
    let roster = attendance
        .roster(db, manager, company, day, 1, None)
        .await
        .map_err(fail)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    check(
        matches!(
            attendance.roster(db, manager, 2, day, 1, None).await,
            Err(AttendanceError::Unauthorized)
        ),
        "The manager cannot open a second company's roster without a desk there",
    )?;
    users.set_desk(db, admin, 2, manager.user(), true).await?;
    let other = registry
        .read(
            db,
            manager,
            "people.attendance.roster.get",
            &json!({"company_id":2,"from":day.to_string(),"days":1}),
        )
        .await
        .map_err(fail)?;
    check(other["result"]["company_id"] == 2 && other["result"]["employees"] == json!([])
        && other["result"]["pending"] == 0,
        "Adding a second desk does not carry the manager’s reports or draft shifts into that company")?;
    check(
        roster.employees.len() == 1
            && roster.employees[0].id == report
            && roster.pending == 1
            && matches!(
                attendance
                    .plan_roster_entry(db, manager, company, manager_id, day, RosterValue::None)
                    .await,
                Err(AttendanceError::NotFound)
            )
            && attendance
                .publish_roster(db, manager, company, day, day)
                .await
                .map_err(fail)?
                == 1
            && attendance
                .roster(db, admin, company, day, 1, None)
                .await
                .map_err(fail)?
                .pending
                == 1,
        "A manager schedules and publishes only the direct report, leaving the other draft intact",
    )?;
    check(
        matches!(
            claims
                .employee_requests(db, manager, company, manager_id)
                .await,
            Err(ClaimsError::NotFound)
        ) && matches!(
            claims.handoff_waiting(db, manager, company).await,
            Err(ClaimsError::Unauthorized)
        ),
        "Manager review excludes unrelated files and company payment totals",
    )?;
    Ok(())
}
