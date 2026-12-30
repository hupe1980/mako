//! The MaBiS REST surface, nested under `/api/v1/mabis`.
//!
//! ## Routes
//!
//! | Method | Path | Cedar action |
//! |--------|------|--------------|
//! | POST | `/api/v1/mabis/sync` | `trigger-mabis-run` |
//! | GET  | `/api/v1/mabis/runs` | `read-mabis-run` |
//! | GET  | `/api/v1/mabis/runs/{id}` | `read-mabis-run` |
//! | PUT  | `/api/v1/mabis/runs/{id}/retry` | `trigger-mabis-run` |
//! | POST | `/api/v1/mabis/datenstatus` | `record-biko-response` |
//! | POST | `/api/v1/mabis/pruefmitteilung` | `record-biko-response` |
//! | GET  | `/api/v1/mabis/korrekturbedarf` | `read-mabis-run` |
//! | GET  | `/api/v1/mabis/profile` | `read-mabis-run` |
//! | PUT  | `/api/v1/mabis/profile/{bezeichnung}` | `write-mabis-profil` |
//!
//! A MaBiS submission is a binding filing to the BIKO, so every route is
//! authorised — including the read routes, whose run history discloses each
//! Bilanzkreis's energy.

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
};
use mako_service::{ApiError, ApiResult, Json};
use std::sync::Arc;
use time::{Date, OffsetDateTime};
use tracing::warn;
use uuid::Uuid;

use mako_service::cedar::CedarEnforcer;
use mako_service::oidc::Claims;

use super::config::Settings;
use super::pg;
use super::sync_engine::{Korrektur, SyncEngine, einreichfenster, previous_month_period};
use crate::handlers::authorize;

/// RFC 3339 for the wire — never `time`'s derived component array.
///
/// `OffsetDateTime`'s derived `Serialize` is `[y, ordinal, h, m, s, ns, ±h, ±m,
/// ±s]`, which is `time`'s internal layout and round-trips only through `time`
/// itself. It matters doubly for `version`: Kap. 3.8.2 identifies a Summenzeitreihe
/// by it, `POST /api/v1/mabis/pruefmitteilung` *parses* it as RFC 3339 — so a
/// consumer fed the array by a read endpoint cannot echo it back to the write
/// endpoint.
pub(crate) fn rfc3339(t: time::OffsetDateTime) -> Option<String> {
    t.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// [`rfc3339`], lifted over the nullable columns.
pub(crate) fn rfc3339_opt(t: Option<time::OffsetDateTime>) -> Option<String> {
    t.and_then(rfc3339)
}

// ── State ─────────────────────────────────────────────────────────────────────

/// The parts of a BK-SZR (Kategorie A) no run files: „Zudem sind bei der BK-SZR
/// (Kategorie A) die Differenzzeitreihe (DBA) und Verlustzeitreihe (VZR)
/// enthalten" (BK6-24-174 Anlage 3 Tabelle 1, S. 8–9). mako has no
/// settlement-grade source for either, so every run names them.
pub const NICHT_ENTHALTEN: [&str; 2] = ["DBA", "VZR"];

/// What the MaBiS handlers share.
#[derive(Clone)]
pub struct ServerState {
    pub pool: sqlx::PgPool,
    pub engine: Arc<SyncEngine>,
    pub cfg: Arc<Settings>,
}

/// A query failure, logged with what failed and answered as a 500.
pub(super) fn internal(what: &'static str, e: impl std::fmt::Display) -> ApiError {
    warn!(error = %e, "netzbilanzd mabis: {what} failed");
    ApiError::Internal(anyhow::anyhow!("{what} failed: {e}"))
}

/// `POST /api/v1/mabis/sync` body.
///
/// Every field is typed, so a value that does not parse is a 422 naming the
/// field rather than an absent one: a malformed `period_from` that fell back
/// to the previous month would file a period nobody asked for, and a malformed
/// `corrects_run_id` that read as absent would turn a correction into a
/// refused first filing — or, on an empty period, into a second binding
/// filing that corrects nothing.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRequest {
    /// First day of the period (ISO 8601) — default: the previous calendar month.
    #[serde(default)]
    pub period_from: Option<Date>,
    /// Last day of the period (ISO 8601) — default: the previous calendar month.
    #[serde(default)]
    pub period_to: Option<Date>,
    /// The run this one corrects. The period then defaults to that run's.
    #[serde(default)]
    pub corrects_run_id: Option<Uuid>,
    /// The series of `corrects_run_id` to file again, by their `id`. Absent,
    /// the ones with an open negative Prüfmitteilung.
    #[serde(default)]
    pub series_ids: Option<Vec<Uuid>>,
    /// Rebuild the readings as they stood at this instant (RFC 3339) instead of
    /// taking current values (§ 60 Abs. 6 MsbG).
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub as_of: Option<OffsetDateTime>,
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// Which series of `run_id` a correction files again: `series`, or those with
/// an open negative Prüfmitteilung. A series nobody objected to and nobody
/// named stays as filed — a new version of it would start as Prüfdaten and
/// need a positive Prüfmitteilung to settle (Kap. 3.8.3).
async fn korrektur(
    pool: &sqlx::PgPool,
    run_id: Uuid,
    series: Option<Vec<Uuid>>,
) -> ApiResult<Korrektur> {
    let series = match series {
        Some(mut ids) => {
            ids.sort_unstable();
            ids.dedup();
            let known = pg::series_kombinationen(pool, run_id, &ids)
                .await
                .map_err(|e| internal("the read of the series to correct", e))?;
            if ids.is_empty() || known.len() != ids.len() {
                return Err(ApiError::unprocessable(format!(
                    "series_ids must name filed series of run {run_id}; {} of {} are",
                    known.len(),
                    ids.len()
                )));
            }
            ids
        }
        None => {
            let open = pg::series_mit_korrekturbedarf(pool, run_id)
                .await
                .map_err(|e| internal("the read of the open Korrekturbedarf", e))?;
            if open.is_empty() {
                return Err(ApiError::conflict(format!(
                    "run {run_id} has no series with an open negative Prüfmitteilung; name the \
                     series to correct on your own initiative in series_ids"
                )));
            }
            open
        }
    };
    Ok(Korrektur { run_id, series })
}

/// Take the month for one run, or answer that another holds it.
async fn monat_nehmen(state: &ServerState, from: Date, to: Date) -> ApiResult<pg::Monatssperre> {
    pg::Monatssperre::nehmen(&state.pool, &state.cfg.tenant, from, to)
        .await
        .map_err(|e| internal("taking the Bilanzierungsmonat", e))?
        .ok_or_else(|| {
            ApiError::conflict(format!("a run for {from} to {to} is under way"))
                .with_code("run_under_way")
        })
}

/// `POST /api/v1/mabis/sync` — trigger a manual aggregation run.
///
/// The version is assigned by the service, not the caller: BK6-24-174 Anlage 3
/// Kap. 3.8.2 requires it to ascend, and the settlement phase follows from where
/// the submission date falls in the Werktag calendar.
///
/// Request body:
/// ```json
/// {
///   "period_from": "2026-06-01",   // optional — default: previous calendar month
///   "period_to": "2026-06-30",     // optional
///   "corrects_run_id": "…",        // optional — the run this one corrects
///   "series_ids": ["…"],           // optional — which of its series
///   "as_of": "2026-07-15T08:00:00Z" // optional — readings as they stood then
/// }
/// ```
///
/// An unknown key, or a value that does not parse, is a 422 — see
/// [`SyncRequest`].
#[utoipa::path(
    post,
    path = "/api/v1/mabis/sync",
    tag = "mabis",
    request_body(content = serde_json::Value, description = "`SyncRequest`: the Bilanzierungsmonat, and the run it corrects"),
    responses(
        (status = 202, description = "The run is filed", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "`corrects_run_id` names no run", body = ApiError),
        (status = 409, description = "`month_filed`, `run_under_way`, or nothing of the run is open for correction", body = ApiError),
        (status = 422, description = "The period or the series are refused", body = ApiError),
    )
)]
pub async fn trigger_sync(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Json(body): Json<SyncRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "trigger-mabis-run", &state.cfg.tenant)?;
    let SyncRequest {
        period_from,
        period_to,
        corrects_run_id,
        series_ids,
        as_of,
    } = body;
    let corrected = match corrects_run_id {
        Some(id) => Some(
            pg::get_run(&state.pool, id, &state.cfg.tenant)
                .await
                .map_err(|e| internal("the read of the corrected run", e))?
                .ok_or(ApiError::NotFound)?,
        ),
        None if series_ids.is_some() => {
            return Err(ApiError::unprocessable(
                "series_ids names series of the run in corrects_run_id, which is absent",
            ));
        }
        None => None,
    };
    let (default_from, default_to) = corrected.as_ref().map_or_else(
        || previous_month_period(mako_fristen::heute()),
        |r| (r.period_from, r.period_to),
    );
    let period_from = period_from.unwrap_or(default_from);
    let period_to = period_to.unwrap_or(default_to);
    if corrected.is_some() && (period_from, period_to) != (default_from, default_to) {
        return Err(ApiError::unprocessable(format!(
            "corrects_run_id covers {default_from} to {default_to}, not {period_from} to {period_to}"
        )));
    }
    einreichfenster(period_from, period_to, mako_fristen::heute())
        .map_err(ApiError::unprocessable)?;
    let sperre = monat_nehmen(&state, period_from, period_to).await?;
    let korrektur = match corrected {
        Some(run) => Some(korrektur(&state.pool, run.id, series_ids).await?),
        None => None,
    };

    // A Summenzeitreihe the BIKO has acked cannot be withdrawn, and a second
    // one for the same month is a *correction* under a higher version, not a
    // repeat — so two clicks, or a client retrying a request whose response was
    // lost, must not file the month twice. A correction is the one case meant
    // to file the period again, so `corrects_run_id` passes through.
    if korrektur.is_none() {
        let stand = pg::monatsstand(&state.pool, &state.cfg.tenant, period_from, period_to)
            .await
            .map_err(|e| internal("the check for an existing run", e))?;
        if stand.eingereicht {
            return Err(ApiError::conflict(format!(
                "{period_from} to {period_to} is filed. Filing it again is a correction, not a \
                 retry: send `corrects_run_id` to answer a negative Prüfmitteilung under a \
                 higher version (BK6-24-174 Anlage 3 Kap. 3.8.2, 10.10.2)."
            ))
            .with_code("month_filed"));
        }
    }

    let engine = state.engine.clone();

    tokio::spawn(async move {
        match engine.run_aggregation(sperre, korrektur, as_of).await {
            Ok(run_id) => {
                tracing::info!(run_id = %run_id, "netzbilanzd mabis: async sync run completed")
            }
            Err(e) => warn!(error = %e, "netzbilanzd mabis: async sync run failed"),
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "status": "accepted",
            "period_from": period_from.to_string(),
            "period_to": period_to.to_string(),
            "note": "aggregation started asynchronously — check GET /api/v1/mabis/runs for status",
        })),
    ))
}

/// `GET /api/v1/mabis/runs` — list recent submission runs.
#[utoipa::path(
    get,
    path = "/api/v1/mabis/runs",
    tag = "mabis",
    responses(
        (status = 200, description = "The latest runs", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_runs(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-mabis-run", &state.cfg.tenant)?;
    let rows = pg::list_runs(&state.pool, &state.cfg.tenant, 50)
        .await
        .map_err(|e| internal("list_runs", e))?;
    let runs: Vec<serde_json::Value> = rows.iter().map(run_json).collect();
    Ok(Json(
        serde_json::json!({ "runs": runs, "count": runs.len() }),
    ))
}

/// `GET /api/v1/mabis/runs/{id}` — get single run.
#[utoipa::path(
    get,
    path = "/api/v1/mabis/runs/{id}",
    tag = "mabis",
    params(
        ("id" = uuid::Uuid, Path, description = "The Summenzeitreihe run"),
    ),
    responses(
        (status = 200, description = "The run and what went out per Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such run", body = ApiError),
    )
)]
pub async fn get_run(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-mabis-run", &state.cfg.tenant)?;
    let r = pg::get_run(&state.pool, id, &state.cfg.tenant)
        .await
        .map_err(|e| internal("get_run", e))?
        .ok_or(ApiError::NotFound)?;
    let series = pg::list_series(&state.pool, r.id)
        .await
        .map_err(|e| internal("list_series", e))?;
    let mut run = run_with_series_json(&r, &series);
    run["malos_mit_nullwerten"] = malos_mit_nullwerten_json(&state.pool, r.id)
        .await
        .map_err(|e| internal("the read of the zero-filled MaLos", e))?;
    Ok(Json(run))
}

/// A run as the REST and MCP surfaces serve it.
///
/// `version` matters most: Kap. 3.8.2 identifies a Summenzeitreihe by it, and
/// the Datenstatus and Prüfmitteilung routes parse it back as RFC 3339.
pub(crate) fn run_json(r: &pg::SubmissionRunRow) -> serde_json::Value {
    serde_json::json!({
        "id": r.id,
        "period_from": r.period_from.to_string(),
        "period_to": r.period_to.to_string(),
        "version": rfc3339(r.version),
        "abrechnungslauf": r.abrechnungslauf,
        "phase": r.phase,
        "corrects_run_id": r.corrects_run_id,
        "status": r.status,
        "malo_count": r.malo_count,
        "uenb_malo_count": r.uenb_malo_count,
        "ruhend_malo_count": r.ruhend_malo_count,
        "fremdnetz_malo_count": r.fremdnetz_malo_count,
        "nullwert_count": r.nullwert_count,
        "nicht_enthalten": NICHT_ENTHALTEN,
        "interval_count": r.interval_count,
        "total_kwh": r.total_kwh,
        "has_substituted": r.has_substituted,
        "triggered_at": rfc3339(r.triggered_at),
        "submitted_at": rfc3339_opt(r.submitted_at),
        "acked_at": rfc3339_opt(r.acked_at),
        "message_ref": r.message_ref,
        "process_id": r.process_id,
        "error_msg": r.error_msg,
        "attempt_count": r.attempt_count,
    })
}

/// [`run_json`] with what went out: one entry per Bilanzierungsgebiet,
/// Bilanzkreis and Zeitreihentyp.
pub(crate) fn run_with_series_json(
    r: &pg::SubmissionRunRow,
    series: &[pg::SeriesRow],
) -> serde_json::Value {
    let mut run = run_json(r);
    run["series"] = series
        .iter()
        .map(|s| {
            serde_json::json!({
                "id":                     s.id,
                "bilanzierungsgebiet_id": s.bilanzierungsgebiet_id,
                "bilanzkreis_id":         s.bilanzkreis_id,
                "zeitreihentyp":          s.zeitreihentyp,
                "mabis_zp_id":            s.mabis_zp_id,
                "malo_count":             s.malo_count,
                "interval_count":         s.interval_count,
                "total_kwh":              s.total_kwh,
                "status":                 s.status,
                "datenstatus":            s.datenstatus,
                "datenstatus_at":         rfc3339_opt(s.datenstatus_at),
                "message_ref":            s.message_ref,
                "process_id":             s.process_id,
                "error_msg":              s.error_msg,
                "submitted_at":           rfc3339_opt(s.submitted_at),
            })
        })
        .collect();
    run
}

/// The MaLos with quarter-hours filed as zero, the 100 with the most: whose
/// readings to chase while a corrected version still settles.
pub(crate) async fn malos_mit_nullwerten_json(
    pool: &sqlx::PgPool,
    run_id: Uuid,
) -> Result<serde_json::Value, sqlx::Error> {
    Ok(pg::malos_mit_nullwerten(pool, run_id, 100)
        .await?
        .into_iter()
        .map(|(malo_id, n)| serde_json::json!({ "malo_id": malo_id, "nullwert_count": n }))
        .collect())
}

/// `PUT /api/v1/mabis/runs/{id}/retry` — retry a failed run.
#[utoipa::path(
    put,
    path = "/api/v1/mabis/runs/{id}/retry",
    tag = "mabis",
    params(
        ("id" = uuid::Uuid, Path, description = "The Summenzeitreihe run"),
    ),
    responses(
        (status = 202, description = "Retried", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such run", body = ApiError),
        (status = 409, description = "`run_filed`, `run_under_way`, or nothing of it is left to file", body = ApiError),
        (status = 422, description = "The month takes no version any more", body = ApiError),
    )
)]
pub async fn retry_run(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "trigger-mabis-run", &state.cfg.tenant)?;
    let lesen = async || {
        pg::get_run(&state.pool, id, &state.cfg.tenant)
            .await
            .map_err(|e| internal("retry get_run", e))?
            .ok_or(ApiError::NotFound)
    };
    let run = lesen().await?;
    let (period_from, period_to) = (run.period_from, run.period_to);
    einreichfenster(period_from, period_to, mako_fristen::heute())
        .map_err(ApiError::unprocessable)?;
    let sperre = monat_nehmen(&state, period_from, period_to).await?;
    // Read again under the lock. A run still 'pending' here has lost its
    // process, so it may be retried like a failed one.
    let run = lesen().await?;
    if run.status == "acked" {
        return Err(ApiError::conflict(
            "the run filed every series it owed; there is nothing to retry",
        )
        .with_code("run_filed"));
    }
    // A retry of a correction is still a correction (Kap. 10.10.2) and files
    // what that one did not get out; as a first filing it would skip the very
    // series the BIKO is waiting for, because their first version is acked.
    let korrektur = match run.corrects_run_id {
        Some(run_id) => {
            let series = pg::open_targets(&state.pool, &run)
                .await
                .map_err(|e| internal("the read of what the correction still owes", e))?;
            if series.is_empty() {
                return Err(ApiError::conflict(
                    "every series this correction owed has been filed since",
                ));
            }
            Some(Korrektur { run_id, series })
        }
        None => None,
    };
    let engine = state.engine.clone();

    tokio::spawn(async move {
        // A retry of a failed run is a fresh submission attempt, so it takes a
        // new version rather than reusing the one that failed. Series the BIKO
        // already acked are not re-filed; a retry that finds every one acked
        // files nothing and succeeds.
        match engine.run_aggregation(sperre, korrektur, None).await {
            Ok(new_id) => {
                tracing::info!(original_id = %id, new_id = %new_id, "netzbilanzd mabis: retry completed")
            }
            Err(e) => warn!(original_id = %id, error = %e, "netzbilanzd mabis: retry failed"),
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "status": "retry_accepted",
            "original_run_id": id,
        })),
    ))
}

// ── Inbound BIKO responses ────────────────────────────────────────────────────

/// `POST /api/v1/mabis/datenstatus` body: the Summenzeitreihe version the
/// BIKO names, and the Datenstatus it assigned.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatenstatusRequest {
    /// The MaBiS-Zählpunkt, which is all an IFTSTA names the series by.
    pub mabis_zp_id: String,
    pub period_from: Date,
    pub period_to: Date,
    /// The version's Erstellungszeitpunkt (RFC 3339), as filed.
    #[serde(with = "time::serde::rfc3339")]
    pub version: OffsetDateTime,
    /// The wire name, e.g. `"Abrechnungsdaten"`.
    pub datenstatus: String,
}

/// The Prüfidentifikatoren on which a Prüfmitteilung to the BK-SZR
/// (Kategorie A) reaches the Netzbetreiber: 21003, the BIKO's Weiterleitung
/// (PID-Übersicht 4.0, Lfd. Nr. 7650–7690; BK6-24-174 Anlage 3 Kap. 10.10.2).
/// 21000 answers a LF-SZR, 21001 a NZR, and 21005 is the BKV's to the BIKO.
pub const INBOUND_PRUEFMITTEILUNG_PIDS: [i32; 1] = [21_003];

/// `POST /api/v1/mabis/pruefmitteilung` body.
///
/// `sender_mp_id` and `pid` are required: the record names who objected and on
/// which Prüfidentifikator, and a defaulted empty sender or PID `0` would be a
/// record that answers neither.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruefmitteilungRequest {
    /// The MaBiS-Zählpunkt, which is all an IFTSTA names the series by.
    pub mabis_zp_id: String,
    pub period_from: Date,
    pub period_to: Date,
    /// The version's Erstellungszeitpunkt (RFC 3339), as filed.
    #[serde(with = "time::serde::rfc3339")]
    pub version: OffsetDateTime,
    /// `false` signals Korrekturbedarf (Kap. 10.10.2).
    pub positiv: bool,
    /// The MP-ID of the party that sent the Prüfmitteilung, as received.
    pub sender_mp_id: String,
    /// One of [`INBOUND_PRUEFMITTEILUNG_PIDS`].
    pub pid: i32,
    #[serde(default)]
    pub begruendung: Option<String>,
}

/// The filed series `r` names.
///
/// A version this instance never sent is refused rather than accepted: silently
/// succeeding would hide a disagreement with the BIKO about what was filed.
async fn filed_series(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    r: pg::SeriesRef<'_>,
) -> ApiResult<pg::FiledSeries> {
    let found = pg::find_series(conn, tenant, r)
        .await
        .map_err(|e| internal("find_series", e))?;
    found.ok_or_else(|| {
        warn!(
            mabis_zp_id = %r.mabis_zp_id,
            period_from = %r.period_from,
            version = ?rfc3339(r.version),
            "netzbilanzd mabis: the BIKO's answer names no submission this instance filed"
        );
        ApiError::NotFound
    })
}

/// `POST /api/v1/mabis/datenstatus`
///
/// Record the Datenstatus the BIKO assigned to a submitted version, as received
/// via IFTSTA (SG7 STS+Z04, PID 21003). It belongs to one series, not to the run.
///
/// The Datenstatus is assigned exclusively by the BIKO (BK6-24-174 Anlage 3
/// Kap. 3.8.3), so this route only records what arrived — it never derives one.
#[utoipa::path(
    post,
    path = "/api/v1/mabis/datenstatus",
    tag = "mabis",
    request_body(content = serde_json::Value, description = "`DatenstatusRequest`: the BIKO's Datenstatus"),
    responses(
        (status = 200, description = "Recorded", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such series was filed", body = ApiError),
        (status = 422, description = "Unknown Datenstatus, or `datenstatus_of_the_other_lauf`", body = ApiError),
    )
)]
pub async fn post_datenstatus(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Json(target): Json<DatenstatusRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "record-biko-response", &state.cfg.tenant)?;

    let Some(status) = pg::Datenstatus::from_wire(&target.datenstatus) else {
        return Err(ApiError::unprocessable_with(
            "unknown datenstatus",
            serde_json::json!({
                "expected": [
                    "Prüfdaten", "Abrechnungsdaten", "Abrechnungsdaten KBKA",
                    "abgerechnete Daten", "abgerechnete Daten KBKA",
                ],
            }),
        ));
    };

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| internal("record_datenstatus", e))?;
    let series = filed_series(
        &mut conn,
        &state.cfg.tenant,
        pg::SeriesRef {
            mabis_zp_id: &target.mabis_zp_id,
            period_from: target.period_from,
            period_to: target.period_to,
            version: target.version,
        },
    )
    .await?;
    if !status.gehoert_zu(&series.abrechnungslauf) {
        return Err(ApiError::unprocessable(format!(
            "the series was filed in the {}, where the BIKO does not assign {} (BK6-24-174 \
             Anlage 3 Kap. 3.8.3)",
            series.abrechnungslauf,
            status.as_str()
        ))
        .with_code("datenstatus_of_the_other_lauf"));
    }
    pg::record_datenstatus(&mut conn, series.id, status)
        .await
        .map_err(|e| internal("record_datenstatus", e))?;
    Ok(Json(serde_json::json!({
        "series_id": series.id,
        "datenstatus": status.as_str(),
        "settles": status.settles(),
    })))
}

/// `POST /api/v1/mabis/pruefmitteilung`
///
/// Record a Prüfmitteilung to a BK-SZR, forwarded by the BIKO (IFTSTA PID 21003).
///
/// A negative one signals Korrekturbedarf for its series (Kap. 10.10.2) and is
/// answered by a corrected version of that series alone, which the operator
/// triggers via `POST /api/v1/mabis/sync` with `corrects_run_id`.
#[utoipa::path(
    post,
    path = "/api/v1/mabis/pruefmitteilung",
    tag = "mabis",
    request_body(content = serde_json::Value, description = "`PruefmitteilungRequest`: the BIKO's Prüfmitteilung"),
    responses(
        (status = 201, description = "Recorded", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such series was filed", body = ApiError),
        (status = 422, description = "Not a Prüfidentifikator a Prüfmitteilung reaches the Netzbetreiber on", body = ApiError),
    )
)]
pub async fn post_pruefmitteilung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Json(target): Json<PruefmitteilungRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "record-biko-response", &state.cfg.tenant)?;

    if !INBOUND_PRUEFMITTEILUNG_PIDS.contains(&target.pid) {
        return Err(ApiError::unprocessable_with(
            "pid is not a Prüfidentifikator on which a Prüfmitteilung reaches the Netzbetreiber",
            serde_json::json!({ "expected": INBOUND_PRUEFMITTEILUNG_PIDS }),
        ));
    }
    if target.sender_mp_id.trim().is_empty() {
        return Err(ApiError::unprocessable("sender_mp_id must not be empty"));
    }
    let positiv = target.positiv;

    // One transaction: the Prüfmitteilung record and — when it is negative —
    // the `de.mako.mabis.korrekturbedarf.opened` outbox row commit together, so a
    // Korrekturbedarf cannot exist that nothing announced, and no announcement
    // can outlive a rolled-back record.
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| internal("record_pruefmitteilung", e))?;
    let series = filed_series(
        &mut tx,
        &state.cfg.tenant,
        pg::SeriesRef {
            mabis_zp_id: &target.mabis_zp_id,
            period_from: target.period_from,
            period_to: target.period_to,
            version: target.version,
        },
    )
    .await?;
    let outcome = async {
        let id = pg::record_pruefmitteilung(
            &mut tx,
            &state.cfg.tenant,
            series.id,
            positiv,
            &target.sender_mp_id,
            target.pid,
            target.begruendung.as_deref(),
        )
        .await?;
        if !positiv {
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("netzbilanzd", &state.cfg.tenant),
                id.to_string(),
                &crate::events::CorrectionOpened {
                    pruefmitteilung_id: id.to_string(),
                    run_id: series.run_id.to_string(),
                    series_id: series.id.to_string(),
                    mabis_zp_id: target.mabis_zp_id.clone(),
                    bilanzierungsgebiet_id: series.bilanzierungsgebiet_id.clone(),
                    bilanzkreis_id: series.bilanzkreis_id.clone(),
                    zeitreihentyp: series.zeitreihentyp.clone(),
                    period_from: target.period_from.to_string(),
                    period_to: target.period_to.to_string(),
                    // RFC 3339, never `time`'s derived component array
                    // (`xtask check-wire-timestamps`).
                    version: rfc3339(target.version).unwrap_or_default(),
                    sender_mp_id: target.sender_mp_id.clone(),
                    pid: target.pid,
                    begruendung: target.begruendung.clone(),
                },
            )
            .map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(id)
    }
    .await;

    let id = outcome.map_err(|e| internal("record_pruefmitteilung", e))?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": id.to_string(),
            "series_id": series.id,
            "korrektur_erforderlich": !positiv,
        })),
    ))
}

/// `GET /api/v1/mabis/korrekturbedarf`
///
/// Negative Prüfmitteilungen with no correcting submission yet, one entry per
/// objection and series (Kap. 10.10.2) — open work, not history.
#[utoipa::path(
    get,
    path = "/api/v1/mabis/korrekturbedarf",
    tag = "mabis",
    extensions(("x-mcp" = json!({"tool":"list_korrekturbedarf","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Open negative Prüfmitteilungen", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_korrekturbedarf(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-mabis-run", &state.cfg.tenant)?;

    let rows = pg::open_korrekturbedarf(&state.pool, &state.cfg.tenant)
        .await
        .map_err(|e| internal("open_korrekturbedarf", e))?;
    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|k| {
            serde_json::json!({
                "pruefmitteilung_id": k.pruefmitteilung_id,
                "run_id": k.run_id,
                "series_id": k.series_id,
                "mabis_zp_id": k.mabis_zp_id,
                "bilanzierungsgebiet_id": k.bilanzierungsgebiet_id,
                "bilanzkreis_id": k.bilanzkreis_id,
                "zeitreihentyp": k.zeitreihentyp,
                "period_from": k.period_from.to_string(),
                "period_to": k.period_to.to_string(),
                "version": rfc3339(k.version),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "count": items.len(),
        "korrekturbedarf": items,
        "regulatory_note":
            "BK6-24-174 Anlage 3 Kap. 10.10.2: a negative Prüfmitteilung is answered \
             with a corrected version of that BK-SZR where one is due, via \
             POST /api/v1/mabis/sync with corrects_run_id = run_id.",
    })))
}
