//! What the Skills pages show, as AI Connect reads, one file for each
//! operation contribution they join.
pub(crate) mod actions;
pub(crate) mod assessments;
pub(crate) mod catalog;

/// A part of a page the person may not see is `None`; any other failure is
/// the read's own.
fn permitted<T>(part: crate::Result<T>) -> bilibi_agent_api::Result<Option<T>> {
    use crate::SkillsError;
    match part {
        Ok(found) => Ok(Some(found)),
        Err(
            SkillsError::Unauthorized
            | SkillsError::OutOfReach
            | SkillsError::Unavailable
            | SkillsError::PositionUnavailable,
        ) => Ok(None),
        Err(error) => Err(crate::agent::refusal(error)),
    }
}
