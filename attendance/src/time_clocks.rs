//! Time clocks: the devices a company lets send punches, their one-time
//! connection secrets, and what a verified punch records. The
//! `people_attendance_time_clocks` table; private to the facade.
//!
//! `clock_door.rs` authenticates a delivery with [`Attendance::clock_secret`]
//! and hands the punch to [`Attendance::record_punch`]. Setup is
//! `people.attendance.clocks.manage`; a clock itself holds no account.
use crate::{
    access, clock, rules, Attendance, AttendanceError, ClockInput, EventType, FieldError, Result,
    CLOCKS_MANAGE, CLOCK_RECORD,
};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use jiff::Timestamp;
use serde_json::{json, Value};
use std::fmt;
use tokio_postgres::{GenericClient, Row};

/// Names the sealed secrets of this table to Base Settings.
const SECRET_OWNER: &str = "people/attendance.time_clocks";
const NAME_CHARS: usize = 120;
/// How far ahead of the server a clock's own time may run.
pub(crate) const CLOCK_DRIFT_SECONDS: i64 = 300;
/// The same refusal is written once in this many seconds, so a clock that
/// repeats a refused punch does not fill the audit trail.
const REFUSAL_REPEAT_SECONDS: i64 = 3600;

/// One time clock as its administrators see it; never its secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeClock {
    pub id: i64,
    pub name: String,
    pub clocking_location_id: Option<i64>,
    /// The name of the clocking location.
    pub clocking_location: Option<String>,
    pub enabled: bool,
    /// When Bilibi received the latest punch it recorded.
    pub last_punch_at: Option<Timestamp>,
    pub last_refused_at: Option<Timestamp>,
    /// Why that punch was refused, as a sentence.
    pub last_refusal: Option<String>,
}

/// What adds or edits a time clock.
#[derive(Clone, Debug)]
pub struct NewTimeClock {
    pub name: String,
    pub clocking_location_id: Option<i64>,
}

/// A clock with the secret just made for it, readable only here.
pub struct IssuedTimeClock {
    pub clock: TimeClock,
    pub secret: String,
}
impl fmt::Debug for IssuedTimeClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedTimeClock")
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

/// A clock whose delivery was just authenticated: the row's company and the
/// sealed secret it was checked against, so a replacement in between refuses.
pub(crate) struct ProvenClock {
    pub(crate) id: i64,
    company_id: i64,
    sealed: Value,
}

/// One punch a clock sent. The company is the clock's, never the message's.
pub(crate) struct Punch {
    pub(crate) id: String,
    pub(crate) employee_number: String,
    pub(crate) event_type: EventType,
    pub(crate) occurred_at: Timestamp,
}

/// Why a punch was not recorded.
pub(crate) enum PunchError {
    /// It will never be accepted; the administrator sees the sentence.
    Refused(String),
    /// The clock may no longer send punches.
    Stopped,
    /// Nothing is wrong with the punch; the clock sends it again later.
    Retry(AttendanceError),
}
impl From<AttendanceError> for PunchError {
    fn from(error: AttendanceError) -> Self {
        match error {
            AttendanceError::Unauthorized
            | AttendanceError::NotFound
            | AttendanceError::CompanyArchived => Self::Stopped,
            AttendanceError::InvalidEvent | AttendanceError::FutureTime => {
                Self::Refused(error.to_string())
            }
            AttendanceError::EventKeyConflict => {
                Self::Refused("The punch id was already used for a different punch.".into())
            }
            other => Self::Retry(other),
        }
    }
}
impl From<Error> for PunchError {
    fn from(error: Error) -> Self {
        AttendanceError::from(error).into()
    }
}

const COLUMNS: &str = "c.id, c.name, c.clocking_location_id, l.name AS clocking_location, c.enabled, \
    to_char(c.last_refused_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS last_refused_at, c.last_refusal, \
    (SELECT to_char(f.inserted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
       FROM people_attendance_clock_facts f WHERE f.time_clock_id = c.id \
       ORDER BY f.inserted_at DESC LIMIT 1) AS last_punch_at";
const FROM: &str = "FROM people_attendance_time_clocks c \
    LEFT JOIN people_attendance_clocking_locations l ON l.id = c.clocking_location_id";

fn read(row: &Row) -> std::result::Result<TimeClock, Error> {
    Ok(TimeClock {
        id: row.get("id"),
        name: row.get("name"),
        clocking_location_id: row.get("clocking_location_id"),
        clocking_location: row.get("clocking_location"),
        enabled: row.get("enabled"),
        last_punch_at: clock::timestamp(row, "last_punch_at")?,
        last_refused_at: clock::timestamp(row, "last_refused_at")?,
        last_refusal: row.get("last_refusal"),
    })
}

/// The clock's setup facts for audit: never the secret.
fn audit_values(clock: &TimeClock) -> Value {
    json!({
        "name": clock.name,
        "clocking_location_id": clock.clocking_location_id,
        "enabled": clock.enabled,
    })
}

fn change(id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: "people_attendance_time_clock".into(),
        id,
        old,
        new,
    }
}

async fn find(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
) -> Result<TimeClock> {
    client
        .query_opt(
            &format!("SELECT {COLUMNS} {FROM} WHERE c.tenant_id = $1 AND c.company_id = $2 AND c.id = $3"),
            &[&tenant, &company_id, &id],
        )
        .await
        .map_err(Error::from)?
        .as_ref()
        .map(read)
        .transpose()?
        .ok_or(AttendanceError::NotFound)
}

fn invalid(field: &'static str, message: &str) -> AttendanceError {
    AttendanceError::Invalid(vec![FieldError::new(field, message)])
}

/// The name as saved, once the name is free in the company and the location
/// is one the company uses. `current` is the clock being edited: it may keep
/// a location that was retired since.
async fn validate(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    new: &NewTimeClock,
    current: Option<&TimeClock>,
) -> Result<String> {
    let name = new.name.trim();
    if name.is_empty() {
        return Err(invalid("name", "can't be blank"));
    }
    if name.chars().count() > NAME_CHARS {
        return Err(invalid("name", "should be at most 120 character(s)"));
    }
    let taken = client
        .query_opt(
            "SELECT 1 FROM people_attendance_time_clocks WHERE tenant_id = $1 AND company_id = $2 AND name = $3 AND id IS DISTINCT FROM $4",
            &[&tenant, &company_id, &name, &current.map(|clock| clock.id)],
        )
        .await
        .map_err(Error::from)?;
    if taken.is_some() {
        return Err(invalid("name", "has already been taken"));
    }
    if let Some(location) = new.clocking_location_id {
        let kept = current.is_some_and(|clock| clock.clocking_location_id == Some(location));
        let known = client
            .query_opt(
                "SELECT 1 FROM people_attendance_clocking_locations WHERE tenant_id = $1 AND company_id = $2 AND id = $3 AND (status = 'active' OR $4)",
                &[&tenant, &company_id, &location, &kept],
            )
            .await
            .map_err(Error::from)?;
        if known.is_none() {
            return Err(invalid("clocking_location_id", "is not an active location"));
        }
    }
    Ok(name.to_owned())
}

/// 256 random bits as 43 URL-safe characters.
fn new_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Internal)?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&bytes))
}

impl Attendance {
    /// The address time clocks send punches to, while the tenant's public
    /// site is on.
    pub async fn clock_address(
        &self,
        client: &dyn bilibi_tenancy::ReadClient,
        scope: &Scope,
    ) -> Result<Option<String>> {
        Ok(self
            .site
            .origin(client, scope.tenant())
            .await?
            .map(|origin| format!("{origin}/webhooks/{}", crate::clock_door::IDENTIFIER)))
    }

    /// The company's time clocks by name (`people.attendance.clocks.manage`).
    pub async fn time_clocks(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<TimeClock>> {
        authorization::authorize(client, scope, company_id, CLOCKS_MANAGE).await?;
        client
            .query(
                &format!("SELECT {COLUMNS} {FROM} WHERE c.tenant_id = $1 AND c.company_id = $2 ORDER BY lower(c.name), c.id"),
                &[&scope.tenant(), &company_id],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(read)
            .collect::<std::result::Result<_, _>>()
            .map_err(AttendanceError::Failed)
    }

    /// One time clock (`people.attendance.clocks.manage`).
    pub(crate) async fn time_clock(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<TimeClock> {
        authorization::authorize(client, scope, company_id, CLOCKS_MANAGE).await?;
        find(client, scope.tenant(), company_id, id).await
    }

    /// Checks what adding (`id` empty) or editing a clock would check, and
    /// returns the name as it would be saved.
    pub(crate) async fn check_time_clock(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: Option<i64>,
        new: &NewTimeClock,
    ) -> Result<String> {
        authorization::authorize(client, scope, company_id, CLOCKS_MANAGE).await?;
        if id.is_none() {
            self.require_sealing()?;
        }
        let current = match id {
            Some(id) => Some(find(client, scope.tenant(), company_id, id).await?),
            None => None,
        };
        validate(client, scope.tenant(), company_id, new, current.as_ref()).await
    }

    /// A secret is only ever stored sealed.
    pub(crate) fn require_sealing(&self) -> Result<()> {
        if self.settings.encryption_available() {
            Ok(())
        } else {
            Err(AttendanceError::SecretsUnavailable)
        }
    }

    async fn lock_clocks(
        &self,
        tx: &MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
    ) -> Result<()> {
        access::lock_company(tx, scope, company_id).await?;
        authorization::authorize(tx.sql(), scope, company_id, CLOCKS_MANAGE).await?;
        Ok(())
    }

    /// Adds a clock, switched on, and makes its secret.
    pub async fn create_time_clock_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewTimeClock,
    ) -> Result<IssuedTimeClock> {
        self.lock_clocks(tx, scope, company_id).await?;
        self.require_sealing()?;
        let tenant = scope.tenant();
        let name = validate(tx.sql(), tenant, company_id, new, None).await?;
        // The sealed secret names its row, so the id comes first.
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('people_attendance_time_clocks', 'id'))",
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        let secret = new_secret()?;
        let sealed = self
            .settings
            .seal_owned(SECRET_OWNER, tenant, id, &json!(secret))?;
        let location = new.clocking_location_id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "INSERT INTO people_attendance_time_clocks (id, tenant_id, company_id, name, clocking_location_id, secret) VALUES ($1, $2, $3, $4, $5, $6)",
                    &[&id, &tenant, &company_id, &name, &location, &sealed],
                )
                .await?;
                let new = json!({"name": name, "clocking_location_id": location, "enabled": true});
                Ok(((), vec![change(id, json!({}), new)]))
            })
        })
        .await?;
        Ok(IssuedTimeClock {
            clock: find(tx.sql(), tenant, company_id, id).await?,
            secret,
        })
    }

    /// Rewrites a clock's name and clocking location; recorded punches keep
    /// the location they were placed at.
    pub async fn update_time_clock_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        new: &NewTimeClock,
    ) -> Result<TimeClock> {
        self.lock_clocks(tx, scope, company_id).await?;
        let tenant = scope.tenant();
        let current = find(tx.sql(), tenant, company_id, id).await?;
        let name = validate(tx.sql(), tenant, company_id, new, Some(&current)).await?;
        let mut next = current.clone();
        next.name = name;
        next.clocking_location_id = new.clocking_location_id;
        self.write(tx, scope, company_id, &current, next).await
    }

    /// Switches a clock on or off. A clock that is off is refused at once.
    pub async fn switch_time_clock_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        enabled: bool,
    ) -> Result<TimeClock> {
        self.lock_clocks(tx, scope, company_id).await?;
        let current = find(tx.sql(), scope.tenant(), company_id, id).await?;
        let mut next = current.clone();
        next.enabled = enabled;
        self.write(tx, scope, company_id, &current, next).await
    }

    async fn write(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        current: &TimeClock,
        next: TimeClock,
    ) -> Result<TimeClock> {
        let tenant = scope.tenant();
        let id = current.id;
        let old = audit_values(current);
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "UPDATE people_attendance_time_clocks SET name = $4, clocking_location_id = $5, enabled = $6, updated_at = now() WHERE tenant_id = $1 AND company_id = $2 AND id = $3",
                    &[&tenant, &company_id, &id, &next.name, &next.clocking_location_id, &next.enabled],
                )
                .await?;
                Ok(((), vec![change(id, old, audit_values(&next))]))
            })
        })
        .await?;
        find(tx.sql(), tenant, company_id, id).await
    }

    /// Makes a new secret; the old one stops working at once.
    pub async fn replace_time_clock_secret_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<IssuedTimeClock> {
        self.lock_clocks(tx, scope, company_id).await?;
        self.require_sealing()?;
        let tenant = scope.tenant();
        let clock = find(tx.sql(), tenant, company_id, id).await?;
        let secret = new_secret()?;
        let sealed = self
            .settings
            .seal_owned(SECRET_OWNER, tenant, id, &json!(secret))?;
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "UPDATE people_attendance_time_clocks SET secret = $4, updated_at = now() WHERE tenant_id = $1 AND company_id = $2 AND id = $3",
                    &[&tenant, &company_id, &id, &sealed],
                )
                .await?;
                let changed = change(id, json!({"secret": "previous"}), json!({"secret": "replaced"}));
                Ok(((), vec![changed]))
            })
        })
        .await?;
        Ok(IssuedTimeClock { clock, secret })
    }

    /// The secret a switched-on clock of the tenant signs with, for the door
    /// to check a delivery against. `None` for every other id.
    pub(crate) async fn clock_secret(
        &self,
        client: &(impl GenericClient + Sync),
        tenant: i64,
        id: i64,
    ) -> Result<Option<(ProvenClock, String)>> {
        let Some(row) = client
            .query_opt(
                "SELECT company_id, secret FROM people_attendance_time_clocks WHERE tenant_id = $1 AND id = $2 AND enabled",
                &[&tenant, &id],
            )
            .await
            .map_err(Error::from)?
        else {
            return Ok(None);
        };
        let sealed: Value = row.get("secret");
        let opened = self
            .settings
            .open_owned(SECRET_OWNER, tenant, id, &sealed)?;
        let secret = opened.as_str().ok_or(Error::Internal)?.to_owned();
        let company_id = row.get("company_id");
        Ok(Some((
            ProvenClock {
                id,
                company_id,
                sealed,
            },
            secret,
        )))
    }

    /// Takes the clock's company lock, then proves again that the caller is
    /// the time clock identity and the clock still works as authenticated.
    /// Returns the clock's active clocking location.
    async fn lock_proven(
        &self,
        tx: &MutationTransaction<'_>,
        scope: &Scope,
        clock: &ProvenClock,
    ) -> std::result::Result<Option<i64>, PunchError> {
        // Only the clock identity records a punch: no signed-in person does,
        // whatever their grants.
        if scope.principal() != Some(crate::clock_door::IDENTIFIER) {
            return Err(PunchError::Stopped);
        }
        access::lock_company(tx, scope, clock.company_id).await?;
        authorization::authorize(tx.sql(), scope, clock.company_id, CLOCK_RECORD)
            .await
            .map_err(AttendanceError::from)?;
        tx.sql()
            .query_opt(
                "SELECT l.id FROM people_attendance_time_clocks c \
                 LEFT JOIN people_attendance_clocking_locations l ON l.id = c.clocking_location_id AND l.status = 'active' \
                 WHERE c.tenant_id = $1 AND c.company_id = $2 AND c.id = $3 AND c.enabled AND c.secret = $4",
                &[&scope.tenant(), &clock.company_id, &clock.id, &clock.sealed],
            )
            .await
            .map_err(Error::from)?
            .map(|row| row.get(0))
            .ok_or(PunchError::Stopped)
    }

    /// Records one punch of an authenticated clock and projects the
    /// employee's day, as every other clock event does. The clock stands at
    /// its clocking location, so the punch needs no coordinates. A repeated
    /// punch id with the same facts changes nothing and succeeds, even after
    /// the employee has left or been renumbered.
    pub(crate) async fn record_punch(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        proven: &ProvenClock,
        punch: &Punch,
    ) -> std::result::Result<(), PunchError> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(client, scope.mutation_context("people.attendance.punch"))
            .await?;
        match self.record_punch_in(&mut tx, scope, proven, punch).await {
            Ok(true) => Ok(tx.commit().await?),
            Ok(false) => Ok(tx.rollback().await?),
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }

    async fn record_punch_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        proven: &ProvenClock,
        punch: &Punch,
    ) -> std::result::Result<bool, PunchError> {
        let location = self.lock_proven(tx, scope, proven).await?;
        let source = format!("clock:{}", proven.id);
        if clock::repeated_punch(
            tx.sql(),
            scope.tenant(),
            proven.company_id,
            &source,
            &punch.id,
            punch.event_type,
            punch.occurred_at,
            &punch.employee_number,
        )
        .await?
        {
            return Ok(false);
        }
        if punch.occurred_at.as_second() - Timestamp::now().as_second() > CLOCK_DRIFT_SECONDS {
            return Err(AttendanceError::FutureTime.into());
        }
        let company =
            access::current_company(&self.workforce, tx.sql(), scope, proven.company_id).await?;
        let rules = rules::read(tx.sql(), &self.settings, scope, &company).await?;
        let input = ClockInput::new(&punch.id, punch.event_type, source, punch.occurred_at);
        let mut event = clock::normalize(&input, &rules.timezone)?;
        event.time_clock_id = Some(proven.id);
        event.time_clock_employee_number = Some(punch.employee_number.clone());
        let employee = self
            .workforce
            .employee_id_by_number_on(
                tx.sql(),
                scope,
                proven.company_id,
                &punch.employee_number,
                event.on_date,
            )
            .await
            .map_err(AttendanceError::from)?
            .require_current()
            .map_err(AttendanceError::from)?
            .ok_or_else(|| {
                PunchError::Refused(format!(
                    "No employee with the number {} was working on {}.",
                    punch.employee_number, event.on_date
                ))
            })?;
        let recorded = clock::write(
            tx,
            scope,
            proven.company_id,
            employee,
            event,
            location,
            rules.max_shift_hours,
        )
        .await?;
        Ok(recorded.changed)
    }

    /// Keeps why the clock's latest punch was refused, for its administrators.
    pub(crate) async fn note_refusal(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        proven: &ProvenClock,
        reason: &str,
    ) -> std::result::Result<(), PunchError> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                client,
                scope.mutation_context("people.attendance.punch_refused"),
            )
            .await?;
        match self
            .note_refusal_in(&mut tx, scope, proven, reason.to_owned())
            .await
        {
            Ok(true) => Ok(tx.commit().await?),
            Ok(false) => Ok(tx.rollback().await?),
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }

    async fn note_refusal_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        proven: &ProvenClock,
        reason: String,
    ) -> std::result::Result<bool, PunchError> {
        self.lock_proven(tx, scope, proven).await?;
        let (tenant, id) = (scope.tenant(), proven.id);
        let row = tx
            .sql()
            .query_one(
                "SELECT last_refusal, COALESCE(last_refused_at > now() - make_interval(secs => $3::bigint::double precision), false) FROM people_attendance_time_clocks WHERE tenant_id = $1 AND id = $2",
                &[&tenant, &id, &REFUSAL_REPEAT_SECONDS],
            )
            .await
            .map_err(Error::from)?;
        let previous: Option<String> = row.get(0);
        if row.get::<_, bool>(1) && previous.as_deref() == Some(reason.as_str()) {
            return Ok(false);
        }
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "UPDATE people_attendance_time_clocks SET last_refused_at = now(), last_refusal = $3 WHERE tenant_id = $1 AND id = $2",
                    &[&tenant, &id, &reason],
                )
                .await?;
                let old = json!({ "last_refusal": previous });
                Ok(((), vec![change(id, old, json!({ "last_refusal": reason }))]))
            })
        })
        .await?;
        Ok(true)
    }
}
