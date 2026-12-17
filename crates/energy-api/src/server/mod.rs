//! Server (handler trait + axum router) implementations for the electricity APIs.
//!
//! These are the **Netzbetreiber / MSB** side — services that implement the
//! electricity market API endpoints.
//!
//! | Module               | Implements                               |
//! |----------------------|------------------------------------------|
//! | [`control_measures`] | MSB endpoint (konfiguration / initialZustand) + NB/LF endpoint (all responses) |
//! | [`malo_ident`]       | NB endpoint (MaLo-ID request handler)    |
//! | [`wim_order`]        | MSB endpoint (iMS Anmeldung) + NB endpoint (Bestätigung / Ablehnung) |

pub mod control_measures;
pub mod malo_ident;
pub mod wim_order;

use crate::models::electricity::RequestMeta;
use axum::extract::{FromRequestParts, Request};
use axum::http::{HeaderMap, StatusCode, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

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
        let transaction_id = id("transactionId")?.ok_or(StatusCode::BAD_REQUEST)?;
        let initial_transaction_id = id("initialTransactionId")?;
        // API-Guideline 1.0b §3.4.1 pp. 11–12 assigns a fresh UUID to every retry.
        if transaction_id.is_nil()
            || initial_transaction_id.is_some_and(|id| id.is_nil() || id == transaction_id)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Self {
            transaction_id,
            initial_transaction_id,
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
