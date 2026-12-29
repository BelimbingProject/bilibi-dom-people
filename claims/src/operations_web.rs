//! Bilimbi Claims.Web.OperationsLive: decisions, reimbursement and hand-off.
use crate::{
    handoff::HandoffPayment, AssignableEmployee, Claims, ClaimsError, HandoffWaiting, QueueClaim,
    APPROVE, REIMBURSE,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, BuiltinColumn, Button, Choice, EmptyState, Filter, FilterToolbar, FlashMap, FlexRow,
    FlexTable, Html, ListColumns, ListSpec, ListState, StatusKind, TableEmpty, ToolbarControl,
    NO_FLASH,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

pub(crate) const SERVICE: &str = "people/claims.pages";
const PATH: &str = "/people/claims";
#[path = "operations_web/decisions.rs"]
mod decisions;
use decisions::{
    selection_refusal, status_badge, status_label, Action, Pending, Selection, Subject,
};

const FORBIDDEN_ACTION: &str = "do that for this company";
struct Core {
    claims: Arc<Claims>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
}
pub(crate) struct Pages(Arc<Core>);
impl Pages {
    pub(crate) fn new(
        claims: Arc<Claims>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
    ) -> Self {
        Self(Arc::new(Core { claims, contracts }))
    }
}
impl Page<Scope, Error> for Pages {
    fn title(&self, _: &str) -> Option<&'static str> {
        Some("Claims")
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut query = request.query.clone();
            query.remove("id");
            query.extend(request.path.clone());
            let mut state = Operations::new(self.0.clone(), &query)?;
            state.workspace = request.framed;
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
            Ok(Some(Box::new({
                let mut query = request.query.clone();
                query.remove("id");
                query.extend(request.path.clone());
                let mut state = Operations::new(self.0.clone(), &query)?;
                state.workspace = request.framed;
                state
            }) as Box<dyn LiveState<Scope, Error>>))
        })
    }
}
fn spec() -> Result<Arc<ListSpec>> {
    ListSpec {
        filters: BTreeMap::from([
            ("company_id".into(), Filter::string("")),
            ("status".into(), Filter::string("")),
            ("audience".into(), Filter::string("mine")),
            ("employee_id".into(), Filter::string("")),
        ]),
        // Bilimbi's queues are bounded at 500, with no pagination or search.
        page_sizes: vec![500],
        default_page_size: 500,
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .map_err(|_| Error::Internal)
}
fn columns(id: &str, fields: &[(&str, &str)]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        fields
            .iter()
            .map(|(key, label)| {
                let col = BuiltinColumn::new(key, label);
                if matches!(*key, "claimed" | "approved" | "count" | "total") {
                    col.right()
                } else {
                    col
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}
fn queue_columns(_: &str) -> Result<ListColumns> {
    columns(
        "claims-table",
        &[
            ("employee", "Employee"),
            ("claim", "Claim"),
            ("date", "Date"),
            ("claimed", "Claimed"),
            ("approved", "Approved"),
            ("status", "Status"),
            ("receipt", "Receipt"),
            ("batch", "Batch"),
            ("reason", "Reason"),
            ("paid", "Reimbursement"),
        ],
    )
}
struct Operations {
    core: Arc<Core>,
    list: ListState,
    columns: ListColumns,
    batches_columns: ListColumns,
    waiting_columns: ListColumns,
    companies: Vec<CompanySummary>,
    company: Option<CompanySummary>,
    requires_approval: bool,
    impersonating: bool,
    can_handoff: bool,
    can_vote: bool,
    can_reimburse: bool,
    can_review: bool,
    can_view_workflow: bool,
    can_open_rules: bool,
    actor_id: i64,
    linked_employee: Option<i64>,
    payment_employee: Option<i64>,
    submission: crate::submission::Submission,
    record: Option<i64>,
    workspace: bool,

    rows: Vec<QueueClaim>,
    employees: Vec<AssignableEmployee>,
    batches: Vec<HandoffPayment>,
    waiting: Vec<HandoffWaiting>,
    selection: Option<Selection>,
    pending: Option<Pending>,
    values: HashMap<String, String>,
    flash: Option<(StatusKind, String)>,
    display: bilibi_datetime::DisplayContext,
}
impl Operations {
    fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        if query.contains_key("id")
            && params::positive_id(query.get("id").map(String::as_str)).is_none()
        {
            return Err(Error::NotFound);
        }
        let mut state = Self {
            submission: crate::submission::Submission::new(
                core.claims.clone(),
                core.contracts.clone(),
                query,
            )?,
            core,
            can_review: false,
            actor_id: 0,
            linked_employee: None,
            payment_employee: None,
            record: params::positive_id(query.get("id").map(String::as_str)),
            workspace: false,
            list: ListState::parse(query, spec()?).map_err(|_| Error::Internal)?,
            columns: queue_columns("submitted")?,
            batches_columns: columns(
                "claim-batches-list",
                &[
                    ("batch", "Batch"),
                    ("count", "Unpaid claims"),
                    ("total", "Amount due"),
                    ("created", "Created"),
                ],
            )?,
            waiting_columns: columns(
                "claim-handoff-waiting",
                &[
                    ("currency", "Currency"),
                    ("count", "Approved claims"),
                    ("total", "Total not handed off"),
                ],
            )?,
            companies: vec![],
            company: None,
            requires_approval: false,
            impersonating: false,
            can_handoff: false,
            can_vote: false,
            can_reimburse: false,
            can_view_workflow: false,
            can_open_rules: false,
            rows: vec![],
            employees: vec![],
            batches: vec![],
            waiting: vec![],
            selection: None,
            pending: None,
            values: HashMap::new(),
            flash: None,
            display: bilibi_datetime::DisplayContext::anonymous(),
        };
        state.normalize();
        state.columns = queue_columns(state.tab())?;
        Ok(state)
    }
    fn tab(&self) -> &str {
        &self.list.filters["status"]
    }
    fn normalize(&mut self) {
        if !self.tab().is_empty() && !crate::REQUEST_STATUSES.contains(&self.tab()) {
            self.list.filters.insert("status".into(), String::new());
        }
        self.list.page = 1;
    }
    fn clear(&mut self) {
        self.selection = None;
        self.pending = None;
        self.values.clear();
    }
    pub(super) fn message(&mut self, kind: StatusKind, message: &str) {
        self.flash = Some((kind, message.into()));
    }
    fn flash(&self) -> FlashMap<'_> {
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = text,
                _ => flash.error = text,
            }
        }
        flash
    }
    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.actor_id = scope.user();
        self.impersonating = scope.impersonator().is_some();
        self.linked_employee = None;
        self.payment_employee = None;
        let current = scope.current_company().map(|id| id.get());
        {
            let client = db.get().await?;
            self.companies.clear();
            for capability in [crate::SUBMIT, APPROVE, REIMBURSE] {
                match authorization::company_choices(&**client, scope, capability, current).await {
                    Ok(rows) => {
                        for c in rows {
                            if !self.companies.iter().any(|r| r.id == c.id) {
                                self.companies.push(c);
                            }
                        }
                    }
                    Err(bilibi_people_workforce::WorkforceError::Failed(e)) => return Err(e),
                    Err(_) => {}
                }
            }
            self.company = self
                .companies
                .iter()
                .find(|c| Some(c.id) == current)
                .cloned();
            if let Some(c) = &self.company {
                self.can_review = authorization::allowed(&**client, scope, c.id, APPROVE).await;
                self.can_handoff = authorization::allowed(&**client, scope, c.id, REIMBURSE).await;
                self.can_reimburse = scope.impersonator().is_none() && self.can_handoff;
                if !c.archived && (self.can_review || self.can_reimburse) {
                    self.linked_employee = self
                        .core
                        .claims
                        .workforce
                        .linked_employee(&**client, scope, c.id)
                        .await
                        .map_err(|error| match error {
                            bilibi_people_workforce::WorkforceError::Failed(error) => error,
                            _ => Error::Internal,
                        })?;
                }
                if self.can_reimburse && self.linked_employee.is_some() {
                    self.payment_employee = self
                        .core
                        .claims
                        .workforce
                        .self_employee(&**client, scope, c.id)
                        .await
                        .ok()
                        .map(|employee| employee.employee_id);
                }
                self.can_view_workflow =
                    authorization::allowed(&**client, scope, c.id, "workflow.approvals.view").await;
                self.can_open_rules = self.can_view_workflow
                    && authorization::allowed(&**client, scope, c.id, crate::APPROVAL_MANAGE).await;
                self.display =
                    bilibi_datetime::DisplayPolicy::new(self.core.claims.settings.clone())
                        .display(
                            &**client,
                            scope,
                            Some(
                                bilibi_party_ids::OrganisationId::new(c.id)
                                    .map_err(|_| Error::Invalid)?,
                            ),
                            "en",
                        )
                        .await?;
            } else {
                self.can_review = false;
                self.can_handoff = false;
                self.can_reimburse = false;
                self.can_view_workflow = false;
                self.can_open_rules = false;
            }
        }
        self.requires_approval = if let Some(c) = &self.company {
            self.core
                .claims
                .requires_approval(db, scope, c.id)
                .await
                .unwrap_or(true)
        } else {
            false
        };
        self.submission
            .load(db, scope, self.requires_approval)
            .await?;
        self.can_vote = false;
        self.rows.clear();
        self.employees.clear();
        self.batches.clear();
        self.waiting.clear();
        if let Some(c) = &self.company {
            let company = c.id;
            self.list
                .filters
                .insert("company_id".into(), company.to_string());
            let mut team = self.list.filters["audience"] == "team" && self.can_review;
            if !self.submission.available() && self.can_review {
                team = true;
            }
            self.list
                .filters
                .insert("audience".into(), if team { "team" } else { "mine" }.into());
            if !team {
                self.list
                    .filters
                    .insert("employee_id".into(), String::new());
            }
            if self.payment_only() {
                self.list.filters.insert("status".into(), String::new());
            }
            let loaded = if self.payment_only() {
                self.core
                    .claims
                    .own_payments(db, scope, company)
                    .await
                    .map(|mut rows| {
                        rows.retain(|r| self.tab().is_empty() || self.tab() == r.request.status);
                        rows
                    })
            } else {
                self.core
                    .claims
                    .requests(
                        db,
                        scope,
                        company,
                        if self.record.is_some() {
                            self.can_review
                        } else {
                            team
                        },
                        self.tab(),
                        params::positive_id(
                            self.list.filters.get("employee_id").map(String::as_str),
                        ),
                        self.record,
                    )
                    .await
            };
            match loaded {
                Ok(rows) => self.rows = rows,
                Err(ClaimsError::Failed(e)) => return Err(e),
                Err(e) => self.refused(e),
            }
            if self.record.is_some() {
                if let Some(id) = self
                    .rows
                    .first()
                    .filter(|r| r.request.approval_pending && self.can_decide(r))
                    .and_then(|r| r.request.approval_request)
                {
                    self.can_vote = self
                        .core
                        .claims
                        .approval_vote_target(db, scope, id)
                        .await
                        .is_some();
                }
            }
            if team && self.record.is_none() {
                match self
                    .core
                    .claims
                    .request_employees(db, scope, company, self.tab())
                    .await
                {
                    Ok(rows) => self.employees = rows,
                    Err(ClaimsError::Failed(e)) => return Err(e),
                    Err(e) => self.refused(e),
                }
            }
            if self.can_handoff && self.record.is_none() {
                self.waiting = self
                    .core
                    .claims
                    .handoff_waiting(db, scope, company)
                    .await
                    .unwrap_or_default();
                self.batches = self
                    .core
                    .claims
                    .handoff_payments(db, scope, company)
                    .await
                    .unwrap_or_default();
            }
        }
        let selected = self
            .pending
            .as_ref()
            .map(|p| &p.selection)
            .or(self.selection.as_ref());
        if selected.is_some_and(|selection| {
            self.company.as_ref().map(|c| c.id) != Some(selection.company)
                || match &selection.subject {
                    Subject::Claim(previous) => !self.rows.iter().any(|current| {
                        current.request.id == previous.request.id
                            && current.request.status == previous.request.status
                            && match selection.action {
                                Action::Reimburse => self.can_reimburse_row(current),
                                _ => self.can_decide(current),
                            }
                    }),
                    Subject::Batch(batch) => !self.batches.iter().any(|b| b == batch),
                    Subject::Currency(currency) => {
                        !self.waiting.iter().any(|w| w.currency == *currency)
                    }
                }
                || (selection.action.capability() == APPROVE && !self.can_review)
                || (selection.action.capability() == REIMBURSE
                    && (!self.can_handoff
                        || (!self.can_reimburse
                            && !matches!(selection.subject, Subject::Currency(_)))))
        }) {
            // A settled batch may have left a payment-only queue entirely.
            let stale_batch = selected.is_some_and(|s| {
                matches!(s.subject, Subject::Batch(_))
                    && self.can_reimburse
                    && self.company.as_ref().map(|c| c.id) == Some(s.company)
            });
            self.clear();
            if stale_batch {
                self.refused(ClaimsError::BatchBalanceChanged);
            } else {
                self.message(StatusKind::Error, &bilibi_ui::forbidden(FORBIDDEN_ACTION));
            }
        }
        Ok(())
    }
    async fn permitted(
        &mut self,
        db: &Db,
        scope: &Scope,
        capability: &str,
        refusal: &str,
    ) -> Result<bool> {
        let company = self
            .pending
            .as_ref()
            .map(|p| p.selection.company)
            .or_else(|| self.selection.as_ref().map(|s| s.company))
            .or_else(|| self.company.as_ref().map(|c| c.id));
        let Some(company) = company else {
            self.clear();
            self.message(StatusKind::Error, refusal);
            return Ok(false);
        };
        let client = db.get().await?;
        let allowed = authorization::allowed(&**client, scope, company, capability).await;
        if !allowed {
            self.clear();
            self.message(StatusKind::Error, refusal);
        }
        Ok(allowed)
    }
    pub(super) fn refused(&mut self, error: ClaimsError) {
        let text: String = match error {
            ClaimsError::OwnClaim => "You cannot act on your own claim.".into(),
            ClaimsError::NotDecidable => {
                "This claim is no longer in the right state for that action.".into()
            }
            ClaimsError::NothingToHandOff => {
                "No approved claims in that currency are waiting.".into()
            }
            ClaimsError::NothingToReimburse => "No approved claims are left in this batch.".into(),
            ClaimsError::BatchBalanceChanged => error.to_string(),
            ClaimsError::NotFound => "That record is no longer available.".into(),
            ClaimsError::Unauthorized => bilibi_ui::forbidden("do that for this company's claims"),
            ClaimsError::CompanyArchived => "This company is archived and read-only".into(),
            ClaimsError::Invalid(errors) if errors.iter().any(|e| e.field == "decision_reason") => {
                "Enter a reason for this decision.".into()
            }
            ClaimsError::Invalid(errors) if errors.iter().any(|e| e.field == "approved_amount") => {
                "Enter an amount between zero and the claimed amount.".into()
            }
            ClaimsError::Invalid(_) => "Check the values entered.".into(),
            _ => "The action could not be completed.".into(),
        };
        self.message(StatusKind::Error, &text);
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let event = payload.get("type").and_then(Value::as_str).unwrap_or("");
        let action = match event {
            "approve" => Some(Action::Approve),
            "reject" => Some(Action::Reject),
            "reimburse" => Some(Action::Reimburse),
            "reimburse_batch" => Some(Action::Batch),
            _ => None,
        };
        let capability = if let Some(action) = action {
            Some(action.capability())
        } else if event == "handoff" {
            Some(REIMBURSE)
        } else if matches!(event, "review" | "confirm") {
            self.pending
                .as_ref()
                .map(|p| p.selection.action.capability())
                .or_else(|| self.selection.as_ref().map(|s| s.action.capability()))
        } else {
            None
        };
        if let Some(capability) = capability {
            if !self
                .permitted(db, scope, capability, &selection_refusal(event))
                .await?
            {
                return Ok(());
            }
        }
        match event {
            "clear-flash" => {
                self.flash = None;
                self.submission
                    .event(db, scope, credential, payload)
                    .await?;
            }
            "cancel" => self.clear(),
            "filters" => {
                self.clear();
                self.list.apply_filters(
                    &params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.normalize();
                self.columns = queue_columns(self.tab())?;
            }
            "grid" => {
                self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "batches_grid" => {
                self.batches_columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "waiting_grid" => {
                self.waiting_columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "handoff" => {
                if self.pending.is_some() {
                    return Ok(());
                }
                let value = payload.get("value").and_then(Value::as_str).unwrap_or("");
                if self.waiting.iter().any(|w| w.currency == value) {
                    if let Some(c) = &self.company {
                        self.pending = Some(Pending {
                            selection: Selection {
                                company: c.id,
                                action: Action::Batch,
                                subject: Subject::Currency(value.into()),
                                vote: None,
                            },
                            values: HashMap::new(),
                        });
                    }
                } else {
                    self.message(
                        StatusKind::Error,
                        "No approved claims in that currency are waiting.",
                    );
                }
            }
            "approve" | "reject" | "reimburse" | "reimburse_batch" => {
                if self.pending.is_some() {
                    return Ok(());
                }
                self.clear();
                let id = payload
                    .get("value")
                    .and_then(Value::as_str)
                    .and_then(|v| v.parse::<i64>().ok());
                let subject = if event == "reimburse_batch" {
                    self.batches
                        .iter()
                        .find(|b| Some(b.id) == id && b.unpaid_count > 0)
                        .cloned()
                        .map(Subject::Batch)
                } else {
                    self.rows
                        .iter()
                        .find(|r| {
                            Some(r.request.id) == id
                                && r.request.status
                                    == if event == "reimburse" {
                                        "approved"
                                    } else {
                                        "submitted"
                                    }
                        })
                        .cloned()
                        .map(|row| Subject::Claim(Box::new(row)))
                };
                if let (Some(subject), Some(c), Some(action)) =
                    (subject, self.company.as_ref().map(|c| c.id), action)
                {
                    let vote = match &subject {
                        Subject::Claim(row)
                            if matches!(action, Action::Approve | Action::Reject) =>
                        {
                            if !self.can_decide(row) {
                                self.message(StatusKind::Error, &selection_refusal(event));
                                return Ok(());
                            }
                            match row.request.approval_request {
                                Some(id) if row.request.approval_pending => {
                                    let Some(target) =
                                        self.core.claims.approval_vote_target(db, scope, id).await
                                    else {
                                        self.message(StatusKind::Error, "No approval decision is available to you for this claim.");
                                        return Ok(());
                                    };
                                    Some(target)
                                }
                                None if !row.request.approval_pending => None,
                                _ => {
                                    self.message(StatusKind::Error, &selection_refusal(event));
                                    return Ok(());
                                }
                            }
                        }
                        Subject::Claim(row) if !self.can_reimburse_row(row) => {
                            self.message(StatusKind::Error, &selection_refusal(event));
                            return Ok(());
                        }
                        _ => None,
                    };
                    self.selection = Some(Selection {
                        company: c,
                        action,
                        subject,
                        vote,
                    });
                } else {
                    self.message(StatusKind::Error, &selection_refusal(event));
                }
            }
            "review" => self.review_decision(db, scope, payload).await?,
            "confirm" => self.confirm_decision(db, scope, credential).await?,
            _ => {}
        }
        Ok(())
    }
    pub(super) fn value(&self, key: &str) -> &str {
        self.values.get(key).map_or("", String::as_str)
    }
    pub(super) fn moment(&self, id: String, value: Option<&str>) -> Result<Html> {
        let Some(instant) = value.and_then(|s| s.parse::<jiff::Timestamp>().ok()) else {
            return Ok(Html::text("—"));
        };
        let shown = self.display.render(
            instant,
            bilibi_datetime::Format::DateTime,
            bilibi_datetime::Precision::Minute,
        );
        render(&Moment {
            id,
            instant: bilibi_ui::flex_table::Instant::new(
                &shown.iso,
                &shown.text,
                &shown.company,
                &shown.utc,
                shown.mode.as_str(),
            ),
        })
    }
    fn payment_only(&self) -> bool {
        self.record.is_none()
            && self.can_handoff
            && !self.can_review
            && !self.submission.available()
    }

    fn queue(&self) -> Result<Html> {
        if self.payment_only() {
            let layout = columns(
                "claims-to-pay",
                &[("claim", "Claim"), ("approved", "Amount")],
            )?;
            let mut rows = Vec::new();
            for claim in &self.rows {
                let r = &claim.request;
                let mut row = FlexRow::new(format!("claim-row-{}", r.id))
                    .slot("claim", Html::text(&format!("Claim #{}", r.id)))
                    .slot(
                        "approved",
                        Html::text(&format!("{} {}", money(r.approved_amount), r.currency)),
                    );
                row.actions = self.claim_actions(claim)?;
                rows.push(row);
            }
            let mut table = FlexTable::new("claim-queue-table", layout.flex_columns(), rows)
                .phone_columns(&["claim", "approved"]);
            table.actions = true;
            table.event = "grid";
            table.zoom = self.columns.zoom;
            return render(&table);
        }
        let compact = self.columns.mode() == bilibi_ui::RowMode::Compact;
        let rows = self
            .rows
            .iter()
            .map(|row| {
                let r = &row.request;
                let actions = self.claim_actions(row)?;
                let mut paid =
                    self.moment(format!("claim-paid-{}", r.id), r.reimbursed_at.as_deref())?;
                if let Some(reference) = &r.payment_reference {
                    paid.push(&Html::text(&format!(" · {reference}")));
                }
                let mut item = FlexRow::new(format!("claim-row-{}", r.id))
                    .slot(
                        "employee",
                        Html::text(&format!(
                            "{} {}",
                            row.employee_name.as_deref().unwrap_or("—"),
                            row.employee_number.as_deref().unwrap_or("")
                        )),
                    )
                    .slot(
                        "claim",
                        render(&ClaimCell {
                            row,
                            compact,
                            workspace: self.workspace,
                            href: format!(
                                "{PATH}/{}?company_id={}",
                                r.id,
                                self.company.as_ref().map_or(0, |c| c.id)
                            ),
                        })?,
                    )
                    .slot("status", status_badge(&r.status)?)
                    .slot("date", render(&QueueValue(r.incurred_on.to_string()))?)
                    .slot(
                        "claimed",
                        render(&QueueValue(format!("{} {}", r.amount, r.currency)))?,
                    )
                    .slot(
                        "approved",
                        render(&QueueValue(r.approved_amount.map_or_else(
                            || "—".into(),
                            |amount| format!("{amount} {}", r.currency),
                        )))?,
                    )
                    .slot(
                        "receipt",
                        Html::text(r.receipt_number.as_deref().unwrap_or("—")),
                    )
                    .slot(
                        "batch",
                        Html::text(
                            &r.handoff_batch_id
                                .map_or_else(|| "—".into(), |id| format!("#{id}")),
                        ),
                    )
                    .slot(
                        "reason",
                        Html::text(r.decision_reason.as_deref().unwrap_or("")),
                    )
                    .slot("paid", paid);
                item.actions = actions;
                Ok(item)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new("claim-queue-table", self.columns.flex_columns(), rows)
            .phone_columns(&["claim", "status", "claimed", "approved", "employee", "date"]);
        table.event = "grid";
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.actions = true;
        table.empty = Some(TableEmpty::State(
            EmptyState::missing(
                if self.tab().is_empty() && self.list.filters["employee_id"].is_empty() {
                    "No claims yet."
                } else {
                    "No claims match these filters."
                },
                "",
            )
            .id("claim-queue-empty"),
        ));
        render(&table)
    }
    fn render(&self) -> Result<String> {
        let mut controls = Vec::new();
        if self.can_review {
            controls.push(ToolbarControl::select(
                "claims-audience",
                "audience",
                "Audience",
                &self.list.filters["audience"],
                vec![Choice::new("Mine", "mine"), Choice::new("Team", "team")],
            ));
        }
        controls.push(ToolbarControl::select(
            "claims-status",
            "status",
            "Status",
            self.tab(),
            std::iter::once(Choice::new("All statuses", ""))
                .chain(
                    crate::REQUEST_STATUSES
                        .iter()
                        .map(|s| Choice::new(status_label(s), *s)),
                )
                .collect(),
        ));
        if self.can_review && self.list.filters["audience"] == "team" {
            controls.push(ToolbarControl::select(
                "claims-employee",
                "employee_id",
                "Employee",
                &self.list.filters["employee_id"],
                std::iter::once(Choice::new("All employees", ""))
                    .chain(self.employees.iter().map(|employee| {
                        Choice::new(
                            format!("{} ({})", employee.name, employee.employee_number),
                            employee.id.to_string(),
                        )
                    }))
                    .collect(),
            ));
        }
        let header_actions = match (&self.company, self.record, self.can_open_rules) {
            (Some(c), None, true) => render(&Button {
                id: "claims-approval-rules",
                href: &format!(
                    "/workflow/approval-rules?case={}&company={}",
                    crate::approval::CASE_KEY,
                    c.id
                ),
                body: Html::text("Approval rules"),
                ..Button::default()
            })?,
            _ => Html::EMPTY,
        };
        View {
            flash: self.flash(),
            header_actions,
            available: self.company.is_some(),
            filters: if self.payment_only() {
                Html::EMPTY
            } else {
                render(&FilterToolbar::new("claims-filters", controls))?
            },
            table: if self.record.is_some() {
                self.record_view()?
            } else {
                self.queue()?
            },
            record_actions: if self.record.is_some() {
                self.record_actions()?
            } else {
                Html::EMPTY
            },
            empty: render(&EmptyState::missing(
                "No company is available for claims.",
                "",
            ))?,
            submission: if self.record.is_none() {
                self.submission.render()?
            } else {
                Html::EMPTY
            },
            waiting: if self.record.is_none() {
                self.waiting_table()?
            } else {
                Html::EMPTY
            },
            batches: if self.record.is_none() && self.can_handoff {
                self.batch_table()?
            } else {
                Html::EMPTY
            },
            truncated: self.record.is_none()
                && self.list.filters["audience"] == "team"
                && self.rows.len() >= 500,
            mine: self.list.filters["audience"] == "mine",
            detail: self.record.is_some(),
            record_id: self.record.map(|id| id.to_string()).unwrap_or_default(),
            dialog: self.dialog()?,
            confirmation: self.confirmation()?,
            withdrawal: if self.record.is_some() {
                self.submission.confirmation()?
            } else {
                Html::EMPTY
            },
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for Operations {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    self.clear();
                    self.list = ListState::parse(query, spec()?).map_err(|_| Error::Internal)?;
                    self.normalize();
                    self.columns = queue_columns(self.tab())?;
                }
                LiveInput::Event(payload) => {
                    self.load(request.db, request.scope).await?;
                    let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(
                        kind,
                        "submit_claim"
                            | "record_claim"
                            | "confirm_record"
                            | "cancel_record"
                            | "withdraw_claim"
                            | "confirm_withdraw"
                            | "cancel_withdraw"
                            | "claim_choices"
                            | "open_types_grid"
                    ) {
                        self.submission
                            .event(request.db, request.scope, request.credential, payload)
                            .await?;
                        if let Some(message) = self.submission.take_flash() {
                            self.flash = Some(message);
                        }
                    } else {
                        self.event(request.db, request.scope, request.credential, payload)
                            .await?;
                    }
                }
            }
            self.load(request.db, request.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self.list.to_params(),
                rows: self.rows.len(),
                ..LiveBody::default()
            })
        })
    }
}
fn money(value: Option<Decimal>) -> String {
    crate::money::display(value)
}
fn render(template: &impl Template) -> Result<Html> {
    Html::render(template).map_err(|_| Error::Internal)
}
fn action(event: &str, label: &str, value: &str) -> Result<Html> {
    render(&Button {
        button_type: "button",
        event,
        name: "value",
        value,
        body: Html::text(label),
        ..Button::default()
    })
}
#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap">{{ self.0 }}</span>"#,
    ext = "html"
)]
struct QueueValue(String);

#[derive(Template)]
#[template(path = "operations.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    header_actions: Html,
    available: bool,
    filters: Html,
    empty: Html,
    table: Html,
    record_actions: Html,
    submission: Html,
    waiting: Html,
    batches: Html,
    truncated: bool,
    mine: bool,
    detail: bool,
    record_id: String,
    dialog: Html,
    confirmation: Html,
    withdrawal: Html,
}
#[derive(Template)]
#[template(
    source = "{% import \"lists.html\" as lists %}{% call lists::record_link(workspace=workspace, kind=\"people/claims\", record_id=row.request.id.to_string(), href=href) %}{{ row.claim_type_name }}{% endcall %}<div> <span class=\"text-ink-muted\">{{ row.category_name }}</span></div>{% if !compact %}{% if let Some(description) = row.request.description %}<div class=\"text-xs text-ink-muted\">{{ description }}</div>{% endif %}{% if row.request.duplicate_confirmed %}<div class=\"text-xs text-warning-ink\">Submitter confirmed a similar claim.</div>{% endif %}{% endif %}",
    ext = "html"
)]
struct ClaimCell<'a> {
    row: &'a QueueClaim,
    compact: bool,
    workspace: bool,
    href: String,
}
#[derive(Template)]
#[template(
    source = "{% import \"flex_table.html\" as table %}{% call table::instant(id=id, i=instant) %}{% endcall %}",
    ext = "html"
)]
struct Moment {
    id: String,
    instant: bilibi_ui::flex_table::Instant,
}
