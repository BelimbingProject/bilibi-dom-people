//! Another employee's punches: what a day holds, why payroll cannot use it,
//! and the one correction that changes it. A wrong punch is kept and marked,
//! never deleted or rewritten. Private to the facade.
use crate::{
    access,
    adjustments::{punch_time, Applied, PunchTime},
    clock::{self, ClockInput},
    pay_time::worked,
    rules, workflow, Attendance, AttendanceError as Refusal, DayStatus, EventType, FieldError,
    Result, ShiftTemplate, PUNCHES_MANAGE,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use serde::{Serialize, Serializer};
use serde_json::json;
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

/// The page that shows and corrects one employee's day.
pub const PUNCHES_PATH: &str = "/people/attendance/punches";
const REASON_CHARS: usize = 500;
/// Leaves room for the prefix of the added punch's 160-byte event key.
const KEY_BYTES: std::ops::RangeInclusive<usize> = 1..=150;

/// One employee's attendance day, with the punches that no longer count.
#[derive(Clone, Debug, Serialize)]
pub struct PunchDay {
    pub employee_id: i64,
    pub employee_name: String,
    pub employee_number: String,
    pub on_date: String,
    /// The company's attendance time zone, which dates and times are read in.
    pub timezone: String,
    pub punches: Vec<Punch>,
    /// Why payroll cannot use this day. Empty for a complete day or no punches.
    pub problems: Vec<PunchProblem>,
    /// Set for a complete day.
    pub worked_minutes: Option<i32>,
    pub rostered: Option<Rostered>,
    /// The employee's own missed-punch requests still waiting on this day.
    pub requests: Vec<PendingPunch>,
    /// The reader's own day in a company that reviews missed punches.
    pub own_punches_locked: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Punch {
    pub id: i64,
    pub event_type: EventType,
    pub occurred_at: String,
    /// `web`, `adjustment`, `correction`, `clock:{id}` or a caller's own.
    pub source: String,
    pub time_clock: Option<String>,
    /// Who added it in a correction.
    pub added: Option<PunchNote>,
    /// Who took it out. A removed punch no longer counts.
    pub removed: Option<PunchNote>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PunchNote {
    pub by: String,
    pub reason: String,
    /// The same correction both removed a punch and added one.
    pub replaced: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PendingPunch {
    pub id: i64,
    pub event_type: EventType,
    pub proposed_at: String,
}

/// The published roster for the day, in minutes past local midnight.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rostered {
    Shift { start_minute: i32, end_minute: i32 },
    Rest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PunchProblem {
    NoClockIn,
    NoClockOut,
    StillClockedIn,
    TwoClockIns,
    Break,
    SameTime,
    TooLong(i64),
    Overlaps(Date),
    NoWorkedTime,
    /// Saved as a problem under a shorter shift limit than today's.
    EarlierLimit,
}
impl std::fmt::Display for PunchProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoClockIn => f.write_str("A clock in is missing."),
            Self::NoClockOut => f.write_str("A clock out is missing."),
            Self::StillClockedIn => f.write_str("Still clocked in."),
            Self::TwoClockIns => f.write_str("There are two clock ins with no clock out between."),
            Self::Break => f.write_str("A break is missing its start or end."),
            Self::SameTime => f.write_str("A clock in and clock out are at the same time."),
            Self::TooLong(hours) => write!(f, "A shift is longer than {hours} hours."),
            Self::Overlaps(date) => write!(
                f,
                "These punches overlap the ones on {}.",
                bilibi_datetime::DisplayContext::anonymous().render_date(*date)
            ),
            Self::NoWorkedTime => f.write_str("There is no worked time."),
            Self::EarlierLimit => f.write_str(
                "The shift limit was shorter when this day was saved. Save any punch again.",
            ),
        }
    }
}
impl Serialize for PunchProblem {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Removes a punch, adds one, or both at once to change one.
#[derive(Clone, Debug)]
pub struct PunchCorrection {
    pub company_id: i64,
    pub employee_id: i64,
    /// The attendance day being corrected.
    pub date: Date,
    pub remove_punch_id: Option<i64>,
    /// The punch type and its local time, `2026-03-12T18:00`.
    pub add: Option<(EventType, String)>,
    pub reason: String,
    /// Minted by the caller. A retry with the same key writes nothing more.
    pub request_key: String,
}

/// A correction proved against the day as it is now.
pub(crate) struct Proven {
    pub(crate) employee: String,
    /// The punch being taken out, as it reads today.
    pub(crate) removed: Option<(EventType, Timestamp)>,
    pub(crate) reason: String,
    pub(crate) event: Option<clock::Event>,
    pub(crate) max_shift_hours: i64,
    pub(crate) timezone: String,
}

impl Attendance {
    /// One employee's punches on one attendance day.
    pub async fn punch_day(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        employee: i64,
        date: Date,
    ) -> Result<PunchDay> {
        let own_rule = self.requires_approval(db, scope, company).await?;
        let client = db.get().await.map_err(Error::from)?;
        self.punch_day_on(&**client, scope, company, employee, date, own_rule)
            .await
    }

    pub(crate) async fn punch_day_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employee: i64,
        date: Date,
        reviews_missed_punches: bool,
    ) -> Result<PunchDay> {
        authorization::authorize(client, scope, company, PUNCHES_MANAGE).await?;
        let (employee_name, employee_number) = self
            .workforce
            .employment_labels(client, scope, company, &[employee])
            .await?
            .remove(&employee)
            .ok_or(Refusal::NotFound)?;
        let target = access::current_company(&self.workforce, client, scope, company).await?;
        let rules = rules::read(client, &self.settings, scope, &target).await?;
        let rows = client
            .query(
                PUNCHES,
                &[&scope.tenant(), &company, &employee, &date.to_string()],
            )
            .await
            .map_err(Error::from)?;
        let replacing: std::collections::BTreeSet<i64> = rows
            .iter()
            .filter_map(|row| row.get::<_, Option<i64>>("added_by"))
            .filter(|change| {
                rows.iter()
                    .any(|row| row.get::<_, Option<i64>>("removed_by") == Some(*change))
            })
            .collect();
        let mut punches = Vec::with_capacity(rows.len());
        let mut counted = Vec::new();
        let mut stored = None;
        for row in &rows {
            let event_type =
                EventType::parse(row.get("event_type")).ok_or(Refusal::Failed(Error::Internal))?;
            let at = clock::timestamp(row, "occurred_at")
                .map_err(Refusal::Failed)?
                .ok_or(Refusal::Failed(Error::Internal))?;
            let note = |change: &str, by: &str, reason: &str| {
                row.get::<_, Option<i64>>(change).map(|id| PunchNote {
                    by: row.get(by),
                    reason: row.get(reason),
                    replaced: replacing.contains(&id),
                })
            };
            let removed = note("removed_by", "removed_name", "removed_reason");
            if removed.is_none() {
                counted.push((event_type, at.as_second()));
            }
            stored = Some(row.get::<_, String>("status"));
            punches.push(Punch {
                id: row.get("id"),
                event_type,
                occurred_at: at.to_string(),
                source: row.get("source"),
                time_clock: row.get("time_clock"),
                added: note("added_by", "added_name", "added_reason"),
                removed,
            });
        }
        let limit = rules.max_shift_hours * 3600;
        let mut problems = Vec::new();
        let mut worked_minutes = None;
        if !counted.is_empty() {
            problems = diagnose(&counted, limit, Timestamp::now().as_second());
            let mut spans = Vec::new();
            let (status, minutes) = worked(
                counted.iter().map(|(kind, at)| (kind.as_str(), *at)),
                Some(limit),
                |span| spans.push(span),
            );
            if let Some(other) = self
                .overlapping_day(client, scope, company, employee, date, &spans)
                .await?
            {
                problems.push(PunchProblem::Overlaps(other));
            }
            if problems.is_empty() {
                if status != DayStatus::ReadyForReview {
                    problems.push(PunchProblem::NoWorkedTime);
                } else if stored.as_deref() != Some(DayStatus::ReadyForReview.as_str()) {
                    problems.push(PunchProblem::EarlierLimit);
                } else {
                    worked_minutes = Some(minutes);
                }
            }
        }
        let rostered = client
            .query_opt(
                "SELECT published_kind, published_shift FROM people_attendance_roster_entries
                 WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND on_date=$4::text::date
                   AND published_kind IS NOT NULL",
                &[&scope.tenant(), &company, &employee, &date.to_string()],
            )
            .await
            .map_err(Error::from)?
            .map(|row| {
                Ok::<_, Refusal>(match row.get::<_, Option<serde_json::Value>>(1) {
                    Some(shift) => {
                        let shift: ShiftTemplate = workflow::decode(shift)?;
                        Rostered::Shift {
                            start_minute: shift.start_minute,
                            end_minute: shift.end_minute,
                        }
                    }
                    None => Rostered::Rest,
                })
            })
            .transpose()?;
        let next = date.tomorrow().map_err(|_| Refusal::InvalidTime)?;
        let requests = client
            .query(
                "SELECT id, event_type,
                    to_char(proposed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
                 FROM people_attendance_corrections
                 WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND status='pending'
                   AND (on_date=$4::text::date OR (on_date=$5::text::date AND event_type='out'))
                 ORDER BY proposed_at, id",
                &[
                    &scope.tenant(),
                    &company,
                    &employee,
                    &date.to_string(),
                    &next.to_string(),
                ],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(|row| {
                Ok(PendingPunch {
                    id: row.get(0),
                    event_type: EventType::parse(row.get(1))
                        .ok_or(Refusal::Failed(Error::Internal))?,
                    proposed_at: row.get(2),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let own = self
            .workforce
            .linked_employee(client, scope, company)
            .await
            .unwrap_or_default();
        Ok(PunchDay {
            employee_id: employee,
            employee_name,
            employee_number,
            on_date: date.to_string(),
            timezone: rules.timezone,
            punches,
            problems,
            worked_minutes,
            rostered,
            requests,
            own_punches_locked: reviews_missed_punches && own == Some(employee),
        })
    }

    /// The neighbouring day whose shift shares time with these spans, which
    /// stops payroll from using either.
    async fn overlapping_day(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        employee: i64,
        date: Date,
        spans: &[(i64, i64)],
    ) -> Result<Option<Date>> {
        let rows = client
            .query(
                NEIGHBOURS,
                &[&scope.tenant(), &company, &employee, &date.to_string()],
            )
            .await
            .map_err(Error::from)?;
        for row in rows {
            let events: Vec<String> = row.get(1);
            let seconds: Vec<i64> = row.get(2);
            let mut theirs = Vec::new();
            worked(
                events.iter().map(String::as_str).zip(seconds),
                None,
                |span| theirs.push(span),
            );
            if spans.iter().any(|&(start, end)| {
                theirs
                    .iter()
                    .any(|&(other_start, other_end)| start < other_end && other_start < end)
            }) {
                return Ok(Some(
                    row.get::<_, String>(0)
                        .parse()
                        .map_err(|_| Error::Internal)?,
                ));
            }
        }
        Ok(None)
    }

    /// Applies a correction and answers its id. A retry with the same request
    /// key and the same punches writes nothing.
    pub async fn correct_punches(
        &self,
        db: &mut Db,
        scope: &Scope,
        correction: &PunchCorrection,
    ) -> Result<i64> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.attendance.correct_punches"),
            )
            .await?;
        match self.correct_punches_in(&mut tx, scope, correction).await? {
            Applied::Wrote(id) => {
                tx.commit().await?;
                Ok(id)
            }
            Applied::Unchanged(id) => {
                tx.rollback().await?;
                Ok(id)
            }
        }
    }

    pub(crate) async fn correct_punches_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        correction: &PunchCorrection,
    ) -> Result<Applied<i64>> {
        let company = correction.company_id;
        let employee = correction.employee_id;
        workflow::lock(tx, scope, company, PUNCHES_MANAGE).await?;
        if self
            .workforce
            .owns_employee(tx, scope, company, employee, PUNCHES_MANAGE)
            .await?
            && self.requires_approval_on(tx.sql(), scope, company).await?
        {
            return Err(Refusal::OwnPunches);
        }
        if let Some(change) = self.recorded_change(tx.sql(), scope, correction).await? {
            return Ok(Applied::Unchanged(change));
        }
        let proven = self.prove_correction(tx.sql(), scope, correction).await?;
        let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
        let id = clock::correct(
            tx,
            scope,
            clock::Correction {
                company_id: company,
                employee_id: employee,
                date: correction.date,
                remove: correction.remove_punch_id,
                add: proven.event,
                request_key: &correction.request_key,
                reason: &proven.reason,
                actor_name: &actor_name,
                max_shift_hours: proven.max_shift_hours,
            },
        )
        .await?;
        workflow::action(
            tx,
            scope,
            "people.attendance.punches_corrected",
            json!({
                "company_id": company,
                "employee_id": employee,
                "date": correction.date.to_string(),
                "change_id": id,
                "reason": proven.reason,
            }),
        )
        .await?;
        Ok(Applied::Wrote(id))
    }

    /// The change already saved under this request key, if it is this one.
    pub(crate) async fn recorded_change(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        correction: &PunchCorrection,
    ) -> Result<Option<i64>> {
        let Some(row) = client
            .query_opt(
                RECORDED,
                &[
                    &scope.tenant(),
                    &correction.company_id,
                    &correction.request_key,
                ],
            )
            .await
            .map_err(Error::from)?
        else {
            return Ok(None);
        };
        let added: Option<String> = row.get("added_type");
        let mut same = row.get::<_, i64>("employee_id") == correction.employee_id
            && row.get::<_, String>("on_date") == correction.date.to_string()
            && row.get::<_, String>("reason") == correction.reason.trim()
            && row.get::<_, Option<i64>>("removed_id") == correction.remove_punch_id
            && added.as_deref() == correction.add.as_ref().map(|(kind, _)| kind.as_str());
        if let (true, Some((_, local_at))) = (same, &correction.add) {
            let target =
                access::current_company(&self.workforce, client, scope, correction.company_id)
                    .await?;
            let rules = rules::read(client, &self.settings, scope, &target).await?;
            let zone = TimeZone::get(&rules.timezone).map_err(|_| Refusal::InvalidRules)?;
            let stored = clock::timestamp(&row, "added_at").map_err(Refusal::Failed)?;
            same = matches!(
                punch_time(local_at, &zone)?,
                PunchTime::Unique(at) if stored == Some(at)
            );
        }
        if same {
            Ok(Some(row.get("id")))
        } else {
            Err(Refusal::RequestKeyConflict)
        }
    }

    /// Everything a correction needs to be true, without writing.
    pub(crate) async fn prove_correction(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        correction: &PunchCorrection,
    ) -> Result<Proven> {
        let company = correction.company_id;
        let employee = correction.employee_id;
        let mut errors = Vec::new();
        let reason = correction.reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > REASON_CHARS {
            errors.push(FieldError::new(
                "reason",
                "Enter a reason of up to 500 characters.",
            ));
        }
        if !KEY_BYTES.contains(&correction.request_key.len()) {
            errors.push(FieldError::new("request_key", "Enter a request key."));
        }
        if correction.remove_punch_id.is_none() && correction.add.is_none() {
            errors.push(FieldError::new("event_type", "Choose a punch."));
        }
        if !errors.is_empty() {
            return Err(Refusal::Invalid(errors));
        }
        let (name, number) = self
            .workforce
            .employment_labels(client, scope, company, &[employee])
            .await?
            .remove(&employee)
            .ok_or(Refusal::NotFound)?;
        let target = access::current_company(&self.workforce, client, scope, company).await?;
        let rules = rules::read(client, &self.settings, scope, &target).await?;
        let date = correction.date;
        let mut removed = None;
        if let Some(id) = correction.remove_punch_id {
            let row = client
                .query_opt(
                    COUNTED,
                    &[&scope.tenant(), &company, &employee, &date.to_string(), &id],
                )
                .await
                .map_err(Error::from)?
                .ok_or(Refusal::PunchChanged)?;
            removed = Some((
                EventType::parse(row.get("event_type")).ok_or(Refusal::Failed(Error::Internal))?,
                clock::timestamp(&row, "occurred_at")
                    .map_err(Refusal::Failed)?
                    .ok_or(Refusal::Failed(Error::Internal))?,
            ));
        }
        let mut event = None;
        if let Some((event_type, local_at)) = &correction.add {
            if !self
                .workforce
                .working_dates(client, scope, company, &[employee], (date, date))
                .await?
                .get(&employee)
                .is_some_and(|dates| dates.contains(&date))
            {
                return Err(Refusal::NotEmployed);
            }
            let zone = TimeZone::get(&rules.timezone).map_err(|_| Refusal::InvalidRules)?;
            let at = match punch_time(local_at, &zone)? {
                PunchTime::Unique(at) => at,
                PunchTime::Repeated(_) => return Err(Refusal::RepeatedTime),
            };
            if at > Timestamp::now() {
                return Err(Refusal::FutureTime);
            }
            let input = ClockInput::new(
                format!("change:{}", correction.request_key),
                *event_type,
                clock::CORRECTION_SOURCE,
                at,
            );
            let proposed = clock::normalize(&input, &rules.timezone)?;
            let overnight = *event_type != EventType::In
                && date.tomorrow().is_ok_and(|next| proposed.on_date == next);
            if proposed.on_date != date && !overnight {
                return Err(Refusal::PunchOutsideDay);
            }
            let twice = client
                .query_opt(
                    "SELECT 1 FROM people_attendance_clock_facts
                     WHERE tenant_id=$1 AND company_id=$2 AND employee_id=$3 AND event_type=$4
                       AND occurred_at=$5::text::timestamptz AND removed_by_change_id IS NULL
                       AND id IS DISTINCT FROM $6",
                    &[
                        &scope.tenant(),
                        &company,
                        &employee,
                        &event_type.as_str(),
                        &proposed.occurred_at.to_string(),
                        &correction.remove_punch_id,
                    ],
                )
                .await
                .map_err(Error::from)?;
            if twice.is_some() {
                return Err(Refusal::PunchRecorded);
            }
            event = Some(proposed);
        }
        Ok(Proven {
            employee: if name == number {
                number
            } else {
                format!("{name} ({number})")
            },
            removed,
            reason,
            event,
            max_shift_hours: rules.max_shift_hours,
            timezone: rules.timezone,
        })
    }

    /// Today in the company's attendance time zone.
    pub(crate) async fn punch_today(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Date> {
        authorization::authorize(client, scope, company, PUNCHES_MANAGE).await?;
        let target = access::current_company(&self.workforce, client, scope, company).await?;
        let rules = rules::read(client, &self.settings, scope, &target).await?;
        let zone = TimeZone::get(&rules.timezone).map_err(|_| Refusal::InvalidRules)?;
        Ok(Timestamp::now().to_zoned(zone).date())
    }

    /// The employees a day can be opened for: everyone who worked in the
    /// company in the 62 days up to it.
    pub(crate) async fn punch_employees(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: i64,
        date: Date,
    ) -> Result<BTreeMap<i64, String>> {
        authorization::authorize(client, scope, company, PUNCHES_MANAGE).await?;
        let from = date
            .checked_sub(jiff::Span::new().days(61))
            .map_err(|_| Refusal::InvalidTime)?;
        Ok(self
            .workforce
            .working_labels(client, scope, company, (from, date), None)
            .await?)
    }
}

/// Says what is wrong with a day's counted punches, in the order they happened.
fn diagnose(punches: &[(EventType, i64)], limit: i64, now: i64) -> Vec<PunchProblem> {
    let mut found = Vec::new();
    let mut add = |problem: PunchProblem| {
        if !found.contains(&problem) {
            found.push(problem);
        }
    };
    let mut start = None;
    let mut pause = None;
    for &(kind, at) in punches {
        match kind {
            EventType::In => {
                if start.is_some() {
                    add(PunchProblem::TwoClockIns);
                }
                start.get_or_insert(at);
                pause = None;
            }
            EventType::Out => {
                match start.take() {
                    None => add(PunchProblem::NoClockIn),
                    Some(from) if at <= from => add(PunchProblem::SameTime),
                    Some(from) => {
                        if at - from > limit {
                            add(PunchProblem::TooLong(limit / 3600));
                        }
                        if pause.is_some() {
                            add(PunchProblem::Break);
                        }
                    }
                }
                pause = None;
            }
            EventType::BreakIn | EventType::BreakOut => match pause {
                _ if start.is_none() => add(PunchProblem::Break),
                None => pause = Some(kind),
                Some(first) if first != kind => pause = None,
                Some(_) => add(PunchProblem::Break),
            },
        }
    }
    if let Some(from) = start {
        add(if now - from <= limit {
            PunchProblem::StillClockedIn
        } else {
            PunchProblem::NoClockOut
        });
    }
    found
}

const PUNCHES: &str = "SELECT f.id, f.event_type,
    to_char(f.occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS occurred_at,
    f.source, t.name AS time_clock, d.status,
    f.added_by_change_id AS added_by, a.actor_name AS added_name, a.reason AS added_reason,
    f.removed_by_change_id AS removed_by, r.actor_name AS removed_name, r.reason AS removed_reason
    FROM people_attendance_daily_summaries d
    JOIN people_attendance_clock_facts f
      ON f.tenant_id=d.tenant_id AND f.company_id=d.company_id AND f.day_id=d.id
    LEFT JOIN people_attendance_time_clocks t ON t.id=f.time_clock_id
    LEFT JOIN people_attendance_punch_changes a ON a.id=f.added_by_change_id
    LEFT JOIN people_attendance_punch_changes r ON r.id=f.removed_by_change_id
    WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.employee_id=$3 AND d.on_date=$4::text::date
    ORDER BY f.occurred_at, f.id";
const NEIGHBOURS: &str = "SELECT to_char(d.on_date,'YYYY-MM-DD'),
    array_agg(f.event_type::text ORDER BY f.occurred_at,f.id),
    array_agg(extract(epoch FROM f.occurred_at)::bigint ORDER BY f.occurred_at,f.id)
    FROM people_attendance_daily_summaries d JOIN people_attendance_clock_facts f
      ON f.tenant_id=d.tenant_id AND f.company_id=d.company_id AND f.day_id=d.id
    WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.employee_id=$3
      AND f.removed_by_change_id IS NULL
      AND d.on_date IN ($4::text::date - 1, $4::text::date + 1)
    GROUP BY d.id ORDER BY d.on_date";
const COUNTED: &str = "SELECT f.event_type,
    to_char(f.occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS occurred_at
    FROM people_attendance_clock_facts f
    JOIN people_attendance_daily_summaries d ON d.id=f.day_id
    WHERE f.tenant_id=$1 AND f.company_id=$2 AND d.employee_id=$3 AND d.on_date=$4::text::date
      AND f.id=$5 AND f.removed_by_change_id IS NULL";
const RECORDED: &str = "SELECT c.id, c.reason, d.employee_id, to_char(d.on_date,'YYYY-MM-DD') AS on_date,
    (SELECT to_char(f.occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
       FROM people_attendance_clock_facts f WHERE f.added_by_change_id=c.id) AS added_at,
    (SELECT f.id FROM people_attendance_clock_facts f WHERE f.removed_by_change_id=c.id) AS removed_id,
    (SELECT f.event_type FROM people_attendance_clock_facts f WHERE f.added_by_change_id=c.id) AS added_type
    FROM people_attendance_punch_changes c
    JOIN people_attendance_daily_summaries d ON d.id=c.day_id
    WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.request_key=$3";
