#![expect(
    clippy::type_complexity,
    reason = "a pedantic style lint this crate does not adopt"
)]
//! Axum handler utilities shared across all endpoint modules.
//!
//! - `Claims` — JWT bearer extraction via `FromRequestParts`
//! - `mdm_error` — maps a domain refusal to its `ApiError`
//! - `parse_if_match` — `If-Match` header → [`IfMatch`]
//! - `etag` — `i64` version → ETag header value

pub mod bilanzierung;
pub mod bundesland;
pub mod device;
pub mod einwilligung;
pub mod event_ingest;
pub mod grundversorger;
pub mod grundzustaendiger_msb;
pub mod lokationsbuendel;
pub mod lokationszuordnung;
pub mod mabis_zp;
pub mod malo;
pub mod malo_grid;
pub mod melo;
pub mod melo_msb;
pub mod mmma_preise;
pub mod msb_rahmenvertrag;
pub mod nb_contract;
pub mod nb_energiemix;
pub mod nelo;
pub mod netzanschluss;
pub mod netzzugang;
pub mod paket_assignment;
pub mod partner;
pub mod preisblatt;
pub mod pricat;
pub mod referenzreihen;
pub mod tranche;
pub mod utilmd_stammdaten;
pub mod versorgung;
pub mod zuordnungsermaechtigung;

use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use mako_markt::error::MdmError;
use mako_service::{ApiError, ApiResult};

// Re-export Claims from mako-service so handlers use the shared implementation.
pub use mako_service::oidc::Claims;

// ── MdmError → ApiError ───────────────────────────────────────────────────────

/// The [`ApiError`] a domain refusal answers with — the one problem shape every
/// mako service renders, with the stable [`MdmError::error_code`] in `code`.
///
/// A server-side failure keeps `ApiError`'s rules: its text — a SQL fragment,
/// a makod response — goes to the log beside an `error_id` and never into the
/// body. An `If-Match` mismatch is `412` (RFC 9110 § 13.1.1).
#[must_use]
pub fn mdm_error(e: MdmError) -> ApiError {
    let code = e.error_code();
    match e {
        e @ MdmError::Internal(_) => ApiError::internal(e),
        e @ (MdmError::MakodSync(_) | MdmError::MakodDelivery { .. }) => {
            ApiError::upstream("makod", e)
        }
        e @ (MdmError::InvalidMaloId { .. }
        | MdmError::InvalidMeloId { .. }
        | MdmError::InvalidMpId { .. }
        | MdmError::Unprocessable { .. }
        | MdmError::MakodRefused { .. }) => ApiError::unprocessable(e.to_string()).with_code(code),
        e @ MdmError::NotFound { .. } => ApiError::not_found(e.to_string()).with_code(code),
        e @ (MdmError::VersionConflict { .. } | MdmError::ConfirmationReceiptPending) => {
            ApiError::precondition_failed(e.to_string()).with_code(code)
        }
        e @ MdmError::Forbidden { .. } => ApiError::forbidden(e.to_string()).with_code(code),
        e @ MdmError::MakodConflict { .. } => ApiError::conflict(e.to_string()).with_code(code),
    }
}

/// Extension trait that lets `MdmError` answer a request directly, as the
/// [`ApiError`] [`mdm_error`] maps it to.
pub trait IntoMdmResponse {
    fn into_response(self) -> Response;
}

impl IntoMdmResponse for MdmError {
    fn into_response(self) -> Response {
        mdm_error(self).into_response()
    }
}

// ── Tenant Extension ──────────────────────────────────────────────────────────

/// This deployment's own tenant identifier, injected as an Axum `Extension`.
///
/// Set once at startup from `[markt] tenant`. It is an opaque operator identity
/// — typically a BDEW- or DVGW-Codenummer, which is not a GS1 GLN and is not
/// validated as one — so it is compared, never parsed.
///
/// Used by handlers that do not have direct access to `AppState` (e.g.
/// `preisblatt`) as the `resource_tenant` argument to
/// [`mako_service::cedar::CedarEnforcer::check`].
#[derive(Debug, Clone)]
pub struct Tenant(pub String);

// ── If-Match / ETag helpers ───────────────────────────────────────────────────

/// The outcome of reading an `If-Match` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfMatch {
    /// No `If-Match` — an unconditional write.
    Absent,
    /// `If-Match: *` — "must already exist", with no version constraint.
    Any,
    /// A concrete version the caller expects to still be current.
    Version(i64),
    /// Present but unusable.
    Malformed,
}

/// Read the `If-Match` header.
///
/// Accepts a bare or quoted version (`3`, `"3"`), the weak form (`W/"3"`), and
/// `*`. Anything else is [`IfMatch::Malformed`] and the caller must answer
/// `400`, **not** treat it as absent: silently ignoring an unparsable
/// precondition turns the conditional write the client asked for into an
/// unconditional one, which is the lost update it was trying to prevent
/// (RFC 9110 § 13.1.1).
#[must_use]
pub fn parse_if_match(headers: &HeaderMap) -> IfMatch {
    let Some(raw) = headers.get("if-match") else {
        return IfMatch::Absent;
    };
    let Ok(raw) = raw.to_str() else {
        return IfMatch::Malformed;
    };
    let raw = raw.trim();
    if raw == "*" {
        return IfMatch::Any;
    }
    // A list of candidate etags is legal but this resource has exactly one
    // version, so anything beyond a single entry cannot be honoured.
    if raw.contains(',') {
        return IfMatch::Malformed;
    }
    let value = raw.strip_prefix("W/").unwrap_or(raw).trim_matches('"');
    value
        .parse::<i64>()
        .map_or(IfMatch::Malformed, IfMatch::Version)
}

/// The `400` for an `If-Match` this resource cannot evaluate.
#[must_use]
pub fn malformed_if_match() -> Response {
    MdmError::Unprocessable {
        reason: "If-Match must be a version number (`\"3\"`, `W/\"3\"`) or `*`".to_owned(),
    }
    .into_response()
}

/// Build an ETag header value from a version number (`"<version>"`).
#[must_use]
pub fn etag(version: i64) -> String {
    format!("\"{version}\"")
}

/// Serialise a validated BO4E object for storage, or fail the request.
///
/// The rule and the reasoning live in [`mako_markt::bo4e::to_canonical_json`];
/// a failure is this service's own fault — the value already passed the gate —
/// so it is a `500` with an `error_id`, its text only in the log. The BO is
/// named by the type rather than by an argument, so the log line cannot drift
/// from the value that failed.
pub(crate) fn serialise_or_500<T>(value: &T) -> ApiResult<serde_json::Value>
where
    T: mako_markt::bo4e::Bo4eTyped + serde::Serialize,
{
    mako_markt::bo4e::to_canonical_json(value).map_err(ApiError::internal)
}

/// The `422` for a payload the BO4E gate refused: the sentence as `detail`,
/// and the stage's `code`, `paths` or `failures` beside it.
pub(crate) fn bo4e_refusal(e: &mako_markt::bo4e::Bo4eRejection) -> ApiError {
    ApiError::unprocessable_with(e.to_string(), serde_json::Value::Object(e.detail()))
}

#[cfg(test)]
mod if_match_tests {
    use super::{IfMatch, parse_if_match};
    use axum::http::HeaderMap;

    fn headers(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("if-match", value.parse().expect("header value"));
        h
    }

    #[test]
    fn no_header_is_an_unconditional_write() {
        assert_eq!(parse_if_match(&HeaderMap::new()), IfMatch::Absent);
    }

    #[test]
    fn quoted_bare_and_weak_etags_all_yield_the_version() {
        for raw in ["\"3\"", "3", "W/\"3\"", "  \"3\"  "] {
            assert_eq!(
                parse_if_match(&headers(raw)),
                IfMatch::Version(3),
                "{raw:?} must read as version 3"
            );
        }
    }

    #[test]
    fn a_star_means_must_exist_without_a_version() {
        assert_eq!(parse_if_match(&headers("*")), IfMatch::Any);
    }

    #[test]
    fn an_unusable_precondition_is_malformed_not_absent() {
        // Treating any of these as "absent" would silently downgrade the
        // caller's conditional write to an unconditional one — the lost update
        // the header exists to prevent.
        for raw in ["\"abc\"", "", "\"3\", \"4\"", "etag-3"] {
            assert_eq!(
                parse_if_match(&headers(raw)),
                IfMatch::Malformed,
                "{raw:?} must not be silently ignored"
            );
        }
    }
}

pub mod formula;
