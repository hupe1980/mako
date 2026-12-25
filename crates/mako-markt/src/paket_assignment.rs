//! Dated NBA operations from UTILMD AHB Strom 2.2 (19.11.2026), ch. 9.1.4, pp. 309–310.

pub use rubo4e::identifiers::PaketId;
use rubo4e::identifiers::{MaloId, MarktpartnerId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Explicit assignment or withdrawal; omission cannot withdraw a Paket-ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PaketOperation {
    /// Z49 and its CCI+Z67 identifier.
    Assigned {
        /// Identifier issued for the assigned Paket.
        #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
        #[cfg_attr(feature = "openapi", schema(value_type = String))]
        paket_id: PaketId,
    },
    /// Z53, without a replacement identifier.
    Withdrawn,
}

/// One operation and its associated SG6 DTM+Z25 instant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct DatedPaketOperation {
    /// Effective instant from the SG6 containing the operation.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub effective_at: OffsetDateTime,
    /// Change effective at this instant.
    pub operation: PaketOperation,
}

/// Authenticated receipt binding carried unchanged by the pure workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct PaketOrigin {
    /// Process that commits the received operation; attached by completion rendering.
    /// Local workflow bound to the archived source message.
    #[cfg_attr(feature = "json-schema", schemars(with = "Option<String>"))]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub process_id: Option<mako_engine::ids::ProcessId>,
    /// Tenant identifier — data-isolation key written to every database row.
    /// Typically the operator's BDEW- or DVGW-Codenummer, but any stable unique string is valid.
    pub tenant: String,
    /// Marktlokation named in the source transaction.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub malo_id: MaloId,
    /// Abgebender Netzbetreiber identified as the sender.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub nba: MarktpartnerId,
    /// Market partner addressed by the transaction.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub receiver: MarktpartnerId,
    /// Prüfidentifikator of the received message.
    pub pid: u32,
    /// Formatversion of the source interchange.
    pub fv: String,
    /// Archive reference of the originating receipt.
    pub receipt_ref: String,
    /// Content digest recorded for the originating receipt.
    pub receipt_digest: String,
    /// Exact archived interchange bytes, encoded as base64.
    pub wire_base64: String,
    /// Existing AS4 audit export, including the signed signal and signer identity.
    pub audit: serde_json::Value,
}

/// Parsed operations and the transport binding attached before workflow execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct PaketChange {
    /// Dated operations in source order.
    pub changes: Vec<DatedPaketOperation>,
    /// Transport evidence available for this transaction.
    pub origin: Option<PaketOrigin>,
}

/// Authoritative state returned by both operator read doors.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct PaketIdAt {
    /// Requested Marktlokation.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub malo_id: MaloId,
    /// Requested instant, normalised to UTC.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub at: OffsetDateTime,
    /// assigned, withdrawn or unrecorded.
    pub status: PaketStatus,
    /// Present only for assigned state.
    #[cfg_attr(feature = "json-schema", schemars(with = "Option<String>"))]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub paket_id: Option<PaketId>,
    /// Exact instant of the selected change.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "json-schema", schemars(with = "Option<String>"))]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub effective_at: Option<OffsetDateTime>,
    /// Retained signed completion and immutable originating archive.
    pub source: Option<AcceptedPaketSource>,
}

/// Effective authoritative state; withdrawal differs from absence of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PaketStatus {
    /// A Paket-ID is assigned.
    Assigned,
    /// The NBA explicitly withdraws the assignment.
    Withdrawn,
    /// No authoritative operation is recorded at or before the instant.
    Unrecorded,
}

/// Retained signed completion and the authenticated originating source.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AcceptedPaketSource {
    /// Original accepted delivery identity.
    pub delivery_id: String,
    /// Originating local workflow process.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub process_id: mako_engine::ids::ProcessId,
    /// Immutable receipt and archived interchange.
    pub origin: PaketOrigin,
    /// Original signed JSON bytes of the `CloudEvent`.
    pub signed_bytes: String,
    /// Standard Webhooks verification headers.
    pub signature_metadata: std::collections::BTreeMap<String, String>,
    /// Verification instant recorded when accepting the delivery.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub verified_at: OffsetDateTime,
    /// Fingerprint identifying the configured verification key.
    pub key_id: String,
}

/// Decode associated SG6 Z49/Z53 and SG8 Z01 groups, refusing missing or ambiguous values.
#[cfg(feature = "utilmd-input")]
#[must_use = "invalid Paket assignments must be refused"]
pub fn decode_paket_changes(
    message: &edi_energy::messages::utilmd::UtilmdMessage,
) -> Result<Vec<DatedPaketOperation>, crate::error::MdmError> {
    use std::collections::{BTreeMap, BTreeSet};
    let refuse = || crate::error::MdmError::Unprocessable {
        reason: "55691 requires associated Z49/Z53, DTM+Z25:303 and assignment CCI+Z67".into(),
    };
    if message.transactions().len() != 1 {
        return Err(refuse());
    }
    let segments = message.segments();
    let mut periods = BTreeMap::new();
    let mut ids = BTreeMap::new();
    let mut seen_instants = BTreeSet::new();
    let mut sg8 = false;
    let mut i = 0;
    while i < segments.len() {
        let segment = &segments[i];
        if segment.tag == "SEQ" {
            sg8 = true;
            if segment.element_str(0) == Some("Z01") {
                let period = segment.element_str(1).unwrap_or_default().to_owned();
                let mut end = i + 1;
                while end < segments.len()
                    && !matches!(segments[end].tag.as_ref(), "SEQ" | "NAD" | "UNT")
                {
                    end += 1;
                }
                let mut values = segments[i + 1..end]
                    .iter()
                    .filter(|s| s.tag == "CCI" && s.element_str(0) == Some("Z67"));
                let id: PaketId = values
                    .next()
                    .and_then(|s| s.component_str(2, 0))
                    .ok_or_else(refuse)?
                    .parse()
                    .map_err(|_| refuse())?;
                if values.next().is_some() || ids.insert(period, id).is_some() {
                    return Err(refuse());
                }
            }
        }
        if !sg8 && segment.tag == "RFF" {
            let quality = segment.component_str(0, 0).unwrap_or_default();
            if matches!(quality, "Z47" | "Z48" | "Z54" | "Z55") {
                return Err(refuse());
            }
            if matches!(quality, "Z49" | "Z53") {
                let period = segment.component_str(0, 1).unwrap_or_default().to_owned();
                let mut end = i + 1;
                while end < segments.len() && segments[end].tag == "DTM" {
                    end += 1;
                }
                let mut dates = segments[i + 1..end]
                    .iter()
                    .filter(|s| s.component_str(0, 0) == Some("Z25"));
                let date = dates.next().ok_or_else(refuse)?;
                if dates.next().is_some() || date.component_str(0, 2) != Some("303") {
                    return Err(refuse());
                }
                let fmt = time::macros::format_description!(
                    "[year][month][day][hour][minute][offset_hour sign:mandatory]"
                );
                let effective_at =
                    OffsetDateTime::parse(date.component_str(0, 1).ok_or_else(refuse)?, fmt)
                        .map_err(|_| refuse())?
                        .to_offset(time::UtcOffset::UTC);
                if !seen_instants.insert(effective_at)
                    || periods
                        .insert(period, (quality == "Z49", effective_at))
                        .is_some()
                {
                    return Err(refuse());
                }
            }
        }
        i += 1;
    }
    if periods.is_empty() {
        return Err(refuse());
    }
    let mut changes = Vec::new();
    for (period, (assigned, effective_at)) in periods {
        let operation = if assigned {
            PaketOperation::Assigned {
                paket_id: ids.remove(&period).ok_or_else(refuse)?,
            }
        } else {
            if ids.contains_key(&period) {
                return Err(refuse());
            }
            PaketOperation::Withdrawn
        };
        changes.push(DatedPaketOperation {
            effective_at,
            operation,
        });
    }
    if !ids.is_empty() {
        return Err(refuse());
    }
    changes.sort_by_key(|c| c.effective_at);
    Ok(changes)
}
