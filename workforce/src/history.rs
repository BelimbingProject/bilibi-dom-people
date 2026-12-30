//! What the History of a People page lists (`bilibi_authz::page_history!`).
//!
//! A People page edits the records of one company, and every permission is
//! held for a company, so each page answers as a
//! [`HistoryOwner`]. [`CompanyPage`] is the answer for a page that lists
//! records of the whole company or of the reader's team; [`OwnRead`] is the
//! answer for a page with a narrower rule, which asks the page's own read and
//! names the rows it got back. Either way the rows come from the company's
//! tables, never from the request: most audit values do not hold the company.
use crate::{agent, authorization::allowed, Result, Workforce, WorkforceError};
use bilibi_authz::history::{HistoryOwner, Reader, Trail, TrailSet};
use bilibi_database::{Db, Error};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::params;
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, pin::Pin};
use tokio_postgres::GenericClient;

/// One more than the changes a History lists: the newest changes can only be
/// to the records saved last.
const LATEST: i64 = 51;
/// Records whose parts are saved without touching them, newest first.
const HOLDERS: i64 = 500;
/// What every People record repeats beside what the page shows: the company it
/// belongs to, and who saved it and when, which the entry already says. An entry
/// that holds nothing else is left out.
const REPEATED: &[&str] = &[
    "company_id",
    "actor_user_id",
    "created_by_actor_id",
    "created_by_user_id",
    "impersonator_id",
    "inserted_at",
    "platform_company_id",
    "request_key",
    "updated_at",
    "version",
];

/// The records of one audit kind that a page edits.
pub struct Rows {
    kind: &'static str,
    table: &'static str,
    title: &'static str,
    name: &'static str,
    employee: Option<&'static str>,
    only: &'static str,
    latest: &'static str,
    within: Option<&'static str>,
    says: &'static [&'static str],
    parts: Option<(&'static str, &'static [&'static str])>,
    adds: bool,
}
impl Rows {
    /// The rows `r` of `table`, which has `tenant_id` and `company_id`, each
    /// headed by `title` and the SQL text `name`.
    pub const fn new(
        kind: &'static str,
        table: &'static str,
        title: &'static str,
        name: &'static str,
    ) -> Self {
        Self {
            kind,
            table,
            title,
            name,
            employee: None,
            only: "true",
            latest: "r.updated_at",
            within: None,
            says: &[],
            parts: None,
            adds: false,
        }
    }
    /// Each row is about the employment in `column`, which heads it too.
    pub const fn about(self, column: &'static str) -> Self {
        Self {
            employee: Some(column),
            ..self
        }
    }
    /// Only the rows this SQL condition admits.
    pub const fn only(self, condition: &'static str) -> Self {
        Self {
            only: condition,
            ..self
        }
    }
    /// The table keeps no `updated_at`: `order` finds the rows saved last.
    pub const fn latest(self, order: &'static str) -> Self {
        Self {
            latest: order,
            ..self
        }
    }
    /// `column` holds the record that the page is about ([`Page::within`]).
    pub const fn within(self, column: &'static str) -> Self {
        Self {
            within: Some(column),
            ..self
        }
    }
    /// The heading says these columns, so an added row leaves them out. Name
    /// here, not in the hidden fields, what [`Rows::parts`] holds.
    pub const fn says(self, columns: &'static [&'static str]) -> Self {
        Self {
            says: columns,
            ..self
        }
    }
    /// The page changes something by adding the next row (a dated policy, a
    /// permanent entry), so an addition counts as a change.
    pub const fn added(self) -> Self {
        Self { adds: true, ..self }
    }
    /// The changes of `kind` are to parts of the row, which hold the row's id
    /// in `field` and are named by their own `names`. A part that was removed
    /// stays listed.
    pub const fn parts(self, field: &'static str, names: &'static [&'static str]) -> Self {
        Self {
            parts: Some((field, names)),
            adds: true,
            ..self
        }
    }

    async fn read(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        among: Option<&[i64]>,
        within: Option<i64>,
    ) -> Result<Vec<TrailSet>> {
        let employee = self.employee.unwrap_or("NULL::bigint");
        let limit = if self.parts.is_some() {
            HOLDERS
        } else {
            LATEST
        };
        let rows = client
            .query(
                &format!(
                    "SELECT r.id, coalesce({name}, '') AS name, {employee} AS employee, \
                     jsonb_build_object({says}) AS says \
                     FROM {table} r WHERE r.tenant_id=$1 AND r.company_id=$2 \
                     AND ($3::bigint[] IS NULL OR {employee}=ANY($3)) \
                     AND ($4::bigint IS NULL OR {within}=$4) AND ({only}) \
                     ORDER BY {latest} DESC, r.id DESC LIMIT {limit}",
                    name = self.name,
                    table = self.table,
                    says = self
                        .says
                        .iter()
                        .map(|column| format!("'{column}',r.{column}"))
                        .collect::<Vec<_>>()
                        .join(","),
                    within = self.within.unwrap_or("NULL::bigint"),
                    only = self.only,
                    latest = self.latest,
                ),
                &[&scope.tenant(), &company, &among, &within],
            )
            .await
            .map_err(Error::from)?;
        let people: Vec<i64> = rows.iter().filter_map(|row| row.get("employee")).collect();
        let labels = labels(client, scope, company, people).await?;
        Ok(rows
            .iter()
            .map(|row| {
                let id: i64 = row.get("id");
                let person = row
                    .get::<_, Option<i64>>("employee")
                    .and_then(|id| labels.get(&id));
                let title = title(
                    self.title,
                    &[person.map_or("", String::as_str), row.get("name")],
                );
                let set = match self.parts {
                    Some((field, names)) => {
                        TrailSet::new(self.kind, title, names).holding(field, id)
                    }
                    None => {
                        let values: Value = row.get("says");
                        self.says.iter().fold(
                            TrailSet::new(self.kind, title, &[]).of(id),
                            |set, column| set.holding(column, values[*column].clone()),
                        )
                    }
                };
                if self.adds {
                    set.overriding()
                } else {
                    set
                }
            })
            .collect())
    }
}

/// What the holders of one permission edit on a page.
pub struct Part {
    /// Whoever holds one of these for the company.
    pub editors: &'static [&'static str],
    pub rows: &'static [Rows],
    /// Company settings the page saves: the key and what the page calls it.
    pub settings: &'static [(&'static str, &'static str)],
    /// Whether the page lists the reader's team, not the whole company.
    pub team: bool,
}
impl Part {
    pub const fn new(editors: &'static [&'static str], rows: &'static [Rows]) -> Self {
        Self {
            editors,
            rows,
            settings: &[],
            team: false,
        }
    }
    pub const fn settings(self, settings: &'static [(&'static str, &'static str)]) -> Self {
        Self { settings, ..self }
    }
    pub const fn team(self) -> Self {
        Self { team: true, ..self }
    }
}

/// The History of a page of one company's records.
pub struct CompanyPage {
    /// The permission that opens the page, needed by every reader.
    pub opens: &'static str,
    pub parts: &'static [Part],
    /// Fields the page does not show, or that a heading already names.
    pub hidden: &'static [&'static str],
}
impl HistoryOwner for CompanyPage {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            match Page::at(db, scope, address, reader) {
                Some(page) => answer(page.parts(self.opens, self.parts).await, self.hidden),
                None => Ok(None),
            }
        })
    }
}

type Sets<'a> = Pin<Box<dyn Future<Output = Result<Vec<TrailSet>>> + Send + 'a>>;

/// The History of a page whose own read decides which records the reader sees.
pub struct OwnRead {
    /// Asks the page's read again and names each record it returned with
    /// [`record`]. It checks the edit permission with [`Page::may_edit`].
    pub read: for<'a> fn(Page<'a>) -> Sets<'a>,
    /// Fields the page does not show, or that a heading already names.
    pub hidden: &'static [&'static str],
}
impl HistoryOwner for OwnRead {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            match Page::at(db, scope, address, reader) {
                Some(page) => answer((self.read)(page).await, self.hidden),
                None => Ok(None),
            }
        })
    }
}

/// One reader at one address of a page.
#[derive(Clone, Copy)]
pub struct Page<'a> {
    pub db: &'a Db,
    pub scope: &'a Scope,
    /// The company the address names, or the reader's current company on a
    /// page that works at the desk. Request input until a permission or the
    /// page's own read admits it.
    pub company: i64,
    address: &'a BTreeMap<String, String>,
    reader: Reader,
}
impl<'a> Page<'a> {
    fn at(
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> Option<Self> {
        let company = match address.get("company_id") {
            Some(id) => params::positive_id(Some(id))?,
            None => scope.current_company()?.get(),
        };
        Some(Self {
            db,
            scope,
            company,
            address,
            reader,
        })
    }

    /// A record id in the address.
    pub fn id(&self, name: &str) -> Option<i64> {
        params::positive_id(self.address.get(name).map(String::as_str))
    }
    /// Any other value in the address.
    pub fn value(&self, name: &str) -> Option<&'a str> {
        self.address.get(name).map(String::as_str)
    }

    /// Whether the reader holds one of `keys` for the company now.
    pub async fn holds(&self, keys: &[&str]) -> Result<bool> {
        let client = self.db.get().await.map_err(Error::from)?;
        for key in keys {
            if allowed(&**client, self.scope, self.company, key).await {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// Whether the reader may edit with one of `keys`. The audit permission
    /// stands in for them, and for nothing else.
    pub async fn may_edit(&self, keys: &[&str]) -> Result<bool> {
        Ok(self.reader == Reader::Auditor || self.holds(keys).await?)
    }

    /// The rows of the whole company, or of the employments `among`.
    pub async fn rows(&self, rows: &[Rows], among: Option<&[i64]>) -> Result<Vec<TrailSet>> {
        self.read(rows, among, None).await
    }
    /// The rows that belong to the record `id` ([`Rows::within`]).
    pub async fn within(&self, rows: &[Rows], id: i64) -> Result<Vec<TrailSet>> {
        self.read(rows, None, Some(id)).await
    }
    async fn read(
        &self,
        rows: &[Rows],
        among: Option<&[i64]>,
        within: Option<i64>,
    ) -> Result<Vec<TrailSet>> {
        let client = self.db.get().await.map_err(Error::from)?;
        let mut sets = Vec::new();
        for rows in rows {
            sets.extend(
                rows.read(&**client, self.scope, self.company, among, within)
                    .await?,
            );
        }
        Ok(sets)
    }

    /// Names and numbers of the company's employees, for headings.
    pub async fn labels(&self, ids: Vec<i64>) -> Result<BTreeMap<i64, String>> {
        let client = self.db.get().await.map_err(Error::from)?;
        labels(&**client, self.scope, self.company, ids).await
    }

    /// What a [`CompanyPage`] lists: the `parts` this reader may edit, once
    /// `opens` admits the reader to the company.
    pub async fn parts(&self, opens: &str, parts: &[Part]) -> Result<Vec<TrailSet>> {
        let mut sets = Vec::new();
        if !self.holds(&[opens]).await? {
            return Ok(sets);
        }
        for part in parts {
            if !self.may_edit(part.editors).await? {
                continue;
            }
            let team = if part.team {
                let client = self.db.get().await.map_err(Error::from)?;
                workforce()?
                    .team_ids(&**client, self.scope, self.company)
                    .await?
            } else {
                None
            };
            sets.extend(self.rows(part.rows, team.as_deref()).await?);
            sets.extend(part.settings.iter().map(|(key, title)| {
                TrailSet::new("base/settings", *title, &[])
                    .holding("key", *key)
                    .holding("scope", "company")
                    .holding("scope_id", self.company)
            }));
        }
        Ok(sets)
    }
}

fn workforce() -> Result<&'static Workforce> {
    agent::facade().map_err(|_| Error::Internal.into())
}

/// Names and numbers of the company's employees, for headings.
async fn labels(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    mut ids: Vec<i64>,
) -> Result<BTreeMap<i64, String>> {
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(workforce()?
        .employment_labels(client, scope, company, &ids)
        .await?
        .into_iter()
        .map(|(id, (label, _))| (id, label))
        .collect())
}

/// One record the page's own read returned to this reader.
pub fn record(kind: &str, id: i64, heading: &str, name: &[&str]) -> TrailSet {
    TrailSet::new(kind, title(heading, name), &[]).of(id)
}

fn title(heading: &str, name: &[&str]) -> String {
    std::iter::once(heading)
        .chain(name.iter().copied().filter(|part| !part.is_empty()))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The trail of `sets` without the `hidden` fields. A refused read shows no
/// History; a failed one stays an error.
fn answer(sets: Result<Vec<TrailSet>>, hidden: &[&str]) -> bilibi_database::Result<Option<Trail>> {
    match sets {
        Ok(sets) => Ok(Trail::sets(sets).map(|trail| {
            // A hidden field cannot say which set an entry is of.
            let held = |field: &str| {
                trail.sets.iter().any(|set| {
                    set.filter.contains_key(field) || set.name.iter().any(|name| name == field)
                })
            };
            let fields: Vec<&str> = REPEATED
                .iter()
                .chain(hidden)
                .copied()
                .filter(|field| !held(field))
                .collect();
            trail.hiding(&fields)
        })),
        Err(WorkforceError::Failed(error)) => Err(error),
        Err(_) => Ok(None),
    }
}
