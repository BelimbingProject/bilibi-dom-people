//! What the Payroll pages show, as AI Connect reads. Pay is other people's
//! private record: every read opens with the page's own payroll permission,
//! and the facade checks it again.
use crate::{
    agent::{facade, refusal, run_plan},
    Payroll, PayrollError, RunOutput, ATTENDANCE_MAPPINGS_MANAGE, MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Who wrote a definition and when: on every stored row, on no page.
const STAMPS: [&str; 3] = ["created_by_actor_id", "inserted_at", "updated_at"];

static SETUP_READ: PageRead = PageRead::new(MODULE, setup);
static RATES_READ: PageRead = PageRead::new(MODULE, rates);
static RUNS_READ: PageRead = PageRead::new(MODULE, runs);
static RUN_READ: PageRead = PageRead::new(MODULE, run);
static ATTENDANCE_READ: PageRead = PageRead::opened_by(
    MODULE,
    "people.payroll.attendance_mapping.create",
    attendance,
);

pub(super) const SETUP: Operation = Operation {
    key: "people.payroll.setup.get",
    title: "Pay periods, pay items and payroll setup",
    summary: "A company's pay periods and the runs made for them, pay items, classifications, currencies, Leave and Claims mappings, and the employees who can be paid. One read before preparing a payroll run.",
    keywords: &["payroll", "pay", "period", "item", "salary", "classification", "mapping", "currency", "month"],
    capability: VIEW,
    input: || page::input(json!({
        "from": page::date("Only periods, items, classifications and mappings in force on or after this day."),
        "to": page::date("Only periods, items, classifications and mappings in force on or before this day."),
        "currency": page::query("Only pay items in this three-letter currency."),
    })),
    output: || page::returns("company_id, country, currencies, schedule (managers only), contribution_choices (profiles, pay item bases and EPF minimum choices for people.payroll.schedule.set), periods [{id, code, starts_on, ends_on, pay_on, runs: [{run_id, currency, locked}], currencies_without_run, next}], items [{id, code, name, classification_id, classification, currency, amount, effective_from, effective_to}], classifications, mappings [{id, source_kind, source_key, source, item_id, item, effective_from, effective_to}], sources {leave, claims: [{key, name, active}]} and employees [{id, name}]. Employees' own rates are in people.payroll.employee_rate.list."),
    handler: Handler::Read(&SETUP_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const RATES: Operation = Operation {
    key: "people.payroll.employee_rate.list",
    title: "List employee pay rates",
    summary: "Each employee's own rate for a pay item, with names and effective dates. A salary is a rate here.",
    keywords: &["payroll", "employee", "rate", "salary", "history"],
    capability: VIEW,
    input: || page::paged_input(json!({
        "employee_id": page::id("Only this employee."),
        "item_id": page::id("Only this pay item."),
        "from": page::date("Only rates in force on or after this day."),
        "to": page::date("Only rates in force on or before this day."),
        "query": page::query("Part of an employee's name or number."),
    })),
    output: || page::returns_rows("Rate versions in the order they were added: {id, company_id, company, employee_id, employee, item_id, item, currency, rate, effective_from, effective_to}."),
    handler: Handler::Read(&RATES_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const RUNS: Operation = Operation {
    key: "people.payroll.run.list",
    title: "List payroll runs",
    summary: "A company's payroll runs with their period, currency and whether they are locked, newest first.",
    keywords: &["payroll", "run", "list", "period"],
    capability: VIEW,
    input: || page::paged_input(json!({
        "period_id": page::id("Only this pay period."),
        "currency": page::query("Only this three-letter currency."),
        "locked": {"type": "boolean", "description": "Only locked runs, or only open ones."},
        "from": page::date("Only periods ending on or after this day."),
        "to": page::date("Only periods starting on or before this day."),
    })),
    output: || page::returns_rows("Runs: {run_id, company_id, company, period_id, period_code, starts_on, ends_on, pay_on, country, currency, locked, locked_at}."),
    handler: Handler::Read(&RUNS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const RUN: Operation = Operation {
    key: "people.payroll.run.get",
    title: "Read a payroll run",
    summary: "One payroll run: its frozen setup, each contribution with its calculated amount, totals for each employee, the decision, documents, and what the signed-in person can do next.",
    keywords: &["payroll", "run", "read", "result", "total", "net pay", "contribution", "payslip"],
    capability: VIEW,
    input: || {
        let mut schema = page::paged_input(json!({
            "run_id": page::id("From people.payroll.run.list or people.payroll.setup.get."),
            "employee_id": page::id("Only this employee's contributions, totals and documents."),
        }));
        schema["required"] = json!(["run_id"]);
        schema
    },
    output: || page::returns("id, company_id, period_id, period_code, starts_on, ends_on, pay_on, country, currency, locked, snapshot (frozen period, items, classifications, mappings, attendance_mappings, unmapped_sources), contributions [{id, employee_id, employee, item_id, item_code, source_key, evidence, on_date, units, direction, rate, amount}] with contribution_count (page and page_size apply to contributions; rate and amount include draft pay), statutory [{employee_id, statutory_code, wages, direction, amount}], totals [{employee_id, employee, earning, deduction, net, employer}], missing_pay, epf_required, decision, approval_request, documents and next."),
    handler: Handler::Read(&RUN_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const ATTENDANCE: Operation = Operation {
    key: "people.payroll.attendance_mapping.list",
    title: "Attendance pay-item mappings",
    summary: "Current and coming attendance allowance rules, the pay items they can earn, and the mappings already made.",
    keywords: &["payroll", "attendance", "allowance", "mapping", "item"],
    capability: ATTENDANCE_MAPPINGS_MANAGE,
    input: || page::input(json!({})),
    output: || page::returns("company_id, rules [{id, code, name, unit, value, currency, effective_from, effective_until, status}], items [{id, code, name, currency, amount, effective_from, effective_to}] and mappings [{id, attendance_rule_code, item_id, item, effective_from, effective_to}]. A mapping takes a rule's code and an item's id."),
    handler: Handler::Read(&ATTENDANCE_READ),
    channels: Channels::Every,
    step_up: &[],
};

type Result<T> = bilibi_agent_api::Result<T>;

async fn employees(
    payroll: &Payroll,
    db: &Db,
    scope: &Scope,
    company: i64,
) -> Result<BTreeMap<i64, String>> {
    let client = db.get().await.map_err(bilibi_database::Error::from)?;
    payroll
        .workforce
        .employee_labels(&**client, scope, company)
        .await
        .map_err(|error| refusal(error.into()))
}

fn setup<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let payroll = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let setup = payroll.setup(db, scope, id).await.map_err(refusal)?;
        let sources = payroll.sources(db, scope, id).await.map_err(refusal)?;
        let manages = payroll.allowed(db, scope, id, MANAGE).await;
        let mut employees = employees(payroll, db, scope, id).await?;
        employees.extend(setup.coverage_employees);

        let mut periods = page::rows(&setup.periods);
        for period in &mut periods {
            let runs: Vec<_> = setup
                .runs
                .iter()
                .filter(|run| period["id"] == run.period_id)
                .collect();
            let open: Vec<_> = setup
                .currencies
                .iter()
                .filter(|currency| runs.iter().all(|run| run.currency != **currency))
                .collect();
            period["runs"] = runs
                .iter()
                .map(|run| json!({"run_id": run.id, "currency": run.currency, "locked": run.locked_at.is_some()}))
                .collect();
            period["next"] = if manages && !open.is_empty() && !setup.country.is_empty() {
                json!(["people.payroll.run.create"])
            } else {
                json!([])
            };
            period["currencies_without_run"] = json!(open);
        }
        let mut items = page::rows(&setup.items);
        page::name(
            &mut items,
            "classification_id",
            "classification",
            &setup
                .classifications
                .iter()
                .map(|c| (c.id, c.name.clone()))
                .collect(),
        );
        page::keep(&mut items, input, &["currency"]);
        let mut classifications = page::rows(&setup.classifications);
        let mut mappings = page::rows(&setup.mappings);
        page::name(&mut mappings, "item_id", "item", &item_names(&setup.items));
        for (row, mapping) in mappings.iter_mut().zip(&setup.mappings) {
            row["source"] = json!(sources
                .get(&mapping.source_kind)
                .and_then(|known| known.iter().find(|s| s.key == mapping.source_key))
                .map(|source| &source.name));
        }
        page::during(&mut periods, input, "starts_on", "ends_on");
        for rows in [&mut items, &mut classifications, &mut mappings] {
            page::during(rows, input, "effective_from", "effective_to");
        }
        for rows in [
            &mut periods,
            &mut items,
            &mut classifications,
            &mut mappings,
        ] {
            page::without(rows, &STAMPS);
        }
        Ok(company.head(json!({
            "country": setup.country,
            "schedule":setup.schedule, "contribution_choices":crate::schedule::BOOK.choices(),
            "currencies": setup.currencies,
            "periods": periods,
            "items": items,
            "classifications": classifications,
            "mappings": mappings,
            "sources": sources,
            "employees": employees
                .iter()
                .map(|(id, name)| json!({"id": id, "name": name}))
                .collect::<Vec<_>>(),
        })))
    })
}
fn item_names(items: &[crate::Item]) -> BTreeMap<i64, String> {
    items
        .iter()
        .map(|item| (item.id, item.name.clone()))
        .collect()
}

fn rates<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let payroll = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let setup = payroll
            .setup(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut rows = page::rows(&setup.rates);
        page::name(
            &mut rows,
            "employee_id",
            "employee",
            &employees(payroll, db, scope, company.id()).await?,
        );
        page::name(&mut rows, "item_id", "item", &item_names(&setup.items));
        page::name(
            &mut rows,
            "item_id",
            "currency",
            &setup
                .items
                .iter()
                .map(|item| (item.id, item.currency.clone()))
                .collect(),
        );
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["employee_id", "item_id"]);
        page::during(&mut rows, input, "effective_from", "effective_to");
        page::search(&mut rows, input, &["employee"]);
        Ok(page::paged(rows, input))
    })
}

fn runs<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let payroll = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let runs = payroll
            .runs(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut rows: Vec<Value> = runs.iter().rev().map(run_plan).collect();
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["period_id", "currency", "locked"]);
        page::during(&mut rows, input, "starts_on", "ends_on");
        Ok(page::paged(rows, input))
    })
}

fn run<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let payroll = facade()?;
        let run_id = input["run_id"]
            .as_i64()
            .ok_or(bilibi_database::Error::Invalid)?;
        let mut found = None;
        for company in page::companies(db, scope, input, VIEW).await? {
            match payroll.run_output(db, scope, company.id, run_id).await {
                Ok(output) => {
                    found = Some((company, output));
                    break;
                }
                Err(PayrollError::NotFound) => {}
                Err(error) => return Err(refusal(error)),
            }
        }
        let (company, output) = found.ok_or(bilibi_agent_api::Error::NotFound)?;
        let names = payroll
            .run_names(db, scope, company.id, &output)
            .await
            .map_err(refusal)?;
        let mut head = vec![run_plan(&output.run)];
        page::of_company(&mut head, &company);
        let mut answer = head.remove(0);
        let mut snapshot = output.run.snapshot.clone();
        if let Some(snapshot) = snapshot.as_object_mut() {
            snapshot.remove("employee_rates");
            for part in snapshot.values_mut() {
                let rows = match part {
                    Value::Array(rows) => rows.as_mut_slice(),
                    one => std::slice::from_mut(one),
                };
                page::without(rows, &STAMPS);
            }
        }
        let mut contributions = page::rows(&output.contributions);
        for row in &mut contributions {
            row["item_code"] = snapshot["items"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["id"] == row["item_id"]))
                .map_or(Value::Null, |item| item["code"].clone());
        }
        let mut statutory = vec![];
        let mut totals = vec![];
        if let Some(preview) = &output.preview {
            let mut missing: Vec<_> = output
                .missing_pay(&names)
                .into_iter()
                .map(|(id, name)| json!({"employee_id":id,"employee":name}))
                .collect();
            let mut questions: Vec<_> = preview.floors.questions.iter().map(|(id,(wages,minimum))| json!({"employee_id":id,"employee":names.get(id),"wages":wages.to_string(),"minimum":minimum.to_string()})).collect();
            page::keep(&mut missing, input, &["employee_id"]);
            page::keep(&mut questions, input, &["employee_id"]);
            answer["missing_pay"] = json!(missing);
            answer["epf_required"] = json!(questions);
        }
        if let Some(result) = output.pay() {
            statutory = result["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|line| line.get("statutory_code").is_some())
                .map(|line| {
                    json!({
                        "employee_id":line["employee_id"],
                        "statutory_code":line["statutory_code"],
                        "wages":line["wages"],
                        "direction":line["direction"],
                        "amount":line["amount"],
                    })
                })
                .collect();
            let lines: BTreeMap<_, _> = result["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| Some((line["id"].as_i64()?, line)))
                .collect();
            for row in &mut contributions {
                if let Some(line) = row["id"].as_i64().and_then(|id| lines.get(&id)) {
                    row["rate"] = line["rate"].clone();
                    row["amount"] = line["amount"].clone();
                }
            }
            totals = result["totals"].as_array().cloned().unwrap_or_default();
            for rows in [&mut totals, &mut statutory] {
                rows.retain(|row| {
                    !output.pending_epf(row["employee_id"].as_i64().unwrap_or_default())
                });
            }
        }
        let mut documents = page::rows(&output.documents);
        for rows in [
            &mut contributions,
            &mut totals,
            &mut documents,
            &mut statutory,
        ] {
            page::name(rows, "employee_id", "employee", &names);
            page::keep(rows, input, &["employee_id"]);
            page::without(rows, &STAMPS);
            page::without(rows, &["run_id"]);
        }
        answer["id"] = json!(output.run.id);
        answer["snapshot"] = snapshot;
        answer["contribution_count"] = json!(contributions.len());
        answer["contributions"] = json!(page::window(contributions, input));
        answer["totals"] = json!(totals);
        answer["statutory"] = json!(statutory);
        answer["decision"] = json!(output
            .decision
            .as_ref()
            .map(|decision| json!({"outcome": decision.outcome, "by":decision.actor_name,"reason": decision.reason, "decided_at": decision.inserted_at})));
        answer["approval_request"] = json!(output
            .calculation
            .as_ref()
            .filter(|c| c.approval_pending)
            .and_then(|c| c.approval_request));
        answer["documents"] = json!(documents);
        answer["next"] = json!(next(payroll, db, scope, company.id, &output).await);
        Ok(answer.into())
    })
}

/// The operations open on the run now, as its page offers them. Whoever
/// prepared any part of a run does not decide it.
async fn next(
    payroll: &Payroll,
    db: &Db,
    scope: &Scope,
    company: i64,
    output: &RunOutput,
) -> Vec<&'static str> {
    let run = &output.run;
    let mut next = vec![];
    if payroll.allowed(db, scope, company, MANAGE).await {
        if output.calculation.is_none()
            && payroll
                .allowed(db, scope, company, bilibi_people_attendance::TIME_VIEW)
                .await
        {
            next.push("people.payroll.run.add_time");
        }
        if output.calculation.is_none() {
            next.extend([
                "people.payroll.run.intake",
                "people.payroll.run.intake_mapped",
                "people.payroll.run.intake_attendance",
            ]);
        }
        if run.locked_at.is_none() {
            next.push("people.payroll.run.lock");
        } else if output.decision.is_none()
            && !output
                .calculation
                .as_ref()
                .is_some_and(|c| c.approval_pending)
            && !output.contributions.is_empty()
        {
            next.push("people.payroll.run.calculate");
        } else if output
            .decision
            .as_ref()
            .is_some_and(|d| matches!(d.outcome.as_str(), "approved" | "finished"))
        {
            next.extend([
                "people.payroll.payslip.generate",
                "people.payroll.report.generate",
            ]);
        }
    }
    next
}

fn attendance<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let payroll = facade()?;
        let company = PageCompany::of(db, scope, input, ATTENDANCE_MAPPINGS_MANAGE).await?;
        let today = {
            let client = db.get().await.map_err(bilibi_database::Error::from)?;
            let company = bilibi_party_ids::OrganisationId::new(company.id())
                .map_err(|_| bilibi_database::Error::Invalid)?;
            bilibi_datetime::company_today(&**client, scope, Some(company)).await?
        };
        let found = payroll
            .attendance_allowances(db, scope, company.id(), today)
            .await
            .map_err(refusal)?;
        let mut items = page::rows(&found.items);
        let mut mappings = page::rows(&found.mappings);
        page::name(&mut mappings, "item_id", "item", &item_names(&found.items));
        page::without(&mut items, &STAMPS);
        page::without(&mut mappings, &STAMPS);
        Ok(company.head(json!({
            "rules": found.sources,
            "items": items,
            "mappings": mappings,
        })))
    })
}
