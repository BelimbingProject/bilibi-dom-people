//! Bilimbi Payroll.Web.RunsLive: frozen inputs, exact results and final decisions.
mod time;
mod view;
use super::*;
use crate::RunOutput;
use bilibi_database::Db;
use bilibi_ui::{Choice, ErrorSummary};
use rust_decimal::Decimal;

pub(crate) const PAGES: &str = "people/payroll.run_pages";
const MANAGE_REFUSED_ACTION: &str = "change this company's payroll runs";
const RUNS_PATH: &str = "/people/payroll/runs";

/// A day payroll cannot pay until its punches are corrected.
struct PunchFix {
    message: String,
    employee_id: i64,
    date: String,
}
pub(crate) struct Runs(Arc<Core>);
impl Runs {
    pub(crate) fn new(
        payroll: Arc<Payroll>,
        currencies: Arc<bilibi_currency::Currencies>,
        workforce: Arc<bilibi_people_workforce::Workforce>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
    ) -> Self {
        Self(Arc::new(Core {
            display: bilibi_datetime::DisplayPolicy::new(payroll.settings.clone()),
            payroll,
            currencies,
            workforce,
            contracts,
        }))
    }
}
impl Page<Scope, Error> for Runs {
    fn title(&self, operation: &str) -> Option<&'static str> {
        (operation == "runs").then_some("Payroll runs")
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = RunState::new(self.0.clone(), request.query)?;
            state
                .load(request.db, request.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(PageBody {
                html: state.render()?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            Ok(Some(
                Box::new(RunState::new(self.0.clone(), request.query)?)
                    as Box<dyn LiveState<Scope, Error>>,
            ))
        })
    }
}
#[derive(askama::Template)]
#[template(path = "run_fields.html")]
struct RunFields {
    fields: Html,
}

struct Confirmation {
    company: i64,
    run: i64,
    action: Action,
}
enum Action {
    Lock,
    Calculate(crate::calculation::FinishReview),
    Time {
        value: Value,
        total: String,
        detail: String,
    },
}
struct RunState {
    core: Arc<Core>,
    company_id: Option<i64>,
    run_id: Option<i64>,
    companies: Vec<CompanySummary>,
    runs: Option<Vec<crate::Run>>,
    output: Option<RunOutput>,
    answers: Vec<crate::assessment::FloorAnswer>,
    can_manage: bool,
    policy: Option<i64>,
    can_time: bool,
    time_options: Html,
    can_correct: bool,
    punch_fix: Option<PunchFix>,
    employees: std::collections::BTreeMap<i64, String>,
    flash: Flash,
    drafts: HashMap<String, Draft>,
    tables: HashMap<&'static str, Table>,
    pending: Option<Confirmation>,
}
impl RunState {
    fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        let mut tables = HashMap::new();
        for (key, columns) in [
            (
                "runs",
                vec![
                    ("run", "Run"),
                    ("period", "Period"),
                    ("currency", "Currency"),
                    ("locked", "Locked"),
                ],
            ),
            (
                "contributions",
                vec![
                    ("employee", "Employee"),
                    ("item", "Pay item"),
                    ("date", "Date"),
                    ("direction", "Direction"),
                    ("units", "Units"),
                    ("rate", "Rate"),
                    ("amount", "Amount"),
                    ("evidence", "Source"),
                    ("key", "Reference"),
                ],
            ),
            (
                "results",
                vec![
                    ("employee", "Employee"),
                    ("item", "Pay item"),
                    ("direction", "Direction"),
                    ("wages", "Wages"),
                    ("amount", "Amount"),
                ],
            ),
            (
                "totals",
                vec![
                    ("employee", "Employee"),
                    ("earning", "Earnings"),
                    ("deduction", "Deductions"),
                    ("net", "Net pay"),
                    ("employer", "Employer contribution"),
                ],
            ),
            (
                "documents",
                vec![
                    ("kind", "Document"),
                    ("employee", "Employee"),
                    ("download", "Download"),
                ],
            ),
        ] {
            tables.insert(key, Table::new(&format!("payroll-run-{key}"), &columns)?);
        }
        let mut state = Self {
            core,
            can_correct: false,
            punch_fix: None,
            company_id: params::positive_id(query.get("company_id").map(String::as_str)),
            run_id: params::positive_id(query.get("run_id").map(String::as_str)),
            companies: vec![],
            runs: None,
            output: None,
            answers: vec![],
            can_manage: false,
            can_time: false,
            time_options: Html::EMPTY,
            employees: Default::default(),
            policy: None,
            flash: Flash::default(),
            drafts: HashMap::new(),
            tables,
            pending: None,
        };
        state.restore_time(query);
        Ok(state)
    }
    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let c = db.get().await?;
        self.companies =
            match authorization::company_choices(&**c, scope, VIEW, self.company_id).await {
                Ok(companies) => companies,
                Err(bilibi_people_workforce::WorkforceError::Failed(e)) => return Err(e),
                Err(_) => vec![],
            };
        if self.company_id.is_none() {
            self.company_id = self.companies.first().map(|c| c.id);
        }
        self.runs = None;
        self.output = None;
        self.can_manage = false;
        self.can_time = false;
        self.can_correct = false;
        self.employees.clear();
        self.policy = None;
        if let Some(company) = self
            .company_id
            .filter(|id| self.companies.iter().any(|c| c.id == *id))
        {
            self.runs = self.core.payroll.runs(db, scope, company).await.ok();
            if self.runs.is_some() {
                self.can_manage = self.core.payroll.allowed(db, scope, company, MANAGE).await;
                if let Some(run) = self.run_id {
                    self.output = self
                        .core
                        .payroll
                        .review_output(db, scope, company, run, &self.answers)
                        .await
                        .ok();
                }
                if let Some(output) = &self.output {
                    self.can_time = self.can_manage
                        && output.calculation.is_none()
                        && self
                            .core
                            .payroll
                            .allowed(db, scope, company, bilibi_people_attendance::TIME_VIEW)
                            .await;
                    self.can_correct = self
                        .core
                        .payroll
                        .allowed(db, scope, company, bilibi_people_attendance::PUNCHES_MANAGE)
                        .await;
                    self.answers = output
                        .preview
                        .as_ref()
                        .map(|p| p.floors.selections())
                        .unwrap_or_default();
                    self.employees = match self
                        .core
                        .payroll
                        .run_names(db, scope, company, output)
                        .await
                    {
                        Ok(labels) => labels,
                        Err(PayrollError::Unauthorized) => {
                            self.can_time = false;
                            Default::default()
                        }
                        Err(_) => return Err(Error::Internal),
                    };
                }
                if self.can_manage
                    && self.output.as_ref().is_some_and(|o| {
                        o.run.locked_at.is_some()
                            && !o.contributions.is_empty()
                            && o.decision.is_none()
                            && !o.calculation.as_ref().is_some_and(|c| c.approval_pending)
                    })
                {
                    let c = db.get_mut_to_read().await?;
                    let tx = c.transaction().await?;
                    match self.core.payroll.policy_on(&tx, scope, company).await {
                        Ok(0)
                            if self
                                .output
                                .as_ref()
                                .and_then(|output| output.calculation.as_ref())
                                .is_some_and(|calc| {
                                    calc.legacy_review_required && calc.approval_request.is_none()
                                }) =>
                        {
                            self.flash
                                .error(&PayrollError::LegacyReviewRequired.to_string());
                        }
                        Ok(id) => self.policy = Some(id),
                        Err(_) => self.flash.error(
                            "Check this company’s payroll approval rule before finishing the run.",
                        ),
                    }
                    tx.commit().await?;
                }
            }
        }
        self.time_options = Html::EMPTY;
        if self.can_time {
            match self.day_options(db, scope).await {
                Ok(options) => self.time_options = options,
                Err(e) => self.outcome("add_time", Err(e)),
            }
        }
        if self.output.is_none()
            || (!self.can_time
                && matches!(
                    self.pending.as_ref().map(|p| &p.action),
                    Some(Action::Time { .. })
                ))
        {
            self.pending = None;
        }
        Ok(())
    }
    async fn authorized(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Option<(i64, i64)> {
        if let Some(company) = self.company_id {
            if self.core.payroll.allowed(db, scope, company, MANAGE).await {
                if let Some(run) = self.run_id {
                    return Some((company, run));
                }
                self.flash.error("Choose a frozen payroll run.");
                return None;
            }
        }
        self.pending = None;
        self.flash
            .error(&bilibi_ui::forbidden(MANAGE_REFUSED_ACTION));
        None
    }
    /// The query that reopens the page as it stands, time choices included,
    /// so correcting a punch elsewhere loses nothing chosen here.
    fn address(&self) -> HashMap<String, String> {
        let mut query = HashMap::new();
        if let Some(id) = self.company_id {
            query.insert("company_id".into(), id.to_string());
        }
        if let Some(id) = self.run_id {
            query.insert("run_id".into(), id.to_string());
        }
        self.time_query(&mut query);
        query
    }
    fn outcome(&mut self, event: &str, result: crate::Result<()>) {
        match result {
            Ok(()) => {
                self.drafts.remove(event);
                self.flash.success(match event {
                    "intake" | "intake_mapped" | "intake_attendance" => "Pay line added.",
                    "generate_report" => "Report ready.",
                    "generate_payslip" => "Payslip ready.",
                    _ => "Payroll action completed.",
                });
            }
            Err(PayrollError::Invalid(errors)) => {
                if let Some(error) = errors.first() {
                    self.flash.error(&bilibi_ui::error_sentence(
                        match error.field {
                            "employee_id" => "Employee",
                            "on_date" => "Date",
                            "units" => "Units",
                            "source_key" => "Reference",
                            "evidence" => "Source",
                            "item_id" => "Pay item",
                            _ => "Pay line",
                        },
                        &error.message,
                    ));
                }
                self.drafts.entry(event.into()).or_default().errors = errors;
            }
            Err(PayrollError::Unauthorized) => self
                .flash
                .error(&bilibi_ui::forbidden(MANAGE_REFUSED_ACTION)),
            // Shown beside the form with the way to fix it, not as a passing notice.
            Err(PayrollError::Punches {
                message,
                employee_id,
                date,
            }) => {
                self.punch_fix = Some(PunchFix {
                    message,
                    employee_id,
                    date,
                })
            }
            Err(PayrollError::Failed(_) | PayrollError::ArtifactFailed(_)) => self
                .flash
                .error("Payroll action could not be completed. Try again."),
            Err(error) => self.flash.error(&error.to_string()),
        }
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let event = text(payload, "type");
        if matches!(
            event.as_str(),
            "time_choices" | "add_time" | "confirm_action" | "select_company" | "select_run"
        ) {
            self.punch_fix = None;
        }
        match event.as_str() {
            "clear-flash" => {
                self.flash.dismiss(payload);
                return Ok(());
            }
            "cancel_action" => {
                self.pending = None;
                return Ok(());
            }
            "select_company" => {
                self.load(db, scope).await?;
                let selected =
                    params::positive_id(payload.get("company_id").and_then(Value::as_str));
                if self.companies.iter().any(|c| Some(c.id) == selected) {
                    self.company_id = selected;
                    self.run_id = None;
                    self.pending = None;
                    self.answers.clear();
                    self.drafts.clear();
                }
                return Ok(());
            }
            "select_run" => {
                self.load(db, scope).await?;
                let selected = params::positive_id(payload.get("run_id").and_then(Value::as_str));
                if self
                    .runs
                    .as_ref()
                    .is_some_and(|runs| runs.iter().any(|r| Some(r.id) == selected))
                {
                    self.run_id = selected;
                    self.pending = None;
                    self.answers.clear();
                    self.drafts.clear();
                }
                return Ok(());
            }
            _ => {}
        }
        if let Some(table) = self.tables.values_mut().find(|t| t.event == event) {
            table.columns.handle(
                &params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?,
            );
            return Ok(());
        }
        let Some((company, run)) = self.authorized(db, scope).await else {
            return Ok(());
        };
        match event.as_str() {
            "choose_epf" => {
                self.pending = None;
                let choices = Draft::read(payload, "epf");
                if let Some(pay) = self.output.as_ref().and_then(|o| o.preview.as_ref()) {
                    for id in pay.floors.questions.keys() {
                        if let Some((_, choice)) = crate::schedule::FLOOR_CHOICES
                            .iter()
                            .find(|(key, _)| *key == choices.get(&id.to_string()))
                        {
                            self.answers.retain(|a| a.employee_id != *id);
                            self.answers.push(crate::assessment::FloorAnswer {
                                employee_id: *id,
                                choice: *choice,
                            });
                        }
                    }
                }
            }
            "time_choices" => {
                self.pending = None;
                self.drafts.insert("add_time".into(), time::draft(payload));
            }
            "add_time" => {
                self.pending = None;
                match self.review_time(db, scope, company, run, payload).await {
                    Ok(confirmation) => self.pending = Some(confirmation),
                    Err(e) => self.outcome("add_time", Err(e)),
                }
            }
            "prepare_lock" | "calculate" => {
                let displayed = self.output.as_ref().and_then(RunOutput::pay).cloned();
                self.load(db, scope).await?;
                let action = match event.as_str() {
                    "prepare_lock"
                        if self
                            .output
                            .as_ref()
                            .is_some_and(|o| o.run.locked_at.is_none()) =>
                    {
                        Some(Action::Lock)
                    }
                    "calculate" if self.policy.is_some() => {
                        let output = self.output.as_ref().ok_or(Error::Invalid)?;
                        let c = db.get_mut_to_read().await?;
                        let tx = c.transaction().await?;
                        let review = self
                            .core
                            .payroll
                            .review_finish(&tx, scope, company, output.run.id, &self.answers)
                            .await;
                        tx.commit().await?;
                        match review {
                            Ok(quote)
                                if displayed.as_ref().is_some_and(|pay| pay != &quote.result)
                                    || output.pay() != Some(&quote.result) =>
                            {
                                self.outcome(&event, Err(PayrollError::RuleChanged));
                                None
                            }
                            Ok(quote) => Some(Action::Calculate(quote)),
                            Err(e) => {
                                self.outcome(&event, Err(e));
                                None
                            }
                        }
                    }
                    _ => {
                        self.outcome(&event, Err(PayrollError::RunUnavailable));
                        None
                    }
                };
                self.pending = action.map(|action| Confirmation {
                    company,
                    run,
                    action,
                });
            }
            "confirm_action" => {
                let adding_time = matches!(
                    self.pending.as_ref().map(|p| &p.action),
                    Some(Action::Time { .. })
                );
                let result = match self.pending.take() {
                    Some(selected) if selected.company == company && selected.run == run => {
                        let (contract, value) = match &selected.action {
                            Action::Time { value, .. } => {
                                ("people.payroll.run.add_time", value.clone())
                            }
                            Action::Lock => (
                                "people.payroll.run.lock",
                                serde_json::json!({"company_id": company, "run_id": run}),
                            ),
                            Action::Calculate(review) => (
                                "people.payroll.run.calculate",
                                serde_json::json!({"company_id": company, "run_id": run, "expected":review.expected,"epf_choices":review.answers}),
                            ),
                        };
                        let result = self
                            .core
                            .submit(
                                db,
                                scope,
                                credential,
                                PAGES,
                                "confirm_action",
                                contract,
                                value,
                            )
                            .await;
                        if let Err(PayrollError::Failed(error @ Error::StepUpRequired { .. })) =
                            result
                        {
                            self.pending = Some(selected);
                            return Err(error);
                        }
                        result
                    }
                    _ => Err(PayrollError::RunUnavailable),
                };
                if adding_time && result.is_ok() {
                    self.drafts.remove("add_time");
                    self.flash.success("Time added to payroll.");
                } else {
                    self.outcome(&event, result);
                }
            }
            "intake" | "intake_mapped" | "intake_attendance" => {
                self.drafts
                    .insert(event.clone(), Draft::read(payload, "input"));
                let result = self
                    .intake(db, scope, credential, company, run, &event)
                    .await;
                self.outcome(&event, result);
            }
            "generate_report" | "generate_payslip" => {
                let employee = params::positive_id(payload.get("employee").and_then(Value::as_str));
                let result = if event == "generate_payslip" && employee.is_none() {
                    Err(PayrollError::InvalidDocument)
                } else {
                    let (contract, value) = if event == "generate_report" {
                        (
                            "people.payroll.report.generate",
                            serde_json::json!({"company_id": company, "run_id": run}),
                        )
                    } else {
                        (
                            "people.payroll.payslip.generate",
                            serde_json::json!({
                                "company_id": company,
                                "run_id": run,
                                "employee_id": employee.unwrap_or_default(),
                            }),
                        )
                    };
                    self.core
                        .submit(db, scope, credential, PAGES, &event, contract, value)
                        .await
                };
                self.outcome(&event, result);
            }
            _ => {}
        }
        Ok(())
    }
    async fn intake(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        run: i64,
        event: &str,
    ) -> crate::Result<()> {
        let (contract, value) = {
            let draft = &self.drafts[event];
            let _: Decimal = Decimal::from_str_exact(draft.get("units")).map_err(|_| {
                PayrollError::Invalid(vec![crate::FieldError::new(
                    "units",
                    "must be an exact decimal",
                )])
            })?;
            let on_date = draft.date("on_date")?;
            let employee_id = draft.id("employee_id").ok_or_else(|| {
                PayrollError::Invalid(vec![crate::FieldError::new(
                    "employee_id",
                    "Choose an employee.",
                )])
            })?;
            let mut value = serde_json::json!({
                "company_id": company,
                "run_id": run,
                "employee_id": employee_id,
                "source_key": draft.get("source_key"),
                "evidence": draft.get("evidence"),
                "on_date": on_date.to_string(),
                "units": draft.get("units"),
                "direction": draft.get("direction"),
            });
            let contract = match event {
                "intake_mapped" => {
                    value["source_kind"] = serde_json::json!(draft.get("source_kind"));
                    value["mapping_source"] = serde_json::json!(draft.get("mapping_source"));
                    "people.payroll.run.intake_mapped"
                }
                "intake_attendance" => {
                    value["mapping_source"] = serde_json::json!(draft.get("mapping_source"));
                    "people.payroll.run.intake_attendance"
                }
                _ => {
                    value["item_id"] = serde_json::json!(draft.id("item_id").unwrap_or_default());
                    "people.payroll.run.intake"
                }
            };
            (contract, value)
        };
        self.core
            .submit(db, scope, credential, PAGES, event, contract, value)
            .await
    }
    fn field(&self, event: &str, namespace: &str, key: &str, label: &str) -> Field {
        let mut field = Field::in_form(namespace, key)
            .id(if event == "intake" {
                format!("{namespace}_{key}")
            } else {
                format!("{event}_{key}")
            })
            .label(label)
            .wrapper_class("mb-0");
        if let Some(draft) = self.drafts.get(event) {
            field = field.value(draft.get(key));
            for error in &draft.errors {
                if error.field == key {
                    field = field.error(bilibi_ui::error_sentence(label, &error.message));
                }
            }
        }
        field
    }
    fn select(
        &self,
        event: &str,
        namespace: &str,
        key: &str,
        label: &str,
        options: Vec<Choice>,
    ) -> Field {
        self.field(event, namespace, key, label)
            .kind(InputKind::Select)
            .options(options)
            .required()
    }
    fn form(&self, id: &str, event: &str, fields: Vec<Field>, label: &str) -> Result<Html> {
        let mut body = Html::EMPTY;
        if let Some(draft) = self.drafts.get(event) {
            let mut summary = ErrorSummary::new(format!("{id}-errors"));
            for error in &draft.errors {
                let field_id = fields
                    .iter()
                    .find(|f| f.name.ends_with(&format!("[{}]", error.field)))
                    .map(|f| f.id.clone())
                    .unwrap_or_else(|| format!("{event}_{}", error.field));
                let label = fields
                    .iter()
                    .find(|f| f.id == field_id)
                    .map(|f| f.label.as_str())
                    .unwrap_or(error.field);
                summary.push(field_id, bilibi_ui::error_sentence(label, &error.message));
            }
            body.push(&render(&summary)?);
        }
        let mut controls = Html::EMPTY;
        for field in fields {
            if field.kind.is_select() {
                controls.push(&render(&bilibi_ui::Combobox {
                    id: field.id,
                    name: field.name,
                    label: field.label,
                    value: field.value,
                    options: field.options,
                    errors: field.errors,
                    attrs: field.attrs,
                    wrapper_class: field.wrapper_class,
                    ..Default::default()
                })?);
            } else {
                controls.push(&render(&field)?);
            }
        }
        body.push(&render(&RunFields { fields: controls })?);
        render(&Form {
            id,
            event,
            body,
            actions: submit(label)?,
            class: "",
            change: false,
        })
    }
}
impl LiveState<Scope, Error> for RunState {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let previous = self.flash.0.clone();
            match request.input {
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
                LiveInput::Params(query) => {
                    self.company_id =
                        params::positive_id(query.get("company_id").map(String::as_str));
                    self.run_id = params::positive_id(query.get("run_id").map(String::as_str));
                    self.pending = None;
                    self.punch_fix = None;
                    self.answers.clear();
                    self.drafts.clear();
                    self.restore_time(query);
                }
                LiveInput::Refresh => {}
            }
            self.load(request.db, request.scope).await?;
            let query = self.address();
            Ok(LiveBody {
                html: self.render()?,
                notice: self.flash.0.clone().filter(|(kind, text)| {
                    matches!(kind, StatusKind::Error)
                        && !previous.as_ref().is_some_and(|(_, old)| old == text)
                }),
                query,
                ..LiveBody::default()
            })
        })
    }
}
