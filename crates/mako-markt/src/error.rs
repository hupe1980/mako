#![expect(
    clippy::doc_markdown,
    reason = "a pedantic style lint this crate does not adopt"
)]
//! Domain error type for `mako-markt`.
//!
//! No axum dependency here — `services/marktd` maps `MdmError` to HTTP responses
//! via its own `IntoResponse` impl.

/// All domain-level errors produced by `mako-markt`.
#[derive(Debug, thiserror::Error)]
pub enum MdmError {
    /// A supplied MaLo-ID is syntactically or checksum-invalid.
    #[error("invalid MaLo-ID '{id}': {reason}")]
    InvalidMaloId {
        /// The value as supplied.
        id: String,
        /// Why validation refused it.
        reason: String,
    },

    /// A supplied MeLo-ID is syntactically invalid.
    #[error("invalid MeLo-ID '{id}': {reason}")]
    InvalidMeloId {
        /// The value as supplied.
        id: String,
        /// Why validation refused it.
        reason: String,
    },

    /// A supplied GLN / Codenummer is syntactically invalid.
    #[error("invalid GLN '{mp_id}': {reason}")]
    InvalidMpId {
        /// The value as supplied.
        mp_id: String,
        /// Why validation refused it.
        reason: String,
    },

    /// The requested resource does not exist.
    #[error("not found: {resource_type} '{id}'")]
    NotFound {
        /// Kind of resource looked up (e.g. `"melo"`).
        resource_type: &'static str,
        /// Key it was looked up by.
        id: String,
    },

    /// ETag / `If-Match` header mismatch — optimistic concurrency conflict.
    #[error("version conflict: expected etag '{expected}', found '{actual}'")]
    VersionConflict {
        /// ETag the caller sent in `If-Match`.
        expected: String,
        /// ETag of the stored version.
        actual: String,
    },

    /// The caller is not authorised to perform this operation.
    #[error("forbidden: {reason}")]
    Forbidden {
        /// Which permission was denied.
        reason: &'static str,
    },

    /// The request body is semantically invalid (business-rule violation).
    #[error("unprocessable: {reason}")]
    Unprocessable {
        /// The business rule the request breaks.
        reason: String,
    },

    /// A downstream call to the `makod` admin API failed.
    #[error("makod sync failed: {0}")]
    MakodSync(String),

    /// The command endpoint could not be reached or returned a non-success status.
    #[error("makod command delivery failed (HTTP status {status:?})")]
    MakodDelivery {
        /// Absent on connection failure or timeout before a response.
        status: Option<u16>,
    },

    /// The dependent notice awaits a signed receipt for its originating confirmation.
    #[error("the originating confirmation awaits its positive AS4 receipt")]
    ConfirmationReceiptPending,

    /// `makod` rejected a forwarded command with a business-level 409 that is
    /// **not** an idempotent replay.
    ///
    /// The common case is `invalid_state` — the command is not legal in the
    /// process's current state (e.g. `bestaetigen` on an already-accepted
    /// process). Kept distinct from [`Self::MakodSync`] because it is a caller
    /// error, not a transport failure: retrying the same command will keep
    /// failing, so it maps to 409 rather than 500.
    #[error("makod rejected the command ({kind}): {detail}")]
    MakodConflict {
        /// `makod`'s conflict kind (e.g. `invalid_state`).
        kind: String,
        /// `makod`'s detail message.
        detail: String,
    },

    /// `makod` refused a command as unprocessable: its body, or the message it
    /// would send, breaks a rule the caller can correct.
    #[error("makod refused the command ({code}): {detail}")]
    MakodRefused {
        /// `makod`'s stable refusal code.
        code: String,
        /// `makod`'s detail message.
        detail: String,
    },

    /// Unexpected internal storage or I/O error.
    #[error("internal: {0}")]
    Internal(String),
}

impl MdmError {
    /// HTTP status code as a raw `u16`.
    ///
    /// `services/marktd` converts this to `axum::http::StatusCode`.
    #[must_use]
    pub fn status_u16(&self) -> u16 {
        match self {
            Self::InvalidMaloId { .. }
            | Self::InvalidMeloId { .. }
            | Self::InvalidMpId { .. }
            | Self::Unprocessable { .. }
            | Self::MakodRefused { .. } => 422,
            Self::NotFound { .. } => 404,
            Self::VersionConflict { .. } | Self::ConfirmationReceiptPending => 412,
            Self::MakodConflict { .. } => 409,
            Self::Forbidden { .. } => 403,
            Self::MakodSync(_) | Self::MakodDelivery { .. } | Self::Internal(_) => 500,
        }
    }

    /// Stable machine-readable error code.
    #[must_use]
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidMaloId { .. } => "invalid_malo_id",
            Self::InvalidMeloId { .. } => "invalid_melo_id",
            Self::InvalidMpId { .. } => "invalid_gln",
            Self::NotFound { .. } => "not_found",
            Self::VersionConflict { .. } => "version_conflict",
            Self::Forbidden { .. } => "forbidden",
            Self::Unprocessable { .. } => "unprocessable",
            Self::ConfirmationReceiptPending => "confirmation_receipt_pending",
            Self::MakodConflict { .. } => "makod_conflict",
            Self::MakodRefused { .. } => "makod_refused",
            Self::MakodSync(_) | Self::MakodDelivery { .. } => "makod_sync_failed",
            Self::Internal(_) => "internal_error",
        }
    }

    /// Human-readable problem title for RFC 7807 `"title"` field.
    #[must_use]
    pub fn error_title(&self) -> &'static str {
        match self {
            Self::InvalidMaloId { .. } => "Invalid MaLo-ID",
            Self::InvalidMeloId { .. } => "Invalid MeLo-ID",
            Self::InvalidMpId { .. } => "Invalid GLN",
            Self::NotFound { .. } => "Not Found",
            Self::VersionConflict { .. } => "Version Conflict",
            Self::Forbidden { .. } => "Forbidden",
            Self::Unprocessable { .. } => "Unprocessable Content",
            Self::ConfirmationReceiptPending => "Confirmation Receipt Pending",
            Self::MakodConflict { .. } => "Command Conflict",
            Self::MakodRefused { .. } => "Command Refused",
            Self::MakodSync(_) | Self::MakodDelivery { .. } | Self::Internal(_) => {
                "Internal Server Error"
            }
        }
    }
}
