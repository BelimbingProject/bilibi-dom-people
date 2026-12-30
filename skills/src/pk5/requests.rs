//! The reassessment requests list on the Assessments page. It searches, sorts
//! and pages every waiting request, so none is out of reach, and opens on the
//! oldest due date, so overdue requests lead.
use super::*;
use crate::ReassessmentView;
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    matches_search, Badge, BadgeKind, ColumnsOutcome, FilterToolbar, PageCounts, Pagination,
    SortDir, ToolbarControl,
};
use std::collections::BTreeMap;

const PAGE_SIZES: [u64; 4] = [25, 50, 100, 300];

pub(super) struct RequestList {
    /// The requests that match the search, in the chosen order.
    rows: Vec<ReassessmentView>,
    columns: ListColumns,
    list: ListState,
}
impl RequestList {
    pub(super) fn new(query: &HashMap<String, String>) -> Result<Self> {
        // no table: each row joins a request with its employee and skill names
        let columns = ListColumns::mount(
            "reassessment-requests",
            vec![
                BuiltinColumn::new("employee", "Employee").sortable("employee"),
                BuiltinColumn::new("skill", "Skill").sortable("skill"),
                BuiltinColumn::new("due", "Due").sortable("due"),
                BuiltinColumn::new("reason", "Reason"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            rows: vec![],
            columns,
            list: parse(query)?,
        })
    }
    /// Takes the search, order and page from the address.
    pub(super) fn read_query(&mut self, query: &HashMap<String, String>) -> Result<()> {
        self.list = parse(query)?;
        Ok(())
    }
    pub(super) fn query(&self) -> HashMap<String, String> {
        self.list.to_params()
    }
    pub(super) fn load(&mut self, mut rows: Vec<ReassessmentView>) {
        rows.retain(|r| {
            matches_search(
                &self.list.search,
                &[
                    &r.employee_name,
                    r.skill_name.as_deref().unwrap_or_default(),
                    &r.request.reason,
                ],
            )
        });
        rows.sort_by(|a, b| {
            let name = |v: &ReassessmentView| match self.list.sort_by.as_deref() {
                Some("employee") => v.employee_name.to_lowercase(),
                Some("skill") => v.skill_name.as_deref().unwrap_or_default().to_lowercase(),
                _ => String::new(),
            };
            let order = name(a)
                .cmp(&name(b))
                .then(a.request.due_on.cmp(&b.request.due_on))
                .then(a.request.id.cmp(&b.request.id));
            if self.list.sort_dir == Some(SortDir::Desc) {
                order.reverse()
            } else {
                order
            }
        });
        // Keeps the page in range after a search or a finished request.
        self.list.paginate(&rows);
        self.rows = rows;
    }
    pub(super) fn find(&self, id: Option<i64>) -> Option<&ReassessmentView> {
        self.rows.iter().find(|r| Some(r.request.id) == id)
    }
    pub(super) fn event(&mut self, event: &str, payload: &Value) -> bilibi_database::Result<()> {
        match event {
            "requests_grid" => {
                if let ColumnsOutcome::Sort(key) = self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                ) {
                    self.list.next_sort(&key);
                }
            }
            "requests_filters" => self.list.apply_filters(
                &params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?,
            ),
            "requests_page" => self
                .list
                .put_page(payload.get("page").and_then(Value::as_str)),
            _ => (),
        }
        Ok(())
    }
    pub(super) fn render(
        &self,
        today: jiff::civil::Date,
        can_perform: bool,
        can_cancel: bool,
    ) -> Result<Html> {
        let dates = DisplayContext::anonymous();
        let window = self.list.window();
        let rows = self
            .rows
            .iter()
            .skip(window.offset as usize)
            .take(window.page_size as usize)
            .map(|v| {
                let r = &v.request;
                let mut due = Html::EMPTY;
                if let Some(on) = r.due_on {
                    due = Html::text(&dates.render_date(on));
                    if on < today {
                        // A plain space collapses in the phone card's row.
                        due.push(&Html::text("\u{a0}"));
                        due.push(&render(&Badge::status(BadgeKind::Danger, "Overdue"))?);
                    }
                }
                let mut actions = Html::EMPTY;
                if can_perform {
                    actions.push(&button("start_perform", "Perform", r.id)?);
                }
                if can_cancel {
                    actions.push(&button("cancel_reassessment", "Cancel request", r.id)?);
                }
                let mut row = row("reassessment", r.id)
                    .slot("employee", Html::text(&v.employee_name))
                    .slot(
                        "skill",
                        Html::text(v.skill_name.as_deref().unwrap_or_default()),
                    )
                    .slot("due", due)
                    .slot("reason", Html::text(&r.reason));
                row.actions = actions;
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let empty = rows.is_empty();
        let mut table = FlexTable::new("reassessment-requests", self.columns.flex_columns(), rows)
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
            .phone_columns(&["employee", "skill", "due", "reason"]);
        self.columns.apply_to(&mut table);
        table.event = "requests_grid";
        table.caption = "Reassessment requests";
        table.framed = false;
        table.actions = can_perform || can_cancel;
        if empty {
            table.empty = Some(TableEmpty::State(
                EmptyState::missing(
                    if self.list.has_filters() {
                        "No request matches your search."
                    } else {
                        "No reassessment is waiting."
                    },
                    "",
                )
                .id("reassessment-empty"),
            ));
        }
        let mut pager = Pagination::new(
            "reassessment-requests-pagination",
            PageCounts::new(window.page, window.page_size, self.rows.len() as u64),
            &PAGE_SIZES,
        );
        pager.filters_event = "requests_filters";
        pager.page_event = "requests_page";
        table.pagination = Some(pager);
        let mut body = Html::EMPTY;
        // Nothing to search until there is a request.
        if !empty || self.list.has_filters() {
            let mut toolbar = FilterToolbar::new(
                "reassessment-requests-filters",
                vec![ToolbarControl::search(
                    "reassessment-requests-search",
                    "search",
                    "Search requests",
                    &self.list.search,
                    "Search employee, skill or reason",
                )],
            );
            toolbar.event = "requests_filters";
            body.push(&render(&toolbar)?);
        }
        body.push(&render(&Card {
            id: "reassessment-section-card",
            body: render(&table)?,
            ..Card::default()
        })?);
        Ok(body)
    }
}

fn parse(query: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(
        query,
        ListSpec {
            sortable: BTreeMap::from([
                ("employee".into(), SortDir::Asc),
                ("skill".into(), SortDir::Asc),
                ("due".into(), SortDir::Asc),
            ]),
            default_sort: Some("due".into()),
            page_sizes: PAGE_SIZES.to_vec(),
            param_prefix: "requests_".into(),
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?,
    )
    .map_err(|_| Error::Internal)
}
