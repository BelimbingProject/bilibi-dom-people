//! Multi-select helpers for performance review evidence and target links.
use crate::{PerformanceError, Result};
use bilibi_ui::{Choice, MultiSelect};
use serde_json::Value;

/// Decodes a `MultiSelect` array of positive record IDs, ignoring its hidden empty sentinel.
pub(crate) fn parse_ids(value: Option<&Value>) -> Result<Vec<i64>> {
    match value {
        None => Ok(vec![]),
        Some(Value::Array(items)) if items.len() <= 101 => {
            let selected = items
                .iter()
                .filter(|v| v.as_str() != Some(""))
                .map(|v| {
                    v.as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                        .ok_or(PerformanceError::InvalidEvidence)
                })
                .collect::<Result<Vec<_>>>()?;
            if selected.len() > 100 {
                return Err(PerformanceError::InvalidEvidence);
            }
            Ok(selected)
        }
        Some(Value::String(text)) if text.is_empty() => Ok(vec![]),
        _ => Err(PerformanceError::InvalidEvidence),
    }
}

/// Builds the unified `MultiSelect` control for review evidence and target versions.
pub(crate) fn multi_select(
    form_id: &str,
    key: &str,
    label: impl Into<String>,
    options: Vec<Choice>,
    value: Option<&Value>,
    errors: Vec<String>,
    required: bool,
) -> MultiSelect {
    let selected = value
        .and_then(Value::as_array)
        .map(|a| a.iter().map(Value::to_string).collect())
        .unwrap_or_default();
    let mut select = MultiSelect::in_form("record", key)
        .id(format!("{form_id}-{key}"))
        .label(label)
        .options(options)
        .values(selected)
        .errors(errors)
        .wrap_chips();
    if required {
        select = select.required();
    }
    select
}
