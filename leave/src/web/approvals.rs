//! One team list for pending reviews and recorded leave.
use super::{dates, quantity, render, row, type_name, unit, Core, Flash, Table};
use crate::{request_reads::TeamQuery, LeaveType, PendingRequest, REQUESTS_APPROVE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ActionLink, Choice, CreateButton, EmptyState, Filter, FilterToolbar, Html, ListSpec,
    ListState, PageCounts, Pagination, ToolbarControl,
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
    list: ListState,
    total: u64,
    draft: Option<super::booking::Draft>,
    employees: Vec<Choice>,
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
            list: Self::list(query)?,
            total: 0,
            draft: None,
            employees: vec![],
            table: Table::new(
                "leave-approvals",
                "approvals_grid",
                &[
                    ("employee", "Employee"),
                    ("type", "Leave type"),
                    ("dates", "Dates"),
                    ("quantity", "Quantity"),
                    ("status", "Status"),
                ],
            )?,
            flash: Flash::default(),
            workspace: false,
        })
    }
    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope, changed: bool) -> Result<()> {
        self.user = scope.user();
        self.own_employee = None;
        self.employees.clear();
        self.total = 0;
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
            let status = &self.list.filters["status"];
            let mut from = self.list.filters["from"].parse::<crate::Date>().ok();
            let mut to = self.list.filters["to"].parse::<crate::Date>().ok();
            if status == "away" && from.is_none() && to.is_none() {
                from = self.core.leave.today(db, scope, company).await.ok();
                to = from.and_then(|d| d.checked_add(jiff::Span::new().days(6)).ok());
            }
            let query = TeamQuery {
                status,
                from,
                to,
                limit: self.list.page_size as i64,
                offset: self.list.offset() as i64,
            };
            match self
                .core
                .leave
                .team_requests(db, scope, company, &query)
                .await
            {
                Ok((rows, total)) => {
                    self.requests = rows;
                    self.total = total;
                }
                Err(crate::LeaveError::Failed(e)) => return Err(e),
                Err(_) => self.flash.error("Choose a company you can review."),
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
            }
            if self.draft.is_some() {
                self.load_editor(db, scope, company).await?;
            }
        } else {
            self.draft = None;
        }
        if changed {
            self.table
                .load(&self.requests, |r| r.request.id.to_string());
        }
        Ok(())
    }
    fn list(query: &HashMap<String, String>) -> Result<ListState> {
        let spec = ListSpec {
            filters: std::collections::BTreeMap::from([
                (
                    "status".into(),
                    Filter::one_of(
                        &[
                            "open",
                            "away",
                            "pending",
                            "booked",
                            "approved",
                            "rejected",
                            "cancelled",
                        ],
                        "open",
                    ),
                ),
                ("from".into(), Filter::string("")),
                ("to".into(), Filter::string("")),
            ]),
            omit_defaults: true,
            ..Default::default()
        };
        ListState::parse(query, Arc::new(spec)).map_err(|_| Error::Internal)
    }
    async fn load_editor(&mut self, db: &Db, scope: &Scope, company: i64) -> Result<()> {
        let client = db.get().await?;
        let sql = &**client;
        let leave = &self.core.leave;
        let Some(draft) = self.draft.as_mut() else {
            return Ok(());
        };
        let read = async {
            authorization::authorize(sql, scope, company, REQUESTS_APPROVE).await?;
            let team = leave.workforce.team_ids(sql, scope, company).await?;
            let names = leave.workforce.employee_labels(sql, scope, company).await?;
            self.employees = names
                .into_iter()
                .filter(|(id, _)| {
                    self.own_employee != Some(*id)
                        && team
                            .as_ref()
                            .is_none_or(|ids| ids.binary_search(id).is_ok())
                })
                .map(|(id, name)| Choice::new(name, id.to_string()))
                .collect();
            self.employees
                .sort_by_cached_key(|c| c.label.to_lowercase());
            let Some(id) = draft.employee() else {
                return crate::Result::Ok(vec![]);
            };
            leave.check_team_employee(sql, scope, company, id).await?;
            let target = leave.current_company(sql, scope, company).await?;
            let rules = leave.read_rules(sql, scope, &target).await?;
            let year = rules.leave_year(
                draft
                    .start()
                    .unwrap_or(leave.today_on(sql, scope, &target).await?),
            );
            leave.balances_on(sql, scope, company, id, year).await
        }
        .await;
        draft.preview.clear();
        match read {
            Ok(balances) if !balances.is_empty() => {
                draft.preview(leave, db, scope, company, &balances).await?
            }
            Ok(_) => (),
            Err(err) => {
                super::refusal(err)?;
                self.flash.error("Choose a current employee on your team.");
            }
        }
        Ok(())
    }
    async fn book(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let Some(company) = self.company_id else {
            return Ok(());
        };
        if !authorization::allowed(&**db.get().await?, scope, company, REQUESTS_APPROVE).await {
            self.draft = None;
            self.flash.error(&bilibi_ui::forbidden("book team leave"));
            return Ok(());
        }
        let Some(draft) = self.draft.as_mut() else {
            return Ok(());
        };
        draft.read(payload);
        let Some(employee) = draft.employee() else {
            self.flash.error("Choose an employee.");
            return Ok(());
        };
        let Ok(mut input) = draft.payload(company, &self.types) else {
            self.flash
                .error("Check the leave type, dates and duration.");
            return Ok(());
        };
        input["employee_id"] = serde_json::json!(employee);
        match self
            .core
            .write(
                db,
                scope,
                credential,
                "book_team",
                "people.leave.request.book_for",
                input,
            )
            .await
        {
            Ok(_) => {
                self.draft = None;
                self.list = Self::list(&HashMap::from([
                    ("status".into(), "booked".into()),
                    ("from".into(), super::text(payload, "request[starts_on]")),
                    ("to".into(), super::text(payload, "request[starts_on]")),
                ]))?;
                self.flash.success("Leave booked.");
            }
            Err(crate::LeaveError::NotFound | crate::LeaveError::SelfApproval) => {
                self.flash.error("Choose another employee on your team.")
            }
            Err(err) => self
                .flash
                .error(&super::my::self_refusal(&super::refusal(err)?)),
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
                        render(&ActionLink {
                            href: &format!("/workflow/approvals/{wf_id}"),
                            body: Html::text(label),
                            ..ActionLink::default()
                        })?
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
                    .slot("status", super::status_badge(&r.status)?);
                flex.actions = review;
                Ok(flex)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut controls = vec![];
        if self.companies.len() > 1 {
            controls.push(ToolbarControl::select(
                "leave-queue-company-id",
                "company_id",
                "Company",
                &company.to_string(),
                self.companies
                    .iter()
                    .map(|c| Choice::new(&c.name, c.id.to_string()))
                    .collect(),
            ));
        }
        let filters = &self.list.filters;
        controls.push(ToolbarControl::select(
            "leave-status",
            "status",
            "Status",
            &filters["status"],
            bilibi_ui::choices(&[
                ("Pending and upcoming", "open"),
                (
                    if filters["from"].is_empty() && filters["to"].is_empty() {
                        "Who is away in the next 7 days"
                    } else {
                        "Who is away"
                    },
                    "away",
                ),
                ("Pending", "pending"),
                ("Booked", "booked"),
                ("Approved", "approved"),
                ("Rejected", "rejected"),
                ("Cancelled", "cancelled"),
            ]),
        ));
        controls.push(ToolbarControl::date(
            "leave-from",
            "from",
            "From",
            &filters["from"],
        ));
        controls.push(ToolbarControl::date("leave-to", "to", "To", &filters["to"]));
        let away = filters["status"] == "away";
        let empty = if away && filters["from"].is_empty() && filters["to"].is_empty() {
            "Nobody is away in the next seven days."
        } else if away {
            "Nobody is away on these dates."
        } else {
            "No matching leave requests."
        };
        let editor = match &self.draft {
            Some(_) if self.employees.is_empty() => render(&EmptyState::missing(
                "No other employees on your team.",
                "Ask HR to check who reports to you.",
            ))?,
            Some(draft) => draft.render(&self.types, Some(&self.employees), "Book leave")?,
            None => Html::EMPTY,
        };
        let actions = if self.types.iter().any(|t| t.status == "active") {
            render(&CreateButton {
                noun: "Leave",
                event: "open_booking",
                ..Default::default()
            })?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            actions,
            editor,
            filters: render(&FilterToolbar::new("leave-queue-company", controls))?,
            table: self
                .table
                .render("Team leave", rows, EmptyState::missing(empty, ""))?,
            pagination: render(&Pagination::new(
                "leave-pagination",
                PageCounts::new(self.list.page, self.list.page_size, self.total),
                &self.list.spec().page_sizes,
            ))?,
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
                    "open_booking" => {
                        self.flash = Flash::default();
                        self.draft = Some(Default::default());
                    }
                    "close_booking" => {
                        self.draft = None;
                        self.flash = Flash::default();
                    }
                    "preview_team" => {
                        if let Some(draft) = &mut self.draft {
                            draft.read(payload);
                        }
                    }
                    "book_team" => {
                        self.book(req.db, req.scope, req.credential, payload)
                            .await?
                    }
                    "page" => self
                        .list
                        .put_page(payload.get("page").and_then(serde_json::Value::as_str)),
                    "filters" => {
                        let values =
                            params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                                .map_err(Error::refused)?;
                        if let Some(company) = values.get("company_id") {
                            self.company_id = params::positive_id(Some(company));
                            self.draft = None;
                        }
                        self.list.apply_filters(&values);
                    }
                    _ => {}
                },
                LiveInput::Params(query) => {
                    self.company_id =
                        params::positive_id(query.get("company_id").map(String::as_str));
                    self.list = Self::list(query)?;
                    self.draft = None;
                }
                LiveInput::Refresh => {}
            }
            self.load(req.db, req.scope, true).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: {
                    let mut q = self.list.to_params();
                    if let Some(id) = self.company_id {
                        q.insert("company_id".into(), id.to_string());
                    }
                    q
                },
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
    actions: Html,
    editor: Html,
    pagination: Html,
    filters: Html,
    table: Html,
}
