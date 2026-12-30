//! NeLo (Netz-Element-Lokation) REST handlers.
//!
//! Routes:
//!   PUT  /api/v1/nelos/:id           — upsert a NeLo (schema-validated `Netzlokation` BO4E)
//!   GET  /api/v1/nelos/:id           — get a single NeLo — returns typed `Netzlokation`
//!   GET  /api/v1/nelos               — list NeLos (?nb_mp_id=… filters by Netzbetreiber)
//!   GET  /api/v1/nelos/missing       — Marktlokationen of an NB without a Netzlokation
//!
//! A Netzlokation is where energy crosses the operator's grid boundary. The
//! `nelo_id` is a NeLo-ID ([`rubo4e::identifiers::NeloId`]), neither an EIC nor
//! a BDEW-Codenummer.
//!
//! ## Hard cut — typed API (same pattern as Marktlokation)
//!
//! PUT body: `rubo4e::current::Netzlokation` JSON (camelCase).
//! GET returns: `NetzlokationResponse` with `data: rubo4e::current::Netzlokation`.
//!
//! Validation on PUT is [the BO4E gate](mako_markt::bo4e::decode) — `_typ`,
//! schema, out-of-schema enums by JSON-path, BO4E's own rules — followed by
//! this endpoint's mako profile: `sparte` is **required** despite BO4E making
//! it optional, and must be `STROM` or `GAS`, because market communication is a
//! two-commodity affair where BO4E's `Sparte` has seven values.
//!
//! Every typed SQL column is then derived from the object the gate returned.
//! Only `nb_mp_id` rides in the envelope, and only because `Netzlokation`
//! declares no Netzbetreiber field for it to duplicate.

use mako_service::ApiError;
use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use mako_markt::{
    domain::Sparte,
    error::MdmError,
    repository::{NeLoRecord, PageResult},
};
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use rubo4e::current::Netzlokation;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::pg::{PgNeLoRepository, nelo::MaloOhneNelo};

use super::{
    Claims, IfMatch, IntoMdmResponse as _, Tenant, etag, malformed_if_match, parse_if_match,
};

/// Extension alias — concrete type so AFIT dispatches statically.
pub type NeLoRepoExt = Arc<PgNeLoRepository>;

// ── BO4E validation helpers ───────────────────────────────────────────────────

/// Validate and normalise a `Netzlokation` payload through the BO4E gate,
/// returning it alongside its canonical serialization.
fn normalize_netzlokation(
    data: serde_json::Value,
) -> mako_service::ApiResult<(Netzlokation, serde_json::Value)> {
    let nelo: Netzlokation = mako_markt::bo4e::decode(data).map_err(|e| super::bo4e_refusal(&e))?;
    let canonical = super::serialise_or_500(&nelo)?;
    Ok((nelo, canonical))
}

/// Deserialise stored JSONB as `Netzlokation`. Returns `None` on schema drift.
fn deserialize_stored_nelo(data: serde_json::Value, nelo_id: &str) -> Option<Netzlokation> {
    serde_json::from_value::<Netzlokation>(data)
        .map_err(|e| {
            tracing::error!(
                nelo_id,
                error = %e,
                "schema drift: stored NeLo data is not a valid Netzlokation — \
                 re-PUT with a valid BO4E payload"
            );
        })
        .ok()
}

// ── DTOs ──────────────────────────────────────────────────────────────────────

/// PUT body — the BO4E `Netzlokation` in `data`, plus what the BO does not carry.
///
/// `nb_mp_id` is the one envelope field: it is an indexed column and
/// `Netzlokation` declares no Netzbetreiber. `sparte` is indexed too, but the
/// BO declares it, so it is derived from the payload and required by the
/// endpoint's profile.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NeLoUpsertRequest {
    /// Owning Netzbetreiber MP-ID (indexed column, required for filtering).
    ///
    /// mako's own: `Netzlokation` declares no Netzbetreiber field, so this is
    /// not a restatement of anything the BO carries.
    pub nb_mp_id: String,
    /// Full `rubo4e::current::Netzlokation` payload (BO4E camelCase JSON).
    ///
    /// Crosses [the BO4E gate](mako_markt::bo4e::decode), and then this
    /// endpoint's own profile: `sparte` is **required** despite BO4E making it
    /// optional, and must be `STROM` or `GAS` — MaKo is a two-commodity market
    /// by regulation, while BO4E's `Sparte` also covers Fernwärme, Wasser and
    /// Abwasser.
    ///
    /// `sparte` is **not** an envelope field: the BO declares it, and two
    /// sources for one fact would let a caller file a Netzlokation under `GAS`
    /// while its stored document says `STROM`. The column is what every query
    /// reads.
    #[schema(value_type = Object)]
    pub data: serde_json::Value,
}

/// GET response — returns typed `Netzlokation` BO4E payload.
#[derive(Debug, Serialize, ToSchema)]
pub struct NetzlokationResponse {
    /// The NeLo-ID: `E`, nine characters `[A-Z0-9]` and a check digit.
    pub nelo_id: String,
    /// Owning Netzbetreiber MP-ID.
    pub nb_mp_id: String,
    /// Sparte extracted from the `Netzlokation` payload.
    #[schema(value_type = String, example = "STROM")]
    pub sparte: String,
    /// `true` if this NeLo has a Steuerkanal (Redispatch 2.0 remote-control).
    pub steuerkanal: Option<bool>,
    /// gMSB Marktrolle — `eigenschaftMsbLokation` in BO4E.
    pub eigenschaft_msb_lokation: Option<String>,
    /// gMSB MP-ID — `grundzustaendigerMsbCodenr` in BO4E.
    pub grundzustaendiger_msb_codenr: Option<String>,
    /// Full validated `rubo4e::current::Netzlokation` — canonical BO4E camelCase.
    #[schema(value_type = Object)]
    pub data: Netzlokation,
    pub version: i64,
    pub updated_at: String,
}

impl NetzlokationResponse {
    fn from_record(rec: NeLoRecord) -> Self {
        let nelo_id = rec.nelo_id.clone();
        let nelo = deserialize_stored_nelo(rec.data.clone(), &nelo_id).unwrap_or_else(|| {
            // Schema drift — return a minimal valid Netzlokation.
            // The operator must re-PUT to fix the stored data.
            Netzlokation::default()
        });
        Self {
            nelo_id,
            nb_mp_id: rec.nb_mp_id,
            sparte: rec.sparte.to_string(),
            steuerkanal: rec.steuerkanal,
            eigenschaft_msb_lokation: rec.eigenschaft_msb_lokation,
            grundzustaendiger_msb_codenr: rec.grundzustaendiger_msb_codenr,
            data: nelo,
            version: rec.version,
            updated_at: rec.updated_at.to_string(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NetzlokationListResponse {
    pub items: Vec<NetzlokationResponse>,
    pub total: u64,
    pub page: u32,
    pub size: u32,
}

impl From<PageResult<NeLoRecord>> for NetzlokationListResponse {
    fn from(p: PageResult<NeLoRecord>) -> Self {
        Self {
            items: p
                .items
                .into_iter()
                .map(NetzlokationResponse::from_record)
                .collect(),
            total: p.total,
            page: p.page,
            size: p.size,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct NeLoListQuery {
    /// Filter by owning Netzbetreiber GLN.
    #[serde(default)]
    pub nb_mp_id: Option<String>,
    #[param(example = 0)]
    #[serde(default)]
    pub page: u32,
    #[param(example = 50)]
    #[serde(default = "default_size")]
    pub size: u32,
}

fn default_size() -> u32 {
    50
}

/// From this day every Netzlokation has a NeLo-ID: „Ausnahmslose Vergabe von
/// Netzlokations-ID ab dem 01.10.2027“ (BK6-24-210-1, Tz. 9 c, S. 4).
pub const NELO_ID_PFLICHT_AB: time::Date = time::macros::date!(2027 - 10 - 01);

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct NeLoMissingQuery {
    /// The Netzbetreiber whose grid is listed.
    #[param(value_type = String, example = "9900357000004")]
    pub nb_mp_id: rubo4e::identifiers::MarktpartnerId,
    #[param(example = 0)]
    #[serde(default)]
    pub page: u32,
    #[param(example = 50)]
    #[serde(default = "default_size")]
    pub size: u32,
}

/// The Marktlokationen the NB has yet to assign a NeLo-ID to.
#[derive(Debug, Serialize, ToSchema)]
pub struct NeLoMissingResponse {
    /// The day from which none may be missing.
    #[schema(value_type = String, format = Date)]
    pub required_from: time::Date,
    pub total: u64,
    pub page: u32,
    pub items: Vec<MaloOhneNelo>,
}

/// The NeLo-ID, or the refusal of one whose shape or check digit is wrong.
pub(super) fn gueltige_nelo_id(id: &str) -> Result<String, ApiError> {
    rubo4e::identifiers::NeloId::new(id)
        .map(|id| id.to_string())
        .map_err(|e| {
            ApiError::unprocessable(format!("`{id}` is not a NeLo-ID: {e}"))
                .with_code("invalid_nelo_id")
        })
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// PUT /api/v1/nelos/:id
///
/// Insert or update a Netz-Element-Lokation.
///
/// Body must be a valid `rubo4e::current::Netzlokation` JSON object (camelCase).
/// Returns 422 on wrong `_typ` or invalid enum values.
/// Supply `If-Match` header for optimistic concurrency; omit for unconditional upsert.
#[utoipa::path(
    put,
    path = "/api/v1/nelos/{id}",
    tag = "nelo",
    params(("id" = String, Path, description = "Identifier of the resource")),
    request_body = NeLoUpsertRequest,
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_nelo(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(repo): Extension<NeLoRepoExt>,
    Path(nelo_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<NeLoUpsertRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-nelo", &tenant)
        .is_err()
    {
        return MdmError::Forbidden {
            reason: "access denied",
        }
        .into_response();
    }

    let nelo_id = match gueltige_nelo_id(&nelo_id) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };

    // Validate and canonicalise the BO4E Netzlokation payload.
    let (typed_nelo, canonical_data) = match normalize_netzlokation(body.data) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    if let Some(im_dokument) = &typed_nelo.netzlokations_id
        && im_dokument.to_string() != nelo_id
    {
        return ApiError::unprocessable(format!(
            "the document names Netzlokation {im_dokument}, the path {nelo_id}"
        ))
        .with_code("nelo_id_mismatch")
        .into_response();
    }

    // The mako profile for this endpoint: BO4E makes `sparte` optional, marktd
    // does not — it is an indexed column every query filters on, and MaKo knows
    // only two commodities where BO4E knows seven.
    let sparte = match typed_nelo.sparte {
        Some(rubo4e::current::Sparte::Strom) => Sparte::Strom,
        Some(rubo4e::current::Sparte::Gas) => Sparte::Gas,
        Some(other) => {
            return ApiError::unprocessable_with(
                format!(
                    "sparte {} is a BO4E value, but market communication covers \
                     only STROM and GAS",
                    other.as_wire()
                ),
                serde_json::json!({ "code": "mako.profile", "field": "sparte" }),
            )
            .into_response();
        }
        None => {
            return ApiError::unprocessable_with(
                "sparte is required on a Netzlokation stored by marktd, though BO4E \
                 makes it optional — it is the indexed column every query filters on",
                serde_json::json!({ "code": "mako.profile", "field": "sparte" }),
            )
            .into_response();
        }
    };

    // Typed SQL columns, derived from the validated BO4E struct — the single
    // derivation. `as_wire()` and not `format!("{r:?}")`: `Debug` renders
    // `Marktrolle::Nb` as `"Nb"`, not the BO4E wire value `"NB"`.
    let steuerkanal = typed_nelo.steuerkanal;
    let eigenschaft_msb_lokation = typed_nelo.eigenschaft_msb_lokation.map(|r| r.as_wire());
    let grundzustaendiger_msb_codenr = typed_nelo
        .grundzustaendiger_msb_codenr
        .as_ref()
        .map(ToString::to_string);

    let if_match = match parse_if_match(&headers) {
        IfMatch::Absent | IfMatch::Any => None,
        IfMatch::Version(v) => Some(v),
        // Refuse rather than fall back to an unconditional write: the caller
        // asked for a conditional one and would otherwise be told it succeeded.
        IfMatch::Malformed => return malformed_if_match(),
    };
    let rec = NeLoRecord {
        nelo_id,
        tenant,
        name: None,
        sparte,
        netzebene: None,
        nb_mp_id: body.nb_mp_id,
        steuerkanal,
        eigenschaft_msb_lokation: eigenschaft_msb_lokation.map(ToOwned::to_owned),
        grundzustaendiger_msb_codenr,
        data: canonical_data,
        version: 0,
        updated_at: time::OffsetDateTime::now_utc(),
    };

    match repo.upsert(rec, if_match).await {
        Ok(new_version) => {
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert("ETag", etag(new_version).parse().unwrap());
            (StatusCode::OK, resp_headers).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// GET /api/v1/nelos/:id
///
/// Retrieve a single NeLo. Returns a typed `NetzlokationResponse` with the
/// full `rubo4e::current::Netzlokation` BO4E payload in the `data` field.
#[utoipa::path(
    get,
    path = "/api/v1/nelos/{id}",
    tag = "nelo",
    params(("id" = String, Path, description = "Identifier of the resource")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_nelo(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(repo): Extension<NeLoRepoExt>,
    Path(nelo_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-nelo", &tenant)
        .is_err()
    {
        return MdmError::Forbidden {
            reason: "access denied",
        }
        .into_response();
    }
    match repo.find(&nelo_id, &tenant).await {
        Ok(Some(rec)) => {
            let version = rec.version;
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert("ETag", etag(version).parse().unwrap());
            (
                StatusCode::OK,
                resp_headers,
                Json(NetzlokationResponse::from_record(rec)),
            )
                .into_response()
        }
        Ok(None) => {
            ApiError::not_found(format!("Netzlokation {nelo_id} not found")).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// GET /api/v1/nelos
///
/// List NeLos for this tenant.  Pass `?nb_mp_id=<GLN>` to filter by Netzbetreiber.
#[utoipa::path(
    get,
    path = "/api/v1/nelos",
    tag = "nelo",
    params(NeLoListQuery),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_nelos(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(repo): Extension<NeLoRepoExt>,
    Query(query): Query<NeLoListQuery>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-nelo", &tenant)
        .is_err()
    {
        return MdmError::Forbidden {
            reason: "access denied",
        }
        .into_response();
    }
    let page_result = if let Some(nb_mp_id) = &query.nb_mp_id {
        repo.list_by_nb(nb_mp_id, &tenant, query.page, query.size)
            .await
    } else {
        repo.list_by_tenant(&tenant, query.page, query.size).await
    };
    match page_result {
        Ok(page) => Json(NetzlokationListResponse::from(page)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// GET /api/v1/nelos/missing
///
/// The Strom Marktlokationen in the Netzbetreiber's grid that no Netzlokation is
/// assigned to today — the work list for the NeLo-ID every Netzlokation carries
/// from `required_from`.
#[utoipa::path(
    get,
    path = "/api/v1/nelos/missing",
    tag = "nelo",
    params(NeLoMissingQuery),
    responses(
        (status = 200, description = "OK", body = NeLoMissingResponse),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_missing_nelos(
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    claims: Claims,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(repo): Extension<NeLoRepoExt>,
    Query(query): Query<NeLoMissingQuery>,
) -> mako_service::ApiResult<Json<NeLoMissingResponse>> {
    enforcer
        .check(&claims.principal(), "read-nelo", &tenant)
        .map_err(|_| ApiError::Forbidden)?;
    let page = repo
        .malos_ohne_nelo(
            query.nb_mp_id.as_ref(),
            &tenant,
            mako_fristen::heute(),
            query.page,
            query.size,
        )
        .await
        .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?;
    Ok(Json(NeLoMissingResponse {
        required_from: NELO_ID_PFLICHT_AB,
        total: page.total,
        page: page.page,
        items: page.items,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_nelo_id_with_its_check_digit_is_stored() {
        assert_eq!(gueltige_nelo_id("E0000000001").unwrap(), "E0000000001");
        for falsch in ["E0000000002", "11XEXAMPLE-NB--W", "9900357000004", ""] {
            assert!(gueltige_nelo_id(falsch).is_err(), "{falsch}");
        }
    }
}
