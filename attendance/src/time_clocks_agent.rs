//! Operation contracts for time clock setup. The Time clocks page and AI
//! Connect call the same ones; a punch itself has none (`clock_door.rs`).
use crate::{
    agent_operations::attendance, settings_agent::refusal, IssuedTimeClock, NewTimeClock,
    TimeClock, CLOCKS_MANAGE, MODULE,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Guide, Handler, Operation, OperationClient,
    OperationFuture, PageParam, ReadHandler, ResultPage, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const KEYWORDS: &[&str] = &[
    "attendance",
    "clock",
    "clocking",
    "device",
    "punch",
    "terminal",
    "time clock",
];

pub(crate) fn record(clock: &TimeClock) -> Value {
    json!({
        "id": clock.id,
        "name": clock.name,
        "clocking_location_id": clock.clocking_location_id,
        "clocking_location": clock.clocking_location,
        "enabled": clock.enabled,
        "last_punch_at": clock.last_punch_at.map(|at| at.to_string()),
        "last_refused_at": clock.last_refused_at.map(|at| at.to_string()),
        "last_refusal": clock.last_refusal,
    })
}

fn id(value: &Value, key: &str) -> bilibi_agent_api::Result<i64> {
    value[key]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::Invalid.into())
}

/// The setup an input asks for. An edit that names no clocking location keeps
/// the one the clock has.
fn setup(value: &Value, known: Option<&TimeClock>) -> NewTimeClock {
    NewTimeClock {
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        clocking_location_id: match value.get("clocking_location_id") {
            Some(location) => location.as_i64(),
            None => known.and_then(|clock| clock.clocking_location_id),
        },
    }
}

struct ListClocks;
impl ReadHandler for ListClocks {
    fn owner(&self) -> &'static str {
        MODULE
    }
    /// The list opens with the key that sets a clock up.
    fn describes_write(&self) -> Option<&'static str> {
        Some("people.attendance.time_clock.create")
    }
    fn on_unit(&self) -> bool {
        true
    }
    fn call_unit<'a>(
        &'a self,
        db: &'a mut bilibi_database::Db,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = id(value, "company_id")?;
            let attendance = attendance()?;
            let (clocks, address) = {
                let client = db.get().await.map_err(Error::from)?;
                (
                    attendance
                        .time_clocks(&**client, scope, company)
                        .await
                        .map_err(refusal)?,
                    attendance
                        .clock_address(&**client, scope)
                        .await
                        .map_err(refusal)?,
                )
            };
            let locations: Vec<_> = attendance
                .list_clocking_locations(db, scope, company)
                .await
                .map_err(refusal)?
                .into_iter()
                .filter(|location| location.status == "active")
                .map(|location| {
                    json!({"id": location.id, "code": location.code, "name": location.name})
                })
                .collect();
            Ok(json!({
                "address": address,
                "time_clocks": clocks.iter().map(record).collect::<Vec<_>>(),
                "clocking_locations": locations,
            })
            .into())
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Create,
    Update,
    Switch,
    ReplaceSecret,
}
struct SetUp(Action);

async fn issued(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    issued: IssuedTimeClock,
) -> bilibi_agent_api::Result<Value> {
    let mut value = record(&issued.clock);
    value["address"] = json!(attendance()?
        .clock_address(tx.sql(), scope)
        .await
        .map_err(refusal)?);
    value["secret"] = json!(issued.secret);
    value["notice"] = json!("Enter this secret in the time clock now, as it is shown only once.");
    Ok(value)
}

impl WriteHandler for SetUp {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn creates(&self) -> Option<CreatedRecord> {
        (self.0 == Action::Create).then_some(CreatedRecord {
            kind: "time_clock",
            id_pointer: "/id",
        })
    }
    fn creates_import_target(&self) -> bool {
        false
    }
    fn page(&self) -> Option<ResultPage> {
        Some(ResultPage {
            query: &[("company_id", PageParam::Input("/company_id"))],
            ..ResultPage::fixed(crate::time_clocks_web::PATH)
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = id(value, "company_id")?;
            let client = client.sql_client().await?;
            let attendance = attendance()?;
            let known = match self.0 {
                Action::Create => None,
                _ => Some(
                    attendance
                        .time_clock(client, scope, company, id(value, "id")?)
                        .await
                        .map_err(refusal)?,
                ),
            };
            let mut planned = known.as_ref().map_or_else(|| json!({}), record);
            planned["company_id"] = json!(company);
            match self.0 {
                Action::Create | Action::Update => {
                    let new = setup(value, known.as_ref());
                    let clock = known.as_ref().map(|clock| clock.id);
                    planned["name"] = json!(attendance
                        .check_time_clock(client, scope, company, clock, &new)
                        .await
                        .map_err(refusal)?);
                    planned["clocking_location_id"] = json!(new.clocking_location_id);
                    if let Some(planned) = planned.as_object_mut() {
                        planned.remove("clocking_location");
                    }
                }
                Action::Switch => planned["enabled"] = value["enabled"].clone(),
                Action::ReplaceSecret => {
                    attendance.require_sealing().map_err(refusal)?;
                    planned["effect"] = json!("The current secret stops working at once.");
                }
            }
            Ok(planned.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = id(value, "company_id")?;
            let attendance = attendance()?;
            let result = match self.0 {
                Action::Create => {
                    let clock = attendance
                        .create_time_clock_in(tx, scope, company, &setup(value, None))
                        .await
                        .map_err(refusal)?;
                    issued(tx, scope, clock).await?
                }
                Action::Update => {
                    let clock = id(value, "id")?;
                    let known = attendance
                        .time_clock(tx.sql(), scope, company, clock)
                        .await
                        .map_err(refusal)?;
                    let new = setup(value, Some(&known));
                    record(
                        &attendance
                            .update_time_clock_in(tx, scope, company, clock, &new)
                            .await
                            .map_err(refusal)?,
                    )
                }
                Action::Switch => {
                    let clock = id(value, "id")?;
                    let enabled = value["enabled"].as_bool().ok_or(Error::Invalid)?;
                    record(
                        &attendance
                            .switch_time_clock_in(tx, scope, company, clock, enabled)
                            .await
                            .map_err(refusal)?,
                    )
                }
                Action::ReplaceSecret => {
                    let clock = attendance
                        .replace_time_clock_secret_in(tx, scope, company, id(value, "id")?)
                        .await
                        .map_err(refusal)?;
                    issued(tx, scope, clock).await?
                }
            };
            Ok(result.into())
        })
    }
}

fn object(required: &[&str], mut properties: Value) -> Value {
    properties["company_id"] = json!({"type": "integer", "minimum": 1});
    json!({"type": "object", "required": required, "properties": properties, "additionalProperties": false})
}
fn clock_id() -> Value {
    json!({"type": "integer", "minimum": 1, "description": "The time clock, from people.attendance.time_clock.list."})
}
fn name() -> Value {
    json!({"type": "string", "maxLength": 120, "description": "Unique in the company."})
}
fn location() -> Value {
    json!({"type": "integer", "minimum": 1, "description": "The clocking location the clock stands at, from people.attendance.time_clock.list. Leave it out for a clock without one."})
}
fn list_schema() -> Value {
    object(&["company_id"], json!({}))
}
fn create_schema() -> Value {
    object(
        &["company_id", "name"],
        json!({"name": name(), "clocking_location_id": location()}),
    )
}
fn update_schema() -> Value {
    object(
        &["company_id", "id", "name"],
        json!({"id": clock_id(), "name": name(), "clocking_location_id": {"type": "integer", "minimum": 1, "nullable": true, "description": "The clocking location the clock stands at. Leave it out to keep the current one; null removes it."}}),
    )
}
fn switch_schema() -> Value {
    object(
        &["company_id", "id", "enabled"],
        json!({"id": clock_id(), "enabled": {"type": "boolean"}}),
    )
}
fn replace_schema() -> Value {
    object(&["company_id", "id"], json!({"id": clock_id()}))
}
fn list_output() -> Value {
    json!({"type": "object", "description": "address: where clocks send punches, null while the public site of the tenant is off. time_clocks: id (the Clock ID a clock sends), name, clocking location, enabled, last_punch_at, last_refused_at and last_refusal. clocking_locations: the active ones a clock can stand at."})
}
fn clock_output() -> Value {
    json!({"type": "object", "description": "The time clock."})
}
/// `x-one-time-secret` keeps the secret out of review cards and stored reviews.
fn secret_output() -> Value {
    json!({"type": "object", "x-one-time-secret": true, "description": "The commit returns the time clock, its address and its secret. The secret is shown once and cannot be read again."})
}

static LIST: ListClocks = ListClocks;
static CREATE: SetUp = SetUp(Action::Create);
static UPDATE: SetUp = SetUp(Action::Update);
static SWITCH: SetUp = SetUp(Action::Switch);
static REPLACE: SetUp = SetUp(Action::ReplaceSecret);

inventory::submit! { Contribution::new(DEFINITIONS, "people/attendance.time_clock_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "people.attendance.time_clock.list", title: "List time clocks", summary: "The time clocks of a company, when each last sent a punch, why its last refused punch was refused, and the address they send to.", keywords: KEYWORDS, capability: CLOCKS_MANAGE, input: list_schema, output: list_output, handler: Handler::Read(&LIST), channels: Channels::Every, step_up: &[] },
        Operation { key: "people.attendance.time_clock.create", title: "Add a time clock", summary: "Add a time clock to a company and return its connection secret once.", keywords: KEYWORDS, capability: CLOCKS_MANAGE, input: create_schema, output: secret_output, handler: Handler::SafeWrite(&CREATE), channels: Channels::Every, step_up: &[] },
        Operation { key: "people.attendance.time_clock.update", title: "Edit a time clock", summary: "Change the name and clocking location of a time clock.", keywords: KEYWORDS, capability: CLOCKS_MANAGE, input: update_schema, output: clock_output, handler: Handler::SafeWrite(&UPDATE), channels: Channels::Every, step_up: &[] },
        Operation { key: "people.attendance.time_clock.switch", title: "Switch a time clock on or off", summary: "Punches from a time clock that is off are refused at once.", keywords: KEYWORDS, capability: CLOCKS_MANAGE, input: switch_schema, output: clock_output, handler: Handler::SafeWrite(&SWITCH), channels: Channels::Every, step_up: &[] },
        Operation { key: "people.attendance.time_clock.replace_secret", title: "Replace the secret of a time clock", summary: "Return a new connection secret once and stop the old one at once.", keywords: KEYWORDS, capability: CLOCKS_MANAGE, input: replace_schema, output: secret_output, handler: Handler::SafeWrite(&REPLACE), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[Guide {
        key: "people.attendance",
        title: "Set up a time clock",
        summary: "Add a time clock to a company and connect the device or its middleware.",
        keywords: KEYWORDS,
        capability: CLOCKS_MANAGE,
        body: "Add the clock with people.attendance.time_clock.create, or make a new secret with people.attendance.time_clock.replace_secret. Use plan and commit: these two never open a review card. Give the person the address, the Clock ID (id) and the secret from the commit result at once, because the secret cannot be read again. A null address means the public site of the tenant is off; it must be on before a clock can connect. \
The clock sends one HTTP POST to the address for each punch. The JSON body has exactly these fields: id (the clock's own unique id for the punch, 1 to 160 characters), employee_number (as shown in People), type (in, out, break_in or break_out) and occurred_at (the time of the punch, RFC 3339 with a UTC offset). \
Three headers go with it: X-Bilibi-Clock is the Clock ID. X-Bilibi-Timestamp is the current time of the clock in Unix seconds, within 5 minutes of the server. X-Bilibi-Signature is the lowercase hex HMAC-SHA256, keyed with the secret text, of the Clock ID, a full stop, the timestamp, a full stop and the exact body bytes. \
Answers: 202 means recorded, or already recorded for a repeated id with the same facts. 503 means send the same punch again later with a new timestamp and signature. 404 means the public site is off; keep the punch and send it once the site is on. 403 means the punch was refused and will not be accepted unchanged; read last_refusal in people.attendance.time_clock.list for the reason. An empty last_refusal after a 403 means the Clock ID, secret, signature or clock time is wrong, or the clock is off. A clock keeps punches it could not send and sends them later with their own occurred_at. Send punches in the order they happened, and do not move past one that got 503 or 404. A punch is accepted for a working employee, and for one who has since left only when their employment has an end date and the punch date is on or before it and not before the start date. \
A time clock records punches only. A person records their own punches with people.attendance.self.clock, and a missing punch is requested with people.attendance.adjustment.submit. There is no operation that records a punch for someone else.",
    }],
}) }
