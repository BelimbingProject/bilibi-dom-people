//! Shared `core/currency` options and `MultiSelect` form helpers for Payroll setup.
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Choice, Html, MultiSelect};
use serde_json::Value;
use std::collections::HashMap;
use tokio_postgres::GenericClient;

/// Loads active currencies from `core/currency` and preserves any saved or draft
/// withdrawn/custom codes so existing selections remain visible and editable.
pub(super) async fn load_choices(
    currencies: &bilibi_currency::Currencies,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    setup: Option<&crate::Setup>,
    draft: Option<&super::Draft>,
) -> Result<Vec<Choice>> {
    let mut options = currencies.choices(client, scope).await?;
    let extra = setup
        .into_iter()
        .flat_map(|s| s.currencies.iter().cloned())
        .chain(
            draft
                .into_iter()
                .flat_map(|d| parse_csv(d.get("currencies"))),
        );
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

pub(super) fn parse_csv(raw: &str) -> Vec<String> {
    raw.split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn multi_select(
    options: Vec<Choice>,
    values: Vec<String>,
    errors: Vec<String>,
) -> Result<Html> {
    Html::render(
        &MultiSelect::new("payroll-settings_currencies", "currencies[]")
            .label("Currencies")
            .placeholder("Select currencies…")
            .selection_label(":count currency selected|:count currencies selected")
            .options(options)
            .values(values)
            .errors(errors)
            .wrap_chips(),
    )
    .map_err(|_| Error::Internal)
}

/// Reads a submitting form's namespace, capturing both scalar fields and `[]`
/// multi-select arrays (filtering out `MultiSelect`'s hidden empty sentinel).
pub(super) fn read_draft(payload: &Value, namespace: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    let Some(object) = payload.as_object() else {
        return values;
    };
    for (raw_key, value) in object {
        let is_array = raw_key.ends_with("[]");
        let base = raw_key.strip_suffix("[]").unwrap_or(raw_key);
        let key = if namespace.is_empty() {
            Some(base)
        } else {
            base.strip_prefix(&format!("{namespace}["))
                .and_then(|k| k.strip_suffix(']'))
        };
        let Some(key) = key.filter(|k| *k != "type") else {
            continue;
        };
        if is_array {
            let joined = match value {
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(","),
                Value::String(s) if !s.is_empty() => s.clone(),
                _ => String::new(),
            };
            if joined.len() <= 4096 {
                values.insert(key.into(), joined);
            }
        } else if let Some(text) = value.as_str().filter(|v| v.len() <= 4096) {
            values.insert(key.into(), text.into());
        }
    }
    values
}
