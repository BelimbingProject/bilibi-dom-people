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
        "employee_group" | "participation" | "epf_floor" => "employee_id",
        "wage_basis" | "manual_share" => "item_id",
        _ => return Ok(value),
    };
    value[target] = json!(d.id(target).ok_or(PayrollError::ScheduleChoice)?);
    match event {
        "manual_share" => value["setting"] = json!("manual_share"),
        "participation" | "epf_floor" => {
            value["setting"] = json!(event);
            value["effective_on"] = json!(d.date("effective_on")?.to_string());
        }
        _ => {}
    }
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
        let Some(election) = &data.schedule else {
            return Ok(Html::EMPTY);
        };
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
        {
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
        }
        if !active {
            return setup::card("", body);
        }
        let mut people = data.coverage_employees.clone();
        for (id, name) in &self.employees {
            if let Ok(id) = id.parse::<i64>() {
                people.insert(id, name.clone());
            }
        }
        let label = |id: &i64| {
            people
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("Employee {id}"))
        };
        let mut overrides = Vec::new();
        for (id, key) in &election.employees {
            overrides.push(
                row("employee-group", *id)
                    .slot("name", Html::text(&label(id)))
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
        for (index, (item, code)) in election.manual_shares.iter().enumerate() {
            overrides.push(
                row("manual-share", index as i64)
                    .slot("name", Html::text(item))
                    .slot("choice", Html::text(&format!("Manual share · {code}"))),
            );
        }
        for (index, (id, on, status)) in election.participation_rows().enumerate() {
            overrides.push(
                row("participation", index as i64)
                    .slot("name", Html::text(&label(&id)))
                    .slot(
                        "choice",
                        Html::text(&format!("{} · {status} · {on}", BOOK.supplement.label)),
                    ),
            );
        }
        for (index, (id, month, basis)) in election.floor_rows().enumerate() {
            overrides.push(
                row("epf-floor", index as i64)
                    .slot("name", Html::text(&label(&id)))
                    .slot("choice", Html::text(&format!("EPF · {basis} · {month}"))),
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
            if !people.is_empty() {
                let mut picker = self.picker(
                    "employee_group",
                    "employee_id",
                    "Employee",
                    people
                        .iter()
                        .map(|(id, name)| Choice::new(name, id.to_string()))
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
                let mut picker = self.picker(
                    "participation",
                    "employee_id",
                    "Employee",
                    people
                        .iter()
                        .map(|(id, name)| Choice::new(name, id.to_string()))
                        .collect(),
                    "",
                )?;
                picker.push(&self.picker(
                    "participation",
                    "choice",
                    &BOOK.supplement.label,
                    vec![
                        Choice::new("Opted out", "opt_out"),
                        Choice::new("Another employer pays", "other_employer"),
                        Choice::new("This employer pays", "this_employer"),
                        Choice::new("Remove recorded choice", "default"),
                    ],
                    "",
                )?);
                body.push(&self.form_with_extra(
                    "payroll-participation",
                    "participation",
                    vec![
                            self.field(
                                "participation",
                                "record",
                                "effective_on",
                                "Date of choice",
                            )
                            .kind(InputKind::Date)
                            .required(),
                        ],
                    picker,
                    "Save participation",
                )?);
                let mut picker = self.picker(
                    "epf_floor",
                    "employee_id",
                    "Employee",
                    people
                        .iter()
                        .map(|(id, name)| Choice::new(name, id.to_string()))
                        .collect(),
                    "",
                )?;
                let mut choices = vec![Choice::new("Remove recorded basis", "default")];
                choices.extend(
                    crate::schedule::FLOOR_CHOICES
                        .map(|(key, choice)| Choice::new(choice.label(), key)),
                );
                picker.push(&self.picker(
                    "epf_floor",
                    "choice",
                    "EPF contribution basis",
                    choices,
                    "",
                )?);
                body.push(
                    &self.form_with_extra(
                        "payroll-epf-floor",
                        "epf_floor",
                        vec![
                            self.field(
                                "epf_floor",
                                "record",
                                "effective_on",
                                "First day of wage month",
                            )
                            .kind(InputKind::Date)
                            .required(),
                        ],
                        picker,
                        "Save EPF basis",
                    )?,
                );
            }
            let items = || {
                data.items
                    .iter()
                    .filter(|i| i.currency == BOOK.currency)
                    .map(|i| {
                        Choice::new(&i.name, i.id.to_string())
                            .detail(format!("{} · {}", i.code, i.effective_from))
                    })
                    .collect::<Vec<_>>()
            };
            let wage_items = items();
            if !wage_items.is_empty() {
                let mut picker =
                    self.picker("wage_basis", "item_id", "Pay item", wage_items, "")?;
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
                let mut picker = self.picker("manual_share", "item_id", "Pay item", items(), "")?;
                let mut schemes = vec![Choice::new("Clear scheme mapping", "default")];
                schemes.extend(
                    BOOK.bases[&BOOK.ordinary]
                        .schemes
                        .iter()
                        .map(|code| Choice::new(code, code)),
                );
                picker.push(&self.picker(
                    "manual_share",
                    "choice",
                    "Manual share scheme",
                    schemes,
                    "",
                )?);
                body.push(&self.form_with_extra(
                    "payroll-manual-share",
                    "manual_share",
                    vec![],
                    picker,
                    "Save manual share",
                )?);
            }
        }
        setup::card("", body)
    }
}
