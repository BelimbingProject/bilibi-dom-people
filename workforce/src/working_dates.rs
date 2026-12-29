//! Payable employment dates and picker labels, including final pay.
//! No contacts, supervisor joins or employment metadata are needed here.
use crate::{directory, live_company, lookup_ids, Result, Workforce};
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use std::{collections::BTreeMap, ops::RangeInclusive};
use tokio_postgres::GenericClient;

struct WorkingEmployment {
    id: i64,
    person_id: i64,
    number: String,
    dates: RangeInclusive<Date>,
}

impl Workforce {
    async fn employments_working_during(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        ids: Option<&[i64]>,
        (from, to): (Date, Date),
    ) -> Result<Vec<WorkingEmployment>> {
        if ids.is_some_and(<[i64]>::is_empty) {
            return Ok(vec![]);
        }
        let target = live_company(client, scope, company).await?;
        let statuses = self
            .company_working_statuses(client, scope, &target)
            .await?;
        let rows = client.query(
            "SELECT id, person_id, employee_number,
               to_char(greatest(employment_start, $5::text::date),'YYYY-MM-DD'),
               to_char(least(employment_end, $6::text::date),'YYYY-MM-DD')
             FROM people_workforce_employments
             WHERE tenant_id=$1 AND company_id=$2 AND ($3::bigint[] IS NULL OR id=ANY($3))
               AND (status=ANY($4::text[]) OR (status IN ('inactive','terminated') AND employment_end IS NOT NULL))
               AND (employment_start IS NULL OR employment_start <= $6::text::date)
               AND (employment_end IS NULL OR employment_end >= $5::text::date)
             ORDER BY id",
            &[&scope.tenant(), &target.id, &ids, &statuses, &from.to_string(), &to.to_string()],
        ).await.map_err(Error::from)?;
        rows.iter()
            .map(|row| {
                let date = |i: usize| {
                    row.get::<_, String>(i)
                        .parse::<Date>()
                        .map_err(|_| Error::Internal)
                };
                Ok(WorkingEmployment {
                    id: row.get(0),
                    person_id: row.get(1),
                    number: row.get(2),
                    dates: date(3)?..=date(4)?,
                })
            })
            .collect()
    }

    /// Current employees on the company's working statuses, with the first
    /// date each worked in this period. The consumer authorizes its operation.
    /// No names, private employment details or contacts are loaded.
    pub async fn working_starts(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        ids: Option<&[i64]>,
        (from, to): (Date, Date),
    ) -> Result<BTreeMap<i64, Date>> {
        let target = live_company(client, scope, company).await?;
        let statuses = self
            .company_working_statuses(client, scope, &target)
            .await?;
        let rows = client
            .query(
                "SELECT id, to_char(greatest(employment_start, $5::text::date),'YYYY-MM-DD')
             FROM people_workforce_employments
             WHERE tenant_id=$1 AND company_id=$2 AND ($3::bigint[] IS NULL OR id=ANY($3))
               AND status=ANY($4::text[])
               AND (employment_start IS NULL OR employment_start <= $6::text::date)
               AND (employment_end IS NULL OR employment_end >= $5::text::date)",
                &[
                    &scope.tenant(),
                    &target.id,
                    &ids,
                    &statuses,
                    &from.to_string(),
                    &to.to_string(),
                ],
            )
            .await
            .map_err(Error::from)?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.get(0),
                    row.get::<_, String>(1)
                        .parse()
                        .map_err(|_| Error::Internal)?,
                ))
            })
            .collect()
    }

    pub async fn working_dates(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        ids: &[i64],
        period: (Date, Date),
    ) -> Result<BTreeMap<i64, RangeInclusive<Date>>> {
        let rows = self
            .employments_working_during(client, scope, company, Some(&lookup_ids(ids)?), period)
            .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.dates)).collect())
    }

    /// Names and employee numbers for historical records, including employees
    /// whose status changed after the work. The caller authorizes the record.
    pub async fn employment_labels(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        ids: &[i64],
    ) -> Result<BTreeMap<i64, (String, String)>> {
        let target = live_company(client, scope, company).await?;
        let mut labels = BTreeMap::new();
        for chunk in ids.chunks(crate::LOOKUP_LIMIT) {
            let rows = client
                .query(
                    "SELECT id, person_id, employee_number FROM people_workforce_employments
                 WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)",
                    &[&scope.tenant(), &target.id, &chunk],
                )
                .await
                .map_err(Error::from)?;
            let people = rows.iter().map(|row| row.get(1)).collect::<Vec<i64>>();
            let names = directory::names(client, scope, &self.directory, &people).await?;
            for (row, person) in rows.iter().zip(people) {
                let number: String = row.get(2);
                let name = names
                    .get(&person)
                    .map_or_else(|| number.clone(), |name| format!("{name} ({number})"));
                labels.insert(row.get(0), (name, number));
            }
        }
        Ok(labels)
    }

    /// With no ids, show the eligible picker. Otherwise name only the employees on the run.
    pub async fn working_labels(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        period: (Date, Date),
        ids: Option<&[i64]>,
    ) -> Result<BTreeMap<i64, String>> {
        let rows = self
            .employments_working_during(client, scope, company, ids, period)
            .await?;
        let mut labels = BTreeMap::new();
        for chunk in rows.chunks(crate::LOOKUP_LIMIT) {
            let people = chunk.iter().map(|row| row.person_id).collect::<Vec<_>>();
            let names = directory::names(client, scope, &self.directory, &people).await?;
            for row in chunk {
                let label = match names.get(&row.person_id) {
                    Some(name) => format!("{name} ({})", row.number),
                    None => row.number.clone(),
                };
                labels.insert(row.id, label);
            }
        }
        Ok(labels)
    }
}
