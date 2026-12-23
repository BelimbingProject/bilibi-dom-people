//! The one binding of the facade the module's operation handlers call.
use crate::Attendance;
use bilibi_database::Error as DatabaseError;
use std::sync::{Arc, OnceLock};

static ATTENDANCE: OnceLock<Arc<Attendance>> = OnceLock::new();

pub(super) fn bind(attendance: Arc<Attendance>) -> bilibi_module_registry::Result<()> {
    ATTENDANCE.set(attendance).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate attendance agent binding".into())
    })
}

pub(crate) fn attendance() -> bilibi_agent_api::Result<&'static Attendance> {
    ATTENDANCE
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(DatabaseError::Internal))
}
