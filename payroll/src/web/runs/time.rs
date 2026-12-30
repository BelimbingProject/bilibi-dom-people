//! Select the people and the rate once. Attendance supplies every date and quantity.
use super::*;
use crate::time_pay::{sources, AlternateDay};
use bilibi_ui::{ActionLink, Alert, Attrs, Combobox, MultiSelect};
use serde_json::json;

fn employee_ids(draft: &Draft) -> Vec<i64> {
    draft
        .get("employee_ids")
        .split(',')
        .filter(|id| !id.is_empty())
        .map(|id| id.parse().unwrap_or_default())
        .collect()
}

// Separate names prevent a change of default from reversing old exceptions.
// A month's choices for a team can exceed the short text limit on Draft.
fn alternate_field(draft: &Draft) -> &'static str {
    if draft.get("basis").starts_with("clock_") {
        "shifts"
    } else {
        "punches"
    }
}

pub(super) fn draft(payload: &Value) -> Draft {
    let mut draft = Draft::read(payload, "time");
    let field = alternate_field(&draft);
    let key = format!("time[{field}][]");
    if let Some(values) = payload[key.as_str()].as_array() {
        draft.values.insert(
            field.into(),
            values
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    draft
}

fn exceptions(draft: &Draft) -> impl Iterator<Item = &str> {
    draft
        .get(alternate_field(draft))
        .split(',')
        .filter(|s| !s.is_empty())
}

/// Where the page's address keeps each time choice.
const KEPT: [(&str, &str); 3] = [
    ("time_employees", "employee_ids"),
    ("time_basis", "basis"),
    ("time_item", "item_id"),
];

impl RunState {
    pub(super) fn restore_time(&mut self, query: &HashMap<String, String>) {
        if !query.contains_key("time_employees") {
            return;
        }
        let mut draft = Draft::default();
        for (param, field) in KEPT {
            if let Some(value) = query.get(param) {
                draft.values.insert(field.into(), value.clone());
            }
        }
        self.drafts.insert("add_time".into(), draft);
    }

    pub(super) fn time_query(&self, query: &mut HashMap<String, String>) {
        let Some(draft) = self.drafts.get("add_time") else {
            return;
        };
        if draft.get("employee_ids").is_empty() {
            return;
        }
        for (param, field) in KEPT {
            let value = draft.get(field);
            if !value.is_empty() {
                query.insert(param.into(), value.into());
            }
        }
    }

    /// The refusal beside the form, with the day to correct.
    fn punch_alert(&self) -> Result<Html> {
        let (Some(fix), Some(company)) = (&self.punch_fix, self.company_id) else {
            return Ok(Html::EMPTY);
        };
        let mut body = Html::text(&fix.message);
        body.push(&Html::text(" "));
        if self.can_correct {
            let href = bilibi_ui::params::address(
                bilibi_people_attendance::PUNCHES_PATH,
                &HashMap::from([
                    ("company_id".into(), company.to_string()),
                    ("employee_id".into(), fix.employee_id.to_string()),
                    ("date".into(), fix.date.clone()),
                    (
                        "return_to".into(),
                        bilibi_ui::params::address(RUNS_PATH, &self.address()),
                    ),
                ]),
            );
            body.push(&render(&ActionLink {
                href: &href,
                body: Html::text("Open punches"),
                ..ActionLink::default()
            })?);
        } else {
            body.push(&Html::text(
                "Ask your administrator for permission to correct punches.",
            ));
        }
        render(&Alert {
            id: "payroll-punch-fix",
            kind: StatusKind::Error,
            body,
            ..Alert::default()
        })
    }

    pub(super) async fn day_options(&self, db: &Db, scope: &Scope) -> crate::Result<Html> {
        let (Some(draft), Some(company), Some(output)) = (
            self.drafts.get("add_time"),
            self.company_id,
            self.output.as_ref(),
        ) else {
            return Ok(Html::EMPTY);
        };
        let ids = employee_ids(draft);
        if ids.is_empty() || draft.get("basis").is_empty() {
            return Ok(Html::EMPTY);
        }
        if ids.len() > 100 || ids.iter().any(|id| !self.employees.contains_key(id)) {
            return Err(PayrollError::Time("Choose 1 to 100 employees.".into()));
        }
        let (source, alternate, hourly) = sources(draft.get("basis"))?;
        let c = db.get().await.map_err(Error::from)?;
        let payroll = &self.core.payroll;
        let alternatives = payroll
            .time_days(&**c, scope, company, &output.run, &ids, alternate)
            .await?;
        if alternatives.is_empty() {
            return Ok(Html::EMPTY);
        }
        let defaults: std::collections::BTreeMap<_, _> = payroll
            .time_days(&**c, scope, company, &output.run, &ids, source)
            .await?
            .into_iter()
            .map(|day| ((day.employee_id, day.on_date), day.minutes))
            .collect();
        let name = alternate_field(draft);
        let (label, from, to) = if matches!(source, bilibi_people_attendance::TimeSource::Clock) {
            ("Use published shifts instead", "Punches", "Shift")
        } else {
            ("Use punches instead", "Shift", "Punches")
        };
        let duration = |minutes: Option<i32>| match minutes {
            Some(n) if !hourly || n > 0 => view::display_units("", Some(i64::from(n))),
            _ => "Needs review".into(),
        };
        let options = alternatives
            .into_iter()
            .map(|day| {
                let employee = day.employee_id;
                let date = &day.on_date;
                let mut title = view::date_label(date);
                if ids.len() > 1 {
                    title.push_str(&format!(" · {}", self.employee_label(employee)));
                }
                let default = defaults
                    .get(&(employee, date.clone()))
                    .map_or_else(|| "None".into(), |m| duration(*m));
                Choice::new(title, format!("{employee}:{date}"))
                    .detail(format!("{from} {default} · {to} {}", duration(day.minutes)))
            })
            .collect();
        let choices = MultiSelect::new(format!("time-{name}"), format!("time[{name}][]"))
            .label(label)
            .placeholder("Choose dates")
            .detail_below()
            .wrap_chips()
            .options(options)
            .values(exceptions(draft).map(String::from).collect());
        Ok(render(&choices)?)
    }

    pub(super) fn time_form(&self, output: &RunOutput) -> Result<Html> {
        if !self.can_time {
            return Ok(Html::EMPTY);
        }
        let draft = self.drafts.get("add_time");
        let values = draft.map_or("", |d| d.get("employee_ids"));
        let employees = MultiSelect::new("time-employees", "time[employee_ids][]")
            .label("Employees")
            .placeholder("Choose employees")
            .options(
                self.employees
                    .iter()
                    .map(|(id, name)| Choice::new(name, id.to_string()))
                    .collect(),
            )
            .values(
                values
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
            )
            .wrap_chips();
        let items = output.run.snapshot["items"]
            .as_array()
            .ok_or(Error::Internal)?;
        let item = draft.and_then(|d| d.id("item_id")).or_else(|| {
            if let [only] = items.as_slice() {
                only["id"].as_i64()
            } else {
                None
            }
        });
        let pay_item = Combobox::new("time-item", "time[item_id]")
            .label("Pay item")
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            })
            .options(
                items
                    .iter()
                    .map(|i| {
                        Choice::new(text(i, "name"), i["id"].to_string()).detail(text(i, "code"))
                    })
                    .collect(),
            )
            .value(item.map(|id| id.to_string()).unwrap_or_default());
        let basis = Combobox::new("time-basis", "time[basis]")
            .label("Pay for")
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            })
            .options(vec![
                Choice::new("Clocked hours", "clock_hours"),
                Choice::new("Clocked days", "clock_days"),
                Choice::new("Published shifts by hour", "roster_hours"),
                Choice::new("Published shifts by day", "roster_days"),
            ])
            .value(draft.map_or("", |d| d.get("basis")));
        let mut fields = render(&employees)?;
        fields.push(&render(&basis)?);
        fields.push(&render(&pay_item)?);
        let mut body = render(&RunFields { fields })?;
        body.push(&self.time_options);
        body.push(&self.punch_alert()?);
        Form {
            id: "time-pay",
            event: "time_choices",
            body,
            actions: submit("Review pay")?,
            change: true,
            class: "",
        }
        .submit_event("add_time")
        .map_err(|_| Error::Internal)
    }

    pub(super) async fn review_time(
        &mut self,
        db: &Db,
        scope: &Scope,
        company: i64,
        run: i64,
        payload: &Value,
    ) -> crate::Result<Confirmation> {
        let draft = draft(payload);
        let ids = employee_ids(&draft);
        let alternate_days = exceptions(&draft)
            .map(|key| {
                let (id, date) = key.split_once(':').unwrap_or_default();
                AlternateDay {
                    employee_id: id.parse().unwrap_or_default(),
                    date: date.to_owned(),
                }
            })
            .collect();
        let input = crate::time_pay::TimeInput {
            company_id: company,
            run_id: run,
            employee_ids: ids,
            alternate_days,
            item_id: draft.id("item_id").unwrap_or_default(),
            basis: draft.get("basis").to_owned(),
            expected: None,
        };
        self.drafts.insert("add_time".into(), draft);
        let c = db.get().await.map_err(Error::from)?;
        let plan = self
            .core
            .payroll
            .time_plan(&**c, scope, &input)
            .await?
            .preview;
        let count = plan["days"].as_u64().ok_or(Error::Internal)?;
        if count == 0 {
            return Err(PayrollError::Time(
                "This time is already in the run.".into(),
            ));
        }
        let mut value = json!(input);
        value["expected"] = plan["expected"].clone();
        let total = format!(
            "{} {}",
            text(&plan, "currency"),
            bilibi_locale::grouped_decimal(&text(&plan, "amount"))
        );
        let lines = plan["lines"].as_array().ok_or(Error::Internal)?;
        let people: std::collections::BTreeSet<_> = lines
            .iter()
            .filter_map(|line| line["employee_id"].as_i64())
            .collect();
        let who = if people.len() == 1 {
            self.employee_label(*people.first().ok_or(Error::Internal)?)
        } else {
            format!("{} employees", people.len())
        };
        let quantity = if input.basis.ends_with("_hours") {
            let minutes: u64 = lines
                .iter()
                .filter_map(|line| line["minutes"].as_u64())
                .sum();
            format!("{} h {} min", minutes / 60, minutes % 60)
        } else if count == 1 {
            "1 day".into()
        } else {
            format!("{count} days")
        };
        let shifts = lines
            .iter()
            .filter(|line| line["source"] == "roster")
            .count();
        let punches = lines.len() - shifts;
        let origin = match (punches, shifts) {
            (0, _) => "Published shifts".into(),
            (_, 0) => "Punches".into(),
            _ => format!("Days from punches {punches} · Days from shifts {shifts}"),
        };
        let detail = format!("{who} · {} · {quantity} · {origin}", text(&plan, "item"));
        Ok(Confirmation {
            company,
            run,
            action: Action::Time {
                value,
                total,
                detail,
            },
        })
    }
}
