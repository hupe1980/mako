//! Kunden, portal identities, and the DSGVO data-subject rights.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_markt::bo4e::Bo4e;
use mako_service::{
    ApiError, ApiResult, Json,
    oidc::{Claims, CustomerClaims},
};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    CedarEnforcer, Ctx, authorize, canonical_bo4e, ok, refuse_undefined_fields, require_kunde,
};
use crate::pg;

fn validate_reseller_evidence(
    evidence: Option<&[mako_markt::domain::ElectricityResellerEvidence]>,
) -> ApiResult<()> {
    if evidence
        .into_iter()
        .flatten()
        .any(|entry| !entry.is_valid())
    {
        return Err(ApiError::unprocessable(
            "Each reseller document needs a reference and an ordered validity period.",
        )
        .with_code("reseller_evidence_invalid"));
    }
    Ok(())
}

pub(super) fn portal_write(result: pg::PortalWrite) -> ApiResult<Uuid> {
    match result {
        pg::PortalWrite::Saved(id) => Ok(id),
        pg::PortalWrite::CustomerNotFound => Err(ApiError::NotFound),
        pg::PortalWrite::InvalidSubject => {
            Err(ApiError::unprocessable("oidc_sub is required").with_code("invalid_portal_subject"))
        }
        pg::PortalWrite::SubjectTaken => {
            Err(ApiError::unprocessable("portal identity unavailable")
                .with_code("portal_identity_unavailable"))
        }
        pg::PortalWrite::LimitReached => Err(ApiError::unprocessable(
            "maximum active identities reached — deactivate one first",
        )
        .with_code("portal_identity_limit")),
    }
}

// ── Kunde ─────────────────────────────────────────────────────────────────────

/// `POST /api/v1/kunden` — create or update a customer profile (B2C or B2B).
///
/// Idempotent on `erp_customer_id`. When `oidc_sub` is supplied the primary portal
/// identity is created in the same transaction.
#[utoipa::path(
    post,
    path = "/api/v1/kunden",
    tag = "kunden",
    request_body(content = serde_json::Value, description = "Customer data. Each electricity_reseller_evidence entry has reference, valid_from and valid_until."),
    responses(
        (status = 201, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn create_kunde(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Json(input): Json<pg::CreateKundeInput>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&enforcer, &claims, "write-kunde", ctx.tenant())?;
    validate_reseller_evidence(input.electricity_reseller_evidence.as_deref())?;
    if input.oidc_sub.is_some() {
        authorize(
            &enforcer,
            &claims,
            "manage-portal-identitaeten",
            ctx.tenant(),
        )?;
    }
    let id = portal_write(
        pg::upsert_kunde(
            &ctx.pool,
            ctx.tenant(),
            &input,
            ctx.cfg.max_identitaeten_per_kunde,
        )
        .await
        .map_err(ApiError::Internal)?,
    )?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "customer_id": id })),
    ))
}

/// `GET /api/v1/kunden/{id}` — customer profile, active MaLos and portal users.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    extensions(("x-mcp" = json!({"tool":"get_kunde","level":"read","manual":true}))),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get_kunde(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-kunde", ctx.tenant())?;
    let kunde = require_kunde(&ctx, id).await?;
    let (malo_ids, identitaeten) = tokio::try_join!(
        pg::list_aktive_malo_ids(&ctx.pool, id, ctx.tenant()),
        pg::list_identitaeten(&ctx.pool, id, ctx.tenant()),
    )
    .map_err(ApiError::Internal)?;
    ok(serde_json::json!({
        "kunde": kunde,
        "active_malo_ids": malo_ids,
        "identitaeten": identitaeten,
    }))
}

/// `PUT /api/v1/kunden/{id}` — partial update; absent fields keep their value.
#[utoipa::path(
    put,
    path = "/api/v1/kunden/{id}",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "Customer changes. Omit electricity_reseller_evidence to keep the documents or send an empty array to clear them."),
    responses(
        (status = 204, description = "Done"),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn update_kunde(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
    Json(input): Json<pg::UpdateKundeInput>,
) -> ApiResult<StatusCode> {
    authorize(&enforcer, &claims, "write-kunde", ctx.tenant())?;
    validate_reseller_evidence(input.electricity_reseller_evidence.as_deref())?;
    if pg::update_kunde(&ctx.pool, id, ctx.tenant(), &input)
        .await
        .map_err(ApiError::Internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct KundenListQuery {
    pub kundentyp: Option<String>,
    pub limit: Option<i64>,
}

/// `GET /api/v1/kunden` — operator list view.
#[utoipa::path(
    get,
    path = "/api/v1/kunden",
    tag = "kunden",
    params(KundenListQuery),
    extensions(("x-mcp" = json!({"tool":"list_alle_kunden","level":"read","manual":true}))),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn list_kunden(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Query(q): Query<KundenListQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-kunde", ctx.tenant())?;
    let rows = pg::list_kunden(
        &ctx.pool,
        ctx.tenant(),
        q.kundentyp.as_deref(),
        q.limit.unwrap_or(100).clamp(1, 1000),
    )
    .await
    .map_err(ApiError::Internal)?;
    ok(serde_json::json!({ "count": rows.len(), "kunden": rows }))
}

/// `GET /api/v1/kunden/by-sub/{sub}` — resolve an OIDC subject to a customer.
///
/// The response carries exactly the MaLos this identity may see, already
/// narrowed by its `standort_filter`.
///
/// ## Whose subject is being resolved
///
/// A caller asking about **their own** subject is asking what the portal is
/// entitled to show them, so a customer token reaches it. Any other subject is
/// a foreign customer's profile, contracts and market locations, so resolving
/// one is an operator read. The two are different Cedar actions, chosen here by
/// comparing the path against the verified token — never by trusting the path.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/by-sub/{sub}",
    tag = "kunden",
    params(("sub" = String, Path, description = "The OIDC subject")),
    extensions(("x-mcp" = json!({"tool":"get_kunde_by_sub","level":"read","manual":true}))),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get_kunde_by_sub(
    CustomerClaims(claims): CustomerClaims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(oidc_sub): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let claims = Claims(claims);
    if oidc_sub == claims.sub() {
        authorize(&enforcer, &claims, "read-own-portal-identity", ctx.tenant())?;
    } else {
        authorize(&enforcer, &claims, "read-kunde", ctx.tenant())?;
    }
    let view = pg::fetch_kunde_by_sub(&ctx.pool, &oidc_sub, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    ok(serde_json::json!({
        "kunde": view.kunde,
        "active_malo_ids": view.active_malo_ids,
        "vertraege_count": view.contract_count,
        "standort_filter": view.standort_filter,
    }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AuthenticateQuery {
    pub malo_id: String,
}

/// `GET /api/v1/kunden/authenticate?malo_id=…` — the portal authorization check.
///
/// The `sub` comes from the **verified** token, then this answers whether that
/// customer owns `malo_id` within their site scope.
///
/// `supplies` are the customer's own supply periods at the Marktlokation, ended
/// ones included, and `sole_occupant` says that nobody else was ever supplied
/// there. A Marktlokation outlives its customers, so data keyed by `malo_id`
/// alone is the caller's only inside these periods.
///
/// ## Anti-enumeration
///
/// Every "not authorized" outcome — unknown sub, sub with no customer, customer
/// that does not own the MaLo, MaLo outside the identity's `standort_filter` —
/// returns the **same 403**. A distinct 404 for "no such customer" would let a
/// holder of any valid token probe which subjects and MaLo IDs exist
/// (DSGVO Art. 32). Only a genuine server fault returns 500.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/authenticate",
    tag = "kunden",
    params(AuthenticateQuery),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn authenticate(
    CustomerClaims(claims): CustomerClaims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Query(q): Query<AuthenticateQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let claims = Claims(claims);
    authorize(
        &enforcer,
        &claims,
        "authenticate-portal-identity",
        ctx.tenant(),
    )?;
    let sub = claims.sub().to_owned();
    let view = pg::fetch_kunde_by_sub(&ctx.pool, &sub, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::Forbidden)?;
    if !view.active_malo_ids.contains(&q.malo_id) {
        return Err(ApiError::Forbidden);
    }
    let kunde = view.kunde;
    let occupancy = pg::fetch_occupancy(
        &ctx.pool,
        ctx.tenant(),
        kunde.id,
        &q.malo_id,
        view.standort_filter.as_deref(),
    )
    .await
    .map_err(ApiError::Internal)?;

    // Best-effort audit trail: a failed stamp must not deny a valid request.
    if let Err(e) = pg::update_letzter_login(&ctx.pool, view.identity_id, ctx.tenant()).await {
        tracing::warn!(error = %e, "vertragd: letzter_login update failed");
    }

    ok(serde_json::json!({
        "customer_id": kunde.id,
        "kunden_nr": kunde.kunden_nr,
        "kundentyp": kunde.kundentyp,
        "malo_id": q.malo_id,
        "supplies": occupancy.supplies,
        "sole_occupant": occupancy.sole_occupant,
    }))
}

// ── Portal identities ─────────────────────────────────────────────────────────

/// `POST /api/v1/kunden/{id}/identitaeten` — add or update a portal user.
#[utoipa::path(
    post,
    path = "/api/v1/kunden/{id}/identitaeten",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "`UpsertIdentitaetInput`"),
    responses(
        (status = 201, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn upsert_identitaet(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
    Json(input): Json<pg::UpsertIdentitaetInput>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(
        &enforcer,
        &claims,
        "manage-portal-identitaeten",
        ctx.tenant(),
    )?;
    let id = portal_write(
        pg::upsert_identitaet(
            &ctx.pool,
            customer_id,
            ctx.tenant(),
            &input,
            ctx.cfg.max_identitaeten_per_kunde,
        )
        .await
        .map_err(ApiError::Internal)?,
    )?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": id,
            "customer_id": customer_id,
            "oidc_sub": input.oidc_sub,
        })),
    ))
}

/// `GET /api/v1/kunden/{id}/identitaeten` — active portal users.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/identitaeten",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn list_identitaeten(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-portal-identitaeten", ctx.tenant())?;
    require_kunde(&ctx, customer_id).await?;
    let rows = pg::list_identitaeten(&ctx.pool, customer_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    ok(rows)
}

/// `DELETE /api/v1/kunden/{id}/identitaeten/{sub}` — revoke portal access.
#[utoipa::path(
    delete,
    path = "/api/v1/kunden/{id}/identitaeten/{sub}",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id"), ("sub" = String, Path, description = "The OIDC subject")),
    responses(
        (status = 204, description = "Done"),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn delete_identitaet(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path((customer_id, oidc_sub)): Path<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    authorize(
        &enforcer,
        &claims,
        "manage-portal-identitaeten",
        ctx.tenant(),
    )?;
    require_kunde(&ctx, customer_id).await?;
    if pg::deactivate_identitaet_by_sub(&ctx.pool, customer_id, ctx.tenant(), &oidc_sub)
        .await
        .map_err(ApiError::Internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

// ── BO4E sub-objects ──────────────────────────────────────────────────────────

/// `PUT /api/v1/kunden/{id}/person` — store the BO4E `Person` of a B2C customer.
///
/// The body is a `Bo4e<Person>`, so the gate — `_typ`, schema, strict enums,
/// BO4E rules — runs as `serde` deserialises it: `anrede` and `titel` are real
/// enum members, and the stored JSON is the canonical camelCase round-trip,
/// which is what makes a DSGVO Art. 15 disclosure structured rather than a
/// free-text blob. The strict-enum stage matters because the round-trip, not
/// the request, is stored, and a BO4E enum decoding to its `Unknown` catch-all
/// serialises back as the literal `"UNKNOWN"`, replacing what the caller sent.
/// A key BO4E does not define is refused ([`Bo4e::ensure_no_undefined_fields`](mako_markt::bo4e::Bo4e::ensure_no_undefined_fields)).
#[utoipa::path(
    put,
    path = "/api/v1/kunden/{id}/person",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "`Bo4e<Person>`"),
    responses(
        (status = 204, description = "Done"),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_person(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
    Json(person): Json<Bo4e<rubo4e::current::Person>>,
) -> ApiResult<StatusCode> {
    authorize(&enforcer, &claims, "write-kunde", ctx.tenant())?;
    refuse_undefined_fields(&person)?;
    let canonical = canonical_bo4e(&person)?;
    if pg::upsert_person(&ctx.pool, id, ctx.tenant(), canonical)
        .await
        .map_err(ApiError::Internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

/// `GET /api/v1/kunden/{id}/person`
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/person",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get_person(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-kunde", ctx.tenant())?;
    pg::fetch_person(&ctx.pool, id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `PUT /api/v1/kunden/{id}/zahlungsinformation` — IBAN/BIC/SEPA.
///
/// **Both bank identifiers are checked before storage**, so a typo is a 422 here
/// rather than a returned direct debit weeks later:
///
/// * the **IBAN** against ISO 7064 MOD-97-10, which catches every
///   single-character error and every adjacent transposition;
/// * the **BIC** against the ISO 9362 grammar — 8 or 11 characters, letters
///   where the standard requires letters. ISO 9362 defines no checksum, so this
///   is a shape check and nothing more, but a mistyped BIC still routes a
///   transfer nowhere and the shape catches most of them.
///
/// The body is a `Bo4e<Zahlungsinformation>`: the gate runs as it
/// deserialises, and a key BO4E does not define — `ibn` for `iban` — is refused
/// rather than stored under `_additional` beside an absent IBAN.
///
/// [`Bic`]: rubo4e::identifiers::Bic
#[utoipa::path(
    put,
    path = "/api/v1/kunden/{id}/zahlungsinformation",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "`Bo4e<Zahlungsinformation>`"),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_zahlungsinformation(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
    Json(zahlungsinformation): Json<Bo4e<rubo4e::current::Zahlungsinformation>>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(
        &enforcer,
        &claims,
        "write-zahlungsinformation",
        ctx.tenant(),
    )?;
    refuse_undefined_fields(&zahlungsinformation)?;
    require_kunde(&ctx, customer_id).await?;
    if let Some(ref iban) = zahlungsinformation.iban
        && let Err(msg) = sepa::validate_iban(iban)
    {
        return Err(ApiError::unprocessable(format!("invalid IBAN: {msg}")));
    }
    if let Some(Err(e)) = zahlungsinformation.bic_checked() {
        return Err(ApiError::unprocessable(format!("invalid BIC: {e}")));
    }
    let canonical = canonical_bo4e(&zahlungsinformation)?;
    if !pg::upsert_zahlungsinformation(&ctx.pool, customer_id, ctx.tenant(), &canonical)
        .await
        .map_err(ApiError::Internal)?
    {
        return Err(ApiError::NotFound);
    }
    ok(serde_json::json!({
        "customer_id": customer_id,
        "zahlungsinformation": canonical,
    }))
}

/// `GET /api/v1/kunden/{id}/zahlungsinformation`
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/zahlungsinformation",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    extensions(("x-mcp" = json!({"tool":"get_zahlungsinformation","level":"read","manual":true}))),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get_zahlungsinformation(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-zahlungsinformation", ctx.tenant())?;
    pg::fetch_zahlungsinformation(&ctx.pool, customer_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

// ── DSGVO ─────────────────────────────────────────────────────────────────────

/// `GET /api/v1/kunden/{id}/export` — DSGVO Art. 15 / Art. 20.
///
/// The complete record `vertragd` holds about one data subject: Kunde, Person,
/// Zahlungsinformation, portal identities, contracts and components — with the
/// Art. 20 subset and the Art. 15 Abs. 1 lit. h statement `[policy.dsr]` decides.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/export",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn gdpr_export(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "export-kunde", ctx.tenant())?;
    let export = pg::gdpr_export(&ctx.pool, customer_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    let dsr = &ctx.cfg.policy.dsr;
    ok(serde_json::json!({
        "rechtsgrundlage": "DSGVO Art. 15 (Auskunft) / Art. 20 (Datenübertragbarkeit)",
        "exported_at": time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
        "export": export,
        // `[policy.dsr]`: which of the categories above form the Art. 20
        // document, and which processes the Auskunft states as automated
        // decisions — each with the reading it was decided under.
        "datenuebertragbarkeit": dsr.datenuebertragbarkeit(),
        "automatisierte_entscheidungen": dsr.automatisierte_entscheidungen(),
    }))
}

/// Body of the erasure request.
#[derive(Debug, Deserialize, Default, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AnonymizeRequest {
    /// Why — recorded in the audit log, and required with `force`.
    pub request_reason: Option<String>,
    /// Erase although contracts are still running. Only for the cases where
    /// Art. 17 applies regardless (e.g. Abs. 1 lit. d, unlawful processing).
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/v1/kunden/{id}/anonymize` — DSGVO Art. 17 right to erasure.
///
/// Pseudonymises every personal datum — including the supply address — and
/// keeps the commercial record for § 147 Abs. 3 AO. Irreversible; the operator
/// is responsible for having identified the data subject first.
///
/// Answers **409** while contracts are still running: the data is needed to
/// perform them (Art. 6 Abs. 1 lit. b DSGVO), so Art. 17 Abs. 1 lit. a does not
/// apply yet. The response names the contracts, so the answer to the data
/// subject writes itself.
#[utoipa::path(
    post,
    path = "/api/v1/kunden/{id}/anonymize",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body = Option<AnonymizeRequest>,
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 409, description = "Active contracts require retention", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn anonymize(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
    body: Option<Json<AnonymizeRequest>>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "anonymize-kunde", ctx.tenant())?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    if req.force
        && req
            .request_reason
            .as_deref()
            .is_none_or(|r| r.trim().is_empty())
    {
        return Err(ApiError::unprocessable(
            "force requires request_reason — an override of the Art. 17 Abs. 3 lit. b \
             retention must be justifiable",
        ));
    }
    let requested_by = claims.sub();
    let outcome = pg::anonymize_kunde(
        &ctx.pool,
        id,
        ctx.tenant(),
        requested_by,
        req.request_reason.as_deref(),
        req.force,
    )
    .await
    .map_err(ApiError::Internal)?;

    match outcome {
        pg::gdpr::ErasureOutcome::NotFound => Err(ApiError::NotFound),
        pg::gdpr::ErasureOutcome::PendingOrder => Err(ApiError::conflict(
            "Resolve the pending order before erasing this customer",
        )
        .with_code("pending_customer_order")),
        pg::gdpr::ErasureOutcome::Refused {
            grund,
            laufende_vertraege,
        } => {
            tracing::info!(
                customer_id = %id, contracts = laufende_vertraege.len(),
                "vertragd: Art. 17 erasure refused — contracts still running"
            );
            Err(ApiError::conflict(format!(
                "{grund} Laufende Verträge: {}",
                laufende_vertraege.join(", ")
            )))
        }
        pg::gdpr::ErasureOutcome::Anonymized {
            fields,
            correspondence_until,
        } => {
            tracing::info!(customer_id = %id, %requested_by, "vertragd: Art. 17 erasure executed");
            ok(serde_json::json!({
                "customer_id": id,
                "anonymized": true,
                "anonymized_fields": fields,
                "rechtsgrundlage": "DSGVO Art. 17 — Recht auf Löschung",
                "retained_correspondence": correspondence_until.map(|until| serde_json::json!({
                    "basis": pg::gdpr::CORRESPONDENCE_BASIS,
                    "until": until.to_string(),
                    "review_due": until < mako_fristen::heute(),
                })),
                "audit_log": "anonymization_log",
            }))
        }
    }
}

// ── Portfolio ─────────────────────────────────────────────────────────────────

/// `GET /api/v1/kunden/{id}/portfolio` — one row per active MaLo/Sparte.
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/portfolio",
    tag = "kunden",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    extensions(("x-mcp" = json!({"tool":"get_customer_portfolio","level":"read","manual":true}))),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn portfolio(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-kunde", ctx.tenant())?;
    require_kunde(&ctx, customer_id).await?;
    let rows = pg::list_portfolio_by_kunde(&ctx.pool, customer_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    let total_malos = rows.iter().filter(|r| r.malo_id.is_some()).count();
    ok(serde_json::json!({
        "customer_id": customer_id,
        "total_active_komponenten": rows.len(),
        "total_malos": total_malos,
        "komponenten": rows,
    }))
}

#[cfg(test)]
mod zahlungsinformation_tests {
    use rubo4e::current::Zahlungsinformation;

    fn stated(iban: &str, bic: &str) -> Zahlungsinformation {
        Zahlungsinformation {
            iban: Some(iban.to_owned()),
            bic: Some(bic.to_owned()),
            ..Default::default()
        }
    }

    /// A real German pair passes both checks.
    #[test]
    fn a_valid_pair_is_accepted() {
        let z = stated("DE89370400440532013000", "COBADEFFXXX");
        assert!(sepa::validate_iban(z.iban.as_deref().expect("iban")).is_ok());
        assert!(matches!(z.bic_checked(), Some(Ok(_))));
    }

    /// A BIC of the wrong length is refused. ISO 9362 admits 8 or 11 characters
    /// and nothing between; a 9-character value is a truncated paste, which is
    /// how most of them arrive.
    #[test]
    fn a_bic_of_the_wrong_length_is_refused() {
        let z = stated("DE89370400440532013000", "COBADEFFX");
        assert!(matches!(z.bic_checked(), Some(Err(_))));
    }

    /// A digit where ISO 9362 requires a letter is refused — the institution
    /// and country codes are alphabetic.
    #[test]
    fn a_bic_with_a_digit_in_the_letter_positions_is_refused() {
        let z = stated("DE89370400440532013000", "C0BADEFFXXX");
        assert!(matches!(z.bic_checked(), Some(Err(_))));
    }

    /// An absent BIC is not an error — BO4E marks the field optional, and a
    /// SEPA credit transfer inside the EEA does not need one.
    #[test]
    fn an_absent_bic_is_not_an_error() {
        let z = Zahlungsinformation {
            iban: Some("DE89370400440532013000".to_owned()),
            ..Default::default()
        };
        assert!(z.bic_checked().is_none());
    }

    /// A masked IBAN — routine on a printed invoice — must not be stored as a
    /// customer's payment detail.
    #[test]
    fn a_masked_iban_is_refused() {
        assert!(sepa::validate_iban("DE89 **** **** **** 3000").is_err());
    }
}
