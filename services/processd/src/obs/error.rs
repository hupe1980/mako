//! The read model's error type.

use thiserror::Error;

/// Error type for [`crate::obs::repository::ProcessProjectionRepository`] operations.
#[derive(Debug, Error)]
pub enum ObsError {
    #[error("PID must be an integer between 0 and 2147483647")]
    InvalidPid,
    #[error(
        "document and transaction must contain 1–35 characters and transaction requires document"
    )]
    InvalidReferenceFilter,

    #[error("the event requires an RFC 3339 occurrence time")]
    InvalidEventTime,

    #[error(
        "process {0} already has a different tenant, market reference or recipient-specific answer context"
    )]
    ConflictingProjection(uuid::Uuid),

    #[error("database error: {0}")]
    Database(String),

    #[error("process not found: {process_id}")]
    NotFound { process_id: uuid::Uuid },

    #[error("no data for pid={pid} in period {from}..{to}")]
    NoKpiData { pid: u32, from: String, to: String },

    #[error("internal error: {0}")]
    Internal(String),
}
