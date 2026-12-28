//! Exercise the optional expense claim approval rule in Base Workflow.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use bilibi_user::UserService;
use bilibi_workflow::{ActionRequest, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const CASE: &str = "people.claims.request";

pub async fn publish(
    db: &mut Db,
    services: &Services,
    email: &str,
    password: &str,
    company: i64,
) -> Result<()> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, password)
        .await
        .map_err(|_| Error::Invalid)?;
    let scope = {
        let conn = db.get().await?;
        users.sessions.check(&**conn, &login.token).await?
    };
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let (expected, default_policy) = match engine.approval_policy(db, &scope, CASE, company).await {
        Ok((id, policy)) => (id, policy),
        Err(Error::NotFound) => (
            0,
            bilibi_workflow::ApprovalPolicy {
                stages: vec![bilibi_workflow::ApprovalStage {
                    key: "review".into(),
                    label: "Review".into(),
                    mode: bilibi_workflow::ApprovalMode::All,
                    seats: vec![bilibi_workflow::ApprovalSeat {
                        key: "reviewer".into(),
                        label: "Reviewer".into(),
                        capability: bilibi_people_claims::APPROVE.into(),
                        selector: bilibi_workflow::ApprovalSelector::Capability,
                        delegation: false,
                        reminder_hours: None,
                        escalation_hours: None,
                        escalation: None,
                    }],
                }],
                rules: vec![],
                distinct_stages: false,
                approval_reason: false,
                allow_preparer: false,
            },
        ),
        Err(error) => return Err(error),
    };
    let policy = serde_json::to_string(&default_policy).map_err(|_| Error::Internal)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts
        .submit(
            db,
            &Call {
                scope: &scope,
                credential: &login.token,
                service: "base/workflow.approval-pages",
                event: "approval.people.claims.request.rules",
                contract: "people.claims.request.rules",
            },
            json!({
                "company": company,
                "expected": expected,
                "policy": policy,
                "reason": "Enable independent claim approval",
            }),
        )
        .await
        .map(|_| ())
        .map_err(|e| {
            eprintln!("claim_review::publish failed: {e:?}");
            Error::Internal
        })
}

pub async fn withdraw(
    db: &mut Db,
    services: &Services,
    email: &str,
    password: &str,
    company: i64,
) -> Result<()> {
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(db, email, password)
        .await
        .map_err(|_| Error::Invalid)?;
    let scope = {
        let conn = db.get().await?;
        users.sessions.check(&**conn, &login.token).await?
    };
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let (policy, _) = engine.approval_policy(db, &scope, CASE, company).await?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    contracts
        .submit(
            db,
            &Call {
                scope: &scope,
                credential: &login.token,
                service: "base/workflow.approval-pages",
                event: "approval.people.claims.request.rules",
                contract: "people.claims.request.rules",
            },
            json!({
                "company": company,
                "expected": policy,
                "withdraw": true,
                "reason": "Claims record directly",
            }),
        )
        .await
        .map(|_| ())
        .map_err(|e| {
            eprintln!("claim_review::withdraw failed: {e:?}");
            Error::Internal
        })
}

#[allow(clippy::too_many_arguments)]
pub async fn vote(
    db: &mut Db,
    services: &Services,
    actor: &Scope,
    company: i64,
    claim_id: i64,
    approve: bool,
    reason: &str,
    approved_amount: Option<&str>,
) -> Result<()> {
    let row = db
        .get()
        .await?
        .query_opt(
            "SELECT a.approval_request, a.approval_round, r.version, r.routing_version
               FROM people_claim_submissions a
               JOIN base_workflow_approval_requests r
                 ON r.tenant_id = a.tenant_id AND r.id = a.approval_request
              WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.id = $3",
            &[&actor.tenant(), &company, &claim_id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    let wf_request: i64 = row.get(0);
    let subject_version: i64 = row.get(1);
    let version: i64 = row.get(2);
    let routing_version: i64 = row.get(3);
    let input: Value = match approved_amount {
        Some(amount) => json!({ "approved_amount": amount }),
        None => json!({}),
    };
    let engine = services.get::<Engine>(bilibi_workflow::SERVICE)?;
    let mut vote = ActionRequest::new(
        "people.claims.request.decide",
        format!(
            "claims-proof:{wf_request}:{}:{approve}:{reason}:{}",
            actor.user(),
            approved_amount.unwrap_or("")
        ),
        subject_version,
    );
    vote.payload = json!({
        "request": wf_request,
        "stage": "review",
        "seat": "reviewer",
        "version": version,
        "routing_version": routing_version,
        "approve": approve,
        "reason": reason,
        "input": input,
    });
    engine
        .execute_action(db, actor, CASE, claim_id, vote)
        .await?;
    Ok(())
}

fn ensure(step: &str, ok: bool) -> Result<()> {
    if ok {
        println!("PC2-opt {step}: proven");
        Ok(())
    } else {
        eprintln!("PC2-opt {step}: failed");
        Err(Error::Internal)
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn prove_direct_mode(
    db: &mut Db,
    services: &Services,
    client: &tokio_postgres::Client,
    admin: &Scope,
    manager: &Scope,
    staff: &Scope,
    company: i64,
    eur_type_id: i64,
) -> Result<()> {
    let claims = services.get::<bilibi_people_claims::Claims>(bilibi_people_claims::SERVICE)?;
    let auth = services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    ensure(
        "approval is off by default",
        !claims
            .requires_approval(db, staff, company)
            .await
            .map_err(|_| Error::Internal)?,
    )?;
    let impersonated_staff = auth
        .authenticate_session(
            client,
            staff.tenant(),
            staff.user(),
            Some(4),
            Some(company),
            "claims-impersonation".into(),
        )
        .await?;
    let direct_input = bilibi_people_claims::NewRequest {
        claim_type_id: eur_type_id,
        incurred_on: jiff::civil::date(2025, 1, 5),
        amount: rust_decimal::Decimal::from(15),
        currency: "EUR".into(),
        description: Some("Direct one-step expense".into()),
        receipt_number: None,
        confirm_duplicate: false,
    };
    ensure(
        "impersonated submit refused",
        matches!(
            claims
                .submit_request(db, &impersonated_staff, company, &direct_input)
                .await,
            Err(bilibi_people_claims::ClaimsError::Unauthorized)
        ),
    )?;
    let (direct, before_release) =
        crate::claim_workflow::after_company_lock(client, admin, company, async {
            claims
                .submit_request(db, staff, company, &direct_input)
                .await
                .map_err(|e| {
                    eprintln!("direct submit: {e:?}");
                    Error::Internal
                })
        })
        .await?;
    ensure(
        "direct approval records the time after locking",
        direct
            .decided_at
            .as_deref()
            .is_some_and(|decision| decision >= before_release.as_str()),
    )?;
    ensure(
        "direct expense records approved in one step with actor name",
        direct.status == "approved"
            && direct.approved_amount == Some(rust_decimal::Decimal::from(15))
            && direct.decided_by_name.is_some()
            && direct.approval_round == 0
            && !direct.approval_pending
            && direct.approval_request.is_none(),
    )?;
    let direct_events = claims
        .self_request_events(db, staff, company, direct.id)
        .await
        .map_err(|_| Error::Internal)?;
    let outbox_count: i64 = client
        .query_one(
            "SELECT count(*) FROM base_events WHERE publisher='people/claims' AND subject=$1 AND name=$2",
            &[
                &format!("claim:{}", direct.id),
                &bilibi_people_claims::REQUEST_APPROVED,
            ],
        )
        .await?
        .get(0);
    ensure(
        "direct expense records one approved history row and one domain event",
        direct_events.len() == 1
            && direct_events[0].from_status.is_none()
            && direct_events[0].to_status == "approved"
            && Some(direct_events[0].occurred_at.as_str()) == direct.decided_at.as_deref()
            && outbox_count == 1,
    )?;
    ensure(
        "impersonated self-reimbursement refused",
        matches!(
            claims
                .reimburse_request(
                    db,
                    &impersonated_staff,
                    company,
                    direct.id,
                    &bilibi_people_claims::Reimbursement::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::Unauthorized)
        ),
    )?;
    // The payer loses submission and review after recording the expense.
    // Exercise the same preview and commit that the page uses.
    use bilibi_authz::grants::{Direct, Grants};
    use bilibi_people_claims::{APPROVE, SUBMIT};
    let users = services.get::<UserService>("core/user.accounts")?;
    let login = users
        .login(
            db,
            "staff@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let record_scope = auth
        .authenticate_session(
            client,
            staff.tenant(),
            staff.user(),
            None,
            Some(company),
            "claims-record-access".into(),
        )
        .await?;
    let pages = services.get::<PageService<Scope, Error>>("people/claims.pages")?;
    let mut record = pages
        .0
        .mount(PageRequest {
            db,
            operation: "record",
            scope: Some(&record_scope),
            path: &HashMap::from([("id".into(), direct.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let before = record
        .update(LiveRequest {
            db,
            scope: &record_scope,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    ensure(
        "the mounted claim shows its description while record access is granted",
        before.html.contains("Direct one-step expense"),
    )?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for grant in [SUBMIT, APPROVE] {
        grants
            .set_direct(db, admin, staff.user(), grant, Some(Direct::Deny))
            .await?;
    }
    ensure(
        "the mounted claim refuses refresh after record access is revoked",
        matches!(
            record
                .update(LiveRequest {
                    db,
                    scope: &record_scope,
                    credential: &login.token,
                    input: LiveInput::Refresh,
                })
                .await,
            Err(Error::NotFound)
        ),
    )?;
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let payments = registry
        .read(
            db,
            staff,
            "people.claims.handoff.list",
            &json!({"company_id": company}),
        )
        .await
        .map_err(|e| {
            eprintln!("PC2 payment-only read: {e:?}");
            Error::Internal
        })?;
    ensure(
        "payment alone offers the direct claim without team access",
        payments["result"]["own_payments"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.as_object().is_some_and(|r| r.len() == 4)
                        && row["id"] == direct.id
                        && row["next"][0] == "people.claims.request.reimburse"
                })
            })
            && claims
                .requests(db, staff, company, true, "", None, None)
                .await
                .is_err()
            && claims.self_requests(db, staff, company).await.is_err(),
    )?;
    let payer = users.sessions.check(client, &login.token).await?;
    let receipt = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?
        .submit(db, &Call {
            scope: &payer, credential: &login.token, service: "people/claims.pages",
            event: "confirm", contract: "people.claims.request.reimburse",
        }, json!({"company_id":company,"request_id":direct.id,"payment_reference":"DIRECT-SELF-PAY"}))
        .await.map_err(|e| {
            eprintln!("PC2 payment-only operation: {e:?}");
            Error::Internal
        })?;
    let after = registry
        .read(
            db,
            staff,
            "people.claims.handoff.list",
            &json!({"company_id":company}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "payment-only receipt is minimal and the settled claim leaves the list",
        receipt["result"]["id"] == direct.id
            && receipt["result"]["paid_count"] == 1
            && receipt["result"]["currency"] == "EUR"
            && receipt["result"]["total_amount"]
                .as_str()
                .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
                == Some(rust_decimal::Decimal::from(15))
            && receipt["result"].as_object().is_some_and(|r| r.len() == 4)
            && after["result"]["own_payments"] == json!([]),
    )?;
    for grant in [SUBMIT, APPROVE] {
        grants
            .set_direct(
                db,
                admin,
                staff.user(),
                grant,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }
    let self_paid = claims
        .self_requests(db, staff, company)
        .await
        .map_err(|_| Error::Internal)?
        .into_iter()
        .find(|r| r.id == direct.id)
        .ok_or(Error::NotFound)?;
    ensure(
        "authorized payer records their name and self-payment on their own direct expense",
        self_paid.status == "reimbursed"
            && self_paid.self_paid == Some(true)
            && self_paid.reimbursed_by_name.as_deref() == Some("Sam Staff"),
    )?;
    let my_claims = registry
        .read(
            db,
            staff,
            "people.claims.my.get",
            &json!({"company_id": company, "status": "reimbursed"}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "agent reads attribute self-payment on the reimbursed claim",
        my_claims["result"]["claims"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["id"] == direct.id
                        && row["reimbursed_by_name"] == "Sam Staff"
                        && row["self_paid"] == true
                })
            }),
    )?;

    // Mixed batch containing manager's own direct expense and staff's direct expense
    // succeeds when approval is off.
    let mgr_direct = claims
        .submit_request(
            db,
            manager,
            company,
            &bilibi_people_claims::NewRequest {
                amount: rust_decimal::Decimal::from(18),
                description: Some("Manager direct batch expense".into()),
                ..direct_input.clone()
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let staff_direct = claims
        .submit_request(
            db,
            staff,
            company,
            &bilibi_people_claims::NewRequest {
                amount: rust_decimal::Decimal::from(22),
                description: Some("Staff direct batch expense".into()),
                ..direct_input
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let direct_batch = claims
        .create_handoff_batch(db, manager, company, "EUR")
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "direct EUR batch groups both direct expenses",
        direct_batch.request_count == 2
            && direct_batch.total_amount == rust_decimal::Decimal::from(40)
            && mgr_direct.status == "approved"
            && staff_direct.status == "approved",
    )?;
    let impersonated_mgr = auth
        .authenticate_session(
            client,
            manager.tenant(),
            manager.user(),
            Some(4),
            Some(company),
            "claims-batch-impersonation".into(),
        )
        .await?;
    ensure(
        "impersonated batch reimbursement refused",
        matches!(
            claims
                .reimburse_batch(
                    db,
                    &impersonated_mgr,
                    company,
                    direct_batch.id,
                    &bilibi_people_claims::Reimbursement::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::Unauthorized)
        ),
    )?;
    publish(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        company,
    )
    .await?;
    ensure(
        "published rule refuses self-payment on a direct claim and its batch",
        matches!(
            claims
                .reimburse_request(
                    db,
                    manager,
                    company,
                    mgr_direct.id,
                    &bilibi_people_claims::Reimbursement::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::OwnClaim)
        ) && matches!(
            claims
                .reimburse_batch(
                    db,
                    manager,
                    company,
                    direct_batch.id,
                    &bilibi_people_claims::Reimbursement::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::OwnClaim)
        ),
    )?;
    withdraw(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        company,
    )
    .await?;
    grants
        .set_direct(db, admin, manager.user(), APPROVE, Some(Direct::Deny))
        .await?;
    let export = claims
        .handoff_export(db, manager, company, direct_batch.id)
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "payer retains the reconciliation export",
        export
            .content
            .lines()
            .next()
            .is_some_and(|line| line.split(',').count() == 17)
            && export.content.contains("Manager direct batch expense"),
    )?;
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let payer = users.sessions.check(client, &login.token).await?;
    let batch_paid = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?
        .submit(db,&Call {scope:&payer,credential:&login.token,service:"people/claims.pages",event:"confirm",contract:"people.claims.handoff.reimburse"},
          json!({"company_id":company,"batch_id":direct_batch.id,"payment_reference":"DIRECT-MIXED-BATCH","unpaid_count":2,"unpaid_total":"40"}))
        .await.map_err(|e|{eprintln!("payment-only batch: {e:?}");Error::Internal})?;
    let receipt = &batch_paid["result"];
    ensure(
        "batch result contains only the id, paid count, total and currency",
        receipt["id"] == direct_batch.id
            && receipt["paid_count"] == 2
            && receipt["currency"] == "EUR"
            && receipt["total_amount"]
                .as_str()
                .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
                == Some(rust_decimal::Decimal::from(40))
            && receipt.as_object().is_some_and(|o| o.len() == 4),
    )?;
    ensure(
        "paid batch is no longer visible with payment alone",
        claims
            .handoff_batches(db, manager, company)
            .await
            .map_err(|_| Error::Internal)?
            .iter()
            .all(|b| b.id != direct_batch.id),
    )?;
    ensure(
        "payer can reconcile a settled batch",
        claims
            .handoff_export(db, manager, company, direct_batch.id)
            .await
            .map_err(|_| Error::Internal)?
            .content
            .contains("DIRECT-MIXED-BATCH"),
    )?;
    grants
        .set_direct(db, admin, manager.user(), APPROVE, None)
        .await?;
    let paid = claims
        .requests(db, manager, company, true, "reimbursed", None, None)
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "authorized payer reimburses mixed batch with own direct expense when approval is off",
        [mgr_direct.id, staff_direct.id].iter().all(|id| {
            paid.iter().any(|r| {
                r.request.id == *id
                    && r.request.reimbursed_by_name.as_deref() == Some("Ada Manager")
                    && r.request.self_paid == Some(*id == mgr_direct.id)
            })
        }),
    )?;
    for id in [direct.id, mgr_direct.id, staff_direct.id] {
        let outbox_count: i64 = client
            .query_one(
                "SELECT count(*) FROM base_events WHERE publisher='people/claims' AND subject=$1 AND name=$2",
                &[&format!("claim:{id}"), &bilibi_people_claims::REQUEST_REIMBURSED],
            )
            .await?
            .get(0);
        ensure("one reimbursement event per claim", outbox_count == 1)?;
    }
    Ok(())
}

pub async fn prove_rule_withdrawal_and_legacy(
    db: &mut Db,
    services: &Services,
    client: &tokio_postgres::Client,
    manager: &Scope,
    staff: &Scope,
    company: i64,
    eur_type_id: i64,
) -> Result<()> {
    let claims = services.get::<bilibi_people_claims::Claims>(bilibi_people_claims::SERVICE)?;
    let auth = services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    let in_flight = claims
        .submit_request(
            db,
            staff,
            company,
            &bilibi_people_claims::NewRequest {
                claim_type_id: eur_type_id,
                incurred_on: jiff::civil::date(2025, 1, 6),
                amount: rust_decimal::Decimal::from(19),
                currency: "EUR".into(),
                description: Some("Submitted under active rule".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "claim submitted under active rule awaits Workflow",
        in_flight.status == "submitted" && in_flight.approval_pending,
    )?;
    let impersonated_staff = auth
        .authenticate_session(
            client,
            staff.tenant(),
            staff.user(),
            Some(4),
            Some(company),
            "claims-withdraw-impersonation".into(),
        )
        .await?;
    ensure(
        "impersonated withdraw refused",
        matches!(
            claims
                .withdraw_request(db, &impersonated_staff, company, in_flight.id)
                .await,
            Err(bilibi_people_claims::ClaimsError::Unauthorized)
        ),
    )?;

    // Simulate a pre-Workflow pending row (`approval_round = 0`, `approval_request IS NULL`)
    // and verify it remains decidable through `approve_request` while still refusing own approval.
    let legacy_row = claims
        .submit_request(
            db,
            staff,
            company,
            &bilibi_people_claims::NewRequest {
                claim_type_id: eur_type_id,
                incurred_on: jiff::civil::date(2025, 1, 7),
                amount: rust_decimal::Decimal::from(14),
                currency: "EUR".into(),
                description: Some("Pre-Workflow pending claim".into()),
                receipt_number: None,
                confirm_duplicate: false,
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    client
        .execute(
            "UPDATE people_claim_submissions SET approval_request = NULL, approval_pending = false, approval_round = 0 WHERE id = $1",
            &[&legacy_row.id],
        )
        .await?;
    let self_decision = client
        .execute(
            "UPDATE people_claim_submissions SET status='approved', approved_amount=amount,
         decided_by_actor_id=submitted_by_actor_id, decided_at=now(), decided_by_name='Self'
         WHERE id=$1",
            &[&legacy_row.id],
        )
        .await;
    ensure(
        "database refuses self-approval on a pending pre-Workflow claim",
        self_decision.is_err_and(|e| e.code().is_some_and(|code| code.code() == "23514")),
    )?;
    ensure(
        "legacy pending claim still refuses own approval",
        matches!(
            claims
                .approve_request(
                    db,
                    staff,
                    company,
                    legacy_row.id,
                    &bilibi_people_claims::Approval::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::OwnClaim)
        ),
    )?;
    let legacy_decided = claims
        .approve_request(
            db,
            manager,
            company,
            legacy_row.id,
            &bilibi_people_claims::Approval::default(),
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "legacy pending claim remains decidable by independent reviewer",
        legacy_decided.status == "approved" && legacy_decided.decided_by_name.is_some(),
    )?;

    // Withdraw the company rule: `in_flight` keeps the controls it was submitted under,
    // while new claims record directly again.
    withdraw(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        company,
    )
    .await?;
    ensure(
        "rule withdrawal turns off approval for new claims",
        !claims
            .requires_approval(db, staff, company)
            .await
            .map_err(|_| Error::Internal)?,
    )?;
    ensure(
        "pending Workflow claim cannot bypass Workflow after rule withdrawal",
        matches!(
            claims
                .approve_request(
                    db,
                    manager,
                    company,
                    in_flight.id,
                    &bilibi_people_claims::Approval::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::NotDecidable)
        ),
    )?;
    vote(db, services, manager, company, in_flight.id, true, "", None).await?;
    ensure(
        "claim submitted under an approval round still refuses own reimbursement after rule withdrawal",
        matches!(
            claims
                .reimburse_request(
                    db,
                    staff,
                    company,
                    in_flight.id,
                    &bilibi_people_claims::Reimbursement::default(),
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::OwnClaim)
        ),
    )?;
    ensure(
        "a pre-Workflow decision still requires an independent payer after withdrawal",
        matches!(
            claims
                .reimburse_request(
                    db,
                    staff,
                    company,
                    legacy_decided.id,
                    &bilibi_people_claims::Reimbursement::default()
                )
                .await,
            Err(bilibi_people_claims::ClaimsError::OwnClaim)
        ),
    )?;
    // Clean up approved EUR rows into a paid batch so downstream handoff reads start clean.
    let cleanup_batch = claims
        .create_handoff_batch(db, manager, company, "EUR")
        .await
        .map_err(|_| Error::Internal)?;
    claims
        .reimburse_batch(
            db,
            manager,
            company,
            cleanup_batch.id,
            &bilibi_people_claims::Reimbursement::default(),
        )
        .await
        .map_err(|_| Error::Internal)?;
    Ok(())
}
