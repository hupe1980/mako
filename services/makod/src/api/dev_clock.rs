//! Operator-controlled business time for isolated development deployments.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse as _, Response},
};
use mako_engine::{
    clock::BusinessClock,
    store_slatedb::{KvNamespace, SlateDbStore},
};
use mako_service::{ApiError, ApiResult, Json};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::{Mutex, watch};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::core::cedar_authz::CedarAuthorizer;

const CLOCK: KvNamespace = KvNamespace::new("devclock/");

/// The single writer for this store's simulated clock.
pub struct SimulatedClock {
    store: SlateDbStore,
    sender: watch::Sender<OffsetDateTime>,
    write: Mutex<()>,
}

impl SimulatedClock {
    /// Restore the previous development instant or initialise it from the configuration.
    #[must_use = "use the clock for both the store and the workers"]
    pub async fn open(store: SlateDbStore, initial: OffsetDateTime) -> anyhow::Result<Self> {
        let at = match store.kv_get(CLOCK, "now").await? {
            Some(bytes) => OffsetDateTime::parse(std::str::from_utf8(&bytes)?, &Rfc3339)?,
            None => {
                store
                    .kv_put(CLOCK, "now", initial.format(&Rfc3339)?.as_bytes())
                    .await?;
                initial
            }
        };
        let (sender, _) = watch::channel(at);
        Ok(Self {
            store,
            sender,
            write: Mutex::new(()),
        })
    }

    /// The workers subscribe to this same instant.
    pub fn clock(&self) -> BusinessClock {
        BusinessClock::Simulated(self.sender.subscribe())
    }

    async fn update(
        &self,
        next: impl FnOnce(OffsetDateTime) -> Option<OffsetDateTime>,
    ) -> ApiResult<axum::Json<ClockView>> {
        let _lock = self.write.lock().await;
        let current = *self.sender.borrow();
        let at = next(current).ok_or_else(|| {
            ApiError::unprocessable("clock advance exceeds the supported date range")
        })?;
        if at < current {
            return Err(ApiError::unprocessable(
                "the clock cannot precede its last committed instant",
            )
            .with_code("dev_clock_cannot_rewind"));
        }
        let view = ClockView::at(at)?;
        self.store
            .kv_put(CLOCK, "now", view.now.as_bytes())
            .await
            .map_err(ApiError::internal)?;
        self.sender.send_replace(at);
        Ok(axum::Json(view))
    }
}

/// A missing simulation disables every development clock route.
pub struct ClockState {
    pub simulated: Option<Arc<SimulatedClock>>,
    pub cedar: Arc<CedarAuthorizer>,
    pub tenant: String,
}

#[derive(Serialize, ToSchema)]
struct ClockView {
    now: String,
    simulated: bool,
}

impl ClockView {
    fn at(at: OffsetDateTime) -> ApiResult<Self> {
        Ok(Self {
            now: at.format(&Rfc3339).map_err(ApiError::internal)?,
            simulated: true,
        })
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SetTime {
    now: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct Advance {
    #[serde(default)]
    days: u32,
    #[serde(default)]
    hours: u32,
}

impl ClockState {
    fn enabled(&self) -> ApiResult<&SimulatedClock> {
        self.simulated
            .as_deref()
            .ok_or_else(|| ApiError::not_found("development clock is disabled"))
    }
}

pub fn routes<S: Clone + Send + Sync + 'static>(state: Arc<ClockState>) -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(read, set))
        .routes(routes!(advance))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

async fn authorize(State(state): State<Arc<ClockState>>, request: Request, next: Next) -> Response {
    if let Err(e) = state.enabled() {
        return e.into_response();
    }
    let Some(principal) = state.cedar.authenticate(request.headers()) else {
        return ApiError::Unauthorized.into_response();
    };
    if principal.name.as_ref() == "anonymous" {
        return ApiError::Unauthorized.into_response();
    }
    if !state.cedar.authorize_dev_clock(&principal, &state.tenant) {
        return ApiError::forbidden("ManageDevClock permission denied").into_response();
    }
    next.run(request).await
}

#[utoipa::path(get, path = "/api/v1/dev/clock", tag = "development", operation_id = "dev_clock",
    responses((status = 200, body = ClockView), (status = 404, description = "Development clock disabled")), security(("bearer_token" = [])))]
async fn read(State(state): State<Arc<ClockState>>) -> ApiResult<axum::Json<ClockView>> {
    Ok(axum::Json(ClockView::at(
        *state.enabled()?.sender.borrow(),
    )?))
}

#[utoipa::path(put, path = "/api/v1/dev/clock", tag = "development", operation_id = "dev_clock_set", request_body = SetTime,
    responses((status = 200, body = ClockView), (status = 422, description = "Invalid RFC 3339 instant")), security(("bearer_token" = [])))]
async fn set(
    State(state): State<Arc<ClockState>>,
    Json(body): Json<SetTime>,
) -> ApiResult<axum::Json<ClockView>> {
    let at = OffsetDateTime::parse(&body.now, &Rfc3339)
        .map_err(|_| ApiError::unprocessable("now must be an RFC 3339 instant"))?;
    state.enabled()?.update(|_| Some(at)).await
}

#[utoipa::path(post, path = "/api/v1/dev/clock/advance", tag = "development", operation_id = "dev_clock_advance", request_body = Advance,
    responses((status = 200, body = ClockView), (status = 422, description = "Unsupported advance")), security(("bearer_token" = [])))]
async fn advance(
    State(state): State<Arc<ClockState>>,
    Json(body): Json<Advance>,
) -> ApiResult<axum::Json<ClockView>> {
    let by = Duration::days(i64::from(body.days)) + Duration::hours(i64::from(body.hours));
    state.enabled()?.update(|at| at.checked_add(by)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[tokio::test]
    async fn concurrent_advances_are_durable_and_visible_to_existing_workers() {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let initial = datetime!(2026-12-11 08:00 UTC);
        let simulation = SimulatedClock::open(store.clone(), initial).await.unwrap();
        let reader = simulation.clock();
        let next = |at: OffsetDateTime| at.checked_add(Duration::hours(1));
        let (a, b) = tokio::join!(simulation.update(next), simulation.update(next));
        let _ = a.unwrap();
        let _ = b.unwrap();
        assert_eq!(reader.now(), initial + Duration::hours(2));
        assert!(simulation.update(|_| Some(initial)).await.is_err());
        let reopened = SimulatedClock::open(store, initial).await.unwrap();
        assert_eq!(reopened.clock().now(), reader.now());
    }
}
