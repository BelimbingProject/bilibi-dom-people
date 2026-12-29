//! One assessment per employee and scheme over already rounded earnings.
//! No live catalogue, setting or employee read enters a calculation.
use crate::{
    replay::{add, decimal},
    schedule::{Basis, Election, EpfFloor, FloorChoice, Profile, Table},
    store, PayrollError, Result,
};
use bilibi_database::Error;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Frozen {
    minor_units: u32,
    election: Election,
    profiles: BTreeMap<String, Profile>,
    tables: BTreeMap<String, Table>,
    bases: BTreeMap<String, Basis>,
    ordinary: String,
    #[serde(default)]
    base_tables: BTreeMap<String, String>,
    #[serde(default)]
    without_supplement: BTreeSet<i64>,
    epf_floor: Option<EpfFloor>,
    #[serde(default)]
    epf_floor_choices: BTreeMap<i64, FloorChoice>,
}

impl Frozen {
    fn table_for(&self, employee: i64, scheme: &str) -> Result<Option<&str>> {
        let policy = &self.election;
        let profile = policy.employees.get(&employee).unwrap_or(&policy.profile);
        let schemes = &self.profiles.get(profile).ok_or(Error::Internal)?.schemes;
        Ok(schemes.get(scheme).map(|table| {
            if self.without_supplement.contains(&employee) {
                self.base_tables.get(table).unwrap_or(table).as_str()
            } else {
                table.as_str()
            }
        }))
    }
}

pub(super) fn check_manual_share(run: &crate::Run, input: &crate::NewContribution) -> Result<()> {
    if !matches!(input.direction.as_str(), "deduction" | "employer") {
        return Ok(());
    }
    let Some(schedule) = run.snapshot.get("schedule") else {
        return Ok(());
    };
    let policy: Frozen = store::decode(schedule.clone())?;
    let code = run.snapshot["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == input.item_id))
        .and_then(|item| item["code"].as_str())
        .ok_or(PayrollError::IntakeUnavailable)?;
    if let Some(scheme) = policy.election.manual_shares.get(code) {
        if policy.table_for(input.employee_id, scheme)?.is_some() {
            return Err(PayrollError::ScheduleConflict);
        }
    }
    Ok(())
}

impl Table {
    fn shares(&self, wages: Decimal, bonus: Decimal, places: u32) -> Result<[Decimal; 2]> {
        let crossing = self.bonus_crossing.and_then(|[ceiling, points]| {
            let ceiling = Decimal::new(ceiling, places);
            (wages > ceiling && wages - bonus <= ceiling).then_some(points)
        });
        let share = |points| {
            wages
                .checked_mul(Decimal::new(points, 4))
                .ok_or(PayrollError::DecimalRange)
        };
        let index = self
            .bands
            .partition_point(|[limit, ..]| Decimal::new(*limit, places) < wages);
        if index < self.bands.len() || self.above.is_none() {
            let [_, employer, employee] = *self
                .bands
                .get(index.min(self.bands.len().saturating_sub(1)))
                .ok_or(Error::Internal)?;
            // The employee stays in the published band. Its whole-ringgit
            // amount makes rounding the employer balance equivalent to
            // rounding the combined remittance up once.
            let employer = match crossing {
                Some(rate) => share(rate)?.ceil(),
                None => Decimal::new(employer, places),
            };
            return Ok([employer, Decimal::new(employee, places)]);
        }
        let [employer, employee] = self.above.ok_or(Error::Internal)?;
        let employer = crossing.unwrap_or(employer);
        let own = share(employee)?;
        match self.round_up.as_deref() {
            Some("total") => {
                // Round the remittance once. Charge only the employee's
                // percentage to cents, leaving the balance to the employer.
                let total = share(employer + employee)?.ceil();
                let deduction = bilibi_locale::round_money(own, places);
                Ok([total - deduction, deduction])
            }
            _ => Err(Error::Internal.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FloorAnswer {
    pub employee_id: i64,
    pub choice: FloorChoice,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Floors {
    pub questions: BTreeMap<i64, (Decimal, Decimal)>,
    pub answers: BTreeMap<i64, FloorChoice>,
}

impl Floors {
    pub fn complete(&self) -> bool {
        self.questions.keys().eq(self.answers.keys())
    }

    pub fn selections(&self) -> Vec<FloorAnswer> {
        self.answers
            .iter()
            .map(|(&employee_id, &choice)| FloorAnswer {
                employee_id,
                choice,
            })
            .collect()
    }
}

pub(super) fn apply(
    data: &Value,
    places: bilibi_currency::Places,
    lines: &mut Vec<Value>,
    totals: &mut BTreeMap<i64, [Decimal; 3]>,
    floors: &mut Floors,
) -> Result<()> {
    let frozen: Frozen = store::decode(data.clone())?;
    if frozen.minor_units != places.get() {
        return Err(PayrollError::UnknownCurrency);
    }
    let policy = &frozen.election;
    let mut bases = BTreeMap::new();
    for line in lines.iter().filter(|l| l["direction"] == "earning") {
        let employee = line["employee_id"].as_i64().ok_or(Error::Internal)?;
        if let Some(floor) = &frozen.epf_floor {
            bases.entry((employee, &floor.scheme)).or_default();
        }
        let item = line["item_id"].as_i64().ok_or(Error::Internal)?;
        let basis = policy.items.get(&item).unwrap_or(&frozen.ordinary);
        let amount = decimal(line["amount"].as_str().ok_or(Error::Internal)?)?;
        let basis = frozen.bases.get(basis).ok_or(Error::Internal)?;
        for code in &basis.schemes {
            let (wages, bonus) = bases
                .entry((employee, code))
                .or_insert((Decimal::ZERO, Decimal::ZERO));
            *wages = add(*wages, amount)?;
            if basis.bonus {
                *bonus = add(*bonus, amount)?;
            }
        }
    }
    if let Some(floor) = &frozen.epf_floor {
        for (&employee, choice) in &frozen.epf_floor_choices {
            if matches!(choice, FloorChoice::Monthly) && totals.contains_key(&employee) {
                bases.entry((employee, &floor.scheme)).or_default();
            }
        }
    }
    for ((employee, code), (wages, bonus)) in bases {
        let Some(table) = frozen.table_for(employee, code)? else {
            continue;
        };
        let wages = if let Some(floor) = frozen
            .epf_floor
            .as_ref()
            .filter(|floor| floor.scheme == *code)
        {
            let minimum = Decimal::new(floor.monthly_minor, places.get());
            // A choice made at setup is final. Only ask for uncovered shortfalls.
            let choice = frozen.epf_floor_choices.get(&employee).or_else(|| {
                if wages < minimum {
                    floors.questions.insert(employee, (wages, minimum));
                    floors.answers.get(&employee)
                } else {
                    None
                }
            });
            if matches!(choice, Some(FloorChoice::Monthly)) {
                wages.max(minimum)
            } else {
                wages
            }
        } else {
            wages
        };
        if wages.is_zero() {
            continue;
        }
        let [employer, employee_share] =
            frozen
                .tables
                .get(table)
                .ok_or(Error::Internal)?
                .shares(wages, bonus, places.get())?;
        let sums = totals.get_mut(&employee).ok_or(Error::Internal)?;
        for (direction, index, amount) in
            [("deduction", 1, employee_share), ("employer", 2, employer)]
        {
            if amount.is_zero() {
                continue;
            }
            sums[index] = add(sums[index], amount)?;
            let value = places
                .check(amount)
                .map_err(|_| PayrollError::DecimalRange)?
                .to_string();
            lines.push(json!({"employee_id":employee,"item_code":code,"statutory_code":code,"wages":places.check(wages).map_err(|_|PayrollError::DecimalRange)?.to_string(),"direction":direction,"amount":value}));
        }
    }
    Ok(())
}
