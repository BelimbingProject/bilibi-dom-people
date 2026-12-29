//! One calculation for the balance shown before the next scheduled run,
//! first use under the company lock, and a whole-company grant.
use crate::{
    ledger, policies, types, Date, Decimal, Error, GrantCounts, Leave, MutationTransaction, Result,
    Rules, Scope,
};
// money-rounding: prorated leave is measured in half days or hundredths of an hour.
use rust_decimal::RoundingStrategy;
use std::collections::HashSet;
use tokio_postgres::GenericClient;

#[derive(Default)]
pub(super) struct Grants {
    pub rows: Vec<ledger::NewRow>,
    pub counts: GrantCounts,
}

impl Grants {
    pub async fn apply(
        mut self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
    ) -> Result<GrantCounts> {
        if !self.rows.is_empty() {
            let wanted = self.rows.len();
            self.counts.granted = ledger::insert(tx, scope.tenant(), company, self.rows)
                .await?
                .len();
            self.counts.existing += wanted - self.counts.granted;
        }
        Ok(self.counts)
    }
}

fn prorate(quantity: Decimal, unit: &str, first: Date, joined: Date) -> Decimal {
    if first == joined {
        return quantity;
    }
    // Count the joining month, including in a non-January leave year.
    let months = 12 - (joined.month() - first.month()).rem_euclid(12);
    let steps = Decimal::from(if unit == "day" { 2 } else { 100 });
    (quantity * Decimal::from(months) * steps / Decimal::from(12))
        // money-rounding: round the count of half days or hundredths of an hour.
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
        / steps
}

impl Leave {
    pub(super) async fn plan_grants(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        year: i32,
        rules: Rules,
        employees: Option<&[i64]>,
    ) -> Result<Grants> {
        let tenant = scope.tenant();
        let (first, last) = rules.year_range(year)?;
        let mut plan = Grants::default();
        let versions = policies::list(sql, tenant, company).await?;
        if versions.is_empty() {
            return Ok(plan);
        }
        let starts = self
            .workforce
            .working_starts(sql, scope, company, employees, (first, last))
            .await?;
        let mut existing = HashSet::new();
        let mut closed = HashSet::new();
        for row in sql.query(
            "SELECT employee_id, leave_type_id, leave_year > $3 FROM people_leave_ledger_entries
             WHERE tenant_id=$1 AND company_id=$2 AND ($4::bigint[] IS NULL OR employee_id=ANY($4))
               AND ((leave_year=$3 AND entry_type IN ('entitlement','opening'))
                    OR (leave_year>$3 AND entry_type='carried_forward' AND source='carry_forward'))",
            &[&tenant,&company,&year,&employees],
        ).await.map_err(Error::from)? {
            let pair = (row.get::<_,i64>(0),row.get::<_,i64>(1));
            if row.get(2) { closed.insert(pair); } else { existing.insert(pair); }
        }
        for kind in types::list(sql, tenant, company)
            .await?
            .into_iter()
            .filter(|t| t.status == "active")
        {
            let on = |date| {
                versions.iter().find(|p| {
                    p.leave_type_id == kind.id
                        && p.effective_from <= date
                        && p.effective_to.is_none_or(|end| end >= date)
                })
            };
            let Some(policy) = on(first).or_else(|| on(last)) else {
                continue;
            };
            for (&employee_id, &joined) in &starts {
                if existing.contains(&(employee_id, kind.id)) {
                    plan.counts.existing += 1;
                } else if closed.contains(&(employee_id, kind.id)) {
                    plan.counts.closed += 1;
                } else {
                    plan.rows.push(ledger::NewRow {
                        employee_id,
                        leave_type_id: kind.id,
                        leave_year: year,
                        entry_type: "entitlement".into(),
                        quantity: prorate(policy.entitlement, &kind.unit, first, joined),
                        unit: kind.unit.clone(),
                        policy_id: Some(policy.id),
                        policy_version: Some(policy.version),
                        occurred_on: first.max(joined).max(policy.effective_from),
                        source: ledger::GRANT_SOURCE.into(),
                        entry_key: format!("entitlement:{}:{employee_id}:{year}", kind.id),
                        actor_user_id: scope.actor().user(),
                        note: (joined > first).then(|| format!("Joined {joined}")),
                    });
                }
            }
        }
        Ok(plan)
    }
}
