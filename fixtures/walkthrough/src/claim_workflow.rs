//! PC2: running-system proof on the disposable walkthrough database.
use bilibi_authz::grants::Grants;
use bilibi_database::{Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_claims::{
    Approval, Claims, ClaimsError, NewCategory, NewClaimType, NewPolicy, NewRequest, Reimbursement,
    APPROVAL_MANAGE, APPROVE, REIMBURSE, SUBMIT,
};
use bilibi_people_workforce::{EmploymentChange, Workforce};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_user::UserService;
use jiff::civil::date;
use rust_decimal::Decimal;
use std::{future::Future, time::Duration};
use tokio_postgres::Client;
const COMPANY: i64 = 1;
const STAFF: i64 = 3;

fn saved<T>(step: &str, result: std::result::Result<T, ClaimsError>) -> Result<T> {
    match result {
        Ok(value) => {
            println!("PC2 {step}: saved");
            Ok(value)
        }
        Err(error) => {
            eprintln!("PC2 {step}: {error:?}");
            Err(Error::Internal)
        }
    }
}
fn refuses<T>(
    step: &str,
    result: std::result::Result<T, ClaimsError>,
    expected: ClaimsError,
) -> Result<()> {
    match result {
        Err(error) if std::mem::discriminant(&error) == std::mem::discriminant(&expected) => {
            println!("PC2 {step}: refused ({error})");
            Ok(())
        }
        Err(error) => {
            eprintln!("PC2 {step}: expected {expected:?}, got {error:?}");
            Err(Error::Internal)
        }
        Ok(_) => {
            eprintln!("PC2 {step}: unexpectedly accepted");
            Err(Error::Internal)
        }
    }
}
fn ensure(step: &str, condition: bool) -> Result<()> {
    if condition {
        println!("PC2 {step}: proven");
        Ok(())
    } else {
        eprintln!("PC2 {step}: failed");
        Err(Error::Internal)
    }
}
fn invalid() -> ClaimsError {
    ClaimsError::Invalid(Vec::new())
}
fn amount(value: i64) -> Decimal {
    Decimal::from(value)
}

pub(crate) async fn after_company_lock<T>(
    client: &Client,
    scope: &Scope,
    company: i64,
    operation: impl Future<Output = Result<T>>,
) -> Result<(T, String)> {
    let mut holder = bilibi_walkthrough_fixture::checking().await?;
    let tx = holder.transaction().await?;
    bilibi_company::require_writable(&tx, scope, company, true)
        .await
        .map_err(|_| Error::Internal)?;
    let pid: i32 = tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0);
    let release = async move {
        let sample = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let row = client
                    .query_opt(
                        "WITH sample AS (SELECT date_trunc('second', clock_timestamp()) AS at)
                         SELECT to_char(sample.at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
                         FROM pg_stat_activity a CROSS JOIN sample
                         WHERE $1 = ANY(pg_blocking_pids(a.pid)) AND a.xact_start < sample.at
                         LIMIT 1",
                        &[&pid],
                    )
                    .await?;
                if let Some(row) = row {
                    return Ok::<String, Error>(row.get(0));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| Error::Internal)??;
        tx.rollback().await?;
        Ok(sample)
    };
    tokio::try_join!(operation, release)
}

pub(crate) async fn run(
    pool: &bilibi_database_pool::Pool,
    db: &mut bilibi_database::Db,
    services: &Services,
    client: &Client,
    admin: &Scope,
    manager: &Scope,
    viewer: &Scope,
    employees: (i64, i64),
) -> Result<()> {
    let claims = services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let users = services.get::<UserService>("core/user.accounts")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let staff_employment = workforce
        .employment(client, manager, COMPANY, employees.1)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    crate::give_staff_desk(
        db,
        &users,
        admin,
        STAFF,
        bilibi_party_ids::PersonId::new(staff_employment.person_id).map_err(|_| Error::Invalid)?,
        bilibi_party_ids::OrganisationId::new(staff_employment.platform_company_id)
            .map_err(|_| Error::Invalid)?,
    )
    .await
    .map_err(|_| Error::Internal)?;
    for capability in [
        SUBMIT,
        APPROVE,
        REIMBURSE,
        bilibi_people_workforce::COMPANY_WIDE,
    ] {
        grants
            .set_direct(
                db,
                admin,
                STAFF,
                capability,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    for capability in [APPROVAL_MANAGE, "workflow.approvals.view"] {
        grants
            .set_direct(
                db,
                admin,
                1,
                capability,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let staff = authentication
        .authenticate(client, 1, STAFF, "pc2-proof".into())
        .await?;
    saved(
        "configure currencies",
        claims
            .put_currencies(db, manager, COMPANY, &["USD".into(), "EUR".into()])
            .await,
    )?;
    let category = saved(
        "create workflow category",
        claims
            .create_category(
                db,
                manager,
                COMPANY,
                &NewCategory {
                    code: "claim-workflow".into(),
                    name: "Workflow claims".into(),
                },
            )
            .await,
    )?;
    let mut types = Vec::new();
    for (code, receipt, eligibility) in [
        ("limited", "always", "all_employees"),
        ("threshold", "above_threshold", "all_employees"),
        ("assigned", "never", "assigned_only"),
        ("other-currency", "never", "all_employees"),
    ] {
        let kind = saved(
            "create workflow claim type",
            claims
                .create_claim_type(
                    db,
                    manager,
                    COMPANY,
                    &NewClaimType {
                        category_id: category.id,
                        code: code.into(),
                        name: code.into(),
                        receipt_requirement: receipt.into(),
                        eligibility: Some(eligibility.into()),
                    },
                )
                .await,
        )?;
        saved(
            "create workflow policy",
            claims
                .create_policy(
                    db,
                    manager,
                    COMPANY,
                    &NewPolicy {
                        claim_type_id: kind.id,
                        effective_from: date(2025, 1, 1),
                        effective_to: None,
                        currency: if code == "other-currency" {
                            "EUR".into()
                        } else {
                            "USD".into()
                        },
                        per_claim_limit: (code == "limited").then(|| amount(100)),
                        monthly_limit: (code == "limited").then(|| amount(150)),
                        yearly_limit: (code == "limited").then(|| amount(200)),
                        receipt_threshold: (receipt == "above_threshold").then(|| amount(20)),
                    },
                )
                .await,
        )?;
        types.push(kind.id);
    }
    crate::claim_review::prove_direct_mode(
        db, services, client, admin, manager, &staff, COMPANY, types[3],
    )
    .await?;
    crate::claim_review::publish(
        db,
        services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        COMPANY,
    )
    .await?;
    let input = NewRequest {
        claim_type_id: types[0],
        incurred_on: date(2025, 1, 10),
        amount: amount(100),
        currency: " usd ".into(),
        description: Some("=SUM(1,2)\r\n\"separate expense\"".into()),
        receipt_number: Some("  inv   one  ".into()),
        confirm_duplicate: false,
    };
    let login = users
        .login(
            db,
            "staff@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let submitter = users.sessions.check(client, &login.token).await?;
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let record = bilibi_agent_api::page::Call {
        scope: &submitter,
        credential: &login.token,
        service: "people/claims.pages",
        event: "confirm_record",
        contract: "people.claims.request.submit",
    };
    let mut expense = serde_json::json!({
        "company_id": COMPANY,
        "claim_type_id": input.claim_type_id,
        "incurred_on": input.incurred_on.to_string(),
        "amount": input.amount.to_string(),
        "currency": "USD",
        "receipt_number": input.receipt_number.as_deref(),
    });
    ensure(
        "submission requires the reviewed approval mode",
        contracts
            .submit(db, &record, expense.clone())
            .await
            .is_err(),
    )?;
    expense["requires_approval"] = false.into();
    let stale_mode = contracts.submit(db, &record, expense).await;
    ensure(
        "a direct-record confirmation refuses the newly published rule",
        matches!(stale_mode, Err(bilibi_agent_api::Error::InvalidInput(fields))
            if fields.values().flatten().any(|message| message == "The approval rule changed. Review the claim again.")),
    )?;
    refuses(
        "unlinked admin submits",
        claims.submit_request(db, admin, COMPANY, &input).await,
        ClaimsError::NotLinked,
    )?;
    refuses(
        "viewer submits without grant",
        claims.submit_request(db, viewer, COMPANY, &input).await,
        ClaimsError::Unauthorized,
    )?;
    refuses(
        "future expense",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    incurred_on: date(2099, 1, 1),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::FutureIncurredOn,
    )?;
    refuses(
        "no policy on expense date",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    incurred_on: date(2024, 12, 31),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::NoEffectivePolicy,
    )?;
    refuses(
        "currency differs from policy",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    currency: "EUR".into(),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::CurrencyNotAllowed,
    )?;
    refuses(
        "required receipt missing",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    receipt_number: None,
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::ReceiptRequired,
    )?;
    refuses(
        "per claim limit",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(101),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::PerClaimLimitExceeded,
    )?;
    refuses(
        "fractional third decimal",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: Decimal::new(101, 3),
                    ..input.clone()
                },
            )
            .await,
        invalid(),
    )?;
    refuses(
        "assignment required on expense date",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    claim_type_id: types[2],
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::ClaimTypeNotAssigned,
    )?;
    saved(
        "temporarily remove policy currency",
        claims
            .put_currencies(db, manager, COMPANY, &["EUR".into()])
            .await,
    )?;
    refuses(
        "removed currency closes new claims",
        claims.submit_request(db, &staff, COMPANY, &input).await,
        ClaimsError::CurrencyNotAllowed,
    )?;
    saved(
        "restore policy currencies",
        claims
            .put_currencies(db, manager, COMPANY, &["USD".into(), "EUR".into()])
            .await,
    )?;
    let assignment = saved(
        "assignment covering expense date only",
        claims
            .create_assignment(
                db,
                manager,
                COMPANY,
                &bilibi_people_claims::NewAssignment {
                    code: "workflow-assigned".into(),
                    name: "Expense-date assignment".into(),
                    effective_from: date(2025, 1, 1),
                    effective_to: Some(date(2025, 1, 31)),
                },
            )
            .await,
    )?;
    saved(
        "assign claim type and employee",
        claims
            .set_assignment_members(
                db,
                manager,
                COMPANY,
                assignment.id,
                &[types[2]],
                &[employees.1],
            )
            .await,
    )?;
    let assigned = saved(
        "assignment uses expense date rather than today",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    claim_type_id: types[2],
                    receipt_number: None,
                    ..input.clone()
                },
            )
            .await,
    )?;
    let assigned_wf = assigned.approval_request.ok_or(Error::Internal)?;
    let working_statuses = workforce
        .working_statuses(client, admin, COMPANY)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    let other_statuses: Vec<_> = working_statuses
        .iter()
        .filter(|status| status.as_str() != staff_employment.status.as_str())
        .cloned()
        .collect();
    saved(
        "exclude staff employment status from working statuses",
        workforce
            .put_working_statuses(db, admin, COMPANY, &other_statuses)
            .await
            .map_err(ClaimsError::from),
    )?;
    {
        let workflow = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
        let mutations =
            services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
        let mut tx = mutations
            .begin(
                db.get_mut().await?,
                staff.mutation_context("people.claims.recall_proof"),
            )
            .await?;
        let history = workflow
            .approval_history_on(tx.sql(), &staff, assigned_wf, 0, 1)
            .await?;
        ensure(
            "Workflow recall refuses the submitter after their employment stops working",
            matches!(
                workflow
                    .recall_approval_in(
                        &mut tx,
                        &staff,
                        assigned_wf,
                        history.request.version,
                        "Claim withdrawn."
                    )
                    .await,
                Err(Error::Forbidden)
            ),
        )?;
    }
    saved(
        "restore working statuses for staff",
        workforce
            .put_working_statuses(db, admin, COMPANY, &working_statuses)
            .await
            .map_err(ClaimsError::from),
    )?;
    saved(
        "withdraw assignment proof",
        claims
            .withdraw_request(db, &staff, COMPANY, assigned.id)
            .await,
    )?;
    let recalled_state: String = client
        .query_one(
            "SELECT state FROM base_workflow_approval_requests WHERE id = $1",
            &[&assigned_wf],
        )
        .await?
        .get(0);
    ensure(
        "withdraw recalls Workflow round",
        recalled_state == "recalled",
    )?;
    let first = saved(
        "submit staff claim",
        claims.submit_request(db, &staff, COMPANY, &input).await,
    )?;
    ensure(
        "receipt canonical form",
        first.receipt_number.as_deref() == Some("INV ONE"),
    )?;
    refuses(
        "normalised duplicate receipt",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(10),
                    receipt_number: Some("inv one".into()),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::DuplicateReceipt,
    )?;
    refuses(
        "monthly limit",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(51),
                    receipt_number: Some("two".into()),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::MonthlyLimitExceeded,
    )?;
    refuses(
        "direct legacy approve blocked while Workflow pending",
        claims
            .approve_request(db, manager, COMPANY, first.id, &Approval::default())
            .await,
        ClaimsError::NotDecidable,
    )?;
    ensure(
        "own approval refused in Workflow",
        matches!(
            crate::claim_review::vote(db, services, &staff, COMPANY, first.id, true, "", None)
                .await,
            Err(Error::Forbidden)
        ),
    )?;
    ensure(
        "approval exceeds claim",
        matches!(
            crate::claim_review::vote(
                db,
                services,
                manager,
                COMPANY,
                first.id,
                true,
                "",
                Some("101"),
            )
            .await,
            Err(Error::Invalid)
        ),
    )?;
    ensure(
        "partial approval needs reason",
        matches!(
            crate::claim_review::vote(
                db,
                services,
                manager,
                COMPANY,
                first.id,
                true,
                " ",
                Some("80"),
            )
            .await,
            Err(Error::Invalid)
        ),
    )?;
    ensure(
        "own rejection refused in Workflow",
        matches!(
            crate::claim_review::vote(
                db,
                services,
                &staff,
                COMPANY,
                first.id,
                false,
                "Own rejection",
                None,
            )
            .await,
            Err(Error::Forbidden)
        ),
    )?;
    crate::training::set_company_zone(db, services, admin, "Asia/Kuala_Lumpur").await?;
    client
        .batch_execute(&format!(
            "CREATE FUNCTION fixture_pc2_decision_time() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               NEW.decided_at := TIMESTAMP '2025-01-10 18:00:00';
               RETURN NEW;
             END $$;
             CREATE TRIGGER fixture_pc2_decision_time
             BEFORE UPDATE OF status ON people_claim_submissions
             FOR EACH ROW WHEN (NEW.tenant_id = {} AND NEW.company_id = {COMPANY}
                                AND OLD.status = 'submitted' AND NEW.status = 'approved')
             EXECUTE FUNCTION fixture_pc2_decision_time()",
            staff.tenant()
        ))
        .await?;
    crate::claim_review::vote(
        db,
        services,
        manager,
        COMPANY,
        first.id,
        true,
        "Adjusted to evidenced expense",
        Some("80"),
    )
    .await?;
    refuses(
        "own individual reimbursement",
        claims
            .reimburse_request(db, &staff, COMPANY, first.id, &Reimbursement::default())
            .await,
        ClaimsError::OwnClaim,
    )?;
    refuses(
        "approved claim cannot withdraw",
        claims.withdraw_request(db, &staff, COMPANY, first.id).await,
        ClaimsError::NotWithdrawable,
    )?;
    let second = saved(
        "approved amount frees monthly capacity",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(70),
                    receipt_number: Some("two".into()),
                    ..input.clone()
                },
            )
            .await,
    )?;
    let limited_policy = saved(
        "read policy before version change",
        claims.policies(db, manager, COMPANY).await,
    )?
    .into_iter()
    .find(|p| p.claim_type_id == types[0])
    .ok_or(Error::Internal)?;
    saved(
        "end expense-date policy",
        claims
            .end_policy(db, manager, COMPANY, limited_policy.id, date(2025, 1, 31))
            .await,
    )?;
    saved(
        "create next policy version",
        claims
            .create_policy(
                db,
                manager,
                COMPANY,
                &NewPolicy {
                    claim_type_id: types[0],
                    effective_from: date(2025, 2, 1),
                    effective_to: None,
                    currency: "USD".into(),
                    per_claim_limit: Some(amount(100)),
                    monthly_limit: Some(amount(150)),
                    yearly_limit: Some(amount(200)),
                    receipt_threshold: None,
                },
            )
            .await,
    )?;
    refuses(
        "yearly limit across months and policy versions",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(51),
                    incurred_on: date(2025, 2, 1),
                    receipt_number: Some("three".into()),
                    ..input.clone()
                },
            )
            .await,
        ClaimsError::YearlyLimitExceeded,
    )?;
    refuses(
        "another employee cannot withdraw",
        claims
            .withdraw_request(db, manager, COMPANY, second.id)
            .await,
        ClaimsError::NotFound,
    )?;
    ensure(
        "reject needs reason",
        matches!(
            crate::claim_review::vote(db, services, manager, COMPANY, second.id, false, "  ", None)
                .await,
            Err(Error::Invalid)
        ),
    )?;
    crate::claim_review::vote(
        db,
        services,
        manager,
        COMPANY,
        second.id,
        false,
        "Outside this claim's scope",
        None,
    )
    .await?;
    saved(
        "rejected claim releases receipt and limit",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(70),
                    receipt_number: Some("two".into()),
                    ..input.clone()
                },
            )
            .await,
    )?;
    let low = NewRequest {
        claim_type_id: types[1],
        amount: amount(20),
        receipt_number: None,
        description: None,
        ..input.clone()
    };
    saved(
        "threshold equal needs no receipt",
        claims.submit_request(db, &staff, COMPANY, &low).await,
    )?;
    refuses(
        "threshold above needs receipt",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(21),
                    ..low.clone()
                },
            )
            .await,
        ClaimsError::ReceiptRequired,
    )?;
    refuses(
        "possible duplicate",
        claims.submit_request(db, &staff, COMPANY, &low).await,
        ClaimsError::PossibleDuplicate,
    )?;
    let confirmed = saved(
        "confirmed possible duplicate",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    confirm_duplicate: true,
                    ..low.clone()
                },
            )
            .await,
    )?;
    ensure("confirmation recorded", confirmed.duplicate_confirmed)?;
    saved(
        "withdraw confirmed duplicate",
        claims
            .withdraw_request(db, &staff, COMPANY, confirmed.id)
            .await,
    )?;
    refuses(
        "withdraw twice",
        claims
            .withdraw_request(db, &staff, COMPANY, confirmed.id)
            .await,
        ClaimsError::NotWithdrawable,
    )?;
    let euro = saved(
        "separate currency submission",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    claim_type_id: types[3],
                    currency: "EUR".into(),
                    amount: amount(10),
                    receipt_number: None,
                    ..input.clone()
                },
            )
            .await,
    )?;
    crate::claim_review::vote(db, services, manager, COMPANY, euro.id, true, "", None).await?;
    let manager_claim = saved(
        "manager submits own expense",
        claims
            .submit_request(
                db,
                manager,
                COMPANY,
                &NewRequest {
                    amount: amount(30),
                    receipt_number: Some("manager expense".into()),
                    ..input.clone()
                },
            )
            .await,
    )?;
    crate::claim_review::vote(
        db,
        services,
        &staff,
        COMPANY,
        manager_claim.id,
        true,
        "",
        None,
    )
    .await?;
    client
        .batch_execute(
            "DROP TRIGGER fixture_pc2_decision_time ON people_claim_submissions;
             DROP FUNCTION fixture_pc2_decision_time()",
        )
        .await?;
    crate::training::set_company_zone(db, services, admin, "UTC").await?;
    let batch = saved(
        "create USD hand off",
        claims
            .create_handoff_batch(db, manager, COMPANY, " usd ")
            .await,
    )?;
    ensure(
        "one currency batch totals",
        batch.currency == "USD" && batch.request_count == 2 && batch.total_amount == amount(110),
    )?;
    refuses(
        "no approved USD left",
        claims
            .create_handoff_batch(db, manager, COMPANY, "USD")
            .await,
        ClaimsError::NothingToHandOff,
    )?;
    let euro_batch = saved(
        "create EUR hand off",
        claims
            .create_handoff_batch(db, manager, COMPANY, "EUR")
            .await,
    )?;
    ensure(
        "currencies remain separate",
        euro_batch.request_count == 1 && euro_batch.total_amount == amount(10),
    )?;
    let export = saved(
        "export stored batch",
        claims.handoff_export(db, manager, COMPANY, batch.id).await,
    )?;
    ensure(
        "CSV formula neutralisation and RFC 4180 quoting",
        export
            .content
            .contains("\"'=SUM(1,2)\r\n\"\"separate expense\"\"\"")
            && export.content.ends_with("\r\n"),
    )?;
    refuses(
        "viewer exports CSV",
        claims.handoff_export(db, viewer, COMPANY, batch.id).await,
        ClaimsError::Unauthorized,
    )?;
    refuses(
        "batch is company scoped",
        claims.handoff_export(db, manager, 2, batch.id).await,
        ClaimsError::NotFound,
    )?;
    refuses(
        "manager cannot reimburse mixed own batch",
        claims
            .reimburse_batch(db, manager, COMPANY, batch.id, &Reimbursement::default())
            .await,
        ClaimsError::OwnClaim,
    )?;
    let status=client.query_one("SELECT count(*) FROM people_claim_submissions WHERE handoff_batch_id=$1 AND status='approved'", &[&batch.id]).await?.get::<_,i64>(0);
    ensure("own-claim batch refusal rolls back all", status == 2)?;
    saved(
        "admin pays one USD claim individually",
        claims
            .reimburse_request(
                db,
                admin,
                COMPANY,
                manager_claim.id,
                &Reimbursement::default(),
            )
            .await,
    )?;
    let snapshots = saved(
        "reviewer reads partially paid batch",
        claims.handoff_batches(db, admin, COMPANY).await,
    )?;
    ensure(
        "reviewer sees the original hand-off of two claims for USD 110",
        snapshots.iter().any(|snapshot| snapshot == &batch),
    )?;
    let login = users
        .login(
            db,
            "admin@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let payer = users.sessions.check(client, &login.token).await?;
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let payments = registry
        .read(
            db,
            &payer,
            "people.claims.handoff.list",
            &serde_json::json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "the payment list shows one unpaid claim for USD 80",
        payments["result"]["batches"]
            .as_array()
            .is_some_and(|batches| {
                batches.iter().any(|row| {
                    row["id"] == batch.id
                        && row["unpaid_count"] == 1
                        && row["unpaid_total"]
                            .as_str()
                            .and_then(|value| value.parse::<Decimal>().ok())
                            == Some(amount(80))
                })
            }),
    )?;
    let pay_batch = bilibi_agent_api::page::Call {
        scope: &payer,
        credential: &login.token,
        service: "people/claims.pages",
        event: "confirm",
        contract: "people.claims.handoff.reimburse",
    };
    ensure(
        "payment requires the reviewed balance",
        contracts
            .submit(
                db,
                &pay_batch,
                serde_json::json!({
                    "company_id": COMPANY, "batch_id": batch.id
                }),
            )
            .await
            .is_err(),
    )?;
    for (count, total) in [(2, "110"), (1, "110"), (2, "80")] {
        let result = contracts
            .submit(
                db,
                &pay_batch,
                serde_json::json!({
                    "company_id": COMPANY,
                    "batch_id": batch.id,
                    "unpaid_count": count,
                    "unpaid_total": total,
                }),
            )
            .await;
        ensure(
            "batch payment refuses a stale count or total",
            matches!(result, Err(bilibi_agent_api::Error::InvalidInput(fields))
                if fields.values().flatten().any(|message| message == "The unpaid batch balance changed. Review the batch again.")),
        )?;
    }
    let receipt = saved(
        "independent admin pays USD batch",
        claims
            .reimburse_batch(
                db,
                admin,
                COMPANY,
                batch.id,
                &Reimbursement {
                    payment_reference: Some("=payment,\"reference\"".into()),
                },
            )
            .await,
    )?;
    ensure(
        "receipt matches the unpaid balance",
        receipt.paid_count == 1 && receipt.total_amount == amount(80) && receipt.currency == "USD",
    )?;
    let snapshots = saved(
        "reviewer reads settled batch",
        claims.handoff_batches(db, admin, COMPANY).await,
    )?;
    ensure(
        "settlement preserves the original hand-off totals",
        snapshots.iter().any(|snapshot| snapshot == &batch),
    )?;
    refuses(
        "empty reimbursement batch",
        claims
            .reimburse_batch(db, admin, COMPANY, batch.id, &Reimbursement::default())
            .await,
        ClaimsError::NothingToReimburse,
    )?;
    // Force the outbox insert to fail after the status/history writes. The
    // enclosing MutationBoundary must roll all of them back together.
    client.batch_execute("CREATE FUNCTION fixture_pc2_refuse_event() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='people/claims.request_reimbursed' THEN RAISE EXCEPTION 'PC2 outbox rollback proof'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_pc2_refuse_event BEFORE INSERT ON base_events FOR EACH ROW EXECUTE FUNCTION fixture_pc2_refuse_event()").await?;
    ensure(
        "outbox failure refuses payment",
        matches!(
            claims
                .reimburse_request(db, manager, COMPANY, euro.id, &Reimbursement::default())
                .await,
            Err(ClaimsError::Failed(_))
        ),
    )?;
    client.batch_execute("DROP TRIGGER fixture_pc2_refuse_event ON base_events; DROP FUNCTION fixture_pc2_refuse_event()").await?;
    let euro_after = saved(
        "read claim after outbox rollback",
        claims
            .employee_requests(db, manager, COMPANY, employees.1)
            .await,
    )?
    .into_iter()
    .find(|r| r.id == euro.id)
    .ok_or(Error::Internal)?;
    ensure(
        "outbox failure rolls back payment and history",
        euro_after.status == "approved"
            && saved(
                "history after outbox rollback",
                claims
                    .request_events(db, manager, COMPANY, employees.1, euro.id)
                    .await,
            )?
            .len()
                == 2,
    )?;
    saved(
        "individual EUR reimbursement",
        claims
            .reimburse_request(db, manager, COMPANY, euro.id, &Reimbursement::default())
            .await,
    )?;
    let history = saved(
        "read status history",
        claims
            .request_events(db, manager, COMPANY, employees.1, first.id)
            .await,
    )?;
    ensure(
        "submission approval reimbursement history",
        history
            .iter()
            .map(|e| e.to_status.as_str())
            .collect::<Vec<_>>()
            == ["submitted", "approved", "reimbursed"]
            && history[1].reason.as_deref() == Some("Adjusted to evidenced expense"),
    )?;
    let ids = saved(
        "payroll source type IDs",
        claims
            .requested_claim_type_ids(db, manager, COMPANY, date(2025, 1, 1), date(2025, 12, 31))
            .await,
    )?;
    ensure(
        "only live types in payroll source",
        ids.contains(&types[0])
            && ids.contains(&types[1])
            && ids.contains(&types[3])
            && !ids.contains(&types[2]),
    )?;
    let events=client.query("SELECT name,version,payload FROM base_events WHERE publisher='people/claims' AND subject=$1 ORDER BY id", &[&format!("claim:{}",first.id)]).await?;
    ensure(
        "versioned events committed in order",
        events.len() == 2
            && events[0].get::<_, i32>("version") == 1
            && events[0].get::<_, String>("name") == bilibi_people_claims::REQUEST_APPROVED
            && events[1].get::<_, String>("name") == bilibi_people_claims::REQUEST_REIMBURSED,
    )?;
    let company_day = "2025-01-11";
    ensure(
        "approval and batch payment report the company day of the decision",
        events.iter().all(|event| {
            event.get::<_, serde_json::Value>("payload")["approval_date"] == company_day
        }),
    )?;
    let individual_payment: serde_json::Value = client
        .query_one(
            "SELECT payload FROM base_events WHERE publisher='people/claims' AND subject=$1 AND name=$2",
            &[
                &format!("claim:{}", manager_claim.id),
                &bilibi_people_claims::REQUEST_REIMBURSED,
            ],
        )
        .await?
        .get("payload");
    ensure(
        "individual payment reports the original company day after a time zone change",
        individual_payment["approval_date"] == company_day,
    )?;
    let zone = crate::zone();
    crate::training::set_company_zone(db, services, admin, zone.iana_name().unwrap_or("UTC"))
        .await?;
    let payload = events[0].get::<_, serde_json::Value>("payload");
    ensure(
        "exact event amount and category",
        payload["approved_amount"] == "80.00"
            && payload["category_code"] == "claim-workflow"
            && payload["claim_id"] == first.id,
    )?;
    println!(
        "PC2 browser download: /people/claims/handoff/{COMPANY}/{}",
        batch.id
    );

    // Separate transactions contend on the same company/employee locks.
    let racing = NewRequest {
        amount: amount(7),
        ..low.clone()
    };
    let first_request = {
        let claims = claims.clone();
        let staff = staff.clone();
        let racing = racing.clone();
        move |mut unit| async move {
            claims
                .submit_request(&mut unit, &staff, COMPANY, &racing)
                .await
        }
    };
    let second_request = {
        let claims = claims.clone();
        let staff = staff.clone();
        let racing = racing.clone();
        move |mut unit| async move {
            claims
                .submit_request(&mut unit, &staff, COMPANY, &racing)
                .await
        }
    };
    let (one, two) = bilibi_walkthrough_fixture::race(pool, first_request, second_request).await?;
    let race_claim = match (one, two) {
        (Ok(saved), Err(ClaimsError::PossibleDuplicate))
        | (Err(ClaimsError::PossibleDuplicate), Ok(saved)) => saved,
        outcomes => {
            eprintln!("PC2 concurrent submission outcome: {outcomes:?}");
            return Err(Error::Internal);
        }
    };
    println!("PC2 concurrent duplicate submits: one saved, one refused");
    let (_, before_release) = after_company_lock(
        client,
        admin,
        COMPANY,
        crate::claim_review::vote(
            db,
            services,
            manager,
            COMPANY,
            race_claim.id,
            true,
            "",
            None,
        ),
    )
    .await?;
    let approval = client
        .query_one(
            "SELECT to_char(r.decided_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    r.decided_at = h.occurred_at
             FROM people_claim_submissions r
             JOIN people_claim_request_events h ON (h.tenant_id, h.company_id, h.request_id) =
                 (r.tenant_id, r.company_id, r.id) AND h.to_status = 'approved'
             WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
            &[&staff.tenant(), &COMPANY, &race_claim.id],
        )
        .await?;
    ensure(
        "Workflow approval records the time after locking",
        approval.get::<_, &str>(0) >= before_release.as_str() && approval.get::<_, bool>(1),
    )?;
    let second_payment = saved(
        "submit second claim for contended batch",
        claims
            .submit_request(
                db,
                &staff,
                COMPANY,
                &NewRequest {
                    amount: amount(8),
                    ..low.clone()
                },
            )
            .await,
    )?;
    crate::claim_review::vote(
        db,
        services,
        manager,
        COMPANY,
        second_payment.id,
        true,
        "",
        None,
    )
    .await?;
    let first_request = {
        let claims = claims.clone();
        let manager = manager.clone();
        move |mut unit| async move {
            claims
                .create_handoff_batch(&mut unit, &manager, COMPANY, "USD")
                .await
        }
    };
    let second_request = {
        let claims = claims.clone();
        let manager = manager.clone();
        move |mut unit| async move {
            claims
                .create_handoff_batch(&mut unit, &manager, COMPANY, "USD")
                .await
        }
    };
    let (one, two) = bilibi_walkthrough_fixture::race(pool, first_request, second_request).await?;
    let contended_batch = match (one, two) {
        (Ok(batch), Err(ClaimsError::NothingToHandOff))
        | (Err(ClaimsError::NothingToHandOff), Ok(batch)) => batch,
        outcomes => {
            eprintln!("PC2 concurrent hand-off outcome: {outcomes:?}");
            return Err(Error::Internal);
        }
    };
    ensure(
        "concurrent hand off cannot double-claim approved rows",
        contended_batch.request_count == 2,
    )?;

    // Separate the row writes by more than timestamp precision to catch per-row sampling.
    client
        .batch_execute(
            "CREATE FUNCTION fixture_pc2_slow_payment() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_sleep(1.1); RETURN NEW; END $$;
             CREATE TRIGGER fixture_pc2_slow_payment BEFORE UPDATE ON people_claim_submissions
             FOR EACH ROW WHEN (OLD.status = 'approved' AND NEW.status = 'reimbursed')
             EXECUTE FUNCTION fixture_pc2_slow_payment()",
        )
        .await?;
    let (_, before_release) = after_company_lock(client, admin, COMPANY, async {
        saved(
            "pay contended batch",
            claims
                .reimburse_batch(
                    db,
                    admin,
                    COMPANY,
                    contended_batch.id,
                    &Reimbursement::default(),
                )
                .await,
        )
    })
    .await?;
    client
        .batch_execute(
            "DROP TRIGGER fixture_pc2_slow_payment ON people_claim_submissions;
             DROP FUNCTION fixture_pc2_slow_payment()",
        )
        .await?;
    let payments = client
        .query(
            "SELECT to_char(r.reimbursed_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS paid_at,
                r.reimbursed_at = h.occurred_at AS history_matches,
                e.payload->>'reimbursed_at' AS finance_paid_at
         FROM people_claim_submissions r
         JOIN people_claim_request_events h ON (h.tenant_id, h.company_id, h.request_id) =
             (r.tenant_id, r.company_id, r.id) AND h.to_status = 'reimbursed'
         JOIN base_events e ON e.tenant_id = r.tenant_id AND e.publisher = 'people/claims'
             AND e.name = $3 AND e.subject = 'claim:' || r.id::text
         WHERE r.tenant_id = $1 AND r.handoff_batch_id = $2
         ORDER BY r.id",
            &[
                &admin.tenant(),
                &contended_batch.id,
                &bilibi_people_claims::REQUEST_REIMBURSED,
            ],
        )
        .await?;
    ensure(
        "batch payment shares one post-lock timestamp in claims, history and Finance",
        payments.len() == 2 && {
            let paid_at = payments[0].get::<_, &str>("paid_at");
            paid_at >= before_release.as_str()
                && payments.iter().all(|row| {
                    row.get::<_, &str>("paid_at") == paid_at
                        && row.get::<_, bool>("history_matches")
                        && row.get::<_, &str>("finance_paid_at") == paid_at
                })
        },
    )?;

    // An old scope must not keep acting after grants or the account link change.
    grants
        .set_direct(
            db,
            admin,
            STAFF,
            SUBMIT,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    refuses(
        "grant revoked on old scope",
        claims.submit_request(db, &staff, COMPANY, &low).await,
        ClaimsError::Unauthorized,
    )?;
    grants
        .set_direct(
            db,
            admin,
            STAFF,
            SUBMIT,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    users
        .unlink(db, admin, STAFF)
        .await
        .map_err(|_| Error::Internal)?;
    refuses(
        "account unlinked on old scope",
        claims.submit_request(db, &staff, COMPANY, &low).await,
        ClaimsError::NotLinked,
    )?;
    refuses(
        "unlinked scope cannot read former claims",
        claims.self_requests(db, &staff, COMPANY).await,
        ClaimsError::NotLinked,
    )?;
    // Relink a different account to prove the employee check independent of submitter.
    users
        .unlink(db, admin, 1)
        .await
        .map_err(|_| Error::Internal)?;
    crate::give_staff_desk(
        db,
        &users,
        admin,
        1,
        bilibi_party_ids::PersonId::new(staff_employment.person_id).map_err(|_| Error::Invalid)?,
        bilibi_party_ids::OrganisationId::new(staff_employment.platform_company_id)
            .map_err(|_| Error::Invalid)?,
    )
    .await
    .map_err(|_| Error::Internal)?;
    let pending = saved(
        "old employee pending claims",
        claims
            .employee_requests(db, admin, COMPANY, employees.1)
            .await,
    )?
    .into_iter()
    .find(|r| r.status == "submitted")
    .ok_or(Error::Internal)?;
    let replacement = authentication
        .authenticate(client, 1, 1, "pc2-replacement".into())
        .await?;
    let recalled = saved(
        "replacement account withdraws the same employee's claim",
        claims
            .withdraw_request(db, &replacement, COMPANY, pending.id)
            .await,
    )?;
    ensure(
        "replacement account is named on withdrawal and closes Workflow",
        recalled.status == "withdrawn"
            && recalled.withdrawn_by_actor_id == Some(replacement.user())
            && !recalled.approval_pending
            && services
                .get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?
                .approval_history(
                    db,
                    &replacement,
                    pending.approval_request.ok_or(Error::Internal)?,
                    0,
                    1,
                )
                .await?
                .request
                .state
                == "recalled",
    )?;
    let pending = saved(
        "replacement account submits another claim",
        claims
            .submit_request(
                db,
                &replacement,
                COMPANY,
                &NewRequest {
                    confirm_duplicate: true,
                    ..low.clone()
                },
            )
            .await,
    )?;
    let current = workforce
        .employment(client, admin, COMPANY, employees.1)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    workforce
        .update_employment(
            db,
            admin,
            COMPANY,
            current.id,
            &EmploymentChange {
                status: Some("inactive".into()),
                ..EmploymentChange::at(current.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    ensure(
        "stale scope after person relink refused in Workflow",
        matches!(
            crate::claim_review::vote(db, services, manager, COMPANY, pending.id, true, "", None)
                .await,
            Err(Error::Unauthorized)
        ),
    )?;
    let relinked_manager = authentication
        .authenticate(client, 1, 1, "pc2-relinked".into())
        .await?;
    ensure(
        "relinked account cannot approve linked inactive employee claim",
        matches!(
            crate::claim_review::vote(
                db,
                services,
                &relinked_manager,
                COMPANY,
                pending.id,
                true,
                "",
                None,
            )
            .await,
            Err(Error::Forbidden)
        ),
    )?;
    users
        .unlink(db, admin, 1)
        .await
        .map_err(|_| Error::Internal)?;
    crate::give_staff_desk(
        db,
        &users,
        admin,
        1,
        bilibi_party_ids::PersonId::new(1).map_err(|_| Error::Invalid)?,
        bilibi_party_ids::OrganisationId::new(1).map_err(|_| Error::Invalid)?,
    )
    .await
    .map_err(|_| Error::Internal)?;
    let current = workforce
        .employment(client, admin, COMPANY, employees.1)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    workforce
        .update_employment(
            db,
            admin,
            COMPANY,
            current.id,
            &EmploymentChange {
                status: Some("active".into()),
                ..EmploymentChange::at(current.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    crate::give_staff_desk(
        db,
        &users,
        admin,
        STAFF,
        bilibi_party_ids::PersonId::new(staff_employment.person_id).map_err(|_| Error::Invalid)?,
        bilibi_party_ids::OrganisationId::new(staff_employment.platform_company_id)
            .map_err(|_| Error::Invalid)?,
    )
    .await
    .map_err(|_| Error::Internal)?;
    crate::claim_review::prove_rule_withdrawal_and_legacy(
        db, services, client, manager, &staff, COMPANY, types[3],
    )
    .await?;

    for sql in [
        "UPDATE people_claim_request_events SET reason='changed' WHERE request_id=$1",
        "DELETE FROM people_claim_request_events WHERE request_id=$1",
        "UPDATE people_claim_handoff_batches SET total_amount=1 WHERE id=(SELECT handoff_batch_id FROM people_claim_submissions WHERE id=$1)",
        "UPDATE people_claim_submissions SET handoff_batch_id=NULL WHERE id=$1",
    ] {
        ensure(
            "database preserves history and hand off",
            client.execute(sql, &[&first.id]).await.is_err(),
        )?;
    }
    let companies = services.get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?;
    companies
        .archive_company(
            db,
            admin,
            2,
            Some("PC2 disposable archived-company refusal"),
        )
        .await
        .map_err(|_| Error::Internal)?;
    refuses(
        "archived company rejects writes",
        claims.create_handoff_batch(db, manager, 2, "USD").await,
        ClaimsError::CompanyArchived,
    )?;
    Ok(())
}

walkthrough_step!(
    "claim_workflow",
    after = ["employee_workspace"],
    |ctx| async move {
        let client = bilibi_walkthrough_fixture::checking().await?;
        // PC2: requests, decisions, hand-off, transactional events and refusals.
        crate::claim_workflow::run(
            &ctx.pool,
            &mut ctx.db,
            &ctx.services,
            &client,
            &ctx.admin,
            &ctx.manager,
            &ctx.viewer,
            (ctx.manager_employment.id, ctx.staff_employment.id),
        )
        .await?;

        Ok(())
    }
);
