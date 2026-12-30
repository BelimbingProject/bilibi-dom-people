//! Shared `core/currency` options and `MultiSelect` card for Learning budgets.
use bilibi_database::{Error, Result as DbResult};
use bilibi_ui::{Button, ButtonVariant, Card, Choice, Form, Html, MultiSelect};
use serde_json::Value;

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
