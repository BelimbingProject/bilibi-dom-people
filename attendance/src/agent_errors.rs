//! Map an Agent API refusal back to the attendance error the pages already flash.
use crate::AttendanceError;
use bilibi_database::Error;
use bilibi_people_workforce::{FieldError, Freshness, NotCurrent};
use std::collections::BTreeMap;

pub(crate) fn page_error(error: bilibi_agent_api::Error) -> AttendanceError {
    match error {
        bilibi_agent_api::Error::Forbidden => AttendanceError::Unauthorized,
        bilibi_agent_api::Error::NotFound => AttendanceError::NotFound,
        bilibi_agent_api::Error::Backend(Error::Conflict) => AttendanceError::CompanyArchived,
        bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized) => {
            AttendanceError::Unauthorized
        }
        bilibi_agent_api::Error::Backend(error) => AttendanceError::Failed(error),
        bilibi_agent_api::Error::InvalidInput(fields) => from_fields(fields),
        _ => AttendanceError::Failed(Error::Internal),
    }
}

fn from_fields(fields: BTreeMap<String, Vec<String>>) -> AttendanceError {
    for candidate in [
        AttendanceError::CompanyArchived,
        AttendanceError::DuplicateRequest,
        AttendanceError::EmployeeUnavailable,
        AttendanceError::EventKeyConflict,
        AttendanceError::FutureTime,
        AttendanceError::InvalidDecision,
        AttendanceError::InvalidEndDate,
        AttendanceError::InvalidEvent,
        AttendanceError::UnmatchedBreak,
        AttendanceError::InvalidPeriod,
        AttendanceError::InvalidRules,
        AttendanceError::InvalidStatus,
        AttendanceError::InvalidTime,
        AttendanceError::RepeatedTime,
        AttendanceError::SkippedTime,
        AttendanceError::LocationRequired,
        AttendanceError::NotFound,
        AttendanceError::NotLinked,
        AttendanceError::NotPending,
        AttendanceError::NoteRequired,
        AttendanceError::NoteTooLong,
        AttendanceError::NotEmployed,
        AttendanceError::OwnPunches,
        AttendanceError::PunchChanged,
        AttendanceError::PunchOutsideDay,
        AttendanceError::PunchRecorded,
        AttendanceError::OutsideClockingLocation,
        AttendanceError::OutsideWindow,
        AttendanceError::RequestKeyConflict,
        AttendanceError::SelfApproval,
        AttendanceError::SelfClockUnavailable,
        AttendanceError::ShiftUnavailable,
    ] {
        if fields
            .values()
            .flatten()
            .any(|message| *message == candidate.to_string())
        {
            return candidate;
        }
    }
    if fields
        .values()
        .flatten()
        .any(|message| message == "The workforce is unavailable")
    {
        return AttendanceError::Unavailable(NotCurrent(Freshness::Unavailable(String::new())));
    }
    AttendanceError::Invalid(
        fields
            .into_iter()
            .flat_map(|(field, messages)| {
                messages
                    .into_iter()
                    .map(move |message| FieldError::new(field_name(&field), message))
            })
            .collect(),
    )
}

fn field_name(key: &str) -> &'static str {
    match key {
        "company_id" => "company_id",
        "employee_id" => "employee_id",
        "event_key" => "event_key",
        "event_type" => "event_type",
        "from" => "from",
        "kind" => "kind",
        "latitude" => "latitude",
        "local_at" => "local_at",
        "longitude" => "longitude",
        "note" => "note",
        "on_date" => "on_date",
        "reason" => "reason",
        "request_key" => "request_key",
        "shift_template_id" => "shift_template_id",
        "to" => "to",
        _ => "attendance",
    }
}
