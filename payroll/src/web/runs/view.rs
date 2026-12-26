//! Shared UI presentation for Bilimbi Payroll.Web.RunsLive.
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
    undecided: bool,
    approved: bool,
    company: Field,
    header: Html,
    runs: Html,
    facts: Html,
    contributions: Html,
    intake: Html,
    actions: Html,
    results: Html,
    totals: Html,
    digest: String,
    decision: Html,
    decision_form: Html,
    report: Html,
    documents: Html,
    confirm: Html,
    has_contributions: bool,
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
            undecided: false,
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
            header: Html::EMPTY,
            runs: Html::EMPTY,
            facts: Html::EMPTY,
            contributions: Html::EMPTY,
            intake: Html::EMPTY,
            actions: Html::EMPTY,
            results: Html::EMPTY,
            totals: Html::EMPTY,
            digest: String::new(),
            decision: Html::EMPTY,
            decision_form: Html::EMPTY,
            report: Html::EMPTY,
            documents: Html::EMPTY,
            confirm: self.confirmation()?,
            run_title: String::new(),
            has_contributions: false,
        };
        if let Some(company) = self.company_id.filter(|_| self.setup.is_some()) {
            if view.selected {
                view.header = render(&bilibi_ui::BackLink {
                    href: &format!("/people/payroll/runs?company_id={company}"),
                    id: "runs-back",
                    title: "Back to payroll runs",
                    class: "",
                })?;
            }
            view.header.push(&render(&Button {
                id: "runs-setup-link",
                href: &format!("/people/payroll/setup?company_id={company}"),
                body: Html::text("Payroll setup"),
                ..Button::default()
            })?);
        }
        if let Some(setup) = self.setup.as_ref().filter(|_| !view.selected) {
            let company = self.company_id.unwrap_or_default();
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
                "Create a run in Payroll setup.",
                "payroll-no-runs",
            )?;
        }
        if let Some(output) = &self.output {
            let run = &output.run;
            view.run_title = format!("Run #{} · {}", run.id, run.currency);
            let period = &run.snapshot["period"];
            view.has_contributions = !output.contributions.is_empty();
            view.unlocked = run.locked_at.is_none();
            view.calculated = output.calculation.is_some();
            view.undecided = output.calculation.is_some() && output.decision.is_none();
            view.approved = output
                .decision
                .as_ref()
                .is_some_and(|d| d.outcome == "approved");
            view.facts = render(&Facts {
                id: "payroll-run-facts",
                items: vec![
                    fact("Period", text(period, "code")),
                    fact("From", text(period, "starts_on")),
                    fact("To", text(period, "ends_on")),
                    fact("Pay on", text(period, "pay_on")),
                    fact("Country", run.country.clone()),
                    fact(
                        "Setup",
                        if view.unlocked { "Open" } else { "Locked" }.into(),
                    ),
                ],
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
                view.actions = action(
                    if view.unlocked {
                        "Lock setup"
                    } else {
                        "Calculate permanently"
                    },
                    if view.unlocked {
                        "prepare_lock"
                    } else {
                        "calculate"
                    },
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
                                let text = if column == "employee" {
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
                                        &format!("Payslip for {}", self.employee_label(employee)),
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
                if self.can_approve && view.undecided && !self.prepared {
                    view.decision_form = self.form(
                        "decision-form",
                        "decide",
                        vec![
                            self.select(
                                "decide",
                                "decision",
                                "outcome",
                                "Decision",
                                vec![
                                    Choice::new("Approve", "approved"),
                                    Choice::new("Reject", "rejected"),
                                ],
                            ),
                            self.field("decide", "decision", "reason", "Decision reason")
                                .required(),
                        ],
                        "Record final decision",
                    )?;
                }
                if let Some(decision) = &output.decision {
                    view.decision = render(&Facts {
                        id: "payroll-decision",
                        items: vec![fact(
                            "Decision",
                            format!(
                                "{} by actor {}: {}",
                                decision.outcome, decision.created_by_actor_id, decision.reason
                            ),
                        )],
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
            let mut fields = vec![
                self.field(event, "input", "source_key", "Unique contribution key")
                    .required(),
                self.select(
                    event,
                    "input",
                    "employee_id",
                    "Employee",
                    self.employees
                        .iter()
                        .map(|(id, name)| Choice::new(name, id.to_string()))
                        .collect(),
                )
                .prompt("Choose an employee"),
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
                            .map(|item| {
                                Choice::new(text(item, "name"), scalar(item, "id"))
                                    .detail(text(item, "code"))
                            })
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
            body.push(&render(&bilibi_ui::ExpandableCard {
                id: &format!("{id}-section"),
                title,
                body: self.form(id, event, fields, "Accept contribution")?,
                open: true,
                ..Default::default()
            })?);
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
            Action::Lock => (
                format!("Lock setup for run #{}?", pending.run),
                "You cannot unlock the setup.".into(),
                "Lock permanently",
                "payroll-lock-confirm",
            ),
            Action::Calculate => (
                format!("Calculate run #{} permanently?", pending.run),
                "Contributions and result lines cannot be changed after calculation.".into(),
                "Calculate permanently",
                "payroll-calculate-confirm",
            ),
            Action::Decide { outcome, reason } => (
                format!(
                    "{} run #{} permanently?",
                    if outcome == "approved" {
                        "Approve"
                    } else {
                        "Reject"
                    },
                    pending.run
                ),
                format!("Decision reason: {reason}"),
                if outcome == "approved" {
                    "Approve"
                } else {
                    "Reject"
                },
                "payroll-decision-confirm",
            ),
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
