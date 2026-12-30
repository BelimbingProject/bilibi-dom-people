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
    approved: bool,
    company: bilibi_ui::Combobox,
    chooser: Html,
    runs: Html,
    facts: Html,
    contributions: Html,
    intake: Html,
    actions: Html,
    results: Html,
    totals: Html,
    net: String,
    missing: String,
    epf: Html,
    has_lines: bool,
    has_shares: bool,
    decision: Html,
    report: Html,
    documents: Html,
    confirm: Html,
    header_actions: Html,
}
impl RunState {
    pub(super) fn render(&self) -> Result<String> {
        let mut view = View {
            flash: self.flash.map(),
            has_companies: !self.companies.is_empty(),
            available: self.runs.is_some(),
            selected: self.output.is_some(),
            read_only: !self.can_manage,
            unlocked: false,
            calculated: false,
            approved: false,
            company: bilibi_ui::Combobox::new("runs-company-id", "company_id")
                .label("Company")
                .attrs(bilibi_ui::Attrs {
                    required: true,
                    ..Default::default()
                })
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
            net: String::new(),
            missing: String::new(),
            epf: Html::EMPTY,
            has_lines: false,
            has_shares: false,
            decision: Html::EMPTY,
            report: Html::EMPTY,
            documents: Html::EMPTY,
            confirm: self.confirmation()?,
            header_actions: Html::EMPTY,
        };
        if let Some(runs) = &self.runs {
            let company = self.company_id.unwrap_or_default();
            view.header_actions = render(&Button {
                id: "runs-setup-link",
                href: &format!("/people/payroll/setup?company_id={company}"),
                body: Html::text("Payroll setup"),
                ..Button::default()
            })?;
            let select = bilibi_ui::Combobox::new("runs-run-id", "run_id")
                .label("Run")
                .attrs(bilibi_ui::Attrs {
                    required: true,
                    ..Default::default()
                })
                .value(self.run_id.map_or_else(String::new, |id| id.to_string()))
                .options(
                    runs.iter()
                        .map(|r| {
                            Choice::new(
                                format!(
                                    "#{} · {} · {}",
                                    r.id,
                                    text(&r.snapshot["period"], "code"),
                                    r.currency
                                ),
                                r.id.to_string(),
                            )
                        })
                        .collect(),
                );

            view.chooser = render(&Form {
                id: "runs-chooser",
                event: "select_run",
                body: render(&select)?,
                actions: Html::EMPTY,
                change: true,
                class: "",
            })?;
            view.runs = self.tables["runs"].render(
                "Runs",
                runs.iter()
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
            let period = &run.snapshot["period"];
            view.unlocked = run.locked_at.is_none();
            view.calculated = output.calculation.is_some();
            view.approved = output
                .decision
                .as_ref()
                .is_some_and(|d| matches!(d.outcome.as_str(), "approved" | "finished"));
            let mut facts = vec![
                fact("From", date_label(&text(period, "starts_on"))),
                fact("To", date_label(&text(period, "ends_on"))),
                fact("Pay on", date_label(&text(period, "pay_on"))),
                fact("Country", run.country.clone()),
                fact("Locked", if view.unlocked { "No" } else { "Yes" }.into()),
            ];
            if let Some(schedule) = run.snapshot.get("schedule") {
                facts.push(fact("Monthly contributions", text(schedule, "title")));
            }
            view.facts = render(&Facts {
                id: "payroll-run-facts",
                items: facts,
            })?;
            let pay = output.pay().ok_or(Error::Internal)?;
            let lines = array(pay, "lines");
            let amounts: std::collections::BTreeMap<_, _> = lines
                .iter()
                .filter_map(|line| Some((line["id"].as_i64()?, line)))
                .collect();
            view.has_lines = !output.contributions.is_empty();
            let missing = output.missing_pay(&self.employees);
            if !missing.is_empty() {
                let names = missing
                    .iter()
                    .map(|(_, name)| *name)
                    .collect::<Vec<_>>()
                    .join(", ");
                view.missing = if missing.len() == 1 {
                    format!("{names} has no pay in this run.")
                } else {
                    format!(
                        "{} working employees have no pay in this run: {names}.",
                        missing.len()
                    )
                };
            }
            if let Some(preview) = &output.preview {
                for (&id, &(wages, minimum)) in &preview.floors.questions {
                    let selected = match preview.floors.answers.get(&id) {
                        Some(crate::schedule::FloorChoice::Monthly) => "monthly",
                        Some(crate::schedule::FloorChoice::Actual) => "actual",
                        None => "",
                    };
                    let employee = self.employee_label(id);
                    if self.can_manage {
                        let options = vec![
                            Choice::new(
                                format!(
                                    "Monthly minimum · {}",
                                    bilibi_locale::money(minimum, minimum.scale())
                                ),
                                "monthly",
                            ),
                            Choice::new(
                                format!(
                                    "Eligible wages · {}",
                                    bilibi_locale::money(wages, minimum.scale())
                                ),
                                "actual",
                            ),
                        ];
                        let group = bilibi_ui::RadioGroup::in_form("epf", &id.to_string(), options)
                            .label(format!("EPF wages for {employee}"))
                            .value(selected);
                        view.epf.push(&render(&Form {
                            id: &format!("epf-{id}"),
                            event: "choose_epf",
                            body: render(&group)?,
                            actions: Html::EMPTY,
                            change: true,
                            class: "",
                        })?);
                    } else {
                        view.epf
                            .push(&Html::text(&format!("EPF wages needed for {employee}. ")));
                    }
                }
            }
            view.contributions = self.tables["contributions"].render(
                "Pay lines",
                output
                    .contributions
                    .iter()
                    .map(|c| {
                        let line = amounts.get(&c.id).copied().unwrap_or(&Value::Null);
                        row("payroll-contribution", c.id)
                            .slot("rate", Html::text(&quantity(&scalar(line, "rate"))))
                            .slot(
                                "amount",
                                Html::text(&bilibi_locale::grouped_decimal(&scalar(
                                    line, "amount",
                                ))),
                            )
                            .slot("key", Html::text(&c.source_key))
                            .slot("employee", Html::text(&self.employee_label(c.employee_id)))
                            .slot("item", Html::text(&item_code(run, c.item_id)))
                            .slot("date", Html::text(&date_label(&c.on_date)))
                            .slot("direction", Html::text(direction(&c.direction)))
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
                "Add a pay line below.",
                "no-contributions",
            )?;
            if self.can_manage && !view.calculated {
                view.intake = self.intake_forms(output)?;
                if view.unlocked {
                    view.actions = action("Lock setup", "prepare_lock", "", "")?;
                }
            }
            if let Some(policy) = self
                .policy
                .filter(|_| output.preview.as_ref().is_none_or(|p| p.floors.complete()))
            {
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
            if view.has_lines {
                if output.preview.as_ref().is_none_or(|p| p.floors.complete()) {
                    let net =
                        crate::calculation::net_pay(&pay["totals"]).map_err(|_| Error::Internal)?;
                    view.net = format!(
                        "Net pay · {} {}",
                        run.currency,
                        bilibi_locale::grouped_decimal(&net)
                    );
                }
                let shares = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| {
                        line["statutory_code"].is_string()
                            && !output.pending_epf(line["employee_id"].as_i64().unwrap_or_default())
                    })
                    .map(|(i, line)| {
                        row("payroll-result-line", i as i64)
                            .slot(
                                "employee",
                                Html::text(&self.employee_label(
                                    line["employee_id"].as_i64().unwrap_or_default(),
                                )),
                            )
                            .slot("item", Html::text(&text(line, "statutory_code")))
                            .slot("direction", Html::text(direction(&text(line, "direction"))))
                            .slot(
                                "wages",
                                Html::text(&bilibi_locale::grouped_decimal(&text(line, "wages"))),
                            )
                            .slot(
                                "amount",
                                Html::text(&bilibi_locale::grouped_decimal(&text(line, "amount"))),
                            )
                    })
                    .collect::<Vec<_>>();
                view.has_shares = !shares.is_empty();
                if view.has_shares {
                    view.results = self.tables["results"].render(
                        "Statutory contributions",
                        shares,
                        "",
                        "payroll-no-results",
                    )?;
                }
                view.totals = self.tables["totals"].render(
                    "Employee totals",
                    array(pay, "totals")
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
                                } else if column != "earning" && output.pending_epf(employee) {
                                    if column == "net" {
                                        "Choose EPF wages".into()
                                    } else {
                                        "—".into()
                                    }
                                } else {
                                    bilibi_locale::grouped_decimal(&raw)
                                };
                                r = r.slot(column, Html::text(&text));
                            }
                            if view.approved && self.can_manage {
                                r.actions = action(
                                    "Generate payslip",
                                    "generate_payslip",
                                    "employee",
                                    &employee.to_string(),
                                )?;
                            }
                            Ok(r)
                        })
                        .collect::<Result<_>>()?,
                    "No employee totals.",
                    "payroll-no-totals",
                )?;
            }
            if let Some(calculation) = &output.calculation {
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
            view.documents = self.tables["documents"].render(
                "Documents",
                output
                    .documents
                    .iter()
                    .map(|d| {
                        Ok(row("payroll-document", d.id)
                            .slot(
                                "kind",
                                Html::text(if d.kind == "payslip" {
                                    "Payslip"
                                } else {
                                    "Report"
                                }),
                            )
                            .slot(
                                "employee",
                                Html::text(&d.employee_id.map_or_else(
                                    || "All employees".into(),
                                    |id| self.employee_label(id),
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
                self.field(event, "input", "source_key", "Pay line reference")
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
                ),
            ];
            if event == "intake" {
                fields.push(
                    self.select(
                        event,
                        "input",
                        "item_id",
                        "Pay item",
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
                self.field(event, "input", "units", "Units").required(),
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
                self.field(event, "input", "evidence", "Source document")
                    .required(),
            );
            let form = self.form(id, event, fields, "Add pay line")?;
            body.push(&render(&bilibi_ui::ExpandableCard {
                id: &format!("{id}-section"),
                title,
                body: form,
                open: event == "intake" || self.drafts.contains_key(event),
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
            Action::Calculate(review) => {
                let label = if review.requires_approval {
                    "Send for approval"
                } else {
                    "Finish run"
                };
                let currency = &self.output.as_ref().ok_or(Error::Invalid)?.run.currency;
                (
                    format!(
                        "{label} with net pay of {currency} {}?",
                        bilibi_locale::grouped_decimal(&review.net)
                    ),
                    "You can’t change the pay amounts after this.".into(),
                    label,
                    "payroll-calculate-confirm",
                )
            }
            Action::Lock => (
                format!("Lock the setup for run #{} permanently?", pending.run),
                "You can still add pay lines until you finish the run.".into(),
                "Lock setup",
                "payroll-lock-confirm",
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
        .map(|i| text(i, "name"))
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

pub(super) fn date_label(raw: &str) -> String {
    raw.parse().map_or_else(
        |_| raw.to_owned(),
        |date| bilibi_datetime::DisplayContext::anonymous().render_date(date),
    )
}

fn quantity(raw: &str) -> String {
    Decimal::from_str_exact(raw).map_or_else(
        |_| bilibi_locale::grouped_decimal(raw),
        |d| bilibi_locale::grouped_decimal(&d.normalize().to_string()),
    )
}

fn direction(value: &str) -> &str {
    match value {
        "earning" => "Earning",
        "deduction" => "Deduction",
        "employer" => "Employer",
        other => other,
    }
}

pub(super) fn display_units(units: &str, minutes: Option<i64>) -> String {
    match minutes {
        Some(m) if m < 60 => format!("{m} min"),
        Some(m) if m % 60 == 0 => format!("{} h", m / 60),
        Some(m) => format!("{} h {} min", m / 60, m % 60),
        None => quantity(units),
    }
}
