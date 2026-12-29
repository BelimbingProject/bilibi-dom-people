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
        ("EPF_EMPLOYEE", "Old manual contribution", ""),
        ("EIS_EMPLOYEE", "Manual insurance share", ""),
        ("EIS", "Loan repayment", ""),
        ("item:loan", "Second loan", ""),
        ("statutory:travel", "Travel loan", ""),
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
                    effective_to: (code == "EPF_EMPLOYEE").then(|| date(2026, 2, 28)),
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

    for (item, scheme) in [(items[4], "EPF"), (items[5], "EIS")] {
        plans.commit(
            db, manager, authority,
            &change(json!({"company_id":COMPANY,"choice":scheme,"item_id":item,"setting":"manual_share"})),
        ).await.map_err(fail)?;
    }
    let mut successor = NewItem {
        code: "statutory:EIS".into(),
        name: "New deduction".into(),
        classification_id,
        currency: "MYR".into(),
        amount: Decimal::ONE,
        effective_from: date(2026, 3, 1),
        effective_to: None,
    };
    let reserved = [PlannedOperation {
        key: "people.payroll.item.create".into(),
        input: json!({"company_id":COMPANY,"classification_id":classification_id,
             "code":successor.code,"name":successor.name,"currency":"MYR","amount":"1","effective_from":"2026-03-01"}),
    }];
    if plans
        .preview(db, authority, &reserved)
        .await
        .map_err(fail)?["valid"]
        != false
        || !matches!(
            payroll.create_item(db, manager, COMPANY, &successor).await,
            Err(bilibi_people_payroll::PayrollError::Invalid(_))
        )
    {
        return Err(fail("generated settlement code accepted"));
    }
    successor.code = "EPF_EMPLOYEE".into();
    let successor = payroll
        .create_item(db, manager, COMPANY, &successor)
        .await
        .map_err(fail)?;
    let ordinary = change(json!({"company_id":COMPANY,"choice":"wages","item_id":items[0]}));
    if plans
        .preview(db, authority, &ordinary)
        .await
        .map_err(fail)?["valid"]
        != false
    {
        return Err(fail("explicit ordinary-wages exception accepted"));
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
        // KWSP example 2.4: RM134.20 employee, RM269 combined.
        (9, "foreign", 671000, [13480, 13420, 10415, 7440, 0, 0]),
        (10, "", 671080, [81600, 74800, 10415, 7440, 1190, 1190]),
        (11, "", 2125000, [255050, 233750, 10415, 7440, 1190, 1190]),
        // December adds 200 overtime, 50 annual bonus and a reimbursement.
        (12, "", 320000, [42400, 35900, 5865, 1675, 670, 670]),
        (13, "", 325000, [42400, 35900, 5685, 4060, 650, 650]),
        (14, "", 325000, [42400, 35900, 5685, 1625, 650, 650]),
        (15, "", 325000, [42400, 35900, 5685, 4060, 650, 650]),
        // Bonus takes regular wages at the threshold above it (Parts A and C).
        (16, "", 500000, [78000, 66000, 8665, 6190, 990, 990]),
        (17, "pr60", 500000, [39000, 33000, 6190, 3715, 0, 0]),
        (18, "", 500000, [65100, 56100, 8665, 6190, 990, 990]),
        (19, "", 100000, [22100, 18700, 1665, 1190, 190, 190]),
    ] {
        if matches!(month, 7..=10 | 17..=18) {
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
        if (13..=15).contains(&month) {
            let choice = if month == 14 {
                "other_employer"
            } else {
                "this_employer"
            };
            plans.commit(
                db, manager, authority,
                &change(json!({"company_id":COMPANY,"employee_id":employee_id,"choice":choice,"setting":"participation","effective_on":format!("2027-{:02}-15", month - 12)})),
            ).await.map_err(fail)?;
        }
        let start = if month <= 12 {
            date(2026, month, 1)
        } else {
            date(2027, month - 12, 1)
        };
        if month == 2 {
            let choice = "actual";
            plans.commit(
                db, manager, authority,
                &change(json!({"company_id":COMPANY,"employee_id":employee_id,"choice":choice,"setting":"epf_floor","effective_on":start.to_string()})),
            ).await.map_err(fail)?;
        }
        let mut bound_items = Vec::new();
        if month == 19 {
            for i in 0..94 {
                bound_items.push(
                    payroll
                        .create_item(
                            db,
                            manager,
                            COMPANY,
                            &NewItem {
                                code: format!("bound-{i:02}"),
                                name: format!("Settlement bound {i}"),
                                classification_id,
                                currency: "MYR".into(),
                                amount: Decimal::ZERO,
                                effective_from: start,
                                effective_to: None,
                            },
                        )
                        .await
                        .map_err(fail)?
                        .id,
                );
            }
        }
        let end = start.last_of_month();
        let period = payroll
            .create_period(
                db,
                manager,
                COMPANY,
                &NewPeriod {
                    code: start.to_string()[..7].to_owned(),
                    starts_on: start,
                    ends_on: end,
                    pay_on: end,
                },
            )
            .await
            .map_err(fail)?;
        if month == 12 {
            let stale = payroll
                .preview_freeze(db, manager, COMPANY, period.id, "MYR")
                .await
                .map_err(fail)?;
            let mut create = [PlannedOperation {
                key: "people.payroll.run.create".into(),
                input: json!({"company_id":COMPANY,"period_id":period.id,"currency":"MYR"}),
            }];
            let preview = plans.preview(db, authority, &create).await.map_err(fail)?;
            create[0].input["expected"] =
                preview["results"][0]["preview"]["result"]["expected"].clone();
            if !create[0].input["expected"].is_string() {
                return Err(fail("missing schedule review"));
            }
            plans.commit(
                db, manager, authority,
                &change(json!({"company_id":COMPANY,"employee_id":employee_id,"choice":"opt_out","setting":"participation","effective_on":"2026-08-20"})),
            ).await.map_err(fail)?;
            if plans.preview(db, authority, &create).await.map_err(fail)?["valid"] != false
                || !matches!(
                    payroll.freeze_setup(db, manager, stale).await,
                    Err(bilibi_people_payroll::PayrollError::ScheduleChanged)
                )
            {
                return Err(fail(
                    "the reviewed schedule survived an employee election change",
                ));
            }
        }
        let run = crate::payroll::freeze(&payroll, db, manager, COMPANY, period.id, "MYR")
            .await
            .map_err(fail)?;
        let public = run.snapshot["schedule"].as_object().ok_or(Error::Invalid)?;
        if public
            .keys()
            .any(|key| !matches!(key.as_str(), "title" | "from" | "sources"))
        {
            return Err(fail("employee coverage escaped the frozen run"));
        }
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
        if matches!(month, 2 | 3) {
            let mapped = if month == 2 { items[4] } else { successor.id };
            for direction in ["deduction", "employer"] {
                let manual = NewContribution {
                    employee_id,
                    item_id: mapped,
                    source_key: format!("manual-{direction}"),
                    evidence: "Already scheduled".into(),
                    on_date: start,
                    units: Decimal::ONE,
                    direction: direction.into(),
                };
                let plan = [PlannedOperation {
                    key: "people.payroll.run.intake".into(),
                    input: json!({"company_id":COMPANY,"run_id":run.id,"employee_id":employee_id,
                        "item_id":mapped,"source_key":manual.source_key,"evidence":manual.evidence,
                        "on_date":start.to_string(),"units":"1","direction":direction}),
                }];
                if plans.preview(db, authority, &plan).await.map_err(fail)?["valid"] != false
                    || !matches!(
                        payroll.intake(db, manager, COMPANY, run.id, &manual).await,
                        Err(bilibi_people_payroll::PayrollError::ScheduleConflict)
                    )
                {
                    return Err(fail("duplicate manual share allowed"));
                }
            }
        }
        if month == 9 {
            let manual = [PlannedOperation {
                key: "people.payroll.run.intake".into(),
                input: json!({"company_id":COMPANY,"run_id":run.id,"employee_id":employee_id,
                    "item_id":items[5],"source_key":"foreign-manual","evidence":"Unscheduled scheme",
                    "on_date":start.to_string(),"units":"1","direction":"deduction"}),
            }];
            let prohibited = change(json!({"company_id":COMPANY,"employee_id":employee_id,
                "choice":"opt_out","setting":"participation","effective_on":"2026-08-20"}));
            if plans.preview(db, authority, &manual).await.map_err(fail)?["valid"] != true
                || plans
                    .preview(db, authority, &prohibited)
                    .await
                    .map_err(fail)?["valid"]
                    != false
            {
                return Err(fail("incorrect coverage checks for the foreign group"));
            }
        }
        let bonus = match month {
            16 | 17 => 100000,
            18 => 1,
            _ => 0,
        };
        let mut earnings = vec![wage - 100, 100];
        if bonus > 0 {
            earnings.push(bonus);
        }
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
                        item_id: if bonus > 0 && index == 2 {
                            items[2]
                        } else {
                            items[index.saturating_sub(1)]
                        },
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
        // Existing company codes keep their identity in a scheduled run.
        let loans = if month == 2 {
            for &item_id in &items[6..] {
                payroll
                    .intake(
                        db,
                        manager,
                        COMPANY,
                        run.id,
                        &NewContribution {
                            employee_id,
                            item_id,
                            source_key: format!("loan-{item_id}"),
                            evidence: "Loan repayment".into(),
                            on_date: start,
                            units: Decimal::ONE,
                            direction: "deduction".into(),
                        },
                    )
                    .await
                    .map_err(fail)?;
            }
            300
        } else {
            0
        };
        for (i, item_id) in bound_items.into_iter().enumerate() {
            let accepted = payroll
                .intake(
                    db,
                    manager,
                    COMPANY,
                    run.id,
                    &NewContribution {
                        employee_id,
                        item_id,
                        source_key: format!("bound-{i:02}"),
                        evidence: "Settlement component bound".into(),
                        on_date: start,
                        units: Decimal::ONE,
                        direction: "earning".into(),
                    },
                )
                .await;
            if i == 93 {
                if !matches!(
                    accepted,
                    Err(bilibi_people_payroll::PayrollError::ApprovalTooLarge)
                ) {
                    return Err(fail(
                        "95 earning components and six shares must refuse intake",
                    ));
                }
            } else {
                accepted.map_err(fail)?;
            }
        }
        let input = json!({"company_id":COMPANY,"run_id":run.id});
        let mut calculate = input.clone();
        if month == 19 {
            let draft = registry
                .read(db, manager, "people.payroll.run.get", &input)
                .await
                .map_err(fail)?;
            if draft["result"]["epf_required"][0]["employee_id"] != employee_id
                || draft["result"]["totals"] != json!([])
                || !matches!(
                    payroll.calculate(db, manager, COMPANY, run.id).await,
                    Err(bilibi_people_payroll::PayrollError::EpfMinimumBasis)
                )
            {
                return Err(fail(
                    "missing choice must identify employee and leave the run open",
                ));
            }
            calculate["epf_choices"] = json!([{"employee_id":employee_id,"choice":"monthly"}]);
        }
        let preview = plans
            .preview(
                db,
                authority,
                &[PlannedOperation {
                    key: "people.payroll.run.calculate".into(),
                    input: calculate.clone(),
                }],
            )
            .await
            .map_err(fail)?;
        if month == 19 {
            calculate["expected"] = preview["results"][0]["preview"]["result"]["expected"].clone();
            plans
                .commit(
                    db,
                    manager,
                    authority,
                    &[PlannedOperation {
                        key: "people.payroll.run.calculate".into(),
                        input: calculate,
                    }],
                )
                .await
                .map_err(fail)?;
        }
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
        if month == 19 && components.len() != 100 {
            return Err(fail("94 earning components and six shares must settle"));
        }
        if month == 2 {
            for code in ["EIS", "item:loan", "statutory:travel"] {
                if !components.iter().any(|c| {
                    c["code"] == code
                        && c["direction"] == "deduction"
                        && c["amount"] == "1.000000000000"
                }) {
                    return Err(fail(format!("merged loan deduction: {components:?}")));
                }
            }
        }
        let mut actual = [0; 6];
        for row in shares {
            let k = match row["statutory_code"].as_str() {
                Some("EPF") => 0,
                Some("SOCSO") => 2,
                Some("EIS") => 4,
                _ => return Err(fail(row)),
            };
            let wage_basis = if month == 12 {
                if k == 0 {
                    "3250.00".into()
                } else {
                    "3400.00".into()
                }
            } else if month == 19 && k == 0 {
                "1700.00".into()
            } else {
                Decimal::new(if k == 0 { wage + bonus } else { wage }, 2).to_string()
            };
            if row["wages"] != wage_basis || row.get("units").is_some() || row.get("rate").is_some()
            {
                return Err(fail(format!("incorrect statutory line: {row}")));
            }
            let i = k + usize::from(row["direction"] == "deduction");
            let amount = Decimal::from_str_exact(row["amount"].as_str().ok_or(Error::Invalid)?)
                .map_err(fail)?;
            if !components.iter().any(|c| {
                c["code"]
                    == format!(
                        "statutory:{}",
                        row["statutory_code"].as_str().unwrap_or_default()
                    )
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
        let reviewed = preview["results"][0]["preview"]["result"]["statutory"]
            .as_array()
            .ok_or_else(|| fail("missing statutory review amounts"))?;
        for (code, amounts) in ["EPF", "SOCSO", "EIS"]
            .into_iter()
            .zip(expected.as_chunks::<2>().0)
        {
            let [employer, deduction] = [amounts[0], amounts[1]];
            let entry = reviewed.iter().find(|row| row["code"] == code);
            if employer == 0 && deduction == 0 {
                if entry.is_some() {
                    return Err(fail(format!("unexpected {code} share in preview")));
                }
            } else if !entry.is_some_and(|row| {
                [("employer", employer), ("deduction", deduction)]
                    .into_iter()
                    .all(|(key, amount)| {
                        row[key]
                            .as_str()
                            .and_then(|text| Decimal::from_str_exact(text).ok())
                            == Some(Decimal::new(amount, 2))
                    })
            }) {
                return Err(fail(format!(
                    "incorrect {code} shares in preview: {entry:?}"
                )));
            }
        }
        let net = Decimal::new(
            earnings.iter().sum::<i64>() - loans - expected[1] - expected[3] - expected[5],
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
            return Err(fail(format!(
                "month {month}: {actual:?} != {expected:?}, totals {results} expected net {net}, employer {employer}"
            )));
        }
        if month == 6 {
            plans
                .commit(db, manager, authority, &adopt)
                .await
                .map_err(fail)?;
        }
        if month == 12 {
            let client = db.get().await?;
            let retained: bool = client.query_one(
                "SELECT snapshot->'setup'->'schedule'->'without_supplement' @> jsonb_build_array($2::bigint)
                 FROM people_payroll_calculations WHERE tenant_id=$1 AND run_id=$3",
                &[&manager.tenant(), &employee_id, &run.id],
            ).await?.get(0);
            let exposed: bool = client.query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM base_audit_mutations a WHERE tenant_id=$1 AND
                      (strpos(to_jsonb(a)::text, 'opt_out') > 0 OR
                       (auditable_type IN ('people_payroll_calculations','people_payroll_setup_snapshots')
                        AND jsonb_path_exists(to_jsonb(a), '$.**.schedule.election')))
                )",
                &[&manager.tenant()],
            ).await?.get(0);
            if !retained || exposed {
                return Err(fail(
                    "coverage is required for replay and must be absent from audit",
                ));
            }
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
                let path = out.join("monthly-payslip.pdf");
                fs::write(&path, pdf.bytes).map_err(fail)?;
                let text = std::process::Command::new("pdftotext")
                    .arg(&path)
                    .arg("-")
                    .output()
                    .map_err(fail)?;
                if !text.status.success() {
                    return Err(fail(String::from_utf8_lossy(&text.stderr)));
                }
                let text = String::from_utf8_lossy(&text.stdout);
                let text = text.replace([',', '\u{202f}', '\u{a0}'], "");
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                for line in [
                    "Wages 3250.00",
                    "359.00",
                    "424.00",
                    "Wages 3400.00",
                    "16.75",
                    "58.65",
                    "6.70",
                    "Net pay",
                    "Pay date",
                ] {
                    if !text.contains(line) {
                        return Err(fail(format!("missing payslip line {line}: {text}")));
                    }
                }
            }
        }
        println!("Published shares proved for {start}: net {net}, employer {employer}");
    }
    // A payroll viewer can still read amounts, but not participation choices.
    let grants = services.get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    let manage = bilibi_people_payroll::MANAGE;
    grants
        .set_direct(
            db,
            admin,
            crate::MANAGER,
            manage,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let viewer = registry
        .read(
            db,
            manager,
            "people.payroll.setup.get",
            &json!({"company_id":COMPANY}),
        )
        .await
        .map_err(fail)?;
    if !viewer["result"]["schedule"].is_null()
        || payroll
            .setup(db, manager, COMPANY)
            .await
            .map_err(fail)?
            .schedule
            .is_some()
    {
        return Err(fail("read-only viewer received employee coverage"));
    }
    grants
        .set_direct(db, admin, crate::MANAGER, manage, None)
        .await?;
    let outside = date(2028, 6, 1);
    let period = payroll
        .create_period(
            db,
            manager,
            COMPANY,
            &NewPeriod {
                code: "2028-06".into(),
                starts_on: outside,
                ends_on: outside.last_of_month(),
                pay_on: outside.last_of_month(),
            },
        )
        .await
        .map_err(fail)?;
    if !matches!(
        payroll
            .preview_freeze(db, manager, COMPANY, period.id, "MYR")
            .await,
        Err(bilibi_people_payroll::PayrollError::ScheduleDate)
    ) {
        return Err(fail("the Phase 1 tables were accepted beyond May 2028"));
    }

    Ok(())
}
