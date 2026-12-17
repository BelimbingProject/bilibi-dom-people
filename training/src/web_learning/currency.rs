//! Shared `core/currency` options and `MultiSelect` card for Learning budgets.
use bilibi_database::{Error, Result as DbResult};
use bilibi_tenancy::Scope;
use bilibi_ui::{Button, ButtonVariant, Card, Choice, Form, Html, MultiSelect};
use serde_json::Value;
use tokio_postgres::GenericClient;

/// Loads active currencies from `core/currency`, preserving any saved withdrawn
/// or custom codes so existing selections remain visible and editable.
pub(super) async fn load_choices(
    currencies: &bilibi_currency::Currencies,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    saved: &[String],
) -> DbResult<Vec<Choice>> {
    let mut options = currencies.choices(client, scope).await?;
    for code in saved {
        if options.iter().any(|o| o.value == *code) {
            continue;
        }
        if let Some(c) = currencies.get(client, scope, code).await? {
            if !options.iter().any(|o| o.value == c.code) {
                let label = if c.withdrawn {
                    format!("{} (Withdrawn)", c.label())
                } else {
                    c.label()
                };
                options.push(Choice::new(label, c.code));
            } else {
                options.push(Choice::new(code.clone(), code.clone()));
            }
        } else {
            options.push(Choice::new(code.clone(), code.clone()));
        }
    }
    Ok(options)
}

/// Decodes `currencies[values][]`, filtering out `MultiSelect`'s empty sentinel.
pub(super) fn parse_codes(payload: &Value) -> Vec<String> {
    match payload.get("currencies[values][]") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => vec![],
    }
}

pub(super) fn render_card(options: Vec<Choice>, values: Vec<String>) -> DbResult<Html> {
    let control = Html::render(
        &MultiSelect::in_form("currencies", "values")
            .id("learning-currency-values")
            .label("Company currencies")
            .placeholder("Select currencies…")
            .selection_label(":count currency selected|:count currencies selected")
            .options(options)
            .values(values)
            .wrap_chips(),
    )
    .map_err(|_| Error::Internal)?;
    let actions = Html::render(&Button {
        button_type: "submit",
        variant: ButtonVariant::Primary,
        body: Html::text("Save currencies"),
        ..Button::default()
    })
    .map_err(|_| Error::Internal)?;
    let form = Html::render(&Form {
        id: "learning-currencies",
        event: "save_currencies",
        change: false,
        class: "",
        body: control,
        actions,
    })
    .map_err(|_| Error::Internal)?;
    Html::render(&Card {
        id: "learning-currencies-card",
        body: form,
        ..Card::default()
    })
    .map_err(|_| Error::Internal)
}
