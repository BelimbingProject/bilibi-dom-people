//! Bilimbi Leave.Web.MyLive and Leave.Web.ApprovalsLive. The facade owns
//! identity and writes; mounted pages keep only drafts and confirmation intent.
mod approvals;
mod my;
mod record;

use crate::{Leave, LeaveError};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    params, BuiltinColumn, Button, ButtonVariant, EmptyState, FlashMap, FlexRow, FlexTable, Html,
    ListColumns, ListSpec, ListState, StatusKind, TableEmpty, NO_FLASH,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(crate) const PAGES: &str = "people/leave.pages";
struct Core {
    leave: Arc<Leave>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
}
pub(crate) struct Pages(Arc<Core>);
impl Pages {
    pub(crate) fn new(
        leave: Arc<Leave>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
    ) -> Self {
        Self(Arc::new(Core { leave, contracts }))
    }
}
impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "my" => Some("My leave"),
            "requests" => Some("Leave approvals"),
            "record" => Some("Leave request"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let html = match request.operation {
                "my" => {
                    let mut page = my::My::new(self.0.clone())?;
                    page.workspace = request.framed;
                    page.load(request.db, scope, true).await?;
                    page.render()?
                }
                "requests" => {
                    let mut page = approvals::Approvals::new(self.0.clone(), request.query)?;
                    page.workspace = request.framed;
                    page.load(request.db, scope, true).await?;
                    page.render()?
                }
                "record" => {
                    let mut page =
                        record::Record::new(self.0.clone(), request.path, request.query)?;
                    page.load(request.db, scope).await?;
                    page.render()?
                }
                _ => return Err(Error::NotFound),
            };
            Ok(PageBody {
                html,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let page: Box<dyn LiveState<Scope, Error>> = match request.operation {
                "my" => Box::new({
                    let mut state = my::My::new(self.0.clone())?;
                    state.workspace = request.framed;
                    state
                }),
                "requests" => Box::new({
                    let mut state = approvals::Approvals::new(self.0.clone(), request.query)?;
                    state.workspace = request.framed;
                    state
                }),
                "record" => Box::new(record::Record::new(
                    self.0.clone(),
                    request.path,
                    request.query,
                )?),
                _ => return Ok(None),
            };
            Ok(Some(page))
        })
    }
}

#[derive(Default)]
struct Flash(Option<(StatusKind, String)>);
impl Flash {
    fn success(&mut self, text: &str) {
        self.0 = Some((StatusKind::Success, text.into()));
    }
    fn error(&mut self, text: &str) {
        self.0 = Some((StatusKind::Error, text.into()));
    }
    fn clear(&mut self, payload: &Value) {
        if self.0.as_ref().is_some_and(|(kind, _)| {
            Some(kind.name()) == payload.get("key").and_then(Value::as_str)
        }) {
            self.0 = None;
        }
    }
    fn map(&self) -> FlashMap<'_> {
        let mut map = NO_FLASH;
        if let Some((kind, text)) = &self.0 {
            match kind {
                StatusKind::Success => map.success = text,
                StatusKind::Error => map.error = text,
                StatusKind::Warning => map.warning = text,
                StatusKind::Info => map.info = text,
            }
        }
        map
    }
}

/// Bilimbi has bounded lists without sorting, filters or paging on these
/// pages. Keep that spec alongside column/compact state rather than adding
/// an independent query parser or changing the facade's order and bounds.
struct Table {
    columns: ListColumns,
    list: ListState,
    event: &'static str,
}
impl Table {
    fn new(id: &str, event: &'static str, labels: &[(&str, &str)]) -> Result<Self> {
        Ok(Self {
            columns: ListColumns::mount(
                id,
                labels
                    .iter()
                    .map(|(key, label)| {
                        let col = BuiltinColumn::new(key, label);
                        if [
                            "entitlement",
                            "carried",
                            "opening",
                            "adjustment",
                            "taken",
                            "balance",
                            "pending",
                            "available",
                            "quantity",
                        ]
                        .contains(key)
                        {
                            col.right()
                        } else {
                            col
                        }
                    })
                    .collect(),
            )
            .map_err(|_| Error::Internal)?,
            list: ListState::parse(
                &HashMap::new(),
                ListSpec {
                    omit_defaults: true,
                    ..ListSpec::default()
                }
                .shared()
                .map_err(|_| Error::Internal)?,
            )
            .map_err(|_| Error::Internal)?,
            event,
        })
    }
    fn load<T>(&mut self, rows: &[T], key: impl Fn(&T) -> String) {
        self.columns.load(rows, key);
    }
    fn event(&mut self, payload: &Value) -> bilibi_database::Result<()> {
        self.columns.handle(
            &params::string_values_checked(payload, params::FIELD_LIMIT)
                .map_err(bilibi_database::Error::refused)?,
        );
        Ok(())
    }
    fn render(&self, caption: &str, rows: Vec<FlexRow>, empty: EmptyState) -> Result<Html> {
        let none = rows.is_empty();
        let has_actions = rows.iter().any(|r| !r.actions.as_str().is_empty());
        let mut table = FlexTable::new(&self.columns.id, self.columns.flex_columns(), rows)
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir);
        table.actions = has_actions;
        table.event = self.event;
        table.caption = caption;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        if none {
            table.empty = Some(TableEmpty::State(empty));
        }
        render(&table)
    }
}
fn render(template: &impl askama::Template) -> Result<Html> {
    Html::render(template).map_err(|_| Error::Internal)
}
fn status_badge(status: &str) -> Result<Html> {
    render(&bilibi_ui::Badge::status(
        match status {
            "booked" | "approved" => bilibi_ui::BadgeKind::Success,
            "rejected" => bilibi_ui::BadgeKind::Danger,
            "pending" => bilibi_ui::BadgeKind::Warning,
            _ => bilibi_ui::BadgeKind::Neutral,
        },
        status,
    ))
}
fn action(event: &str, name: &str, value: &str, label: &str) -> Result<Html> {
    render(&Button {
        event,
        name,
        value,
        body: Html::text(label),
        ..Button::default()
    })
}
fn submit(label: &str) -> Result<Html> {
    render(&Button {
        button_type: "submit",
        variant: ButtonVariant::Primary,
        body: Html::text(label),
        ..Button::default()
    })
}
fn text(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
pub(crate) fn quantity(value: rust_decimal::Decimal) -> String {
    // money-rounding: a leave quantity of at most two decimals, not money
    group_decimal(&format!("{value:.2}"))
}
fn group_decimal(raw: &str) -> String {
    let trimmed = raw.trim();
    let (sign, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        ("-", rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        ("+", rest)
    } else {
        ("", trimmed)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int_part.len() <= 3 || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.to_owned();
    }
    let mut out = String::with_capacity(trimmed.len() + int_part.len() / 3);
    out.push_str(sign);
    for (idx, ch) in int_part.chars().enumerate() {
        let rem = int_part.len() - idx;
        if idx > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(frac) = frac_part {
        out.push('.');
        out.push_str(frac);
    }
    out
}
pub(crate) fn unit(unit: &str) -> &'static str {
    if unit == "hour" {
        "hours"
    } else {
        "days"
    }
}
fn row(prefix: &str, id: i64) -> FlexRow {
    FlexRow {
        dom_id: Some(format!("{prefix}-{id}")),
        ..FlexRow::new(id.to_string())
    }
}
fn type_name(types: &[crate::LeaveType], id: i64) -> &str {
    types
        .iter()
        .find(|t| t.id == id)
        .map_or("Leave", |t| &t.name)
}
fn render_date(date: jiff::civil::Date) -> String {
    bilibi_datetime::DisplayContext::anonymous().render_date(date)
}
pub(crate) fn dates(request: &crate::Request) -> String {
    let dates = if request.starts_on == request.ends_on {
        render_date(request.starts_on)
    } else {
        format!(
            "{} to {}",
            render_date(request.starts_on),
            render_date(request.ends_on)
        )
    };
    match request.day_part.as_str() {
        "am" => format!("{dates} (morning)"),
        "pm" => format!("{dates} (afternoon)"),
        _ => dates,
    }
}
/// Expected refusals stay within the page; faults still reach the host log.
fn refusal(error: LeaveError) -> Result<LeaveError> {
    match error {
        LeaveError::Failed(error) => Err(error),
        other => Ok(other),
    }
}

#[derive(askama::Template)]
#[template(
    source = "{% import \"lists.html\" as lists %}{% call lists::record_link(workspace=workspace,kind=\"people/leave\",record_id=id,href=href) %}{{ label }}{% endcall %}",
    ext = "html"
)]
struct RequestLink {
    workspace: bool,
    id: String,
    href: String,
    label: String,
}
/// Approval requests (`/workflow/approvals`) admit only `workflow.approvals.view`.
/// Leave approvers often hold `people.leave.requests.approve` without it.
pub(super) async fn opens_workflow_inbox(db: &mut bilibi_database::Db, scope: &Scope) -> Result<bool> {
    let client = db.get().await?;
    Ok(bilibi_authz::authorize_key(&**client, scope, "workflow.approvals.view")
        .await
        .is_ok())
}
fn request_link(company: i64, id: i64, label: String, workspace: bool) -> Result<Html> {
    render(&RequestLink {
        workspace,
        id: id.to_string(),
        href: if company == 0 {
            format!("/people/leave/requests/{id}")
        } else {
            format!("/people/leave/requests/{id}?company_id={company}")
        },
        label,
    })
}
impl Core {
    async fn write(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> crate::Result<Value> {
        self.contracts
            .submit(
                db,
                &bilibi_agent_api::page::Call {
                    scope,
                    credential,
                    service: PAGES,
                    event,
                    contract,
                },
                input,
            )
            .await
            .map_err(crate::agent::page_error)
    }
}
