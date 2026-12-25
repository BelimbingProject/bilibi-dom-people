//! The assessment and standing part of the Skills facade (Bilimbi Skills).
use crate::{
    access, assessments, standing, AssessableEmployee, Assessment, AssessmentDecision,
    AssessmentFilters, AssessmentInput, AssessmentQueue, AssessmentView, Coverage, Result,
    ReviewDecision, ScoreView, Skills, SkillsError, Standing, ASSESSMENTS_APPROVE,
    ASSESSMENTS_MANAGE, ASSESSMENTS_REVIEW, ASSESSMENTS_SUBMIT, ASSESSMENTS_VIEW,
    REASSESSMENTS_SUBMIT, SELF_VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::civil::Date;

impl Skills {
    /// Submits evidence for a working employee in the actor's reach, never
    /// themselves. A request key replays the same five input facts as Bilimbi;
    /// an altered subject, skill, level, evidence or date is KeyConflict.
    pub async fn submit_assessment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &AssessmentInput,
    ) -> Result<Assessment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(
                client,
                scope,
                company_id,
                ASSESSMENTS_SUBMIT,
                "submit_assessment",
            )
            .await?;
        let (row, replay) = self
            .submit_assessment_in(&mut tx, scope, company_id, input)
            .await?;
        if replay {
            tx.rollback().await?;
        } else {
            tx.commit().await?;
        }
        Ok(row)
    }

    pub(crate) async fn submit_assessment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &AssessmentInput,
    ) -> Result<(Assessment, bool)> {
        let today = assessments::today(tx.sql(), scope.tenant(), company_id).await?;
        let input = assessments::normalize(input, today)?;
        let mut w = self
            .guard_in(tx, scope, company_id, ASSESSMENTS_SUBMIT)
            .await?;
        // Company -> employment -> assessment. This also fences account
        // relinking (which takes the company lock) while we prove this is not self.
        self.workforce
            .lock_working_employee(&*w.tx, scope, company_id, input.employee_id)
            .await?;
        self.workforce
            .employee(w.sql(), scope, company_id, input.employee_id)
            .await?
            .require_current()?;
        if self
            .workforce
            .linked_employee(w.sql(), scope, company_id)
            .await?
            == Some(input.employee_id)
        {
            return Err(SkillsError::SelfAssessment);
        }
        let reach = access::reach(self, w.sql(), scope, company_id).await?;
        if !reach.contains(input.employee_id) {
            return Err(SkillsError::OutOfReach);
        }
        if let Some(row) = assessments::replay(&w, &input).await? {
            return Ok((row, true));
        }
        let row = assessments::insert(self, &mut w, scope, &input).await?;
        Ok((row, false))
    }

    /// Verifies or returns pending work within reach. Both the assessor and
    /// subject are refused; returning needs a note. Corrections are new facts.
    pub async fn review_assessment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        assessment_id: i64,
        decision: ReviewDecision,
        note: Option<&str>,
    ) -> Result<Assessment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(
                client,
                scope,
                company_id,
                ASSESSMENTS_REVIEW,
                "review_assessment",
            )
            .await?;
        let row = self
            .review_assessment_in(&mut tx, scope, company_id, assessment_id, decision, note)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn review_assessment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        assessment_id: i64,
        decision: ReviewDecision,
        note: Option<&str>,
    ) -> Result<Assessment> {
        let mut w = self
            .guard_in(tx, scope, company_id, ASSESSMENTS_REVIEW)
            .await?;
        let note = assessments::note(note, decision)?;
        let subject = assessments::get(w.sql(), w.tenant, company_id, assessment_id).await?;
        self.workforce
            .lock_employee_subject(&*w.tx, scope, company_id, subject.employee_id)
            .await?;
        let row = assessments::lock(&w, assessment_id).await?;
        if row.status != "pending_review" {
            return Err(SkillsError::NotPending);
        }
        let reach = access::reach(self, w.sql(), scope, company_id).await?;
        if !reach.contains(row.employee_id) {
            return Err(SkillsError::OutOfReach);
        }
        access::independent(
            self,
            w.sql(),
            scope,
            company_id,
            row.employee_id,
            row.assessor_user_id,
        )
        .await?;
        let kind = match decision {
            ReviewDecision::Verify => "verified",
            ReviewDecision::Return => "returned",
        };
        assessments::decide(&mut w, row, kind, note).await
    }

    /// Finalizes verified work with the independent approve capability.
    /// Bilimbi deliberately grants finalizers company-wide reach; they may
    /// also have reviewed it, but may never be its assessor or subject.
    pub async fn finalize_assessment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        assessment_id: i64,
    ) -> Result<Assessment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(
                client,
                scope,
                company_id,
                ASSESSMENTS_APPROVE,
                "finalize_assessment",
            )
            .await?;
        let row = self
            .finalize_assessment_in(&mut tx, scope, company_id, assessment_id)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn finalize_assessment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        assessment_id: i64,
    ) -> Result<Assessment> {
        let mut w = self
            .guard_in(tx, scope, company_id, ASSESSMENTS_APPROVE)
            .await?;
        let subject = assessments::get(w.sql(), w.tenant, company_id, assessment_id).await?;
        self.workforce
            .lock_employee_subject(&*w.tx, scope, company_id, subject.employee_id)
            .await?;
        let row = assessments::lock(&w, assessment_id).await?;
        if row.status != "verified" {
            return Err(SkillsError::NotVerified);
        }
        access::independent(
            self,
            w.sql(),
            scope,
            company_id,
            row.employee_id,
            row.assessor_user_id,
        )
        .await?;
        let row = assessments::decide(&mut w, row, "finalized", None).await?;
        assessments::refresh_score(&mut w, &row).await?;
        crate::actions::close_after_finalization(&mut w, &row).await?;
        Ok(row)
    }

    /// Working employees reachable for assessment or reassessment, by name,
    /// excluding the actor even when they hold assessments.manage.
    pub async fn assessable(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<AssessableEmployee>> {
        let client = db.get().await.map_err(Error::from)?;
        access::authorize_any(
            &**client,
            scope,
            company_id,
            &[ASSESSMENTS_SUBMIT, REASSESSMENTS_SUBMIT],
        )
        .await?;
        self.current_company(&**client, scope, company_id).await?;
        let reach = access::reach(self, &**client, scope, company_id).await?;
        let own = self
            .workforce
            .linked_employee(&**client, scope, company_id)
            .await?;
        let employees = self
            .workforce
            .employees(&**client, scope, company_id)
            .await?
            .require_current()?;
        let mut options = Vec::new();
        for employee in employees {
            let id = access::employee_id(&employee)?;
            if reach.contains(id) && own != Some(id) {
                options.push(AssessableEmployee {
                    id,
                    name: format!("{} ({})", employee.display_name, employee.employee_number),
                });
            }
        }
        options.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(options)
    }

    /// The newest 200 assessments within reach, optionally filtered.
    pub async fn list_assessments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        filters: &AssessmentFilters,
    ) -> Result<Vec<AssessmentView>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, ASSESSMENTS_VIEW).await?;
        self.current_company(&**client, scope, company_id).await?;
        let reach = access::reach(self, &**client, scope, company_id).await?;
        let rows =
            assessments::list(&**client, scope.tenant(), company_id, &reach, filters).await?;
        assessments::present(self, &**client, scope, company_id, rows).await
    }

    /// Oldest independent review work in reach, company-wide finalization
    /// work, and the actor's returned work that has no correction. Each starts
    /// with at most 200 candidates before independence filtering, as Bilimbi
    /// does; a capability is rechecked for each decision bucket.
    pub async fn assessment_queue(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<AssessmentQueue> {
        let client = db.get().await.map_err(Error::from)?;
        access::authorize_any(
            &**client,
            scope,
            company_id,
            &[
                ASSESSMENTS_VIEW,
                ASSESSMENTS_SUBMIT,
                ASSESSMENTS_REVIEW,
                ASSESSMENTS_APPROVE,
            ],
        )
        .await?;
        self.current_company(&**client, scope, company_id).await?;
        let reach = access::reach(self, &**client, scope, company_id).await?;
        let own = self
            .workforce
            .linked_employee(&**client, scope, company_id)
            .await?;
        let review =
            if authorization::allowed(&**client, scope, company_id, ASSESSMENTS_REVIEW).await {
                assessments::queue_rows(
                    &**client,
                    scope.tenant(),
                    company_id,
                    reach.ids(),
                    scope.user(),
                    own,
                    "pending_review",
                )
                .await?
            } else {
                vec![]
            };
        let finalize =
            if authorization::allowed(&**client, scope, company_id, ASSESSMENTS_APPROVE).await {
                assessments::queue_rows(
                    &**client,
                    scope.tenant(),
                    company_id,
                    None,
                    scope.user(),
                    own,
                    "verified",
                )
                .await?
            } else {
                vec![]
            };
        let returned = assessments::queue_rows(
            &**client,
            scope.tenant(),
            company_id,
            None,
            scope.user(),
            own,
            "returned",
        )
        .await?;
        Ok(AssessmentQueue {
            review: assessments::present(self, &**client, scope, company_id, review).await?,
            finalize: assessments::present(self, &**client, scope, company_id, finalize).await?,
            returned: assessments::present(self, &**client, scope, company_id, returned).await?,
        })
    }

    /// The append-only trail of an assessment within the reader's reach.
    pub async fn assessment_decisions(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        assessment_id: i64,
    ) -> Result<Vec<AssessmentDecision>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, ASSESSMENTS_VIEW).await?;
        self.current_company(&**client, scope, company_id).await?;
        let reach = access::reach(self, &**client, scope, company_id).await?;
        let row = assessments::get(&**client, scope.tenant(), company_id, assessment_id).await?;
        if !reach.contains(row.employee_id) {
            return Err(SkillsError::NotFound);
        }
        assessments::decisions(&**client, scope.tenant(), company_id, assessment_id).await
    }

    /// Finalized scores with gaps within reach, mandatory and highest
    /// priority first; at most 500.
    pub async fn gaps(&self, db: &Db, scope: &Scope, company_id: i64) -> Result<Vec<ScoreView>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, ASSESSMENTS_VIEW).await?;
        self.current_company(&**client, scope, company_id).await?;
        let reach = access::reach(self, &**client, scope, company_id).await?;
        standing::gaps(self, &**client, scope, company_id, &reach).await
    }

    /// The signed-in working employee's scores, visible actions and pending
    /// reassessments. The employment link is resolved afresh on every call.
    pub async fn standing(&self, db: &Db, scope: &Scope, company_id: i64) -> Result<Standing> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, SELF_VIEW).await?;
        self.current_company(&**client, scope, company_id).await?;
        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SELF_VIEW)
            .await?;
        standing::own(self, &**client, scope, company_id, me.employee_id).await
    }

    /// Active critical skills and current competent working holders at the
    /// company's backup minimum; assessments.view plus assessments.manage.
    pub async fn coverage(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        as_of: Date,
    ) -> Result<Vec<Coverage>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company_id, ASSESSMENTS_VIEW).await?;
        self.current_company(&**client, scope, company_id).await?;
        if !authorization::allowed(&**client, scope, company_id, ASSESSMENTS_MANAGE).await {
            return Err(SkillsError::OutOfReach);
        }
        standing::coverage(self, &**client, scope, company_id, as_of).await
    }
}
