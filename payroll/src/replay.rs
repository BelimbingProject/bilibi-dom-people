//! Bilimbi Payroll.Replay: pure arithmetic over frozen data, no live reads.
//! A line is rounded once to its currency's units and totals add rounded lines
//! (ADR 48). Version 1 results, calculated before that rule, are kept as they
//! are: nothing here runs again for a calculated run.
use crate::{Contribution, EmployeeRate, Item, PayrollError, Result, Run};
use bilibi_currency::Places;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SCALE: u32 = 12;
/// The calculation rules a result was made with.
pub(crate) const VERSION: u32 = 2;
/// Rust Decimal arithmetic can silently reduce scale on overflow. Work on
/// integer mantissas instead and require the entire twelve-place result to fit.
fn at_scale(value: Decimal, scale: u32) -> Result<i128> {
    let value = value.normalize();
    if value.scale() > scale {
        return Err(PayrollError::DecimalRange);
    }
    value
        .mantissa()
        .checked_mul(10_i128.pow(scale - value.scale()))
        .ok_or(PayrollError::DecimalRange)
}
fn fixed(mantissa: i128) -> Result<Decimal> {
    Decimal::try_from_i128_with_scale(mantissa, SCALE).map_err(|_| PayrollError::DecimalRange)
}
/// The exact product, refused when it does not fit twelve places.
pub(crate) fn multiply(rate: Decimal, units: Decimal) -> Result<Decimal> {
    let a = at_scale(rate, 6)?;
    let b = at_scale(units, 6)?;
    fixed(a.checked_mul(b).ok_or(PayrollError::DecimalRange)?)
}
pub(crate) fn add(a: Decimal, b: Decimal) -> Result<Decimal> {
    fixed(
        at_scale(a, SCALE)?
            .checked_add(at_scale(b, SCALE)?)
            .ok_or(PayrollError::DecimalRange)?,
    )
}
pub(crate) fn amount(text: &str) -> Result<Decimal> {
    let value = Decimal::from_str_exact(text).map_err(|_| PayrollError::DecimalRange)?;
    fixed(at_scale(value, SCALE)?)
}
pub(crate) fn decimal(text: &str) -> Result<Decimal> {
    Decimal::from_str_exact(text).map_err(|_| PayrollError::DecimalRange)
}
/// Multiply before dividing. Rounding 1/60 to six decimal hours first can
/// change a half-cent into a smaller amount.
pub(crate) fn line_amount(
    places: Places,
    price: Decimal,
    units: Decimal,
    minutes: Option<i32>,
) -> Result<Decimal> {
    multiply(price, units)?;
    match minutes {
        Some(minutes) => price
            .checked_mul(Decimal::from(minutes))
            .and_then(|v| v.checked_div(Decimal::from(60)))
            .and_then(|v| places.line(Decimal::ONE, v)),
        None => places.line(units, price),
    }
    .ok_or(PayrollError::DecimalRange)
}
pub(crate) fn calculate(run: &Run, inputs: &[Contribution], places: Places) -> Result<Value> {
    let items: Vec<Item> = crate::store::decode(run.snapshot["items"].clone())?;
    // Runs frozen before employee rates existed carry no key; they keep the item rate.
    let rates: Vec<EmployeeRate> = match run.snapshot.get("employee_rates") {
        Some(value) if !value.is_null() => crate::store::decode(value.clone())?,
        _ => Vec::new(),
    };
    let mut lines = Vec::new();
    let mut totals: BTreeMap<i64, [Decimal; 3]> = BTreeMap::new();
    for input in inputs {
        let item = items
            .iter()
            .find(|i| i.id == input.item_id)
            .ok_or(PayrollError::IntakeUnavailable)?;
        let units = decimal(&input.units)?;
        // The employee's own rate in force on the contribution's date wins
        // over the item's.
        let rate = rates
            .iter()
            .find(|r| in_force(r, input.employee_id, input.item_id, &input.on_date))
            .map(|r| r.rate.as_str())
            .unwrap_or(&item.amount);
        let paid = line_amount(places, decimal(rate)?, units, input.hourly_minutes)?;
        let mut line = serde_json::to_value(input).map_err(|_| bilibi_database::Error::Internal)?;
        line["item_code"] = json!(item.code);
        line["rate"] = json!(rate);
        line["amount"] = json!(paid.to_string());
        lines.push(line);
        let index = match input.direction.as_str() {
            "earning" => 0,
            "deduction" => 1,
            "employer" => 2,
            _ => return Err(PayrollError::IntakeUnavailable),
        };
        let sums = totals
            .entry(input.employee_id)
            .or_insert([Decimal::ZERO; 3]);
        sums[index] = add(sums[index], paid)?;
    }
    // Sums of rounded lines, written with the currency's decimals.
    let total = |sum: Decimal| {
        places
            .check(sum)
            .map(|sum| sum.to_string())
            .map_err(|_| PayrollError::DecimalRange)
    };
    let totals = totals
        .into_iter()
        .map(|(employee, [earning, deduction, employer])| {
            Ok(json!({"employee_id":employee,"earning":total(earning)?,"deduction":total(deduction)?,"employer":total(employer)?,"net":total(add(earning,-deduction)?)?}))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"version":VERSION,"lines":lines,"totals":totals}))
}
/// A rate version covers this employee, item and date.
pub(crate) fn in_force(rate: &EmployeeRate, employee_id: i64, item_id: i64, on_date: &str) -> bool {
    rate.employee_id == employee_id
        && rate.item_id == item_id
        && rate.effective_from.as_str() <= on_date
        && rate.effective_to.as_deref().is_none_or(|to| on_date <= to)
}

/// The frozen employee rate for one contribution date, if the snapshot has one.
pub(crate) fn frozen_rate(
    snapshot: &Value,
    employee_id: i64,
    item_id: i64,
    on_date: &str,
) -> Result<Option<String>> {
    let rates: Vec<EmployeeRate> = match snapshot.get("employee_rates") {
        Some(value) if !value.is_null() => crate::store::decode(value.clone())?,
        _ => Vec::new(),
    };
    Ok(rates
        .iter()
        .find(|r| in_force(r, employee_id, item_id, on_date))
        .map(|r| r.rate.clone()))
}

/// Explicitly sort at every object level, even if another crate enables
/// serde_json/preserve_order later. Arrays retain their documented order.
pub(crate) fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<_, _> = map.iter().collect();
            let pairs = ordered
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).expect("string JSON"),
                        canonical(v)
                    )
                })
                .collect::<Vec<_>>();
            format!("{{{}}}", pairs.join(","))
        }
        Value::Array(values) => format!(
            "[{}]",
            values.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        _ => value.to_string(),
    }
}
pub(crate) fn digest(value: &Value) -> String {
    Sha256::digest(canonical(value).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
