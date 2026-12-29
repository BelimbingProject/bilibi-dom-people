//! One employee's attendance day, and the dialog that corrects a punch on it.
//! Payroll links here from a day it cannot use.
use super::{render, row, submit, text, Core, Flash, Table};
use crate::{
    adjustments::{punch_time, PunchTime},
    AttendanceError, EventType, FieldError, Punch, PunchDay, PunchProblem, Rostered,
    ADJUSTMENTS_APPROVE, PUNCHES_MANAGE, PUNCHES_PATH,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::{authorization, CompanySummary};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ActionLink, Alert, BackLink, Button, ButtonVariant, Choice, CreateDialog, EmptyState,
    Field, FilterToolbar, FlashMap, Form, Html, IconButton, InputKind, ModalWidth, StatusKind,
    ToolbarControl,
};
use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
    Timestamp,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

mod dialog;

const FIELDS: &str = "punch";
/// The most employees the chooser lists before typing narrows them.
const EMPLOYEE_CHOICES: usize = 50;

#[derive(Template)]
#[template(path = "punches.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    back: Html,
    create: Html,
    chooser: Html,
    notices: Html,
    table: Html,
    dialog: Html,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Add,
    Change(i64),
    Remove(i64),
}

pub(super) struct Punches {
    core: Arc<Core>,
    company_id: Option<i64>,
    employee_id: Option<i64>,
    date: Option<Date>,
    return_to: Option<String>,
    companies: Vec<CompanySummary>,
    employees: BTreeMap<i64, String>,
    /// What is typed in the employee chooser.
    employee_query: String,
    day: Option<PunchDay>,
    can_review_requests: bool,
    dialog: Option<Action>,
    form: HashMap<String, String>,
    errors: Vec<FieldError>,
    refused: Option<String>,
    request_key: String,
    table: Table,
    flash: Flash,
}

/// Only a page of this site may be offered as the way back.
fn local_path(value: Option<&String>) -> Option<String> {
    value
        .filter(|path| path.starts_with('/') && !path.starts_with("//") && !path.contains('\\'))
        .cloned()
}

impl Punches {
    pub(super) fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        let mut page = Self {
            core,
            company_id: None,
            employee_id: None,
            date: None,
            return_to: None,
            companies: vec![],
            employees: BTreeMap::new(),
            employee_query: String::new(),
            day: None,
            can_review_requests: false,
            dialog: None,
            form: HashMap::new(),
            errors: vec![],
            refused: None,
            request_key: String::new(),
            table: Table::new(
                "attendance-punches",
                "punch_grid",
                &[
                    ("time", "Time"),
                    ("punch", "Punch"),
                    ("source", "From"),
                    ("note", "Note"),
                ],
            )?
            // A phone card must still say who changed a punch and why.
            .phone(&["time", "punch", "note", "source"]),
            flash: Flash::default(),
        };
        page.address(query);
        Ok(page)
    }

    fn address(&mut self, query: &HashMap<String, String>) {
        self.company_id = params::positive_id(query.get("company_id").map(String::as_str));
        self.employee_id = params::positive_id(query.get("employee_id").map(String::as_str));
        self.date = query.get("date").and_then(|date| date.parse().ok());
        self.return_to = local_path(query.get("return_to"));
        self.close();
    }

    fn close(&mut self) {
        self.dialog = None;
        self.form.clear();
        self.errors.clear();
        self.refused = None;
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let attendance = self.core.attendance.clone();
        {
            let client = db.get().await?;
            self.companies = match authorization::company_choices(
                &**client,
                scope,
                PUNCHES_MANAGE,
                self.company_id,
            )
            .await
            {
                Ok(companies) => companies,
                Err(error) => {
                    super::refusal(error.into())?;
                    vec![]
                }
            };
        }
        if !self.companies.iter().any(|c| Some(c.id) == self.company_id) {
            self.company_id = scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| self.companies.iter().any(|c| c.id == *id))
                .or_else(|| self.companies.first().map(|c| c.id));
        }
        self.employees.clear();
        self.day = None;
        self.can_review_requests = false;
        let Some(company) = self.company_id else {
            self.close();
            return Ok(());
        };
        {
            let client = db.get().await?;
            if self.date.is_none() {
                match attendance.punch_today(&**client, scope, company).await {
                    Ok(today) => self.date = Some(today),
                    Err(error) => self.refuse_read(error)?,
                }
            }
            if let Some(date) = self.date {
                match attendance
                    .punch_employees(&**client, scope, company, date)
                    .await
                {
                    Ok(employees) => self.employees = employees,
                    Err(error) => self.refuse_read(error)?,
                }
            }
            self.can_review_requests =
                authorization::allowed(&**client, scope, company, ADJUSTMENTS_APPROVE).await;
        }
        if let (Some(employee), Some(date)) = (self.employee_id, self.date) {
            match attendance
                .punch_day(db, scope, company, employee, date)
                .await
            {
                Ok(day) => {
                    // Someone who has since left is still the day's owner.
                    self.employees.entry(employee).or_insert_with(|| {
                        format!("{} ({})", day.employee_name, day.employee_number)
                    });
                    self.day = Some(day);
                }
                Err(AttendanceError::NotFound) => {
                    self.employee_id = None;
                    self.flash
                        .error("That employee is not in this company. Choose another.");
                }
                Err(error) => self.refuse_read(error)?,
            }
        }
        if self.day.is_none() {
            self.close();
        }
        if let Some(day) = &self.day {
            self.table.load(&day.punches, |punch| punch.id.to_string());
        }
        Ok(())
    }

    fn refuse_read(&mut self, error: AttendanceError) -> Result<()> {
        let message = match super::refusal(error)? {
            AttendanceError::Unauthorized => {
                bilibi_ui::forbidden("correct punches for this company")
            }
            other => other.to_string(),
        };
        self.flash.error(&message);
        Ok(())
    }

    /// The attendance zone of the loaded day.
    fn zone(&self) -> Option<TimeZone> {
        TimeZone::get(&self.day.as_ref()?.timezone).ok()
    }

    fn archived(&self) -> bool {
        self.companies
            .iter()
            .any(|c| Some(c.id) == self.company_id && c.archived)
    }

    fn writable(&self) -> bool {
        !self.archived() && self.day.as_ref().is_some_and(|d| !d.own_punches_locked)
    }

    fn punch(&self, id: i64) -> Option<&Punch> {
        self.day
            .as_ref()?
            .punches
            .iter()
            .find(|p| p.id == id && p.removed.is_none())
    }

    /// The local date and clock time of a stored punch.
    fn local(&self, at: &str) -> Option<(Date, Time)> {
        let zoned = at.parse::<Timestamp>().ok()?.to_zoned(self.zone()?);
        Some((zoned.date(), zoned.time()))
    }

    fn clock_time(&self, at: &str) -> String {
        self.local(at)
            .map(|(_, time)| time.strftime("%H:%M").to_string())
            .unwrap_or_default()
    }

    async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        match text(payload, "type").as_str() {
            "clear-flash" => self.flash.clear(payload),
            "punch_grid" => self.table.event(payload)?,
            "close_punch" => self.close(),
            "filters" => {
                let form = params::form_values_checked(payload, "filters", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(company) =
                    params::positive_id(form.get("company_id").map(String::as_str))
                {
                    if Some(company) != self.company_id {
                        self.company_id = Some(company);
                        self.employee_id = None;
                        self.close();
                        return Ok(());
                    }
                }
                self.employee_query = form.get("employee_id_search").cloned().unwrap_or_default();
                if let Some(employee) = form.get("employee_id") {
                    self.employee_id = params::positive_id(Some(employee));
                }
                // Clearing the date goes back to today.
                if let Some(date) = form.get("date") {
                    self.date = date.parse().ok();
                }
                self.close();
            }
            "open_add" => {
                self.load(db, scope).await?;
                if self.writable() {
                    self.open(Action::Add);
                }
            }
            event @ ("open_change" | "open_remove") => {
                self.load(db, scope).await?;
                let id = params::positive_id(payload.get("id").and_then(Value::as_str));
                match id.filter(|id| self.writable() && self.punch(*id).is_some()) {
                    Some(id) => self.open(if event == "open_change" {
                        Action::Change(id)
                    } else {
                        Action::Remove(id)
                    }),
                    None => self.flash.error(&AttendanceError::PunchChanged.to_string()),
                }
            }
            "save_punch" => self.save(db, scope, credential, payload).await?,
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn chooser(&self) -> Result<Html> {
        let mut controls = vec![];
        if self.companies.len() > 1 {
            controls.push(ToolbarControl::select(
                "punches-company",
                "company_id",
                "Company",
                &self
                    .company_id
                    .map_or_else(String::new, |id| id.to_string()),
                self.companies
                    .iter()
                    .map(|c| Choice::new(c.name.clone(), c.id.to_string()))
                    .collect(),
            ));
        }
        let picked = self
            .employee_id
            .and_then(|id| self.employees.get_key_value(&id))
            .map_or_else(
                || Choice::new("Employee", ""),
                |(id, label)| Choice::new(label.clone(), id.to_string()),
            );
        let typed = self.employee_query.trim().to_lowercase();
        let mut found = self
            .employees
            .iter()
            .filter(|(_, label)| label.to_lowercase().contains(&typed))
            .collect::<Vec<_>>();
        found.sort_by_key(|(_, label)| label.to_lowercase());
        controls.push(ToolbarControl::combobox(
            "punches-employee",
            "employee_id",
            "Employee",
            &picked,
            "",
            &self.employee_query,
            found
                .into_iter()
                .take(EMPLOYEE_CHOICES)
                .map(|(id, label)| Choice::new(label.clone(), id.to_string()))
                .collect(),
        ));
        controls.push(ToolbarControl::date(
            "punches-date",
            "date",
            "Date",
            &self.date.map_or_else(String::new, |d| d.to_string()),
        ));
        render(&FilterToolbar::new("punches-filters", controls))
    }

    fn notices(&self) -> Result<Html> {
        let Some(day) = &self.day else {
            return Ok(Html::EMPTY);
        };
        let mut notices = Html::EMPTY;
        if self.archived() {
            notices.push(&alert(
                "punches-archived",
                StatusKind::Info,
                Html::text(&AttendanceError::CompanyArchived.to_string()),
            )?);
        } else if day.own_punches_locked {
            notices.push(&alert(
                "punches-own",
                StatusKind::Info,
                Html::text(&AttendanceError::OwnPunches.to_string()),
            )?);
        }
        if !day.problems.is_empty() {
            let mut body = Html::EMPTY;
            for problem in &day.problems {
                let mut line = Html::text(&problem.to_string());
                if let PunchProblem::Overlaps(other) = problem {
                    line.push(&Html::text(" "));
                    line.push(&render(&ActionLink {
                        href: &self.day_address(*other),
                        body: Html::text("Open that day"),
                        ..ActionLink::default()
                    })?);
                }
                body.push(&render(&Line { body: line })?);
            }
            notices.push(&alert("punches-problems", StatusKind::Warning, body)?);
        }
        for request in &day.requests {
            let mut body = Html::text(&format!(
                "They asked for a {} at {}. ",
                crate::breaks::punch_label(request.event_type.as_str()).to_lowercase(),
                self.clock_time(&request.proposed_at),
            ));
            if self.can_review_requests {
                body.push(&render(&ActionLink {
                    href: &format!(
                        "/people/attendance/approvals?company_id={}",
                        self.company_id.unwrap_or_default()
                    ),
                    body: Html::text("Review the request"),
                    ..ActionLink::default()
                })?);
            }
            notices.push(&alert("punches-request", StatusKind::Info, body)?);
        }
        let mut facts = vec![];
        if let Some(minutes) = day.worked_minutes {
            facts.push(format!("Worked {} h {} min.", minutes / 60, minutes % 60));
        }
        match day.rostered {
            Some(Rostered::Shift {
                start_minute,
                end_minute,
            }) => facts.push(format!(
                "Rostered {:02}:{:02} to {:02}:{:02}.",
                start_minute / 60,
                start_minute % 60,
                end_minute / 60,
                end_minute % 60
            )),
            Some(Rostered::Rest) => facts.push("Rostered to rest.".into()),
            None => {}
        }
        if !facts.is_empty() {
            notices.push(&render(&Line {
                body: Html::text(&facts.join(" ")),
            })?);
        }
        Ok(notices)
    }

    fn day_address(&self, date: Date) -> String {
        bilibi_ui::params::address(PUNCHES_PATH, &self.query_for(date))
    }

    fn query_for(&self, date: Date) -> HashMap<String, String> {
        let mut query = HashMap::from([("date".to_owned(), date.to_string())]);
        if let Some(company) = self.company_id {
            query.insert("company_id".into(), company.to_string());
        }
        if let Some(employee) = self.employee_id {
            query.insert("employee_id".into(), employee.to_string());
        }
        if let Some(path) = &self.return_to {
            query.insert("return_to".into(), path.clone());
        }
        query
    }

    fn table(&self) -> Result<Html> {
        let Some(day) = &self.day else {
            return render(
                &EmptyState::missing(
                    if self.companies.is_empty() {
                        "You cannot correct punches in any company."
                    } else {
                        "Choose an employee."
                    },
                    "",
                )
                .id("punches-empty"),
            );
        };
        let writable = self.writable();
        let mut rows = Vec::with_capacity(day.punches.len());
        // What counts first; what was taken out follows.
        let mut punches = day.punches.iter().collect::<Vec<_>>();
        punches.sort_by_key(|punch| punch.removed.is_some());
        for punch in punches {
            let label = crate::breaks::punch_label(punch.event_type.as_str());
            let time = self.clock_time(&punch.occurred_at);
            let shown = match self.local(&punch.occurred_at) {
                Some((on, _)) if Some(on) != self.date => format!(
                    "{time}, {}",
                    bilibi_datetime::DisplayContext::anonymous().render_date(on)
                ),
                _ => time.clone(),
            };
            let name = match &punch.removed {
                Some(note) if note.replaced => format!("{label} (replaced)"),
                Some(_) => format!("{label} (removed)"),
                None => label.to_owned(),
            };
            let note = match (&punch.removed, &punch.added) {
                (Some(note), _) if note.replaced => String::new(),
                (Some(note), _) => format!("Removed by {}: {}", note.by, note.reason),
                (None, Some(note)) => format!(
                    "{} by {}: {}",
                    if note.replaced { "Changed" } else { "Added" },
                    note.by,
                    note.reason
                ),
                (None, None) => String::new(),
            };
            let source = match punch.source.as_str() {
                "web" => "Employee",
                "adjustment" => "Missed punch",
                "correction" => "Correction",
                other => punch
                    .time_clock
                    .as_deref()
                    .unwrap_or(if other.starts_with("clock:") {
                        "Time clock"
                    } else {
                        other
                    }),
            };
            let mut item = row("punch", punch.id)
                .slot("time", Html::text(&shown))
                .slot("punch", Html::text(&name))
                .slot("source", Html::text(source))
                .slot("note", Html::text(&note));
            item.label = Some(format!("{time} {label}"));
            if writable && punch.removed.is_none() {
                let id = punch.id.to_string();
                let lower = label.to_lowercase();
                let mut actions = render(&IconButton {
                    event: "open_change",
                    name: "id",
                    value: &id,
                    aria_label: &format!("Change the {time} {lower}"),
                    ..IconButton::edit("Change")
                })?;
                actions.push(&render(&IconButton {
                    event: "open_remove",
                    name: "id",
                    value: &id,
                    aria_label: &format!("Remove the {time} {lower}"),
                    ..IconButton::delete("Remove")
                })?);
                item.actions = actions;
            }
            rows.push(item);
        }
        self.table.render_with_actions(
            "Punches",
            rows,
            writable,
            EmptyState::missing("No punches on this day.", "").id("punches-none"),
        )
    }

    pub(super) fn render(&self) -> Result<String> {
        let back = match &self.return_to {
            Some(path) => render(&BackLink {
                href: path,
                ..BackLink::default()
            })?,
            None => Html::EMPTY,
        };
        let create = if self.writable() {
            dialog::opener()?
        } else {
            Html::EMPTY
        };
        View {
            flash: self.flash.map(),
            back,
            create,
            chooser: if self.companies.is_empty() {
                Html::EMPTY
            } else {
                self.chooser()?
            },
            notices: self.notices()?,
            table: self.table()?,
            dialog: self.dialog()?,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

#[derive(Template)]
#[template(source = r#"<div>{{ body }}</div>"#, ext = "html")]
struct Line {
    body: Html,
}

fn alert(id: &str, kind: StatusKind, body: Html) -> Result<Html> {
    render(&Alert {
        id,
        kind,
        body,
        ..Alert::default()
    })
}

impl LiveState<Scope, Error> for Punches {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Event(payload) => {
                    self.event(request.db, request.scope, request.credential, payload)
                        .await?
                }
                LiveInput::Params(params) => self.address(params),
                LiveInput::Refresh => {}
            }
            self.load(request.db, request.scope).await?;
            let query = self
                .date
                .map(|date| self.query_for(date))
                .unwrap_or_default();
            Ok(LiveBody {
                html: self.render()?,
                rows: self.day.as_ref().map_or(0, |day| day.punches.len()),
                query,
                ..LiveBody::default()
            })
        })
    }
}
