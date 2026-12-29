//! Bilimbi Payroll.intake and frozen mapping resolution. No live source formulas.
use crate::{
    input, replay,
    store::{self, Kind},
    *,
};
use bilibi_database::{Db, MutationTransaction};
use rust_decimal::Decimal;
use serde_json::json;

impl Payroll {
    pub async fn intake(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        run: i64,
        input: &NewContribution,
    ) -> Result<Contribution> {
        self.accept(db, scope, company, run, input, None).await
    }
    /// `source_key` selects the frozen Leave/Claims mapping. The contribution's
    /// own `source_key` remains the company-unique operator replay key.
    pub async fn intake_mapped(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        run: i64,
        source_kind: &str,
        source_key: &str,
        input: &NewContribution,
    ) -> Result<Contribution> {
        self.accept(
            db,
            scope,
            company,
            run,
            input,
            Some(Mapped::Source(source_kind, source_key)),
        )
        .await
    }
    /// Attendance always earns the frozen item's rate. The allowance rule's
    /// configured value is not added or used to infer eligibility.
    pub async fn intake_attendance_allowance(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        run: i64,
        rule_code: &str,
        input: &NewContribution,
    ) -> Result<Contribution> {
        self.accept(
            db,
            scope,
            company,
            run,
            input,
            Some(Mapped::Attendance(rule_code)),
        )
        .await
    }
    async fn accept(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
        original: &NewContribution,
        mapping: Option<Mapped<'_>>,
    ) -> Result<Contribution> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.intake"))
            .await?;
        match self
            .accept_in(&mut tx, scope, company, run_id, original, mapping)
            .await?
        {
            Applied::Wrote(contribution) => {
                tx.commit().await?;
                Ok(contribution)
            }
            Applied::Unchanged(contribution) => {
                tx.rollback().await?;
                Ok(contribution)
            }
        }
    }
    async fn accept_in<'a>(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        original: &NewContribution,
        mapping: Option<Mapped<'a>>,
    ) -> Result<Applied<Contribution>> {
        self.guard(tx, scope, company, MANAGE).await?;
        let run = store::run_for_update(tx.sql(), scope, company, run_id).await?;
        let (input, previous) = self
            .review_intake(tx.sql(), scope, company, &run, original, mapping)
            .await?;
        if let Some(previous) = previous {
            return Ok(Applied::Unchanged(previous));
        }
        let data = contribution_values(run_id, &input);
        let contribution = store::insert(tx, scope, company, Kind::Contribution, data).await?;
        Ok(Applied::Wrote(contribution))
    }
    pub(super) async fn review_intake(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        run: &Run,
        original: &NewContribution,
        mapping: Option<Mapped<'_>>,
    ) -> Result<(NewContribution, Option<Contribution>)> {
        let run_id = run.id;
        if store::one_for_run::<Calculation>(c, scope, company, Kind::Calculation, run_id)
            .await?
            .is_some()
        {
            return Err(PayrollError::IntakeUnavailable);
        }
        let input = reviewed_input(run, original, mapping)?;
        let date = input.on_date.to_string();
        input::text(&input.source_key, "source_key", 120)?;
        input::text(&input.evidence, "evidence", 500)?;
        if !matches!(
            input.direction.as_str(),
            "earning" | "deduction" | "employer"
        ) {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "direction",
                "is invalid",
            )]));
        }
        if input.units <= Decimal::ZERO
            || input.units >= Decimal::from(100_000_000_000_000_i64)
            || input.units.normalize().scale() > 6
        {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "units",
                "must be an exact decimal with at most six fractional digits and greater than zero and less than 100000000000000",
            )]));
        }
        if input.employee_id <= 0 {
            return Err(PayrollError::EmployeeNotFound);
        }
        let items: Vec<Item> = store::decode(run.snapshot["items"].clone())?;
        let period: Period = store::decode(run.snapshot["period"].clone())?;
        let item = items
            .iter()
            .find(|i| i.id == input.item_id)
            .ok_or_else(|| {
                PayrollError::Invalid(vec![FieldError::new(
                    "item_id",
                    "Choose a pay item in this run.",
                )])
            })?;
        if date < period.starts_on || date > period.ends_on {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "on_date",
                format!(
                    "Choose a date from {} to {}.",
                    period.starts_on, period.ends_on
                ),
            )]));
        }
        if !input::covers(
            &item.effective_from,
            item.effective_to.as_deref(),
            &date,
            Some(&date),
        ) {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "on_date",
                format!(
                    "Choose a date from {} to {} for {}.",
                    item.effective_from.as_str().max(&period.starts_on),
                    item.effective_to
                        .as_ref()
                        .map_or(&period.ends_on, |to| to.min(&period.ends_on)),
                    item.name
                ),
            )]));
        }
        if crate::time_pay::daily_time_evidence(
            &input.source_key,
            &input.evidence,
            input.employee_id,
            &date,
        ) {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "source_key",
                "Choose a reference outside the attendance import.",
            )]));
        }
        let rates = replay::frozen_rates(&run.snapshot)?;
        let rate = replay::frozen_rate(&rates, item, input.employee_id, &date);
        replay::multiply(replay::decimal(rate)?, input.units)?;
        // Keys are unique across every run of the company, not only this run.
        let previous:Option<i64>=c.query_opt("SELECT id FROM people_payroll_contributions WHERE tenant_id=$1 AND company_id=$2 AND source_key=$3",&[&scope.tenant(),&company,&input.source_key]).await?.map(|r|r.get(0));
        if let Some(id) = previous {
            let previous: Contribution = store::get(c, scope, company, Kind::Contribution, id)
                .await?
                .ok_or(PayrollError::NotFound)?;
            if previous.run_id == run_id
                && previous.employee_id == input.employee_id
                && previous.item_id == input.item_id
                && previous.evidence == input.evidence
                && previous.on_date == date
                && previous.direction == input.direction
                && Decimal::from_str_exact(&previous.units).map_err(|_| Error::Internal)?
                    == input.units
            {
                return Ok((input, Some(previous)));
            }
            return Err(PayrollError::ReplayConflict);
        }
        if !self
            .workforce
            .working_dates(
                c,
                scope,
                company,
                &[input.employee_id],
                (input.on_date, input.on_date),
            )
            .await?
            .contains_key(&input.employee_id)
        {
            let person = match self
                .workforce
                .directory_employee(c, scope, company, input.employee_id)
                .await
            {
                Ok(read) => read.value.ok_or(PayrollError::EmployeeNotFound)?,
                Err(bilibi_people_workforce::WorkforceError::NotFound) => {
                    return Err(PayrollError::EmployeeNotFound)
                }
                Err(error) => return Err(error.into()),
            };
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "employee_id",
                format!(
                    "Check the employment dates and status for {} ({}) on {date}.",
                    person.employee.display_name, person.status
                ),
            )]));
        }
        let data = contribution_values(run_id, &input);
        self.check_intake_settlement(c, scope, company, run, std::slice::from_ref(&data))
            .await?;
        Ok((input, None))
    }
    pub(crate) async fn intake_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        input: &NewContribution,
    ) -> Result<Applied<Contribution>> {
        self.accept_in(tx, scope, company, run_id, input, None)
            .await
    }
    pub(crate) async fn intake_mapped_in<'a>(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        source_kind: &'a str,
        source_key: &'a str,
        input: &NewContribution,
    ) -> Result<Applied<Contribution>> {
        self.accept_in(
            tx,
            scope,
            company,
            run_id,
            input,
            Some(Mapped::Source(source_kind, source_key)),
        )
        .await
    }
    pub(crate) async fn intake_attendance_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        rule_code: &str,
        input: &NewContribution,
    ) -> Result<Applied<Contribution>> {
        self.accept_in(
            tx,
            scope,
            company,
            run_id,
            input,
            Some(Mapped::Attendance(rule_code)),
        )
        .await
    }
}
pub(super) enum Mapped<'a> {
    Source(&'a str, &'a str),
    Attendance(&'a str),
}

fn reviewed_input(
    run: &Run,
    original: &NewContribution,
    mapping: Option<Mapped<'_>>,
) -> Result<NewContribution> {
    let mut input = original.clone();
    let date = input.on_date.to_string();
    if let Some(mapping) = mapping {
        input.item_id = match mapping {
            Mapped::Source(kind, key) => {
                let mappings: Vec<Mapping> = store::decode(run.snapshot["mappings"].clone())?;
                let ids: Vec<_> = mappings
                    .iter()
                    .filter(|m| {
                        m.source_kind == kind
                            && m.source_key == key
                            && input::covers(
                                &m.effective_from,
                                m.effective_to.as_deref(),
                                &date,
                                Some(&date),
                            )
                    })
                    .map(|m| m.item_id)
                    .collect();
                match ids.as_slice() {
                    [id] => *id,
                    _ => return Err(PayrollError::SourceNotMapped),
                }
            }
            Mapped::Attendance(code) => {
                if !input.direction.is_empty() && input.direction != "earning" {
                    return Err(PayrollError::DirectionConflict);
                }
                input.direction = "earning".into();
                let mappings: Vec<AttendanceAllowanceMapping> =
                    store::decode(run.snapshot["attendance_mappings"].clone())?;
                let ids: Vec<_> = mappings
                    .iter()
                    .filter(|m| {
                        m.attendance_rule_code == code
                            && input::covers(
                                &m.effective_from,
                                m.effective_to.as_deref(),
                                &date,
                                Some(&date),
                            )
                    })
                    .map(|m| m.item_id)
                    .collect();
                match ids.as_slice() {
                    [id] => *id,
                    _ => return Err(PayrollError::AllowanceNotMapped),
                }
            }
        };
    }
    crate::assessment::check_manual_share(run, &input)?;
    Ok(input)
}

fn contribution_values(run_id: i64, input: &NewContribution) -> serde_json::Value {
    json!({"run_id":run_id,"employee_id":input.employee_id,"item_id":input.item_id,"source_key":input.source_key,"evidence":input.evidence,"on_date":input.on_date.to_string(),"units":input.units.to_string(),"direction":input.direction})
}
