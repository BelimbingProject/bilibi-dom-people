//! Reassessment and development-action part of the one Skills facade.
//! Mirrors Bilimbi Skills' public delegates, with sealed scopes on every call.
use crate::{
    access, action_rows,
    actions::{self, Progress},
    Action, ActionEvent, ActionGroup, ActionInput, ActionPlan, ActionType, ActionView,
    AssessableEmployee, NewActionType, Result, Skills, SkillsError, ACTIONS_APPROVE,
    ACTIONS_MANAGE, ACTIONS_UPDATE, ACTIONS_VIEW, CATALOG_MANAGE,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::civil::Date;

impl Skills {
    pub async fn list_action_types(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<ActionType>> {
        let client = db.get().await.map_err(Error::from)?;
        self.current_company(&**client, scope, company).await?;
        actions::types(&**client, scope.tenant(), company).await
    }

    pub async fn create_action_type(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        input: &NewActionType,
    ) -> Result<ActionType> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(client, scope, company, CATALOG_MANAGE, "create_action_type")
            .await?;
        let row = self
            .create_action_type_in(&mut tx, scope, company, input)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn create_action_type_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        input: &NewActionType,
    ) -> Result<ActionType> {
        let mut w = self.guard_in(tx, scope, company, CATALOG_MANAGE).await?;
        actions::create_type(&mut w, input).await
    }

    pub async fn set_action_type_active(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        active: bool,
    ) -> Result<ActionType> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(
                client,
                scope,
                company,
                CATALOG_MANAGE,
                "set_action_type_active",
            )
            .await?;
        let (row, changed) = self
            .set_action_type_active_in(&mut tx, scope, company, id, active)
            .await?;
        if changed {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(row)
    }

    pub(crate) async fn set_action_type_active_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        active: bool,
    ) -> Result<(ActionType, bool)> {
        let mut w = self.guard_in(tx, scope, company, CATALOG_MANAGE).await?;
        let old = actions::get_type(w.sql(), w.tenant, company, id).await?;
        if old.active == active {
            return Ok((old, false));
        }
        let row = actions::set_type_active(&mut w, old, active).await?;
        Ok((row, true))
    }

    /// Managers may name any current company employee as owner, coordinator
    /// or provider. Names come through Workforce's Core directory summaries.
    pub async fn action_people(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<AssessableEmployee>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company, ACTIONS_MANAGE).await?;
        self.current_company(&**client, scope, company).await?;
        let mut rows = Vec::new();
        for employee in self
            .workforce
            .employees(&**client, scope, company)
            .await?
            .require_current()?
        {
            rows.push(AssessableEmployee {
                id: access::employee_id(&employee)?,
                name: format!("{} ({})", employee.display_name, employee.employee_number),
            });
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(rows)
    }

    /// Proposals snapshot a current finalized gap (or expired critical
    /// certificate), or the stated manual levels and reason. A company-wide
    /// key replays the same objective and type, exactly as Bilimbi does.
    pub async fn propose_action(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        input: &ActionInput,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(client, scope, company, ACTIONS_MANAGE, "propose_action")
            .await?;
        let (row, replay) = self
            .propose_action_in(&mut tx, scope, company, input)
            .await?;
        if replay {
            tx.rollback().await?;
        } else {
            tx.commit().await?;
        }
        Ok(row)
    }

    pub(crate) async fn propose_action_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        input: &ActionInput,
    ) -> Result<(Action, bool)> {
        let mut w = self.guard_in(tx, scope, company, ACTIONS_MANAGE).await?;
        actions::propose(self, &mut w, scope, input).await
    }

    pub async fn revise_action(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        plan: &ActionPlan,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(client, scope, company, ACTIONS_MANAGE, "revise_action")
            .await?;
        let row = self
            .revise_action_in(&mut tx, scope, company, id, plan)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn revise_action_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        plan: &ActionPlan,
    ) -> Result<Action> {
        let mut w = self.guard_in(tx, scope, company, ACTIONS_MANAGE).await?;
        actions::revise(self, &mut w, scope, id, plan).await
    }

    /// The proposer and the employee cannot approve, including a formerly
    /// working employee or an account relinked since its scope was minted.
    pub async fn approve_action(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin_tx(client, scope, company, ACTIONS_APPROVE, "approve_action")
            .await?;
        let row = self.approve_action_in(&mut tx, scope, company, id).await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn approve_action_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Action> {
        let mut w = self.guard_in(tx, scope, company, ACTIONS_APPROVE).await?;
        let subject = action_rows::get(w.sql(), w.tenant, company, id).await?;
        self.workforce
            .lock_employee_subject(&*w.tx, scope, company, subject.employee_id)
            .await?;
        let old = action_rows::lock(&w, id).await?;
        if old.status != "proposed" {
            return Err(SkillsError::NotProposed);
        }
        access::independent(
            self,
            w.sql(),
            scope,
            company,
            old.employee_id,
            old.created_by_user_id,
        )
        .await?;
        let today = crate::assessments::today(w.sql(), w.tenant, company).await?;
        let mut new = old.clone();
        new.status = if new.start_on.is_some_and(|d| d > today) {
            "scheduled"
        } else {
            "not_started"
        }
        .into();
        new.approved_by_user_id = Some(scope.user());
        new.approved_at = Some(actions::now());
        action_rows::save(&mut w, old, new, action_rows::Event::new("approved")).await
    }

    pub async fn start_action(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Action> {
        self.progress_action(db, scope, company, id, Progress::Start)
            .await
    }
    pub async fn hold_action(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
        reason: &str,
    ) -> Result<Action> {
        self.progress_action(db, scope, company, id, Progress::Hold(reason))
            .await
    }
    /// Records the finished intervention. A finalized assessment on or after
    /// its UTC completion day supplies the result; completion alone never does.
    pub async fn complete_action(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
        evidence: &str,
        reassessment_due_on: Date,
    ) -> Result<Action> {
        self.progress_action(
            db,
            scope,
            company,
            id,
            Progress::Complete(evidence, reassessment_due_on),
        )
        .await
    }
    pub async fn cancel_action(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
        reason: &str,
    ) -> Result<Action> {
        self.progress_action(db, scope, company, id, Progress::Cancel(reason))
            .await
    }
    async fn progress_action(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        command: Progress<'_>,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let action = match &command {
            Progress::Start => "start_action",
            Progress::Hold(_) => "hold_action",
            Progress::Complete(..) => "complete_action",
            Progress::Cancel(_) => "cancel_action",
        };
        let cap = self.action_progress_cap(&**client, scope, company).await;
        let mut tx = self.begin_tx(client, scope, company, cap, action).await?;
        let row = self
            .progress_action_in(&mut tx, scope, company, cap, id, command)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn progress_action_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        cap: &'static str,
        id: i64,
        command: Progress<'_>,
    ) -> Result<Action> {
        let mut w = self.guard_in(tx, scope, company, cap).await?;
        let own = actions::progress_owner(self, &w, scope, cap == ACTIONS_MANAGE).await?;
        let old = action_rows::lock(&w, id).await?;
        if own.is_some_and(|id| id != old.owner_employee_id) {
            return Err(SkillsError::NotFound);
        }
        actions::progress(&mut w, old, command).await
    }

    /// Explicitly links finalized work that existed before completion of an
    /// intervention; finalizations after completion close matching work
    /// automatically. The assessment must pass the same subject/date rules.
    pub async fn link_action_reassessment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        assessment: i64,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let cap = self.action_progress_cap(&**client, scope, company).await;
        let mut tx = self
            .begin_tx(client, scope, company, cap, "link_action_reassessment")
            .await?;
        let row = self
            .link_action_reassessment_in(&mut tx, scope, company, cap, id, assessment)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn link_action_reassessment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        cap: &'static str,
        id: i64,
        assessment: i64,
    ) -> Result<Action> {
        let mut w = self.guard_in(tx, scope, company, cap).await?;
        let own = actions::progress_owner(self, &w, scope, cap == ACTIONS_MANAGE).await?;
        let old = action_rows::lock(&w, id).await?;
        if own.is_some_and(|id| id != old.owner_employee_id) {
            return Err(SkillsError::NotFound);
        }
        let a = crate::assessments::get(w.sql(), w.tenant, company, assessment).await?;
        actions::close(&mut w, old, &a).await
    }

    /// Comments are append-only events, including on terminal actions.
    pub async fn comment_action(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        comment: &str,
        evidence: Option<&str>,
    ) -> Result<Action> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let cap = self.action_progress_cap(&**client, scope, company).await;
        let mut tx = self
            .begin_tx(client, scope, company, cap, "comment_action")
            .await?;
        let row = self
            .comment_action_in(&mut tx, scope, company, cap, id, comment, evidence)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn comment_action_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        cap: &'static str,
        id: i64,
        comment: &str,
        evidence: Option<&str>,
    ) -> Result<Action> {
        let mut w = self.guard_in(tx, scope, company, cap).await?;
        let own = actions::progress_owner(self, &w, scope, cap == ACTIONS_MANAGE).await?;
        let row = action_rows::lock(&w, id).await?;
        if own.is_some_and(|id| id != row.owner_employee_id) {
            return Err(SkillsError::NotFound);
        }
        let comment = actions::required(comment, SkillsError::CommentRequired)?;
        let evidence = actions::text(evidence.unwrap_or_default(), 2000, false)?;
        action_rows::comment(&mut w, &row, comment, evidence).await?;
        Ok(row)
    }

    /// Visible work: all for action managers; otherwise owned actions and
    /// actions of employees in the viewer's supervisor chain. At most 300,
    /// mandatory and highest priority first while open, newest first closed.
    pub async fn list_actions(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        group: ActionGroup,
    ) -> Result<Vec<ActionView>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company, ACTIONS_VIEW).await?;
        self.current_company(&**client, scope, company).await?;
        let reach = access::reach_with(self, &**client, scope, company, ACTIONS_MANAGE).await?;
        let own = self
            .workforce
            .linked_employee(&**client, scope, company)
            .await?;
        let rows = actions::list(
            &**client,
            scope.tenant(),
            company,
            group,
            &reach,
            own,
            false,
        )
        .await?;
        actions::present(self, &**client, scope, company, rows).await
    }

    pub async fn owned_actions(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        group: ActionGroup,
    ) -> Result<Vec<ActionView>> {
        let client = db.get().await.map_err(Error::from)?;
        authorization::authorize(&**client, scope, company, ACTIONS_UPDATE).await?;
        self.current_company(&**client, scope, company).await?;
        let me = self
            .workforce
            .authorize_self(&**client, scope, company, ACTIONS_UPDATE)
            .await?;
        let rows = actions::list(
            &**client,
            scope.tenant(),
            company,
            group,
            &access::Reach::Company,
            Some(me.employee_id),
            true,
        )
        .await?;
        actions::present(self, &**client, scope, company, rows).await
    }

    pub async fn action_events(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Vec<ActionEvent>> {
        let client = db.get().await.map_err(Error::from)?;
        access::authorize_any(
            &**client,
            scope,
            company,
            &[ACTIONS_VIEW, ACTIONS_MANAGE, ACTIONS_UPDATE],
        )
        .await?;
        self.current_company(&**client, scope, company).await?;
        let row = action_rows::get(&**client, scope.tenant(), company, id).await?;
        let own = self
            .workforce
            .linked_employee(&**client, scope, company)
            .await?;
        let manager = authorization::allowed(&**client, scope, company, ACTIONS_MANAGE).await;
        let viewer = authorization::allowed(&**client, scope, company, ACTIONS_VIEW).await;
        let reach = access::reach_with(self, &**client, scope, company, ACTIONS_MANAGE).await?;
        if !manager
            && own != Some(row.owner_employee_id)
            && !(viewer && reach.contains(row.employee_id))
        {
            return Err(SkillsError::NotFound);
        }
        client.query(&format!("SELECT {} FROM people_skill_action_events WHERE tenant_id=$1 AND company_id=$2 AND action_id=$3 ORDER BY id",action_rows::event_row_columns()), &[&scope.tenant(),&company,&id]).await.map_err(Error::from)?.iter().map(action_rows::event_row).collect::<bilibi_database::Result<Vec<_>>>().map_err(Into::into)
    }

    async fn action_progress_cap(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> &'static str {
        if authorization::allowed(client, scope, company, ACTIONS_MANAGE).await {
            ACTIONS_MANAGE
        } else {
            ACTIONS_UPDATE
        }
    }
}
