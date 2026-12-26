//! Bilimbi `Leave.Web.MyLive`: current account's balances, requests and ledger.
use super::{
    action, dates, quantity, refusal, render, render_date, row, status_badge, submit, text,
    type_name, unit, Core, Flash, Table,
};
use crate::{LeaveError, NewRequest, Request, SelfSummary, REQUESTS_APPROVE, SELF_VIEW};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    choices,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ConfirmDialog, EmptyState, Field, FlashMap, FlexRow, Html, InputKind,
};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

fn no_permission() -> String {
    bilibi_ui::forbidden("use leave self-service")
}
const INVALID: &str = "Choose an active leave type and valid dates; half days and hours cover a single date, and hours apply only to hour-based types.";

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
    fields: Vec<Field>,
    actions: Html,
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
    form: HashMap<String, String>,
    request_key: String,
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
            form: HashMap::new(),
            request_key: uuid::Uuid::new_v4().to_string(),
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
                leave.self_summary(db, scope, company, None).await?,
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
                self.form.clear();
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
            "submit_request" | "cancel_request" | "confirm_cancel" => {
                let Some(company) = self.authorized(db, scope).await? else {
                    return Ok(true);
                };
                match kind.as_str() {
                    "submit_request" => {
                        self.form = [
                            "leave_type_id",
                            "starts_on",
                            "ends_on",
                            "day_part",
                            "hours",
                            "reason",
                        ]
                        .iter()
                        .map(|key| ((*key).into(), text(payload, &format!("request[{key}]"))))
                        .collect();
                        let result = match self.input() {
                            Ok(input) => {
                                self.core
                                    .write(
                                        db,
                                        scope,
                                        credential,
                                        "submit_request",
                                        "people.leave.request.submit",
                                        serde_json::json!({
                                            "company_id": company,
                                            "leave_type_id": input.leave_type_id,
                                            "starts_on": input.starts_on.to_string(),
                                            "ends_on": input.ends_on.to_string(),
                                            "day_part": input.day_part,
                                            "hours": input.hours.map(|h| h.to_string()).unwrap_or_default(),
                                            "reason": input.reason.unwrap_or_default(),
                                            "request_key": input.request_key,
                                        }),
                                    )
                                    .await
                            }
                            Err(error) => Err(error),
                        };
                        match result {
                            Ok(saved) => {
                                self.form.clear();
                                self.request_key = uuid::Uuid::new_v4().to_string();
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
    fn input(&self) -> crate::Result<NewRequest> {
        let value = |key| {
            self.form
                .get(key)
                .map(String::as_str)
                .unwrap_or_default()
                .trim()
        };
        let id =
            params::positive_id(Some(value("leave_type_id"))).ok_or(LeaveError::InvalidRequest)?;
        let start = value("starts_on")
            .parse::<Date>()
            .map_err(|_| LeaveError::InvalidRequest)?;
        let mut input = NewRequest::new(id, start, &self.request_key);
        if !value("ends_on").is_empty() {
            input.ends_on = value("ends_on")
                .parse()
                .map_err(|_| LeaveError::InvalidRequest)?;
        }
        let part = value("day_part");
        if !part.is_empty() {
            input.day_part = part.to_owned();
        }
        if !value("hours").is_empty() {
            input.hours = Some(
                value("hours")
                    .parse::<Decimal>()
                    .map_err(|_| LeaveError::InvalidRequest)?,
            );
        }
        if !value("reason").is_empty() {
            input.reason = Some(value("reason").into());
        }
        Ok(input)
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
            fields: vec![],
            actions: submit(button_label)?,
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
                        .slot("balance", Html::text(&quantity(b.balance)))
                        .slot("pending", Html::text(&quantity(b.pending)))
                        .slot("available", Html::text(&quantity(b.available)))
                })
                .collect();
            view.balances = if view.has_types {
                self.balances_table.render(
                    "Leave balances",
                    rows,
                    EmptyState::missing(
                        "No leave types are set up yet.",
                        "Balances appear after leave types are set up. Ask your administrator.",
                    )
                    .id("my-leave-no-types"),
                )?
            } else {
                render(
                    &EmptyState::missing(
                        "No leave types are set up yet.",
                        "Balances appear after leave types are set up. Ask your administrator.",
                    )
                    .id("my-leave-no-types"),
                )?
            };
            view.fields = self.fields(&types);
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
                        .slot("entry", Html::text(entry_label(&e.entry_type)))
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
                EmptyState::missing(
                    "No entitlements or adjustments have been recorded for this leave year.",
                    "",
                )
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
    fn fields(&self, types: &[crate::LeaveType]) -> Vec<Field> {
        let active: Vec<_> = types.iter().filter(|t| t.status == "active").collect();
        let options: Vec<_> = active
            .iter()
            .map(|t| (format!("{} ({})", t.name, unit(&t.unit)), t.id.to_string()))
            .collect();
        if options.is_empty() {
            return vec![];
        }
        let has_hourly = active.iter().any(|t| t.unit == "hour");
        let field = |key, label| {
            Field::in_form("request", key)
                .label(label)
                .wrapper_class("mb-0")
                .value(self.form.get(key).cloned().unwrap_or_default())
        };
        let mut parts = vec![
            ("Full days", "full"),
            ("Morning (half day)", "am"),
            ("Afternoon (half day)", "pm"),
        ];
        if has_hourly {
            parts.push(("Hours (hour-based types)", "hours"));
        }
        let mut fields = vec![
            field("leave_type_id", "Leave type")
                .kind(InputKind::Select)
                .required()
                .options(choices(&options)),
            field("starts_on", "From").kind(InputKind::Date).required(),
            field("ends_on", "To").kind(InputKind::Date),
            field("day_part", "Duration")
                .kind(InputKind::Select)
                .required()
                .options(choices(&parts)),
        ];
        if has_hourly {
            fields.push(
                field("hours", "Hours")
                    .attr("inputmode", "decimal")
                    .placeholder("Example: 4"),
            );
        }
        fields.push(field("reason", "Reason").attr("maxlength", "500"));
        fields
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
fn self_refusal(error: &LeaveError) -> String {
    match error {
        LeaveError::Unauthorized => no_permission(),
        LeaveError::NotLinked => {
            "Your account is not linked to a working employee in this company.".into()
        }
        LeaveError::InsufficientBalance => {
            "The available balance does not cover this request.".into()
        }
        LeaveError::OverlappingRequest => error.to_string(),
        LeaveError::NoWorkingDays => "The chosen dates contain no working days.".into(),
        LeaveError::SpansLeaveYears => "A request must fall within one leave year.".into(),
        LeaveError::TooFarBack => "The start date is further back than requests may start.".into(),
        LeaveError::YearClosed => "That leave year has been carried forward and is closed.".into(),
        LeaveError::CompanyArchived => "This company is archived and read-only".into(),
        LeaveError::RequestKeyConflict => "Another request already uses that key.".into(),
        _ => INVALID.into(),
    }
}
