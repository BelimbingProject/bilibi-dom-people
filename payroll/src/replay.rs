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
#[derive(Clone, Debug)]
pub(crate) struct Preview {
    pub result: Value,
    pub floors: crate::assessment::Floors,
}

pub(crate) fn calculate(
    run: &Run,
    inputs: &[Contribution],
    places: Places,
    answers: &[crate::assessment::FloorAnswer],
) -> Result<Preview> {
    let mut floors = crate::assessment::Floors::default();
    for answer in answers {
        if floors
            .answers
            .insert(answer.employee_id, answer.choice)
            .is_some()
        {
            return Err(PayrollError::EpfMinimumBasis);
        }
    }
    let items: Vec<Item> = crate::store::decode(run.snapshot["items"].clone())?;
    let rates = frozen_rates(&run.snapshot)?;
    let mut lines = Vec::new();
    let mut totals: BTreeMap<i64, [Decimal; 3]> = BTreeMap::new();
    for input in inputs {
        let item = items
            .iter()
            .find(|i| i.id == input.item_id)
            .ok_or(PayrollError::IntakeUnavailable)?;
        let units = decimal(&input.units)?;
        let rate = frozen_rate(&rates, item, input.employee_id, &input.on_date);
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
    if let Some(schedule) = run.snapshot.get("schedule") {
        crate::assessment::apply(schedule, places, &mut lines, &mut totals, &mut floors)?;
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
    Ok(Preview {
        result: json!({"version":VERSION,"lines":lines,"totals":totals}),
        floors,
    })
}
pub(crate) fn frozen_rates(snapshot: &Value) -> Result<Vec<EmployeeRate>> {
    match snapshot.get("employee_rates") {
        Some(value) if !value.is_null() => crate::store::decode(value.clone()),
        _ => Ok(Vec::new()),
    }
}

pub(crate) fn frozen_rate<'a>(
    rates: &'a [EmployeeRate],
    item: &'a Item,
    employee_id: i64,
    on_date: &str,
) -> &'a str {
    rates
        .iter()
        .find(|rate| {
            rate.employee_id == employee_id
                && rate.item_id == item.id
                && rate.effective_from.as_str() <= on_date
                && rate.effective_to.as_deref().is_none_or(|to| on_date <= to)
        })
        .map_or(item.amount.as_str(), |rate| rate.rate.as_str())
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
