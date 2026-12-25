//! Bilimbi Core Employee summaries plus Workforce.with_employment_facts:
//! directory facts for People workbenches, through the Workforce owner.
use crate::{
    authorization, directory, employments, live_company, Employee, FieldError, ReadResult, Result,
    Workforce, WorkforceError, EMPLOYEE_STATUSES,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_party_ids::{AffiliationId, OrganisationId, PersonId};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

/// Public directory facts, distinct from the private employment record.
#[derive(Clone, Debug, Serialize)]
pub struct DirectoryEmployee {
    pub id: i64,
    pub employee: Employee,
    pub status: String,
    pub employment_type: String,
}

/// The most supervisors one search offers.
pub const SUPERVISOR_CHOICES: usize = 20;

/// A working employee offered as another's supervisor.
#[derive(Clone, Debug)]
pub struct SupervisorChoice {
    pub id: i64,
    pub name: String,
    pub employee_number: String,
}

/// An active company-defined employment type, for the employment picker.
#[derive(Clone, Debug, Deserialize)]
pub struct EmploymentType {
    pub code: String,
    pub label: String,
}

impl Workforce {
    /// All statuses for the People directory. As with `employees_at_any_status`,
    /// these are company-scoped summaries; private dates and identity ids stay out.
    pub async fn directory_employees(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<ReadResult<Vec<DirectoryEmployee>>> {
        let statuses = EMPLOYEE_STATUSES
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        live_company(client, scope, company_id).await?;
        let rows = employments::in_statuses(client, scope.tenant(), company_id, &statuses).await?;
        Ok(ReadResult::current(
            self.directory_facts(client, scope, company_id, rows)
                .await?,
        ))
    }

    /// The same facts of one employee at any status, without reading the rest
    /// of the company; one of another company or missing is `NotFound`.
    pub async fn directory_employee(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
    ) -> Result<ReadResult<DirectoryEmployee>> {
        live_company(client, scope, company_id).await?;
        let row = employments::find(client, scope.tenant(), company_id, employee_id)
            .await?
            .ok_or(WorkforceError::NotFound)?;
        self.directory_facts(client, scope, company_id, vec![row])
            .await?
            .pop()
            .map(ReadResult::current)
            .ok_or(WorkforceError::NotFound)
    }

    /// Proves the employee, at any status, is one of the company's, without
    /// reading their names or contacts. The caller authorizes its capability.
    pub async fn prove_employee(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
    ) -> Result<()> {
        live_company(client, scope, company_id).await?;
        employments::find(client, scope.tenant(), company_id, employee_id)
            .await?
            .map(|_| ())
            .ok_or(WorkforceError::NotFound)
    }

    /// Adds Core's names and contacts to employment rows already read.
    async fn directory_facts(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        rows: Vec<employments::Row_>,
    ) -> Result<Vec<DirectoryEmployee>> {
        let working = self.working_statuses_of(client, scope, company_id).await?;
        let facts = rows
            .iter()
            .map(|row| {
                (
                    row.employment.id,
                    row.employment.status.clone(),
                    row.employment.employment_type.clone(),
                )
            })
            .collect::<Vec<_>>();
        let employees = self
            .project(client, scope, company_id, &working, rows)
            .await?;
        Ok(employees
            .into_iter()
            .zip(facts)
            .map(
                |(employee, (id, status, employment_type))| DirectoryEmployee {
                    id,
                    employee,
                    status,
                    employment_type,
                },
            )
            .collect())
    }

    /// Up to [`SUPERVISOR_CHOICES`] working employees of the company, by name,
    /// whose name or number contains `search`, for an employment's supervisor
    /// box. The employee is never their own choice. Reads no contacts.
    pub async fn supervisor_choices(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
        search: &str,
    ) -> Result<Vec<SupervisorChoice>> {
        authorization::authorize(client, scope, company_id, crate::EMPLOYMENT_MANAGE).await?;
        live_company(client, scope, company_id).await?;
        let working = self.working_statuses_of(client, scope, company_id).await?;
        let mut rows =
            employments::in_statuses(client, scope.tenant(), company_id, &working).await?;
        rows.retain(|row| row.employment.id != employee_id);
        let people: Vec<i64> = rows.iter().map(|row| row.employment.person_id).collect();
        let identities = directory::Identities {
            names: directory::names(client, scope, &self.directory, &people).await?,
            ..directory::Identities::default()
        };
        let needle = search.trim().to_lowercase();
        let mut choices: Vec<_> = rows
            .into_iter()
            .map(|row| SupervisorChoice {
                id: row.employment.id,
                name: identities.name(row.employment.person_id),
                employee_number: row.employment.employee_number,
            })
            .filter(|choice| {
                needle.is_empty()
                    || choice.name.to_lowercase().contains(&needle)
                    || choice.employee_number.to_lowercase().contains(&needle)
            })
            .collect();
        choices.sort_by_cached_key(|choice| (choice.name.to_lowercase(), choice.id));
        choices.truncate(SUPERVISOR_CHOICES);
        Ok(choices)
    }

    /// Locks the named employee under the company's writable lock for a
    /// sibling's transaction. The caller must authorize its own capability;
    /// this proof grants no write and exposes no private employment facts.
    pub async fn lock_employee(
        &self,
        tx: &MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        employee_id: i64,
    ) -> Result<()> {
        bilibi_company::require_writable(tx.sql(), scope, company_id, false).await?;
        let employee = employments::find(tx.sql(), scope.tenant(), company_id, employee_id)
            .await?
            .ok_or(WorkforceError::NotFound)?
            .employment;
        {
            // The owner proof locks tenant, company, person and affiliation
            // before the employment lock, matching create_employment's order.
            let proof = self
                .affiliations
                .lock_for_employment_at(
                    tx,
                    scope,
                    bilibi_party_ids::AffiliationId::new(employee.affiliation_id)?,
                    bilibi_party_ids::OrganisationId::new(company_id)?,
                )
                .await?;
            if proof.identity().person().get() != employee.person_id {
                return Err(WorkforceError::AffiliationMismatch);
            }
        }
        bilibi_company::require_writable(tx.sql(), scope, company_id, true).await?;
        employments::lock(tx.sql(), scope.tenant(), company_id, employee_id)
            .await?
            .ok_or(WorkforceError::NotFound)?;
        Ok(())
    }

    pub(crate) async fn check_employment_type(
        &self,
        tx: &MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        code: &str,
    ) -> Result<()> {
        self.check_employment_type_on(tx, scope, company_id, code)
            .await
    }

    pub(crate) async fn check_employment_type_on<'a>(
        &self,
        client: impl Into<bilibi_ports::PortClient<'a>>,
        scope: &Scope,
        company_id: i64,
        code: &str,
    ) -> Result<()> {
        let choices = self.employment_types(client, scope, company_id).await?;
        if choices.iter().any(|choice| choice.code == code) {
            Ok(())
        } else {
            let codes: Vec<&str> = choices
                .iter()
                .take(10)
                .map(|choice| choice.code.as_str())
                .collect();
            let suffix = if choices.len() > 10 { ", ..." } else { "" };
            let message = if codes.is_empty() {
                format!(
                    "employment_type '{code}' is not an active company choice; list choices with people.reference_data.entry.list or create one with people.reference_data.entry.create (kind: 'employment_type')"
                )
            } else {
                let available = codes.join(", ");
                format!(
                    "employment_type '{code}' is not an active company choice (active: {available}{suffix}); list choices with people.reference_data.entry.list or create one with people.reference_data.entry.create (kind: 'employment_type')"
                )
            };
            Err(WorkforceError::Invalid(vec![FieldError::new(
                "employment_type",
                message,
            )]))
        }
    }

    /// Resolves `(person_id, affiliation_id)` for an employment write without
    /// taking locks. When `affiliation_id` is omitted, looks up the person's
    /// linked affiliations at `company_id` through Core Affiliation and picks
    /// the sole available (not yet employed) affiliation. When `person_id` is
    /// omitted, reads the linked affiliation's standing through Core. Commit
    /// still takes Core Affiliation's `lock_for_employment_at` proof inside the
    /// transaction in the global lock order.
    pub(crate) async fn resolve_employment_identity(
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        person_id: Option<i64>,
        affiliation_id: Option<i64>,
    ) -> Result<(i64, i64)> {
        match (person_id, affiliation_id) {
            (None, None) => Err(WorkforceError::Invalid(vec![FieldError::new(
                "person_id",
                "give person_id, affiliation_id, or both",
            )])),
            (Some(person), Some(affiliation)) => Ok((person, affiliation)),
            (Some(person), None) => {
                if person <= 0 {
                    return Err(WorkforceError::Invalid(vec![FieldError::new(
                        "person_id",
                        "is invalid",
                    )]));
                }
                let page = bilibi_affiliation::identity::search(
                    client,
                    scope,
                    &bilibi_affiliation::Search {
                        person_id: Some(PersonId::new(person)?),
                        organisation_id: Some(OrganisationId::new(company_id)?),
                        include_unlinked: false,
                        on: None,
                        page: 1,
                        page_size: 100,
                    },
                )
                .await?;
                if page.entries.is_empty() {
                    return Err(WorkforceError::Invalid(vec![FieldError::new(
                        "affiliation_id",
                        "person has no active affiliation with this company; create one with core.affiliation.create (or create the contact with core.affiliation.contact.create) or pass affiliation_id",
                    )]));
                }
                let ids: Vec<i64> = page.entries.iter().map(|entry| entry.id.get()).collect();
                let employed: Vec<i64> = client
                    .query(
                        "SELECT affiliation_id FROM people_workforce_employments \
                         WHERE tenant_id = $1 AND company_id = $2 AND affiliation_id = ANY($3::bigint[])",
                        &[&scope.tenant(), &company_id, &ids],
                    )
                    .await
                    .map_err(Error::from)?
                    .into_iter()
                    .map(|row| row.get(0))
                    .collect();
                let available: Vec<i64> = ids
                    .into_iter()
                    .filter(|id| !employed.contains(id))
                    .collect();
                let complete = page.total as usize == page.entries.len();
                if available.is_empty() && complete {
                    return Err(WorkforceError::DuplicateAffiliation);
                }
                if available.len() == 1 && complete {
                    return Ok((person, available[0]));
                }
                Err(WorkforceError::Invalid(vec![FieldError::new(
                    "affiliation_id",
                    "person has multiple available affiliations with this company; pass affiliation_id (list them with core.affiliation.list)",
                )]))
            }
            (None, Some(affiliation)) => {
                if affiliation <= 0 {
                    return Err(WorkforceError::Invalid(vec![FieldError::new(
                        "affiliation_id",
                        "is invalid",
                    )]));
                }
                match bilibi_affiliation::identity::account_standing(
                    client,
                    scope.tenant(),
                    AffiliationId::new(affiliation)?,
                )
                .await?
                {
                    Some((person, org)) if org.get() == company_id => {
                        Ok((person.get(), affiliation))
                    }
                    _ => Err(WorkforceError::AffiliationMismatch),
                }
            }
        }
    }

    /// Preview-time check of concrete `employee_number` and
    /// `supervisor_employment_id` when `person_id` or `affiliation_id` is a
    /// same-plan `$ref` (so `employments::check_new` cannot run on the
    /// affiliation yet).
    pub(crate) async fn preview_check_create_references(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        employee_number: &str,
        supervisor_employment_id: Option<i64>,
    ) -> Result<()> {
        let mut errors = Vec::new();
        if !employee_number.is_empty() {
            let taken = client
                .query_opt(
                    "SELECT 1 FROM people_workforce_employments WHERE company_id = $1 AND employee_number = $2",
                    &[&company_id, &employee_number],
                )
                .await
                .map_err(Error::from)?;
            if taken.is_some() {
                errors.push(FieldError::new("employee_number", "has already been taken"));
            }
        }
        if let Some(supervisor) = supervisor_employment_id {
            let statuses = self
                .working_statuses(client, scope, company_id)
                .await?
                .value
                .unwrap_or_default();
            match employments::find(client, scope.tenant(), company_id, supervisor).await? {
                None => errors.push(FieldError::new("supervisor_employment_id", "is invalid")),
                Some(row) if !statuses.contains(&row.employment.status) => {
                    errors.push(FieldError::new(
                        "supervisor_employment_id",
                        "must be a working employee of the company",
                    ));
                }
                Some(_) => {}
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(WorkforceError::Invalid(errors))
        }
    }

    /// Active `employment_type` reference entries for the employment picker.
    /// No dependency from Employee Workspace
    /// to Reference Data: Workforce owns the employment input contract.
    pub async fn employment_types<'a>(
        &self,
        client: impl Into<bilibi_ports::PortClient<'a>>,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<EmploymentType>> {
        let client = client.into();
        bilibi_ports::on_client!(client, |c| authorization::authorize(
            c,
            scope,
            company_id,
            crate::EMPLOYMENT_MANAGE
        )
        .await)?;
        match self
            .ports
            .call(
                client,
                scope,
                "people/reference_data.employment_types",
                &serde_json::json!({"company_id":company_id}),
            )
            .await
        {
            Ok(types) => Ok(types),
            Err(bilibi_ports::PortError::Unavailable(_)) => Err(WorkforceError::Unavailable),
            Err(bilibi_ports::PortError::Refused(error)) => Err(error.into()),
            Err(bilibi_ports::PortError::Shape { .. }) => {
                Err(WorkforceError::Failed(Error::Internal))
            }
        }
    }
}
