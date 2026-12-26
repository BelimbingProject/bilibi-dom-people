use super::*;
use crate::schedule::BOOK;
use bilibi_ui::{Attrs, Choice, Combobox};
use serde_json::json;

pub(super) fn input(company: i64, event: &str, d: &Draft) -> crate::Result<Value> {
    let choice = match d.get("choice") {
        "" => return Err(PayrollError::ScheduleChoice),
        "default" => "",
        value => value,
    };
    let mut value = json!({"company_id":company,"choice":choice});
    let target = match event {
        "employee_group" => "employee_id",
        "wage_basis" => "item_id",
        _ => return Ok(value),
    };
    value[target] = json!(d.id(target).ok_or(PayrollError::ScheduleChoice)?);
    Ok(value)
}

fn basis_label(basis: &crate::schedule::Basis) -> String {
    if basis.schemes.is_empty() {
        "Excluded".into()
    } else {
        basis.schemes.join(", ")
    }
}

impl State {
    fn picker(
        &self,
        event: &str,
        key: &str,
        label: &str,
        choices: Vec<Choice>,
        current: &str,
    ) -> Result<Html> {
        render(
            &Combobox::new(format!("payroll-{event}-{key}"), format!("record[{key}]"))
                .label(label)
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                })
                .options(choices)
                .value(self.value(event, key, current)),
        )
    }
    pub(super) fn statutory(&self, data: &Setup) -> Result<Html> {
        let election = &data.schedule;
        let active = !election.profile.is_empty();
        if !active && !BOOK.available(&data.country, &data.currencies) {
            return Ok(Html::EMPTY);
        }
        let mut body = setup::heading(
            "payroll-schedule",
            &BOOK.title,
            if active {
                "Choose exceptions before creating a monthly run."
            } else {
                ""
            },
        )?;
        let profiles = |default: &str| {
            let mut options = vec![Choice::new(default, "default")];
            options.extend(
                BOOK.profiles
                    .iter()
                    .map(|(id, p)| Choice::new(&p.label, id)),
            );
            options
        };
        if self.can_manage {
            let picker = self.picker(
                "schedule",
                "choice",
                "Company default",
                profiles("Enter contributions manually"),
                if active { &election.profile } else { "default" },
            )?;
            body.push(&self.form_with_extra(
                "payroll-coverage",
                "schedule",
                vec![],
                picker,
                "Save default",
            )?);
        } else {
            body.push(&Html::text(
                BOOK.profiles
                    .get(&election.profile)
                    .map_or("Manual contributions", |p| p.label.as_str()),
            ));
        }
        if !active {
            return setup::card("", body);
        }
        let mut overrides = Vec::new();
        for (id, key) in &election.employees {
            overrides.push(
                row("employee-group", *id)
                    .slot("name", Html::text(&self.employee_label(*id)))
                    .slot("choice", Html::text(&BOOK.profiles[key].label)),
            );
        }
        for (id, key) in &election.items {
            overrides.push(
                row("wage-basis", -*id)
                    .slot("name", Html::text(&setup::item_name(&data.items, *id)))
                    .slot("choice", Html::text(&basis_label(&BOOK.bases[key]))),
            );
        }
        if !overrides.is_empty() {
            body.push(&self.tables["exceptions"].render(
                "Exceptions",
                overrides,
                "",
                "payroll-no-exceptions",
            )?);
        }
        if self.can_manage {
            if !self.employees.is_empty() {
                let mut picker = self.picker(
                    "employee_group",
                    "employee_id",
                    "Employee",
                    self.employees
                        .iter()
                        .map(|(id, name)| Choice::new(name, id))
                        .collect(),
                    "",
                )?;
                picker.push(&self.picker(
                    "employee_group",
                    "choice",
                    "Contribution group",
                    profiles("Use company default"),
                    "",
                )?);
                body.push(&self.form_with_extra(
                    "payroll-person-group",
                    "employee_group",
                    vec![],
                    picker,
                    "Save employee group",
                )?);
            }
            let items: Vec<_> = data
                .items
                .iter()
                .filter(|i| i.currency == BOOK.currency)
                .map(|i| {
                    Choice::new(&i.name, i.id.to_string())
                        .detail(format!("{} · {}", i.code, i.effective_from))
                })
                .collect();
            if !items.is_empty() {
                let mut picker = self.picker("wage_basis", "item_id", "Pay item", items, "")?;
                picker.push(
                    &self.picker(
                        "wage_basis",
                        "choice",
                        "Wage basis",
                        BOOK.bases
                            .iter()
                            .map(|(key, b)| {
                                Choice::new(
                                    &b.label,
                                    if key == &BOOK.ordinary {
                                        "default"
                                    } else {
                                        key
                                    },
                                )
                                .detail(basis_label(b))
                            })
                            .collect(),
                        "",
                    )?,
                );
                body.push(&self.form_with_extra(
                    "payroll-item-basis",
                    "wage_basis",
                    vec![],
                    picker,
                    "Save wage basis",
                )?);
            }
        }
        setup::card("", body)
    }
}
