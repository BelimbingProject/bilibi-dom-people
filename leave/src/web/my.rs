//! Bilimbi `Leave.Web.MyLive`: current account's balances, requests and ledger.
use super::{
    action, dates, quantity, refusal, render, render_date, row, status_badge, text, type_name,
    unit, Core, Flash, Table,
};
use crate::{LeaveError, Request, SelfSummary, REQUESTS_APPROVE, SELF_VIEW};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ConfirmDialog, EmptyState, FlashMap, FlexRow, Html,
};
use jiff::civil::Date;
use serde_json::Value;
use std::sync::Arc;

fn no_permission() -> String {
    bilibi_ui::forbidden("use leave self-service")
}
const INVALID: &str = "Check the leave type, dates and duration.";

#[derive(Template)]
#[template(path = "my.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    subtitle: String,
    form_title: &'a str,
    approvers_note: String,
    available: bool,
    has_types: bool,
    state: Html,
    balances: Html,
    booking: Html,
    requests: Html,
    history: Html,
    confirm: Html,
}
pub(super) struct My {
    pub(super) workspace: bool,
    core: Arc<Core>,
    summary: Option<SelfSummary>,
    company_id: Option<i64>,
    requires_approval: bool,
    can_approve: bool,
    approvers: Vec<String>,
    requests: Vec<Request>,
    user: i64,
    today: Option<Date>,
    draft: super::booking::Draft,
    pending: Option<(i64, i64)>,
    balances_table: Table,
    requests_table: Table,
    history_table: Table,
    flash: Flash,
}
impl My {
    pub(super) fn new(core: Arc<Core>) -> Result<Self> {
        Ok(Self {
            core,
            workspace: false,
            summary: None,
            company_id: None,
            requires_approval: false,
            can_approve: false,
            approvers: vec![],
            requests: vec![],
            user: 0,
            today: None,
            draft: Default::default(),
            pending: None,
            flash: Flash::default(),
            balances_table: Table::new(
                "my-leave-balances",
                "balances_grid",
                &[
                    ("type", "Leave type"),
                    ("available", "Available"),
                    ("pending", "Pending"),
                    ("taken", "Taken"),
                    ("balance", "Balance"),
                    ("entitlement", "Entitlement"),
                    ("carried", "Carried in"),
                    ("opening", "Opening"),
                    ("adjustment", "Adjustments"),
                    ("unit", "Unit"),
                ],
            )?,
            requests_table: Table::new(
                "my-leave-requests",
                "requests_grid",
                &[
                    ("dates", "Dates"),
                    ("type", "Leave type"),
                    ("quantity", "Quantity"),
                    ("status", "Status"),
                    ("note", "Decision note"),
                ],
            )?,
            history_table: Table::new(
                "my-leave-history",
                "history_grid",
                &[
                    ("date", "Date"),
                    ("type", "Leave type"),
                    ("entry", "Entry"),
                    ("quantity", "Quantity"),
                    ("note", "Note"),
                ],
            )?,
        })
    }
    fn company(scope: &Scope) -> Option<i64> {
        scope.current_company().map(|id| id.get())
    }
    pub(super) async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        rows_changed: bool,
    ) -> Result<()> {
        self.company_id = Self::company(scope);
        self.user = scope.user();
        self.requires_approval = false;
        self.can_approve = false;
        self.approvers.clear();
        if let Some(company) = self.company_id {
            self.requires_approval = self
                .core
                .leave
                .requires_approval(db, scope, company)
                .await
                .unwrap_or(false);
            let client = db.get().await?;
            self.can_approve =
                authorization::allowed(&**client, scope, company, REQUESTS_APPROVE).await;
            if self.requires_approval && !self.can_approve {
                let own = self
                    .core
                    .leave
                    .workforce
                    .linked_employee(&**client, scope, company)
                    .await
                    .ok()
                    .flatten();
                self.approvers = self
                    .core
                    .leave
                    .workforce
                    .approvers(
                        &**client,
                        scope,
                        company,
                        REQUESTS_APPROVE,
                        Some(scope.user()),
                        own,
                    )
                    .await
                    .unwrap_or_default();
            }
        }
        // No employee id is cached: every event re-resolves the account link.
        let result = async {
            let company = Self::company(scope).ok_or(LeaveError::NotLinked)?;
            let leave = &self.core.leave;
            Ok::<_, LeaveError>((
                leave
                    .self_summary(db, scope, company, self.draft.start())
                    .await?,
                leave.self_requests(db, scope, company).await?,
                leave.today(db, scope, company).await?,
            ))
        }
        .await;
        match result {
            Ok((summary, requests, today)) => {
                if rows_changed {
                    self.balances_table
                        .load(&summary.balances, |r| r.leave_type.id.to_string());
                    self.requests_table.load(&requests, |r| r.id.to_string());
                    self.history_table
                        .load(&summary.entries, |r| r.id.to_string());
                }
                if let Some(company) = self.company_id {
                    self.draft
                        .preview(&self.core.leave, db, scope, company, &summary.balances)
                        .await?;
                }
                self.summary = Some(summary);
                self.requests = requests;
                self.today = Some(today);
            }
            Err(error) => {
                refusal(error)?;
                self.summary = None;
                self.requests.clear();
                self.today = None;
                self.pending = None;
                self.draft = Default::default();
            }
        }
        Ok(())
    }
    async fn authorized(&mut self, db: &Db, scope: &Scope) -> Result<Option<i64>> {
        let Some(company) = Self::company(scope) else {
            self.flash
                .error("Your account is not linked to a working employee in this company.");
            return Ok(None);
        };
        let client = db.get().await?;
        match authorization::authorize(&**client, scope, company, SELF_VIEW).await {
            Ok(_) => Ok(Some(company)),
            Err(error) => {
                refusal(error.into())?;
                self.pending = None;
                self.flash.error(&no_permission());
                Ok(None)
            }
        }
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        let kind = text(payload, "type");
        match kind.as_str() {
            "clear-flash" => self.flash.clear(payload),
            "balances_grid" => self.balances_table.event(payload)?,
            "requests_grid" => self.requests_table.event(payload)?,
            "history_grid" => self.history_table.event(payload)?,
            "dismiss_cancel" => self.pending = None,
            "preview_request" => {
                self.draft.read(payload);
                return Ok(true);
            }
            "submit_request" | "cancel_request" | "confirm_cancel" => {
                let Some(company) = self.authorized(db, scope).await? else {
                    return Ok(true);
                };
                match kind.as_str() {
                    "submit_request" => {
                        self.draft.read(payload);
                        let types = self.core.leave.list_types(db, scope, company).await;
                        let result =
                            match types.and_then(|types| self.draft.payload(company, &types)) {
                                Ok(input) => {
                                    self.core
                                        .write(
                                            db,
                                            scope,
                                            credential,
                                            "submit_request",
                                            "people.leave.request.submit",
                                            input,
                                        )
                                        .await
                                }
                                Err(error) => Err(error),
                            };
                        match result {
                            Ok(saved) => {
                                self.draft = Default::default();
                                if saved["status"] == "booked"
                                    || saved["result"]["status"] == "booked"
                                {
                                    self.flash.success("Leave booked.");
                                } else {
                                    self.flash.success("Leave request submitted.");
                                }
                            }
                            Err(error) => self.flash.error(&self_refusal(&refusal(error)?)),
                        }
                    }
                    "cancel_request" => {
                        let id = params::positive_id(payload.get("id").and_then(Value::as_str));
                        // Re-read own records before opening a confirmation.
                        self.load(db, scope, false).await?;
                        if let Some(r) = self
                            .requests
                            .iter()
                            .find(|r| Some(r.id) == id && cancellable(r, self.today, self.user))
                        {
                            self.pending = Some((company, r.id));
                        } else {
                            self.flash.error("That request can no longer be cancelled.");
                        }
                    }
                    _ => {
                        if let Some((selected_company, id)) = self.pending.take() {
                            if selected_company != company {
                                self.flash.error("That request can no longer be cancelled.");
                                return Ok(true);
                            }
                            match self
                                .core
                                .write(
                                    db,
                                    scope,
                                    credential,
                                    "confirm_cancel",
                                    "people.leave.request.cancel",
                                    serde_json::json!({"company_id":company,"request_id":id}),
                                )
                                .await
                            {
                                Ok(_) => self.flash.success("Leave cancelled."),
                                Err(error) => {
                                    let error = refusal(error)?;
                                    self.flash.error(&match error {
                                        LeaveError::Unauthorized
                                        | LeaveError::NotLinked
                                        | LeaveError::YearClosed
                                        | LeaveError::CompanyArchived => self_refusal(&error),
                                        _ => "That request can no longer be cancelled.".into(),
                                    });
                                }
                            }
                        }
                    }
                }
                return Ok(true);
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }
    pub(super) fn render(&self) -> Result<String> {
        let note = if self.company_id.is_some() && self.requires_approval && !self.can_approve {
            authorization::approver_sentence(&self.approvers, "leave requests")
        } else {
            String::new()
        };
        let (form_title, button_label) = if self.requires_approval {
            ("Request leave", "Submit request")
        } else {
            ("Book leave", "Book leave")
        };
        let mut view = View {
            flash: self.flash.map(),
            subtitle: String::new(),
            form_title,
            approvers_note: String::new(),
            available: self.summary.is_some(),
            has_types: false,
            state: Html::EMPTY,
            balances: Html::EMPTY,
            booking: Html::EMPTY,
            requests: Html::EMPTY,
            history: Html::EMPTY,
            confirm: Html::EMPTY,
        };
        if let Some(summary) = &self.summary {
            view.has_types = !summary.balances.is_empty();
            let year_span = format!(
                "Leave year {} to {}",
                render_date(summary.starts_on),
                render_date(summary.ends_on)
            );
            if view.has_types {
                view.subtitle = year_span;
                view.approvers_note = note;
            } else if note.is_empty() {
                view.subtitle = year_span;
            } else {
                view.subtitle = format!("{year_span} · {note}");
            }
            let types: Vec<_> = summary
                .balances
                .iter()
                .map(|b| b.leave_type.clone())
                .collect();
            let rows = summary
                .balances
                .iter()
                .map(|b| {
                    row("leave-balance", b.leave_type.id)
                        .slot("type", Html::text(&b.leave_type.name))
                        .slot("unit", Html::text(unit(&b.leave_type.unit)))
                        .slot("entitlement", Html::text(&quantity(b.entitlement)))
                        .slot("carried", Html::text(&quantity(b.carried_forward)))
                        .slot("opening", Html::text(&quantity(b.opening)))
                        .slot("adjustment", Html::text(&quantity(b.adjustment)))
                        .slot("taken", Html::text(&quantity(b.taken)))
                        .slot(
                            "balance",
                            if b.leave_type.balance_required {
                                Html::text(&quantity(b.balance))
                            } else {
                                Html::text("—")
                            },
                        )
                        .slot("pending", Html::text(&quantity(b.pending)))
                        .slot(
                            "available",
                            if b.leave_type.balance_required {
                                Html::text(&quantity(b.available))
                            } else {
                                Html::text("No limit")
                            },
                        )
                })
                .collect();
            view.balances = if view.has_types {
                self.balances_table.render(
                    "Leave balances",
                    rows,
                    EmptyState::missing(
                        "No leave types are set up yet.",
                        "Ask your administrator to add a leave type.",
                    )
                    .id("my-leave-no-types"),
                )?
            } else {
                render(
                    &EmptyState::missing(
                        "No leave types are set up yet.",
                        "Ask your administrator to add a leave type.",
                    )
                    .id("my-leave-no-types"),
                )?
            };
            view.booking = self.draft.render(&types, None, button_label)?;
            let mut rows = vec![];
            for r in &self.requests {
                let mut flex = row("leave-request", r.id)
                    .slot(
                        "dates",
                        super::request_link(
                            self.company_id.unwrap_or(0),
                            r.id,
                            dates(r),
                            self.workspace,
                        )?,
                    )
                    .slot("type", Html::text(type_name(&types, r.leave_type_id)))
                    .slot(
                        "quantity",
                        Html::text(&format!("{} {}", quantity(r.quantity), unit(&r.unit))),
                    )
                    .slot("status", status_badge(&r.status)?)
                    .slot(
                        "note",
                        Html::text(r.decision_note.as_deref().unwrap_or_default()),
                    );
                if cancellable(r, self.today, self.user) {
                    flex.actions = action("cancel_request", "id", &r.id.to_string(), "Cancel")?;
                }
                rows.push(flex);
            }
            view.requests = self.requests_table.render(
                "My requests",
                rows,
                EmptyState::missing("You have not booked any leave yet.", "")
                    .id("my-leave-no-requests"),
            )?;
            let rows = summary
                .entries
                .iter()
                .map(|e| {
                    FlexRow::new(e.id.to_string())
                        .slot("date", Html::text(&render_date(e.occurred_on)))
                        .slot("type", Html::text(type_name(&types, e.leave_type_id)))
                        .slot(
                            "entry",
                            Html::text(
                                if e.source == "request" && e.entry_key.starts_with("calendar:") {
                                    "Calendar credit"
                                } else {
                                    entry_label(&e.entry_type)
                                },
                            ),
                        )
                        .slot(
                            "quantity",
                            Html::text(&format!("{} {}", quantity(e.quantity), unit(&e.unit))),
                        )
                        .slot("note", Html::text(e.note.as_deref().unwrap_or_default()))
                })
                .collect();
            view.history = self.history_table.render(
                "Balance history",
                rows,
                EmptyState::missing("No entries yet for this leave year.", "")
                    .id("my-leave-no-entries"),
            )?;
            if let Some((_, id)) = self.pending {
                if let Some(r) = self.requests.iter().find(|r| r.id == id) {
                    view.confirm = render(&ConfirmDialog {
                        id: "leave-cancel-confirm",
                        consequence: "Cancel this leave?",
                        detail: &format!(
                            "{} · {} · {} {}",
                            type_name(&types, r.leave_type_id),
                            dates(r),
                            quantity(r.quantity),
                            unit(&r.unit)
                        ),
                        confirm: "Cancel leave",
                        working: "Cancelling…",
                        confirm_event: "confirm_cancel",
                        cancel_event: "dismiss_cancel",
                    })?;
                }
            }
        } else {
            view.subtitle = note;
            view.state = render(
                &EmptyState::missing(
                    "Leave is unavailable for this account.",
                    "Ask your administrator to link your account to your employee record.",
                )
                .id("my-leave-unavailable"),
            )?;
        }
        view.render().map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for My {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let changed = match request.input {
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
                _ => true,
            };
            self.load(request.db, request.scope, changed).await?;
            Ok(LiveBody {
                html: self.render()?,
                rows: self.requests.len(),
                ..LiveBody::default()
            })
        })
    }
}
fn cancellable(r: &Request, today: Option<Date>, user: i64) -> bool {
    today.is_some_and(|today| r.cancellable(today, user))
}
fn entry_label(kind: &str) -> &str {
    match kind {
        "entitlement" => "Entitlement",
        "opening" => "Opening",
        "adjustment" => "Adjustment",
        "taken" => "Taken",
        "cancelled" => "Cancelled",
        "carried_forward" => "Carried forward",
        "expired" => "Expired",
        other => other,
    }
}
pub(super) fn self_refusal(error: &LeaveError) -> String {
    match error {
        LeaveError::Unauthorized => no_permission(),
        LeaveError::NotLinked => {
            "Your account is not linked to a working employee in this company.".into()
        }
        LeaveError::InsufficientBalance => {
            "Choose fewer days or ask your manager to check your balance.".into()
        }
        LeaveError::OverlappingRequest => error.to_string(),
        LeaveError::NoWorkingDays => "Choose dates that include a working day.".into(),
        LeaveError::SpansLeaveYears => "Book each leave year separately.".into(),
        LeaveError::TooFarBack => "The start date is further back than requests may start.".into(),
        LeaveError::YearClosed => "That leave year has been carried forward and is closed.".into(),
        LeaveError::CompanyArchived => "This company is archived and read-only".into(),
        LeaveError::RequestKeyConflict => "Another request already uses that key.".into(),
        _ => INVALID.into(),
    }
}
