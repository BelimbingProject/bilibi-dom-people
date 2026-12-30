//! Bilimbi `Training.Web.LearningLive`: six governed learning tasks.
//! The mounted state owns the selected predecessor and pending decision.
mod currency;
use crate::*;
use askama::Template;
use bilibi_authz::{CapabilityDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::{Db, Error, Result as DbResult};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES},
    Contribution, Provenance,
};
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, BuiltinColumn, Button, ButtonVariant, Choice, ConfirmDialog, EmptyState, ErrorSummary,
    Field, Filter, FlashMap, FlexRow, FlexTable, Fold, Html, InputKind, ListColumns, ListSpec,
    ListState, Modal, Pagination, StatusKind, Tab, TableEmpty, Tabs, NO_FLASH,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub const LEARNING_VIEW: &str = "people.training.learning.view";
pub(crate) const PAGES: &str = "people/training.learning_pages";
const NO_WRITE_ACTION: &str = "change this company's learning records";
const PROVENANCE: Provenance = Provenance {
    module: MODULE,
    source: file!(),
    line: line!(),
};

inventory::submit! {
    Contribution::new(VOCABULARY, "people/training.learning_vocabulary", PROVENANCE, &VocabularyContribution {
        domains: &[], verbs: &[], capabilities: &[CapabilityDefinition::tenant(LEARNING_VIEW)], roles: &[bilibi_authz::RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &[LEARNING_VIEW] }, bilibi_authz::RoleDefinition::staff(&[LEARNING_VIEW])], system_principals: &[],
    })
}
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, PROVENANCE, &PageWrites {
        service: PAGES, contracts: &[
            ("save_entry","people.training.request.create"),
            ("save_plan_entry","people.training.plan.create"),
            ("save_plan_entry","people.training.plan.amend"),
            ("save_budget_entry","people.training.budget.create"),
            ("save_budget_entry","people.training.budget.supersede"),
            ("save_currencies","people.training.learning.currencies.replace"),
            ("confirm_decision","people.training.request.submit"), ("confirm_decision","people.training.request.cancel"),
            ("confirm_decision","people.training.request.recommend"), ("confirm_decision","people.training.request.review"),
            ("confirm_decision","people.training.request.approve"), ("confirm_decision","people.training.request.reject_recommendation"),
            ("confirm_decision","people.training.request.reject_review"), ("confirm_decision","people.training.request.reject_approval"),
            ("confirm_plan_decision","people.training.plan.submit"), ("confirm_plan_decision","people.training.plan.cancel"),
            ("confirm_plan_decision","people.training.plan.approve"), ("confirm_plan_decision","people.training.plan.reject"),
            ("confirm_evaluation","people.training.evaluation.answer"),
        ],
        pending: Pending::None,
    })
}
macro_rules! route {
    ($key:literal, $path:literal, $cap:expr) => {
        inventory::submit! {
            Contribution::new(ROUTES, concat!("people/training.learning_", $key), PROVENANCE, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
                method: Method::Get, path: $path, service: PAGES, operation: $key,
                access: Access::Capability($cap), framed: true,
            })
        }
    };
}
route!("plans", "/people/training/plans", PLANS_SUBMIT);
inventory::submit! { Contribution::new(ROUTES, "people/training.learning_requests", PROVENANCE, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/people/training/requests", service: PAGES, operation: "requests",
    access: Access::AnyOf(&[LEARNING_VIEW, REQUESTS_RECOMMEND, REQUESTS_VIEW]), framed: true,
}) }
inventory::submit! { Contribution::new(ROUTES, "people/training.learning_request", PROVENANCE, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/people/training/requests/{id}", service: PAGES, operation: "requests",
    access: Access::AnyOf(&[LEARNING_VIEW, REQUESTS_RECOMMEND, REQUESTS_VIEW]), framed: true,
}) }
route!("plan-reviews", "/people/training/plan-reviews", PLANS_VIEW);
route!("budgets", "/people/training/budgets", BUDGETS_VIEW);
bilibi_menu::contribute!(
    "people/training",
    MenuItem::page(
        "people.my_work.my_learning",
        "Learning requests",
        "/people/training/requests"
    )
    .company_scoped()
    .icon("users")
    .under("people.my_work")
    .requires(Requirement::AnyOf(&[
        LEARNING_VIEW,
        REQUESTS_RECOMMEND,
        REQUESTS_VIEW
    ]))
    .order(40)
);
bilibi_menu::contribute!(
    "people/training",
    MenuItem::page(
        "people.settings.learning_policy",
        "Learning policy and budgets",
        "/people/training/budgets"
    )
    .icon("cog-6-tooth")
    .under("people.settings")
    .requires(Requirement::Capability(BUDGETS_VIEW))
    .order(60)
);

/// A record action: its label, its command and the capability it needs.
type Step = (&'static str, &'static str, &'static str);
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Task {
    My,
    Team,
    Plans,
    Requests,
    PlanReviews,
    Budgets,
}
impl Task {
    const ALL: [Self; 6] = [
        Self::My,
        Self::Team,
        Self::Plans,
        Self::Requests,
        Self::PlanReviews,
        Self::Budgets,
    ];
    fn parse(operation: &str) -> DbResult<Self> {
        Self::ALL
            .into_iter()
            .find(|t| t.key() == operation)
            .ok_or(Error::NotFound)
    }
    fn key(self) -> &'static str {
        match self {
            Self::My => "my",
            Self::Team => "team",
            Self::Plans => "plans",
            Self::Requests => "requests",
            Self::PlanReviews => "plan-reviews",
            Self::Budgets => "budgets",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::My => "Learning requests",
            Self::Team => "Learning requests",
            Self::Plans => "Team plans",
            Self::Requests => "Learning requests",
            Self::PlanReviews => "Plan reviews",
            Self::Budgets => "Learning policy and budgets",
        }
    }
    pub(crate) fn cap(self) -> &'static str {
        match self {
            Self::My => LEARNING_VIEW,
            Self::Team => REQUESTS_RECOMMEND,
            Self::Plans => PLANS_SUBMIT,
            Self::Requests => REQUESTS_VIEW,
            Self::PlanReviews => PLANS_VIEW,
            Self::Budgets => BUDGETS_VIEW,
        }
    }
    fn kind(self) -> &'static str {
        match self {
            Self::My | Self::Team | Self::Requests => "request",
            Self::Plans | Self::PlanReviews => "plan",
            Self::Budgets => "budget",
        }
    }
    pub(crate) fn audience(self) -> LearningAudience {
        match self {
            Self::My => LearningAudience::SelfService,
            Self::Team | Self::Plans => LearningAudience::Team,
            _ => LearningAudience::Hr,
        }
    }
    /// What this page offers on a record in `status`, before permissions.
    pub(crate) fn steps(self, status: &str) -> Vec<Step> {
        match (self, status) {
            (Self::My, "draft") => vec![
                ("Submit", "submit", REQUESTS_SUBMIT),
                ("Cancel", "cancel", REQUESTS_SUBMIT),
            ],
            (Self::My, "pending_hod" | "pending_hr" | "pending_approval") => {
                vec![("Cancel", "cancel", REQUESTS_SUBMIT)]
            }
            (Self::Team, "pending_hod") => vec![
                ("Recommend", "recommend", REQUESTS_RECOMMEND),
                ("Reject", "reject", REQUESTS_RECOMMEND),
            ],
            (Self::Requests, "pending_hr") => vec![
                ("Review", "review", REQUESTS_REVIEW),
                ("Reject", "reject", REQUESTS_REVIEW),
            ],
            (Self::Requests, "pending_approval") => vec![
                ("Approve", "approve", REQUESTS_APPROVE),
                ("Reject", "reject", REQUESTS_APPROVE),
            ],
            (Self::Plans, "draft") => vec![
                ("Submit", "submit", PLANS_SUBMIT),
                ("Cancel", "cancel", PLANS_SUBMIT),
            ],
            (Self::PlanReviews, "submitted") => vec![
                ("Approve", "approve", PLANS_APPROVE),
                ("Reject", "reject", PLANS_APPROVE),
            ],
            _ => vec![],
        }
    }
    fn create_cap(self) -> Option<&'static str> {
        match self {
            Self::My => Some(REQUESTS_SUBMIT),
            Self::Plans => Some(PLANS_SUBMIT),
            Self::Budgets => Some(BUDGETS_MANAGE),
            _ => None,
        }
    }
    fn path(self) -> String {
        if self.kind() == "request" {
            "/people/training/requests".into()
        } else {
            format!("/people/training/{}", self.key())
        }
    }
}

pub(crate) struct Pages(
    pub Arc<Training>,
    pub Arc<bilibi_currency::Currencies>,
    pub Arc<bilibi_agent_api::page::PageContracts>,
);
impl Pages {
    fn state(&self, req: &PageRequest<'_, Scope>) -> DbResult<Learning> {
        let mut query = req.query.clone();
        query.remove("id");
        query.extend(req.path.clone());
        let mut state = Learning::new(
            self.0.clone(),
            self.1.clone(),
            self.2.clone(),
            Task::parse(req.operation)?,
            &query,
        )?;
        state.workspace = req.framed;
        Ok(state)
    }
}
impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Task::parse(operation).ok().map(Task::title)
    }
    fn render<'a>(&'a self, req: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = self.state(&req)?;
            state
                .load(req.db, req.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(PageBody {
                html: state.render()?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, req: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            Ok(Some(
                Box::new(self.state(&req)?) as Box<dyn LiveState<Scope, Error>>
            ))
        })
    }
}
fn spec() -> DbResult<Arc<ListSpec>> {
    ListSpec {
        page_size_param: "perPage".into(),
        filters: BTreeMap::from([
            ("company_id".into(), Filter::string("")),
            ("audience".into(), Filter::string("")),
            ("status".into(), Filter::string("")),
            ("employee_id".into(), Filter::string("")),
        ]),
        omit_blank: vec!["company_id".into()],
        ..ListSpec::default()
    }
    .shared()
    .map_err(|_| Error::Internal)
}
fn columns(id: &str, labels: &[(&str, &str)]) -> DbResult<ListColumns> {
    ListColumns::mount(
        id,
        labels
            .iter()
            .map(|(key, label)| BuiltinColumn::new(key, label))
            .collect(),
    )
    .map_err(|_| Error::Internal)
}
#[derive(Clone)]
enum Record {
    Request(LearningRequest),
    Plan(LearningPlan),
    Budget(LearningBudget),
}
impl Record {
    fn id(&self) -> i64 {
        match self {
            Self::Request(r) => r.id,
            Self::Plan(r) => r.id,
            Self::Budget(r) => r.policy.id,
        }
    }
    fn status(&self) -> &str {
        match self {
            Self::Request(r) => &r.status,
            Self::Plan(r) => &r.status,
            Self::Budget(_) => "",
        }
    }
}
struct Decision {
    id: i64,
    action: String,
    reason: String,
    capability: &'static str,
}
struct Learning {
    training: Arc<Training>,
    currency_store: Arc<bilibi_currency::Currencies>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
    record: Option<i64>,
    workspace: bool,
    linked: bool,
    employees: BTreeMap<i64, String>,
    task: Task,
    list: ListState,
    columns: ListColumns,
    companies: Vec<bilibi_people_workforce::CompanySummary>,
    company: Option<i64>,
    records: Vec<Record>,
    histories: LearningHistories,
    nested_columns: BTreeMap<String, ListColumns>,
    flags: HashMap<&'static str, bool>,
    tabs: Vec<(String, String, bool)>,
    currencies: Vec<String>,
    currency_options: Vec<Choice>,
    /// The decimals of each currency the listed records use.
    places: HashMap<String, bilibi_currency::Places>,
    error: Option<String>,
    flash: Option<(StatusKind, String)>,
    modal: bool,
    prior_id: Option<i64>,
    item_count: usize,
    draft: HashMap<String, String>,
    summary: ErrorSummary,
    pending: Option<Decision>,
    clock: Option<bilibi_datetime::DisplayContext>,
    evaluations: crate::web_evaluation::Reviews,
}
impl Learning {
    fn new(
        training: Arc<Training>,
        currency_store: Arc<bilibi_currency::Currencies>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
        task: Task,
        query: &HashMap<String, String>,
    ) -> DbResult<Self> {
        if query.contains_key("id")
            && params::positive_id(query.get("id").map(String::as_str)).is_none()
        {
            return Err(Error::NotFound);
        }
        Ok(Self {
            record: params::positive_id(query.get("id").map(String::as_str)),
            workspace: false,
            linked: false,
            employees: BTreeMap::new(),
            training,
            currency_store,
            contracts,
            task,
            list: ListState::parse(query, spec()?).map_err(|_| Error::Internal)?,
            columns: columns(
                "learning-records",
                if task.kind() == "request" {
                    &[
                        ("record", "Request"),
                        ("employee", "Employee"),
                        ("status", "Status / budget"),
                    ]
                } else {
                    &[
                        ("record", "Record"),
                        ("status", "Status / budget"),
                        ("decisions", "Decisions"),
                    ]
                },
            )?,
            companies: vec![],
            company: None,
            records: vec![],
            histories: BTreeMap::new(),
            nested_columns: BTreeMap::new(),
            flags: HashMap::new(),
            tabs: vec![],
            currencies: vec![],
            currency_options: vec![],
            places: HashMap::new(),
            error: None,
            flash: None,
            modal: false,
            prior_id: None,
            item_count: 1,
            draft: HashMap::new(),
            summary: ErrorSummary::new("learning-errors"),
            pending: None,
            clock: None,
            evaluations: crate::web_evaluation::Reviews::new(EvaluationKind::Evaluation, query)?,
        })
    }
    fn can(&self, cap: &str) -> bool {
        self.flags.get(cap).copied().unwrap_or(false)
    }
    fn can_create(&self) -> bool {
        self.error.is_none() && self.task.create_cap().is_some_and(|c| self.can(c))
    }
    fn show_records(&self) -> bool {
        self.task != Task::My || self.can(REQUESTS_SUBMIT)
    }
    fn fail(&mut self, message: impl Into<String>) {
        self.flash = Some((StatusKind::Error, message.into()));
    }
    fn finish<T>(&mut self, result: crate::Result<T>, message: &str) -> bool {
        match result {
            Ok(_) => {
                self.flash = Some((StatusKind::Success, message.into()));
                self.modal = false;
                self.summary = ErrorSummary::new("learning-errors");
                true
            }
            Err(e) => {
                self.fail(e.to_string());
                false
            }
        }
    }
    async fn load(&mut self, db: &Db, scope: &Scope) -> DbResult<()> {
        let client = db.get().await?;
        self.companies.clear();
        let caps = if self.task.kind() == "request" {
            vec![LEARNING_VIEW, REQUESTS_RECOMMEND, REQUESTS_VIEW]
        } else {
            vec![self.task.cap()]
        };
        for cap in caps {
            for company in authorization::company_choices(
                &**client,
                scope,
                cap,
                scope.current_company().map(|id| id.get()),
            )
            .await
            .unwrap_or_default()
            {
                if !self.companies.iter().any(|c| c.id == company.id) {
                    self.companies.push(company);
                }
            }
        }
        let selected = self
            .list
            .filters
            .get("company_id")
            .filter(|s| !s.is_empty())
            .cloned();
        self.company = if self.task.kind() == "request" {
            scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| self.companies.iter().any(|c| c.id == *id))
        } else if let Some(value) = selected.as_deref() {
            params::positive_id(Some(value)).filter(|id| self.companies.iter().any(|c| c.id == *id))
        } else {
            scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| self.companies.iter().any(|c| c.id == *id))
        };
        self.records.clear();
        self.histories.clear();
        self.flags.clear();
        self.tabs.clear();
        self.linked = false;
        self.error = None;
        let Some(company) = self.company else {
            self.modal = false;
            self.pending = None;
            self.evaluations.load(db, &self.training, scope, None).await;
            self.error = Some("Choose an active company.".into());
            return Ok(());
        };
        if self.task.kind() == "request" {
            let mine = self
                .training
                .allowed(db, scope, company, LEARNING_VIEW)
                .await;
            self.linked = self
                .training
                .workforce
                .self_employee(&**db.get().await?, scope, company)
                .await
                .is_ok();
            let team = self
                .training
                .allowed(db, scope, company, REQUESTS_RECOMMEND)
                .await;
            let hr = self
                .training
                .allowed(db, scope, company, REQUESTS_VIEW)
                .await;
            let requested = self.list.filters["audience"].as_str();
            self.task = match requested {
                "mine" if mine && self.linked => Task::My,
                "team" if team && self.linked => Task::Team,
                "hr" if hr => Task::Requests,
                _ if mine && self.linked => Task::My,
                _ if team && self.linked => Task::Team,
                _ if hr => Task::Requests,
                _ => return Err(Error::Unauthorized),
            };
            self.list.filters.insert(
                "audience".into(),
                match self.task {
                    Task::My => "mine",
                    Task::Team => "team",
                    _ => "hr",
                }
                .into(),
            );
        }
        self.evaluations
            .load(
                db,
                &self.training,
                scope,
                if self.task == Task::My && self.record.is_none() {
                    Some(company)
                } else {
                    None
                },
            )
            .await;
        // Bind the initial default once. Losing this company's reach must
        // refuse the old form, never retarget it to the next available company.
        self.list
            .filters
            .insert("company_id".into(), company.to_string());
        for cap in [
            LEARNING_VIEW,
            REQUESTS_SUBMIT,
            REQUESTS_RECOMMEND,
            REQUESTS_REVIEW,
            REQUESTS_APPROVE,
            PLANS_SUBMIT,
            PLANS_APPROVE,
            BUDGETS_MANAGE,
            REQUESTS_VIEW,
            PLANS_VIEW,
            BUDGETS_VIEW,
        ] {
            self.flags
                .insert(cap, self.training.allowed(db, scope, company, cap).await);
        }
        for task in Task::ALL {
            if self.can(task.cap()) && !matches!(task, Task::My | Task::Team) {
                self.tabs.push((
                    task.title().into(),
                    params::address(
                        &task.path(),
                        &HashMap::from([("company_id".into(), company.to_string())]),
                    ),
                    task == self.task,
                ));
            }
        }
        // Passport and effectiveness slices add the corresponding destinations when installed.
        for (label, path, cap) in [
            (
                "My passport & evidence",
                "/people/training/records/my",
                "people.training.passport.my.view",
            ),
            (
                "Team passports",
                "/people/training/records/team",
                "people.training.passport.team.view",
            ),
            (
                "Evaluation policy & effectiveness",
                "/people/training/effectiveness",
                "people.training.effectiveness.view",
            ),
        ] {
            if self.training.allowed(db, scope, company, cap).await {
                self.tabs.push((
                    label.into(),
                    params::address(
                        path,
                        &HashMap::from([("company_id".into(), company.to_string())]),
                    ),
                    false,
                ));
            }
        }
        let client = db.get().await?;
        self.clock = Some(
            bilibi_datetime::DisplayPolicy::new(self.training.settings.clone())
                .display(
                    &**client,
                    scope,
                    Some(OrganisationId::new(company).map_err(|_| Error::Invalid)?),
                    "en",
                )
                .await?,
        );
        let result = match self.task.kind() {
            "request" if self.record.is_some() => self
                .resolve_record(db, scope, company, self.record.ok_or(Error::NotFound)?)
                .await
                .map(|row| vec![Record::Request(row)]),
            "request" if self.show_records() => self
                .training
                .learning_requests(db, scope, company, self.task.audience())
                .await
                .map(|rows| rows.into_iter().map(Record::Request).collect()),
            "request" => Ok(vec![]),
            "plan" => self
                .training
                .learning_plans(db, scope, company, self.task.audience())
                .await
                .map(|rows| rows.into_iter().map(Record::Plan).collect()),
            _ => self
                .training
                .learning_budgets(db, scope, company)
                .await
                .map(|rows| rows.into_iter().map(Record::Budget).collect()),
        };
        match result {
            Ok(records) => self.records = records,
            Err(e) => self.error = Some(e.to_string()),
        }
        self.places.clear();
        for record in &self.records {
            let code = match record {
                Record::Request(r) => &r.currency,
                Record::Budget(b) => &b.policy.currency,
                Record::Plan(_) => continue,
            };
            if !self.places.contains_key(code) {
                if let Some(currency) = self.currency_store.get(&**client, scope, code).await? {
                    self.places.insert(code.clone(), currency.places());
                }
            }
        }
        let ids = self.records.iter().filter_map(|record| match record {
            Record::Request(r) => Some(r.employee_id),
            _ => None,
        });
        self.employees = self.training.learner_names(db, scope, company, ids).await?;
        if self.task == Task::My {
            self.list
                .filters
                .insert("employee_id".into(), String::new());
        }
        if self.task.kind() == "request" {
            let employee =
                params::positive_id(self.list.filters.get("employee_id").map(String::as_str));
            let status = self.list.filters["status"].clone();
            self.records.retain(|record| {
                let Record::Request(r) = record else {
                    return false;
                };
                if let Some(id) = self.record {
                    r.id == id
                } else {
                    employee.is_none_or(|id| r.employee_id == id)
                        && (status.is_empty() || r.status == status)
                }
            });
        }
        let page = self.list.paginate(&self.records);
        let visible: Vec<_> = page.entries.iter().map(Record::id).collect();
        if self.task.kind() != "budget" && self.show_records() && self.error.is_none() {
            let kind = if self.task.kind() == "request" {
                LearningKind::Request
            } else {
                LearningKind::Plan
            };
            match self
                .training
                .learning_histories(db, scope, company, kind, &visible, self.task.audience())
                .await
            {
                Ok(h) => self.histories = h,
                Err(e) => {
                    self.error = Some(e.to_string());
                    self.records.clear();
                }
            }
        }
        if self.task == Task::Budgets {
            match self.training.learning_currencies(db, scope, company).await {
                Ok(c) => self.currencies = c,
                Err(e) => self.error = Some(e.to_string()),
            }
            self.currency_options = if self.can(BUDGETS_MANAGE) {
                self.currency_store
                    .choices_with_saved(&**client, scope, &self.currencies)
                    .await?
            } else {
                vec![]
            };
        }
        for id in visible {
            let key = format!("history-{id}");
            if !self.nested_columns.contains_key(&key) {
                self.nested_columns.insert(
                    key.clone(),
                    columns(
                        &key,
                        &[
                            ("action", "Action"),
                            ("user", "User"),
                            ("impersonator", "Impersonator"),
                            ("reason", "Reason"),
                            ("time", "Time"),
                        ],
                    )?,
                );
            }
            if self.task.kind() == "plan" {
                let key = format!("items-{id}");
                if !self.nested_columns.contains_key(&key) {
                    self.nested_columns.insert(
                        key.clone(),
                        columns(
                            &key,
                            &[
                                ("need", "Need"),
                                ("result", "Expected result"),
                                ("cohort", "Target cohort"),
                                ("owner", "Responsible owner"),
                                ("timing", "Intended timing"),
                                ("evaluation", "Evaluation approach"),
                            ],
                        )?,
                    );
                }
            }
        }
        if self.error.is_some() {
            self.modal = false;
            self.pending = None;
        }
        Ok(())
    }
    async fn resolve_record(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> crate::Result<LearningRequest> {
        for (audience, task, permitted) in [
            (
                LearningAudience::SelfService,
                Task::My,
                self.linked && self.can(LEARNING_VIEW) && self.can(REQUESTS_SUBMIT),
            ),
            (
                LearningAudience::Hr,
                Task::Requests,
                self.can(REQUESTS_VIEW),
            ),
            (
                LearningAudience::Team,
                Task::Team,
                self.linked && self.can(REQUESTS_RECOMMEND),
            ),
        ] {
            if !permitted {
                continue;
            }
            match self
                .training
                .learning_request(db, scope, company, id, audience)
                .await
            {
                Ok(row) => {
                    let mut task = task;
                    if task == Task::Requests
                        && row.status == "pending_hod"
                        && self.linked
                        && self.can(REQUESTS_RECOMMEND)
                        && self
                            .training
                            .learning_request(db, scope, company, id, LearningAudience::Team)
                            .await
                            .is_ok()
                    {
                        task = Task::Team;
                    }
                    self.task = task;
                    self.list.filters.insert(
                        "audience".into(),
                        match task {
                            Task::My => "mine",
                            Task::Team => "team",
                            _ => "hr",
                        }
                        .into(),
                    );
                    return Ok(row);
                }
                Err(
                    TrainingError::NotFound
                    | TrainingError::Unauthorized
                    | TrainingError::EmployeeUnavailable,
                ) => {}
                Err(error) => return Err(error),
            }
        }
        Err(TrainingError::NotFound)
    }
    fn actions(&self, r: &Record) -> Vec<Step> {
        self.task
            .steps(r.status())
            .into_iter()
            .filter(|(_, _, cap)| self.can(cap))
            .collect()
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> DbResult<()> {
        let event = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if event == "clear-flash" {
            if self
                .flash
                .as_ref()
                .is_some_and(|(k, _)| Some(k.name()) == payload.get("key").and_then(Value::as_str))
            {
                self.flash = None;
            }
            return Ok(());
        }
        if self.task == Task::My && self.evaluations.handles(event) {
            if let Some(message) = self
                .evaluations
                .event(
                    db,
                    &self.contracts,
                    PAGES,
                    &self.training,
                    scope,
                    credential,
                    payload,
                )
                .await?
            {
                self.flash = Some(message);
            }
            return Ok(());
        }
        if event == "grid" {
            self.columns.handle(
                &params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?,
            );
            return Ok(());
        }
        if let Some(key) = event.strip_prefix("nested-") {
            if let Some(c) = self.nested_columns.get_mut(key) {
                c.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            return Ok(());
        }
        if matches!(event, "select_company" | "filters") {
            let old = self.company;
            self.list.apply_filters(
                &params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?,
            );
            self.load(db, scope).await?;
            if old != self.company || self.task.kind() == "request" {
                self.modal = false;
                self.pending = None;
                self.prior_id = None;
                self.draft.clear();
                self.nested_columns.clear();
            }
            return Ok(());
        }
        if event == "page" {
            self.list
                .put_page(payload.get("page").and_then(Value::as_str));
            return Ok(());
        }
        if event == "close_modal" {
            self.modal = false;
            return Ok(());
        }
        if event == "cancel_decision" {
            self.pending = None;
            return Ok(());
        }
        let Some(company) = self.company else {
            self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION));
            return Ok(());
        };
        match event {
            "open_entry"|"add_item"|"save_entry"|"save_plan_entry"|"save_budget_entry"|"save_currencies"=> {
                let Some(cap)=self.task.create_cap() else { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); };
                if !self.training.allowed(db, scope, company, cap).await { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); }
                match event {
                    "open_entry"=> {
                        self.prior_id=None;
                        if let Some(value)=payload.get("value").and_then(Value::as_str).filter(|s|!s.is_empty()) {
                            let id=params::positive_id(Some(value));
                            let eligible=self.records.iter().find(|r|Some(r.id())==id && match r { Record::Plan(p)=>p.status=="approved", Record::Budget(b)=>b.superseded_by.is_none(),_=>false });
                            if eligible.is_none() { self.fail("That record is not available to you."); return Ok(()); }
                            self.prior_id=id;
                        }
                        self.modal=true; self.item_count=1; self.draft.clear(); self.flash=None; self.summary=ErrorSummary::new("learning-errors");
                    },
                    "add_item"=>{ if self.modal && self.task==Task::Plans { self.item_count=(self.item_count+1).min(300); } },
                    "save_currencies"=> {
                        if self.task != Task::Budgets || !self.training.allowed(db, scope, company, BUDGETS_MANAGE).await { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); }
                        let codes = currency::parse_codes(payload);
                        let result=self.contracts.submit(db, &bilibi_agent_api::page::Call {scope,credential,service:PAGES,event:"save_currencies",contract:"people.training.learning.currencies.replace"}, serde_json::json!({"company_id":company,"currencies":codes})).await.map(|_|()).map_err(crate::learning_agent::page_error);
                        self.finish(result,"Currencies saved.");
                    },
                    "save_entry"|"save_plan_entry"|"save_budget_entry"=> {
                        if !self.modal { self.fail("Choose a learning task first."); return Ok(()); }
                        // Do not use form_values: learning text allows 4,000 characters and plans up to 300 items.
                        self.draft=payload.as_object().into_iter().flat_map(|o|o.iter()).filter(|(k,_)|k.starts_with("entry[")||k.starts_with("items[")).filter_map(|(k,v)|v.as_str().filter(|s|s.len()<=16_000).map(|s|(k.clone(),s.to_owned()))).collect();
                        let result=self.save_entry(db, scope, credential, company).await;
                        if !self.finish(result,"Learning record created.") {
                            self.summary=ErrorSummary::new("learning-errors");
                            let target=if self.task==Task::Plans { "entry-objectives" } else if self.task==Task::Budgets { "entry-effective_from" } else { "entry-need" };
                            if let Some((_,message))=&self.flash { self.summary.push(target,message.clone()); }
                        }
                    },_=>{},
                }
            },
            "decide"=> {
                let values=params::form_values_checked(payload,"decision", params::FIELD_LIMIT).map_err(bilibi_database::Error::refused)?;
                let id=params::positive_id(values.get("id").map(String::as_str));
                let action=values.get("action").map(String::as_str).unwrap_or("");
                let eligible=self.records.iter().find(|r|Some(r.id())==id).and_then(|r|self.actions(r).into_iter().find(|(_,a,_)|*a==action));
                let Some((_,_,cap))=eligible else { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); };
                if !self.training.allowed(db, scope, company, cap).await { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); }
                // Read the full explanation, beyond params::form_values' 1 KiB limit.
                let reason=posted(payload,"decision[reason]");
                if reason.trim().is_empty() || reason.len()>4000 { self.fail("Enter a reason for this decision."); return Ok(()); }
                self.pending=Some(Decision { id:id.ok_or(Error::Invalid)?,action:action.into(),reason,capability:cap });
            },
            "confirm_decision"|"confirm_plan_decision"=> {
                let Some(pending)=self.pending.take() else { return Ok(()); };
                if !self.training.allowed(db, scope, company, pending.capability).await { self.fail(bilibi_ui::forbidden(NO_WRITE_ACTION)); return Ok(()); }
                let result=if self.task.kind()=="request" {
                    self.contracts.submit(db, &bilibi_agent_api::page::Call {scope,credential,service:PAGES,event:"confirm_decision",contract:crate::learning_agent::decision_key(&pending.action,pending.capability)}, serde_json::json!({"company_id":company,"request_id":pending.id,"reason":pending.reason})).await.map(|_|()).map_err(crate::learning_agent::page_error)
                } else {
                    let contract = match pending.action.as_str() {
                        "submit" => "people.training.plan.submit",
                        "cancel" => "people.training.plan.cancel",
                        "approve" => "people.training.plan.approve",
                        _ => "people.training.plan.reject",
                    };
                    self.contracts.submit(db, &bilibi_agent_api::page::Call {scope,credential,service:PAGES,event:"confirm_plan_decision",contract}, serde_json::json!({"company_id":company,"plan_id":pending.id,"reason":pending.reason})).await.map(|_|()).map_err(crate::learning_agent::page_error)
                };
                self.finish(result,"Decision recorded.");
            },
            _=>self.fail("That action is unavailable in the record's current state. Refresh and review it again."),
        }
        Ok(())
    }
    fn value(&self, key: &str) -> String {
        self.draft
            .get(&format!("entry[{key}]"))
            .cloned()
            .unwrap_or_default()
    }
    async fn save_entry(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        company: i64,
    ) -> crate::Result<()> {
        match self.task {
            Task::My => {
                let request = NewLearningRequest {
                    course_id: None,
                    need: self.value("need"),
                    objective: self.value("objective"),
                    expected_result: self.value("expected_result"),
                    proposed_on: self.value("proposed_on"),
                    estimated_cost: self.value("estimated_cost"),
                    currency: self.value("currency"),
                };
                self.contracts
                    .submit(
                        db,
                        &bilibi_agent_api::page::Call {
                            scope,
                            credential,
                            service: PAGES,
                            event: "save_entry",
                            contract: "people.training.request.create",
                        },
                        serde_json::json!({"company_id":company,"request":request}),
                    )
                    .await
                    .map(|_| ())
                    .map_err(crate::learning_agent::page_error)
            }
            Task::Budgets => {
                let (contract, body) = if let Some(id) = self.prior_id {
                    (
                        "people.training.budget.supersede",
                        serde_json::json!({
                            "company_id": company,
                            "budget_id": id,
                            "effective_from": self.value("effective_from"),
                            "effective_to": self.value("effective_to"),
                            "amount": self.value("amount"),
                            "reason": self.value("reason"),
                        }),
                    )
                } else {
                    (
                        "people.training.budget.create",
                        serde_json::json!({
                            "company_id": company,
                            "currency": self.value("currency"),
                            "effective_from": self.value("effective_from"),
                            "effective_to": self.value("effective_to"),
                            "amount": self.value("amount"),
                            "reason": self.value("reason"),
                        }),
                    )
                };
                self.contracts
                    .submit(
                        db,
                        &bilibi_agent_api::page::Call {
                            scope,
                            credential,
                            service: PAGES,
                            event: "save_budget_entry",
                            contract,
                        },
                        body,
                    )
                    .await
                    .map(|_| ())
                    .map_err(crate::learning_agent::page_error)
            }
            Task::Plans => {
                let input = NewLearningPlan {
                    period_start: self.value("period_start"),
                    period_end: self.value("period_end"),
                    objectives: self.value("objectives"),
                    reason: self.value("reason"),
                };
                let items = (0..self.item_count)
                    .map(|i| {
                        let get = |key| {
                            self.draft
                                .get(&format!("items[{i}][{key}]"))
                                .cloned()
                                .unwrap_or_default()
                        };
                        NewLearningPlanItem {
                            request_id: None,
                            need: get("need"),
                            expected_result: get("expected_result"),
                            target_cohort: get("target_cohort"),
                            responsible_owner: get("responsible_owner"),
                            intended_timing: get("intended_timing"),
                            evaluation_approach: get("evaluation_approach"),
                        }
                    })
                    .collect::<Vec<_>>();
                let (contract, body) = if let Some(id) = self.prior_id {
                    (
                        "people.training.plan.amend",
                        serde_json::json!({
                            "company_id": company,
                            "plan_id": id,
                            "plan": input,
                            "items": items,
                        }),
                    )
                } else {
                    (
                        "people.training.plan.create",
                        serde_json::json!({
                            "company_id": company,
                            "plan": input,
                            "items": items,
                        }),
                    )
                };
                self.contracts
                    .submit(
                        db,
                        &bilibi_agent_api::page::Call {
                            scope,
                            credential,
                            service: PAGES,
                            event: "save_plan_entry",
                            contract,
                        },
                        body,
                    )
                    .await
                    .map(|_| ())
                    .map_err(crate::learning_agent::page_error)
            }
            _ => Err(TrainingError::Unauthorized),
        }
    }
    fn fields(&self) -> Vec<Field> {
        let definitions = match self.task {
            Task::My => vec![
                ("need", "Learning need", InputKind::Text),
                ("objective", "Learning objective", InputKind::Textarea),
                ("expected_result", "Expected result", InputKind::Text),
                ("proposed_on", "Proposed date", InputKind::Date),
                ("estimated_cost", "Estimated cost", InputKind::Number),
                ("currency", "Currency", InputKind::Text),
            ],
            Task::Plans => vec![
                ("objectives", "Objectives", InputKind::Textarea),
                ("period_start", "Period start", InputKind::Date),
                ("period_end", "Period end", InputKind::Date),
                (
                    "reason",
                    "Creation or amendment reason",
                    InputKind::Textarea,
                ),
            ],
            Task::Budgets => vec![
                ("currency", "Currency", InputKind::Text),
                ("effective_from", "Effective from", InputKind::Date),
                ("effective_to", "Effective through", InputKind::Date),
                ("amount", "Allocation", InputKind::Number),
                (
                    "reason",
                    if self.prior_id.is_some() {
                        "Correction reason"
                    } else {
                        "Allocation reason"
                    },
                    InputKind::Textarea,
                ),
            ],
            _ => vec![],
        };
        let fields: Vec<Field> = definitions
            .into_iter()
            .filter(|(key, _, _)| {
                !(*key == "currency" && self.task == Task::Budgets && self.prior_id.is_some())
            })
            .map(|(key, label, kind)| {
                let mut field = Field::in_form("entry", key)
                    .id(format!("entry-{key}"))
                    .label(label)
                    .kind(kind)
                    .value(self.value(key))
                    .required();
                if matches!(key, "estimated_cost" | "amount") {
                    field = field.attr("min", "0").attr("step", "0.0001");
                }
                field.attr("maxlength", if key == "currency" { "3" } else { "4000" })
            })
            .collect();
        fields
    }
    fn entry_dialog(&self) -> DbResult<Html> {
        if !self.modal || !self.can_create() {
            return Ok(Html::EMPTY);
        }
        let mut items = vec![];
        if self.task == Task::Plans {
            for i in 0..self.item_count {
                let fields = [
                    ("need", "Need"),
                    ("expected_result", "Expected result"),
                    ("target_cohort", "Target cohort"),
                    ("responsible_owner", "Responsible owner"),
                    ("intended_timing", "Intended timing"),
                    ("evaluation_approach", "Evaluation approach"),
                ]
                .into_iter()
                .map(|(key, label)| {
                    let name = format!("items[{i}][{key}]");
                    Field::named(&name)
                        .id(format!("item-{i}-{key}"))
                        .label(label)
                        .value(self.draft.get(&name).cloned().unwrap_or_default())
                        .required()
                        .attr("maxlength", "4000")
                })
                .collect();
                items.push((format!("Learning item {}", i + 1), fields));
            }
        }
        let body = render(&EntryView {
            event: match self.task {
                Task::Plans => "save_plan_entry",
                Task::Budgets => "save_budget_entry",
                _ => "save_entry",
            },
            fields: self.fields(),
            items,
            summary: &self.summary,
            is_plan: self.task == Task::Plans,
            add_item: button("add_item", "Add learning item", "")?,
            actions: join([button("close_modal", "Cancel", "")?, submit("Save")?]),
        })?;
        let title = if self.prior_id.is_some() {
            if self.task == Task::Budgets {
                "Correct budget policy".into()
            } else {
                "Amend plan".into()
            }
        } else {
            format!("Add {}", self.task.kind())
        };
        render(&Modal {
            id: "learning-entry",
            title: &title,
            cancel_event: "close_modal",
            flash: Some(self.flash_map()),
            body,
            ..Modal::default()
        })
    }
    fn flash_map(&self) -> FlashMap<'_> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Info => flash.info = message,
                StatusKind::Warning => flash.warning = message,
            }
        }
        flash
    }
    fn nested_table(&self, key: &str, rows: Vec<FlexRow>) -> DbResult<Html> {
        let Some(columns) = self.nested_columns.get(key) else {
            return Ok(Html::EMPTY);
        };
        let event = format!("nested-{key}");
        let mut table = FlexTable::new(key, columns.flex_columns(), rows);
        table.event = &event;
        table.zoom = columns.zoom;
        table.suggestions = columns.flex_suggestions();
        render(&table)
    }
    fn history(&self, id: i64) -> DbResult<Html> {
        let rows = self
            .histories
            .get(&id)
            .into_iter()
            .flatten()
            .map(|d| {
                let mut row = FlexRow::new(d.id.to_string())
                    .cell("action", bilibi_ui::Cell::text(&d.action))
                    .cell("user", bilibi_ui::Cell::text(d.actor_user_id.to_string()))
                    .cell(
                        "impersonator",
                        bilibi_ui::Cell::text(
                            d.impersonator_id
                                .map(|id| id.to_string())
                                .unwrap_or_default(),
                        ),
                    )
                    .cell("reason", bilibi_ui::Cell::text(&d.reason));
                if let (Some(clock), Ok(instant)) = (&self.clock, learning_instant(&d.inserted_at))
                {
                    let r = clock.render(
                        instant,
                        bilibi_datetime::Format::DateTime,
                        bilibi_datetime::Precision::Minute,
                    );
                    row = row.cell(
                        "time",
                        bilibi_ui::Cell::instant(bilibi_ui::Instant::new(
                            &r.iso,
                            &r.text,
                            &r.company,
                            &r.utc,
                            r.mode.as_str(),
                        )),
                    );
                }
                row
            })
            .collect();
        render(&Fold {
            id: &format!("learning-history-{id}"),
            title: "History",
            body: self.nested_table(&format!("history-{id}"), rows)?,
            ..Fold::default()
        })
    }
    /// A recorded amount in full, with at least its currency's decimals.
    fn amount(&self, recorded: &str, currency: &str) -> String {
        let places = self.places.get(currency).map_or(0, |places| places.get());
        recorded.parse().map_or_else(
            |_| recorded.to_owned(),
            |amount| bilibi_locale::money_in_full(amount, places),
        )
    }
    fn record_content(&self, record: &Record) -> DbResult<(Html, Html)> {
        match record {
            Record::Request(r) => Ok((
                render(&RecordView {
                    heading: &r.need,
                    lines: vec![r.objective.clone(), r.expected_result.clone()],
                    extra: Html::EMPTY,
                })?,
                render(&RecordView {
                    heading: request_status(&r.status),
                    lines: vec![format!(
                        "{} {} · {}",
                        self.amount(&r.estimated_cost, &r.currency),
                        r.currency,
                        r.proposed_on
                    )],
                    extra: Html::EMPTY,
                })?,
            )),
            Record::Plan(p) => {
                let rows = p
                    .items
                    .iter()
                    .map(|item| {
                        FlexRow::new(item.id.to_string())
                            .cell("need", bilibi_ui::Cell::text(&item.need))
                            .cell("result", bilibi_ui::Cell::text(&item.expected_result))
                            .cell("cohort", bilibi_ui::Cell::text(&item.target_cohort))
                            .cell("owner", bilibi_ui::Cell::text(&item.responsible_owner))
                            .cell("timing", bilibi_ui::Cell::text(&item.intended_timing))
                            .cell(
                                "evaluation",
                                bilibi_ui::Cell::text(&item.evaluation_approach),
                            )
                    })
                    .collect();
                let items = render(&Fold {
                    id: &format!("learning-items-{}", p.id),
                    title: "Learning items",
                    body: self.nested_table(&format!("items-{}", p.id), rows)?,
                    ..Fold::default()
                })?;
                Ok((
                    render(&RecordView {
                        heading: &p.objectives,
                        lines: vec![
                            format!("Version {}", p.version),
                            format!("{} – {}", p.period_start, p.period_end),
                        ],
                        extra: items,
                    })?,
                    Html::text(&p.status),
                ))
            }
            Record::Budget(b) => {
                let p = &b.policy;
                let mut lines = vec![
                    format!("{} – {}", p.effective_from, p.effective_to),
                    p.reason.clone(),
                ];
                if let Some(id) = p.supersedes_id {
                    lines.push(format!("Corrects policy {id}"));
                }
                let status = b
                    .superseded_by
                    .map(|id| format!("Superseded by policy {id}"))
                    .unwrap_or_default();
                Ok((
                    render(&RecordView {
                        heading: &p.currency,
                        lines,
                        extra: Html::EMPTY,
                    })?,
                    render(&RecordView {
                        heading: &status,
                        lines: vec![
                            format!("Allocation {}", self.amount(&p.amount, &p.currency)),
                            format!("Committed {}", self.amount(&b.committed, &p.currency)),
                            format!("Remaining {}", self.amount(&b.remaining, &p.currency)),
                        ],
                        extra: Html::EMPTY,
                    })?,
                ))
            }
        }
    }
    fn decisions(&self, record: &Record) -> DbResult<Html> {
        let mut content = if self.task.kind() != "budget" {
            self.history(record.id())?
        } else {
            Html::EMPTY
        };
        let actions = self.actions(record);
        if !actions.is_empty() {
            let fields = vec![
                Field::in_form("decision", "id")
                    .id(format!("decision-{}-id", record.id()))
                    .kind(InputKind::Hidden)
                    .value(record.id().to_string()),
                Field::in_form("decision", "action")
                    .id(format!("decision-{}-action", record.id()))
                    .label("Action")
                    .kind(InputKind::Select)
                    .required()
                    .options(
                        actions
                            .iter()
                            .map(|(label, action, _)| Choice::new(*label, *action))
                            .collect(),
                    ),
                Field::in_form("decision", "reason")
                    .id(format!("decision-{}-reason", record.id()))
                    .label("Reason")
                    .required()
                    .attr("maxlength", "4000"),
            ];
            content.push(&render(&FieldsView {
                id: &format!("decision-{}", record.id()),
                event: "decide",
                fields,
                actions: submit("Record decision")?,
            })?);
        }
        let amend = match record {
            Record::Plan(p) => p.status == "approved" && self.can_create(),
            Record::Budget(b) => b.superseded_by.is_none() && self.can_create(),
            _ => false,
        };
        if amend {
            content.push(&button(
                "open_entry",
                if self.task.kind() == "budget" {
                    "Correct"
                } else {
                    "Amend"
                },
                &record.id().to_string(),
            )?);
        }
        Ok(content)
    }
    fn render(&mut self) -> DbResult<String> {
        let show = self.show_records();
        let mut table_html = Html::EMPTY;
        if self.company.is_some() && self.error.is_none() && show {
            let page = self.list.paginate(&self.records);
            let counts = page.counts;
            let rows = page
                .entries
                .iter()
                .map(|r| {
                    let (mut content, status) = self.record_content(r)?;
                    if self.task.kind() == "request" {
                        content = render(&RequestLink {
                            workspace: self.workspace,
                            id: r.id().to_string(),
                            href: format!(
                                "/people/training/requests/{}?audience={}",
                                r.id(),
                                self.list.filters["audience"]
                            ),
                            body: content,
                        })?;
                    }
                    let mut row = FlexRow::new(r.id().to_string())
                        .slot("record", content)
                        .slot("status", status)
                        .slot(
                            "employee",
                            Html::text(&match r {
                                Record::Request(request) => self
                                    .employees
                                    .get(&request.employee_id)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Employee {}", request.employee_id)),
                                _ => String::new(),
                            }),
                        )
                        .slot(
                            "decisions",
                            if self.task.kind() == "request" {
                                Html::EMPTY
                            } else {
                                self.decisions(r)?
                            },
                        );
                    row.dom_id = Some(format!("learning-{}", r.id()));
                    Ok(row)
                })
                .collect::<DbResult<Vec<_>>>()?;
            let mut table =
                FlexTable::new("learning-records", self.columns.flex_columns(), rows).pagination(
                    Pagination::new("learning-pagination", counts, &[25, 50, 100, 300]),
                );
            table.event = "grid";
            table.caption = self.task.title();
            table.zoom = self.columns.zoom;
            table.suggestions = self.columns.flex_suggestions();
            let empty = match self.task {
                Task::My if self.can_create() && self.list.filters["status"].is_empty() => EmptyState::missing(
                    "No learning requests yet",
                    "Choose Add request to propose training.",
                ),
                Task::My | Task::Team | Task::Requests if !self.list.filters["status"].is_empty() => {
                    EmptyState::missing("No matching requests", "Check the request status filter.")
                }
                Task::My | Task::Team | Task::Requests => EmptyState::missing("No requests to show", ""),
                _ => EmptyState::missing(
                    "No learning records yet",
                    "Choose a company and add a request, plan or budget when you have the required access.",
                ),
            };
            table.empty = Some(TableEmpty::State(empty));
            table_html = render(&table)?;
        }
        if self.record.is_some() {
            let record = self.records.first().ok_or(Error::NotFound)?;
            let Record::Request(request) = record else {
                return Err(Error::NotFound);
            };
            let fields = [
                ("Need", request.need.clone()),
                ("Objective", request.objective.clone()),
                ("Expected result", request.expected_result.clone()),
                (
                    "Employee",
                    self.employees
                        .get(&request.employee_id)
                        .cloned()
                        .unwrap_or_else(|| request.employee_id.to_string()),
                ),
                ("Status", request_status(&request.status).into()),
                ("Proposed date", request.proposed_on.clone()),
                (
                    "Estimated cost",
                    format!(
                        "{} {}",
                        self.amount(&request.estimated_cost, &request.currency),
                        request.currency
                    ),
                ),
                (
                    "Approved cost",
                    request
                        .approved_cost
                        .as_deref()
                        .map(|cost| self.amount(cost, &request.currency))
                        .unwrap_or_else(|| "—".into()),
                ),
            ];
            let mut content = render(&bilibi_ui::Facts {
                id: "learning-request-facts",
                items: fields
                    .into_iter()
                    .map(|(title, value)| bilibi_ui::Fact {
                        title,
                        value: Html::text(&value),
                        ..Default::default()
                    })
                    .collect(),
            })?;
            content.push(&self.decisions(record)?);
            table_html = content;
        }
        let tabs = render(&Tabs {
            id: "learning-tasks",
            label: "Learning tasks",
            tabs: self
                .tabs
                .iter()
                .map(|(label, path, current)| Tab::link(path, label, *current))
                .collect(),
            ..Tabs::default()
        })?;
        let mut controls = vec![];
        if self.task.kind() == "request" {
            let mut audiences = vec![];
            if self.linked && self.can(LEARNING_VIEW) {
                audiences.push(Choice::new("Mine", "mine"));
            }
            if self.linked && self.can(REQUESTS_RECOMMEND) {
                audiences.push(Choice::new("Team", "team"));
            }
            if self.can(REQUESTS_VIEW) {
                audiences.push(Choice::new("Company", "hr"));
            }
            if audiences.len() > 1 {
                controls.push(bilibi_ui::ToolbarControl::select(
                    "learning-audience",
                    "audience",
                    "Audience",
                    &self.list.filters["audience"],
                    audiences,
                ));
            }
            if self.task != Task::My {
                controls.push(bilibi_ui::ToolbarControl::select(
                    "learning-employee",
                    "employee_id",
                    "Employee",
                    &self.list.filters["employee_id"],
                    std::iter::once(Choice::new("All employees", ""))
                        .chain(
                            self.employees
                                .iter()
                                .map(|(id, name)| Choice::new(name, id.to_string())),
                        )
                        .collect(),
                ));
            }
            controls.push(bilibi_ui::ToolbarControl::select(
                "learning-status",
                "status",
                "Status",
                &self.list.filters["status"],
                std::iter::once(Choice::new("All statuses", ""))
                    .chain(
                        [
                            "draft",
                            "pending_hod",
                            "pending_hr",
                            "pending_approval",
                            "approved",
                            "rejected",
                            "cancelled",
                        ]
                        .iter()
                        .map(|s| Choice::new(request_status(s), *s)),
                    )
                    .collect(),
            ));
        } else {
            controls.push(bilibi_ui::ToolbarControl::select(
                "learning-company",
                "company_id",
                "Company",
                &self.company.map(|id| id.to_string()).unwrap_or_default(),
                self.companies
                    .iter()
                    .map(|c| Choice::new(&c.name, c.id.to_string()))
                    .collect(),
            ));
        }
        let toolbar = if self.record.is_none() {
            render(&bilibi_ui::FilterToolbar::new("learning-filters", controls))?
        } else {
            Html::EMPTY
        };
        let currencies = if self.task == Task::Budgets && self.can(BUDGETS_MANAGE) {
            currency::render_card(self.currency_options.clone(), self.currencies.clone())?
        } else {
            Html::EMPTY
        };
        let confirmation = if let Some(p) = &self.pending {
            let dialog=render(&ConfirmDialog { id:"learning-decision-confirm",consequence:&format!("Record {} for this learning record?",p.action),detail:"Closed requests cannot be reopened, and approved plans need a reasoned amendment." ,confirm:"Record decision",working:"Recording…",confirm_event:if self.task.kind()=="request" { "confirm_decision" } else { "confirm_plan_decision" },cancel_event:"cancel_decision" })?;
            dialog
        } else {
            Html::EMPTY
        };
        let view = LearningView {
            title: if self.record.is_some() {
                "Learning request"
            } else if !self.tabs.is_empty() {
                "Learning"
            } else {
                self.task.title()
            },
            record: self.record.map(|id| id.to_string()).unwrap_or_default(),
            flash: self.flash_map(),
            header_actions: if self.can_create() && self.record.is_none() {
                button("open_entry", &format!("Add {}", self.task.kind()), "")?
            } else {
                Html::EMPTY
            },
            tabs,
            toolbar,
            error: self.error.as_deref().unwrap_or(""),
            choose_task: if !show {
                render(&EmptyState::missing(
                    "Choose a learning task",
                    "Choose a task above (submitting requests needs separate access).",
                ))?
            } else {
                Html::EMPTY
            },
            currencies,
            table: table_html,
            entry: self.entry_dialog()?,
            confirmation,
            evaluations: if self.record.is_none() {
                self.evaluations.render(self.flash_map())?
            } else {
                Html::EMPTY
            },
        };
        view.render().map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Learning {
    fn update<'a>(&'a mut self, req: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            // Refresh the visible audience and grants before decoding every event.
            self.load(req.db, req.scope).await?;
            match req.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    self.list = ListState::parse(query, spec()?).map_err(|_| Error::Internal)?;
                    self.evaluations =
                        crate::web_evaluation::Reviews::new(EvaluationKind::Evaluation, query)?;
                    self.modal = false;
                    self.pending = None;
                    self.prior_id = None;
                }
                LiveInput::Event(payload) => {
                    self.event(req.db, req.scope, req.credential, payload)
                        .await?
                }
            }
            self.load(req.db, req.scope).await?;
            let mut query = self.list.to_params();
            query.extend(self.evaluations.list.to_params());
            Ok(LiveBody {
                html: self.render()?,
                query,
                rows: self.records.len(),
                ..LiveBody::default()
            })
        })
    }
}
// Governance stores inserted_at as a UTC timestamp without a zone marker
// (003-learning-governance.sql). Attach that declared zone before DisplayPolicy.
fn learning_instant(value: &str) -> std::result::Result<jiff::Timestamp, jiff::Error> {
    value.parse().or_else(|_| format!("{value}Z").parse())
}
fn posted(payload: &Value, name: &str) -> String {
    payload
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}
fn render(template: &impl Template) -> DbResult<Html> {
    Html::render(template).map_err(|_| Error::Internal)
}
fn join(parts: impl IntoIterator<Item = Html>) -> Html {
    parts.into_iter().collect()
}
fn button(event: &str, label: &str, value: &str) -> DbResult<Html> {
    render(&Button {
        event,
        button_type: "button",
        name: "value",
        value,
        body: Html::text(label),
        ..Button::default()
    })
}
fn submit(label: &str) -> DbResult<Html> {
    render(&Button {
        button_type: "submit",
        variant: ButtonVariant::Primary,
        body: Html::text(label),
        ..Button::default()
    })
}
#[derive(Template)]
#[template(path = "learning.html")]
struct LearningView<'a> {
    title: &'a str,
    record: String,
    flash: FlashMap<'a>,
    header_actions: Html,
    tabs: Html,
    toolbar: Html,
    error: &'a str,
    choose_task: Html,
    currencies: Html,
    table: Html,
    entry: Html,
    confirmation: Html,
    evaluations: Html,
}
#[derive(Template)]
#[template(path = "learning_fields.html")]
struct FieldsView<'a> {
    id: &'a str,
    event: &'a str,
    fields: Vec<Field>,
    actions: Html,
}
#[derive(Template)]
#[template(path = "learning_entry.html")]
struct EntryView<'a> {
    event: &'static str,
    fields: Vec<Field>,
    items: Vec<(String, Vec<Field>)>,
    summary: &'a ErrorSummary,
    is_plan: bool,
    add_item: Html,
    actions: Html,
}
#[derive(Template)]
#[template(path = "learning_record.html")]
struct RecordView<'a> {
    heading: &'a str,
    lines: Vec<String>,
    extra: Html,
}

#[derive(Template)]
#[template(
    source = "{% import \"lists.html\" as lists %}{% call lists::record_link(workspace=workspace,kind=\"people/training\",record_id=id,href=href) %}{{ body }}{% endcall %}",
    ext = "html"
)]
struct RequestLink {
    workspace: bool,
    id: String,
    href: String,
    body: Html,
}

fn request_status(status: &str) -> &str {
    match status {
        "draft" => "Draft",
        "pending_hod" => "Awaiting recommendation",
        "pending_hr" => "Awaiting review",
        "pending_approval" => "Awaiting approval",
        "approved" => "Approved",
        "rejected" => "Rejected",
        "cancelled" => "Cancelled",
        other => other,
    }
}
