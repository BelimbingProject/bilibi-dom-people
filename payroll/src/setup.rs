//! Bilimbi Payroll setup, immutable versions and owner catalog reads.
use crate::{
    input,
    store::{self, Kind},
    *,
};
use bilibi_database::{Db, MutationTransaction};
use jiff::civil::Date;
use serde_json::json;
pub(super) fn settings_values<'a>(
    country: &'a str,
    currencies: &[String],
) -> Result<(&'a str, Vec<String>)> {
    let country = country.trim();
    if !(1..=100).contains(&country.chars().count())
        || currencies.len() > 20
        || !currencies.iter().all(|v| contributions::currency_shaped(v))
    {
        return Err(PayrollError::InvalidSettings);
    }
    let mut unique = Vec::new();
    for code in currencies {
        if !unique.contains(code) {
            unique.push(code.clone());
        }
    }
    Ok((country, unique))
}
impl Payroll {
    /// Full setup in stable id order; requires VIEW on a live company.
    pub async fn setup(&self, db: &Db, scope: &Scope, company: i64) -> Result<Setup> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, VIEW).await?;
        let (country, currencies) = self.configuration(&**c, scope, company).await?;
        // Viewing pay does not grant access to coverage and participation.
        let schedule = if self.authorize(&**c, scope, company, MANAGE).await.is_ok() {
            Some(self.election(&**c, scope, company).await?)
        } else {
            None
        };
        let periods: Vec<Period> = store::list(&**c, scope, company, Kind::Period).await?;
        let mut runs = self.runs_on(&**c, scope, company).await?;
        for run in &mut runs {
            crate::schedule::project_snapshot(&mut run.snapshot);
        }
        // Include former employees still owed final pay in an open wage month.
        let mut coverage_employees = std::collections::BTreeMap::new();
        if schedule.as_ref().is_some_and(|s| !s.profile.is_empty()) {
            let frozen: std::collections::BTreeSet<_> = runs
                .iter()
                .filter(|r| r.currency == schedule::BOOK.currency)
                .map(|r| r.period_id)
                .collect();
            let mut open = periods.iter().filter(|p| !frozen.contains(&p.id));
            if let Some(first) = open.next() {
                let (from, to) = open.fold((&first.starts_on, &first.ends_on), |(from, to), p| {
                    (from.min(&p.starts_on), to.max(&p.ends_on))
                });
                let range = (
                    from.parse().map_err(|_| Error::Internal)?,
                    to.parse().map_err(|_| Error::Internal)?,
                );
                match self
                    .workforce
                    .working_labels(&**c, scope, company, range, None)
                    .await
                {
                    Ok(names) => coverage_employees = names,
                    Err(bilibi_people_workforce::WorkforceError::Unauthorized) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(Setup {
            schedule,
            coverage_employees,
            country,
            currencies,
            classifications: store::list(&**c, scope, company, Kind::Classification).await?,
            items: store::list(&**c, scope, company, Kind::Item).await?,
            periods,
            mappings: store::list(&**c, scope, company, Kind::Mapping).await?,
            rates: store::list(&**c, scope, company, Kind::EmployeeRate).await?,
            runs,
        })
    }
    /// Every frozen run; requires VIEW on a live company. Newest run last.
    pub async fn runs(&self, db: &Db, scope: &Scope, company: i64) -> Result<Vec<Run>> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, VIEW).await?;
        let mut runs = self.runs_on(&**c, scope, company).await?;
        for run in &mut runs {
            crate::schedule::project_snapshot(&mut run.snapshot);
        }
        Ok(runs)
    }
    /// One run with its frozen snapshot; requires VIEW on a live company.
    pub async fn run(&self, db: &Db, scope: &Scope, company: i64, run_id: i64) -> Result<Run> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, VIEW).await?;
        let mut run = self.run_on(&**c, scope, company, run_id).await?;
        crate::schedule::project_snapshot(&mut run.snapshot);
        Ok(run)
    }
    /// Runs on an already-authorized connection (the caller checked the grant).
    pub(crate) async fn runs_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<Run>> {
        store::list(c, scope, company, Kind::Run).await
    }
    /// One run on an already-authorized connection (the caller checked the grant).
    pub(crate) async fn run_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        run_id: i64,
    ) -> Result<Run> {
        store::get(c, scope, company, Kind::Run, run_id)
            .await?
            .ok_or(PayrollError::NotFound)
    }
    /// One pay window on an already-authorized connection.
    pub(crate) async fn period_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        period_id: i64,
    ) -> Result<Period> {
        store::get(c, scope, company, Kind::Period, period_id)
            .await?
            .ok_or(PayrollError::RunUnavailable)
    }
    /// Both settings change atomically. Currency codes are explicit, uppercase and deduplicated.
    pub async fn put_settings(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        country: &str,
        currencies: &[String],
    ) -> Result<()> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.put_settings"))
            .await?;
        self.put_settings_in(&mut tx, scope, company, country, currencies)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    pub(crate) async fn put_settings_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        country: &str,
        currencies: &[String],
    ) -> Result<()> {
        self.guard(tx, scope, company, MANAGE).await?;
        let (country, unique) = settings_values(country, currencies)?;
        let target =
            Target::Company(OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?);
        self.settings
            .put(tx, scope, target, COUNTRY_KEY, json!(country))
            .await?;
        self.settings
            .put(tx, scope, target, CURRENCIES_KEY, json!(unique))
            .await?;
        Ok(())
    }
    pub async fn create_classification(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewClassification,
    ) -> Result<Classification> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.payroll.create_classification"),
            )
            .await?;
        let row = self
            .create_classification_in(&mut tx, scope, company, new)
            .await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_classification_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewClassification,
    ) -> Result<Classification> {
        self.guard(tx, scope, company, MANAGE).await?;

        let row = self
            .classification_values(tx.sql(), scope, company, new)
            .await?;
        store::insert(tx, scope, company, Kind::Classification, row).await
    }
    pub(super) async fn classification_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewClassification,
    ) -> Result<serde_json::Value> {
        let code = input::text(&new.code, "code", 60)?;
        let name = input::text(&new.name, "name", 120)?;
        input::dates(new.effective_from, new.effective_to)?;
        let from = new.effective_from.to_string();
        let to = new.effective_to.map(|d| d.to_string());
        let existing: Vec<Classification> =
            store::list(c, scope, company, Kind::Classification).await?;
        if existing.iter().any(|v| {
            v.code == code
                && input::overlaps(
                    &from,
                    to.as_deref(),
                    &v.effective_from,
                    v.effective_to.as_deref(),
                )
        }) {
            return Err(PayrollError::OverlappingVersion);
        }
        Ok(json!({"code":code,"name":name,"effective_from":from,"effective_to":to}))
    }
    pub async fn create_item(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewItem,
    ) -> Result<Item> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.create_item"))
            .await?;
        let row = self.create_item_in(&mut tx, scope, company, new).await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_item_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewItem,
    ) -> Result<Item> {
        self.guard(tx, scope, company, MANAGE).await?;

        let row = self.item_values(tx.sql(), scope, company, new).await?;
        store::insert(tx, scope, company, Kind::Item, row).await
    }
    pub(super) async fn item_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewItem,
    ) -> Result<serde_json::Value> {
        let code = input::item_code(&new.code)?;
        let name = input::text(&new.name, "name", 120)?;
        input::dates(new.effective_from, new.effective_to)?;
        let from = new.effective_from.to_string();
        let to = new.effective_to.map(|d| d.to_string());
        let (_, currencies) = self.configuration(c, scope, company).await?;
        let parent: Classification = store::get(
            c,
            scope,
            company,
            Kind::Classification,
            new.classification_id,
        )
        .await?
        .ok_or(PayrollError::InvalidItem)?;
        if !currencies.contains(&new.currency)
            || new.amount < rust_decimal::Decimal::ZERO
            || new.amount >= rust_decimal::Decimal::from(100_000_000_000_000i64)
            || new.amount.normalize().scale() > 6
            || !input::covers(
                &parent.effective_from,
                parent.effective_to.as_deref(),
                &from,
                to.as_deref(),
            )
        {
            return Err(PayrollError::InvalidItem);
        }
        self.places(c, scope, &new.currency).await?;
        let existing: Vec<Item> = store::list(c, scope, company, Kind::Item).await?;
        if existing.iter().any(|v| {
            v.code == code
                && input::overlaps(
                    &from,
                    to.as_deref(),
                    &v.effective_from,
                    v.effective_to.as_deref(),
                )
        }) {
            return Err(PayrollError::OverlappingVersion);
        }
        Ok(
            json!({"code":code,"name":name,"classification_id":new.classification_id,"currency":new.currency,"amount":new.amount.to_string(),"effective_from":from,"effective_to":to}),
        )
    }
    pub async fn create_period(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewPeriod,
    ) -> Result<Period> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.create_period"))
            .await?;
        let row = self.create_period_in(&mut tx, scope, company, new).await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_period_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewPeriod,
    ) -> Result<Period> {
        self.guard(tx, scope, company, MANAGE).await?;

        let row = self.period_values(tx.sql(), scope, company, new).await?;
        store::insert(tx, scope, company, Kind::Period, row).await
    }
    pub(super) async fn period_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewPeriod,
    ) -> Result<serde_json::Value> {
        let code = input::text(&new.code, "code", 60)?;
        if new.ends_on < new.starts_on {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "ends_on",
                "must follow start",
            )]));
        }
        if new.pay_on < new.ends_on {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "pay_on",
                "must be on or after the period end",
            )]));
        }
        let from = new.starts_on.to_string();
        let to = new.ends_on.to_string();
        let existing: Vec<Period> = store::list(c, scope, company, Kind::Period).await?;
        if existing.iter().any(|v| v.code == code) {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "code",
                "has already been taken",
            )]));
        }
        if existing
            .iter()
            .any(|v| input::overlaps(&from, Some(&to), &v.starts_on, Some(&v.ends_on)))
        {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "starts_on",
                "must not overlap another period",
            )]));
        }
        Ok(json!({"code":code,"starts_on":from,"ends_on":to,"pay_on":new.pay_on.to_string()}))
    }
    /// Company catalogs, through their owners. A non-current Workforce read refuses this read.
    pub async fn sources(&self, db: &Db, scope: &Scope, company: i64) -> Result<Sources> {
        let c = db.get().await.map_err(Error::from)?;
        self.sources_on(&**c, scope, company).await
    }

    pub(super) async fn sources_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Sources> {
        self.authorize(c, scope, company, VIEW).await?;
        self.workforce
            .company(c, scope, company)
            .await?
            .require_current()
            .map_err(|e| PayrollError::NotCurrent(e.0))?;
        let mut sources = Sources::new();
        sources.insert(
            "leave".into(),
            self.leave
                .list_types_on(c, scope, company)
                .await?
                .into_iter()
                .map(|v| Source {
                    key: v.id.to_string(),
                    name: v.name,
                    active: v.status == "active",
                })
                .collect(),
        );
        sources.insert(
            "claims".into(),
            self.claims
                .claim_types_on(c, scope, company)
                .await?
                .into_iter()
                .map(|v| Source {
                    key: v.id.to_string(),
                    name: v.name,
                    active: v.active,
                })
                .collect(),
        );
        sources.insert("attendance".into(), vec![]);
        Ok(sources)
    }
    pub async fn create_mapping(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewMapping,
    ) -> Result<Mapping> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.create_mapping"))
            .await?;
        let row = self.create_mapping_in(&mut tx, scope, company, new).await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_mapping_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewMapping,
    ) -> Result<Mapping> {
        self.guard(tx, scope, company, MANAGE).await?;

        let row = self.mapping_values(tx.sql(), scope, company, new).await?;
        store::insert(tx, scope, company, Kind::Mapping, row).await
    }
    pub(super) async fn mapping_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewMapping,
    ) -> Result<serde_json::Value> {
        input::dates(new.effective_from, new.effective_to)?;
        let key = input::text(&new.source_key, "source_key", 100)?;
        let from = new.effective_from.to_string();
        let to = new.effective_to.map(|d| d.to_string());
        if !["leave", "claims"].contains(&new.source_kind.as_str())
            || !self
                .sources_on(c, scope, company)
                .await?
                .get(&new.source_kind)
                .is_some_and(|v| v.iter().any(|v| v.key == key))
        {
            return Err(PayrollError::InvalidMapping);
        }
        let item: Item = store::get(c, scope, company, Kind::Item, new.item_id)
            .await?
            .ok_or(PayrollError::InvalidMapping)?;
        if !input::covers(
            &item.effective_from,
            item.effective_to.as_deref(),
            &from,
            to.as_deref(),
        ) {
            return Err(PayrollError::InvalidMapping);
        }
        let existing: Vec<Mapping> = store::list(c, scope, company, Kind::Mapping).await?;
        let items: Vec<Item> = store::list(c, scope, company, Kind::Item).await?;
        if existing.iter().any(|v| {
            v.source_kind == new.source_kind
                && v.source_key == key
                && same_currency(&items, v.item_id, &item.currency)
                && input::overlaps(
                    &from,
                    to.as_deref(),
                    &v.effective_from,
                    v.effective_to.as_deref(),
                )
        }) {
            return Err(PayrollError::OverlappingVersion);
        }
        Ok(
            json!({"source_kind":new.source_kind,"source_key":key,"item_id":new.item_id,"effective_from":from,"effective_to":to}),
        )
    }
    /// Every active rule not ended by as_of, including future-effective versions.
    pub async fn attendance_allowances(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        as_of: Date,
    ) -> Result<AttendanceAllowances> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, ATTENDANCE_MAPPINGS_MANAGE)
            .await?;
        let items = store::list(&**c, scope, company, Kind::Item).await?;
        let mappings = store::list(&**c, scope, company, Kind::AttendanceMapping).await?;
        let mut sources = self
            .attendance
            .list_allowance_rules_on(&**c, scope, company)
            .await?;
        let from = as_of.to_string();
        sources.retain(|r| rule_overlaps(r, &from, None));
        sources.sort_by(|a, b| {
            (&a.code, &a.effective_from, a.id).cmp(&(&b.code, &b.effective_from, b.id))
        });
        Ok(AttendanceAllowances {
            sources,
            items,
            mappings,
        })
    }
    pub async fn create_attendance_allowance_mapping(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewAttendanceAllowanceMapping,
    ) -> Result<AttendanceAllowanceMapping> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.payroll.create_attendance_allowance_mapping"),
            )
            .await?;
        let row = self
            .create_attendance_allowance_mapping_in(&mut tx, scope, company, new)
            .await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_attendance_allowance_mapping_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewAttendanceAllowanceMapping,
    ) -> Result<AttendanceAllowanceMapping> {
        self.guard(tx, scope, company, ATTENDANCE_MAPPINGS_MANAGE)
            .await?;

        let row = self
            .attendance_values(tx.sql(), scope, company, new)
            .await?;
        store::insert(tx, scope, company, Kind::AttendanceMapping, row).await
    }
    pub(super) async fn attendance_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewAttendanceAllowanceMapping,
    ) -> Result<serde_json::Value> {
        input::dates(new.effective_from, new.effective_to)?;
        let code = input::text(new.attendance_rule_code.trim(), "attendance_rule_code", 40)?;
        let from = new.effective_from.to_string();
        let to = new.effective_to.map(|d| d.to_string());
        let item: Item = store::get(c, scope, company, Kind::Item, new.item_id)
            .await?
            .ok_or(PayrollError::InvalidAttendanceMapping)?;
        let rules = self
            .attendance
            .list_allowance_rules_on(c, scope, company)
            .await?;
        let versions: Vec<_> = rules
            .iter()
            .filter(|r| r.code == code && rule_overlaps(r, &from, to.as_deref()))
            .collect();
        if !input::covers(
            &item.effective_from,
            item.effective_to.as_deref(),
            &from,
            to.as_deref(),
        ) || versions.is_empty()
            || versions.iter().any(|v| v.currency != item.currency)
        {
            return Err(PayrollError::InvalidAttendanceMapping);
        }
        let existing: Vec<AttendanceAllowanceMapping> =
            store::list(c, scope, company, Kind::AttendanceMapping).await?;
        let items: Vec<Item> = store::list(c, scope, company, Kind::Item).await?;
        if existing.iter().any(|v| {
            v.attendance_rule_code == code
                && same_currency(&items, v.item_id, &item.currency)
                && input::overlaps(
                    &from,
                    to.as_deref(),
                    &v.effective_from,
                    v.effective_to.as_deref(),
                )
        }) {
            return Err(PayrollError::OverlappingVersion);
        }
        Ok(
            json!({"attendance_rule_code":code,"item_id":new.item_id,"effective_from":from,"effective_to":to}),
        )
    }
    /// Adds one employee's rate for a pay item (`people.payroll.manage`). The
    /// range must not overlap that employee's and item's other versions.
    pub async fn create_employee_rate(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        new: &NewEmployeeRate,
    ) -> Result<EmployeeRate> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.payroll.create_employee_rate"),
            )
            .await?;
        let row = self
            .create_employee_rate_in(&mut tx, scope, company, new)
            .await?;
        tx.commit().await?;
        Ok(row)
    }
    pub(crate) async fn create_employee_rate_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        new: &NewEmployeeRate,
    ) -> Result<EmployeeRate> {
        self.guard(tx, scope, company, MANAGE).await?;
        self.workforce
            .lock_working_employee(tx, scope, company, new.employee_id)
            .await?;
        let (row, superseded) = self
            .employee_rate_values(tx.sql(), scope, company, new)
            .await?;
        if let Some(id) = superseded {
            let last_day = new
                .effective_from
                .checked_sub(jiff::Span::new().days(1))
                .map_err(|_| Error::Invalid)?
                .to_string();
            store::close(tx, scope, company, Kind::EmployeeRate, id, &last_day).await?;
        }
        store::insert(tx, scope, company, Kind::EmployeeRate, row).await
    }
    pub(super) async fn employee_rate_values(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        new: &NewEmployeeRate,
    ) -> Result<(serde_json::Value, Option<i64>)> {
        let from = new.effective_from.to_string();
        let to = new.effective_to.map(|d| d.to_string());
        if new.rate < rust_decimal::Decimal::ZERO
            || new.rate >= rust_decimal::Decimal::from(100_000_000_000_000i64)
            || new.rate.normalize().scale() > 6
            || new.effective_to.is_some_and(|d| d < new.effective_from)
        {
            return Err(PayrollError::Invalid(vec![FieldError::new(
                "rate",
                "must be a nonnegative amount with at most six decimal places and a valid range",
            )]));
        }
        let item: Option<Item> = store::get(c, scope, company, Kind::Item, new.item_id).await?;
        if item.is_none() {
            return Err(PayrollError::InvalidItem);
        }
        let existing: Vec<EmployeeRate> =
            store::list(c, scope, company, Kind::EmployeeRate).await?;
        let overlapping: Vec<&EmployeeRate> = existing
            .iter()
            .filter(|r| {
                r.employee_id == new.employee_id
                    && r.item_id == new.item_id
                    && input::overlaps(
                        &from,
                        to.as_deref(),
                        &r.effective_from,
                        r.effective_to.as_deref(),
                    )
            })
            .collect();
        // A later version supersedes an open-ended earlier one by closing it
        // the day before; any other overlap is refused.
        let mut superseded = None;
        for row in overlapping {
            if row.effective_to.is_none() && row.effective_from.as_str() < from.as_str() {
                superseded = Some(row.id);
            } else {
                return Err(PayrollError::OverlappingVersion);
            }
        }
        Ok((
            json!({
                "employee_id": new.employee_id,
                "item_id": new.item_id,
                "rate": new.rate.to_string(),
                "effective_from": from,
                "effective_to": to,
            }),
            superseded,
        ))
    }
    /// Every employee rate version in the company, oldest first
    /// (`people.payroll.view`).
    pub async fn employee_rates(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<EmployeeRate>> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, VIEW).await?;
        self.employee_rates_on(&**c, scope, company).await
    }
    pub(crate) async fn employee_rates_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<EmployeeRate>> {
        store::list(c, scope, company, Kind::EmployeeRate).await
    }
    pub async fn lock_run(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run: i64,
    ) -> Result<Run> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.lock_run"))
            .await?;
        let mut result = self.lock_run_in(&mut tx, scope, company, run).await?;
        crate::schedule::project_snapshot(&mut result.snapshot);
        tx.commit().await?;
        Ok(result)
    }
    pub(crate) async fn lock_run_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: i64,
    ) -> Result<Run> {
        self.guard(tx, scope, company, MANAGE).await?;
        self.step_up
            .require(scope, crate::STEP_UP_LOCK, &format!("run:{run}"))
            .await?;
        store::lock_run(tx, scope, company, run).await
    }
}
fn same_currency(items: &[Item], id: i64, currency: &str) -> bool {
    items.iter().any(|i| i.id == id && i.currency == currency)
}
pub(crate) fn rule_overlaps(
    rule: &bilibi_people_attendance::AllowanceRule,
    from: &str,
    to: Option<&str>,
) -> bool {
    rule.status == "active"
        && input::overlaps(
            from,
            to,
            &rule.effective_from,
            rule.effective_until.as_deref(),
        )
}
