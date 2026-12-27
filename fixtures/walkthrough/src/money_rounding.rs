//! ADR 48 on the People money paths, against a freshly created disposable
//! database: `bilibi-people-walkthrough money-rounding`. A payroll line is
//! rounded once and totals add the rounded lines; claims, learning amounts and
//! allowance values refuse more decimals than their currency or column holds.
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Error, Result};
use bilibi_people_attendance::{Attendance, AttendanceError, NewAllowanceRule};
use bilibi_people_claims::{
    Approval, Claims, ClaimsError, NewCategory, NewClaimType, NewPolicy, NewRequest,
};
use bilibi_people_payroll::{NewClassification, NewContribution, NewItem, NewPeriod, Payroll};
use bilibi_people_training::{NewBudgetPolicy, Training, TrainingError};
use bilibi_tenancy::Authentication;
use jiff::civil::date;
use rust_decimal::Decimal;
use std::fmt::Debug;

fn must<T, E: Debug>(value: std::result::Result<T, E>) -> Result<T> {
    value.map_err(|error| {
        eprintln!("money rounding proof: {error:?}");
        Error::Invalid
    })
}
fn proof(label: &str, holds: bool) -> Result<()> {
    if holds {
        println!("money rounding {label}: proved");
        Ok(())
    } else {
        eprintln!("money rounding {label}: FAILED");
        Err(Error::Internal)
    }
}
fn d(value: &str) -> Result<Decimal> {
    Decimal::from_str_exact(value).map_err(|_| Error::Invalid)
}
const COMPANY: i64 = crate::COMPANY;

walkthrough_command!("money-rounding", |url, _argument| async move {
    let mut ctx = crate::workforce::prepare(url).await?;
    ctx.services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = ctx.services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            &mut ctx.db,
            &ctx.admin,
            crate::STAFF,
            bilibi_people_claims::SUBMIT,
            Some(Direct::Allow(bilibi_authz::Reach::All)),
        )
        .await?;
    for key in [
        bilibi_people_claims::APPROVAL_MANAGE,
        "workflow.approvals.view",
    ] {
        grants
            .set_direct(
                &mut ctx.db,
                &ctx.admin,
                crate::MANAGER,
                key,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }
    let staff = {
        let client = ctx.db.get().await?;
        ctx.services
            .get::<Authentication>("base/tenancy.authentication")?
            .authenticate(
                &**client,
                crate::TENANT,
                crate::STAFF,
                "money-rounding".into(),
            )
            .await?
    };
    let manager = ctx.manager.clone();
    let employees = [ctx.manager_employment.id, ctx.staff_employment.id];
    let db = &mut ctx.db;

    // Payroll: 7.5 units at 12.3456 is 92.592 exactly, paid as 92.59.
    let payroll = ctx
        .services
        .get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    let codes: Vec<String> = ["MYR", "JPY", "KWD"].map(String::from).into();
    must(
        payroll
            .put_settings(db, &manager, COMPANY, "proof", &codes)
            .await,
    )?;
    let class = must(
        payroll
            .create_classification(
                db,
                &manager,
                COMPANY,
                &NewClassification {
                    code: "money".into(),
                    name: "Money proof".into(),
                    effective_from: date(2026, 1, 1),
                    effective_to: None,
                },
            )
            .await,
    )?;
    let period = must(
        payroll
            .create_period(
                db,
                &manager,
                COMPANY,
                &NewPeriod {
                    code: "money-2026-11".into(),
                    starts_on: date(2026, 11, 1),
                    ends_on: date(2026, 11, 30),
                    pay_on: date(2026, 11, 30),
                },
            )
            .await,
    )?;
    // (currency, rate, units, one line, one employee's two lines, both totals)
    for (currency, rate, units, line, total) in [
        ("MYR", "12.3456", "7.5", "92.59", "185.18"),
        ("JPY", "9258.75", "1", "9259", "18518"),
        ("KWD", "1.2345", "1", "1.235", "2.470"),
    ] {
        let item = must(
            payroll
                .create_item(
                    db,
                    &manager,
                    COMPANY,
                    &NewItem {
                        code: format!("money-{currency}"),
                        name: format!("Money proof {currency}"),
                        classification_id: class.id,
                        currency: currency.into(),
                        amount: d(rate)?,
                        effective_from: date(2026, 1, 1),
                        effective_to: None,
                    },
                )
                .await,
        )?;
        let run = must(
            crate::payroll::freeze(&payroll, db, &manager, COMPANY, period.id, currency).await,
        )?;
        must(payroll.lock_run(db, &manager, COMPANY, run.id).await)?;
        for employee in employees {
            for part in 1..=2 {
                must(
                    payroll
                        .intake(
                            db,
                            &manager,
                            COMPANY,
                            run.id,
                            &NewContribution {
                                employee_id: employee,
                                item_id: item.id,
                                source_key: format!("money-{currency}-{employee}-{part}"),
                                evidence: "attestation:money".into(),
                                on_date: date(2026, 11, 15),
                                units: d(units)?,
                                direction: "earning".into(),
                            },
                        )
                        .await,
                )?;
            }
        }
        let calculation = must(payroll.calculate(db, &manager, COMPANY, run.id).await)?;
        let result = &calculation.snapshot["result"];
        proof(
            &format!("{currency} calculation is version 2"),
            result["version"] == 2,
        )?;
        proof(
            &format!("{currency} lines are {line}"),
            result["lines"]
                .as_array()
                .is_some_and(|lines| lines.len() == 4 && lines.iter().all(|l| l["amount"] == line)),
        )?;
        proof(
            &format!("{currency} totals add the rounded lines to {total}"),
            result["totals"].as_array().is_some_and(|totals| {
                totals
                    .iter()
                    .all(|t| t["earning"] == total && t["net"] == total)
            }),
        )?;
        proof(
            "the preparer finished the run",
            must(payroll.run_output(db, &manager, COMPANY, run.id).await)?
                .decision
                .is_some_and(|d| {
                    d.outcome == "finished" && d.created_by_actor_id == manager.user()
                }),
        )?;
    }

    // Claims take their currency's decimals.
    let claims = ctx.services.get::<Claims>(bilibi_people_claims::SERVICE)?;
    must(claims.put_currencies(db, &manager, COMPANY, &codes).await)?;
    let category = must(
        claims
            .create_category(
                db,
                &manager,
                COMPANY,
                &NewCategory {
                    code: "money".into(),
                    name: "Money proof".into(),
                },
            )
            .await,
    )?;
    let mut kinds = Vec::new();
    for currency in ["MYR", "JPY", "KWD"] {
        let kind = must(
            claims
                .create_claim_type(
                    db,
                    &manager,
                    COMPANY,
                    &NewClaimType {
                        category_id: category.id,
                        code: currency.to_lowercase(),
                        name: format!("{currency} expense"),
                        receipt_requirement: "never".into(),
                        eligibility: None,
                    },
                )
                .await,
        )?;
        let mut policy = NewPolicy {
            claim_type_id: kind.id,
            effective_from: date(2026, 1, 1),
            effective_to: None,
            currency: currency.into(),
            per_claim_limit: Some(d("5000.0001")?),
            monthly_limit: None,
            yearly_limit: None,
            receipt_threshold: None,
        };
        proof(
            &format!("{currency} policy limit finer than the currency is refused"),
            matches!(
                claims.create_policy(db, &manager, COMPANY, &policy).await,
                Err(ClaimsError::Invalid(_))
            ),
        )?;
        policy.per_claim_limit = Some(d("5000")?);
        must(claims.create_policy(db, &manager, COMPANY, &policy).await)?;
        kinds.push(kind.id);
    }
    let claim = |kind: i64, currency: &str, amount: Decimal| NewRequest {
        claim_type_id: kind,
        incurred_on: date(2026, 11, 2),
        amount,
        currency: currency.into(),
        description: Some("Money proof".into()),
        receipt_number: None,
        confirm_duplicate: true,
    };
    for (kind, currency, amount) in [
        (kinds[0], "MYR", "100.505"),
        (kinds[1], "JPY", "100.50"),
        (kinds[2], "KWD", "12.3456"),
    ] {
        let made = claims
            .submit_request(db, &staff, COMPANY, &claim(kind, currency, d(amount)?))
            .await;
        proof(
            &format!("{currency} claim of {amount} is refused"),
            matches!(made, Err(ClaimsError::Invalid(_))),
        )?;
    }
    crate::claim_review::publish(
        db,
        &ctx.services,
        "manager@example.test",
        bilibi_walkthrough_fixture::PASSWORD,
        COMPANY,
    )
    .await?;
    for (kind, currency, typed, stored) in [
        (kinds[0], "MYR", "100.5", "100.50"),
        (kinds[1], "JPY", "101", "101"),
        (kinds[2], "KWD", "12.345", "12.345"),
    ] {
        let made = must(
            claims
                .submit_request(db, &staff, COMPANY, &claim(kind, currency, d(typed)?))
                .await,
        )?;
        proof(
            &format!("{currency} claim of {typed} is stored as {stored}"),
            made.amount.to_string() == stored,
        )?;
        let finer = d(if currency == "KWD" { "1.0001" } else { "1.001" })?;
        let finer_text = finer.to_string();
        let refused = crate::claim_review::vote(
            db,
            &ctx.services,
            &manager,
            COMPANY,
            made.id,
            true,
            "Part",
            Some(&finer_text),
        )
        .await;
        proof(
            &format!("{currency} approved amount {finer} is refused"),
            matches!(refused, Err(Error::Invalid)),
        )?;
        must(
            crate::claim_review::vote(
                db,
                &ctx.services,
                &manager,
                COMPANY,
                made.id,
                true,
                "",
                None,
            )
            .await,
        )?;
        let approved = must(
            claims
                .employee_requests(db, &manager, COMPANY, ctx.staff_employment.id)
                .await,
        )?
        .into_iter()
        .find(|r| r.id == made.id)
        .ok_or(Error::NotFound)?;
        proof(
            &format!("{currency} approval in full keeps {stored}"),
            approved.approved_amount.map(|a| a.to_string()).as_deref() == Some(stored),
        )?;
        let batch = must(
            claims
                .create_handoff_batch(db, &manager, COMPANY, currency)
                .await,
        )?;
        proof(
            &format!("{currency} hand-off total is {stored}"),
            batch.total_amount.to_string() == stored,
        )?;
    }

    // A claim kept from before in a code Core does not know still refuses
    // more than the four decimals its column holds.
    let legacy = must(
        claims
            .submit_request(db, &staff, COMPANY, &claim(kinds[0], "MYR", d("20")?))
            .await,
    )?;
    db.get()
        .await?
        .execute(
            "UPDATE people_claim_submissions SET currency='ZZZ', approval_request=NULL, approval_pending=false, approval_round=0 WHERE id=$1",
            &[&legacy.id],
        )
        .await?;
    for (typed, accepted) in [("10.12345", false), ("10.1234", true)] {
        let part = Approval {
            approved_amount: Some(d(typed)?),
            decision_reason: Some("Part".into()),
        };
        let outcome = claims
            .approve_request(db, &manager, COMPANY, legacy.id, &part)
            .await;
        proof(
            &format!("unknown code approved amount {typed} accepted: {accepted}"),
            match outcome {
                Ok(approved) => accepted && approved.approved_amount == Some(d(typed)?),
                Err(ClaimsError::Invalid(_)) => !accepted,
                Err(_) => false,
            },
        )?;
    }

    // Learning amounts are refused, never rounded.
    let training = ctx
        .services
        .get::<Training>(bilibi_people_training::SERVICE)?;
    must(
        training
            .put_learning_currencies(db, &manager, COMPANY, &["JPY".into()])
            .await,
    )?;
    let mut budget = NewBudgetPolicy {
        currency: "JPY".into(),
        effective_from: "2026-11-01".into(),
        effective_to: "2026-11-30".into(),
        amount: "1000.5".into(),
        reason: "Allocate".into(),
    };
    proof(
        "a yen budget with decimals is refused",
        matches!(
            training
                .create_budget_policy(db, &manager, COMPANY, &budget)
                .await,
            Err(TrainingError::TooFine(_))
        ),
    )?;
    budget.amount = "1000".into();
    must(
        training
            .create_budget_policy(db, &manager, COMPANY, &budget)
            .await,
    )?;

    // An allowance value per unit holds four decimals.
    let attendance = ctx
        .services
        .get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    let mut rule = NewAllowanceRule {
        code: "meal".into(),
        name: "Meal".into(),
        unit: "shift".into(),
        value: d("1.00005")?,
        currency: "MYR".into(),
        effective_from: date(2026, 1, 1),
        effective_until: None,
    };
    proof(
        "an allowance value of five decimals is refused",
        matches!(
            attendance
                .create_allowance_rule(db, &manager, COMPANY, &rule)
                .await,
            Err(AttendanceError::Invalid(_))
        ),
    )?;
    rule.value = d("1.2345")?;
    must(
        attendance
            .create_allowance_rule(db, &manager, COMPANY, &rule)
            .await,
    )?;
    println!("Money rounding proof complete");
    Ok(())
});
