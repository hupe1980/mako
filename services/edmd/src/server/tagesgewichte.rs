//! The daily weights a metered interval is divided by where no reading was
//! taken (`domain::abgrenzung`).

use super::*;
use crate::domain::Sparte;

/// Ten years of days, the most one request stores.
const HOECHSTENS: usize = 3_660;

/// `PUT /api/v1/tagesgewichte/{sparte}` body.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TagesgewichteRequest {
    /// The day the first weight belongs to.
    ab: time::Date,
    /// One weight per day on end. Only their ratio counts.
    #[schema(value_type = Vec<String>)]
    werte: Vec<Decimal>,
}

/// The days of a Sparte that have a weight.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct Tagesgewichtsbestand {
    /// `STROM` or `GAS`.
    sparte: String,
    /// Unbroken spans of days, oldest first.
    zeiten: Vec<Gewichtszeit>,
}

/// An unbroken span of days, both ends included.
#[derive(Debug, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub(crate) struct Gewichtszeit {
    von: time::Date,
    bis: time::Date,
}

fn sparte_from(name: &str) -> ApiResult<Sparte> {
    match name.to_ascii_uppercase().as_str() {
        "STROM" => Ok(Sparte::Strom),
        "GAS" => Ok(Sparte::Gas),
        _ => Err(ApiError::unprocessable("sparte is STROM or GAS")),
    }
}

/// `PUT /api/v1/tagesgewichte/{sparte}` — store the daily Erfahrungswerte for
/// Haushaltskunden (§ 12 Abs. 2 StromGVV / GasGVV).
///
/// A stored day keeps its weight: two bills share the interval it divides, and
/// under two weights their parts no longer sum to the reading.
#[utoipa::path(
    put,
    path = "/api/v1/tagesgewichte/{sparte}",
    tag = "billing",
    params(("sparte" = String, Path, description = "`STROM` or `GAS`")),
    request_body = TagesgewichteRequest,
    responses(
        (status = 200, description = "Stored; the days held afterwards", body = Tagesgewichtsbestand),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "`weight_fixed`: a day already has another weight", body = mako_service::ApiError),
        (status = 422, description = "No values, too many, or a negative one", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn put_tagesgewichte(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(sparte): Path<String>,
    Json(body): Json<TagesgewichteRequest>,
) -> ApiResult<Json<Tagesgewichtsbestand>> {
    enforcer
        .check(&claims.principal(), "write-tagesgewichte", &state.tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let sparte = sparte_from(&sparte)?;
    if body.werte.is_empty() || body.werte.len() > HOECHSTENS {
        return Err(ApiError::unprocessable(format!(
            "werte holds 1 to {HOECHSTENS} daily weights, not {}",
            body.werte.len()
        )));
    }
    if body.werte.iter().any(|w| *w < Decimal::ZERO) {
        return Err(ApiError::unprocessable("a weight is not negative"));
    }
    let fehler = |e: sqlx::Error| ApiError::internal(anyhow::Error::from(e));
    let mut tx = state.repo.pool().begin().await.map_err(fehler)?;
    sqlx::query(
        "INSERT INTO tagesgewichte (tenant, sparte, tag, gewicht)
         SELECT $1, $2, $3 + (n - 1)::int, w
           FROM unnest($4::numeric[]) WITH ORDINALITY AS u(w, n)
         ON CONFLICT DO NOTHING",
    )
    .bind(&state.tenant)
    .bind(sparte.as_str())
    .bind(body.ab)
    .bind(&body.werte)
    .execute(&mut *tx)
    .await
    .map_err(fehler)?;
    let anders: Option<time::Date> = sqlx::query_scalar(
        "SELECT min(g.tag)
           FROM unnest($4::numeric[]) WITH ORDINALITY AS u(w, n)
           JOIN tagesgewichte g ON g.tenant = $1 AND g.sparte = $2 AND g.tag = $3 + (n - 1)::int
          WHERE g.gewicht <> w",
    )
    .bind(&state.tenant)
    .bind(sparte.as_str())
    .bind(body.ab)
    .bind(&body.werte)
    .fetch_one(&mut *tx)
    .await
    .map_err(fehler)?;
    if let Some(tag) = anders {
        return Err(ApiError::conflict(format!(
            "{tag} already has another weight; a bill may rest on it"
        ))
        .with_code("weight_fixed"));
    }
    let bestand = bestand(&mut tx, &state.tenant, sparte)
        .await
        .map_err(fehler)?;
    tx.commit().await.map_err(fehler)?;
    Ok(Json(bestand))
}

/// The days held, as unbroken spans.
async fn bestand(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    sparte: Sparte,
) -> Result<Tagesgewichtsbestand, sqlx::Error> {
    let zeiten = sqlx::query_as(
        "SELECT min(tag) AS von, max(tag) AS bis
           FROM (SELECT tag, tag - (row_number() OVER (ORDER BY tag))::int AS insel
                   FROM tagesgewichte WHERE tenant = $1 AND sparte = $2) AS t
          GROUP BY insel ORDER BY 1",
    )
    .bind(tenant)
    .bind(sparte.as_str())
    .fetch_all(conn)
    .await?;
    Ok(Tagesgewichtsbestand {
        sparte: sparte.as_str().to_owned(),
        zeiten,
    })
}

/// `GET /api/v1/tagesgewichte/{sparte}` — the days that have a weight.
#[utoipa::path(
    get,
    path = "/api/v1/tagesgewichte/{sparte}",
    tag = "billing",
    params(("sparte" = String, Path, description = "`STROM` or `GAS`")),
    responses(
        (status = 200, description = "The days that have a weight", body = Tagesgewichtsbestand),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Another Sparte", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_tagesgewichte(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(sparte): Path<String>,
) -> ApiResult<Json<Tagesgewichtsbestand>> {
    enforcer
        .check(&claims.principal(), "read-billing-period", &state.tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let sparte = sparte_from(&sparte)?;
    let fehler = |e: sqlx::Error| ApiError::internal(anyhow::Error::from(e));
    let mut conn = state.repo.pool().acquire().await.map_err(fehler)?;
    Ok(Json(
        bestand(&mut conn, &state.tenant, sparte)
            .await
            .map_err(fehler)?,
    ))
}
