//! AI Connect reads of the People pages, against the records the other
//! proofs left behind: every read opens for a person who may open its page,
//! is refused without the permission or in another tenant's company, names the
//! operations open next, and shows nobody who stored a row. Then the jobs the
//! reads are for: submit, find what waits, decide it from that one answer.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_claims::Claims;
use bilibi_people_leave::{Leave, NewLeaveType};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_user::UserService;
use jiff::ToSpan;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio_postgres::Transaction;

/// Every read of a People page, by key. The ones that need an id get it from
/// the list beside them.
const READS: &[&str] = &[
    "people.attendance.adjustment.list",
    "people.attendance.allowance.list",
    "people.attendance.my.get",
    "people.attendance.roster.get",
    "people.attendance.settings.get",
    "people.claims.handoff.list",
    "people.claims.my.get",
    "people.claims.request.list",
    "people.claims.setup.get",
    "people.employee_workspace.employee.list",
    "people.employee_workspace.view.list",
    "people.leave.my.get",
    "people.leave.policy.get",
    "people.leave.request.list",
    "people.organisation.position.list",
    "people.payroll.attendance_mapping.list",
    "people.payroll.employee_rate.list",
    "people.payroll.run.list",
    "people.payroll.setup.get",
    "people.performance.description.list",
    "people.performance.my.get",
    "people.performance.planning.get",
    "people.performance.review.list",
    "people.performance.target.list",
    "people.progression.my.get",
    "people.progression.policy.list",
    "people.reference_data.exception.list",
    "people.skills.action.list",
    "people.skills.action_planning.get",
    "people.skills.assessment.list",
    "people.skills.assessment_planning.get",
    "people.skills.catalog.get",
    "people.skills.gap.list",
    "people.skills.my.get",
    "people.skills.policy.get",
    "people.training.attendance.list",
    "people.training.budget.list",
    "people.training.course.list",
    "people.training.effectiveness.get",
    "people.training.my.get",
    "people.training.plan.list",
    "people.training.request.list",
    "people.training.session.list",
    "people.training.team_passport.list",
    "people.workforce.settings.get",
];
/// The list, the field in it and the read that takes it.
const DETAILS: &[(&str, &str, &str, &str)] = &[
    (
        "people.employee_workspace.employee.list",
        "/0/employee_id",
        "people.employee_workspace.employee.get",
        "employee_id",
    ),
    (
        "people.payroll.run.list",
        "/0/run_id",
        "people.payroll.run.get",
        "run_id",
    ),
    (
        "people.performance.review.list",
        "/0/id",
        "people.performance.review.get",
        "id",
    ),
    (
        "people.skills.catalog.get",
        "/profiles/0/id",
        "people.skills.profile.get",
        "profile_id",
    ),
    (
        "people.training.attendance.list",
        "/sessions/0/id",
        "people.training.attendance.list",
        "session_id",
    ),
];

struct Session<'a> {
    users: &'a UserService,
    token: String,
}
impl PlanAuthority for Session<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.users.sessions.hold(tx, &self.token).await?,
                credential_binding: format!("people-reads:{}", self.token),
            })
        })
    }
}

fn fail(error: impl std::fmt::Display) -> Error {
    eprintln!("people reads: {error}");
    Error::Invalid
}
fn check(ok: bool, what: impl std::fmt::Display) -> Result<()> {
    if ok {
        println!("people reads: {what}");
        Ok(())
    } else {
        Err(fail(format!("failed: {what}")))
    }
}

async fn login<'a>(
    db: &mut Db,
    users: &'a UserService,
    email: &str,
) -> Result<(Scope, Session<'a>)> {
    let token = users
        .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
        .await
        .map_err(fail)?
        .token;
    let client = db.get().await?;
    let scope = users.sessions.check(&**client, &token).await?;
    Ok((scope, Session { users, token }))
}

struct Door<'a> {
    registry: &'a Registry,
    plans: &'a Plans,
}
impl Door<'_> {
    async fn read(&self, db: &mut Db, scope: &Scope, key: &str, input: Value) -> Result<Value> {
        let answer = self
            .registry
            .read(db, scope, key, &input)
            .await
            .map_err(|error| fail(format!("{key} {input}: {error}")))?;
        Ok(answer["result"].clone())
    }
    async fn refuses(&self, db: &mut Db, scope: &Scope, key: &str, input: Value) -> Result<String> {
        match self.registry.read(db, scope, key, &input).await {
            Ok(answer) => Err(fail(format!("{key} {input} answered {answer}"))),
            Err(error) => Ok(error.to_string()),
        }
    }
    /// Dry run, then commit, as one reviewed write.
    async fn write(
        &self,
        db: &mut Db,
        scope: &Scope,
        session: &Session<'_>,
        key: &str,
        input: Value,
    ) -> Result<Value> {
        let operations = [PlannedOperation {
            key: key.into(),
            input,
        }];
        let plan = self
            .plans
            .preview(db, session, &operations)
            .await
            .map_err(fail)?;
        if plan["valid"] != true {
            return Err(fail(format!("{key} was not planned: {plan}")));
        }
        let saved = self
            .plans
            .commit(db, scope, session, &operations)
            .await
            .map_err(fail)?;
        Ok(saved["results"][0]["result"]["result"].clone())
    }
}

/// What the answers showed: the operations offered, and any stored actor.
#[derive(Default)]
struct Seen {
    next: Vec<String>,
    actors: Vec<String>,
}
fn inspect(key: &str, value: &Value, seen: &mut Seen) {
    match value {
        Value::Object(fields) => {
            for (field, value) in fields {
                // The Skill rules page shows a reminder's recipient account.
                if field != "recipient_user_id"
                    && ["actor", "impersonator", "user_id"]
                        .iter()
                        .any(|part| field.contains(part))
                {
                    seen.actors.push(format!("{key}: {field}"));
                }
                if field == "next" {
                    let steps = value.as_array().into_iter().flatten();
                    seen.next
                        .extend(steps.filter_map(Value::as_str).map(str::to_owned));
                }
                inspect(key, value, seen);
            }
        }
        Value::Array(rows) => {
            for row in rows {
                inspect(key, row, seen);
            }
        }
        _ => {}
    }
}

/// The first row of a list where `field` has `value`.
fn row<'a>(rows: &'a Value, field: &str, value: &Value) -> Result<&'a Value> {
    rows.as_array()
        .into_iter()
        .flatten()
        .find(|row| row[field] == *value)
        .ok_or_else(|| fail(format!("no row with {field} {value} in {rows}")))
}
fn offers(row: &Value, key: &str) -> bool {
    row["next"]
        .as_array()
        .is_some_and(|next| next.iter().any(|step| step == key))
}

/// `jobs` also carries a leave request and a claim through, on the records of
/// the default walkthrough.
pub(crate) async fn run(db: &mut Db, services: &Services, admin: &Scope, jobs: bool) -> Result<()> {
    println!("\n== AI Connect reads of the People pages");
    let grants = services.get::<Grants>("base/authz.grants")?;
    let people: Vec<_> = bilibi_authz::vocabulary()?
        .capabilities
        .keys()
        .copied()
        .filter(|key| key.starts_with("people."))
        .collect();
    let before = direct_grants(db, admin).await?;
    let checked = reads(db, services, admin, &people, jobs).await;
    // Later proofs and the browser keep the accounts as they were.
    for user in ACCOUNTS {
        for key in &people {
            let rule = before.get(&(user, (*key).to_owned())).copied();
            grants.set_direct(db, admin, user, key, rule).await?;
        }
    }
    checked
}

const ACCOUNTS: [i64; 3] = [crate::MANAGER, crate::VIEWER, crate::STAFF];

/// The people.* permissions given or denied to these accounts themselves.
async fn direct_grants(db: &Db, admin: &Scope) -> Result<BTreeMap<(i64, String), Direct>> {
    let client = db.get().await?;
    let rows = client
        .query(
            "SELECT user_id, capability, is_allowed FROM principal_capabilities WHERE tenant_id=$1 AND user_id=ANY($2) AND capability LIKE 'people.%'",
            &[&admin.tenant(), &ACCOUNTS.as_slice()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let rule = if row.get("is_allowed") {
                Direct::Allow(Reach::All)
            } else {
                Direct::Deny
            };
            ((row.get("user_id"), row.get("capability")), rule)
        })
        .collect())
}

async fn reads(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    people: &[&str],
    jobs: bool,
) -> Result<()> {
    let grants = services.get::<Grants>("base/authz.grants")?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let door = Door {
        registry: &registry,
        plans: &plans,
    };
    for key in people {
        let allow = Some(Direct::Allow(Reach::All));
        grants
            .set_direct(db, admin, crate::MANAGER, key, allow)
            .await?;
        grants
            .set_direct(db, admin, crate::VIEWER, key, Some(Direct::Deny))
            .await?;
    }
    let (manager, manager_session) = login(db, &users, "manager@example.test").await?;
    let (viewer, _) = login(db, &users, "viewer@example.test").await?;

    // ── Every read ────────────────────────────────────────────────────────
    let here = json!({"company_id": crate::COMPANY});
    let elsewhere = json!({"company_id": crate::OTHER_TENANT_COMPANY});
    let mut seen = Seen::default();
    let mut failed = Vec::new();
    for key in READS {
        let Ok(answer) = door.read(db, &manager, key, json!({})).await else {
            failed.push(*key);
            continue;
        };
        inspect(key, &answer, &mut seen);
        let named = door.read(db, &manager, key, here.clone()).await?;
        println!(
            "  {key}: {} bytes, {} with the company named",
            answer.to_string().len(),
            named.to_string().len()
        );
        for (who, input) in [(&viewer, json!({})), (&manager, elsewhere.clone())] {
            if door.refuses(db, who, key, input).await.is_err() {
                failed.push(*key);
            }
        }
    }
    check(
        failed.is_empty(),
        format!("every read opens with permission, is refused without it, and in another tenant's company {failed:?}"),
    )?;
    for (list, pointer, key, field) in DETAILS {
        let rows = door.read(db, &manager, list, here.clone()).await?;
        let Some(id) = rows.pointer(pointer) else {
            println!("  {key}: no record to open");
            continue;
        };
        let answer = door.read(db, &manager, key, json!({ *field: id })).await?;
        inspect(key, &answer, &mut seen);
        println!("  {key}: {} bytes", answer.to_string().len());
        door.refuses(db, &viewer, key, json!({ *field: id }))
            .await?;
        door.refuses(db, &manager, key, json!({ *field: 999_999_999 }))
            .await?;
    }
    let Seen {
        mut next,
        mut actors,
    } = seen;
    actors.sort();
    actors.dedup();
    check(
        actors.is_empty(),
        format!("no answer says who stored a row {actors:?}"),
    )?;
    next.sort();
    next.dedup();
    let client = db.get().await?;
    for key in &next {
        registry
            .describe(&**client, &manager, key)
            .await
            .map_err(|error| fail(format!("next names {key}: {error}")))?;
    }
    check(
        !next.is_empty(),
        format!("each next is an operation: {}", next.join(", ")),
    )?;

    // Payroll stays closed to everyone without a payroll permission.
    for key in people
        .iter()
        .filter(|key| key.starts_with("people.payroll."))
    {
        grants
            .set_direct(db, admin, crate::MANAGER, key, Some(Direct::Deny))
            .await?;
    }
    for key in READS
        .iter()
        .filter(|key| key.starts_with("people.payroll."))
    {
        door.refuses(db, &manager, key, json!({})).await?;
    }
    let run = json!({"run_id": 1});
    door.refuses(db, &manager, "people.payroll.run.get", run)
        .await?;
    check(true, "payroll is refused without a payroll permission")?;
    if !jobs {
        return Ok(());
    }
    // Only what an employee needs for their own leave and claims.
    for key in [bilibi_people_leave::SELF_VIEW, bilibi_people_claims::SUBMIT] {
        let allow = Some(Direct::Allow(Reach::All));
        grants
            .set_direct(db, admin, crate::STAFF, key, allow)
            .await?;
    }
    let (staff, staff_session) = login(db, &users, "staff@example.test").await?;

    leave(
        db,
        services,
        &door,
        (&manager, &manager_session),
        (&staff, &staff_session),
    )
    .await?;
    claims(
        db,
        services,
        &door,
        (&manager, &manager_session),
        (&staff, &staff_session),
    )
    .await
}

type Person<'a> = (&'a Scope, &'a Session<'a>);

/// "How much leave do I have, book it" and "what waits for me, approve it".
async fn leave(
    db: &mut Db,
    services: &Services,
    door: &Door<'_>,
    (manager, manager_session): Person<'_>,
    (staff, staff_session): Person<'_>,
) -> Result<()> {
    let leave = services.get::<Leave>(bilibi_people_leave::SERVICE)?;
    let mut kind = NewLeaveType::new("ai-reads", "AI reads walkthrough", "day");
    kind.balance_required = false;
    let kind = leave
        .create_type(db, manager, crate::COMPANY, &kind)
        .await
        .map_err(fail)?;
    let today = leave
        .today(db, manager, crate::COMPANY)
        .await
        .map_err(fail)?;
    let direct_day = today.checked_add(199.days()).map_err(fail)?.to_string();
    let day = today.checked_add(200.days()).map_err(fail)?.to_string();

    let my = door
        .read(db, staff, "people.leave.my.get", json!({}))
        .await?;
    check(
        my["requires_approval"] == false && my["approvers"] == json!([]),
        "leave: approval is off by default with no approver list noise",
    )?;
    let known = my["balances"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|balance| balance["leave_type"]["code"] == "ai-reads")
        .ok_or_else(|| fail(format!("no balance of the new type in {my}")))?;
    let submit = "people.leave.request.submit";
    let booked = door
        .write(
            db,
            staff,
            staff_session,
            submit,
            json!({
                "company_id": my["company_id"],
                "leave_type_id": known["leave_type"]["id"],
                "starts_on": direct_day,
                "ends_on": direct_day,
                "request_key": "ai-reads-direct",
            }),
        )
        .await?;
    check(
        booked["status"] == "booked" && booked["decided_by_name"].is_string(),
        format!("leave: books in one step with actor name when no rule is published: {booked}"),
    )?;

    crate::leave_review::publish(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        crate::COMPANY,
    )
    .await?;
    let request = |key: &str| {
        json!({
            "company_id": my["company_id"], "leave_type_id": known["leave_type"]["id"],
            "starts_on": day, "ends_on": day, "request_key": key,
        })
    };
    let saved = door
        .write(db, staff, staff_session, submit, request("ai-reads-staff"))
        .await?;
    let own = door
        .write(
            db,
            manager,
            manager_session,
            submit,
            request("ai-reads-own"),
        )
        .await?;
    check(true, "leave: one read gives what submitting needs")?;

    let list = "people.leave.request.list";
    let filter = json!({"leave_type_id": kind.id});
    let waiting = door.read(db, manager, list, filter.clone()).await?;
    let mine = row(&waiting, "id", &own["id"])?;
    check(
        mine["next"].as_array().is_some_and(Vec::is_empty),
        "leave: nothing is offered on the approver's own request",
    )?;
    let theirs = row(&waiting, "id", &saved["id"])?;
    check(
        theirs["employee_name"].is_string()
            && theirs["leave_type"] == "AI reads walkthrough"
            && offers(theirs, "people.leave.request.decide"),
        format!("leave: the waiting request names who and what: {theirs}"),
    )?;
    let none = json!({"query": "nobody has this name"});
    check(
        door.read(db, manager, list, none).await? == json!([]),
        "leave: a name nobody has finds nothing",
    )?;
    let approval = &theirs["approval"];
    door.write(
        db,
        manager,
        manager_session,
        "people.leave.request.decide",
        json!({
            "request": approval["request"],
            "stage": approval["stage"],
            "seat": approval["seat"],
            "version": approval["version"],
            "subject_version": approval["subject_version"],
            "routing_version": approval["routing_version"],
            "key": "ai-reads-leave-approve",
            "approve": true,
            "reason": "",
            "input": {},
        }),
    )
    .await?;
    let after = door.read(db, manager, list, filter).await?;
    check(
        row(&after, "id", &saved["id"]).is_err(),
        "leave: approved from the list's own answer, and no longer waiting",
    )?;
    let my = door
        .read(
            db,
            staff,
            "people.leave.my.get",
            json!({"leave_type_id": kind.id}),
        )
        .await?;
    check(
        row(&my["requests"], "id", &saved["id"])?["status"] == "approved"
            && row(&my["requests"], "id", &own["id"]).is_err(),
        "leave: the employee sees their own request approved, and nobody else's",
    )
}

/// The same two jobs for an expense claim, then the payment hand-off.
async fn claims(
    db: &mut Db,
    services: &Services,
    door: &Door<'_>,
    (manager, manager_session): Person<'_>,
    (staff, staff_session): Person<'_>,
) -> Result<()> {
    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    let currencies = ["USD".into(), "EUR".into()];
    claims
        .put_currencies(db, manager, crate::COMPANY, &currencies)
        .await
        .map_err(fail)?;
    let my = door
        .read(db, staff, "people.claims.my.get", json!({}))
        .await?;
    check(
        my["requires_approval"] == false,
        "claims: approval is off when no rule is published",
    )?;
    // The claim-workflow proof left this type: any employee, no receipt.
    let kind = my["claim_types"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|kind| kind["code"] == "other-currency" || kind["name"] == "other-currency")
        .ok_or_else(|| fail(format!("no open claim type in {}", my["claim_types"])))?;
    let kind = kind.get("claim_type_id").unwrap_or(&kind["id"]);
    let direct = door
        .write(
            db,
            staff,
            staff_session,
            "people.claims.request.submit",
            json!({
                "company_id": my["company_id"], "claim_type_id": kind, "incurred_on": "2025-06-09",
                "amount": "9.25", "currency": "EUR", "description": "Direct taxi without rule",
                "requires_approval": my["requires_approval"],
            }),
        )
        .await?;
    check(
        direct["status"] == "approved" && direct["decided_by_name"].is_string(),
        format!("claims: records approved in one step when no rule is published: {direct}"),
    )?;

    crate::claim_review::publish(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        crate::COMPANY,
    )
    .await?;
    let saved = door
        .write(
            db,
            staff,
            staff_session,
            "people.claims.request.submit",
            json!({
                "company_id": my["company_id"], "claim_type_id": kind, "incurred_on": "2025-06-10",
                "amount": "12.50", "currency": "EUR", "description": "Taxi for the AI reads proof",
                "requires_approval": true,
            }),
        )
        .await?;
    let list = "people.claims.request.list";
    let waiting = door
        .read(db, manager, list, json!({"status": "submitted"}))
        .await?;
    let claim = row(&waiting, "id", &saved["id"])?;
    check(
        claim["employee_name"].is_string() && offers(claim, "people.claims.request.decide"),
        format!("claims: the waiting claim names who and what: {claim}"),
    )?;
    let approval = &claim["approval"];
    door.write(
        db,
        manager,
        manager_session,
        "people.claims.request.decide",
        json!({
            "request": approval["request"],
            "stage": approval["stage"],
            "seat": approval["seat"],
            "version": approval["version"],
            "subject_version": approval["subject_version"],
            "routing_version": approval["routing_version"],
            "key": "ai-reads-claim-approve",
            "approve": true,
            "reason": "Capped to standard fare",
            "input": {"approved_amount": "10.00"},
        }),
    )
    .await?;
    let handoff = door
        .read(
            db,
            manager,
            "people.claims.handoff.list",
            json!({"currency": "EUR"}),
        )
        .await?;
    check(
        row(&handoff["waiting"], "currency", &json!("EUR")).is_ok(),
        format!("claims: approved money waits for the hand-off: {handoff}"),
    )?;
    let my = door
        .read(
            db,
            staff,
            "people.claims.my.get",
            json!({"status": "approved"}),
        )
        .await?;
    let approved = row(&my["claims"], "id", &saved["id"])?;
    check(
        approved["approved_amount"] == "10.00" && approved["decided_by_name"].is_string(),
        "claims: the employee sees the claim partially approved with reviewer name",
    )
}

walkthrough_step!(
    "people_reads",
    after = [
        "assessments",
        "claims_all_status",
        "employee_detail",
        "leave_after_unlink",
        "organisation_explorer",
        "page_parity",
        "participation",
        "skill_actions",
        "training_catalog_pages",
        "training_evaluation",
        "training_governance",
        "training_learning_pages",
    ],
    |ctx| async move {
        crate::people_reads::run(&mut ctx.db, &ctx.services, &ctx.admin, true).await?;
        Ok(())
    }
);

/// Opens every read on a database another proof has already filled.
async fn sweep(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(url)?;
    let mut db = pool.open();
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide(
        "bootstrap.composition",
        std::sync::Arc::new(bilibi_web::composition()),
    )?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let client = bilibi_walkthrough_fixture::checking().await?;
    let admin = services
        .get::<Authentication>("base/tenancy.authentication")?
        .authenticate(
            &**client,
            crate::TENANT,
            crate::ADMIN,
            "people-reads".into(),
        )
        .await?;
    run(&mut db, &services, &admin, false).await
}

walkthrough_command!(
    "people-reads",
    |url, _argument| async move { sweep(url).await }
);
