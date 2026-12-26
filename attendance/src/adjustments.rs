//! Bilimbi Attendance.Adjustments and self_clock: missing punches resolve the signed-in employee again under lock.
use crate::{
    access, clock, locations, rules,
    workflow::{action, decode},
    Attendance, AttendanceError as Refusal, ClockEvent, ClockInput, EventType, FieldError, Result,
    ADJUSTMENTS_APPROVE, SELF_VIEW,
};
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::{Channel, Scope};
use bilibi_workflow::ApprovalOutcome;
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
    pub decided_by_name: Option<String>,
    pub decided_at: Option<String>,
    pub decision_note: Option<String>,
    pub applied_clock_event_id: Option<i64>,
    pub approval_request: Option<i64>,
    pub approval_pending: bool,
    pub approval_round: i64,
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

async fn update_request(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    old: Value,
    status: &'static str,
    decided_by_name: Option<String>,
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
                        &[
                            &tenant,
                            &company,
                            &id,
                            &status,
                            &actor,
                            &decided_by_name,
                            &note,
                            &event,
                        ],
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

    /// Record a missed punch directly when no Workflow rule is published, or
    /// submit an adjustment request to Base Workflow when one is.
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
        if scope.impersonator().is_some() {
            return Err(Refusal::Unauthorized);
        }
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
        let requires_approval = self
            .requires_approval_on(tx.sql(), scope, company_id)
            .await?;
        let tenant = scope.tenant();
        let actor = scope.user();
        let key = new.request_key.clone();
        let kind = new.event_type.as_str();
        let timezone = rules.timezone;
        if !requires_approval {
            let id: i64 = tx
                .sql()
                .query_one(
                    "SELECT nextval(pg_get_serial_sequence('people_attendance_corrections', 'id'))",
                    &[],
                )
                .await
                .map_err(Error::from)?
                .get(0);
            let input = ClockInput::new(
                format!("request:{id}"),
                new.event_type,
                clock::ADJUSTMENT_SOURCE,
                at,
            );
            let event = clock::normalize(&input, &timezone)?;
            let clock_id = clock::write(
                tx,
                scope,
                company_id,
                me.employee_id,
                event,
                None,
                rules.max_shift_hours,
            )
            .await?
            .event
            .id;
            let actor_name = self.account_name(tx.sql(), scope, actor).await?;
            let saved: Value = tx
                .mutate(move |sql| {
                    Box::pin(async move {
                        let value: Value = sql
                            .query_one(
                                INSERT_RECORDED_REQUEST,
                                &[
                                    &id,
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
                                    &actor_name,
                                    &clock_id,
                                ],
                            )
                            .await?
                            .get(0);
                        Ok((
                            value.clone(),
                            vec![Change {
                                kind: "people_attendance_correction".into(),
                                id,
                                old: json!({}),
                                new: value,
                            }],
                        ))
                    })
                })
                .await?;
            let decoded: AdjustmentRequest = decode(saved)?;
            action(
                tx,
                scope,
                "people.attendance.adjustment_recorded",
                json!({
                    "company_id": company_id,
                    "request_id": decoded.id,
                    "employee_id": decoded.employee_id,
                    "event_type": decoded.event_type,
                    "proposed_at": decoded.proposed_at,
                    "applied_clock_event_id": decoded.applied_clock_event_id,
                }),
            )
            .await?;
            return Ok(Applied::Wrote(decoded));
        }

        let created: Value = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let value: Value = sql
                        .query_one(
                            INSERT_PENDING_REQUEST,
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
        let id = created["id"].as_i64().ok_or(Error::Internal)?;
        let wf_id = crate::approval::submit_in(tx, scope, &self.workflow, id, 1).await?;
        let old = created;
        let linked: Value = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let new: Value = sql
                        .query_one(BIND_WORKFLOW_REQUEST, &[&tenant, &company_id, &id, &wf_id])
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
        Ok(Applied::Wrote(decode(linked)?))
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
        if scope.impersonator().is_some() {
            return Err(Refusal::Unauthorized);
        }
        let me = self
            .workforce
            .lock_self_employee(tx, scope, company_id, SELF_VIEW)
            .await?;
        bilibi_people_workforce::authorization::authorize(tx.sql(), scope, company_id, SELF_VIEW)
            .await?;
        let old = request(tx, scope, company_id, id).await?;
        let req: AdjustmentRequest = decode(old.clone())?;
        if req.employee_id != me.employee_id {
            return Err(Refusal::NotFound);
        }
        if req.status != "pending" {
            return Err(Refusal::NotPending);
        }
        if req.approval_pending {
            let wf_id = req.approval_request.ok_or(Refusal::NotPending)?;
            let history = self
                .workflow
                .approval_history_on(tx.sql(), scope, wf_id, 0, 1)
                .await?;
            if history.request.state != "awaiting" || history.request.initiator != scope.user() {
                return Err(Refusal::NotPending);
            }
            self.workflow
                .recall_approval_in(
                    tx,
                    scope,
                    wf_id,
                    history.request.version,
                    "Adjustment request cancelled.",
                )
                .await?;
            let refreshed = request(tx, scope, company_id, id).await?;
            return decode(refreshed);
        }
        let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
        update_request(
            tx,
            scope,
            company_id,
            old,
            "cancelled",
            Some(actor_name),
            None,
            None,
        )
        .await
    }

    pub(crate) async fn apply_review(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        id: i64,
        outcome: ApprovalOutcome,
        reason: &str,
    ) -> Result<()> {
        let note = {
            let trimmed = reason.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > 500 {
                return Err(Refusal::NoteTooLong);
            } else {
                Some(trimmed.to_owned())
            }
        };
        match outcome {
            ApprovalOutcome::Recalled => {
                access::lock_company(tx, scope, company_id).await?;
                let old = request(tx, scope, company_id, id).await?;
                let req: AdjustmentRequest = decode(old.clone())?;
                if req.status != "pending" {
                    return Err(Refusal::NotPending);
                }
                let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
                update_request(
                    tx,
                    scope,
                    company_id,
                    old,
                    "cancelled",
                    Some(actor_name),
                    None,
                    None,
                )
                .await?;
                Ok(())
            }
            ApprovalOutcome::Approved | ApprovalOutcome::Rejected => {
                if matches!(outcome, ApprovalOutcome::Rejected) && note.is_none() {
                    return Err(Refusal::NoteRequired);
                }
                crate::workflow::lock(tx, scope, company_id, ADJUSTMENTS_APPROVE).await?;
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
                let (status, event) = if matches!(outcome, ApprovalOutcome::Approved) {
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
                        access::current_company(&self.workforce, tx.sql(), scope, company_id)
                            .await?;
                    let rules = rules::read(tx.sql(), &self.settings, scope, &company).await?;
                    let input = ClockInput::new(
                        format!("request:{}", req.id),
                        EventType::parse(&req.event_type).ok_or(Refusal::InvalidEvent)?,
                        clock::ADJUSTMENT_SOURCE,
                        req.proposed_at.parse().map_err(|_| Refusal::InvalidTime)?,
                    );
                    let event = clock::normalize(&input, &rules.timezone)?;
                    let clock_id = clock::write(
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
                    .id;
                    ("approved", Some(clock_id))
                } else {
                    ("rejected", None)
                };
                let actor_name = self.account_name(tx.sql(), scope, scope.user()).await?;
                let saved = update_request(
                    tx,
                    scope,
                    company_id,
                    old,
                    status,
                    Some(actor_name),
                    note,
                    event,
                )
                .await?;
                action(
                    tx,
                    scope,
                    if status == "approved" {
                        "people.attendance.adjustment_approved"
                    } else {
                        "people.attendance.adjustment_rejected"
                    },
                    json!({
                        "company_id": company_id,
                        "request_id": id,
                        "employee_id": saved.employee_id,
                        "event_type": saved.event_type,
                        "proposed_at": saved.proposed_at,
                        "applied_clock_event_id": saved.applied_clock_event_id,
                    }),
                )
                .await?;
                Ok(())
            }
        }
    }
}

const LOCK_REQUEST: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND id=$3 FOR UPDATE",
);

const DECIDE_REQUEST: &str = concat!(
    "UPDATE people_attendance_corrections r SET ",
    "status=$4,approval_pending=false,decided_by_user_id=$5,decided_by_name=$6,",
    "decided_at=date_trunc('second',now()),decision_note=$7,applied_clock_event_id=$8,updated_at=now() ",
    "WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(r)",
);

const REQUEST_BY_KEY: &str = concat!(
    "SELECT to_jsonb(r) FROM people_attendance_corrections r WHERE tenant_id=$1 AND company_id=$2 ",
    "AND request_key=$3",
);

const DUPLICATE_REQUEST: &str = concat!(
    "SELECT 1 FROM people_attendance_corrections WHERE tenant_id=$1 AND company_id=$2 AND ",
    "employee_id=$3 AND event_type=$4 AND proposed_at=$5::text::timestamptz AND status IN ",
    "('pending','recorded','approved') LIMIT 1",
);

const INSERT_RECORDED_REQUEST: &str = concat!(
    "INSERT INTO people_attendance_corrections AS r ",
    "(id,tenant_id,company_id,employee_id,request_key,event_type,proposed_at,on_date,timezone,reason,",
    "status,requested_by_user_id,decided_by_user_id,decided_by_name,decided_at,applied_clock_event_id) ",
    "VALUES($1,$2,$3,$4,$5,$6,$7::text::timestamptz,$8::text::date,$9,$10,",
    "'recorded',$11,$11,$12,date_trunc('second',now()),$13) RETURNING to_jsonb(r)",
);

const INSERT_PENDING_REQUEST: &str = concat!(
    "INSERT INTO people_attendance_corrections AS r ",
    "(tenant_id,company_id,employee_id,request_key,event_type,proposed_at,on_date,timezone,reason,",
    "status,requested_by_user_id,approval_round) ",
    "VALUES($1,$2,$3,$4,$5,$6::text::timestamptz,$7::text::date,$8,$9,'pending',$10,1) ",
    "RETURNING to_jsonb(r)",
);

const BIND_WORKFLOW_REQUEST: &str = concat!(
    "UPDATE people_attendance_corrections r SET approval_request=$4,approval_pending=true,updated_at=now() ",
    "WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(r)",
);

const REQUEST_SUBJECT: &str = "SELECT employee_id FROM people_attendance_corrections WHERE tenant_id=$1 AND company_id=$2 AND id=$3";
