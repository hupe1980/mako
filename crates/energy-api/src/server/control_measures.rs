//! Axum server for the Control Measures API v1.
//!
//! Implement [`ControlMeasuresHandler`] on your service state and call
//! [`verified_router`] to get an [`axum::Router`].
//!
//! ## Endpoint ownership
//!
//! The same [`ControlMeasuresHandler`] trait covers both sides of the exchange:
//! - **MSB** implements `on_konfiguration` / `on_initial_zustand` (receives commands).
//! - **NB/LF** implements the six response/info handlers (receives callbacks).
//!
//! Unimplemented methods default to returning `501 Not Implemented`.

mod verified;
pub use verified::verified_router;

use std::future::Future;
use std::sync::Arc;

use axum::extract::{FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Router, routing};
use serde::Deserialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::error::Error;
use crate::models::electricity::{
    CommandControl, CommandRegular, LocationId, NeloId, PreliminaryStatePositive, ReasonNegative,
    SrId, StateNegative, StatePositive, StateUnknown,
};

// ── Handler trait ─────────────────────────────────────────────────────────────

/// Business-logic callbacks for the Control Measures API v1.
///
/// All methods have a default implementation that returns
/// `501 Not Implemented`, so implementors only need to override the
/// endpoints relevant to their role.
pub trait ControlMeasuresHandler: Send + Sync + 'static {
    // MSB side — receives commands from NB/LF

    /// `POST /[Post]/steuerbefehl/konfiguration/` — MSB receives a power-value
    /// control command.
    fn on_konfiguration(
        &self,
        _meta: RequestMeta,
        _location_id: LocationId,
        _command: CommandControl,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/initialZustand/` — MSB receives a reset command.
    fn on_initial_zustand(
        &self,
        _meta: RequestMeta,
        _location_id: LocationId,
        _command: CommandRegular,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    // NB/LF side — receives response/info callbacks from MSB

    /// `POST /[Post]/steuerbefehl/vorlaeufigePositiveAntwort/`
    fn on_vorlaeufigepositiveantwort(
        &self,
        _meta: RequestMeta,
        _reference_id: String,
        _location_id: LocationId,
        _state: PreliminaryStatePositive,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/vorlaeufigeNegativeAntwort/`
    fn on_vorlaeufige_negative_antwort(
        &self,
        _meta: RequestMeta,
        _reference_id: String,
        _location_id: LocationId,
        _state: StateNegative,
        _reason: ReasonNegative,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/positiveAntwort/`
    fn on_positive_antwort(
        &self,
        _meta: RequestMeta,
        _reference_id: String,
        _location_id: LocationId,
        _state: StatePositive,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/negativeAntwort/`
    fn on_negative_antwort(
        &self,
        _meta: RequestMeta,
        _reference_id: String,
        _location_id: LocationId,
        _state: StateNegative,
        _reason: ReasonNegative,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/informationAnweisung/`
    fn on_information_anweisung(
        &self,
        _meta: RequestMeta,
        _reference_id: String,
        _location_id: LocationId,
        _state: StateUnknown,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }

    /// `POST /[Post]/steuerbefehl/information/`
    fn on_information(
        &self,
        _meta: RequestMeta,
        _location_id: LocationId,
        _partner_id: i64,
        _command_control: Option<CommandControl>,
        _command_regular: Option<CommandRegular>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async {
            Err(Error::Http {
                status: 501,
                body: "not implemented".into(),
            })
        }
    }
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Mount the routes behind an existing content-signature verifier. For a standalone receiver use [`verified_router`].
pub fn router_behind_verifier<S>(state: Arc<S>) -> Router
where
    S: ControlMeasuresHandler,
{
    routes(state).route_layer(middleware::from_fn(empty_body))
}

fn routes<S: ControlMeasuresHandler>(state: Arc<S>) -> Router {
    Router::new()
        .route(
            "/[Post]/steuerbefehl/konfiguration/",
            routing::post(handle_konfiguration::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/initialZustand/",
            routing::post(handle_initial_zustand::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/vorlaeufigePositiveAntwort/",
            routing::post(handle_vorlaeufigepositiveantwort::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/vorlaeufigeNegativeAntwort/",
            routing::post(handle_vorlaeufige_negative_antwort::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/positiveAntwort/",
            routing::post(handle_positive_antwort::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/negativeAntwort/",
            routing::post(handle_negative_antwort::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/informationAnweisung/",
            routing::post(handle_information_anweisung::<S>),
        )
        .route(
            "/[Post]/steuerbefehl/information/",
            routing::post(handle_information::<S>),
        )
        .with_state(state)
}

// ── Query / header extractors ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct KonfigurationQuery {
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "commandControl")]
    command_control: String,
}

#[derive(Deserialize)]
struct InitialZustandQuery {
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "commandRegular")]
    command_regular: String,
}

#[derive(Deserialize)]
struct NegativeResponseQuery {
    #[serde(rename = "referenceId")]
    reference_id: String,
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "resultNegative")]
    result_negative: String,
}

#[derive(Deserialize)]
struct PositiveResponseQuery {
    #[serde(rename = "referenceId")]
    reference_id: String,
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "resultPositive")]
    result_positive: String,
}

#[derive(Deserialize)]
struct PreliminaryPositiveQuery {
    #[serde(rename = "referenceId")]
    reference_id: String,
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "preliminaryResultPositive")]
    preliminary_result: String,
}

#[derive(Deserialize)]
struct InformationAnweisungQuery {
    #[serde(rename = "referenceId")]
    reference_id: String,
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "stateUnknown")]
    state_unknown: String,
}

#[derive(Deserialize)]
struct InformationQuery {
    #[serde(rename = "locationId")]
    location_id: String,
    #[serde(rename = "partnerId")]
    partner_id: i64,
    #[serde(rename = "commandControl")]
    command_control: Option<String>,
    #[serde(rename = "commandRegular")]
    command_regular: Option<String>,
}

// ── Handlers ──────────────────────────────────────────────────────────────────

pub use crate::models::electricity::RequestMeta;

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(value)
}

impl<S: Send + Sync> FromRequestParts<S> for RequestMeta {
    type Rejection = StatusCode;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let id = |name| {
            one_header(&parts.headers, name)?
                .map(Uuid::parse_str)
                .transpose()
                .map_err(|_| StatusCode::BAD_REQUEST)
        };
        Ok(Self {
            transaction_id: id("transactionId")?.ok_or(StatusCode::BAD_REQUEST)?,
            initial_transaction_id: id("initialTransactionId")?,
            creation_date_time: OffsetDateTime::parse(
                one_header(&parts.headers, "creationDateTime")?.ok_or(StatusCode::BAD_REQUEST)?,
                &Rfc3339,
            )
            .map_err(|_| StatusCode::BAD_REQUEST)?,
        })
    }
}

async fn empty_body(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get(axum::http::header::CONTENT_LENGTH)
        .is_some_and(|v| v.as_bytes() != b"0")
        || axum::body::to_bytes(body, 0).await.is_err()
    {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    next.run(Request::from_parts(parts, axum::body::Body::empty()))
        .await
}

/// Parse a path segment into a [`LocationId`].
///
/// Both identifiers carry an ASCII-Verfahren check digit, so a malformed value
/// is rejected here rather than reaching the handler. `E…` is a Netzlokation and
/// `C…` a Steuerbare Ressource; anything else, or a failed check digit, is a
/// client error.
fn parse_location(s: &str) -> Result<LocationId, crate::Error> {
    if s.starts_with('E') {
        NeloId::new(s)
            .map(LocationId::NetworkLocation)
            .map_err(|e| crate::Error::InvalidIdentifier(format!("invalid NeLo-ID `{s}`: {e}")))
    } else {
        SrId::new(s)
            .map(LocationId::ControllableResource)
            .map_err(|e| crate::Error::InvalidIdentifier(format!("invalid SR-ID `{s}`: {e}")))
    }
}

async fn handle_konfiguration<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<KonfigurationQuery>,
) -> Response {
    let command: CommandControl = match serde_json::from_str(&q.command_control) {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc.on_konfiguration(meta, location, command).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_initial_zustand<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<InitialZustandQuery>,
) -> Response {
    let command: CommandRegular = match serde_json::from_str(&q.command_regular) {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc.on_initial_zustand(meta, location, command).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_vorlaeufigepositiveantwort<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<PreliminaryPositiveQuery>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        preliminary_state_positive: PreliminaryStatePositive,
    }
    let body: Body = match serde_json::from_str(&q.preliminary_result) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_vorlaeufigepositiveantwort(
            meta,
            q.reference_id,
            location,
            body.preliminary_state_positive,
        )
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_vorlaeufige_negative_antwort<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<NegativeResponseQuery>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        state_negative: StateNegative,
        reason_negative: ReasonNegative,
    }
    let body: Body = match serde_json::from_str(&q.result_negative) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_vorlaeufige_negative_antwort(
            meta,
            q.reference_id,
            location,
            body.state_negative,
            body.reason_negative,
        )
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_positive_antwort<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<PositiveResponseQuery>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        state_positive: StatePositive,
    }
    let body: Body = match serde_json::from_str(&q.result_positive) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_positive_antwort(meta, q.reference_id, location, body.state_positive)
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_negative_antwort<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<NegativeResponseQuery>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        state_negative: StateNegative,
        reason_negative: ReasonNegative,
    }
    let body: Body = match serde_json::from_str(&q.result_negative) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_negative_antwort(
            meta,
            q.reference_id,
            location,
            body.state_negative,
            body.reason_negative,
        )
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_information_anweisung<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<InformationAnweisungQuery>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        state_unknown: StateUnknown,
    }
    let body: Body = match serde_json::from_str(&q.state_unknown) {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_information_anweisung(meta, q.reference_id, location, body.state_unknown)
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

async fn handle_information<S: ControlMeasuresHandler>(
    State(svc): State<Arc<S>>,
    meta: RequestMeta,
    Query(q): Query<InformationQuery>,
) -> Response {
    let command_control: Option<CommandControl> = match q
        .command_control
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let command_regular: Option<CommandRegular> = match q
        .command_regular
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let location = match parse_location(&q.location_id) {
        Ok(l) => l,
        Err(e) => return handler_error(e),
    };
    match svc
        .on_information(
            meta,
            location,
            q.partner_id,
            command_control,
            command_regular,
        )
        .await
    {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => handler_error(e),
    }
}

fn handler_error(e: Error) -> Response {
    match e {
        Error::InvalidIdentifier(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
        Error::Http { status, body } => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            body,
        )
            .into_response(),
        other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()).into_response(),
    }
}
