//! Shared UI presentation for Bilimbi Payroll.Web.RunsLive.
use super::super::setup::{card, heading};
use super::*;
use askama::Template;
use bilibi_ui::{ActionLink, ConfirmDialog, Fact, Facts};
#[derive(Template)]
#[template(path = "runs.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    has_companies: bool,
    available: bool,
    selected: bool,
    read_only: bool,
    unlocked: bool,
    calculated: bool,
    approved: bool,
    company: Field,
    chooser: Html,
    runs: Html,
    facts: Html,
    contributions: Html,
    intake: Html,
    actions: Html,
    results: Html,
    totals: Html,
    digest: String,
    decision: Html,
    report: Html,
    documents: Html,
    confirm: Html,
    setup_url: String,
    run_title: String,
}
impl RunState {
    pub(super) fn render(&self) -> Result<String> {
        let mut view = View {
            flash: self.flash.map(),
            has_companies: !self.companies.is_empty(),
            available: self.setup.is_some(),
            selected: self.output.is_some(),
            read_only: !self.can_manage,
            unlocked: false,
            calculated: false,
            approved: false,
            company: Field::named("company_id")
                .id("runs-company-id")
                .label("Company")
                .kind(InputKind::Select)
                .wrapper_class("mb-0")
                .value(
                    self.company_id
                        .map_or_else(String::new, |id| id.to_string()),
                )
                .options(
                    self.companies
                        .iter()
                        .map(|c| Choice::new(&c.name, c.id.to_string()))
                        .collect(),
                ),
            chooser: Html::EMPTY,
            runs: Html::EMPTY,
            facts: Html::EMPTY,
            contributions: Html::EMPTY,
            intake: Html::EMPTY,
            actions: Html::EMPTY,
            results: Html::EMPTY,
            totals: Html::EMPTY,
            digest: String::new(),
            decision: Html::EMPTY,
            report: Html::EMPTY,
            documents: Html::EMPTY,
            confirm: self.confirmation()?,
            run_title: String::new(),
            setup_url: format!(
                "/people/payroll/setup?company_id={}",
                self.company_id.unwrap_or_default()
            ),
        };
        if let Some(setup) = &self.setup {
            let company = self.company_id.unwrap_or_default();
            let mut select = Field::named("run_id")
                .id("runs-run-id")
                .label("Run")
                .kind(InputKind::Select)
                .wrapper_class("mb-0")
                .value(self.run_id.map_or_else(String::new, |id| id.to_string()))
                .options(
                    setup
                        .runs
                        .iter()
                        .map(|r| {
                            Choice::new(
                                format!("Run #{} · period {} · {}", r.id, r.period_id, r.currency),
                                r.id.to_string(),
                            )
                        })
                        .collect(),
                );
            select.prompt = "Choose a run".into();
            view.chooser = render(&Form {
                id: "runs-chooser",
                event: "select_run",
                body: render(&select)?,
                actions: Html::EMPTY,
                change: true,
                class: "mt-3",
            })?;
            view.runs = self.tables["runs"].render(
                "Runs",
                setup
                    .runs
                    .iter()
                    .map(|r| {
                        Ok(row("payroll-run", r.id)
                            .slot(
                                "run",
                                link(
                                    &format!(
                                        "/people/payroll/runs?company_id={company}&run_id={}",
                                        r.id
                                    ),
                                    &format!("Run #{}", r.id),
                                )?,
                            )
                            .slot("period", Html::text(&text(&r.snapshot["period"], "code")))
                            .slot("currency", Html::text(&r.currency))
                            .slot(
                                "locked",
                                Html::text(if r.locked_at.is_some() { "Yes" } else { "No" }),
                            ))
                    })
                    .collect::<Result<_>>()?,
                "No frozen payroll runs yet.",
                "payroll-no-runs",
            )?;
        }
        if let Some(output) = &self.output {
            let run = &output.run;
            view.run_title = format!("Run #{} · {}", run.id, run.currency);
            let period = &run.snapshot["period"];
            view.unlocked = run.locked_at.is_none();
            view.calculated = output.calculation.is_some();
            view.approved = output
                .decision
                .as_ref()
                .is_some_and(|d| matches!(d.outcome.as_str(), "approved" | "finished"));
            let mut facts = vec![
                fact("Run", format!("#{}", run.id)),
                fact("Period", text(period, "code")),
                fact("From", text(period, "starts_on")),
                fact("To", text(period, "ends_on")),
                fact("Pay on", text(period, "pay_on")),
                fact("Country", run.country.clone()),
                fact("Currency", run.currency.clone()),
                fact("Locked", if view.unlocked { "No" } else { "Yes" }.into()),
            ];
            if let Some(schedule) = run.snapshot.get("schedule") {
                facts.push(fact("Monthly contributions", text(schedule, "title")));
            }
            view.facts = render(&Facts {
                id: "payroll-run-facts",
                items: facts,
            })?;
            view.contributions = self.tables["contributions"].render(
                "Contributions",
                output
                    .contributions
                    .iter()
                    .map(|c| {
                        row("payroll-contribution", c.id)
                            .slot("key", Html::text(&c.source_key))
                            .slot("employee", Html::text(&self.employee_label(c.employee_id)))
                            .slot("item", Html::text(&item_code(run, c.item_id)))
                            .slot("date", Html::text(&c.on_date))
                            .slot("direction", Html::text(&c.direction))
                            .slot(
                                "units",
                                Html::text(&display_units(
                                    &c.units,
                                    c.hourly_minutes.map(i64::from),
                                )),
                            )
                            .slot("evidence", Html::text(&c.evidence))
                    })
                    .collect(),
                "No contributions accepted.",
                "no-contributions",
            )?;
            if self.can_manage && !view.calculated {
                view.intake = self.intake_forms(output)?;
                if view.unlocked {
                    view.actions = action("Lock setup", "prepare_lock", "", "")?;
                }
            }
            if let Some(policy) = self.policy {
                view.actions = action(
                    if policy == 0 {
                        "Finish run"
                    } else {
                        "Send for approval"
                    },
                    "calculate",
                    "",
                    "",
                )?;
            }
            if let Some(calculation) = &output.calculation {
                view.digest = calculation.digest.clone();
                view.results = self.tables["results"].render(
                    "Frozen results",
                    array(&calculation.snapshot["result"], "lines")
                        .iter()
                        .enumerate()
                        .map(|(i, line)| {
                            let mut r = row("payroll-result-line", i as i64);
                            for (column, key) in [
                                ("employee", "employee_id"),
                                ("item", "item_code"),
                                ("direction", "direction"),
                                ("units", "units"),
                                ("rate", "rate"),
                                ("amount", "amount"),
                            ] {
                                let raw = scalar(line, key);
                                let text = if column == "item" && line["wages"].is_string() {
                                    format!("{raw} on {}", group_decimal(&scalar(line, "wages")))
                                } else if matches!(column, "units" | "rate")
                                    && line["wages"].is_string()
                                {
                                    String::new()
                                } else if column == "employee" {
                                    self.employee_label(
                                        line["employee_id"].as_i64().unwrap_or_default(),
                                    )
                                } else if column == "units" {
                                    display_units(&raw, line["hourly_minutes"].as_i64())
                                } else if matches!(column, "rate" | "amount") {
                                    crate::web::group_decimal(&raw)
                                } else {
                                    raw
                                };
                                r = r.slot(column, Html::text(&text));
                            }
                            r
                        })
                        .collect(),
                    "No result lines.",
                    "payroll-no-results",
                )?;
                view.totals = self.tables["totals"].render(
                    "Employee totals",
                    array(&calculation.snapshot["result"], "totals")
                        .iter()
                        .map(|total| {
                            let employee = total["employee_id"].as_i64().unwrap_or_default();
                            let mut r = row("payroll-total", employee);
                            for (column, key) in [
                                ("employee", "employee_id"),
                                ("earning", "earning"),
                                ("deduction", "deduction"),
                                ("net", "net"),
                                ("employer", "employer"),
                            ] {
                                let raw = scalar(total, key);
                                let text = if column == "employee" {
                                    self.employee_label(employee)
                                } else {
                                    crate::web::group_decimal(&raw)
                                };
                                r = r.slot(column, Html::text(&text));
                            }
                            if view.approved && self.can_manage {
                                r = r.slot(
                                    "actions",
                                    action(
                                        "Generate payslip",
                                        "generate_payslip",
                                        "employee",
                                        &employee.to_string(),
                                    )?,
                                );
                            }
                            Ok(r)
                        })
                        .collect::<Result<_>>()?,
                    "No employee totals.",
                    "payroll-no-totals",
                )?;
                if calculation.approval_pending {
                    let request = calculation.approval_request.ok_or(Error::Internal)?;
                    view.decision = link(
                        &format!("/workflow/approvals/{request}"),
                        "Waiting for approval",
                    )?;
                }
                if let Some(decision) = &output.decision {
                    view.decision = render(&Facts {
                        id: "payroll-decision",
                        items: {
                            let title = match decision.outcome.as_str() {
                                "finished" => "Finished by",
                                "approved" => "Approved by",
                                _ => "Rejected by",
                            };
                            let mut facts = vec![fact(
                                title,
                                decision.actor_name.clone().unwrap_or_else(|| {
                                    format!("User #{}", decision.created_by_actor_id)
                                }),
                            )];
                            if !decision.reason.is_empty() {
                                facts.push(fact("Reason", decision.reason.clone()));
                            }
                            facts
                        },
                    })?;
                }
                if self.can_manage && view.approved {
                    view.report = action("Generate report PDF", "generate_report", "", "")?;
                }
            }
            view.documents =
                self.tables["documents"].render(
                    "Documents",
                    output
                        .documents
                        .iter()
                        .map(|d| {
                            Ok(row("payroll-document", d.id)
                                .slot("kind", Html::text(&d.kind))
                                .slot(
                                    "employee",
                                    Html::text(&d.employee_id.map_or_else(
                                        || "all employees".into(),
                                        |id| id.to_string(),
                                    )),
                                )
                                .slot(
                                    "download",
                                    link(
                                        &format!(
                                            "/people/payroll/documents/{}?company_id={}",
                                            d.artifact_id,
                                            self.company_id.unwrap_or_default()
                                        ),
                                        "Download PDF",
                                    )?,
                                ))
                        })
                        .collect::<Result<_>>()?,
                    "No documents generated.",
                    "payroll-no-documents",
                )?;
        }
        view.render().map_err(|_| Error::Internal)
    }
    pub(super) fn employee_label(&self, id: i64) -> String {
        self.employees
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("Employee {id}"))
    }
    fn intake_forms(&self, output: &RunOutput) -> Result<Html> {
        let mut body = Html::EMPTY;
        if self.can_time {
            body.push(&render(&bilibi_ui::Card {
                id: "pay-from-time",
                title: "Pay from attendance or shifts",
                body: self.time_form(output)?,
                ..Default::default()
            })?);
        }
        for (event, id, title) in [
            ("intake", "contribution-form", "Direct pay item"),
            (
                "intake_mapped",
                "mapped-contribution-form",
                "Leave and Claims mappings",
            ),
            (
                "intake_attendance",
                "attendance-contribution-form",
                "Attendance allowance",
            ),
        ] {
            let mut section = heading("", title, "")?;
            let mut fields = vec![
                self.field(event, "input", "source_key", "Unique contribution key")
                    .required(),
                self.field(event, "input", "employee_id", "Employee ID")
                    .kind(InputKind::Number)
                    .required(),
            ];
            if event == "intake" {
                fields.push(
                    self.select(
                        event,
                        "input",
                        "item_id",
                        "Direct pay item",
                        array(&output.run.snapshot, "items")
                            .iter()
                            .map(|item| Choice::new(text(item, "code"), scalar(item, "id")))
                            .collect(),
                    ),
                );
            } else {
                if event == "intake_mapped" {
                    fields.push(self.select(
                        event,
                        "input",
                        "source_kind",
                        "Source",
                        vec![
                            Choice::new("Leave mapping", "leave"),
                            Choice::new("Claims mapping", "claims"),
                        ],
                    ));
                }
                fields.push(
                    self.field(
                        event,
                        "input",
                        "mapping_source",
                        if event == "intake_attendance" {
                            "Attendance rule code"
                        } else {
                            "Mapped source code or ID"
                        },
                    )
                    .required(),
                );
            }
            fields.extend([
                self.field(event, "input", "on_date", "Contribution date")
                    .kind(InputKind::Date)
                    .required(),
                self.field(event, "input", "units", "Exact units")
                    .required(),
            ]);
            if event != "intake_attendance" {
                fields.push(self.select(
                    event,
                    "input",
                    "direction",
                    "Direction",
                    vec![
                        Choice::new("Earning", "earning"),
                        Choice::new("Deduction", "deduction"),
                        Choice::new("Employer contribution", "employer"),
                    ],
                ));
            }
            fields.push(
                self.field(event, "input", "evidence", "Source evidence reference")
                    .required(),
            );
            section.push(&self.form(id, event, fields, "Accept contribution")?);
            body.push(&card(&format!("{id}-section"), section)?);
        }
        Ok(body)
    }
    fn confirmation(&self) -> Result<Html> {
        let Some(pending) = &self.pending else {
            return Ok(Html::EMPTY);
        };
        let (consequence, detail, confirm, id) = match &pending.action {
            Action::Time { total, detail, .. } => (
                format!("Add {total} to run #{}?", pending.run),
                detail.clone(),
                "Add permanently",
                "payroll-time-confirm",
            ),
            Action::Calculate(review) => {
                let label=if review.requires_approval {"Send for approval"}else{"Finish run"};
                let currency=&self.output.as_ref().ok_or(Error::Invalid)?.run.currency;
                let detail=if review.scheduled.is_empty(){"You can’t change the pay amounts after this.".to_owned()}else{
                    review.scheduled.iter().map(|(code,[deduction,employer])|format!("{code} {} deducted, {} employer",bilibi_locale::money(*deduction,review.places),bilibi_locale::money(*employer,review.places))).collect::<Vec<_>>().join(" · ")
                };
                (format!("{label} with net pay of {currency} {}?", group_decimal(&review.net)),detail,label,"payroll-calculate-confirm")
            }
            Action::Lock => (format!("Run #{} will be locked permanently.", pending.run), "Its frozen setup remains available. The run cannot be changed or deleted after locking.".into(), "Lock permanently", "payroll-lock-confirm"),
        };
        render(&ConfirmDialog {
            id,
            consequence: &consequence,
            detail: &detail,
            confirm,
            working: "Working…",
            confirm_event: "confirm_action",
            cancel_event: "cancel_action",
        })
    }
}
fn fact(title: &'static str, value: String) -> Fact<'static> {
    Fact {
        title,
        id: "",
        value: Html::text(&value),
    }
}
fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn scalar(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
fn item_code(run: &crate::Run, id: i64) -> String {
    array(&run.snapshot, "items")
        .iter()
        .find(|i| i["id"].as_i64() == Some(id))
        .map(|i| text(i, "code"))
        .unwrap_or_else(|| id.to_string())
}
fn action(label: &str, event: &str, name: &str, value: &str) -> Result<Html> {
    render(&Button {
        event,
        name,
        value,
        body: Html::text(label),
        ..Button::default()
    })
}
fn link(href: &str, label: &str) -> Result<Html> {
    render(&ActionLink {
        href,
        body: Html::text(label),
        ..ActionLink::default()
    })
}

fn display_units(units: &str, minutes: Option<i64>) -> String {
    match minutes {
        Some(m) if m < 60 => format!("{m} min"),
        Some(m) if m % 60 == 0 => format!("{} h", m / 60),
        Some(m) => format!("{} h {} min", m / 60, m % 60),
        None => group_decimal(units),
    }
}
