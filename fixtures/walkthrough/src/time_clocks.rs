//! Time clocks: setup by its own grant, signed punches through the webhook
//! handler as the host calls it, and every refusal. Runs on the database the
//! default walkthrough and the `attendance` binary prepared:
//! `BILIBI_SETTINGS_KEY=… cargo run -p bilibi-people-walkthrough -- time-clocks`.
use super::*;
use bilibi_authz::{SystemAuthentication, SystemScope};
use bilibi_database::{Db, MutationBoundary};
use bilibi_integration::webhooks::{Delivery, DeliveryError, WebhookService};
use bilibi_people_attendance::{
    IssuedTimeClock, NewTimeClock, CLOCKS_MANAGE, CLOCK_HEADER, CLOCK_RECORD, SIGNATURE_HEADER,
    TIMESTAMP_HEADER, TIME_CLOCK_IDENTITY,
};
use bilibi_people_workforce::{EmploymentChange, Workforce};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::json;
use sha2::Sha256;

fn check(label: &str, ok: bool) -> Result<()> {
    if !ok {
        eprintln!("time clocks FAILED: {label}");
        return Err(Error::Internal);
    }
    println!("time clocks proved: {label}");
    Ok(())
}
fn must<T>(step: &str, result: std::result::Result<T, AttendanceError>) -> Result<T> {
    result.map_err(|error| {
        eprintln!("time clocks {step} failed: {error:?}");
        Error::Internal
    })
}

/// A clock as the device holds it.
struct Device<'a> {
    id: i64,
    secret: &'a str,
    /// Seconds its time runs ahead of the server.
    ahead: i64,
}
impl Device<'_> {
    fn sign(&self, body: &[u8]) -> Vec<(String, Vec<u8>)> {
        let timestamp = Timestamp::now().as_second() + self.ahead;
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).expect("any key");
        mac.update(format!("{}.{timestamp}.", self.id).as_bytes());
        mac.update(body);
        vec![
            (CLOCK_HEADER.into(), self.id.to_string().into_bytes()),
            (TIMESTAMP_HEADER.into(), timestamp.to_string().into_bytes()),
            (
                SIGNATURE_HEADER.into(),
                data_encoding::HEXLOWER
                    .encode(&mac.finalize().into_bytes())
                    .into_bytes(),
            ),
        ]
    }
}

/// The two calls the host makes for one delivery.
struct Door<'a> {
    service: Arc<WebhookService>,
    authentication: &'a Authentication,
}
#[derive(Debug, PartialEq)]
enum Answer {
    Accepted,
    NotVerified(DeliveryError),
    NotHandled(DeliveryError),
}
impl Door<'_> {
    /// `scope` stands in for the identity the host seals, when given.
    async fn deliver(
        &self,
        db: &mut Db,
        tenant: i64,
        headers: &[(String, Vec<u8>)],
        body: &[u8],
        scope: Option<&Scope>,
    ) -> Result<Answer> {
        let delivery = Delivery {
            method: "POST",
            headers,
            body,
            remote_ip: None,
        };
        let verified = match self.service.0.verify(db, &delivery, tenant).await {
            Ok(verified) => verified,
            Err(error) => return Ok(Answer::NotVerified(error)),
        };
        let identity = {
            let client = db.get().await?;
            let system =
                SystemScope::rehydrate(&**client, tenant, Some(TIME_CLOCK_IDENTITY)).await?;
            self.authentication.for_system(&**client, &system).await?
        };
        Ok(
            match self
                .service
                .0
                .handle(db, scope.unwrap_or(&identity), &delivery, verified)
                .await
            {
                Ok(()) => Answer::Accepted,
                Err(error) => Answer::NotHandled(error),
            },
        )
    }
}

fn message(id: &str, number: &str, kind: &str, at: &str) -> Vec<u8> {
    json!({"id": id, "employee_number": number, "type": kind, "occurred_at": at})
        .to_string()
        .into_bytes()
}

async fn facts(client: &tokio_postgres::Client, clock: i64) -> Result<i64> {
    Ok(client
        .query_one(
            "SELECT count(*) FROM people_attendance_clock_facts WHERE time_clock_id = $1",
            &[&clock],
        )
        .await?
        .get(0))
}

async fn run(url: &str) -> Result<()> {
    let pool = pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    let mut services = Services::default();
    crate::provide_database(&mut services, &pool)?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    services
        .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
        .set_enforced(false);
    let grants = services.get::<Grants>("base/authz.grants")?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let attendance = services.get::<Attendance>(bilibi_people_attendance::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let door = Door {
        service: services.get("people/attendance.clock-door")?,
        authentication: &authentication,
    };
    let client = bilibi_walkthrough_fixture::checking().await?;
    let admin = authentication
        .authenticate(&**client, TENANT, ADMIN, "time-clocks".into())
        .await?;
    let manager = authentication
        .authenticate(&**client, TENANT, MANAGER, "time-clocks".into())
        .await?;
    let number: String = client
        .query_one(
            "SELECT employee_number FROM people_workforce_employments WHERE tenant_id = $1 AND company_id = $2 AND status = 'active' ORDER BY id LIMIT 1",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);

    // Setup needs its own grant, whatever else the person may manage.
    let new = NewTimeClock {
        name: format!("Main gate {}", Timestamp::now().as_second()),
        clocking_location_id: None,
    };
    for (allowed, grant) in [
        (false, bilibi_authz::grants::Direct::Deny),
        (
            true,
            bilibi_authz::grants::Direct::Allow(bilibi_authz::Reach::All),
        ),
    ] {
        grants
            .set_direct(db, &admin, MANAGER, CLOCKS_MANAGE, Some(grant))
            .await?;
        let listed = attendance.time_clocks(&**client, &manager, COMPANY).await;
        check(
            if allowed {
                "a person with the grant sees the clocks"
            } else {
                "a person without the grant does not"
            },
            listed.is_ok() == allowed,
        )?;
    }
    let IssuedTimeClock { clock, secret } = {
        let connection = db.get_mut().await?;
        let mut tx = boundary
            .begin(connection, manager.mutation_context("time-clocks.create"))
            .await?;
        let issued = must(
            "create (is BILIBI_SETTINGS_KEY set?)",
            attendance
                .create_time_clock_in(&mut tx, &manager, COMPANY, &new)
                .await,
        )?;
        let taken = attendance
            .create_time_clock_in(&mut tx, &manager, COMPANY, &new)
            .await;
        check(
            "a name is used once in a company",
            matches!(taken, Err(AttendanceError::Invalid(_))),
        )?;
        tx.commit().await?;
        issued
    };
    check(
        "a new clock is on and has sent nothing",
        clock.enabled && clock.last_punch_at.is_none(),
    )?;
    let kept: String = client
        .query_one(
            "SELECT (SELECT secret::text FROM people_attendance_time_clocks WHERE id = $1) || COALESCE((SELECT string_agg(to_jsonb(a)::text, ' ') FROM base_audit_mutations a), '')",
            &[&clock.id],
        )
        .await?
        .get(0);
    check(
        "neither the row nor the audit trail holds the secret",
        !kept.contains(&secret),
    )?;

    // A signed punch, its repeat, and the same id with other facts.
    let device = Device {
        id: clock.id,
        secret: &secret,
        ahead: 0,
    };
    let clock_in = message("punch-1", &number, "in", "2026-03-02T08:30:00+08:00");
    let headers = device.sign(&clock_in);
    for label in [
        "a signed punch is recorded",
        "the same delivery again is accepted",
    ] {
        let answer = door.deliver(db, TENANT, &headers, &clock_in, None).await?;
        check(label, answer == Answer::Accepted)?;
    }
    check(
        "one punch is one fact",
        facts(&client, clock.id).await? == 1,
    )?;
    let row = client
        .query_one(
            "SELECT actor_user_id, source FROM people_attendance_clock_facts WHERE time_clock_id = $1",
            &[&clock.id],
        )
        .await?;
    check(
        "the fact names the clock and no person",
        row.get::<_, Option<i64>>(0).is_none()
            && row.get::<_, String>(1) == format!("clock:{}", clock.id),
    )?;

    let future = Timestamp::now()
        .checked_add(jiff::Span::new().hours(1))
        .map_err(|_| Error::Internal)?
        .to_string();
    for (label, body, reason) in [
        (
            "a reused punch id with other facts is refused",
            message("punch-1", &number, "out", "2026-03-02T08:30:00+08:00"),
            "already used",
        ),
        (
            "an unknown employee number is refused",
            message("punch-2", "no-such-number", "in", "2026-03-02T08:30:00+08:00"),
            "no-such-number",
        ),
        (
            "a punch from the future is refused",
            message("punch-3", &number, "in", &future),
            "future",
        ),
        (
            "a time without an offset is refused",
            message("punch-4", &number, "in", "2026-03-02T08:30:00"),
            "UTC offset",
        ),
        (
            "a number with a control character is refused",
            message("punch-5", "E-\u{0}1", "in", "2026-03-02T08:30:00+08:00"),
            "printable",
        ),
        (
            "a message naming a company is refused",
            json!({"id": "punch-5", "employee_number": number, "type": "in", "occurred_at": "2026-03-02T08:30:00+08:00", "company_id": OTHER_COMPANY})
                .to_string()
                .into_bytes(),
            "nothing else",
        ),
    ] {
        let answer = door
            .deliver(db, TENANT, &device.sign(&body), &body, None)
            .await?;
        let shown = must(
            "list",
            attendance.time_clocks(&**client, &manager, COMPANY).await,
        )?
        .into_iter()
        .find(|shown| shown.id == clock.id)
        .and_then(|shown| shown.last_refusal)
        .unwrap_or_default();
        check(
            &format!("{label}, and the page says why"),
            answer == Answer::NotHandled(DeliveryError::Refused) && shown.contains(reason),
        )?;
    }

    // What never reaches the recorder.
    let refused = Answer::NotVerified(DeliveryError::Refused);
    let body = message("punch-6", &number, "out", "2026-03-02T17:30:00+08:00");
    let wrong = Device {
        secret: "another secret",
        ..device
    };
    let late = Device {
        ahead: -600,
        ..device
    };
    let mut unsigned = device.sign(&body);
    unsigned.retain(|(name, _)| name != SIGNATURE_HEADER);
    for (label, tenant, headers, body) in [
        ("a wrong secret", TENANT, wrong.sign(&body), &body),
        ("an old signature", TENANT, late.sign(&body), &body),
        ("a changed message", TENANT, device.sign(&clock_in), &body),
        ("no signature", TENANT, unsigned, &body),
        ("the site of another tenant", 2, device.sign(&body), &body),
    ] {
        let answer = door.deliver(db, tenant, &headers, body, None).await?;
        check(&format!("{label} is refused"), answer == refused)?;
    }

    // A signed-in person cannot record as a clock, whatever their grants.
    grants
        .set_direct(
            db,
            &admin,
            MANAGER,
            CLOCK_RECORD,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    let answer = door
        .deliver(db, TENANT, &device.sign(&body), &body, Some(&manager))
        .await?;
    check(
        "a person is refused even with the clock's own grant",
        answer == Answer::NotHandled(DeliveryError::Refused),
    )?;
    grants
        .set_direct(db, &admin, MANAGER, CLOCK_RECORD, None)
        .await?;
    check(
        "no refusal recorded a punch",
        facts(&client, clock.id).await? == 1,
    )?;

    // Off, on again, and a replaced secret.
    for enabled in [false, true] {
        let connection = db.get_mut().await?;
        let mut tx = boundary
            .begin(connection, manager.mutation_context("time-clocks.switch"))
            .await?;
        must(
            "switch",
            attendance
                .switch_time_clock_in(&mut tx, &manager, COMPANY, clock.id, enabled)
                .await,
        )?;
        tx.commit().await?;
        let answer = door
            .deliver(db, TENANT, &device.sign(&body), &body, None)
            .await?;
        if enabled {
            check(
                "a clock switched on again records",
                answer == Answer::Accepted,
            )?;
        } else {
            check("a clock that is off is refused", answer == refused)?;
        }
    }
    let replaced = {
        let connection = db.get_mut().await?;
        let mut tx = boundary
            .begin(connection, manager.mutation_context("time-clocks.replace"))
            .await?;
        let issued = must(
            "replace",
            attendance
                .replace_time_clock_secret_in(&mut tx, &manager, COMPANY, clock.id)
                .await,
        )?;
        tx.commit().await?;
        issued.secret
    };
    let body = message("punch-7", &number, "in", "2026-03-03T08:30:00+08:00");
    let answer = door
        .deliver(db, TENANT, &device.sign(&body), &body, None)
        .await?;
    check("the old secret stops at once", answer == refused)?;
    let renewed = Device {
        secret: &replaced,
        ..device
    };
    let answer = door
        .deliver(db, TENANT, &renewed.sign(&body), &body, None)
        .await?;
    check("the new secret works", answer == Answer::Accepted)?;
    let shown = must(
        "list",
        attendance.time_clocks(&**client, &manager, COMPANY).await,
    )?;
    check(
        "the list says when the clock last sent a punch",
        shown
            .iter()
            .any(|shown| shown.id == clock.id && shown.last_punch_at.is_some()),
    )?;

    // The employee leaves and is renumbered, then the clock catches up.
    let workforce = services.get::<Workforce>(bilibi_people_workforce::SERVICE)?;
    let employee: i64 = client
        .query_one(
            "SELECT id FROM people_workforce_employments WHERE tenant_id = $1 AND company_id = $2 AND employee_number = $3",
            &[&TENANT, &COMPANY, &number],
        )
        .await?
        .get(0);
    let before = workforce
        .employment(&**client, &admin, COMPANY, employee)
        .await
        .map_err(|_| Error::Internal)?
        .require_current()
        .map_err(|_| Error::Internal)?;
    let renumbered = format!("{number}-left");
    let left = workforce
        .update_employment(
            db,
            &admin,
            COMPANY,
            employee,
            &EmploymentChange {
                employee_number: Some(renumbered.clone()),
                status: Some("terminated".into()),
                employment_start: Some(Some(date(2026, 1, 1))),
                employment_end: Some(Some(date(2026, 3, 5))),
                ..EmploymentChange::at(before.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let recorded = facts(&client, clock.id).await?;
    let answer = door
        .deliver(db, TENANT, &renewed.sign(&clock_in), &clock_in, None)
        .await?;
    check(
        "a repeat is accepted after the employee left and was renumbered",
        answer == Answer::Accepted && facts(&client, clock.id).await? == recorded,
    )?;
    for (label, body, accepted) in [
        (
            "a late punch from the last day of employment is recorded",
            message("punch-8", &renumbered, "in", "2026-03-05T08:30:00+08:00"),
            true,
        ),
        (
            "a punch after the employment ended is refused",
            message("punch-9", &renumbered, "in", "2026-03-06T08:30:00+08:00"),
            false,
        ),
        (
            "a punch before the employment started is refused",
            message("punch-10", &renumbered, "in", "2025-12-31T08:30:00+08:00"),
            false,
        ),
        (
            "a stored punch id with another number is refused",
            message("punch-1", &renumbered, "in", "2026-03-02T08:30:00+08:00"),
            false,
        ),
    ] {
        let answer = door
            .deliver(db, TENANT, &renewed.sign(&body), &body, None)
            .await?;
        let expected = if accepted {
            Answer::Accepted
        } else {
            Answer::NotHandled(DeliveryError::Refused)
        };
        check(label, answer == expected)?;
    }
    check(
        "only the punch within the employment was added",
        facts(&client, clock.id).await? == recorded + 1,
    )?;
    let open_ended = workforce
        .update_employment(
            db,
            &admin,
            COMPANY,
            employee,
            &EmploymentChange {
                employment_end: Some(None),
                ..EmploymentChange::at(left.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    let body = message("punch-11", &renumbered, "out", "2026-03-05T17:30:00+08:00");
    let answer = door
        .deliver(db, TENANT, &renewed.sign(&body), &body, None)
        .await?;
    check(
        "a punch for a departed employee with no end date is refused",
        answer == Answer::NotHandled(DeliveryError::Refused)
            && facts(&client, clock.id).await? == recorded + 1,
    )?;
    workforce
        .update_employment(
            db,
            &admin,
            COMPANY,
            employee,
            &EmploymentChange {
                employee_number: Some(before.employee_number),
                status: Some(before.status),
                employment_start: Some(before.employment_start),
                employment_end: Some(before.employment_end),
                ..EmploymentChange::at(open_ended.version)
            },
        )
        .await
        .map_err(|_| Error::Internal)?;
    Ok(())
}

walkthrough_command!(
    "time-clocks",
    |url, _argument| async move { run(url).await }
);
