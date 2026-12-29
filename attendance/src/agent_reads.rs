//! What the Attendance pages show, as AI Connect reads.
use crate::{
    agent_operations::attendance, settings_agent::refusal, AttendanceError, ShiftTemplate,
    ADJUSTMENTS_APPROVE, ALLOWANCES_MANAGE, MODULE, ROSTER_MANAGE, RULES_MANAGE, SELF_ROSTER_DAYS,
    SELF_VIEW, STATUSES,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use serde_json::{json, Value};
use std::collections::BTreeMap;

static MY_READ: PageRead = PageRead::new(MODULE, my);
static WAITING_READ: PageRead =
    PageRead::opened_by(MODULE, "people.attendance.adjustment.decide", waiting);
static ROSTER_READ: PageRead = PageRead::opened_by(MODULE, "people.attendance.roster.plan", roster);
static SETTINGS_READ: PageRead =
    PageRead::opened_by(MODULE, "people.attendance.rules.replace", settings);
static ALLOWANCES_READ: PageRead =
    PageRead::opened_by(MODULE, "people.attendance.allowance.create", allowances);

pub(super) const MY: Operation = Operation {
    key: "people.attendance.my.get",
    title: "My attendance: days, coming shifts and requests",
    summary: "Your attendance days, published shifts for 14 days, missed-punch history, approval mode and clocking rules.",
    keywords: &["attendance", "my", "clock", "shift", "roster", "hours", "worked", "missed punch", "schedule"],
    capability: SELF_VIEW,
    input: || page::input(json!({})),
    output: || page::returns("company_id, requires_approval, rules {timezone, self_clock_enabled, max_shift_hours, location_required, adjustment_window_days}, today, days [{on_date, status, first_in_at, last_out_at, worked_minutes, missing_break (break_in or break_out when missing)}] newest first, shifts [{on_date, kind, timezone, shift_code, shift_name, starts_at, ends_at, break_minutes}], requests [{id, event_type, proposed_at, on_date, reason, status, decided_by_name, decision_note, approval_request, approval_pending, next}] and approvers (names of people who can approve missed punches when approval is on). people.attendance.adjustment.submit records a missed punch directly when requires_approval is false, or submits to Workflow when true."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const WAITING: Operation = Operation {
    key: "people.attendance.adjustment.list",
    title: "Missed-punch requests waiting for approval",
    summary: "Pending missed-punch requests across companies you approve for, oldest proposed time first.",
    keywords: &["attendance", "adjustment", "missed punch", "pending", "waiting", "approval", "approve", "team"],
    capability: ADJUSTMENTS_APPROVE,
    input: || page::paged_input(json!({
        "employee_id": page::id("Only this employee."),
        "from": page::date("Only punches on or after this day."),
        "to": page::date("Only punches on or before this day."),
        "query": page::query("Part of an employee's name or number, or of the reason."),
    })),
    output: || page::returns_rows("Requests: {id, company_id, company, employee_id, employee_name, event_type, proposed_at, on_date, timezone, reason, status, approval_request, approval_pending, approval, next}. next offers people.attendance.adjustment.decide with approval {request, version, stage, seat, action} when the caller holds an open Workflow seat, or people.attendance.adjustment.decide_legacy for a pending punch with no Workflow round. Oldest proposed_at first across companies."),
    handler: Handler::Read(&WAITING_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const ROSTER: Operation = Operation {
    key: "people.attendance.roster.get",
    title: "Shift roster",
    summary: "Who works which shift on which day, what is planned but not published, and the shift templates to plan with.",
    keywords: &["attendance", "roster", "shift", "schedule", "who is working", "publish", "plan", "week"],
    capability: ROSTER_MANAGE,
    input: || page::input(json!({
        "from": page::date("First day; today when left out."),
        "days": {"type": "integer", "minimum": 1, "maximum": crate::MAX_ROSTER_DAYS, "description": "7 when left out."},
        "query": page::query("Part of an employee's name or number."),
    })),
    output: || page::returns("company_id, from, to, pending (unpublished changes for employees you can schedule in these days, for people.attendance.roster.publish), truncated (true when more than 200 employees match: narrow with query), shift_templates [{id, code, name, starts_at, ends_at, break_minutes, break_window, status}] and employees [{employee_id, name, number, days: [{on_date, kind, shift_template_id, shift, published_kind, published_shift, published_starts_at, published_ends_at, published_break_minutes, published_timezone, pending}]}]. A day missing from days has no plan."),
    handler: Handler::Read(&ROSTER_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const SETTINGS: Operation = Operation {
    key: "people.attendance.settings.get",
    title: "Attendance rules, shift templates and clocking locations",
    summary: "A company's attendance rules, shift templates and approved clocking locations. Read it before changing any of them.",
    keywords: &["attendance", "settings", "rules", "shift", "template", "location", "geofence", "timezone"],
    capability: RULES_MANAGE,
    input: || page::input(json!({"status": page::one_of(&STATUSES)})),
    output: || page::returns("company_id, rules {timezone, self_clock_enabled, max_shift_hours, location_required, adjustment_window_days}, shift_templates [{id, code, name, starts_at, ends_at, break_minutes, break_window, status}] and clocking_locations [{id, code, name, latitude, longitude, radius_meters, status}]."),
    handler: Handler::Read(&SETTINGS_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const ALLOWANCES: Operation = Operation {
    key: "people.attendance.allowance.list",
    title: "Attendance allowance rules",
    summary: "Every version of a company's attendance allowance rules, with value, currency and effective dates.",
    keywords: &["attendance", "allowance", "rule", "rate", "shift allowance"],
    capability: ALLOWANCES_MANAGE,
    input: || page::paged_input(json!({
        "status": page::one_of(&STATUSES),
        "currency": page::query("Only this three-letter currency."),
        "from": page::date("Only rules in force on or after this day."),
        "to": page::date("Only rules in force on or before this day."),
        "query": page::query("Part of a rule's code or name."),
    })),
    output: || page::returns_rows("Rules: {id, company_id, company, code, name, unit, value, currency, effective_from, effective_until, status}. An active rule can be ended or retired by its id."),
    handler: Handler::Read(&ALLOWANCES_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let attendance = attendance()?;
        let company = attendance
            .workforce
            .own_company(db, scope, input, SELF_VIEW)
            .await?;
        let id = company.id();
        let (rules, today, days, shifts, requests, requires_approval, approvers) = {
            let days = attendance.self_days(db, scope, id).await.map_err(refusal)?;
            let rules = attendance.rules(db, scope, id).await.map_err(refusal)?;
            let zone = TimeZone::get(&rules.timezone)
                .map_err(|_| refusal(AttendanceError::InvalidTime))?;
            let today = Timestamp::now().to_zoned(zone).date();
            let shifts = attendance
                .self_roster(db, scope, id, today, SELF_ROSTER_DAYS)
                .await
                .map_err(refusal)?;
            let requests = attendance
                .self_adjustments(db, scope, id)
                .await
                .map_err(refusal)?;
            let requires_approval = attendance
                .requires_approval(db, scope, id)
                .await
                .map_err(refusal)?;
            let approvers = if requires_approval {
                let client = db.get().await.map_err(bilibi_database::Error::from)?;
                let me = attendance
                    .workforce
                    .self_employee(&**client, scope, id)
                    .await
                    .map_err(|e| refusal(e.into()))?;
                attendance
                    .workforce
                    .approvers(
                        &**client,
                        scope,
                        id,
                        ADJUSTMENTS_APPROVE,
                        Some(scope.user()),
                        Some(me.employee_id),
                    )
                    .await
                    .map_err(|e| refusal(e.into()))?
            } else {
                vec![]
            };
            (
                rules,
                today,
                days,
                shifts,
                requests,
                requires_approval,
                approvers,
            )
        };
        let shifts: Vec<_> = shifts
            .iter()
            .map(|shift| {
                json!({
                    "on_date": shift.on_date,
                    "kind": shift.kind,
                    "timezone": shift.timezone,
                    "shift_code": shift.shift_code,
                    "shift_name": shift.shift_name,
                    "starts_at": shift.start_minute.map(crate::shifts::clock),
                    "ends_at": shift.end_minute.map(crate::shifts::clock),
                    "break_minutes": shift.break_minutes,
                })
            })
            .collect();
        let mut rows = page::rows(&requests);
        for (row, req) in rows.iter_mut().zip(&requests) {
            let can_cancel = req.status == "pending"
                && (!req.approval_pending || req.requested_by_user_id == scope.user());
            row["next"] = if can_cancel {
                json!(["people.attendance.adjustment.cancel"])
            } else {
                json!([])
            };
        }
        page::without(&mut rows, &REQUEST_STAMPS);
        let mut body = json!({
            "requires_approval": requires_approval,
            "rules": rules,
            "today": today.to_string(),
            "days": days,
            "shifts": shifts,
            "requests": rows,
        });
        if requires_approval {
            body["approvers"] = json!(approvers);
        }
        Ok(company.head(body))
    })
}
/// Stored with a request, shown on no page.
const REQUEST_STAMPS: [&str; 5] = [
    "request_key",
    "requested_by_user_id",
    "decided_by_user_id",
    "applied_clock_event_id",
    "approval_round",
];

fn waiting<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let attendance = attendance()?;
        let mut all = Vec::new();
        for company in page::companies(db, scope, input, ADJUSTMENTS_APPROVE).await? {
            let requests = attendance
                .pending_adjustments(db, scope, company.id)
                .await
                .map_err(refusal)?;
            if requests.is_empty() {
                continue;
            }
            let own = {
                let client = db.get().await.map_err(bilibi_database::Error::from)?;
                attendance
                    .workforce
                    .linked_employee(&**client, scope, company.id)
                    .await
                    .map_err(|error| refusal(error.into()))?
            };
            let mut rows = Vec::with_capacity(requests.len());
            for pending in &requests {
                let request = &pending.request;
                let mine = request.requested_by_user_id == scope.user()
                    || own == Some(request.employee_id);
                let mut row = json!(request);
                row["employee_name"] = json!(pending.employee_name);
                let mut next = json!([]);
                row["approval"] = Value::Null;
                if !mine && !request.approval_pending && request.approval_request.is_none() {
                    next = json!(["people.attendance.adjustment.decide_legacy"]);
                } else if !mine && request.approval_pending {
                    if let Some(wf_id) = request.approval_request {
                        if let Ok(detail) =
                            attendance.workflow.approval_detail(db, scope, wf_id).await
                        {
                            if let Some(seat) = detail.seats.first().cloned() {
                                let stage = detail
                                    .request
                                    .stages
                                    .get(detail.request.stage_index)
                                    .map_or("", |s| s.key.as_str());
                                row["approval"] = json!({
                                    "request": detail.request.id,
                                    "version": detail.request.version,
                                    "subject_version": detail.subject_version,
                                    "routing_version": detail.request.routing_version,
                                    "stage": stage,
                                    "seat": seat,
                                    "seats": detail.seats,
                                    "reason_required": detail.approval_reason_required,
                                });
                                next = json!(["people.attendance.adjustment.decide"]);
                            }
                        }
                    }
                }
                row["next"] = next;
                rows.push(row);
            }
            page::of_company(&mut rows, &company);
            all.extend(rows);
        }
        page::without(&mut all, &REQUEST_STAMPS);
        page::without(
            &mut all,
            &["decided_at", "decided_by_name", "decision_note"],
        );
        page::keep(&mut all, input, &["employee_id"]);
        page::during(&mut all, input, "on_date", "on_date");
        page::search(&mut all, input, &["employee_name", "reason"]);
        all.sort_by_key(|row| {
            (
                row["proposed_at"].as_str().map(str::to_owned),
                row["id"].as_i64(),
            )
        });
        Ok(page::paged(all, input))
    })
}

fn templates(templates: &[ShiftTemplate]) -> Vec<Value> {
    templates
        .iter()
        .map(|shift| {
            json!({
                "id": shift.id,
                "code": shift.code,
                "name": shift.name,
                "starts_at": shift.starts_at(),
                "ends_at": shift.ends_at(),
                "break_minutes": shift.break_minutes,
                "break_window": shift.break_window(),
                "status": shift.status,
            })
        })
        .collect()
}

fn roster<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let attendance = attendance()?;
        let company = PageCompany::of(db, scope, input, ROSTER_MANAGE).await?;
        let id = company.id();
        let asked: Option<Date> = match input["from"].as_str() {
            Some(day) => Some(
                day.parse()
                    .map_err(|_| bilibi_agent_api::invalid("from", "Enter a valid date."))?,
            ),
            None => None,
        };
        let days = input["days"]
            .as_i64()
            .and_then(|days| i32::try_from(days).ok())
            .unwrap_or(7);
        let read = async {
            let from = match asked {
                Some(from) => from,
                None => {
                    let rules = attendance.rules(db, scope, id).await?;
                    let zone = TimeZone::get(&rules.timezone).unwrap_or(TimeZone::UTC);
                    Timestamp::now().to_zoned(zone).date()
                }
            };
            attendance
                .roster(db, scope, id, from, days, input["query"].as_str())
                .await
        };
        let roster = read.await.map_err(refusal)?;
        let codes: BTreeMap<_, _> = roster
            .templates
            .iter()
            .map(|shift| (shift.id, shift.code.as_str()))
            .collect();
        let code = |id: Option<i64>| id.and_then(|id| codes.get(&id).copied());
        let employees: Vec<_> = roster
            .employees
            .iter()
            .map(|employee| {
                let days: Vec<_> = roster
                    .entries
                    .iter()
                    .filter(|entry| entry.employee_id == employee.id)
                    .map(|entry| {
                        json!({
                            "on_date": entry.on_date,
                            "kind": entry.kind,
                            "shift_template_id": entry.shift_template_id,
                            "shift": code(entry.shift_template_id),
                            "published_kind": entry.published_kind,
                            "published_shift": entry.published_shift.as_ref().map(|s| &s.code),
                            "published_starts_at": entry.published_shift.as_ref().map(ShiftTemplate::starts_at),
                            "published_ends_at": entry.published_shift.as_ref().map(ShiftTemplate::ends_at),
                            "published_break_minutes": entry.published_shift.as_ref().map(ShiftTemplate::break_length_minutes),
                            "published_timezone": entry.published_timezone,
                            "pending": entry.pending(),
                        })
                    })
                    .collect();
                json!({
                    "employee_id": employee.id,
                    "name": employee.name,
                    "number": employee.number,
                    "days": days,
                })
            })
            .collect();
        Ok(company.head(json!({
            "from": roster.dates.first(),
            "to": roster.dates.last(),
            "pending": roster.pending,
            "truncated": roster.truncated,
            "shift_templates": templates(&roster.templates),
            "employees": employees,
        })))
    })
}

fn settings<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let attendance = attendance()?;
        let company = PageCompany::of(db, scope, input, RULES_MANAGE).await?;
        let id = company.id();
        let read = async {
            Ok::<_, AttendanceError>((
                attendance.rules(db, scope, id).await?,
                attendance.list_shift_templates(db, scope, id).await?,
                attendance.list_clocking_locations(db, scope, id).await?,
            ))
        };
        let (rules, shifts, locations) = read.await.map_err(refusal)?;
        let mut shifts = templates(&shifts);
        let mut locations = page::rows(&locations);
        page::keep(&mut shifts, input, &["status"]);
        page::keep(&mut locations, input, &["status"]);
        Ok(company.head(json!({
            "rules": rules,
            "shift_templates": shifts,
            "clocking_locations": locations,
        })))
    })
}

fn allowances<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, ALLOWANCES_MANAGE).await?;
        let rules = attendance()?
            .list_allowance_rules(db, scope, company.id())
            .await
            .map_err(refusal)?;
        let mut rows = page::rows(&rules);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status", "currency"]);
        page::during(&mut rows, input, "effective_from", "effective_until");
        page::search(&mut rows, input, &["code", "name"]);
        Ok(page::paged(rows, input))
    })
}
