//! Bilimbi Payroll.calculate, run_output and Workflow submission.
use crate::{
    replay,
    store::{self, Kind},
    *,
};
use bilibi_database::{Change, Db, MutationTransaction};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
use bilibi_workflow::ApprovalOutcome;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeMap;
impl Payroll {
    /// Calculate once; a retry returns the stored calculation without audit writes.
    pub async fn calculate(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
    ) -> Result<Calculation> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.payroll.calculate"))
            .await?;
        match self
            .calculate_in(&mut tx, scope, company, run_id, None)
            .await?
        {
            Applied::Wrote(calculation) => {
                tx.commit().await?;
                Ok(calculation)
            }
            Applied::Unchanged(calculation) => {
                tx.rollback().await?;
                Ok(calculation)
            }
        }
    }
    pub(crate) async fn calculate_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        expected: Option<i64>,
    ) -> Result<Applied<Calculation>> {
        self.guard(tx, scope, company, MANAGE).await?;
        let run = store::run_for_update(tx.sql(), scope, company, run_id).await?;
        if run.locked_at.is_none() {
            return Err(PayrollError::RunNotLocked);
        }
        if let Some(previous) =
            store::one_for_run::<Calculation>(tx.sql(), scope, company, Kind::Calculation, run_id)
                .await?
        {
            if previous.approval_pending
                || store::one_for_run::<Decision>(tx.sql(), scope, company, Kind::Decision, run_id)
                    .await?
                    .is_some()
            {
                return Ok(Applied::Unchanged(previous));
            }
            // A pre-upgrade calculation or a recalled request still needs submission.
            return self
                .submit_calculation(tx, scope, company, &run, previous, expected)
                .await;
        }
        let inputs: Vec<Contribution> =
            store::for_run(tx.sql(), scope, company, Kind::Contribution, run_id).await?;
        if inputs.is_empty() {
            return Err(PayrollError::NoContributions);
        }
        let places = self.places(tx.sql(), scope, &run.currency).await?;
        let result = replay::calculate(&run, &inputs, places)?;
        let snapshot = json!({"setup":run.snapshot,"contributions":inputs,"result":result});
        let digest = replay::digest(&snapshot);
        // Entries precede Calculation: the database stage trigger closes intake
        // and result lines as soon as the immutable calculation is inserted.
        for line in snapshot["result"]["lines"]
            .as_array()
            .ok_or(Error::Internal)?
        {
            let _:ResultLine=store::insert(tx,scope,company,Kind::Entry,json!({"run_id":run_id,"contribution_id":line["id"],"employee_id":line["employee_id"],"direction":line["direction"],"amount":line["amount"]})).await?;
        }
        let calculation = store::insert(
            tx,
            scope,
            company,
            Kind::Calculation,
            json!({"run_id":run_id,"snapshot":snapshot,"digest":digest}),
        )
        .await?;
        self.submit_calculation(tx, scope, company, &run, calculation, expected)
            .await
    }
    pub async fn run_output(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
    ) -> Result<RunOutput> {
        let c = db.get_mut().await.map_err(Error::from)?;
        // Authorization refreshes account metadata, so prove access before
        // opening the read-only snapshot used for the output records.
        self.authorize(&**c, scope, company, VIEW).await?;
        // One MVCC snapshot prevents a mixed pre/post-calculation output.
        let tx = (**c)
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await?;
        let run = store::get(&tx, scope, company, Kind::Run, run_id)
            .await?
            .ok_or(PayrollError::NotFound)?;
        let output = RunOutput {
            run,
            contributions: store::for_run(&tx, scope, company, Kind::Contribution, run_id).await?,
            calculation: store::one_for_run(&tx, scope, company, Kind::Calculation, run_id).await?,
            decision: store::one_for_run(&tx, scope, company, Kind::Decision, run_id).await?,
            documents: store::for_run(&tx, scope, company, Kind::Document, run_id).await?,
            entries: store::for_run(&tx, scope, company, Kind::Entry, run_id).await?,
        };
        tx.commit().await?;
        Ok(output)
    }
    pub(super) async fn policy_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company: i64,
    ) -> Result<i64> {
        let policy = self
            .workflow
            .optional_approval_submission_policy_on(sql, scope, approval::CASE_KEY, company)
            .await?;
        Ok(policy.map_or(0, |(id, _)| id))
    }
    async fn submit_calculation(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: &Run,
        mut calculation: Calculation,
        expected: Option<i64>,
    ) -> Result<Applied<Calculation>> {
        let case = approval::CASE_KEY;
        let policy = self.policy_on(tx.sql(), scope, company).await?;
        if expected.is_some_and(|id| id != policy) {
            return Err(PayrollError::RuleChanged);
        }
        if policy != 0 {
            let key = format!("payroll:{}:{}", run.id, calculation.approval_round);
            let request = self
                .workflow
                .submit_approval_in(tx, scope, case, run.id, &key, calculation.approval_request)
                .await?;
            link(tx, scope, company, &mut calculation, Some(request), true).await?;
        } else {
            self.finish(tx, scope, company, run, &calculation, "finished", "")
                .await?;
        }
        Ok(Applied::Wrote(calculation))
    }

    pub(super) async fn apply_review(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        outcome: ApprovalOutcome,
        reason: &str,
    ) -> Result<()> {
        self.guard(
            tx,
            scope,
            company,
            if outcome == ApprovalOutcome::Recalled {
                MANAGE
            } else {
                APPROVE
            },
        )
        .await?;
        let run = store::run_for_update(tx.sql(), scope, company, run_id).await?;
        let mut calculation =
            store::one_for_run::<Calculation>(tx.sql(), scope, company, Kind::Calculation, run_id)
                .await?
                .filter(|c| c.approval_pending)
                .ok_or(PayrollError::NotDecidable)?;
        let request = calculation.approval_request;
        link(tx, scope, company, &mut calculation, request, false).await?;
        let outcome = match outcome {
            ApprovalOutcome::Recalled => return Ok(()),
            ApprovalOutcome::Approved => "approved",
            ApprovalOutcome::Rejected => "rejected",
        };
        self.finish(tx, scope, company, &run, &calculation, outcome, reason)
            .await
    }

    async fn finish(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: &Run,
        calculation: &Calculation,
        outcome: &str,
        reason: &str,
    ) -> Result<()> {
        let run_id = run.id;
        let principal = PrincipalRef::new(PrincipalKind::User, scope.actor().user())
            .map_err(|_| Error::Invalid)?;
        let name = self
            .directory
            .rank(tx.sql(), scope, &[principal], &Query::default())
            .await
            .map_err(|_| Error::Internal)?
            .label(principal);
        let _: Decision = store::insert(
            tx,
            scope,
            company,
            Kind::Decision,
            json!({"run_id":run_id,"outcome":outcome,"reason":reason.trim(),"actor_name":name}),
        )
        .await?;
        if outcome != "rejected" {
            let payload = approved_payload(company, run, calculation)?;
            self.events
                .record(
                    tx,
                    bilibi_events::NewEvent {
                        name: RUN_APPROVED,
                        subject: &format!("run:{run_id}"),
                        key: &format!("run_approved:{run_id}"),
                        payload,
                    },
                )
                .await?;
        }
        Ok(())
    }
}

async fn link(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    calc: &mut Calculation,
    request: Option<i64>,
    pending: bool,
) -> Result<()> {
    let (tenant, id) = (scope.tenant(), calc.id);
    let old = json!({"approval_request":calc.approval_request,"approval_pending":calc.approval_pending,"approval_round":calc.approval_round});
    let round = calc.approval_round + i64::from(!pending);
    tx.mutate(move |sql|Box::pin(async move {
        if sql.execute("UPDATE people_payroll_calculations SET approval_request=$4, approval_pending=$5, approval_round=$6 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND approval_pending<>$5", &[&tenant,&company,&id,&request,&pending,&round]).await?!=1 {return Err(Error::Conflict);}
        let new=json!({"approval_request":request,"approval_pending":pending,"approval_round":round});
        Ok(((),vec![Change{kind:Kind::Calculation.table().into(),id,old,new}]))
    })).await?;
    calc.approval_request = request;
    calc.approval_pending = pending;
    calc.approval_round = round;
    Ok(())
}
fn approved_payload(company: i64, run: &Run, calculation: &Calculation) -> Result<Value> {
    let mut components: BTreeMap<(String, String), Decimal> = BTreeMap::new();
    for line in calculation.snapshot["result"]["lines"]
        .as_array()
        .ok_or(Error::Internal)?
    {
        let key = (
            line["item_code"]
                .as_str()
                .ok_or(Error::Internal)?
                .to_owned(),
            line["direction"]
                .as_str()
                .ok_or(Error::Internal)?
                .to_owned(),
        );
        let value = replay::amount(line["amount"].as_str().ok_or(Error::Internal)?)?;
        let sum = components.entry(key).or_insert(Decimal::ZERO);
        *sum = replay::add(*sum, value)?;
    }
    let components:Vec<_>=components.into_iter().map(|((code,direction),value)|json!({"code":code,"direction":direction,"amount":value.to_string()})).collect();
    if components.len() > 100 {
        return Err(PayrollError::ApprovalTooLarge);
    }
    let period = &run.snapshot["period"];
    let payload = json!({"company_id":company,"run_id":run.id,"reference":period["code"],"currency":run.currency,"pay_on":period["pay_on"],"components":components});
    if serde_json::to_vec(&payload)
        .map_err(|_| Error::Internal)?
        .len()
        > 65_536
    {
        return Err(PayrollError::ApprovalTooLarge);
    }
    Ok(payload)
}
