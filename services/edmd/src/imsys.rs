//! Verified gateway inventory at the installation boundary.
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use gwa_events::{envelope::open_as, payload::StateChanged};
use mako_service::{ApiError, ApiResult};
use secrecy::ExposeSecret as _;
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::handler::HandlerState;

pub(crate) async fn receive(
    State(state): State<HandlerState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let publisher = state.smgw.imsys.as_ref().ok_or(ApiError::Unauthorized)?;
    let signed_id = mako_service::webhook::verify_configured_request(
        Some(publisher.signing_secret.expose_secret()),
        &headers,
        &body,
    )
    .map_err(ApiError::from)?
    .ok_or(ApiError::Unauthorized)?;
    mako_service::webhook::decode_event(&state.tenant, &body)?;
    let event = open_as(gwa_events::STATE_CHANGED, &body)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if event.source() != publisher.source || event.id() != signed_id.as_str() {
        return Err(ApiError::Unauthorized);
    }
    let id = Uuid::parse_str(event.id()).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if id.get_version_num() != 7 {
        return Err(ApiError::bad_request(
            "imsys gateway events require a UUIDv7 id",
        ));
    }
    let at = event
        .time()
        .ok_or_else(|| ApiError::bad_request("missing event time"))?;
    let at = OffsetDateTime::parse(at.as_str(), &Rfc3339)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let data: serde_json::Value = event
        .data_as()
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    static SCHEMA: std::sync::LazyLock<jsonschema::Validator> = std::sync::LazyLock::new(|| {
        let schema = serde_json::from_str(gwa_events::STATE_CHANGED.schema())
            .expect("published gateway schema is JSON");
        jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .expect("published gateway schema is valid")
    });
    if !SCHEMA.is_valid(&data) {
        return Err(ApiError::unprocessable("invalid imsys gateway state")
            .with_code("invalid_gateway_state"));
    }
    let mut reading: StateChanged = serde_json::from_value(data).map_err(ApiError::internal)?;
    let recipient = smgw_wan::parse_recipient(&reading.gateway).map_err(|_| {
        ApiError::unprocessable("invalid gateway recipient").with_code("invalid_gateway_state")
    })?;
    if reading.identification != smgw_wan::identification(&recipient) {
        return Err(
            ApiError::unprocessable("gateway recipient and DIN identification disagree")
                .with_code("invalid_gateway_state"),
        );
    }
    if event.partitionkey() != Some(format!("gateway:{}", reading.gateway).as_str()) {
        return Err(
            ApiError::unprocessable("partitionkey must identify the gateway")
                .with_code("invalid_gateway_state"),
        );
    }
    if let Some(state) = reading.state.as_mut() {
        state.meters = None;
    }
    let facts = json!(reading);
    let mut tx = state
        .repo
        .pool()
        .begin()
        .await
        .map_err(ApiError::internal)?;
    let stored: Option<bool> = sqlx::query_scalar(
        "INSERT INTO imsys_gateway_state AS prior (tenant,identification,gateway,revision,event_id,event_time,facts,source)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT (tenant,source,identification) DO UPDATE SET revision=EXCLUDED.revision,event_id=EXCLUDED.event_id,
             event_time=EXCLUDED.event_time,facts=EXCLUDED.facts
         WHERE prior.gateway=EXCLUDED.gateway AND prior.event_id<>EXCLUDED.event_id AND
            (prior.revision,prior.event_time,prior.event_id) < (EXCLUDED.revision,EXCLUDED.event_time,EXCLUDED.event_id)
         RETURNING true"
    ).bind(&state.tenant).bind(&reading.identification).bind(&reading.gateway).bind(reading.revision).bind(id).bind(at).bind(&facts).bind(event.source())
        .fetch_optional(&mut *tx).await.map_err(ApiError::internal)?;
    if stored.is_none() {
        let consistent: bool = sqlx::query_scalar("SELECT gateway=$3 AND (event_id<>$4 OR facts=$5) FROM imsys_gateway_state WHERE tenant=$1 AND identification=$2 AND source=$6")
            .bind(&state.tenant).bind(&reading.identification).bind(&reading.gateway).bind(id).bind(facts).bind(event.source()).fetch_one(&mut *tx).await.map_err(ApiError::internal)?;
        if !consistent {
            return Err(
                ApiError::conflict("gateway identity or replayed facts disagree")
                    .with_code("gateway_state_conflict"),
            );
        }
    }
    tx.commit().await.map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}
