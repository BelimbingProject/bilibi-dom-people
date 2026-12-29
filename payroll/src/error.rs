//! Bilimbi Payroll refusal atoms, using its page sentences.
use bilibi_database::Error;
use bilibi_people_workforce::{FieldError, Freshness, WorkforceError};
#[derive(Debug, thiserror::Error)]
pub enum PayrollError {
    #[error("{0}")]
    Time(String),
    /// Time that cannot be paid until this employee's punches are corrected.
    #[error("{message}")]
    Punches {
        message: String,
        employee_id: i64,
        date: String,
    },
    #[error("{}", bilibi_ui::forbidden("change this company's payroll setup"))]
    Unauthorized,
    #[error("Not found")]
    NotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("This code or source already has a version during those dates. Choose a non-overlapping period.")]
    OverlappingVersion,
    #[error("This run is locked and cannot change.")]
    Locked,
    #[error("Enter a country identifier and uppercase three-letter currency codes.")]
    InvalidSettings,
    #[error("Choose the schedule’s country and currency in Payroll setup.")]
    ScheduleCountry,
    #[error("Choose a contribution group or pay item from Payroll setup.")]
    ScheduleChoice,
    #[error("Choose a full calendar month for monthly contributions.")]
    ScheduleMonth,
    #[error("Choose a period covered by the published contribution tables.")]
    ScheduleDate,
    #[error("Choose a different item because payroll already calculates this contribution.")]
    ScheduleConflict,
    #[error(
        "Use manual contributions because a pay item already uses a generated statutory share code."
    )]
    ReservedCode,
    #[error("Contribution rules changed. Review the run setup again.")]
    ScheduleChanged,
    #[error("Choose a classification covering the item dates, an allowed currency, and an amount with at most six decimal places.")]
    InvalidItem,
    #[error("Choose an available Leave or Claims source and an item covering the mapping dates.")]
    InvalidMapping,
    #[error("Choose an allowance rule and a pay item effective for the whole mapping period.")]
    InvalidAttendanceMapping,
    #[error("Workforce data for this company is not current, so Leave and Claims sources cannot be read. Try again once it has refreshed.")]
    NotCurrent(Freshness),
    #[error("Choose a configured country, currency and unused period.")]
    RunUnavailable,
    #[error("This currency code is not recognised. Change the payroll currencies.")]
    UnknownCurrency,
    #[error("Check required fields, date ranges and unique codes.")]
    Invalid(Vec<FieldError>),
    #[error("This run has closed for pay lines.")]
    IntakeUnavailable,
    #[error("Choose a different reference for this pay line.")]
    ReplayConflict,
    #[error("Choose a Leave or Claims source mapped to a pay item on this date.")]
    SourceNotMapped,
    #[error("Choose an attendance rule mapped to a pay item on this date.")]
    AllowanceNotMapped,
    #[error("Choose Earning for an attendance allowance.")]
    DirectionConflict,
    #[error("Lock setup before you finish this run.")]
    RunNotLocked,
    #[error("Add a contribution before finishing payroll.")]
    NoContributions,
    #[error("Choose an employee who works for this company.")]
    EmployeeNotFound,
    #[error("Review the pay amounts and approval rule again.")]
    RuleChanged,
    #[error(
        "This legacy calculation still requires independent approval. Enable the payroll approval rule to submit it."
    )]
    LegacyReviewRequired,
    #[error("Open the latest payroll run to check its status.")]
    NotDecidable,
    #[error("The amount exceeds the exact decimal range. Reduce the units or rate.")]
    DecimalRange,
    #[error(
        "The approved components exceed the event limit of 100 components or 64 KiB. Use fewer pay items or directions in one run."
    )]
    ApprovalTooLarge,
    #[error("Choose the EPF wages for each employee below the monthly minimum.")]
    EpfMinimumBasis,
    #[error("Choose a finished run and an employee in its totals.")]
    InvalidDocument,
    #[error("To make documents, set up file storage and how long to keep them.")]
    ArtifactPolicy,
    #[error(transparent)]
    ArtifactFailed(bilibi_artifacts::Error),
    #[error(transparent)]
    Failed(Error),
}
impl From<Error> for PayrollError {
    fn from(error: Error) -> Self {
        match error {
            Error::Forbidden | Error::Unauthorized => Self::Unauthorized,
            Error::NotFound => Self::NotFound,
            other => Self::Failed(other),
        }
    }
}
impl From<tokio_postgres::Error> for PayrollError {
    fn from(error: tokio_postgres::Error) -> Self {
        Error::from(error).into()
    }
}
impl From<WorkforceError> for PayrollError {
    fn from(error: WorkforceError) -> Self {
        match error {
            WorkforceError::Unauthorized => Self::Unauthorized,
            WorkforceError::NotFound => Self::NotFound,
            WorkforceError::CompanyArchived => Self::CompanyArchived,
            WorkforceError::Invalid(fields) => Self::Invalid(fields),
            WorkforceError::Failed(error) => error.into(),
            _ => Self::Failed(Error::Internal),
        }
    }
}
impl From<bilibi_people_leave::LeaveError> for PayrollError {
    fn from(error: bilibi_people_leave::LeaveError) -> Self {
        use bilibi_people_leave::LeaveError as E;
        match error {
            E::NotCurrent(f) => Self::NotCurrent(f),
            E::Unauthorized => Self::Unauthorized,
            E::NotFound => Self::NotFound,
            E::CompanyArchived => Self::CompanyArchived,
            E::Failed(e) => e.into(),
            _ => Self::Failed(Error::Internal),
        }
    }
}
impl From<bilibi_people_claims::ClaimsError> for PayrollError {
    fn from(error: bilibi_people_claims::ClaimsError) -> Self {
        use bilibi_people_claims::ClaimsError as E;
        match error {
            E::Unauthorized => Self::Unauthorized,
            E::NotFound => Self::NotFound,
            E::CompanyArchived => Self::CompanyArchived,
            E::Failed(e) => e.into(),
            _ => Self::Failed(Error::Internal),
        }
    }
}
impl From<bilibi_people_attendance::AttendanceError> for PayrollError {
    fn from(error: bilibi_people_attendance::AttendanceError) -> Self {
        use bilibi_people_attendance::AttendanceError as E;
        match error {
            E::Unavailable(f) => Self::NotCurrent(f.0),
            E::Unauthorized => Self::Unauthorized,
            E::NotFound => Self::NotFound,
            E::CompanyArchived => Self::CompanyArchived,
            E::Failed(e) => e.into(),
            _ => Self::Failed(Error::Internal),
        }
    }
}
