//! Reviewed writes for reference entries, aliases and calendar exceptions.
use crate::{NewCalendarException, NewEntry, ReferenceData, MANAGE, MODULE};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::WorkforceError;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<ReferenceData>> = OnceLock::new();

pub(super) fn bind(facade: Arc<ReferenceData>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Reference Data operation binding".into(),
        )
    })
}

fn facade() -> bilibi_agent_api::Result<&'static ReferenceData> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

fn refusal(error: WorkforceError) -> bilibi_agent_api::Error {
    match error {
        WorkforceError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        WorkforceError::NotFound => bilibi_agent_api::Error::NotFound,
        WorkforceError::CompanyArchived => bilibi_agent_api::Error::Backend(Error::Conflict),
        WorkforceError::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for error in errors {
                fields
                    .entry(error.field.to_owned())
                    .or_default()
                    .push(error.message);
            }
            bilibi_agent_api::Error::InvalidInput(fields)
        }
        WorkforceError::Failed(error) => error.into(),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "reference".into(),
            vec![other.to_string()],
        )])),
    }
}

pub(super) fn page_error(error: bilibi_agent_api::Error) -> WorkforceError {
    match error {
        bilibi_agent_api::Error::Forbidden => WorkforceError::Unauthorized,
        bilibi_agent_api::Error::NotFound => WorkforceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => WorkforceError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            WorkforceError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => WorkforceError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(_) => WorkforceError::InvalidOptions,
        _ => WorkforceError::Failed(Error::Internal),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryInput {
    company_id: i64,
    kind: String,
    code: String,
    label: String,
    #[serde(default = "yes")]
    active: bool,
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasInput {
    company_id: i64,
    entry_id: i64,
    label: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExceptionInput {
    company_id: i64,
    on_date: String,
    label: String,
}

#[derive(Clone, Copy)]
enum Action {
    Entry,
    Alias,
    Exception,
}
struct Write(Action);
impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = value["company_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or(Error::Invalid)?;
            let connection = client.sql_client().await?;
            bilibi_people_workforce::authorization::authorize(
                connection, scope, company_id, MANAGE,
            )
            .await
            .map_err(refusal)?;
            let facts = match self.0 {
                Action::Entry => {
                    let input: EntryInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    json!({"kind": input.kind, "code": input.code, "label": input.label, "active": input.active})
                }
                Action::Alias => {
                    let input: AliasInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    json!({"entry_id": input.entry_id, "label": input.label})
                }
                Action::Exception => {
                    let input: ExceptionInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let _date: Date = input.on_date.parse().map_err(|_| Error::Invalid)?;
                    json!({"on_date": input.on_date, "label": input.label})
                }
            };
            Ok(json!({"company_id": company_id, "record": facts}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let references = facade()?;
            let output = match self.0 {
                Action::Entry => {
                    let input: EntryInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let mut new = NewEntry::new(input.kind, input.code, input.label);
                    new.active = input.active;
                    let entry = references
                        .create_entry_in(tx, scope, input.company_id, &new)
                        .await
                        .map_err(refusal)?;
                    json!({"id": entry.id, "kind": entry.kind, "code": entry.code, "label": entry.label, "active": entry.active})
                }
                Action::Alias => {
                    let input: AliasInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let alias = references
                        .add_alias_in(tx, scope, input.company_id, input.entry_id, &input.label)
                        .await
                        .map_err(refusal)?;
                    json!({"id": alias.id, "entry_id": alias.entry_id, "label": alias.label})
                }
                Action::Exception => {
                    let input: ExceptionInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let on_date = input.on_date.parse().map_err(|_| Error::Invalid)?;
                    let exception = references
                        .create_calendar_exception_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewCalendarException::new(on_date, input.label),
                        )
                        .await
                        .map_err(refusal)?;
                    json!({"id": exception.id, "on_date": exception.on_date.to_string(), "label": exception.label})
                }
            };
            Ok(output.into())
        })
    }
}

fn entry_schema() -> Value {
    json!({"type":"object","required":["company_id","kind","code","label"],"properties":{"company_id":{"type":"integer","minimum":1},"kind":{"type":"string","maxLength":80},"code":{"type":"string","maxLength":100},"label":{"type":"string","maxLength":200},"active":{"type":"boolean"}}})
}
fn alias_schema() -> Value {
    json!({"type":"object","required":["company_id","entry_id","label"],"properties":{"company_id":{"type":"integer","minimum":1},"entry_id":{"type":"integer","minimum":1},"label":{"type":"string","maxLength":200}}})
}
fn exception_schema() -> Value {
    json!({"type":"object","required":["company_id","on_date","label"],"properties":{"company_id":{"type":"integer","minimum":1},"on_date":{"type":"string","format":"date"},"label":{"type":"string","maxLength":200}}})
}
macro_rules! operation {
    ($key:literal, $title:literal, $action:ident, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["reference", "people"],
            capability: MANAGE,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&Write(Action::$action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}
inventory::submit! {
    Contribution::new(DEFINITIONS, "people/reference_data.agent", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            operation!("people.reference_data.entry.create", "Add a reference entry", Entry, entry_schema),
            operation!("people.reference_data.alias.add", "Add a reference alias", Alias, alias_schema),
            operation!("people.reference_data.exception.create", "Add a calendar exception", Exception, exception_schema),
        ],
        guides: &[],
    })
}
