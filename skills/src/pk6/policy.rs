//! Bilimbi Skills.Web.PolicyLive: settings, action types and reminder runs.
//! The brief also exposes the pending reassessments and delivery ledger here.
use super::*;
use crate::{
    AssessmentInput, DueReminder, PolicyChanges, ReassessmentView, Reminder, ASSESSMENTS_SUBMIT,
    CATALOG_MANAGE, POLICY_MANAGE, REASSESSMENTS_EXECUTE, REASSESSMENTS_SUBMIT, REMINDERS_SEND,
};
use askama::Template;
use bilibi_ui::page::{LiveBody, LiveFuture, LiveInput, LiveRequest};
use serde_json::json;

struct Pending {
    company: i64,
    command: Command,
    detail: String,
}
enum Command {
    Cancel(i64),
    Perform(i64, AssessmentInput),
    Run,
    Retry,
}
impl Command {
    fn cap(&self) -> &'static str {
        match self {
            Self::Cancel(_) => REASSESSMENTS_SUBMIT,
            Self::Perform(..) => REASSESSMENTS_EXECUTE,
            _ => REMINDERS_SEND,
        }
    }
    fn verb(&self) -> &'static str {
        match self {
            Self::Cancel(_) => "Cancel request",
            Self::Perform(..) => "Perform reassessment",
            Self::Run => "Send due reminders",
            Self::Retry => "Retry failed reminders",
        }
    }
}
pub(super) struct PolicyPage {
    core: Arc<Core>,
    company: Company,
    available: bool,
    policy: Option<crate::Policy>,
    types: Vec<crate::ActionType>,
    requests: Vec<ReassessmentView>,
    due: Vec<DueReminder>,
    ledger: Vec<Reminder>,
    types_table: Table,
    requests_table: Table,
    due_table: Table,
    ledger_table: Table,
    can_types: bool,
    can_remind: bool,
    can_requests: bool,
    can_perform: bool,
    pending: Option<Pending>,
    selected_reassessment: Option<i64>,
    flash: Flash,
    policy_draft: HashMap<String, String>,
    type_draft: HashMap<String, String>,
}
impl PolicyPage {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            core,
            company: Company::new(query),
            available: false,
            policy: None,
            types: vec![],
            requests: vec![],
            due: vec![],
            ledger: vec![],
            types_table: Table::new(
                "action-types",
                "types_grid",
                &[
                    ("name", "Name"),
                    ("code", "Code"),
                    ("provider", "Provider"),
                    ("state", "Status"),
                    ("controls", "Actions"),
                ],
            )?,
            requests_table: Table::new(
                "reassessment-requests",
                "requests_grid",
                &[
                    ("employee", "Employee"),
                    ("skill", "Skill"),
                    ("reason", "Reason"),
                    ("due", "Due"),
                    ("controls", "Actions"),
                ],
            )?,
            due_table: Table::new(
                "reminders-due",
                "due_grid",
                &[
                    ("rule", "Rule"),
                    ("employee", "Employee"),
                    ("skill", "Skill"),
                    ("action", "Action"),
                    ("due", "Due"),
                    ("recipients", "Recipients"),
                ],
            )?,
            ledger_table: Table::new(
                "reminders-ledger",
                "ledger_grid",
                &[
                    ("rule", "Rule"),
                    ("employee", "Employee"),
                    ("skill", "Skill"),
                    ("action", "Action"),
                    ("period", "Period"),
                    ("recipient", "Recipient account"),
                    ("state", "Status"),
                    ("failure", "Failure"),
                    ("sent", "Sent at"),
                ],
            )?,
            can_types: false,
            can_remind: false,
            can_requests: false,
            can_perform: false,
            pending: None,
            selected_reassessment: None,
            flash: Flash::default(),
            policy_draft: HashMap::new(),
            type_draft: HashMap::new(),
        })
    }
    pub(super) async fn load(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        changed: bool,
    ) -> Result<()> {
        self.company
            .load(db, &self.core, scope, POLICY_MANAGE)
            .await?;
        self.available = false;
        self.policy = None;
        self.types.clear();
        self.requests.clear();
        self.due.clear();
        self.ledger.clear();
        self.can_types = false;
        self.can_remind = false;
        self.can_requests = false;
        self.can_perform = false;
        if let Some(c) = self.company.selected.as_ref() {
            match self.core.skills.policy(db, scope, c.id).await {
                Ok(p) => {
                    self.policy = Some(p);
                    self.available = true;
                }
                Err(e) => self.flash.error(&message(&e)),
            }
            if self.available {
                self.can_types = self
                    .company
                    .allowed(db, &self.core, scope, CATALOG_MANAGE)
                    .await;
                self.can_remind = self
                    .company
                    .allowed(db, &self.core, scope, REMINDERS_SEND)
                    .await;
                self.can_requests = self
                    .company
                    .allowed(db, &self.core, scope, REASSESSMENTS_SUBMIT)
                    .await
                    || self
                        .company
                        .allowed(db, &self.core, scope, REASSESSMENTS_EXECUTE)
                        .await;
                self.can_perform = self
                    .company
                    .allowed(db, &self.core, scope, REASSESSMENTS_EXECUTE)
                    .await
                    && self
                        .company
                        .allowed(db, &self.core, scope, ASSESSMENTS_SUBMIT)
                        .await;
                self.types = self
                    .core
                    .skills
                    .list_action_types(db, scope, c.id)
                    .await
                    .unwrap_or_default();
                if self.can_requests {
                    self.requests = self
                        .core
                        .skills
                        .pending_reassessments(db, scope, c.id)
                        .await
                        .unwrap_or_default();
                }
                if self.can_remind {
                    self.due = self
                        .core
                        .skills
                        .due_reminders(db, scope, c.id, None)
                        .await
                        .unwrap_or_default();
                    self.ledger = self
                        .core
                        .skills
                        .reminder_ledger(db, scope, c.id, 300)
                        .await
                        .unwrap_or_default();
                }
            }
        }
        if !self.available {
            self.pending = None;
        }
        if changed {
            self.types_table.load(&self.types, |t| t.id.to_string());
            self.requests_table
                .load(&self.requests, |r| r.request.id.to_string());
            self.due_table.load(&self.due, |r| {
                format!("{}-{}-{:?}", r.rule, r.skill_id, r.employee_id)
            });
            self.ledger_table.load(&self.ledger, |r| r.id.to_string());
        }
        Ok(())
    }
    async fn authorize(&mut self, db: &bilibi_database::Db, scope: &Scope, cap: &str) -> bool {
        let previously_allowed = match cap {
            CATALOG_MANAGE => self.can_types,
            REMINDERS_SEND => self.can_remind,
            REASSESSMENTS_SUBMIT | REASSESSMENTS_EXECUTE => self.can_requests,
            ASSESSMENTS_SUBMIT => self.can_perform,
            _ => self.available,
        };
        let ok = self
            .company
            .allowed(db, &self.core, scope, POLICY_MANAGE)
            .await
            && (self.company.allowed(db, &self.core, scope, cap).await
                || (cap == REASSESSMENTS_SUBMIT
                    && self
                        .company
                        .allowed(db, &self.core, scope, REASSESSMENTS_EXECUTE)
                        .await));
        if !ok {
            self.pending = None;
            self.flash.error(if previously_allowed {
                "You no longer have permission to change this company's skills policy."
            } else {
                "You cannot change this company's skills policy."
            });
        }
        ok
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        match text(payload, "type") {
            "clear-flash" => self.flash.clear(payload),
            "types_grid" => self.types_table.event(payload)?,
            "requests_grid" => self.requests_table.event(payload)?,
            "due_grid" => self.due_table.event(payload)?,
            "ledger_grid" => self.ledger_table.event(payload)?,
            "dismiss_confirm" => self.pending = None,
            "hide_reassessment" => self.selected_reassessment = None,
            "show_reassessment" => {
                self.load(db, scope, false).await?;
                self.selected_reassessment = id(payload, "id").filter(|id| {
                    self.can_perform && self.requests.iter().any(|r| r.request.id == *id)
                });
                return Ok(false);
            }
            "select_company" => {
                self.company.id = id(payload, "company_id");
                self.pending = None;
                self.selected_reassessment = None;
                self.policy_draft.clear();
                self.type_draft.clear();
                return Ok(true);
            }
            "save_policy" => {
                if !self.authorize(db, scope, POLICY_MANAGE).await {
                    return Ok(true);
                }
                for (name, _, _, _) in FIELDS {
                    self.policy_draft.insert(
                        (*name).into(),
                        text(payload, &format!("policy[{name}]"))
                            .chars()
                            .take(32)
                            .collect(),
                    );
                }
                let c = self.company.id.unwrap_or_default();
                let result = match self.policy_changes() {
                    Ok(v) => {
                        self.core.submit(db, scope, credential, "save_policy", "people.skills.policy.update", json!({
                            "company_id": c, "reassessment_due_days": v.reassessment_due_days,
                            "default_reassessment_months": v.default_reassessment_months, "reminder_window_days": v.reminder_window_days,
                            "backup_minimum": v.backup_minimum, "multiplier_critical": v.multiplier_critical,
                            "multiplier_essential": v.multiplier_essential, "multiplier_development": v.multiplier_development,
                        })).await
                    }
                    Err(e) => Err(e),
                };
                if policy_result(&mut self.flash, result, "Skills policy saved.") {
                    self.policy_draft.clear();
                }
                return Ok(true);
            }
            "create_action_type" => {
                if !self.authorize(db, scope, CATALOG_MANAGE).await {
                    return Ok(true);
                }
                self.type_draft = HashMap::from([
                    (
                        "code".into(),
                        text(payload, "type[code]").chars().take(81).collect(),
                    ),
                    (
                        "name".into(),
                        text(payload, "type[name]").chars().take(161).collect(),
                    ),
                    (
                        "requires_provider".into(),
                        text(payload, "type[requires_provider]").into(),
                    ),
                ]);
                let body = json!({
                    "company_id": self.company.id.unwrap_or_default(),
                    "code": self.type_draft["code"],
                    "name": self.type_draft["name"],
                    "requires_provider": self.type_draft["requires_provider"] == "true",
                });
                if policy_result(
                    &mut self.flash,
                    self.core
                        .submit(
                            db,
                            scope,
                            credential,
                            "create_action_type",
                            "people.skills.action_type.create",
                            body,
                        )
                        .await,
                    "Action type added.",
                ) {
                    self.type_draft.clear();
                }
                return Ok(true);
            }
            "toggle_action_type" => {
                if !self.authorize(db, scope, CATALOG_MANAGE).await {
                    return Ok(true);
                }
                let active = match text(payload, "active") {
                    "true" => true,
                    "false" => false,
                    _ => {
                        self.flash.error("Check the entered values.");
                        return Ok(false);
                    }
                };
                self.load(db, scope, false).await?;
                let Some(t) = self.types.iter().find(|t| Some(t.id) == id(payload, "id")) else {
                    self.flash.error("That record is not available to you.");
                    return Ok(false);
                };
                policy_result(
                    &mut self.flash,
                    self.core.submit(
                        db, scope, credential, "toggle_action_type", "people.skills.action_type.set_active",
                        json!({"company_id": self.company.id.unwrap_or_default(), "action_type_id": t.id, "active": active}),
                    ).await,
                    "Action type updated.",
                );
                return Ok(true);
            }
            "cancel_reassessment" | "perform_reassessment" => {
                let perform = text(payload, "type") == "perform_reassessment";
                if !self
                    .authorize(
                        db,
                        scope,
                        if perform {
                            REASSESSMENTS_EXECUTE
                        } else {
                            REASSESSMENTS_SUBMIT
                        },
                    )
                    .await
                {
                    return Ok(true);
                }
                if perform && !self.authorize(db, scope, ASSESSMENTS_SUBMIT).await {
                    return Ok(true);
                }
                self.load(db, scope, false).await?;
                let Some(r) = self
                    .requests
                    .iter()
                    .find(|r| Some(r.request.id) == id(payload, "id"))
                else {
                    self.flash.error("That item is no longer pending.");
                    return Ok(false);
                };
                let command = if perform {
                    let Ok(level) = text(payload, "assessed_level").parse::<i32>() else {
                        self.flash.error("Check the entered values.");
                        return Ok(false);
                    };
                    let evidence = text(payload, "evidence");
                    if evidence.trim().is_empty() {
                        self.flash.error("Evidence is required.");
                        return Ok(false);
                    }
                    let Ok(assessed_on) = date(text(payload, "assessed_on")) else {
                        self.flash.error("Check the entered values.");
                        return Ok(false);
                    };
                    Command::Perform(
                        r.request.id,
                        AssessmentInput {
                            assessed_level: level,
                            evidence: evidence.chars().take(2001).collect(),
                            assessed_on,
                            ..AssessmentInput::default()
                        },
                    )
                } else {
                    Command::Cancel(r.request.id)
                };
                self.pending = Some(Pending {
                    company: self.company.id.unwrap_or_default(),
                    command,
                    detail: format!(
                        "{} · {} · {}",
                        r.employee_name,
                        r.skill_name.as_deref().unwrap_or_default(),
                        r.request.reason
                    ),
                });
            }
            "run_reminders" | "retry_reminders" => {
                if !self.authorize(db, scope, REMINDERS_SEND).await {
                    return Ok(true);
                }
                let run = text(payload, "type") == "run_reminders";
                self.pending=Some(Pending {company:self.company.id.unwrap_or_default(),command:if run{Command::Run}else{Command::Retry},detail:if run{"Queue due reminders as your account. Sent reminders are not sent again in the same period."}else{"Retry eligible failed or interrupted reminders in the current period."}.into()});
            }
            "confirm" => {
                if let Some(p) = self.pending.take() {
                    if Some(p.company) != self.company.id
                        || !self.authorize(db, scope, p.command.cap()).await
                    {
                        return Ok(true);
                    }
                    match p.command {
                        Command::Cancel(id) => {
                            let (ev, op) = if self
                                .company
                                .allowed(db, &self.core, scope, REASSESSMENTS_EXECUTE)
                                .await
                            {
                                (
                                    "cancel_reassessment_managed",
                                    "people.skills.reassessment.cancel_managed",
                                )
                            } else {
                                ("cancel_reassessment", "people.skills.reassessment.cancel")
                            };
                            policy_result(
                                &mut self.flash,
                                self.core
                                    .submit(
                                        db,
                                        scope,
                                        credential,
                                        ev,
                                        op,
                                        json!({"company_id": p.company, "request_id": id}),
                                    )
                                    .await,
                                "Reassessment request cancelled.",
                            );
                        }
                        Command::Perform(id, input) => {
                            if self.authorize(db, scope, ASSESSMENTS_SUBMIT).await {
                                let body = json!({
                                    "company_id": p.company, "request_id": id, "assessed_level": input.assessed_level,
                                    "evidence": input.evidence, "assessed_on": input.assessed_on.map(|d| d.to_string()),
                                    "valid_until": input.valid_until.map(|d| d.to_string()), "method": input.method, "notes": input.notes,
                                });
                                policy_result(
                                    &mut self.flash,
                                    self.core
                                        .submit(
                                            db,
                                            scope,
                                            credential,
                                            "perform_reassessment",
                                            "people.skills.reassessment.perform",
                                            body,
                                        )
                                        .await,
                                    "Reassessment submitted.",
                                );
                            }
                        }
                        Command::Run => {
                            policy_result(
                                &mut self.flash,
                                self.core
                                    .submit(
                                        db,
                                        scope,
                                        credential,
                                        "run_reminders",
                                        "people.skills.reminders.enqueue",
                                        json!({"company_id": p.company}),
                                    )
                                    .await,
                                "Reminders queued.",
                            );
                        }
                        Command::Retry => {
                            policy_result(
                                &mut self.flash,
                                self.core
                                    .submit(
                                        db,
                                        scope,
                                        credential,
                                        "retry_reminders",
                                        "people.skills.reminders.retry",
                                        json!({"company_id": p.company}),
                                    )
                                    .await,
                                "Failed reminders retried.",
                            );
                        }
                    }
                }
                return Ok(true);
            }
            _ => self.flash.error("That could not be done."),
        }
        Ok(false)
    }
    fn policy_changes(&self) -> crate::Result<PolicyChanges> {
        let v = |key: &str| {
            self.policy_draft
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .ok_or(SkillsError::InvalidPolicy)
        };
        Ok(PolicyChanges {
            reassessment_due_days: Some(v("reassessment_due_days")?),
            default_reassessment_months: Some(v("default_reassessment_months")?),
            reminder_window_days: Some(v("reminder_window_days")?),
            backup_minimum: Some(v("backup_minimum")?),
            multiplier_critical: Some(v("multiplier_critical")?),
            multiplier_essential: Some(v("multiplier_essential")?),
            multiplier_development: Some(v("multiplier_development")?),
        })
    }
    fn policy_form(&self) -> Result<Html> {
        let Some(p) = &self.policy else {
            return Ok(Html::EMPTY);
        };
        let values = [
            p.reassessment_due_days,
            p.default_reassessment_months,
            p.reminder_window_days,
            p.backup_minimum,
            p.multiplier_critical,
            p.multiplier_essential,
            p.multiplier_development,
        ];
        let fields = FIELDS
            .iter()
            .zip(values)
            .map(|((key, label, min, max), value)| {
                let text = self
                    .policy_draft
                    .get(*key)
                    .cloned()
                    .unwrap_or_else(|| value.to_string());
                let mut f = field(&format!("policy[{key}]"), label)
                    .kind(InputKind::Number)
                    .attr("min", &min.to_string())
                    .attr("max", &max.to_string())
                    .required()
                    .value(&text);
                if self.policy_draft.contains_key(*key)
                    && !text
                        .parse::<i64>()
                        .is_ok_and(|v| (*min..=*max).contains(&v))
                {
                    f = f.error(format!("Enter a whole number from {min} to {max}."));
                }
                f
            })
            .collect();
        section(
            "skills-policy",
            "Policy",
            form_with_class(
                "skills-policy-form",
                "save_policy",
                company_fields(self.company.id, fields),
                "Save policy",
                "grid gap-2",
            )?,
        )
    }
    fn types(&self) -> Result<Html> {
        let rows = self
            .types
            .iter()
            .map(|t| {
                Ok(row("action-type", t.id)
                    .slot("name", Html::text(&t.name))
                    .slot("code", Html::text(&t.code))
                    .slot(
                        "provider",
                        Html::text(if t.requires_provider {
                            "Needs a provider"
                        } else {
                            ""
                        }),
                    )
                    .slot(
                        "state",
                        Html::text(if t.active { "Active" } else { "Inactive" }),
                    )
                    .slot(
                        "controls",
                        if self.can_types {
                            type_toggle(t)?
                        } else {
                            Html::EMPTY
                        },
                    ))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut body = self.types_table.render(
            "Development action types",
            rows,
            "No action types yet. Actions cannot be proposed until one is added.",
        )?;
        if self.can_types {
            body.push(&form(
                "action-type-form",
                "create_action_type",
                company_fields(
                    self.company.id,
                    vec![
                        field("type[code]", "Type code")
                            .required()
                            .attr("maxlength", "80")
                            .value(self.type_draft.get("code").cloned().unwrap_or_default()),
                        field("type[name]", "Type name")
                            .required()
                            .attr("maxlength", "160")
                            .value(self.type_draft.get("name").cloned().unwrap_or_default()),
                        field("type[requires_provider]", "Needs a trainer or provider")
                            .kind(InputKind::Checkbox)
                            .checked(
                                self.type_draft
                                    .get("requires_provider")
                                    .is_some_and(|s| s == "true"),
                            ),
                    ],
                ),
                "Add type",
            )?);
        }
        section("skills-action-types", "Development action types", body)
    }
    fn requests(&self) -> Result<Html> {
        if !self.can_requests {
            return Ok(Html::EMPTY);
        }
        let rows = self
            .requests
            .iter()
            .map(|r| {
                let mut controls = button("cancel_reassessment", "Cancel", r.request.id)?;
                if self.can_perform {
                    if self.requests_table.compact() {
                        controls.push(&button(
                            "show_reassessment",
                            "Perform reassessment",
                            r.request.id,
                        )?);
                    } else {
                        controls.push(&reassessment_form(r)?);
                    }
                }
                Ok(row("reassessment-request", r.request.id)
                    .slot("employee", Html::text(&r.employee_name))
                    .slot(
                        "skill",
                        Html::text(r.skill_name.as_deref().unwrap_or_default()),
                    )
                    .slot("reason", Html::text(&r.request.reason))
                    .slot(
                        "due",
                        Html::text(&r.request.due_on.map(|d| d.to_string()).unwrap_or_default()),
                    )
                    .slot("controls", controls))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut body = section(
            "skills-reassessments",
            "Reassessment requests",
            self.requests_table.render(
                "Reassessment requests",
                rows,
                "No reassessment requests are waiting.",
            )?,
        )?;
        if self.requests_table.compact() && self.can_perform {
            if let Some(r) = self
                .selected_reassessment
                .and_then(|id| self.requests.iter().find(|r| r.request.id == id))
            {
                let mut detail = record_facts(
                    "reassessment-detail-facts",
                    &[
                        ("Employee", r.employee_name.clone()),
                        ("Skill", r.skill_name.clone().unwrap_or_default()),
                        ("Reason", r.request.reason.clone()),
                    ],
                )?;
                detail.push(&reassessment_form(r)?);
                detail.push(&button("hide_reassessment", "Close", r.request.id)?);
                body.push(&section(
                    &format!("reassessment-detail-{}", r.request.id),
                    "Reassessment",
                    detail,
                )?);
            }
        }
        Ok(body)
    }

    fn reminders(&self) -> Result<Html> {
        if !self.can_remind {
            return Ok(Html::EMPTY);
        }
        let rows = self
            .due
            .iter()
            .enumerate()
            .map(|(i, r)| {
                row("reminder-due", i as i64)
                    .slot("rule", Html::text(&label(&r.rule)))
                    .slot(
                        "employee",
                        Html::text(&r.employee_id.map(|id| id.to_string()).unwrap_or_default()),
                    )
                    .slot("skill", Html::text(&r.skill_id.to_string()))
                    .slot(
                        "action",
                        Html::text(&r.action_id.map(|id| id.to_string()).unwrap_or_default()),
                    )
                    .slot("due", Html::text(&r.due_on.to_string()))
                    .slot(
                        "recipients",
                        Html::text(&if r.recipients.is_empty() {
                            "no one to tell".into()
                        } else {
                            format!("{} to tell", r.recipients.len())
                        }),
                    )
            })
            .collect();
        let mut body = self
            .due_table
            .render("Due reminders", rows, "Nothing is due today.")?;
        body.push(&button("run_reminders", "Send due reminders", 0)?);
        body.push(&button("retry_reminders", "Retry failed reminders", 0)?);
        let mut result = section("skills-reminders", "Reminders", body)?;
        let rows = self
            .ledger
            .iter()
            .map(|r| {
                row("reminder", r.id)
                    .slot("rule", Html::text(&label(&r.rule)))
                    .slot(
                        "employee",
                        Html::text(&r.employee_id.map(|id| id.to_string()).unwrap_or_default()),
                    )
                    .slot("skill", Html::text(&r.skill_id.to_string()))
                    .slot(
                        "action",
                        Html::text(&r.action_id.map(|id| id.to_string()).unwrap_or_default()),
                    )
                    .slot("period", Html::text(&r.period_key))
                    .slot("recipient", Html::text(&r.recipient_user_id.to_string()))
                    .slot("state", Html::text(&label(&r.state)))
                    .slot(
                        "failure",
                        Html::text(r.failure.as_deref().unwrap_or_default()),
                    )
                    .slot(
                        "sent",
                        Html::text(&r.sent_at.map(|d| d.to_string()).unwrap_or_default()),
                    )
            })
            .collect();
        result.push(&section(
            "skills-reminder-ledger",
            "Reminder ledger",
            self.ledger_table.render(
                "Reminder ledger (latest 300)",
                rows,
                "No reminders have been recorded.",
            )?,
        )?);
        Ok(result)
    }
    pub(super) fn render(&self) -> Result<String> {
        let body = if self.company.selected.is_none() {
            render(
                &EmptyState::missing("No active company is available for skills policy.", "")
                    .id("skills-policy-no-company"),
            )?
        } else if !self.available {
            render(
                &EmptyState::missing(
                    "Skills policy is unavailable while this company's workforce is not current.",
                    "",
                )
                .id("skills-policy-unavailable"),
            )?
        } else {
            render(&PolicyLayout {
                policy: self.policy_form()?,
                types: self.types()?,
                requests: self.requests()?,
                reminders: self.reminders()?,
            })?
        };
        let confirmation = if let Some(p) = &self.pending {
            confirm(
                true,
                &self.company,
                &format!("{}?", p.command.verb()),
                &p.detail,
                p.command.verb(),
            )?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            page_id: "skills-policy-page",
            title: "Skills policy",
            subtitle: self
                .company
                .selected
                .as_ref()
                .map(|c| format!("{} · Assessment, priority and reminder settings", c.name))
                .unwrap_or_default(),
            has_company: !self.company.companies.is_empty(),
            company_form: "skills-policy-company-form",
            company: self.company.field("skills-policy"),
            body,
            confirm: confirmation,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}
const FIELDS: &[(&str, &str, i64, i64)] = &[
    (
        "reassessment_due_days",
        "Days a reassessment request stays open",
        1,
        365,
    ),
    (
        "default_reassessment_months",
        "Default months between assessments",
        1,
        120,
    ),
    (
        "reminder_window_days",
        "Days before validity ends to remind",
        0,
        365,
    ),
    (
        "backup_minimum",
        "Holders needed to cover a critical skill",
        1,
        100,
    ),
    (
        "multiplier_critical",
        "Critical priority multiplier",
        0,
        100,
    ),
    (
        "multiplier_essential",
        "Essential priority multiplier",
        0,
        100,
    ),
    (
        "multiplier_development",
        "Development priority multiplier",
        0,
        100,
    ),
];
impl LiveState<Scope, Error> for PolicyPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let changed = match request.input {
                LiveInput::Event(p) => {
                    self.event(request.db, request.scope, request.credential, p)
                        .await?
                }
                LiveInput::Params(q) => {
                    self.company.id = params::positive_id(q.get("company_id").map(String::as_str));
                    self.pending = None;
                    self.selected_reassessment = None;
                    self.policy_draft.clear();
                    self.type_draft.clear();
                    true
                }
                LiveInput::Refresh => true,
            };
            self.load(request.db, request.scope, changed).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self.company.query(),
                rows: self.types.len() + self.requests.len() + self.ledger.len(),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(askama::Template)]
#[template(path = "pk6_policy_layout.html")]
struct PolicyLayout {
    policy: Html,
    types: Html,
    requests: Html,
    reminders: Html,
}

// Match PolicyLive's refusal when a grant changes between the page check and
// the facade's transaction check.
fn policy_result<T>(flash: &mut Flash, result: crate::Result<T>, success: &str) -> bool {
    if matches!(&result, Err(SkillsError::Unauthorized)) {
        flash.error("You no longer have permission to change this company's skills policy.");
        false
    } else {
        flash.result(result, success)
    }
}

fn type_toggle(kind: &crate::ActionType) -> Result<Html> {
    let id = format!("toggle-action-type-{}", kind.id);
    let mut body = render(&hidden("id", kind.id).id(format!("{id}-id")))?;
    body.push(&render(
        &field("active", "")
            .id(format!("{id}-active"))
            .kind(InputKind::Hidden)
            .value((!kind.active).to_string()),
    )?);
    body.push(&render(&Button {
        button_type: "submit",
        body: Html::text(if kind.active {
            "Deactivate"
        } else {
            "Reactivate"
        }),
        ..Button::default()
    })?);
    render(&Form {
        id: &id,
        event: "toggle_action_type",
        change: false,
        class: "inline",
        body,
        actions: Html::EMPTY,
    })
}

fn reassessment_form(r: &ReassessmentView) -> Result<Html> {
    form(
        &format!("reassessment-form-{}", r.request.id),
        "perform_reassessment",
        vec![
            hidden("id", r.request.id),
            field("assessed_level", "Assessed level")
                .id(format!("reassessment-level-{}", r.request.id))
                .kind(InputKind::Number)
                .attr("min", "0")
                .attr("max", "20")
                .required(),
            field("evidence", "Evidence")
                .id(format!("reassessment-evidence-{}", r.request.id))
                .attr("maxlength", "2000")
                .required(),
            field("assessed_on", "Assessed on")
                .id(format!("reassessment-date-{}", r.request.id))
                .kind(InputKind::Date)
                .value(crate::assessments::today().to_string()),
        ],
        "Perform reassessment",
    )
}
