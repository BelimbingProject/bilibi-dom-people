//! Employment type choices, from the ReferenceData facade on the caller's
//! connection, so Workforce's input picker adds no cyclic dependency.
use crate::ReferenceData;
use bilibi_database::Error;
use bilibi_people_workforce::WorkforceError;
use bilibi_ports::{on_client, PortClient, PortFuture, PortProvider, Value};
use bilibi_tenancy::Scope;
use serde_json::json;

/// The `kind` key for employment types shared between Reference Data and Workforce.
pub(crate) const EMPLOYMENT_TYPE_KIND: &str = "employment_type";

/// The employment types a company starts with, so adding its first employee is
/// never blocked by an empty picker. They are only offered: a company's own
/// entry for a code (active or not) replaces the starter, and nothing is
/// written to its reference data.
pub(crate) const STARTERS: [(&str, &str); 3] = [
    ("full_time", "Full time"),
    ("part_time", "Part time"),
    ("contract", "Contract"),
];

pub(crate) struct EmploymentTypes;
impl PortProvider for EmploymentTypes {
    fn call<'a>(&'a self, client: PortClient<'a>, scope: &'a Scope, body: Value) -> PortFuture<'a> {
        Box::pin(async move {
            let fields = body.as_object().ok_or(Error::Invalid)?;
            if fields.len() != 1 {
                return Err(Error::Invalid);
            }
            let company = fields
                .get("company_id")
                .and_then(Value::as_i64)
                .filter(|id| *id > 0)
                .ok_or(Error::Invalid)?;
            let entries = on_client!(client, |c| ReferenceData::list_on(
                c,
                scope,
                company,
                EMPLOYMENT_TYPE_KIND
            )
            .await)
            .map_err(|e| match e {
                WorkforceError::Failed(e) => e,
                WorkforceError::NotFound => Error::NotFound,
                WorkforceError::Unauthorized => Error::Forbidden,
                _ => Error::Invalid,
            })?;
            let mut choices: Vec<(String, String)> = Vec::new();
            for (code, label) in STARTERS {
                match entries.iter().find(|entry| entry.code == code) {
                    Some(entry) if entry.active => {
                        choices.push((entry.code.clone(), entry.label.clone()))
                    }
                    // An inactive entry of the company's own still replaces
                    // the starter: re-enabling it is the company's choice.
                    Some(_) => {}
                    None => choices.push((code.to_owned(), label.to_owned())),
                }
            }
            choices.extend(
                entries
                    .into_iter()
                    .filter(|entry| {
                        entry.active && !STARTERS.iter().any(|(code, _)| *code == entry.code)
                    })
                    .map(|entry| (entry.code, entry.label)),
            );
            Ok(json!(choices
                .into_iter()
                .map(|(code, label)| json!({"code":code,"label":label}))
                .collect::<Vec<_>>()))
        })
    }
}
