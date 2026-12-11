//! Authorized retrieval of the complete interchange identified by a market message notice.

use crate::commands_api::CommandsApiState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, header},
};
use mako_service::{ApiError, ApiResult};
use std::sync::Arc;
use utoipa_axum::{router::OpenApiRouter, routes};

pub fn routes<S: Clone + Send + Sync + 'static>(state: Arc<CommandsApiState>) -> OpenApiRouter<S> {
    OpenApiRouter::new().routes(routes!(read)).with_state(state)
}

#[utoipa::path(get, path = "/api/v1/market-messages/{archive_id}", tag = "market messages", operation_id = "read_market_interchange",
    params(("archive_id" = String, Path, description = "Archive reference carried by a message notice")),
    responses((status = 200, content_type = "application/edifact", body = Vec<u8>), (status = 404, description = "Unknown archive reference")),
    security(("bearer_token" = [])))]
async fn read(
    State(state): State<Arc<CommandsApiState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<impl axum::response::IntoResponse> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .filter(|i| i.name.as_ref() != "anonymous")
        .ok_or(ApiError::Unauthorized)?;
    if !state
        .cedar
        .authorize_market_message(&identity, &state.tenant)
    {
        return Err(ApiError::forbidden("ReadMarketMessage permission denied"));
    }
    let wire = crate::transport::message_evidence::raw(&state.store, state.tenant_id, &id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("market interchange not found"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/edifact"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        wire,
    ))
}
