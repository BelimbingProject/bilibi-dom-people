//! One assessment per employee and scheme over already rounded earnings.
//! No live catalogue, setting or employee read enters a calculation.
use crate::{
    replay::{add, decimal},
    schedule::{Basis, Election, Profile, Table},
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
    if let Some(scheme) = policy.election.manual_shares.get(&input.item_id) {
        if policy.table_for(input.employee_id, scheme)?.is_some() {
            return Err(PayrollError::ScheduleConflict);
        }
    }
    Ok(())
}

impl Table {
    fn shares(&self, wages: Decimal, places: u32) -> Result<[Decimal; 2]> {
        let index = self
            .bands
            .partition_point(|[limit, ..]| Decimal::new(*limit, places) < wages);
        if index < self.bands.len() || self.above.is_none() {
            let [_, employer, employee] = *self
                .bands
                .get(index.min(self.bands.len().saturating_sub(1)))
                .ok_or(Error::Internal)?;
            return Ok([
                Decimal::new(employer, places),
                Decimal::new(employee, places),
            ]);
        }
        let [employer, employee] = self.above.ok_or(Error::Internal)?;
        let share = |points| {
            wages
                .checked_mul(Decimal::new(points, 4))
                .ok_or(PayrollError::DecimalRange)
        };
        let own = share(employee)?;
        match self.round_up.as_deref() {
            Some("each") => Ok([share(employer)?.ceil(), own.ceil()]),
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

pub(super) fn apply(
    data: &Value,
    places: bilibi_currency::Places,
    lines: &mut Vec<Value>,
    totals: &mut BTreeMap<i64, [Decimal; 3]>,
) -> Result<()> {
    let frozen: Frozen = store::decode(data.clone())?;
    if frozen.minor_units != places.get() {
        return Err(PayrollError::UnknownCurrency);
    }
    let policy = &frozen.election;
    let mut bases = BTreeMap::new();
    for line in lines.iter().filter(|l| l["direction"] == "earning") {
        let employee = line["employee_id"].as_i64().ok_or(Error::Internal)?;
        let item = line["item_id"].as_i64().ok_or(Error::Internal)?;
        let basis = policy.items.get(&item).unwrap_or(&frozen.ordinary);
        let amount = decimal(line["amount"].as_str().ok_or(Error::Internal)?)?;
        for code in &frozen.bases.get(basis).ok_or(Error::Internal)?.schemes {
            let wages = bases.entry((employee, code)).or_insert(Decimal::ZERO);
            *wages = add(*wages, amount)?;
        }
    }
    for ((employee, code), wages) in bases {
        if wages.is_zero() {
            continue;
        }
        let Some(table) = frozen.table_for(employee, code)? else {
            continue;
        };
        let [employer, employee_share] = frozen
            .tables
            .get(table)
            .ok_or(Error::Internal)?
            .shares(wages, places.get())?;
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
            lines.push(json!({"employee_id":employee,"item_code":code,"statutory_code":code,"table":table,"wages":places.check(wages).map_err(|_|PayrollError::DecimalRange)?.to_string(),"direction":direction,"amount":value}));
        }
    }
    Ok(())
}
