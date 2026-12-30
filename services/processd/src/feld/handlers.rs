//! HTTP handlers of the `feld` module. Every route is authenticated and
//! authorized, and reads or writes only orders of the caller's Marktrollen;
//! another role's order answers `404`.

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::{Extension, http::StatusCode};
use mako_service::cedar::CedarEnforcer;
use mako_service::oidc::Claims;
use mako_service::{ApiError, ApiResult, Json};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::feld::ergebnis;
use crate::feld::model::{
    Art, Einsatzort, Feldauftrag, Feldschritt, Feldzeitraum, Rolle, Sparte, Status, Termin,
};
use crate::feld::pg::{self, Abgelehnt};

/// The tenant of this deployment.
#[derive(Clone, Debug)]
pub struct Tenant(pub String);

/// The caller's Marktrollen, once Cedar let the action through.
fn zugelassen(
    claims: &Claims,
    cedar: &CedarEnforcer,
    action: &'static str,
    tenant: &str,
) -> ApiResult<Vec<Rolle>> {
    cedar
        .check(&claims.principal(), action, tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    Ok([(Rolle::Nb, "NB"), (Rolle::Msb, "MSB")]
        .into_iter()
        .filter(|(_, name)| claims.has_role(name))
        .map(|(rolle, _)| rolle)
        .collect())
}

fn ablehnung(e: Abgelehnt) -> ApiError {
    match e {
        Abgelehnt::Unbekannt => ApiError::NotFound,
        Abgelehnt::Geschlossen(auftrag) => ApiError::conflict_with(
            "auftrag_abgeschlossen",
            "the order is closed",
            serde_json::json!({ "status": auftrag.status, "besuch_am": auftrag.besuch_am }),
        ),
        Abgelehnt::AusserhalbFenster(fenster) => ApiError::unprocessable_with(
            "the day lies outside the order's window",
            serde_json::json!({
                "fruehestens_am": fenster.fruehestens_am,
                "spaetestens_am": fenster.spaetestens_am,
            }),
        )
        .with_code("ausserhalb_fenster"),
        Abgelehnt::BesuchVorFenster(fenster) => ApiError::unprocessable_with(
            "besuch_am lies before the order's window",
            serde_json::json!({ "fruehestens_am": fenster.fruehestens_am }),
        )
        .with_code("besuch_vor_fenster"),
        Abgelehnt::ReferenzVergeben => {
            ApiError::conflict("another order already carries this external_ref")
                .with_code("external_ref_taken")
        }
        Abgelehnt::VomMarkt => {
            ApiError::conflict("a market partner ordered this work; it ends with its result")
                .with_code("auftrag_vom_markt")
        }
        Abgelehnt::Datenbank(e) => ApiError::internal(e),
    }
}

/// `external_ref` as every order queue of this service takes it.
fn referenz(external_ref: Option<&str>) -> ApiResult<()> {
    let Some(r) = external_ref else { return Ok(()) };
    if r.trim().is_empty() || r.chars().count() > 200 || r.chars().any(char::is_control) {
        return Err(
            ApiError::unprocessable("external_ref must be 1–200 printable characters")
                .with_code("external_ref_ungueltig"),
        );
    }
    Ok(())
}

/// Every kind of work.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Arten {
    pub arten: Vec<ergebnis::Beschreibung>,
}

/// `GET /api/v1/feldauftraege/arten`
#[utoipa::path(
    get,
    path = "/api/v1/feldauftraege/arten",
    tag = "feld",
    responses(
        (status = 200, description = "Every kind with the JSON Schema of its results", body = Arten),
        (status = 403, description = "Cedar `read-feldauftrag` refused", body = ApiError),
    ),
)]
pub async fn get_arten(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
) -> ApiResult<Json<Arten>> {
    zugelassen(&claims, &cedar, "read-feldauftrag", &tenant)?;
    Ok(Json(Arten {
        arten: ergebnis::arten(),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuftraegeQuery {
    /// `true`: open orders, `false`: closed ones.
    pub offen: Option<bool>,
    pub schritt: Option<Feldschritt>,
    /// `true`: only orders that wait for a person here.
    #[serde(default)]
    pub zu_tun: bool,
    /// Only one of the caller's Marktrollen.
    pub rolle: Option<Rolle>,
    pub art: Option<Art>,
    pub external_ref: Option<String>,
    /// A MaLo-ID or MeLo-ID.
    pub lokation: Option<String>,
    pub limit: Option<i64>,
}

/// A page of orders.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Auftraege {
    pub auftraege: Vec<Feldauftrag>,
    /// More orders match than the page holds.
    pub saturated: bool,
}

/// `GET /api/v1/feldauftraege`
#[utoipa::path(
    get,
    path = "/api/v1/feldauftraege",
    tag = "feld",
    summary = "List the Feldaufträge of the caller's Marktrollen, the first due on top. schritt says what an order waits for (planen, besuch, melden, klaeren; null once nothing is left) and schritt_faellig_at until when. zu_tun=true: only orders that wait for a person here.",
    extensions(("x-mcp" = json!({"tool":"list_feldauftraege","level":"read"}))),
    params(
        ("offen" = Option<bool>, Query, description = "`true`: open orders, `false`: closed ones"),
        ("schritt" = Option<Feldschritt>, Query, description = "Orders that wait for this step"),
        ("zu_tun" = Option<bool>, Query, description = "`true`: only orders that wait for a person here — every step but `besuch`"),
        ("rolle" = Option<Rolle>, Query, description = "Only one of the caller's Marktrollen"),
        ("art" = Option<Art>, Query, description = "One kind of work"),
        ("external_ref" = Option<String>, Query, description = "The order that carries this reference of the workforce tool"),
        ("lokation" = Option<String>, Query, description = "One MaLo-ID or MeLo-ID"),
        ("limit" = Option<i64>, Query, description = "1–1000; 100 when absent"),
    ),
    responses(
        (status = 200, description = "The orders of the caller's Marktrollen, the first due on top, closed ones last", body = Auftraege),
        (status = 400, description = "An unknown parameter or kind", body = ApiError),
        (status = 403, description = "Cedar `read-feldauftrag` refused", body = ApiError),
    ),
)]
pub async fn list_auftraege(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Query(q): Query<AuftraegeQuery>,
) -> ApiResult<Json<Auftraege>> {
    let mut rollen = zugelassen(&claims, &cedar, "read-feldauftrag", &tenant)?;
    if let Some(rolle) = q.rolle {
        rollen.retain(|r| *r == rolle);
    }
    let (auftraege, saturated) = pg::liste(
        &pool,
        &tenant,
        &rollen,
        &pg::Auswahl {
            offen: q.offen,
            schritt: q.schritt,
            zu_tun: q.zu_tun,
            art: q.art,
            external_ref: q.external_ref.as_deref(),
            lokation: q.lokation.as_deref(),
        },
        q.limit.unwrap_or(100).clamp(1, 1000),
    )
    .await?;
    Ok(Json(Auftraege {
        auftraege,
        saturated,
    }))
}

/// `GET /api/v1/feldauftraege/{id}`
#[utoipa::path(
    get,
    path = "/api/v1/feldauftraege/{id}",
    tag = "feld",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    responses(
        (status = 200, description = "The order", body = Feldauftrag),
        (status = 403, description = "Cedar `read-feldauftrag` refused", body = ApiError),
        (status = 404, description = "No such order of the caller's Marktrollen", body = ApiError),
    ),
)]
pub async fn get_auftrag(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Feldauftrag>> {
    let rollen = zugelassen(&claims, &cedar, "read-feldauftrag", &tenant)?;
    pg::einer(&pool, &tenant, &rollen, id)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// An order opened by hand.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NeuerAuftrag {
    pub art: Art,
    /// The Marktrolle whose work it is; one of the caller's.
    pub rolle: Rolle,
    pub sparte: Sparte,
    /// A Lokation, or a street and a town.
    pub einsatzort: Einsatzort,
    #[serde(default)]
    pub fenster: Feldzeitraum,
    pub beschreibung: Option<String>,
    /// The workforce tool's own reference; unique per tenant, so creating the
    /// same order twice is refused.
    pub external_ref: Option<String>,
}

impl NeuerAuftrag {
    fn pruefen(&self) -> Result<(), (&'static str, String)> {
        let ort = &self.einsatzort;
        let gesetzt = |f: &Option<String>| f.as_deref().is_some_and(|t| !t.trim().is_empty());
        if !(gesetzt(&ort.malo_id)
            || gesetzt(&ort.melo_id)
            || gesetzt(&ort.strasse) && gesetzt(&ort.ort))
        {
            return Err((
                "einsatzort_fehlt",
                "einsatzort needs a malo_id, a melo_id, or strasse and ort".to_owned(),
            ));
        }
        if let Some(malo) = &ort.malo_id
            && let Err(e) = malo.parse::<metering::MaloId>()
        {
            return Err(("malo_id_ungueltig", format!("malo_id: {e}")));
        }
        if let Some(melo) = &ort.melo_id
            && let Err(e) = melo.parse::<metering::MeloId>()
        {
            return Err(("melo_id_ungueltig", format!("melo_id: {e}")));
        }
        if let (Some(von), Some(bis)) = (self.fenster.fruehestens_am, self.fenster.spaetestens_am)
            && bis < von
        {
            return Err((
                "fenster_ungueltig",
                "spaetestens_am lies before fruehestens_am".to_owned(),
            ));
        }
        Ok(())
    }
}

/// `POST /api/v1/feldauftraege`
#[utoipa::path(
    post,
    path = "/api/v1/feldauftraege",
    tag = "feld",
    request_body = NeuerAuftrag,
    responses(
        (status = 201, description = "The order", body = Feldauftrag),
        (status = 403, description = "Cedar `create-feldauftrag` refused, or `rolle` is none of the caller's", body = ApiError),
        (status = 409, description = "`external_ref_taken`", body = ApiError),
        (status = 422, description = "`einsatzort_fehlt`, `malo_id_ungueltig`, `melo_id_ungueltig`, `fenster_ungueltig` or `external_ref_ungueltig`", body = ApiError),
    ),
)]
pub async fn create_auftrag(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Json(req): Json<NeuerAuftrag>,
) -> ApiResult<(StatusCode, Json<Feldauftrag>)> {
    let rollen = zugelassen(&claims, &cedar, "create-feldauftrag", &tenant)?;
    if !rollen.contains(&req.rolle) {
        return Err(ApiError::forbidden(
            "rolle is none of the caller's Marktrollen",
        ));
    }
    req.pruefen()
        .map_err(|(code, msg)| ApiError::unprocessable(msg).with_code(code))?;
    referenz(req.external_ref.as_deref())?;
    let neu = pg::Neu {
        art: req.art,
        rolle: req.rolle,
        sparte: req.sparte,
        einsatzort: req.einsatzort,
        zeitraum: req.fenster,
        beschreibung: req.beschreibung,
        external_ref: req.external_ref,
        markt: None,
    };
    let auftrag = pg::anlegen(&pool, &tenant, &neu)
        .await
        .map_err(ablehnung)?
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("an order by hand has no process")))?;
    Ok((StatusCode::CREATED, Json(auftrag)))
}

/// Who has the order and when the visit is. Absent fields are taken back.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Planung {
    pub external_ref: Option<String>,
    pub termin: Option<Termin>,
}

/// `PUT /api/v1/feldauftraege/{id}/planung`
///
/// The status follows the plan: `terminiert` with an appointment, `vergeben`
/// with a reference alone, `angelegt` with neither.
#[utoipa::path(
    put,
    path = "/api/v1/feldauftraege/{id}/planung",
    tag = "feld",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = Planung,
    responses(
        (status = 200, description = "The order as planned", body = Feldauftrag),
        (status = 403, description = "Cedar `report-feldauftrag` refused", body = ApiError),
        (status = 404, description = "No such order of the caller's Marktrollen", body = ApiError),
        (status = 409, description = "`auftrag_abgeschlossen` or `external_ref_taken`", body = ApiError),
        (status = 422, description = "`termin_ungueltig`: it ends before it begins; `ausserhalb_fenster`, with the window", body = ApiError),
    ),
)]
pub async fn put_planung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(req): Json<Planung>,
) -> ApiResult<Json<Feldauftrag>> {
    let rollen = zugelassen(&claims, &cedar, "report-feldauftrag", &tenant)?;
    referenz(req.external_ref.as_deref())?;
    if req.termin.is_some_and(|t| t.bis <= t.von) {
        return Err(
            ApiError::unprocessable("the appointment ends before it begins")
                .with_code("termin_ungueltig"),
        );
    }
    pg::planen(
        &pool,
        &tenant,
        &rollen,
        id,
        req.external_ref.as_deref(),
        req.termin,
    )
    .await
    .map(Json)
    .map_err(ablehnung)
}

/// `POST /api/v1/feldauftraege/{id}/ergebnis`
///
/// The result is taken whole or refused whole. Sending the same one again is
/// answered like the first time. A result for a withdrawn order is kept beside
/// the withdrawal and announced for a person (`202`).
#[utoipa::path(
    post,
    path = "/api/v1/feldauftraege/{id}/ergebnis",
    tag = "feld",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body(content = serde_json::Value, description = "A result as `GET /api/v1/feldauftraege/arten` describes it for the order's kind"),
    responses(
        (status = 200, description = "Recorded; the order as it stands. `meldung` says where the report to the market stands", body = Feldauftrag),
        (status = 202, description = "The order was withdrawn before the result came in; it is kept in `ergebnis_nach_storno`", body = Feldauftrag),
        (status = 403, description = "Cedar `report-feldauftrag` refused", body = ApiError),
        (status = 404, description = "No such order of the caller's Marktrollen", body = ApiError),
        (status = 409, description = "`auftrag_abgeschlossen`: another result is recorded", body = ApiError),
        (status = 422, description = "`ergebnis_ungueltig`, with `fehler`: every place that breaks the schema as a JSON Pointer; `besuch_in_zukunft`; `besuch_vor_fenster` on a market order", body = ApiError),
    ),
)]
pub async fn post_ergebnis(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(body): Json<serde_json::Value>,
) -> ApiResult<(StatusCode, Json<Feldauftrag>)> {
    let rollen = zugelassen(&claims, &cedar, "report-feldauftrag", &tenant)?;
    let auftrag = pg::einer(&pool, &tenant, &rollen, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let ergebnis = ergebnis::pruefen(auftrag.art, body).map_err(|fehler| {
        ApiError::unprocessable_with(
            "the result breaks the schema of its kind",
            serde_json::json!({ "fehler": fehler }),
        )
        .with_code("ergebnis_ungueltig")
    })?;
    if ergebnis.besuch_am > mako_fristen::heute() {
        return Err(
            ApiError::unprocessable("besuch_am lies in the future").with_code("besuch_in_zukunft")
        );
    }
    let auftrag = pg::berichten(&pool, &tenant, &rollen, id, &ergebnis)
        .await
        .map_err(ablehnung)?;
    let status = if auftrag.status == Status::Storniert {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(auftrag)))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Feldstornierung {
    /// Why nobody has to go any more.
    pub grund: String,
}

/// `PUT /api/v1/feldauftraege/{id}/stornierung`
#[utoipa::path(
    put,
    path = "/api/v1/feldauftraege/{id}/stornierung",
    tag = "feld",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = Feldstornierung,
    responses(
        (status = 200, description = "Withdrawn", body = Feldauftrag),
        (status = 403, description = "Cedar `create-feldauftrag` refused", body = ApiError),
        (status = 404, description = "No such order of the caller's Marktrollen", body = ApiError),
        (status = 409, description = "`auftrag_abgeschlossen`, or `auftrag_vom_markt`: it ends with its result", body = ApiError),
        (status = 422, description = "`grund_fehlt`", body = ApiError),
    ),
)]
pub async fn put_stornierung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(req): Json<Feldstornierung>,
) -> ApiResult<Json<Feldauftrag>> {
    let rollen = zugelassen(&claims, &cedar, "create-feldauftrag", &tenant)?;
    let grund = req.grund.trim();
    if grund.is_empty() {
        return Err(ApiError::unprocessable("grund must say why").with_code("grund_fehlt"));
    }
    pg::stornieren(&pool, &tenant, &rollen, id, grund)
        .await
        .map(Json)
        .map_err(ablehnung)
}
