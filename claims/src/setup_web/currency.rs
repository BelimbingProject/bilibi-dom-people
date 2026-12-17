//! Shared `core/currency` options and `MultiSelect` helpers for Claims setup.
use crate::FieldError;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, Choice, ErrorSummary, Html, MultiSelect};
use serde_json::Value;
use tokio_postgres::GenericClient;

/// Loads active currencies from `core/currency` and preserves any saved or draft
/// withdrawn/custom codes so existing selections remain visible and editable.
pub(super) async fn load_choices(
    currencies: &bilibi_currency::Currencies,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    saved: &[String],
    draft: Option<&Value>,
) -> Result<Vec<Choice>> {
    let mut options = currencies.choices(client, scope).await?;
    let extra = saved
        .iter()
        .cloned()
        .chain(draft.into_iter().flat_map(parse_codes));
    for code in extra {
        if options.iter().any(|o| o.value == code) {
            continue;
        }
        if let Some(c) = currencies.get(client, scope, &code).await? {
            if !options.iter().any(|o| o.value == c.code) {
                let label = if c.withdrawn {
                    format!("{} (Withdrawn)", c.label())
                } else {
                    c.label()
                };
                options.push(Choice::new(label, c.code));
            } else {
                options.push(Choice::new(code.clone(), code));
            }
        } else {
            options.push(Choice::new(code.clone(), code));
        }
    }
    Ok(options)
}

/// Decodes `currencies[]`, filtering out `MultiSelect`'s hidden empty sentinel.
pub(super) fn parse_codes(payload: &Value) -> Vec<String> {
    match payload.get("currencies[]") {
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

/// Walk exact keys without the generic 64-field truncation; bound array membership.
pub(super) fn ids(payload: &Value, key: &str) -> std::result::Result<Vec<i64>, ()> {
    let Some(value) = payload.get(key) else {
        return Ok(vec![]);
    };
    let values: Vec<&Value> = match value {
        Value::Array(values) if values.len() <= crate::MEMBER_LIMIT + 1 => values.iter().collect(),
        Value::String(_) => vec![value],
        _ => return Err(()),
    };
    // Shared MultiSelect posts one hidden empty value even when options are selected.
    // Ignore that sentinel, but refuse every other malformed ID and bound real members.
    let ids = values
        .into_iter()
        .filter(|v| v.as_str() != Some(""))
        .map(|v| params::positive_id(v.as_str()).ok_or(()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if ids.len() > crate::MEMBER_LIMIT {
        Err(())
    } else {
        Ok(ids)
    }
}

pub(super) fn push_errors(summary: &mut ErrorSummary, id: String, errors: &[FieldError]) {
    for error in errors.iter().filter(|e| e.field == "currencies") {
        summary.push(&id, bilibi_ui::error_sentence("Currencies", &error.message));
    }
}

pub(super) fn render_field(
    id: String,
    options: Vec<Choice>,
    saved: &[String],
    draft: Option<&Value>,
    has_errors: bool,
    errors: &[FieldError],
) -> Result<Html> {
    let selected = draft.map(parse_codes).unwrap_or_else(|| saved.to_vec());
    let errs = if has_errors {
        errors
            .iter()
            .filter(|e| e.field == "currencies")
            .map(|e| e.message.clone())
            .collect()
    } else {
        vec![]
    };
    Html::render(
        &MultiSelect::new(id, "currencies[]")
            .label("Currencies")
            .placeholder("Select currencies…")
            .selection_label(":count currency selected|:count currencies selected")
            .options(options)
            .values(selected)
            .errors(errs)
            .wrap_chips(),
    )
    .map_err(|_| Error::Internal)
}
