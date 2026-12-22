//! Bilimbi Attendance.Adjustments and self_clock: missing punches resolve the signed-in employee again under lock.
use crate::{
    access, clock, locations, rules,
    workflow::{action, decode, lock},
    Attendance, AttendanceError as Refusal, ClockEvent, ClockInput, EventType, FieldError, Result,
    ADJUSTMENTS_APPROVE, SELF_VIEW,
};
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::{Channel, Scope};
use jiff::{civil::DateTime, Timestamp};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[derive(Clone, Debug)]
/// A page-minted key, in/out punch, company-local time and required reason.
pub struct NewAdjustment {
    pub request_key: String,
    pub event_type: EventType,
    pub local_at: String,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
/// A missing-punch request and its decision; dates and instants are text.
pub struct AdjustmentRequest {
    pub id: i64,
    pub employee_id: i64,
    pub request_key: String,
    pub event_type: String,
    pub proposed_at: String,
    pub on_date: String,
    pub timezone: String,
    pub reason: String,
    pub status: String,
    pub requested_by_user_id: i64,
    pub decided_by_user_id: Option<i64>,
    pub decided_at: Option<String>,
    pub decision_note: Option<String>,
    pub applied_clock_event_id: Option<i64>,
}
#[derive(Clone, Debug, Serialize)]
/// An approval queue row with its current Workforce name, when available.
pub struct PendingAdjustment {
    pub request: AdjustmentRequest,
    pub employee_name: Option<String>,
}
async fn request(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Result<Value> {
    tx.sql()
        .query_opt(LOCK_REQUEST, &[&scope.tenant(), &company, &id])
        .await
        .map_err(Error::from)?
        .map(|r| r.get(0))
        .ok_or(Refusal::NotFound)
}
pub(crate) enum Applied<T> {
    Wrote(T),
    Unchanged(T),
}
fn prepared_decision(decision: &str, note: Option<&str>) -> Result<(&'static str, Option<String>)> {
    let status = match decision {
        "approve" => "approved",
        "reject" => "rejected",
        _ => return Err(Refusal::InvalidDecision),
    };
    let note = note
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    if status == "rejected" && note.is_none() {
        return Err(Refusal::NoteRequired);
    }
    if note.as_ref().is_some_and(|text| text.chars().count() > 500) {
        return Err(Refusal::NoteTooLong);
    }
    Ok((status, note))
}
async fn decide(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    old: Value,
    status: &'static str,
    note: Option<String>,
    event: Option<i64>,
) -> Result<AdjustmentRequest> {
    let id = old["id"].as_i64().ok_or(Refusal::NotFound)?;
    let tenant = scope.tenant();
    let actor = scope.user();
    let saved: Value = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let new: Value = sql
                    .query_one(
                        DECIDE_REQUEST,
                        &[&tenant, &company, &id, &status, &actor, &note, &event],
                    )
                    .await?
                    .get(0);
                Ok((
                    new.clone(),
                    vec![Change {
                        kind: "people_attendance_correction".into(),
                        id,
                        old,
                        new,
                    }],
                ))
            })
        })
        .await?;
    decode(saved)
}
impl Attendance {
    /// Browser self-clock; only in/out, the web source and the current server instant are accepted.
    pub async fn self_clock(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        event_type: EventType,
        key: &str,
        latitude: Option<Decimal>,
        longitude: Option<Decimal>,
    ) -> Result<ClockEvent> {
        if !matches!(event_type, EventType::In | EventType::Out) {
            return Err(Refusal::InvalidEvent);
        }
        if scope.impersonator().is_some() || scope.channel() == Channel::Job {
            return Err(Refusal::SelfClockUnavailable);
        }
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(c, scope.mutation_context("people.attendance.self_clock"))
            .await?;
        let saved = self
            .self_clock_in(
                &mut tx, scope, company_id, event_type, key, latitude, longitude,
            )
            .await?;
        if saved.changed {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(saved.event)
    }
    pub(crate) async fn self_clock_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        event_type: EventType,
        key: &str,
        latitude: Option<Decimal>,
        longitude: Option<Decimal>,
    ) -> Result<clock::RecordedClock> {
        if !matches!(event_type, EventType::In | EventType::Out) {
            return Err(Refusal::InvalidEvent);
        }
        if scope.impersonator().is_some() || scope.channel() == Channel::Job {
            return Err(Refusal::SelfClockUnavailable);
        }
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        // Recheck the capability after waiting for the writable company/employment locks.
        bilibi_people_workforce::authorization::authorize(tx.sql(), scope, company_id, SELF_VIEW)
            .await?;
        let (event, location, max_shift_hours) = self
            .prepare_self_clock(
                tx.sql(),
                scope,
                company_id,
                event_type,
                key,
                latitude,
                longitude,
            )
            .await?;
        clock::write_with(
            tx,
            scope,
            company_id,
            me.employee_id,
            event,
            location,
            max_shift_hours,
            clock::Replay::KeepStoredInstant,
        )
        .await
    }

    pub(super) async fn prepare_self_clock(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        event_type: EventType,
        key: &str,
        latitude: Option<Decimal>,
        longitude: Option<Decimal>,
    ) -> Result<(clock::Event, Option<i64>, i64)> {
        let company = access::current_company(&self.workforce, client, scope, company_id).await?;
        let rules = rules::read(client, &self.settings, scope, &company).await?;
        if !rules.self_clock_enabled {
            return Err(Refusal::SelfClockUnavailable);
        }
        clock::validate_clock_key(key)?;
        let input = ClockInput {
            event_key: key.into(),
            event_type,
            source: clock::SELF_CLOCK_SOURCE.into(),
            occurred_at: Timestamp::now(),
            latitude: latitude.filter(|_| rules.location_required),
            longitude: longitude.filter(|_| rules.location_required),
        };
        let event = clock::normalize(&input, &rules.timezone)?;
        let location = locations::place(
            client,
            scope,
            company_id,
            event.point(),
            rules.location_required,
        )
        .await?;
        Ok((event, location, rules.max_shift_hours))
    }

    /// Submit for the linked employee under lock; enforce the window, key replay and duplicate rules.
    pub async fn submit_adjustment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewAdjustment,
    ) -> Result<AdjustmentRequest> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.attendance.submit_adjustment"),
            )
            .await?;
        match self
            .submit_adjustment_in(&mut tx, scope, company_id, new)
            .await?
        {
            Applied::Wrote(saved) => {
                tx.commit().await?;
                Ok(saved)
            }
            Applied::Unchanged(saved) => {
                tx.rollback().await?;
                Ok(saved)
            }
        }
    }
    pub(crate) async fn submit_adjustment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewAdjustment,
    ) -> Result<Applied<AdjustmentRequest>> {
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        bilibi_people_workforce::authorization::authorize(tx.sql(), scope, company_id, SELF_VIEW)
            .await?;
        let company = access::current_company(&self.workforce, tx.sql(), scope, company_id).await?;
        let rules = rules::read(tx.sql(), &self.settings, scope, &company).await?;
        let text = if new.local_at.len() == 16 {
            format!("{}:00", new.local_at)
        } else {
            new.local_at.clone()
        };
        let local: DateTime = text.parse().map_err(|_| Refusal::InvalidTime)?;
        let tz = jiff::tz::TimeZone::get(&rules.timezone).map_err(|_| Refusal::InvalidTime)?;
        // Reject ambiguous and nonexistent local times, as DateTime.from_naive does in Bilimbi.
        let at = tz
            .to_ambiguous_zoned(local)
            .unambiguous()
            .map_err(|_| Refusal::InvalidTime)?
            .timestamp();
        let at = Timestamp::from_second(at.as_second()).map_err(|_| Refusal::InvalidTime)?;
        let today = Timestamp::now().to_zoned(tz.clone()).date();
        let date = at.to_zoned(tz).date();
        if at > Timestamp::now() {
            return Err(Refusal::FutureTime);
        }
        if today
            .since(date)
            .map_err(|_| Refusal::InvalidTime)?
            .get_days()
            >= rules.adjustment_window_days as i32
        {
            return Err(Refusal::OutsideWindow);
        }
        let mut errors = Vec::new();
        if new.request_key.is_empty() {
            errors.push(FieldError::new("request_key", "can't be blank"));
        } else if new.request_key.len() > 160 {
            errors.push(FieldError::new(
                "request_key",
                "should be at most 160 character(s)",
            ));
        }
        if !matches!(new.event_type, EventType::In | EventType::Out) {
            errors.push(FieldError::new("event_type", "is invalid"));
        }
        let reason = new.reason.trim().to_owned();
        if reason.is_empty() {
            errors.push(FieldError::new("reason", "can't be blank"));
        } else if reason.chars().count() > 500 {
            errors.push(FieldError::new(
                "reason",
                "should be at most 500 character(s)",
            ));
        }
        if !errors.is_empty() {
            return Err(Refusal::Invalid(errors));
        }
        if let Some(row) = tx
            .sql()
            .query_opt(
                REQUEST_BY_KEY,
                &[&scope.tenant(), &company_id, &new.request_key],
            )
            .await
            .map_err(Error::from)?
        {
            let saved: AdjustmentRequest = decode(row.get(0))?;
            if saved.employee_id != me.employee_id
                || saved.event_type != new.event_type.as_str()
                || saved.proposed_at.parse::<Timestamp>().ok() != Some(at)
            {
                return Err(Refusal::RequestKeyConflict);
            }
            return Ok(Applied::Unchanged(saved));
        }
        if tx
            .sql()
            .query_opt(
                DUPLICATE_REQUEST,
                &[
                    &scope.tenant(),
                    &company_id,
                    &me.employee_id,
                    &new.event_type.as_str(),
                    &at.to_string(),
                ],
            )
            .await
            .map_err(Error::from)?
            .is_some()
        {
            return Err(Refusal::DuplicateRequest);
        }
        let tenant = scope.tenant();
        let actor = scope.user();
        let key = new.request_key.clone();
        let kind = new.event_type.as_str();
        let timezone = rules.timezone;
        let saved: Value = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let value: Value = sql
                        .query_one(
                            INSERT_REQUEST,
                            &[
                                &tenant,
                                &company_id,
                                &me.employee_id,
                                &key,
                                &kind,
                                &at.to_string(),
                                &date.to_string(),
                                &timezone,
                                &reason,
                                &actor,
                            ],
                        )
                        .await?
                        .get(0);
                    Ok((
                        value.clone(),
                        vec![Change {
                            kind: "people_attendance_correction".into(),
                            id: value["id"].as_i64().ok_or(Error::Internal)?,
                            old: json!({}),
                            new: value,
                        }],
                    ))
                })
            })
            .await?;
        Ok(Applied::Wrote(decode(saved)?))
    }
    /// Cancel only the linked employee's pending request, re-proving that link under lock.
    pub async fn cancel_adjustment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<AdjustmentRequest> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.attendance.cancel_adjustment"),
            )
            .await?;
        let saved = self
            .cancel_adjustment_in(&mut tx, scope, company_id, id)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }
    pub(crate) async fn cancel_adjustment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<AdjustmentRequest> {
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        bilibi_people_workforce::authorization::authorize(tx.sql(), scope, company_id, SELF_VIEW)
            .await?;
        let old = request(tx, scope, company_id, id).await?;
        if old["employee_id"].as_i64() != Some(me.employee_id) {
            return Err(Refusal::NotFound);
        }
        if old["status"] != "pending" {
            return Err(Refusal::NotPending);
        }
        decide(tx, scope, company_id, old, "cancelled", None, None).await
    }
    /// Approve or reject independently; approval ingests the clock in this same transaction.
    pub async fn decide_adjustment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: &str,
        note: Option<&str>,
    ) -> Result<AdjustmentRequest> {
        prepared_decision(decision, note)?;
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(
                c,
                scope.mutation_context("people.attendance.decide_adjustment"),
            )
            .await?;
        let saved = self
            .decide_adjustment_in(&mut tx, scope, company_id, id, decision, note)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }
    pub(crate) async fn decide_adjustment_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        decision: &str,
        note: Option<&str>,
    ) -> Result<AdjustmentRequest> {
        let (status, note) = prepared_decision(decision, note)?;
        lock(tx, scope, company_id, ADJUSTMENTS_APPROVE).await?;
        // Read the subject without a request lock, then keep Company → Employment → Request.
        // The writable company lock serializes all decisions, submissions and account relinks.
        let subject: i64 = tx
            .sql()
            .query_opt(REQUEST_SUBJECT, &[&scope.tenant(), &company_id, &id])
            .await
            .map_err(Error::from)?
            .ok_or(Refusal::NotFound)?
            .get(0);
        let own_employee = self
            .workforce
            .owns_employee(tx, scope, company_id, subject, ADJUSTMENTS_APPROVE)
            .await?;
        let old = request(tx, scope, company_id, id).await?;
        let req: AdjustmentRequest = decode(old.clone())?;
        if req.status != "pending" {
            return Err(Refusal::NotPending);
        }
        if req.requested_by_user_id == scope.user() || own_employee {
            return Err(Refusal::SelfApproval);
        }
        let event = if status == "approved" {
            access::require_employee(
                &self.workforce,
                tx.sql(),
                scope,
                company_id,
                req.employee_id,
            )
            .await
            .map_err(|e| match e {
                Refusal::NotFound => Refusal::EmployeeUnavailable,
                other => other,
            })?;
            let company =
                access::current_company(&self.workforce, tx.sql(), scope, company_id).await?;
            let rules = rules::read(tx.sql(), &self.settings, scope, &company).await?;
            let input = ClockInput::new(
                format!("{}{}", clock::ADJUSTMENT_KEY_PREFIX, req.id),
                EventType::parse(&req.event_type).ok_or(Refusal::InvalidEvent)?,
                clock::ADJUSTMENT_SOURCE,
                req.proposed_at.parse().map_err(|_| Refusal::InvalidTime)?,
            );
            let event = clock::normalize(&input, &rules.timezone)?;
            Some(
                clock::write(
                    tx,
                    scope,
                    company_id,
                    req.employee_id,
                    event,
                    None,
                    rules.max_shift_hours,
                )
                .await?
                .event
                .id,
            )
        } else {
            None
        };
        let saved = decide(tx, scope, company_id, old, status, note, event).await?;
        action(
            tx,
            scope,
            if status == "approved" {
                "people.attendance.adjustment_approved"
            } else {
                "people.attendance.adjustment_rejected"
            },
            json!({
            "company_id":company_id,
            "request_id":id,
            "employee_id":saved.employee_id,
            "event_type":saved.event_type,
            "proposed_at":saved.proposed_at,
            "applied_clock_event_id":saved.applied_clock_event_id}
            ),
        )
        .await?;
        Ok(saved)
    }
    /// The signed-in employee's 20 newest requests.
    pub async fn self_adjustments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<AdjustmentRequest>> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let me = self
            .workforce
            .authorize_self(&**client, scope, company_id, SELF_VIEW)
            .await?;
        client
            .query(
                SELF_REQUESTS,
                &[&scope.tenant(), &company_id, &me.employee_id],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| decode(r.get(0)))
            .collect()
    }
    /// The 200 oldest proposed times, for an authorized approver.
    pub async fn pending_adjustments(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<PendingAdjustment>> {
        let c = db.get().await.map_err(Error::from)?;
        let requests: Vec<AdjustmentRequest> = {
            bilibi_people_workforce::authorization::authorize(
                &**c,
                scope,
                company_id,
                ADJUSTMENTS_APPROVE,
            )
            .await?;
            access::current_company(&self.workforce, &**c, scope, company_id).await?;
            c.query(PENDING_REQUESTS, &[&scope.tenant(), &company_id])
                .await
                .map_err(Error::from)?
                .into_iter()
                .map(|r| decode(r.get(0)))
                .collect::<Result<_>>()?
        };
        let mut ids: Vec<_> = requests.iter().map(|r| r.employee_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let employees = self
            .workforce
            .employees_by_ids(&**c, scope, company_id, &ids)
            .await?
            .require_current()?;
        Ok(requests
            .into_iter()
            .map(|request| {
                let employee_name = employees
                    .iter()
                    .find(|e| e.reference.stable_id == request.employee_id.to_string())
                    .map(|e| format!("{} ({})", e.display_name, e.employee_number));
                PendingAdjustment {
                    request,
                    employee_name,
                }
            })
            .collect())
    }
}

const LOCK_REQUEST: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND id=$3 FOR UPDATE",
);

const DECIDE_REQUEST: &str = concat!(
    "UPDATE people_attendance_corrections r SET ",
    "status=$4,decided_by_user_id=$5,decided_at=date_trunc('second',now()),decision_note=$6,applied_clock_event_id=$7,updated_at=now() ",
    "WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(r)",
);

const REQUEST_BY_KEY: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND request_key=$3",
);

const DUPLICATE_REQUEST: &str = concat!(
    "SELECT 1 FROM people_attendance_corrections WHERE tenant_id=$1 AND company_id=$2 AND ",
    "employee_id=$3 AND event_type=$4 AND proposed_at=$5::text::timestamptz AND status IN ",
    "('pending','approved') LIMIT 1",
);

const INSERT_REQUEST: &str = concat!(
    "INSERT INTO people_attendance_corrections AS r ",
    "(tenant_id,company_id,employee_id,request_key,event_type,proposed_at,on_date,timezone,reason,requested_by_user_id) ",
    "VALUES($1,$2,$3,$4,$5,$6::text::timestamptz,$7::text::date,$8,$9,$10) RETURNING to_jsonb(r)",
);

const SELF_REQUESTS: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND employee_id=$3 ORDER BY inserted_at DESC,id DESC LIMIT 20",
);

const PENDING_REQUESTS: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND status='pending' ORDER BY proposed_at,id LIMIT 200",
);

const REQUEST_SUBJECT: &str = "SELECT employee_id FROM people_attendance_corrections WHERE tenant_id=$1 AND company_id=$2 AND id=$3";
