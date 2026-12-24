//! Agent API read and reviewed writes for reference entries, aliases and calendar exceptions.
use crate::{
    port::{EMPLOYMENT_TYPE_KIND, STARTERS},
    store, NewCalendarException, NewEntry, ReferenceData, MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{
    json::{Data, Output, Page},
    Channels, CreatedRecord, Definitions, Guide, Handler, Operation, OperationClient,
    OperationFuture, PlanReferences, ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_people_workforce::{FieldError, WorkforceError};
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

pub(super) fn facade() -> bilibi_agent_api::Result<&'static ReferenceData> {
    FACADE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(Error::Internal))
}

pub(super) fn refusal(error: WorkforceError) -> bilibi_agent_api::Error {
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
struct EntryListInput {
    company_id: i64,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    include_inactive: bool,
    #[serde(default)]
    page: Option<u64>,
    #[serde(default)]
    page_size: Option<u64>,
}

struct ListedEntry {
    id: Option<i64>,
    kind: String,
    code: String,
    label: String,
    active: bool,
    starter: bool,
    aliases: Vec<String>,
}

struct ListEntries;
impl ReadHandler for ListEntries {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input: EntryListInput =
                serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
            if input.company_id <= 0 {
                return Err(bilibi_agent_api::invalid(
                    "company_id",
                    "must be a positive integer",
                ));
            }
            let page = input.page.unwrap_or(1);
            let page_size = input.page_size.unwrap_or(50);
            if !(1..=1_000_000).contains(&page) || !(1..=100).contains(&page_size) {
                return Err(Error::Invalid.into());
            }
            let kind = input
                .kind
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty());
            let connection = client.sql_client().await?;
            bilibi_people_workforce::authorization::authorize(
                connection,
                scope,
                input.company_id,
                VIEW,
            )
            .await
            .map_err(refusal)?;
            let rows = ReferenceData::list_entries_on(connection, scope, input.company_id, kind)
                .await
                .map_err(refusal)?;
            let mut aliases: BTreeMap<i64, Vec<String>> = BTreeMap::new();
            for alias in store::aliases(connection, scope.tenant(), input.company_id)
                .await
                .map_err(refusal)?
            {
                aliases.entry(alias.entry_id).or_default().push(alias.label);
            }
            let mut items: Vec<ListedEntry> = Vec::with_capacity(rows.len() + STARTERS.len());
            if kind.is_none() || kind == Some(EMPLOYMENT_TYPE_KIND) {
                for (code, label) in STARTERS {
                    if !rows
                        .iter()
                        .any(|row| row.kind == EMPLOYMENT_TYPE_KIND && row.code == code)
                    {
                        items.push(ListedEntry {
                            id: None,
                            kind: EMPLOYMENT_TYPE_KIND.to_owned(),
                            code: code.to_owned(),
                            label: label.to_owned(),
                            active: true,
                            starter: true,
                            aliases: vec![],
                        });
                    }
                }
            }
            for row in rows {
                if input.include_inactive || row.active {
                    items.push(ListedEntry {
                        id: Some(row.id),
                        kind: row.kind,
                        code: row.code,
                        label: row.label,
                        active: row.active,
                        starter: false,
                        aliases: aliases.remove(&row.id).unwrap_or_default(),
                    });
                }
            }
            items.sort_by(|a, b| {
                a.kind
                    .cmp(&b.kind)
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| a.code.cmp(&b.code))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let total = items.len() as u64;
            let offset =
                usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
            let limit = usize::try_from(page_size).unwrap_or(50);
            let entries = items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|item| {
                    Data::from(json!({
                        "id": item.id,
                        "kind": item.kind,
                        "code": item.code,
                        "label": item.label,
                        "active": item.active,
                        "starter": item.starter,
                        "aliases": item.aliases,
                    }))
                })
                .collect();
            Ok(Output::Page(Page {
                entries: Data::Array(entries),
                page,
                page_size,
                total,
            }))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryInput {
    company_id: i64,
    kind: String,
    code: String,
    label: String,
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

async fn check_writable_preview(
    connection: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> bilibi_agent_api::Result<()> {
    bilibi_people_workforce::authorization::authorize(connection, scope, company_id, MANAGE)
        .await
        .map_err(refusal)?;
    bilibi_company::require_writable(connection, scope, company_id, false)
        .await
        .map(|_| ())
        .map_err(WorkforceError::from)
        .map_err(refusal)?;
    Ok(())
}

struct Write(Action);
impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(match self.0 {
            Action::Entry => CreatedRecord {
                kind: "reference_entry",
                id_pointer: "/id",
            },
            Action::Alias => CreatedRecord {
                kind: "reference_alias",
                id_pointer: "/id",
            },
            Action::Exception => CreatedRecord {
                kind: "calendar_exception",
                id_pointer: "/id",
            },
        })
    }
    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        match self.0 {
            Action::Alias => &[("entry_id", "reference_entry")],
            Action::Entry | Action::Exception => &[],
        }
    }
    fn preview_dependent<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
        references: &'a PlanReferences,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            references.require(self.accepts_references())?;
            let Action::Alias = self.0 else {
                return Err(Error::Invalid.into());
            };
            let company_id = value["company_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or(Error::Invalid)?;
            let label = value["label"].as_str().ok_or(Error::Invalid)?;
            let connection = client.sql_client().await?;
            check_writable_preview(connection, scope, company_id).await?;
            let label = store::validate_alias(label).map_err(refusal)?;
            Ok(json!({
                "company_id": company_id,
                "record": {"entry_id": value["entry_id"], "label": label}
            })
            .into())
        })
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
            check_writable_preview(connection, scope, company_id).await?;
            let facts = match self.0 {
                Action::Entry => {
                    let input: EntryInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let new = NewEntry::new(input.kind, input.code, input.label);
                    let valid = store::validate_entry(&new).map_err(refusal)?;
                    if !client.reserve_preview_value(
                        "people.reference_data.entry",
                        &format!("{}:{}:{}", company_id, valid.kind, valid.code),
                    ) {
                        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
                            "code",
                            "has already been taken",
                        )])));
                    }
                    store::check_entry_unique(connection, company_id, &valid.kind, &valid.code)
                        .await
                        .map_err(refusal)?;
                    json!({"kind": valid.kind, "code": valid.code, "label": valid.label})
                }
                Action::Alias => {
                    let input: AliasInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let label = store::validate_alias(&input.label).map_err(refusal)?;
                    let Some(kind) =
                        store::entry_kind(connection, scope.tenant(), company_id, input.entry_id)
                            .await
                            .map_err(refusal)?
                    else {
                        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
                            "entry_id",
                            "is invalid",
                        )])));
                    };
                    if !client.reserve_preview_value(
                        "people.reference_data.alias",
                        &format!("{company_id}:{kind}:{label}"),
                    ) {
                        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
                            "label",
                            "has already been taken",
                        )])));
                    }
                    store::check_alias_unique(connection, company_id, &kind, &label)
                        .await
                        .map_err(refusal)?;
                    json!({"entry_id": input.entry_id, "label": label})
                }
                Action::Exception => {
                    let input: ExceptionInput =
                        serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
                    let on_date: Date = input.on_date.parse().map_err(|_| Error::Invalid)?;
                    let valid =
                        store::validate_exception(&NewCalendarException::new(on_date, input.label))
                            .map_err(refusal)?;
                    let date_text = valid.on_date.to_string();
                    if !client.reserve_preview_value(
                        "people.reference_data.exception",
                        &format!("{}:{}:{}", company_id, date_text, valid.label),
                    ) {
                        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
                            "label",
                            "has already been taken",
                        )])));
                    }
                    store::check_exception_unique(connection, company_id, &date_text, &valid.label)
                        .await
                        .map_err(refusal)?;
                    json!({"on_date": date_text, "label": valid.label})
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
                    let new = NewEntry::new(input.kind, input.code, input.label);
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

fn entry_list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "kind": {"type": "string", "maxLength": 80, "description": "Optional reference kind filter, for example \"employment_type\"."},
            "include_inactive": {"type": "boolean", "description": "Include inactive company entries. Defaults to false (active entries only)."},
            "page": {"type": "integer", "minimum": 1, "maximum": 1000000},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }
    })
}
fn entry_list_output() -> Value {
    json!({
        "type": "array",
        "description": "Bounded reference entries for the company: {id, kind, code, label, active, starter, aliases}. id is the entry_id of people.reference_data.alias.add. Built-in starter employment types not overridden by the company have id=null and starter=true."
    })
}
fn entry_schema() -> Value {
    json!({"type":"object","required":["company_id","kind","code","label"],"properties":{"company_id":{"type":"integer","minimum":1},"kind":{"type":"string","maxLength":80},"code":{"type":"string","maxLength":100},"label":{"type":"string","maxLength":200}}})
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
            crate::agent_reads::EXCEPTIONS,
            Operation {
                key: "people.reference_data.entry.list",
                title: "List reference entries",
                summary: "List a company's People reference entries, optionally filtered by kind (such as employment_type), including active starter employment types not overridden by the company.",
                keywords: &["reference", "people", "employment_type", "list", "choices"],
                capability: VIEW,
                input: entry_list_schema,
                output: entry_list_output,
                handler: Handler::Read(&ListEntries),
                channels: Channels::Every,
                step_up: &[],
            },
            operation!("people.reference_data.entry.create", "Add a reference entry", Entry, entry_schema),
            operation!("people.reference_data.alias.add", "Add a reference alias", Alias, alias_schema),
            operation!("people.reference_data.exception.create", "Add a calendar exception", Exception, exception_schema),
        ],
        guides: &[Guide {
            key: "people.reference_data",
            title: "People reference data",
            summary: "List and manage a company's People reference entries (including employment_type choices), aliases and calendar exceptions.",
            keywords: &["reference", "people", "employment_type", "alias", "calendar", "exception"],
            capability: VIEW,
            body: include_str!("../guide.md"),
        }],
    })
}
