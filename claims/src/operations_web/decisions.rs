//! Claim decision modal, confirmation dialog, and single-record detail view
//! split out of `operations_web` by responsibility.
use super::{action, money, render, Operations, FORBIDDEN_ACTION};
use crate::{HandoffBatch, QueueClaim, APPROVE, REIMBURSE};
use askama::Template;
use bilibi_database::Result;
use bilibi_people_workforce::authorization;
use bilibi_ui::{Button, ButtonVariant, ConfirmDialog, Field, Html, InputKind, Modal};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Approve,
    Reject,
    Reimburse,
    Batch,
}
impl Action {
    pub(super) fn capability(self) -> &'static str {
        match self {
            Self::Approve | Self::Reject => APPROVE,
            _ => REIMBURSE,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::Reject => "Reject",
            _ => "Mark reimbursed",
        }
    }
}
#[derive(Clone)]
pub(super) enum Subject {
    Claim(Box<QueueClaim>),
    Batch(HandoffBatch),
    Currency(String),
}
#[derive(Clone)]
pub(super) struct Selection {
    pub(super) company: i64,
    pub(super) action: Action,
    pub(super) subject: Subject,
}
pub(super) struct Pending {
    pub(super) selection: Selection,
    pub(super) values: HashMap<String, String>,
}

#[derive(Template)]
#[template(path = "decision_form.html")]
struct DecisionForm {
    fields: Vec<Field>,
    actions: Html,
}

pub(super) fn selection_refusal(event: &str) -> String {
    match event {
        "approve" | "reject" => "This claim is no longer awaiting a decision.".into(),
        "reimburse" => "This claim cannot be reimbursed.".into(),
        "handoff" => bilibi_ui::forbidden("hand off claims"),
        "reimburse_batch" => "This batch cannot be reimbursed.".into(),
        _ => bilibi_ui::forbidden(FORBIDDEN_ACTION),
    }
}

impl Operations {
    pub(super) fn can_decide(&self, row: &QueueClaim) -> bool {
        self.can_review
            && Some(row.request.employee_id) != self.submission.own_id()
            && row.request.submitted_by_actor_id != self.actor_id
    }

    pub(super) fn dialog(&self) -> Result<Html> {
        if self.pending.is_some() {
            return Ok(Html::EMPTY);
        }
        let Some(selection) = &self.selection else {
            return Ok(Html::EMPTY);
        };
        let field = |key, label, kind| {
            Field::in_form("decision", key)
                .id(format!("claim-{key}"))
                .label(label)
                .kind(kind)
                .value(self.value(key))
        };
        let fields = match selection.action {
            Action::Approve => vec![
                field("approved_amount", "Approved amount", InputKind::Text)
                    .attr("inputmode", "decimal")
                    .hint(match &selection.subject {
                        Subject::Claim(row) => format!(
                            "Leave blank to approve {} {}.",
                            row.request.amount, row.request.currency
                        ),
                        _ => String::new(),
                    }),
                field("decision_reason", "Reason", InputKind::Textarea).attr("maxlength", "500"),
            ],
            Action::Reject => vec![field("decision_reason", "Reason", InputKind::Textarea)
                .required()
                .attr("maxlength", "500")],
            _ => vec![
                field("payment_reference", "Payment reference", InputKind::Text)
                    .attr("maxlength", "100"),
            ],
        };
        let title = match &selection.subject {
            Subject::Claim(row) => format!("{} claim {}", selection.action.label(), row.request.id),
            Subject::Batch(batch) => format!("Mark batch {} reimbursed", batch.id),
            _ => String::new(),
        };
        let mut actions = render(&Button {
            button_type: "submit",
            variant: ButtonVariant::Primary,
            body: Html::text("Review"),
            ..Button::default()
        })?;
        actions.push(&action("cancel", "Cancel", "")?);
        let mut body = Html::EMPTY;
        body.push(&render(&DecisionForm { fields, actions })?);
        render(&Modal {
            id: "claim-operations-reason",
            title: &title,
            cancel_event: "cancel",
            flash: Some(self.flash()),
            body,
            ..Modal::default()
        })
    }

    pub(super) fn confirmation(&self) -> Result<Html> {
        let Some(p) = &self.pending else {
            return Ok(Html::EMPTY);
        };
        let (consequence, detail, confirm, working) =
            match (&p.selection.action, &p.selection.subject) {
                (Action::Approve, Subject::Claim(row)) => (
                    format!(
                        "Claim {} of {} will be approved for {} {}.",
                        row.request.id,
                        row.employee_name.as_deref().unwrap_or("—"),
                        p.values
                            .get("approved_amount")
                            .filter(|s| !s.trim().is_empty())
                            .cloned()
                            .unwrap_or_else(|| row.request.amount.to_string()),
                        row.request.currency
                    ),
                    "The decision is recorded with your name and cannot be undone.",
                    "Approve",
                    "Approving…",
                ),
                (Action::Reject, Subject::Claim(row)) => (
                    format!(
                        "Claim {} of {} will be rejected.",
                        row.request.id,
                        row.employee_name.as_deref().unwrap_or("—")
                    ),
                    "The employee sees your reason. This cannot be undone.",
                    "Reject",
                    "Rejecting…",
                ),
                (Action::Reimburse, Subject::Claim(row)) => (
                    format!(
                        "Claim {} will be marked reimbursed for {} {}.",
                        row.request.id,
                        money(row.request.approved_amount),
                        row.request.currency
                    ),
                    "Record this only after payment. This cannot be undone.",
                    "Mark reimbursed",
                    "Saving…",
                ),
                (_, Subject::Currency(currency)) => (
                    format!(
                        "All approved {currency} claims not yet handed off will join one batch."
                    ),
                    "The batch is a permanent record of who handed them off and when.",
                    "Create batch",
                    "Creating…",
                ),
                (_, Subject::Batch(batch)) => (
                    format!(
                        "Approved claims in batch {} will be marked reimbursed.",
                        batch.id
                    ),
                    "Record this only after payment. This cannot be undone.",
                    "Mark reimbursed",
                    "Saving…",
                ),
                _ => return Ok(Html::EMPTY),
            };
        render(&ConfirmDialog {
            id: "claim-operations-confirm",
            consequence: &consequence,
            detail,
            confirm,
            working,
            confirm_event: "confirm",
            cancel_event: "cancel",
        })
    }

    pub(super) fn claim_actions(&self, row: &QueueClaim) -> Result<Html> {
        let r = &row.request;
        let mut body = Html::EMPTY;
        if self.can_decide(row) {
            if r.status == "submitted" {
                body.push(&action("approve", "Approve", &r.id.to_string())?);
                body.push(&action("reject", "Reject", &r.id.to_string())?);
            }
            if r.status == "approved" && self.can_reimburse {
                body.push(&action("reimburse", "Mark reimbursed", &r.id.to_string())?);
            }
        }
        if r.status == "submitted" && Some(r.employee_id) == self.submission.own_id() {
            body.push(&action("withdraw_claim", "Withdraw", &r.id.to_string())?);
        }
        Ok(body)
    }

    pub(super) fn record_view(&self) -> Result<Html> {
        let row = self.rows.first().ok_or(bilibi_database::Error::NotFound)?;
        let r = &row.request;
        let mut facts = vec![
            bilibi_ui::Fact {
                title: "Employee",
                value: Html::text(row.employee_name.as_deref().unwrap_or("—")),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Claim type",
                value: Html::text(&row.claim_type_name),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Expense date",
                value: Html::text(&r.incurred_on.to_string()),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Amount",
                value: Html::text(&format!("{} {}", r.amount, r.currency)),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Approved amount",
                value: Html::text(&money(r.approved_amount)),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Status",
                value: Html::text(&r.status),
                ..Default::default()
            },
        ];
        if r.status == "submitted" && !self.can_decide(row) {
            facts.push(bilibi_ui::Fact {
                title: "Can approve",
                value: Html::text(&authorization::approver_list(&self.approvers)),
                ..Default::default()
            });
        }
        facts.extend([
            bilibi_ui::Fact {
                title: "Receipt",
                value: Html::text(r.receipt_number.as_deref().unwrap_or("—")),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Description",
                value: Html::text(r.description.as_deref().unwrap_or("—")),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Decision",
                value: Html::text(r.decision_reason.as_deref().unwrap_or("—")),
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Reimbursed",
                value: self.moment(format!("claim-paid-{}", r.id), r.reimbursed_at.as_deref())?,
                ..Default::default()
            },
            bilibi_ui::Fact {
                title: "Payment reference",
                value: Html::text(r.payment_reference.as_deref().unwrap_or("—")),
                ..Default::default()
            },
        ]);
        let mut body = render(&bilibi_ui::Facts {
            items: facts,
            ..Default::default()
        })?;
        body.push(&self.claim_actions(row)?);
        Ok(body)
    }
}
