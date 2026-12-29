//! One earning per employee and local day, regardless of which source was chosen.
use crate::{
    input, replay,
    store::{self, Kind},
    *,
};
use bilibi_people_attendance::{PayDay, TimeSource};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TimeInput {
    pub company_id: i64,
    pub run_id: i64,
    pub item_id: i64,
    pub employee_ids: Vec<i64>,
    pub basis: String,
    #[serde(default)]
    pub alternate_days: Vec<AlternateDay>,
    pub expected: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AlternateDay {
    pub employee_id: i64,
    pub date: String,
}

pub(crate) fn sources(basis: &str) -> Result<(TimeSource, TimeSource, bool)> {
    let hourly = basis.ends_with("_hours");
    let roster = TimeSource::Roster { hourly };
    match basis {
        "clock_hours" | "clock_days" => Ok((TimeSource::Clock, roster, hourly)),
        "roster_hours" | "roster_days" => Ok((roster, TimeSource::Clock, hourly)),
        _ => Err(problem("Choose clocked time or published shifts.")),
    }
}

pub(crate) struct TimePlan {
    pub preview: Value,
    additions: Vec<Value>,
}

fn problem(message: &str) -> PayrollError {
    PayrollError::Time(message.to_owned())
}

/// A stored ISO date as pages write it.
fn day_text(date: &str) -> String {
    date.parse::<Date>().map_or_else(
        |_| date.to_owned(),
        |date| bilibi_datetime::DisplayContext::anonymous().render_date(date),
    )
}

pub(crate) fn run_dates(run: &Run) -> Result<(Date, Date)> {
    let period: Period = store::decode(run.snapshot["period"].clone())?;
    Ok((
        period.starts_on.parse().map_err(|_| Error::Internal)?,
        period.ends_on.parse().map_err(|_| Error::Internal)?,
    ))
}

fn time_key(employee: i64, date: impl std::fmt::Display) -> String {
    format!("time:{employee}:{date}")
}

// References are unique company-wide. A manual line for a different employee
// or date can still take the key needed by a later import.
pub(super) fn is_time_key(key: &str) -> bool {
    let Some((employee, date)) = key.strip_prefix("time:").and_then(|s| s.split_once(':')) else {
        return false;
    };
    matches!((employee.parse::<i64>(), date.parse::<Date>()),
        (Ok(id), Ok(day)) if id > 0 && key == time_key(id, day))
}

// Attendance checks each source separately. An overnight punch and a shift
// on the following date can still cover the same time in this very import.
fn mixed_overlap(days: &[(PayDay, TimeSource)]) -> Option<(i64, &str)> {
    let mut spans = vec![];
    for (day, source) in days {
        for &(start, end) in &day.spans {
            spans.push((
                day.employee_id,
                start,
                end,
                matches!(source, TimeSource::Clock),
                &day.on_date,
            ));
        }
    }
    spans.sort_unstable();
    let mut ends = BTreeMap::<(i64, bool), i64>::new();
    for (employee, start, end, clock, date) in spans {
        if ends
            .get(&(employee, !clock))
            .is_some_and(|last| *last > start)
        {
            return Some((employee, date));
        }
        ends.entry((employee, clock))
            .and_modify(|last| *last = (*last).max(end))
            .or_insert(end);
    }
    None
}

impl Payroll {
    /// Who a time refusal is about, labelled as the run's employee picker is.
    /// A selection holds up to 100 people, so beyond four name three and count
    /// the rest.
    async fn time_names(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        ids: &[i64],
    ) -> Result<String> {
        let shown = if ids.len() > 4 { &ids[..3] } else { ids };
        let labels = self
            .workforce
            .employment_labels(client, scope, company, shown)
            .await?;
        let mut names: Vec<_> = labels.into_values().map(|(label, _)| label).collect();
        names.sort();
        if shown.len() < ids.len() {
            names.push(format!("{} others", ids.len() - shown.len()));
        }
        let last = names.pop().ok_or(PayrollError::EmployeeNotFound)?;
        Ok(if names.is_empty() {
            last
        } else {
            format!("{} and {last}", names.join(", "))
        })
    }

    pub(crate) async fn time_days(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        run: &Run,
        ids: &[i64],
        source: TimeSource,
    ) -> Result<Vec<PayDay>> {
        self.attendance
            .pay_days_on(client, scope, company, ids, run_dates(run)?, source)
            .await
            .map_err(|e| match e {
                bilibi_people_attendance::AttendanceError::NotFound => {
                    problem("Choose employees who work in this company.")
                }
                other => other.into(),
            })
    }

    pub(crate) async fn time_plan(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        input: &TimeInput,
    ) -> Result<TimePlan> {
        let company = input.company_id;
        self.authorize(client, scope, company, MANAGE).await?;
        self.authorize(client, scope, company, VIEW).await?;
        let run = self.run_on(client, scope, company, input.run_id).await?;
        if store::one_for_run::<Calculation>(client, scope, company, Kind::Calculation, run.id)
            .await?
            .is_some()
        {
            return Err(problem("Choose a run that has not been calculated."));
        }
        let ids = &input.employee_ids;
        let mut missing = ids.iter().copied().collect::<BTreeSet<_>>();
        if !(1..=100).contains(&ids.len())
            || missing.len() != ids.len()
            || ids.iter().any(|id| *id <= 0)
        {
            return Err(problem("Choose 1 to 100 employees."));
        }
        let (source, alternate, hourly) = sources(&input.basis)?;
        let items: Vec<Item> = store::decode(run.snapshot["items"].clone())?;
        let selected = items
            .iter()
            .find(|i| i.id == input.item_id)
            .ok_or_else(|| problem("Choose a pay item from this run."))?;
        // The run freezes one currency and setup forbids overlapping versions of a code.
        let versions: Vec<_> = items.iter().filter(|i| i.code == selected.code).collect();
        let mut overrides = BTreeSet::new();
        for choice in &input.alternate_days {
            if !missing.contains(&choice.employee_id)
                || !overrides.insert((choice.employee_id, choice.date.clone()))
            {
                return Err(problem("Choose each date once for a selected employee."));
            }
        }
        let mut days: Vec<_> = self
            .time_days(client, scope, company, &run, ids, source)
            .await?
            .into_iter()
            .filter(|day| !overrides.contains(&(day.employee_id, day.on_date.clone())))
            .map(|day| (day, source))
            .collect();
        if !overrides.is_empty() {
            for day in self
                .time_days(client, scope, company, &run, ids, alternate)
                .await?
            {
                if overrides.remove(&(day.employee_id, day.on_date.clone())) {
                    days.push((day, alternate));
                }
            }
            if let Some((employee, date)) = overrides.first() {
                let who = self
                    .time_names(client, scope, company, &[*employee])
                    .await?;
                return Err(problem(&format!(
                    "Choose another source for {who} on {}.",
                    day_text(date)
                )));
            }
            days.sort_by(|(a, _), (b, _)| {
                (a.employee_id, &a.on_date).cmp(&(b.employee_id, &b.on_date))
            });
            if let Some((employee, date)) = mixed_overlap(&days) {
                let who = self.time_names(client, scope, company, &[employee]).await?;
                return Err(problem(&format!(
                    "Choose different hours for {who} on {} because the shift and punches overlap.",
                    day_text(date)
                )));
            }
        }
        let rates = replay::frozen_rates(&run.snapshot)?;
        let places = self.places(client, scope, &run.currency).await?;
        let keys: Vec<_> = days
            .iter()
            .map(|(d, _)| time_key(d.employee_id, &d.on_date))
            .collect();
        let prior = store::time_contributions(client, scope, company, &keys, ids).await?;
        let by_key: BTreeMap<_, _> = prior
            .iter()
            .map(|entry| (entry.record.source_key.as_str(), entry))
            .collect();
        let mut paid_spans = BTreeMap::<i64, Vec<(i64, i64)>>::new();
        for entry in &prior {
            if let Some(spans) = &entry.spans {
                paid_spans
                    .entry(entry.record.employee_id)
                    .or_default()
                    .extend_from_slice(spans);
            }
        }
        let mut additions = vec![];
        // Bind the review to the same records without exposing their IDs in evidence.
        let mut source_ids = vec![];
        let mut lines = vec![];
        let mut amount = Decimal::ZERO;
        for ((day, source), key) in days.into_iter().zip(keys) {
            missing.remove(&day.employee_id);
            let date = &day.on_date;
            let Some(minutes) = day.minutes else {
                let who = self
                    .time_names(client, scope, company, &[day.employee_id])
                    .await?;
                let on = day_text(date);
                return Err(match source {
                    TimeSource::Clock => PayrollError::Punches {
                        message: format!("Check the punches for {who} on {on} before adding time."),
                        employee_id: day.employee_id,
                        date: date.clone(),
                    },
                    TimeSource::Roster { .. } if day.spans.is_empty() => problem(&format!(
                        "Use punches or change the shift skipped by the clock change for {who} on {on}."
                    )),
                    TimeSource::Roster { .. } => problem(&format!(
                        "Check the overlapping published shift for {who} on {on} before adding time."
                    )),
                });
            };
            let item = versions
                .iter()
                .find(|item| {
                    input::covers(
                        &item.effective_from,
                        item.effective_to.as_deref(),
                        date,
                        Some(date),
                    )
                })
                .ok_or_else(|| {
                    problem(&format!(
                        "Choose a pay item that covers {}.",
                        day_text(date)
                    ))
                })?;
            let rate = replay::frozen_rate(&rates, item, day.employee_id, date);
            let units = if hourly {
                if minutes == 0 {
                    let who = self
                        .time_names(client, scope, company, &[day.employee_id])
                        .await?;
                    let message = format!(
                        "Check the time for {who} on {} before adding hourly pay.",
                        day_text(date)
                    );
                    return Err(match source {
                        TimeSource::Clock => PayrollError::Punches {
                            message,
                            employee_id: day.employee_id,
                            date: date.clone(),
                        },
                        TimeSource::Roster { .. } => problem(&message),
                    });
                }
                // money-rounding: These are hours in numeric(20,6). Pay uses exact minutes and currency places.
                bilibi_currency::Places::new(6)
                    .line(Decimal::from(minutes) / Decimal::from(60), Decimal::ONE)
                    .ok_or(PayrollError::DecimalRange)?
            } else {
                Decimal::ONE
            };
            let hourly_minutes = hourly.then_some(minutes);
            let paid = replay::line_amount(places, replay::decimal(rate)?, units, hourly_minutes)?;
            let (origin, source_key) = match source {
                TimeSource::Clock => ("Attendance", "clock"),
                TimeSource::Roster { .. } => ("Published shift", "roster"),
            };
            let evidence = if hourly {
                format!("{origin} · hourly")
            } else {
                format!("{origin} · daily")
            };
            if let Some(entry) = by_key.get(key.as_str()) {
                let old = &entry.record;
                if old.run_id != run.id
                    || old.item_id != item.id
                    || old.evidence != evidence
                    || old.employee_id != day.employee_id
                    || old.on_date != *date
                    || old.direction != "earning"
                    || old.hourly_minutes != hourly_minutes
                    || replay::decimal(&old.units)? != units
                    || entry
                        .spans
                        .as_ref()
                        .is_some_and(|spans| *spans != day.spans)
                {
                    let who = self
                        .time_names(client, scope, company, &[day.employee_id])
                        .await?;
                    return Err(problem(&format!(
                        "Time for {who} on {} is already in run #{} with different details.",
                        day_text(date),
                        old.run_id
                    )));
                }
                continue;
            }
            if paid_spans.get(&day.employee_id).is_some_and(|prior| {
                day.spans.iter().any(|&(start, end)| {
                    prior
                        .iter()
                        .any(|&(paid_start, paid_end)| start < paid_end && paid_start < end)
                })
            }) {
                let who = self
                    .time_names(client, scope, company, &[day.employee_id])
                    .await?;
                return Err(problem(&format!(
                    "Time for {who} on {} overlaps time already added to payroll.",
                    day_text(date)
                )));
            }
            amount = replay::add(amount, paid)?;
            source_ids.push(day.source_id);
            lines.push(json!({"employee_id":day.employee_id,"date":date,"source":source_key,"minutes":minutes,"rate":rate,"amount":paid.to_string(),"evidence":evidence}));
            additions.push(
                json!({"run_id":run.id,"employee_id":day.employee_id,"item_id":item.id,
                "source_key":key,"evidence":evidence,"on_date":date,"units":units.to_string(),
                "hourly_minutes":hourly_minutes,"paid_time_spans":day.spans,"direction":"earning"}),
            );
        }
        if !missing.is_empty() {
            let missing: Vec<_> = missing.into_iter().collect();
            let who = self.time_names(client, scope, company, &missing).await?;
            return Err(match source {
                TimeSource::Clock => PayrollError::Punches {
                    message: format!("Check that {who} clocked in during this period."),
                    employee_id: missing[0],
                    date: run_dates(&run)?.0.to_string(),
                },
                TimeSource::Roster { .. } => {
                    problem(&format!("Publish shifts for {who} in this period."))
                }
            });
        }
        self.check_intake_settlement(client, scope, company, &run, &additions)
            .await?;
        let expected = replay::digest(&json!([
            company,
            run.id,
            selected.id,
            input.basis,
            input.alternate_days,
            lines,
            source_ids,
            additions
        ]));
        if input.expected.as_ref().is_some_and(|e| *e != expected) {
            return Err(problem(
                "Time changed. Check the new amount before adding it.",
            ));
        }
        let amount = places
            .check(amount)
            .map_err(|_| PayrollError::DecimalRange)?;
        Ok(TimePlan {
            preview: json!({"company_id":company,"run_id":run.id,"item":selected.code,
            "basis":input.basis,"currency":run.currency,"amount":amount.to_string(),
            "days":lines.len(),"lines":lines,"expected":expected}),
            additions,
        })
    }

    pub(crate) async fn add_time_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &TimeInput,
    ) -> Result<Value> {
        self.guard(tx, scope, input.company_id, MANAGE).await?;
        if input.expected.is_none() {
            return Err(problem("Review the amount before adding time."));
        }
        let mut plan = self.time_plan(tx.sql(), scope, input).await?;
        for data in plan.additions {
            let _: Contribution =
                store::insert(tx, scope, input.company_id, Kind::Contribution, data).await?;
        }
        plan.preview
            .as_object_mut()
            .ok_or(Error::Internal)?
            .remove("expected");
        Ok(plan.preview)
    }
}
