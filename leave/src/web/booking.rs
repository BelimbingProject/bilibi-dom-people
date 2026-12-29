//! Both booking doors use this form and the same read-only date preview.
use super::{render, render_date, submit, text};
use crate::{Balance, Date, Decimal, Leave, LeaveError, LeaveType, NewRequest, Scope};
use bilibi_database::{Db, Result};
use bilibi_ui::{choices, params, Choice, Combobox, Field, Html, InputKind};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct Draft {
    values: HashMap<String, String>,
    key: String,
    pub preview: String,
}
impl Default for Draft {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            key: uuid::Uuid::new_v4().to_string(),
            preview: String::new(),
        }
    }
}
impl Draft {
    pub fn read(&mut self, payload: &Value) {
        self.values = [
            "employee_id",
            "leave_type_id",
            "starts_on",
            "ends_on",
            "day_part",
            "hours",
            "reason",
        ]
        .into_iter()
        .map(|k| (k.into(), text(payload, &format!("request[{k}]"))))
        .collect();
    }
    fn value(&self, key: &str) -> &str {
        self.values
            .get(key)
            .map(String::as_str)
            .unwrap_or_default()
            .trim()
    }
    pub fn employee(&self) -> Option<i64> {
        params::positive_id(Some(self.value("employee_id")))
    }
    pub fn start(&self) -> Option<Date> {
        self.value("starts_on").parse().ok()
    }
    fn input(&self, types: &[LeaveType]) -> crate::Result<NewRequest> {
        let id = params::positive_id(Some(self.value("leave_type_id")))
            .ok_or(LeaveError::InvalidRequest)?;
        let kind = types
            .iter()
            .find(|t| t.id == id && t.status == "active")
            .ok_or(LeaveError::LeaveTypeUnavailable)?;
        let mut new = NewRequest::new(
            id,
            self.start().ok_or(LeaveError::InvalidRequest)?,
            &self.key,
        );
        if !self.value("ends_on").is_empty() {
            new.ends_on = self
                .value("ends_on")
                .parse()
                .map_err(|_| LeaveError::InvalidRequest)?;
        }
        if kind.unit == "hour" {
            new.day_part = "hours".into();
            new.hours = self.value("hours").parse().ok();
        } else if !self.value("day_part").is_empty() {
            new.day_part = self.value("day_part").into();
        }
        new.reason = Some(self.value("reason").into());
        crate::requests::normalize(&new)
    }
    pub fn payload(&self, company: i64, types: &[LeaveType]) -> crate::Result<Value> {
        let input = self.input(types)?;
        Ok(
            json!({"company_id":company,"leave_type_id":input.leave_type_id,
            "starts_on":input.starts_on.to_string(),"ends_on":input.ends_on.to_string(),
            "day_part":input.day_part,"hours":input.hours.map(|h|h.to_string()).unwrap_or_default(),
            "reason":input.reason.unwrap_or_default(),"request_key":input.request_key}),
        )
    }
    pub async fn preview(
        &mut self,
        leave: &Leave,
        db: &Db,
        scope: &Scope,
        company: i64,
        balances: &[Balance],
    ) -> Result<()> {
        self.preview.clear();
        if self.start().is_none() || self.value("leave_type_id").is_empty() {
            return Ok(());
        }
        let types: Vec<_> = balances.iter().map(|b| b.leave_type.clone()).collect();
        let Ok(new) = self.input(&types) else {
            self.preview = if self.value("ends_on") < self.value("starts_on")
                && !self.value("ends_on").is_empty()
            {
                "Choose an end date on or after the start date."
            } else if types
                .iter()
                .any(|t| t.id.to_string() == self.value("leave_type_id") && t.unit == "hour")
            {
                "Enter up to 24 hours for one date."
            } else {
                "Choose one date for a half day."
            }
            .into();
            return Ok(());
        };
        let Some(balance) = balances
            .iter()
            .find(|b| b.leave_type.id == new.leave_type_id)
        else {
            return Ok(());
        };
        let sql = db.get().await?;
        let result = async {
            let target = leave.current_company(&**sql, scope, company).await?;
            let rules = leave.read_rules(&**sql, scope, &target).await?;
            let year = rules.leave_year(new.starts_on);
            if rules.leave_year(new.ends_on) != year {
                let (_, last) = rules.year_range(year)?;
                return crate::Result::Ok(format!(
                    "Book through {} and from {} separately.",
                    render_date(last),
                    render_date(last.tomorrow().map_err(|_| LeaveError::InvalidYear)?)
                ));
            }
            let settings = leave.read_request_rules(&**sql, scope, &target).await?;
            let days = leave
                .count_days(&**sql, scope, company, &settings, &new)
                .await?;
            let cost: Decimal = days.iter().map(|d| d.quantity).sum();
            let skipped =
                new.ends_on.duration_since(new.starts_on).as_secs() / 86400 + 1 - days.len() as i64;
            let unit = &balance.leave_type.unit;
            let mut parts = vec![amount(cost, unit)];
            if skipped > 0 {
                parts.push(format!(
                    "{} excluded",
                    amount(Decimal::from(skipped), "non-working day")
                ));
            }
            if balance.leave_type.balance_required {
                let left = balance.available - cost;
                parts.push(if left < Decimal::ZERO {
                    format!("{} short", amount(-left, unit))
                } else {
                    format!("{} left", amount(left, unit))
                });
            }
            Ok(parts.join(" · "))
        }
        .await;
        self.preview = match result {
            Ok(line) => line,
            Err(LeaveError::Failed(e)) => return Err(e),
            Err(e) => super::my::self_refusal(&e),
        };
        Ok(())
    }
    pub fn render(
        &self,
        types: &[LeaveType],
        employees: Option<&[Choice]>,
        label: &str,
    ) -> Result<Html> {
        let options: Vec<_> = types
            .iter()
            .filter(|t| t.status == "active")
            .map(|t| Choice::new(format!("{} ({})", t.name, t.code), t.id.to_string()))
            .collect();
        if options.is_empty() {
            return Ok(Html::EMPTY);
        }
        let selected = if self.values.is_empty() && options.len() == 1 {
            &options[0].value
        } else {
            self.value("leave_type_id")
        };
        let hourly = types
            .iter()
            .any(|t| t.id.to_string() == selected && t.unit == "hour");
        let field = |key: &str, label: &str| {
            Field::in_form("request", key)
                .label(label)
                .value(self.value(key))
                .wrapper_class("mb-0")
        };
        let mut fields = Vec::new();
        if hourly {
            fields.push(
                field("hours", "Hours")
                    .required()
                    .attr("inputmode", "decimal"),
            );
        } else {
            fields.push(
                field("day_part", "Duration")
                    .kind(InputKind::Select)
                    .options(choices(&[
                        ("Full days", "full"),
                        ("Morning", "am"),
                        ("Afternoon", "pm"),
                    ])),
            );
        }
        fields.push(field("starts_on", "From").kind(InputKind::Date).required());
        fields.push(field("ends_on", "To").kind(InputKind::Date));
        fields.push(field("reason", "Reason").attr("maxlength", "500"));
        render(&Booking {
            event: if employees.is_some() {
                "preview_team"
            } else {
                "preview_request"
            },
            save: if employees.is_some() {
                "book_team"
            } else {
                "submit_request"
            },
            employee: employees.map(|list| {
                Combobox::new("leave-employee", "request[employee_id]")
                    .label("Employee")
                    .value(self.value("employee_id"))
                    .options(list.to_vec())
            }),
            kind: Combobox::new("leave-kind", "request[leave_type_id]")
                .label("Leave type")
                .wrapper_class("mb-0")
                .value(selected)
                .options(options),
            fields,
            preview: &self.preview,
            actions: submit(label)?,
        })
    }
}
pub(super) fn amount(value: Decimal, unit: &str) -> String {
    format!(
        "{} {unit}{}",
        value.normalize(),
        if value.abs() == Decimal::ONE { "" } else { "s" }
    )
}
#[derive(askama::Template)]
#[template(path = "booking.html")]
struct Booking<'a> {
    event: &'a str,
    save: &'a str,
    employee: Option<Combobox>,
    kind: Combobox,
    fields: Vec<Field>,
    preview: &'a str,
    actions: Html,
}
