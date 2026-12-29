//! Claim submission mirrors Bilimbi People Claims.Web.MyClaimsLive. Its unpaged lists
//! use FlexTable column controls; no sort/filter/page controls exist in Bilimbi.
use crate::{
    Claims, ClaimsError, FieldError, NewRequest, OpenClaimType, Request, SelfEmployee, SUBMIT,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    choices, params, BuiltinColumn, Button, ButtonVariant, ConfirmDialog, EmptyState, ErrorSummary,
    Field, FlashMap, FlexRow, FlexTable, Html, InputKind, ListColumns, ListSpec, ListState,
    StatusKind, TableEmpty, NO_FLASH,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

const UNAVAILABLE: &str = "You are not a working employee of this company.";
const NO_PERMISSION_ACTION: &str = "submit claims";

#[derive(Template)]
#[template(path = "submission.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    available: bool,
    open_types: [Html; 1],
    fields: Vec<Field>,
    possible_duplicate: bool,
    duplicate_field: Field,
    submit: Html,
    submit_event: &'static str,
    errors: Html,
    confirmation: Html,
}
pub(super) struct Submission {
    claims: Arc<Claims>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
    company: Option<i64>,
    requires_approval: bool,
    employee: Option<SelfEmployee>,
    open: Vec<OpenClaimType>,
    requests: Vec<Request>,
    form: HashMap<String, String>,
    errors: Vec<FieldError>,
    possible_duplicate: bool,
    /// Only the selection proven to be an own submitted claim is retained.
    pending_withdraw: Option<i64>,
    pending_record: Option<(NewRequest, String)>,
    open_columns: ListColumns,
    list: ListState,
    flash: Option<(StatusKind, String)>,
}
impl Submission {
    pub(super) fn new(
        claims: Arc<Claims>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            claims,
            contracts,
            company: None,
            requires_approval: false,
            employee: None,
            open: vec![],
            requests: vec![],
            form: HashMap::new(),
            errors: vec![],
            possible_duplicate: false,
            pending_withdraw: None,
            pending_record: None,
            open_columns: columns(
                "my-claims-open-types",
                &[
                    ("type", "Type"),
                    ("category", "Category"),
                    ("currency", "Currency"),
                    ("limits", "Limits"),
                    ("receipt", "Receipt rule"),
                ],
            )?,
            list: list_state(query)?,
            flash: None,
        })
    }
    fn clear_private(&mut self) {
        self.requires_approval = false;
        self.employee = None;
        self.open.clear();
        self.requests.clear();
        self.pending_withdraw = None;
        self.pending_record = None;
        self.form.clear();
        self.errors.clear();
        self.possible_duplicate = false;
    }
    pub(super) async fn load(
        &mut self,
        db: &Db,
        scope: &Scope,
        requires_approval: bool,
    ) -> Result<()> {
        // This company comes only from the signed-in account, never from an event.
        let desk = scope.current_company().map(|id| id.get());
        if desk != self.company {
            self.clear_private();
            self.company = desk;
        }
        if requires_approval {
            self.pending_record = None;
        }
        let Some(company) = self.company else {
            self.clear_private();
            return Ok(());
        };
        let result = async {
            let employee = self
                .claims
                .self_service_employee(db, scope, company)
                .await?;
            let open = {
                let client = db.get().await.map_err(Error::from)?;
                let date = self.form.get("incurred_on").and_then(|v| v.parse().ok());
                self.claims
                    .self_open_claim_types_on(&**client, scope, company, date)
                    .await?
            };
            let requests = self.claims.self_requests(db, scope, company).await?;
            Ok::<_, ClaimsError>((employee, open, requests))
        }
        .await;
        match result {
            Ok((employee, open, requests)) => {
                if self
                    .employee
                    .as_ref()
                    .is_some_and(|old| old.id != employee.id)
                {
                    self.clear_private();
                }
                if self.open != open {
                    self.open_columns
                        .load(&open, |t| t.claim_type.id.to_string());
                }
                self.requires_approval = requires_approval;
                self.employee = Some(employee);
                self.open = open;
                self.requests = requests;
            }
            Err(ClaimsError::Failed(error)) => return Err(error),
            Err(_) => self.clear_private(),
        }
        Ok(())
    }
    fn flash(&mut self, kind: StatusKind, message: impl Into<String>) {
        self.flash = Some((kind, message.into()));
    }
    pub(super) async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "clear-flash" {
            if self
                .flash
                .as_ref()
                .is_some_and(|(k, _)| Some(k.name()) == payload.get("key").and_then(Value::as_str))
            {
                self.flash = None;
            }
            return Ok(());
        }
        if kind == "claim_choices" {
            if self.employee.is_some() {
                self.update_form(payload);
                self.errors.clear();
            }
            return Ok(());
        }
        if kind == "open_types_grid" {
            self.open_columns.handle(
                &params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?,
            );
            return Ok(());
        }
        if kind == "cancel_record" {
            self.pending_record = None;
            return Ok(());
        }
        if kind == "cancel_withdraw" {
            self.pending_withdraw = None;
            return Ok(());
        }
        if !matches!(
            kind,
            "submit_claim"
                | "record_claim"
                | "confirm_record"
                | "withdraw_claim"
                | "confirm_withdraw"
        ) {
            return Err(Error::Invalid);
        }
        // Recheck before parsing write input, then the facade rechecks under its locks.
        let target = if let Some(company) = self.company {
            let client = db.get().await?;
            match authorization::authorize_company(&**client, scope, company, SUBMIT).await {
                Ok(company) => Some(company),
                Err(bilibi_people_workforce::WorkforceError::Failed(error)) => return Err(error),
                Err(_) => None,
            }
        } else {
            None
        };
        if target.is_none() || self.employee.is_none() {
            self.pending_record = None;
            self.pending_withdraw = None;
            self.flash(
                StatusKind::Error,
                if target.is_some() || self.company.is_none() {
                    UNAVAILABLE.to_owned()
                } else {
                    bilibi_ui::forbidden(NO_PERMISSION_ACTION)
                },
            );
            return Ok(());
        }
        let Some(target) = target else {
            return Ok(());
        };
        let company = target.id;
        match kind {
            "submit_claim" | "record_claim" | "confirm_record" => {
                self.pending_withdraw = None;
                self.errors.clear();
                let expected_approval = kind == "submit_claim";
                if kind != "confirm_record" {
                    self.update_form(payload);
                    let date = self.form.get("incurred_on").and_then(|v| v.parse().ok());
                    let client = db.get().await?;
                    match self
                        .claims
                        .self_open_claim_types_on(&**client, scope, company, date)
                        .await
                    {
                        Ok(types) => {
                            self.open_columns
                                .load(&types, |t| t.claim_type.id.to_string());
                            self.open = types;
                        }
                        Err(ClaimsError::Failed(error)) => return Err(error),
                        Err(error) => {
                            self.flash(StatusKind::Error, refusal(&error));
                            return Ok(());
                        }
                    }
                }
                if expected_approval != self.requires_approval {
                    self.pending_record = None;
                    self.flash(
                        StatusKind::Error,
                        ClaimsError::ApprovalModeChanged.to_string(),
                    );
                    return Ok(());
                }
                let input = if kind == "confirm_record" {
                    let Some((input, _)) = self.pending_record.take() else {
                        self.flash(StatusKind::Error, "Review the claim again.");
                        return Ok(());
                    };
                    Ok(input)
                } else {
                    self.pending_record = None;
                    parse_request(&self.form).map_err(ClaimsError::Invalid)
                };
                let result = match input {
                    Ok(input) if kind == "record_claim" => {
                        let client = db.get().await?;
                        match self.claims.checked_request(&**client, scope, &input).await {
                            Ok(input) => {
                                let Some(ty) = self.open.iter().find(|t| t.claim_type.id == input.claim_type_id) else {
                                    self.flash(StatusKind::Error, refusal(&ClaimsError::ClaimTypeUnavailable));
                                    return Ok(());
                                };
                                if ty.policy.currency != input.currency {
                                    self.flash(StatusKind::Error, "Check the amount in the new currency.");
                                    return Ok(());
                                }
                                let detail = format!("{} · {} · {} · {} {}", target.name,
                                    ty.claim_type.name, input.incurred_on, input.amount, input.currency);
                                self.pending_record = Some((input, detail));
                                return Ok(());
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Ok(input) => self.contracts.submit(db, &bilibi_agent_api::page::Call {
                        scope, credential, service: crate::operations_web::SERVICE,
                        event: kind, contract: "people.claims.request.submit"
                    }, serde_json::json!({
                        "company_id":company,"claim_type_id":input.claim_type_id,
                        "incurred_on":input.incurred_on.to_string(),"amount":input.amount.to_string(),
                        "currency":input.currency,"description":input.description.unwrap_or_default(),
                        "receipt_number":input.receipt_number.unwrap_or_default(),
                        "confirm_duplicate":input.confirm_duplicate, "requires_approval":expected_approval
                    })).await.map_err(crate::agent::page_error),
                    Err(error) => Err(error),
                };
                match result {
                    Ok(saved) => {
                        self.form.clear();
                        self.possible_duplicate = false;
                        self.flash(
                            StatusKind::Success,
                            if saved["result"]["status"] == "submitted" {
                                "Claim submitted."
                            } else {
                                "Claim recorded."
                            },
                        );
                    }
                    Err(error) => {
                        self.possible_duplicate = matches!(error, ClaimsError::PossibleDuplicate);
                        if let ClaimsError::Invalid(errors) = &error {
                            self.errors = errors.clone();
                        }
                        self.flash(StatusKind::Error, refusal(&error));
                    }
                }
            }
            "withdraw_claim" => {
                self.pending_record = None;
                let id = params::positive_id(
                    payload
                        .get("value")
                        .or_else(|| payload.get("id"))
                        .and_then(Value::as_str),
                );
                self.pending_withdraw = id.filter(|id| {
                    self.requests
                        .iter()
                        .any(|r| r.id == *id && r.status == "submitted")
                });
                if self.pending_withdraw.is_none() {
                    self.flash(StatusKind::Error, "This claim cannot be withdrawn.");
                }
            }
            "confirm_withdraw" => {
                if let Some(id) = self.pending_withdraw.take() {
                    match self
                        .contracts
                        .submit(
                            db,
                            &bilibi_agent_api::page::Call {
                                scope,
                                credential,
                                service: crate::operations_web::SERVICE,
                                event: "confirm_withdraw",
                                contract: "people.claims.request.withdraw",
                            },
                            serde_json::json!({"company_id":company,"request_id":id}),
                        )
                        .await
                        .map_err(crate::agent::page_error)
                    {
                        Ok(_) => self.flash(StatusKind::Success, "Claim withdrawn."),
                        Err(error) => self.flash(
                            StatusKind::Error,
                            match error {
                                ClaimsError::Unauthorized | ClaimsError::NotLinked => {
                                    refusal(&error)
                                }
                                _ => "This claim cannot be withdrawn.".into(),
                            },
                        ),
                    }
                } else {
                    self.flash(StatusKind::Error, "This claim cannot be withdrawn.");
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
    pub(super) fn render(&self) -> Result<Html> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Info => flash.info = message,
                StatusKind::Warning => flash.warning = message,
            }
        }
        let open_rows = self
            .open
            .iter()
            .map(|t| {
                FlexRow::new(t.claim_type.id.to_string())
                    .slot("type", Html::text(&t.claim_type.name))
                    .slot("category", Html::text(&t.category_name))
                    .slot("currency", Html::text(&t.policy.currency))
                    .slot("limits", Html::text(&limits(t)))
                    .slot("receipt", Html::text(&receipt_rule(t)))
            })
            .collect();
        let fields = self.fields();
        let mut summary = ErrorSummary::new("my-claims-errors");
        for field in &fields {
            for error in &field.errors {
                summary.push(
                    &field.id,
                    bilibi_ui::forms::error_sentence(&field.label, error),
                );
            }
        }
        let confirmation = if let Some((_, detail)) = &self.pending_record {
            render(&ConfirmDialog {
                id: "claim-record-confirm",
                consequence: "Record this claim for payment?",
                detail,
                confirm: "Record claim",
                working: "Recording…",
                confirm_event: "confirm_record",
                cancel_event: "cancel_record",
            })?
        } else if let Some(id) = self.pending_withdraw {
            render(&ConfirmDialog {
                id: "my-claims-withdraw-confirm",
                consequence: "Withdraw this claim?",
                detail: &format!("Claim #{id} will be withdrawn. This cannot be undone."),
                confirm: "Withdraw",
                working: "Withdrawing…",
                confirm_event: "confirm_withdraw",
                cancel_event: "cancel_withdraw",
            })?
        } else {
            Html::EMPTY
        };
        render(&View {
            flash,
            available: self.employee.is_some(),
            open_types: [table(
                &self.open_columns,
                "open_types_grid",
                "Open claim types",
                open_rows,
                "No claim types cover this date.",
                "my-claims-no-types",
                &self.list,
            )?],
            fields,
            possible_duplicate: self.possible_duplicate,
            duplicate_field: Field::in_form("claim", "confirm_duplicate")
                .kind(InputKind::Checkbox)
                .label("This is a separate expense, not a repeat of an earlier claim.")
                .checked(
                    self.form
                        .get("confirm_duplicate")
                        .is_some_and(|v| v == "true"),
                ),
            submit_event: if self.requires_approval {
                "submit_claim"
            } else {
                "record_claim"
            },
            submit: if self.open.is_empty() {
                Html::EMPTY
            } else {
                render(&Button {
                    id: "my-claims-submit",
                    button_type: "submit",
                    variant: ButtonVariant::Primary,
                    body: Html::text(if self.requires_approval {
                        "Submit claim"
                    } else {
                        "Record claim"
                    }),
                    ..Button::default()
                })?
            },
            errors: render(&summary)?,
            confirmation,
        })
    }
    pub(super) fn take_flash(&mut self) -> Option<(StatusKind, String)> {
        self.flash.take()
    }
    pub(super) fn confirmation(&self) -> Result<Html> {
        if let Some(id) = self.pending_withdraw {
            render(&ConfirmDialog {
                id: "claim-withdraw-confirm",
                consequence: "Withdraw this claim?",
                detail: &format!("Claim #{id} will be withdrawn. This cannot be undone."),
                confirm: "Withdraw",
                working: "Withdrawing…",
                confirm_event: "confirm_withdraw",
                cancel_event: "cancel_withdraw",
            })
        } else {
            Ok(Html::EMPTY)
        }
    }
    pub(super) fn available(&self) -> bool {
        self.employee.is_some()
    }
    pub(super) fn own_id(&self) -> Option<i64> {
        self.employee.as_ref().map(|e| e.id)
    }
    fn update_form(&mut self, payload: &Value) {
        let mut next = claim_values(payload);
        // The date remains editable even when no policy covers it. Those
        // replies omit the other controls, but the draft still belongs to the employee.
        if !next.contains_key("claim_type_id") {
            let date = next.remove("incurred_on").unwrap_or_default();
            next = self.form.clone();
            next.insert("incurred_on".into(), date);
        }
        if ["incurred_on", "claim_type_id", "amount", "receipt_number"]
            .iter()
            .any(|&k| next.get(k) != self.form.get(k))
        {
            self.possible_duplicate = false;
            next.remove("confirm_duplicate");
        }
        self.pending_record = None;
        self.form = next;
    }
    fn fields(&self) -> Vec<Field> {
        let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
        let mut types: Vec<_> = self
            .open
            .iter()
            .map(|t| (t.claim_type.name.clone(), t.claim_type.id.to_string()))
            .collect();
        let selected = self
            .form
            .get("claim_type_id")
            .and_then(|v| v.parse::<i64>().ok())
            .and_then(|id| self.open.iter().find(|t| t.claim_type.id == id))
            .or_else(|| {
                // A changed date must not silently reclassify a drafted expense.
                if self.form.get("amount").is_some_and(|v| !v.is_empty()) {
                    types.insert(0, ("Choose a claim type".into(), String::new()));
                    None
                } else {
                    self.open.first()
                }
            });
        let mut fields = vec![
            Field::in_form("claim", "incurred_on")
                .label("Expense date")
                .kind(InputKind::Date)
                .value(value("incurred_on"))
                .required(),
            Field::in_form("claim", "claim_type_id")
                .label("Claim type")
                .kind(InputKind::Select)
                .required()
                .options(choices(&types))
                .value(
                    selected
                        .map(|t| t.claim_type.id.to_string())
                        .unwrap_or_default(),
                ),
            Field::in_form("claim", "amount")
                .label("Amount")
                .value(value("amount"))
                .attr("inputmode", "decimal")
                .required(),
            Field::in_form("claim", "currency")
                .label("Currency")
                .readonly()
                .value(selected.map_or("", |t| t.policy.currency.as_str())),
            Field::in_form("claim", "receipt_number")
                .label("Receipt number")
                .value(value("receipt_number"))
                .attr("maxlength", "100"),
            Field::in_form("claim", "description")
                .label("Description")
                .value(value("description"))
                .attr("maxlength", "500"),
        ];
        if self.open.is_empty() {
            fields.truncate(1);
        }
        for field in &mut fields {
            field.wrapper_class = "mb-0".into();
            field.errors = self
                .errors
                .iter()
                .filter(|e| field.name == format!("claim[{}]", e.field))
                .map(|e| e.message.clone())
                .collect();
        }
        fields
    }
}
fn columns(id: &str, labels: &[(&str, &str)]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        labels
            .iter()
            .map(|(key, label)| {
                let column = BuiltinColumn::new(key, label);
                if *key == "amount" {
                    column.right()
                } else {
                    column
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}
fn list_state(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(
        query,
        Arc::new(ListSpec {
            omit_defaults: true,
            omit_blank: vec!["search".into()],
            ..ListSpec::default()
        }),
    )
    .map_err(|_| Error::Internal)
}
fn table(
    columns: &ListColumns,
    event: &str,
    caption: &str,
    rows: Vec<FlexRow>,
    empty: &str,
    empty_id: &str,
    state: &ListState,
) -> Result<Html> {
    let is_empty = rows.is_empty();
    let mut table = FlexTable::new(&columns.id, columns.flex_columns(), rows)
        .sorted(state.sort_by.as_deref(), state.sort_dir)
        .phone_columns(&["type", "currency", "receipt", "limits"]);
    table.event = event;
    table.caption = caption;
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    if is_empty {
        table.empty = Some(TableEmpty::State(
            EmptyState::missing(empty, "").id(empty_id),
        ));
    }
    render(&table)
}
fn render(template: &impl Template) -> Result<Html> {
    Html::render(template).map_err(|_| Error::Internal)
}
fn claim_values(payload: &Value) -> HashMap<String, String> {
    [
        "claim_type_id",
        "incurred_on",
        "amount",
        "currency",
        "receipt_number",
        "description",
        "confirm_duplicate",
    ]
    .into_iter()
    .filter_map(|key| {
        payload
            .get(format!("claim[{key}]"))
            .and_then(Value::as_str)
            .map(|v| (key.into(), v.into()))
    })
    .collect()
}
fn parse_request(
    form: &HashMap<String, String>,
) -> std::result::Result<NewRequest, Vec<FieldError>> {
    let value = |key: &str| form.get(key).map_or("", String::as_str);
    let mut errors = Vec::new();
    let date = value("incurred_on")
        .parse()
        .map_err(|_| errors.push(FieldError::new("incurred_on", "is invalid")))
        .ok();
    let amount = Decimal::from_str_exact(value("amount"))
        .map_err(|_| errors.push(FieldError::new("amount", "is invalid")))
        .ok();
    let id = params::positive_id(Some(value("claim_type_id")));
    if id.is_none() {
        errors.push(FieldError::new("claim_type_id", "can't be blank"));
    }
    match (date, amount, id) {
        (Some(incurred_on), Some(amount), Some(claim_type_id)) => Ok(NewRequest {
            claim_type_id,
            incurred_on,
            amount,
            currency: value("currency").into(),
            receipt_number: Some(value("receipt_number").into()),
            description: Some(value("description").into()),
            confirm_duplicate: value("confirm_duplicate") == "true",
        }),
        _ => Err(errors),
    }
}
fn refusal(error: &ClaimsError) -> String {
    match error {
        ClaimsError::ApprovalModeChanged => error.to_string(),
        ClaimsError::Unauthorized => bilibi_ui::forbidden(NO_PERMISSION_ACTION),
        ClaimsError::NotFound | ClaimsError::NotLinked | ClaimsError::EmployeeNotFound => {
            UNAVAILABLE.into()
        }
        ClaimsError::ClaimTypeUnavailable | ClaimsError::ClaimTypeNotFound => {
            "Choose a claim type that is open for claims.".into()
        }
        ClaimsError::ClaimTypeNotAssigned => "This claim type is not assigned to you.".into(),
        ClaimsError::FutureIncurredOn => "The expense date cannot be in the future.".into(),
        ClaimsError::NoEffectivePolicy => {
            "No claim policy covers this type on the expense date.".into()
        }
        ClaimsError::CurrencyNotAllowed => "Use the currency shown for this claim type.".into(),
        ClaimsError::ReceiptRequired => "This claim needs a receipt number.".into(),
        ClaimsError::PerClaimLimitExceeded => "The amount is above the per-claim limit.".into(),
        ClaimsError::MonthlyLimitExceeded => "The amount would exceed this month's limit.".into(),
        ClaimsError::YearlyLimitExceeded => "The amount would exceed this year's limit.".into(),
        ClaimsError::DuplicateReceipt => {
            "This receipt number is already on one of your claims.".into()
        }
        ClaimsError::PossibleDuplicate => {
            "Confirm this is a separate expense from the matching claim.".into()
        }
        ClaimsError::CompanyArchived => "This company is archived and read-only".into(),
        _ => "Check the claim details.".into(),
    }
}
fn limits(t: &OpenClaimType) -> String {
    [
        ("per claim", t.policy.per_claim_limit),
        ("per month", t.policy.monthly_limit),
        ("per year", t.policy.yearly_limit),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|v| format!("{v} {label}")))
    .collect::<Vec<_>>()
    .join(" · ")
}
fn receipt_rule(t: &OpenClaimType) -> String {
    match t.claim_type.receipt_requirement.as_str() {
        "always" => "Receipt required".into(),
        "never" => "No receipt needed".into(),
        _ => format!(
            "Receipt required above {}",
            t.policy
                .receipt_threshold
                .map(|v| v.to_string())
                .unwrap_or_default()
        ),
    }
}
