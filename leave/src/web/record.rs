//! The common leave request home, for its employee and independent approvers.
use super::{dates, quantity, render, status_badge, unit, Core, Flash};
use crate::{PendingRequest, REQUESTS_APPROVE, SELF_VIEW};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Button, ButtonVariant, ConfirmDialog, Fact, Facts, Field, Form, Html,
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
    opens_inbox: bool,
    decision: Option<Decision>,
    pending: Option<PendingDecision>,
    can_cancel: bool,
    can_send: bool,
    own: bool,
    approvers: Vec<String>,
    confirm_cancel: bool,
    flash: Flash,
}
#[derive(Clone)]
struct Decision {
    request: i64,
    version: i64,
    subject_version: i64,
    routing_version: i64,
    stage: String,
    seat: String,
    reason_required: bool,
}
#[derive(Clone)]
struct PendingDecision {
    approve: bool,
    reason: String,
    key: String,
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
            opens_inbox: false,
            decision: None,
            pending: None,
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
        self.decision = None;
        self.opens_inbox = super::opens_workflow_inbox(db, scope).await?;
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
            if let Ok(item) = self
                .core
                .leave
                .workflow
                .approval_detail(db, scope, wf_id)
                .await
            {
                self.decision = open_decision(&item);
                self.can_review = self.decision.is_some();
            }
        }
        if self.decision.is_none() {
            self.pending = None;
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
            if self.can_review && !self.opens_inbox {
                actions.push(&decision_form(
                    "leave-record-approve",
                    "approve_record",
                    "Approve",
                    self.decision.as_ref().is_some_and(|d| d.reason_required),
                )?);
                actions.push(&decision_form(
                    "leave-record-reject",
                    "reject_record",
                    "Reject",
                    true,
                )?);
            } else if self.opens_inbox && (self.can_review || self.own) {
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
        let confirmation = if let Some(pending) = &self.pending {
            render(&ConfirmDialog {
                id: "leave-record-decide",
                consequence: if pending.approve {
                    "Approve this leave request?"
                } else {
                    "Reject this leave request?"
                },
                detail: &format!(
                    "{} · {} · {} {}",
                    self.type_name,
                    dates(r),
                    quantity(r.quantity),
                    unit(&r.unit)
                ),
                confirm: if pending.approve { "Approve" } else { "Reject" },
                working: "Saving…",
                confirm_event: "confirm_decision",
                cancel_event: "dismiss_decision",
            })?
        } else if self.confirm_cancel {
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
            let mut redirect = None;
            if let LiveInput::Event(payload) = req.input {
                match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                    "clear-flash" => self.flash.clear(payload),
                    "dismiss_record" => self.confirm_cancel = false,
                    "dismiss_decision" => self.pending = None,
                    event @ ("approve_record" | "reject_record") => {
                        let approve = event == "approve_record";
                        if self.decision.is_none() || self.opens_inbox {
                            self.flash
                                .error(&bilibi_ui::forbidden("decide this leave request"));
                        } else {
                            let note = params::form_values_checked(
                                payload,
                                "decision",
                                params::FIELD_LIMIT,
                            )
                            .map(|values| values.get("note").cloned().unwrap_or_default())
                            .unwrap_or_default();
                            let required = !approve
                                || self.decision.as_ref().is_some_and(|d| d.reason_required);
                            if note.chars().count() > 500 || note.len() > 2000 {
                                self.flash
                                    .error("Shorten the reason to 500 characters or fewer.");
                            } else if required && note.trim().is_empty() {
                                self.flash.error(if approve {
                                    "Enter a reason before continuing."
                                } else {
                                    "Give a reason when rejecting a request."
                                });
                            } else {
                                self.confirm_cancel = false;
                                self.pending = Some(PendingDecision {
                                    approve,
                                    reason: note.trim().to_owned(),
                                    key: format!("approval:{}", uuid::Uuid::new_v4()),
                                });
                            }
                        }
                    }
                    "confirm_decision" => {
                        if let (Some(decision), Some(pending)) =
                            (self.decision.clone(), self.pending.clone())
                        {
                            match self
                                .core
                                .write(
                                    req.db,
                                    req.scope,
                                    req.credential,
                                    "decide_record",
                                    "people.leave.request.decide",
                                    json!({
                                        "request": decision.request,
                                        "version": decision.version,
                                        "subject_version": decision.subject_version,
                                        "stage": decision.stage,
                                        "seat": decision.seat,
                                        "routing_version": decision.routing_version,
                                        "approve": pending.approve,
                                        "reason": pending.reason,
                                        "key": pending.key,
                                        "input": {},
                                    }),
                                )
                                .await
                            {
                                Ok(_) => {
                                    self.pending = None;
                                    let text = if pending.approve {
                                        "Leave request approved."
                                    } else {
                                        "Leave request rejected."
                                    };
                                    self.flash.success(text);
                                    redirect = Some(format!(
                                        "/people/leave/requests?company_id={}",
                                        self.company
                                    ));
                                }
                                Err(error) => self.flash.error(&error.to_string()),
                            }
                        }
                    }
                    "cancel_record" => {
                        if !self.can_cancel {
                            self.flash.error(&bilibi_ui::forbidden("cancel this leave"));
                        } else {
                            self.pending = None;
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
            if let Some(path) = redirect {
                return Ok(LiveBody {
                    html: self.render()?,
                    redirect: Some(path),
                    flash: self.flash.0.clone(),
                    ..Default::default()
                });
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
fn open_decision(item: &bilibi_workflow::ApprovalItem) -> Option<Decision> {
    let seat = item.seats.first()?.clone();
    let stage = item.request.stages.get(item.request.stage_index)?;
    if !stage.seats.iter().any(|candidate| candidate.key == seat) {
        return None;
    }
    Some(Decision {
        request: item.request.id,
        version: item.request.version,
        subject_version: item.subject_version,
        routing_version: item.request.routing_version,
        stage: stage.key.clone(),
        seat,
        reason_required: item.approval_reason_required,
    })
}
fn decision_form(
    id: &'static str,
    event: &'static str,
    label: &'static str,
    reason_required: bool,
) -> Result<Html> {
    let mut reason = Field::in_form("decision", "note")
        .id(format!("{id}-note"))
        .label("Reason")
        .attr("maxlength", "500");
    if reason_required {
        reason = reason.required();
    }
    render(&Form {
        id,
        event,
        body: render(&reason)?,
        actions: render(&Button {
            button_type: "submit",
            variant: if label == "Approve" {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            },
            body: Html::text(label),
            ..Default::default()
        })?,
        change: false,
        class: "",
    })
}
