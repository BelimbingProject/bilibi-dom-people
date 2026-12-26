//! Company elections refer only to published data. Each run carries a copy of
//! the applicable wage tables, including rounding rules, for offline replay.
use crate::{
    store::{self, Kind},
    *,
};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

pub(super) const KEY: &str = "people.payroll.schedule";
pub(super) static BOOK: LazyLock<Book> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/schedules.json")).expect("published payroll tables")
});

#[derive(Deserialize)]
pub(super) struct Book {
    pub title: String,
    pub currency: String,
    minor_units: u32,
    countries: Vec<String>,
    sources: Vec<String>,
    pub profiles: BTreeMap<String, Profile>,
    pub bases: BTreeMap<String, Basis>,
    pub ordinary: String,
    revisions: BTreeMap<String, BTreeMap<String, String>>,
    tables: BTreeMap<String, Table>,
}
#[derive(Deserialize, Serialize, Clone)]
pub(super) struct Profile {
    pub label: String,
    pub schemes: BTreeMap<String, String>,
}
#[derive(Deserialize, Serialize)]
pub(super) struct Basis {
    pub label: String,
    pub schemes: Vec<String>,
}
#[derive(Deserialize, Serialize)]
pub(super) struct Table {
    /// Inclusive wage ceiling, employer share, employee share in minor units.
    pub bands: Vec<[i64; 3]>,
    /// Basis points beyond the table. No rates means the last band is capped.
    pub above: Option<[i64; 2]>,
    pub round_up: Option<String>,
}
#[derive(Default, Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Election {
    pub profile: String,
    pub employees: BTreeMap<i64, String>,
    pub items: BTreeMap<i64, String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub company_id: i64,
    pub choice: String,
    pub employee_id: Option<i64>,
    pub item_id: Option<i64>,
}
pub(super) fn valid(value: &Value) -> bool {
    serde_json::from_value::<Election>(value.clone()).is_ok_and(|e| {
        (e.profile.is_empty() || BOOK.profiles.contains_key(&e.profile))
            && e.employees
                .iter()
                .all(|(k, v)| *k > 0 && BOOK.profiles.contains_key(v))
            && e.items
                .iter()
                .all(|(k, v)| *k > 0 && BOOK.bases.contains_key(v))
    })
}

impl Book {
    pub fn available(&self, country: &str, currencies: &[String]) -> bool {
        self.countries
            .iter()
            .any(|v| v.eq_ignore_ascii_case(country.trim()))
            && currencies.contains(&self.currency)
    }
    pub fn choices(&self) -> Value {
        json!({"title":self.title,"currency":self.currency,"countries":self.countries,"profiles":self.profiles,"bases":self.bases,"ordinary":self.ordinary,"from":self.revisions.keys().collect::<Vec<_>>(),"sources":self.sources})
    }
}
fn target(company: i64) -> Result<Target> {
    Ok(Target::Company(
        OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?,
    ))
}
impl Payroll {
    pub(super) async fn election(
        &self,
        c: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Election> {
        store::decode(
            self.settings
                .get(c, scope, target(company)?, KEY)
                .await?
                .value,
        )
    }
    pub(super) async fn select_schedule(
        &self,
        c: &(impl GenericClient + Sync),
        scope: &Scope,
        input: &Selection,
    ) -> Result<Election> {
        let company = input.company_id;
        self.authorize(c, scope, company, MANAGE).await?;
        let (country, currencies) = self.configuration(c, scope, company).await?;
        let mut election = self.election(c, scope, company).await?;
        let choice = &input.choice;
        if !choice.is_empty() && !BOOK.available(&country, &currencies) {
            return Err(PayrollError::ScheduleCountry);
        }
        let (map, id) = match (input.employee_id, input.item_id) {
            (None, None) => {
                if !choice.is_empty() && !BOOK.profiles.contains_key(choice) {
                    return Err(PayrollError::ScheduleChoice);
                }
                election.profile = choice.clone();
                return Ok(election);
            }
            (Some(id), None) => {
                self.workforce.prove_employee(c, scope, company, id).await?;
                (&mut election.employees, id)
            }
            (None, Some(id)) => {
                let item: Item = store::get(c, scope, company, Kind::Item, id)
                    .await?
                    .ok_or(PayrollError::InvalidItem)?;
                if item.currency != BOOK.currency {
                    return Err(PayrollError::InvalidItem);
                }
                (&mut election.items, id)
            }
            _ => return Err(PayrollError::ScheduleChoice),
        };
        if choice.is_empty() {
            map.remove(&id);
        } else {
            map.insert(id, choice.clone());
        }
        if election.profile.is_empty() || !valid(&json!(election)) {
            return Err(PayrollError::ScheduleChoice);
        }
        Ok(election)
    }
    pub(super) async fn save_schedule(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &Selection,
    ) -> Result<Election> {
        self.guard(tx, scope, input.company_id, MANAGE).await?;
        let election = self.select_schedule(tx.sql(), scope, input).await?;
        self.settings
            .put(tx, scope, target(input.company_id)?, KEY, json!(election))
            .await?;
        Ok(election)
    }
}

impl Election {
    pub(super) fn freeze(
        &self,
        country: &str,
        currency: &str,
        period: &Period,
    ) -> Result<Option<Value>> {
        if self.profile.is_empty() || currency != BOOK.currency {
            return Ok(None);
        }
        if !BOOK
            .countries
            .iter()
            .any(|v| v.eq_ignore_ascii_case(country.trim()))
        {
            return Err(PayrollError::ScheduleCountry);
        }
        let start: Date = period.starts_on.parse().map_err(|_| Error::Internal)?;
        if start.day() != 1 || start.last_of_month().to_string() != period.ends_on {
            return Err(PayrollError::ScheduleMonth);
        }
        let (from, changes) = BOOK
            .revisions
            .range(..=period.starts_on.clone())
            .next_back()
            .ok_or(PayrollError::ScheduleDate)?;
        let mut profiles = BTreeMap::new();
        let mut tables = BTreeMap::new();
        for key in self
            .employees
            .values()
            .chain([&self.profile])
            .collect::<BTreeSet<_>>()
        {
            let mut profile = BOOK
                .profiles
                .get(key)
                .ok_or(PayrollError::ScheduleChoice)?
                .clone();
            for code in profile.schemes.values_mut() {
                if let Some(new) = changes.get(code) {
                    *code = new.clone();
                }
                tables.insert(code.clone(), BOOK.tables.get(code).ok_or(Error::Internal)?);
            }
            profiles.insert(key, profile);
        }
        Ok(Some(
            json!({"title":BOOK.title,"minor_units":BOOK.minor_units,"from":from,"election":self,"profiles":profiles,"tables":tables,"bases":BOOK.bases,"ordinary":BOOK.ordinary,"sources":BOOK.sources}),
        ))
    }
}
