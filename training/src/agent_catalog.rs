//! Reviewed catalog, participation and passport writes shared by pages and AI Connect.
use crate::learning_agent::{allow, facade, parse, refusal, visible};
use crate::{
    AttendanceStatus, CourseUpdate, NewAttendance, NewCourse, NewEvent, NewSession,
    PassportAudience, TrainingError, COURSES_MANAGE, COURSES_VIEW, MODULE, PASSPORT_GENERATE,
    RECORDS_MANAGE, RECORDS_VIEW, SESSIONS_MANAGE, SESSIONS_VIEW,
};
use bilibi_agent_api::{
    plans::PlanAuthority, Channels, Definitions, Handler, Operation, OperationClient,
    OperationFuture, PrepareFuture, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{Channel, Scope};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCourseInput {
    company_id: i64,
    code: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateCourseInput {
    company_id: i64,
    course_id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    expected_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCourseActiveInput {
    company_id: i64,
    course_id: i64,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateEventInput {
    company_id: i64,
    course_id: i64,
    name: String,
    capacity: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionInput {
    company_id: i64,
    event_id: i64,
    name: String,
    capacity: i64,
    time_zone: String,
    starts_local: String,
    ends_local: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordAttendanceInput {
    company_id: i64,
    session_id: i64,
    employee_id: i64,
    status: String,
    reason: String,
    import_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GeneratePassportInput {
    company_id: i64,
    audience: String,
    employee_id: i64,
}

fn attendance_status(value: &str) -> bilibi_agent_api::Result<AttendanceStatus> {
    match value {
        "confirmed" => Ok(AttendanceStatus::Confirmed),
        "absent" => Ok(AttendanceStatus::Absent),
        _ => Err(refusal(TrainingError::InvalidRecord)),
    }
}

fn passport_audience(value: &str) -> bilibi_agent_api::Result<PassportAudience> {
    match value {
        "self" => Ok(PassportAudience::SelfService),
        "team" => Ok(PassportAudience::Team),
        _ => Err(Error::Invalid.into()),
    }
}

struct CatalogWrite {
    action: &'static str,
    capability: &'static str,
}

impl WriteHandler for CatalogWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = match self.action {
                "create_course" => {
                    let input: CreateCourseInput = parse(value)?;
                    crate::catalog::validate_course(&NewCourse {
                        code: input.code,
                        name: input.name,
                        description: input.description,
                    })
                    .map_err(refusal)?;
                    input.company_id
                }
                "update_course" => {
                    let input: UpdateCourseInput = parse(value)?;
                    if input.name.is_none() && input.description.is_none() {
                        return Err(Error::Invalid.into());
                    }
                    input.company_id
                }
                "set_course_active" => parse::<SetCourseActiveInput>(value)?.company_id,
                "create_event" => {
                    let input: CreateEventInput = parse(value)?;
                    crate::catalog::validate_event(&NewEvent {
                        course_id: input.course_id,
                        name: input.name,
                        capacity: input.capacity,
                    })
                    .map_err(refusal)?;
                    input.company_id
                }
                "create_session" => {
                    let input: CreateSessionInput = parse(value)?;
                    crate::catalog::validate_session(&NewSession {
                        event_id: input.event_id,
                        name: input.name,
                        capacity: input.capacity,
                        time_zone: input.time_zone,
                        starts_local: input.starts_local,
                        ends_local: input.ends_local,
                    })
                    .map_err(refusal)?;
                    input.company_id
                }
                "record" => {
                    let input: RecordAttendanceInput = parse(value)?;
                    attendance_status(&input.status)?;
                    if input.session_id <= 0 || input.employee_id <= 0 {
                        return Err(refusal(TrainingError::InvalidRecord));
                    }
                    input.company_id
                }
                _ => return Err(Error::Invalid.into()),
            };
            allow(client, scope, company_id, self.capability).await?;
            Ok(json!({"company_id": company_id}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let training = facade()?;
            match self.action {
                "create_course" => {
                    let input: CreateCourseInput = parse(value)?;
                    let row = training
                        .create_course_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewCourse {
                                code: input.code,
                                name: input.name,
                                description: input.description,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, COURSES_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "update_course" => {
                    let input: UpdateCourseInput = parse(value)?;
                    if input.name.is_none() && input.description.is_none() {
                        return Err(Error::Invalid.into());
                    }
                    let row = training
                        .update_course_in(
                            tx,
                            scope,
                            input.company_id,
                            input.course_id,
                            &CourseUpdate {
                                name: input.name,
                                description: input.description,
                                active: None,
                            },
                            input.expected_version.as_deref(),
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, COURSES_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "set_course_active" => {
                    let input: SetCourseActiveInput = parse(value)?;
                    let row = training
                        .update_course_in(
                            tx,
                            scope,
                            input.company_id,
                            input.course_id,
                            &CourseUpdate {
                                active: Some(input.active),
                                ..CourseUpdate::default()
                            },
                            None,
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "active": row.active, "outcome": "saved"});
                    visible(tx, scope, input.company_id, COURSES_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "create_event" => {
                    let input: CreateEventInput = parse(value)?;
                    let row = training
                        .create_event_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewEvent {
                                course_id: input.course_id,
                                name: input.name,
                                capacity: input.capacity,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, SESSIONS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "create_session" => {
                    let input: CreateSessionInput = parse(value)?;
                    let row = training
                        .create_session_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewSession {
                                event_id: input.event_id,
                                name: input.name,
                                capacity: input.capacity,
                                time_zone: input.time_zone,
                                starts_local: input.starts_local,
                                ends_local: input.ends_local,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "outcome": "saved"});
                    visible(tx, scope, input.company_id, SESSIONS_VIEW, row, receipt)
                        .await
                        .map(Into::into)
                }
                "record" => {
                    let input: RecordAttendanceInput = parse(value)?;
                    let status = attendance_status(&input.status)?;
                    let (row, changed) = training
                        .record_in(
                            tx,
                            scope,
                            input.company_id,
                            &NewAttendance {
                                session_id: input.session_id,
                                employee_id: input.employee_id,
                                status,
                                reason: input.reason,
                                import_key: input.import_key,
                            },
                        )
                        .await
                        .map_err(refusal)?;
                    let receipt = json!({"id": row.id, "changed": changed});
                    let mut out =
                        visible(tx, scope, input.company_id, RECORDS_VIEW, row, receipt).await?;
                    out["changed"] = json!(changed);
                    Ok(out.into())
                }
                _ => Err(Error::Invalid.into()),
            }
        })
    }
}

struct PassportWrite;
impl WriteHandler for PassportWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn audit_as_operation(&self) -> bool {
        true
    }
    fn requires_single_owner_plan(&self) -> bool {
        true
    }
    fn prepares(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input: GeneratePassportInput = parse(value)?;
            let audience = passport_audience(&input.audience)?;
            facade()?
                .preview_passport(client, scope, input.company_id, audience, input.employee_id)
                .await
                .map_err(refusal)?;
            Ok(json!({
                "company_id": input.company_id,
                "audience": audience.as_str(),
                "employee_id": input.employee_id,
            })
            .into())
        })
    }
    fn prepare<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        value: &'a Value,
        _authority: &'a dyn PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let input: GeneratePassportInput = parse(value)?;
            let audience = passport_audience(&input.audience)?;
            let meta = facade()?
                .generate_passport(db, scope, input.company_id, audience, input.employee_id)
                .await
                .map_err(refusal)?;
            Ok(Some(json!({
                "artifact_id": meta.id,
                "subject": meta.reference.subject,
                "kind": meta.reference.kind,
                "content_type": meta.content_type,
                "bytes": meta.byte_size,
            })))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, scope, value, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input: GeneratePassportInput = parse(value)?;
            let audience = passport_audience(&input.audience)?;
            let staged = prepared.ok_or(bilibi_agent_api::Error::ChannelNotAllowed)?;
            facade()?
                .prove_passport_in(tx, scope, input.company_id, audience, input.employee_id)
                .await
                .map_err(refusal)?;
            let mut out = match staged.clone() {
                Value::Object(map) => map,
                _ => return Err(Error::Internal.into()),
            };
            out.insert("changed".into(), json!(false));
            Ok(Value::Object(out).into())
        })
    }
}

const PASSPORT_CHANNELS: Channels = Channels::Only {
    channels: &[Channel::Web, Channel::Api, Channel::Mcp],
    reason:
        "Generating a training passport PDF reserves an Artifact outside the write transaction.",
};

fn create_course_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":200},
        "name":{"type":"string","maxLength":200},
        "description":{"type":"string","maxLength":4000,"nullable":true}
    }})
}
fn update_course_schema() -> Value {
    json!({"type":"object","required":["company_id","course_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "course_id":{"type":"integer","minimum":1,"description":"From people.training.course.list."},
        "name":{"type":"string","maxLength":200,"nullable":true},
        "description":{"type":"string","maxLength":4000,"nullable":true},
        "expected_version":{"type":"string","maxLength":16384,"nullable":true,"description":"From people.training.course.list, to refuse the change if someone else edited the course since."}
    }})
}
fn set_active_schema() -> Value {
    json!({"type":"object","required":["company_id","course_id","active"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "course_id":{"type":"integer","minimum":1,"description":"From people.training.course.list."},
        "active":{"type":"boolean"}
    }})
}
fn create_event_schema() -> Value {
    json!({"type":"object","required":["company_id","course_id","name","capacity"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "course_id":{"type":"integer","minimum":1,"description":"From people.training.course.list."},
        "name":{"type":"string","maxLength":200},
        "capacity":{"type":"integer","minimum":1}
    }})
}
fn create_session_schema() -> Value {
    json!({"type":"object","required":["company_id","event_id","name","capacity","time_zone","starts_local","ends_local"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "event_id":{"type":"integer","minimum":1,"description":"From people.training.session.list."},
        "name":{"type":"string","maxLength":200},
        "capacity":{"type":"integer","minimum":1},
        "time_zone":{"type":"string","maxLength":120},
        "starts_local":{"type":"string","maxLength":40},
        "ends_local":{"type":"string","maxLength":40}
    }})
}
fn record_schema() -> Value {
    json!({"type":"object","required":["company_id","session_id","employee_id","status","reason","import_key"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "session_id":{"type":"integer","minimum":1,"description":"From people.training.attendance.list."},
        "employee_id":{"type":"integer","minimum":1,"description":"From people.training.attendance.list with session_id."},
        "status":{"type":"string","enum":["confirmed","absent"]},
        "reason":{"type":"string","maxLength":2000},
        "import_key":{"type":"string","maxLength":160}
    }})
}
fn passport_schema() -> Value {
    json!({"type":"object","required":["company_id","audience","employee_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "audience":{"type":"string","enum":["self","team"]},
        "employee_id":{"type":"integer","minimum":1,"description":"From people.training.my.get, or people.training.team_passport.list."}
    }})
}

macro_rules! catalog_op {
    ($key:literal, $title:literal, $action:literal, $cap:expr, $schema:ident) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["training"],
            capability: $cap,
            input: $schema,
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&CatalogWrite {
                action: $action,
                capability: $cap,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "people/training.catalog_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
        operations: &[
            crate::agent_reads::catalog::COURSES,
            crate::agent_reads::catalog::SESSIONS,
            crate::agent_reads::catalog::ATTENDANCE,
            crate::agent_reads::catalog::TEAM,
            catalog_op!("people.training.course.create", "Create a training course", "create_course", COURSES_MANAGE, create_course_schema),
            catalog_op!("people.training.course.update", "Update a training course", "update_course", COURSES_MANAGE, update_course_schema),
            catalog_op!("people.training.course.set_active", "Activate or deactivate a training course", "set_course_active", COURSES_MANAGE, set_active_schema),
            catalog_op!("people.training.event.create", "Create a training event", "create_event", SESSIONS_MANAGE, create_event_schema),
            catalog_op!("people.training.session.create", "Create a training session", "create_session", SESSIONS_MANAGE, create_session_schema),
            catalog_op!("people.training.attendance.record", "Record session attendance", "record", RECORDS_MANAGE, record_schema),
            Operation {
                key: "people.training.passport.generate",
                title: "Generate a training passport PDF",
                summary: "Generate a training passport PDF for yourself or a direct report.",
                keywords: &["training", "passport", "pdf"],
                capability: PASSPORT_GENERATE,
                input: passport_schema,
                output: || json!({"type": "object"}),
                handler: Handler::SafeWrite(&PassportWrite),
                channels: PASSPORT_CHANNELS,
                step_up: &[],
            },
        ],
        guides: &[],
    })
}
