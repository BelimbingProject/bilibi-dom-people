//! Exercise the published examples through the mounted operation registry and
//! real payroll runs. Source links and table row numbers are in payroll/README.
use crate::COMPANY;
use bilibi_agent_api::{
    plans::{PlanAuthority, PlannedOperation, Plans},
    Registry,
};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_people_payroll::{NewContribution, NewItem, NewPeriod, Payroll};
use bilibi_tenancy::Scope;
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};

fn fail(e: impl std::fmt::Display) -> Error {
    eprintln!("Statutory contribution proof: {e}");
    Error::Invalid
}
fn change(input: Value) -> [PlannedOperation; 1] {
    [PlannedOperation {
        key: "people.payroll.schedule.set".into(),
        input,
    }]
}

pub(super) async fn verify(
    db: &mut Db,
    admin: &Scope,
    services: &Services,
    manager: &Scope,
    authority: &dyn PlanAuthority,
    employee_id: i64,
    classification_id: i64,
) -> Result<()> {
    let payroll = services.get::<Payroll>(bilibi_people_payroll::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let adopt = change(json!({"company_id":COMPANY,"choice":"local"}));
    if plans.preview(db, authority, &adopt).await.map_err(fail)?["valid"] != false {
        return Err(fail("wrong country accepted"));
    }
    payroll
        .put_settings(db, manager, COMPANY, "MY", &["MYR".into()])
        .await
        .map_err(fail)?;
    let setup = registry
        .read(
            db,
            manager,
            "people.payroll.setup.get",
            &json!({"company_id":COMPANY}),
        )
        .await
        .map_err(fail)?;
    if setup["result"]["contribution_choices"]["profiles"]["local"]["schemes"]["EPF"] != "A" {
        return Err(fail("missing profile choices"));
    }
    plans
        .commit(db, manager, authority, &adopt)
        .await
        .map_err(fail)?;
    for bad in [
        json!({"company_id":COMPANY,"choice":"100%"}),
        json!({"company_id":COMPANY,"employee_id":999999,"choice":"exempt"}),
    ] {
        if plans
            .preview(db, authority, &change(bad))
            .await
            .map_err(fail)?["valid"]
            != false
        {
            return Err(fail("invalid choice accepted"));
        }
    }
    let mut items = vec![];
    for (code, name, basis) in [
        ("salary", "Salary", ""),
        ("extra", "Overtime", "overtime"),
        ("annual", "Annual bonus", "bonus"),
        ("travel", "Travel reimbursement", "excluded"),
        ("epf", "Old manual contribution", ""),
    ] {
        let item = payroll
            .create_item(
                db,
                manager,
                COMPANY,
                &NewItem {
                    code: code.into(),
                    name: name.into(),
                    classification_id,
                    currency: "MYR".into(),
                    amount: Decimal::ONE,
                    effective_from: date(2026, 1, 1),
                    effective_to: None,
                },
            )
            .await
            .map_err(fail)?;
        if !basis.is_empty() {
            plans
                .commit(
                    db,
                    manager,
                    authority,
                    &change(json!({"company_id":COMPANY,"choice":basis,"item_id":item.id})),
                )
                .await
                .map_err(fail)?;
        }
        items.push(item.id);
    }

    // Each pair is the employer and employee share in sen. Order is EPF,
    // SOCSO and EIS. Zero shares must not create artificial result rows.
    for (month, group, wage, expected) in [
        (2, "", 1000, [0, 0, 40, 10, 5, 5]),
        (3, "", 500000, [65000, 55000, 8665, 2475, 990, 990]),
        (4, "", 500001, [61200, 56100, 8835, 2525, 1010, 1010]),
        (5, "", 325000, [42400, 35900, 5685, 1625, 650, 650]),
        (6, "", 325000, [42400, 35900, 5685, 4060, 650, 650]),
        (7, "citizen60", 325000, [13100, 0, 4060, 2435, 0, 0]),
        (8, "pr60", 325000, [21200, 18000, 4060, 2435, 0, 0]),
        (9, "foreign", 175100, [3600, 3600, 3065, 2190, 0, 0]),
        (10, "", 671080, [81600, 74800, 10415, 7440, 1190, 1190]),
        (11, "", 2125000, [255050, 233750, 10415, 7440, 1190, 1190]),
        // December adds 200 overtime, 50 annual bonus and a reimbursement.
        (12, "", 320000, [42400, 35900, 5865, 4190, 670, 670]),
    ] {
        if matches!(month, 7..=10) {
            plans
                .commit(
                    db,
                    manager,
                    authority,
                    &change(json!({"company_id":COMPANY,"choice":group,"employee_id":employee_id})),
                )
                .await
                .map_err(fail)?;
        }
        let start = date(2026, month, 1);
        let end = start.last_of_month();
        let period = payroll
            .create_period(
                db,
                manager,
                COMPANY,
                &NewPeriod {
                    code: format!("2026-{month:02}"),
                    starts_on: start,
                    ends_on: end,
                    pay_on: end,
                },
            )
            .await
            .map_err(fail)?;
        let run = payroll
            .freeze_setup(db, manager, COMPANY, period.id, "MYR")
            .await
            .map_err(fail)?;
        if month == 6 {
            plans
                .commit(
                    db,
                    manager,
                    authority,
                    &change(json!({"company_id":COMPANY,"choice":""})),
                )
                .await
                .map_err(fail)?;
        }
        payroll
            .lock_run(db, manager, COMPANY, run.id)
            .await
            .map_err(fail)?;
        if month == 2 {
            let manual = NewContribution {
                employee_id,
                item_id: items[4],
                source_key: "manual".into(),
                evidence: "Already scheduled".into(),
                on_date: start,
                units: Decimal::ONE,
                direction: "deduction".into(),
            };
            if !matches!(
                payroll.intake(db, manager, COMPANY, run.id, &manual).await,
                Err(bilibi_people_payroll::PayrollError::ScheduleConflict)
            ) {
                return Err(fail("duplicate manual share allowed"));
            }
        }
        let mut earnings = vec![wage - 100, 100];
        if month == 12 {
            earnings.extend([20000, 5000, 10000]);
        }
        for (index, sen) in earnings.iter().enumerate() {
            payroll
                .intake(
                    db,
                    manager,
                    COMPANY,
                    run.id,
                    &NewContribution {
                        employee_id,
                        item_id: items[index.saturating_sub(1)],
                        source_key: format!("monthly-{month}-{index}"),
                        evidence: "Wages".into(),
                        on_date: start,
                        units: Decimal::new(*sen, 2),
                        direction: "earning".into(),
                    },
                )
                .await
                .map_err(fail)?;
        }
        let input = json!({"company_id":COMPANY,"run_id":run.id});
        let preview = plans
            .preview(
                db,
                authority,
                &[PlannedOperation {
                    key: "people.payroll.run.calculate".into(),
                    input: input.clone(),
                }],
            )
            .await
            .map_err(fail)?;
        let calc = payroll
            .calculate(db, manager, COMPANY, run.id)
            .await
            .map_err(fail)?;
        let replay = payroll
            .calculate(db, manager, COMPANY, run.id)
            .await
            .map_err(fail)?;
        let read = registry
            .read(db, manager, "people.payroll.run.get", &input)
            .await
            .map_err(fail)?;
        let shares = read["result"]["statutory"]
            .as_array()
            .ok_or(Error::Invalid)?;
        let event:Value=db.get().await?.query_one("SELECT payload FROM base_events WHERE tenant_id=$1 AND name='people/payroll.run_approved' AND (payload->>'run_id')::bigint=$2",&[&manager.tenant(),&run.id]).await?.get(0);
        let components = event["components"].as_array().ok_or(Error::Invalid)?;
        let mut actual = [0; 6];
        for row in shares {
            let k = match row["statutory_code"].as_str() {
                Some("EPF") => 0,
                Some("SOCSO") => 2,
                Some("EIS") => 4,
                _ => return Err(fail(row)),
            };
            let i = k + usize::from(row["direction"] == "deduction");
            let amount = Decimal::from_str_exact(row["amount"].as_str().ok_or(Error::Invalid)?)
                .map_err(fail)?;
            if !components.iter().any(|c| {
                c["code"] == row["statutory_code"]
                    && c["direction"] == row["direction"]
                    && c["amount"]
                        .as_str()
                        .and_then(|v| Decimal::from_str_exact(v).ok())
                        == Some(amount)
            }) {
                return Err(fail("missing statutory settlement component"));
            }
            actual[i] = i64::try_from(amount.mantissa()).map_err(fail)?;
        }
        let net = Decimal::new(
            earnings.iter().sum::<i64>() - expected[1] - expected[3] - expected[5],
            2,
        )
        .to_string();
        let employer = Decimal::new(expected[0] + expected[2] + expected[4], 2).to_string();
        let results = &read["result"]["totals"][0];
        if actual != expected
            || shares.len() != expected.iter().filter(|n| **n != 0).count()
            || results["net"] != net
            || results["employer"] != employer
            || calc.digest != replay.digest
            || preview["results"][0]["preview"]["result"]["net"] != net
        {
            return Err(fail(format!("month {month}: {actual:?} != {expected:?}, totals {results} expected net {net}, employer {employer}")));
        }
        if month == 6 {
            plans
                .commit(db, manager, authority, &adopt)
                .await
                .map_err(fail)?;
        }
        if month == 12 {
            if let Some(out) = std::env::var_os("BILIBI_PAYROLL_PROOF_OUT") {
                use crate::payroll_documents::setting;
                use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
                let out = PathBuf::from(out);
                let root = out.join("statutory-artifacts");
                fs::create_dir_all(&root).map_err(fail)?;
                fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).map_err(fail)?;
                setting(db, services, admin, "artifacts.storage_root", json!(root)).await?;
                setting(db, services, admin, "artifacts.retention_days", json!(30)).await?;
                let document = payroll
                    .generate_document(db, manager, COMPANY, run.id, "payslip", Some(employee_id))
                    .await
                    .map_err(fail)?;
                let pdf = payroll
                    .read_document(db, manager, COMPANY, &document.artifact_id)
                    .await
                    .map_err(fail)?;
                if !pdf.bytes.starts_with(b"%PDF-") {
                    return Err(fail("expected a payslip PDF"));
                }
                fs::write(out.join("monthly-payslip.pdf"), pdf.bytes).map_err(fail)?;
            }
        }
        println!("Published shares proved for {start}: net {net}, employer {employer}");
    }
    Ok(())
}
