//! Bilimbi Leave approvals is a shortcut queue into Workflow decisions and the
//! common request home.
use super::{dates, quantity, render, row, type_name, unit, Core, Flash, Table};
use crate::{LeaveType, PendingRequest, APPROVAL_MANAGE, REQUESTS_APPROVE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ActionLink, Button, Choice, EmptyState, FilterToolbar, Html, ToolbarControl,
};
use std::{collections::HashMap, sync::Arc};

pub(super) struct Approvals {
    core: Arc<Core>,
    company_id: Option<i64>,
    companies: Vec<CompanySummary>,
    requests: Vec<PendingRequest>,
    types: Vec<LeaveType>,
    user: i64,
    own_employee: Option<i64>,
    can_manage_rules: bool,
    opens_inbox: bool,
    approval_off: bool,
    table: Table,
    flash: Flash,
    pub(super) workspace: bool,
}
impl Approvals {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            core,
            company_id: params::positive_id(query.get("company_id").map(String::as_str)),
            companies: vec![],
            requests: vec![],
            types: vec![],
            user: 0,
            own_employee: None,
            can_manage_rules: false,
            opens_inbox: false,
            approval_off: false,
            table: Table::new(
                "leave-approvals",
                "approvals_grid",
                &[
                    ("employee", "Employee"),
                    ("type", "Leave type"),
                    ("dates", "Dates"),
                    ("quantity", "Quantity"),
                    ("reason", "Reason"),
                ],
            )?,
            flash: Flash::default(),
            workspace: false,
        })
    }
    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope, changed: bool) -> Result<()> {
        self.user = scope.user();
        self.own_employee = None;
        self.can_manage_rules = false;
        self.opens_inbox = super::opens_workflow_inbox(db, scope).await?;
        self.approval_off = false;
        {
            let client = db.get().await?;
            self.companies =
                authorization::company_choices(&**client, scope, REQUESTS_APPROVE, self.company_id)
                    .await
                    .unwrap_or_default();
        }
        if self.company_id.is_none() {
            self.company_id = scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| self.companies.iter().any(|c| c.id == *id))
                .or_else(|| self.companies.first().map(|c| c.id));
        }
        self.requests.clear();
        self.types.clear();
        if let Some(company) = self
            .company_id
            .filter(|id| self.companies.iter().any(|c| c.id == *id))
        {
            match self.core.leave.pending_requests(db, scope, company).await {
                Ok(rows) => self.requests = rows,
                Err(crate::LeaveError::Failed(e)) => return Err(e),
                Err(_) => self
                    .flash
                    .error("Leave requests are unavailable for this company."),
            }
            self.types = self
                .core
                .leave
                .list_types(db, scope, company)
                .await
                .unwrap_or_default();
            {
                let client = db.get().await?;
                self.own_employee = self
                    .core
                    .leave
                    .workforce
                    .linked_employee(&**client, scope, company)
                    .await
                    .ok()
                    .flatten();
                self.can_manage_rules =
                    authorization::allowed(&**client, scope, company, APPROVAL_MANAGE).await;
            }
            if self.requests.is_empty() {
                self.approval_off = if self.can_manage_rules {
                    matches!(
                        self.core
                            .leave
                            .workflow
                            .approval_policy(db, scope, crate::approval::CASE_KEY, company)
                            .await,
                        Err(Error::NotFound)
                    )
                } else {
                    self.core
                        .leave
                        .requires_approval(db, scope, company)
                        .await
                        .is_ok_and(|on| !on)
                };
            }
        }
        if changed {
            self.table
                .load(&self.requests, |r| r.request.id.to_string());
        }
        Ok(())
    }
    pub(super) fn render(&self) -> Result<String> {
        let company = self.company_id.unwrap_or(0);
        let rows = self
            .requests
            .iter()
            .map(|row_| {
                let r = &row_.request;
                let review = match r.approval_request {
                    Some(wf_id) if r.approval_pending => {
                        let label = if r.requested_by_user_id != self.user
                            && self.own_employee != Some(r.employee_id)
                        {
                            "Review"
                        } else {
                            "View approval"
                        };
                        if self.opens_inbox {
                            render(&ActionLink {
                                href: &format!("/workflow/approvals/{wf_id}"),
                                body: Html::text(label),
                                ..ActionLink::default()
                            })?
                        } else {
                            super::request_link(company, r.id, label.into(), self.workspace)?
                        }
                    }
                    _ => super::request_link(company, r.id, "Details".into(), self.workspace)?,
                };
                let mut flex = row("leave-approval", r.id)
                    .slot(
                        "employee",
                        Html::text(row_.employee_name.as_deref().unwrap_or("—")),
                    )
                    .slot("type", Html::text(type_name(&self.types, r.leave_type_id)))
                    .slot(
                        "dates",
                        super::request_link(company, r.id, dates(r), self.workspace)?,
                    )
                    .slot(
                        "quantity",
                        Html::text(&format!("{} {}", quantity(r.quantity), unit(&r.unit))),
                    )
                    .slot(
                        "reason",
                        Html::text(r.reason.as_deref().unwrap_or_default()),
                    );
                flex.actions = review;
                Ok(flex)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut empty = if self.approval_off {
            EmptyState::missing("Approval is off for new leave requests.", "")
        } else {
            EmptyState::missing("No leave requests are waiting for a decision.", "")
        };
        if self.approval_off && self.can_manage_rules {
            empty.action = render(&Button {
                href: "/workflow/approval-rules",
                body: Html::text("Approval rules"),
                ..Button::default()
            })?;
        }
        let filters = if self.companies.len() > 1 {
            render(&FilterToolbar::new(
                "leave-queue-company",
                vec![ToolbarControl::select(
                    "leave-queue-company-id",
                    "company_id",
                    "Company",
                    &self.company_id.map(|id| id.to_string()).unwrap_or_default(),
                    self.companies
                        .iter()
                        .map(|c| Choice::new(&c.name, c.id.to_string()))
                        .collect(),
                )],
            ))?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            filters,
            table: self.table.render("Pending requests", rows, empty)?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Approvals {
    fn update<'a>(&'a mut self, req: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match req.input {
                LiveInput::Event(payload) => match payload
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                {
                    "clear-flash" => self.flash.clear(payload),
                    "approvals_grid" => self.table.event(payload)?,
                    "filters" => {
                        self.company_id = params::positive_id(
                            params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                                .map_err(bilibi_database::Error::refused)?
                                .get("company_id")
                                .map(String::as_str),
                        )
                    }
                    _ => {}
                },
                LiveInput::Params(query) => {
                    self.company_id =
                        params::positive_id(query.get("company_id").map(String::as_str))
                }
                LiveInput::Refresh => {}
            }
            self.load(req.db, req.scope, true).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self
                    .company_id
                    .map(|id| HashMap::from([("company_id".into(), id.to_string())]))
                    .unwrap_or_default(),
                rows: self.requests.len(),
                ..Default::default()
            })
        })
    }
}
#[derive(Template)]
#[template(path = "approvals.html")]
struct View<'a> {
    flash: bilibi_ui::FlashMap<'a>,
    filters: Html,
    table: Html,
}
