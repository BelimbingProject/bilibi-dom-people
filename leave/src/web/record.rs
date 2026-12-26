//! The common leave request home, for its employee and independent approvers.
use super::{dates, quantity, render, status_badge, unit, Core, Flash};
use crate::{PendingRequest, REQUESTS_APPROVE, SELF_VIEW};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, ButtonVariant, ConfirmDialog, Fact, Facts, Html,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

pub(super) struct Record {
    core: Arc<Core>,
    company: i64,
    id: i64,
    row: Option<PendingRequest>,
    type_name: String,
    can_review: bool,
    can_cancel: bool,
    can_send: bool,
    own: bool,
    approvers: Vec<String>,
    confirm_cancel: bool,
    flash: Flash,
}
impl Record {
    pub(super) fn new(
        core: Arc<Core>,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            core,
            company: params::positive_id(query.get("company_id").map(String::as_str)).unwrap_or(0),
            id: params::positive_id(path.get("id").map(String::as_str)).ok_or(Error::NotFound)?,
            row: None,
            type_name: String::new(),
            can_review: false,
            can_cancel: false,
            can_send: false,
            own: false,
            approvers: vec![],
            confirm_cancel: false,
            flash: Flash::default(),
        })
    }
    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        if self.company == 0 {
            self.company = scope.current_company().map_or(0, |id| id.get());
        }
        self.row = None;
        self.can_review = false;
        self.can_cancel = false;
        self.can_send = false;
        self.approvers.clear();
        let row = self
            .core
            .leave
            .request(db, scope, self.company, self.id)
            .await
            .map_err(|e| {
                self.confirm_cancel = false;
                match e {
                    crate::LeaveError::Failed(e) => e,
                    _ => Error::NotFound,
                }
            })?;
        let mine = {
            let client = db.get().await?;
            self.core
                .leave
                .workforce
                .authorize_self(&**client, scope, self.company, SELF_VIEW)
                .await
                .ok()
                .is_some_and(|me| me.employee_id == row.request.employee_id)
        };
        self.own = mine;
        if let Some(wf_id) = row
            .request
            .approval_request
            .filter(|_| row.request.approval_pending)
        {
            self.can_review = self
                .core
                .leave
                .workflow
                .approval_detail(db, scope, wf_id)
                .await
                .is_ok_and(|item| !item.seats.is_empty());
        }
        if mine && row.request.status == "pending" && !row.request.approval_pending {
            self.can_send = self
                .core
                .leave
                .requires_approval(db, scope, self.company)
                .await
                .unwrap_or(false);
        }
        if row.request.status == "pending" && !self.can_review {
            let client = db.get().await?;
            self.approvers = self
                .core
                .leave
                .workforce
                .approvers(
                    &**client,
                    scope,
                    self.company,
                    REQUESTS_APPROVE,
                    Some(row.request.requested_by_user_id),
                    Some(row.request.employee_id),
                )
                .await
                .unwrap_or_default();
        }
        self.can_cancel = mine
            && row.request.cancellable(
                self.core
                    .leave
                    .today(db, scope, self.company)
                    .await
                    .map_err(|_| Error::Invalid)?,
                scope.user(),
            );
        if !self.can_cancel {
            self.confirm_cancel = false;
        }
        self.type_name = self
            .core
            .leave
            .list_types(db, scope, self.company)
            .await
            .map_err(|_| Error::Invalid)?
            .into_iter()
            .find(|t| t.id == row.request.leave_type_id)
            .map(|t| t.name)
            .unwrap_or_else(|| row.request.leave_type_id.to_string());
        self.row = Some(row);
        Ok(())
    }
    pub(super) fn render(&self) -> Result<String> {
        let row = self.row.as_ref().ok_or(Error::NotFound)?;
        let r = &row.request;
        let mut items = vec![
            Fact {
                title: "Employee",
                value: Html::text(
                    row.employee_name
                        .as_deref()
                        .unwrap_or(&r.employee_id.to_string()),
                ),
                ..Default::default()
            },
            Fact {
                title: "Leave type",
                value: Html::text(&self.type_name),
                ..Default::default()
            },
            Fact {
                title: "Dates",
                value: Html::text(&dates(r)),
                ..Default::default()
            },
            Fact {
                title: "Quantity",
                value: Html::text(&format!("{} {}", quantity(r.quantity), unit(&r.unit))),
                ..Default::default()
            },
            Fact {
                title: "Status",
                value: status_badge(&r.status)?,
                ..Default::default()
            },
        ];
        let mut pairs = Vec::new();
        if r.status == "pending" {
            if !self.can_review {
                pairs.push(("Can approve", authorization::approver_list(&self.approvers)));
            }
            if !r.approval_pending {
                let message = if self.own {
                    if self.can_send {
                        "Send this pre-upgrade request for approval, or cancel and book again."
                    } else {
                        "Cancel this pre-upgrade request and book again, or ask an administrator to enable a leave approval rule."
                    }
                } else {
                    "Ask the employee to send this pre-upgrade request for approval or submit it again."
                };
                pairs.push(("Next step", message.into()));
            }
        }
        if let Some(by) = r.decided_by_name.as_ref().filter(|s| !s.is_empty()) {
            let label = match r.status.as_str() {
                "booked" => Some("Booked by"),
                "approved" => Some("Approved by"),
                "rejected" => Some("Rejected by"),
                _ => None,
            };
            if let Some(label) = label {
                pairs.push((label, by.clone()));
            }
        }
        if let Some(reason) = r.reason.as_ref().filter(|s| !s.is_empty()) {
            pairs.push(("Reason", reason.clone()));
        }
        if let Some(note) = r.decision_note.as_ref().filter(|s| !s.is_empty()) {
            pairs.push(("Decision note", note.clone()));
        }
        items.extend(pairs.into_iter().map(|(title, value)| Fact {
            title,
            value: Html::text(&value),
            ..Default::default()
        }));
        let facts = render(&Facts {
            id: "leave-request-facts",
            items,
        })?;
        let mut actions = Html::EMPTY;
        if let Some(wf_id) = r.approval_request.filter(|_| r.approval_pending) {
            if self.can_review || self.own {
                let (label, variant) = if self.can_review {
                    ("Review request", ButtonVariant::Primary)
                } else {
                    ("View approval", ButtonVariant::Secondary)
                };
                actions.push(&render(&Button {
                    href: &format!("/workflow/approvals/{wf_id}"),
                    variant,
                    body: Html::text(label),
                    ..Default::default()
                })?);
            }
        } else if self.can_send {
            actions.push(&render(&Button {
                event: "send_for_approval",
                variant: ButtonVariant::Primary,
                body: Html::text("Send for approval"),
                ..Default::default()
            })?);
        }
        if self.can_cancel {
            actions.push(&render(&Button {
                event: "cancel_record",
                body: Html::text("Cancel leave"),
                ..Default::default()
            })?);
        }
        let confirmation = if self.confirm_cancel {
            render(&ConfirmDialog {
                id: "leave-record-confirm",
                consequence: "Cancel this leave?",
                detail: &format!(
                    "{} · {} · {} {}",
                    self.type_name,
                    dates(r),
                    quantity(r.quantity),
                    unit(&r.unit)
                ),
                confirm: "Cancel leave",
                working: "Cancelling…",
                confirm_event: "confirm_record",
                cancel_event: "dismiss_record",
            })?
        } else {
            Html::EMPTY
        };
        View {
            id: self.id.to_string(),
            back: if self.own {
                "/people/leave/my".into()
            } else {
                format!("/people/leave/requests?company_id={}", self.company)
            },
            flash: self.flash.map(),
            facts,
            actions,
            confirmation,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Record {
    fn update<'a>(&'a mut self, req: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.load(req.db, req.scope).await?;
            if let LiveInput::Event(payload) = req.input {
                match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                    "clear-flash" => self.flash.clear(payload),
                    "dismiss_record" => self.confirm_cancel = false,
                    "cancel_record" => {
                        if !self.can_cancel {
                            self.flash.error(&bilibi_ui::forbidden("cancel this leave"));
                        } else {
                            self.confirm_cancel = true;
                        }
                    }
                    "send_for_approval" => {
                        if !self.can_send {
                            self.flash
                                .error(&crate::LeaveError::LegacyReviewRequired.to_string());
                        } else {
                            match self
                                .core
                                .write(
                                    req.db,
                                    req.scope,
                                    req.credential,
                                    "send_for_approval",
                                    "people.leave.request.send",
                                    json!({"company_id": self.company, "request_id": self.id}),
                                )
                                .await
                            {
                                Ok(_) => self.flash.success("Leave request sent for approval."),
                                Err(e) => self.flash.error(&e.to_string()),
                            }
                        }
                    }
                    "confirm_record" if self.confirm_cancel => {
                        self.confirm_cancel = false;
                        match self
                            .core
                            .write(
                                req.db,
                                req.scope,
                                req.credential,
                                "confirm_record",
                                "people.leave.request.cancel",
                                json!({"company_id": self.company, "request_id": self.id}),
                            )
                            .await
                        {
                            Ok(_) => self.flash.success("Leave cancelled."),
                            Err(e) => self.flash.error(&e.to_string()),
                        }
                    }
                    _ => {}
                }
            }
            self.load(req.db, req.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                ..Default::default()
            })
        })
    }
}
#[derive(Template)]
#[template(path = "request.html")]
struct View<'a> {
    id: String,
    back: String,
    flash: bilibi_ui::FlashMap<'a>,
    facts: Html,
    actions: Html,
    confirmation: Html,
}
