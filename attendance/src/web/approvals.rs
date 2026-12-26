//! Bilimbi `Attendance.Web.ApprovalsLive`: queue of pending Workflow missed-punch requests.
use super::{refusal, render, row, text, Core, Flash, Table};
use crate::{AttendanceError, PendingAdjustment, ADJUSTMENTS_APPROVE, APPROVAL_MANAGE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ActionLink, Button, Choice, EmptyState, FilterToolbar, FlashMap, Html, ToolbarControl,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

const WORKFLOW_APPROVALS_VIEW: &str = "workflow.approvals.view";

fn no_permission() -> String {
    bilibi_ui::forbidden("decide attendance requests for this company")
}

#[derive(Template)]
#[template(path = "approvals.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    filters: Html,
    state: Html,
    table: Html,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Availability {
    Current,
    Unavailable,
    Unauthorized,
}

pub(super) struct Approvals {
    core: Arc<Core>,
    company_id: Option<i64>,
    companies: Vec<CompanySummary>,
    company: Option<CompanySummary>,
    requests: Vec<PendingAdjustment>,
    availability: Availability,
    own_employee: Option<i64>,
    user: i64,
    approval_off: bool,
    can_open_rules: bool,
    table: Table,
    flash: Flash,
}

impl Approvals {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            core,
            company_id: params::positive_id(query.get("company_id").map(String::as_str)),
            companies: vec![],
            company: None,
            requests: vec![],
            availability: Availability::Unavailable,
            own_employee: None,
            user: 0,
            approval_off: false,
            can_open_rules: false,
            flash: Flash::default(),
            table: Table::new(
                "attendance-approvals",
                "approvals_grid",
                &[
                    ("employee", "Employee"),
                    ("clock", "Clock event"),
                    ("reason", "Reason"),
                ],
            )?,
        })
    }

    pub(super) async fn load(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        rows_changed: bool,
    ) -> Result<()> {
        self.user = scope.user();
        self.companies = {
            let client = db.get().await?;
            match authorization::company_choices(
                &**client,
                scope,
                ADJUSTMENTS_APPROVE,
                self.company_id,
            )
            .await
            {
                Ok(companies) => companies,
                Err(error) => {
                    refusal(error.into())?;
                    vec![]
                }
            }
        };
        if self.company_id.is_none() {
            self.company_id = scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| self.companies.iter().any(|c| c.id == *id))
                .or_else(|| self.companies.first().map(|c| c.id));
        }
        self.company = self
            .companies
            .iter()
            .find(|c| Some(c.id) == self.company_id)
            .cloned();
        self.requests.clear();
        self.own_employee = None;
        self.approval_off = false;
        self.can_open_rules = false;
        let result = match &self.company {
            Some(company) => {
                self.core
                    .attendance
                    .pending_adjustments(db, scope, company.id)
                    .await
            }
            None => Err(AttendanceError::Unauthorized),
        };
        match result {
            Ok(requests) => {
                self.availability = Availability::Current;
                if rows_changed {
                    self.table.load(&requests, |r| r.request.id.to_string());
                }
                self.requests = requests;
                if let Some(company) = &self.company {
                    {
                        let client = db.get().await?;
                        self.own_employee = self
                            .core
                            .attendance
                            .workforce
                            .linked_employee(&**client, scope, company.id)
                            .await
                            .ok()
                            .flatten();
                        self.can_open_rules =
                            authorization::allowed(&**client, scope, company.id, APPROVAL_MANAGE)
                                .await
                                && authorization::allowed(
                                    &**client,
                                    scope,
                                    company.id,
                                    WORKFLOW_APPROVALS_VIEW,
                                )
                                .await;
                    }
                    if self.requests.is_empty() {
                        self.approval_off = self
                            .core
                            .attendance
                            .requires_approval(db, scope, company.id)
                            .await
                            .is_ok_and(|on| !on);
                    }
                }
            }
            Err(error) => {
                self.availability = if matches!(refusal(error)?, AttendanceError::Unauthorized) {
                    Availability::Unauthorized
                } else {
                    Availability::Unavailable
                };
            }
        }
        Ok(())
    }

    async fn authorized(&mut self, db: &Db, scope: &Scope) -> Result<Option<i64>> {
        let Some(company) = self.company_id else {
            self.flash.error(&no_permission());
            return Ok(None);
        };
        let client = db.get().await?;
        match authorization::authorize_company(&**client, scope, company, ADJUSTMENTS_APPROVE).await
        {
            Ok(c) if !c.archived => Ok(Some(company)),
            Ok(_) => {
                self.flash.error("This company is archived and read-only");
                Ok(None)
            }
            Err(error) => {
                refusal(error.into())?;
                self.flash.error(&no_permission());
                Ok(None)
            }
        }
    }

    async fn apply_company_choice(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        chosen: Option<i64>,
    ) -> Result<()> {
        self.load(db, scope, false).await?;
        if self.companies.iter().any(|c| Some(c.id) == chosen) {
            self.company_id = chosen;
        } else if self.companies.is_empty() {
            self.flash.error(&no_permission());
        }
        Ok(())
    }

    async fn event(&mut self, db: &mut Db, scope: &Scope, payload: &Value) -> Result<bool> {
        match text(payload, "type").as_str() {
            "clear-flash" => self.flash.clear(payload),
            "approvals_grid" => self.table.event(payload)?,
            "select_company" => {
                let chosen = params::positive_id(payload.get("company_id").and_then(Value::as_str));
                self.apply_company_choice(db, scope, chosen).await?;
                return Ok(true);
            }
            "filters" => {
                let form = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let chosen = params::positive_id(form.get("company_id").map(String::as_str));
                self.apply_company_choice(db, scope, chosen).await?;
                return Ok(true);
            }
            "approve" | "reject" | "confirm_decision" | "decision_note" | "dismiss_decision" => {
                if self.authorized(db, scope).await?.is_some() {
                    self.flash
                        .error("Open Review on the request to decide it in Workflow.");
                }
                return Ok(true);
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }

    pub(super) fn render(&self) -> Result<String> {
        let filters = if self.companies.len() > 1 {
            render(&FilterToolbar::new(
                "attendance-approvals-company-toolbar",
                vec![ToolbarControl::select(
                    "attendance-approvals-company",
                    "company_id",
                    "Company",
                    &self
                        .company_id
                        .map_or_else(String::new, |id| id.to_string()),
                    self.companies
                        .iter()
                        .map(|c| Choice::new(c.name.clone(), c.id.to_string()))
                        .collect(),
                )],
            ))?
        } else {
            Html::EMPTY
        };
        let mut view = View {
            flash: self.flash.map(),
            filters,
            state: Html::EMPTY,
            table: Html::EMPTY,
        };
        if self.companies.is_empty() && self.company_id.is_none() {
            view.state = render(
                &EmptyState::missing(
                    "No active company is available for attendance approvals.",
                    "",
                )
                .id("attendance-approvals-no-company"),
            )?;
        } else if self.availability != Availability::Current {
            view.state = render(&if self.availability == Availability::Unauthorized {
                EmptyState::forbidden("decide attendance requests for this company")
                    .id("attendance-approvals-forbidden")
            } else {
                EmptyState::missing(
                    "Approvals are unavailable for this company.",
                    "Workforce data for this company is not current.",
                )
                .id("attendance-approvals-unavailable")
            })?;
        } else {
            let mut has_actions = false;
            let mut rows = Vec::with_capacity(self.requests.len());
            for r in &self.requests {
                let request = &r.request;
                let actions = match request.approval_request {
                    Some(wf_id) if request.approval_pending => {
                        has_actions = true;
                        let label = if request.requested_by_user_id != self.user
                            && self.own_employee != Some(request.employee_id)
                        {
                            "Review"
                        } else {
                            "View approval"
                        };
                        render(&ActionLink {
                            href: &format!("/workflow/approvals/{wf_id}"),
                            body: Html::text(label),
                            ..ActionLink::default()
                        })?
                    }
                    _ => Html::EMPTY,
                };
                let mut item = row("adjustment", request.id)
                    .slot(
                        "employee",
                        Html::text(
                            r.employee_name
                                .as_deref()
                                .unwrap_or("Employee no longer working"),
                        ),
                    )
                    .slot("clock", Html::text(&clock_text(request)))
                    .slot("reason", Html::text(&request.reason));
                item.actions = actions;
                rows.push(item);
            }
            let mut empty = if self.approval_off {
                EmptyState::missing("Approval is off for new missed punches.", "")
                    .id("attendance-approvals-off")
            } else {
                EmptyState::missing("No adjustment requests are waiting.", "")
                    .id("attendance-approvals-empty")
            };
            if self.can_open_rules {
                empty.action = render(&Button {
                    href: "/workflow/approval-rules",
                    body: Html::text("Approval rules"),
                    ..Button::default()
                })?;
            }
            view.table =
                self.table
                    .render_with_actions("Pending requests", rows, has_actions, empty)?;
        }
        view.render().map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for Approvals {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let changed = match request.input {
                LiveInput::Event(payload) => self.event(request.db, request.scope, payload).await?,
                LiveInput::Params(params) => {
                    self.company_id =
                        params::positive_id(params.get("company_id").map(String::as_str));
                    true
                }
                LiveInput::Refresh => true,
            };
            self.load(request.db, request.scope, changed).await?;
            let query = self
                .company_id
                .map(|id| HashMap::from([("company_id".into(), id.to_string())]))
                .unwrap_or_default();
            Ok(LiveBody {
                html: self.render()?,
                rows: self.requests.len(),
                query,
                ..LiveBody::default()
            })
        })
    }
}

fn clock_text(request: &crate::AdjustmentRequest) -> String {
    let at = crate::adjustment_reads::proposed_time_text(&request.proposed_at, &request.timezone);
    format!(
        "{} at {}",
        if request.event_type == "in" {
            "Clock in"
        } else {
            "Clock out"
        },
        at,
    )
}
