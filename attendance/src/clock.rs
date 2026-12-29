//! Clock facts and the day projection (Bilimbi `record_clock/4`,
//! `list_days/3` and the private `write_event`, `shift_day`, `project_day`
//! and `day_view` behind them): the `people_attendance_clock_facts` and
//! `people_attendance_daily_summaries` tables. Private to the facade.
//!
//! Instants are bound and read as RFC 3339 text (`$n::text::timestamptz`,
//! `to_char`) and dates as ISO text: the workspace's `tokio-postgres` has no
//! date or time feature, and a Domain must not turn one on.
use crate::{AttendanceError, Result};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, tz::TimeZone, Span, Timestamp};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_postgres::{GenericClient, Row};

/// How many recent days a self-service read shows (Bilimbi's `limit: 31`).
pub const DAYS_SHOWN: i64 = 31;
/// Bilimbi's bounds on an event key and source.
const KEY_BYTES: std::ops::RangeInclusive<usize> = 1..=160;
const SOURCE_BYTES: std::ops::RangeInclusive<usize> = 1..=32;
pub(super) const SELF_CLOCK_SOURCE: &str = "web";
pub(super) const ADJUSTMENT_SOURCE: &str = "adjustment";

/// What a clock fact records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    In,
    Out,
    BreakIn,
    BreakOut,
}
impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::BreakIn => "break_in",
            Self::BreakOut => "break_out",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "in" => Some(Self::In),
            "out" => Some(Self::Out),
            "break_in" => Some(Self::BreakIn),
            "break_out" => Some(Self::BreakOut),
            _ => None,
        }
    }
}

/// Where a projected day stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DayStatus {
    /// A clock-in with no clock-out yet, within the maximum shift length.
    InProgress,
    /// Invalid punches, an unmatched break on a closed shift or a shift past its limit.
    ExceptionPending,
    /// All shifts have closed within the limit and all breaks are paired.
    ReadyForReview,
}
impl DayStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::ExceptionPending => "exception_pending",
            Self::ReadyForReview => "ready_for_review",
        }
    }
    fn parse(value: &str) -> Option<Self> {
        match value {
            "in_progress" => Some(Self::InProgress),
            "exception_pending" => Some(Self::ExceptionPending),
            "ready_for_review" => Some(Self::ReadyForReview),
            _ => None,
        }
    }
}

/// What records a clock fact: the source's idempotent key (1 to 160
/// bytes), the type, the source (1 to 32 bytes), the instant, and optional
/// coordinates (both or neither).
#[derive(Clone, Debug)]
pub struct ClockInput {
    pub event_key: String,
    pub event_type: EventType,
    pub source: String,
    pub occurred_at: Timestamp,
    pub latitude: Option<Decimal>,
    pub longitude: Option<Decimal>,
}
impl ClockInput {
    pub fn new(
        event_key: impl Into<String>,
        event_type: EventType,
        source: impl Into<String>,
        occurred_at: Timestamp,
    ) -> Self {
        Self {
            event_key: event_key.into(),
            event_type,
            source: source.into(),
            occurred_at,
            latitude: None,
            longitude: None,
        }
    }
}

/// A recorded clock fact, as Bilimbi's `event_view/1` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClockEvent {
    pub id: i64,
    pub event_type: EventType,
    #[serde(serialize_with = "as_text")]
    pub occurred_at: Timestamp,
    pub timezone: String,
    pub source: String,
}

/// One projected day of one employee (Bilimbi's `day_view/3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Day {
    #[serde(serialize_with = "as_text")]
    pub on_date: Date,
    pub status: DayStatus,
    #[serde(serialize_with = "as_optional_text")]
    pub first_in_at: Option<Timestamp>,
    #[serde(serialize_with = "as_optional_text")]
    pub last_out_at: Option<Timestamp>,
    pub worked_minutes: i64,
    pub missing_break: Option<EventType>,
}
/// Instants and dates serialize as their RFC 3339 and ISO text: the
/// workspace's `jiff` carries no serde feature, and a Domain must not turn
/// one on.
fn as_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
fn as_optional_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &Option<T>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.collect_str(value),
        None => serializer.serialize_none(),
    }
}

/// A validated event, with its local date in the company's time zone.
pub(crate) struct Event {
    pub(crate) key: String,
    pub(crate) event_type: EventType,
    pub(crate) source: String,
    pub(crate) occurred_at: Timestamp,
    pub(crate) timezone: String,
    /// The time clock that sent the event, set by its own door only.
    pub(crate) time_clock_id: Option<i64>,
    /// The employee number that clock sent.
    pub(crate) time_clock_employee_number: Option<String>,
    point: Option<(Decimal, Decimal)>,
    pub(crate) on_date: Date,
}
impl Event {
    pub(crate) fn point(&self) -> Option<(Decimal, Decimal)> {
        self.point
    }
}

/// Bilimbi `normalize_event/2`: bounded key and source, coordinates both
/// or neither within ±90 and ±180 kept to six decimals, the instant to the
/// second, and the local date from the company's time zone.
pub(crate) fn normalize(input: &ClockInput, timezone: &str) -> Result<Event> {
    if !KEY_BYTES.contains(&input.event_key.len()) || !SOURCE_BYTES.contains(&input.source.len()) {
        return Err(AttendanceError::InvalidEvent);
    }
    let point = match (input.latitude, input.longitude) {
        (None, None) => None,
        (Some(latitude), Some(longitude)) => {
            Some((coordinate(latitude, 90)?, coordinate(longitude, 180)?))
        }
        _ => return Err(AttendanceError::InvalidEvent),
    };
    let occurred_at = Timestamp::from_second(input.occurred_at.as_second())
        .map_err(|_| AttendanceError::InvalidEvent)?;
    Ok(Event {
        key: input.event_key.clone(),
        event_type: input.event_type,
        source: input.source.clone(),
        occurred_at,
        timezone: timezone.to_owned(),
        time_clock_id: None,
        time_clock_employee_number: None,
        point,
        on_date: local_date(occurred_at, timezone)?,
    })
}

fn coordinate(value: Decimal, bound: i64) -> Result<Decimal> {
    if value.abs() > Decimal::from(bound) {
        return Err(AttendanceError::InvalidEvent);
    }
    // money-rounding: a map coordinate, not money
    Ok(value.round_dp(6))
}

/// The date of an instant in an IANA time zone; a zone the database does
/// not know is a bad rule, not a bad event.
pub(crate) fn local_date(at: Timestamp, timezone: &str) -> Result<Date> {
    let zone = TimeZone::get(timezone).map_err(|_| AttendanceError::InvalidRules)?;
    Ok(at.to_zoned(zone).date())
}

/// A day row.
#[derive(Clone, Debug)]
struct DayRow {
    id: i64,
    company_id: i64,
    employee_id: i64,
    on_date: Date,
    status: DayStatus,
    first_in_at: Option<Timestamp>,
    last_out_at: Option<Timestamp>,
    worked_minutes: i32,
}
impl DayRow {
    fn open_shift(&self) -> bool {
        self.status == DayStatus::InProgress && self.first_in_at.is_some()
    }
    fn audit_values(&self) -> Value {
        json!({
            "company_id": self.company_id,
            "employee_id": self.employee_id,
            "on_date": self.on_date.to_string(),
            "status": self.status.as_str(),
            "first_in_at": self.first_in_at.map(|at| at.to_string()),
            "last_out_at": self.last_out_at.map(|at| at.to_string()),
            "worked_minutes": self.worked_minutes,
        })
    }
    /// `running_since` is the clock-in of an open day's running shift. Each
    /// shift of a split day has its own limit, so the first clock-in is not it.
    fn view(
        &self,
        max_shift_hours: i64,
        now: Timestamp,
        running_since: Option<Timestamp>,
        punches: Vec<String>,
    ) -> Day {
        let status = match running_since {
            Some(clock_in) if seconds_between(clock_in, now) > max_shift_hours * 3600 => {
                DayStatus::ExceptionPending
            }
            _ => self.status,
        };
        Day {
            on_date: self.on_date,
            status,
            first_in_at: self.first_in_at,
            last_out_at: self.last_out_at,
            worked_minutes: i64::from(self.worked_minutes),
            missing_break: crate::breaks::missing(&punches),
        }
    }
}

/// A clock fact row.
#[derive(Clone, Debug)]
struct EventRow {
    id: i64,
    company_id: i64,
    employee_id: i64,
    day_id: i64,
    event_key: String,
    event_type: EventType,
    source: String,
    occurred_at: Timestamp,
    timezone: String,
    actor_user_id: Option<i64>,
    latitude: Option<Decimal>,
    longitude: Option<Decimal>,
    clocking_location_id: Option<i64>,
    time_clock_id: Option<i64>,
    time_clock_employee_number: Option<String>,
}
impl EventRow {
    fn audit_values(&self) -> Value {
        json!({
            "company_id": self.company_id,
            "employee_id": self.employee_id,
            "day_id": self.day_id,
            "event_key": self.event_key,
            "event_type": self.event_type.as_str(),
            "source": self.source,
            "occurred_at": self.occurred_at.to_string(),
            "timezone": self.timezone,
            "actor_user_id": self.actor_user_id,
            "latitude": self.latitude.map(|value| value.to_string()),
            "longitude": self.longitude.map(|value| value.to_string()),
            "clocking_location_id": self.clocking_location_id,
            "time_clock_id": self.time_clock_id,
            "time_clock_employee_number": self.time_clock_employee_number,
        })
    }
    fn view(&self) -> ClockEvent {
        ClockEvent {
            id: self.id,
            event_type: self.event_type,
            occurred_at: self.occurred_at,
            timezone: self.timezone.clone(),
            source: self.source.clone(),
        }
    }
}

const DAY_COLUMNS: &str = "id, company_id, employee_id, to_char(on_date, 'YYYY-MM-DD') AS on_date, status, \
    to_char(first_in_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS first_in_at, \
    to_char(last_out_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS last_out_at, worked_minutes";
const EVENT_COLUMNS: &str = "id, company_id, employee_id, day_id, event_key, event_type, source, \
    to_char(occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS occurred_at, \
    timezone, actor_user_id, latitude, longitude, clocking_location_id, time_clock_id, time_clock_employee_number";

pub(crate) fn timestamp(row: &Row, column: &str) -> std::result::Result<Option<Timestamp>, Error> {
    row.get::<_, Option<String>>(column)
        .map(|text| text.parse::<Timestamp>().map_err(|_| Error::Internal))
        .transpose()
}

fn read_day(row: &Row) -> std::result::Result<DayRow, Error> {
    Ok(DayRow {
        id: row.get("id"),
        company_id: row.get("company_id"),
        employee_id: row.get("employee_id"),
        on_date: row
            .get::<_, String>("on_date")
            .parse()
            .map_err(|_| Error::Internal)?,
        status: DayStatus::parse(row.get("status")).ok_or(Error::Internal)?,
        first_in_at: timestamp(row, "first_in_at")?,
        last_out_at: timestamp(row, "last_out_at")?,
        worked_minutes: row.get("worked_minutes"),
    })
}

fn read_event(row: &Row) -> std::result::Result<EventRow, Error> {
    Ok(EventRow {
        id: row.get("id"),
        company_id: row.get("company_id"),
        employee_id: row.get("employee_id"),
        day_id: row.get("day_id"),
        event_key: row.get("event_key"),
        event_type: EventType::parse(row.get("event_type")).ok_or(Error::Internal)?,
        source: row.get("source"),
        occurred_at: timestamp(row, "occurred_at")?.ok_or(Error::Internal)?,
        timezone: row.get("timezone"),
        actor_user_id: row.get("actor_user_id"),
        latitude: row.get("latitude"),
        longitude: row.get("longitude"),
        clocking_location_id: row.get("clocking_location_id"),
        time_clock_id: row.get("time_clock_id"),
        time_clock_employee_number: row.get("time_clock_employee_number"),
    })
}

fn seconds_between(from: Timestamp, to: Timestamp) -> i64 {
    to.as_second() - from.as_second()
}

/// The recorded fact for the company, source and key, if any.
async fn find_event(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    source: &str,
    key: &str,
) -> Result<Option<EventRow>> {
    client
        .query_opt(
            &format!("SELECT {EVENT_COLUMNS} FROM people_attendance_clock_facts WHERE tenant_id = $1 AND company_id = $2 AND source = $3 AND event_key = $4"),
            &[&tenant, &company_id, &source, &key],
        )
        .await
        .map_err(Error::from)?
        .as_ref()
        .map(read_event)
        .transpose()
        .map_err(AttendanceError::Failed)
}

/// Whether a time clock's punch is already recorded. The same type, instant
/// and sent employee number repeat it, whoever holds that number now;
/// anything else reused its id.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn repeated_punch(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    source: &str,
    key: &str,
    event_type: EventType,
    occurred_at: Timestamp,
    employee_number: &str,
) -> Result<bool> {
    let Some(existing) = find_event(client, tenant, company_id, source, key).await? else {
        return Ok(false);
    };
    if existing.event_type == event_type
        && existing.occurred_at.as_second() == occurred_at.as_second()
        && existing.time_clock_employee_number.as_deref() == Some(employee_number)
    {
        Ok(true)
    } else {
        Err(AttendanceError::EventKeyConflict)
    }
}

/// How an existing event with the same company, source and key is replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Replay {
    /// Device and adjustment events compare the instant the caller supplies.
    ExactInstant,
    /// Self-clock retries generate a fresh server instant; keep the stored
    /// instant once the signed-in employment has been proved again.
    KeepStoredInstant,
}

/// Bilimbi `replay_event/3`: the same facts answer the recorded event,
/// different facts are refused.
fn replay(
    existing: &EventRow,
    employee_id: i64,
    event: &Event,
    actor: Option<i64>,
    mode: Replay,
) -> Result<ClockEvent> {
    if existing.employee_id == employee_id
        && existing.event_type == event.event_type
        && (mode == Replay::KeepStoredInstant || existing.occurred_at == event.occurred_at)
        && existing.actor_user_id == actor
    {
        Ok(existing.view())
    } else {
        Err(AttendanceError::EventKeyConflict)
    }
}

/// The employee's day row for a date, locked for the transaction.
async fn locked_day(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    employee_id: i64,
    date: Date,
) -> Result<Option<DayRow>> {
    client
        .query_opt(
            &format!("SELECT {DAY_COLUMNS} FROM people_attendance_daily_summaries WHERE tenant_id = $1 AND company_id = $2 AND employee_id = $3 AND on_date = $4::text::date FOR UPDATE"),
            &[&tenant, &company_id, &employee_id, &date.to_string()],
        )
        .await
        .map_err(Error::from)?
        .as_ref()
        .map(read_day)
        .transpose()
        .map_err(AttendanceError::Failed)
}

/// Which day the event belongs to (Bilimbi `shift_day/5`): a clock-in's own
/// local date; any other event the previous day's open shift when it falls
/// within the maximum shift length of that clock-in, else its own date.
enum Target {
    Existing(DayRow),
    Create(Date),
}
async fn shift_day(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    employee_id: i64,
    event: &Event,
    max_shift_hours: i64,
) -> Result<Target> {
    // A correction may arrive after the overnight shift has closed.
    if event.source == ADJUSTMENT_SOURCE
        && matches!(event.event_type, EventType::BreakIn | EventType::BreakOut)
    {
        let date = crate::breaks::correction_day(
            client,
            tenant,
            company_id,
            employee_id,
            event.event_type,
            event.occurred_at,
        )
        .await?;
        return locked_day(client, tenant, company_id, employee_id, date)
            .await?
            .map(Target::Existing)
            .ok_or(AttendanceError::UnmatchedBreak);
    }
    let today = locked_day(client, tenant, company_id, employee_id, event.on_date).await?;
    if event.event_type == EventType::In {
        return Ok(today.map_or(Target::Create(event.on_date), Target::Existing));
    }
    if today.as_ref().is_some_and(DayRow::open_shift) {
        return Ok(today.map_or(Target::Create(event.on_date), Target::Existing));
    }
    let yesterday = event
        .on_date
        .checked_sub(Span::new().days(1))
        .map_err(|_| AttendanceError::InvalidEvent)?;
    let previous = locked_day(client, tenant, company_id, employee_id, yesterday).await?;
    if let Some(previous) = previous {
        // A second shift may start after an earlier out on the same day.
        // Route overnight punches by the last unmatched in, not the first.
        let row = client
            .query_opt(
                "SELECT event_type, extract(epoch FROM occurred_at)::bigint
             FROM people_attendance_clock_facts
             WHERE tenant_id=$1 AND company_id=$2 AND day_id=$3 AND event_type IN ('in','out')
             ORDER BY occurred_at DESC, id DESC LIMIT 1",
                &[&tenant, &company_id, &previous.id],
            )
            .await
            .map_err(Error::from)?;
        if let Some(row) = row {
            let elapsed = event.occurred_at.as_second() - row.get::<_, i64>(1);
            if row.get::<_, &str>(0) == "in" && (0..=max_shift_hours * 3600).contains(&elapsed) {
                return Ok(Target::Existing(previous));
            }
        }
    }
    Ok(today.map_or(Target::Create(event.on_date), Target::Existing))
}

/// Keep the outer timestamps for display, but count only worked time.
fn project(
    events: &[EventRow],
    max_shift_hours: i64,
) -> (DayStatus, Option<Timestamp>, Option<Timestamp>, i32) {
    let first_in = events
        .iter()
        .find(|event| event.event_type == EventType::In);
    let last_out = events
        .iter()
        .rev()
        .find(|event| event.event_type == EventType::Out);
    let (status, minutes) = crate::pay_time::worked(
        events
            .iter()
            .map(|event| (event.event_type.as_str(), event.occurred_at.as_second())),
        Some(max_shift_hours * 3600),
        |_| {},
    );
    (
        status,
        first_in.map(|event| event.occurred_at),
        last_out.map(|event| event.occurred_at),
        minutes,
    )
}

pub(crate) struct RecordedClock {
    pub event: ClockEvent,
    pub changed: bool,
}

async fn recent_same_punch(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    employee_id: i64,
    event: &Event,
    window_seconds: i64,
) -> Result<Option<ClockEvent>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {EVENT_COLUMNS} FROM people_attendance_clock_facts \
                 WHERE tenant_id = $1 AND company_id = $2 AND employee_id = $3 \
                 AND occurred_at <= $4::text::timestamptz \
                 ORDER BY occurred_at DESC, id DESC LIMIT 1"
            ),
            &[
                &tenant,
                &company_id,
                &employee_id,
                &event.occurred_at.to_string(),
            ],
        )
        .await
        .map_err(Error::from)?
    else {
        return Ok(None);
    };
    let latest = read_event(&row).map_err(AttendanceError::Failed)?;
    let age = seconds_between(latest.occurred_at, event.occurred_at);
    if latest.event_type == event.event_type && (0..=window_seconds).contains(&age) {
        Ok(Some(latest.view()))
    } else {
        Ok(None)
    }
}

/// Bilimbi `write_event/5` inside the caller's transaction, which holds the
/// company's lock: answers a replay, else finds or creates the day, inserts
/// the fact and re-projects the day, every row a recorded change.
pub(crate) async fn write(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    employee_id: i64,
    event: Event,
    clocking_location_id: Option<i64>,
    max_shift_hours: i64,
) -> Result<RecordedClock> {
    write_with(
        tx,
        scope,
        company_id,
        employee_id,
        event,
        clocking_location_id,
        max_shift_hours,
        Replay::ExactInstant,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_with(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    employee_id: i64,
    event: Event,
    clocking_location_id: Option<i64>,
    max_shift_hours: i64,
    mode: Replay,
    dedup_seconds: Option<i64>,
) -> Result<RecordedClock> {
    let tenant = scope.tenant();
    // A time clock's identity is not a person: it leaves the actor empty.
    let actor = scope.principal().is_none().then(|| scope.user());
    if let Some(existing) =
        find_event(tx.sql(), tenant, company_id, &event.source, &event.key).await?
    {
        return Ok(RecordedClock {
            event: replay(&existing, employee_id, &event, actor, mode)?,
            changed: false,
        });
    }
    if let Some(window) = dedup_seconds {
        if let Some(existing) =
            recent_same_punch(tx.sql(), tenant, company_id, employee_id, &event, window).await?
        {
            return Ok(RecordedClock {
                event: existing,
                changed: false,
            });
        }
    }
    let target = shift_day(
        tx.sql(),
        tenant,
        company_id,
        employee_id,
        &event,
        max_shift_hours,
    )
    .await?;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::with_capacity(3);
            let day = match target {
                Target::Existing(day) => day,
                Target::Create(date) => {
                    let row = sql
                        .query_one(
                            &format!("INSERT INTO people_attendance_daily_summaries (tenant_id, company_id, employee_id, on_date, status) VALUES ($1, $2, $3, $4::text::date, 'in_progress') RETURNING {DAY_COLUMNS}"),
                            &[&tenant, &company_id, &employee_id, &date.to_string()],
                        )
                        .await?;
                    let day = read_day(&row)?;
                    changes.push(Change {
                        kind: "people_attendance_daily_summary".into(),
                        id: day.id,
                        old: json!({}),
                        new: day.audit_values(),
                    });
                    day
                }
            };
            let (latitude, longitude) = match event.point {
                Some((latitude, longitude)) => (Some(latitude), Some(longitude)),
                None => (None, None),
            };
            let row = sql
                .query_one(
                    &format!("INSERT INTO people_attendance_clock_facts (tenant_id, company_id, employee_id, day_id, event_key, event_type, source, occurred_at, timezone, actor_user_id, latitude, longitude, clocking_location_id, time_clock_id, time_clock_employee_number) \
                              VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::timestamptz, $9, $10, $11, $12, $13, $14, $15) RETURNING {EVENT_COLUMNS}"),
                    &[
                        &tenant,
                        &company_id,
                        &employee_id,
                        &day.id,
                        &event.key,
                        &event.event_type.as_str(),
                        &event.source,
                        &event.occurred_at.to_string(),
                        &event.timezone,
                        &actor,
                        &latitude,
                        &longitude,
                        &clocking_location_id,
                        &event.time_clock_id,
                        &event.time_clock_employee_number,
                    ],
                )
                .await?;
            let saved = read_event(&row)?;
            changes.push(Change {
                kind: "people_attendance_clock_fact".into(),
                id: saved.id,
                old: json!({}),
                new: saved.audit_values(),
            });
            let events = sql
                .query(
                    &format!("SELECT {EVENT_COLUMNS} FROM people_attendance_clock_facts WHERE day_id = $1 AND company_id = $2 AND tenant_id = $3 ORDER BY occurred_at, id"),
                    &[&day.id, &company_id, &tenant],
                )
                .await?
                .iter()
                .map(read_event)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let (status, first_in_at, last_out_at, worked_minutes) = project(&events, max_shift_hours);
            let row = sql
                .query_one(
                    &format!("UPDATE people_attendance_daily_summaries SET status = $2, first_in_at = $3::text::timestamptz, last_out_at = $4::text::timestamptz, worked_minutes = $5, updated_at = now() WHERE id = $1 AND tenant_id = $6 AND company_id = $7 RETURNING {DAY_COLUMNS}"),
                    &[
                        &day.id,
                        &status.as_str(),
                        &first_in_at.map(|at| at.to_string()),
                        &last_out_at.map(|at| at.to_string()),
                        &worked_minutes,
                        &tenant,
                        &company_id,
                    ],
                )
                .await?;
            let projected = read_day(&row)?;
            changes.push(Change {
                kind: "people_attendance_daily_summary".into(),
                id: day.id,
                old: day.audit_values(),
                new: projected.audit_values(),
            });
            Ok((saved.view(), changes))
        })
    })
    .await
    .map(|event| RecordedClock { event, changed: true })
    .map_err(AttendanceError::from)
}

/// The employee's [`DAYS_SHOWN`] most recent days, newest first.
pub(crate) async fn days(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    employee_id: i64,
    max_shift_hours: i64,
) -> Result<Vec<Day>> {
    let now = Timestamp::now();
    client
        .query(
            &format!("SELECT {DAY_COLUMNS}, ARRAY(
                SELECT f.event_type::text FROM people_attendance_clock_facts f
                WHERE d.status='exception_pending' AND f.tenant_id=$1 AND f.company_id=$2 AND f.employee_id=$3
                  AND f.day_id=d.id ORDER BY f.occurred_at,f.id
            ) AS punches, (
                SELECT to_char(max(f.occurred_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
                FROM people_attendance_clock_facts f
                WHERE d.status='in_progress' AND f.event_type='in' AND f.tenant_id=$1 AND f.company_id=$2
                  AND f.employee_id=$3 AND f.day_id=d.id
            ) AS running_since FROM people_attendance_daily_summaries d
            WHERE tenant_id = $1 AND company_id = $2 AND employee_id = $3 ORDER BY d.on_date DESC LIMIT {DAYS_SHOWN}"),
            &[&scope.tenant(), &company_id, &employee_id],
        )
        .await
        .map_err(Error::from)?
        .iter()
        .map(|row| {
            let running_since = timestamp(row, "running_since")?;
            read_day(row)
                .map(|day| day.view(max_shift_hours, now, running_since, row.get("punches")))
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(AttendanceError::Failed)
}
