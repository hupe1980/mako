//! A push key binds one tenant, MaLo, ingest door and typed request.
//! An unfinished delivery can be resumed with identical content. Only the first
//! transaction that changes it to committed enqueues its notifications.

use axum::response::{IntoResponse as _, Response};
use mako_service::ApiError;
use serde_json::Value;
use time::OffsetDateTime;

/// Hash the typed request so JSON whitespace and object key order do not affect retries.
#[must_use = "the request digest binds the session to its delivery"]
pub(crate) fn fingerprint(
    tenant: &str,
    malo_id: &str,
    door: &str,
    request: &impl serde::Serialize,
) -> Result<String, ApiError> {
    use sha2::{Digest as _, Sha256};
    let bytes =
        serde_json::to_vec(&(tenant, malo_id, door, request)).map_err(ApiError::internal)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// Identity of one push session.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Session<'a> {
    pub tenant: &'a str,
    pub session_id: &'a str,
    pub request_sha256: &'a str,
    pub malo_id: &'a str,
    /// `direct_push_sessions.source` — the door the readings arrived through.
    pub source: &'a str,
}

/// What a [`claim`] found.
#[derive(Debug)]
pub(crate) enum Claim {
    /// First receipt instant, shared by every attempt at this delivery.
    Pending(OffsetDateTime),
    /// A previous request finished it — replay its recorded result.
    Committed {
        interval_count: i32,
        quality_summary: Option<Value>,
    },
    /// The key is bound to a different request.
    Conflict,
}

/// Claim `session` for this request.
///
/// # Errors
///
/// Returns the `sqlx::Error` unchanged. A failed claim is **not** evidence that
/// the session is new, so a door must refuse rather than ingest.
pub(crate) async fn claim(pool: &sqlx::PgPool, session: Session<'_>) -> Result<Claim, sqlx::Error> {
    let claimed: Option<OffsetDateTime> = sqlx::query_scalar(
        r"INSERT INTO direct_push_sessions (session_id, malo_id, source, status, tenant, request_sha256)
          VALUES ($1, $2, $3, 'partial', $4, $5)
          ON CONFLICT (tenant, session_id) DO NOTHING
          RETURNING created_at",
    )
    .bind(session.session_id)
    .bind(session.malo_id)
    .bind(session.source)
    .bind(session.tenant)
    .bind(session.request_sha256)
    .fetch_optional(pool)
    .await?;
    if let Some(arrival) = claimed {
        return Ok(Claim::Pending(arrival));
    }

    let row: (String, String, i32, Option<Value>, OffsetDateTime) = sqlx::query_as(
        r"SELECT request_sha256, status, interval_count, quality_summary, created_at
            FROM direct_push_sessions
           WHERE tenant = $1 AND session_id = $2",
    )
    .bind(session.tenant)
    .bind(session.session_id)
    .fetch_one(pool)
    .await?;

    let (recorded_digest, status, interval_count, quality_summary, arrival) = row;
    if recorded_digest != session.request_sha256 {
        return Ok(Claim::Conflict);
    }
    if status == "committed" {
        return Ok(Claim::Committed {
            interval_count,
            quality_summary,
        });
    }
    Ok(Claim::Pending(arrival))
}

/// What [`commit`] records beside the session's identity.
#[derive(Debug, Default)]
pub(crate) struct Committed<'a> {
    pub zsg_audit: &'a [crate::domain::ZsgConversionEntry],
    pub obis_code: Option<&'a str>,
    pub interval_count: i32,
    pub period_from: Option<OffsetDateTime>,
    pub period_to: Option<OffsetDateTime>,
    pub quality_summary: Option<Value>,
    /// IoT door only — the undecoded uplink frame and its provenance.
    pub raw_payload: Option<&'a str>,
    pub transport: Option<&'a str>,
    pub device_id: Option<&'a str>,
}

/// Commit the first successful receipt with its conversion audit and outbound events.
pub(crate) async fn commit(
    pool: &sqlx::PgPool,
    session: Session<'_>,
    c: Committed<'_>,
    events: &[Option<mako_service::CloudEvent>],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        r"UPDATE direct_push_sessions
             SET status          = 'committed',
                 obis_code       = COALESCE($3, obis_code),
                 interval_count  = $4,
                 period_from     = $5,
                 period_to       = $6,
                 quality_summary = COALESCE($7, quality_summary),
                 raw_payload     = COALESCE($8, raw_payload),
                 transport       = COALESCE($9, transport),
                 device_id       = COALESCE($10, device_id)
           WHERE tenant = $1 AND session_id = $2 AND status = 'partial' AND request_sha256 = $11",
    )
    .bind(session.tenant)
    .bind(session.session_id)
    .bind(c.obis_code)
    .bind(c.interval_count)
    .bind(c.period_from)
    .bind(c.period_to)
    .bind(c.quality_summary)
    .bind(c.raw_payload)
    .bind(c.transport)
    .bind(c.device_id)
    .bind(session.request_sha256)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 1 {
        for e in c.zsg_audit {
            sqlx::query(
                r"INSERT INTO zsg_conversion_log
                      (tenant, malo_id, obis_code_norm, span_from, span_to, outcome,
                       previous_value, current_value, delta, register_capacity, session_id)
                  VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
            )
            .bind(&e.tenant)
            .bind(&e.malo_id)
            .bind(&e.obis_code_norm)
            .bind(e.span_from)
            .bind(e.span_to)
            .bind(e.outcome)
            .bind(e.previous_value)
            .bind(e.current_value)
            .bind(e.delta)
            .bind(e.register_capacity)
            .bind(&e.session_id)
            .execute(&mut *tx)
            .await?;
        }
        for event in events.iter().flatten() {
            crate::outbox::emit_tx(&mut tx, event).await?;
        }
    } else {
        // A concurrent identical commit can finish first. An erased or replaced claim
        // carries no such evidence and must not be reported as a successful replay.
        sqlx::query(
            "SELECT 1 FROM direct_push_sessions WHERE tenant = $1 AND session_id = $2
             AND request_sha256 = $3 AND status = 'committed'",
        )
        .bind(session.tenant)
        .bind(session.session_id)
        .bind(session.request_sha256)
        .fetch_one(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// The response a door owes when it cannot establish whether a session is new.
///
/// A database failure is this service's: a `500` with an `error_id`, which the
/// emitter retries like any 5xx, and the database's text only in the log.
pub(crate) fn unverifiable(malo_id: &str, door: &str, e: &sqlx::Error) -> Response {
    ApiError::internal(anyhow::anyhow!(
        "{door}: could not verify whether push session for MaLo {malo_id} was already \
         committed: {e}"
    ))
    .into_response()
}

pub(crate) fn conflict() -> Response {
    ApiError::conflict("session_id is bound to different readings or a different ingest door")
        .with_code("push_session_conflict")
        .into_response()
}

/// The response a door owes when the commit record could not be written.
///
/// The retry uses the same delivery order and can complete the missing receipt.
pub(crate) fn commit_failed(session: Session<'_>, e: &sqlx::Error) -> Response {
    let malo_id = session.malo_id;
    let door = session.source;
    ApiError::internal(anyhow::anyhow!(
        "{door}: readings for MaLo {malo_id} were stored but the push session could not be \
         committed; a retry with the same session_id is safe: {e}"
    ))
    .with_fields(serde_json::json!({ "session_id": session.session_id }))
    .into_response()
}
