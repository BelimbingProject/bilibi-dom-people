//! My attendance, mirroring Bilimbi Attendance.Web.MyLive. The page never
//! stores an employee identity: every facade read/write resolves it afresh.
use crate::{
    AdjustmentRequest, Attendance, AttendanceError, Day, EventType, NewAdjustment, PublishedShift,
    Rules, ADJUSTMENTS_APPROVE, SELF_ROSTER_DAYS, SELF_VIEW,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, BuiltinColumn, ColumnsOutcome, Html, ListColumns, ListSpec, ListState, LocationReport,
    StatusKind,
};
use jiff::{tz::TimeZone, Timestamp};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

pub(crate) const PAGES: &str = "people/attendance.my_pages";
fn permission_refusal() -> String {
    bilibi_ui::forbidden("use attendance self-service")
}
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
impl Core {
    async fn submit(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &'static str,
        contract: &'static str,
        input: Value,
    ) -> std::result::Result<Value, AttendanceError> {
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
            .map_err(crate::agent_errors::page_error)
    }
}
impl Page<Scope, Error> for Pages {
    fn title(&self, _: &str) -> Option<&'static str> {
        Some("My attendance")
    }
    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = MyAttendance::new(self.0.clone(), r.query)?;
            state
                .load(r.db, r.scope.ok_or(Error::Unauthorized)?, true)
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
            Ok(Some(Box::new(MyAttendance::new(self.0.clone(), r.query)?)
                as Box<dyn LiveState<Scope, Error>>))
        })
    }
}
pub(super) struct Records {
    pub(super) rules: Rules,
    pub(super) days: Vec<Day>,
    pub(super) shifts: Vec<PublishedShift>,
    pub(super) requests: Vec<AdjustmentRequest>,
    pub(super) requires_approval: bool,
    pub(super) approvers: Vec<String>,
    pub(super) user_id: i64,
    pub(super) can_clock: bool,
    pub(super) can_manage_rules: bool,
}
pub(super) struct MyAttendance {
    core: Arc<Core>,
    pub(super) records: Option<Records>,
    company: Option<i64>,
    pub(super) columns: [ListColumns; 3],
    pub(super) lists: [ListState; 3],
    clock_key: String,
    request_key: String,
    pub(super) pending_cancel: Option<i64>,
    pub(super) form: HashMap<String, String>,
    pub(super) flash: Option<(StatusKind, String)>,
}
pub(super) fn render(t: &impl Template) -> Result<Html> {
    Html::render(t).map_err(|_| Error::Internal)
}
impl MyAttendance {
    fn new(core: Arc<Core>, query: &HashMap<String, String>) -> Result<Self> {
        let cols = |id, pairs: &[(&str, &str)]| {
            ListColumns::mount(
                id,
                pairs
                    .iter()
                    .map(|(key, label)| BuiltinColumn::new(key, label))
                    .collect(),
            )
            .map_err(|_| Error::Internal)
        };
        let list = |prefix: &str, bound| {
            ListState::parse(
                query,
                ListSpec {
                    page_sizes: vec![bound],
                    default_page_size: bound,
                    param_prefix: prefix.into(),
                    omit_defaults: true,
                    ..ListSpec::default()
                }
                .shared()
                .map_err(|_| Error::Internal)?,
            )
            .map_err(|_| Error::Internal)
        };
        Ok(Self {
            core,
            records: None,
            company: None,
            columns: [
                cols(
                    "my-attendance-days",
                    &[
                        ("date", "Date"),
                        ("status", "Status"),
                        ("minutes", "Minutes"),
                    ],
                )?,
                cols(
                    "my-attendance-shifts",
                    &[("date", "Date"), ("shift", "Shift")],
                )?,
                cols(
                    "my-attendance-requests",
                    &[
                        ("event", "Clock event"),
                        ("time", "Time"),
                        ("status", "Status"),
                        ("by", "By"),
                        ("note", "Note"),
                    ],
                )?,
            ],
            lists: [
                list("days_", 31)?,
                list("shifts_", 14)?,
                list("requests_", 20)?,
            ],
            clock_key: uuid::Uuid::new_v4().to_string(),
            request_key: uuid::Uuid::new_v4().to_string(),
            pending_cancel: None,
            form: HashMap::new(),
            flash: None,
        })
    }
    async fn read(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> crate::Result<Records> {
        let a = &self.core.attendance;
        let days = a.self_days(db, scope, company).await?;
        let rules = a.rules(db, scope, company).await?;
        let zone = TimeZone::get(&rules.timezone).map_err(|_| AttendanceError::InvalidTime)?;
        let today = Timestamp::now().to_zoned(zone).date();
        let shifts = a
            .self_roster(db, scope, company, today, SELF_ROSTER_DAYS)
            .await?;
        let requests = a.self_adjustments(db, scope, company).await?;
        let requires_approval = a.requires_approval(db, scope, company).await?;
        let client = db.get().await.map_err(Error::from)?;
        let can_manage_rules =
            authorization::allowed(&**client, scope, company, crate::RULES_MANAGE).await;
        let approvers = if requires_approval {
            if authorization::allowed(&**client, scope, company, ADJUSTMENTS_APPROVE).await {
                vec![]
            } else {
                let own = a
                    .workforce
                    .self_employee(&**client, scope, company)
                    .await
                    .ok()
                    .map(|me| me.employee_id);
                a.workforce
                    .approvers(
                        &**client,
                        scope,
                        company,
                        ADJUSTMENTS_APPROVE,
                        Some(scope.user()),
                        own,
                    )
                    .await
                    .unwrap_or_default()
            }
        } else {
            vec![]
        };
        Ok(Records {
            rules,
            days,
            shifts,
            requests,
            requires_approval,
            approvers,
            user_id: scope.user(),
            can_clock: scope.impersonator().is_none(),
            can_manage_rules,
        })
    }
    async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        rows_changed: bool,
    ) -> Result<()> {
        self.company = scope.current_company().map(|id| id.get());
        self.records = match self.company {
            Some(company) => match self.read(db, scope, company).await {
                Ok(records) => Some(records),
                Err(AttendanceError::Failed(error)) => return Err(error),
                Err(_) => None,
            },
            None => None,
        };
        if let Some(r) = &self.records {
            if rows_changed {
                self.columns[0].load(&r.days, |d| d.on_date.to_string());
                self.columns[1].load(&r.shifts, |s| s.on_date.clone());
                self.columns[2].load(&r.requests, |r| r.id.to_string());
            }
        } else {
            self.pending_cancel = None;
        }
        Ok(())
    }
    fn error(&mut self, message: impl Into<String>) {
        self.flash = Some((StatusKind::Error, message.into()));
    }
    fn success(&mut self, message: &str) {
        self.flash = Some((StatusKind::Success, message.into()));
    }
    async fn permitted(&mut self, db: &Db, scope: &Scope) -> Result<bool> {
        let Some(company) = self.company else {
            self.error(permission_refusal());
            return Ok(false);
        };
        let c = db.get().await?;
        match authorization::authorize(&**c, scope, company, SELF_VIEW).await {
            Ok(_) => Ok(true),
            Err(bilibi_people_workforce::WorkforceError::Failed(e)) => Err(e),
            Err(_) => {
                self.error(permission_refusal());
                self.records = None;
                self.pending_cancel = None;
                Ok(false)
            }
        }
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<bool> {
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "clear-flash" {
            if self
                .flash
                .as_ref()
                .is_some_and(|(k, _)| Some(k.name()) == payload.get("key").and_then(Value::as_str))
            {
                self.flash = None;
            }
            return Ok(false);
        }
        if kind == "cancel_confirmation" {
            self.pending_cancel = None;
            return Ok(false);
        }
        if let Some(index) = ["days_grid", "shifts_grid", "requests_grid"]
            .iter()
            .position(|event| *event == kind)
        {
            let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                .map_err(bilibi_database::Error::refused)?;
            let _: ColumnsOutcome = self.columns[index].handle(&values);
            return Ok(false);
        }
        if !self.permitted(db, scope).await? {
            return Ok(true);
        }
        let Some(company) = self.company else {
            return Ok(true);
        };
        match kind {
            "adjustment_time" => {
                self.read_adjustment(payload)?;
                return Ok(false);
            }
            "clock" => {
                let Some(r) = &self.records else {
                    self.error("Self clocking is unavailable for this account.");
                    return Ok(true);
                };
                if !r.can_clock || !r.rules.self_clock_enabled {
                    self.error("Self clocking is unavailable for this account.");
                    return Ok(true);
                }
                let mut coordinates = (None, None);
                if r.rules.location_required {
                    match LocationReport::from_event(payload) {
                        Some(LocationReport::Position {
                            latitude,
                            longitude,
                            ..
                        }) => {
                            coordinates = (
                                Decimal::from_f64_retain(latitude),
                                Decimal::from_f64_retain(longitude),
                            )
                        }
                        Some(report) => {
                            self.error(match report {
                                LocationReport::PermissionDenied => "Location permission was refused, so allow browser access or record a missed punch below.".into(),
                                LocationReport::InsecureContext => format!("{} Or record a missed punch below.", report.refusal().unwrap_or_default()),
                                _ => "Your location is unavailable, so check browser access or record a missed punch below.".into(),
                            });
                            return Ok(true);
                        }
                        None => {
                            self.error("A valid location is required here, so try again or record a missed punch below.");
                            return Ok(true);
                        }
                    }
                }
                let Some(event_type) = payload
                    .get("event_type")
                    .and_then(Value::as_str)
                    .and_then(EventType::parse)
                    .filter(|e| matches!(e, EventType::In | EventType::Out))
                else {
                    self.error("Clock event could not be recorded.");
                    return Ok(true);
                };
                let mut input = json!({
                    "company_id": company,
                    "event_type": event_type.as_str(),
                    "event_key": self.clock_key,
                });
                if let Some(latitude) = &coordinates.0 {
                    input["latitude"] = Value::String(latitude.to_string());
                }
                if let Some(longitude) = &coordinates.1 {
                    input["longitude"] = Value::String(longitude.to_string());
                }
                match self
                    .core
                    .submit(
                        db,
                        scope,
                        credential,
                        "clock",
                        "people.attendance.self.clock",
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.clock_key = uuid::Uuid::new_v4().to_string();
                        self.success("Clock event recorded.");
                    }
                    Err(AttendanceError::LocationRequired | AttendanceError::InvalidEvent) => self
                        .error(
                            "A valid location is required here, so try again or record a missed punch below.",
                        ),
                    Err(AttendanceError::OutsideClockingLocation) => self.error(
                        "You are outside approved clocking locations, so move inside one or record a missed punch below.",
                    ),
                    Err(
                        AttendanceError::SelfClockUnavailable | AttendanceError::Unavailable(_),
                    ) => self.error("Clocking is unavailable for this account."),
                    Err(e) => self.refused(e, "Clock event could not be recorded.")?,
                }
            }
            "request_adjustment" => {
                self.read_adjustment(payload)?;
                let Some(event_type) = self
                    .form
                    .get("event_type")
                    .and_then(|s| EventType::parse(s))
                    .filter(|e| matches!(e, EventType::In | EventType::Out))
                else {
                    self.error("Choose clock in or out, a time, and give a reason.");
                    return Ok(true);
                };
                let new = NewAdjustment {
                    request_key: self.request_key.clone(),
                    event_type,
                    local_at: format!(
                        "{}{}",
                        self.form.get("local_at").map_or("", String::as_str),
                        self.form.get("offset").map_or("", String::as_str)
                    ),
                    reason: self.form.get("reason").cloned().unwrap_or_default(),
                };
                match self
                    .core
                    .submit(
                        db,
                        scope,
                        credential,
                        "request_adjustment",
                        "people.attendance.adjustment.submit",
                        json!({
                            "company_id": company,
                            "request_key": new.request_key,
                            "event_type": new.event_type.as_str(),
                            "local_at": new.local_at,
                            "reason": new.reason
                        }),
                    )
                    .await
                {
                    Ok(saved) => {
                        self.request_key = uuid::Uuid::new_v4().to_string();
                        self.form.clear();
                        if saved["result"]["status"] == "recorded" {
                            self.success("Missed punch recorded.");
                        } else {
                            self.success("Adjustment request submitted.");
                        }
                    }
                    Err(e) => {
                        self.refused(e, "Choose clock in or out, a time, and give a reason.")?
                    }
                }
            }
            "cancel_adjustment" => {
                let id = payload
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<i64>().ok());
                self.pending_cancel = id.filter(|id| {
                    self.records.as_ref().is_some_and(|r| {
                        r.requests.iter().any(|req| {
                            req.id == *id
                                && req.status == "pending"
                                && (!req.approval_pending || req.requested_by_user_id == r.user_id)
                        })
                    })
                });
                if self.pending_cancel.is_none() {
                    self.error("The request can no longer be cancelled.");
                }
            }
            "confirm_cancel" => {
                if let Some(id) = self.pending_cancel.take() {
                    match self
                        .core
                        .submit(
                            db,
                            scope,
                            credential,
                            "confirm_cancel",
                            "people.attendance.adjustment.cancel",
                            json!({"company_id": company, "id": id}),
                        )
                        .await
                    {
                        Ok(_) => self.success("Adjustment request cancelled."),
                        Err(e) => self.refused(e, "The request can no longer be cancelled.")?,
                    }
                }
            }
            _ => self.error("That action is unavailable."),
        }
        Ok(true)
    }
    fn read_adjustment(&mut self, payload: &Value) -> Result<()> {
        let mut form = params::form_values_checked(payload, "adjustment", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        if form.get("local_at") != self.form.get("local_at") {
            form.remove("offset");
        }
        self.form = form;
        Ok(())
    }
    fn refused(&mut self, e: AttendanceError, fallback: &str) -> Result<()> {
        let message = match e {
            AttendanceError::Failed(e) => return Err(e),
            AttendanceError::Unauthorized => permission_refusal(),
            AttendanceError::NotLinked => e.to_string(),
            AttendanceError::RepeatedTime
            | AttendanceError::SkippedTime
            | AttendanceError::InvalidTime
            | AttendanceError::FutureTime
            | AttendanceError::OutsideWindow
            | AttendanceError::DuplicateRequest
            | AttendanceError::CompanyArchived => e.to_string(),
            AttendanceError::Unavailable(_) => {
                "Adjustment requests are unavailable for this account.".into()
            }
            _ => fallback.into(),
        };
        self.error(message);
        Ok(())
    }
}
impl LiveState<Scope, Error> for MyAttendance {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.load(r.db, r.scope, false).await?;
            let changed = match r.input {
                LiveInput::Event(payload) => {
                    self.event(r.db, r.scope, r.credential, payload).await?
                }
                _ => true,
            };
            if changed {
                self.load(r.db, r.scope, true).await?;
            }
            Ok(LiveBody {
                html: self.render()?,
                rows: self
                    .records
                    .as_ref()
                    .map_or(0, |r| r.days.len() + r.shifts.len() + r.requests.len()),
                ..Default::default()
            })
        })
    }
}
