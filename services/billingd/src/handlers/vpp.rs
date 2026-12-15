//! § 41e EnWG VPP dispatch settlement — the manual endpoint and the
//! `de.mako.vpp.dispatch.confirmed` auto-settlement webhook.
//!
//! Both produce a **Gutschrift**: the flexibility provider delivered the
//! energy, the aggregator owes the remuneration, and the aggregator writes the
//! document (§ 14 Abs. 2 Satz 2 UStG Gutschriftverfahren).

use super::*;
use crate::pg::DispatchReceipt;
use mako_service::ApiError;

// ── § 41e EnWG dispatch settlement (Art. 17 RL (EU) 2019/944) ─────────────────

/// One confirmed dispatch event for VPP settlement billing.
///
/// Source: WiM Steuerungsauftrag IFTSTA confirmation (PID 21039) or equivalent
/// VPP aggregator dispatch confirmation.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VppDispatchEvent {
    /// UTC dispatch start — ISO-8601 e.g. `"2026-01-15T10:00:00Z"`.
    pub start_utc: String,
    /// UTC dispatch end — ISO-8601 e.g. `"2026-01-15T10:15:00Z"`.
    pub end_utc: String,
    /// Actual flexibility delivered in kWh (positive = load reduction; negative = load increase).
    #[schema(value_type = String, format = "decimal")]
    pub flexibility_kwh: rust_decimal::Decimal,
    /// IFTSTA process UUID from makod (for §20 audit trail).
    pub process_id: Option<String>,
    /// Stable dispatch transaction ID shared with the auto-settlement webhook.
    #[schema(pattern = r"\S")]
    pub tx_id: String,
}

/// Request body for `POST /api/v1/billing/vpp/{vpp_id}`.
///
/// `vpp_id` is the operator-assigned virtual power plant identifier
/// (typically the SR-ID of the `SteuerbareRessource` portfolio in `marktd`).
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VppBillingRequest {
    /// Aggregator MP-ID — the party issuing the Gutschrift.
    pub lf_mp_id: String,
    /// MaLo-ID of the VPP aggregation point (or primary resource).
    pub malo_id: String,
    /// Billing period start (`YYYY-MM-DD`).
    pub period_from: String,
    /// Billing period end (`YYYY-MM-DD`).
    pub period_to: String,
    /// Capacity price EUR/kWh (agreed in VPP contract or dynamic market price).
    #[schema(value_type = String, format = "decimal")]
    pub capacity_price_eur_per_kwh: rust_decimal::Decimal,
    /// All confirmed dispatch events in the billing period.
    pub dispatch_events: Vec<VppDispatchEvent>,
    /// Override the settlement's number. Absent — the normal case — takes the
    /// next number of the tenant's `VG` (Gutschrift) series.
    #[serde(default)]
    pub rechnungsnummer: Option<String>,
}

/// The `category` a § 41e settlement is recorded and taxed under.
const VPP_CATEGORY: &str = "VPP";

/// The Umsatzsteuer rate of a § 41e settlement period.
///
/// Resolved through [`BillingdConfig::try_regulatory_rates_for_period`], the
/// one source every other billing path uses, so neither a request body nor a
/// contract states the tax on the Gutschrift. A period straddling a USt
/// Stichtag has no single correct rate and is refused with its Stichtage.
pub(crate) fn vpp_mwst_rate(
    cfg: &BillingdConfig,
    period_from: time::Date,
    period_to: time::Date,
) -> Result<rust_decimal::Decimal, crate::config::StraddlesRateBoundary> {
    cfg.try_regulatory_rates_for_period(VPP_CATEGORY, period_from, period_to, None)
        .map(|r| r.mwst_rate)
}

/// `POST /api/v1/billing/vpp/{vpp_id}` — settle a period of VPP dispatches.
///
/// One credit position per confirmed dispatch event, one Gutschrift for the
/// period. The webhook below settles per dispatch instead; this endpoint is the
/// manual and back-fill path.
///
/// ## Calculation
///
/// ```text
/// DispatchCredit_eur = flexibility_kwh × capacity_price_eur_per_kwh
/// Total_netto        = −Σ DispatchCredit_eur      (the aggregator owes it)
/// MwSt               = Total_netto × mwst_rate
/// Total_brutto       = Total_netto + MwSt
/// ```
///
/// ## Direction
///
/// The document is a **Gutschrift** (§ 14 Abs. 2 Satz 2 UStG Gutschriftverfahren):
/// the flexibility provider delivered the energy, the aggregator owes the
/// remuneration, and the aggregator writes the document. Totals are therefore
/// negative from the aggregator's side — the same shape as an EEG feed-in
/// settlement.
///
/// ## CloudEvent emitted
///
/// `de.mako.vpp.settlement.berechnet` (type) — consumed by ERP/DSO settlement systems.
///
/// ## Regulatory basis
///
/// § 41e EnWG (Verträge zwischen Aggregatoren und Betreibern einer Erzeugungsanlage
/// oder Letztverbrauchern), transposing Art. 17 RL (EU) 2019/944 (demand response
/// through aggregation). The remuneration itself is contractual; §41e governs the
/// contract's form and the data the provider may demand.
fn dispatch_identifier(value: &serde_json::Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512)
}

struct Delivery<'a> {
    tenant: &'a str,
    source: &'a str,
    id: &'a str,
    tx_id: &'a str,
    digest: String,
}

impl Delivery<'_> {
    /// Bind the delivery to its dispatch in the transaction that records the outcome.
    async fn bind(&self, tx: &mut sqlx::PgConnection) -> Result<(), ApiError> {
        let inserted = sqlx::query(
            "INSERT INTO vpp_deliveries (tenant, event_source, event_id, tx_id, data_digest)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(self.tenant)
        .bind(self.source)
        .bind(self.id)
        .bind(self.tx_id)
        .bind(&self.digest)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::internal)?;
        if inserted.rows_affected() == 0 {
            let same: bool = sqlx::query_scalar(
                "SELECT tx_id = $4 AND data_digest = $5 FROM vpp_deliveries
                 WHERE tenant = $1 AND event_source = $2 AND event_id = $3",
            )
            .bind(self.tenant)
            .bind(self.source)
            .bind(self.id)
            .bind(self.tx_id)
            .bind(&self.digest)
            .fetch_one(tx)
            .await
            .map_err(ApiError::internal)?;
            if !same {
                return Err(ApiError::conflict(
                    "delivery already identifies different dispatch data",
                )
                .with_code("dispatch_delivery_conflict"));
            }
        }
        Ok(())
    }

    async fn record(&self, pool: &sqlx::PgPool, receipt: DispatchReceipt) -> Result<(), ApiError> {
        let mut tx = pool.begin().await.map_err(ApiError::internal)?;
        crate::pg::record_vpp_dispatch(&mut *tx, self.tx_id, self.tenant, receipt)
            .await
            .map_err(ApiError::internal)?;
        self.bind(&mut tx).await?;
        tx.commit().await.map_err(ApiError::internal)
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/billing/vpp/{vpp_id}",
    tag = "vpp",
    params(
        ("vpp_id" = String, Path, description = "The VPP's Marktlokation"),
    ),
    request_body = VppBillingRequest,
    responses(
        (status = 201, description = "The § 41e Gutschrift", body = serde_json::Value),
        (status = 400, description = "Malformed dispatch", body = crate::openapi::Problem),
        (status = 403, description = "Cedar `settle-flexibility` refused", body = crate::openapi::Problem),
        (status = 409, description = "A concurrent settlement claimed a dispatch, or the number is in use", body = crate::openapi::Problem),
        (status = 422, description = "Well-formed, but it cannot be billed as asked — the code names the rule", body = crate::openapi::Problem),
        (status = 502, description = "An upstream service the calculation reads did not answer", body = crate::openapi::Problem),
    )
)]
pub async fn post_vpp_billing(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(vpp_id): Path<String>,
    Json(req): Json<VppBillingRequest>,
) -> BillingResult<impl IntoResponse> {
    use rust_decimal::Decimal;

    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "settle-flexibility", &cfg.tenant)?;

    if req.dispatch_events.is_empty() {
        return Err(BillingError::bad_request(
            "NO_DISPATCH_EVENTS",
            "VPP billing requires at least one dispatch event",
        ));
    }

    let (period_from, period_to) = parse_period(&req.period_from, &req.period_to)?;

    // Before anything is read or priced: a straddling period has no rate.
    let mwst_rate = vpp_mwst_rate(cfg, period_from, period_to)?;

    // Dispatches already settled — by an earlier run of this endpoint or by the
    // auto-settlement webhook — are excluded before anything is priced.
    let mut seen = std::collections::HashSet::new();
    for ev in &req.dispatch_events {
        if ev.tx_id.trim().is_empty() || !seen.insert(&ev.tx_id) {
            return Err(BillingError::unprocessable(
                "INVALID_DISPATCH_ID",
                "each dispatch requires a distinct, nonempty tx_id",
            ));
        }
    }
    let stated_tx_ids: Vec<_> = req
        .dispatch_events
        .iter()
        .map(|ev| ev.tx_id.clone())
        .collect();
    let already_settled = crate::pg::settled_vpp_dispatches(&pool, &cfg.tenant, &stated_tx_ids)
        .await
        .map_err(BillingError::Internal)?;

    // ── Positions from dispatch events, through the engine ────────────────────
    // Every event becomes a BillingPosition; VAT, steuerbetraege and traces come
    // from the same machinery as every other invoice.
    let mut positions: Vec<(String, BillingPosition)> =
        Vec::with_capacity(req.dispatch_events.len());
    let mut settled_now: Vec<String> = Vec::new();
    let mut total_flex_kwh = Decimal::ZERO;
    // Load-increase (negative flexibility) dispatches are not remunerated on
    // this capacity-price model, but dropping them without trace makes a
    // settlement silently smaller than the dispatch log. Count and report them.
    let mut skipped_non_positive = 0usize;
    let mut skipped_duplicate = 0usize;
    for ev in &req.dispatch_events {
        if already_settled.contains(&ev.tx_id) {
            skipped_duplicate += 1;
            continue;
        }
        if ev.flexibility_kwh <= Decimal::ZERO {
            skipped_non_positive += 1;
            continue;
        }
        total_flex_kwh += ev.flexibility_kwh;
        settled_now.push(ev.tx_id.clone());
        positions.push((
            ev.tx_id.clone(),
            vpp_dispatch_position(
                format!("VPP Dispatch {} bis {}", ev.start_utc, ev.end_utc),
                ev.flexibility_kwh,
                req.capacity_price_eur_per_kwh,
            )?,
        ));
    }

    if positions.is_empty() {
        return Err(BillingError::unprocessable_with(
            "NOTHING_TO_SETTLE",
            "no billable dispatch remains: every event was already settled or carries \
             zero/negative flexibility",
            serde_json::json!({
                "skipped_already_settled": skipped_duplicate,
                "skipped_non_positive": skipped_non_positive,
            }),
        ));
    }
    if skipped_non_positive > 0 || skipped_duplicate > 0 {
        tracing::warn!(
            %vpp_id,
            malo_id = %req.malo_id,
            skipped_non_positive,
            skipped_duplicate,
            billed_events = positions.len(),
            "billingd VPP: events excluded from this settlement"
        );
    }

    let billed_events = positions.len();
    let rechnungsnummer = next_rechnungsnummer(
        &pool,
        &cfg.tenant,
        series::CREDIT,
        req.rechnungsnummer.as_deref(),
        period_from,
    )
    .await?;

    let attrs = vec![
        zusatz_attribut("mako:vpp_id", serde_json::json!(vpp_id)),
        zusatz_attribut(
            "mako:total_flexibility_kwh",
            serde_json::json!(total_flex_kwh.to_string()),
        ),
        zusatz_attribut(
            "mako:dispatch_event_count",
            serde_json::json!(billed_events.to_string()),
        ),
        zusatz_attribut(
            "mako:dispatch_process_ids",
            serde_json::json!(
                req.dispatch_events
                    .iter()
                    .filter_map(|ev| ev.process_id.as_deref())
                    .collect::<Vec<_>>()
            ),
        ),
    ];
    // The §41e settlement is issued against the prosumer behind the MaLo, so the
    // ordinary BG-7 lookup resolves the right party. Resolved **before** the
    // document is built: `build_vpp_settlement` returns the BO4E `Rechnung` as
    // JSON, and a recipient attached afterwards would never reach it.
    let buyer = vpp_buyer(&deps, &req.malo_id).await;
    let (invoice, rechnung_json, rated_charges) = build_vpp_settlement(
        &cfg.tenant,
        &format!("VPP_{vpp_id}"),
        &req.malo_id,
        &req.lf_mp_id,
        rechnungsnummer.clone(),
        period_from,
        period_to,
        mwst_rate,
        positions,
        attrs,
        buyer
            .as_ref()
            .map(crate::clients::Rechnungsempfaenger::as_context_party),
    )?;
    let total_netto = invoice.netto_eur;
    let total_brutto = invoice.brutto_eur;

    // VPP settlement row, its ledger claims and its `de.mako.vpp.settlement.berechnet`
    // outbox event commit atomically, so a settled dispatch can never be
    // persisted without its event or without its idempotency claim.
    let mut tx = pool.begin().await?;
    let record_id = insert_billing_record(
        &mut *tx,
        &crate::pg::NewBillingRecord {
            rated_charges: &rated_charges,
            tenant: &cfg.tenant,
            malo_id: &req.malo_id,
            lf_mp_id: &req.lf_mp_id,
            product_code: &format!("VPP_{vpp_id}"),
            category: VPP_CATEGORY,
            rechnungsnummer: &rechnungsnummer,
            period_from,
            period_to,
            rechnung_json: &rechnung_json,
            total_netto_eur: total_netto,
            total_brutto_eur: total_brutto,
            steuerzeilen: &crate::steuerzeilen::aus_rechnung(&invoice),
            due_on: None,
        },
    )
    .await
    .map_err(crate::error::BillingError::from)?;
    settled_now.sort_unstable();
    for tx_id in &settled_now {
        if !crate::pg::record_vpp_dispatch(
            &mut *tx,
            tx_id,
            &cfg.tenant,
            DispatchReceipt::Settled(record_id),
        )
        .await
        .map_err(BillingError::Internal)?
        {
            return Err(BillingError::conflict(
                "DISPATCH_ALREADY_SETTLED",
                "a concurrent settlement claimed a dispatch; retry the batch",
            ));
        }
    }
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("billingd", &cfg.tenant),
        &vpp_id,
        &crate::events::VppSettlement::Manual {
            record_id: record_id.to_string(),
            vpp_id: &vpp_id,
            malo_id: &req.malo_id,
            lf_mp_id: &req.lf_mp_id,
            total_flexibility_kwh: total_flex_kwh.to_string(),
            total_netto_eur: total_netto.to_string(),
            total_brutto_eur: total_brutto.to_string(),
            dispatch_count: billed_events,
            rechnung: serde_json::from_value(rechnung_json.clone()).map_err(anyhow::Error::from)?,
        },
    )
    .map_err(anyhow::Error::from)?;
    issue_record(&mut tx, cfg, record_id, &ce).await?;
    crate::einvoice::store(&mut tx, record_id, &invoice, cfg, &req.malo_id).await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "record_id": record_id,
            "vpp_id": vpp_id,
            "malo_id": req.malo_id,
            "rechnungsnummer": rechnungsnummer,
            "period_from": period_from.to_string(),
            "period_to": period_to.to_string(),
            "dispatch_count": req.dispatch_events.len(),
            "billed_dispatch_count": billed_events,
            // Stated so the caller can reconcile the settlement against its
            // dispatch log rather than wondering where the difference went.
            "skipped_already_settled": skipped_duplicate,
            "skipped_non_positive_events": skipped_non_positive,
            "total_flexibility_kwh": total_flex_kwh.to_string(),
            "total_netto_eur": total_netto.to_string(),
            "total_brutto_eur": total_brutto.to_string(),
            "mwst_eur": invoice.mwst_eur.to_string(),
            "rechnung": rechnung_json,
        })),
    ))
}

// ── Auto-settlement webhook ───────────────────────────────────────────────────

/// Which legal instrument a confirmed Steuerungsauftrag belongs to.
///
/// § 14a EnWG netzorientierte Steuerung and § 41e flexibility dispatch reach the
/// MSB as the *same* WiM Steuerungsauftrag, and one
/// SteuerbareRessource can be subject to both. Only the sender separates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// The contracted Aggregator called the flexibility it pays for
    /// (§ 41e EnWG, Art. 17 RL (EU) 2019/944) — settle it.
    Sect41eDelivery,
    /// Somebody else ordered the Steuerung — the Netzbetreiber dimming a
    /// controllable load under § 14a EnWG. Its compensation is a reduced
    /// Netzentgelt (Modul 1/2/3), not a Gutschrift from the aggregator, so
    /// settling it here would pay for flexibility nobody dispatched and
    /// compensate one curtailment twice.
    Sect14aGridIntervention,
}

/// Decide [`Disposition`] from the dispatch's sender and the contracted
/// aggregator.
///
/// An **absent** `sender_mp_id` is a grid intervention, not a delivery: a
/// payment needs positive evidence that the party being paid is the party that
/// dispatched, and a missing field is not that.
pub(crate) fn disposition(sender_mp_id: &str, aggregator_mp_id: &str) -> Disposition {
    if !sender_mp_id.is_empty() && sender_mp_id == aggregator_mp_id {
        Disposition::Sect41eDelivery
    } else {
        Disposition::Sect14aGridIntervention
    }
}

/// `POST /api/v1/webhooks/vpp-dispatch`
///
/// **Dispatch-confirmed auto-settlement.**
///
/// Receives `de.mako.vpp.dispatch.confirmed` CloudEvents emitted by `makod` when the
/// MSB sends a positive `EndantwortPositiv` for a WiM Steuerungsauftrag
/// and writes one Gutschrift per dispatch against the
/// §41e Aggregatorvertrag in force **on the day the dispatch executed** —
/// `vertragd` owns that contract; billingd keeps no copy.
///
/// ## Idempotency
///
/// Each `tx_id` is recorded in `vpp_dispatch_ledger` **inside the settlement
/// transaction**, so a dispatch is settled exactly once and a redelivery
/// returns `202 Accepted` without re-settling. That ledger is also why
/// per-dispatch records are exempt from `br_unique_original`: a portfolio is
/// dispatched several times a day, and a one-row-per-period index cannot
/// express that.
///
/// ## HMAC verification
///
/// When `[inbound_webhook_secret]` is configured in `billingd.toml`, the
/// `webhook-signature` header is verified, together with the `webhook-timestamp`
/// freshness that stops a captured request replaying.  Requests with
/// invalid or missing signatures are rejected with `401 Unauthorized`.
///
/// ## Auto-billing disabled
///
/// When `vpp_auto_billing = false` in config (the default), the webhook accepts
/// events and records them in `vpp_dispatch_ledger` but does **not** generate a
/// `Rechnung`.  The manual `POST /api/v1/billing/vpp/{vpp_id}` endpoint remains
/// available.
///
/// ## CloudEvent data schema
///
/// ```json
/// {
///   "tx_id":               "abc123",
///   "location_id":         "C0001234567890",
///   "location_type":       "sr",
///   "execution_time_from": "2026-01-15T10:00:00Z",
///   "execution_time_until": "2026-01-15T10:15:00Z",
///   "max_power_kw":        "11.0",
///   "command_type":        "Konfiguration",
///   "sender_mp_id":        "9900123456789",
///   "produkt_code":        "TX-MODUL2-HT"
/// }
/// ```
///
/// `sender_mp_id` must be the contracted `aggregator_mp_id` for the dispatch to
/// settle. § 14a EnWG and § 41e ride the same Steuerungsauftrag, so the sender
/// is what separates a Netzbetreiber's grid intervention from the aggregator's
/// flexibility call — see step 5b.
///
/// The event carries **no price**, deliberately: what a dispatch is worth is the
/// § 41e Aggregatorvertrag's `capacity_price_eur_per_kwh` in `vertragd`, and a
/// counterparty does not get to state what it is owed.
#[utoipa::path(
    post,
    path = "/api/v1/webhooks/vpp-dispatch",
    tag = "vpp",
    request_body(content = serde_json::Value, description = "A `de.mako.vpp.dispatch.confirmed` CloudEvent, signed per Standard Webhooks"),
    responses(
        (status = 202, description = "Accepted — settled, or recorded as not this aggregator's to settle"),
        (status = 401, description = "The signature does not verify", body = crate::openapi::Problem),
        (status = 400, description = "Invalid event or dispatch identity", body = crate::openapi::Problem),
        (status = 409, description = "Delivery identifies different dispatch data", body = crate::openapi::Problem),
        (status = 422, description = "Event handling metadata, dispatch power or the execution window is missing or invalid", body = crate::openapi::Problem),
        (status = 500, description = "The dispatch ledger could not be read; retry", body = crate::openapi::Problem),
    )
)]
pub async fn post_vpp_webhook(
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let (cfg, vertragd) = (&deps.cfg, &deps.vertragd);
    // ── 1. Standard Webhooks verification ─────────────────────────────────────
    //
    // A dispatch settles money, so a replay is a second Gutschrift. The shared
    // verifier refuses a stale `webhook-timestamp`; a bare signature compare
    // cannot.
    let signed_id = match mako_service::webhook::verify_configured_request(
        cfg.inbound_webhook_secret.as_deref(),
        &headers,
        &body,
    ) {
        Ok(id) => id,
        Err(err) => {
            tracing::warn!(%err, "billingd: vpp-dispatch webhook refused");
            return mako_service::ApiError::from(err).into_response();
        }
    };
    if cfg.inbound_webhook_secret.is_none() {
        tracing::warn!(
            "billingd: inbound_webhook_secret not set — accepting vpp-dispatch webhooks \
             unverified (dev mode)"
        );
    }

    // ── 2. Parse CloudEvent ───────────────────────────────────────────────────
    let event: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return ApiError::bad_request(format!("invalid JSON: {e}")).into_response();
        }
    };
    if event["type"] != mako_events::vpp::DISPATCH_CONFIRMED
        || !mako_service::cloudevent::accepts_handling(&event)
    {
        return ApiError::unprocessable("expected a classified VPP dispatch confirmation")
            .with_code("event_handling_invalid")
            .into_response();
    }
    let data = &event["data"];
    let (Some("1.0"), Some(source), Some(id), Some(tx_id)) = (
        event["specversion"].as_str(),
        dispatch_identifier(&event["source"]),
        dispatch_identifier(&event["id"]),
        dispatch_identifier(&data["tx_id"]),
    ) else {
        return ApiError::bad_request("expected CloudEvents 1.0 source, id and data.tx_id")
            .with_code("invalid_dispatch_identity")
            .into_response();
    };
    if let Err(err) = mako_service::webhook::require_event_id(signed_id.as_ref(), id)
        .and_then(|()| mako_service::webhook::require_event_tenant(&cfg.tenant, &event))
    {
        return err.into_response();
    }
    let delivery = Delivery {
        tenant: &cfg.tenant,
        source,
        id,
        tx_id,
        digest: match crate::nachrechnen::seal(data) {
            Ok(value) => value,
            Err(error) => return ApiError::internal(error).into_response(),
        },
    };

    // ── 3. Idempotency check ───────────────────────────────────────────────────
    match crate::pg::is_vpp_dispatch_processed(&pool, tx_id, &cfg.tenant).await {
        Ok(true) => {
            if let Err(e) = delivery.record(&pool, DispatchReceipt::Excluded).await {
                return e.into_response();
            }
            return StatusCode::ACCEPTED.into_response();
        }
        Ok(false) => {}
        Err(e) => {
            // Fail closed: proceeding without the ledger answer risks billing
            // the same dispatch twice. The sender retries on 5xx.
            tracing::error!(tx_id, error = %e, "billingd: vpp_dispatch_ledger check failed");
            return ApiError::internal(e).into_response();
        }
    }

    // ── 4. Extract dispatch metadata ──────────────────────────────────────────
    let location_id = data
        .get("location_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let location_type = data
        .get("location_type")
        .and_then(|v| v.as_str())
        .unwrap_or("sr");
    let execution_time_from = data
        .get("execution_time_from")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    // Who ordered the Steuerung. §14a and §41e ride the same wire.
    let sender_mp_id = data
        .get("sender_mp_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();

    // Only SR-IDs are currently supported for VPP contract lookup.
    // NeLo-IDs (grid constraint redispatch) use a different billing flow.
    if location_type != "sr" {
        tracing::debug!(
            tx_id,
            location_type,
            "billingd: vpp-dispatch webhook — skipping non-SR location"
        );
        if let Err(e) = delivery.record(&pool, DispatchReceipt::Excluded).await {
            return e.into_response();
        }
        return StatusCode::ACCEPTED.into_response();
    }

    // ── 5. Look up active VPP contract ────────────────────────────────────────
    // The contract is selected by the day the dispatch was *executed*, not the
    // day this webhook happens to be processed. Selecting by "today" meant a
    // replayed or delayed event could bill under a different contract version
    // than the one in force when the flexibility was actually delivered.
    let Ok(start) = time::OffsetDateTime::parse(
        execution_time_from,
        &time::format_description::well_known::Rfc3339,
    ) else {
        return dispatch_evidence_error("execution_time_from must be an RFC 3339 timestamp")
            .into_response();
    };
    let dispatch_date = mako_fristen::berlin_date(start);
    let contract = match vertragd
        .get_aggregatorvertrag(&location_id, dispatch_date)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            tracing::warn!(
                tx_id,
                sr_id = %location_id,
                "billingd: vpp-dispatch — no Aggregatorvertrag in force; cannot auto-bill"
            );
            if let Err(e) = delivery.record(&pool, DispatchReceipt::Excluded).await {
                return e.into_response();
            }
            return StatusCode::ACCEPTED.into_response();
        }
        Err(e) => {
            // vertragd unreachable: do NOT record the tx_id, so the outbox
            // retry can settle it once vertragd is back. Recording here would
            // consume the idempotency key and silently drop the dispatch.
            tracing::error!(tx_id, error = %e, "billingd: Aggregatorvertrag lookup failed");
            return ApiError::internal(e).into_response();
        }
    };

    // ── 5b. Only the aggregator's own dispatch is a § 41e delivery ────────────
    //
    // § 14a EnWG netzorientierte Steuerung and § 41e flexibility dispatch reach
    // the MSB as the *same* WiM Steuerungsauftrag (ORDERS/ORDRSP),
    // and a SteuerbareRessource can be subject to both. What separates them is
    // who sent it: the Netzbetreiber dimming a controllable load under § 14a, or
    // the Aggregator calling the flexibility it contracted under § 41e /
    // Art. 17 RL (EU) 2019/944.
    //
    // They are compensated on different legal bases and by different parties. A
    // § 14a intervention is answered by a reduced Netzentgelt (Modul 1/2/3),
    // which `billingd` prices on the network-charge side; paying the
    // `capacity_price_eur_per_kwh` for it as well would credit the aggregator
    // for flexibility it never dispatched and compensate the customer twice for
    // one curtailment.
    //
    // The dispatch is still recorded, so the idempotency key is consumed and the
    // § 14a audit trail keeps it.
    if disposition(&sender_mp_id, &contract.aggregator_mp_id)
        == Disposition::Sect14aGridIntervention
    {
        tracing::info!(
            tx_id,
            sr_id = %location_id,
            sender_mp_id = %sender_mp_id,
            aggregator_mp_id = %contract.aggregator_mp_id,
            "billingd: vpp-dispatch — sender is not the contracted Aggregator; \
             recording as a § 14a Steuerung, not settling it under § 41e"
        );
        if let Err(e) = delivery.record(&pool, DispatchReceipt::Excluded).await {
            return e.into_response();
        }
        return StatusCode::ACCEPTED.into_response();
    }

    // ── 6. Check vpp_auto_billing flag ────────────────────────────────────────
    if !cfg.vpp_auto_billing {
        tracing::info!(
            tx_id,
            vpp_id = %contract.vpp_id,
            "billingd: vpp-dispatch — auto-billing disabled; recording dispatch only"
        );
        if let Err(e) = delivery
            .record(&pool, DispatchReceipt::AwaitingManualSettlement)
            .await
        {
            return e.into_response();
        }
        return StatusCode::ACCEPTED.into_response();
    }

    let execution_time_until = data
        .get("execution_time_until")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let flexibility_kwh = match dispatch_energy(
        data.get("max_power_kw").and_then(|v| v.as_str()),
        start,
        execution_time_until,
    ) {
        Ok(kwh) => kwh,
        Err(error) => return error.into_response(),
    };

    if flexibility_kwh <= rust_decimal::Decimal::ZERO {
        tracing::warn!(
            tx_id,
            "billingd: vpp-dispatch — zero flexibility; no billing"
        );
        if let Err(e) = delivery.record(&pool, DispatchReceipt::Excluded).await {
            return e.into_response();
        }
        return StatusCode::ACCEPTED.into_response();
    }

    // ── 8. Build and run the VPP settlement ───────────────────────────────────
    // Settlement period = the calendar day the dispatch executed — the same day
    // the contract above was selected by. Several dispatches legitimately settle
    // within one day, so these records are exempt from `br_unique_original`;
    // `vpp_dispatch_ledger` is their idempotency guard and the per-tx
    // Rechnungsnummer keeps § 14 Abs. 4 Nr. 4 UStG satisfied.
    let period_from = dispatch_date;
    let period_to = period_from;

    // One Berlin day lies inside one USt regime, so the refusal cannot fire
    // here; if it did, the dispatch stays unrecorded and is answered with the
    // Stichtage rather than settled at a guessed rate.
    let mwst_rate = match vpp_mwst_rate(cfg, period_from, period_to) {
        Ok(rate) => rate,
        Err(e) => {
            tracing::error!(tx_id, error = %e, "billingd: vpp-dispatch — no single VAT rate");
            return BillingError::from(e).into_response();
        }
    };

    // From the tenant's `VG` (Gutschrift) series, like the manual path. The old
    // `VPP-{vpp}-{date}-{tx-prefix}` string was einmalig only as long as no two
    // transaction ids of a day shared their first eight characters.
    let rechnungsnummer = match crate::pg::allocate_rechnungsnummer(
        &pool,
        &cfg.tenant,
        crate::handlers::series::CREDIT,
        period_from.year(),
    )
    .await
    {
        Ok(nr) => nr,
        Err(e) => {
            tracing::error!(tx_id, error = %e, "billingd: could not allocate a Rechnungsnummer");
            return ApiError::internal(e).into_response();
        }
    };

    // One credit position through the engine's canonical path — VAT,
    // steuerbetraege and the trace come from the same machinery as every other
    // document.
    let pos = match vpp_dispatch_position(
        format!(
            "VPP Dispatch {} bis {} (SR: {})",
            execution_time_from, execution_time_until, location_id
        ),
        flexibility_kwh,
        contract.capacity_price_eur_per_kwh,
    ) {
        Ok(position) => position,
        Err(error) => return BillingError::from(error).into_response(),
    };

    let attrs = vec![
        zusatz_attribut("mako:vpp_id", serde_json::json!(contract.vpp_id.clone())),
        zusatz_attribut("mako:tx_id", serde_json::json!(tx_id)),
        zusatz_attribut("mako:sr_id", serde_json::json!(location_id.clone())),
        zusatz_attribut(
            "mako:flexibility_kwh",
            serde_json::json!(flexibility_kwh.to_string()),
        ),
    ];
    // Resolved before the build, for the same reason as above.
    let buyer = vpp_buyer(&deps, &contract.malo_id).await;
    let (invoice, rechnung_json, rated_charges) = match build_vpp_settlement(
        &cfg.tenant,
        &format!("VPP_{}", contract.vpp_id),
        &contract.malo_id,
        &contract.aggregator_mp_id,
        rechnungsnummer.clone(),
        period_from,
        period_to,
        mwst_rate,
        vec![(tx_id.to_string(), pos)],
        attrs,
        buyer
            .as_ref()
            .map(crate::clients::Rechnungsempfaenger::as_context_party),
    ) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(tx_id, error = %e, "billingd: vpp invoice build failed");
            return ApiError::internal(e).into_response();
        }
    };
    let position_netto = invoice.netto_eur;
    let total_brutto = invoice.brutto_eur;

    // The invoice, dispatch, delivery and outbox must commit together.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::error!(tx_id, error = %e, "billingd: vpp auto-billing tx begin failed");
            return ApiError::internal(e).into_response();
        }
    };
    let record_id = match insert_billing_record(
        &mut *tx,
        &crate::pg::NewBillingRecord {
            rated_charges: &rated_charges,
            tenant: &cfg.tenant,
            malo_id: &contract.malo_id,
            lf_mp_id: &contract.aggregator_mp_id,
            product_code: &format!("VPP_{}", contract.vpp_id),
            category: VPP_CATEGORY,
            rechnungsnummer: &rechnungsnummer,
            period_from,
            period_to,
            rechnung_json: &rechnung_json,
            total_netto_eur: position_netto,
            total_brutto_eur: total_brutto,
            steuerzeilen: &crate::steuerzeilen::aus_rechnung(&invoice),
            due_on: None,
        },
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(tx_id, error = %e, "billingd: vpp auto-billing insert failed");
            return ApiError::internal(e).into_response();
        }
    };

    // Idempotency ledger — inside the tx, so a re-delivered dispatch cannot be
    // billed twice and a ledger failure fails the whole settlement closed.
    match crate::pg::record_vpp_dispatch(
        &mut *tx,
        tx_id,
        &cfg.tenant,
        DispatchReceipt::Settled(record_id),
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => return StatusCode::ACCEPTED.into_response(),
        Err(e) => return ApiError::internal(e).into_response(),
    }

    if let Err(e) = delivery.bind(&mut tx).await {
        return e.into_response();
    }

    // ── 9. Enqueue de.mako.vpp.settlement.berechnet ────────────────────────────────
    // The VPP dispatch subscriber keys on `de.mako.vpp.settlement.berechnet`, so the
    // event carries that type directly (never the Rechnung helper's type).
    {
        let rechnung = match serde_json::from_value(rechnung_json) {
            Ok(document) => document,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        let ce = match mako_service::CloudEvent::typed(
            mako_service::source("billingd", &cfg.tenant),
            &contract.vpp_id,
            &crate::events::VppSettlement::Auto {
                record_id: record_id.to_string(),
                vpp_id: &contract.vpp_id,
                malo_id: &contract.malo_id,
                aggregator_mp_id: &contract.aggregator_mp_id,
                tx_id,
                sr_id: &location_id,
                flexibility_kwh: flexibility_kwh.to_string(),
                total_netto_eur: position_netto.to_string(),
                total_brutto_eur: total_brutto.to_string(),
                rechnung,
            },
        ) {
            Ok(event) => event,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        if let Err(e) = issue_record(&mut tx, cfg, record_id, &ce).await {
            tracing::error!(tx_id, error = %e, "billingd: vpp settlement issuance failed");
            return ApiError::internal(e).into_response();
        }
    }
    if let Err(e) =
        crate::einvoice::store(&mut tx, record_id, &invoice, cfg, &contract.malo_id).await
    {
        tracing::error!(%record_id, error = ?e, "billingd: attach en16931 model failed");
        return ApiError::internal(e).into_response();
    }
    if let Err(e) = tx.commit().await {
        tracing::error!(tx_id, error = %e, "billingd: vpp auto-billing commit failed");
        return ApiError::internal(e).into_response();
    }

    tracing::info!(
        tx_id,
        %record_id,
        vpp_id = %contract.vpp_id,
        malo_id = %contract.malo_id,
        flexibility_kwh = %flexibility_kwh,
        total_brutto = %total_brutto,
        "billingd: VPP dispatch auto-billed"
    );

    StatusCode::ACCEPTED.into_response()
}

/// The BG-7 buyer for a § 41e settlement, best-effort.
///
/// The VPP paths assemble their document from dispatch events instead of running
/// a period through `dispatch_invoice`, so they have no priced invoice to carry
/// the buyer along with.
async fn vpp_buyer(
    deps: &BillingDeps,
    malo_id: &str,
) -> Option<crate::clients::Rechnungsempfaenger> {
    deps.vertragd
        .get_vertrag_by_malo(malo_id)
        .await
        .inspect_err(|e| {
            tracing::warn!(%malo_id, error = %e, "billingd VPP: BG-7 buyer lookup failed");
        })
        .ok()
        .flatten()
        .and_then(|v| v.rechnungsempfaenger)
}

fn dispatch_evidence_error(detail: &str) -> ApiError {
    ApiError::unprocessable(detail).with_code("DISPATCH_EVIDENCE_INVALID")
}

/// Rate only the stated power and elapsed interval of a bounded dispatch.
fn dispatch_energy(
    power: Option<&str>,
    start: time::OffsetDateTime,
    end: &str,
) -> Result<Decimal, ApiError> {
    let power = power
        .and_then(|kw| kw.parse::<Decimal>().ok())
        .ok_or_else(|| dispatch_evidence_error("max_power_kw must be an exact decimal"))?;
    let end = time::OffsetDateTime::parse(end, &time::format_description::well_known::Rfc3339)
        .map_err(|_| {
            dispatch_evidence_error("execution_time_until must be an RFC 3339 timestamp")
        })?;
    let nanos = (end - start).whole_nanoseconds();
    if nanos <= 0 {
        return Err(dispatch_evidence_error(
            "execution_time_until must follow execution_time_from",
        ));
    }
    let seconds = Decimal::from_i128_with_scale(nanos, 9);
    power
        .checked_mul(seconds)
        .and_then(|kw_s| kw_s.checked_div(Decimal::from(3600)))
        .map(|kwh| HalfAwayFromZero.round(kwh, 6))
        .ok_or_else(|| dispatch_evidence_error("dispatch quantity exceeds decimal precision"))
}

#[cfg(test)]
mod disposition_tests {
    use super::{Disposition, disposition};

    const AGGREGATOR: &str = "9900123456789";
    const NETZBETREIBER: &str = "9900000000001";

    /// The aggregator calling its own contracted flexibility is the § 41e case.
    #[test]
    fn the_contracted_aggregator_delivers_under_sect41e() {
        assert_eq!(
            disposition(AGGREGATOR, AGGREGATOR),
            Disposition::Sect41eDelivery
        );
    }

    /// § 14a EnWG and § 41e ride the same Steuerungsauftrag, and one
    /// SteuerbareRessource can carry both. Settling the Netzbetreiber's grid
    /// intervention here would credit the aggregator for flexibility it never
    /// dispatched, on top of the reduced Netzentgelt the customer already gets
    /// for it.
    #[test]
    fn the_netzbetreibers_sect14a_steuerung_is_not_a_delivery() {
        assert_eq!(
            disposition(NETZBETREIBER, AGGREGATOR),
            Disposition::Sect14aGridIntervention
        );
    }

    /// A payment needs positive evidence of who dispatched. An event that names
    /// no sender is not that evidence, whatever the contract says.
    #[test]
    fn an_unnamed_sender_never_settles() {
        assert_eq!(
            disposition("", AGGREGATOR),
            Disposition::Sect14aGridIntervention
        );
        // Not even when the contract itself names no aggregator.
        assert_eq!(disposition("", ""), Disposition::Sect14aGridIntervention);
    }
}

#[cfg(test)]
mod vat_tests {
    use super::vpp_mwst_rate;
    use rust_decimal::dec;
    use time::macros::date;

    #[test]
    fn a_bounded_dispatch_requires_its_own_power_and_interval() {
        use super::dispatch_energy;
        let start = time::macros::datetime!(2026-01-01 00:00 UTC);
        let end = "2026-01-01T00:15:00Z";
        assert_eq!(
            dispatch_energy(Some("11.5"), start, end).unwrap(),
            dec!(2.875)
        );
        assert_eq!(dispatch_energy(Some("0"), start, end).unwrap(), dec!(0));
        for (kw, until) in [
            (None, end),
            (Some("invalid"), end),
            (Some("11"), ""),
            (Some("11"), "2025-12-31T23:59:00Z"),
            (Some("11"), "2026-01-01T00:00:00Z"),
        ] {
            assert!(dispatch_energy(kw, start, until).is_err());
        }
    }

    fn cfg() -> crate::config::BillingdConfig {
        serde_json::from_value(serde_json::json!({
            "database": { "url": "postgres://localhost/x" },
            "tenant": "9900357000004",
            "productd_url": "http://localhost:9080",
            "edmd_url": "http://localhost:8380",
            "marktd_url": "http://localhost:8080"
        }))
        .expect("config parses")
    }

    /// The webhook settles one Berlin day, at that day's statutory rate — a
    /// dispatch in H2/2020 is taxed 16 % (§ 28 Abs. 1 UStG a. F.), not the
    /// configured default.
    #[test]
    fn a_dispatch_day_is_taxed_at_its_own_rate() {
        let c = cfg();
        let day = date!(2020 - 08 - 03);
        assert_eq!(vpp_mwst_rate(&c, day, day).unwrap(), dec!(0.16));
        let day = date!(2026 - 06 - 01);
        assert_eq!(vpp_mwst_rate(&c, day, day).unwrap(), dec!(0.19));
    }

    /// A period straddling a USt Stichtag has no single rate.
    #[test]
    fn a_straddling_settlement_period_is_refused() {
        let err = vpp_mwst_rate(&cfg(), date!(2020 - 12 - 01), date!(2021 - 01 - 31))
            .expect_err("no single rate");
        assert_eq!(err.stichtage, vec![date!(2021 - 01 - 01)]);
    }
}
