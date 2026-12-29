//! The address time clocks send punches to: `POST /webhooks/people-time-clock`
//! on the tenant's public site, through Base Integration's inbound webhook
//! boundary. This file owns what the boundary leaves to a module: the
//! signature, the freshness window and the message format. The punch itself is
//! recorded by the facade (`time_clocks.rs`).
//!
//! A clock signs `"{clock id}.{timestamp}." + body` with HMAC-SHA256 and its
//! own secret. The timestamp is the clock's own time in Unix seconds, within
//! five minutes of the server. The punch `id` makes a repeat harmless. The
//! boundary seals the named identity `people-time-clock`, which holds only
//! `people.attendance.clock.record`: no account, no person, nothing to approve.
use crate::{
    time_clocks::{ProvenClock, Punch, PunchError, CLOCK_DRIFT_SECONDS},
    Attendance, EventType, MODULE,
};
use bilibi_database::Db;
use bilibi_integration::webhooks::{
    Delivery, DeliveryError, Verified, Webhook, WebhookFuture, WebhookHandler, WebhookService,
    WEBHOOKS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use serde::Deserialize;
use sha2::Sha256;
use std::sync::Arc;

/// The path segment, and the name of the identity that records punches.
pub const IDENTIFIER: &str = "people-time-clock";
pub(crate) const SERVICE: &str = "people/attendance.clock-door";
pub const CLOCK_HEADER: &str = "x-bilibi-clock";
pub const TIMESTAMP_HEADER: &str = "x-bilibi-timestamp";
pub const SIGNATURE_HEADER: &str = "x-bilibi-signature";
/// Punches a minute for all clocks of a tenant, unless the operator set one.
const DELIVERIES_A_MINUTE: u64 = 1_000;
const EMPLOYEE_NUMBER_BYTES: std::ops::RangeInclusive<usize> = 1..=255;
const PUNCH_ID_BYTES: std::ops::RangeInclusive<usize> = 1..=160;

struct Door(Arc<Attendance>);

struct Claim {
    tenant: i64,
    clock: ProvenClock,
}

/// The message a clock sends: one punch.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    id: String,
    employee_number: String,
    #[serde(rename = "type")]
    event_type: String,
    occurred_at: String,
}

/// Within `length` and free of control characters, which no column takes.
fn readable(value: &str, length: std::ops::RangeInclusive<usize>) -> bool {
    length.contains(&value.len()) && !value.chars().any(char::is_control)
}

fn punch(body: &[u8]) -> Result<Punch, &'static str> {
    let message: Message = serde_json::from_slice(body).map_err(|_| {
        "The message needs id, employee_number, type and occurred_at, and nothing else."
    })?;
    if !readable(&message.id, PUNCH_ID_BYTES) {
        return Err("The punch id must have 1 to 160 printable characters.");
    }
    if !readable(&message.employee_number, EMPLOYEE_NUMBER_BYTES) {
        return Err("The employee number must have 1 to 255 printable characters.");
    }
    Ok(Punch {
        event_type: EventType::parse(&message.event_type)
            .ok_or("The punch type must be in, out, break_in or break_out.")?,
        occurred_at: message
            .occurred_at
            .parse::<Timestamp>()
            .map_err(|_| "The punch time needs a date, a time and a UTC offset.")?,
        id: message.id,
        employee_number: message.employee_number,
    })
}

impl WebhookHandler for Door {
    fn verify<'a>(
        &'a self,
        db: &'a Db,
        delivery: &'a Delivery<'a>,
        tenant: i64,
    ) -> WebhookFuture<'a, Verified> {
        Box::pin(async move {
            let header = |name| delivery.header_str(name).ok_or(DeliveryError::Refused);
            let id: i64 = header(CLOCK_HEADER)?
                .parse()
                .map_err(|_| DeliveryError::Refused)?;
            let timestamp: i64 = header(TIMESTAMP_HEADER)?
                .parse()
                .map_err(|_| DeliveryError::Refused)?;
            if Timestamp::now().as_second().abs_diff(timestamp) > CLOCK_DRIFT_SECONDS.unsigned_abs()
            {
                return Err(DeliveryError::Refused);
            }
            let supplied = data_encoding::HEXLOWER
                .decode(header(SIGNATURE_HEADER)?.as_bytes())
                .map_err(|_| DeliveryError::Refused)?;
            let client = db.get().await.map_err(|_| DeliveryError::Retryable)?;
            let (clock, secret) = self
                .0
                .clock_secret(&**client, tenant, id)
                .await
                .map_err(|_| DeliveryError::Retryable)?
                .ok_or(DeliveryError::Refused)?;
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
                .map_err(|_| DeliveryError::Refused)?;
            mac.update(format!("{id}.{timestamp}.").as_bytes());
            mac.update(delivery.body);
            // Constant-time comparison of the full tag.
            mac.verify_slice(&supplied)
                .map_err(|_| DeliveryError::Refused)?;
            Ok(Box::new(Claim { tenant, clock }) as Verified)
        })
    }

    fn handle<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        delivery: &'a Delivery<'a>,
        verified: Verified,
    ) -> WebhookFuture<'a, ()> {
        Box::pin(async move {
            let claim = verified
                .downcast::<Claim>()
                .map_err(|_| DeliveryError::Refused)?;
            if claim.tenant != scope.tenant() {
                return Err(DeliveryError::Refused);
            }
            let outcome = match punch(delivery.body) {
                Ok(punch) => self.0.record_punch(db, scope, &claim.clock, &punch).await,
                Err(reason) => Err(PunchError::Refused(reason.into())),
            };
            match outcome {
                Ok(()) => Ok(()),
                Err(PunchError::Retry(error)) => Err(retry(&error)),
                Err(PunchError::Stopped) => Err(DeliveryError::Refused),
                Err(PunchError::Refused(reason)) => {
                    // A refusal that cannot be kept is sent again, so the
                    // administrator still learns of it.
                    match self.0.note_refusal(db, scope, &claim.clock, &reason).await {
                        Err(PunchError::Retry(error)) => Err(retry(&error)),
                        _ => Err(DeliveryError::Refused),
                    }
                }
            }
        })
    }
}

fn retry(error: &crate::AttendanceError) -> DeliveryError {
    bilibi_module_registry::server_log!(
        Warning,
        "warning: a time clock punch was not recorded and will be sent again: {error}"
    );
    DeliveryError::Retryable
}

pub(crate) fn service(attendance: Arc<Attendance>) -> Arc<WebhookService> {
    Arc::new(WebhookService(Arc::new(Door(attendance))))
}

inventory::submit! { Contribution::new(WEBHOOKS, "people/attendance.time-clock", Provenance { module: MODULE, source: file!(), line: line!() }, &Webhook {
    identifier: IDENTIFIER,
    name: "Time clocks",
    service: SERVICE,
    receives_deliveries: true,
    default_verified_delivery_limit: Some(DELIVERIES_A_MINUTE),
}) }
