//! Admin REST API for trading-partner master-data management.
//!
//! Mounted on the **existing `--http-addr` port** under `/admin/partners/`.
//! Protected by the same bearer token as `POST /edifact`.
//!
//! # ⚠️ Security
//!
//! This router **must never** be mounted on the public BDEW API-Webdienste
//! port (`--api-webdienste-addr`). Only the admin port is allowed. Restrict
//! network access to trusted ERP hosts via firewall rules or VPC subnets.
//!
//! # Endpoints
//!
//! | Method | Path | Description |
//! |--------|------|-------------|
//! | `GET` | `/admin/partners` | List all partners for the tenant |
//! | `GET` | `/admin/partners/{mp_id}` | Retrieve a single partner record |
//! | `PUT` | `/admin/partners/{mp_id}` | Create or update a partner record |
//! | `DELETE` | `/admin/partners/{mp_id}` | Remove a partner record |
//! | `POST` | `/admin/partners/import` | Import from raw PARTIN EDIFACT |
//!
//! # Bootstrap flow
//!
//! On startup `main.rs` calls [`seed_from_config`] to populate the store from
//! the `[as4] partners = ["MP-ID=URL", …]` config list.  Individual records can
//! then be updated at runtime via `PUT` or via inbound PARTIN messages that
//! trigger the `POST /admin/partners/import` endpoint.
//!
//! # PARTIN import
//!
//! `POST /admin/partners/import` accepts a raw EDIFACT interchange
//! (`Content-Type: text/plain; charset=utf-8`).  The body is parsed as a
//! PARTIN message using [`edi_energy::Platform`]; each participating party
//! is extracted and upserted into the `PartnerStore`.

use mako_service::{ApiError, ApiResult};
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    routing::{delete, get, post, put},
};
use edi_energy::{AnyMessage, Platform};
use mako_engine::{
    ids::TenantId,
    partner::{PartnerRecord, PartnerStore as _},
    store_slatedb::SlateDbPartnerStore,
    types::MarktpartnerCode,
};
use mako_service::Json;
use serde::Serialize;
use tracing::info;
use utoipa::ToSchema;

use crate::cedar_authz::{CedarAuthorizer, MakoAction, PartnerResource};

// ── State ─────────────────────────────────────────────────────────────────────

/// Shared state for the partner admin API.
pub struct PartnerAdminState {
    pub store: SlateDbPartnerStore,
    pub tenant_id: TenantId,
    /// Cedar-based authorization engine.
    pub cedar: Arc<CedarAuthorizer>,
    /// Shared EDIFACT platform for parsing PARTIN interchanges submitted to
    /// `POST /admin/partners/import`.
    pub platform: Arc<Platform>,
}

// ── Request / response types ──────────────────────────────────────────────────

// The `PUT /admin/partners/{mp_id}` body **is** a [`PartnerRecord`] — the
// body's own `mp_id` must match the `{mp_id}` path parameter, and a mismatch is
// rejected with `400`.
//
// No wrapper flattens it: `serde` forbids `deny_unknown_fields` beside
// `flatten`, and a `deny_unknown_fields` on the *inner* type sees the outer's
// leftovers, so one field added to a wrapper fails every request at run time.

#[derive(Serialize, ToSchema)]
pub(crate) struct PartnerResponse {
    #[schema(value_type = Object)]
    #[serde(flatten)]
    record: PartnerRecord,
    updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ListResponse {
    #[schema(value_type = Vec<Object>)]
    partners: Vec<PartnerRecord>,
    count: usize,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PartnerDeleteResponse {
    #[schema(example = "9904829000001")]
    mp_id: String,
    deleted: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ImportResponse {
    /// Number of PARTIN records successfully upserted.
    #[schema(example = 3)]
    upserted: usize,
    /// Number of PARTIN messages that had no extractable MP-ID.
    #[schema(example = 0)]
    skipped: usize,
    /// MP-IDs that were upserted.
    glns: Vec<String>,
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build the axum [`Router`] for the partner admin API.
///
/// Mount this on the admin port (same as `--http-addr`) — the
/// `/admin/partners/` prefix is already part of the route definitions.
pub fn router(state: Arc<PartnerAdminState>) -> Router {
    Router::new()
        .route("/admin/partners", get(handle_list))
        .route("/admin/partners/import", post(handle_import))
        .route("/admin/partners/{mp_id}", get(handle_get))
        .route("/admin/partners/{mp_id}", put(handle_put))
        .route("/admin/partners/{mp_id}", delete(handle_delete))
        .with_state(state)
}

// ── Auth helper ───────────────────────────────────────────────────────────────

/// A store failure: logged under an `error_id`, answered without its text.
fn internal_error(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(anyhow::anyhow!("partner admin API: {e}"))
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// `GET /admin/partners` — list all partner records for this tenant.
#[utoipa::path(
    get,
    path = "/admin/partners",
    tag = "admin",
    extensions(("x-mcp" = json!({"tool":"list_partners","level":"read","manual":true}))),
    responses(
        (status = 200, description = "List of partners", body = ListResponse),
        (status = 401, description = "Missing or invalid bearer token"),
    ),
    security((), ("bearer_token" = []))
)]
pub(crate) async fn handle_list(
    headers: HeaderMap,
    State(state): State<Arc<PartnerAdminState>>,
) -> ApiResult<Json<ListResponse>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    if !state.cedar.authorize_partner(
        &identity,
        MakoAction::AdminPartnerRead,
        &PartnerResource {
            tenant: &state.tenant_id.to_string(),
            mp_id: None,
        },
    ) {
        return Err(ApiError::Forbidden);
    }
    let partners = state
        .store
        .list(state.tenant_id)
        .await
        .map_err(internal_error)?;
    let count = partners.len();
    Ok(Json(ListResponse { partners, count }))
}

/// `GET /admin/partners/{mp_id}` — retrieve a single partner record.
#[utoipa::path(
    get,
    path = "/admin/partners/{mp_id}",
    operation_id = "get_partner",
    tag = "admin",
    params(("mp_id" = String, Path, description = "Marktpartner-ID")),
    extensions(("x-mcp" = json!({"tool":"get_partner","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Partner record", body = PartnerResponse),
        (status = 401, description = "Missing or invalid bearer token"),
        (status = 404, description = "Partner not found"),
    ),
    security((), ("bearer_token" = []))
)]
pub(crate) async fn handle_get(
    headers: HeaderMap,
    State(state): State<Arc<PartnerAdminState>>,
    Path(mp_id_str): Path<String>,
) -> ApiResult<Json<PartnerResponse>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    if !state.cedar.authorize_partner(
        &identity,
        MakoAction::AdminPartnerRead,
        &PartnerResource {
            tenant: &state.tenant_id.to_string(),
            mp_id: Some(&mp_id_str),
        },
    ) {
        return Err(ApiError::Forbidden);
    }
    let mp_id = MarktpartnerCode::from(mp_id_str.as_str());
    let record = state
        .store
        .get(state.tenant_id, &mp_id)
        .await
        .map_err(internal_error)?
        .ok_or(ApiError::NotFound)?;
    let updated_at = record.updated_at.to_string();
    Ok(Json(PartnerResponse { record, updated_at }))
}

/// Reject a record whose delivery channels are not on a secure transport.
///
/// # Why this is here
///
/// The AS4 endpoint (`AK`/`AS4`) and the API-Webdienste callback (`AW`) are
/// the two channels `makod` *sends to*. The preflight refuses a configured
/// `--as4-partner` on plain `http://`, and the Verzeichnisdienst worker refuses
/// a discovered one — but this endpoint wrote whatever it was given straight to
/// the store, so the runtime path bypassed the rule the configuration path
/// enforces. What travels an `AW` channel is a `MaloIdentResultPositive`: the
/// Marktlokation, its postal address and its NB/MSB assignment.
///
/// Non-delivery channels (`EM` e-mail, `TE` telephone, `FX`) are contact data
/// from PARTIN and are left alone — they are not URLs.
fn insecure_delivery_channel(record: &PartnerRecord) -> Option<(&str, &str)> {
    record
        .channels
        .iter()
        .find(|c| crate::preflight::is_insecure_delivery_channel(&c.qualifier, &c.address))
        .map(|c| (c.qualifier.as_ref(), c.address.as_ref()))
}

/// `PUT /admin/partners/{mp_id}` — create or update a partner record.
///
/// The `gln` in the path must match `record.mp_id` in the body; a mismatch is
/// rejected with `400 Bad Request`.
#[utoipa::path(
    put,
    path = "/admin/partners/{mp_id}",
    operation_id = "put_partner",
    tag = "admin",
    params(("mp_id" = String, Path, description = "Marktpartner-ID")),
    request_body(content = Object, description = "A full `PartnerRecord`", content_type = "application/json"),
    responses(
        (status = 200, description = "Upserted", body = PartnerResponse),
        (status = 400, description = "MP-ID mismatch"),
        (status = 401, description = "Missing or invalid bearer token"),
    ),
    security((), ("bearer_token" = []))
)]
pub(crate) async fn handle_put(
    headers: HeaderMap,
    State(state): State<Arc<PartnerAdminState>>,
    Path(mp_id_str): Path<String>,
    Json(record): Json<PartnerRecord>,
) -> ApiResult<Json<PartnerResponse>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    if !state.cedar.authorize_partner(
        &identity,
        MakoAction::AdminPartnerWrite,
        &PartnerResource {
            tenant: &state.tenant_id.to_string(),
            mp_id: Some(&mp_id_str),
        },
    ) {
        return Err(ApiError::Forbidden);
    }
    let path_gln = MarktpartnerCode::from(mp_id_str.as_str());
    if record.mp_id != path_gln {
        return Err(ApiError::bad_request(format!(
            "MP-ID in path ({path_gln}) does not match MP-ID in body ({})",
            record.mp_id
        )));
    }
    if let Some((qualifier, address)) = insecure_delivery_channel(&record) {
        return Err(ApiError::bad_request(format!(
            "channel {qualifier:?} address {address:?} must be an https:// URL. makod \
             delivers regulated messages and MaLo-ID callbacks over this channel; the \
             configuration path already refuses a plaintext endpoint and this one does too."
        )));
    }
    // `updated_at` is when *we* wrote the record, so the server stamps it. A
    // client-supplied value would also be read back by `merge_from_partin`,
    // which carries it forward on every PARTIN merge.
    let mut record = record;
    record.updated_at = time::OffsetDateTime::now_utc();
    state
        .store
        .upsert(state.tenant_id, &record)
        .await
        .map_err(internal_error)?;
    info!(mp_id = %path_gln, tenant = %state.tenant_id, "partner upserted via admin API");
    let updated_at = record.updated_at.to_string();
    Ok(Json(PartnerResponse { record, updated_at }))
}

/// `DELETE /admin/partners/{mp_id}` — remove a partner record.
#[utoipa::path(
    delete,
    path = "/admin/partners/{mp_id}",
    operation_id = "delete_partner",
    tag = "admin",
    params(("mp_id" = String, Path, description = "Marktpartner-ID")),
    responses(
        (status = 200, description = "Deletion result", body = PartnerDeleteResponse),
        (status = 401, description = "Missing or invalid bearer token"),
    ),
    security((), ("bearer_token" = []))
)]
pub(crate) async fn handle_delete(
    headers: HeaderMap,
    State(state): State<Arc<PartnerAdminState>>,
    Path(mp_id_str): Path<String>,
) -> ApiResult<Json<PartnerDeleteResponse>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    if !state.cedar.authorize_partner(
        &identity,
        MakoAction::AdminPartnerDelete,
        &PartnerResource {
            tenant: &state.tenant_id.to_string(),
            mp_id: Some(&mp_id_str),
        },
    ) {
        return Err(ApiError::Forbidden);
    }
    let mp_id = MarktpartnerCode::from(mp_id_str.as_str());
    state
        .store
        .remove(state.tenant_id, &mp_id)
        .await
        .map_err(internal_error)?;
    info!(%mp_id, tenant = %state.tenant_id, "partner removed via admin API");
    Ok(Json(PartnerDeleteResponse {
        mp_id: mp_id.to_string(),
        deleted: true,
    }))
}

/// `POST /admin/partners/import` — import partners from a raw PARTIN EDIFACT
/// interchange.
///
/// Accepts a raw EDIFACT interchange (`Content-Type: text/plain; charset=utf-8`
/// or `application/edifact`). Each PARTIN message in the interchange is parsed,
/// the sender's communication data (MP-ID, AS4 endpoint, email, phone) is
/// extracted, and the result is upserted into the [`PartnerStore`].
///
/// This endpoint is idempotent — reimporting the same interchange is safe and
/// will update existing records according to the `valid_from` merge rules of
/// [`PartnerRecord::merge_from_partin`].
///
/// Returns a JSON summary of how many records were upserted/skipped.
#[utoipa::path(
    post,
    path = "/admin/partners/import",
    tag = "admin",
    request_body(content = String, description = "Raw EDIFACT PARTIN interchange", content_type = "text/plain; charset=utf-8"),
    responses(
        (status = 200, description = "Import result", body = ImportResponse),
        (status = 400, description = "Empty body"),
        (status = 401, description = "Missing or invalid bearer token"),
        (status = 422, description = "EDIFACT parse error"),
    ),
    security((), ("bearer_token" = []))
)]
pub(crate) async fn handle_import(
    headers: HeaderMap,
    State(state): State<Arc<PartnerAdminState>>,
    body: Bytes,
) -> ApiResult<Json<ImportResponse>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    if !state.cedar.authorize_partner(
        &identity,
        MakoAction::AdminPartnerImport,
        &PartnerResource {
            tenant: &state.tenant_id.to_string(),
            mp_id: None,
        },
    ) {
        return Err(ApiError::Forbidden);
    }
    if body.is_empty() {
        return Err(ApiError::bad_request("request body is empty"));
    }

    let mut upserted = 0usize;
    let mut skipped = 0usize;
    let mut glns = Vec::new();

    for result in state
        .platform
        .parse_interchange(std::io::Cursor::new(&body[..]))
    {
        let msg = match result {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "PARTIN import: parse error — skipping message");
                skipped += 1;
                continue;
            }
        };
        if matches!(&msg, AnyMessage::Partin(_))
            && (!crate::adapters::ahb_verdict(&msg).0
                || crate::adapters::message_parties(&msg).is_none())
        {
            skipped += 1;
            continue;
        }
        if let AnyMessage::Partin(partin) = msg {
            match crate::edifact_api::partin_to_partner_record(
                &partin,
                time::OffsetDateTime::now_utc(),
            ) {
                Some(record) => {
                    let mp_id_str = record.mp_id.to_string();
                    match state.store.upsert(state.tenant_id, &record).await {
                        Ok(()) => {
                            info!(mp_id = %mp_id_str, "PARTIN import: partner upserted");
                            glns.push(mp_id_str);
                            upserted += 1;
                        }
                        Err(e) => {
                            tracing::warn!(mp_id = %mp_id_str, error = %e, "PARTIN import: upsert failed");
                            skipped += 1;
                        }
                    }
                }
                None => {
                    tracing::debug!(
                        "PARTIN import: sender, application case or validity start unavailable"
                    );
                    skipped += 1;
                }
            }
        } else {
            // Non-PARTIN message in interchange — ignore
            skipped += 1;
        }
    }

    Ok(Json(ImportResponse {
        upserted,
        skipped,
        glns,
    }))
}

// ── Bootstrap helper ──────────────────────────────────────────────────────────

/// Seed the partner store from `[as4] partners = ["MP-ID=URL", …]` config pairs.
///
/// Called once at daemon startup before the HTTP server begins serving.
/// Records created here carry only a MP-ID and an AS4 endpoint URL; they are
/// upgraded in-place when the partner later sends a PARTIN message.
///
/// # Errors
///
/// Returns an error if a config pair is malformed or if a store write fails.
pub async fn seed_from_config(
    store: &SlateDbPartnerStore,
    tenant_id: TenantId,
    pairs: &[String],
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use mako_engine::partner::PartnerStore as _;

    let records = PartnerRecord::from_cli_pairs(pairs).context("parsing [as4] partners config")?;

    for record in &records {
        store
            .upsert(tenant_id, record)
            .await
            .with_context(|| format!("seeding partner {}", record.mp_id))?;
    }

    if !records.is_empty() {
        info!(
            count  = records.len(),
            tenant = %tenant_id,
            "seeded partner store from config"
        );
    }
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod channel_security_tests {
    use super::insecure_delivery_channel;
    use mako_engine::partner::{CommunicationChannel, PartnerRecord};
    use mako_engine::types::MarktpartnerCode;

    fn record(channels: Vec<CommunicationChannel>) -> PartnerRecord {
        PartnerRecord {
            mp_id: MarktpartnerCode::new("9900001000002"),
            display_name: None,
            channels,
            roles: Vec::new(),
            sector: None,
            valid_from: None,
            contacts: Vec::new(),
            country_code: None,
            updated_at: time::OffsetDateTime::now_utc(),
        }
    }

    /// The preflight refuses a configured `--as4-partner` on plain `http://`.
    /// This endpoint wrote whatever it was handed, so the rule held on the
    /// configuration path and not on the runtime one.
    #[test]
    fn a_plaintext_as4_endpoint_is_refused() {
        let r = record(vec![CommunicationChannel::new(
            "AK",
            "http://partner.example/as4/inbox",
        )]);
        assert_eq!(
            insecure_delivery_channel(&r),
            Some(("AK", "http://partner.example/as4/inbox"))
        );
    }

    /// The `AW` channel is where a `MaLoIdentResultPositive` goes — the
    /// Marktlokation, its postal address and its NB/MSB assignment.
    #[test]
    fn a_plaintext_api_webdienste_callback_is_refused() {
        let r = record(vec![CommunicationChannel::api_webdienste(
            "http://lf.example/maloId/",
        )]);
        assert!(insecure_delivery_channel(&r).is_some());
    }

    #[test]
    fn https_delivery_channels_pass() {
        let r = record(vec![
            CommunicationChannel::new("AK", "https://partner.example/as4/inbox"),
            CommunicationChannel::api_webdienste("https://lf.example/maloId/"),
        ]);
        assert_eq!(insecure_delivery_channel(&r), None);
    }

    /// Contact data from PARTIN is not a delivery destination and must not be
    /// held to a URL rule — refusing it would make every imported partner
    /// record unstorable.
    #[test]
    fn contact_channels_are_not_delivery_channels() {
        let r = record(vec![
            CommunicationChannel::new("EM", "mako@partner.example"),
            CommunicationChannel::new("TE", "+49 30 123456"),
        ]);
        assert_eq!(insecure_delivery_channel(&r), None);
    }

    /// An address that is not a URL at all on a delivery channel is refused
    /// rather than stored and discovered at the first delivery.
    #[test]
    fn an_unparseable_delivery_address_is_refused() {
        let r = record(vec![CommunicationChannel::new("AW", "not a url")]);
        assert!(insecure_delivery_channel(&r).is_some());
    }
}

#[cfg(test)]
mod documented_body_tests {
    use mako_engine::partner::PartnerRecord;

    /// The `PUT /admin/partners/{mp_id}` bodies in the operator guide must
    /// parse.
    ///
    /// # Why this is a test
    ///
    /// The quick-start `curl` used `"gln"` as the identifier field. The body is
    /// a `PartnerRecord`, whose field is `mp_id`, so the documented
    /// call could not have worked — the same shape as the `[[party]] gln =`
    /// examples that `deny_unknown_fields` rejected. Paste every documented body
    /// into the parser rather than reading it.
    #[test]
    fn the_documented_upsert_bodies_parse() {
        for body in [
            r#"{"mp_id":"9900000000001",
                "channels":[{"qualifier":"AK","address":"https://partner.example/as4/inbox"}]}"#,
            r#"{"mp_id":"9900000000001",
                "display_name":"Stadtwerke Beispiel GmbH",
                "channels":[
                    {"qualifier":"AK","address":"https://partner.example/as4/inbox"},
                    {"qualifier":"EM","address":"edifact@partner.example"}],
                "roles":["NB"],
                "valid_from":"2025-10-01T00:00:00Z",
                "country_code":"DE"}"#,
        ] {
            let parsed: PartnerRecord = serde_json::from_str(body)
                .unwrap_or_else(|e| panic!("documented body does not parse: {e}\n{body}"));
            assert_eq!(parsed.mp_id.as_str(), "9900000000001");
        }
    }

    /// The field the old example used is not a field at all.
    #[test]
    fn the_old_gln_spelling_is_rejected() {
        let body = r#"{"gln":"9900000000001","channels":[]}"#;
        assert!(
            serde_json::from_str::<PartnerRecord>(body).is_err(),
            "\"gln\" is not the identifier field; the example that used it was wrong"
        );
    }
}
