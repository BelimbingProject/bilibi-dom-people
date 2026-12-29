//! A bounded page of employee/type balances. Corrections use the reviewed
//! ledger operation with a server-held target and one retry key per dialog.
use super::*;
use bilibi_ui::{FilterToolbar, PageCounts, Pagination, ToolbarControl};

struct Row {
    employee: i64,
    name: String,
    kind: LeaveType,
    available: Decimal,
    pending: Decimal,
}
impl Row {
    fn key(&self) -> String {
        format!("balance-{}-{}", self.employee, self.kind.id)
    }
}
struct Edit {
    company: i64,
    employee: i64,
    kind: i64,
    title: String,
    unit: String,
    key: String,
    fields: HashMap<String, String>,
}
pub(super) struct Balances {
    table: Table,
    rows: Vec<Row>,
    total: u64,
    edit: Option<Edit>,
}
impl Balances {
    pub fn new(query: &HashMap<String, String>) -> Result<Self> {
        let mut table = Table::new(
            "leave-balances",
            "Balances",
            "balance_grid",
            &[
                ("employee", "Employee"),
                ("type", "Leave type"),
                ("available", "Available"),
                ("pending", "Pending"),
                ("unit", "Unit"),
                ("actions", "Actions"),
            ],
            query,
        )?;
        table.state = ListState::parse(
            query,
            Arc::new(ListSpec {
                omit_defaults: true,
                ..Default::default()
            }),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            table,
            rows: vec![],
            total: 0,
            edit: None,
        })
    }
    pub fn clear(&mut self) {
        self.rows.clear();
        self.edit = None;
        self.total = 0;
    }
    pub fn query(&self) -> HashMap<String, String> {
        self.table.state.to_params()
    }
    pub async fn load(
        &mut self,
        db: &Db,
        scope: &Scope,
        leave: &Leave,
        company: i64,
        year: i32,
        rules: Rules,
    ) -> crate::Result<()> {
        let client = db.get().await.map_err(Error::from)?;
        let sql = &**client;
        authorization::authorize(sql, scope, company, POLICIES_MANAGE).await?;
        let mut names: Vec<_> = leave
            .workforce
            .employee_labels(sql, scope, company)
            .await?
            .into_iter()
            .collect();
        let needle = self.table.state.search.to_lowercase();
        names.retain(|(_, name)| name.to_lowercase().contains(&needle));
        names.sort_by_cached_key(|(_, n)| n.to_lowercase());
        let kinds: Vec<_> = crate::types::by_name(sql, scope.tenant(), company)
            .await?
            .into_iter()
            .filter(|t| t.status == "active")
            .collect();
        let state = &mut self.table.state;
        self.total = (names.len() * kinds.len()) as u64;
        state.clamp_to_last_page(self.total.div_ceil(state.page_size), true);
        self.rows.clear();
        for index in state.offset()..self.total.min(state.offset() + state.page_size) {
            let (employee, name) = &names[index as usize / kinds.len()];
            self.rows.push(Row {
                employee: *employee,
                name: name.clone(),
                kind: kinds[index as usize % kinds.len()].clone(),
                available: Decimal::ZERO,
                pending: Decimal::ZERO,
            });
        }
        let mut ids: Vec<_> = self.rows.iter().map(|r| r.employee).collect();
        ids.dedup();
        if !ids.is_empty() {
            let plan = leave
                .plan_grants(sql, scope, company, year, rules, Some(&ids))
                .await?;
            let mut totals: HashMap<(i64, i64), (Decimal, Decimal)> = HashMap::new();
            for row in sql.query(
                "SELECT employee_id, leave_type_id, sum(quantity),false FROM people_leave_ledger_entries
                 WHERE tenant_id=$1 AND company_id=$2 AND employee_id=ANY($3) AND leave_year=$4 GROUP BY employee_id,leave_type_id
                 UNION ALL SELECT employee_id,leave_type_id,sum(quantity),true FROM people_leave_applications
                 WHERE tenant_id=$1 AND company_id=$2 AND employee_id=ANY($3) AND leave_year=$4 AND status='pending' GROUP BY employee_id,leave_type_id",
                &[&scope.tenant(),&company,&ids,&year],
            ).await.map_err(Error::from)?{
                let pair=totals.entry((row.get(0),row.get(1))).or_default();
                if row.get(3) {pair.1=row.get(2);}else{pair.0=row.get(2);}
            }
            for grant in plan.rows {
                totals
                    .entry((grant.employee_id, grant.leave_type_id))
                    .or_default()
                    .0 += grant.quantity;
            }
            for r in &mut self.rows {
                let (balance, pending) = totals
                    .get(&(r.employee, r.kind.id))
                    .copied()
                    .unwrap_or_default();
                r.available = balance - pending;
                r.pending = pending;
            }
        }
        self.table.columns.load(&self.rows, Row::key);
        Ok(())
    }
    pub fn render(&self) -> Result<Html> {
        let list = &self.table.state;
        let mut toolbar = FilterToolbar::new(
            "leave-balance-search",
            vec![ToolbarControl::search(
                "balance-name",
                "search",
                "Employee",
                &list.search,
                "Name or employee number",
            )],
        );
        toolbar.event = "balance_filters";
        let mut html = render(&toolbar)?;
        let rows = self
            .rows
            .iter()
            .map(|r| {
                let action = render(&Button {
                    event: "adjust",
                    name: "value",
                    value: &r.key(),
                    body: Html::text("Adjust"),
                    ..Default::default()
                })?;
                Ok(FlexRow::new(r.key())
                    .slot("employee", Html::text(&r.name))
                    .slot("type", Html::text(&r.kind.name))
                    .slot(
                        "available",
                        if r.kind.balance_required {
                            Html::text(&crate::web::quantity(r.available))
                        } else {
                            Html::text("No limit")
                        },
                    )
                    .slot("pending", Html::text(&crate::web::quantity(r.pending)))
                    .slot("unit", Html::text(crate::web::unit(&r.kind.unit)))
                    .slot("actions", action))
            })
            .collect::<Result<Vec<_>>>()?;
        html.push(&self.table.render(
            rows,
            if list.search.is_empty() {
                "Add a leave type and a working employee to see balances."
            } else {
                "Try another employee name or number."
            },
        )?);
        let mut pager = Pagination::new(
            "leave-balance-pages",
            PageCounts::new(list.page, list.page_size, self.total),
            &list.spec().page_sizes,
        );
        pager.filters_event = "balance_filters";
        pager.page_event = "balance_page";
        html.push(&render(&pager)?);
        Ok(html)
    }
    pub fn dialog(&self, flash: FlashMap<'_>) -> Result<Html> {
        let Some(edit) = &self.edit else {
            return Ok(Html::EMPTY);
        };
        let field = |key: &str, label: &str| {
            Field::named(key)
                .label(label)
                .value(value(&edit.fields, key))
        };
        let fields = vec![
            field("entry_type", "Entry")
                .kind(InputKind::Select)
                .options(choices(&[
                    ("Adjustment", "adjustment"),
                    ("Opening balance", "opening"),
                ])),
            field("quantity", &format!("Change in {}", edit.unit))
                .required()
                .attr("inputmode", "decimal")
                .hint("Use a minus sign to subtract leave."),
            field("occurred_on", "Date")
                .kind(InputKind::Date)
                .required(),
            field("note", "Note").attr("maxlength", "500"),
        ];
        render(&Dialog {
            title: &edit.title,
            flash,
            body: form("leave-adjust", "record_entry", fields, "Save", false, false)?,
        })
    }
}
#[derive(Template)]
#[template(path = "adjust.html")]
struct Dialog<'a> {
    title: &'a str,
    flash: FlashMap<'a>,
    body: Html,
}

impl Policies {
    pub(super) async fn balance_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        let balances = &mut self.balances;
        match kind {
            "balance_grid" => {
                balances.table.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
            }
            "balance_page" => balances.table.state.put_page(payload["page"].as_str()),
            "balance_filters" => balances.table.state.apply_filters(
                &params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?,
            ),
            "close_adjust" => {
                balances.edit = None;
                self.flash = None;
            }
            "adjust" => {
                if let Some(row) = balances
                    .rows
                    .iter()
                    .find(|r| Some(r.key().as_str()) == payload["value"].as_str())
                {
                    let Ok(today) = self.core.leave.today(db, scope, company).await else {
                        self.error(LeaveError::NotFound, "Choose an active company.");
                        return Ok(());
                    };
                    balances.edit = Some(Edit {
                        company,
                        employee: row.employee,
                        kind: row.kind.id,
                        title: format!("{} · {}", row.name, row.kind.name),
                        unit: crate::web::unit(&row.kind.unit).into(),
                        key: uuid::Uuid::new_v4().to_string(),
                        fields: HashMap::from([
                            ("occurred_on".into(), today.to_string()),
                            ("entry_type".into(), "adjustment".into()),
                        ]),
                    });
                    self.flash = None;
                }
            }
            "record_entry" => {
                let Some(edit) = balances.edit.as_mut().filter(|e| e.company == company) else {
                    return Ok(());
                };
                edit.fields = params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let input = serde_json::json!({"company_id":company,"employee_id":edit.employee,"leave_type_id":edit.kind,
                    "entry_type":value(&edit.fields,"entry_type"),"quantity":value(&edit.fields,"quantity"),
                    "occurred_on":value(&edit.fields,"occurred_on"),"note":value(&edit.fields,"note"),
                    "source":"leave_page","entry_key":edit.key});
                match self.core.submit(db,scope,credential,"record_entry","people.leave.entry.record",input).await {
                    Ok(_)=>{balances.edit=None;self.flash=Some((StatusKind::Success,"Balance updated.".into()));}
                    Err(e)=>self.error(e,"Enter a non-zero change with up to two decimal places and a date in an open leave year."),
                }
            }
            _ => return Err(Error::Invalid),
        }
        self.load(db, scope).await
    }
}
