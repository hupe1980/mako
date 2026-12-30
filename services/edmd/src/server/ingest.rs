//! Direct-push ingest (iMSys/SMGW/Gas), V-rule validation, corrections and bulk ingestion.

use super::*;
use crate::calendar::{as_time, as_timestamp};

// ── iMSys / SMGW 15-min direct push ─────────────────────────────────────────

/// One 15-min (or other fixed-length) metered interval in a direct-push batch.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct DirectInterval {
    /// Interval start (RFC 3339 UTC).  Must be an exact quarter-hour for iMSys.
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    /// Interval end (RFC 3339 UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub to: OffsetDateTime,
    /// Energy quantity, expressed in [`Self::unit`].
    pub value: Decimal,
    /// Physical unit the meter registered, parsed by
    /// [`metering::Unit::parse_scaled`]: `kWh`/`MWh`/`GJ`/
    /// `MJ`/`Wh` for energy, `m3`/`m³`/`l` for volume. It must be either the
    /// unit the Sparte is measured in or the one it is billed in; anything else
    /// is rejected rather than stored under a guessed interpretation.
    #[serde(default = "default_unit_kwh")]
    pub unit: String,
    /// Reading quality per BDEW Messwertstatus.
    #[serde(default)]
    pub quality: Option<String>,
}

pub(crate) fn default_unit_kwh() -> String {
    "kWh".to_owned()
}

#[must_use = "an invalid delivery source must be refused before storage"]
pub(super) fn push_source(
    raw: Option<&str>,
    default: IngestionSource,
) -> ApiResult<IngestionSource> {
    let Some(label) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    IngestionSource::parse_push_source(label).ok_or_else(|| {
        ApiError::unprocessable(format!("invalid delivery source `{label}`"))
            .with_code("invalid_reading_source")
            .with_fields(serde_json::json!({ "expected": IngestionSource::PUSH_SOURCES.map(IngestionSource::as_str) }))
    })
}

/// Request body for `POST /api/v1/meter-reads/rlm/{malo_id}`
/// and `POST /api/v1/meter-reads/gas/{malo_id}`.
///
/// Designed for SMGW direct push, iMSys CLS gateway, and ERP data import.
/// Each call is idempotent when the same `session_id` is re-submitted.
///
/// ## Format
///
/// ```json
/// {
///   "session_id": "SMGW-SN1234-2026-07-12T00:00:00Z",
///   "source": "DIRECT_PUSH",
///   "obis_code": "1-0:1.8.0",
///   "melo_id": "DE00001234567890723456789012345",
///   "intervals": [
///     { "from": "2026-07-12T00:00:00Z", "to": "2026-07-12T00:15:00Z", "value": "2.345" },
///     { "from": "2026-07-12T00:15:00Z", "to": "2026-07-12T00:30:00Z", "value": "2.412" }
///   ]
/// }
/// ```
///
/// ## Gas variant
///
/// For Gas, set `unit = "m3"` and supply `brennwert_kwh_per_m3` + `zustandszahl`
/// for the Hs-based conversion.  The handler stores converted kWh_Hs values.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct DirectPushRequest {
    /// Caller-supplied idempotency key (e.g. SMGW SN + timestamp).
    /// Re-submitting the same key returns 200 with the original result.
    #[serde(skip_serializing)]
    pub session_id: Option<String>,
    /// Delivery source (DIRECT_PUSH, DIRECT_GAS, IOT_PUSH or API_IMPORT).
    /// Defaults to the endpoint's source.
    #[serde(default)]
    pub source: Option<String>,
    /// OBIS-Kennzahl (e.g. `"1-0:1.8.0"` for Wirkarbeit Tarif 1 + 2).
    pub obis_code: Option<String>,
    /// 33-character MeLo-ID (optional but recommended for device tracing).
    pub melo_id: Option<String>,
    /// MP-ID of the sender (MSB or SMGW system). Stored as `sender_mp_id` for
    /// per-interval MSB attribution (§ 60 Abs. 1 MsbG) — required after a WiM MSB
    /// switch (PID 55039), and it keys the meterstore version scope.
    pub sender_mp_id: Option<String>,
    /// Metered intervals (15-min for iMSys; 60-min or 1440-min for SLP).
    pub intervals: Vec<DirectInterval>,
    // ── Gas-specific fields ─────────────────────────────────────────────────
    /// Brennwert (superior calorific value) in kWh/m³ — required when `unit = "m3"`.
    pub brennwert_kwh_per_m3: Option<Decimal>,
    /// Positive Zustandszahl, required for gas volume.
    pub zustandszahl: Option<Decimal>,

    /// MSCONS correction version this batch is delivered under (≥ 14 digits).
    ///
    /// Supply it and resolution follows the version the operator assigned, so a
    /// replayed original cannot supersede a correction that landed after it.
    /// Omit it and arrival order decides — see `MeterRead::mscons_version`.
    #[serde(default)]
    pub mscons_version: Option<u128>,

    /// Physical capacity ceiling of the metered plant, in kW.
    ///
    /// Nameplate capacity or Anschlussleistung. Supply it and **`CAPACITY`**
    /// checks each interval's average power against it: a value above the
    /// ceiling is not unusual, it is impossible, so it is an error and blocks
    /// billing. Omit it and the rule stays off — edmd holds no master data of
    /// its own and will not invent a ceiling.
    #[serde(default)]
    pub max_plant_power_kw: Option<Decimal>,
}

/// `POST /api/v1/meter-reads/rlm/{malo_id}`
///
/// iMSys / SMGW direct push for **Strom RLM** and **iMSys** customers.
///
/// ## Why direct push?
///
/// - MSCONS round-trip via `makod` adds 15–60 min latency.
/// - §41a EnWG dynamic tariffs need sub-hourly resolution for real-time billing.
/// - High-frequency RLM meters (up to 96 intervals/day) saturate the EDIFACT pipeline.
///
/// ## Idempotency
///
/// Submit the same `session_id` twice to get the stored result back without re-processing.
///
/// ## Quality scoring
///
/// Gap detection, consecutive-zero analysis, and 3-sigma outlier detection run at
/// ingest time.  If `has_warnings = true`, `edmd` emits `de.mako.messwert.reading.quality.warning`
/// to the ERP webhook so `agentd` can investigate.
#[utoipa::path(
    post,
    path = "/api/v1/meter-reads/rlm/{malo_id}",
    tag = "ingest",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "A `DirectPushRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "Session ID already bound to another request", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 503, description = "Storage busy; send the same delivery again", body = mako_service::ApiError),
    )
)]
pub async fn post_direct_reads_rlm(
    State(state): State<HandlerState>,
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Json(req): Json<DirectPushRequest>,
) -> impl IntoResponse {
    // Cedar RBAC: only MSB, LF, or admin roles may push direct reads.
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "write-meter-reads",
        state.tenant.as_str(),
    ) {
        tracing::warn!(malo_id, error = %e, "edmd: direct push RBAC denied");
        return ApiError::forbidden("access denied").into_response();
    }

    if req.intervals.is_empty() {
        return ApiError::bad_request("intervals must not be empty").into_response();
    }

    post_direct_reads_inner(&state, &malo_id, req, "STROM", IngestionSource::DirectPush).await
}

/// `POST /api/v1/meter-reads/gas/{malo_id}`
///
/// iMSys / SMGW direct push for **Gas RLM** customers.
/// Accepts m³ readings and converts to kWh_Hs using Brennwert × Zustandszahl.
#[utoipa::path(
    post,
    path = "/api/v1/meter-reads/gas/{malo_id}",
    tag = "ingest",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "A `DirectPushRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "Session ID already bound to another request", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 503, description = "Storage busy; send the same delivery again", body = mako_service::ApiError),
    )
)]
pub async fn post_direct_reads_gas(
    State(state): State<HandlerState>,
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Json(req): Json<DirectPushRequest>,
) -> impl IntoResponse {
    if let Err(_e) = enforcer.check(
        &claims.principal(),
        "write-meter-reads",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden("access denied").into_response();
    }

    if req.intervals.is_empty() {
        return ApiError::bad_request("intervals must not be empty").into_response();
    }

    post_direct_reads_inner(&state, &malo_id, req, "GAS", IngestionSource::DirectGas).await
}

/// Internal implementation shared by Strom and Gas direct-push handlers.
/// Parse a caller-supplied quality flag from its wire spelling.
///
/// Returns `None` for anything outside the set, so an unrecognised flag is
/// refused at the boundary rather than stored as `UNKNOWN` — a caller that
/// asserts a quality we cannot interpret has made a claim about billability
/// that must not be silently downgraded.
pub(crate) fn quality_flag_from_wire(s: &str) -> Option<QualityFlag> {
    match s.to_uppercase().as_str() {
        "MEASURED" => Some(QualityFlag::Measured),
        "ESTIMATED" => Some(QualityFlag::Estimated),
        "SUBSTITUTED" => Some(QualityFlag::Substituted),
        "CALCULATED" => Some(QualityFlag::Calculated),
        "CORRECTED" => Some(QualityFlag::Corrected),
        "PRELIMINARY" => Some(QualityFlag::Preliminary),
        "FAULTY" => Some(QualityFlag::Faulty),
        "UNKNOWN" => Some(QualityFlag::Unknown),
        _ => None,
    }
}

pub(crate) async fn post_direct_reads_inner(
    state: &HandlerState,
    malo_id: &str,
    req: DirectPushRequest,
    sparte_str: &str,
    source_default: IngestionSource,
) -> axum::response::Response {
    use rust_decimal::Decimal;

    // Bound the batch like the bulk path (`MAX_BATCH` below): an unbounded
    // direct-push batch is write amplification the request-rate limiter cannot
    // see — one request can carry millions of intervals and saturate the write
    // path for every other tenant.
    const MAX_BATCH: usize = 50_000;
    if req.intervals.len() > MAX_BATCH {
        return ApiError::payload_too_large(format!(
            "batch too large: {} > {MAX_BATCH}",
            req.intervals.len()
        ))
        .into_response();
    }

    let pool = state.repo.pool();
    let ingestion_source = match push_source(req.source.as_deref(), source_default) {
        Ok(source) => source,
        Err(error) => return error.into_response(),
    };
    let source = ingestion_source.as_str();

    // ── Claim the session ───────────────────────────────────────────────────
    let digest =
        match super::session::fingerprint(&state.tenant, malo_id, source_default.as_str(), &req) {
            Ok(digest) => digest,
            Err(error) => return error.into_response(),
        };
    let session_id = req.session_id.clone().unwrap_or_else(|| digest.clone());

    let session = super::session::Session {
        request_sha256: &digest,
        tenant: &state.tenant,
        session_id: &session_id,
        malo_id,
        source,
    };
    let arrival = match super::session::claim(pool, session).await {
        Ok(super::session::Claim::Pending(arrival)) => arrival,
        Ok(super::session::Claim::Committed {
            quality_summary, ..
        }) => {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "session_id": session_id,
                    "malo_id": malo_id,
                    "status": "already_committed",
                    "quality": quality_summary,
                })),
            )
                .into_response();
        }
        Ok(super::session::Claim::Conflict) => return super::session::conflict(),
        // A failed claim is not evidence that the session is new. Re-ingesting on
        // a transient database error would be safe for the readings, which
        // upsert, but it would also re-emit the CloudEvents that trigger a
        // billing recompute downstream.
        Err(e) => return super::session::unverifiable(malo_id, "rlm-direct-push", &e),
    };

    // ── Interval validation + kWh conversion ────────────────────────────────
    // Gas m³ → kWh_Hs via `metering::gas::conversion::gas_m3_to_kwh_hs`
    // (§25 Nr. 4 MessEV / DVGW G 685). Units are parsed by the same `metering`
    // machinery as the IoT path, so the ingest families share one unit contract.
    // A string compare against `"m3"` would miss the superscript `"m³"` that
    // `Unit::parse_scaled` accepts.
    let msparte = match sparte_str {
        "GAS" => metering::Sparte::Gas,
        _ => metering::Sparte::Strom,
    };

    let obis: Option<metering::ObisCode> = req.obis_code.as_deref().and_then(|s| s.parse().ok());
    // Each accepted interval with the value it is stored as — the unit
    // rescaled and gas converted to kWh_Hs — so the scorer and the store see
    // the same number, and whether it was converted.
    let mut accepted: Vec<(&DirectInterval, Decimal, bool)> = Vec::new();
    let mut rejected_count = 0usize;
    let mut validation_errors: Vec<String> = Vec::new();

    for iv in &req.intervals {
        if iv.from >= iv.to {
            validation_errors.push(format!(
                "interval from={} to={}: from must be before to",
                iv.from, iv.to
            ));
            rejected_count += 1;
            continue;
        }
        let duration_secs = (iv.to - iv.from).whole_seconds();
        if duration_secs <= 0 || duration_secs > 86400 {
            validation_errors.push(format!(
                "interval from={}: duration {}s is out of range [1, 86400]",
                iv.from, duration_secs
            ));
            rejected_count += 1;
            continue;
        }
        if iv.value < Decimal::ZERO {
            validation_errors.push(format!(
                "interval from={}: negative value {}",
                iv.from, iv.value
            ));
            rejected_count += 1;
            continue;
        }
        let Some(scale) = metering::Unit::parse_scaled(&iv.unit) else {
            validation_errors.push(format!(
                "interval from={}: unknown unit `{}`; expected kWh/MWh/GJ/MJ/Wh (energy) \
                 or m³/l (volume)",
                iv.from, iv.unit
            ));
            rejected_count += 1;
            continue;
        };
        if !crate::domain::register::admits_unit(msparte, obis, scale.unit()) {
            validation_errors.push(format!(
                "interval from={}: {}",
                iv.from,
                crate::domain::register::unit_refusal(msparte, obis, scale.unit())
            ));
            rejected_count += 1;
            continue;
        }
        let converts = msparte.requires_conversion() && scale.unit() == msparte.measured_unit();
        let factors = if converts {
            match super::convert::gas_factors(req.brennwert_kwh_per_m3, req.zustandszahl) {
                Ok(pair) => Some(pair),
                Err(error) => return error.into_response(),
            }
        } else {
            None
        };
        if let Some(q) = iv.quality.as_deref()
            && quality_flag_from_wire(q).is_none()
        {
            validation_errors.push(format!(
                "interval from={}: unknown quality `{q}`; expected one of MEASURED, \
                 ESTIMATED, SUBSTITUTED, CALCULATED, CORRECTED, PRELIMINARY, FAULTY, UNKNOWN",
                iv.from
            ));
            rejected_count += 1;
            continue;
        }
        // m³ → kWh_Hs for Gas (§25 Nr. 4 MessEV / DVGW G 685) with the Brennwert
        // required rather than defaulted, since it varies by supply area and
        // month and a national average would systematically mis-bill an L-Gas
        // network.
        let stored = scale.apply(iv.value).and_then(|rescaled| match factors {
            Some((hs, z)) => metering::gas::conversion::gas_m3_to_kwh_hs(rescaled, hs, z),
            None => Some(rescaled),
        });
        let Some(stored) = stored else {
            validation_errors.push(format!(
                "interval from={}: value {} {} leaves the decimal range once converted",
                iv.from, iv.value, iv.unit
            ));
            rejected_count += 1;
            continue;
        };
        accepted.push((iv, stored, converts));
    }

    if accepted.is_empty() {
        return ApiError::unprocessable_with(
            "all intervals failed validation",
            serde_json::json!({ "validation_errors": validation_errors }),
        )
        .into_response();
    }

    // ── Quality scoring ─────────────────────────────────────────────────────
    let period_start = accepted.iter().map(|(iv, ..)| iv.from).min().unwrap();
    let period_end = accepted.iter().map(|(iv, ..)| iv.to).max().unwrap();

    // Score the values **as they will be stored**, not as they were submitted:
    // the accept loop rescaled the unit and converted gas to kWh_Hs. Scoring
    // the raw submission would run the media-aware floor against m³ magnitudes
    // for a series held in kWh.
    let quality_flag_of = |iv: &DirectInterval| {
        // Unrecognised flags are rejected in the accept loop, so the fallback
        // only covers an omitted one. A direct push carries a register reading,
        // so it defaults to MEASURED — matching the IoT path, and leaving
        // substitution to the § 60 Abs. 1 MsbG flow that records who
        // substituted and why.
        iv.quality
            .as_deref()
            .and_then(quality_flag_from_wire)
            .unwrap_or(QualityFlag::Measured)
    };
    let samples: Vec<metering::MeterInterval> = accepted
        .iter()
        .filter_map(|(iv, stored, converted)| {
            // `from < to` was checked in the accept loop.
            let interval = metering::MeterInterval::new(
                as_timestamp(iv.from).ok()?,
                as_timestamp(iv.to).ok()?,
                *stored,
                quality_flag_of(iv),
            )
            .ok()?;
            Some(match (obis, *converted) {
                (Some(code), true) => {
                    interval.with_obis(crate::domain::register::converted_code(code))
                }
                (Some(code), false) => interval.with_obis(code),
                (None, _) => interval,
            })
        })
        .collect();

    let mut quality = compute_quality(&samples, msparte, period_start, period_end);
    quality.intervals_rejected = rejected_count;

    let quality_json = serde_json::json!(&quality);

    // ── Persist intervals ───────────────────────────────────────────────────
    let obis_code = req.obis_code.as_deref();
    let melo_id = req.melo_id.as_deref();

    let sparte_enum = match sparte_str {
        "GAS" => EdmSparte::Gas,
        _ => EdmSparte::Strom,
    };
    // The rows carry the same converted values the scorer just saw.
    let batch: Vec<MeterRead> = samples
        .iter()
        .map(|iv| MeterRead {
            malo_id: malo_id.to_owned(),
            melo_id: melo_id.map(str::to_owned),
            dtm_from: as_time(iv.from()),
            dtm_to: as_time(iv.to()),
            quantity_kwh: iv.value(),
            quality: iv.quality(),
            pid: 0, // no MSCONS process behind a direct push
            sparte: sparte_enum,
            obis_code: iv
                .obis()
                .map(|c| c.to_string())
                .or_else(|| obis_code.map(str::to_owned)),
            tenant: state.tenant.clone(),
            source: ingestion_source,
            push_session: Some(session_id.clone()),
            // Session-level quality scoring. `ValidatedReads::validate` adds
            // the per-interval findings under a `validation` key.
            quality_warnings: quality.has_warnings.then(|| quality_json.clone()),
            sender_mp_id: req.sender_mp_id.clone(),
            allocation_version: "INITIAL".to_owned(),
            valid_from_tx: Some(OffsetDateTime::now_utc()),
            mscons_version: req.mscons_version,
            ablesung_herkunft: None,
        })
        .collect();

    let (validated, validation) = crate::domain::ValidatedReads::validate(
        batch,
        crate::domain::IngestContext::new("DIRECT_PUSH_VALIDATION", malo_id)
            .with_capacity_kw(req.max_plant_power_kw),
    );

    if let Err(e) = state
        .repo
        .store_reads(validated.with_arrival(arrival))
        .await
    {
        tracing::warn!(malo_id, error = %e, "edmd: direct push batch not stored");
        return crate::handler::ingest_refusal(e, format!("direct push for MaLo {malo_id}"))
            .into_response();
    }

    // Recorded once the readings are stored. Written first, the verdict stands
    // for a delivery that failed and never landed — in the table the § 147 AO
    // history is read out of.
    record_quality_assessment(
        pool,
        &state.tenant,
        malo_id,
        period_start,
        period_end,
        source,
        &quality,
    )
    .await;

    // ── Commit the session ──────────────────────────────────────────────────

    // ── Recompute billing period aggregates ─────────────────────────────────
    // After a direct push, the cached meter_billing_periods aggregate for the
    // affected period is refreshed by `store_reads` (cache invalidation) plus the
    // read-through `billing_period()` path, so billingd picks up the new data.
    let period_from_date = mako_fristen::berlin_date(period_start);
    let period_to_date = mako_fristen::berlin_date(period_end - time::Duration::NANOSECOND);

    // No manual recompute here: `store_reads` above already invalidated the
    // cached `meter_billing_periods` aggregate for the affected window, and
    // `billing_period()` is read-through — it recomputes from the
    // version-resolved series on the next read and re-caches. `meter_reads` is a
    // DataFusion relation rather than a Postgres table, so it could not be
    // re-aggregated here in any case.

    // ── CloudEvent notifications ────────────────────────────────────────────
    let correlation_id = uuid::Uuid::new_v4().to_string();

    // Both quality signals in one place, so the status code below and the event
    // raised here cannot disagree about whether this batch was clean.
    let alert = crate::server::quality_alert::QualityAlert {
        malo_id,
        door: "rlm-direct-push",
        correlation_id: &correlation_id,
        causation_id: &session_id,
        sparte: Some(sparte_str),
        period_from: Some(period_start),
        period_to: Some(period_end),
        validation: &validation,
        hampel: Some(super::quality_alert::QualityEvidence::Full(&quality)),
    };

    // `de.mako.messwert.reading.direct.stored` is what tells `billingd` to recompute,
    // so it is enqueued for every stored batch — not only when a webhook happens
    // to be configured. Gating the *emission* on the delivery target means a
    // webhook added later can never recover the events of the period before it,
    // because nothing recorded them; gating only the *delivery* leaves them in
    // `event_outbox` where the worker picks them up.
    let stored_ce = mako_service::CloudEvent::typed(
        mako_service::source("edmd", &state.tenant),
        malo_id,
        &crate::events::ReadingStored {
            malo_id: malo_id.to_string(),
            session_id: session_id.to_string(),
            sparte: sparte_str.to_string(),
            obis_code: obis_code.map(str::to_owned),
            period_from: period_from_date.to_string(),
            period_to: period_to_date.to_string(),
            intervals_stored: accepted.len(),
            source: source.to_string(),
        },
    )
    .expect("the meter event contains only JSON scalars")
    .extension("tenantid", state.tenant.clone())
    .extension("correlationid", correlation_id.clone())
    .extension("causationid", session_id.clone());
    if let Err(e) = super::session::commit(
        pool,
        session,
        super::session::Committed {
            obis_code,
            interval_count: i32::try_from(accepted.len()).unwrap_or(i32::MAX),
            period_from: Some(period_start),
            period_to: Some(period_end),
            quality_summary: Some(quality_json.clone()),
            ..Default::default()
        },
        &[alert.event(session.tenant), Some(stored_ce)],
    )
    .await
    {
        return super::session::commit_failed(session, &e);
    }

    let status = if alert.is_warning() {
        StatusCode::ACCEPTED // 202 — stored but with quality warnings
    } else {
        StatusCode::CREATED // 201 — clean store
    };

    (
        status,
        Json(serde_json::json!({
            "session_id": session_id,
            "malo_id": malo_id,
            "sparte": sparte_str,
            "intervals_accepted": accepted.len(),
            "intervals_rejected": rejected_count,
            "validation_errors": validation_errors,
            "period_from": period_from_date.to_string(),
            "period_to": period_to_date.to_string(),
            "quality": quality_json,
            "validation": {
                "issue_count":         validation.issue_count,
                "billing_block_count": validation.billing_block_count,
                "rules":               validation.rules,
                "skipped_rules":      validation.skipped_rules,
            },
            // The cached billing-period aggregate for this window was invalidated
            // on store; it is recomputed lazily on the next read (read-through),
            // not eagerly here.
            "billing_period_cache_invalidated": true,
            "note": if alert.is_warning() {
                "de.mako.messwert.reading.quality.warning emitted — investigate before billing run"
            } else {
                "de.mako.messwert.reading.direct.stored emitted — billing period cache invalidated (read-through recompute)"
            },
        })),
    )
        .into_response()
}

// ─── Ingest contract tests ────────────────────────────────────────────────────

#[cfg(test)]
mod ingest_contract_tests {
    use super::*;
    use crate::domain::model::Sparte;
    use time::macros::datetime;

    // ── DST transitions ─────────────────────────────────────────────────────
    //
    // Germany runs on Europe/Berlin, so two days a year are not 24 hours long:
    // the last Sunday in March has 23 (CET→CEST) and the last Sunday in October
    // has 25 (CEST→CET). Quarter-hour metering therefore carries 92 and 100
    // intervals on those days rather than 96.
    //
    // The failure this guards is a *silent* one. A head-end that emits local
    // wall-clock timestamps collapses the repeated 02:00 hour on the fall-back
    // day, so an hour of energy simply disappears — the series still parses,
    // still validates against every other rule, and bills low. It surfaces as a
    // `GAP` inside the batch whose message names the repeated hour, and these
    // tests prove edmd's own wrapper surfaces it rather than only the upstream
    // `metering` rule doing so in isolation.

    /// Build `count` consecutive quarter-hour reads starting at `start` (UTC).
    fn quarter_hours(start: OffsetDateTime, count: usize) -> Vec<MeterRead> {
        (0..count)
            .map(|i| {
                let from = start + time::Duration::minutes(15 * i as i64);
                MeterRead {
                    malo_id: "51238696012".to_owned(),
                    melo_id: None,
                    dtm_from: from,
                    dtm_to: from + time::Duration::minutes(15),
                    quantity_kwh: rust_decimal::Decimal::new(250, 2),
                    quality: QualityFlag::Measured,
                    pid: 13025,
                    sparte: Sparte::Strom,
                    obis_code: Some("1-1:1.29.0".to_owned()),
                    tenant: "9900357000004".to_owned(),
                    source: crate::domain::model::IngestionSource::Mscons,
                    push_session: None,
                    quality_warnings: None,
                    sender_mp_id: None,
                    allocation_version: "INITIAL".to_owned(),
                    valid_from_tx: None,
                    mscons_version: None,
                    ablesung_herkunft: None,
                }
            })
            .collect()
    }

    /// The `GAP` findings of a batch, through the public seam — the same pass
    /// the ingest handlers run, so a change to the validation entry point
    /// breaks these tests rather than silently bypassing them.
    fn gaps(batch: &[MeterRead]) -> Vec<String> {
        crate::domain::validation::findings(batch, None)
            .into_iter()
            .filter(|f| f.code == "GAP")
            .map(|f| f.message)
            .collect()
    }

    /// 2026-10-25 is 25 hours long: 00:00 CEST is 2026-10-24T22:00Z and the day
    /// ends at 2026-10-25T23:00Z. A correct series carries 100 quarter-hours.
    #[test]
    fn a_complete_fall_back_day_is_100_quarter_hours_and_is_accepted() {
        let start = datetime!(2026-10-24 22:00:00 UTC);
        let batch = quarter_hours(start, 100);
        assert_eq!(
            batch.last().expect("non-empty").dtm_to,
            datetime!(2026-10-25 23:00:00 UTC),
            "100 quarter-hours from 00:00 CEST must land on 00:00 CET the next day"
        );
        assert!(
            gaps(&batch).is_empty(),
            "a full 25-hour day is correct and has no gap"
        );
    }

    /// A day that omits the *repeated hour itself* — an hour of energy is gone.
    ///
    /// The fixture drops the four quarter-hours covering 01:00–02:00 UTC, which
    /// is the second pass of local 02:00–03:00. That is what a collapsed
    /// fall-back day looks like on the wire: 96 intervals, and a gap that only
    /// the UTC grid can see.
    #[test]
    fn a_collapsed_fall_back_day_is_a_gap_naming_the_repeated_hour() {
        let start = datetime!(2026-10-24 22:00:00 UTC);
        let repeated_from = datetime!(2026-10-25 01:00:00 UTC);
        let repeated_to = datetime!(2026-10-25 02:00:00 UTC);
        let batch: Vec<MeterRead> = quarter_hours(start, 100)
            .into_iter()
            .filter(|r| r.dtm_from < repeated_from || r.dtm_from >= repeated_to)
            .collect();
        assert_eq!(
            batch.len(),
            96,
            "the repeated hour is the part that is gone"
        );
        let found = gaps(&batch);
        assert_eq!(found.len(), 1, "one gap of four slots: {found:?}");
        assert!(
            found[0].contains("4 slot(s)") && found[0].contains("repeated hour"),
            "a fall-back day missing the repeated hour bills an hour short, and \
             the finding must say which hour: {found:?}"
        );
    }

    /// A day that is merely *short* is not reported as a gap.
    ///
    /// A pushed batch declares its own span, so a series that stops an hour
    /// before the local day ends is a short delivery, not one with a hole.
    #[test]
    fn a_fall_back_day_that_is_merely_truncated_has_no_gap() {
        let start = datetime!(2026-10-24 22:00:00 UTC);
        // 96 contiguous quarter-hours: the repeated hour is present, the day
        // just stops an hour before the local day ends.
        assert!(
            gaps(&quarter_hours(start, 96)).is_empty(),
            "a complete-but-short series has no hole"
        );
    }

    /// 2026-03-29 is 23 hours long: 00:00 CET is 2026-03-28T23:00Z and the day
    /// ends at 2026-03-29T22:00Z. A correct series carries 92 quarter-hours.
    #[test]
    fn a_complete_spring_forward_day_is_92_quarter_hours_and_is_accepted() {
        let start = datetime!(2026-03-28 23:00:00 UTC);
        let batch = quarter_hours(start, 92);
        assert_eq!(
            batch.last().expect("non-empty").dtm_to,
            datetime!(2026-03-29 22:00:00 UTC),
            "92 quarter-hours from 00:00 CET must land on 00:00 CEST the next day"
        );
        assert!(
            gaps(&batch).is_empty(),
            "a 23-hour day is correct and has no gap"
        );
    }

    #[test]
    fn every_wire_quality_flag_is_one_the_column_check_accepts() {
        // The set here and the CHECK in 0001_schema.sql must agree: a flag this
        // function accepts but the column rejects fails the insert at runtime.
        const SCHEMA_CHECK_VALUES: [&str; 8] = [
            "MEASURED",
            "ESTIMATED",
            "SUBSTITUTED",
            "CALCULATED",
            "CORRECTED",
            "PRELIMINARY",
            "FAULTY",
            "UNKNOWN",
        ];
        for value in SCHEMA_CHECK_VALUES {
            let parsed = quality_flag_from_wire(value)
                .unwrap_or_else(|| panic!("`{value}` is in the column CHECK but is not accepted"));
            assert_eq!(
                parsed.as_str(),
                value,
                "`{value}` must round-trip to the same spelling the column stores"
            );
        }
    }

    #[test]
    fn an_unknown_quality_flag_is_refused_rather_than_coerced() {
        // Binding an unrecognised flag raw violates the column CHECK, which
        // the bulk path must surface rather than count as a stored row.
        assert!(quality_flag_from_wire("SUBSTITUTION_VALUE").is_none());
        assert!(quality_flag_from_wire("").is_none());
        assert!(quality_flag_from_wire("banana").is_none());
    }

    #[test]
    fn quality_flags_are_accepted_case_insensitively() {
        assert_eq!(
            quality_flag_from_wire("measured"),
            Some(QualityFlag::Measured)
        );
    }

    #[test]
    fn the_superscript_cubic_metre_is_recognised_as_a_volume_unit() {
        // A string compare against "m3" missed this spelling, so gas submitted
        // as m³ was stored unconverted — roughly a tenfold under-count.
        use metering::{Sparte, Unit};
        for spelling in ["m3", "m³", "M3"] {
            let scale = Unit::parse_scaled(spelling)
                .unwrap_or_else(|| panic!("`{spelling}` must parse as a volume unit"));
            assert_eq!(scale.unit(), Unit::CubicMetre);
            assert_eq!(scale.unit(), Sparte::Gas.measured_unit());
        }
    }

    #[test]
    fn cubic_metres_are_not_a_valid_unit_for_electricity() {
        // The electricity endpoint had no unit check, so a value labelled "m3"
        // was multiplied by the gas Brennwert and stored as STROM.
        use metering::{Sparte, Unit};
        let m3 = Unit::CubicMetre;
        assert_ne!(m3, Sparte::Strom.measured_unit());
        assert_ne!(m3, Sparte::Strom.billing_unit());
    }
}

// ── Bitemporal corrections (§ 147 Abs. 1 AO / § 146 Abs. 4 AO) ──────────────

/// `POST /api/v1/corrections/{malo_id}`
///
/// Submit one or more retroactive corrections to stored meter intervals.
///
/// Supply a distinct `correction_id` UUID per interval. Retry with the identical
/// record to recover its receipt even after a later correction. Omit the ID
/// for a server-generated UUID.
///
/// ## Request body
///
/// ```json
/// {
///   "corrections": [
///     {
///       "malo_id": "51238696012",
///       "dtm_from": "2026-06-01T00:00:00Z",
///       "dtm_to": "2026-06-01T00:15:00Z",
///       "original_kwh": "2.500",
///       "original_quality": "MEASURED",
///       "corrected_kwh": "2.420",
///       "corrected_quality": "CORRECTED",
///       "reason": "Ablese-Korrekturbericht MSB 2026-07-01: Zählerfehlstand Q2/2026",
///       "source": "OPERATOR",
///       "corrected_by": "dispatcher@netzbetreiber.de"
///     }
///   ]
/// }
/// ```
///
/// ## Response
///
/// ```json
/// {
///   "corrected_count": 1,
///   "correction_ids": ["<uuid of the correction record>"]
/// }
/// ```
#[utoipa::path(
    post,
    path = "/api/v1/corrections/{malo_id}",
    tag = "messwerte",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "A `CorrectionRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 503, description = "Storage busy; send the same delivery again", body = mako_service::ApiError),
    )
)]
pub async fn post_corrections(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Json(mut req): Json<crate::domain::CorrectionRequest>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "write-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    if req.corrections.is_empty() {
        return ApiError::bad_request("corrections array must not be empty").into_response();
    }

    // Validate: all corrections must reference the path MaLo
    for (i, rec) in req.corrections.iter_mut().enumerate() {
        rec.corrected_by
            .get_or_insert_with(|| claims.sub().to_owned());
        if rec.malo_id != malo_id {
            return ApiError::bad_request(format!(
                "correction[{}].malo_id {:?} does not match path malo_id {:?}",
                i, rec.malo_id, malo_id
            ))
            .into_response();
        }
        if rec.reason.trim().is_empty() {
            return ApiError::bad_request(format!(
                    "correction[{i}].reason must not be empty (§ 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD) audit requirement)"
                ))
                .into_response();
        }
        // The boundary checks the ingest paths run: a corrected interval must
        // still be a valid interval, and a correction cannot claim energy for
        // time that has not happened yet.
        if rec.dtm_from >= rec.dtm_to {
            return ApiError::bad_request(format!(
                "correction[{}]: dtm_from {} must be before dtm_to {}",
                i, rec.dtm_from, rec.dtm_to
            ))
            .into_response();
        }
        if rec.dtm_from > OffsetDateTime::now_utc() + time::Duration::minutes(15) {
            return ApiError::bad_request(format!(
                "correction[{}]: dtm_from {} lies in the future",
                i, rec.dtm_from
            ))
            .into_response();
        }
    }

    match state
        .repo
        .store_corrections(resource_tenant, &req.corrections)
        .await
    {
        Ok(correction_ids) => {
            let count = correction_ids.len();
            tracing::info!(
                malo_id,
                corrected_count = count,
                "edmd: {} interval(s) corrected (§ 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD))",
                count
            );
            (
                axum::http::StatusCode::OK,
                Json(crate::domain::CorrectionResponse {
                    corrected_count: count,
                    correction_ids,
                }),
            )
                .into_response()
        }
        Err(e) => {
            crate::handler::ingest_refusal(e, format!("corrections for MaLo {malo_id} not stored"))
                .into_response()
        }
    }
}

// ── Bulk ingestion ──────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/meter-reads/{malo_id}/bulk`.
///
/// Accepts a batch of interval readings for one MaLo in a single HTTP request.
/// This is the performance path for large MSCONS deliveries and MSB bulk uploads.
///
/// ## Idempotency
///
/// Each interval is upserted — re-submitting the same `(malo_id, dtm_from, dtm_to)`
/// updates the value and quality. Supply `session_id` to deduplicate entire batches.
///
/// ## Validation
///
/// The batch is validated with `metering::vee::validation` (per register,
/// through [`crate::domain::ValidatedReads`]) before it is stored, and the
/// findings are written to `quality_warnings` on the intervals they name, in
/// the same statement as the readings themselves.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct BulkReadRequest {
    /// Idempotency key — re-submitting the same `session_id` is a no-op if already committed.
    #[serde(default)]
    #[serde(skip_serializing)]
    pub session_id: Option<String>,
    /// Energy commodity (STROM or GAS).
    pub sparte: String,
    /// OBIS-Kennzahl of the register these readings belong to.
    ///
    /// Optional, and **not defaulted**: an unlabelled reading is the canonical
    /// total register for the point (`domain::register`), which is the right
    /// reading of a single-register delivery and the wrong one for a batch that
    /// is really the HT half of a dual-tariff meter. Naming the register is how
    /// the caller says which it is.
    #[serde(default)]
    pub obis_code: Option<String>,
    /// Delivery source (DIRECT_PUSH, DIRECT_GAS, IOT_PUSH or API_IMPORT). Defaults to API_IMPORT.
    #[serde(default)]
    pub source: Option<String>,
    /// The interval readings.
    pub reads: Vec<BulkReadEntry>,
    /// MSCONS correction version this batch is delivered under (≥ 14 digits).
    /// See [`DirectPushRequest::mscons_version`].
    #[serde(default)]
    pub mscons_version: Option<u128>,

    /// Physical capacity ceiling of the metered plant, in kW.
    ///
    /// Nameplate capacity or Anschlussleistung. Supply it and **`CAPACITY`**
    /// checks each interval's average power against it: a value above the
    /// ceiling is not unusual, it is impossible, so it is an error and blocks
    /// billing. Omit it and the rule stays off — edmd holds no master data of
    /// its own and will not invent a ceiling.
    #[serde(default)]
    pub max_plant_power_kw: Option<Decimal>,

    /// MP-ID of the delivering MSB / network operator.
    ///
    /// It keys the meterstore version scope, so a bulk redelivery that states it
    /// lands in the same scope as the MSCONS delivery it supersedes. Omitted, the
    /// scope falls back to the tenant and the two cannot displace each other.
    #[serde(default)]
    pub sender_mp_id: Option<String>,
}

/// One interval in a bulk read batch.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct BulkReadEntry {
    /// Interval start (RFC 3339 UTC).
    pub dtm_from: String,
    /// Interval end (RFC 3339 UTC).
    pub dtm_to: String,
    /// Energy quantity (kWh or kWh_Hs for Gas).
    pub quantity_kwh: String,
    /// Quality flag (MEASURED / ESTIMATED / SUBSTITUTED / …). Defaults to MEASURED.
    #[serde(default)]
    pub quality: Option<String>,
    /// Messlokations-ID (optional).
    #[serde(default)]
    pub melo_id: Option<String>,
}

/// `POST /api/v1/meter-reads/{malo_id}/bulk`
///
/// Batch ingestion endpoint. Accepts up to 50 000 intervals per request.
///
/// A mixed-tier refusal returns the split instant and a zero stored count. A storage
/// failure returns the session ID for retry and leaves the committed count unknown.
///
/// Returns a summary of stored intervals and any validation issues.
#[utoipa::path(
    post,
    path = "/api/v1/meter-reads/{malo_id}/bulk",
    tag = "ingest",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "A `BulkReadRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 202, description = "Accepted", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "Session ID already bound to another request", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 503, description = "Storage busy; send the same delivery again", body = mako_service::ApiError),
    )
)]
pub async fn post_bulk_reads(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Json(req): Json<BulkReadRequest>,
) -> impl IntoResponse {
    use metering::QualityFlag;
    use time::format_description::well_known::Rfc3339;

    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "write-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    if req.reads.is_empty() {
        return ApiError::bad_request("reads array must not be empty").into_response();
    }
    const MAX_BATCH: usize = 50_000;
    if req.reads.len() > MAX_BATCH {
        return ApiError::bad_request(format!(
            "batch too large: {} > {MAX_BATCH}",
            req.reads.len()
        ))
        .into_response();
    }

    // Sparte determines the storage unit, so an unrecognised value is rejected
    // rather than defaulted.
    let Some(sparte_enum) = crate::domain::parse_sparte(&req.sparte) else {
        return ApiError::unprocessable(format!("unknown sparte `{}`", req.sparte))
            .with_fields(serde_json::json!({ "expected": EdmSparte::CODES }))
            .into_response();
    };
    // `quantity_kwh` is a billed quantity; under a gas volume code it would be
    // read back as m³.
    let code: Option<metering::ObisCode> = req.obis_code.as_deref().and_then(|s| s.parse().ok());
    if sparte_enum == EdmSparte::Gas
        && !crate::domain::register::admits_unit(sparte_enum, code, metering::Unit::KiloWattHour)
    {
        return ApiError::unprocessable(crate::domain::register::unit_refusal(
            sparte_enum,
            code,
            metering::Unit::KiloWattHour,
        ))
        .with_code("unit_obis_mismatch")
        .into_response();
    }
    let sparte = sparte_enum.as_str();
    let ingestion_source = match push_source(req.source.as_deref(), IngestionSource::ApiImport) {
        Ok(source) => source,
        Err(error) => return error.into_response(),
    };
    let source = ingestion_source.as_str();
    let digest = match super::session::fingerprint(&state.tenant, &malo_id, "bulk-import", &req) {
        Ok(digest) => digest,
        Err(error) => return error.into_response(),
    };
    let session_id = req.session_id.clone().unwrap_or_else(|| digest.clone());

    let session = super::session::Session {
        request_sha256: &digest,
        tenant: &state.tenant,
        session_id: &session_id,
        malo_id: &malo_id,
        source,
    };
    let arrival = match super::session::claim(state.repo.pool(), session).await {
        Ok(super::session::Claim::Pending(arrival)) => arrival,
        Ok(super::session::Claim::Committed { interval_count, .. }) => {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "session_id": session_id,
                    "stored_count": interval_count,
                    "deduplicated": true,
                })),
            )
                .into_response();
        }
        Ok(super::session::Claim::Conflict) => return super::session::conflict(),
        Err(e) => return super::session::unverifiable(&malo_id, "bulk-import", &e),
    };

    let mut batch: Vec<MeterRead> = Vec::with_capacity(req.reads.len());

    for entry in &req.reads {
        let dtm_from = match OffsetDateTime::parse(&entry.dtm_from, &Rfc3339) {
            Ok(t) => t,
            Err(e) => {
                return ApiError::bad_request(format!(
                    "invalid dtm_from {:?}: {e}",
                    entry.dtm_from
                ))
                .into_response();
            }
        };
        let dtm_to = match OffsetDateTime::parse(&entry.dtm_to, &Rfc3339) {
            Ok(t) => t,
            Err(e) => {
                return ApiError::bad_request(format!("invalid dtm_to {:?}: {e}", entry.dtm_to))
                    .into_response();
            }
        };
        let qty: rust_decimal::Decimal = match entry.quantity_kwh.parse() {
            Ok(d) => d,
            Err(e) => {
                return ApiError::bad_request(format!(
                    "invalid quantity {:?}: {e}",
                    entry.quantity_kwh
                ))
                .into_response();
            }
        };
        // An unrecognised flag is refused rather than coerced: binding it raw
        // would fail the column CHECK, and treating it as UNKNOWN would silently
        // strip the row from every billing aggregate.
        let quality = match entry.quality.as_deref() {
            None => QualityFlag::Measured,
            Some(q) => match quality_flag_from_wire(q) {
                Some(f) => f,
                None => {
                    return ApiError::unprocessable(format!(
                        "interval {}: unknown quality `{q}`; expected one of MEASURED, \
                                 ESTIMATED, SUBSTITUTED, CALCULATED, CORRECTED, PRELIMINARY, \
                                 FAULTY, UNKNOWN",
                        entry.dtm_from
                    ))
                    .into_response();
                }
            },
        };

        batch.push(MeterRead {
            malo_id: malo_id.clone(),
            melo_id: entry.melo_id.clone(),
            dtm_from,
            dtm_to,
            quantity_kwh: qty,
            quality,
            pid: 0, // no MSCONS process behind an API import
            sparte: sparte_enum,
            obis_code: req.obis_code.clone(),
            tenant: state.tenant.clone(),
            source: ingestion_source,
            push_session: Some(session_id.clone()),
            quality_warnings: None,
            sender_mp_id: req.sender_mp_id.clone(),
            allocation_version: "INITIAL".to_owned(),
            valid_from_tx: Some(OffsetDateTime::now_utc()),
            mscons_version: req.mscons_version,
            ablesung_herkunft: None,
        });
    }

    // Validation runs before the write so its findings can be stored with the
    // rows they describe. Delivery order is no finding: each register is built
    // into a series, which orders it.
    let (validated, validation) = crate::domain::ValidatedReads::validate(
        batch,
        crate::domain::IngestContext::new("BULK_IMPORT_VALIDATION", &malo_id)
            .with_capacity_kw(req.max_plant_power_kw),
    );

    let (period_from, period_to) = batch_period(validated.as_slice());
    // Graded from the borrow, recorded once the readings are stored — a verdict
    // written first would stand for a delivery that failed and never landed.
    let hampel = crate::server::score_batch(validated.as_slice());

    // One batched statement, so the count reported is the count committed.
    let stored = validated.len();
    if let Err(e) = state
        .repo
        .store_reads(validated.with_arrival(arrival))
        .await
    {
        let refused = crate::handler::ingest_refusal(e, format!("bulk import for MaLo {malo_id}"));
        let fields = if refused.code() == Some("mixed_tier_batch") {
            serde_json::json!({ "stored_count": 0, "session_id": session_id })
        } else {
            serde_json::json!({ "session_id": session_id })
        };
        return refused.with_fields(fields).into_response();
    }

    if let Some(q) = &hampel {
        q.record(state.repo.pool(), &state.tenant, &malo_id).await;
    }

    let issues_summary = serde_json::json!({
        "is_clean": validation.is_clean(),
        "billing_block_count": validation.billing_block_count,
        "issue_count": validation.issue_count,
        "rules_triggered": validation.rules,
        "rules_skipped": validation.skipped_rules,
    });

    // Persist session record

    // The V-rule verdict has to reach the operator: a bare 201 would report a
    // month of corrected readings the same way whether the file is clean or
    // carries billing-blocking intervals.
    let alert = crate::server::quality_alert::QualityAlert {
        malo_id: &malo_id,
        door: "bulk-import",
        correlation_id: &session_id,
        causation_id: &session_id,
        sparte: Some(sparte),
        period_from,
        period_to,
        validation: &validation,
        hampel: hampel.as_ref().map(|q| {
            crate::server::quality_alert::QualityEvidence::Summary(crate::server::hampel_summary(
                &q.report,
            ))
        }),
    };
    if let Err(e) = super::session::commit(
        state.repo.pool(),
        session,
        super::session::Committed {
            obis_code: req.obis_code.as_deref(),
            interval_count: i32::try_from(stored).unwrap_or(i32::MAX),
            period_from,
            period_to,
            quality_summary: Some(issues_summary.clone()),
            ..Default::default()
        },
        &[alert.event(session.tenant)],
    )
    .await
    {
        return super::session::commit_failed(session, &e);
    }

    (
        if alert.is_warning() {
            StatusCode::ACCEPTED
        } else {
            StatusCode::CREATED
        },
        Json(serde_json::json!({
            "session_id": session_id,
            "malo_id": malo_id,
            "stored_count": stored,
            "validation": issues_summary,
            "quality": hampel.as_ref().map(|q| crate::server::hampel_summary(&q.report)),
        })),
    )
        .into_response()
}
