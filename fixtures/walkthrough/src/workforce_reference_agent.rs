//! Agent API proof for issue #111:
//! - `people.reference_data.entry.list` (starters, overrides, inactive suppression,
//!   kind filter, pagination, tenant isolation, capability check)
//! - `people.workforce.employment.create` and `.update` plan-time validation of
//!   `employment_type` and other choices, meaningful preview output, and non-null
//!   `created` metadata
//! - Grouped `people.reference_data.entry.create` + `people.workforce.employment.create`
//!   in one plan/commit
//! - Single-plan contact -> employment `$ref` chaining (both `core.affiliation.contact.create`
//!   with omitted `affiliation_id` and `core.person.create` + `core.affiliation.create`,
//!   plus supervisor `$ref` chaining)
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_person::{PersonInput, PersonKind, PersonService};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_user::UserService;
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
                credential_binding: format!("walkthrough-111:{}", self.token),
            })
        })
    }
}

fn fail(message: impl std::fmt::Display) -> Error {
    eprintln!("workforce-reference-agent proof failed: {message}");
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

async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = crate::pool(url)?;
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
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(&mut db).await?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let persons = services.get::<PersonService>(bilibi_person::SERVICE)?;

    let (admin, _) = login(&mut db, &users, "admin@example.test").await?;
    let role = {
        let client = db.get().await?;
        crate::tenant_owner_role(&**client, &admin).await?
    };
    grants
        .assign_role(&mut db, &admin, crate::MANAGER, role, true)
        .await?;

    let (manager, manager_token) = login(&mut db, &users, "manager@example.test").await?;
    let (viewer, _) = login(&mut db, &users, "viewer@example.test").await?;
    let authority = SessionAuthority {
        users: &users,
        token: &manager_token,
    };

    // 1. people.reference_data.entry.list on a fresh company: starters visible.
    let initial = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY, "kind": "employment_type"}),
        )
        .await
        .map_err(fail)?;
    let rows = initial["result"]
        .as_array()
        .ok_or_else(|| fail("entry.list result was not an array"))?;
    check(
        rows.len() == 3 && initial["meta"]["page"]["total"] == 3,
        format!("expected 3 starter employment_type entries, got {initial}"),
    )?;
    for code in ["full_time", "part_time", "contract"] {
        check(
            rows.iter().any(|row| {
                row["code"] == code
                    && row["kind"] == "employment_type"
                    && row["starter"] == true
                    && row["id"].is_null()
                    && row["active"] == true
            }),
            format!("missing starter {code} in {initial}"),
        )?;
    }
    println!("entry.list fresh starters passed");

    // Unauthorized caller and cross-tenant company are refused.
    let viewer_res = registry
        .read(
            &mut db,
            &viewer,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY}),
        )
        .await;
    check(
        matches!(viewer_res, Err(bilibi_agent_api::Error::Forbidden)),
        format!("expected viewer Forbidden, got {viewer_res:?}"),
    )?;
    let other_tenant = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::OTHER_TENANT_COMPANY}),
        )
        .await;
    check(
        matches!(
            other_tenant,
            Err(bilibi_agent_api::Error::NotFound | bilibi_agent_api::Error::Forbidden)
        ),
        format!("expected cross-tenant refusal, got {other_tenant:?}"),
    )?;
    println!("entry.list authz + tenant isolation passed");

    // Company overrides replace starters; inactive entries suppress starters unless include_inactive=true.
    let override_ops = [
        PlannedOperation {
            key: "people.reference_data.entry.create".into(),
            input: json!({"company_id": crate::COMPANY, "kind": "employment_type", "code": "full_time", "label": "Full-time staff"}),
        },
        PlannedOperation {
            key: "people.reference_data.entry.create".into(),
            input: json!({"company_id": crate::COMPANY, "kind": "employment_type", "code": "contract", "label": "Fixed contract"}),
        },
        PlannedOperation {
            key: "people.reference_data.entry.create".into(),
            input: json!({"company_id": crate::COMPANY, "kind": "cost_center", "code": "ENG", "label": "Engineering"}),
        },
    ];
    let override_commit = plans
        .commit(&mut db, &manager, &authority, &override_ops)
        .await
        .map_err(fail)?;
    check(
        override_commit["results"][0]["created"]["kind"] == "reference_entry",
        format!("expected created metadata on entry.create, got {override_commit}"),
    )?;
    let contract_id = override_commit["results"][1]["result"]["result"]["id"]
        .as_i64()
        .ok_or_else(|| fail("missing contract entry id"))?;
    // Deactivate `contract` directly in DB to verify inactive suppression and include_inactive.
    db.get()
        .await?
        .execute(
            "UPDATE people_reference_data_entries SET active = false WHERE id = $1",
            &[&contract_id],
        )
        .await?;
    let active_types = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY, "kind": "employment_type"}),
        )
        .await
        .map_err(fail)?;
    let active_rows = active_types["result"].as_array().ok_or(Error::Internal)?;
    check(
        active_rows.len() == 2
            && active_rows
                .iter()
                .any(|r| r["code"] == "full_time" && r["starter"] == false && r["id"].is_i64())
            && active_rows
                .iter()
                .any(|r| r["code"] == "part_time" && r["starter"] == true)
            && !active_rows.iter().any(|r| r["code"] == "contract"),
        format!("unexpected active employment_type list: {active_types}"),
    )?;
    let with_inactive = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY, "kind": "employment_type", "include_inactive": true}),
        )
        .await
        .map_err(fail)?;
    check(
        with_inactive["result"].as_array().is_some_and(|rows| {
            rows.len() == 3
                && rows
                    .iter()
                    .any(|r| r["code"] == "contract" && r["active"] == false)
        }),
        format!("expected inactive contract row when include_inactive=true: {with_inactive}"),
    )?;
    let cost_centers = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY, "kind": "cost_center"}),
        )
        .await
        .map_err(fail)?;
    check(
        cost_centers["result"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["code"] == "ENG"),
        format!("unexpected cost_center list: {cost_centers}"),
    )?;
    let page2 = registry
        .read(
            &mut db,
            &manager,
            "people.reference_data.entry.list",
            &json!({"company_id": crate::COMPANY, "page": 2, "page_size": 2}),
        )
        .await
        .map_err(fail)?;
    check(
        page2["meta"]["page"]["total"] == 3
            && page2["meta"]["page"]["page"] == 2
            && page2["result"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1),
        format!("unexpected pagination result: {page2}"),
    )?;
    println!("entry.list override, inactive filter, kind filter and pagination passed");

    // 2. employment.create rejects unknown employment_type at PLAN time with actionable message.
    let bad_type_preview = plans
        .preview(
            &mut db,
            &authority,
            &[PlannedOperation {
                key: "people.workforce.employment.create".into(),
                input: json!({
                    "company_id": crate::COMPANY,
                    "person_id": crate::MANAGER_PERSON,
                    "affiliation_id": crate::MANAGER_AFFILIATION,
                    "employment_type": "permanent",
                    "status": "active",
                }),
            }],
        )
        .await
        .map_err(fail)?;
    check(
        bad_type_preview["valid"] == false,
        format!("expected unknown employment_type to fail preview, got {bad_type_preview}"),
    )?;
    let err_msg = bad_type_preview["results"][0]["error"]["fields"]["employment_type"][0]
        .as_str()
        .unwrap_or("");
    check(
        err_msg.contains("people.reference_data.entry.list")
            && err_msg.contains("people.reference_data.entry.create"),
        format!("expected actionable employment_type error, got: {bad_type_preview}"),
    )?;
    println!("employment.create plan-time employment_type refusal passed");

    // Unaffiliated person with omitted affiliation_id fails at PLAN time.
    let unaffiliated = persons
        .create(
            &mut db,
            &manager,
            &PersonInput {
                name: "Unaffiliated Person".into(),
                kind: PersonKind::Human,
                email: None,
                phone: None,
            },
        )
        .await
        .map_err(fail)?;
    let no_aff_preview = plans
        .preview(
            &mut db,
            &authority,
            &[PlannedOperation {
                key: "people.workforce.employment.create".into(),
                input: json!({
                    "company_id": crate::COMPANY,
                    "person_id": unaffiliated.id.get(),
                    "employment_type": "full_time",
                    "status": "active",
                }),
            }],
        )
        .await
        .map_err(fail)?;
    check(
        no_aff_preview["valid"] == false
            && no_aff_preview["results"][0]["error"]["fields"]["affiliation_id"][0]
                .as_str()
                .is_some_and(|s| s.contains("core.affiliation.create")),
        format!("expected missing-affiliation refusal at preview, got {no_aff_preview}"),
    )?;

    // 3. Grouped entry.create + employment.create in ONE plan/commit succeeds!
    let grouped_ops = [
        PlannedOperation {
            key: "people.reference_data.entry.create".into(),
            input: json!({
                "company_id": crate::COMPANY,
                "kind": "employment_type",
                "code": "permanent",
                "label": "Permanent",
            }),
        },
        PlannedOperation {
            key: "people.workforce.employment.create".into(),
            input: json!({
                "company_id": crate::COMPANY,
                "person_id": crate::MANAGER_PERSON,
                "employment_type": "permanent",
                "status": "active",
                "employment_start": "2026-01-01",
            }),
        },
    ];
    let grouped_preview = plans
        .preview(&mut db, &authority, &grouped_ops)
        .await
        .map_err(fail)?;
    check(
        grouped_preview["valid"] == true,
        format!("expected grouped entry.create + employment.create preview valid, got {grouped_preview}"),
    )?;
    let emp_preview = &grouped_preview["results"][1]["preview"]["result"];
    check(
        emp_preview["employment_type"] == "permanent"
            && emp_preview["status"] == "active"
            && emp_preview["person_id"] == crate::MANAGER_PERSON
            && emp_preview["affiliation_id"] == crate::MANAGER_AFFILIATION,
        format!("expected meaningful preview fields, got {emp_preview}"),
    )?;
    let grouped_commit = plans
        .commit(&mut db, &manager, &authority, &grouped_ops)
        .await
        .map_err(fail)?;
    check(
        grouped_commit["results"][1]["created"]["kind"] == "employment"
            && grouped_commit["results"][1]["created"]["id_pointer"] == "/id",
        format!("expected non-null created metadata on employment.create, got {grouped_commit}"),
    )?;
    let manager_emp_id = grouped_commit["results"][1]["result"]["result"]["id"]
        .as_i64()
        .ok_or_else(|| fail("missing created manager employment id"))?;
    check(
        grouped_commit["results"][1]["result"]["result"]["affiliation_id"]
            == crate::MANAGER_AFFILIATION,
        format!("expected resolved affiliation_id in commit output, got {grouped_commit}"),
    )?;
    println!("grouped entry.create + employment.create plan & commit passed (employment {manager_emp_id})");

    // 4. Single-plan contact.create -> employment.create via $ref (omitting affiliation_id).
    let contact_chain_ops = [
        PlannedOperation {
            key: "core.affiliation.contact.create".into(),
            input: json!({
                "name": "Alice Chained",
                "organisation_id": crate::COMPANY,
                "title": "Team Lead",
                "work_email": "alice.chained@example.test",
            }),
        },
        PlannedOperation {
            key: "people.workforce.employment.create".into(),
            input: json!({
                "company_id": crate::COMPANY,
                "person_id": {"$ref": "1.id"},
                "employment_type": "permanent",
                "status": "active",
                "supervisor_employment_id": manager_emp_id,
            }),
        },
    ];
    let contact_chain_preview = plans
        .preview(&mut db, &authority, &contact_chain_ops)
        .await
        .map_err(fail)?;
    check(
        contact_chain_preview["valid"] == true,
        format!("expected contact.create -> employment.create preview valid, got {contact_chain_preview}"),
    )?;
    let contact_chain_commit = plans
        .commit(&mut db, &manager, &authority, &contact_chain_ops)
        .await
        .map_err(fail)?;
    let alice_aff_id = contact_chain_commit["results"][0]["result"]["result"]["affiliation"]["id"]
        .as_i64()
        .ok_or_else(|| fail("missing Alice affiliation id"))?;
    let alice_emp = &contact_chain_commit["results"][1]["result"]["result"];
    let alice_emp_id = alice_emp["id"]
        .as_i64()
        .ok_or_else(|| fail("missing Alice employment id"))?;
    check(
        contact_chain_commit["results"][1]["created"]["kind"] == "employment"
            && alice_emp["affiliation_id"] == alice_aff_id
            && alice_emp["supervisor_employment_id"] == manager_emp_id,
        format!("unexpected contact->employment commit result: {contact_chain_commit}"),
    )?;
    println!(
        "2-step contact.create -> employment.create $ref chain passed (employment {alice_emp_id})"
    );

    // 5. Multi-step person + affiliation + employment + chained subordinate supervisor $ref.
    let multi_chain_ops = [
        PlannedOperation {
            key: "core.person.create".into(),
            input: json!({"name": "Bob Lead", "kind": "human"}),
        },
        PlannedOperation {
            key: "core.affiliation.create".into(),
            input: json!({"person_id": {"$ref": "1.id"}, "organisation_id": crate::COMPANY, "title": "Supervisor"}),
        },
        PlannedOperation {
            key: "people.workforce.employment.create".into(),
            input: json!({
                "company_id": crate::COMPANY,
                "person_id": {"$ref": "1.id"},
                "affiliation_id": {"$ref": "2.id"},
                "employment_type": "full_time",
                "status": "active",
            }),
        },
        PlannedOperation {
            key: "core.affiliation.contact.create".into(),
            input: json!({"name": "Cara Report", "organisation_id": crate::COMPANY}),
        },
        PlannedOperation {
            key: "people.workforce.employment.create".into(),
            input: json!({
                "company_id": crate::COMPANY,
                "person_id": {"$ref": "4.id"},
                "employment_type": "part_time",
                "status": "probation",
                "supervisor_employment_id": {"$ref": "3.id"},
            }),
        },
    ];
    let multi_preview = plans
        .preview(&mut db, &authority, &multi_chain_ops)
        .await
        .map_err(fail)?;
    check(
        multi_preview["valid"] == true,
        format!("expected 5-step chain preview valid, got {multi_preview}"),
    )?;
    let multi_commit = plans
        .commit(&mut db, &manager, &authority, &multi_chain_ops)
        .await
        .map_err(fail)?;
    let bob_emp_id = multi_commit["results"][2]["result"]["result"]["id"]
        .as_i64()
        .ok_or_else(|| fail("missing Bob employment id"))?;
    let cara_emp = &multi_commit["results"][4]["result"]["result"];
    check(
        cara_emp["supervisor_employment_id"] == bob_emp_id,
        format!("expected Cara supervisor_employment_id == {bob_emp_id}, got {multi_commit}"),
    )?;
    println!("5-step person+affiliation+employment+supervisor $ref chain passed");

    // 6. employment.update rejects unknown employment_type at PLAN time and accepts active one.
    let bad_update_preview = plans
        .preview(
            &mut db,
            &authority,
            &[PlannedOperation {
                key: "people.workforce.employment.update".into(),
                input: json!({
                    "company_id": crate::COMPANY,
                    "employee_id": alice_emp_id,
                    "version": 1,
                    "field": "employment_type",
                    "value": "ghost_type",
                }),
            }],
        )
        .await
        .map_err(fail)?;
    check(
        bad_update_preview["valid"] == false
            && bad_update_preview["results"][0]["error"]["fields"]["employment_type"][0]
                .as_str()
                .is_some_and(|s| s.contains("people.reference_data.entry.list")),
        format!("expected update preview to reject ghost_type, got {bad_update_preview}"),
    )?;
    let good_update_op = [PlannedOperation {
        key: "people.workforce.employment.update".into(),
        input: json!({
            "company_id": crate::COMPANY,
            "employee_id": alice_emp_id,
            "version": 1,
            "field": "employment_type",
            "value": "full_time",
        }),
    }];
    let good_update_preview = plans
        .preview(&mut db, &authority, &good_update_op)
        .await
        .map_err(fail)?;
    check(
        good_update_preview["valid"] == true
            && good_update_preview["results"][0]["preview"]["result"]["field"] == "employment_type"
            && good_update_preview["results"][0]["preview"]["result"]["value"] == "full_time",
        format!("expected meaningful update preview, got {good_update_preview}"),
    )?;
    let updated: Value = plans
        .commit(&mut db, &manager, &authority, &good_update_op)
        .await
        .map_err(fail)?;
    check(
        updated["results"][0]["result"]["result"]["employment_type"] == "full_time"
            && updated["results"][0]["result"]["result"]["version"] == 2,
        format!("expected updated employment_type=full_time, version=2, got {updated}"),
    )?;
    println!("employment.update plan-time validation and commit passed");

    users.logout(&mut db, &manager_token, &manager.csrf).await?;
    println!("workforce-reference-agent proof complete");
    Ok(())
}

walkthrough_command!("workforce-reference-agent", |url, _argument| async move {
    run(url).await
});
