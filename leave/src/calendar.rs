//! The preview and the write both resolve the company's calendar afresh.
use crate::{
    Date, Decimal, Leave, LeaveError, NewRequest, OrganisationId, RequestRules, Result, Scope,
};
use bilibi_work_calendar::DayType;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;

pub(super) struct CountedDate {
    pub on_date: Date,
    pub am: bool,
    pub pm: bool,
    pub quantity: Decimal,
}

impl Leave {
    pub(super) async fn calendar_code(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Option<String>> {
        let id = OrganisationId::new(company).map_err(|_| LeaveError::NotFound)?;
        Ok(self.calendars.default_for_on(sql, scope, id).await?)
    }

    pub(super) async fn working_days(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        rules: &RequestRules,
        from: Date,
        to: Date,
    ) -> Result<BTreeSet<Date>> {
        if let Some(code) = self.calendar_code(sql, scope, company).await? {
            return Ok(self
                .calendars
                .days_on(sql, scope, &code, from, to)
                .await?
                .into_iter()
                .filter(|d| d.day_type == DayType::Working)
                .map(|d| d.date)
                .collect());
        }
        let exceptions: BTreeSet<_> = self
            .reference_data
            .list_calendar_exceptions_on(sql, scope, company)
            .await
            .map_err(|_| LeaveError::Unavailable)?
            .into_iter()
            .map(|e| e.on_date)
            .collect();
        let mut days = BTreeSet::new();
        let mut date = from;
        loop {
            if rules
                .working_weekdays
                .contains(&i32::from(date.weekday().to_monday_one_offset()))
                && !exceptions.contains(&date)
            {
                days.insert(date);
            }
            if date >= to {
                return Ok(days);
            }
            date = date.tomorrow().map_err(|_| LeaveError::InvalidRequest)?;
        }
    }

    pub(super) async fn count_days(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        rules: &RequestRules,
        new: &NewRequest,
    ) -> Result<Vec<CountedDate>> {
        let dates = self
            .working_days(sql, scope, company, rules, new.starts_on, new.ends_on)
            .await?;
        if dates.is_empty() {
            return Err(LeaveError::NoWorkingDays);
        }
        let quantity = match new.day_part.as_str() {
            "full" => Decimal::new(100, 2),
            "hours" => new.hours.ok_or(LeaveError::InvalidRequest)?,
            _ => Decimal::new(50, 2),
        };
        Ok(dates
            .into_iter()
            .map(|on_date| CountedDate {
                on_date,
                am: new.day_part != "pm",
                pm: new.day_part != "am",
                quantity,
            })
            .collect())
    }
}
