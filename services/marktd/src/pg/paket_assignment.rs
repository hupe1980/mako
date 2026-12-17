//! Immutable Paket-ID timeline; evidence, delivery and notification share one transaction.

use crate::events::InboundMakoEvent;
use axum::http::HeaderMap;
use base64::Engine as _;
use edi_energy::EdiEnergyMessage as _;
use mako_markt::repository::{PaketChange, PaketOperation};
use mako_service::{ApiError, ApiResult};
use sha2::{Digest as _, Sha256};
use sqlx::{PgConnection, Row};

fn invalid() -> ApiError {
    ApiError::unprocessable("inconsistent authoritative Paket source")
        .with_code("paket_source_invalid")
}

/// Verify every message binding before a delivery can be claimed.
#[must_use = "an unverified source must be refused"]
pub fn verify(event: &InboundMakoEvent, signed: bool, tenant: &str) -> ApiResult<PaketChange> {
    if !signed {
        return Err(
            ApiError::unauthorized("55691 requires authenticated makod delivery")
                .with_code("paket_source_unverified"),
        );
    }
    let process = crate::events::process_id(event).ok_or_else(invalid)?;
    let change: PaketChange =
        serde_json::from_value(event.data["paket"].clone()).map_err(|_| invalid())?;
    let origin = change.origin.as_ref().ok_or_else(invalid)?;
    let wire = base64::engine::general_purpose::STANDARD
        .decode(&origin.wire_base64)
        .map_err(|_| invalid())?;
    let engine_tenant = mako_engine::ids::TenantId::from_tenant(tenant).to_string();
    if event.ce_type != mako_events::mako::PROCESS_COMPLETED
        || event.source != mako_service::source("makod", &engine_tenant)
        || event.extensions.makopid != Some(55_691)
        || event.data["pid"] != 55_691
        || event.extensions.makoworkflow.as_deref() != Some("gpke-stammdatenaenderung")
        || origin.tenant != engine_tenant
        || origin.pid != 55_691
        || origin.process_id.map(|p| p.to_string()) != Some(process.to_string())
        || event.data["malo_id"] != origin.malo_id.as_ref()
        || event.data["objekt"] != "PAKET_ID"
        || event
            .data
            .get("stammdaten_patch")
            .is_some_and(|p| !p.is_null() && !p.as_object().is_some_and(serde_json::Map::is_empty))
        || mako_engine::version::FormatVersion::parse(&origin.fv).is_err()
        || hex::encode(Sha256::digest(&wire)) != origin.receipt_digest
    {
        return Err(invalid());
    }
    let audit = &origin.audit;
    let receipt_id = audit["record_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(invalid)?;
    let index = origin
        .receipt_ref
        .strip_prefix(&format!("as4:{receipt_id}:"))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(invalid)?;
    // A signed connectivity receipt cannot attest to an EDIFACT handoff.
    if audit["protocol"] != "as4"
        || audit["service"] != "https://www.bdew.de/as4/communication/services/MP"
        || audit["action"] != "http://docs.oasis-open.org/ebxml-msg/as4/200902/action"
        || audit["message_id"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
        || audit["references"].as_array().is_none_or(Vec::is_empty)
        || audit["signal"]["nrr"].as_array().is_none_or(Vec::is_empty)
        || audit["signal"]["nrr"] != audit["references"]
        || audit["direction"] != "inbound"
        || audit["outcome"] != "accepted"
        || audit["partner"] != origin.nba.as_ref()
        || audit["local_party"] != origin.receiver.as_ref()
        || audit["signal"]["signed"] != true
        || audit["signal"]["ref_to_message_id"] != audit["message_id"]
        || audit["signer"]["certificate_der"]
            .as_str()
            .is_none_or(str::is_empty)
        || audit["signal"]["bytes"].as_str().is_none_or(str::is_empty)
        || audit["handed_off_at"].as_str().is_none_or(str::is_empty)
    {
        return Err(invalid());
    }
    let message = edi_energy::parse_interchange(wire.as_slice())
        .nth(index)
        .ok_or_else(invalid)?
        .map_err(|_| invalid())?;
    if message.detect_pruefidentifikator().ok().map(|p| p.as_u32()) != Some(55_691) {
        return Err(invalid());
    }
    let edi_energy::AnyMessage::Utilmd(u) = &message else {
        return Err(invalid());
    };
    let source_date = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .find(|p| message.detect_release().ok() == Some(p.release()))
        .and_then(|p| p.valid_from())
        .map(|day| format!("FV{day}"));
    if source_date.as_deref() != Some(origin.fv.as_str())
        || u.sender().and_then(|n| n.party_id.as_deref()) != Some(origin.nba.as_ref())
        || u.receiver().and_then(|n| n.party_id.as_deref()) != Some(origin.receiver.as_ref())
        || u.transactions().first().and_then(|t| t.marktlokation()) != Some(origin.malo_id.as_ref())
        || mako_markt::paket_assignment::decode_paket_changes(u).map_err(|_| invalid())?
            != change.changes
    {
        return Err(invalid());
    }
    Ok(change)
}

/// Claim an identical delivery or atomically append every accepted change and its signed source.
#[must_use = "a failed append must roll back"]
pub async fn append(
    conn: &mut PgConnection,
    tenant: &str,
    event: &InboundMakoEvent,
    change: &PaketChange,
    headers: &HeaderMap,
    bytes: &[u8],
    key_id: &str,
) -> ApiResult<bool> {
    let origin = change.origin.as_ref().ok_or_else(invalid)?;
    let digest = Sha256::digest(bytes).to_vec();
    // Accepted evidence remains authoritative when the live contract catalogue changes.
    let accepted = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT payload_digest FROM paket_sources WHERE tenant = $1 AND source_id = $2",
    )
    .bind(tenant)
    .bind(&event.id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(ApiError::internal)?;
    if let Some(accepted) = accepted {
        return identical_or_conflict(&accepted, &digest);
    }

    // NBA authority is the tenant's recorded Strom contract immediately before the change.
    // The effective instant remains UTC; contract validity is a Berlin calendar date.
    for operation in &change.changes {
        let before = operation
            .effective_at
            .checked_sub(time::Duration::nanoseconds(1))
            .ok_or_else(invalid)?;
        let day = mako_fristen::berlin_date(before);
        let authorised: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM nb_contracts WHERE tenant = $1 AND malo_id = $2
             AND nb_mp_id = $3 AND sparte = 'STROM' AND valid_from <= $4
             AND (valid_to IS NULL OR valid_to > $4))",
        )
        .bind(tenant)
        .bind(origin.malo_id.as_ref())
        .bind(origin.nba.as_ref())
        .bind(day)
        .fetch_one(&mut *conn)
        .await
        .map_err(ApiError::internal)?;
        if !authorised {
            return Err(
                ApiError::forbidden("source NBA has no recorded authority for this MaLo")
                    .with_code("paket_nba_unauthorised"),
            );
        }
    }
    let metadata: std::collections::BTreeMap<_, _> =
        ["webhook-id", "webhook-timestamp", "webhook-signature"]
            .into_iter()
            .map(|name| {
                Ok((
                    name,
                    headers
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(invalid)?,
                ))
            })
            .collect::<ApiResult<_>>()?;
    let row = sqlx::query(
        "INSERT INTO paket_sources (tenant, source_id, process_id, malo_id, nba, receipt_ref,
         receipt_digest, payload_digest, signed_bytes, signature_metadata, verified_at, key_id, origin)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now(),$11,$12)
         ON CONFLICT (tenant, source_id) DO NOTHING",
    ).bind(tenant).bind(&event.id).bind(crate::events::process_id(event))
        .bind(origin.malo_id.as_ref()).bind(origin.nba.as_ref()).bind(&origin.receipt_ref)
        .bind(&origin.receipt_digest).bind(&digest).bind(bytes)
        .bind(serde_json::to_value(metadata).map_err(ApiError::internal)?)
        .bind(key_id).bind(serde_json::to_value(origin).map_err(ApiError::internal)?)
        .execute(&mut *conn).await.map_err(conflict_or_internal)?;
    if row.rows_affected() == 0 {
        let accepted: Vec<u8> = sqlx::query_scalar(
            "SELECT payload_digest FROM paket_sources WHERE tenant = $1 AND source_id = $2",
        )
        .bind(tenant)
        .bind(&event.id)
        .fetch_one(&mut *conn)
        .await
        .map_err(ApiError::internal)?;
        return identical_or_conflict(&accepted, &digest);
    }
    for change in &change.changes {
        let (operation, paket) = match &change.operation {
            PaketOperation::Assigned { paket_id } => ("assigned", Some(paket_id.as_ref())),
            PaketOperation::Withdrawn => ("withdrawn", None),
        };
        sqlx::query("INSERT INTO paket_changes (tenant, malo_id, effective_at, operation, paket_id, source_id) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(tenant).bind(origin.malo_id.as_ref()).bind(change.effective_at)
            .bind(operation).bind(paket).bind(&event.id).execute(&mut *conn).await.map_err(conflict_or_internal)?;
    }
    sqlx::query(
        "INSERT INTO processed_events (tenant, sender, source, event_id) VALUES ($1,'makod',$2,$3)",
    )
    .bind(tenant)
    .bind(&event.source)
    .bind(&event.id)
    .execute(&mut *conn)
    .await
    .map_err(conflict_or_internal)?;
    Ok(true)
}

#[must_use = "changed delivery bytes must be refused"]
fn identical_or_conflict(accepted: &[u8], digest: &[u8]) -> ApiResult<bool> {
    if accepted == digest {
        Ok(false)
    } else {
        Err(ApiError::conflict("delivery identity has different bytes")
            .with_code("paket_delivery_conflict"))
    }
}

fn conflict_or_internal(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        ApiError::conflict("authoritative Paket source or instant is already occupied")
            .with_code("paket_change_conflict")
    } else {
        ApiError::internal(error)
    }
}

/// Read the greatest effective instant at or before the requested instant.
#[must_use = "a failed read must be handled"]
pub async fn at(
    pool: &sqlx::PgPool,
    tenant: &str,
    malo: &str,
    at: time::OffsetDateTime,
) -> ApiResult<
    Option<(
        String,
        Option<String>,
        time::OffsetDateTime,
        serde_json::Value,
    )>,
> {
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM nb_contracts WHERE tenant = $1 AND malo_id = $2
            UNION ALL SELECT 1 FROM versorgungsstatus WHERE tenant = $1 AND malo_id = $2
            UNION ALL SELECT 1 FROM paket_sources WHERE tenant = $1 AND malo_id = $2
         )",
    )
    .bind(tenant)
    .bind(malo)
    .fetch_one(pool)
    .await
    .map_err(ApiError::internal)?;
    if !known {
        return Err(ApiError::not_found("unknown MaLo").with_code("malo_not_found"));
    }
    let row = sqlx::query(
        "SELECT c.operation, c.paket_id, c.effective_at, s.* FROM paket_changes c
         JOIN paket_sources s ON s.tenant = c.tenant AND s.source_id = c.source_id
         WHERE c.tenant = $1 AND c.malo_id = $2 AND c.effective_at <= $3
         ORDER BY c.effective_at DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(malo)
    .bind(at)
    .fetch_optional(pool)
    .await
    .map_err(ApiError::internal)?;
    row.map(|r| {
        let signed: Vec<u8> = r.get("signed_bytes");
        let verified: time::OffsetDateTime = r.get("verified_at");
        Ok((r.get("operation"), r.get("paket_id"), r.get("effective_at"), serde_json::json!({
            "delivery_id": r.get::<String,_>("source_id"), "process_id": r.get::<uuid::Uuid,_>("process_id"),
            "origin": r.get::<serde_json::Value,_>("origin"),
            "signed_bytes": String::from_utf8(signed).map_err(ApiError::internal)?,
            "signature_metadata": r.get::<serde_json::Value,_>("signature_metadata"),
            "verified_at": verified.format(&time::format_description::well_known::Rfc3339).map_err(ApiError::internal)?,
            "key_id": r.get::<String,_>("key_id"),
        })))
    }).transpose()
}
