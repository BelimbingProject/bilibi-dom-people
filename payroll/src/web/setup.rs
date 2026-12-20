//! Bilimbi Payroll.Web.SetupLive, including the mappings focus variant.
use super::*;
use askama::Template;
use bilibi_ui::{ActionLink, Card, ConfirmDialog, ErrorSummary, Fact, Facts, SectionHeading};
use jiff::civil::Date;
use serde_json::Value;
#[derive(Template)]
#[template(path = "setup.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    available: bool,
    company: Field,
    withheld: bool,
    policy: Html,
    classifications: Html,
    items: Html,
    periods: Html,
    mappings: Html,
    rates: Html,
    runs: Html,
    confirm: Html,
    mappings_focus: bool,
}
#[derive(Template)]
#[template(path = "form_fields.html")]
struct FormFields {
    fields: Vec<Field>,
    extra: Html,
}
fn version_body(company: i64, code: &str, name: &str, from: Date, to: Option<Date>) -> Value {
    let mut value = serde_json::json!({
        "company_id": company,
        "code": code,
        "name": name,
        "effective_from": from.to_string(),
    });
    if let Some(to) = to {
        value["effective_to"] = serde_json::json!(to.to_string());
    }
    value
}
impl State {
    pub(super) async fn write(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        event: &str,
    ) -> crate::Result<()> {
        let (contract, value) = {
            let d = &self.drafts[event];
            match event {
                "save_settings" => (
                    "people.payroll.settings.replace",
                    serde_json::json!({
                        "company_id": company,
                        "country": d.get("country"),
                        "currencies": d
                            .get("currencies")
                            .split([',', ' '])
                            .filter(|part| !part.is_empty())
                            .collect::<Vec<_>>(),
                    }),
                ),
                "create_classification" => (
                    "people.payroll.classification.create",
                    version_body(
                        company,
                        d.get("code"),
                        d.get("name"),
                        d.date("effective_from")?,
                        d.until()?,
                    ),
                ),
                "create_item" => {
                    let _: rust_decimal::Decimal = d
                        .get("amount")
                        .parse()
                        .map_err(|_| PayrollError::InvalidItem)?;
                    let classification_id =
                        d.id("classification_id").ok_or(PayrollError::InvalidItem)?;
                    let mut value = version_body(
                        company,
                        d.get("code"),
                        d.get("name"),
                        d.date("effective_from")?,
                        d.until()?,
                    );
                    value["classification_id"] = serde_json::json!(classification_id);
                    value["currency"] = serde_json::json!(d.get("currency"));
                    value["amount"] = serde_json::json!(d.get("amount"));
                    ("people.payroll.item.create", value)
                }
                "create_employee_rate" => {
                    let employee_id = d.id("employee_id").ok_or(PayrollError::EmployeeNotFound)?;
                    let item_id = d.id("item_id").ok_or(PayrollError::InvalidItem)?;
                    let rate: rust_decimal::Decimal = d
                        .get("rate")
                        .parse()
                        .map_err(|_| PayrollError::InvalidItem)?;
                    let mut value = serde_json::json!({
                        "company_id": company,
                        "employee_id": employee_id,
                        "item_id": item_id,
                        "rate": rate.to_string(),
                        "effective_from": d.date("effective_from")?.to_string(),
                    });
                    if let Some(to) = d.until()? {
                        value["effective_to"] = serde_json::json!(to.to_string());
                    }
                    ("people.payroll.employee_rate.create", value)
                }
                "create_period" => {
                    let starts_on = d.date("starts_on")?;
                    let ends_on = d.date("ends_on")?;
                    let pay_on = d.date("pay_on")?;
                    (
                        "people.payroll.period.create",
                        serde_json::json!({
                            "company_id": company,
                            "code": d.get("code"),
                            "starts_on": starts_on.to_string(),
                            "ends_on": ends_on.to_string(),
                            "pay_on": pay_on.to_string(),
                        }),
                    )
                }
                "create_mapping" => {
                    let (kind, key) = d
                        .get("source")
                        .split_once(':')
                        .ok_or(PayrollError::InvalidMapping)?;
                    let mut value = serde_json::json!({
                        "company_id": company,
                        "source_kind": kind,
                        "source_key": key,
                        "item_id": d.id("item_id").ok_or(PayrollError::InvalidMapping)?,
                        "effective_from": d.date("effective_from")?.to_string(),
                    });
                    if let Some(to) = d.until()? {
                        value["effective_to"] = serde_json::json!(to.to_string());
                    }
                    ("people.payroll.mapping.create", value)
                }
                "create" => {
                    let mut value = serde_json::json!({
                        "company_id": company,
                        "attendance_rule_code": d.get("attendance_rule_code"),
                        "item_id": d.id("item_id").ok_or(PayrollError::InvalidAttendanceMapping)?,
                        "effective_from": d.date("effective_from")?.to_string(),
                    });
                    if let Some(to) = d.until()? {
                        value["effective_to"] = serde_json::json!(to.to_string());
                    }
                    ("people.payroll.attendance_mapping.create", value)
                }
                _ => return Err(PayrollError::RunUnavailable),
            }
        };
        self.core
            .submit(db, scope, credential, PAGES, event, contract, value)
            .await
    }
    pub(super) fn render_setup(&self) -> Result<String> {
        let mut view = View {
            flash: self.flash.map(),
            available: self.setup.is_some(),
            company: self.company_field("payroll-company_company_id"),
            withheld: !self.can_manage,
            policy: Html::EMPTY,
            classifications: Html::EMPTY,
            items: Html::EMPTY,
            periods: Html::EMPTY,
            mappings: Html::EMPTY,
            rates: Html::EMPTY,
            runs: Html::EMPTY,
            confirm: self.confirm()?,
            mappings_focus: self.operation == "mappings",
        };
        if let Some(data) = &self.setup {
            view.policy = self.policy(data)?;
            view.classifications = self.classifications(data)?;
            view.items = self.items(data)?;
            view.periods = self.periods(data)?;
            view.mappings = self.mappings(data)?;
            view.rates = self.rates(data)?;
            view.runs = self.runs(data)?;
        }
        view.render().map_err(|_| Error::Internal)
    }
    fn policy(&self, data: &Setup) -> Result<Html> {
        let mut body = heading(
            "payroll-policy",
            "Country and currencies",
            if data.country.is_empty() || data.currencies.is_empty() {
                "Choose a country and allowed currencies before creating runs. No statutory rules are activated here."
            } else {
                ""
            },
        )?;
        body.push(&render(&Facts {
            items: vec![
                Fact {
                    title: "Country",
                    value: Html::text(if data.country.is_empty() {
                        "Not configured"
                    } else {
                        &data.country
                    }),
                    ..Fact::default()
                },
                Fact {
                    title: "Currencies",
                    value: Html::text(&data.currencies.join(", ")),
                    ..Fact::default()
                },
            ],
            ..Facts::default()
        })?);
        if self.can_manage {
            let selected = self
                .drafts
                .get("save_settings")
                .map(|d| currency::parse_csv(d.get("currencies")))
                .unwrap_or_else(|| data.currencies.clone());
            let errors = self
                .drafts
                .get("save_settings")
                .map(|d| {
                    d.errors
                        .iter()
                        .filter(|e| e.field == "currencies")
                        .map(|e| bilibi_ui::error_sentence("Currencies", &e.message))
                        .collect()
                })
                .unwrap_or_default();
            let currencies_control =
                currency::multi_select(self.currency_options.clone(), selected, errors)?;
            body.push(&self.form_with_extra(
                "payroll-settings",
                "save_settings",
                vec![self
                    .field("save_settings", "", "country", "Country identifier")
                    .required()
                    .value(self.value("save_settings", "country", &data.country))],
                currencies_control,
                "Save settings",
            )?);
        }
        card("", body)
    }
    fn classifications(&self, data: &Setup) -> Result<Html> {
        let mut body = heading(
            "payroll-classifications",
            "Classifications",
            "Versions cannot be edited. Use bounded dates to leave room for future versions.",
        )?;
        body.push(
            &self.tables["classifications"].render(
                "Classifications",
                data.classifications
                    .iter()
                    .map(|r| {
                        row("classification", r.id)
                            .slot("code", Html::text(&r.code))
                            .slot("name", Html::text(&r.name))
                            .slot(
                                "effective",
                                Html::text(&effective(
                                    &r.effective_from,
                                    r.effective_to.as_deref(),
                                )),
                            )
                    })
                    .collect(),
                "No classifications yet.",
                "classifications-empty",
            )?,
        );
        if self.can_manage {
            body.push(&self.form(
                "classification-form",
                "create_classification",
                self.catalog_fields("create_classification"),
                "Add classification version",
            )?);
        }
        card("", body)
    }
    fn items(&self, data: &Setup) -> Result<Html> {
        let mut body = heading("payroll-items", "Pay items", "")?;
        body.push(
            &self.tables["items"].render(
                "Pay items",
                data.items
                    .iter()
                    .map(|r| {
                        row("item", r.id)
                            .slot("code", Html::text(&r.code))
                            .slot("name", Html::text(&r.name))
                            .slot("amount", Html::text(&super::group_decimal(&r.amount)))
                            .slot("currency", Html::text(&r.currency))
                            .slot(
                                "effective",
                                Html::text(&effective(
                                    &r.effective_from,
                                    r.effective_to.as_deref(),
                                )),
                            )
                    })
                    .collect(),
                "No pay items yet.",
                "items-empty",
            )?,
        );
        if data.classifications.is_empty() || data.currencies.is_empty() {
            body.push(&heading(
                "",
                "",
                "Add classifications and currency settings to create pay items.",
            )?);
        } else if self.can_manage {
            let e = "create_item";
            let mut fields = self.catalog_fields(e);
            fields.truncate(2);
            fields.push(
                self.select(
                    e,
                    "record",
                    "classification_id",
                    "Classification",
                    data.classifications
                        .iter()
                        .map(|r| {
                            (
                                r.id.to_string(),
                                format!("{} · {}", r.name, r.effective_from),
                            )
                        })
                        .collect(),
                ),
            );
            fields.push(self.select(
                e,
                "record",
                "currency",
                "Item currency",
                currency_options(&data.currencies),
            ));
            fields.push(self.field(e, "record", "amount", "Exact amount").required());
            fields.extend(self.dates(e, "record"));
            body.push(&self.form("item-form", e, fields, "Add pay-item version")?);
        }
        card("", body)
    }
    fn periods(&self, data: &Setup) -> Result<Html> {
        let mut body = heading("payroll-periods", "Periods", "")?;
        body.push(
            &self.tables["periods"].render(
                "Periods",
                data.periods
                    .iter()
                    .map(|r| {
                        row("period", r.id)
                            .slot("code", Html::text(&r.code))
                            .slot("starts_on", Html::text(&r.starts_on))
                            .slot("ends_on", Html::text(&r.ends_on))
                            .slot("pay_on", Html::text(&r.pay_on))
                    })
                    .collect(),
                "No payroll periods yet.",
                "periods-empty",
            )?,
        );
        if self.can_manage {
            let e = "create_period";
            body.push(&self.form(
                "period-form",
                e,
                vec![
                        self.field(e, "record", "code", "Period code").required(),
                        self.field(e, "record", "starts_on", "From")
                            .kind(InputKind::Date)
                            .required(),
                        self.field(e, "record", "ends_on", "To")
                            .kind(InputKind::Date)
                            .required(),
                        self.field(e, "record", "pay_on", "Pay on")
                            .kind(InputKind::Date)
                            .required(),
                    ],
                "Add period",
            )?);
        }
        card("", body)
    }
    fn employee_label(&self, id: i64) -> String {
        self.employees
            .iter()
            .find(|(value, _)| *value == id.to_string())
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| id.to_string())
    }
    fn rates(&self, data: &Setup) -> Result<Html> {
        let mut body = heading(
            "payroll-rates",
            "Employee pay rates",
            "One rate per employee and pay item. A new version ends an earlier open-ended one the day before.",
        )?;
        body.push(
            &self.tables["rates"].render(
                "Employee pay rates",
                data.rates
                    .iter()
                    .map(|r| {
                        row("rate", r.id)
                            .slot("employee", Html::text(&self.employee_label(r.employee_id)))
                            .slot("item", Html::text(&item_name(&data.items, r.item_id)))
                            .slot(
                                "rate",
                                Html::text(&format!(
                                    "{} {}",
                                    super::group_decimal(&r.rate),
                                    data.items
                                        .iter()
                                        .find(|i| i.id == r.item_id)
                                        .map(|i| i.currency.as_str())
                                        .unwrap_or("")
                                )),
                            )
                            .slot(
                                "effective",
                                Html::text(&effective(
                                    &r.effective_from,
                                    r.effective_to.as_deref(),
                                )),
                            )
                    })
                    .collect(),
                "No employee pay rates yet.",
                "rates-empty",
            )?,
        );
        if self.can_manage && data.items.is_empty() {
            body.push(&render(&ActionLink {
                id: "rate-item-hint",
                href: "#payroll-items",
                body: Html::text("Add a pay item before assigning rates."),
                ..ActionLink::default()
            })?);
        } else if self.can_manage {
            let e = "create_employee_rate";
            let employee = if self.employees.is_empty() {
                self.field(e, "record", "employee_id", "Employment id")
                    .required()
            } else {
                self.select(
                    e,
                    "record",
                    "employee_id",
                    "Employee",
                    self.employees.clone(),
                )
            };
            let mut fields = vec![
                employee,
                self.select(
                    e,
                    "record",
                    "item_id",
                    "Pay item",
                    data.items
                        .iter()
                        .map(|r| (r.id.to_string(), format!("{} · {}", r.name, r.currency)))
                        .collect(),
                ),
                self.field(e, "record", "rate", "Exact rate").required(),
            ];
            fields.extend(self.dates(e, "record"));
            body.push(&self.form("employee-rate-form", e, fields, "Add employee rate")?);
        }
        card("", body)
    }
    fn mappings(&self, data: &Setup) -> Result<Html> {
        let mut body = heading("payroll-mappings", "Pay-item mappings", "")?;
        if self.can_map {
            body.push(&render(&ActionLink {
                id: "attendance-mapping-link",
                href: &format!(
                    "/people/payroll/attendance-mappings?company_id={}",
                    self.company_id.unwrap_or_default()
                ),
                body: Html::text("Attendance mappings"),
                ..ActionLink::default()
            })?);
        }
        body.push(
            &self.tables["mappings"].render(
                "Pay-item mappings",
                data.mappings
                    .iter()
                    .map(|r| {
                        row("mapping", r.id)
                            .slot(
                                "source",
                                Html::text(&format!("{} · {}", r.source_kind, r.source_key)),
                            )
                            .slot("item", Html::text(&item_name(&data.items, r.item_id)))
                            .slot(
                                "effective",
                                Html::text(&effective(
                                    &r.effective_from,
                                    r.effective_to.as_deref(),
                                )),
                            )
                    })
                    .collect(),
                "No Leave or Claims mappings yet.",
                "mappings-empty",
            )?,
        );
        let sources: Vec<_> = self
            .sources
            .iter()
            .flat_map(|(kind, rows)| {
                rows.iter().map(move |r| {
                    (
                        format!("{kind}:{}", r.key),
                        format!(
                            "{} · {}",
                            if kind == "leave" { "Leave" } else { "Claims" },
                            r.name
                        ),
                    )
                })
            })
            .collect();
        if data.items.is_empty() || sources.is_empty() {
            body.push(&heading(
                "",
                "",
                "Add pay items and available Leave or Claims types before mapping.",
            )?);
        } else if self.can_manage {
            let e = "create_mapping";
            let mut fields = vec![
                self.select(e, "record", "source", "Mapping source", sources),
                self.select(
                    e,
                    "record",
                    "item_id",
                    "Mapped pay item",
                    data.items
                        .iter()
                        .map(|r| {
                            (
                                r.id.to_string(),
                                format!("{} · {}", r.name, r.effective_from),
                            )
                        })
                        .collect(),
                ),
            ];
            fields.extend(self.dates(e, "record"));
            body.push(&self.form("mapping-form", e, fields, "Add mapping version")?);
        }
        card("", body)
    }
    fn runs(&self, data: &Setup) -> Result<Html> {
        let mut body = heading("payroll-runs","Frozen setup","Freeze a period's setup for a currency. Locking is permanent. Review contributions, calculation, approval and documents on the Payroll runs page.")?;
        body.push(&render(&ActionLink {
            href: &format!(
                "/people/payroll/runs?company_id={}",
                self.company_id.unwrap_or_default()
            ),
            body: Html::text("Open payroll runs"),
            ..ActionLink::default()
        })?);
        let rows = data
            .runs
            .iter()
            .map(|r| {
                let unmapped = r
                    .snapshot
                    .get("unmapped_sources")
                    .and_then(Value::as_array)
                    .map(|v| {
                        v.iter()
                            .map(|s| {
                                format!(
                                    "{} · {}",
                                    s.get("source_kind")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default(),
                                    s.get("name").and_then(Value::as_str).unwrap_or_default()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                // Bilimbi stores this column as a timestamp in UTC without an offset.
                let locked = r
                    .locked_at
                    .as_deref()
                    .and_then(|stored| stored.parse::<jiff::civil::DateTime>().ok())
                    .and_then(|stored| {
                        self.display.render_naive_utc(
                            stored,
                            bilibi_datetime::Format::DateTime,
                            bilibi_datetime::Precision::Minute,
                        )
                    })
                    .map(|value| {
                        bilibi_ui::Cell::instant(bilibi_ui::Instant::new(
                            &value.iso,
                            &value.text,
                            &value.company,
                            &value.utc,
                            value.mode.as_str(),
                        ))
                    })
                    .unwrap_or_else(|| bilibi_ui::Cell::text(""));
                let action = if self.can_manage && r.locked_at.is_none() {
                    render(&Button {
                        button_type: "button",
                        event: "prepare_lock",
                        name: "id",
                        value: &r.id.to_string(),
                        body: Html::text("Lock permanently"),
                        ..Button::default()
                    })?
                } else {
                    Html::EMPTY
                };
                Ok(row("run", r.id)
                    .slot("period", Html::text(&r.period_id.to_string()))
                    .slot("currency", Html::text(&r.currency))
                    .slot("country", Html::text(&r.country))
                    .slot("unmapped", Html::text(&unmapped))
                    .cell("locked", locked)
                    .slot("actions", action))
            })
            .collect::<Result<Vec<_>>>()?;
        body.push(&self.tables["runs"].render(
            "Frozen setup",
            rows,
            "No frozen runs yet.",
            "runs-empty",
        )?);
        if self.can_manage
            && !data.periods.is_empty()
            && !data.currencies.is_empty()
            && !data.country.is_empty()
        {
            body.push(&self.form(
                "run-form",
                "create_run",
                vec![
                        self.select(
                            "create_run",
                            "",
                            "period_id",
                            "Run period",
                            data.periods
                                .iter()
                                .map(|p| (p.id.to_string(), p.code.clone()))
                                .collect(),
                        ),
                        self.select(
                            "create_run",
                            "",
                            "currency",
                            "Run currency",
                            currency_options(&data.currencies),
                        ),
                    ],
                "Freeze setup",
            )?);
        }
        card("", body)
    }
    fn confirm(&self) -> Result<Html> {
        match &self.pending {
            Some(Pending::Lock { run,.. }) => render(&ConfirmDialog { id:"payroll-lock-confirm", consequence:&format!("Run #{run} will be locked permanently."), detail:"Its frozen setup remains available. The run cannot be changed or deleted after locking.", confirm:"Lock permanently", working:"Locking…", confirm_event:"lock_run", cancel_event:"cancel_lock" }),
            Some(Pending::Freeze { code,currency,.. }) => render(&ConfirmDialog { id:"payroll-freeze-confirm", consequence:&format!("Freeze setup for {code} · {currency}?"), detail:"This preserves the period's current pay definitions and mappings. A period and currency can be frozen only once.", confirm:"Freeze setup", working:"Freezing…", confirm_event:"confirm_freeze", cancel_event:"cancel_freeze" }),
            None => Ok(Html::EMPTY)
        }
    }
    pub(super) fn value(&self, event: &str, key: &str, default: &str) -> String {
        self.drafts
            .get(event)
            .map_or(default, |d| d.get(key))
            .into()
    }
    pub(super) fn field(&self, event: &str, ns: &str, key: &str, label: &str) -> Field {
        let name = if ns.is_empty() {
            key.into()
        } else {
            format!("{ns}[{key}]")
        };
        let mut field = Field::named(name)
            .id(field_id(event, key))
            .label(label)
            .wrapper_class("mb-0")
            .value(self.value(event, key, ""));
        if let Some(draft) = self.drafts.get(event) {
            for error in &draft.errors {
                if error.field == key {
                    field = field.error(bilibi_ui::error_sentence(label, &error.message));
                }
            }
        }
        field
    }
    pub(super) fn select(
        &self,
        event: &str,
        ns: &str,
        key: &str,
        label: &str,
        options: Vec<(String, String)>,
    ) -> Field {
        self.field(event, ns, key, label)
            .kind(InputKind::Select)
            .required()
            .options(
                options
                    .into_iter()
                    .map(|(value, label)| bilibi_ui::Choice::new(label, value))
                    .collect(),
            )
    }
    pub(super) fn dates(&self, event: &str, ns: &str) -> Vec<Field> {
        vec![
            self.field(event, ns, "effective_from", "Effective from")
                .kind(InputKind::Date)
                .required(),
            self.field(event, ns, "effective_to", "Effective to")
                .kind(InputKind::Date),
        ]
    }
    fn catalog_fields(&self, event: &str) -> Vec<Field> {
        let mut fields = vec![
            self.field(event, "record", "code", "Code").required(),
            self.field(event, "record", "name", "Name").required(),
        ];
        fields.extend(self.dates(event, "record"));
        fields
    }
    pub(super) fn form(
        &self,
        id: &str,
        event: &str,
        fields: Vec<Field>,
        label: &str,
    ) -> Result<Html> {
        self.form_with_extra(id, event, fields, Html::EMPTY, label)
    }
    fn form_with_extra(
        &self,
        id: &str,
        event: &str,
        fields: Vec<Field>,
        extra: Html,
        label: &str,
    ) -> Result<Html> {
        let mut body = Html::EMPTY;
        if let Some(draft) = self.drafts.get(event) {
            let mut summary = ErrorSummary::new(format!("{id}-errors"));
            for error in &draft.errors {
                let field_id = field_id(event, error.field);
                let label = fields
                    .iter()
                    .find(|f| f.id == field_id)
                    .map(|f| f.label.as_str())
                    .unwrap_or(if error.field == "currencies" {
                        "Currencies"
                    } else {
                        error.field
                    });
                summary.push(field_id, bilibi_ui::error_sentence(label, &error.message));
            }
            body.push(&render(&summary)?);
        }
        body.push(&render(&FormFields { fields, extra })?);
        render(&Form {
            id,
            event,
            body,
            actions: submit(label)?,
            class: "",
            change: false,
        })
    }
}
pub(super) fn heading(id: &str, title: &str, description: &str) -> Result<Html> {
    render(&SectionHeading {
        id,
        title,
        description,
        ..SectionHeading::default()
    })
}
pub(super) fn card(id: &str, body: Html) -> Result<Html> {
    render(&Card {
        id,
        body,
        inner_class: "ui-surface",
        ..Card::default()
    })
}
pub(super) fn item_name(items: &[crate::Item], id: i64) -> String {
    items
        .iter()
        .find(|i| i.id == id)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Unavailable item".into())
}

// Phoenix's original form prefixes remain the stable focus/error targets.
fn field_id(event: &str, key: &str) -> String {
    let prefix = match event {
        "save_settings" => "payroll-settings",
        "create_classification" => "payroll-classification",
        "create_item" => "payroll-item",
        "create_period" => "payroll-period",
        "create_employee_rate" => "payroll-employee-rate",
        "create_mapping" => "payroll-mapping",
        "create_run" => "payroll-run",
        _ => "payroll-attendance-mapping",
    };
    format!("{prefix}_{key}")
}
