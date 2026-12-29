//! PY5 executable page proof on a fresh disposable database.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, MutationBoundary, Result};
use bilibi_database_pool::pool;
use bilibi_module_registry::Services;
use bilibi_people_attendance::{Attendance, NewAllowanceRule, RosterValue, RuleChanges};
use bilibi_people_claims::{Claims, NewCategory, NewClaimType};
use bilibi_people_leave::{Leave, NewLeaveType};
use bilibi_people_payroll::{
    NewAttendanceAllowanceMapping, NewClassification, NewItem, NewMapping, NewPeriod, Payroll,
    APPROVE, ATTENDANCE_MAPPINGS_MANAGE, MANAGE, VIEW,
};
use bilibi_people_reference_data::{NewEntry, ReferenceData};
use bilibi_people_workforce::{EmploymentChange, NewEmployment, Workforce};
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::civil::date;
use serde_json::{json, Value};
use std::{collections::HashMap, ops::Deref, os::unix::fs::PermissionsExt, sync::Arc};

struct Session {
    scope: Scope,
    token: String,
}
impl Deref for Session {
    type Target = Scope;
    fn deref(&self) -> &Self::Target {
        &self.scope
    }
}
async fn sign_in(
    db: &mut bilibi_database::Db,
    services: &Services,
    email: &str,
) -> Result<Session> {
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(|_| Error::Invalid)?;
    let conn = db.get().await?;
    let scope = users.sessions.check(&**conn, &login.token).await?;
    Ok(Session {
        scope,
        token: login.token,
    })
}
async fn ensure_desk(
    db: &mut bilibi_database::Db,
    services: &Services,
    authority: &Scope,
    user: i64,
    email: &str,
    name: &str,
    session: Session,
) -> Result<Session> {
    if session.actor().person().is_some() {
        return Ok(session);
    }
    let persons = services.get::<bilibi_person::PersonService>(bilibi_person::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let person = persons
        .create(
            db,
            authority,
            &bilibi_person::PersonInput {
                name: name.into(),
                kind: bilibi_person::PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(|_| Error::Invalid)?;
    crate::give_staff_desk(
        db,
        &users,
        authority,
        user,
        person.id,
        bilibi_party_ids::OrganisationId::new(crate::COMPANY).map_err(|_| Error::Invalid)?,
    )
    .await?;
    sign_in(db, services, email).await
}
fn prove(label: &str, yes: bool) -> Result<()> {
    if !yes {
        eprintln!("FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("proved: {label}");
    Ok(())
}
fn must<T>(result: bilibi_people_payroll::Result<T>) -> Result<T> {
    result.map_err(|e| {
        eprintln!("Payroll: {e}");
        Error::Internal
    })
}
async fn send(
    db: &mut bilibi_database::Db,
    page: &mut dyn LiveState<Scope, Error>,
    actor: &Session,
    event: Value,
) -> Result<String> {
    Ok(page
        .update(LiveRequest {
            db,
            scope: &actor.scope,
            credential: &actor.token,
            input: LiveInput::Event(&event),
        })
        .await?
        .html)
}
async fn mount(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    actor: &Session,
    run: i64,
) -> Result<Box<dyn LiveState<Scope, Error>>> {
    let query = HashMap::from([
        ("company_id".into(), "1".into()),
        ("run_id".into(), run.to_string()),
    ]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "runs",
            scope: Some(&actor.scope),
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    page.update(LiveRequest {
        db,
        scope: &actor.scope,
        credential: &actor.token,
        input: LiveInput::Refresh,
    })
    .await?;
    Ok(page)
}
pub(super) async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    crate::currencies::seed(db, &services).await?;
    let manager = sign_in(db, &services, "manager@example.test").await?;
    let viewer = sign_in(db, &services, "viewer@example.test").await?;
    let admin = sign_in(db, &services, "admin@example.test").await?;
    let admin_scope = admin.scope.clone();
    let admin = ensure_desk(
        db,
        &services,
        &admin_scope,
        crate::ADMIN,
        "admin@example.test",
        "Payroll proof administrator",
        admin,
    )
    .await?;
    let viewer = ensure_desk(
        db,
        &services,
        &admin,
        crate::VIEWER,
        "viewer@example.test",
        "Payroll proof viewer",
        viewer,
    )
    .await?;
    for key in [
        VIEW,
        MANAGE,
        APPROVE,
        ATTENDANCE_MAPPINGS_MANAGE,
        bilibi_people_leave::POLICIES_MANAGE,
        bilibi_people_claims::MANAGE,
        bilibi_people_attendance::ALLOWANCES_MANAGE,
        bilibi_people_attendance::TIME_VIEW,
        bilibi_people_attendance::ROSTER_MANAGE,
        bilibi_people_workforce::COMPANY_WIDE,
        bilibi_people_attendance::RULES_MANAGE,
        bilibi_people_attendance::PUNCHES_MANAGE,
    ] {
        grants
            .set_direct(
                db,
                &admin,
                1,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    for key in [VIEW, bilibi_company::TENANT_WIDE] {
        grants
            .set_direct(
                db,
                &admin,
                2,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    // Keep this slice independent of the other modules' default proof blocks.
    // Platform fixture account 1 holds human Person 1 and Company 1 affiliation 1.
    if workforce
        .employees(&**db.get().await?, &manager, 1)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?
        .is_empty()
    {
        services
            .get::<ReferenceData>(bilibi_people_reference_data::SERVICE)?
            .create_entry(
                db,
                &admin,
                1,
                &NewEntry::new("employment_type", "py5_type", "Payroll proof type"),
            )
            .await
            .map_err(|_| Error::Internal)?;
        workforce
            .create_employment(
                db,
                &admin,
                1,
                &NewEmployment::new(1, 1, "PY5-001", "py5_type", "active"),
            )
            .await
            .map_err(|_| Error::Internal)?;
    }

    let employee: i64 = workforce
        .employees(&**db.get().await?, &manager, 1)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?
        .first()
        .ok_or(Error::Internal)?
        .reference
        .stable_id
        .parse()
        .map_err(|_| Error::Internal)?;
    must(
        payroll
            .put_settings(db, &manager, 1, "proof", &["MYR".into()])
            .await,
    )?;
    let class = must(
        payroll
            .create_classification(
                db,
                &manager,
                1,
                &NewClassification {
                    code: "py5_class".into(),
                    name: "Run proof classification".into(),
                    effective_from: date(2040, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let item = must(
        payroll
            .create_item(
                db,
                &manager,
                1,
                &NewItem {
                    code: "py5_item".into(),
                    name: "Run proof item".into(),
                    classification_id: class.id,
                    currency: "MYR".into(),
                    amount: "12.345678".parse().map_err(|_| Error::Invalid)?,
                    effective_from: date(2040, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let leave = services.get::<Leave>(bilibi_people_leave::SERVICE)?;
    let leave_type = leave
        .create_type(
            db,
            &manager,
            1,
            &NewLeaveType::new("py5_leave", "Run proof leave", "day"),
        )
        .await
        .map_err(|_| Error::Internal)?;
    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    let category = claims
        .create_category(
            db,
            &manager,
            1,
            &NewCategory {
                code: "py5_category".into(),
                name: "Run proof category".into(),
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let claim_type = claims
        .create_claim_type(
            db,
            &manager,
            1,
            &NewClaimType {
                category_id: category.id,
                code: "py5_claim".into(),
                name: "Run proof claim".into(),
                receipt_requirement: "never".into(),
                eligibility: None,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    for (kind, id) in [("leave", leave_type.id), ("claims", claim_type.id)] {
        must(
            payroll
                .create_mapping(
                    db,
                    &manager,
                    1,
                    &NewMapping {
                        source_kind: kind.into(),
                        source_key: id.to_string(),
                        item_id: item.id,
                        effective_from: date(2040, 1, 1),
                        effective_to: None,
                    },
                )
                .await,
        )?;
    }
    services
        .get::<Attendance>(bilibi_people_attendance::SERVICE)?
        .create_allowance_rule(
            db,
            &manager,
            1,
            &NewAllowanceRule {
                code: "py5_rule".into(),
                name: "Run proof allowance".into(),
                unit: "day".into(),
                value: "1.50".parse().map_err(|_| Error::Invalid)?,
                currency: "MYR".into(),
                effective_from: date(2040, 1, 1),
                effective_until: None,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    must(
        payroll
            .create_attendance_allowance_mapping(
                db,
                &manager,
                1,
                &NewAttendanceAllowanceMapping {
                    attendance_rule_code: "py5_rule".into(),
                    item_id: item.id,
                    effective_from: date(2040, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    crate::payroll_time::prepare(db, &manager, &attendance, &payroll, employee, item.id).await?;
    let mut run_ids = vec![];
    for month in 1..=8 {
        let last = date(2040, month, if matches!(month, 5 | 7) { 31 } else { 28 });
        let period = must(
            payroll
                .create_period(
                    db,
                    &manager,
                    1,
                    &NewPeriod {
                        code: format!("py5_period_{month}"),
                        starts_on: date(2040, month, 1),
                        ends_on: last,
                        pay_on: last,
                    },
                )
                .await,
        )?;
        run_ids.push(
            must(crate::payroll::freeze(&payroll, db, &manager, 1, period.id, "MYR").await)?.id,
        );
    }
    let pages = services.get::<PageService<Scope, Error>>("people/payroll.run_pages")?;
    let run = run_ids[0];
    let mut page = mount(db, &pages, &manager, run).await?;
    let html = send(
        db,
        &mut *page,
        &manager,
        json!({"type":"clear-flash","key":"error"}),
    )
    .await?;
    prove(
        "three intake forms and frozen facts",
        html.contains("contribution-form")
            && html.contains("mapped-contribution-form")
            && html.contains("attendance-contribution-form")
            && html.contains("py5_period_1")
            && html.contains("PY5-001")
            && html.contains("has no pay in this run"),
    )?;
    send(db, &mut *page, &manager, json!({"type":"prepare_lock"})).await?;
    prove(
        "preparing lock leaves run writable",
        must(payroll.run_output(db, &manager, 1, run).await)?
            .run
            .locked_at
            .is_none(),
    )?;
    send(db, &mut *page, &manager, json!({"type":"cancel_action"})).await?;
    send(db, &mut *page, &manager, json!({"type":"confirm_action"})).await?;
    prove(
        "cancelled confirmation cannot be forged",
        must(payroll.run_output(db, &manager, 1, run).await)?
            .run
            .locked_at
            .is_none(),
    )?;
    let mut input = json!({"type":"intake","input[source_key]":"py5_direct","input[employee_id]":employee.to_string(),"input[item_id]":item.id.to_string(),"input[on_date]":"2040-01-10","input[units]":"bad","input[direction]":"earning","input[evidence]":"evidence/py5/direct"});
    let html = send(db, &mut *page, &manager, input.clone()).await?;
    prove(
        "decimal refusal preserves fields and gives summary",
        html.contains("must be an exact decimal") && html.contains("evidence/py5/direct"),
    )?;
    input["input[units]"] = json!("1.234567");
    let html = send(db, &mut *page, &manager, input.clone()).await?;
    prove(
        "draft shows priced line and employee total before lock",
        html.contains("Pay line added.")
            && html.contains("evidence/py5/direct")
            && html.contains("Employee totals")
            && html.contains("12.345678")
            && html.contains("15.24")
            && !html.contains("has no pay in this run")
            && must(payroll.run_output(db, &manager, 1, run).await)?
                .calculation
                .is_none(),
    )?;
    send(db, &mut *page, &manager, input.clone()).await?;
    prove(
        "replayed contribution is not duplicated",
        must(payroll.run_output(db, &manager, 1, run).await)?
            .contributions
            .len()
            == 1,
    )?;
    input["input[units]"] = json!("2");
    let html = send(db, &mut *page, &manager, input.clone()).await?;
    prove(
        "replay conflict is recoverable",
        html.contains("Choose a different reference"),
    )?;
    for (kind, id) in [("leave", leave_type.id), ("claims", claim_type.id)] {
        input["type"] = json!("intake_mapped");
        input["input[source_key]"] = json!(format!("py5_{kind}"));
        input["input[source_kind]"] = json!(kind);
        input["input[mapping_source]"] = json!(id.to_string());
        let html = send(db, &mut *page, &manager, input.clone()).await?;
        prove(
            "mapped contribution accepted",
            html.contains("Pay line added."),
        )?;
    }
    input["type"] = json!("intake_attendance");
    input["input[source_key]"] = json!("py5_attendance");
    input["input[mapping_source]"] = json!("py5_rule");
    input["input[direction]"] = json!("");
    let html = send(db, &mut *page, &manager, input.clone()).await?;
    prove(
        "allowance contribution accepted at mapped rate",
        html.contains("Pay line added.")
            && must(payroll.run_output(db, &manager, 1, run).await)?
                .contributions
                .len()
                == 4,
    )?;
    send(db, &mut *page, &manager, json!({"type":"prepare_lock"})).await?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            MANAGE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let html = send(db, &mut *page, &manager, json!({"type":"confirm_action"})).await?;
    prove(
        "revoked grant refuses pending lock",
        html.replace("&#39;", "'")
            .replace("&#x27;", "'")
            .contains("You do not have permission to change this company's payroll runs. Ask your administrator if you need access.")
            && must(payroll.run_output(db, &manager, 1, run).await)?
                .run
                .locked_at
                .is_none(),
    )?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            MANAGE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    send(db, &mut *page, &manager, json!({"type":"prepare_lock"})).await?;
    send(
        db,
        &mut *page,
        &manager,
        json!({"type":"confirm_action","run_id":run_ids[1].to_string()}),
    )
    .await?;
    prove(
        "confirmation ignores replacement run id",
        must(payroll.run_output(db, &manager, 1, run).await)?
            .run
            .locked_at
            .is_some()
            && must(payroll.run_output(db, &manager, 1, run_ids[1]).await)?
                .run
                .locked_at
                .is_none(),
    )?;
    let html = send(db, &mut *page, &manager, json!({"type":"calculate"})).await?;
    prove(
        "calculation requires confirmation",
        html.contains("payroll-calculate-confirm")
            && must(payroll.run_output(db, &manager, 1, run).await)?
                .calculation
                .is_none(),
    )?;
    let html = send(db, &mut *page, &manager, json!({"type":"confirm_action"})).await?;
    prove(
        "exact results, digest, totals and closed intake",
        html.contains("15.24")
            && !html.contains("15.241566651426")
            && !html.contains("Replay digest:")
            && html.contains("Employee totals")
            && !html.contains("id=\"contribution-form\""),
    )?;
    let direct = must(payroll.run_output(db, &manager, 1, run).await)?;
    let finished = direct.decision.ok_or(Error::Internal)?;
    prove(
        "the preparer finishes in one step without a vote",
        finished.outcome == "finished"
            && finished.created_by_actor_id == manager.user()
            && finished
                .actor_name
                .as_ref()
                .is_some_and(|n| !n.is_empty() && html.contains(n))
            && html.contains("Finished by")
            && direct
                .calculation
                .is_some_and(|c| c.approval_request.is_none()),
    )?;
    // Configure private storage through Base Settings, just for this disposable proof.
    let root = std::env::var("BILIBI_PAYROLL_RUN_PROOF_OUT").map_err(|_| Error::Invalid)?;
    std::fs::create_dir_all(&root).map_err(|_| Error::Internal)?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
        .map_err(|_| Error::Internal)?;
    let c = db.get_mut().await?;
    let mut tx = services
        .get::<MutationBoundary>("base/database.mutations")?
        .begin(c, admin.mutation_context("walkthrough.py5.storage"))
        .await?;
    for (key, value) in [
        ("artifacts.storage_root", json!(root)),
        ("artifacts.retention_days", json!(30)),
    ] {
        services
            .get::<Settings>("base/settings.store")?
            .put(&mut tx, &admin, Target::Global, key, value)
            .await?;
    }
    tx.commit().await?;
    let html = send(db, &mut *page, &manager, json!({"type":"generate_report"})).await?;
    prove(
        "report generation through page",
        html.contains("Download PDF") && html.contains("Report ready."),
    )?;
    send(
        db,
        &mut *page,
        &manager,
        json!({"type":"generate_payslip","employee":employee.to_string()}),
    )
    .await?;
    let output = must(payroll.run_output(db, &manager, 1, run).await)?;
    prove("report and payslip records", output.documents.len() == 2)?;
    for doc in &output.documents {
        prove(
            "download is a PDF",
            must(
                payroll
                    .read_document(db, &manager, 1, &doc.artifact_id)
                    .await,
            )?
            .bytes
            .starts_with(b"%PDF-"),
        )?;
    }
    let mut readonly = mount(db, &pages, &viewer, run).await?;
    let html = send(
        db,
        &mut *readonly,
        &viewer,
        json!({"type":"generate_report"}),
    )
    .await?;
    prove(
        "read-only controls withheld and forged write refused",
        html.contains("Read-only payroll access")
            && html
                .replace("&#39;", "'")
                .replace("&#x27;", "'")
                .contains("You do not have permission to change this company's payroll runs. Ask your administrator if you need access.")
            && !html.contains("data-event=\"generate_report\""),
    )?;
    // Leave the third run uncalculated for the browser's full workflow.
    crate::payroll_review::upgrade(db, &admin).await?;
    let second = run_ids[1];
    let mut rejected = mount(db, &pages, &manager, second).await?;
    input["type"] = json!("intake");
    input["input[source_key]"] = json!("py5_rejected");
    input["input[on_date]"] = json!("2040-02-10");
    input["input[direction]"] = json!("earning");
    send(db, &mut *rejected, &manager, input).await?;
    for event in [
        "prepare_lock",
        "confirm_action",
        "calculate",
        "confirm_action",
    ] {
        send(db, &mut *rejected, &manager, json!({"type":event})).await?;
    }
    let pending = must(payroll.run_output(db, &manager, 1, second).await)?
        .calculation
        .ok_or(Error::Internal)?;
    prove(
        "published rule sends the run to Workflow",
        pending.approval_pending && pending.approval_request.is_some(),
    )?;
    let engine = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
    let (policy, _) = engine
        .approval_policy(db, &admin, "people.payroll.run", 1)
        .await?;
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts.submit(db,&bilibi_agent_api::page::Call {scope:&admin,credential:&admin.token,service:"base/workflow.approval-pages",event:"approval.people.payroll.run.rules",contract:"people.payroll.run.rules"},
        json!({"company":1,"expected":policy,"withdraw":true,"reason":"New runs no longer need approval"})).await.map_err(|e|{eprintln!("withdrawal failed: {e:?}");Error::Internal})?;
    let retry = must(payroll.calculate(db, &manager, 1, second).await)?;
    prove(
        "withdrawal cannot bypass a waiting review",
        retry.approval_request == pending.approval_request
            && retry.approval_pending
            && must(payroll.run_output(db, &manager, 1, second).await)?
                .decision
                .is_none(),
    )?;
    crate::payroll_review::vote(
        db,
        &services,
        &admin,
        second,
        false,
        "Independent rejection",
    )
    .await?;
    let mut reviewer = mount(db, &pages, &admin, second).await?;
    let html = reviewer
        .update(LiveRequest {
            db,
            scope: &admin,
            credential: &admin.token,
            input: LiveInput::Refresh,
        })
        .await?
        .html;
    prove(
        "rejection is final and withholds document generation",
        html.contains("Independent rejection") && !html.contains("data-event=\"generate_report\""),
    )?;
    // Refusals name people as the run's employee picker does.
    let who = workforce
        .employment_labels(&**db.get().await?, &manager, 1, &[employee])
        .await
        .map_err(|_| Error::Internal)?
        .remove(&employee)
        .ok_or(Error::NotFound)?
        .0;
    for (id, date, daily_total) in [
        (run_ids[4], "31 May 2040", "24.70"),
        (run_ids[5], "1 Jun 2040", "37.05"),
    ] {
        let mut time = mount(db, &pages, &manager, id).await?;
        let mut add = json!({"type":"add_time","time[employee_ids][]":["",employee.to_string()],"time[item_id]":item.id.to_string()});
        let blank = send(db, &mut *time, &manager, add.clone()).await?;
        prove(
            "pay basis requires an explicit choice",
            blank.contains("Choose clocked time or published shifts.")
                && !blank.contains("payroll-time-confirm"),
        )?;
        add["time[basis]"] = json!("roster_hours");
        let refused = send(db, &mut *time, &manager, add.clone()).await?;
        prove(
            "overlapping published shifts prevent hourly pay across either period boundary",
            refused.contains(&format!(
                "Check the overlapping published shift for {who} on {date}"
            )) && !refused.contains("payroll-time-confirm"),
        )?;
        add["time[basis]"] = json!("roster_days");
        let daily = send(db, &mut *time, &manager, add).await?;
        prove(
            "published dates still count for daily pay",
            daily.contains("payroll-time-confirm") && daily.contains(daily_total),
        )?;
    }
    attendance
        .publish_roster(db, &manager, 1, date(2040, 5, 31), date(2040, 6, 1))
        .await
        .map_err(|_| Error::Internal)?;
    attendance
        .put_rules(
            db,
            &manager,
            1,
            &RuleChanges {
                timezone: Some("America/Chicago".into()),
                ..Default::default()
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    // A published shift keeps the time zone it was published in, so July's last
    // night is published after the move: 22:00 in Chicago runs into August's
    // UTC punches. The Rest draft behind it is published later.
    let july_end = date(2040, 7, 31);
    attendance
        .publish_roster(db, &manager, 1, july_end, july_end)
        .await
        .map_err(|_| Error::Internal)?;
    attendance
        .plan_roster_entry(db, &manager, 1, employee, july_end, RosterValue::Rest)
        .await
        .map_err(|_| Error::Internal)?;
    let july = run_ids[6];
    let august = run_ids[7];
    let mut july_page = mount(db, &pages, &manager, july).await?;
    let mut august_page = mount(db, &pages, &manager, august).await?;
    let mut add = json!({"type":"add_time","time[employee_ids][]":["",employee.to_string()],"time[item_id]":item.id.to_string(),"time[basis]":"clock_hours"});
    let clock_review = send(db, &mut *august_page, &manager, add.clone()).await?;
    prove(
        "August clock time is reviewable before July is paid",
        clock_review.contains("payroll-time-confirm"),
    )?;
    add["time[basis]"] = json!("roster_hours");
    send(db, &mut *july_page, &manager, add.clone()).await?;
    let july_paid = send(
        db,
        &mut *july_page,
        &manager,
        json!({"type":"confirm_action"}),
    )
    .await?;
    prove(
        "July overnight shift was added",
        july_paid.contains("Time added to payroll."),
    )?;
    attendance
        .publish_roster(db, &manager, 1, date(2040, 7, 31), date(2040, 8, 1))
        .await
        .map_err(|_| Error::Internal)?;
    let refused = format!("Time for {who} on 1 Aug 2040 overlaps time already added to payroll.");
    let clock_commit = send(
        db,
        &mut *august_page,
        &manager,
        json!({"type":"confirm_action"}),
    )
    .await?;
    prove(
        "a pending clock review cannot pay time added from the July roster",
        clock_commit.contains(&refused),
    )?;
    let roster_review = send(db, &mut *august_page, &manager, add).await?;
    prove(
        "republishing the roster cannot release hours already added to payroll",
        roster_review.contains(&refused)
            && !roster_review.contains("payroll-time-confirm")
            && must(payroll.run_output(db, &manager, 1, august).await)?
                .contributions
                .is_empty(),
    )?;
    attendance
        .put_rules(
            db,
            &manager,
            1,
            &RuleChanges {
                timezone: Some("UTC".into()),
                ..Default::default()
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let mut final_earning = bilibi_people_payroll::NewContribution {
        employee_id: employee,
        item_id: item.id,
        source_key: "final-earning".into(),
        evidence: "prior earning".into(),
        on_date: date(2040, 6, 11),
        units: 1.into(),
        direction: "earning".into(),
    };
    must(
        payroll
            .intake(db, &manager, 1, run_ids[5], &final_earning)
            .await,
    )?;
    let employment = workforce
        .employment(&**db.get().await?, &admin, 1, employee)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    workforce
        .update_employment(
            db,
            &admin,
            1,
            employee,
            &EmploymentChange {
                status: Some("terminated".into()),
                employment_end: Some(Some(date(2040, 6, 10))),
                ..EmploymentChange::at(employment.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    must(
        payroll
            .intake(db, &manager, 1, run_ids[5], &final_earning)
            .await,
    )?;
    final_earning.source_key = "late-earning".into();
    prove(
        "new contributions after the employee's last day are refused",
        matches!(
            payroll
                .intake(db, &manager, 1, run_ids[5], &final_earning)
                .await,
            Err(bilibi_people_payroll::PayrollError::Invalid(_))
        ),
    )?;
    for (id, date, day) in [
        (run_ids[4], "31 May 2040", "2040-05-31"),
        (run_ids[5], "1 Jun 2040", "2040-06-01"),
    ] {
        let mut time = mount(db, &pages, &manager, id).await?;
        for basis in ["clock_hours", "clock_days"] {
            let refused = send(db, &mut *time, &manager, json!({"type":"add_time","time[employee_ids][]":["",employee.to_string()],"time[item_id]":item.id.to_string(),"time[basis]":basis})).await?;
            prove(
                "overlaps across either period boundary prevent clock pay",
                refused.contains(&format!("Check the punches for {who} on {date}"))
                    && !refused.contains("payroll-time-confirm"),
            )?;
            // The link reopens the named day and brings the clerk back to the
            // same choices.
            prove(
                "a punch refusal links to the day and keeps the time choices",
                refused.contains("Open punches")
                    && refused.contains("/people/attendance/punches?")
                    && refused.contains(&format!("date={day}"))
                    && refused.contains(&format!("employee_id={employee}"))
                    && refused.contains("return_to=")
                    && refused.contains("time_basis"),
            )?;
        }
    }
    for (id, basis, prior, days, amount, net) in [
        (run_ids[3], "clock_hours", 0, 2, "92.60", "92.60"),
        (run_ids[4], "roster_days", 0, 1, "12.35", "12.35"),
        (run_ids[5], "roster_hours", 1, 2, "92.59", "104.94"),
    ] {
        let mut time = mount(db, &pages, &manager, id).await?;
        let add = json!({"type":"add_time","time[employee_ids][]":["",employee.to_string()],"time[item_id]":item.id.to_string(),"time[basis]":basis});
        let preview = send(db, &mut *time, &manager, add.clone()).await?;
        prove(
            "review shows exact pay before writing",
            preview.contains("payroll-time-confirm")
                && preview.contains(amount)
                && (basis != "clock_hours"
                    || (preview.contains("7 h 32 min")
                        && preview.contains(&employment.employee_number)))
                && must(payroll.run_output(db, &manager, 1, id).await)?
                    .contributions
                    .len()
                    == prior,
        )?;
        send(db, &mut *time, &manager, json!({"type":"cancel_action"})).await?;
        send(db, &mut *time, &manager, add.clone()).await?;
        if basis == "clock_hours" {
            let mut pending = mount(db, &pages, &manager, id).await?;
            send(db, &mut *pending, &manager, add.clone()).await?;
            let key = bilibi_people_attendance::TIME_VIEW;
            use bilibi_authz::grants::Direct;
            grants
                .set_direct(db, &admin, 1, key, Some(Direct::Deny))
                .await?;
            let refreshed = time
                .update(LiveRequest {
                    db,
                    scope: &manager,
                    credential: &manager.token,
                    input: LiveInput::Refresh,
                })
                .await?
                .html;
            prove(
                "refresh clears revoked time review",
                !refreshed.contains("payroll-time-confirm") && !refreshed.contains("92.60"),
            )?;
            let denied = send(
                db,
                &mut *pending,
                &manager,
                json!({"type":"confirm_action"}),
            )
            .await?;
            prove(
                "revoking time access also cancels reviewed earnings",
                !denied.contains("id=\"time-pay\"")
                    && must(payroll.run_output(db, &manager, 1, id).await)?
                        .contributions
                        .is_empty(),
            )?;
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    key,
                    Some(Direct::Allow(bilibi_authz::Reach::All)),
                )
                .await?;
            time = mount(db, &pages, &manager, id).await?;
            send(db, &mut *time, &manager, add.clone()).await?;
        }
        let receipt = send(
            db,
            &mut *time,
            &manager,
            json!({"type":"confirm_action","run_id":"1","time[basis]":"clock_days"}),
        )
        .await?;
        prove(
            "time written through the operation",
            receipt.contains("Time added to payroll."),
        )?;
        let saved = must(payroll.run_output(db, &manager, 1, id).await)?;
        prove(
            "saved pay has no clock or shift record IDs",
            saved
                .contributions
                .iter()
                .filter(|c| c.source_key.starts_with("time:"))
                .all(|c| !c.evidence.contains('#')),
        )?;
        let replay = send(db, &mut *time, &manager, add.clone()).await?;
        prove(
            "same time cannot be added twice",
            replay.contains("already in the run"),
        )?;
        if basis == "clock_hours" {
            let mut changed = add;
            changed["time[basis]"] = json!("clock_days");
            let conflict = send(db, &mut *time, &manager, changed).await?;
            prove(
                "a day cannot be paid by both hour and day",
                conflict.contains("different details"),
            )?;
        }
        must(payroll.lock_run(db, &manager, 1, id).await)?;
        let calculation = must(payroll.calculate(db, &manager, 1, id).await)?;
        prove(
            basis,
            calculation.snapshot["result"]["totals"][0]["net"] == net
                && calculation.snapshot["result"]["lines"]
                    .as_array()
                    .is_some_and(|lines| lines.len() == days),
        )?;
    }
    let mut march = mount(db, &pages, &manager, run_ids[2]).await?;
    let mut mixed = json!({"type":"time_choices","time[employee_ids][]":["",employee.to_string()],
        "time[item_id]":item.id.to_string(),"time[basis]":"roster_hours"});
    let options = send(db, &mut *march, &manager, mixed.clone()).await?;
    prove(
        "the run offers dates with punches alongside published shifts",
        options.contains("Use punches instead")
            && options.contains(&format!("{employee}:2040-03-12")),
    )?;
    mixed["type"] = json!("add_time");
    mixed["time[punches][]"] = json!(["", format!("{employee}:2040-03-12")]);
    let preview = send(db, &mut *march, &manager, mixed.clone()).await?;
    prove(
        "one published night and two clocked minutes pay once at the frozen rate",
        preview.contains("payroll-time-confirm")
            && preview.contains("93.00")
            && preview.contains("7 h 32 min")
            && preview.contains("Days from punches 1"),
    )?;
    for (day, reason) in [
        ("11", "shift and punches overlap"),
        ("13", "Choose another source"),
    ] {
        mixed["time[punches][]"] = json!(["", format!("{employee}:2040-03-{day}")]);
        let refused = send(db, &mut *march, &manager, mixed.clone()).await?;
        prove(
            reason,
            refused.contains(reason) && !refused.contains("payroll-time-confirm"),
        )?;
    }
    mixed["time[basis]"] = json!("clock_days");
    mixed["time[shifts][]"] = json!(["", format!("{employee}:2040-03-10")]);
    let overlap = send(db, &mut *march, &manager, mixed.clone()).await?;
    prove(
        "a shift replacing punches cannot pay the next morning twice",
        overlap.contains("shift and punches overlap"),
    )?;
    mixed["time[shifts][]"] = json!([
        "",
        format!("{employee}:2040-03-10"),
        format!("{employee}:2040-03-10")
    ]);
    let duplicate = send(db, &mut *march, &manager, mixed).await?;
    prove(
        "repeated date refused before writing",
        duplicate.contains("Choose each date once")
            && must(payroll.run_output(db, &manager, 1, run_ids[2]).await)?
                .contributions
                .is_empty(),
    )?;
    println!("Browser run: /people/payroll/runs?company_id=1&run_id={} ; employee={employee}; item={}; date=2040-03-10",run_ids[2],item.id);
    Ok(())
}

walkthrough_command!(
    "payroll-runs",
    |url, _argument| async move { run(url).await }
);
