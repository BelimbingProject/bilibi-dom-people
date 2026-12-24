//! What the Training pages show, as AI Connect reads, one file for each
//! operation contribution they join.
pub(crate) mod catalog;
pub(crate) mod governance;
pub(crate) mod requests;

/// Who stored a row, which no Training page needs to name.
const STAMPS: [&str; 2] = ["actor_user_id", "impersonator_id"];
