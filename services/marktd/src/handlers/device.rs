//! Handlers for device registry endpoints:
//! - `GET|PUT /api/v1/steuerbare-ressourcen/{sr_id}` (B4b)
//! - `GET|PUT|DELETE /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte`
//! - `DELETE /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte/{produktcode}`
//! - `GET|PUT /api/v1/technische-ressourcen/{tr_id}` (B9)
//! - `GET /api/v1/malos/{malo_id}/technische-ressourcen` (B9)
//! - `GET /api/v1/melos/{melo_id}/zaehler` (B3)
//! - `PUT /api/v1/zaehler/{zaehler_id}` (B3)
//! - `GET /api/v1/zaehler/{zaehler_id}/geraete` (B3)
//! - `GET /api/v1/zaehler/{zaehler_id}/zaehlwerke` (B3 — structured register access)
//! - `PUT /api/v1/geraete/{geraet_id}` (B3)

use std::sync::Arc;

use axum::{Extension, extract::Path, http::StatusCode, response::IntoResponse};
use mako_markt::repository::{GeraetKonfiguration, Konfigurationsparameter};
use mako_service::cedar::CedarEnforcer;
use mako_service::{ApiError, ApiResult, Json};
use rubo4e::current::{
    Geraet, SteuerbareRessource, TechnischeRessource, Zaehler, Zaehlzeitdefinition,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::pg::{
    PgDeviceRepository, PgSteuerbareRessourceRepository, PgTechnischeRessourceRepository,
};

use super::{Claims, Tenant};

// ── Extension types ───────────────────────────────────────────────────────────

pub type SrRepoExt = Arc<PgSteuerbareRessourceRepository>;

/// Put a device payload through the BO4E gate.
///
/// Returns the **typed** BO: the repository derives both the JSONB payload and
/// the shadow columns from it, so the two cannot disagree.
///
/// The strict-enum stage is not optional here. `serde` maps an unrecognised
/// wire value to `Unknown`, which would reach `zaehler.zaehler_typ` as the
/// literal `"UNKNOWN"` — a value the column's `CHECK` refuses, turning a
/// caller's typo into a 500 at the database instead of a 422 naming the field.
fn validate_typed<T>(data: serde_json::Value) -> mako_service::ApiResult<T>
where
    T: serde::de::DeserializeOwned
        + mako_markt::bo4e::Bo4eTyped
        + rubo4e::Bo4eStrict
        + mako_markt::bo4e::Bo4eConformance
        + rubo4e::json::Bo4eJsonExt
        + rubo4e::prelude::Validate<Context = ()>,
{
    mako_markt::bo4e::decode(data).map_err(|e| super::bo4e_refusal(&e))
}

pub type DeviceRepoExt = Arc<PgDeviceRepository>;

// ── Response DTOs (typed Zaehler/Geraet) ─────────────────────────────────────

/// Typed API response for a `Zaehler` (meter) record.
///
/// `data` is a validated `rubo4e::current::Zaehler` — callers always receive
/// canonical BO4E camelCase with `_typ: "ZAEHLER"` present.
#[derive(Debug, Serialize, ToSchema)]
pub struct ZaehlerResponse {
    pub zaehler_id: String,
    pub melo_id: String,
    pub zaehler_typ: Option<String>,
    pub eichung_bis: Option<time::Date>,
    /// Validated BO4E `Zaehler` payload in canonical form.
    #[schema(value_type = Object)]
    pub data: Zaehler,
    pub bo4e_version: String,
    pub version: i64,
}

/// Typed API response for a `Geraet` (device) record.
#[derive(Debug, Serialize, ToSchema)]
pub struct GeraetResponse {
    pub geraet_id: String,
    pub zaehler_id: String,
    pub geraet_typ: Option<String>,
    /// Validated BO4E `Geraet` payload in canonical form.
    #[schema(value_type = Object)]
    pub data: Geraet,
    /// Typed device-configuration entries per MsbG §23 / BSI TR-03109 / §14a EnWG.
    /// Updated atomically via `PUT .../konfigurationen`.
    #[schema(value_type = Vec<Object>)]
    pub konfigurationen: Vec<GeraetKonfiguration>,
    pub bo4e_version: String,
    pub version: i64,
}

// ── DTOs ─────────────────────────────────────────────────────────────────────

/// Request body for `PUT /api/v1/steuerbare-ressourcen/{sr_id}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertSrRequest {
    /// Full BO4E `SteuerbareRessource` payload (may be `{}`).
    ///
    /// The contracted iMS control products live **inside** it, as
    /// `konfigurationsprodukte`, **not** beside it: the column `makod` reads
    /// before confirming a Steuerungsauftrag is derived from this payload, so
    /// the two cannot name different product lists.
    pub data: serde_json::Value,
    /// Associated MaLo-ID, if known.
    ///
    /// mako's own: `SteuerbareRessource` declares no MaLo or MeLo field (only
    /// `lokationszuordnungen`), so this is not a restatement of anything the BO
    /// carries and the upsert leaves it alone when omitted.
    pub malo_id: Option<String>,
    /// Associated MeLo-ID, if known. mako's own, as above.
    pub melo_id: Option<String>,
}

/// Request body for `PUT /api/v1/zaehler/{zaehler_id}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertZaehlerRequest {
    /// Owning MeLo-ID.
    pub melo_id: String,
    /// Full BO4E `Zaehler` payload.
    ///
    /// The `zaehler_typ` and `eichung_bis` columns are derived from
    /// `data.zaehlertyp` and `data.eichungBis`, never supplied beside them —
    /// the column drives the replacement workflow, so it must not be able to
    /// disagree with the meter record it shadows.
    pub data: serde_json::Value,
}

/// Request body for `PUT /api/v1/geraete/{geraet_id}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertGeraetRequest {
    /// Owning `zaehler_id`.
    pub zaehler_id: String,
    /// Full BO4E `Geraet` payload. The `geraet_typ` column is derived from
    /// `data.geraetetyp`, not supplied beside it.
    pub data: serde_json::Value,
}

fn default_bo4e_version() -> String {
    mako_markt::bo4e::schema_version()
}

// ── SteuerbareRessource handlers (B4b) ───────────────────────────────────────

/// `GET /api/v1/steuerbare-ressourcen/{sr_id}`
#[utoipa::path(
    get,
    path = "/api/v1/steuerbare-ressourcen/{sr_id}",
    tag = "device",
    params(("sr_id" = String, Path, description = "SteuerbareRessource-ID")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_steuerbare_ressource(
    Extension(repo): Extension<SrRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(sr_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-sr", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.find_sr(&sr_id, &tenant).await {
        Ok(Some(rec)) => Json(serde_json::to_value(rec).unwrap_or_default()).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/steuerbare-ressourcen/{sr_id}`
#[utoipa::path(
    put,
    path = "/api/v1/steuerbare-ressourcen/{sr_id}",
    tag = "device",
    params(("sr_id" = String, Path, description = "SteuerbareRessource-ID")),
    request_body = UpsertSrRequest,
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_steuerbare_ressource(
    Extension(repo): Extension<SrRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(sr_id): Path<String>,
    Json(req): Json<UpsertSrRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-sr", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // The BO4E gate. An empty object `{}` is valid — every BO4E field is
    // optional — but a payload naming another BO is not.
    let typed_sr: SteuerbareRessource = match validate_typed(req.data) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    // Derived from the document, not taken beside it. `makod` reads this column
    // before confirming a `wim.steuerungsauftrag`, and an uncontracted
    // `produktcode` must be rejected — so the list it reads has to be the list
    // the stored SteuerbareRessource states, including when that list is empty.
    let konfigurationsprodukte = match typed_sr.konfigurationsprodukte.as_ref() {
        None => None,
        Some(kp) => match serde_json::to_value(kp) {
            Ok(v) => Some(v),
            Err(e) => return ApiError::internal(e).into_response(),
        },
    };
    let data = match super::serialise_or_500(&typed_sr) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    match repo
        .upsert_sr(
            &sr_id,
            &tenant,
            req.malo_id.as_deref(),
            req.melo_id.as_deref(),
            data,
            &default_bo4e_version(),
            konfigurationsprodukte,
        )
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Device registry handlers (B3) ────────────────────────────────────────────

/// `GET /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte`
///
/// Returns the contracted iMS control products (`Vec<Konfigurationsprodukt>`)
/// for the given `SteuerbareRessource`.
///
/// Used by `makod` before dispatching `wim.steuerungsauftrag.bestaetigen`:
/// the MSB MUST only confirm a Steuerungsauftrag for products that are actually
/// under contract.  An uncontracted `produktcode` → reject with ablehnen.
///
/// Returns `200 []` when the SteuerbareRessource exists but has no products
/// configured (MSB should reject — no products = no contract).
/// Returns `404` when the SteuerbareRessource is unknown.
///
/// ## Typed response
///
/// Each element is deserialized from JSONB and re-serialized as a canonical
/// `rubo4e::current::Konfigurationsprodukt`.  Stored JSONB that no longer
/// matches the schema (e.g. from a legacy manual write) is silently filtered
/// out and reported in the `schema_drift` counter.
#[utoipa::path(
    get,
    path = "/api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte",
    tag = "device",
    params(("sr_id" = String, Path, description = "SteuerbareRessource-ID")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_konfigurationsprodukte(
    Extension(repo): Extension<SrRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(sr_id): Path<String>,
) -> impl IntoResponse {
    use rubo4e::current::Konfigurationsprodukt;

    if enforcer
        .check(&claims.principal(), "read-sr", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.find_sr(&sr_id, &tenant).await {
        Ok(Some(rec)) => {
            let raw = rec
                .konfigurationsprodukte
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let mut schema_drift = 0u32;
            let products: Vec<Konfigurationsprodukt> = raw
                .into_iter()
                .filter_map(|item| {
                    serde_json::from_value::<Konfigurationsprodukt>(item)
                        .map_err(|e| {
                            schema_drift += 1;
                            tracing::warn!(
                                sr_id = %sr_id,
                                error = %e,
                                "schema drift: stored Konfigurationsprodukt cannot be deserialised — re-PUT to fix"
                            );
                        })
                        .ok()
                })
                .collect();
            Json(serde_json::json!({
                "sr_id": sr_id,
                "konfigurationsprodukte": products,
                "count": products.len(),
                "schema_drift": schema_drift,
            }))
            .into_response()
        }
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte` body.
///
/// An object rather than a bare array, so the body has keys of its own that
/// `mako_service::Json` can refuse: a misspelt `konfigurationsprodukte` is a
/// `422` naming it, never a list read as absent. The field is mandatory — `[]`
/// clears the products, an absent list is not an empty one.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PutKonfigurationsprodukteRequest {
    /// The full contracted list, replacing the stored one.
    #[schema(value_type = Vec<Object>)]
    pub konfigurationsprodukte: Vec<mako_markt::bo4e::Bo4e<rubo4e::current::Konfigurationsprodukt>>,
}

/// `PUT /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte`
///
/// Atomically replace the contracted iMS control products
/// (`Vec<Konfigurationsprodukt>`) for an existing `SteuerbareRessource`
/// (Codeliste der Konfigurationen 1.4 Kap. 4.1–4.3, ordered under GPKE Teil 3
/// Kap. 1.3).
///
/// ## Validation
///
/// The body is a [`PutKonfigurationsprodukteRequest`]. Every element must:
/// 1. Cross the BO4E gate as a `Konfigurationsprodukt`, with no key BO4E does
///    not define
/// 2. Carry a non-empty `produktcode` — **mandatory** per BDEW AHB
///
/// ## Idempotency
///
/// Supplying the same list twice is safe (version counter increments but
/// the JSONB payload is unchanged).  Pass `{"konfigurationsprodukte": []}` to
/// clear all products.
///
/// ## CloudEvent
///
/// Emits `de.mako.markt.sr.konfigurationsprodukt.updated` to the durable fan-out
/// on every successful write so ERP subscribers and `processd` see the change.
///
/// Returns `204 No Content` on success.
#[utoipa::path(
    put,
    path = "/api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte",
    tag = "device",
    params(("sr_id" = String, Path, description = "SteuerbareRessource-ID")),
    request_body = PutKonfigurationsprodukteRequest,
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_konfigurationsprodukte(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<sqlx::PgPool>,
    claims: Claims,
    Path(sr_id): Path<String>,
    Json(body): Json<PutKonfigurationsprodukteRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-sr", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // `produktcode` MUST be non-empty: the Codeliste der Konfigurationen 1.4
    // (Kap. 4.1–4.3, S. 17–18) identifies a Konfigurationsprodukt by its code.
    let mut validated: Vec<serde_json::Value> =
        Vec::with_capacity(body.konfigurationsprodukte.len());
    for (i, kp) in body.konfigurationsprodukte.iter().enumerate() {
        // An operator's list for marktd to hold: a key BO4E does not define is
        // a misspelling, not a newer release's field.
        if let Err(e) = kp.ensure_no_undefined_fields() {
            return ApiError::unprocessable_with(
                format!("element [{i}]: {e}"),
                serde_json::Value::Object(e.detail()),
            )
            .into_response();
        }
        // Codeliste der Konfigurationen 1.4 Kap. 4.1–4.3: a Konfigurationsprodukt is
        // its Konfigurationsprodukt-Code, so every contracted product
        // must be uniquely identifiable by its code.
        match kp.produktcode.as_deref() {
            None | Some("") => {
                return ApiError::unprocessable(format!(
                    "element [{}]: 'produktcode' is mandatory (Codeliste der Konfigurationen 1.4 Kap. 4.1–4.3) \
                             — every Konfigurationsprodukt must carry a non-empty produktcode",
                    i
                ))
                .into_response();
            }
            _ => {}
        }
        // Re-serialize to canonical BO4E camelCase.
        //
        // Failure is unreachable for a generated BO4E type, which is why it is
        // stated rather than defaulted — if it ever becomes reachable the
        // write must not happen.
        match super::serialise_or_500(kp.get()) {
            Ok(v) => validated.push(v),
            Err(e) => return e.into_response(),
        }
    }

    let canonical = serde_json::Value::Array(validated);
    // The list and its CloudEvent commit together: processd and the ERP learn
    // of the change only through the event.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx(
        &mut tx,
        &sr_id,
        &tenant,
        canonical.clone(),
    )
    .await
    {
        Ok(true) => {
            // Emit CloudEvent so ERP subscribers and processd see the update.
            let evt = match crate::events::typed_market_event(
                &tenant,
                sr_id.clone(),
                &crate::events::records::ResourceProductsUpdated {
                    sr_id: sr_id.clone(),
                    count: canonical.as_array().map(|a| a.len()).unwrap_or(0),
                    deleted_produktcode: None,
                },
                Default::default(),
            ) {
                Ok(event) => event,
                Err(error) => return mako_service::ApiError::internal(error).into_response(),
            };
            if let Err(e) = enqueue_and_commit(tx, &evt).await {
                return ApiError::internal(
                    e.context(format!("device: durable enqueue for sr_id {sr_id}")),
                )
                .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `DELETE /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte/{produktcode}`
///
/// Remove a single `Konfigurationsprodukt` from the contracted list for an
/// existing `SteuerbareRessource` by its `produktcode`.
///
/// This is an atomic read-modify-write: the current list is fetched, the
/// matching entry removed, and the result written back via
/// `replace_sr_konfigurationsprodukte`.
///
/// Returns `204 No Content` on success (even when the `produktcode` was not
/// in the list — idempotent), `404` when the SR is unknown.
#[utoipa::path(
    delete,
    path = "/api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte/{produktcode}",
    tag = "device",
    params(("sr_id" = String, Path, description = "SteuerbareRessource-ID"), ("produktcode" = String, Path, description = "Konfigurationsprodukt code")),
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn delete_konfigurationsprodukt(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<sqlx::PgPool>,
    claims: Claims,
    Path((sr_id, produktcode)): Path<(String, String)>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-sr", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // Read, modify and write on one locked row, and commit the event with it.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let current = match PgSteuerbareRessourceRepository::lock_konfigurationsprodukte_tx(
        &mut tx, &sr_id, &tenant,
    )
    .await
    {
        Ok(Some(list)) => list.and_then(|v| v.as_array().cloned()).unwrap_or_default(),
        Ok(None) => return ApiError::NotFound.into_response(),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Filter out the matching produktcode from the existing list.
    let filtered: Vec<serde_json::Value> = current
        .into_iter()
        .filter(|item| {
            let code = item
                .get("produktcode")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            code != produktcode.as_str()
        })
        .collect();
    let new_list = serde_json::Value::Array(filtered);

    match PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx(
        &mut tx,
        &sr_id,
        &tenant,
        new_list.clone(),
    )
    .await
    {
        Ok(_) => {
            let evt = match crate::events::typed_market_event(
                &tenant,
                sr_id.clone(),
                &crate::events::records::ResourceProductsUpdated {
                    sr_id: sr_id.clone(),
                    count: new_list.as_array().map(|a| a.len()).unwrap_or(0),
                    deleted_produktcode: Some(produktcode.clone()),
                },
                Default::default(),
            ) {
                Ok(event) => event,
                Err(error) => return mako_service::ApiError::internal(error).into_response(),
            };
            if let Err(e) = enqueue_and_commit(tx, &evt).await {
                return ApiError::internal(
                    e.context(format!("device: durable enqueue for sr_id {sr_id}")),
                )
                .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/melos/{melo_id}/zaehler`
#[utoipa::path(
    get,
    path = "/api/v1/melos/{melo_id}/zaehler",
    tag = "device",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn list_zaehler(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(melo_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.list_zaehler_by_melo(&melo_id, &tenant).await {
        Ok(records) => {
            let responses: Vec<ZaehlerResponse> = records
                .into_iter()
                .filter_map(|r| {
                    let zaehler = serde_json::from_value::<Zaehler>(r.data.clone())
                        .map_err(|e| {
                            tracing::warn!(
                                zaehler_id = %r.zaehler_id,
                                error = %e,
                                "schema drift: stored Zaehler cannot be deserialised — re-PUT to fix"
                            );
                        })
                        .ok()?;
                    Some(ZaehlerResponse {
                        zaehler_id: r.zaehler_id,
                        melo_id: r.melo_id,
                        zaehler_typ: r.zaehler_typ,
                        eichung_bis: r.eichung_bis,
                        data: zaehler,
                        bo4e_version: r.bo4e_version,
                        version: r.version,
                    })
                })
                .collect();
            Json(responses).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/zaehler/{zaehler_id}`
#[utoipa::path(
    put,
    path = "/api/v1/zaehler/{zaehler_id}",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    request_body = UpsertZaehlerRequest,
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_zaehler(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(zaehler_id): Path<String>,
    Json(req): Json<UpsertZaehlerRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // The gate injects `_typ` itself, and refuses a payload that names another BO.
    let zaehler = match validate_typed::<Zaehler>(req.data) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    match repo
        .upsert_zaehler(
            &zaehler_id,
            &tenant,
            &req.melo_id,
            &zaehler,
            &default_bo4e_version(),
        )
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/zaehler/{zaehler_id}/zaehlwerke`
///
/// Returns the `Vec<Zaehlwerk>` registers stored inside `zaehler.data["zaehlwerke"]`
/// as typed BO4E objects.
///
/// Smart meter gateways (iMSyS) carry multiple registers per Zaehler — active
/// import/export, reactive, max-demand.  This endpoint gives ERP systems and
/// MSB applications structured per-register access without parsing raw JSONB.
///
/// Returns `404 Not Found` if the Zaehler does not exist or has no `zaehlwerke`
/// array in its payload.
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/zaehlwerke",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_zaehlwerke(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(zaehler_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    let zaehler = match repo.find_zaehler(&zaehler_id, &tenant).await {
        Ok(Some(z)) => z,
        Ok(None) => {
            return ApiError::not_found(format!("Zaehler {zaehler_id} not found")).into_response();
        }
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Extract zaehlwerke array from BO4E Zaehler JSONB payload.
    // The serde rename in rubo4e is "zaehlwerke" (camelCase for BO4E
    // maps to lowercase because it's already one word).
    let Some(zaehlwerke_json) = zaehler.data.get("zaehlwerke") else {
        // No registers in this Zaehler — return empty array rather than 404
        // so ERP callers can treat the response uniformly.
        return Json(serde_json::json!([])).into_response();
    };

    // Try to deserialize into rubo4e::current::Zaehlwerk for schema validation.
    // If deserialization fails (e.g. older payload format), fall back to raw JSON
    // so we never silently drop data.
    match serde_json::from_value::<Vec<rubo4e::current::Zaehlwerk>>(zaehlwerke_json.clone()) {
        Ok(werke) => Json(werke).into_response(),
        Err(_) => {
            // Payload has zaehlwerke but doesn't match current schema — return raw
            // with a warning so the operator can investigate schema drift.
            tracing::warn!(
                zaehler_id,
                "marktd: zaehlwerke deserialization failed, returning raw JSON"
            );
            Json(zaehlwerke_json).into_response()
        }
    }
}

/// `GET /api/v1/zaehler/{zaehler_id}/geraete`
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/geraete",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn list_geraete(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(zaehler_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.list_geraete_by_zaehler(&zaehler_id, &tenant).await {
        Ok(records) => {
            let responses: Vec<GeraetResponse> = records
                .into_iter()
                .filter_map(|r| {
                    let geraet = serde_json::from_value::<Geraet>(r.data.clone())
                        .map_err(|e| {
                            tracing::warn!(
                                geraet_id = %r.geraet_id,
                                error = %e,
                                "schema drift: stored Geraet cannot be deserialised — re-PUT to fix"
                            );
                        })
                        .ok()?;
                    Some(GeraetResponse {
                        geraet_id: r.geraet_id,
                        zaehler_id: r.zaehler_id,
                        geraet_typ: r.geraet_typ,
                        data: geraet,
                        konfigurationen: r.konfigurationen,
                        bo4e_version: r.bo4e_version,
                        version: r.version,
                    })
                })
                .collect();
            Json(responses).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/geraete/{geraet_id}`
#[utoipa::path(
    put,
    path = "/api/v1/geraete/{geraet_id}",
    tag = "device",
    params(("geraet_id" = String, Path, description = "Gerätenummer")),
    request_body = UpsertGeraetRequest,
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_geraet(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(geraet_id): Path<String>,
    Json(req): Json<UpsertGeraetRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // The gate injects `_typ` itself, and refuses a payload that names another BO.
    let geraet = match validate_typed::<Geraet>(req.data) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    match repo
        .upsert_geraet(
            &geraet_id,
            &tenant,
            &req.zaehler_id,
            &geraet,
            &default_bo4e_version(),
        )
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Geraet fine-grained konfigurationen API (MsbG §23) ───────────────────────

/// Request body for `PUT /api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}/konfigurationen`.
///
/// The list **replaces** the entire configuration for the device atomically.
/// `updated_at` on each entry is overwritten server-side — callers must omit it.
///
/// ### Deduplication
///
/// Within a single PUT body, duplicate `parameter` values are allowed (last entry wins)
/// so that callers can include generated lists with overlapping keys.  The server
/// deduplicates on write: only the **last** occurrence of each `parameter` is stored.
///
/// ### Example — SMGW with §14a CLS after BSI TR-03109-3 gateway rollout
///
/// ```json
/// [
///   { "parameter": "FIRMWARE_VERSION",       "wert": "3.1.2"         },
///   { "parameter": "HARDWARE_REVISION",      "wert": "Rev. C"        },
///   { "parameter": "KOMMUNIKATION",          "wert": "GPRS"          },
///   { "parameter": "CLS_FAEHIG",             "wert": "true"          },
///   { "parameter": "CLS_KANAL_ID",           "wert": "CLS-00042"     },
///   { "parameter": "SMGW_TLS_CERT_FINGERPRINT", "wert": "a1b2c3d4..."  },
///   { "parameter": "SMGW_CERT_ABLAUFDATUM",  "wert": "2027-06-30"    },
///   { "parameter": "GWA_CODENUMMER",         "wert": "9900000000099" },
///   { "parameter": "HERSTELLER",             "wert": "Sagemcom"      },
///   { "parameter": "INBETRIEBNAHMEDATUM",    "wert": "2024-03-15"    }
/// ]
/// ```
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutKonfigurationenRequest {
    /// Ordered list of configuration entries.  Keys without a value should be
    /// omitted rather than sent with an empty `wert`.
    pub konfigurationen: Vec<KonfigurationenEntry>,
}

/// A single entry in `PutKonfigurationenRequest`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KonfigurationenEntry {
    #[schema(value_type = String, example = "FIRMWARE_VERSION")]
    pub parameter: Konfigurationsparameter,
    pub wert: String,
    /// Optional free-text note or sub-key for `Sonstiges` entries.
    pub notiz: Option<String>,
}

/// `GET /api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}`
///
/// Returns a single `Geraet` record — full BO4E payload + typed `konfigurationen`.
///
/// Unlike `GET /api/v1/zaehler/{zaehler_id}/geraete` (list), this endpoint
/// returns a `404 Not Found` if the device doesn't exist and is suitable for
/// exact-identity lookup by ERP systems after WiM Geräteübernahme (PIDs 17001, 17002, 17009).
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer"), ("geraet_id" = String, Path, description = "Gerätenummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_geraet(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path((_zaehler_id, geraet_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.find_geraet(&geraet_id, &tenant).await {
        Ok(Some(r)) => {
            let geraet = match serde_json::from_value::<Geraet>(r.data.clone()) {
                Ok(g) => g,
                Err(e) => {
                    tracing::warn!(geraet_id, error = %e, "schema drift: stored Geraet cannot be deserialised");
                    return ApiError::internal(e).into_response();
                }
            };
            Json(GeraetResponse {
                geraet_id: r.geraet_id,
                zaehler_id: r.zaehler_id,
                geraet_typ: r.geraet_typ,
                data: geraet,
                konfigurationen: r.konfigurationen,
                bo4e_version: r.bo4e_version,
                version: r.version,
            })
            .into_response()
        }
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}/konfigurationen`
///
/// Returns **only the typed `konfigurationen` list** for a `Geraet` — suitable for
/// ERP polling loops that monitor firmware versions or certificate expiry without
/// fetching the full BO4E payload.
///
/// ### Response example
///
/// ```json
/// [
///   { "parameter": "FIRMWARE_VERSION", "wert": "3.1.2", "updated_at": "2026-07-18T08:00:00Z", "notiz": null },
///   { "parameter": "CLS_FAEHIG",       "wert": "true",  "updated_at": "2026-07-18T08:00:00Z", "notiz": null }
/// ]
/// ```
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}/konfigurationen",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer"), ("geraet_id" = String, Path, description = "Gerätenummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_geraet_konfigurationen(
    Extension(repo): Extension<DeviceRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path((_zaehler_id, geraet_id)): Path<(String, String)>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.find_geraet(&geraet_id, &tenant).await {
        Ok(Some(r)) => Json(r.konfigurationen).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}/konfigurationen`
///
/// **Atomically replace** all configuration entries for a `Geraet`.
///
/// - Server-side deduplication: last entry wins for duplicate `parameter` values.
/// - `updated_at` on each stored entry is set server-side (UTC now).
/// - Emits `de.mako.markt.geraet.konfiguration.updated` via the durable fan-out. Its
///   subscribers are the ERP and `agentd`'s `smgw-diagnostics-agent`; neither
///   `edmd` nor `processd` consumes it.
///
/// ### `SmgwTlsCertFingerprint` and `SmgwCertAblaufdatum`
///
/// Both are master data here. `edmd`'s daily certificate-expiry worker sweeps
/// the `SmgwSession` each gateway registered with `edmd` itself and emits a
/// tiered `de.mako.messwert.smgw.cert.expiry-warning` at **90 / 30 / 7 days** before
/// expiry (BSI TR-03109-4 §6.3), once per tier per certificate; it does not read
/// these entries.
#[utoipa::path(
    put,
    path = "/api/v1/zaehler/{zaehler_id}/geraete/{geraet_id}/konfigurationen",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer"), ("geraet_id" = String, Path, description = "Gerätenummer")),
    request_body = PutKonfigurationenRequest,
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_geraet_konfigurationen(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<sqlx::PgPool>,
    claims: Claims,
    Path((zaehler_id, geraet_id)): Path<(String, String)>,
    Json(req): Json<PutKonfigurationenRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // ── Deduplication: last occurrence of each parameter wins. ────────────────
    // Reverse, deduplicate by parameter key keeping the last entry, then re-reverse.
    let mut seen = std::collections::HashSet::new();
    let mut deduped: Vec<KonfigurationenEntry> = req
        .konfigurationen
        .into_iter()
        .rev()
        .filter(|e| {
            let k = serde_json::to_string(&e.parameter).unwrap_or_default();
            seen.insert(k)
        })
        .collect();
    deduped.reverse();

    let now = time::OffsetDateTime::now_utc();
    let konfigurationen: Vec<GeraetKonfiguration> = deduped
        .into_iter()
        .map(|e| GeraetKonfiguration {
            parameter: e.parameter,
            wert: e.wert,
            updated_at: now,
            notiz: e.notiz,
        })
        .collect();

    let count = konfigurationen.len();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match PgDeviceRepository::upsert_geraet_konfigurationen_tx(
        &mut tx,
        &geraet_id,
        &tenant,
        konfigurationen,
    )
    .await
    {
        Ok(true) => {
            // Emit CloudEvent so edmd cert-expiry worker + processd §14a handler
            // receive configuration updates without polling.
            let evt = match crate::events::typed_market_event(
                &tenant,
                geraet_id.clone(),
                &crate::events::records::DeviceConfigurationChanged {
                    geraet_id: geraet_id.clone(),
                    zaehler_id: zaehler_id.clone(),
                    count,
                },
                Default::default(),
            ) {
                Ok(event) => event,
                Err(error) => return mako_service::ApiError::internal(error).into_response(),
            };
            if let Err(e) = enqueue_and_commit(tx, &evt).await {
                return ApiError::internal(
                    e.context(format!("device: durable enqueue for geraet_id {geraet_id}")),
                )
                .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── TechnischeRessource handlers (B9) ────────────────────────────────────────

pub type TrRepoExt = Arc<PgTechnischeRessourceRepository>;

/// Request body for `PUT /api/v1/technische-ressourcen/{tr_id}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertTrRequest {
    /// Full BO4E `TechnischeRessource` payload — and the **only** source of
    /// every queryable field on the row.
    ///
    /// `TechnischeRessource` declares `zugeordneteMarktlokationId`,
    /// `vorgelagerteMesslokationId`, `technischeRessourceNutzung`,
    /// `technischeRessourceVerbrauchsart` and `istFernschaltbar`, so none of
    /// them is an envelope field. `istFernschaltbar` is what §14a steering
    /// reads: a resource whose column says controllable while its document says
    /// otherwise is one mako will try to steer and the field will not answer.
    pub data: serde_json::Value,
}

/// Serialize a BO4E enum to its canonical wire string (e.g. `SPEICHER`).
fn bo4e_wire<T: serde::Serialize>(x: Option<&T>) -> Option<String> {
    x.and_then(|v| serde_json::to_value(v).ok())
        .and_then(|v| v.as_str().map(str::to_owned))
}

/// `PUT /api/v1/technische-ressourcen/{tr_id}`
#[utoipa::path(
    put,
    path = "/api/v1/technische-ressourcen/{tr_id}",
    tag = "TechnischeRessource",
    params(("tr_id" = String, Path, description = "TrId")),
    responses(
        (status = 204, description = "Upserted"),
        (status = 403, description = "Forbidden"),
    )
)]
pub async fn put_technische_ressource(
    Extension(repo): Extension<TrRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(tr_id): Path<String>,
    Json(req): Json<UpsertTrRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // No hand-written whitelist for `nutzung` / `verbrauchsart`: they are the
    // wire values of `TechnischeRessourceNutzung` and
    // `TechnischeRessourceVerbrauchsart`, which the gate's strict-enum stage
    // already refuses anything outside — by JSON-path, and without a second
    // copy of the vocabulary to keep in step with the schema.
    //
    // The gate also supplies every queryable column below.
    let typed_tr: TechnischeRessource = match validate_typed(req.data) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    // Every queryable column, derived from the one object the gate validated.
    let ist_fernschaltbar = typed_tr.ist_fernschaltbar;
    let nutzung = bo4e_wire(typed_tr.technische_ressource_nutzung.as_ref());
    let verbrauchsart = bo4e_wire(typed_tr.technische_ressource_verbrauchsart.as_ref());
    let malo_id = typed_tr.zugeordnete_marktlokation_id.clone();
    let melo_id = typed_tr.vorgelagerte_messlokation_id.clone();

    // The canonical form of what the gate accepted, so the stored document and
    // the typed columns derived above come from one object.
    let data = match super::serialise_or_500(&typed_tr) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    match repo
        .upsert_tr(
            &tr_id,
            &tenant,
            malo_id.as_deref(),
            melo_id.as_deref(),
            nutzung.as_deref(),
            verbrauchsart.as_deref(),
            ist_fernschaltbar,
            data,
            &default_bo4e_version(),
        )
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/technische-ressourcen/{tr_id}`
#[utoipa::path(
    get,
    path = "/api/v1/technische-ressourcen/{tr_id}",
    tag = "TechnischeRessource",
    params(("tr_id" = String, Path, description = "TrId")),
    responses(
        (status = 200, description = "Found"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    )
)]
pub async fn get_technische_ressource(
    Extension(repo): Extension<TrRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(tr_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.find_tr(&tr_id, &tenant).await {
        Ok(Some(record)) => Json(record).into_response(),
        Ok(None) => {
            ApiError::not_found(format!("Technische Ressource {tr_id} not found")).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/malos/{malo_id}/technische-ressourcen`
#[utoipa::path(
    get,
    path = "/api/v1/malos/{malo_id}/technische-ressourcen",
    tag = "TechnischeRessource",
    params(("malo_id" = String, Path, description = "MaLo-ID")),
    responses(
        (status = 200, description = "List"),
        (status = 403, description = "Forbidden"),
    )
)]
pub async fn list_technische_ressourcen_by_malo(
    Extension(repo): Extension<TrRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.list_tr_by_malo(&malo_id, &tenant).await {
        Ok(records) => Json(records).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── ZaehlzeitRegister + ZaehlzeitSaison (iMSys TOU) ─────────────────────────

pub type ZaehlzeitRepoExt = Arc<crate::pg::PgZaehlzeitRepository>;

use mako_markt::repository::{
    ZaehlzeitRegisterRecord, ZaehlzeitRegisterUpsert, ZaehlzeitSaisonRecord, ZaehlzeitSaisonUpsert,
};

/// `PUT /api/v1/zaehler/{zaehler_id}/register`
///
/// Create or update the register of a Zähler that `bezeichnung` and
/// `valid_from` identify — one per tariff zone (HT/NT/EINZEL). Answers `200`
/// with the register as stored, whose `id` the season windows are written
/// under.
#[utoipa::path(
    put,
    path = "/api/v1/zaehler/{zaehler_id}/register",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    request_body(content = serde_json::Value, description = "`ZaehlzeitRegisterUpsert`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_zaehler_register(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(zaehler_id): Path<String>,
    Json(body): Json<ZaehlzeitRegisterUpsert>,
) -> ApiResult<Json<ZaehlzeitRegisterRecord>> {
    enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .map_err(|_| ApiError::forbidden("access denied"))?;
    body.validate().map_err(super::mdm_error)?;
    let stored = repo
        .upsert_register(&zaehler_id, &tenant, &body)
        .await
        .map_err(super::mdm_error)?;
    Ok(Json(stored))
}

/// `GET /api/v1/zaehler/{zaehler_id}/register`
///
/// List all `ZaehlzeitRegister` records for a Zähler.
/// Returns HT + NT registers for iMSys TOU meters; EINZEL for single-tariff meters.
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/register",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn list_zaehler_register(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(zaehler_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }
    match repo.list_registers_by_zaehler(&zaehler_id, &tenant).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/zaehler-register/{register_id}/saisons`
///
/// Create or update the window of a register that `saison` and `zeit_von`
/// identify — e.g. "HT applies Mon–Fri 07:00–22:00 in WINTER". A register the
/// caller's tenant does not hold is `404`. Answers `200` with the window as
/// stored.
#[utoipa::path(
    put,
    path = "/api/v1/zaehler-register/{register_id}/saisons",
    tag = "device",
    params(("register_id" = String, Path, description = "Identifier of the Zählwerk/register")),
    request_body(content = serde_json::Value, description = "`ZaehlzeitSaisonUpsert`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_zaehler_saison(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(register_id): Path<uuid::Uuid>,
    Json(body): Json<ZaehlzeitSaisonUpsert>,
) -> ApiResult<Json<ZaehlzeitSaisonRecord>> {
    enforcer
        .check(&claims.principal(), "write-device", &tenant)
        .map_err(|_| ApiError::forbidden("access denied"))?;
    body.validate().map_err(super::mdm_error)?;
    let stored = repo
        .upsert_saison(register_id, &tenant, &body)
        .await
        .map_err(super::mdm_error)?;
    Ok(Json(stored))
}

/// `GET /api/v1/zaehler-register/{register_id}/saisons`
///
/// List all `ZaehlzeitSaison` windows for a register.
#[utoipa::path(
    get,
    path = "/api/v1/zaehler-register/{register_id}/saisons",
    tag = "device",
    params(("register_id" = String, Path, description = "Identifier of the Zählwerk/register")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn list_zaehler_saisons(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(register_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }
    match repo.list_saisons_by_register(register_id, &tenant).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/zaehler/{zaehler_id}/zaehlzeitdefinitionen`
///
/// Returns a **typed `rubo4e::current::Zaehlzeitdefinition` BO4E object** for the
/// given Zähler, assembled from its `zaehler_register` + `zaehler_saisons` rows.
///
/// ## Why this endpoint?
///
/// ERP systems (Schleupen, SAP IS-U, powercloud) need to display Time-of-Use register
/// definitions to customer portal users for §14a Modul 3 tariffs (HT/ST/NT), without
/// querying two endpoints and assembling the nested structure themselves.  This endpoint returns the canonical BO4E `Zaehlzeitdefinition` shape
/// (saisons → tagtypen → umschaltzeiten) that portals can display and validate
/// schema-first without custom ETL.
///
/// ## BO4E mapping
///
/// ```text
/// ZaehlzeitSaisonRecord rows (zaehler_register × zaehler_saisons)
///   ↓
/// Zaehlzeitdefinition {
///   _id: zaehler_id,
///   saisons: [
///     Zaehlzeitsaison {
///       bezeichnung: "WINTER" | "SOMMER" | "GESAMT",
///       tagtypen: [
///         Zaehlzeittagtyp {
///           tagtyp: WERKTAGS | WOCHENENDE | ...,
///           umschaltzeiten: [
///             Umschaltzeit { registercode: "HT", umschaltzeit: "07:00" },
///             Umschaltzeit { registercode: "NT", umschaltzeit: "22:00" },
///           ]
///         }
///       ]
///     }
///   ]
/// }
/// ```
///
/// Registers with `valid_to IS NOT NULL` (historical) are included in the response.
/// Use `?valid_only=true` to restrict to currently valid registers.
///
/// ## §14a Modul 3 context
///
/// Under §14a Modul 3 (zeitvariable Netzentgelte, BK8-22/010-A), the NB assigns ToU registers (HT/ST/NT) to
/// controllable loads at specific switching times.
/// This endpoint exposes those definitions in BO4E form for downstream ERP + portal
/// consumption.
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/zaehlzeitdefinitionen",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_zaehlzeitdefinitionen(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(zaehler_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<ZaehlzeitdefinitionQuery>,
) -> impl IntoResponse {
    use rubo4e::current::{Umschaltzeit, Zaehlzeitsaison, Zaehlzeittagtyp};
    use std::collections::BTreeMap;

    if enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    // ── 1. Fetch all registers for this Zähler ────────────────────────────────
    let registers = match repo.list_registers_by_zaehler(&zaehler_id, &tenant).await {
        Ok(r) => r,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Optionally filter to currently valid registers only.
    let only_valid = q.valid_only.unwrap_or(false);
    let today = mako_fristen::heute();
    let registers: Vec<_> = registers
        .into_iter()
        .filter(|r| !only_valid || r.valid_to.map(|d| d >= today).unwrap_or(true))
        .collect();

    if registers.is_empty() {
        // Return an empty but schema-valid Zaehlzeitdefinition.
        //
        // `..Default::default()` stamps `_typ` *and* `_version` — rubo4e
        // pre-fills both on construction, for COMs as well as BOs, matching
        // BO4E-python and go-bo4e. Writing either by hand is a literal that goes
        // stale on a schema bump, and a discriminant written down is one that
        // can name a different BO than the type.
        let empty = Zaehlzeitdefinition {
            id: Some(zaehler_id.clone()),
            ..Default::default()
        };
        return Json(empty).into_response();
    }

    // ── 2. Collect all (saison, wochentage_key, zeit_von, registercode) tuples ─
    // Key: (saison_name, wochentage_fingerprint) → Vec<(zeit_von, registercode)>
    type SaisonKey = (String, String); // (saison, wochentage_sorted_str)
    let mut switch_map: BTreeMap<SaisonKey, Vec<(String, String)>> = BTreeMap::new();

    for reg in &registers {
        let saisons = match repo.list_saisons_by_register(reg.id, &tenant).await {
            Ok(s) => s,
            Err(e) => return ApiError::internal(e).into_response(),
        };
        for saison in saisons {
            // Normalize wochentage to a sorted fingerprint for grouping.
            let wochentage_key = normalize_wochentage_key(&saison.wochentage);
            let key = (saison.saison.clone(), wochentage_key);
            switch_map
                .entry(key)
                .or_default()
                .push((hhmm(saison.zeit_von), reg.zaehlerauspraegung.clone()));
        }
    }

    // ── 3. Group switch points by saison name ─────────────────────────────────
    // saison_name → BTreeMap<wochentage_key, Vec<(zeit_von, registercode)>>
    let mut by_saison: BTreeMap<String, BTreeMap<String, Vec<(String, String)>>> = BTreeMap::new();
    for ((saison_name, wochentage_key), entries) in switch_map {
        by_saison
            .entry(saison_name)
            .or_default()
            .insert(wochentage_key, entries);
    }

    // ── 4. Build BO4E structure ───────────────────────────────────────────────
    let saisons: Vec<Zaehlzeitsaison> = by_saison
        .into_iter()
        .map(|(saison_name, tagtyp_map)| {
            let tagtypen: Vec<Zaehlzeittagtyp> = tagtyp_map
                .into_iter()
                .map(|(wochentage_key, mut switch_points)| {
                    // Sort by time so the switch schedule reads chronologically.
                    switch_points.sort_by(|a, b| a.0.cmp(&b.0));
                    let umschaltzeiten: Vec<Umschaltzeit> = switch_points
                        .into_iter()
                        .map(|(zeit_von, registercode)| Umschaltzeit {
                            registercode: Some(registercode),
                            umschaltzeit: Some(zeit_von),
                            ..Default::default()
                        })
                        .collect();
                    Zaehlzeittagtyp {
                        tagtyp: Some(wochentage_key_to_wiederholungstyp(&wochentage_key)),
                        umschaltzeiten: Some(umschaltzeiten),
                        ..Default::default()
                    }
                })
                .collect();

            Zaehlzeitsaison {
                bezeichnung: Some(saison_name),
                tagtypen: Some(tagtypen),
                ..Default::default()
            }
        })
        .collect();

    let definition = Zaehlzeitdefinition {
        id: Some(zaehler_id.clone()),
        saisons: Some(saisons),
        // saisonprofil / feiertagskalender: the DB rows encode neither.
        ..Default::default()
    };

    Json(definition).into_response()
}

/// Query parameters for `GET /api/v1/zaehler/{id}/zaehlzeitdefinitionen`.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ZaehlzeitdefinitionQuery {
    /// When `true`, only currently valid registers are included
    /// (`valid_to IS NULL OR valid_to >= today`).  Default: `false` (all registers).
    pub valid_only: Option<bool>,
}

/// Derive a stable string key from a `wochentage` JSON value for grouping.
///
/// Normalises the weekday array to a sorted comma-separated string so that
/// `[1,2,3,4,5]` and `[3,1,5,2,4]` produce the same key.
fn normalize_wochentage_key(wochentage: &[i16]) -> String {
    let mut days = wochentage.to_vec();
    days.sort_unstable();
    days.dedup();
    days.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Map a normalised weekday key to a `Wiederholungstyp` enum variant.
///
/// ISO weekday numbers: 1 = Monday, 7 = Sunday.
///
/// | Key | Variant |
/// |---|---|
/// | `1,2,3,4,5` | WERKTAGS |
/// | `6,7` | WOCHENENDE |
/// | `1,2,3,4,5,6,7` | TAEGLICH |
/// | `1` | MONTAGS |
/// | `2` | DIENSTAGS |
/// | `3` | MITTWOCHS |
/// | `4` | DONNERSTAGS |
/// | `5` | FREITAGS |
/// | `6` | SAMSTAGS |
/// | `7` | SONNTAGS |
/// | other | TAEGLICH (safe fallback) |
fn wochentage_key_to_wiederholungstyp(key: &str) -> rubo4e::current::Wiederholungstyp {
    use rubo4e::current::Wiederholungstyp;
    match key {
        "1,2,3,4,5" => Wiederholungstyp::Werktags,
        "6,7" => Wiederholungstyp::Wochenende,
        "1,2,3,4,5,6,7" => Wiederholungstyp::Taeglich,
        "1" => Wiederholungstyp::Montags,
        "2" => Wiederholungstyp::Dienstags,
        "3" => Wiederholungstyp::Mittwochs,
        "4" => Wiederholungstyp::Donnerstags,
        "5" => Wiederholungstyp::Freitags,
        "6" => Wiederholungstyp::Samstags,
        "7" => Wiederholungstyp::Sonntags,
        _ => Wiederholungstyp::Taeglich,
    }
}

/// `GET /api/v1/zaehler/{zaehler_id}/tariff-zone`
///
/// Resolve the tariff zone (HT/NT/EINZEL) for a Zähler at a local datetime
/// (`?datetime=ISO`, default: now in Europe/Berlin).
///
/// The windows are those of the registers valid on the instant's day, in the
/// season of that day. A single-rate meter answers `EINZEL` from its own
/// window. An instant no Zählzeit window covers is refused with `422`:
/// answering `EINZEL` there would price a gap in the master data at a rate
/// nobody configured. So is an instant two windows of different zones hold.
#[utoipa::path(
    get,
    path = "/api/v1/zaehler/{zaehler_id}/tariff-zone",
    tag = "device",
    params(("zaehler_id" = String, Path, description = "Zählernummer")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_tariff_zone(
    Extension(repo): Extension<ZaehlzeitRepoExt>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(zaehler_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<TariffZoneQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    enforcer
        .check(&claims.principal(), "read-device", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    // Parse local datetime — defaults to now() if not specified.
    let local_dt = if let Some(dt_str) = q.datetime.as_deref() {
        use time::format_description::well_known::Iso8601;
        time::PrimitiveDateTime::parse(dt_str, &Iso8601::DEFAULT)
            .map_err(|_| ApiError::bad_request("invalid datetime, expected ISO 8601"))?
    } else {
        // Use current German local time (CET/CEST) — a Zählzeit/Schaltzeit
        // boundary is a wall-clock time, so the UTC clock resolves the zone one
        // or two hours early.
        let now = mako_fristen::berlin_now();
        time::PrimitiveDateTime::new(now.date(), now.time())
    };

    let zone = repo
        .resolve_tariff_zone(&zaehler_id, &tenant, local_dt)
        .await
        .map_err(super::mdm_error)?
        .ok_or_else(|| {
            ApiError::unprocessable(format!(
                "Zähler {zaehler_id}: no Zählzeit window covers {local_dt} — \
                 the tariff zone is undetermined"
            ))
        })?;
    Ok(Json(serde_json::json!({
        "zaehler_id": zaehler_id,
        "local_datetime": local_dt.to_string(),
        "tariff_zone": zone,
    })))
}

#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TariffZoneQuery {
    /// ISO 8601 local datetime, e.g. `2025-07-10T14:30:00`.
    pub datetime: Option<String>,
}

// ── §42c EnWG Energy-Sharing metering eligibility ─────────────────────────────

/// Capability verdict for one Messlokation under §42c Abs. 1 EnWG.
#[derive(Debug, Serialize, ToSchema)]
pub struct SharingEligibilityResponse {
    /// Messlokations-ID that was assessed.
    pub melo_id: String,
    /// Marktlokation the MeLo belongs to, when linked.
    pub malo_id: Option<String>,
    /// `QUALIFIED` · `DISQUALIFIED` · `UNKNOWN`.
    pub capability: String,
    /// Qualifying statutory limb, when one was established — a stable code,
    /// `ZAEHLERSTANDSGANGMESSUNG` or `REGISTRIERENDE_LEISTUNGSMESSUNG`.
    pub basis: Option<String>,
    /// Citation for `basis`.
    pub legal_basis: Option<String>,
    /// What an operator must do to make this point eligible.
    pub required_action: String,
    /// Why the point does not qualify, or which master data is missing —
    /// stable codes from `metering`'s `Finding`, plus marktd's own
    /// `KEIN_BILANZIERUNGSGEBIET` (§42c Abs. 4 requires a shared Gebiet until
    /// 01.06.2028, which is master data rather than metering).
    pub reasons: Vec<String>,
    /// Bilanzierungsgebiet — §42c Abs. 4 requires all participants to share one
    /// until 1 June 2028.
    pub bilanzierungsgebiet: Option<String>,
    /// Inputs the verdict was derived from, for audit.
    pub evidence: SharingEligibilityEvidence,
}

/// Master-data inputs behind a [`SharingEligibilityResponse`].
#[derive(Debug, Serialize, ToSchema)]
pub struct SharingEligibilityEvidence {
    /// BO4E `Zaehlertyp` of the meter installed at this MeLo.
    pub zaehlertyp: Option<String>,
    /// BO4E `Zaehler.istFernauslesbar`.
    pub ist_fernauslesbar: Option<bool>,
    /// `Marktlokation.bilanzierungsmethode`.
    pub bilanzierungsmethode: Option<String>,
}

/// `GET /api/v1/melos/{melo_id}/sharing-eligibility`
///
/// Answer whether a Messlokation can take part in a §42c EnWG Energy-Sharing
/// community, from **master data only**.
///
/// §42c Abs. 1 admits a point measured by Zählerstandsgangmessung (§2 Satz 1
/// Nr. 27 MsbG) **or** by viertelstündliche registrierende Leistungsmessung.
/// Those are independent limbs — a conventional RLM meter installed before the
/// iMSys rollout qualifies without a Smart-Meter-Gateway.
///
/// This endpoint reports **capability**, not delivery. A point can be capable
/// while no quarter-hour series is actually arriving; `edmd`'s readiness report
/// (`GET /api/v1/sharing/readiness`) joins observed intervals to close that gap.
/// The decision logic itself is `metering::allocation::sharing`, shared by both services.
#[utoipa::path(
    get,
    path = "/api/v1/melos/{melo_id}/sharing-eligibility",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID")),
    responses(
        (status = 200, description = "Capability verdict", body = SharingEligibilityResponse),
        (status = 403, description = "Cedar denied"),
        (status = 404, description = "MeLo not found"),
        (status = 422, description = "Contradictory master data — e.g. a moderne Messeinrichtung balanced as RLM"),
    ),
    tag = "melo"
)]

/// BO4E `Zaehlertyp` wire value → the § 42c distinction `metering` models.
///
/// `metering` takes typed inputs rather than free text. The parse belongs here:
/// this is the boundary that reads the column and the layer that knows the value
/// came from BO4E rather than from somewhere else.
///
/// Everything that is a meter but neither an iMSys nor a moderne Messeinrichtung
/// is `Conventional` — Drehstrom-, Wechselstrom- and Ferrariszähler differ in
/// ways § 42c does not turn on. `None` only for an *absent* value, which is a
/// different finding (`ZaehlertypMissing`) from "some other meter".
fn parse_zaehlertyp(raw: &str) -> Option<metering::allocation::sharing::Zaehlertyp> {
    use metering::allocation::sharing::Zaehlertyp as Z;
    match raw.trim().to_ascii_uppercase().as_str() {
        "" => None,
        "INTELLIGENTES_MESSSYSTEM" => Some(Z::IntelligentesMesssystem),
        "MODERNE_MESSEINRICHTUNG" => Some(Z::ModerneMesseinrichtung),
        _ => Some(Z::Conventional),
    }
}

/// `Marktlokation.bilanzierungsmethode` wire value → the typed method.
///
/// `TLP` is matched by prefix: BO4E spells the temperature-dependent profiles
/// `TLP_TAGESPARAMETER` and friends, and every one of them is Gas — which
/// § 42c, being Strom-only, can never qualify. An unrecognised value is `None`
/// rather than a guess, so it surfaces as `BilanzierungsmethodeMissing`.
fn parse_bilanzierungsmethode(
    raw: &str,
) -> Option<metering::allocation::sharing::Bilanzierungsmethode> {
    use metering::allocation::sharing::Bilanzierungsmethode as B;
    let v = raw.trim().to_ascii_uppercase();
    match v.as_str() {
        "RLM" => Some(B::Rlm),
        "SLP" => Some(B::Slp),
        "IMS" => Some(B::Ims),
        "PAUSCHAL" => Some(B::Pauschal),
        _ if v.starts_with("TLP") => Some(B::Tlp),
        _ => None,
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/melos/{melo_id}/sharing-eligibility",
    tag = "device",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID")),
    responses(
        (status = 200, description = "OK", body = SharingEligibilityResponse),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_sharing_eligibility(
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(melo_id): Path<String>,
) -> ApiResult<Json<SharingEligibilityResponse>> {
    use metering::allocation::sharing::{Capability, MeteringCapabilityInput, assess_capability};

    enforcer
        .check(&claims.principal(), "read-sharing-eligibility", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;

    // One join: MeLo → MaLo (Bilanzierungsmethode/-gebiet) → Zaehler (Typ,
    // Fernauslesbarkeit). The MeLo may have no MaLo and no meter yet; LEFT JOINs
    // keep those cases reportable instead of 404-ing a point that simply lacks
    // master data.
    //
    // Only `zaehler` is tenant-scoped. `melo` and `malo` are keyed by their
    // market-wide identifiers and carry no `tenant` column — the schema's
    // division between identity and this deployment's own state — so scoping
    // them is not merely unnecessary, it names a column that does not exist.
    let row = sqlx::query(
        r"SELECT m.melo_id,
                 m.malo_id,
                 ma.bilanzierungsmethode,
                 ma.bilanzierungsgebiet,
                 z.zaehler_typ,
                 z.data ->> 'istFernauslesbar' AS ist_fernauslesbar
            FROM melo m
            LEFT JOIN malo    ma ON ma.malo_id = m.malo_id
            LEFT JOIN zaehler z  ON z.melo_id  = m.melo_id AND z.tenant = $2
           WHERE m.melo_id = $1
           ORDER BY z.updated_at DESC NULLS LAST
           LIMIT 1",
    )
    .bind(&melo_id)
    .bind(&tenant)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        tracing::warn!(melo_id = %melo_id, error = %e, "sharing-eligibility query failed");
        ApiError::Internal(anyhow::anyhow!(e).context("sharing-eligibility query"))
    })?
    .ok_or(ApiError::NotFound)?;

    use sqlx::Row as _;
    let malo_id: Option<String> = row.try_get("malo_id").unwrap_or(None);
    let bilanzierungsmethode: Option<String> = row.try_get("bilanzierungsmethode").unwrap_or(None);
    let bilanzierungsgebiet: Option<String> = row.try_get("bilanzierungsgebiet").unwrap_or(None);
    let zaehlertyp: Option<String> = row.try_get("zaehler_typ").unwrap_or(None);
    let ist_fernauslesbar = row
        .try_get::<Option<String>, _>("ist_fernauslesbar")
        .unwrap_or(None)
        .and_then(|s| s.parse::<bool>().ok());

    let input = MeteringCapabilityInput {
        zaehlertyp: zaehlertyp.as_deref().and_then(parse_zaehlertyp),
        ist_fernauslesbar,
        bilanzierungsmethode: bilanzierungsmethode
            .as_deref()
            .and_then(parse_bilanzierungsmethode),
        // marktd holds no SMGW session state; edmd owns that signal.
        smgw_operational: None,
    };
    // Master data that cannot all be true (a moderne Messeinrichtung balanced
    // as RLM, a conventional meter as IMS) is refused rather than assessed:
    // any verdict over it would be a guess.
    let (capability, findings) = assess_capability(&input).map_err(|contradiction| {
        ApiError::unprocessable(format!(
            "MeLo {melo_id}: contradictory master data — {contradiction}"
        ))
    })?;

    // `assess_capability` returns typed `Finding`s, each with a stable wire code
    // — `Debug` formatting would put a Rust variant name on the API. marktd's
    // own finding, which the crate cannot know about because Bilanzierungsgebiet
    // is master data rather than metering, is appended here rather than being
    // pushed into the crate's vocabulary.
    let mut reasons: Vec<String> = findings.iter().map(|f| f.as_str().to_owned()).collect();

    if bilanzierungsgebiet.is_none() {
        reasons.push("KEIN_BILANZIERUNGSGEBIET".to_owned());
    }

    let (cap_label, basis) = match capability {
        Capability::Qualified(b) => ("QUALIFIED", Some(b)),
        Capability::Disqualified => ("DISQUALIFIED", None),
        Capability::Unknown => ("UNKNOWN", None),
    };

    let required_action = match capability {
        Capability::Qualified(_) => "Lieferung der Viertelstundenwerte in edmd prüfen",
        Capability::Disqualified => "iMSys-Rollout oder RLM-Umbau beauftragen",
        Capability::Unknown => "Stammdaten vervollständigen",
    };

    Ok(Json(SharingEligibilityResponse {
        melo_id,
        malo_id,
        capability: cap_label.to_owned(),
        basis: basis.map(|b| b.as_str().to_owned()),
        legal_basis: basis.map(|b| b.legal_basis().to_owned()),
        required_action: required_action.to_owned(),
        reasons,
        bilanzierungsgebiet,
        evidence: SharingEligibilityEvidence {
            zaehlertyp,
            ist_fernauslesbar,
            bilanzierungsmethode,
        },
    }))
}

/// Render a window boundary as `HH:MM` for the BO4E `Zaehlzeitdefinition`
/// projection, which carries switch times as strings.
fn hhmm(t: time::Time) -> String {
    format!("{:02}:{:02}", t.hour(), t.minute())
}

/// Enqueue `evt` on the write's transaction and commit both.
async fn enqueue_and_commit(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    evt: &crate::events::MarktEvent,
) -> anyhow::Result<()> {
    crate::outbox::enqueue(&mut tx, evt).await?;
    tx.commit().await?;
    Ok(())
}
