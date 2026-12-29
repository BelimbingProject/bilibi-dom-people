//! Reviewed adapter for Bilimbi Leave.record_entry/4 (no Bilimbi page).
use crate::{Leave, LeaveError, NewEntry, MODULE, POLICIES_MANAGE};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static FACADE: OnceLock<Arc<Leave>> = OnceLock::new();
pub(super) fn bind(facade: Arc<Leave>) -> bilibi_module_registry::Result<()> {
    FACADE.set(facade).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate Leave operation binding".into())
    })
}
pub(crate) fn facade() -> bilibi_agent_api::Result<&'static Leave> {
    FACADE.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    company_id: i64,
    employee_id: i64,
    leave_type_id: i64,
    entry_type: String,
    quantity: String,
    occurred_on: String,
    source: String,
    entry_key: String,
    note: Option<String>,
}
fn parse(input: &Value) -> bilibi_agent_api::Result<(i64, i64, NewEntry)> {
    let input: Input = serde_json::from_value(input.clone()).map_err(|_| Error::Invalid)?;
    let quantity = rust_decimal::Decimal::from_str_exact(&input.quantity)
        .map_err(|_| refusal(LeaveError::InvalidEntry))?;
    let occurred_on = input
        .occurred_on
        .parse()
        .map_err(|_| refusal(LeaveError::InvalidEntry))?;
    Ok((
        input.company_id,
        input.employee_id,
        NewEntry {
            leave_type_id: input.leave_type_id,
            entry_type: input.entry_type,
            quantity,
            occurred_on,
            source: input.source,
            entry_key: input.entry_key,
            note: input.note,
        },
    ))
}
pub(crate) fn refusal(error: LeaveError) -> bilibi_agent_api::Error {
    match error {
        LeaveError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        LeaveError::NotFound => bilibi_agent_api::Error::NotFound,
        LeaveError::Failed(error) => error.into(),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "entry".into(),
            vec![other.to_string()],
        )])),
    }
}
struct Record;
impl WriteHandler for Record {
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
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, employee, entry) = parse(input)?;
            Ok(facade()?
                .review_entry(client, scope, company, employee, &entry)
                .await
                .map_err(refusal)?
                .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, employee, entry) = parse(input)?;
            let entry = facade()?
                .record_entry_in(tx, scope, company, employee, &entry)
                .await
                .map_err(refusal)?;
            Ok(json!(entry.entry).into())
        })
    }
}
fn input_schema() -> Value {
    let id = json!({"type":"integer","minimum":1});
    json!({"type":"object","required":["company_id","employee_id","leave_type_id","entry_type","quantity","occurred_on","source","entry_key"],"properties":{
        "company_id":id,"employee_id":id,"leave_type_id":id,
        "entry_type":{"type":"string","enum":["opening","adjustment"]},
        "quantity":{"type":"string","maxLength":32,"description":"Exact non-zero decimal from -9999.99 to 9999.99, at most two decimal places, in the leave type's unit."},
        "occurred_on":{"type":"string","format":"date"},
        "source":{"type":"string","maxLength":32,"description":"1 to 32 UTF-8 bytes. policy, request and carry_forward are reserved."},
        "entry_key":{"type":"string","maxLength":160,"description":"1 to 160 UTF-8 bytes, unique within the company and source; reuse only for an identical retry."},
        "note":{"type":"string","maxLength":500}
    }})
}
inventory::submit! { Contribution::new(DEFINITIONS, "people/leave.agent", Provenance {module:MODULE,source:file!(),line:line!()}, &Definitions {
    operations:&[Operation {
        key:"people.leave.entry.record", title:"Record a leave balance entry",
        summary:"Record an opening balance or adjustment, or return an identical entry already recorded under the same source and key.",
        keywords:&["leave","balance","opening","adjustment","entry"], capability:POLICIES_MANAGE,
        input:input_schema, output:||json!({"type":"object","description":"LedgerEntry: id, employee_id, leave_type_id, leave_year, entry_type, exact quantity string, unit, nullable policy_version, occurred_on date, source, entry_key and nullable note."}),
        handler:Handler::SafeWrite(&Record), channels:Channels::Every, step_up:&[],
    }],
    guides:&[Guide {
        key:"people.leave.entry", title:"Opening balances and adjustments",
        summary:"Review and record a leave balance change with a key that makes retries safe.",
        keywords:&["leave","opening","adjustment","balance","retry"], capability:POLICIES_MANAGE,
        body:include_str!("../entry-guide.md"),
    }],
}) }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestInput {
    employee_id: Option<i64>,
    company_id: i64,
    request_id: Option<i64>,
    leave_type_id: Option<i64>,
    starts_on: Option<String>,
    ends_on: Option<String>,
    day_part: Option<String>,
    hours: Option<String>,
    reason: Option<String>,
    request_key: Option<String>,
}
impl RequestInput {
    fn subject(&self, action: &str) -> bilibi_agent_api::Result<Option<i64>> {
        match (action, self.employee_id) {
            ("book_for", Some(id)) if id > 0 => Ok(Some(id)),
            ("book_for", _) | (_, Some(_)) => Err(Error::Invalid.into()),
            _ => Ok(None),
        }
    }

    fn new_request(&self) -> bilibi_agent_api::Result<crate::NewRequest> {
        crate::requests::normalize(&crate::NewRequest {
            leave_type_id: self.leave_type_id.ok_or(Error::Invalid)?,
            starts_on: self
                .starts_on
                .as_deref()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?,
            ends_on: self
                .ends_on
                .as_deref()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?,
            day_part: self.day_part.clone().unwrap_or_else(|| "full".into()),
            hours: self
                .hours
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::parse)
                .transpose()
                .map_err(|_| Error::Invalid)?,
            reason: self.reason.clone(),
            request_key: self.request_key.clone().ok_or(Error::Invalid)?,
        })
        .map_err(refusal)
    }
}
struct RequestWrite(&'static str);
impl WriteHandler for RequestWrite {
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
            let input: RequestInput =
                serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
            let employee = input.subject(self.0)?;
            bilibi_people_workforce::authorization::authorize_company_proof(
                client,
                scope,
                input.company_id,
                if employee.is_some() {
                    crate::REQUESTS_APPROVE
                } else {
                    crate::SELF_VIEW
                },
            )
            .await
            .map_err(LeaveError::from)
            .map_err(refusal)?;
            let leave = facade()?;
            let connection = client.sql_client().await?;
            let tx = client.transaction().ok_or(Error::Internal)?;
            let requires_approval = leave
                .approval_policy_on(tx, scope, input.company_id)
                .await
                .map_err(refusal)?
                != 0;
            let record = if matches!(self.0, "submit" | "book_for") {
                let request = input.new_request()?;
                let subject = if let Some(id) = employee {
                    leave
                        .check_team_employee(tx, scope, input.company_id, id)
                        .await
                        .map_err(refusal)?;
                    let person = leave
                        .current_employee(tx, scope, input.company_id, id)
                        .await
                        .map_err(refusal)?;
                    Some(format!(
                        "{} ({})",
                        person.display_name, person.employee_number
                    ))
                } else {
                    leave
                        .workforce
                        .authorize_self(tx, scope, input.company_id, crate::SELF_VIEW)
                        .await
                        .map_err(LeaveError::from)
                        .map_err(refusal)?;
                    None
                };
                let company = leave
                    .current_company(tx, scope, input.company_id)
                    .await
                    .map_err(refusal)?;
                let rules = leave
                    .read_rules(tx, scope, &company)
                    .await
                    .map_err(refusal)?;
                json!({
                    "employee":subject,
                    "leave_year": rules.leave_year(request.starts_on),
                    "leave_type_id": request.leave_type_id,
                    "starts_on": request.starts_on.to_string(),
                    "ends_on": request.ends_on.to_string(),
                    "requires_approval": employee.is_none() && requires_approval,
                })
            } else {
                let row = leave
                    .request_on(
                        connection,
                        scope,
                        input.company_id,
                        input.request_id.ok_or(Error::Invalid)?,
                    )
                    .await
                    .map_err(refusal)?;
                if self.0 == "send" {
                    if row.request.status != "pending" {
                        return Err(refusal(LeaveError::NotPending));
                    }
                    if !row.request.approval_pending && !requires_approval {
                        return Err(refusal(LeaveError::LegacyReviewRequired));
                    }
                }
                json!(row)
            };
            Ok(json!({"company_id":input.company_id,"record":record,"input":value}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        value: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input: RequestInput =
                serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)?;
            let leave = facade()?;
            let employee = input.subject(self.0)?;
            if matches!(self.0, "submit" | "book_for") {
                let submitted = leave
                    .submit_request_in(tx, scope, input.company_id, employee, &input.new_request()?)
                    .await
                    .map_err(refusal)?;
                let mut result = json!(submitted.request);
                result["changed"] = json!(submitted.created);
                return Ok(result.into());
            }
            let request = match self.0 {
                "cancel" => {
                    leave
                        .cancel_request_in(
                            tx,
                            scope,
                            input.company_id,
                            input.request_id.ok_or(Error::Invalid)?,
                        )
                        .await
                }
                _ => {
                    leave
                        .send_legacy_request_in(
                            tx,
                            scope,
                            input.company_id,
                            input.request_id.ok_or(Error::Invalid)?,
                        )
                        .await
                }
            }
            .map_err(refusal)?;
            Ok(json!(request).into())
        })
    }
}
fn request_schema(action: &str) -> Value {
    let submit = matches!(action, "submit" | "book_for");
    let mut schema = json!({"type":"object","required":if submit{vec!["company_id","leave_type_id","starts_on","ends_on","request_key"]}else{vec!["company_id","request_id"]},"properties":{
        "company_id":{"type":"integer","minimum":1},"request_id":{"type":"integer","minimum":1,"description":"From people.leave.my.get."},"leave_type_id":{"type":"integer","minimum":1,"description":"leave_type.id of an active type in people.leave.my.get."},
        "starts_on":{"type":"string","format":"date"},"ends_on":{"type":"string","format":"date"},"day_part":{"type":"string","enum":["full","am","pm","hours"]},"hours":{"type":"string"},"reason":{"type":"string","maxLength":500},"request_key":{"type":"string","maxLength":160,"description":"Any new text for this request; repeat it only to retry the same one."}
    }});
    if action == "book_for" {
        schema["properties"]["employee_id"] = json!({"type":"integer","minimum":1,"description":"Working employee on your team, other than yourself."});
        schema["required"] = json!([
            "company_id",
            "employee_id",
            "leave_type_id",
            "starts_on",
            "ends_on",
            "request_key"
        ]);
    }
    schema
}
macro_rules! request_operation { ($key:literal,$title:literal,$action:literal,$cap:ident $(, say: [$($say:literal),+])?) => {
    Operation{key:$key,title:$title,summary:$title,keywords:&["leave","request" $(, $($say),+)?],capability:crate::$cap,input:||request_schema($action),output:||json!({"type":"object"}),handler:Handler::SafeWrite(&RequestWrite($action)),channels:Channels::Every,step_up:&[]}
}; }
inventory::submit! { Contribution::new(DEFINITIONS,"people/leave.request_operations",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions {operations:&[
    crate::agent_reads::MY,
    request_operation!("people.leave.request.submit","Book or submit a leave request","submit",SELF_VIEW, say: ["apply for leave", "book leave", "take a day off", "book a holiday or sick leave"]),
    request_operation!("people.leave.request.book_for","Book leave for a team member","book_for",REQUESTS_APPROVE),
    request_operation!("people.leave.request.cancel","Cancel a leave request","cancel",SELF_VIEW),
    request_operation!("people.leave.request.send","Send a pre-upgrade leave request for approval","send",SELF_VIEW),
],guides:&[]}) }
pub(super) fn page_error(error: bilibi_agent_api::Error) -> LeaveError {
    match error {
        bilibi_agent_api::Error::Forbidden => LeaveError::Unauthorized,
        bilibi_agent_api::Error::NotFound => LeaveError::NotFound,
        bilibi_agent_api::Error::InvalidInput(fields) => {
            for candidate in [
                LeaveError::SelfApproval,
                LeaveError::NotPending,
                LeaveError::NotCancellable,
                LeaveError::LegacyReviewRequired,
                LeaveError::NoteRequired,
                LeaveError::YearClosed,
                LeaveError::CompanyArchived,
                LeaveError::NotLinked,
                LeaveError::EmployeeUnavailable,
                LeaveError::LeaveTypeUnavailable,
                LeaveError::InsufficientBalance,
                LeaveError::OverlappingRequest,
                LeaveError::NoWorkingDays,
                LeaveError::SpansLeaveYears,
                LeaveError::TooFarBack,
                LeaveError::RequestKeyConflict,
            ] {
                if fields
                    .values()
                    .flatten()
                    .any(|s| *s == candidate.to_string())
                {
                    return candidate;
                }
            }
            LeaveError::InvalidRequest
        }
        _ => LeaveError::InvalidRequest,
    }
}
