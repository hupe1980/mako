//! HTTP handlers for `einsd`.

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use mako_service::dates::parse_iso_date;
use mako_service::error::ApiError;
use mako_service::oidc::Claims;
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;
use time::{Date, OffsetDateTime};

use crate::{
    config::EinsdConfig,
    pg::{
        AnlageUpsertRequest, AnlagenQuery, decommission_anlage, fetch_anlage, fetch_epex_price,
        list_anlagen, list_unsettled, lookup_verguetungssatz, upsert_anlage, upsert_epex_price,
        zusammenlegen,
    },
};

/// A write refused for what it was asked to store answers `422` with the
/// refusal; a database failure underneath is a `500` with an `error_id`, never
/// its text.
fn refusal(e: impl Into<anyhow::Error>) -> ApiError {
    let e = e.into();
    if e.chain()
        .any(|c| c.is::<crate::pg::VeraeusserungsformMissing>())
    {
        ApiError::unprocessable(format!("{e:#}")).with_code("veraeusserungsform_missing")
    } else if e.chain().any(|c| c.is::<sqlx::Error>()) {
        ApiError::internal(e)
    } else {
        ApiError::unprocessable(format!("{e:#}"))
    }
}

/// The 404 for a TR-ID this tenant keeps no EEG-Anlage under.
fn anlage_not_found(tr_id: &str) -> axum::response::Response {
    ApiError::not_found(format!("EEG-Anlage {tr_id} not found")).into_response()
}

// ── edmd auto-fetch helper ────────────────────────────────────────────────────

/// Sum the Einspeisung registers over the Berlin billing month. Missing or invalid readings leave the quantity unknown.
pub async fn fetch_einspeisemenge_from_edmd(
    cfg: &EinsdConfig,
    client: &reqwest::Client,
    malo_id: &str,
    year: i16,
    month: i16,
) -> Option<Decimal> {
    let (from, to) = billing_month_range(year, month)?;
    let feed = read_feed_in(cfg, client, malo_id, from, to)
        .await
        .inspect_err(|error| {
            tracing::warn!(malo_id, %error, "Cannot read metered feed-in");
        })
        .ok()?;
    if feed.intervals.is_empty() {
        return None;
    }
    match summe_einspeisung(&feed.intervals) {
        Ok(summe) => Some(summe),
        Err(iv) => {
            tracing::error!(
                malo_id, year, month, start = %iv.start, kwh = %iv.kwh,
                "Cannot sum monthly feed-in at this interval"
            );
            None
        }
    }
}

async fn read_feed_in(
    cfg: &EinsdConfig,
    client: &reqwest::Client,
    malo_id: &str,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> anyhow::Result<FeedInResponse> {
    use time::format_description::well_known::Rfc3339;
    let edmd = cfg
        .edmd(client.clone())
        .ok_or_else(|| anyhow::anyhow!("edmd_url is missing"))?;
    let request = edmd.get(&format!("/api/v1/energy/{malo_id}")).query(&[
        ("from", from.format(&Rfc3339)?),
        ("to", to.format(&Rfc3339)?),
        ("direction", "EINSPEISUNG".to_owned()),
    ]);
    edmd.json(request)
        .await?
        .ok_or_else(|| anyhow::anyhow!("No feed-in series for the period"))
}

/// Metered total and kWh at spot ≤ 2 ct/kWh, reconciled over the Berlin month.
#[must_use = "Incomplete evidence prevents settlement"]
pub(crate) async fn biogas_feed_in(
    cfg: &EinsdConfig,
    client: &reqwest::Client,
    pool: &PgPool,
    malo_id: &str,
    year: i16,
    month: i16,
) -> anyhow::Result<(Decimal, Decimal)> {
    let (from, to) =
        billing_month_range(year, month).ok_or_else(|| anyhow::anyhow!("Invalid billing month"))?;
    let feed = read_feed_in(cfg, client, malo_id, from, to).await?;
    anyhow::ensure!(
        feed.billable_pct == Some(100.0),
        "Incomplete billable feed-in"
    );
    anyhow::ensure!(feed.coverage_pct >= 100.0, "Incomplete metering coverage");
    let prices = crate::pg::fetch_spot_prices(pool, from, to).await?;
    let intervals = priced_feed_in_intervals(&feed.intervals, &prices)?;
    // The join requires an aligned, unique reading and an in-window price per slot.
    anyhow::ensure!(
        i64::try_from(intervals.len())? == (to - from).whole_minutes() / 15,
        "Incomplete quarter-hour coverage"
    );
    let low = eeg_billing::negativpreis::biogas_low_price_kwh(&intervals)?;
    let total = intervals.iter().try_fold(Decimal::ZERO, |sum, interval| {
        billing::exact::add(sum, interval.feed_in_kwh)
    })?;
    Ok((total, low))
}

/// Refuse the full month when a reading or its cumulative total cannot be represented.
fn summe_einspeisung(intervals: &[FeedInInterval]) -> Result<Decimal, &FeedInInterval> {
    let mut summe = Decimal::ZERO;
    for iv in intervals {
        let kwh = iv.kwh.parse::<Decimal>().map_err(|_| iv)?;
        summe = summe.checked_add(kwh).ok_or(iv)?;
    }
    Ok(summe)
}

#[derive(serde::Deserialize)]
struct FeedInResponse {
    coverage_pct: f64,
    /// Billable share by duration. Absent when the MaLo has no feed-in register.
    billable_pct: Option<f64>,
    intervals: Vec<FeedInInterval>,
}

#[derive(Debug, serde::Deserialize)]
struct FeedInInterval {
    start: String,
    end: Option<String>,
    kwh: String,
}

/// Half-open interval from one Berlin month boundary to the next, including clock changes.
pub fn billing_month_range(year: i16, month: i16) -> Option<(OffsetDateTime, OffsetDateTime)> {
    let start_date = Date::from_calendar_date(
        i32::from(year),
        time::Month::try_from(u8::try_from(month).ok()?).ok()?,
        1,
    )
    .ok()?;
    // First day of the following month — a half-open upper bound needs no
    // knowledge of the month's length or of a leap year.
    let end_date = if month == 12 {
        Date::from_calendar_date(i32::from(year) + 1, time::Month::January, 1).ok()?
    } else {
        Date::from_calendar_date(
            i32::from(year),
            time::Month::try_from(u8::try_from(month).ok()? + 1).ok()?,
            1,
        )
        .ok()?
    };
    Some((
        mako_fristen::berlin_midnight(start_date),
        mako_fristen::berlin_midnight(end_date),
    ))
}

/// Classify metered feed-in against day-ahead prices for § 51.
/// Missing evidence yields [`Negativpreis::Unbekannt`]. A measured month with no qualifying intervals yields zero.
pub async fn derive_negativpreis_from_edmd(
    cfg: &EinsdConfig,
    client: &reqwest::Client,
    pool: &PgPool,
    malo_id: &str,
    regime: eeg_billing::NegativpreisRegime,
    year: i16,
    month: i16,
) -> Negativpreis {
    let Some((range_from, range_to)) = billing_month_range(year, month) else {
        return Negativpreis::Unbekannt;
    };
    let feed = match read_feed_in(cfg, client, malo_id, range_from, range_to).await {
        Ok(feed) => feed,
        Err(error) => {
            tracing::warn!(malo_id, %error, "Cannot read feed-in for § 51");
            return Negativpreis::Unbekannt;
        }
    };

    // § 40a Abs. 2 EnWG requires estimates to be identified. Only billable readings enter the overlay.
    let billable_pct = feed.billable_pct.unwrap_or(0.0);
    if feed.coverage_pct < 95.0 || billable_pct < 100.0 {
        tracing::warn!(
            malo_id,
            coverage = feed.coverage_pct,
            billable = billable_pct,
            "§51 auto-derivation skipped — metering coverage/quality below threshold; \
             supply kwh_during_negative_epex manually or backfill substitute values"
        );
        return Negativpreis::Unbekannt;
    }

    let Some(padding) = adjacent_price_window(regime, range_from) else {
        return Negativpreis::Unbekannt;
    };
    let spot =
        match crate::pg::fetch_spot_prices(pool, range_from - padding, range_to + padding).await {
            Ok(spot) => spot,
            Err(e) => {
                tracing::warn!(
                    malo_id, year, month, error = %e,
                    "§51 auto-derivation skipped — the EPEX spot store could not be read"
                );
                return Negativpreis::Unbekannt;
            }
        };
    if spot.is_empty() {
        // Without prices no quarter-hour can be negative, so the plant is paid
        // in full for a month §51 may well have excluded. That is an operator
        // problem (import the day-ahead curve), not a quiet skip.
        tracing::warn!(
            malo_id,
            year,
            month,
            "§51 auto-derivation skipped — the EPEX spot store has no coverage for the \
             period; import the day-ahead prices or supply kwh_during_negative_epex"
        );
        return Negativpreis::Unbekannt;
    }
    match monthly_price_overlay(&feed.intervals, spot, regime, range_from, range_to) {
        Ok(r) => Negativpreis::Ermittelt {
            kwh: r.kwh_during_negative,
            quarter_hours: r.negative_quarter_hours,
        },
        Err(error) => {
            tracing::warn!(malo_id, year, month, %error, "Cannot classify EEG spot prices");
            Negativpreis::Unbekannt
        }
    }
}

/// A run includes at least one billed hour. At New Year the preceding hour may have a higher minimum.
fn adjacent_price_window(
    regime: eeg_billing::NegativpreisRegime,
    from: OffsetDateTime,
) -> Option<time::Duration> {
    let day = mako_fristen::berlin_date(from - time::Duration::HOUR)
        .try_into()
        .ok()?;
    let quarters = regime
        .minimum_run_quarters(day)
        .ok()?
        .unwrap_or(0)
        .saturating_sub(4);
    Some(time::Duration::minutes(15 * i64::try_from(quarters).ok()?))
}

fn monthly_price_overlay(
    feed: &[FeedInInterval],
    spot: Vec<(OffsetDateTime, Decimal)>,
    regime: eeg_billing::NegativpreisRegime,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> anyhow::Result<eeg_billing::NegativpreisResult> {
    use eeg_billing::negativpreis::Price;
    let (billed, adjacent): (Vec<_>, Vec<_>) = spot
        .into_iter()
        .partition(|(at, _)| (from..to).contains(at));
    let mut intervals = priced_feed_in_intervals(feed, &billed)?;
    intervals.sort_unstable_by_key(|iv| iv.start);
    if !matches!(
        regime,
        eeg_billing::NegativpreisRegime::Keine | eeg_billing::NegativpreisRegime::Solarspitzen
    ) {
        anyhow::ensure!(
            intervals.first().map(|iv| iv.start.unix_seconds()) == Some(from.unix_timestamp())
                && intervals.last().map(|iv| iv.start.next().unix_seconds())
                    == Some(to.unix_timestamp()),
            "Incomplete feed-in at the billing month boundary"
        );
    }

    let mut prices = std::collections::HashMap::with_capacity(adjacent.len());
    for (at, price) in adjacent {
        prices
            .entry(at)
            .and_modify(|value| *value = None)
            .or_insert(Some(Price::ct_per_kwh(price)));
    }
    Ok(eeg_billing::derive_negativpreis_with_context(
        &intervals,
        regime,
        |at| prices.get(&OffsetDateTime::from(at)).copied().flatten(),
    )?)
}

/// Join billable feed-in to one spot price per delivery instant.
fn priced_feed_in_intervals(
    intervals: &[FeedInInterval],
    spot: &[(OffsetDateTime, Decimal)],
) -> anyhow::Result<Vec<eeg_billing::NegativpreisInterval>> {
    use eeg_billing::negativpreis::Price;
    use std::collections::HashMap;
    use time::format_description::well_known::Rfc3339;

    anyhow::ensure!(!intervals.is_empty(), "No feed-in intervals");
    let mut prices = HashMap::with_capacity(spot.len());
    for &(start, price) in spot {
        anyhow::ensure!(
            prices
                .insert(start, Some(Price::ct_per_kwh(price)))
                .is_none(),
            "Overlapping spot prices at {start}"
        );
    }

    intervals
        .iter()
        .map(|iv| {
            let start = OffsetDateTime::parse(&iv.start, &Rfc3339)
                .map_err(|e| anyhow::anyhow!("Invalid feed-in start {}: {e}", iv.start))?;
            let quarter = eeg_billing::negativpreis::QuarterHour::try_from(start)
                .map_err(|e| anyhow::anyhow!("Invalid feed-in quarter at {start}: {e}"))?;
            let end = iv
                .end
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Missing feed-in interval end at {start}"))?;
            let end = OffsetDateTime::parse(end, &Rfc3339)
                .map_err(|e| anyhow::anyhow!("Invalid feed-in interval end at {start}: {e}"))?;
            anyhow::ensure!(
                end == OffsetDateTime::from(quarter.next()),
                "Feed-in interval at {start} must span one quarter-hour"
            );
            let feed_in_kwh = iv
                .kwh
                .parse::<Decimal>()
                .map_err(|e| anyhow::anyhow!("Invalid feed-in kWh at {start}: {e}"))?;
            let spot_price = prices
                .get_mut(&start)
                .ok_or_else(|| anyhow::anyhow!("Missing spot price at {start}"))?
                .take()
                .ok_or_else(|| anyhow::anyhow!("Duplicate feed-in at {start}"))?;
            Ok(eeg_billing::NegativpreisInterval {
                start: quarter,
                feed_in_kwh,
                spot_price,
            })
        })
        .collect()
}

/// What the §51 auto-derivation could establish for a billing period.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Negativpreis {
    /// The overlay ran. Zero values mean the month genuinely had no qualifying
    /// negative quarter-hour, not that nothing was known.
    Ermittelt {
        /// Feed-in kWh in qualifying negative-price intervals (§51).
        kwh: Decimal,
        /// Count of those quarter-hours (§51a).
        quarter_hours: u64,
    },
    /// Nothing could be established — no edmd, no prices, or metering below the
    /// § 40a Abs. 2 EnWG billability threshold. The settlement is left
    /// unreduced and the receipt records no §51 figures, rather than carrying
    /// an estimate nothing on the document discloses (Satz 3).
    Unbekannt,
}

impl Negativpreis {
    /// Split into the two override fields, `(None, None)` when unknown.
    #[must_use]
    pub fn into_overrides(self) -> (Option<Decimal>, Option<u64>) {
        match self {
            Self::Ermittelt { kwh, quarter_hours } => (Some(kwh), Some(quarter_hours)),
            Self::Unbekannt => (None, None),
        }
    }
}

// The Einspeisemenge is read over an instant range from `billing_month_range`,
// which takes the month in German local time through the `time` crate's own
// calendar. Nothing here hand-rolls `days_in_month`: that answers 28 for a
// month number outside 1..=12 instead of refusing it.

// ── CloudEvent emission ───────────────────────────────────────────────────────

/// Enqueue a decided period's whole credit so accountingd can settle the difference in receipt order.
///
/// # Errors
/// A decided period without an amount, serialization failure or an outbox write failure.
pub async fn enqueue_settlement_ce(
    tx: &mut sqlx::PgConnection,
    cfg: &EinsdConfig,
    anlage: &crate::pg::AnlageRow,
    einspeiser: &crate::pg_einspeiser::Einspeiser,
    result: &crate::pg::SettleResult,
    year: i16,
    month: i16,
) -> anyhow::Result<()> {
    if result.payout_hold_reason.is_some()
        || !crate::pg::SETTLED_STATUSES.contains(&result.status.as_str())
    {
        return Ok(());
    }
    let settlement_eur = result.settlement_eur.ok_or_else(|| anyhow::anyhow!(
        "Anlage {}: receipt {} is {} but states no settlement_eur — a decided period without an amount cannot be announced",
        result.tr_id, result.id, result.status
    ))?;
    crate::rated_charges::record(tx, &cfg.tenant, anlage, einspeiser, result, settlement_eur)
        .await?;
    if cfg.erp_webhook_url.is_none() {
        return Ok(());
    }
    let payload = crate::events::FeedInSettlement {
        receipt_id: result.id,
        ketten_folge: result.ketten_folge,
        korrektur_von: result.korrektur_von,
        tr_id: &result.tr_id,
        malo_id: &anlage.malo_id,
        billing_year: year,
        billing_month: month,
        settlement_model: &result.settlement_model,
        einspeisemenge_kwh: result.einspeisemenge_kwh,
        settlement_eur,
        status: &result.status,
        gutschrift_nummer: result.gutschrift_nummer.as_deref(),
        gutschrift_steuer_eur: result.gutschrift_steuer_eur,
        gutschrift_brutto_eur: result.gutschrift_brutto_eur,
        bank_iban: einspeiser.bank_iban.as_deref(),
        bank_bic: einspeiser.bank_bic.as_deref(),
        zahlungsempfaenger: einspeiser.zahlungsempfaenger.as_deref(),
        zahlungsempfaenger_anschrift: einspeiser.zahlungsempfaenger_anschrift.as_ref(),
        pflichtzahlung_kumuliert_eur: result.pflichtzahlung_kumuliert_eur,
        sect52: result.sect52,
    };
    let source = mako_service::source("einsd", &cfg.tenant);
    let ce = if crate::models::ist_marktpraemie(&result.settlement_model) {
        mako_service::CloudEvent::typed(
            source,
            &result.tr_id,
            &crate::events::MarketPremium(payload),
        )?
    } else {
        mako_service::CloudEvent::typed(
            source,
            &result.tr_id,
            &crate::events::FeedInTariff(payload),
        )?
    };
    mako_service::outbox::enqueue(tx, &ce).await?;
    Ok(())
}

/// Enqueue `de.mako.eeg.anlage.foerderung-auslaufend` for a plant about to expire,
/// on the caller's transaction — the one that records the alert as sent, so
/// the mark and the event commit together.
///
/// # Errors
///
/// Returns `sqlx::Error` when the enqueue fails.
pub async fn enqueue_foerderung_alert_ce(
    conn: &mut sqlx::PgConnection,
    cfg: &EinsdConfig,
    tr_id: &str,
    malo_id: &str,
    foerderendedatum: time::Date,
    days_remaining: i64,
) -> Result<(), sqlx::Error> {
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("einsd", &cfg.tenant),
        tr_id,
        &crate::events::SupportExpiring {
            tr_id: tr_id.to_string(),
            malo_id: malo_id.to_string(),
            foerderendedatum: foerderendedatum.to_string(),
            days_remaining,
        },
    )
    .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    mako_service::outbox::enqueue(conn, &ce).await
}

/// Enqueue `de.mako.eeg.settlement.batch-due` when a monthly settlement batch is due.
///
/// The auto-settle worker enqueues this at the start of its monthly run so the
/// `einsd-batch-agent` in `agentd` can run its §52 sweep / review over the same
/// batch. Nothing re-derives the signal once the run has started, so it rides
/// the outbox rather than a single POST.
///
/// # Errors
///
/// Returns `sqlx::Error` when the enqueue fails.
pub async fn enqueue_batch_due_ce(
    pool: &PgPool,
    cfg: &EinsdConfig,
    billing_year: i16,
    billing_month: i16,
    unsettled_count: usize,
) -> Result<(), sqlx::Error> {
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("einsd", &cfg.tenant),
        format!("{billing_year:04}-{billing_month:02}"),
        &crate::events::BatchDue {
            billing_year,
            billing_month,
            unsettled_plants: unsettled_count,
        },
    )
    .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    let mut tx = pool.begin().await?;
    mako_service::outbox::enqueue(&mut tx, &ce).await?;
    tx.commit().await
}

// ── EEG Anlage CRUD ───────────────────────────────────────────────────────────

/// `POST /api/v1/anlagen`  — Register or replace a plant.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen",
    tag = "anlagen",
    request_body(content = serde_json::Value, description = "`AnlageUpsertRequest`: the plant to register or replace, with an optional qualified `feed_in_contract`"),
    responses(
        (status = 201, description = "Registered"),
        (status = 403, description = "Cedar `write-anlage` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_anlage(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Json(req): Json<AnlageUpsertRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    match upsert_anlage(
        &pool,
        &cfg.tenant,
        cfg.policy.sect21c_ohne_zuordnung.get(),
        req,
    )
    .await
    {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `PUT /api/v1/anlagen/{tr_id}`  — Update an existing plant.
#[utoipa::path(
    put,
    path = "/api/v1/anlagen/{tr_id}",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body(content = serde_json::Value, description = "`AnlageUpsertRequest`: the plant’s replacement state, including its optional `feed_in_contract`; the path supplies `tr_id`"),
    responses(
        (status = 204, description = "Updated"),
        (status = 403, description = "Cedar `write-anlage` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_anlage(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(mut req): Json<AnlageUpsertRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    req.tr_id = tr_id;
    match upsert_anlage(
        &pool,
        &cfg.tenant,
        cfg.policy.sect21c_ohne_zuordnung.get(),
        req,
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/anlagen/by-malo/{malo_id}/veraeusserungsform`
///
/// The three facts `processd` needs about a Marktlokation and the UTILMD cannot
/// carry — it picks the `E_0622` Vorlauffrist and answers `E_0623` Prüfschritt
/// 540 from them:
///
/// - `veraeusserungsform` — the `SG10 CCI+Z22` DE 7037 code.
/// - `ausfallverguetung` — `Z90` is shared by the uneingeschränkte
///   Einspeisevergütung (§ 21 Abs. 1 Satz 1 Nr. 1) and the Ausfallvergütung
///   (Nr. 3), whose Fristen differ by a month versus fünf Werktage. Only the
///   register separates them.
/// - `direktvermarktungspflichtig` — `E_0623` Prüfschritt 540, over every aktive
///   Anlage. `null` where the answer rests on an EEG version mako's regulatory
///   corpus does not carry, which is not the same as `false`.
///
/// `404` means the Marktlokation is not in this NB's EEG-/KWKG-Register — which
/// is not the same as „Nicht-EEG-Marktlokation", so `processd` escalates rather
/// than assuming.
#[utoipa::path(
    get,
    path = "/api/v1/anlagen/by-malo/{malo_id}/veraeusserungsform",
    tag = "anlagen",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
    ),
    responses(
        (status = 200, description = "The Veräußerungsform, the Ausfallvergütung flag and the Direktvermarktungspflicht", body = serde_json::Value),
        (status = 403, description = "Cedar `read-anlage` refused", body = ApiError),
        (status = 404, description = "The Marktlokation is not in this register, or its settlement model is no Veräußerungsform (`NO_VERAEUSSERUNGSFORM`)", body = ApiError),
    )
)]
pub async fn get_veraeusserungsform_by_malo(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(malo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // Every plant on the Marktlokation, newest first: the first row answers the
    // Veräußerungsform, all aktive rows together answer Prüfschritt 540.
    let rows = sqlx::query(
        r"SELECT tr_id, settlement_model, status, leistung_kwp, inbetriebnahme
          FROM eeg_anlagen
          WHERE malo_id = $1 AND tenant = $2
          ORDER BY inbetriebnahme DESC",
    )
    .bind(&malo_id)
    .bind(&cfg.tenant)
    .fetch_all(&pool)
    .await;

    match rows {
        Ok(rows) if !rows.is_empty() => {
            use sqlx::Row as _;
            let r = &rows[0];
            let tr_id: String = r.get("tr_id");
            let model: String = r.get("settlement_model");
            let anlagen: Vec<(bool, Decimal, Date)> = rows
                .iter()
                .map(|row| {
                    (
                        row.get::<String, _>("status") == "aktiv",
                        row.get("leistung_kwp"),
                        row.get("inbetriebnahme"),
                    )
                })
                .collect();
            let pflicht = direktvermarktungspflicht_der_malo(&anlagen);
            match veraeusserungsform_of(&model) {
                Some(form) => Json(serde_json::json!({
                    "malo_id":            malo_id,
                    "tr_id":              tr_id,
                    "settlement_model":   model,
                    "veraeusserungsform": form,
                    "ausfallverguetung":  model == "AUSFALLVERGUETUNG",
                    "direktvermarktungspflichtig": pflicht,
                }))
                .into_response(),
                // Mieterstrom, GGV, Eigenverbrauch, Post-EEG and the
                // Flexibilitäts-models are settlement models, not
                // Veräußerungsformen — `CCI+Z22` has no code for them.
                None => ApiError::not_found(format!(
                    "settlement_model {model:?} is not a Veräußerungsform in the CCI+Z22 sense"
                ))
                .with_code("NO_VERAEUSSERUNGSFORM")
                .with_fields(serde_json::json!({ "settlement_model": model }))
                .into_response(),
            }
        }
        Ok(_) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `E_0623` Prüfschritt 540 over every aktive Anlage of one Marktlokation.
///
/// Each entry is `(status == 'aktiv', leistung_kwp, inbetriebnahme)`.
/// `Some(true)` as soon as one plant exceeds the § 21 Abs. 1 Satz 1 Nr. 1
/// threshold, `None` when none does but one is governed by an EEG version
/// outside mako's corpus, `Some(false)` only when every plant answered — a
/// Marktlokation with no aktive Anlage included.
///
/// Read off **capacity**, not off the Veräußerungsform currently assigned: the
/// tree asks who is *pflichtig*, not who has chosen. § 24 Zusammenfassung is
/// already applied at rest, so the stored `leistung_kwp` is the figure § 21
/// Abs. 1 asks about.
fn direktvermarktungspflicht_der_malo(anlagen: &[(bool, Decimal, Date)]) -> Option<bool> {
    let mut unanswered = false;
    for &(aktiv, leistung, ibn) in anlagen {
        if !aktiv {
            continue;
        }
        match eeg_billing::direktverm::direktvermarktungspflicht(leistung, ibn) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => unanswered = true,
        }
    }
    (!unanswered).then_some(false)
}

/// Map a settlement model onto its UTILMD `SG10 CCI+Z22` DE 7037 code.
///
/// `AUSSCHREIBUNG` is the wettbewerblich ermittelte Marktprämie (§ 22 EEG 2023)
/// — still a Marktprämie on the wire; the auction only sets the anzulegender
/// Wert. `Z90` is deliberately shared by `VERGUETUNG`, `AUSFALLVERGUETUNG` and
/// `UNENTGELTLICHE_ABNAHME`, the three Varianten of the Einspeisevergütung:
/// the MIG has one code for all three, which is why the caller also gets the flag.
#[must_use]
pub fn veraeusserungsform_of(settlement_model: &str) -> Option<&'static str> {
    match settlement_model {
        "VERGUETUNG" | "AUSFALLVERGUETUNG" | "UNENTGELTLICHE_ABNAHME" => Some("Z90"),
        "DIREKTVERMARKTUNG" | "AUSSCHREIBUNG" => Some("Z91"),
        "SONSTIGE_DIREKTVERMARKTUNG" => Some("Z92"),
        "KWKG_ZUSCHLAG" => Some("Z94"),
        _ => None,
    }
}

/// `GET /api/v1/anlagen`  — List plants with optional filters.
#[utoipa::path(
    get,
    path = "/api/v1/anlagen",
    tag = "anlagen",
    params(
        ("malo_id" = Option<String>, Query, description = "Only plants on this Marktlokation"),
        ("erzeugungsart" = Option<String>, Query, description = "Only plants of this Erzeugungsart"),
        ("settlement_model" = Option<String>, Query, description = "Only plants settled under this model"),
        ("status" = Option<String>, Query, description = "Only plants in this status"),
        ("limit" = Option<i64>, Query, description = "At most this many plants"),
    ),
    extensions(("x-mcp" = json!({"tool":"list_plants","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The plants", body = Vec<crate::pg::AnlageRow>),
        (status = 403, description = "Cedar `read-anlage` refused", body = ApiError),
    )
)]
pub async fn get_anlagen(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Query(q): Query<AnlagenQuery>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    match list_anlagen(&pool, &cfg.tenant, &q).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `DELETE /api/v1/anlagen/{tr_id}`  — Decommission (set status = 'abgemeldet').
#[utoipa::path(
    delete,
    path = "/api/v1/anlagen/{tr_id}",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    responses(
        (status = 204, description = "Decommissioned (status `abgemeldet`)"),
        (status = 403, description = "Cedar `write-anlage` refused", body = ApiError),
        (status = 404, description = "No active plant under that TR-ID", body = ApiError),
    )
)]
pub async fn delete_anlage(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    match decommission_anlage(&pool, &cfg.tenant, &tr_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => {
            ApiError::not_found(format!("active EEG-Anlage {tr_id} not found")).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Settlement ────────────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/settle/{year}/{month}`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SettleTriggerRequest {
    /// Einspeisemenge kWh for the billing month.
    /// When absent, `einsd` will return `status = "no_data"`.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub einspeisemenge_kwh: Option<Decimal>,
    /// Override EPEX monthly average ct/kWh (only for DIREKTVERMARKTUNG on the
    /// Monatsmarktwert).  When absent, the value stored in `epex_monthly_prices`
    /// is used automatically.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub epex_avg_ct_kwh: Option<Decimal>,
    /// §13a EnWG (Redispatch 2.0) — kWh curtailed by the NB this billing month.
    ///
    /// The NB must compensate the operator at the AW rate for these kWh
    /// (§19 Abs. 2 EEG 2023: §51 Negativpreisregel does NOT apply to EInsMan kWh).
    /// Pass the total curtailed kWh from MSCONS IFTSTA messages in this period.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub einspeisemanagement_kwh: Option<Decimal>,
    /// §51 EEG 2023 — kWh fed in during negative-spot-price intervals.
    ///
    /// The anzulegender Wert for these kWh is reduced to null (Negativpreisregel),
    /// version- and threshold-aware in the engine (EEG 2017 ≥6 h / EEG 2021 ≥4 h /
    /// EEG 2023 any interval; kW-exemptions applied). Pass the feed-in quantity
    /// that fell in negative-price intervals for the billing month; omit (or the
    /// §51 exemption applies) to leave the settlement unreduced. Consistent with
    /// `negative_price_quarter_hours` (§51a), which extends the Förderzeitraum for
    /// the same intervals.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub kwh_during_negative_epex: Option<Decimal>,
    /// §51a EEG 2023 — quarter-hours during which the EPEX price was negative
    /// AND the plant's §51 threshold was met.
    ///
    /// Used to compute the §51a Verlängerungsanspruch. Non-solar plants extend by
    /// whole calendar days (96 QH/day, rounded up once over the total); solar
    /// plants convert at factor 0,5 into Volllastviertelstunden and draw them
    /// down against the §51a Abs. 2 monthly table (73 in December, 508 in June).
    /// Pass the raw qualifying quarter-hour count for the billing month.
    #[serde(default)]
    pub negative_price_quarter_hours: Option<u64>,
}

/// `POST /api/v1/anlagen/{tr_id}/settle/{year}/{month}`
///
/// Trigger monthly EEG settlement for one plant.  Idempotent — re-running
/// overwrites the previous result for the same (tr_id, year, month).
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/settle/{year}/{month}",
    tag = "settlements",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    request_body = SettleTriggerRequest,
    extensions(("x-mcp" = json!({"tool":"trigger_settle","level":"act-with-approval"}))),
    responses(
        (status = 200, description = "The settlement result", body = serde_json::Value),
        (status = 403, description = "Cedar `run-settlement` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_settle(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(http_client): Extension<Arc<reqwest::Client>>,
    Path((tr_id, year, month)): Path<(String, i16, i16)>,
    Json(req): Json<SettleTriggerRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "run-settlement", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    match crate::settle::settle_by_tr_id(
        &pool,
        &cfg,
        &http_client,
        &tr_id,
        year,
        month,
        crate::settle::SettleRequest {
            einspeisemenge_kwh: req.einspeisemenge_kwh,
            epex_avg_ct_kwh: req.epex_avg_ct_kwh,
            einspeisemanagement_kwh: req.einspeisemanagement_kwh,
            kwh_during_negative_epex: req.kwh_during_negative_epex,
            negative_price_quarter_hours: req.negative_price_quarter_hours,
            correction: None,
        },
    )
    .await
    {
        Ok(Some(result)) => (StatusCode::OK, Json(result)).into_response(),
        Ok(None) => anlage_not_found(&tr_id),
        Err(e) => crate::settle::settle_error(e).into_response(),
    }
}

// ── EPEX monthly prices ───────────────────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EpexPriceBody {
    #[schema(value_type = String, format = "decimal")]
    pub avg_ct_kwh: Decimal,
    pub source: Option<String>,
}

// ── Anlage 1 Marktwert prices ──────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MarktwertBody {
    #[schema(value_type = String, format = "decimal")]
    pub avg_ct_kwh: Decimal,
    /// Required for a Monatsmarktwert (Anlage 1 Nr. 3); refused for a
    /// Jahresmarktwert (Nr. 4), which is one figure per year.
    pub billing_month: Option<i16>,
    /// An ÜNB running estimate rather than the published binding figure. Only a
    /// Jahresmarktwert can be one.
    #[serde(default)]
    pub vorlaeufig: bool,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MarktwertQuery {
    /// The month, for a Monatsmarktwert. Omitted for a Jahresmarktwert.
    pub billing_month: Option<i16>,
}

/// `PUT /api/v1/marktwert/{year}/{art}/{erzeugungsart}`
///
/// Import or update the energieträgerspezifische Marktwert the ÜNB publish at
/// netztransparenz.de. `art` is `monat` or `jahr` — Anlage 1 Nr. 3 and Nr. 4 are
/// **two different series**, and which one a plant settles on follows its
/// Inbetriebnahme/Zuschlag date (Nr. 2), never the operator's choice.
///
/// `erzeugungsart` is `SOLAR`, `WIND_ONSHORE` or `WIND_OFFSHORE` for the
/// Anlage 1 Nr. 3.3 / 4.3 values, a Nr. 3.2 technology (`BIOMASSE`, …), or
/// `DEFAULT` for the spot mean, which only Nr. 3.2 Energieträger read. A solar
/// Bauform is refused (`crate::pg::marktwert_schluessel_pruefen`).
///
/// A **Monatsmarktwert** needs `billing_month` and is final when published. A
/// **Jahresmarktwert** takes no month and may be `vorlaeufig` — the ÜNB publish
/// a running estimate during the year and the binding figure after it. Every
/// month settled on a provisional figure is listed by
/// `GET /api/v1/marktwert/{year}/nachbewertung`.
#[utoipa::path(
    put,
    path = "/api/v1/marktwert/{year}/{art}/{erzeugungsart}",
    tag = "marktdaten",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("art" = String, Path, description = "`monat` (Anlage 1 Nr. 3) or `jahr` (Nr. 4)"),
        ("erzeugungsart" = String, Path, description = "`SOLAR`, `WIND_ONSHORE`, `WIND_OFFSHORE`, a Nr. 3.2 technology, or `DEFAULT`"),
    ),
    request_body = MarktwertBody,
    extensions(("x-mcp" = json!({"tool":"import_marktwert","level":"act-with-approval"}))),
    responses(
        (status = 204, description = "Stored"),
        (status = 400, description = "An unknown `art`, or a month that does not fit the series", body = ApiError),
        (status = 403, description = "Cedar `write-marktdaten` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_marktwert(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path((year, art, erzeugungsart)): Path<(i16, String, String)>,
    Json(body): Json<MarktwertBody>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let Some(serie) = marktwertserie_aus_pfad(&art) else {
        return ApiError::bad_request("art must be `monat` (Anlage 1 Nr. 3) or `jahr` (Nr. 4)")
            .into_response();
    };
    match (serie, body.billing_month) {
        (eeg_billing::Marktwertserie::Monatsmarktwert, Some(m)) if (1..=12).contains(&m) => {}
        (eeg_billing::Marktwertserie::Monatsmarktwert, _) => {
            return ApiError::bad_request("a Monatsmarktwert needs a billing_month of 1–12")
                .into_response();
        }
        (eeg_billing::Marktwertserie::Jahresmarktwert, None) => {}
        (eeg_billing::Marktwertserie::Jahresmarktwert, Some(_)) => {
            return ApiError::bad_request(
                "a Jahresmarktwert has no month — Anlage 1 Nr. 4 is one figure per year",
            )
            .into_response();
        }
    }
    let source = body.source.as_deref().unwrap_or("manual");
    match crate::pg::upsert_marktwert(
        &pool,
        crate::pg::MarktwertImport {
            year,
            serie,
            month: body.billing_month,
            erzeugungsart: &erzeugungsart,
            avg_ct_kwh: body.avg_ct_kwh,
            vorlaeufig: body.vorlaeufig,
            source,
        },
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/marktwert/{year}/{art}/{erzeugungsart}` (`?billing_month=`)
#[utoipa::path(
    get,
    path = "/api/v1/marktwert/{year}/{art}/{erzeugungsart}",
    tag = "marktdaten",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("art" = String, Path, description = "`monat` (Anlage 1 Nr. 3) or `jahr` (Nr. 4)"),
        ("erzeugungsart" = String, Path, description = "`SOLAR`, `WIND_ONSHORE`, `WIND_OFFSHORE`, a Nr. 3.2 technology, or `DEFAULT`"),
        MarktwertQuery,
    ),
    extensions(("x-mcp" = json!({"tool":"get_marktwert","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The Marktwert", body = serde_json::Value),
        (status = 400, description = "An unknown `art`", body = ApiError),
        (status = 403, description = "Cedar `read-marktdaten` refused", body = ApiError),
        (status = 404, description = "None recorded", body = ApiError),
    )
)]
pub async fn get_marktwert(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path((year, art, erzeugungsart)): Path<(i16, String, String)>,
    Query(q): Query<MarktwertQuery>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let Some(serie) = marktwertserie_aus_pfad(&art) else {
        return ApiError::bad_request("art must be `monat` or `jahr`").into_response();
    };
    match crate::pg::fetch_marktwert_single(&pool, year, serie, q.billing_month, &erzeugungsart)
        .await
    {
        Ok(Some((avg_ct_kwh, vorlaeufig))) => Json(serde_json::json!({
            "billing_year": year,
            "art": serie.as_db_str(),
            "billing_month": q.billing_month,
            "erzeugungsart": erzeugungsart,
            "avg_ct_kwh": avg_ct_kwh,
            "vorlaeufig": vorlaeufig,
        }))
        .into_response(),
        Ok(None) => ApiError::not_found(format!(
            "no Marktwert {art} {year} recorded for {erzeugungsart}"
        ))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/marktwert/{year}/nachbewertung`
///
/// Every month of `year` settled on a **provisional** Jahresmarktwert, so the
/// operator can recompute them once the ÜNB publish the binding figure. The
/// recomputation is per plant:
/// `POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction`. It
/// writes the correction *beside* the original receipt, which stays live and
/// unchanged — a § 147 AO Buchungsbeleg is amended, not overwritten.
#[utoipa::path(
    get,
    path = "/api/v1/marktwert/{year}/nachbewertung",
    tag = "marktdaten",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
    ),
    responses(
        (status = 200, description = "Every month of the year settled on a provisional Jahresmarktwert", body = serde_json::Value),
        (status = 403, description = "Cedar `read-marktdaten` refused", body = ApiError),
    )
)]
pub async fn get_marktwert_nachbewertung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path(year): Path<i16>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::list_marktwert_nachbewertung(&pool, &cfg.tenant, year).await {
        Ok(rows) => Json(serde_json::json!({
            "billing_year": year,
            "offen": rows.len(),
            "perioden": rows,
            "hinweis": "Anlage 1 Nr. 2 Satz 2 EEG 2023 — these were settled on a provisional \
                        Jahresmarktwert. Recompute each with POST \
                        /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction once the \
                        binding figure is published.",
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `monat` / `jahr` on the wire → the Anlage 1 series.
fn marktwertserie_aus_pfad(art: &str) -> Option<eeg_billing::Marktwertserie> {
    match art {
        "monat" => Some(eeg_billing::Marktwertserie::Monatsmarktwert),
        "jahr" => Some(eeg_billing::Marktwertserie::Jahresmarktwert),
        _ => None,
    }
}

/// `PUT /api/v1/epex-monthly/{year}/{month}`
#[utoipa::path(
    put,
    path = "/api/v1/epex-monthly/{year}/{month}",
    tag = "marktdaten",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    request_body = EpexPriceBody,
    extensions(("x-mcp" = json!({"tool":"import_epex_monthly_price","level":"act-with-approval"}))),
    responses(
        (status = 204, description = "Stored"),
        (status = 403, description = "Cedar `write-marktdaten` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_epex_price(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path((year, month)): Path<(i16, i16)>,
    Json(body): Json<EpexPriceBody>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let source = body.source.as_deref().unwrap_or("manual");
    match upsert_epex_price(&pool, year, month, body.avg_ct_kwh, source).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// One EPEX spot interval in the bulk-load request body.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpotPriceEntry {
    /// Interval start, RFC 3339 (UTC).
    pub delivery_start: String,
    /// 15 or 60. Defaults to 15.
    #[serde(default = "default_spot_resolution")]
    pub resolution_min: i16,
    /// Price ct/kWh (may be negative).
    #[schema(value_type = String, format = "decimal")]
    pub price_ct_kwh: Decimal,
}

fn default_spot_resolution() -> i16 {
    15
}

/// `PUT /api/v1/epex-spot` — bulk-load EPEX day-ahead spot prices (§51 input).
///
/// Body: `{ "source": "epex-day-ahead", "prices": [ {delivery_start, resolution_min, price_ct_kwh}, … ] }`.
/// einsd overlays a plant's ¼h feed-in against these to derive the §51
/// Negativpreisregel reduction.
#[utoipa::path(
    put,
    path = "/api/v1/epex-spot",
    tag = "marktdaten",
    request_body = SpotPriceLoadBody,
    responses(
        (status = 200, description = "The number of intervals stored", body = serde_json::Value),
        (status = 403, description = "Cedar `write-marktdaten` refused", body = ApiError),
        (status = 422, description = "A `delivery_start` that is not RFC 3339, or a refusal", body = ApiError),
    )
)]
pub async fn put_epex_spot(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Json(body): Json<SpotPriceLoadBody>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mut prices = Vec::with_capacity(body.prices.len());
    for e in &body.prices {
        let Ok(start) = time::OffsetDateTime::parse(
            &e.delivery_start,
            &time::format_description::well_known::Rfc3339,
        ) else {
            return ApiError::unprocessable(format!(
                "invalid delivery_start (RFC 3339): {}",
                e.delivery_start
            ))
            .into_response();
        };
        prices.push(crate::pg::SpotPrice {
            delivery_start: start,
            resolution_min: e.resolution_min,
            price_ct_kwh: e.price_ct_kwh,
        });
    }
    let source = body.source.as_deref().unwrap_or("manual");
    match crate::pg::upsert_spot_prices(&pool, &prices, source).await {
        Ok(n) => (StatusCode::OK, Json(serde_json::json!({ "upserted": n }))).into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// Bulk spot-price load request body.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpotPriceLoadBody {
    #[serde(default)]
    pub source: Option<String>,
    pub prices: Vec<SpotPriceEntry>,
}

/// `GET /api/v1/epex-monthly/{year}/{month}`
#[utoipa::path(
    get,
    path = "/api/v1/epex-monthly/{year}/{month}",
    tag = "marktdaten",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    extensions(("x-mcp" = json!({"tool":"get_epex_monthly_price","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The EPEX monthly average", body = serde_json::Value),
        (status = 403, description = "Cedar `read-marktdaten` refused", body = ApiError),
        (status = 404, description = "None recorded for the month", body = ApiError),
    )
)]
pub async fn get_epex_price(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path((year, month)): Path<(i16, i16)>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    match fetch_epex_price(&pool, year, month).await {
        Ok(Some(p)) => Json(serde_json::json!({
            "billing_year": year,
            "billing_month": month,
            "avg_ct_kwh": p,
        }))
        .into_response(),
        Ok(None) => ApiError::not_found(format!(
            "no EPEX monthly average recorded for {year}-{month:02}"
        ))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Repowering (§3 Nr. 30 i.V.m. §25 EEG 2023) ───────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/repowering`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoweringRequest {
    /// ISO 8601 date when the new components were commissioned.
    /// The Förderendedatum is reset to `repowering_datum + 20 years`.
    pub repowering_datum: String,
    /// New installed capacity in kWp (may differ from original).
    #[schema(value_type = Option<String>, format = "decimal")]
    pub leistung_kwp_neu: Option<Decimal>,
    /// New Vergütungssatz at the repowering date (ct/kWh).
    /// When absent, auto-lookup via `eeg_verguetungssaetze` table.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub verguetungssatz_ct_neu: Option<Decimal>,
}

/// Request body for `POST /api/v1/anlagen/{tr_id}/wind-reevaluation`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WindReevaluationRequest {
    /// Year after commissioning from which the adjusted AW takes effect: 6, 11 or 16.
    pub wirksam_ab_jahr: i16,
    /// Gütefaktor recomputed from the measured 5-year Standortertrag.
    #[schema(value_type = String, format = "decimal")]
    pub guetefaktor: Decimal,
    /// Korrekturfaktor certified by the Gutachten (§36h Abs. 3 Nr. 2).
    ///
    /// The Netzbetreiber settles on the certified value, so it is accepted
    /// rather than derived. Omit it to interpolate the Anlage 2 Nr. 7 table
    /// from `guetefaktor`.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub korrekturfaktor: Option<Decimal>,
}

/// `POST /api/v1/anlagen/{tr_id}/wind-reevaluation`
///
/// Record a §36h Abs. 2 EEG 2023 Standortgüte re-evaluation for a wind plant. The
/// anzulegender Wert re-adjusts from the start of the 6th/11th/16th operating year
/// based on the measured Standortertrag; `build_settle_input` then applies the
/// re-evaluated Korrekturfaktor to every settlement from that year on. The
/// response flags whether the reviewed five-year period must be reconciled
/// (§36h Abs. 2 Satz 2: recomputed Gütefaktor deviates > 2 pp) — run that as a
/// `§147 AO` correction settlement (interest EURIBOR-12M + 1 pp).
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/wind-reevaluation",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = WindReevaluationRequest,
    responses(
        (status = 200, description = "Recorded, with whether the reviewed period must be reconciled", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "`wirksam_ab_jahr` other than 6, 11 or 16", body = ApiError),
    )
)]
pub async fn post_wind_reevaluation(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<WindReevaluationRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if !matches!(req.wirksam_ab_jahr, 6 | 11 | 16) {
        return ApiError::unprocessable(
            "wirksam_ab_jahr must be 6, 11, or 16 (§36h Abs. 2 Satz 1)",
        )
        .into_response();
    }
    match crate::pg::record_wind_reevaluation(
        &pool,
        &cfg.tenant,
        &tr_id,
        req.wirksam_ab_jahr,
        req.guetefaktor,
        req.korrekturfaktor,
    )
    .await
    {
        Ok(Some((reconciliation_required, previous))) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "recorded": true,
                "wirksam_ab_jahr": req.wirksam_ab_jahr,
                "new_guetefaktor": req.guetefaktor,
                "previous_guetefaktor": previous,
                "reconciliation_required": reconciliation_required,
            })),
        )
            .into_response(),
        Ok(None) => anlage_not_found(&tr_id),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `POST /api/v1/anlagen/{tr_id}/repowering`
///
/// Record a **Vollrepowering** — replacing the generator unit — for an existing
/// plant.
///
/// The Förderdauer restarts because the replacement is a fresh Inbetriebnahme
/// (§3 Nr. 30 EEG 2023: the first commissioning of the *generator* after its
/// renewal), so §25 Abs. 1 runs again from `repowering_datum`. **§22 governs the
/// wettbewerbliche Ermittlung der Marktprämie and has nothing to do with this**;
/// citing it here was simply wrong.
///
/// - `inbetriebnahme` becomes `repowering_datum`; the original date is kept in
///   `ursprungs_inbetriebnahme`.
/// - The Vergütungssatz is re-looked-up for `repowering_datum` unless supplied.
/// - The §51 regime is re-derived from the new date, so a plant repowered after
///   25.02.2025 falls under the Solarspitzengesetz rules.
/// - The 180-day Förderende alert is re-armed: the new expiry is a new fact.
/// - The plant stays `aktiv`.
///
/// This is only correct for a full replacement. Partial repowering (rotor or
/// nacelle only) leaves the original commissioning date governing — do not use
/// this endpoint for it.
///
/// Idempotent: re-posting with the same date is safe.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/repowering",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = RepoweringRequest,
    responses(
        (status = 200, description = "The plant's new Inbetriebnahme, Förderende and Vergütungssatz", body = serde_json::Value),
        (status = 400, description = "A date that does not parse", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_repowering(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<RepoweringRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    use time::format_description::well_known::Iso8601;

    let repowering_datum = match time::Date::parse(&req.repowering_datum, &Iso8601::DEFAULT) {
        Ok(d) => d,
        Err(_) => {
            return ApiError::bad_request("invalid repowering_datum, expected ISO 8601")
                .into_response();
        }
    };

    let anlage = match fetch_anlage(&pool, &cfg.tenant, &tr_id).await {
        Ok(Some(a)) => a,
        Ok(None) => return anlage_not_found(&tr_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // §25 Abs. 1 Satz 2 EEG 2023: statutory plants extend to Dec 31 of the 20th
    // year, not to the exact +20 y anniversary (which is the Ausschreibung rule).
    let foerderendedatum_neu = match eeg_billing::foerderendedatum_repowering(repowering_datum) {
        Ok(d) => d,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Auto-lookup new Vergütungssatz when not supplied.
    let verguetungssatz_ct_neu = if let Some(ct) = req.verguetungssatz_ct_neu {
        ct
    } else {
        match lookup_verguetungssatz(
            &pool,
            &anlage.erzeugungsart,
            &anlage.verguetungsform,
            req.leistung_kwp_neu.unwrap_or(anlage.leistung_kwp),
            &req.repowering_datum,
        ).await {
            Ok(Some(ct)) => ct,
            Ok(None) => return ApiError::unprocessable("No Vergütungssatz found for this plant type and repowering date — supply verguetungssatz_ct_neu explicitly").into_response(),
            Err(e) => return ApiError::internal(e).into_response(),
        }
    };

    let res = sqlx::query(
        r"UPDATE eeg_anlagen SET
              ist_repowering           = true,
              ursprungs_inbetriebnahme = COALESCE(ursprungs_inbetriebnahme, inbetriebnahme),
              repowering_datum         = $3,
              inbetriebnahme           = $3,
              foerderendedatum         = $4,
              verguetungssatz_ct       = $5,
              leistung_kwp             = COALESCE($6, leistung_kwp),
              -- The Förderende moved, so the 180-day alert has to be able to
              -- fire again for the new one.
              foerderung_alert_sent_at = NULL,
              updated_at               = now()
          WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(&tr_id)
    .bind(&cfg.tenant)
    .bind(repowering_datum)
    .bind(foerderendedatum_neu)
    .bind(verguetungssatz_ct_neu)
    .bind(req.leistung_kwp_neu)
    .execute(&pool)
    .await;

    match res {
        Ok(r) if r.rows_affected() > 0 => Json(serde_json::json!({
            "tr_id": tr_id,
            "repowering_datum": repowering_datum.to_string(),
            "foerderendedatum_neu": foerderendedatum_neu.to_string(),
            "verguetungssatz_ct_neu": verguetungssatz_ct_neu,
        }))
        .into_response(),
        Ok(_) => anlage_not_found(&tr_id),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Vergütungssatz lookup ─────────────────────────────────────────────────────

/// Request body for `POST /api/v1/verguetungssatz-lookup`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VerguetungssatzLookupRequest {
    pub erzeugungsart: String,
    #[schema(value_type = String, format = "decimal")]
    pub leistung_kwp: Decimal,
    /// ISO 8601 Inbetriebnahmedatum.
    pub inbetriebnahme: String,
    /// `"UEBERSCHUSS"` (default), `"VOLLEINSPEISUNG"` (§48 Abs. 2a) or
    /// `"KWK_ZUSCHLAG"`. The two solar forms differ by several ct/kWh, so a
    /// lookup that omits it is answered on the Überschuss column.
    #[serde(default)]
    pub verguetungsform: Option<String>,
}

// ── MaStR registration confirmation ──────────────────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/mastr-registrierung`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MastrRegistrierungRequest {
    /// MaStR Registrierungsnummer (format: `SEE000000000000`, `EEE000000000000`, etc.).
    ///
    /// Issued by BNetzA at marktstammdatenregister.de.
    pub mastr_nummer: String,
    /// Date of MaStR registration (ISO 8601). Defaults to today if omitted.
    pub mastr_datum: Option<String>,
}

/// `POST /api/v1/anlagen/{tr_id}/mastr-registrierung`
///
/// Confirm MaStR registration for a plant:
/// - `mastr_registriert` → `true`
/// - the §52 Abs. 1 Nr. 11 violation clock (`mastr_violation_start`) is cleared
///
/// The plant status is untouched. `eeg_anlagen.status` has no pre-activation
/// value — a plant is `aktiv` from registration — so there is no transition to
/// make here.
///
/// ## Legal basis
///
/// §52 Abs. 1 Nr. 11 EEG 2023: plant operators must register in MaStR.
/// - EEG 2023 plants: until confirmed, €10/kW/month Pflichtzahlung accrues.
/// - EEG ≤2021 plants: until confirmed, Vergütung = 0 (old §52/§47 via §100).
///
/// ## CloudEvent emitted
///
/// `de.mako.eeg.anlage.mastr-registriert` — signals ERP to release pending Vergütung.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/mastr-registrierung",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = MastrRegistrierungRequest,
    responses(
        (status = 204, description = "Registration confirmed"),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "A `mastr_datum` that does not parse", body = ApiError),
    )
)]
pub async fn post_mastr_registrierung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<MastrRegistrierungRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    use time::format_description::well_known::Iso8601;

    let mastr_datum = if let Some(ref ds) = req.mastr_datum {
        match time::Date::parse(ds, &Iso8601::DEFAULT) {
            Ok(d) => d,
            Err(_) => {
                return ApiError::unprocessable("invalid mastr_datum").into_response();
            }
        }
    } else {
        mako_fristen::heute()
    };

    // Transactional outbox: the `eeg_anlagen` state change (mastr_registriert)
    // and its ERP CloudEvent commit as one unit, so the registration-release
    // signal cannot be lost on a webhook 5xx/crash. A background OutboxWorker
    // drains `event_outbox` (persist-before-dispatch).
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let rows = sqlx::query(
        "UPDATE eeg_anlagen SET \
            mastr_registriert    = true, \
            mastr_nummer         = $3, \
            mastr_datum          = $4, \
            mastr_violation_start = NULL, \
            updated_at           = now() \
         WHERE tr_id = $1 AND tenant = $2 AND status = 'aktiv'",
    )
    .bind(&tr_id)
    .bind(&cfg.tenant)
    .bind(&req.mastr_nummer)
    .bind(mastr_datum)
    .execute(&mut *tx)
    .await;

    match rows {
        Err(e) => return ApiError::internal(e).into_response(),
        Ok(r) if r.rows_affected() == 0 => {
            return ApiError::not_found(format!("active EEG-Anlage {tr_id} not found"))
                .into_response();
        }
        Ok(_) => {}
    }

    // Enqueue the release signal in the same transaction (skipped when no ERP
    // endpoint is configured — nothing to deliver).
    if cfg.erp_webhook_url.is_some() {
        let ce = match mako_service::CloudEvent::typed(
            mako_service::source("einsd", &cfg.tenant),
            tr_id.clone(),
            &crate::events::PlantRegistered {
                tr_id: tr_id.to_string(),
                mastr_nummer: req.mastr_nummer.to_string(),
                mastr_datum: mastr_datum.to_string(),
            },
        ) {
            Ok(event) => event,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
            tracing::error!(tr_id, error = %e, "einsd: MaStR registriert outbox enqueue failed");
            return ApiError::internal(e).into_response();
        }
    }

    if let Err(e) = tx.commit().await {
        return ApiError::internal(e).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/verguetungssatz-lookup`
///
/// Returns the applicable EEG feed-in tariff rate for a plant.
/// Used during Anlage registration to auto-populate `verguetungssatz_ct`
/// without requiring the operator to manually look up BNetzA tables.
#[utoipa::path(
    post,
    path = "/api/v1/verguetungssatz-lookup",
    tag = "marktdaten",
    request_body = VerguetungssatzLookupRequest,
    responses(
        (status = 200, description = "The applicable rate", body = serde_json::Value),
        (status = 403, description = "Cedar `read-marktdaten` refused", body = ApiError),
        (status = 422, description = "No seeded rate matches", body = ApiError),
    )
)]
pub async fn post_verguetungssatz_lookup(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(pool): Extension<PgPool>,
    Json(req): Json<VerguetungssatzLookupRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-marktdaten", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let verguetungsform = req.verguetungsform.as_deref().unwrap_or("UEBERSCHUSS");
    match lookup_verguetungssatz(
        &pool,
        &req.erzeugungsart,
        verguetungsform,
        req.leistung_kwp,
        &req.inbetriebnahme,
    )
    .await
    {
        Ok(Some(ct)) => Json(serde_json::json!({
            "erzeugungsart": req.erzeugungsart,
            "verguetungsform": verguetungsform,
            "leistung_kwp": req.leistung_kwp,
            "inbetriebnahme": req.inbetriebnahme,
            "verguetungssatz_ct": ct,
        }))
        .into_response(),
        // The inputs name no seeded rate: the caller's fix is to state the value
        // on the plant, which only a sentence can tell it.
        Ok(None) => ApiError::unprocessable(
            "No matching EEG tariff rate found. `eeg_verguetungssaetze` is statutory \
             reference data seeded from `eeg_billing::seed` — there is no import API, \
             and rows are not added per operator. Wind and KWKG are absent from the \
             table by construction (§ 22 Abs. 2 / § 36h derive the value from a BNetzA \
             Zuschlag, § 7 KWKG prices per Leistungsanteil), so state the plant's own \
             `verguetungssatz_ct` — or `zuschlagswert_ct` for an awarded value — on \
             POST /api/v1/anlagen.",
        )
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Batch settlement (POST /api/v1/settle/{year}/{month}) ────────────────────

/// Request body for `POST /api/v1/settle/{year}/{month}`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchSettleRequest {
    /// EPEX monthly average ct/kWh.  When absent, uses stored `epex_monthly_prices`.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub epex_avg_ct_kwh: Option<Decimal>,
    /// Dry-run mode — calculates but does not persist or emit CloudEvents.
    #[serde(default)]
    pub dry_run: bool,
    /// Maximum plants to settle in one request (default 500, max 2000).
    pub limit: Option<i64>,
}

/// `POST /api/v1/settle/{year}/{month}`
///
/// **Batch EEG/KWKG settlement — settle all unsettled active plants for a month.**
///
/// Idempotent: plants already settled for this period are skipped.
/// Auto-fetches Einspeisemenge from `edmd` for each plant's MaLo when
/// `edmd_url` is configured.
///
/// Returns a summary with per-plant results and aggregate totals.
#[utoipa::path(
    post,
    path = "/api/v1/settle/{year}/{month}",
    tag = "settlements",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    request_body = BatchSettleRequest,
    responses(
        (status = 200, description = "Per-plant results and totals", body = serde_json::Value),
        (status = 403, description = "Cedar `run-settlement` refused", body = ApiError),
    )
)]
pub async fn post_batch_settle(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(http_client): Extension<Arc<reqwest::Client>>,
    Path((year, month)): Path<(i16, i16)>,
    Json(req): Json<BatchSettleRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "run-settlement", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // Resolve EPEX price once for the whole batch.
    let epex_avg_ct_kwh = match req.epex_avg_ct_kwh {
        Some(p) => Some(p),
        None => match fetch_epex_price(&pool, year, month).await {
            Ok(p) => p,
            Err(e) => return ApiError::internal(e).into_response(),
        },
    };

    let limit = req.limit.unwrap_or(500).min(2000);
    let plants = match list_unsettled(&pool, &cfg.tenant, year, month).await {
        Ok(p) => p,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let plants: Vec<_> = plants.into_iter().take(limit as usize).collect();
    let total_plants = plants.len();
    let mut settled = 0u32;
    let mut skipped_no_data = 0u32;
    let mut skipped_price_missing = 0u32;
    let mut gehalten = 0u32;
    let mut errors = 0u32;
    let mut total_settlement_eur = rust_decimal::Decimal::ZERO;
    let mut results: Vec<serde_json::Value> = Vec::with_capacity(plants.len().min(100));

    if req.dry_run {
        // Dry-run: count without persisting (no DB writes needed).
        for anlage in &plants {
            let has_data =
                fetch_einspeisemenge_from_edmd(&cfg, &http_client, &anlage.malo_id, year, month)
                    .await
                    .is_some();
            if has_data {
                settled += 1;
            } else {
                skipped_no_data += 1;
            }
        }
    } else {
        // ── Parallel batch settlement with bounded concurrency ────────────────
        // Use JoinSet + Semaphore (20 concurrent) to parallelize DB + edmd I/O.
        // Each task has its own pool handle (PgPool is Arc-backed, clone is cheap).
        use std::sync::Arc;
        use tokio::sync::Semaphore;
        use tokio::task::JoinSet;

        const MAX_CONCURRENT: usize = 20;
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT));
        let mut join_set: JoinSet<(String, String, anyhow::Result<crate::pg::SettleResult>)> =
            JoinSet::new();

        for anlage in plants {
            let cfg = Arc::clone(&cfg);
            let pool = pool.clone();
            let sem = Arc::clone(&sem);
            let client = Arc::clone(&http_client);
            let tr_id = anlage.tr_id.clone();
            let settlement_model = anlage.settlement_model.clone();
            join_set.spawn(async move {
                let _permit = sem.acquire().await.expect("semaphore closed");
                // The same path the REST, MCP and worker settles take, so a
                // plant settled in bulk gets the identical amount.
                let res = crate::settle::settle_plant(
                    &pool,
                    &cfg,
                    &client,
                    &anlage,
                    year,
                    month,
                    crate::settle::SettleRequest {
                        epex_avg_ct_kwh,
                        ..Default::default()
                    },
                )
                .await;
                (tr_id, settlement_model, res)
            });
        }

        while let Some(join_result) = join_set.join_next().await {
            match join_result {
                Ok((_, _, Ok(result))) if result.payout_hold_reason.is_some() => {
                    gehalten += 1;
                    if results.len() < 100 {
                        results.push(serde_json::json!({"tr_id":result.tr_id,"status":result.status,"payout_hold_reason":result.payout_hold_reason}));
                    }
                }
                Ok((_tr_id, _model, Ok(result))) => match result.status.as_str() {
                    "calculated" | "foerderung_beendet" => {
                        settled += 1;
                        if let Some(eur) = result.settlement_eur {
                            total_settlement_eur += eur;
                        }
                        if results.len() < 100 {
                            results.push(serde_json::json!({
                                "tr_id": result.tr_id,
                                "status": result.status,
                                "settlement_eur": result.settlement_eur,
                                "einspeisemenge_kwh": result.einspeisemenge_kwh,
                            }));
                        }
                    }
                    "no_data" => skipped_no_data += 1,
                    "price_missing" => skipped_price_missing += 1,
                    // § 104 Abs. 1 EEG 2027: stored, not paid — counted apart,
                    // never as settled or failed.
                    "gehalten" => gehalten += 1,
                    _ => errors += 1,
                },
                Ok((tr_id, _, Err(e))) => {
                    tracing::warn!(tr_id, error = %e, "batch_settle: settlement error");
                    errors += 1;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "batch_settle: task join error");
                    errors += 1;
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "billing_year": year,
            "billing_month": month,
            "dry_run": req.dry_run,
            "total_plants": total_plants,
            "settled": settled,
            "skipped_no_data": skipped_no_data,
            "skipped_price_missing": skipped_price_missing,
            "gehalten": gehalten,
            "errors": errors,
            "total_settlement_eur": total_settlement_eur.to_string(),
            "results_sample": results,
            "hint": if total_plants == limit as usize {
                format!("More plants may be unsettled. Re-run to settle the next batch of {}.", limit)
            } else {
                "All unsettled plants processed.".to_owned()
            }
        })),
    )
        .into_response()
}

// ── §24 EEG 2023 — Zusammenlegung ────────────────────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/zusammenlegen`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ZusammenlegungRequest {
    /// TR-ID of the parent (surviving) plant.
    pub parent_tr_id: String,
    /// Combined installed capacity in kWp after merger.
    /// When absent, the parent's capacity is unchanged.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub combined_leistung_kwp: Option<Decimal>,
    /// §24 Abs. 1 Satz 1 Nr. 1, second limb — the two plants are in
    /// *unmittelbarer räumlicher Nähe* although they do not share a
    /// `standort_id`.
    ///
    /// A human judgement about the pair, so it is asserted per request rather
    /// than derived. It only matters when the two sites differ; sharing a
    /// `standort_id` already satisfies Nr. 1.
    #[serde(default)]
    pub unmittelbare_raeumliche_naehe: bool,
}

/// `POST /api/v1/anlagen/{tr_id}/zusammenlegen`
///
/// **§24 EEG 2023 — Zusammenlegung (plant merger).**
///
/// Merges `{tr_id}` (child) into `parent_tr_id`, but **only where §24 Abs. 1
/// actually deems them one plant** — all four conditions of Satz 1, and none of
/// the Sätze 2–5 carve-outs. A merge the statute does not support moves the
/// survivor into a tariff band and past a tender threshold it never qualified
/// for, for the rest of its Förderdauer, and no later correction detects it.
/// A refused merge answers `422` naming the rule that decided.
///
/// On a permitted merge:
/// - The child plant is deregistered (`status = abgemeldet`).
/// - `parent_tr_id` is set on the child for audit trail.
/// - The parent plant assumes the combined capacity (`combined_leistung_kwp`).
/// - The parent's `foerderendedatum` is **NOT** reset (only Repowering resets it).
/// - Future settlements continue only on the parent plant.
///
/// This is distinct from Repowering: Zusammenlegung is an administrative merger,
/// not a hardware replacement, so there is no new commissioning date and no new
/// Förderdauer.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/zusammenlegen",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the child plant, merged into `parent_tr_id`"),
    ),
    request_body = ZusammenlegungRequest,
    responses(
        (status = 200, description = "Merged", body = serde_json::Value),
        (status = 400, description = "Child and parent are the same plant", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "§ 24 Abs. 1 EEG 2023 does not deem the two one plant", body = ApiError),
    )
)]
pub async fn post_zusammenlegen(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(child_tr_id): Path<String>,
    Json(req): Json<ZusammenlegungRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    if child_tr_id == req.parent_tr_id {
        return ApiError::bad_request("child and parent tr_id must differ").into_response();
    }

    match zusammenlegen(
        &pool,
        &cfg.tenant,
        &child_tr_id,
        &req.parent_tr_id,
        req.combined_leistung_kwp,
        req.unmittelbare_raeumliche_naehe,
    )
    .await
    {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "child_tr_id": child_tr_id,
                "parent_tr_id": req.parent_tr_id,
                "child_status": "abgemeldet",
                "combined_leistung_kwp": req.combined_leistung_kwp,
                "note": "§24 EEG 2023 Zusammenlegung complete. Future settlements run on parent plant only.",
            })),
        )
            .into_response(),
        Ok(false) => ApiError::NotFound.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

// ── §21b EEG 2023 — Veräußerungsform Wechsel ─────────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/switch-veraeusserungsform`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VeraeusserungsformWechselRequest {
    /// The Veräußerungsform to switch to: `"VERGUETUNG"` (Einspeisevergütung,
    /// §21 Abs. 1) or `"DIREKTVERMARKTUNG"` (gleitende Marktprämie, §20).
    pub new_model: String,
    /// Effective date for the switch (must be the 1st of a calendar month).
    pub effective_date: String,
    /// For Direktvermarktung switches: the Direktvermarkter's MP-ID.
    pub direktvermarkter_mp_id: Option<String>,
    /// For Direktvermarktung switches: the agreed Anzulegender Wert ct/kWh.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub direktverm_aw_ct: Option<rust_decimal::Decimal>,
}

/// `POST /api/v1/anlagen/{tr_id}/switch-veraeusserungsform`
///
/// **§ 21b EEG 2023 — Zuordnung zu einer Veräußerungsform, Wechsel.**
///
/// Moves the plant between the Veräußerungsformen § 21b Abs. 1 Satz 1 lists.
/// `eeg_billing::direktverm::validate_wechsel` is the decision; this handler
/// only maps the stored `settlement_model` onto it and renders the refusal.
///
/// Rules enforced:
/// - § 21b Abs. 1 Satz 2 — the change takes effect only „zum ersten Kalendertag
///   eines Monats".
/// - § 21c Abs. 1 Satz 1 — the Mitteilung is due *before the preceding calendar
///   month begins*, so the earliest reachable effective date is the 1st of the
///   month after next. (Satz 2's fünftletzter Werktag for a move into or out of
///   the Ausfallvergütung is a Werktag rule and is not applied here.)
/// - § 21 Abs. 1 Satz 1 Nr. 1 — a plant over 100 kW may not take the
///   Einspeisevergütung mit gesetzlich bestimmtem Wert. It may still take the
///   Ausfallvergütung (Nr. 3), which is why that target is not refused.
/// - § 21b Abs. 1 Satz 4 — the Ausfallvergütung is closed to a plant that was
///   assigned to the unentgeltliche Abnahme within the last 24 months. einsd
///   records no such assignment, so this arm never fires today.
///
/// On success: updates `settlement_model`, `direktverm_mp_id`, `direktverm_aw_ct`,
/// and `last_veraeusserungsform_switch` on the plant record.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/switch-veraeusserungsform",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = VeraeusserungsformWechselRequest,
    responses(
        (status = 200, description = "Switched", body = serde_json::Value),
        (status = 400, description = "A date that does not parse", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "§§ 21–21c EEG 2023 refuse the switch", body = ApiError),
    )
)]
pub async fn post_switch_veraeusserungsform(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<VeraeusserungsformWechselRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    use eeg_billing::direktverm::{Wechsel, WechselAblehnung, validate_wechsel};
    use time::format_description::well_known::Iso8601;

    let anlage = match fetch_anlage(&pool, &cfg.tenant, &tr_id).await {
        Ok(Some(a)) => a,
        Ok(None) => return anlage_not_found(&tr_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let effective_date = match time::Date::parse(&req.effective_date, &Iso8601::DEFAULT) {
        Ok(d) => d,
        Err(_) => {
            return ApiError::bad_request(
                "invalid effective_date — use ISO 8601 format (YYYY-MM-DD)",
            )
            .into_response();
        }
    };

    let Some((new_model, ziel)) = wechselziel(&req.new_model) else {
        return ApiError::bad_request(format!(
            "§21b Abs. 1 Satz 1 EEG 2023 lists four Veräußerungsformen — expected one of \
             VERGUETUNG, AUSFALLVERGUETUNG, DIREKTVERMARKTUNG or \
             SONSTIGE_DIREKTVERMARKTUNG, got {}",
            req.new_model
        ))
        .into_response();
    };

    // The Mitteilung is dated today: that is when the notification is enqueued.
    // A backdated switch is refused rather than silently accepted — it would
    // change what the plant is owed for a month already settled.
    let wechsel = Wechsel {
        ziel,
        wirksam_ab: effective_date,
        mitgeteilt_am: mako_fristen::heute(),
        leistung_kw: anlage.leistung_kwp,
        inbetriebnahme: anlage.inbetriebnahme,
        // § 21b Abs. 1 Satz 4 — einsd does not record an assignment to the
        // unentgeltliche Abnahme, so the Sperre cannot be evaluated and is not
        // asserted. `settlement_model` has no value for it.
        unentgeltliche_abnahme_in_24_monaten: false,
    };
    if let Err(reason) = validate_wechsel(&wechsel) {
        let msg = match reason {
            WechselAblehnung::NichtZumMonatsersten => {
                "§21b Abs. 1 Satz 2 EEG 2023: effective_date must be the 1st of a calendar month"
                    .to_owned()
            }
            WechselAblehnung::MitteilungZuSpaet { spaetestens_am } => format!(
                "§21c Abs. 1 Satz 1 EEG 2023: the Mitteilung was due by {spaetestens_am}, before \
                 the preceding calendar month began. The earliest effective_date that can still \
                 be notified today is {}",
                fruehester_wechseltermin(mako_fristen::heute())
                    .map_or_else(|| "unbestimmt".to_owned(), |d| d.to_string())
            ),
            WechselAblehnung::DirektvermarktungspflichtVerletzt => format!(
                "§21 Abs. 1 Satz 1 Nr. 1 EEG 2023: the Einspeisevergütung mit gesetzlich \
                 bestimmtem Wert ends at 100 kW and this plant has {} kW — it may take the \
                 Ausfallvergütung (Nr. 3) but not VERGUETUNG",
                anlage.leistung_kwp
            ),
            WechselAblehnung::AusfallverguetungNachUnentgeltlicherAbnahme => {
                "§21b Abs. 1 Satz 4 EEG 2023: the Ausfallvergütung is closed to a plant assigned \
                 to the unentgeltliche Abnahme within the last 24 months"
                    .to_owned()
            }
        };
        return ApiError::unprocessable(msg).into_response();
    }

    // ── Transactional outbox: the Veräußerungsform switch (eeg_anlagen UPDATE) and
    // its §21c notification CloudEvent commit atomically. ─────────────────────────
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    // `direktvermarktung` moves with the model. Left behind, the plant read back
    // as "in Direktvermarktung" while settling as Einspeisevergütung, and the
    // next plain upsert then rewrote settlement_model from the stale flag.
    let updated = sqlx::query(
        r"UPDATE eeg_anlagen
          SET settlement_model               = $3,
              direktvermarktung              = ($3 = 'DIREKTVERMARKTUNG'),
              direktverm_mp_id               = $4,
              direktverm_aw_ct               = $5,
              last_veraeusserungsform_switch = $6,
              updated_at                     = now()
          WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(&tr_id)
    .bind(&cfg.tenant)
    .bind(new_model)
    .bind(&req.direktvermarkter_mp_id)
    .bind(req.direktverm_aw_ct)
    .bind(effective_date)
    .execute(&mut *tx)
    .await;

    match updated {
        Ok(r) if r.rows_affected() > 0 => {
            // ── §21c EEG 2023: notify the NB of the switch by end of the calendar
            // month. de.mako.eeg.veraeusserungsform.gewechselt is enqueued in this tx and
            // the OutboxWorker forwards it to the GPKE handler (makod PID 55022/55023).
            let ce = match build_veraeusserungsform_ce(&cfg, &tr_id, new_model, &req.effective_date)
            {
                Ok(event) => event,
                Err(error) => return ApiError::internal(error).into_response(),
            };
            let notification_sent = ce.is_some();
            if let Some(ce) = &ce {
                if let Err(e) = mako_service::outbox::enqueue(&mut tx, ce).await {
                    return ApiError::internal(e).into_response();
                }
                // Record the notification timestamp in the same tx.
                if let Err(e) = sqlx::query(
                    "UPDATE eeg_anlagen
                     SET veraeusserungsform_notification_sent_at = now()
                     WHERE tr_id = $1 AND tenant = $2",
                )
                .bind(&tr_id)
                .bind(&cfg.tenant)
                .execute(&mut *tx)
                .await
                {
                    return ApiError::internal(e).into_response();
                }
            }
            if let Err(e) = tx.commit().await {
                return ApiError::internal(e).into_response();
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "tr_id": tr_id,
                    "new_model": new_model,
                    "effective_date": req.effective_date,
                    "notification_sent": notification_sent,
                    "note": format!(
                        "§21b EEG 2023 Veräußerungsform Wechsel to {} recorded. \
                         §21c Abs. 1 notification {}.",
                        new_model,
                        if notification_sent { "enqueued for delivery" } else { "pending — configure erp_webhook_url" }
                    )
                })),
            )
                .into_response()
        }
        // rows_affected == 0 → plant not found; tx dropped (nothing changed).
        Ok(_) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// The earliest first-of-month a switch notified **today** can take effect.
///
/// §21c Abs. 1 EEG 2023 requires the notification before the start of the
/// preceding calendar month, so a notification sent in April is in time for
/// Map a stored `settlement_model` onto the § 21b Abs. 1 Satz 1 Veräußerungsform
/// it names, for the two settlement models this endpoint may switch *into*.
///
/// `AUSSCHREIBUNG` is deliberately absent: it is the Marktprämie with an
/// auction-set anzulegender Wert, not a Veräußerungsform of its own, and a
/// Zuschlag is not something a switch request grants. `KWKG_ZUSCHLAG`,
/// `MIETERSTROM` and the rest are settlement models outside § 21b.
fn wechselziel(
    new_model: &str,
) -> Option<(&'static str, eeg_billing::direktverm::Veraeusserungsform)> {
    use eeg_billing::direktverm::EinspeiseverguetungsVariante;
    use eeg_billing::direktverm::Veraeusserungsform as V;
    match new_model {
        crate::models::VERGUETUNG => Some((
            crate::models::VERGUETUNG,
            V::Einspeiseverguetung(EinspeiseverguetungsVariante::GesetzlicherWert),
        )),
        crate::models::AUSFALLVERGUETUNG => Some((
            crate::models::AUSFALLVERGUETUNG,
            V::Einspeiseverguetung(EinspeiseverguetungsVariante::Ausfallverguetung),
        )),
        crate::models::DIREKTVERMARKTUNG => {
            Some((crate::models::DIREKTVERMARKTUNG, V::Marktpraemie))
        }
        crate::models::SONSTIGE_DIREKTVERMARKTUNG => Some((
            crate::models::SONSTIGE_DIREKTVERMARKTUNG,
            V::SonstigeDirektvermarktung,
        )),
        _ => None,
    }
}

/// 1 June but not for 1 May.
#[must_use]
pub fn fruehester_wechseltermin(heute: time::Date) -> Option<time::Date> {
    let mut d = heute.replace_day(1).ok()?;
    for _ in 0..2 {
        let (y, m) = if d.month() == time::Month::December {
            (d.year() + 1, time::Month::January)
        } else {
            (d.year(), d.month().next())
        };
        d = time::Date::from_calendar_date(y, m, 1).ok()?;
    }
    Some(d)
}

/// Build the `de.mako.eeg.veraeusserungsform.gewechselt` CloudEvent for §21c EEG 2023.
///
/// Returns `Some(CloudEvent)` when the ERP webhook is configured — the caller must
/// `enqueue` it in the same transaction as the `eeg_anlagen` update, so the switch
/// and its §21c notification commit atomically. The ERP webhook is expected to
/// forward this to the GPKE process handler (makod, PID 55022 Wechsel Marktrollen /
/// PID 55023 Wechselbestätigung).
#[must_use = "enqueue the event when the marketing model changes"]
fn build_veraeusserungsform_ce(
    cfg: &EinsdConfig,
    tr_id: &str,
    new_model: &str,
    effective_date: &str,
) -> Result<Option<mako_service::CloudEvent>, serde_json::Error> {
    if cfg.erp_webhook_url.is_none() {
        return Ok(None);
    }
    let ce_id = uuid::Uuid::new_v4();
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("einsd", &cfg.tenant),
        tr_id,
        &crate::events::SaleModelChanged {
            tr_id: tr_id.to_string(),
            new_model: new_model.to_string(),
            effective_date: effective_date.to_string(),
            legal_basis: "§21c Abs. 1 EEG 2023".to_string(),
            frist: "vor Beginn des dem Wechsel vorangegangenen Kalendermonats".to_string(),
        },
    )?
    .with_id(ce_id.to_string());

    Ok(Some(ce))
}

// ── § 147 AO / GoBD — Correction Settlement ───────────────────────────────────────

/// Request body for `POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CorrectionSettleRequest {
    /// Corrected Einspeisemenge kWh.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub einspeisemenge_kwh: Option<rust_decimal::Decimal>,
    /// Corrected EPEX average ct/kWh (for Direktvermarktung / Post-EEG).
    #[schema(value_type = Option<String>, format = "decimal")]
    pub epex_avg_ct_kwh: Option<rust_decimal::Decimal>,
    /// Reason for the correction: an `eeg_billing::scheme::CorrectionReason`
    /// token in SCREAMING_SNAKE_CASE.
    #[schema(value_type = String, example = "METER_DATA_CORRECTED")]
    pub reason: eeg_billing::scheme::CorrectionReason,
    /// Free-text explanation for audit trail.
    pub reason_detail: Option<String>,
}

/// `POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction`
///
/// **§ 147 AO / GoBD — Correction Settlement.**
///
/// Creates a correction receipt that supersedes the original settlement for the
/// given billing period. The original receipt is preserved for audit trail.
///
/// Use cases:
/// - Corrected meter reading arrives (§ 147 AO / GoBD).
/// - Tariff error discovered.
/// - MaStR registration retroactively confirmed (retroactive §52 sanction removal).
/// - Capacity correction.
///
/// The correction stores `SettlementType::Correction { original_id, reason }` for
/// traceability per § 147 AO / GoBD.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction",
    tag = "settlements",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    request_body = CorrectionSettleRequest,
    responses(
        (status = 200, description = "The correction receipt", body = serde_json::Value),
        (status = 403, description = "Cedar `correct-settlement` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_correction_settle(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(http_client): Extension<Arc<reqwest::Client>>,
    Path((tr_id, year, month)): Path<(String, i16, i16)>,
    Json(req): Json<CorrectionSettleRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "correct-settlement", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // The link points at the period's **initial** receipt, not at whichever row
    // was written last. Ordering by `settled_at` would let a second correction
    // claim to supersede the first one, so the chain would no longer lead back
    // to the settlement that actually created the payment obligation.
    let original_id: Option<uuid::Uuid> = sqlx::query_scalar(
        r"SELECT id FROM settlement_receipts
          WHERE tr_id = $1 AND tenant = $2 AND billing_year = $3 AND billing_month = $4
            AND is_correction = false",
    )
    .bind(&tr_id)
    .bind(&cfg.tenant)
    .bind(year)
    .bind(month)
    .fetch_optional(&pool)
    .await
    .ok()
    .flatten();

    let original_id_str = original_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| format!("{tr_id}/{year}/{month}"));

    // A correction runs the same path as the settlement it supersedes, so a
    // corrected month is recomputed under exactly the rules the original was,
    // §51 derivation included.
    let result = match crate::settle::settle_by_tr_id(
        &pool,
        &cfg,
        &http_client,
        &tr_id,
        year,
        month,
        crate::settle::SettleRequest {
            einspeisemenge_kwh: req.einspeisemenge_kwh,
            epex_avg_ct_kwh: req.epex_avg_ct_kwh,
            correction: Some(crate::pg::Korrektur {
                original_id,
                reason: req.reason,
                detail: req.reason_detail.clone(),
            }),
            ..Default::default()
        },
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return anlage_not_found(&tr_id),
        Err(e) => {
            return crate::settle::settle_error(e).into_response();
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "id": result.id,
            "original_id": original_id_str,
            "correction_reason": format!("{:?}", req.reason),
            "reason_detail": req.reason_detail,
            "billing_year": year,
            "billing_month": month,
            "settlement_eur": result.settlement_eur,
            "status": result.status,
            "note": "§ 147 AO / GoBD correction receipt created. Original receipt preserved for audit trail.",
        })),
    )
        .into_response()
}

/// `POST /api/v1/anlagen/{tr_id}/jahresabrechnung/{year}`
///
/// Build the annual reconciliation over the year's monthly settlements.
///
/// The statement is derived from the stored receipts, not recomputed, so it
/// always agrees with what was actually settled. An incomplete year yields
/// `status = "vorlaeufig"` and names the months still missing rather than
/// presenting a partial sum as if it were the year.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/jahresabrechnung/{year}",
    tag = "settlements",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        ("year" = i16, Path, description = "Abrechnungsjahr"),
    ),
    responses(
        (status = 200, description = "The annual reconciliation over the stored receipts", body = serde_json::Value),
        (status = 403, description = "Cedar `run-settlement` refused", body = ApiError),
        (status = 404, description = "No plant under that TR-ID", body = ApiError),
    )
)]
pub async fn post_jahresabrechnung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path((tr_id, year)): Path<(String, i16)>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "run-settlement", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // An unknown plant is the caller's 404, not a failure of the year's run.
    match fetch_anlage(&pool, &cfg.tenant, &tr_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return ApiError::NotFound.into_response(),
        Err(e) => return ApiError::internal(e).into_response(),
    }
    match crate::pg::run_jahresabrechnung(&pool, &cfg.tenant, &tr_id, year).await {
        Ok(ja) => (StatusCode::OK, Json(ja)).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── EnFG Belastungsausgleich (§§ 13, 14, 50 Nr. 1 EnFG) ───────────────────────

/// The answer to an EnFG refusal: a `422` naming what is missing, a `500` for
/// a failure underneath.
fn enfg_error(e: crate::enfg::BuildFehler) -> Response {
    match e {
        crate::enfg::BuildFehler::Fachlich(f) => ApiError::unprocessable(f.to_string())
            .with_code("enfg_refused")
            .into_response(),
        crate::enfg::BuildFehler::Technisch(e) => ApiError::internal(e).into_response(),
    }
}

fn billing_month_valid(month: i16) -> Option<Response> {
    (!(1..=12).contains(&month))
        .then(|| ApiError::unprocessable("month must be 1–12").into_response())
}

/// The `503` for a missing `marktd`: the Regelzone and Netzebene of a plant's
/// Messlokation come from it.
fn marktd_unavailable() -> Response {
    ApiError::unavailable(
        "marktd_url is not configured — the Regelzone and Netzebene of a plant's \
         Messlokation come from marktd",
    )
    .into_response()
}

/// `POST /api/v1/enfg/ledger/{year}/{month}` — book the month's EnFG ledger
/// from the payments `accountingd` reports as made.
#[utoipa::path(
    post,
    path = "/api/v1/enfg/ledger/{year}/{month}",
    tag = "enfg",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    responses(
        (status = 200, description = "The booked ledger rows", body = serde_json::Value),
        (status = 403, description = "Cedar `build-enfg-ledger` refused", body = ApiError),
        (status = 422, description = "A month outside 1–12, or a refusal (`enfg_refused`)", body = ApiError),
        (status = 502, description = "accountingd or marktd failed", body = ApiError),
        (status = 503, description = "accountingd_url or marktd_url is not configured", body = ApiError),
    )
)]
pub async fn post_enfg_ledger(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(http_client): Extension<Arc<reqwest::Client>>,
    Path((year, month)): Path<(i16, i16)>,
) -> Response {
    if let Err(e) = enforcer.check(&claims.principal(), "build-enfg-ledger", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if let Some(r) = billing_month_valid(month) {
        return r;
    }
    let Some(accountingd) = cfg.accountingd((*http_client).clone()) else {
        return ApiError::unavailable(
            "accountingd_url is not configured — the ledger is built from the payments \
             accountingd reports as made, never from the computed settlements",
        )
        .into_response();
    };
    let Some(marktd) = cfg.marktd((*http_client).clone()).map(crate::enfg::Marktd) else {
        return marktd_unavailable();
    };
    let req = accountingd
        .get("/api/v1/eeg/enfg-zahlungen")
        .query(&[("year", year), ("month", month)]);
    let zahlungen = match accountingd.json::<crate::enfg::Zahlungen>(req).await {
        Ok(Some(z)) => z.zahlungen,
        Ok(None) => {
            return ApiError::upstream(
                "accountingd",
                anyhow::anyhow!("GET /api/v1/eeg/enfg-zahlungen answered 404"),
            )
            .into_response();
        }
        Err(e) => return ApiError::upstream("accountingd", e).into_response(),
    };
    match crate::enfg::build_month(&pool, &cfg.tenant, year, month, &zahlungen, &marktd).await {
        Ok(rows) => Json(serde_json::json!({
            "billing_year": year,
            "billing_month": month,
            "posten": rows,
        }))
        .into_response(),
        Err(e) => enfg_error(e),
    }
}

/// `GET /api/v1/enfg/ledger/{year}/{month}` — the booked EnFG ledger rows.
#[utoipa::path(
    get,
    path = "/api/v1/enfg/ledger/{year}/{month}",
    tag = "enfg",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    responses(
        (status = 200, description = "The booked ledger rows", body = serde_json::Value),
        (status = 403, description = "Cedar `read-enfg` refused", body = ApiError),
        (status = 422, description = "A month outside 1–12", body = ApiError),
    )
)]
pub async fn get_enfg_ledger(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path((year, month)): Path<(i16, i16)>,
) -> Response {
    if let Err(e) = enforcer.check(&claims.principal(), "read-enfg", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if let Some(r) = billing_month_valid(month) {
        return r;
    }
    match crate::enfg::ledger_monat(&pool, &cfg.tenant, year, month).await {
        Ok(rows) => Json(serde_json::json!({
            "billing_year": year,
            "billing_month": month,
            "posten": rows,
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/enfg/mitteilung/{year}/{month}` — the § 50 Nr. 1 EnFG
/// Mitteilung with the § 72 Abs. 1, 2 EEG 2023 items; every item mako does
/// not hold is named in `nicht_gehalten` and carries no figure.
#[utoipa::path(
    get,
    path = "/api/v1/enfg/mitteilung/{year}/{month}",
    tag = "enfg",
    params(
        ("year" = i16, Path, description = "Abrechnungsjahr"),
        ("month" = i16, Path, description = "Abrechnungsmonat, 1–12"),
    ),
    responses(
        (status = 200, description = "The § 50 Nr. 1 EnFG Mitteilung", body = serde_json::Value),
        (status = 403, description = "Cedar `read-enfg` refused", body = ApiError),
        (status = 422, description = "A month outside 1–12, or a refusal (`enfg_refused`)", body = ApiError),
        (status = 503, description = "marktd_url is not configured", body = ApiError),
    )
)]
pub async fn get_enfg_mitteilung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Extension(http_client): Extension<Arc<reqwest::Client>>,
    Path((year, month)): Path<(i16, i16)>,
) -> Response {
    if let Err(e) = enforcer.check(&claims.principal(), "read-enfg", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if let Some(r) = billing_month_valid(month) {
        return r;
    }
    let Some(marktd) = cfg.marktd((*http_client).clone()).map(crate::enfg::Marktd) else {
        return marktd_unavailable();
    };
    match crate::enfg::mitteilung_monat(&pool, &cfg.tenant, year, month, &marktd).await {
        Ok(m) => Json(m).into_response(),
        Err(e) => enfg_error(e),
    }
}

#[cfg(test)]
mod veraeusserungsform_tests {
    use super::{direktvermarktungspflicht_der_malo, veraeusserungsform_of, wechselziel};
    use rust_decimal::dec;
    use time::macros::date;

    /// `E_0623` Prüfschritt 540 is a property of the **Marktlokation**, so one
    /// Anlage over the § 21 Abs. 1 Satz 1 Nr. 1 threshold makes it pflichtig
    /// even when its neighbours are small.
    #[test]
    fn one_large_anlage_makes_the_marktlokation_direktvermarktungspflichtig() {
        let ibn = date!(2024 - 03 - 01);
        assert_eq!(
            direktvermarktungspflicht_der_malo(&[(true, dec!(60), ibn), (true, dec!(150), ibn),]),
            Some(true)
        );
        assert_eq!(
            direktvermarktungspflicht_der_malo(&[(true, dec!(60), ibn), (true, dec!(40), ibn),]),
            Some(false)
        );
    }

    /// A decommissioned plant carries no duty, and must not create one for the
    /// Marktlokation it used to sit on.
    #[test]
    fn a_stillgelegte_anlage_does_not_create_a_pflicht() {
        let ibn = date!(2024 - 03 - 01);
        assert_eq!(
            direktvermarktungspflicht_der_malo(&[(false, dec!(500), ibn), (true, dec!(40), ibn),]),
            Some(false)
        );
    }

    /// An unanswerable plant leaves the whole Prüfschritt open rather than being
    /// counted as „nicht pflichtig" — otherwise a 2013 plant of 600 kW would let
    /// `E_0623` answer `A56` where it cannot know that `A55` is wrong.
    #[test]
    fn an_unanswerable_anlage_leaves_pruefschritt_540_open() {
        assert_eq!(
            direktvermarktungspflicht_der_malo(&[
                (true, dec!(40), date!(2024 - 03 - 01)),
                (true, dec!(600), date!(2013 - 05 - 01)),
            ]),
            None
        );
        // …unless another plant already answered „ja": one is enough.
        assert_eq!(
            direktvermarktungspflicht_der_malo(&[
                (true, dec!(150), date!(2024 - 03 - 01)),
                (true, dec!(600), date!(2013 - 05 - 01)),
            ]),
            Some(true)
        );
    }

    /// A Marktlokation with no aktive Anlage answers „nein": nothing on it
    /// carries a duty.
    #[test]
    fn an_empty_marktlokation_is_not_pflichtig() {
        assert_eq!(direktvermarktungspflicht_der_malo(&[]), Some(false));
    }

    /// § 21b Abs. 1 Satz 1 lists **four** Veräußerungsformen, and the endpoint
    /// accepts the three einsd stores as settlement models plus the
    /// Ausfallvergütung. `AUSSCHREIBUNG` is not one: it is the Marktprämie with
    /// an auction-set anzulegender Wert, and a switch request does not grant a
    /// Zuschlag.
    #[test]
    fn the_switch_endpoint_knows_the_four_veraeusserungsformen() {
        for model in [
            crate::models::VERGUETUNG,
            crate::models::AUSFALLVERGUETUNG,
            crate::models::DIREKTVERMARKTUNG,
            crate::models::SONSTIGE_DIREKTVERMARKTUNG,
        ] {
            assert!(wechselziel(model).is_some(), "{model}");
        }
        assert!(wechselziel(crate::models::AUSSCHREIBUNG).is_none());
        assert!(wechselziel(crate::models::KWKG_ZUSCHLAG).is_none());
    }

    /// The settlement model → `SG10 CCI+Z22` DE 7037 mapping is a regulatory
    /// judgement, not a rename: `processd` picks one of six Vorlauffristen from
    /// it (`E_0622` Prüfschritte 400–830).
    ///
    /// Two facts it has to get right — `AUSSCHREIBUNG` is still the Marktprämie
    /// (§ 22 EEG 2023 sets the anzulegender Wert competitively, not the form),
    /// and `Z90` is shared by the uneingeschränkte Einspeisevergütung and the
    /// Ausfallvergütung, which is why the endpoint returns the flag beside it.
    #[test]
    fn the_settlement_model_maps_onto_the_cci_z22_code() {
        assert_eq!(veraeusserungsform_of("VERGUETUNG"), Some("Z90"));
        assert_eq!(veraeusserungsform_of("AUSFALLVERGUETUNG"), Some("Z90"));
        assert_eq!(veraeusserungsform_of("DIREKTVERMARKTUNG"), Some("Z91"));
        assert_eq!(veraeusserungsform_of("AUSSCHREIBUNG"), Some("Z91"));
        assert_eq!(
            veraeusserungsform_of("SONSTIGE_DIREKTVERMARKTUNG"),
            Some("Z92")
        );
        assert_eq!(veraeusserungsform_of("KWKG_ZUSCHLAG"), Some("Z94"));
    }

    /// Settlement models that are not Veräußerungsformen have no code —
    /// answering one would send the Frist decision down the wrong branch.
    #[test]
    fn a_settlement_model_that_is_not_a_veraeusserungsform_has_no_code() {
        for model in [
            "MIETERSTROM",
            "GGV",
            "EIGENVERBRAUCH",
            "POST_EEG_SPOT",
            "FLEXIBILITAET",
            "FLEXIBILITAET_ZUSCHLAG",
        ] {
            assert_eq!(veraeusserungsform_of(model), None, "{model}");
        }
    }

    /// Every code the mapping emits is one `mako-pruefung` can parse — the two
    /// sides of the lookup must agree on the alphabet.
    #[test]
    fn every_emitted_code_parses_on_the_reading_side() {
        for model in [
            "VERGUETUNG",
            "AUSFALLVERGUETUNG",
            "UNENTGELTLICHE_ABNAHME",
            "DIREKTVERMARKTUNG",
            "AUSSCHREIBUNG",
            "SONSTIGE_DIREKTVERMARKTUNG",
            "KWKG_ZUSCHLAG",
        ] {
            let code = veraeusserungsform_of(model).expect("mapped");
            assert!(
                mako_pruefung::nb::types::Veraeusserungsform::from_wire_code(code).is_some(),
                "{model} → {code} is not a code mako-pruefung knows"
            );
        }
    }
}

#[cfg(test)]
mod calendar_tests {
    use super::billing_month_range;
    use time::Duration;

    /// EEG settlement is per calendar month, so a wrong month boundary changes
    /// the Vergütung on a legally binding Gutschrift. The window comes from
    /// `billing_month_range`, in **German local time** — the hand-rolled
    /// `days_in_month` this replaced produced calendar dates that were then read
    /// as UTC, shifting the boundary by an hour and by two across a DST change.
    #[test]
    fn a_billing_month_spans_its_own_length_in_berlin_time() {
        for (year, month, hours) in [
            // Ordinary months, in hours.
            (2026_i16, 1_i16, 31 * 24_i64),
            (2026, 4, 30 * 24),
            (2026, 2, 28 * 24),
            // Leap February, on the full Gregorian rule.
            (2024, 2, 29 * 24),
            (2000, 2, 29 * 24),
            (1900, 2, 28 * 24),
            (2100, 2, 28 * 24),
            // March loses an hour to CEST, October gains one back.
            (2026, 3, 31 * 24 - 1),
            (2026, 10, 31 * 24 + 1),
        ] {
            let (from, to) = billing_month_range(year, month).expect("a real month");
            assert_eq!(
                to - from,
                Duration::hours(hours),
                "{year}-{month:02} should span {hours} h"
            );
        }
    }

    /// A month number outside 1..=12 has no window. The old helper answered 28
    /// days for one.
    #[test]
    fn an_impossible_month_has_no_window() {
        assert!(billing_month_range(2026, 0).is_none());
        assert!(billing_month_range(2026, 13).is_none());
    }
}

// ── §§53b–54 EEG 2023 — the facts that cut the anzulegender Wert ─────────────
//
// These rows change what a plant is paid, silently: a settlement run picks them
// up and the Gutschrift is simply smaller. Recording them through the API rather
// than by hand keeps that behind the same Cedar gate and audit path as every
// other lifecycle change, and the GET answers "why is this plant paid less"
// without reading a settlement back.
//
// No amount is accepted except §53c's, which the statute ties to the exemption
// actually granted. §53b's 0,1 ct/kWh and §54's 0,3 / 2,5 ct/kWh are fixed by
// law and live in `eeg_billing::aw_reductions`.

/// Request body for `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/regionalnachweis`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegionalnachweisRequest {
    /// Register reference of the issued Regionalnachweis (§79a EEG).
    pub nachweis_ref: String,
    /// First day the Nachweis covers (ISO 8601).
    pub effective_from: String,
    /// Last day it covers, at most 2026-12-31 (§ 101 Abs. 1 Satz 1 EEG 2027);
    /// absent, it covers until then.
    pub effective_until: Option<String>,
}

/// Request body for `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/stromsteuerbefreiung`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StromsteuerbefreiungRequest {
    /// The exemption granted, in ct/kWh. Capped at the §3 StromStG full rate of
    /// 2,05 ct/kWh, and in each month at that year's rate (0,1 ct/kWh in 2027):
    /// an exemption cannot exceed the tax it exempts from.
    #[schema(value_type = String, format = "decimal")]
    pub befreiung_ct_kwh: Decimal,
    /// Which StromStG provision it rests on, e.g. `"§9 Abs. 1 Nr. 1 StromStG"`.
    pub rechtsgrundlage: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
}

/// Request body for `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/sect54-defekt`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Sect54DefektRequest {
    /// Abs. 1 — Zahlungsberechtigung applied for after the 18th Kalendermonat.
    #[serde(default)]
    pub zahlungsberechtigung_nach_18_monaten: bool,
    /// Abs. 2 — location does not match the Flurstücke named in the bid.
    #[serde(default)]
    pub flurstueck_abweichung: bool,
    /// Abs. 3 — Agri-PV Nutzungsnachweis not supplied.
    #[serde(default)]
    pub agri_nutzungsnachweis_fehlt: bool,
    /// Abs. 4 — Landesverordnung under §37c Abs. 2 not met; AW → 0.
    #[serde(default)]
    pub landesverordnung_nicht_erfuellt: bool,
    pub bnetza_ref: Option<String>,
    pub notes: Option<String>,
    pub effective_from: String,
    pub effective_until: Option<String>,
}

/// Request body for closing a §54 defect period.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Sect54NachweisRequest {
    /// Last day the defect applied — §54 Abs. 3 Satz 2/3.
    pub effective_until: String,
}

/// `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/regionalnachweis`
///
/// Record that a Regionalnachweis (§79a EEG) was issued for this plant's
/// electricity. §53b then cuts the anzulegender Wert by the statutory
/// 0,1 ct/kWh for the recorded period — but only where the AW is *gesetzlich
/// bestimmt*, so a tender-awarded plant is unaffected even with a Nachweis on
/// file.
///
/// **Cedar action**: `manage-lifecycle`
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/aw-reduktionen/regionalnachweis",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = RegionalnachweisRequest,
    responses(
        (status = 201, description = "Recorded", body = serde_json::Value),
        (status = 400, description = "A period that does not parse or runs backwards", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_regionalnachweis(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<RegionalnachweisRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (from, until) = match parse_period(&req.effective_from, req.effective_until.as_deref()) {
        Ok(v) => v,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    match crate::pg::record_regionalnachweis(
        &pool,
        &cfg.tenant,
        &tr_id,
        &req.nachweis_ref,
        from,
        until,
    )
    .await
    {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": id,
                "tr_id": tr_id,
                "paragraph": "§53b EEG 2023",
                "abzug_ct_kwh": eeg_billing::aw_reductions::SECT53B_REGIONALNACHWEIS_CT_KWH,
                "hinweis": "gilt nur bei gesetzlich bestimmtem anzulegendem Wert",
            })),
        )
            .into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/stromsteuerbefreiung`
///
/// Record a granted per-kWh Stromsteuerbefreiung for grid-transited electricity
/// (§53c EEG 2023). The schema rejects an amount above the §3 StromStG full rate.
/// A retried POST answers `200` with the row on file; a row starting later
/// closes the one in force (`geschlossen`); a second figure on the same day or
/// one overlapping a later row is refused (`422`).
///
/// **Cedar action**: `manage-lifecycle`
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/aw-reduktionen/stromsteuerbefreiung",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = StromsteuerbefreiungRequest,
    responses(
        (status = 200, description = "An existing record answered", body = serde_json::Value),
        (status = 201, description = "Recorded", body = serde_json::Value),
        (status = 400, description = "A period that does not parse or runs backwards", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_stromsteuerbefreiung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<StromsteuerbefreiungRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (from, until) = match parse_period(&req.effective_from, req.effective_until.as_deref()) {
        Ok(v) => v,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    match crate::pg::record_stromsteuerbefreiung(
        &pool,
        &cfg.tenant,
        &tr_id,
        req.befreiung_ct_kwh,
        &req.rechtsgrundlage,
        from,
        until,
    )
    .await
    {
        Ok(erfasst) => (
            if erfasst.neu {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            Json(serde_json::json!({
                "id": erfasst.id,
                "tr_id": tr_id,
                "paragraph": "§53c EEG 2023",
                "abzug_ct_kwh": req.befreiung_ct_kwh,
                "geschlossen": erfasst.geschlossen,
            })),
        )
            .into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/sect54-defekt`
///
/// Record §54 defects for a solar first-segment auction plant. At least one
/// defect must be set — a row recording none deducts nothing and is a
/// data-entry error, which the schema rejects.
///
/// **Cedar action**: `manage-lifecycle`
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/aw-reduktionen/sect54-defekt",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = Sect54DefektRequest,
    responses(
        (status = 201, description = "Recorded", body = serde_json::Value),
        (status = 400, description = "No defect set, or a period that does not parse or runs backwards", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_sect54_defekt(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<Sect54DefektRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (from, until) = match parse_period(&req.effective_from, req.effective_until.as_deref()) {
        Ok(v) => v,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    let defekte = eeg_billing::Sect54SolarReduction {
        zahlungsberechtigung_nach_18_monaten: req.zahlungsberechtigung_nach_18_monaten,
        flurstueck_abweichung: req.flurstueck_abweichung,
        agri_nutzungsnachweis_fehlt: req.agri_nutzungsnachweis_fehlt,
        landesverordnung_nicht_erfuellt: req.landesverordnung_nicht_erfuellt,
    };
    if defekte.is_clean() {
        return ApiError::bad_request(
            "at least one §54 defect must be set — a row recording none deducts nothing",
        )
        .into_response();
    }
    match crate::pg::record_sect54_defekt(
        &pool,
        &cfg.tenant,
        &tr_id,
        defekte,
        req.bnetza_ref.as_deref(),
        req.notes.as_deref(),
        from,
        until,
    )
    .await
    {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "id": id, "tr_id": tr_id, "paragraph": "§54 EEG 2023" })),
        )
            .into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `POST /api/v1/anlagen/{tr_id}/aw-reduktionen/sect54-defekt/{id}/nachweis-erbracht`
///
/// §54 Abs. 3 Satz 2/3 — the missing Nachweis has been supplied, so the
/// deduction lapses from `effective_until` onwards. The row is closed rather
/// than deleted: that the plant was short for the earlier periods is exactly
/// what the §147 AO audit trail has to keep.
///
/// **Cedar action**: `manage-lifecycle`
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/aw-reduktionen/sect54-defekt/{id}/nachweis-erbracht",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        ("id" = uuid::Uuid, Path, description = "The § 54 record"),
    ),
    request_body = Sect54NachweisRequest,
    responses(
        (status = 200, description = "Closed", body = serde_json::Value),
        (status = 400, description = "A date that does not parse", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No such record", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_sect54_nachweis_erbracht(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path((tr_id, id)): Path<(String, uuid::Uuid)>,
    Json(req): Json<Sect54NachweisRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let until = match parse_iso_date("effective_until", &req.effective_until) {
        Ok(d) => d,
        Err(e) => return ApiError::from(e).into_response(),
    };
    match crate::pg::close_sect54_defekt(&pool, &cfg.tenant, id, until).await {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "id": id,
                "tr_id": tr_id,
                "effective_until": until.to_string(),
                "legal_basis": "§54 Abs. 3 Satz 2/3 EEG 2023",
            })),
        )
            .into_response(),
        Ok(false) => ApiError::NotFound.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// Query for `GET /api/v1/anlagen/{tr_id}/aw-reduktionen`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AwReduktionenQuery {
    /// The date to evaluate; today when absent.
    pub on: Option<String>,
}

/// `GET /api/v1/anlagen/{tr_id}/aw-reduktionen?on=YYYY-MM-DD`
///
/// What is cutting this plant's anzulegender Wert on a given day, with the
/// statutory amount for each. A settlement changes silently when one of these
/// rows exists, so this is the path that answers "why is this plant paid less"
/// without settling again.
///
/// **Cedar action**: `read-anlage`
#[utoipa::path(
    get,
    path = "/api/v1/anlagen/{tr_id}/aw-reduktionen",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        AwReduktionenQuery,
    ),
    extensions(("x-mcp" = json!({"tool":"get_aw_reduktionen","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The §§ 53b–54 reductions in force on the day", body = serde_json::Value),
        (status = 400, description = "An `on` that does not parse", body = ApiError),
        (status = 403, description = "Cedar `read-anlage` refused", body = ApiError),
    )
)]
pub async fn get_aw_reduktionen(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<AwReduktionenQuery>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let on = match q.on.as_deref() {
        Some(s) => match parse_iso_date("on", s) {
            Ok(d) => d,
            Err(e) => return ApiError::from(e).into_response(),
        },
        None => mako_fristen::heute(),
    };
    match crate::pg::aw_reduktionen_am(&pool, &cfg.tenant, &tr_id, on).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// Parse a validity period, refusing one that ends before it starts.
///
/// The schema CHECKs this too; catching it here answers `400` with the reason
/// instead of surfacing a constraint name.
fn parse_period(
    from: &str,
    until: Option<&str>,
) -> Result<(time::Date, Option<time::Date>), String> {
    let from = parse_iso_date("effective_from", from).map_err(|e| e.to_string())?;
    let until = until
        .map(|u| parse_iso_date("effective_until", u))
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(u) = until
        && u < from
    {
        return Err(format!(
            "effective_until {u} is before effective_from {from}"
        ));
    }
    Ok((from, until))
}

// ── Einspeiser (Anlagenbetreiber) ─────────────────────────────────────────────

/// `GET /api/v1/einspeiser` — list the tenant's operators.
#[utoipa::path(
    get,
    path = "/api/v1/einspeiser",
    tag = "einspeiser",
    responses(
        (status = 200, description = "Every operator, listed under `einspeiser`", body = serde_json::Value),
        (status = 403, description = "Cedar `read-einspeiser` refused", body = ApiError),
    )
)]
pub async fn list_einspeiser(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<EinsdConfig>>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-einspeiser", &cfg.tenant)
        .is_err()
    {
        return ApiError::Forbidden.into_response();
    }
    match crate::pg_einspeiser::list(&pool, &cfg.tenant).await {
        Ok(rows) => Json(serde_json::json!({ "einspeiser": rows })).into_response(),
        Err(e) => ApiError::Internal(e).into_response(),
    }
}

/// `GET /api/v1/einspeiser/{einspeiser_id}` — one operator.
#[utoipa::path(
    get,
    path = "/api/v1/einspeiser/{einspeiser_id}",
    tag = "einspeiser",
    params(
        ("einspeiser_id" = String, Path, description = "The operator's identity"),
    ),
    responses(
        (status = 200, description = "The operator", body = crate::pg_einspeiser::Einspeiser),
        (status = 403, description = "Cedar `read-einspeiser` refused", body = ApiError),
        (status = 404, description = "No such operator", body = ApiError),
    )
)]
pub async fn get_einspeiser(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<EinsdConfig>>,
    Path(einspeiser_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-einspeiser", &cfg.tenant)
        .is_err()
    {
        return ApiError::Forbidden.into_response();
    }
    match crate::pg_einspeiser::find(&pool, &cfg.tenant, &einspeiser_id).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::Internal(e).into_response(),
    }
}

/// `PUT /api/v1/einspeiser/{einspeiser_id}` — register or update an operator.
///
/// The § 19 UStG election lives here and nowhere else, so one call switches the
/// VAT on every future Gutschrift issued to this operator's plants at once.
#[utoipa::path(
    put,
    path = "/api/v1/einspeiser/{einspeiser_id}",
    tag = "einspeiser",
    params(
        ("einspeiser_id" = String, Path, description = "The operator's identity"),
    ),
    request_body = crate::pg_einspeiser::UpsertEinspeiser,
    responses(
        (status = 204, description = "Stored"),
        (status = 400, description = "A refusal", body = ApiError),
        (status = 403, description = "Cedar `write-einspeiser` refused", body = ApiError),
        (status = 422, description = "`zahlungsempfaenger_anschrift` refused — `incomplete_postal_address` (town or country missing) or `invalid_country_code`", body = ApiError),
    )
)]
pub async fn put_einspeiser(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<EinsdConfig>>,
    Path(einspeiser_id): Path<String>,
    Json(body): Json<crate::pg_einspeiser::UpsertEinspeiser>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-einspeiser", &cfg.tenant)
        .is_err()
    {
        return ApiError::Forbidden.into_response();
    }
    // A given address is checked before anything is stored: one the payout
    // could not carry would leave every Gutschrift paid without it.
    let anschrift = match body.anschrift() {
        Ok(a) => a,
        Err(e) => {
            return ApiError::unprocessable(e.to_string())
                .with_code(e.code())
                .into_response();
        }
    };
    match crate::pg_einspeiser::upsert(
        &pool,
        &cfg.tenant,
        &einspeiser_id,
        &body,
        anschrift.as_ref(),
    )
    .await
    {
        Ok(()) => (StatusCode::NO_CONTENT).into_response(),
        Err(e) => ApiError::bad_request(e.to_string()).into_response(),
    }
}

// ── §52 Abs. 1 EEG 2023 — the Pflichtverstoß register ────────────────────────

/// Body of `POST /api/v1/anlagen/{tr_id}/pflichtverstoesse`.
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PflichtverstossAnlegenRequest {
    /// The §52 Abs. 1 Nummer, as `eeg_billing::SanktionsTyp` names it —
    /// `FERNSTEUERBARKEIT_FEHLEND`, `SECT10B_VORGABEN_VERLETZT`, … The full
    /// vocabulary is `SanktionsTyp::ALL`, and `GET` on this route returns it in
    /// the error body of an unknown value.
    pub typ: String,
    /// First day the breach subsisted, ISO 8601. §52 Abs. 2 counts calendar
    /// months from here.
    pub beginn: String,
    /// §52 Abs. 3 Satz 2 — the breach was caused by a technical defect, so the
    /// defect month and the following one are waived (Nr. 1/3/4/8, breaches
    /// after 31.12.2023 only). The operator carries the Darlegungs- und
    /// Beweislast, which is why this is stated rather than inferred.
    #[serde(default)]
    pub technischer_defekt: bool,
    /// What was found, and by whom.
    pub notiz: Option<String>,
}

/// Body of `PUT /api/v1/anlagen/{tr_id}/pflichtverstoesse/{typ}/behoben`.
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PflichtverstossBehobenRequest {
    /// Day the obligation was met, ISO 8601. Must not precede `beginn`.
    pub behoben_am: String,
}

fn parse_sanktionstyp(s: &str) -> Result<eeg_billing::SanktionsTyp, ApiError> {
    eeg_billing::SanktionsTyp::from_db_str(s).ok_or_else(|| {
        let erlaubt = eeg_billing::SanktionsTyp::ALL
            .iter()
            .map(|t| format!("{} (Nr. {})", t.as_db_str(), t.nummer()))
            .collect::<Vec<_>>()
            .join(", ");
        ApiError::bad_request(format!(
            "{s:?} is not a §52 Abs. 1 EEG 2023 Pflichtverstoß — expected one of {erlaubt}"
        ))
    })
}

/// `GET /api/v1/anlagen/{tr_id}/pflichtverstoesse`
///
/// Every §52 Abs. 1 breach recorded against the plant, newest first — open and
/// cured alike, because §52 Abs. 3 Satz 1 Nr. 1's reduction „wirkt zurück bis
/// zum Beginn" and a settled month may still have to be corrected.
#[utoipa::path(
    get,
    path = "/api/v1/anlagen/{tr_id}/pflichtverstoesse",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    responses(
        (status = 200, description = "Every § 52 Abs. 1 breach recorded against the plant, newest first", body = serde_json::Value),
        (status = 403, description = "Cedar `read-anlage` refused", body = ApiError),
    )
)]
pub async fn get_pflichtverstoesse(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-anlage", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mut conn = match pool.acquire().await {
        Ok(c) => c,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::list_pflichtverstoesse(&mut conn, &cfg.tenant, &tr_id).await {
        Ok(rows) => Json(serde_json::json!({
            "tr_id": tr_id,
            "pflichtverstoesse": rows
                .iter()
                .map(|r| serde_json::json!({
                    "id": r.id,
                    "typ": r.typ.as_db_str(),
                    "nummer": r.typ.nummer(),
                    "beginn": r.beginn.to_string(),
                    "behoben_am": r.behoben_am.map(|d| d.to_string()),
                    "technischer_defekt": r.technischer_defekt,
                    "notiz": r.notiz,
                }))
                .collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `POST /api/v1/anlagen/{tr_id}/pflichtverstoesse`
///
/// Record a §52 Abs. 1 breach. This is the **only** way nine of the thirteen
/// Nummern ever reach a settlement: §10b Abs. 5 leaves the Nachweis that a
/// Direktvermarkter can curtail the plant to the two parties, §9 Abs. 5's
/// Speicheranforderung is a site visit, and Doppelvermarktung is a finding —
/// none of it is derivable from a plant row.
///
/// For the four einsd *does* derive (Nr. 1, 5, 9, 11) a record does not create
/// the breach; it refines it with the start date, the Abs. 3 Satz 1 Nr. 1 cure
/// and the Abs. 3 Satz 2 defect. Closing a record therefore never silences a
/// breach the plant record still shows.
///
/// `409` when one of that Nummer is already open — cure it first.
#[utoipa::path(
    post,
    path = "/api/v1/anlagen/{tr_id}/pflichtverstoesse",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
    ),
    request_body = PflichtverstossAnlegenRequest,
    responses(
        (status = 201, description = "Recorded", body = serde_json::Value),
        (status = 400, description = "A `typ` that is no § 52 Abs. 1 Nummer, or a date that does not parse", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 409, description = "A breach of that Nummer is already open", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn post_pflichtverstoss(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path(tr_id): Path<String>,
    Json(req): Json<PflichtverstossAnlegenRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let typ = match parse_sanktionstyp(&req.typ) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let beginn = match parse_iso_date("beginn", &req.beginn) {
        Ok(d) => d,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let mut conn = match pool.acquire().await {
        Ok(c) => c,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::open_pflichtverstoss(
        &mut conn,
        &cfg.tenant,
        &tr_id,
        typ,
        beginn,
        req.technischer_defekt,
        req.notiz.as_deref(),
    )
    .await
    {
        Ok(rec) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": rec.id,
                "tr_id": tr_id,
                "typ": typ.as_db_str(),
                "nummer": typ.nummer(),
                "beginn": beginn.to_string(),
                "technischer_defekt": rec.technischer_defekt,
            })),
        )
            .into_response(),
        Err(e) => pflichtverstoss_write_error(e, &tr_id, typ),
    }
}

/// `PUT /api/v1/anlagen/{tr_id}/pflichtverstoesse/{typ}/behoben`
///
/// Close the open breach of that Nummer. §52 Abs. 3 Satz 1 Nr. 1 then drops the
/// rate to 2 €/kW **back to the beginning** for Nr. 1/3/4/11 — so months already
/// settled at 10 € are overcharged until they are corrected, which is what
/// `POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction` is for.
///
/// `404` when no breach of that Nummer is open: a cure without a breach is a
/// data error, not something to record.
#[utoipa::path(
    put,
    path = "/api/v1/anlagen/{tr_id}/pflichtverstoesse/{typ}/behoben",
    tag = "anlagen",
    params(
        ("tr_id" = String, Path, description = "TechnischeRessource ID of the plant"),
        ("typ" = String, Path, description = "The § 52 Abs. 1 Nummer as its stored token"),
    ),
    request_body = PflichtverstossBehobenRequest,
    responses(
        (status = 200, description = "Closed", body = serde_json::Value),
        (status = 400, description = "A `typ` that is no § 52 Abs. 1 Nummer, or a date that does not parse", body = ApiError),
        (status = 403, description = "Cedar `manage-lifecycle` refused", body = ApiError),
        (status = 404, description = "No open breach of that Nummer", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_pflichtverstoss_behoben(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<std::sync::Arc<EinsdConfig>>,
    Path((tr_id, typ)): Path<(String, String)>,
    Json(req): Json<PflichtverstossBehobenRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "manage-lifecycle", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let typ = match parse_sanktionstyp(&typ) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let behoben_am = match parse_iso_date("behoben_am", &req.behoben_am) {
        Ok(d) => d,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let mut conn = match pool.acquire().await {
        Ok(c) => c,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::close_pflichtverstoss(&mut conn, &cfg.tenant, &tr_id, typ, behoben_am).await {
        Ok(Some(rec)) => Json(serde_json::json!({
            "id": rec.id,
            "tr_id": tr_id,
            "typ": typ.as_db_str(),
            "nummer": typ.nummer(),
            "beginn": rec.beginn.to_string(),
            "behoben_am": behoben_am.to_string(),
            "hinweis": "§52 Abs. 3 Satz 1 Nr. 1 EEG 2023 reduces the charge to 2 EUR/kW back to \
                        the beginning of the breach — correct any month already settled at 10 EUR \
                        via POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction",
        }))
        .into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => pflichtverstoss_write_error(e, &tr_id, typ),
    }
}

/// Turn a write failure into the status the caller can act on.
///
/// The partial unique index is the „already open" case and the CHECK is
/// „behoben_am before beginn"; everything else is a `500`.
fn pflichtverstoss_write_error(
    e: sqlx::Error,
    tr_id: &str,
    typ: eeg_billing::SanktionsTyp,
) -> Response {
    let refusal = match e.as_database_error() {
        Some(db) if db.constraint() == Some("ep_offen") => ApiError::conflict(format!(
            "a §52 Abs. 1 Nr. {} breach is already open on plant {tr_id} — record its cure \
             before opening another",
            typ.nummer()
        )),
        Some(db) if db.constraint() == Some("ep_behoben_nach_beginn") => {
            ApiError::unprocessable("behoben_am precedes the recorded beginn")
        }
        Some(db) if db.is_foreign_key_violation() => ApiError::NotFound,
        _ => ApiError::from(e),
    };
    refusal.into_response()
}

#[cfg(test)]
mod edmd_interval_tests {
    use super::{FeedInInterval, priced_feed_in_intervals, summe_einspeisung};
    use rust_decimal::dec;
    use time::macros::datetime;

    fn iv(start: &str, kwh: &str) -> FeedInInterval {
        use time::format_description::well_known::Rfc3339;
        let end = time::OffsetDateTime::parse(start, &Rfc3339)
            .ok()
            .map(|at| (at + time::Duration::minutes(15)).format(&Rfc3339).unwrap());
        FeedInInterval {
            start: start.to_owned(),
            end,
            kwh: kwh.to_owned(),
        }
    }

    /// The metered feed-in is the quantity the EEG settlement is computed on, so
    /// a corrupt reading refuses the whole month: a sum that silently omits it
    /// is indistinguishable from a genuinely smaller month and underpays the
    /// plant.
    #[test]
    fn an_unparseable_interval_refuses_the_whole_einspeisemenge() {
        let intervals = [
            iv("2026-06-01T00:00:00Z", "100.5"),
            iv("2026-06-01T00:15:00Z", "n/a"),
            iv("2026-06-01T00:30:00Z", "99.5"),
        ];
        let err = summe_einspeisung(&intervals).expect_err("a corrupt reading must refuse");
        assert_eq!(err.kwh, "n/a");
    }

    #[test]
    fn an_unrepresentable_monthly_total_refuses_the_reading() {
        let intervals = [
            iv(
                "2026-06-01T00:00:00Z",
                &rust_decimal::Decimal::MAX.to_string(),
            ),
            iv("2026-06-01T00:15:00Z", "1"),
        ];
        assert_eq!(
            summe_einspeisung(&intervals).unwrap_err().start,
            intervals[1].start
        );
    }

    #[test]
    fn a_clean_series_sums_to_the_month() {
        let intervals = [
            iv("2026-06-01T00:00:00Z", "100.5"),
            iv("2026-06-01T00:15:00Z", "99.5"),
        ];
        assert_eq!(summe_einspeisung(&intervals).ok(), Some(dec!(200.0)));
    }

    #[test]
    fn monthly_settlement_needs_only_prices_that_decide_its_edges() {
        use eeg_billing::NegativpreisRegime as Regime;
        use time::{Duration, format_description::well_known::Rfc3339};
        let (from, to) = super::billing_month_range(2026, 3).unwrap();
        let regime = Regime::Eeg2023Gestaffelt;
        assert_eq!(
            super::adjacent_price_window(regime, from).unwrap(),
            Duration::HOUR
        );
        let (january, _) = super::billing_month_range(2026, 1).unwrap();
        assert_eq!(
            super::adjacent_price_window(regime, january).unwrap(),
            Duration::hours(2)
        );
        let mut feed = Vec::new();
        let mut prices = Vec::new();
        let mut t = from - Duration::HOUR;
        while t < to + Duration::HOUR {
            let in_month = (from..to).contains(&t);
            if in_month {
                feed.push(iv(&t.format(&Rfc3339).unwrap(), "2.5"));
            }
            // The preceding hour closes the first run; the following one qualifies the last.
            let negative = (from..from + Duration::HOUR).contains(&t) || t >= to - Duration::HOUR;
            prices.push((t, if negative { dec!(-1) } else { dec!(1) }));
            t += Duration::minutes(15);
        }
        let calculate = |p| super::monthly_price_overlay(&feed, p, regime, from, to);
        let expected = calculate(prices.clone()).unwrap();
        assert_eq!(
            (
                expected.negative_quarter_hours,
                expected.kwh_during_negative
            ),
            (4, dec!(10))
        );
        prices.push((to + Duration::HOUR, dec!(0)));
        prices.push((to + Duration::HOUR, dec!(-1)));
        assert_eq!(calculate(prices.clone()).unwrap(), expected);
        prices.push((to, dec!(-1)));
        assert!(calculate(prices.clone()).is_err());
        prices.retain(|(at, _)| *at != to);
        assert!(calculate(prices).is_err());
    }

    #[test]
    fn priced_feed_in_requires_one_elapsed_quarter() {
        let start = datetime!(2026-10-25 00:45 UTC);
        let prices = vec![(start, dec!(-1))];
        let calculate = |end: Option<&str>| {
            let reading = FeedInInterval {
                start: "2026-10-25T02:45:00+02:00".to_owned(),
                end: end.map(str::to_owned),
                kwh: "4".to_owned(),
            };
            super::monthly_price_overlay(
                &[reading],
                prices.clone(),
                eeg_billing::NegativpreisRegime::Solarspitzen,
                start,
                start + time::Duration::HOUR,
            )
        };
        for end in [
            None,
            Some("bad"),
            Some("2026-10-25T00:45:00Z"),
            Some("2026-10-25T00:50:00Z"),
            Some("2026-10-25T01:45:00Z"),
        ] {
            assert!(calculate(end).is_err(), "{end:?}");
        }
        let result = calculate(Some("2026-10-25T02:00:00+01:00")).unwrap();
        assert_eq!(
            (result.negative_quarter_hours, result.kwh_during_negative),
            (1, dec!(4))
        );
    }

    #[test]
    fn ambiguous_or_missing_spot_evidence_cannot_produce_a_total() {
        let start = datetime!(2026-06-01 00:00 UTC);
        let price = (start, dec!(-1));
        let reading = || iv("2026-06-01T00:00:00Z", "10");
        for (readings, prices, reason) in [
            (vec![], vec![price], "No feed-in"),
            (vec![reading()], vec![], "Missing spot price"),
            (
                vec![reading()],
                vec![price, price],
                "Overlapping spot prices",
            ),
            (
                vec![reading()],
                vec![price, (start, dec!(1))],
                "Overlapping spot prices",
            ),
            (vec![reading(), reading()], vec![price], "Duplicate feed-in"),
            (
                vec![iv("invalid", "10")],
                vec![price],
                "Invalid feed-in start",
            ),
            (
                vec![iv("2026-06-01T00:01:00Z", "10")],
                vec![price],
                "Invalid feed-in quarter",
            ),
            (
                vec![iv("2026-06-01T00:00:00Z", "bad")],
                vec![price],
                "Invalid feed-in kWh",
            ),
        ] {
            let error = priced_feed_in_intervals(&readings, &prices).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn feed_in_retains_the_exact_price_at_the_same_instant() {
        let prices = [
            (datetime!(2026-06-01 00:30 UTC), dec!(-0.012345)),
            (datetime!(2026-06-01 00:00 UTC), dec!(0)),
            (datetime!(2026-06-01 00:15 UTC), dec!(0.000001)),
        ];
        let feed = [
            iv("2026-06-01T02:00:00+02:00", "10"),
            iv("2026-06-01T00:15:00Z", "11"),
            iv("2026-06-01T00:30:00Z", "12.5"),
        ];
        let nonnegative = priced_feed_in_intervals(&feed[..2], &prices).unwrap();
        assert_eq!(
            eeg_billing::derive_negativpreis(
                &nonnegative,
                eeg_billing::NegativpreisRegime::Solarspitzen
            ),
            Ok(eeg_billing::NegativpreisResult::default())
        );
        let missing = priced_feed_in_intervals(&feed, &prices[1..]).unwrap_err();
        assert!(missing.to_string().contains("Missing spot price"));
        let lifted = priced_feed_in_intervals(&feed, &prices).unwrap();
        let actual: Vec<_> = lifted
            .iter()
            .map(|iv| iv.spot_price.as_ct_per_kwh())
            .collect();
        assert_eq!(actual, [dec!(0), dec!(0.000001), dec!(-0.012345)]);
        let result = eeg_billing::derive_negativpreis(
            &lifted,
            eeg_billing::NegativpreisRegime::Solarspitzen,
        )
        .unwrap();
        assert_eq!(
            (result.negative_quarter_hours, result.kwh_during_negative),
            (1, dec!(12.5))
        );
    }
}
