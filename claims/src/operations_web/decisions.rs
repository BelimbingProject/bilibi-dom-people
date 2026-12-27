//! Claim decision modal, confirmation dialog, detail view, and hand-off tables
//! split out of `operations_web` by responsibility.
use super::{action, money, render, Operations, FORBIDDEN_ACTION, SERVICE};
use crate::{handoff::HandoffPayment, ClaimsError, QueueClaim, APPROVE, REIMBURSE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Badge, BadgeKind, Button, ButtonVariant, ConfirmDialog, EmptyState, Field, FlexRow,
    FlexTable, Html, InputKind, Modal, StatusKind, TableEmpty,
};
use rust_decimal::Decimal;
use serde_json::Value;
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
    Batch(HandoffPayment),
    Currency(String),
}
#[derive(Clone)]
pub(super) struct Selection {
    pub(super) company: i64,
    pub(super) action: Action,
    pub(super) subject: Subject,
    pub(super) vote: Option<crate::requests::ApprovalVoteTarget>,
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

#[derive(Template)]
#[template(
    source = "{% import \"components.html\" as ui %}{% call ui::cluster(parts=parts) %}{% endcall %}",
    ext = "html"
)]
struct ActionCluster {
    parts: Vec<Html>,
}

pub(super) fn status_label(status: &str) -> &'static str {
    match status {
        "submitted" => "Submitted",
        "approved" => "Approved",
        "rejected" => "Rejected",
        "reimbursed" => "Reimbursed",
        "withdrawn" => "Withdrawn",
        _ => "Unknown",
    }
}

pub(super) fn status_badge(status: &str) -> Result<Html> {
    let kind = match status {
        "submitted" => BadgeKind::Warning,
        "approved" | "reimbursed" => BadgeKind::Success,
        "rejected" => BadgeKind::Danger,
        _ => BadgeKind::Neutral,
    };
    render(&Badge::status(kind, status_label(status)))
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
        self.can_review && !row.request.is_own(self.actor_id, self.linked_employee)
    }

    pub(super) fn can_reimburse_row(&self, row: &QueueClaim) -> bool {
        self.can_reimburse
            && (!row.request.is_own(self.actor_id, self.linked_employee)
                || (self.payment_employee == Some(row.request.employee_id)
                    && row.request.allows_self_payment(self.requires_approval)))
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
            Action::Approve => {
                let mut fields = Vec::new();
                if selection.vote.as_ref().is_none_or(|v| v.final_vote) {
                    fields.push(
                        field("approved_amount", "Approved amount", InputKind::Text)
                            .attr("inputmode", "decimal")
                            .hint(match &selection.subject {
                                Subject::Claim(row) => format!(
                                    "Leave blank to approve {} {}.",
                                    row.request.amount, row.request.currency
                                ),
                                _ => String::new(),
                            }),
                    );
                }
                let reason = field("decision_reason", "Reason", InputKind::Textarea)
                    .attr("maxlength", "500");
                fields.push(
                    if selection.vote.as_ref().is_some_and(|v| v.reason_required) {
                        reason.required()
                    } else {
                        reason
                    },
                );
                fields
            }
            Action::Reject => vec![field("decision_reason", "Reason", InputKind::Textarea)
                .required()
                .attr("maxlength", "500")],
            _ => vec![
                field("payment_reference", "Payment reference", InputKind::Text)
                    .attr("maxlength", "100"),
            ],
        };
        let title = match &selection.subject {
            Subject::Claim(row) => {
                format!("{} claim #{}", selection.action.label(), row.request.id)
            }
            Subject::Batch(batch) => format!("Mark batch #{} reimbursed", batch.id),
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
                (Action::Approve, Subject::Claim(row))
                    if p.selection
                        .vote
                        .as_ref()
                        .is_some_and(|vote| !vote.final_vote) =>
                {
                    (
                        format!("Approve this step for claim #{}?", row.request.id),
                        "Other reviewers still need to decide.",
                        "Approve",
                        "Approving…",
                    )
                }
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
                        "Mark {} {} in batch #{} reimbursed for {} {}?",
                        batch.unpaid_count,
                        if batch.unpaid_count == 1 {
                            "claim"
                        } else {
                            "claims"
                        },
                        batch.id,
                        batch.unpaid_total,
                        batch.currency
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

    fn claim_action_buttons(&self, row: &QueueClaim) -> Result<Vec<Html>> {
        let r = &row.request;
        let mut parts = Vec::new();
        if r.status == "submitted" {
            if r.approval_pending {
                if let Some(wf_id) = r.approval_request {
                    if self.can_decide(row) && self.record.is_none() {
                        parts.push(render(&Button {
                            href: &format!("/people/claims/{}", r.id),
                            body: Html::text("Review"),
                            ..Button::default()
                        })?);
                    } else if self.can_vote && self.can_decide(row) {
                        parts.push(action("approve", "Approve", &r.id.to_string())?);
                        parts.push(action("reject", "Reject", &r.id.to_string())?);
                    }
                    if self.can_view_workflow {
                        parts.push(render(&Button {
                            href: &format!("/workflow/approvals/{wf_id}"),
                            body: Html::text("View approval"),
                            ..Button::default()
                        })?);
                    }
                }
            } else if r.approval_request.is_none() && self.can_decide(row) {
                parts.push(action("approve", "Approve", &r.id.to_string())?);
                parts.push(action("reject", "Reject", &r.id.to_string())?);
            }
        }
        if r.status == "approved" && self.can_reimburse_row(row) {
            parts.push(action("reimburse", "Mark reimbursed", &r.id.to_string())?);
        }
        if r.status == "submitted"
            && (!r.approval_pending || !self.impersonating)
            && Some(r.employee_id) == self.submission.own_id()
        {
            parts.push(action("withdraw_claim", "Withdraw", &r.id.to_string())?);
        }
        Ok(parts)
    }

    pub(super) fn claim_actions(&self, row: &QueueClaim) -> Result<Html> {
        let mut body = Html::EMPTY;
        for part in self.claim_action_buttons(row)? {
            body.push(&part);
        }
        Ok(body)
    }

    pub(super) fn record_actions(&self) -> Result<Html> {
        let Some(row) = self.rows.first() else {
            return Ok(Html::EMPTY);
        };
        let parts = self.claim_action_buttons(row)?;
        if parts.is_empty() {
            Ok(Html::EMPTY)
        } else {
            render(&ActionCluster { parts })
        }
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
        ];
        if let Some(amount) = r.approved_amount.filter(|_| !r.recorded_directly()) {
            facts.push(bilibi_ui::Fact {
                title: "Approved amount",
                value: Html::text(&format!("{amount} {}", r.currency)),
                ..Default::default()
            });
        }
        facts.push(bilibi_ui::Fact {
            title: "Status",
            value: status_badge(&r.status)?,
            ..Default::default()
        });
        if let Some(name) = r.decided_by_name.as_deref().filter(|s| !s.is_empty()) {
            facts.push(bilibi_ui::Fact {
                title: if r.recorded_directly() {
                    "Recorded by"
                } else {
                    "Decided by"
                },
                value: Html::text(name),
                ..Default::default()
            });
        }
        for (title, value) in [
            ("Receipt", &r.receipt_number),
            ("Description", &r.description),
            ("Reason", &r.decision_reason),
            ("Payment reference", &r.payment_reference),
        ] {
            if let Some(text) = value.as_deref().filter(|s| !s.is_empty()) {
                facts.push(bilibi_ui::Fact {
                    title,
                    value: Html::text(text),
                    ..Default::default()
                });
            }
        }
        if let Some(name) = &r.reimbursed_by_name {
            facts.push(bilibi_ui::Fact {
                title: if r.self_paid == Some(true) {
                    "Self-paid by"
                } else {
                    "Paid by"
                },
                value: Html::text(name),
                ..Default::default()
            });
        }
        if r.reimbursed_at.is_some() {
            facts.push(bilibi_ui::Fact {
                title: "Reimbursed",
                value: self.moment(format!("claim-paid-{}", r.id), r.reimbursed_at.as_deref())?,
                ..Default::default()
            });
        }
        render(&bilibi_ui::Facts {
            items: facts,
            ..Default::default()
        })
    }

    pub(super) fn batch_table(&self) -> Result<Html> {
        if !self.can_handoff {
            return render(
                &EmptyState::forbidden("view hand-off batches").id("claim-batches-forbidden"),
            );
        }
        let rows = self
            .batches
            .iter()
            .map(|batch| {
                let mut actions = render(&Button {
                    id: &format!("claim-batch-download-{}", batch.id),
                    href: &format!(
                        "/people/claims/handoff/{}/{}",
                        self.company.as_ref().map_or(0, |c| c.id),
                        batch.id
                    ),
                    body: Html::text("Download CSV"),
                    ..Button::default()
                })?;
                if self.can_reimburse && batch.unpaid_count > 0 {
                    actions.push(&action(
                        "reimburse_batch",
                        "Mark reimbursed",
                        &batch.id.to_string(),
                    )?);
                }
                let mut row = FlexRow::new(format!("claim-batch-{}", batch.id))
                    .slot("batch", Html::text(&format!("Batch #{}", batch.id)))
                    .slot("count", Html::text(&batch.unpaid_count.to_string()))
                    .slot(
                        "total",
                        Html::text(&format!("{} {}", batch.unpaid_total, batch.currency)),
                    )
                    .slot(
                        "created",
                        self.moment(
                            format!("claim-batch-created-{}", batch.id),
                            Some(&batch.created_at),
                        )?,
                    );
                row.actions = actions;
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new(
            "claim-batches-list",
            self.batches_columns.flex_columns(),
            rows,
        );
        table.event = "batches_grid";
        table.zoom = self.batches_columns.zoom;
        table.suggestions = self.batches_columns.flex_suggestions();
        table.actions = true;
        table.empty = Some(TableEmpty::State(
            EmptyState::missing("No hand-off batches yet.", "").id("claim-batches-empty"),
        ));
        render(&table)
    }

    pub(super) fn waiting_table(&self) -> Result<Html> {
        if !self.can_handoff || self.waiting.is_empty() {
            return Ok(Html::EMPTY);
        }
        let rows = self
            .waiting
            .iter()
            .map(|w| {
                let mut row = FlexRow::new(&w.currency)
                    .slot("currency", Html::text(&w.currency))
                    .slot("count", Html::text(&w.request_count.to_string()))
                    .slot("total", Html::text(&w.total_amount.to_string()));
                row.actions = action(
                    "handoff",
                    &format!("Create {} hand-off batch", w.currency),
                    &w.currency,
                )?;
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new(
            "claim-handoff-waiting",
            self.waiting_columns.flex_columns(),
            rows,
        );
        table.event = "waiting_grid";
        table.zoom = self.waiting_columns.zoom;
        table.suggestions = self.waiting_columns.flex_suggestions();
        table.actions = true;
        render(&table)
    }

    async fn finer_than_currency(
        &self,
        db: &Db,
        scope: &Scope,
    ) -> Result<Option<bilibi_currency::TooManyDecimals>> {
        let Some(Selection {
            action: Action::Approve,
            subject: Subject::Claim(row),
            ..
        }) = &self.selection
        else {
            return Ok(None);
        };
        let Ok(typed) = self.value("approved_amount").trim().parse::<Decimal>() else {
            return Ok(None);
        };
        if typed == row.request.amount {
            return Ok(None);
        }
        let client = db.get().await?;
        let places = self
            .core
            .claims
            .places(&**client, scope, &row.request.currency)
            .await
            .map_err(|_| Error::Internal)?;
        Ok(places
            .unwrap_or(bilibi_currency::Places::UNIT_PRICE)
            .check(typed)
            .err())
    }

    pub(super) async fn review_decision(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        payload: &Value,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Ok(());
        }
        self.values = params::form_values_checked(payload, "decision", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let Some(selection) = self.selection.clone() else {
            return Ok(());
        };
        let typed_amount = self.value("approved_amount").trim();
        let parsed_amount = (!typed_amount.is_empty())
            .then(|| typed_amount.parse::<Decimal>())
            .transpose();
        let claimed_amount = match &selection.subject {
            Subject::Claim(row) => Some(row.request.amount),
            _ => None,
        };
        if selection.vote.as_ref().is_some_and(|v| v.reason_required)
            && self.value("decision_reason").trim().is_empty()
        {
            self.message(StatusKind::Error, "Enter a reason for this decision.");
        } else if matches!(selection.action, Action::Reject)
            && self.value("decision_reason").trim().is_empty()
        {
            self.message(
                StatusKind::Error,
                "Enter a reason before rejecting a claim.",
            );
        } else if matches!(selection.action, Action::Approve)
            && (parsed_amount.is_err()
                || parsed_amount
                    .as_ref()
                    .ok()
                    .and_then(|a| *a)
                    .is_some_and(|a| {
                        a <= Decimal::ZERO || claimed_amount.is_some_and(|max| a > max)
                    }))
        {
            self.message(
                StatusKind::Error,
                "Enter an amount between zero and the claimed amount.",
            );
        } else if matches!(selection.action, Action::Approve)
            && parsed_amount
                .ok()
                .flatten()
                .is_some_and(|a| claimed_amount.is_some_and(|max| a < max))
            && self.value("decision_reason").trim().is_empty()
        {
            self.message(
                StatusKind::Error,
                "Enter a reason when approving less than claimed.",
            );
        } else if let Some(finer) = self.finer_than_currency(db, scope).await? {
            self.message(StatusKind::Error, &finer.to_string());
        } else {
            self.flash = None;
            self.pending = Some(Pending {
                selection,
                values: self.values.clone(),
            });
        }
        Ok(())
    }

    pub(super) async fn confirm_decision(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        self.selection = None;
        self.values.clear();
        let Pending { selection, values } = pending;
        let company = selection.company;
        let (contract, input, message) = match (selection.action, selection.subject) {
            (action @ (Action::Approve | Action::Reject), Subject::Claim(row))
                if row.request.approval_pending =>
            {
                let approve = matches!(action, Action::Approve);
                let Some(wf_id) = row.request.approval_request else {
                    self.refused(ClaimsError::NotDecidable);
                    return Ok(());
                };
                // Keep the step and versions the reviewer opened. A newer
                // vote or route must make this one stale, never retarget it.
                let Some(target) = selection.vote.filter(|v| v.request == wf_id) else {
                    self.refused(ClaimsError::NotDecidable);
                    return Ok(());
                };
                let mut owner_input = serde_json::Map::new();
                if approve && target.final_vote {
                    if let Some(amount) = values
                        .get("approved_amount")
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        owner_input
                            .insert("approved_amount".into(), Value::String(amount.to_owned()));
                    }
                }
                (
                    "people.claims.request.decide",
                    serde_json::json!({
                        "request": target.request,
                        "stage": target.stage,
                        "seat": target.seat,
                        "version": target.version,
                        "subject_version": target.subject_version,
                        "routing_version": target.routing_version,
                        "approve": approve,
                        "reason": values.get("decision_reason").cloned().unwrap_or_default(),
                        "key": format!("claims-web:{wf_id}:{}:{}:{approve}", target.version, scope.user()),
                        "input": Value::Object(owner_input),
                    }),
                    if approve && !target.final_vote {
                        "Approval recorded."
                    } else if approve {
                        "Claim approved."
                    } else {
                        "Claim rejected."
                    },
                )
            }
            (action, subject) => {
                let mut input = serde_json::json!({"company_id": company});
                for key in ["approved_amount", "decision_reason", "payment_reference"] {
                    if let Some(value) = values.get(key).filter(|v| !v.trim().is_empty()) {
                        input[key] = Value::String(value.clone());
                    }
                }
                let (contract, message) = match (action, subject) {
                    (Action::Approve, Subject::Claim(row)) => {
                        input["request_id"] = row.request.id.into();
                        ("people.claims.request.approve", "Claim approved.")
                    }
                    (Action::Reject, Subject::Claim(row)) => {
                        input["request_id"] = row.request.id.into();
                        ("people.claims.request.reject", "Claim rejected.")
                    }
                    (Action::Reimburse, Subject::Claim(row)) => {
                        input["request_id"] = row.request.id.into();
                        (
                            "people.claims.request.reimburse",
                            "Claim marked reimbursed.",
                        )
                    }
                    (_, Subject::Currency(currency)) => {
                        input["currency"] = currency.into();
                        ("people.claims.handoff.create", "Hand-off batch created.")
                    }
                    (_, Subject::Batch(batch)) => {
                        input["batch_id"] = batch.id.into();
                        input["unpaid_count"] = batch.unpaid_count.into();
                        input["unpaid_total"] = batch.unpaid_total.to_string().into();
                        (
                            "people.claims.handoff.reimburse",
                            "Batch marked reimbursed.",
                        )
                    }
                    _ => return Ok(()),
                };
                (contract, input, message)
            }
        };
        let result = self
            .core
            .contracts
            .submit(
                db,
                &bilibi_agent_api::page::Call {
                    scope,
                    credential,
                    service: SERVICE,
                    event: "confirm",
                    contract,
                },
                input,
            )
            .await
            .map_err(crate::agent::page_error);
        match result {
            Ok(_) => self.message(StatusKind::Success, message),
            Err(error) => self.refused(error),
        }
        Ok(())
    }
}
