//! Bilimbi Payroll.create_run: stable frozen definitions and unmapped sources.
use crate::{
    input,
    setup::rule_overlaps,
    store::{self, Kind},
    *,
};
use bilibi_database::{Db, MutationTransaction};
use serde_json::{json, Value};
use std::collections::BTreeSet;
/// Review receipt for one company, period, currency and contribution election.
pub struct FreezeReview {
    company: i64,
    currency: String,
    pub period: Period,
    pub country: String,
    pub(super) expected: String,
    pub schedule_label: String,
    schedule: Option<Value>,
}

impl Payroll {
    pub(super) async fn review_freeze(
        &self,
        c: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        period_id: i64,
        currency: &str,
    ) -> Result<FreezeReview> {
        self.authorize(c, scope, company, MANAGE).await?;
        self.workforce
            .company(c, scope, company)
            .await?
            .require_current()
            .map_err(|e| PayrollError::NotCurrent(e.0))?;
        let (country, currencies) = self.configuration(c, scope, company).await?;
        if country.trim().is_empty() || !currencies.iter().any(|v| v == currency) {
            return Err(PayrollError::RunUnavailable);
        }
        let places = self.places(c, scope, currency).await?;
        let period = self.period_on(c, scope, company, period_id).await?;
        let runs = self.runs_on(c, scope, company).await?;
        if runs
            .iter()
            .any(|r| r.period_id == period_id && r.currency == currency)
        {
            return Err(PayrollError::RunUnavailable);
        }
        let election = self.election(c, scope, company).await?;
        let schedule = election.freeze(&country, currency, &period)?;
        let schedule_label = match &schedule {
            Some(data) => {
                // Legacy item codes and historical settlements must retain
                // their original identity, even after a version has expired.
                let items: Vec<Item> = store::list(c, scope, company, Kind::Item).await?;
                if items.iter().any(|i| input::reserved_code(&i.code)) {
                    return Err(PayrollError::ReservedCode);
                }
                if data["minor_units"].as_u64() != Some(u64::from(places.get())) {
                    return Err(PayrollError::UnknownCurrency);
                }
                let mut label = format!(
                    "{} · {}",
                    schedule::BOOK.title,
                    schedule::BOOK.profiles[&election.profile].label
                );
                for (count, kind) in [
                    (election.employees.len(), "employee groups"),
                    (
                        data["without_supplement"].as_array().map_or(0, Vec::len),
                        "participation exceptions",
                    ),
                    (election.items.len(), "wage bases"),
                    (
                        data["epf_floor_choices"]
                            .as_object()
                            .map_or(0, |choices| choices.len()),
                        "EPF minimum choices",
                    ),
                    (election.manual_shares.len(), "manual shares"),
                ] {
                    if count > 0 {
                        label.push_str(&format!(" · {kind} ({count})"));
                    }
                }
                label
            }
            None => "Manual contributions".into(),
        };
        let expected = replay::digest(&json!([company, currency, country, period, schedule]));
        Ok(FreezeReview {
            company,
            currency: currency.to_owned(),
            period,
            country,
            expected,
            schedule_label,
            schedule,
        })
    }

    /// Review what will be locked. The receipt is checked again under the company lock.
    pub async fn preview_freeze(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        period_id: i64,
        currency: &str,
    ) -> Result<FreezeReview> {
        let c = db.get().await.map_err(Error::from)?;
        self.review_freeze(&**c, scope, company, period_id, currency)
            .await
    }

    /// Freeze the reviewed period and currency once.
    pub async fn freeze_setup(
        &self,
        db: &mut Db,
        scope: &Scope,
        review: FreezeReview,
    ) -> Result<Run> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.freeze_setup"))
            .await?;
        let mut run = self
            .freeze_setup_in(
                &mut tx,
                scope,
                review.company,
                review.period.id,
                &review.currency,
                &review.expected,
            )
            .await?;
        tx.commit().await?;
        schedule::project_snapshot(&mut run.snapshot);
        Ok(run)
    }
    pub(crate) async fn freeze_setup_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        period_id: i64,
        currency: &str,
        expected: &str,
    ) -> Result<Run> {
        self.guard(tx, scope, company, MANAGE).await?;
        let review = self
            .review_freeze(tx.sql(), scope, company, period_id, currency)
            .await?;
        if expected != review.expected {
            return Err(PayrollError::ScheduleChanged);
        }
        let FreezeReview {
            period,
            country,
            schedule,
            ..
        } = review;
        let mut sources = self.sources_on(tx.sql(), scope, company).await?;
        let from = period.starts_on.parse().map_err(|_| Error::Internal)?;
        let to = period.ends_on.parse().map_err(|_| Error::Internal)?;
        let mut requested = BTreeSet::new();
        for id in self
            .leave
            .requested_type_ids_on(tx.sql(), scope, company, from, to)
            .await?
        {
            requested.insert(("leave".to_owned(), id.to_string()));
        }
        for id in self
            .claims
            .requested_claim_type_ids_on(tx.sql(), scope, company, from, to)
            .await?
        {
            requested.insert(("claims".to_owned(), id.to_string()));
        }
        let rules = self
            .attendance
            .list_allowance_rules_on(tx.sql(), scope, company)
            .await?;
        let rules: Vec<_> = rules
            .iter()
            .filter(|r| rule_overlaps(r, &period.starts_on, Some(&period.ends_on)))
            .collect();
        let mut attendance_sources = Vec::new();
        for rule in rules.iter().filter(|r| r.currency == currency) {
            if !attendance_sources
                .iter()
                .any(|v: &Source| v.key == rule.code)
            {
                attendance_sources.push(Source {
                    key: rule.code.clone(),
                    name: rule.name.clone(),
                    active: true,
                });
            }
        }
        sources.insert("attendance".into(), attendance_sources);
        let items: Vec<Item> = store::list(tx.sql(), scope, company, Kind::Item).await?;
        let items: Vec<_> = items
            .into_iter()
            .filter(|r| {
                r.currency == currency
                    && effective(&period, &r.effective_from, r.effective_to.as_deref())
            })
            .collect();
        let ids: BTreeSet<_> = items.iter().map(|i| i.id).collect();
        let classifications: Vec<Classification> =
            store::list(tx.sql(), scope, company, Kind::Classification).await?;
        let classifications: Vec<_> = classifications
            .into_iter()
            .filter(|r| effective(&period, &r.effective_from, r.effective_to.as_deref()))
            .collect();
        let mappings: Vec<Mapping> = store::list(tx.sql(), scope, company, Kind::Mapping).await?;
        let mappings: Vec<_> = mappings
            .into_iter()
            .filter(|r| {
                ids.contains(&r.item_id)
                    && effective(&period, &r.effective_from, r.effective_to.as_deref())
            })
            .collect();
        let attendance: Vec<AttendanceAllowanceMapping> =
            store::list(tx.sql(), scope, company, Kind::AttendanceMapping).await?;
        let mut attendance_mappings = Vec::new();
        let mut mismatches = std::collections::BTreeMap::new();
        for mapping in attendance.into_iter().filter(|r| {
            ids.contains(&r.item_id)
                && effective(&period, &r.effective_from, r.effective_to.as_deref())
        }) {
            if let Some(rule) = rules.iter().find(|r| {
                r.code == mapping.attendance_rule_code
                    && rule_overlaps(r, &mapping.effective_from, mapping.effective_to.as_deref())
                    && r.currency != currency
            }) {
                mismatches.insert(mapping.attendance_rule_code, rule.name.clone());
            } else {
                attendance_mappings.push(mapping);
            }
        }
        let mut mapped: BTreeSet<_> = mappings
            .iter()
            .map(|r| (r.source_kind.clone(), r.source_key.clone()))
            .collect();
        for mapping in &attendance_mappings {
            mapped.insert(("attendance".into(), mapping.attendance_rule_code.clone()));
        }
        for code in mismatches.keys() {
            mapped.insert(("attendance".into(), code.clone()));
        }
        let mut unmapped_sources = Vec::new();
        for (kind, choices) in &mut sources {
            choices.sort_by(|a, b| a.key.cmp(&b.key));
            for choice in choices {
                let key = (kind.clone(), choice.key.clone());
                if (choice.active || requested.contains(&key)) && !mapped.contains(&key) {
                    unmapped_sources.push(
                        json!({"source_kind":kind,"source_key":choice.key,"name":choice.name}),
                    );
                }
            }
        }
        for (code, name) in mismatches {
            unmapped_sources.push(json!({"source_kind":"attendance","source_key":code,"name":name,"reason":"currency mismatch"}));
        }
        let rates: Vec<EmployeeRate> =
            store::list(tx.sql(), scope, company, Kind::EmployeeRate).await?;
        let rates: Vec<_> = rates
            .into_iter()
            .filter(|r| {
                ids.contains(&r.item_id)
                    && effective(&period, &r.effective_from, r.effective_to.as_deref())
            })
            .collect();
        let mut snapshot = json!({"period":period,"items":items,"classifications":classifications,"mappings":mappings,"attendance_mappings":attendance_mappings,"employee_rates":rates,"unmapped_sources":unmapped_sources});
        if let Some(schedule) = schedule {
            snapshot["schedule"] = schedule;
        }
        store::insert(tx,scope,company,Kind::Run,json!({"period_id":period_id,"country":country,"currency":currency,"snapshot":snapshot})).await
    }
}
fn effective(period: &Period, from: &str, to: Option<&str>) -> bool {
    input::overlaps(&period.starts_on, Some(&period.ends_on), from, to)
}
