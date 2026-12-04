//! Policy writes on the caller's mutation transaction. The public facade
//! methods and the reviewed operations both call these, so the browser and
//! AI Connect share one capability check, company lock and audit change.
use crate::{
    employee_ids, input, ledger, policies, target, types, GrantCounts, Leave, LeaveError,
    NewLeaveType, NewPolicy, RequestRules, Rules, GRANT_YEARS, REQUEST_BACKDATE_DAYS_KEY,
    WORKING_WEEKDAYS_KEY, YEAR_START_MONTH_KEY,
};
use bilibi_database::MutationTransaction;
use bilibi_people_workforce::FieldError;
use bilibi_tenancy::Scope;
use serde_json::json;

pub(crate) enum Applied<T> {
    Wrote(T),
    Unchanged(T),
}

pub(crate) async fn finish<T>(
    tx: MutationTransaction<'_>,
    applied: Applied<T>,
) -> crate::Result<T> {
    match applied {
        Applied::Wrote(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Applied::Unchanged(value) => {
            tx.rollback().await?;
            Ok(value)
        }
    }
}

impl Leave {
    pub(crate) async fn put_rules_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        month: i32,
    ) -> crate::Result<Applied<Rules>> {
        if !(1..=12).contains(&month) {
            return Err(LeaveError::InvalidRules);
        }
        self.lock_policy(tx, scope, company_id).await?;
        let company = self.current_company(tx.sql(), scope, company_id).await?;
        types::lock_all(tx.sql(), scope.tenant(), company_id).await?;
        let current = self.read_rules(tx.sql(), scope, &company).await?;
        if current.year_start_month == month {
            return Ok(Applied::Unchanged(current));
        }
        if ledger::in_use(tx.sql(), scope.tenant(), company_id).await? {
            return Err(LeaveError::YearInUse);
        }
        self.settings
            .put(
                tx,
                scope,
                target(company_id)?,
                YEAR_START_MONTH_KEY,
                json!(month),
            )
            .await?;
        Ok(Applied::Wrote(Rules {
            year_start_month: month,
        }))
    }

    pub(crate) async fn put_request_rules_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        rules: &RequestRules,
    ) -> crate::Result<RequestRules> {
        if rules.working_weekdays.is_empty()
            || !rules
                .working_weekdays
                .iter()
                .all(|day| (1..=7).contains(day))
            || !(0..=366).contains(&rules.backdate_days)
        {
            return Err(LeaveError::InvalidRequestRules);
        }
        let mut weekdays = rules.working_weekdays.clone();
        weekdays.sort_unstable();
        weekdays.dedup();
        self.lock_policy(tx, scope, company_id).await?;
        self.current_company(tx.sql(), scope, company_id).await?;
        let stored = target(company_id)?;
        self.settings
            .put(tx, scope, stored, WORKING_WEEKDAYS_KEY, json!(weekdays))
            .await?;
        self.settings
            .put(
                tx,
                scope,
                stored,
                REQUEST_BACKDATE_DAYS_KEY,
                json!(rules.backdate_days),
            )
            .await?;
        Ok(RequestRules {
            working_weekdays: weekdays,
            backdate_days: rules.backdate_days,
        })
    }

    pub(crate) async fn create_type_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewLeaveType,
    ) -> crate::Result<crate::LeaveType> {
        let valid = types::validate(new).map_err(LeaveError::Invalid)?;
        self.lock_policy(tx, scope, company_id).await?;
        self.current_company(tx.sql(), scope, company_id).await?;
        if types::code_taken(tx.sql(), company_id, &valid.code).await? {
            return Err(LeaveError::Invalid(vec![FieldError::new(
                "code",
                "has already been taken",
            )]));
        }
        types::insert(tx, scope.tenant(), company_id, valid).await
    }

    pub(crate) async fn set_type_status_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        type_id: i64,
        status: &str,
    ) -> crate::Result<crate::LeaveType> {
        if !types::status_valid(status) {
            return Err(LeaveError::InvalidStatus);
        }
        self.lock_policy(tx, scope, company_id).await?;
        self.current_company(tx.sql(), scope, company_id).await?;
        let before = types::lock(tx.sql(), scope.tenant(), company_id, type_id)
            .await?
            .ok_or(LeaveError::NotFound)?;
        types::set_status(tx, before, status.to_owned()).await
    }

    pub(crate) async fn add_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        type_id: i64,
        new: &NewPolicy,
    ) -> crate::Result<crate::Policy> {
        let entitlement =
            input::non_negative_quantity(new.entitlement).ok_or(LeaveError::InvalidPolicy)?;
        let carry_forward_cap = new
            .carry_forward_cap
            .map(|cap| input::non_negative_quantity(cap).ok_or(LeaveError::InvalidPolicy))
            .transpose()?;
        self.lock_policy(tx, scope, company_id).await?;
        self.current_company(tx.sql(), scope, company_id).await?;
        let tenant = scope.tenant();
        let leave_type = types::lock_active(tx.sql(), tenant, company_id, type_id)
            .await?
            .ok_or(LeaveError::NotFound)?;
        let latest = policies::lock_latest(tx.sql(), tenant, leave_type.id).await?;
        if latest
            .as_ref()
            .is_some_and(|latest| new.effective_from <= latest.effective_from)
        {
            return Err(LeaveError::NotAfterLatest);
        }
        if ledger::granted_on_or_after(
            tx.sql(),
            tenant,
            company_id,
            leave_type.id,
            new.effective_from,
        )
        .await?
        {
            return Err(LeaveError::GrantedAfterEffectiveDate);
        }
        policies::insert(
            tx,
            tenant,
            company_id,
            leave_type.id,
            latest,
            NewPolicy {
                effective_from: new.effective_from,
                entitlement,
                carry_forward_cap,
            },
            scope.actor().user(),
        )
        .await
    }

    pub(crate) async fn grant_entitlements_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        leave_year: i32,
    ) -> crate::Result<Applied<GrantCounts>> {
        if !GRANT_YEARS.contains(&leave_year) {
            return Err(LeaveError::InvalidYear);
        }
        self.lock_policy(tx, scope, company_id).await?;
        let company = self.current_company(tx.sql(), scope, company_id).await?;
        let employees = self
            .workforce
            .employees(tx.sql(), scope, company_id)
            .await?
            .require_current()
            .map_err(|not_current| LeaveError::NotCurrent(not_current.0))?;
        let employee_ids = employee_ids(&employees)?;
        let tenant = scope.tenant();
        let active: Vec<_> = types::lock_all(tx.sql(), tenant, company_id)
            .await?
            .into_iter()
            .filter(|leave_type| leave_type.status == "active")
            .collect();
        let rules = self.read_rules(tx.sql(), scope, &company).await?;
        let (first_day, _) = rules.year_range(leave_year)?;
        let mut counts = GrantCounts::default();
        let mut planned = Vec::new();
        for leave_type in &active {
            let Some(policy) =
                policies::effective(tx.sql(), tenant, company_id, leave_type.id, first_day).await?
            else {
                continue;
            };
            for &employee_id in &employee_ids {
                let key = format!("entitlement:{}:{employee_id}:{leave_year}", leave_type.id);
                if ledger::find(tx.sql(), tenant, company_id, ledger::GRANT_SOURCE, &key)
                    .await?
                    .is_some()
                {
                    counts.existing += 1;
                } else if ledger::closed(
                    tx.sql(),
                    tenant,
                    company_id,
                    employee_id,
                    leave_type.id,
                    leave_year,
                )
                .await?
                {
                    counts.closed += 1;
                } else {
                    planned.push(ledger::NewRow {
                        employee_id,
                        leave_type_id: leave_type.id,
                        leave_year,
                        entry_type: "entitlement".into(),
                        quantity: policy.entitlement,
                        unit: leave_type.unit.clone(),
                        policy_id: Some(policy.id),
                        policy_version: Some(policy.version),
                        occurred_on: first_day,
                        source: ledger::GRANT_SOURCE.into(),
                        entry_key: key,
                        actor_user_id: scope.actor().user(),
                        note: None,
                    });
                }
            }
        }
        if planned.is_empty() {
            return Ok(Applied::Unchanged(counts));
        }
        let wanted = planned.len();
        let inserted = ledger::insert(tx, tenant, company_id, planned).await?;
        counts.granted = inserted.len();
        counts.existing += wanted - inserted.len();
        Ok(Applied::Wrote(counts))
    }
}
