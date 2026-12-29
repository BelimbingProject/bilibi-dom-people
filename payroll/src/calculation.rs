//! Bilimbi Payroll.calculate, run_output and Workflow submission.
use crate::{
    assessment::FloorAnswer,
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
pub(super) struct FinishReview {
    pub expected: String,
    pub answers: Vec<FloorAnswer>,
    pub result: Value,
    pub employees: Value,
    pub net: String,
    pub places: u32,
    pub scheduled: BTreeMap<String, [Decimal; 2]>,
    pub requires_approval: bool,
}
fn revision(run: i64, policy: i64, round: i64, digest: &str) -> String {
    replay::digest(&json!([run, policy, round, digest]))
}

pub(super) fn net_pay(totals: &Value) -> Result<String> {
    let mut net = Decimal::ZERO;
    for total in totals.as_array().ok_or(Error::Internal)? {
        let value = replay::decimal(total["net"].as_str().ok_or(Error::Internal)?)?;
        net = net.checked_add(value).ok_or(PayrollError::DecimalRange)?;
    }
    Ok(net.to_string())
}

fn project_calculation(calculation: &mut Calculation) {
    if let Some(setup) = calculation.snapshot.get_mut("setup") {
        crate::schedule::project_snapshot(setup);
    }
}

enum Completion<'a> {
    Direct,
    Approved(&'a str),
    Rejected(&'a str),
}

impl RunOutput {
    pub(crate) fn pay(&self) -> Option<&Value> {
        self.calculation
            .as_ref()
            .map(|c| &c.snapshot["result"])
            .or_else(|| self.preview.as_ref().map(|p| &p.result))
    }

    pub(crate) fn pending_epf(&self, employee: i64) -> bool {
        self.preview.as_ref().is_some_and(|p| {
            p.floors.questions.contains_key(&employee) && !p.floors.answers.contains_key(&employee)
        })
    }

    pub(crate) fn missing_pay<'a>(
        &self,
        employees: &'a BTreeMap<i64, String>,
    ) -> Vec<(i64, &'a str)> {
        let Some(preview) = &self.preview else {
            return vec![];
        };
        let paid = preview.result["totals"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                row["earning"]
                    .as_str()
                    .and_then(|s| replay::decimal(s).ok())
                    .is_some_and(|v| v > Decimal::ZERO)
            })
            .filter_map(|row| row["employee_id"].as_i64())
            .collect::<std::collections::BTreeSet<_>>();
        employees
            .iter()
            .filter(|(id, _)| !paid.contains(*id))
            .map(|(&id, name)| (id, name.as_str()))
            .collect()
    }
}

impl Payroll {
    // Preview uses the same rates, rounding and ordered input snapshot as the
    // write. A changed contribution or company rule invalidates confirmation.
    pub(super) async fn review_finish(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        answers: &[FloorAnswer],
    ) -> Result<FinishReview> {
        self.authorize(sql, scope, company, VIEW).await?;
        // Display projections omit private elections. Only replay the stored run.
        let run = self.run_on(sql, scope, company, run_id).await?;
        if run.locked_at.is_none() {
            return Err(PayrollError::RunNotLocked);
        }
        let policy = self.policy_on(sql, scope, company).await?;
        let (snapshot, digest, round) =
            match store::one_for_run::<Calculation>(sql, scope, company, Kind::Calculation, run.id)
                .await?
            {
                Some(calc) => {
                    if !answers.is_empty() {
                        return Err(PayrollError::RuleChanged);
                    }
                    Self::require_legacy_policy(&calc, policy)?;
                    (calc.snapshot, calc.digest, calc.approval_round)
                }
                None => {
                    let (snapshot, digest) = self
                        .calculate_snapshot(sql, scope, company, &run, answers)
                        .await?;
                    (snapshot, digest, 1)
                }
            };
        approved_payload(company, &run, &snapshot["result"])?;
        let net = net_pay(&snapshot["result"]["totals"])?;
        let mut scheduled = BTreeMap::new();
        for line in snapshot["result"]["lines"]
            .as_array()
            .ok_or(Error::Internal)?
        {
            if let Some(code) = line["statutory_code"].as_str() {
                let shares = scheduled
                    .entry(code.to_owned())
                    .or_insert([Decimal::ZERO; 2]);
                let share = &mut shares[usize::from(line["direction"] == "employer")];
                *share = replay::add(
                    *share,
                    replay::decimal(line["amount"].as_str().ok_or(Error::Internal)?)?,
                )?;
            }
        }
        Ok(FinishReview {
            answers: answers.to_vec(),
            result: snapshot["result"].clone(),
            employees: snapshot["employees"].clone(),
            places: replay::decimal(&net)?.scale(),
            scheduled,
            net,
            requires_approval: policy != 0,
            expected: revision(run.id, policy, round, &digest),
        })
    }
    async fn calculate_snapshot(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company: i64,
        run: &Run,
        answers: &[FloorAnswer],
    ) -> Result<(Value, String)> {
        let inputs: Vec<Contribution> =
            store::for_run(sql, scope, company, Kind::Contribution, run.id).await?;
        if inputs.is_empty() {
            return Err(PayrollError::NoContributions);
        }
        let places = self.places(sql, scope, &run.currency).await?;
        let review = replay::calculate(run, &inputs, places, answers)?;
        if !review.floors.complete() {
            return Err(PayrollError::EpfMinimumBasis);
        }
        let mut setup = run.snapshot.clone();
        for answer in answers {
            setup["schedule"]["epf_floor_choices"][answer.employee_id.to_string()] =
                json!(answer.choice);
        }
        // Names belong to the calculation, never to the settlement event.
        let ids = inputs
            .iter()
            .map(|i| i.employee_id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let employees = self
            .workforce
            .employment_labels(sql, scope, company, &ids)
            .await?;
        let employer = self
            .workforce
            .company(sql, scope, company)
            .await?
            .value
            .ok_or(PayrollError::NotFound)?;
        let snapshot = json!({"setup":setup,"contributions":inputs,"result":review.result,
            "company":employer.name,"employees":employees});
        let digest = replay::digest(&snapshot);
        Ok((snapshot, digest))
    }

    pub(super) async fn check_intake_settlement(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        run: &Run,
        additions: &[Value],
    ) -> Result<()> {
        if additions.is_empty() {
            return Ok(());
        }
        let mut inputs: Vec<Contribution> =
            store::for_run(sql, scope, company, Kind::Contribution, run.id).await?;
        for data in additions {
            let mut data = data.clone();
            data["id"] = json!(0);
            data["created_by_actor_id"] = json!(scope.actor().user());
            data["inserted_at"] = json!("");
            data["updated_at"] = json!("");
            inputs.push(store::decode(data)?);
        }
        inputs.sort_by(|a, b| a.source_key.cmp(&b.source_key));
        let places = self.places(sql, scope, &run.currency).await?;
        let result = replay::calculate(run, &inputs, places, &[])?.result;
        approved_payload(company, run, &result)?;
        Ok(())
    }

    /// Calculate once, then finish or submit according to the company's approval rule.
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
        let mut calculation = match self
            .calculate_in(&mut tx, scope, company, run_id, None, &[])
            .await?
        {
            Applied::Wrote(calculation) => {
                tx.commit().await?;
                calculation
            }
            Applied::Unchanged(calculation) => {
                tx.rollback().await?;
                calculation
            }
        };
        project_calculation(&mut calculation);
        Ok(calculation)
    }
    pub(crate) async fn calculate_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run_id: i64,
        expected: Option<&str>,
        answers: &[FloorAnswer],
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
            if !answers.is_empty() {
                return Err(PayrollError::RuleChanged);
            }
            approved_payload(company, &run, &previous.snapshot["result"])?;
            // A pre-upgrade calculation or a recalled request still needs submission.
            return self
                .submit_calculation(tx, scope, company, &run, previous, expected)
                .await;
        }
        let (snapshot, digest) = self
            .calculate_snapshot(tx.sql(), scope, company, &run, answers)
            .await?;
        approved_payload(company, &run, &snapshot["result"])?;
        // Entries precede Calculation: the database stage trigger closes intake
        // and result lines as soon as the immutable calculation is inserted.
        for line in snapshot["result"]["lines"]
            .as_array()
            .ok_or(Error::Internal)?
        {
            let _:ResultLine=store::insert(tx,scope,company,Kind::Entry,json!({"run_id":run_id,"contribution_id":line["id"],"statutory_code":line["statutory_code"],"employee_id":line["employee_id"],"direction":line["direction"],"amount":line["amount"]})).await?;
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
        self.review_output(db, scope, company, run_id, &[]).await
    }

    // A finished run already knows who it paid. Only drafts need the whole
    // eligible roster, including staff who worked part of the period.
    pub(super) async fn run_names(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        output: &RunOutput,
    ) -> Result<BTreeMap<i64, String>> {
        if let Some(calc) = &output.calculation {
            if let Some(employees) = calc.snapshot.get("employees") {
                let labels: BTreeMap<i64, (String, String)> = store::decode(employees.clone())?;
                return Ok(labels
                    .into_iter()
                    .map(|(id, (label, _))| (id, label))
                    .collect());
            }
            let ids = output
                .contributions
                .iter()
                .map(|c| c.employee_id)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let labels = self
                .workforce
                .employment_labels(
                    &**db.get().await.map_err(Error::from)?,
                    scope,
                    company,
                    &ids,
                )
                .await?;
            return Ok(labels
                .into_iter()
                .map(|(id, (label, _))| (id, label))
                .collect());
        }
        let dates = crate::time_pay::run_dates(&output.run)?;
        Ok(self
            .workforce
            .working_labels(
                &**db.get().await.map_err(Error::from)?,
                scope,
                company,
                dates,
                None,
            )
            .await?)
    }

    pub(super) async fn review_output(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
        answers: &[FloorAnswer],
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
        let mut output = RunOutput {
            preview: None,
            run,
            contributions: store::for_run(&tx, scope, company, Kind::Contribution, run_id).await?,
            calculation: store::one_for_run(&tx, scope, company, Kind::Calculation, run_id).await?,
            decision: store::one_for_run(&tx, scope, company, Kind::Decision, run_id).await?,
            documents: store::for_run(&tx, scope, company, Kind::Document, run_id).await?,
            entries: store::for_run(&tx, scope, company, Kind::Entry, run_id).await?,
        };
        if output.calculation.is_none() {
            let places = self.places(&tx, scope, &output.run.currency).await?;
            let mut pay = replay::calculate(&output.run, &output.contributions, places, answers)?;
            // Discard stale answers after a new line removes a shortfall.
            pay.floors
                .answers
                .retain(|id, _| pay.floors.questions.contains_key(id));
            output.preview = Some(pay);
        }
        tx.commit().await?;
        crate::schedule::project_snapshot(&mut output.run.snapshot);
        if let Some(calculation) = &mut output.calculation {
            project_calculation(calculation);
        }
        if let Some(decision) = output.decision.as_mut().filter(|d| d.actor_name.is_none()) {
            decision.actor_name = Some(
                self.account_name(&**c, scope, decision.created_by_actor_id)
                    .await?,
            );
        }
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
    fn require_legacy_policy(calculation: &Calculation, policy: i64) -> Result<()> {
        if calculation.legacy_review_required
            && calculation.approval_request.is_none()
            && policy == 0
        {
            return Err(PayrollError::LegacyReviewRequired);
        }
        Ok(())
    }

    async fn submit_calculation(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: &Run,
        mut calculation: Calculation,
        expected: Option<&str>,
    ) -> Result<Applied<Calculation>> {
        let case = approval::CASE_KEY;
        let policy = self.policy_on(tx.sql(), scope, company).await?;
        if expected.is_some_and(|review| {
            review
                != revision(
                    run.id,
                    policy,
                    calculation.approval_round,
                    &calculation.digest,
                )
        }) {
            return Err(PayrollError::RuleChanged);
        }
        Self::require_legacy_policy(&calculation, policy)?;
        if policy != 0 {
            let key = format!("payroll:{}:{}", run.id, calculation.approval_round);
            let request = self
                .workflow
                .submit_approval_in(tx, scope, case, run.id, &key, calculation.approval_request)
                .await?;
            link(tx, scope, company, &mut calculation, Some(request), None).await?;
        } else {
            self.finish(tx, scope, company, run, &calculation, Completion::Direct)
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
        link(tx, scope, company, &mut calculation, request, Some(outcome)).await?;
        let outcome = match outcome {
            ApprovalOutcome::Recalled => return Ok(()),
            ApprovalOutcome::Approved => Completion::Approved(reason),
            ApprovalOutcome::Rejected => Completion::Rejected(reason),
        };
        self.finish(tx, scope, company, &run, &calculation, outcome)
            .await
    }

    async fn account_name(
        &self,
        sql: &(impl GenericClient + Sync),
        scope: &Scope,
        id: i64,
    ) -> Result<String> {
        let principal = PrincipalRef::new(PrincipalKind::User, id).map_err(|_| Error::Invalid)?;
        Ok(self
            .directory
            .rank(sql, scope, &[principal], &Query::default())
            .await
            .map_err(|_| Error::Internal)?
            .label(principal))
    }
    async fn finish(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: &Run,
        calculation: &Calculation,
        completion: Completion<'_>,
    ) -> Result<()> {
        let (outcome, reason) = match completion {
            Completion::Direct => ("finished", ""),
            Completion::Approved(reason) => ("approved", reason),
            Completion::Rejected(reason) => ("rejected", reason),
        };
        let run_id = run.id;
        let name = self
            .account_name(tx.sql(), scope, scope.actor().user())
            .await?;
        let _: Decision = store::insert(
            tx,
            scope,
            company,
            Kind::Decision,
            json!({"run_id":run_id,"outcome":outcome,"reason":reason.trim(),"actor_name":name}),
        )
        .await?;
        if outcome != "rejected" {
            let payload = approved_payload(company, run, &calculation.snapshot["result"])?;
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
    outcome: Option<ApprovalOutcome>,
) -> Result<()> {
    let pending = outcome.is_none();
    let (tenant, id) = (scope.tenant(), calc.id);
    let old = json!({"approval_request":calc.approval_request,"approval_pending":calc.approval_pending,"approval_round":calc.approval_round});
    let round = calc.approval_round + i64::from(outcome == Some(ApprovalOutcome::Recalled));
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
fn approved_payload(company: i64, run: &Run, result: &Value) -> Result<Value> {
    let mut components: BTreeMap<(String, String), Decimal> = BTreeMap::new();
    for line in result["lines"].as_array().ok_or(Error::Internal)? {
        let code = match line["statutory_code"].as_str() {
            Some(scheme) => crate::input::statutory_code(scheme),
            None => line["item_code"]
                .as_str()
                .ok_or(Error::Internal)?
                .to_owned(),
        };
        let key = (
            code,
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
