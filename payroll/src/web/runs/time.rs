//! Select the people and the rate once. Attendance supplies every date and quantity.
use super::*;
use bilibi_ui::{Attrs, Combobox, MultiSelect};
use serde_json::json;

impl RunState {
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
            .value(draft.map_or("clock_hours", |d| d.get("basis")));
        let mut body = render(&employees)?;
        body.push(&render(&basis)?);
        body.push(&render(&pay_item)?);
        render(&Form {
            id: "time-pay",
            event: "add_time",
            body,
            actions: submit("Review pay")?,
            change: false,
            class: "",
        })
    }

    pub(super) async fn review_time(
        &mut self,
        db: &Db,
        scope: &Scope,
        company: i64,
        run: i64,
        payload: &Value,
    ) -> crate::Result<Confirmation> {
        let draft = Draft::read(payload, "time");
        let ids: Vec<_> = draft
            .get("employee_ids")
            .split(',')
            .map(|v| v.parse::<i64>().unwrap_or_default())
            .collect();
        let input = crate::time_pay::TimeInput {
            company_id: company,
            run_id: run,
            employee_ids: ids,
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
            group_decimal(&text(&plan, "amount"))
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
        let detail = format!("{who} · {} · {quantity}", text(&plan, "item"));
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
