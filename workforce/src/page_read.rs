//! What People's AI Connect reads share. Each read answers what one People
//! page shows, through the same facade reads the page calls, so it is refused
//! exactly where the page is. A module writes only the part that is its own:
//! which facade reads, which names and which filters.
use crate::{authorization, CompanySummary, Workforce, WorkforceError};
use bilibi_agent_api::{
    json::{Output, Page},
    OperationFuture, ReadHandler,
};
use bilibi_database::Db;
use bilibi_tenancy::Scope;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

type Result<T> = bilibi_agent_api::Result<T>;
type Run = for<'a> fn(&'a mut Db, &'a Scope, &'a Value) -> OperationFuture<'a>;

/// Rows a paged read returns when the caller names no `page_size`.
const PAGE_SIZE: u64 = 50;

/// A read on the door's own unit of work, as a page load runs.
pub struct PageRead {
    owner: &'static str,
    write: Option<&'static str>,
    run: Run,
}
impl PageRead {
    pub const fn new(owner: &'static str, run: Run) -> Self {
        Self {
            owner,
            write: None,
            run,
        }
    }
    /// A read of a page that opens with a write's capability (approvals,
    /// setup): `write` is an operation of the same contribution holding that
    /// capability, which is how Agent API lets the read declare it.
    pub const fn opened_by(owner: &'static str, write: &'static str, run: Run) -> Self {
        Self {
            owner,
            write: Some(write),
            run,
        }
    }
}
impl ReadHandler for PageRead {
    fn owner(&self) -> &'static str {
        self.owner
    }
    fn describes_write(&self) -> Option<&'static str> {
        self.write
    }
    fn on_unit(&self) -> bool {
        true
    }
    fn call_unit<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        (self.run)(db, scope, input)
    }
}

// ── Companies ─────────────────────────────────────────────────────────────

/// The companies whose records `capability` opens: every one the person may
/// target, pending and suspended ones included, or only the named one.
pub async fn record_companies(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    capability: &str,
    named: Option<i64>,
) -> crate::Result<Vec<CompanySummary>> {
    let Some(id) = named else {
        return authorization::selectable_companies(client, scope, capability).await;
    };
    let mut found = authorization::company_choices(client, scope, capability, named).await?;
    found.retain(|company| company.id == id);
    Ok(found)
}

/// [`record_companies`] for a read that lists or finds records. A named
/// company the person cannot reach is not found.
pub async fn companies(
    db: &Db,
    scope: &Scope,
    input: &Value,
    capability: &str,
) -> Result<Vec<CompanySummary>> {
    let client = db.get().await.map_err(bilibi_database::Error::from)?;
    let found = record_companies(&**client, scope, capability, input["company_id"].as_i64())
        .await
        .map_err(crate::agent::refusal)?;
    nonempty(input, found)
}

fn nonempty(input: &Value, found: Vec<CompanySummary>) -> Result<Vec<CompanySummary>> {
    if !found.is_empty() {
        return Ok(found);
    }
    if input["company_id"].is_i64() {
        return Err(bilibi_agent_api::Error::NotFound);
    }
    Err(bilibi_agent_api::invalid(
        "company_id",
        "None of your companies is open for this. Ask your administrator for access to one.",
    ))
}

/// The one company a page works in: the named one, else the current working
/// company, else the first offered, as the page chooses. The answer names it
/// and any others, so nobody has to ask which company the rows are from.
pub struct PageCompany {
    pub company: CompanySummary,
    others: Vec<CompanySummary>,
}
impl PageCompany {
    pub async fn of(db: &Db, scope: &Scope, input: &Value, capability: &str) -> Result<Self> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let named = input["company_id"].as_i64();
        let desk = scope.current_company().map(|id| id.get());
        let mut offered =
            authorization::company_choices(&**client, scope, capability, named.or(desk))
                .await
                .map_err(crate::agent::refusal)?;
        offered.retain(|company| named.is_none_or(|id| company.id == id));
        let mut offered = nonempty(input, offered)?;
        let index = offered
            .iter()
            .position(|company| Some(company.id) == desk)
            .unwrap_or(0);
        Ok(Self {
            company: offered.remove(index),
            others: offered,
        })
    }
    pub fn id(&self) -> i64 {
        self.company.id
    }
    /// `body` headed by the company it is about.
    pub fn head(&self, body: Value) -> Output {
        let mut out = company_head(&self.company);
        if !self.others.is_empty() {
            out.insert(
                "other_companies".into(),
                self.others
                    .iter()
                    .map(|company| Value::Object(company_head(company)))
                    .collect(),
            );
        }
        if let Value::Object(body) = body {
            out.extend(body);
        }
        Value::Object(out).into()
    }
}
fn company_head(company: &CompanySummary) -> Map<String, Value> {
    Map::from_iter([
        ("company_id".into(), json!(company.id)),
        ("company".into(), json!(company.name)),
    ])
}
/// Says which company each row is from, in a list that covers several.
pub fn of_company(rows: &mut [Value], company: &CompanySummary) {
    for row in rows {
        if let Value::Object(row) = row {
            row.extend(company_head(company));
        }
    }
}

impl Workforce {
    /// The company of a "My ..." read: the named one, else the first where the
    /// account is linked to a working employee, the current working company
    /// first. The facade read resolves the employee again.
    pub async fn own_company(
        &self,
        db: &Db,
        scope: &Scope,
        input: &Value,
        capability: &str,
    ) -> Result<PageCompany> {
        if input["company_id"].is_i64() {
            return PageCompany::of(db, scope, input, capability).await;
        }
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let desk = scope.current_company().map(|id| id.get());
        let mut offered = authorization::company_choices(&**client, scope, capability, desk)
            .await
            .map_err(crate::agent::refusal)?;
        offered.sort_by_key(|company| Some(company.id) != desk);
        for company in offered {
            match self
                .authorize_self(&**client, scope, company.id, capability)
                .await
            {
                Ok(_) => {
                    return Ok(PageCompany {
                        company,
                        others: vec![],
                    })
                }
                Err(WorkforceError::Failed(error)) => return Err(error.into()),
                Err(_) => {}
            }
        }
        Err(bilibi_agent_api::invalid(
            "company_id",
            "Your account is not linked to a working employee. Ask your administrator to link it to your employee record.",
        ))
    }

    /// "Name (number)" of the company's working employees by id, as People
    /// lists show them.
    pub async fn employee_labels(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> crate::Result<BTreeMap<i64, String>> {
        let employees = self
            .employees(client, scope, company_id)
            .await?
            .value
            .unwrap_or_default();
        Ok(employees
            .into_iter()
            .filter_map(|employee| {
                let label = format!("{} ({})", employee.display_name, employee.employee_number);
                Some((employee.reference.stable_id.parse().ok()?, label))
            })
            .collect())
    }
}

// ── Rows ──────────────────────────────────────────────────────────────────

pub fn rows<T: Serialize>(records: &[T]) -> Vec<Value> {
    records.iter().map(|record| json!(record)).collect()
}

/// Adds `name` beside each row's `id` field, from `names`.
pub fn name(rows: &mut [Value], id: &str, name: &str, names: &BTreeMap<i64, String>) {
    for row in rows {
        let label = row[id].as_i64().and_then(|id| names.get(&id));
        row[name] = json!(label);
    }
}

/// Drops stored fields the page does not show, which would only cost the
/// reader attention.
pub fn without(rows: &mut [Value], fields: &[&str]) {
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        for field in fields {
            row.remove(*field);
        }
    }
}

/// Keeps the rows whose field equals the input of the same name, for each
/// input given; a text matches in any case, so "myr" finds MYR.
pub fn keep(rows: &mut Vec<Value>, input: &Value, fields: &[&str]) {
    for field in fields {
        if let Some(wanted) = input.get(*field).filter(|value| !value.is_null()) {
            rows.retain(|row| match (&row[*field], wanted) {
                (Value::String(text), Value::String(wanted)) => {
                    text.eq_ignore_ascii_case(wanted.trim())
                }
                (value, wanted) => value == wanted,
            });
        }
    }
}

/// Keeps the rows where one of `fields` contains `query`, in any case.
pub fn search(rows: &mut Vec<Value>, input: &Value, fields: &[&str]) {
    let query = input["query"].as_str().unwrap_or("").trim().to_lowercase();
    if !query.is_empty() {
        rows.retain(|row| {
            fields.iter().any(|field| {
                row[*field]
                    .as_str()
                    .is_some_and(|text| text.to_lowercase().contains(&query))
            })
        });
    }
}

/// Keeps the rows that touch the days `from` to `to`, both inclusive. Dates
/// are ISO text, so they compare as they are; an open end never ends.
pub fn during(rows: &mut Vec<Value>, input: &Value, starts: &str, ends: &str) {
    let from = input["from"].as_str();
    let to = input["to"].as_str();
    rows.retain(|row| {
        to.is_none_or(|to| row[starts].as_str().is_none_or(|starts| starts <= to))
            && from.is_none_or(|from| row[ends].as_str().is_none_or(|ends| ends >= from))
    });
}

/// One page of the rows, with the total in the answer's `meta.page`.
pub fn paged(rows: Vec<Value>, input: &Value) -> Output {
    let total = rows.len();
    shown(window(rows, input), total, input)
}
/// [`paged`] for rows already cut by [`window`], when filling one in costs a
/// read of its own; `total` counts them all.
pub fn shown(rows: Vec<Value>, total: usize, input: &Value) -> Output {
    Output::Page(Page {
        entries: Value::Array(rows).into(),
        page: page_number(input),
        page_size: page_size(input),
        total: total as u64,
    })
}
/// The rows of the asked page, for a long list inside a larger answer; the
/// answer gives their count beside them.
pub fn window(rows: Vec<Value>, input: &Value) -> Vec<Value> {
    let size = usize::try_from(page_size(input)).unwrap_or(usize::MAX);
    let skip = usize::try_from(page_number(input) - 1)
        .unwrap_or(usize::MAX)
        .saturating_mul(size);
    rows.into_iter().skip(skip).take(size).collect()
}
fn page_number(input: &Value) -> u64 {
    input["page"].as_u64().unwrap_or(1).max(1)
}
fn page_size(input: &Value) -> u64 {
    input["page_size"].as_u64().unwrap_or(PAGE_SIZE).max(1)
}

// ── Schemas ───────────────────────────────────────────────────────────────

/// A read's input: its own filters and the optional company.
pub fn input(filters: Value) -> Value {
    let mut properties = json!({"company_id": {
        "type": "integer", "minimum": 1, "x-bilibi-reference": "company",
        "description": "Leave out to use every company open to you, or the current one for a page about one company."
    }});
    if let (Value::Object(properties), Value::Object(filters)) = (&mut properties, filters) {
        properties.extend(filters);
    }
    json!({"type": "object", "properties": properties})
}
/// [`input`] for a read that answers with [`paged`].
pub fn paged_input(filters: Value) -> Value {
    let mut schema = input(filters);
    schema["properties"]["page"] = json!({"type": "integer", "minimum": 1});
    schema["properties"]["page_size"] = json!({"type": "integer", "minimum": 1, "maximum": 100, "description": "50 when left out."});
    schema
}
pub fn id(description: &str) -> Value {
    json!({"type": "integer", "minimum": 1, "description": description})
}
pub fn one_of(values: &[&str]) -> Value {
    json!({"type": "string", "enum": values})
}
pub fn date(description: &str) -> Value {
    json!({"type": "string", "format": "date", "description": description})
}
pub fn query(description: &str) -> Value {
    json!({"type": "string", "maxLength": 200, "description": description})
}
/// What a read returns, for `describe`.
pub fn returns(description: &str) -> Value {
    json!({"type": "object", "description": description})
}
/// What a [`paged`] read returns, for `describe`.
pub fn returns_rows(description: &str) -> Value {
    json!({"type": "array", "description": description})
}
