//! The Time clocks tab of the Attendance settings: a company's clocks, when
//! each last sent a punch, and what to enter in the device. Every write calls
//! the operation contract AI Connect uses (`time_clocks_agent.rs`).
use crate::{
    settings_tabs::Held, Attendance, AttendanceError, ClockingLocation, TimeClock, CLOCKS_MANAGE,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary, FieldError, WorkforceError};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, Alert, BuiltinColumn, Button, Choice, EmptyState, Field, FlashMap, FlexRow, FlexTable,
    Form, Html, IconButton, InputKind, ListColumns, StatusKind, TableEmpty, Toggle, NO_FLASH,
};
use jiff::Timestamp;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

mod dialogs;

pub(crate) const PAGES: &str = "people/attendance.clock_pages";
pub(crate) const PATH: &str = "/people/attendance/rules/clocks";
/// Opens the page that turns the public site on.
const SITE_VIEW: &str = "admin.public-site.view";

struct Core {
    attendance: Arc<Attendance>,
    contracts: Arc<bilibi_agent_api::page::PageContracts>,
}
pub(crate) struct Pages(Arc<Core>);
impl Pages {
    pub(crate) fn new(
        attendance: Arc<Attendance>,
        contracts: Arc<bilibi_agent_api::page::PageContracts>,
    ) -> Self {
        Self(Arc::new(Core {
            attendance,
            contracts,
        }))
    }
}
impl Page<Scope, Error> for Pages {
    fn title(&self, _operation: &str) -> Option<&'static str> {
        Some("Time clocks")
    }
    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = State::new(self.0.clone(), r.query)?;
            state
                .load(r.db, r.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(PageBody {
                html: state.render()?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, r: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            Ok(Some(
                Box::new(State::new(self.0.clone(), r.query)?) as Box<dyn LiveState<Scope, Error>>
            ))
        })
    }
}

/// The one dialog the page shows. A secret lives here only, from the write
/// that made it until the dialog closes.
enum Dialog {
    None,
    /// Add a clock, or edit the one with this id.
    Form(Option<i64>),
    Connection(i64, Option<String>),
    Replace(i64),
}

struct State {
    core: Arc<Core>,
    companies: Vec<CompanySummary>,
    company: Option<i64>,
    clocks: Option<Vec<TimeClock>>,
    locations: Vec<ClockingLocation>,
    address: Option<String>,
    opens_site: bool,
    held: Held,
    display: bilibi_datetime::DisplayContext,
    columns: ListColumns,
    dialog: Dialog,
    form: HashMap<String, String>,
    errors: Vec<FieldError>,
    flash: Option<(StatusKind, String)>,
}

fn html(template: &impl Template) -> Result<Html> {
    Html::render(template).map_err(|_| Error::Internal)
}
impl State {
    fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            core,
            companies: vec![],
            company: params::positive_id(query.get("company_id").map(String::as_str)),
            clocks: None,
            locations: vec![],
            address: None,
            opens_site: false,
            held: Held::default(),
            display: bilibi_datetime::DisplayContext::anonymous(),
            columns: ListColumns::mount(
                "attendance-clocks",
                [
                    ("name", "Name"),
                    ("location", "Clocking location"),
                    ("enabled", "Status"),
                    ("last_punch", "Last punch"),
                    ("last_refused", "Last refused"),
                ]
                .iter()
                .map(|(key, label)| BuiltinColumn::new(key, label))
                .collect(),
            )
            .map_err(|_| Error::Internal)?,
            dialog: Dialog::None,
            form: HashMap::new(),
            errors: vec![],
            flash: None,
        })
    }

    fn close(&mut self) {
        self.dialog = Dialog::None;
        self.form.clear();
        self.errors.clear();
    }

    async fn load(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let client = db.get().await?;
        let attendance = self.core.attendance.clone();
        self.companies =
            match authorization::company_choices(&**client, scope, CLOCKS_MANAGE, self.company)
                .await
            {
                Ok(companies) => companies,
                Err(WorkforceError::Failed(error)) => return Err(error),
                Err(_) => vec![],
            };
        let before = self.company;
        self.company = self
            .company
            .filter(|id| self.companies.iter().any(|company| company.id == *id))
            .or_else(|| self.companies.first().map(|company| company.id));
        if before != self.company {
            self.close();
        }
        self.held = Held::read(&**client, scope, self.company).await;
        self.clocks = None;
        self.locations.clear();
        if let Some(company) = self.company {
            self.clocks = match attendance.time_clocks(&**client, scope, company).await {
                Ok(clocks) => Some(clocks),
                Err(AttendanceError::Failed(error)) => return Err(error),
                Err(_) => None,
            };
            self.display = bilibi_datetime::DisplayPolicy::new(attendance.settings.clone())
                .display(
                    &**client,
                    scope,
                    Some(
                        bilibi_party_ids::OrganisationId::new(company)
                            .map_err(|_| Error::Invalid)?,
                    ),
                    "en",
                )
                .await?;
        }
        self.address = match attendance.clock_address(&**client, scope).await {
            Ok(address) => address,
            Err(AttendanceError::Failed(error)) => return Err(error),
            Err(_) => None,
        };
        self.opens_site =
            self.address.is_none() && bilibi_authz::holds(&**client, scope, SITE_VIEW).await?;
        if let (Some(company), true) = (self.company, self.clocks.is_some()) {
            self.locations = attendance
                .list_clocking_locations(db, scope, company)
                .await
                .unwrap_or_default();
        } else {
            self.close();
        }
        self.columns
            .load(self.clocks.as_deref().unwrap_or_default(), |clock| {
                clock.id.to_string()
            });
        Ok(())
    }

    fn clock(&self, id: i64) -> Option<&TimeClock> {
        self.clocks.iter().flatten().find(|clock| clock.id == id)
    }

    fn message(&mut self, kind: StatusKind, text: impl Into<String>) {
        self.flash = Some((kind, text.into()));
    }

    /// Submits one contract. A refusal is shown and answers `None`.
    #[allow(clippy::too_many_arguments)]
    async fn submit(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &'static str,
        contract: &'static str,
        input: Value,
    ) -> Result<Option<Value>> {
        let call = bilibi_agent_api::page::Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let error = match self.core.contracts.submit(db, &call, input).await {
            Ok(mut saved) => return Ok(Some(saved["result"].take())),
            Err(error) => crate::settings_agent::page_error(error),
        };
        let message = match error {
            AttendanceError::Failed(error) => return Err(error),
            AttendanceError::Invalid(errors)
                if matches!(self.dialog, Dialog::Form(_))
                    && errors.iter().all(|error| error.field != "attendance") =>
            {
                self.errors = errors;
                return Ok(None);
            }
            AttendanceError::Invalid(errors) => errors
                .into_iter()
                .map(|error| error.message)
                .collect::<Vec<_>>()
                .join(" "),
            AttendanceError::Unauthorized => {
                bilibi_ui::forbidden("set up time clocks for this company")
            }
            AttendanceError::NotFound => bilibi_ui::stale_record().to_owned(),
            other => other.to_string(),
        };
        self.close();
        self.message(StatusKind::Error, message);
        Ok(None)
    }

    async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let event = payload["type"].as_str().unwrap_or_default();
        match event {
            "clear-flash" => {
                self.flash = None;
                return Ok(());
            }
            "close_dialog" => {
                self.close();
                return Ok(());
            }
            "grid" => {
                self.columns.handle(
                    &params::string_values_checked(payload, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                return Ok(());
            }
            "select_company" => {
                let values = params::form_values_checked(payload, "company", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                self.company = params::positive_id(values.get("company_id").map(String::as_str));
                self.close();
                return Ok(());
            }
            _ => {}
        }
        // The rows on the server, never a submitted id, decide what an event
        // can act on.
        self.load(db, scope).await?;
        let Some(company) = self.company.filter(|_| self.clocks.is_some()) else {
            self.message(
                StatusKind::Error,
                bilibi_ui::forbidden("set up time clocks for this company"),
            );
            return Ok(());
        };
        let chosen = payload["id"]
            .as_str()
            .and_then(|id| id.parse::<i64>().ok())
            .and_then(|id| self.clock(id))
            .cloned();
        match (event, chosen) {
            ("open_create", _) => {
                self.close();
                self.dialog = Dialog::Form(None);
            }
            ("edit", Some(clock)) => {
                self.close();
                self.form = HashMap::from([
                    ("name".into(), clock.name),
                    (
                        "clocking_location_id".into(),
                        clock
                            .clocking_location_id
                            .map(|id| id.to_string())
                            .unwrap_or_default(),
                    ),
                ]);
                self.dialog = Dialog::Form(Some(clock.id));
            }
            ("connection", Some(clock)) => self.dialog = Dialog::Connection(clock.id, None),
            ("replace_secret", Some(clock)) => self.dialog = Dialog::Replace(clock.id),
            ("switch", Some(clock)) => {
                self.submit(
                    db,
                    scope,
                    credential,
                    "switch",
                    "people.attendance.time_clock.switch",
                    json!({"company_id": company, "id": clock.id, "enabled": !clock.enabled}),
                )
                .await?;
            }
            ("save_clock", _) => self.save(db, scope, credential, company, payload).await?,
            ("confirm_replace", _) => {
                let Dialog::Replace(id) = self.dialog else {
                    return Ok(());
                };
                if let Some(saved) = self
                    .submit(
                        db,
                        scope,
                        credential,
                        "confirm_replace",
                        "people.attendance.time_clock.replace_secret",
                        json!({"company_id": company, "id": id}),
                    )
                    .await?
                {
                    self.show_secret(&saved)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn show_secret(&mut self, saved: &Value) -> Result<()> {
        let id = saved["id"].as_i64().ok_or(Error::Internal)?;
        let secret = saved["secret"].as_str().ok_or(Error::Internal)?;
        self.close();
        self.dialog = Dialog::Connection(id, Some(secret.to_owned()));
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        company: i64,
        payload: &Value,
    ) -> Result<()> {
        let Dialog::Form(editing) = self.dialog else {
            return Ok(());
        };
        self.form = params::form_values_checked(payload, "clock", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        self.errors.clear();
        let mut input = json!({"company_id": company, "name": self.value("name").trim()});
        let location =
            params::positive_id(self.form.get("clocking_location_id").map(String::as_str));
        // An edit says so when the clock no longer has a location.
        if location.is_some() || editing.is_some() {
            input["clocking_location_id"] = json!(location);
        }
        if let Some(id) = editing {
            input["id"] = json!(id);
            let saved = self
                .submit(
                    db,
                    scope,
                    credential,
                    "save_clock",
                    "people.attendance.time_clock.update",
                    input,
                )
                .await?;
            if saved.is_some() {
                self.close();
                self.message(StatusKind::Success, "Time clock saved.");
            }
        } else if let Some(saved) = self
            .submit(
                db,
                scope,
                credential,
                "save_clock",
                "people.attendance.time_clock.create",
                input,
            )
            .await?
        {
            self.show_secret(&saved)?;
        }
        Ok(())
    }

    fn value(&self, key: &str) -> &str {
        self.form.get(key).map_or("", String::as_str)
    }
    fn errors_of(&self, key: &str) -> Vec<String> {
        self.errors
            .iter()
            .filter(|error| error.field == key)
            .map(|error| error.message.clone())
            .collect()
    }

    fn moment(&self, id: String, at: Option<Timestamp>, reason: &str) -> Result<Html> {
        let Some(at) = at else {
            return Ok(Html::text("—"));
        };
        let shown = self.display.render(
            at,
            bilibi_datetime::Format::DateTime,
            bilibi_datetime::Precision::Minute,
        );
        html(&Moment {
            id,
            instant: bilibi_ui::flex_table::Instant::new(
                &shown.iso,
                &shown.text,
                &shown.company,
                &shown.utc,
                shown.mode.as_str(),
            ),
            reason,
        })
    }

    fn table(&self, clocks: &[TimeClock]) -> Result<Html> {
        let mut rows = Vec::with_capacity(clocks.len());
        for clock in clocks {
            let id = clock.id.to_string();
            let mut row = FlexRow::new(&id)
                .slot("name", Html::text(&clock.name))
                .slot(
                    "location",
                    Html::text(clock.clocking_location.as_deref().unwrap_or("—")),
                )
                .slot(
                    "enabled",
                    html(&Toggle {
                        on: clock.enabled,
                        label: &format!("Accept punches from {}", clock.name),
                        id: &format!("time-clock-{id}-enabled"),
                        event: "switch",
                        name: "id",
                        value: &id,
                        disabled: false,
                    })?,
                )
                .slot(
                    "last_punch",
                    self.moment(format!("time-clock-{id}-punch"), clock.last_punch_at, "")?,
                )
                .slot(
                    "last_refused",
                    self.moment(
                        format!("time-clock-{id}-refused"),
                        clock.last_refused_at,
                        clock.last_refusal.as_deref().unwrap_or_default(),
                    )?,
                );
            row.dom_id = Some(format!("time-clock-{id}"));
            let mut actions = html(&IconButton {
                event: "edit",
                name: "id",
                value: &id,
                aria_label: &format!("Edit {}", clock.name),
                ..IconButton::edit("Edit")
            })?;
            actions.push(&html(&IconButton {
                event: "connection",
                name: "id",
                value: &id,
                aria_label: &format!("Connection of {}", clock.name),
                ..IconButton::new("link", "Connection")
            })?);
            row.actions = actions;
            rows.push(row);
        }
        let none = rows.is_empty();
        let mut table =
            FlexTable::new("attendance-clocks-table", self.columns.flex_columns(), rows)
                .phone_columns(&["name", "enabled", "last_punch", "last_refused", "location"]);
        table.event = "grid";
        table.actions = true;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.caption = "Time clocks";
        if none {
            table.empty = Some(TableEmpty::State(EmptyState::missing(
                "No time clocks in this company.",
                "",
            )));
        }
        html(&table)
    }

    /// Shown in place of the address while the public site is off.
    fn site_off(&self, id: &str) -> Result<Html> {
        let mut body = Html::text("Time clocks connect through the public site, and it is off. ");
        body.push(&if self.opens_site {
            html(&Button {
                href: bilibi_public::PAGE_PATH,
                body: Html::text("Open Public site"),
                ..Button::default()
            })?
        } else {
            Html::text("Ask your administrator to turn it on.")
        });
        html(&Alert {
            id,
            kind: StatusKind::Warning,
            body,
            ..Alert::default()
        })
    }

    fn render(&self) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            if *kind == StatusKind::Success {
                flash.success = text;
            } else {
                flash.error = text;
            }
        }
        let company = Field::in_form("company", "company_id")
            .label("Company")
            .kind(InputKind::Select)
            .value(self.company.map(|id| id.to_string()).unwrap_or_default())
            .options(
                self.companies
                    .iter()
                    .map(|company| Choice::new(&company.name, company.id.to_string()))
                    .collect(),
            );
        let body = match &self.clocks {
            Some(clocks) => {
                let mut body = if self.address.is_none() {
                    self.site_off("time-clocks-site-off")?
                } else {
                    Html::EMPTY
                };
                body.push(&self.table(clocks)?);
                body
            }
            None => html(&EmptyState::missing(
                "No active company is available for time clocks.",
                "",
            ))?,
        };
        View {
            flash,
            create: if self.clocks.is_some() {
                html(&self.create_dialog().opener())?
            } else {
                Html::EMPTY
            },
            tabs: self.held.strip(PATH, self.company)?,
            has_company: self.company.is_some(),
            company_form: html(&Form {
                id: "attendance-clocks-company",
                event: "select_company",
                change: true,
                body: html(&company)?,
                ..Form::default()
            })?,
            body,
            dialog: self.dialog()?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for State {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Params(query) => {
                    self.company = params::positive_id(query.get("company_id").map(String::as_str));
                    self.close();
                }
                LiveInput::Event(payload) => {
                    self.event(r.db, r.scope, r.credential, payload).await?;
                }
                LiveInput::Refresh => {}
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.render()?,
                query: self
                    .company
                    .map(|id| HashMap::from([("company_id".into(), id.to_string())]))
                    .unwrap_or_default(),
                rows: self.clocks.as_ref().map_or(0, Vec::len),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(path = "time_clocks.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    create: Html,
    tabs: Html,
    has_company: bool,
    company_form: Html,
    body: Html,
    dialog: Html,
}
/// When something happened, with the reason under it when there is one.
#[derive(Template)]
#[template(
    source = "{% import \"flex_table.html\" as table %}<div class=\"min-w-0\">{% call table::instant(id=id, i=instant) %}{% endcall %}{% if !reason.is_empty() %}<span class=\"block whitespace-normal text-xs text-ink-muted\">{{ reason }}</span>{% endif %}</div>",
    ext = "html"
)]
struct Moment<'a> {
    id: String,
    instant: bilibi_ui::flex_table::Instant,
    reason: &'a str,
}
