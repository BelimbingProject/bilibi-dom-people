//! Agent API proof for issues #110 and #112 in the People Domain:
//! - payroll operations can create, list and read a run (`run.create`,
//!   `run.list`, `run.get`), and a plan refuses an unknown `run_id`;
//! - payroll and attendance previews carry the fields the commit will save
//!   instead of only `{company_id}`, and create commits report `created`
//!   metadata so a later step can chain to the new record with `$ref`.
//!
//! Runs against a fresh disposable database with its own Platform fixture.
use bilibi_agent_api::{
    mcp,
    plans::{CommitReview, PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry, Reviews,
};
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_payroll::{NewClassification, NewEmployeeRate, NewItem, NewPeriod, Payroll};
use bilibi_people_reference_data::{NewEntry, ReferenceData};
use bilibi_people_workforce::{NewEmployment, Workforce};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::UserService;
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_postgres::Transaction;

struct SessionAuthority<'a> {
    users: &'a UserService,
    token: &'a str,
}
impl PlanAuthority for SessionAuthority<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.users.sessions.hold(tx, self.token).await?,
                credential_binding: format!("people-agent:{}", self.token),
            })
        })
    }
}

fn fail(message: impl std::fmt::Display) -> Error {
    eprintln!("people agent proof failed: {message}");
    Error::Invalid
}

fn check(condition: bool, message: impl std::fmt::Display) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(fail(message))
    }
}

async fn login(
    db: &mut bilibi_database::Db,
    users: &UserService,
    email: &str,
) -> Result<(Scope, String)> {
    let login = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(fail)?;
    let client = db.get().await?;
    let scope = users.sessions.check(&**client, &login.token).await?;
    Ok((scope, login.token))
}

fn op(key: &str, input: Value) -> PlannedOperation {
    PlannedOperation {
        key: key.into(),
        input,
    }
}

// Send the exact same operations. Only the request key travels back from the preview.
pub(super) async fn save_plan(
    db: &mut bilibi_database::Db,
    plans: &Plans,
    scope: &Scope,
    authority: &dyn PlanAuthority,
    ops: &[PlannedOperation],
    plan: &Value,
) -> bilibi_agent_api::Result<Value> {
    let key = plan["request_key"].as_str().ok_or(Error::Invalid)?;
    plans
        .commit_with_review_for_door(db, scope, authority, ops, CommitReview::Standard, key)
        .await
        .map_err(bilibi_agent_api::DoorError::into_error)
}

async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(url)?;
    let mut db = pool.open();
    let modules = bilibi_module_registry::discover()?;
    bilibi_web::verify_composition(&mut db).await?;
    bilibi_database::migrate(&mut db, &modules).await?;
    bilibi_walkthrough_fixture::install(&mut db).await?;
    bilibi_walkthrough_fixture::set_instance_role(&db, "development").await?;

    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    let step_up = services.get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?;
    step_up.set_enforced(false);

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(&mut db).await?;
    crate::currencies::seed(&mut db, &services).await?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;

    {
        let client = bilibi_walkthrough_fixture::checking().await?;
        crate::seat_administrator(&mut db, &services, &client).await?;
    }
    let (admin, _) = login(&mut db, &users, "admin@example.test").await?;
    let role = {
        let client = db.get().await?;
        crate::tenant_owner_role(&**client, &admin).await?
    };
    grants
        .assign_role(&mut db, &admin, crate::MANAGER, role, true)
        .await?;
    let (manager, manager_token) = login(&mut db, &users, "manager@example.test").await?;
    let authority = SessionAuthority {
        users: &users,
        token: &manager_token,
    };

    // One working employment for the payroll contributions below.
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    services
        .get::<ReferenceData>(bilibi_people_reference_data::SERVICE)?
        .create_entry(
            &mut db,
            &admin,
            crate::COMPANY,
            &NewEntry::new("employment_type", "agent_type", "Agent proof type"),
        )
        .await
        .map_err(fail)?;
    let employee = workforce
        .create_employment(
            &mut db,
            &admin,
            crate::COMPANY,
            &NewEmployment::new(1, 1, "PA-001", "agent_type", "active"),
        )
        .await
        .map_err(fail)?;

    // The basic pay item changes between the two clocked days in January.
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    payroll
        .put_settings(&mut db, &manager, crate::COMPANY, "proof", &["MYR".into()])
        .await
        .map_err(fail)?;
    let classification = payroll
        .create_classification(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewClassification {
                code: "basic".into(),
                name: "Basic pay".into(),
                effective_from: date(2026, 1, 1),
                effective_to: None,
            },
        )
        .await
        .map_err(fail)?;
    let basic = NewItem {
        code: "basic".into(),
        name: "Basic pay".into(),
        classification_id: classification.id,
        currency: "MYR".into(),
        amount: Decimal::new(40, 0),
        effective_from: date(2026, 1, 1),
        effective_to: Some(date(2026, 1, 10)),
    };
    let earlier = payroll
        .create_item(&mut db, &manager, crate::COMPANY, &basic)
        .await
        .map_err(fail)?;
    let short = payroll
        .create_item(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewItem {
                code: "short".into(),
                ..basic.clone()
            },
        )
        .await
        .map_err(fail)?;
    let item = payroll
        .create_item(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewItem {
                amount: Decimal::new(100, 0),
                effective_from: date(2026, 1, 11),
                effective_to: None,
                ..basic
            },
        )
        .await
        .map_err(fail)?;
    let period = payroll
        .create_period(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewPeriod {
                code: "2026-01".into(),
                starts_on: date(2026, 1, 1),
                ends_on: date(2026, 1, 31),
                pay_on: date(2026, 2, 1),
            },
        )
        .await
        .map_err(fail)?;

    // The employee's own rate for this item: a run freezes it, and the
    // calculation uses the version in force on the pay date.
    let first_rate = payroll
        .create_employee_rate(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewEmployeeRate {
                employee_id: employee.id,
                item_id: item.id,
                rate: Decimal::new(50, 0),
                effective_from: date(2026, 1, 11),
                effective_to: None,
            },
        )
        .await
        .map_err(fail)?;

    // The payroll guide is registered.
    let guide = registry
        .guide(&**db.get().await?, &manager, "people.payroll")
        .await
        .map_err(fail)?;
    check(
        guide["title"]
            .as_str()
            .is_some_and(|title| !title.is_empty()),
        format!("expected a payroll guide, got {guide}"),
    )?;

    // 1. run.list on a company with no runs: a real empty list, not {company_id}.
    let empty = registry
        .read(
            &mut db,
            &manager,
            "people.payroll.run.list",
            &json!({"company_id": crate::COMPANY}),
        )
        .await
        .map_err(fail)?;
    check(
        empty["result"].as_array().is_some_and(Vec::is_empty),
        format!("expected no runs yet, got {empty}"),
    )?;

    // 2. run.create plan shows what will be frozen; an unknown period is refused.
    let access = services.get::<bilibi_agent::AgentAccess>("core/agent.grants")?;
    let (agent, scope) = crate::page_parity::agent_grant(&mut db, &access, &manager).await?;
    let create = [op(
        "people.payroll.run.create",
        json!({"company_id": crate::COMPANY, "period_id": period.id, "currency": "MYR"}),
    )];
    let plan = plans
        .preview_for_door(&mut db, &agent, &create)
        .await
        .map_err(fail)?;
    let preview = &plan["results"][0]["preview"]["result"];
    check(
        plan["valid"] == true
            && plan["operations"] == json!(create)
            && preview.get("expected").is_none()
            && preview["country"] == "proof"
            && preview["currency"] == "MYR"
            && preview["period"]["code"] == "2026-01",
        "expected the selected period in run.create",
    )?;
    let unknown_period = plans
        .preview(
            &mut db,
            &authority,
            &[op(
                "people.payroll.run.create",
                json!({"company_id": crate::COMPANY, "period_id": 999999, "currency": "MYR"}),
            )],
        )
        .await
        .map_err(fail)?;
    check(
        unknown_period["valid"] == false,
        format!("expected an unknown period to fail the plan, got {unknown_period}"),
    )?;

    // 3. The commit reports created metadata and the new run's id.
    let committed = save_plan(&mut db, &plans, &scope, &agent, &create, &plan)
        .await
        .map_err(fail)?;
    let run_id = committed["results"][0]["result"]["result"]["id"]
        .as_i64()
        .ok_or_else(|| fail(format!("expected a created run id, got {committed}")))?;
    check(
        committed["results"][0]["created"]["kind"] == "payroll_run",
        format!("expected created payroll_run metadata, got {committed}"),
    )?;

    // A second run for the same period and currency is refused at plan time.
    let duplicate = plans
        .preview(&mut db, &authority, &create)
        .await
        .map_err(fail)?;
    check(
        duplicate["valid"] == false,
        format!("expected a duplicate run to fail the plan, got {duplicate}"),
    )?;

    // 4. run.list and run.get now see the run.
    let listed = registry
        .read(
            &mut db,
            &manager,
            "people.payroll.run.list",
            &json!({"company_id": crate::COMPANY}),
        )
        .await
        .map_err(fail)?;
    check(
        listed["result"].as_array().is_some_and(|rows| {
            rows.len() == 1
                && rows[0]["run_id"] == run_id
                && rows[0]["period_code"] == "2026-01"
                && rows[0]["locked"] == false
        }),
        format!("expected the new run in run.list, got {listed}"),
    )?;
    let read = registry
        .read(
            &mut db,
            &manager,
            "people.payroll.run.get",
            &json!({"company_id": crate::COMPANY, "run_id": run_id}),
        )
        .await
        .map_err(fail)?;
    check(
        read["result"]["id"] == run_id && read["result"]["snapshot"]["period"]["code"] == "2026-01",
        format!("expected the run with its snapshot from run.get, got {read}"),
    )?;

    // 5. calculate with an unknown run_id is refused at plan time ...
    let unknown = plans
        .preview(
            &mut db,
            &authority,
            &[op(
                "people.payroll.run.calculate",
                json!({"company_id": crate::COMPANY, "run_id": 999999}),
            )],
        )
        .await
        .map_err(fail)?;
    check(
        unknown["valid"] == false,
        format!("expected an unknown run_id to fail the plan, got {unknown}"),
    )?;
    // An unlocked run cannot be finished, even with valid input.
    let finish = [op(
        "people.payroll.run.calculate",
        json!({"company_id":crate::COMPANY,"run_id":run_id}),
    )];
    let unlocked = plans
        .preview(&mut db, &authority, &finish)
        .await
        .map_err(fail)?;
    check(
        unlocked["valid"] == false
            && unlocked["results"][0]["error"]["fields"]["payroll"][0]
                == "Lock setup before you finish this run.",
        format!("expected a lock instruction, got {unlocked}"),
    )?;

    // 6. Payroll create previews carry the saved row and created metadata.
    let intake = [op(
        "people.payroll.run.intake",
        json!({
            "company_id": crate::COMPANY,
            "run_id": run_id,
            "employee_id": employee.id,
            "item_id": item.id,
            "source_key": "agent-basic",
            "evidence": "agent proof",
            "on_date": "2026-01-15",
            "units": "1.5",
            "direction": "earning",
        }),
    )];
    // Even unrelated evidence on the 15th cannot reserve the 10th for manual pay.
    let mut manual = intake[0].input.clone();
    manual["source_key"] = json!(format!("time:{}:2026-01-10", employee.id));
    let reserved = plans
        .preview(
            &mut db,
            &authority,
            &[op("people.payroll.run.intake", manual)],
        )
        .await
        .map_err(fail)?;
    check(
        reserved["valid"] == false
            && reserved["results"][0]["error"]["fields"]["source_key"][0].is_string(),
        "a manual line must leave imported time references free",
    )?;
    let intake_plan = plans
        .preview(&mut db, &authority, &intake)
        .await
        .map_err(fail)?;
    check(
        intake_plan["valid"] == true
            && intake_plan["results"][0]["preview"]["result"]["contribution"]["units"] == "1.5"
            && intake_plan["results"][0]["preview"]["result"]["run"]["run_id"] == run_id,
        format!("expected the planned contribution in the preview, got {intake_plan}"),
    )?;

    // 6b. The committed contribution calculates at the employee rate, and a
    // later rate version never rewrites that calculation.
    plans
        .commit(&mut db, &manager, &authority, &intake)
        .await
        .map_err(fail)?;
    payroll
        .lock_run(&mut db, &manager, crate::COMPANY, run_id)
        .await
        .map_err(fail)?;
    // The clock supplies the quantity, and a later punch invalidates a
    // reviewed amount before it can become an immutable contribution.
    use bilibi_people_attendance::{Attendance, ClockInput, EventType};
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    let time = [op(
        "people.payroll.run.add_time",
        json!({"company_id":crate::COMPANY,"run_id":run_id,
        "employee_ids":[employee.id],"item_id":item.id,"basis":"clock_days"}),
    )];
    let before_time = plans
        .preview_for_door(&mut db, &agent, &finish)
        .await
        .map_err(fail)?;
    check(
        before_time["results"][0]["preview"]["result"]["net"] == "75.00",
        "net before time",
    )?;
    let reviews = services.get::<Reviews>("base/agent_api.reviews")?;
    let session = || mcp::Session {
        scope: &scope,
        authority: &agent,
        step_up: &step_up,
        reviews: &reviews,
        chat: None,
    };
    let card = bilibi_agent_api::open_review(
        &mut db,
        &registry,
        &plans,
        &session(),
        json!({"key":time[0].key,"entries":[time[0].input]}),
    )
    .await
    .map_err(|error| fail(error.into_error()))?;
    check(
        card["operation"]["input"]["properties"]
            .get("expected")
            .is_none(),
        "the time revision must not be editable",
    )?;
    let batch = json!({"review_id":card["review_id"],"review_rows":[0],"operations":time});
    let call = async |db: &mut bilibi_database::Db, name: &str, args: Value| {
        mcp::card_call(db, &registry, &plans, session(), name, args).await
    };
    let clock_day = async |db: &mut bilibi_database::Db, day: i32| -> Result<()> {
        for (hour, event) in [(9, EventType::In), (17, EventType::Out)] {
            let at = format!("2026-01-{day}T{hour:02}:00:00Z");
            attendance
                .record_clock(
                    db,
                    &manager,
                    crate::COMPANY,
                    employee.id,
                    &ClockInput::new(&at, event, "proof", at.parse().map_err(fail)?),
                )
                .await
                .map_err(fail)?;
        }
        Ok(())
    };
    let check_card = async |db: &mut bilibi_database::Db, amount: &str| -> Result<Value> {
        let plan = call(db, "plan", batch.clone()).await?;
        let checked = &plan["structuredContent"];
        let pay = &checked["results"][0]["preview"]["result"];
        check(
            checked["valid"] == true
                && pay["amount"] == amount
                && pay["lines"][0]["evidence"] == "Attendance · daily"
                && pay.get("expected").is_none()
                && checked["submission"]["check"].is_string(),
            "expected a checked amount on the card",
        )?;
        let mut args = batch.clone();
        args["review_check"] = checked["submission"]["check"].clone();
        Ok(args)
    };
    clock_day(&mut db, 10).await?;
    let first = check_card(&mut db, "40.00").await?;
    clock_day(&mut db, 11).await?;
    let stale = call(&mut db, "commit", first).await?;
    check(
        stale["isError"] == true && stale["structuredContent"]["error"] == "plan_rejected",
        "a stale card must not add a second day",
    )?;
    check(
        plans
            .commit(&mut db, &manager, &authority, &time)
            .await
            .is_err(),
        "committing without a reviewed revision must be refused",
    )?;
    let mut partial = time[0].input.clone();
    partial["item_id"] = json!(short.id);
    let gap = plans
        .preview(
            &mut db,
            &authority,
            &[op("people.payroll.run.add_time", partial)],
        )
        .await
        .map_err(fail)?;
    check(
        gap["valid"] == false
            && gap["results"][0]["error"]["fields"]["time"][0]
                == "Choose a pay item that covers 2026-01-11.",
        "a different code with the same name must not fill a missing day",
    )?;
    let current = check_card(&mut db, "90.00").await?;
    let added = call(&mut db, "commit", current).await?;
    let saved = &added["structuredContent"]["results"][0]["result"]["result"];
    check(
        saved["amount"] == "90.00"
            && saved["lines"][1]["evidence"] == "Attendance · daily"
            && saved.get("expected").is_none(),
        "the checked card should save both days",
    )?;
    let mut replay = time[0].input.clone();
    replay["item_id"] = json!(earlier.id);
    let repeated = plans
        .preview(
            &mut db,
            &authority,
            &[op("people.payroll.run.add_time", replay)],
        )
        .await
        .map_err(fail)?;
    check(
        repeated["results"][0]["preview"]["result"]["days"] == 0,
        "choosing the other version must recognise both paid days",
    )?;
    check(
        matches!(
            save_plan(&mut db, &plans, &scope, &agent, &finish, &before_time).await,
            Err(bilibi_agent_api::Error::PlanRejected(_))
        ),
        "the original finish plan must refuse the changed net pay",
    )?;
    let preview = plans
        .preview_for_door(&mut db, &agent, &finish)
        .await
        .map_err(fail)?;
    let rule = &preview["results"][0]["preview"]["result"];
    check(
        rule["requires_approval"] == false
            && rule["net"] == "165.00"
            && rule.get("expected").is_none(),
        "no published payroll rule",
    )?;
    save_plan(&mut db, &plans, &scope, &agent, &finish, &preview)
        .await
        .map_err(fail)?;
    let output = payroll
        .run_output(&mut db, &manager, crate::COMPANY, run_id)
        .await
        .map_err(fail)?;
    check(
        output
            .decision
            .as_ref()
            .is_some_and(|d| d.outcome == "finished" && d.created_by_actor_id == manager.user()),
        "agent finishes for the signed-in preparer",
    )?;
    let calculation = output
        .calculation
        .ok_or_else(|| fail("expected a calculation"))?;
    let lines = &calculation.snapshot["result"]["lines"];
    check(
        lines[1]["item_id"] == earlier.id
            && lines[1]["amount"] == "40.00"
            && lines[2]["item_id"] == item.id
            && lines[2]["amount"] == "50.00",
        "time must use the first item rate and then the second version's employee rate",
    )?;
    let line = &lines[0];
    check(
        line["rate"] == "50.000000" && line["amount"] == "75.00",
        format!("expected the employee rate to price the line, got {line}"),
    )?;
    check(
        calculation.snapshot["result"]["totals"][0]["net"] == "165.00",
        "two clocked days plus the direct earning",
    )?;
    let capability = bilibi_people_attendance::TIME_VIEW;
    use bilibi_authz::grants::Direct;
    grants
        .set_direct(
            &mut db,
            &admin,
            crate::MANAGER,
            capability,
            Some(Direct::Deny),
        )
        .await?;
    let view = registry
        .read(
            &mut db,
            &manager,
            "people.payroll.run.get",
            &json!({"company_id":crate::COMPANY,"run_id":run_id}),
        )
        .await
        .map_err(fail)?;
    let daily: Vec<_> = view["result"]["contributions"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .filter(|row| {
            row["source_key"]
                .as_str()
                .is_some_and(|key| key.starts_with("time:"))
        })
        .collect();
    check(
        daily.len() == 2
            && daily.iter().all(|row| {
                row["evidence"] == "Attendance · daily" && row["hourly_minutes"].is_null()
            }),
        format!("daily payroll evidence contains only the source, got {daily:?}"),
    )?;
    grants
        .set_direct(&mut db, &admin, crate::MANAGER, capability, None)
        .await?;
    let digest = calculation.digest;
    // The closing update stores a real instant whatever the session zone.
    db.get()
        .await?
        .batch_execute("SET TIME ZONE 'Asia/Kuala_Lumpur'")
        .await?;
    payroll
        .create_employee_rate(
            &mut db,
            &manager,
            crate::COMPANY,
            &NewEmployeeRate {
                employee_id: employee.id,
                item_id: item.id,
                rate: Decimal::new(60, 0),
                effective_from: date(2026, 2, 1),
                effective_to: None,
            },
        )
        .await
        .map_err(fail)?;
    let after = payroll
        .run_output(&mut db, &manager, crate::COMPANY, run_id)
        .await
        .map_err(fail)?;
    check(
        after.calculation.is_some_and(|c| c.digest == digest),
        "expected a later rate version to leave the past calculation unchanged",
    )?;
    let clock = db
        .get()
        .await?
        .query_one(
            "SELECT extract(epoch FROM updated_at)::bigint AS at, extract(epoch FROM now())::bigint AS now FROM people_payroll_employee_rates WHERE id=$1",
            &[&first_rate.id],
        )
        .await?;
    let (at, now): (i64, i64) = (clock.get("at"), clock.get("now"));
    check(
        (now - at).abs() < 120,
        format!("expected a real closing instant in any session zone, got {at} vs {now}"),
    )?;
    db.get().await?.batch_execute("SET TIME ZONE 'UTC'").await?;
    let rates = registry
        .read(
            &mut db,
            &manager,
            "people.payroll.employee_rate.list",
            &json!({"company_id": crate::COMPANY}),
        )
        .await
        .map_err(fail)?;
    check(
        rates["result"].as_array().is_some_and(|rows| {
            rows.len() == 2
                && rows[0]["id"] == first_rate.id
                && rows[0]["rate"] == "50.000000"
                && rows[0]["effective_to"] == "2026-01-31"
        }),
        format!("expected the first version closed by the raise, got {rates}"),
    )?;

    // 7. Attendance shift.create: a real preview and created metadata.
    let shift = [op(
        "people.attendance.shift.create",
        json!({"company_id": crate::COMPANY, "code": "day", "name": "Day shift", "starts_at": "09:00", "ends_at": "17:00", "break_minutes": 60}),
    )];
    let shift_plan = plans
        .preview(&mut db, &authority, &shift)
        .await
        .map_err(fail)?;
    let preview = &shift_plan["results"][0]["preview"]["result"];
    check(
        shift_plan["valid"] == true
            && preview["code"] == "day"
            && preview["name"] == "Day shift"
            && preview["break_minutes"] == 60
            && preview["starts_at"]
                .as_str()
                .is_some_and(|t| t.starts_with("09:00")),
        format!("expected a meaningful shift.create preview, got {shift_plan}"),
    )?;
    let shift_commit = plans
        .commit(&mut db, &manager, &authority, &shift)
        .await
        .map_err(fail)?;
    check(
        shift_commit["results"][0]["created"]["kind"] == "shift_template"
            && shift_commit["results"][0]["result"]["result"]["id"]
                .as_i64()
                .is_some_and(|id| id > 0),
        format!("expected created shift_template metadata, got {shift_commit}"),
    )?;

    let shift_id = shift_commit["results"][0]["result"]["result"]["id"]
        .as_i64()
        .ok_or_else(|| fail("missing shift id"))?;

    // Reject validly shaped inputs that cannot be saved in this company.
    for invalid in [
        shift[0].clone(),
        op(
            "people.attendance.roster.plan",
            json!({"company_id":crate::COMPANY,"employee_id":i64::MAX,"kind":"rest","on_date":"2026-01-05"}),
        ),
        op(
            "people.attendance.roster.plan_bulk",
            json!({"company_id":crate::COMPANY,"entries":[{"employee_id":employee.id,"kind":"shift","shift_template_id":i64::MAX,"on_date":"2026-01-05"}]}),
        ),
        op(
            "people.payroll.period.create",
            json!({"company_id":crate::COMPANY,"code":"late","starts_on":"2026-03-01","ends_on":"2026-03-31","pay_on":"2026-03-01"}),
        ),
        op(
            "people.payroll.classification.create",
            json!({"company_id":crate::COMPANY,"code":"basic","name":"Overlap","effective_from":"2026-01-02"}),
        ),
    ] {
        let plan = plans
            .preview(&mut db, &authority, &[invalid])
            .await
            .map_err(fail)?;
        check(
            plan["valid"] == false,
            format!("expected rejection during preview, got {plan}"),
        )?;
    }
    let normalized = plans
        .preview(
            &mut db,
            &authority,
            &[op(
                "people.payroll.settings.replace",
                json!({"company_id":crate::COMPANY,"country":" proof ","currencies":["MYR","MYR"]}),
            )],
        )
        .await
        .map_err(fail)?;
    let settings = &normalized["results"][0]["preview"]["result"];
    check(
        settings["country"] == "proof" && settings["currencies"] == json!(["MYR"]),
        format!("expected normalized settings, got {normalized}"),
    )?;

    // 8. shift.update rewrites the same template in place, with a break window.
    let update = [op(
        "people.attendance.shift.update",
        json!({
            "company_id": crate::COMPANY,
            "id": shift_id,
            "code": "day",
            "name": "Day shift edited",
            "starts_at": "10:00",
            "ends_at": "18:00",
            "break_minutes": 0,
            "break_window_start": "13:00",
            "break_window_end": "15:00",
        }),
    )];
    let update_plan = plans
        .preview(&mut db, &authority, &update)
        .await
        .map_err(fail)?;
    check(
        update_plan["valid"] == true
            && update_plan["results"][0]["preview"]["result"]["break_window"]
                .as_str()
                .is_some_and(|window| window.starts_with("13:00")),
        format!("expected the break window in the update preview, got {update_plan}"),
    )?;
    let update_commit = plans
        .commit(&mut db, &manager, &authority, &update)
        .await
        .map_err(fail)?;
    check(
        update_commit["results"][0]["result"]["result"]["id"] == shift_id
            && update_commit["results"][0]["result"]["result"]["break_window_end_minute"]
                == 15 * 60,
        format!("expected the same template rewritten, got {update_commit}"),
    )?;

    // An overnight shift may place its break window across midnight, but a
    // window as long as the shift is refused.
    let overnight = [op(
        "people.attendance.shift.create",
        json!({
            "company_id": crate::COMPANY,
            "code": "night",
            "name": "Night shift",
            "starts_at": "22:00",
            "ends_at": "06:00",
            "break_minutes": 0,
            "break_window_start": "23:30",
            "break_window_end": "01:30",
        }),
    )];
    let overnight_plan = plans
        .preview(&mut db, &authority, &overnight)
        .await
        .map_err(fail)?;
    check(
        overnight_plan["valid"] == true,
        format!("expected an overnight break window to plan, got {overnight_plan}"),
    )?;
    let overnight_commit = plans
        .commit(&mut db, &manager, &authority, &overnight)
        .await
        .map_err(fail)?;
    check(
        overnight_commit["results"][0]["result"]["result"]["break_window_start_minute"]
            == 23 * 60 + 30
            && overnight_commit["results"][0]["result"]["result"]["break_window_end_minute"] == 90,
        format!("expected the overnight break window to be kept, got {overnight_commit}"),
    )?;
    let whole_shift = plans
        .preview(
            &mut db,
            &authority,
            &[op(
                "people.attendance.shift.create",
                json!({
                    "company_id": crate::COMPANY,
                    "code": "night2",
                    "name": "Night shift 2",
                    "starts_at": "22:00",
                    "ends_at": "06:00",
                    "break_minutes": 0,
                    "break_window_start": "22:00",
                    "break_window_end": "06:00",
                }),
            )],
        )
        .await
        .map_err(fail)?;
    check(
        whole_shift["valid"] == false,
        format!("expected a whole-shift break window to fail the plan, got {whole_shift}"),
    )?;

    // 9. roster.plan_bulk plans a week of one employee in one reviewed step.
    let days = [
        "2026-01-05",
        "2026-01-06",
        "2026-01-07",
        "2026-01-08",
        "2026-01-09",
    ];
    let entries: Vec<Value> = days
        .iter()
        .map(|day| {
            json!({"employee_id": employee.id, "on_date": day, "kind": "shift", "shift_template_id": shift_id})
        })
        .collect();
    let bulk = [op(
        "people.attendance.roster.plan_bulk",
        json!({"company_id": crate::COMPANY, "entries": entries}),
    )];
    let bulk_plan = plans
        .preview(&mut db, &authority, &bulk)
        .await
        .map_err(fail)?;
    check(
        bulk_plan["valid"] == true
            && bulk_plan["results"][0]["preview"]["result"]["count"] == 5
            && bulk_plan["results"][0]["preview"]["result"]["entries"][0]["roster"]["kind"]
                == "shift",
        format!("expected five planned employee days, got {bulk_plan}"),
    )?;
    let repeated = [op(
        "people.attendance.roster.plan_bulk",
        json!({"company_id": crate::COMPANY, "entries": [entries[0], entries[0]]}),
    )];
    let repeated_plan = plans
        .preview(&mut db, &authority, &repeated)
        .await
        .map_err(fail)?;
    check(
        repeated_plan["valid"] == false,
        format!("expected a repeated employee day to fail the plan, got {repeated_plan}"),
    )?;
    let bulk_commit = plans
        .commit(&mut db, &manager, &authority, &bulk)
        .await
        .map_err(fail)?;
    check(
        bulk_commit["results"][0]["result"]["result"]["entries"]
            .as_array()
            .is_some_and(|rows| rows.len() == 5 && rows.iter().all(|row| row["changed"] == true)),
        format!("expected five new roster entries, got {bulk_commit}"),
    )?;
    let replay = plans
        .commit(&mut db, &manager, &authority, &bulk)
        .await
        .map_err(fail)?;
    check(
        replay["results"][0]["result"]["result"]["entries"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["changed"] == false)),
        format!("expected the bulk replay to change nothing, got {replay}"),
    )?;

    crate::payroll_statutory::verify(
        &mut db,
        &admin,
        &services,
        &manager,
        &authority,
        employee.id,
        classification.id,
    )
    .await?;
    println!(
        "People agent proof ready: {}",
        json!({"company": crate::COMPANY, "run": run_id, "employee": employee.id, "period": period.id})
    );
    Ok(())
}

walkthrough_command!(
    "people-agent",
    |url, _argument| async move { run(url).await }
);
