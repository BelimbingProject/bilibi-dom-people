//! Reviewed agent operations for creating and updating employments.
//! Both the Employees page and AI Connect run through these handlers.
use super::{facade, parse, refusal, visible};
use crate::{FieldError, NewEmployment, Workforce, WorkforceError, EMPLOYMENT_MANAGE, MODULE};
use bilibi_agent_api::{
    CreatedRecord, OperationClient, OperationFuture, PlanReferences, WriteHandler,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_party_ids::{AffiliationId, OrganisationId, PersonId};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) const CREATE_REFERENCES: &[(&str, &str)] = &[
    ("person_id", "person"),
    ("affiliation_id", "affiliation"),
    ("supervisor_employment_id", "employment"),
];

async fn lock_company_before_plan(
    tx: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
) -> bilibi_agent_api::Result<()> {
    bilibi_company::lock_company_writes(tx, scope).await?;
    Ok(())
}

fn optional_date(
    field: &'static str,
    value: Option<String>,
) -> Result<Option<Date>, WorkforceError> {
    match value {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => text
            .parse::<Date>()
            .map(Some)
            .map_err(|_| WorkforceError::Invalid(vec![FieldError::new(field, "is invalid")])),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    company_id: i64,
    #[serde(default)]
    person_id: Option<i64>,
    #[serde(default)]
    affiliation_id: Option<i64>,
    #[serde(default)]
    employee_number: Option<String>,
    employment_type: String,
    status: String,
    #[serde(default)]
    employment_start: Option<String>,
    #[serde(default)]
    employment_end: Option<String>,
    #[serde(default)]
    supervisor_employment_id: Option<i64>,
}
impl CreateBody {
    fn employment(
        &self,
        person_id: i64,
        affiliation_id: i64,
    ) -> Result<NewEmployment, WorkforceError> {
        let mut errors = Vec::new();
        let start = match optional_date("employment_start", self.employment_start.clone()) {
            Ok(date) => date,
            Err(WorkforceError::Invalid(found)) => {
                errors.extend(found);
                None
            }
            Err(error) => return Err(error),
        };
        let end = match optional_date("employment_end", self.employment_end.clone()) {
            Ok(date) => date,
            Err(WorkforceError::Invalid(found)) => {
                errors.extend(found);
                None
            }
            Err(error) => return Err(error),
        };
        if !errors.is_empty() {
            return Err(WorkforceError::Invalid(errors));
        }
        let mut new = NewEmployment::new(
            person_id,
            affiliation_id,
            self.employee_number.clone().unwrap_or_default(),
            self.employment_type.clone(),
            self.status.clone(),
        );
        if self
            .employee_number
            .as_deref()
            .is_none_or(|number| number.trim().is_empty())
        {
            new.employee_number = None;
        }
        new.employment_start = start;
        new.employment_end = end;
        new.supervisor_employment_id = self.supervisor_employment_id;
        Ok(new)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateBody {
    company_id: i64,
    employee_id: i64,
    version: i64,
    field: String,
    value: String,
}

fn stripped_for_preview(
    value: &Value,
    references: &PlanReferences,
) -> bilibi_agent_api::Result<CreateBody> {
    let mut cleaned = value.clone();
    let Some(object) = cleaned.as_object_mut() else {
        return Err(Error::Invalid.into());
    };
    for field in ["person_id", "affiliation_id", "supervisor_employment_id"] {
        if references.contains(field) {
            object.remove(field);
        }
    }
    parse::<CreateBody>(&cleaned)
}

async fn preview_create(
    client: &dyn OperationClient,
    scope: &Scope,
    value: &Value,
    references: &PlanReferences,
) -> bilibi_agent_api::Result<Value> {
    references.require(CREATE_REFERENCES)?;
    let body = stripped_for_preview(value, references)?;
    let person_ref = references.contains("person_id");
    let affiliation_ref = references.contains("affiliation_id");
    let supervisor_ref = references.contains("supervisor_employment_id");
    if !person_ref && !affiliation_ref && body.person_id.is_none() && body.affiliation_id.is_none()
    {
        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
            "person_id",
            "give person_id, affiliation_id, or both",
        )])));
    }
    let connection = client.sql_client().await?;
    crate::authorization::authorize(connection, scope, body.company_id, EMPLOYMENT_MANAGE)
        .await
        .map_err(refusal)?;
    crate::authorization::authorize_workspace_employment(
        connection,
        scope,
        body.company_id,
        false,
        false,
    )
    .await
    .map_err(refusal)?;
    bilibi_company::require_writable(connection, scope, body.company_id, false)
        .await
        .map(|_| ())
        .map_err(WorkforceError::from)
        .map_err(refusal)?;
    let check_person = body.person_id.unwrap_or(1);
    let check_affiliation = body.affiliation_id.unwrap_or(1);
    let new = body
        .employment(check_person, check_affiliation)
        .map_err(refusal)?;
    let valid = crate::employments::validate(&new)
        .map_err(WorkforceError::Invalid)
        .map_err(refusal)?;
    let owner = facade()?;
    owner
        .check_employment_type_on(connection, scope, body.company_id, &valid.employment_type)
        .await
        .map_err(refusal)?;
    if !valid.employee_number.is_empty()
        && !client.reserve_preview_value(
            "people.workforce.employee_number",
            &format!("{}:{}", body.company_id, valid.employee_number),
        )
    {
        return Err(refusal(WorkforceError::Invalid(vec![FieldError::new(
            "employee_number",
            "has already been taken",
        )])));
    }
    let (preview_person, preview_affiliation) = if !person_ref && !affiliation_ref {
        let (person_id, affiliation_id) = Workforce::resolve_employment_identity(
            connection,
            scope,
            body.company_id,
            body.person_id,
            body.affiliation_id,
        )
        .await
        .map_err(refusal)?;
        let standing = bilibi_affiliation::identity::account_standing(
            connection,
            scope.tenant(),
            AffiliationId::new(affiliation_id)
                .map_err(WorkforceError::from)
                .map_err(refusal)?,
        )
        .await
        .map_err(WorkforceError::from)
        .map_err(refusal)?;
        let expected_person = PersonId::new(person_id)
            .map_err(WorkforceError::from)
            .map_err(refusal)?;
        let expected_company = OrganisationId::new(body.company_id)
            .map_err(WorkforceError::from)
            .map_err(refusal)?;
        if standing != Some((expected_person, expected_company)) {
            return Err(refusal(WorkforceError::AffiliationMismatch));
        }
        bilibi_person::check_account_binding(connection, scope, expected_person)
            .await
            .map_err(WorkforceError::from)
            .map_err(refusal)?;
        if !client
            .reserve_preview_value("people.workforce.affiliation", &affiliation_id.to_string())
        {
            return Err(refusal(WorkforceError::DuplicateAffiliation));
        }
        let statuses = owner
            .working_statuses(connection, scope, body.company_id)
            .await
            .map_err(refusal)?
            .value
            .unwrap_or_default();
        crate::employments::check_new(
            connection,
            scope.tenant(),
            body.company_id,
            affiliation_id,
            &valid,
            &statuses,
        )
        .await
        .map_err(refusal)?;
        (json!(person_id), json!(affiliation_id))
    } else {
        owner
            .preview_check_create_references(
                connection,
                scope,
                body.company_id,
                &valid.employee_number,
                valid.supervisor_employment_id,
            )
            .await
            .map_err(refusal)?;
        let person = if person_ref {
            value["person_id"].clone()
        } else {
            json!(body.person_id)
        };
        let affiliation = if affiliation_ref {
            value["affiliation_id"].clone()
        } else {
            json!(body.affiliation_id)
        };
        (person, affiliation)
    };
    let preview_supervisor = if supervisor_ref {
        value["supervisor_employment_id"].clone()
    } else {
        json!(valid.supervisor_employment_id)
    };
    Ok(json!({
        "summary": "Create employment",
        "company_id": body.company_id,
        "person_id": preview_person,
        "affiliation_id": preview_affiliation,
        "employee_number": (!valid.employee_number.is_empty()).then_some(valid.employee_number),
        "employment_type": valid.employment_type,
        "status": valid.status,
        "employment_start": valid.employment_start.map(|date| date.to_string()),
        "employment_end": valid.employment_end.map(|date| date.to_string()),
        "supervisor_employment_id": preview_supervisor,
    }))
}

pub(super) struct CreateEmployment;
impl WriteHandler for CreateEmployment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn record_name(&self) -> Option<&'static str> {
        Some("Employment")
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "employment",
            id_pointer: "/id",
        })
    }
    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        CREATE_REFERENCES
    }
    fn lock_before_plan<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
        scope: &'a Scope,
        _input: &'a Value,
    ) -> OperationFuture<'a, ()> {
        Box::pin(lock_company_before_plan(tx, scope))
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_create(client, scope, value, &PlanReferences::default())
                .await
                .map(Into::into)
        })
    }
    fn preview_dependent<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
        references: &'a PlanReferences,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            preview_create(client, scope, value, references)
                .await
                .map(Into::into)
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let body = parse::<CreateBody>(value)?;
            if body.person_id.is_none() || body.affiliation_id.is_none() {
                crate::authorization::authorize(
                    tx.sql(),
                    scope,
                    body.company_id,
                    EMPLOYMENT_MANAGE,
                )
                .await
                .map_err(refusal)?;
                crate::authorization::authorize_workspace_employment(
                    tx.sql(),
                    scope,
                    body.company_id,
                    false,
                    false,
                )
                .await
                .map_err(refusal)?;
            }
            let (person_id, affiliation_id) = Workforce::resolve_employment_identity(
                tx.sql(),
                scope,
                body.company_id,
                body.person_id,
                body.affiliation_id,
            )
            .await
            .map_err(refusal)?;
            let new = body
                .employment(person_id, affiliation_id)
                .map_err(refusal)?;
            let row = facade()?
                .create_employment_in(tx, scope, body.company_id, &new, true)
                .await
                .map_err(refusal)?;
            Ok(visible(tx, scope, body.company_id, &row).await.into())
        })
    }
}

pub(super) struct UpdateEmployment;
impl WriteHandler for UpdateEmployment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn lock_before_plan<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
        scope: &'a Scope,
        _input: &'a Value,
    ) -> OperationFuture<'a, ()> {
        Box::pin(lock_company_before_plan(tx, scope))
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let body = parse::<UpdateBody>(value)?;
            let connection = client.sql_client().await?;
            crate::authorization::authorize(connection, scope, body.company_id, EMPLOYMENT_MANAGE)
                .await
                .map_err(refusal)?;
            crate::authorization::authorize_workspace_employment(
                connection,
                scope,
                body.company_id,
                true,
                body.field == "department_id",
            )
            .await
            .map_err(refusal)?;
            bilibi_company::require_writable(connection, scope, body.company_id, false)
                .await
                .map(|_| ())
                .map_err(WorkforceError::from)
                .map_err(refusal)?;
            let change = crate::employments::field_change(&body.field, &body.value, body.version)
                .map_err(refusal)?;
            if body.employee_id <= 0 {
                return Err(refusal(WorkforceError::NotFound));
            }
            let current = crate::employments::find(
                connection,
                scope.tenant(),
                body.company_id,
                body.employee_id,
            )
            .await
            .map_err(refusal)?
            .ok_or_else(|| refusal(WorkforceError::NotFound))?
            .employment;
            if current.version != body.version {
                return Err(refusal(WorkforceError::Stale));
            }
            let valid = crate::employments::validate_change(&current, &change)
                .map_err(WorkforceError::Invalid)
                .map_err(refusal)?;
            let owner = facade()?;
            if change.employment_type.is_some() {
                owner
                    .check_employment_type_on(
                        connection,
                        scope,
                        body.company_id,
                        &valid.employment_type,
                    )
                    .await
                    .map_err(refusal)?;
            }
            let statuses = owner
                .working_statuses(connection, scope, body.company_id)
                .await
                .map_err(refusal)?
                .value
                .unwrap_or_default();
            crate::employments::check_change(
                connection,
                scope.tenant(),
                body.company_id,
                &current,
                &valid,
                &statuses,
            )
            .await
            .map_err(refusal)?;
            Ok(json!({
                "summary": "Update employment",
                "company_id": body.company_id,
                "employee_id": body.employee_id,
                "version": body.version,
                "field": body.field,
                "value": body.value,
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let body = parse::<UpdateBody>(value)?;
            let change = crate::employments::field_change(&body.field, &body.value, body.version)
                .map_err(refusal)?;
            let row = facade()?
                .update_employment_in(tx, scope, body.company_id, body.employee_id, &change, true)
                .await
                .map_err(refusal)?;
            Ok(visible(tx, scope, body.company_id, &row).await.into())
        })
    }
}
