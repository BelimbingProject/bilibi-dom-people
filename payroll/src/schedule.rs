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
    covered_through: String,
    pub supplement: Supplement,
    epf_floor: EpfFloor,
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
    #[serde(default)]
    mandatory_participation: bool,
}
#[derive(Deserialize, Serialize)]
pub(super) struct Basis {
    #[serde(default)]
    pub bonus: bool,
    pub label: String,
    pub schemes: Vec<String>,
}
#[derive(Deserialize, Serialize)]
pub(super) struct Table {
    /// Regular wage ceiling in minor units, employer rate in basis points
    /// when a bonus takes eligible pay over that ceiling.
    pub bonus_crossing: Option<[i64; 2]>,
    /// Inclusive wage ceiling, employer share, employee share in minor units.
    pub bands: Vec<[i64; 3]>,
    /// Basis points beyond the table. No rates means the last band is capped.
    pub above: Option<[i64; 2]>,
    pub round_up: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub(super) struct Supplement {
    pub label: String,
    opt_out_from: String,
    opt_out_through: String,
    payer_from: String,
}
#[derive(Deserialize, Serialize)]
pub(super) struct EpfFloor {
    pub scheme: String,
    pub monthly_minor: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FloorChoice {
    Monthly,
    Actual,
}

impl FloorChoice {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Monthly => "Apply full monthly minimum",
            Self::Actual => "Use eligible wages (full monthly minimum does not apply)",
        }
    }
}

pub(super) const FLOOR_CHOICES: [(&str, FloorChoice); 2] = [
    ("monthly", FloorChoice::Monthly),
    ("actual", FloorChoice::Actual),
];

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Participation {
    OptOut,
    OtherEmployer,
    ThisEmployer,
}
impl Participation {
    fn parse(choice: &str) -> Result<Self> {
        serde_json::from_value(json!(choice)).map_err(|_| PayrollError::ScheduleChoice)
    }
}

#[derive(Default, Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Election {
    pub profile: String,
    pub employees: BTreeMap<i64, String>,
    pub items: BTreeMap<i64, String>,
    /// The company's pay item code identifies all dated versions.
    pub manual_shares: BTreeMap<String, String>,
    participation: BTreeMap<i64, BTreeMap<String, Participation>>,
    epf_floors: BTreeMap<i64, BTreeMap<String, FloorChoice>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub company_id: i64,
    pub choice: String,
    pub employee_id: Option<i64>,
    pub item_id: Option<i64>,
    pub setting: Option<String>,
    pub effective_on: Option<String>,
}
pub(super) fn valid(value: &Value) -> bool {
    serde_json::from_value::<Election>(value.clone()).is_ok_and(|e| {
        (e.profile.is_empty() || BOOK.profiles.contains_key(&e.profile))
            && e.employees
                .iter()
                .all(|(k, v)| *k > 0 && BOOK.profiles.contains_key(v))
            && e.items
                .iter()
                .all(|(k, v)| *k > 0 && v != &BOOK.ordinary && BOOK.bases.contains_key(v))
            && e.manual_shares.iter().all(|(item, code)| {
                !item.trim().is_empty() && BOOK.bases[&BOOK.ordinary].schemes.contains(code)
            })
            && e.epf_floors.iter().all(|(id, months)| {
                *id > 0
                    && months.keys().all(|on| {
                        on.parse::<Date>()
                            .is_ok_and(|date| date.day() == 1 && date.to_string() == *on)
                    })
            })
            && e.participation.iter().all(|(id, dates)| {
                *id > 0
                    && dates
                        .values()
                        .filter(|&&choice| choice == Participation::OptOut)
                        .count()
                        <= 1
                    && dates.iter().all(|(on, choice)| {
                        on.parse::<Date>().is_ok()
                            && match choice {
                                Participation::OptOut => (BOOK.supplement.opt_out_from.as_str()
                                    ..=BOOK.supplement.opt_out_through.as_str())
                                    .contains(&on.as_str()),
                                _ => on >= &BOOK.supplement.payer_from,
                            }
                    })
            })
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
        let mut bases = json!(self.bases);
        bases
            .as_object_mut()
            .expect("wage bases")
            .remove(&self.ordinary);
        json!({"title":self.title,"currency":self.currency,"countries":self.countries,"profiles":self.profiles,"bases":bases,"schemes":self.bases[&self.ordinary].schemes,"supplement":self.supplement,"epf_floor":self.epf_floor,"epf_floor_choices":FLOOR_CHOICES.map(|(key, choice)| (key, choice.label())),"from":self.revisions.keys().collect::<Vec<_>>(),"through":self.covered_through,"sources":self.sources})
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
        match (
            input.setting.as_deref(),
            input.employee_id,
            input.item_id,
            &input.effective_on,
        ) {
            (None, None, None, None) => {
                if !choice.is_empty() && !BOOK.profiles.contains_key(choice) {
                    return Err(PayrollError::ScheduleChoice);
                }
                election.profile = choice.clone();
                return Ok(election);
            }
            (None, Some(id), None, None) => {
                self.workforce.prove_employee(c, scope, company, id).await?;
                set_choice(&mut election.employees, id, choice);
            }
            (setting @ (None | Some("manual_share")), None, Some(id), None) => {
                let item: Item = store::get(c, scope, company, Kind::Item, id)
                    .await?
                    .ok_or(PayrollError::InvalidItem)?;
                if item.currency != BOOK.currency {
                    return Err(PayrollError::InvalidItem);
                }
                if setting.is_some() {
                    set_choice(&mut election.manual_shares, item.code, choice);
                } else {
                    if choice == &BOOK.ordinary {
                        return Err(PayrollError::ScheduleChoice);
                    }
                    set_choice(&mut election.items, id, choice);
                }
            }
            (Some("epf_floor"), Some(id), None, Some(on)) => {
                self.workforce.prove_employee(c, scope, company, id).await?;
                let month = on
                    .parse::<Date>()
                    .map_err(|_| PayrollError::ScheduleChoice)?;
                if month.day() != 1 {
                    return Err(PayrollError::ScheduleChoice);
                }
                let month = month.to_string();
                if choice.is_empty() {
                    if let Some(months) = election.epf_floors.get_mut(&id) {
                        months.remove(&month);
                        if months.is_empty() {
                            election.epf_floors.remove(&id);
                        }
                    }
                } else {
                    let basis = serde_json::from_value(json!(choice))
                        .map_err(|_| PayrollError::ScheduleChoice)?;
                    election
                        .epf_floors
                        .entry(id)
                        .or_default()
                        .insert(month, basis);
                }
            }
            (Some("participation"), Some(id), None, Some(on)) => {
                self.workforce.prove_employee(c, scope, company, id).await?;
                let on = on
                    .parse::<Date>()
                    .map_err(|_| PayrollError::ScheduleChoice)?
                    .to_string();
                if choice.is_empty() {
                    if let Some(dates) = election.participation.get_mut(&id) {
                        dates.remove(&on);
                        if dates.is_empty() {
                            election.participation.remove(&id);
                        }
                    }
                } else {
                    let selected = Participation::parse(choice)?;
                    let profile = election.employees.get(&id).unwrap_or(&election.profile);
                    if selected == Participation::OptOut
                        && !BOOK.profiles.get(profile).is_some_and(|p| {
                            !p.mandatory_participation
                                && p.schemes.values().any(|code| {
                                    BOOK.revisions.values().any(|r| r.contains_key(code))
                                })
                        })
                    {
                        return Err(PayrollError::ScheduleChoice);
                    }
                    election
                        .participation
                        .entry(id)
                        .or_default()
                        .insert(on, selected);
                }
            }
            _ => return Err(PayrollError::ScheduleChoice),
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
    ) -> Result<()> {
        self.guard(tx, scope, input.company_id, MANAGE).await?;
        let election = self.select_schedule(tx.sql(), scope, input).await?;
        self.settings
            .put(tx, scope, target(input.company_id)?, KEY, json!(election))
            .await?;
        Ok(())
    }
}

fn set_choice<T: Ord>(map: &mut BTreeMap<T, String>, id: T, choice: &str) {
    if choice.is_empty() {
        map.remove(&id);
    } else {
        map.insert(id, choice.to_owned());
    }
}

impl Election {
    pub(super) fn floor_rows(&self) -> impl Iterator<Item = (i64, &str, &str)> {
        self.epf_floors.iter().flat_map(|(&id, months)| {
            months
                .iter()
                .map(move |(month, choice)| (id, month.as_str(), choice.label()))
        })
    }

    pub(super) fn participation_rows(&self) -> impl Iterator<Item = (i64, &str, &str)> {
        self.participation.iter().flat_map(|(&id, dates)| {
            dates.iter().map(move |(on, status)| {
                (
                    id,
                    on.as_str(),
                    match status {
                        Participation::OptOut => "Opted out",
                        Participation::OtherEmployer => "Another employer pays",
                        Participation::ThisEmployer => "This employer pays",
                    },
                )
            })
        })
    }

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
        if period.ends_on > BOOK.covered_through {
            return Err(PayrollError::ScheduleDate);
        }
        let (from, changes) = BOOK
            .revisions
            .range(..=period.starts_on.clone())
            .next_back()
            .ok_or(PayrollError::ScheduleDate)?;
        let mut profiles = BTreeMap::new();
        let mut tables = BTreeMap::new();
        let mut base_tables = BTreeMap::new();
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
                    tables.insert(code.clone(), BOOK.tables.get(code).ok_or(Error::Internal)?);
                    base_tables.insert(new.clone(), code.clone());
                    *code = new.clone();
                }
                tables.insert(code.clone(), BOOK.tables.get(code).ok_or(Error::Internal)?);
            }
            profiles.insert(key, profile);
        }
        let without_supplement: BTreeSet<_> = self
            .participation
            .iter()
            .filter_map(|(id, dates)| {
                let (_, choice) = dates.range(..=period.ends_on.clone()).next_back()?;
                let key = self.employees.get(id).unwrap_or(&self.profile);
                let profile = profiles.get(key)?;
                if !profile
                    .schemes
                    .values()
                    .any(|table| base_tables.contains_key(table))
                {
                    return None;
                }
                match choice {
                    Participation::OtherEmployer => Some(*id),
                    Participation::OptOut if !profile.mandatory_participation => Some(*id),
                    _ => None,
                }
            })
            .collect();
        let mut election = self.clone();
        election.participation.clear();
        election.epf_floors.clear();
        let floor_choices: BTreeMap<_, _> = self
            .epf_floors
            .iter()
            .filter_map(|(id, months)| Some((id, months.get(&period.starts_on)?)))
            .collect();
        Ok(Some(
            json!({"title":BOOK.title,"minor_units":BOOK.minor_units,"from":from,"election":election,"profiles":profiles,"tables":tables,"base_tables":base_tables,"without_supplement":without_supplement,"epf_floor":BOOK.epf_floor,"epf_floor_choices":floor_choices,"bases":BOOK.bases,"ordinary":BOOK.ordinary,"sources":BOOK.sources}),
        ))
    }
}

/// Only the calculation engine needs the frozen company-wide election. Even
/// a table name can reveal a colleague's group when a run has no inputs.
pub(super) fn project_snapshot(snapshot: &mut Value) {
    if let Some(data) = snapshot.get_mut("schedule").and_then(Value::as_object_mut) {
        data.retain(|key, _| matches!(key.as_str(), "title" | "from" | "sources"));
    }
}
