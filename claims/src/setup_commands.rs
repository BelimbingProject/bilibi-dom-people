//! Claim catalogue, policy and assignment writes on the caller's transaction.
//! The setup page and AI Connect both call these methods.
use crate::{
    assignments, catalog, normalize_currencies, policies, unique_ids, writable, Assignment,
    AssignmentMembers, Category, ClaimType, Claims, ClaimsError, NewAssignment, NewCategory,
    NewClaimType, NewPolicy, Policy, CURRENCIES_KEY, MANAGE,
};
use bilibi_database::MutationTransaction;
use bilibi_party_ids::OrganisationId;
use bilibi_people_workforce::{authorization, FieldError};
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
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

impl Claims {
    pub(crate) async fn lock_setup(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
    ) -> crate::Result<()> {
        writable(tx.sql(), scope, company_id).await?;
        authorization::authorize(tx.sql(), scope, company_id, MANAGE).await?;
        Ok(())
    }

    pub(crate) async fn put_currencies_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        codes: &[String],
    ) -> crate::Result<Vec<String>> {
        let codes = normalize_currencies(codes)?;
        self.lock_setup(tx, scope, company_id).await?;
        self.settings
            .put(
                tx,
                scope,
                Target::Company(OrganisationId::new(company_id)?),
                CURRENCIES_KEY,
                json!(codes),
            )
            .await?;
        Ok(codes)
    }

    pub(crate) async fn create_category_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewCategory,
    ) -> crate::Result<Category> {
        let valid = catalog::validate_category(new).map_err(ClaimsError::Invalid)?;
        self.lock_setup(tx, scope, company_id).await?;
        catalog::check_category_code(tx.sql(), company_id, &valid.code).await?;
        catalog::insert_category(tx, scope.tenant(), company_id, valid).await
    }

    pub(crate) async fn set_category_active_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        category_id: i64,
        active: bool,
    ) -> crate::Result<Applied<Category>> {
        self.lock_setup(tx, scope, company_id).await?;
        let category = catalog::lock_category(tx.sql(), scope.tenant(), company_id, category_id)
            .await?
            .ok_or(ClaimsError::NotFound)?;
        if category.active == active {
            return Ok(Applied::Unchanged(category));
        }
        Ok(Applied::Wrote(
            catalog::set_category_active(tx, category, active).await?,
        ))
    }

    pub(crate) async fn create_claim_type_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewClaimType,
    ) -> crate::Result<ClaimType> {
        let valid = catalog::validate_claim_type(new).map_err(ClaimsError::Invalid)?;
        self.lock_setup(tx, scope, company_id).await?;
        let category =
            catalog::find_category(tx.sql(), scope.tenant(), company_id, new.category_id)
                .await?
                .ok_or(ClaimsError::CategoryNotFound)?;
        catalog::check_claim_type_code(tx.sql(), company_id, &valid.code).await?;
        catalog::insert_claim_type(tx, scope.tenant(), company_id, category.id, valid).await
    }

    pub(crate) async fn set_claim_type_active_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        claim_type_id: i64,
        active: bool,
    ) -> crate::Result<Applied<ClaimType>> {
        self.lock_setup(tx, scope, company_id).await?;
        let claim_type =
            catalog::lock_claim_type(tx.sql(), scope.tenant(), company_id, claim_type_id)
                .await?
                .ok_or(ClaimsError::NotFound)?;
        if claim_type.active == active {
            return Ok(Applied::Unchanged(claim_type));
        }
        Ok(Applied::Wrote(
            catalog::set_claim_type_active(tx, claim_type, active).await?,
        ))
    }

    /// The field checks of a policy before its plan runs. An earlier step may
    /// set the company's currency list, so only the write checks the list.
    pub(crate) async fn preview_policy(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        new: &NewPolicy,
    ) -> crate::Result<()> {
        let places = self.places(client, scope, &new.currency).await?;
        let own = [new.currency.trim().to_ascii_uppercase()];
        policies::validate(new, &own, places).map_err(ClaimsError::Invalid)?;
        Ok(())
    }

    pub(crate) async fn create_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewPolicy,
    ) -> crate::Result<Policy> {
        self.lock_setup(tx, scope, company_id).await?;
        let currencies = self.company_currencies(tx.sql(), scope, company_id).await?;
        let places = self.places(tx.sql(), scope, &new.currency).await?;
        let mut valid =
            policies::validate(new, &currencies, places).map_err(ClaimsError::Invalid)?;
        let claim_type =
            catalog::lock_claim_type(tx.sql(), scope.tenant(), company_id, new.claim_type_id)
                .await?
                .ok_or(ClaimsError::ClaimTypeNotFound)?;
        policies::apply_receipt_rule(&mut valid, &claim_type).map_err(ClaimsError::Invalid)?;
        if policies::overlaps(
            tx.sql(),
            scope.tenant(),
            company_id,
            claim_type.id,
            valid.effective_from,
            valid.effective_to,
        )
        .await?
        {
            return Err(ClaimsError::OverlappingPolicy);
        }
        policies::insert(tx, scope.tenant(), company_id, claim_type.id, valid).await
    }

    pub(crate) async fn end_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        policy_id: i64,
        effective_to: Date,
    ) -> crate::Result<Policy> {
        self.lock_setup(tx, scope, company_id).await?;
        let unlocked = policies::find(tx.sql(), scope.tenant(), company_id, policy_id)
            .await?
            .ok_or(ClaimsError::NotFound)?;
        catalog::lock_claim_type(tx.sql(), scope.tenant(), company_id, unlocked.claim_type_id)
            .await?;
        let policy = policies::lock(tx.sql(), scope.tenant(), company_id, policy_id)
            .await?
            .ok_or(ClaimsError::NotFound)?;
        if policy.effective_to.is_some() {
            return Err(ClaimsError::AlreadyEnded);
        }
        if effective_to < policy.effective_from {
            return Err(ClaimsError::Invalid(vec![FieldError::new(
                "effective_to",
                "must not be before the start date",
            )]));
        }
        if policies::requests_after(
            tx.sql(),
            scope.tenant(),
            company_id,
            policy.id,
            effective_to,
        )
        .await?
        {
            return Err(ClaimsError::RequestsAfterEnd);
        }
        policies::end(tx, policy, effective_to).await
    }

    pub(crate) async fn create_assignment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewAssignment,
    ) -> crate::Result<Assignment> {
        let valid = assignments::validate(new).map_err(ClaimsError::Invalid)?;
        self.lock_setup(tx, scope, company_id).await?;
        assignments::check_code(tx.sql(), company_id, &valid.code).await?;
        assignments::insert(tx, scope.tenant(), company_id, valid).await
    }

    pub(crate) async fn end_assignment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        assignment_id: i64,
        effective_to: Date,
    ) -> crate::Result<Assignment> {
        self.lock_setup(tx, scope, company_id).await?;
        let mut assignment = assignments::lock(tx.sql(), scope.tenant(), company_id, assignment_id)
            .await?
            .ok_or(ClaimsError::NotFound)?;
        if assignment.effective_to.is_some() {
            return Err(ClaimsError::AlreadyEnded);
        }
        assignments::members_of(tx.sql(), scope.tenant(), company_id, &mut assignment).await?;
        if effective_to < assignment.effective_from {
            return Err(ClaimsError::Invalid(vec![FieldError::new(
                "effective_to",
                "must not be before the start date",
            )]));
        }
        assignments::end(tx, assignment, effective_to).await
    }

    pub(crate) async fn set_assignment_members_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        assignment_id: i64,
        claim_type_ids: &[i64],
        employee_ids: &[i64],
    ) -> crate::Result<Applied<AssignmentMembers>> {
        let claim_type_ids = unique_ids(claim_type_ids).ok_or(ClaimsError::ClaimTypeNotFound)?;
        let employee_ids = unique_ids(employee_ids).ok_or(ClaimsError::EmployeeNotFound)?;
        if !employee_ids.is_empty() {
            let found = self
                .workforce
                .employees_at_any_status(tx.sql(), scope, company_id, Some(&employee_ids))
                .await?
                .value
                .unwrap_or_default();
            if found.len() != employee_ids.len() {
                return Err(ClaimsError::EmployeeNotFound);
            }
        }
        self.lock_setup(tx, scope, company_id).await?;
        let assignment = assignments::lock(tx.sql(), scope.tenant(), company_id, assignment_id)
            .await?
            .ok_or(ClaimsError::NotFound)?;
        if !catalog::all_claim_types_in_company(
            tx.sql(),
            scope.tenant(),
            company_id,
            &claim_type_ids,
        )
        .await?
        {
            return Err(ClaimsError::ClaimTypeNotFound);
        }
        let (members, changed) =
            assignments::replace_members(tx, &assignment, claim_type_ids, employee_ids).await?;
        Ok(if changed {
            Applied::Wrote(members)
        } else {
            Applied::Unchanged(members)
        })
    }
}
