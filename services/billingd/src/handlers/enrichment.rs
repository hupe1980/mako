//! Meter auto-enrichment (Gas, Strom, dynamic intervals) and NEHS market-price overlay.

use super::*;

// ── Gas meter auto-enrichment ─────────────────────────────────────────────────

/// Normalize a raw `gasqualitaet` string to its BO4E `Gasqualitaet` wire value.
///
/// Delegates to [`mako_geli_gas::gas_quality::normalize_gasqualitaet`] — the one
/// implementation — and returns `None` for anything BO4E does not define.
///
/// One implementation, because the value is annotated onto an invoice: an
/// unrecognised string would be a `ZusatzAttribut` claiming to be a gas
/// quality.
pub(crate) fn normalize_gasqualitaet(raw: &str) -> Option<&'static str> {
    mako_geli_gas::gas_quality::normalize_gasqualitaet(raw)
}

/// Auto-enrich a `GasMeterInput` with data from `edmd` and `marktd`.
///
/// This is the **Gas billing data pipeline** for `billingd`.  It fills in
/// missing fields using the priority order below, without overriding anything
/// the caller already supplied.
///
/// ## Priority order (highest to lowest)
///
/// | Field | 1st source | 2nd source | Fallback |
/// |---|---|---|---|
/// | `kwh_hs` | caller (`req.gas_meter`) | edmd billing-period | `None` — the caller's `messung_qm3` × factors |
/// | `messung_qm3` | caller only | — | `0` (the engine rejects a volume-less bill) |
/// | `brennwert_kwh_per_qm3` | caller | edmd billing-period | edmd **gas-quality** (PID 13007) → `None` (engine default 10.55) |
/// | `zustandszahl` | caller | edmd billing-period | edmd gas-quality (PID 13007) → `None` (engine default 1.0) |
/// | `spitzenleistung_kw` | caller | edmd billing-period | `None` (no RLM demand charge) |
/// | `zaehlerstand_von/-bis` | caller | edmd billing-period | `None` (§40 Abs. 2 Nr. 6 reading omitted) |
/// | `gasqualitaet` | caller | marktd MaLo fields | `None` (no audit annotation) |
///
/// `edmd` reports gas as energy (`arbeitsmenge_kwh` = kWh_Hs, the DSO's MSCONS
/// conversion already applied) and never as a raw volume, which is why nothing
/// here can fill `messung_qm3` — the m³ path exists for callers holding a
/// customer-read meter value.
///
/// ## Failure handling
///
/// The **annotations** (gas quality, conversion factors) are best-effort: a
/// failure is logged and billing proceeds on the engine's DVGW defaults.
///
/// The **quantity** is not. When the caller supplied neither `kwh_hs` nor a
/// volume, an `edmd` failure leaves both at zero and the invoice comes back
/// carrying the Grundpreis and nothing for the gas — no Arbeitspreis, no
/// Energiesteuer, no BEHG — and looks entirely ordinary. That is the gas twin
/// of the §41a `SECT41A_NO_LASTGANG` defect, so it is returned as an error
/// (`502` for an outage, `422` when edmd simply has no period) rather than
/// billed. The electricity path has always done this
/// ([`resolve_strom_meter`]); gas was the one door left open.
///
/// ## DVGW G 685 / §25 Nr. 4 MessEV compliance
///
/// `brennwert_kwh_per_qm3` × `zustandszahl` converts m³ → kWh_Hs.  The
/// energy-billing engine applies DVGW defaults when both are absent:
/// - brennwert: 10.55 kWh/m³ (German-average H-Gas per DVGW G 685 §5.3)
/// - zustandszahl: 1.0 (pressure/temperature ≈ reference conditions)
///
/// To suppress the engine default and ensure the DSO-published values are
/// always used, operators should verify that MSCONS PID 13007 data is flowing
/// into `edmd` before running billing.
pub(crate) async fn enrich_gas_meter(
    meter: &mut GasMeterInput,
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
    edmd: &EdmdClient,
    marktd: &Arc<mako_markt::marktd_client::MarktdClient>,
) -> BillingResult<()> {
    use crate::clients::{GasBillingPeriod, GasQualityRecord};

    // Track which fields were enriched for structured logging.
    let mut enriched_from_edmd_period = false;
    let mut enriched_from_edmd_quality = false;
    let mut enriched_gq_from_marktd = false;

    // ── Step 1: Energy + conversion factors from edmd billing period ──────────
    // Fetch only when the caller supplied neither a volume nor an energy value.
    // edmd reports gas energy as kWh_Hs (`arbeitsmenge_kwh`, Brennwert already
    // applied by the DSO's MSCONS data) plus the applied conversion factors and
    // the §40 Abs. 2 Nr. 6 register readings.
    if meter.messung_qm3 == rust_decimal::Decimal::ZERO && meter.kwh_hs.is_none() {
        match edmd
            .get_gas_billing_period(malo_id, period_from, period_to)
            .await
        {
            Ok(Some(GasBillingPeriod {
                kwh_hs,
                brennwert_kwh_per_qm3,
                zustandszahl,
                spitzenleistung_kw,
                zaehlerstand_von,
                zaehlerstand_bis,
                is_estimated,
                abgegrenzt,
                coverage_pct,
            })) => {
                meter.kwh_hs = kwh_hs;
                if meter.brennwert_kwh_per_qm3.is_none() {
                    meter.brennwert_kwh_per_qm3 = brennwert_kwh_per_qm3;
                }
                if meter.zustandszahl.is_none() {
                    meter.zustandszahl = zustandszahl;
                }
                if meter.spitzenleistung_kw.is_none() {
                    meter.spitzenleistung_kw = spitzenleistung_kw;
                }
                if meter.zaehlerstand_von.is_none() {
                    meter.zaehlerstand_von = zaehlerstand_von;
                }
                if meter.zaehlerstand_bis.is_none() {
                    meter.zaehlerstand_bis = zaehlerstand_bis;
                }
                meter.is_estimated |= is_estimated;
                meter.abgegrenzt |= abgegrenzt;
                meter.coverage_pct = coverage_pct;
                enriched_from_edmd_period = true;
            }
            Ok(None) => {
                return Err(BillingError::unprocessable(
                    "NO_METER_DATA",
                    format!(
                        "edmd has no gas billing period for MaLo {malo_id} in \
                         {period_from}..{period_to}, and the request supplied neither \
                         kwh_hs nor a volume — the invoice would bill the Grundpreis and \
                         no gas at all"
                    ),
                ));
            }
            Err(e) => return Err(billing_period_refused(&e)),
        }
    }

    // ── Step 2: Abrechnungsbrennwert + Zustandszahl from edmd gas-quality ─────
    // MSCONS PID 13007 (Gasbeschaffenheitsdaten) carries the DSO-published
    // monthly Brennwert and Zustandszahl — more precise than the billing-period
    // summary because it covers the exact billing window.
    // Only fetch when at least one conversion factor is still missing.
    if meter.brennwert_kwh_per_qm3.is_none() || meter.zustandszahl.is_none() {
        match edmd.get_gas_quality(malo_id).await {
            Ok(Some(records)) => {
                // Find the record whose period best covers the billing period.
                // "Best" = latest period_from that still starts ≤ billing period end,
                // ensuring we pick the most recent DSO-published Brennwert.
                let best: Option<&GasQualityRecord> = records
                    .iter()
                    .filter(|q| q.period_from <= period_to && q.period_to >= period_from)
                    .max_by_key(|q| q.period_from);

                if let Some(q) = best {
                    if meter.brennwert_kwh_per_qm3.is_none() {
                        meter.brennwert_kwh_per_qm3 = Some(q.brennwert_kwh_per_m3);
                        enriched_from_edmd_quality = true;
                    }
                    if meter.zustandszahl.is_none() {
                        meter.zustandszahl = Some(q.zustandszahl);
                        enriched_from_edmd_quality = true;
                    }
                } else if !records.is_empty() {
                    tracing::debug!(
                        malo_id,
                        period_from = %period_from,
                        period_to   = %period_to,
                        "billingd GAS: edmd gas-quality records exist but none cover billing period"
                    );
                }
            }
            Ok(None) => {
                tracing::debug!(
                    malo_id,
                    "billingd GAS: no gas-quality data in edmd (PID 13007 not yet received)"
                );
            }
            Err(e) => {
                tracing::warn!(
                    malo_id,
                    error = %e,
                    "billingd GAS: edmd gas-quality fetch failed — proceeding without"
                );
            }
        }
    }

    // ── Step 3: gasqualitaet annotation from marktd MaLo ──────────────────────
    // Informational only — billing always uses the measured Brennwert. Annotated
    // on the invoice as a `ZusatzAttribut` for the § 147 AO / GoBD audit trail.
    //
    // A value the BO4E schema does not define is dropped rather than passed
    // through: the annotation claims to be a gas quality, so writing an
    // unrecognised string onto an invoice would be an audit trail that asserts
    // something the standard does not.
    if meter.gasqualitaet.is_none() {
        match marktd.get_malo(malo_id).await {
            Ok(Some(malo_fields)) => {
                if let Some(canonical) = malo_fields
                    .gasqualitaet
                    .as_deref()
                    .and_then(normalize_gasqualitaet)
                {
                    meter.gasqualitaet = Some(canonical.to_owned());
                    enriched_gq_from_marktd = true;
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(
                    malo_id,
                    error = %e,
                    "billingd GAS: marktd get_malo failed — proceeding without gasqualitaet"
                );
            }
        }
    }

    // ── Structured enrichment summary ─────────────────────────────────────────
    // Logged at DEBUG level so billing operators can verify auto-enrichment
    // without flooding production logs.
    if enriched_from_edmd_period || enriched_from_edmd_quality || enriched_gq_from_marktd {
        tracing::debug!(
            malo_id,
            messung_qm3                   = %meter.messung_qm3,
            brennwert_kwh_per_qm3         = ?meter.brennwert_kwh_per_qm3,
            zustandszahl                  = ?meter.zustandszahl,
            spitzenleistung_kw            = ?meter.spitzenleistung_kw,
            gasqualitaet                  = ?meter.gasqualitaet,
            enriched_from_edmd_period,
            enriched_from_edmd_quality,
            enriched_gq_from_marktd,
            "billingd GAS: meter enrichment complete"
        );
    }
    Ok(())
}

/// The metered quantities for the period: the request override, else edmd.
///
/// # Errors
///
/// `422` when edmd has no billing period for the MaLo, `502` when it cannot be
/// reached.
pub(crate) async fn resolve_strom_meter(
    req: &CalculateRequest,
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
    edmd: &EdmdClient,
) -> BillingResult<MeterInput> {
    if let Some(m) = req.meter.clone() {
        return Ok(m);
    }
    match edmd
        .get_billing_period(malo_id, period_from, period_to)
        .await
    {
        Ok(Some(m)) => Ok(m),
        Ok(None) => Err(BillingError::unprocessable(
            "NO_METER_DATA",
            format!("edmd has no billing period for MaLo {malo_id} in {period_from}..{period_to}"),
        )),
        Err(e) => Err(billing_period_refused(&e)),
    }
}

/// A failed `billing-period` read, as billingd answers it.
///
/// edmd refuses a period whose edge falls inside a metered interval. That is a
/// fact about the readings, not an outage, so it is a `422` naming the interval
/// and what resolves it; everything else is `502`.
fn billing_period_refused(err: &anyhow::Error) -> BillingError {
    use mako_service::http::UpstreamError;
    if let Some(UpstreamError::Status { status, body, .. }) = err.downcast_ref::<UpstreamError>()
        && *status == reqwest::StatusCode::UNPROCESSABLE_ENTITY
    {
        let detail: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        if detail["code"] == "interval_crosses_period" {
            let field = |key: &str| detail[key].as_str().unwrap_or("?").to_owned();
            let fields: serde_json::Map<String, serde_json::Value> = [
                "malo_id",
                "interval_from",
                "interval_to",
                "period_from",
                "period_to",
            ]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), detail.get(key)?.clone())))
            .collect();
            return BillingError::unprocessable_with(
                "METER_INTERVAL_CROSSES_PERIOD",
                format!(
                    "MaLo {}: the reading interval {} – {} crosses an edge of {}..{}. Store a \
                     reading at that date, or a weight for every day of the interval, and edmd \
                     divides it (PUT /api/v1/tagesgewichte/{{sparte}})",
                    field("malo_id"),
                    field("interval_from"),
                    field("interval_to"),
                    field("period_from"),
                    field("period_to"),
                ),
                serde_json::Value::Object(fields),
            );
        }
    }
    BillingError::upstream("edmd", format!("{err:#}"))
}

/// The 15-minute Lastgang a §41a dynamic tariff is priced from.
///
/// A failed fetch must not degrade to an empty Vec: an empty Vec bills a
/// dynamic customer their Grundpreis and nothing else, silently. An outage of
/// edmd is an outage, not a zero-energy month.
///
/// # Errors
///
/// `502` when edmd cannot be reached.
pub(crate) async fn fetch_dynamic_intervals(
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
    edmd: &EdmdClient,
) -> BillingResult<Vec<DynamicInterval>> {
    edmd.get_lastgang(malo_id, period_from, period_to)
        .await
        .map_err(|e| BillingError::upstream("edmd", format!("Lastgang: {e}")))
}

/// The nEHS certificate price point a `GAS`/`WAERME` period is priced from,
/// read at the period start (CO2KostAufG § 3).
///
/// Since 2026 the nEHS certificate price is auction-formed (§10 Abs. 1 BEHG:
/// weekly EEX auctions from 01.07.2026), so the Gas CO₂ component follows the
/// supplier's dated acquisition prices in productd's `nehs_prices` series.
/// [`BillingdConfig::try_regulatory_rates_for_period`] takes the point only
/// when it was set in the period's own year, and for a year with no § 10 BEHG
/// price only through the configured regime's check.
///
/// The lookup date is the **period start**, the same basis the rate
/// resolution reads its year from, so the two cannot disagree on which side
/// of a boundary they bill. A fetch failure yields `None`: the period is then
/// priced from the § 10 BEHG table, or refused where there is none.
pub(crate) async fn fetch_nehs_price(
    category: &str,
    period_from: time::Date,
    productd: &ProductdClient,
) -> Option<crate::config::NehsPreis> {
    if !matches!(category, "GAS" | "WAERME") {
        return None;
    }
    match productd.get_latest_nehs_price(period_from).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "billingd: nEHS price fetch failed; using the § 10 BEHG table");
            None
        }
    }
}

/// The day-ahead price series a §41a tariff is billed against.
///
/// `productd` owns the imported EPEX series (15-min MTU). The map is keyed on
/// each MTU's UTC start instant, matching how `energy-billing` floors a
/// consumption interval to its quarter-hour.
///
/// # Errors
///
/// `502` when productd cannot be reached. Swallowing the error and returning an
/// empty map made every unreachable-productd invoice fail downstream as
/// `SECT41A_MISSING_EPEX_PRICES`, telling the operator to import prices that
/// were already imported — a 502 reported as a data problem, pointing at the
/// wrong fix.
pub(crate) async fn fetch_epex_prices(
    period_from: time::Date,
    period_to: time::Date,
    productd: &Arc<ProductdClient>,
) -> BillingResult<std::collections::HashMap<time::OffsetDateTime, rust_decimal::Decimal>> {
    productd
        .get_epex_prices(period_from, period_to)
        .await
        .map_err(|e| BillingError::upstream("productd", format!("EPEX Spot: {e}")))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod gas_enrichment_tests {
    use crate::handlers::{build_aggregate_invoice, normalize_gasqualitaet};
    use energy_billing::{
        BillingContext, BillingPeriod, BillingPosition, BillingProvider as _, Invoice, InvoiceType,
        MwStProvider, Quantities, RegulatoryRates,
    };

    // ── normalize_gasqualitaet ────────────────────────────────────────────────

    /// The alias table itself lives in `mako-geli-gas` and is tested there.
    /// What this asserts is the *boundary*: billingd annotates an invoice with
    /// the value, so only a value BO4E defines may come out.
    #[test]
    fn only_bo4e_gas_qualities_reach_an_invoice_annotation() {
        for raw in ["HGas", "H-Gas", "  H_GAS  ", "HIGH_CALORIFIC", "ERDGAS_H"] {
            assert_eq!(normalize_gasqualitaet(raw), Some("H_GAS"), "for {raw:?}");
        }
        for raw in ["LGas", "L-Gas", "\tLGas\n", "LOW_CALORIFIC", "ERDGAS_L"] {
            assert_eq!(normalize_gasqualitaet(raw), Some("L_GAS"), "for {raw:?}");
        }

        // Everything else is dropped, not passed through. The previous version
        // returned an upper-snake-cased copy of whatever it was given, so
        // `"syngas"` became a `ZusatzAttribut` on a real invoice asserting a gas
        // quality no standard defines — as did the speculative `H2_BLEND`,
        // `BIOGAS` and `FLUESSIGGAS` values it claimed as canonical.
        for raw in [
            "syngas",
            "Compressed Natural Gas",
            "H2_BLEND",
            "HYDROGEN_BLEND",
            "BIOGAS",
            "FLUESSIGGAS",
            "LPG",
            "",
        ] {
            assert_eq!(normalize_gasqualitaet(raw), None, "for {raw:?}");
        }
    }

    // ── build_aggregate_invoice ───────────────────────────────────────────────

    fn sub_invoice(malo: &str, netto_ct: rust_decimal::Decimal) -> (String, Invoice) {
        use energy_billing::PositionCategory;
        let ctx = BillingContext {
            malo_id: malo.to_owned(),
            lf_mp_id: "9900000000001".to_owned(),
            rechnungsnummer: format!("SUB-{malo}"),
            period: BillingPeriod::new(
                time::macros::date!(2026 - 01 - 01),
                time::macros::date!(2026 - 01 - 31),
            )
            .unwrap(),
            invoice_type: InvoiceType::Initial,
            regulatory_rates: RegulatoryRates::default(),
            ..Default::default()
        };
        let base = vec![
            BillingPosition::debit(
                "Arbeitspreis".to_owned(),
                rust_decimal::Decimal::ONE,
                "kWh",
                netto_ct,
                PositionCategory::Commodity,
            )
            .unwrap(),
        ];
        let mut all = base.clone();
        all.extend(
            MwStProvider::new(rust_decimal::dec!(0.19))
                .bill(&ctx, &Quantities::default(), &base)
                .unwrap(),
        );
        (
            malo.to_owned(),
            Invoice::from_positions(ctx, all, vec![]).unwrap(),
        )
    }

    #[test]
    fn aggregate_preserves_the_tax_refusal_code() {
        let mut part = sub_invoice("51238696012", rust_decimal::Decimal::ONE);
        part.1.positions[0].applicable_tax_rate = Some(rust_decimal::Decimal::MAX);
        let result = build_aggregate_invoice(
            "RV-1",
            "9900000000001",
            "SAMMEL-RV-1".to_owned(),
            time::macros::date!(2026 - 01 - 01),
            time::macros::date!(2026 - 01 - 31),
            RegulatoryRates::default(),
            vec![part],
            vec![],
            None,
        );
        assert!(matches!(
            result,
            Err(crate::error::BillingError::Unprocessable {
                code: "RATED_PRODUCT_UNREPRESENTABLE",
                ..
            })
        ));
    }

    /// The consolidated document strips the sub-invoices' tax positions and
    /// recomputes VAT once over the combined base per rate — steuerbetraege
    /// and totals agree by construction, not by hoping the parts add up.
    #[test]
    fn aggregate_recomputes_vat_over_the_combined_base() {
        use rust_decimal::dec;
        let parts: Vec<(String, Invoice)> = ["11111111115", "22222222220", "33333333333"]
            .iter()
            .map(|m| sub_invoice(m, dec!(10.01)))
            .collect();
        let (agg, json) = build_aggregate_invoice(
            "RV-1",
            "9900000000001",
            "SAMMEL-RV-1".to_owned(),
            time::macros::date!(2026 - 01 - 01),
            time::macros::date!(2026 - 01 - 31),
            RegulatoryRates::default(),
            parts,
            vec![],
            None,
        )
        .unwrap();
        assert_eq!(agg.netto_eur, dec!(30.03));
        // 30.03 × 0.19 = 5.7057, stated to the cent per rate as every
        // Steuerbetrag is — so the total and the BG-23 breakdown are the same
        // number, not two that round apart.
        assert_eq!(agg.mwst_eur, dec!(5.71), "VAT over the combined base");
        assert_eq!(agg.brutto_eur, dec!(35.74));
        // The BG-23 breakdown over the combined base per rate. Had the aggregate
        // summed the per-MaLo breakdowns instead, it would show 3 × 1.90.
        let steuer: rust_decimal::Decimal = json["steuerbetraege"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                s["steuerwert"]
                    .as_str()
                    .map(|v| v.parse::<rust_decimal::Decimal>().unwrap())
                    .unwrap_or_else(|| {
                        rust_decimal::Decimal::try_from(s["steuerwert"].as_f64().unwrap()).unwrap()
                    })
            })
            .sum();
        assert_eq!(steuer, dec!(5.71));
    }

    /// Every emitted position names the MaLo it came from, and the tax is
    /// stated once — in `steuerbetraege`, not as a position.
    ///
    /// A BO4E `Rechnungsposition` is a net supply line: `gesamtnetto` is „Die
    /// Summe der Nettobeträge der Rechnungsteile", so a tax line among the
    /// positions is the same amount stated twice and makes the document's own
    /// totals irreconcilable. That also makes the annotation total: there is no
    /// longer a position with no MaLo to account for.
    #[test]
    fn aggregate_annotates_positions_with_their_malo() {
        use rust_decimal::dec;
        let parts = vec![
            sub_invoice("11111111115", dec!(50)),
            sub_invoice("22222222220", dec!(70)),
        ];
        let (_, json) = build_aggregate_invoice(
            "RV-2",
            "9900000000001",
            "SAMMEL-RV-2".to_owned(),
            time::macros::date!(2026 - 01 - 01),
            time::macros::date!(2026 - 01 - 31),
            RegulatoryRates::default(),
            parts,
            vec![],
            None,
        )
        .unwrap();
        let pos = json["rechnungspositionen"].as_array().unwrap();
        // The per-position facts ride as `mako:`-namespaced ZusatzAttribute,
        // not as bare extension keys — `marktlokationsId` in particular is a
        // real BO4E field name elsewhere in the schema.
        let attr = |p: &serde_json::Value, name: &str| {
            p.get("zusatzAttribute")
                .and_then(|z| z.as_array())
                .and_then(|a| {
                    a.iter()
                        .find(|x| x.get("name").and_then(|n| n.as_str()) == Some(name))
                })
                .and_then(|x| x.get("wert"))
                .cloned()
        };
        assert_eq!(attr(&pos[0], "mako:malo_id").unwrap(), "11111111115");
        assert_eq!(attr(&pos[1], "mako:malo_id").unwrap(), "22222222220");
        assert!(
            !pos.iter()
                .any(|p| attr(p, "mako:positionskategorie") == Some("Tax".into())),
            "tax belongs in steuerbetraege, not among the positions"
        );
        assert!(
            pos.iter().all(|p| attr(p, "mako:malo_id").is_some()),
            "every emitted position is a supply line, so every one names its MaLo"
        );
        // …and the tax the positions no longer state is still on the document.
        let steuer: rust_decimal::Decimal = json["steuerbetraege"]
            .as_array()
            .expect("steuerbetraege")
            .iter()
            .filter_map(|e| e["steuerwert"].as_str())
            .filter_map(|v| v.parse::<rust_decimal::Decimal>().ok())
            .sum();
        assert_eq!(
            steuer,
            json["gesamtsteuer"]["wert"]
                .as_str()
                .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
                .expect("gesamtsteuer"),
        );
        // Deterministic rechnungsdatum — no wall clock in the document.
        //
        // BO4E declares `rechnungsdatum` as `format: date-time`, so the wire
        // value is a timestamp, not a bare date. Midnight UTC: the calendar
        // date survives the promotion and any later offset normalisation.
        assert_eq!(json["rechnungsdatum"], "2026-01-31T00:00:00Z");
    }

    /// A blocked engine validation reaches the wire as a 422 whose code and
    /// warnings a caller can act on — not a prose string it has to parse.
    #[test]
    fn a_blocked_validation_is_a_machine_readable_422() {
        let e = energy_billing::EngineError::ValidationBlocked {
            warnings: vec![energy_billing::BillingWarning {
                code: "MODUL3_AND_FLAT_NNE",
                severity: energy_billing::WarningSeverity::Error,
                message: "both configured".to_owned(),
            }],
        };
        let err: crate::error::BillingError = e.into();
        assert_eq!(err.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let body = err.body();
        assert_eq!(body["error"]["code"], "VALIDATION_BLOCKED");
        assert_eq!(body["error"]["warnings"][0]["code"], "MODUL3_AND_FLAT_NNE");
    }
}

#[cfg(test)]
mod nehs_overlay_tests {
    use rust_decimal::dec;

    /// Only the certificate price is the operator's. § 3 Abs. 2 CO2KostAufG
    /// requires the BEHG Standardwerte, and the EBeV publishes one Erdgas row,
    /// so the Emissionsfaktor is the delivery year's and nothing configures it.
    #[test]
    fn the_market_price_meets_the_years_statutory_factor() {
        assert_eq!(
            energy_billing::behg_ct_per_kwh_from_price(dec!(65), 2026),
            Ok(dec!(65) * dec!(0.18139464) / dec!(10))
        );
        // The factor steps with the ordinance, so the same price prices
        // differently either side of the EBeV 2022 / EBeV 2030 boundary.
        assert_ne!(
            energy_billing::behg_ct_per_kwh_from_price(dec!(30), 2022),
            energy_billing::behg_ct_per_kwh_from_price(dec!(30), 2023)
        );
        // Beyond the tabled years the overlay declines rather than guessing.
        assert!(energy_billing::behg_ct_per_kwh_from_price(dec!(65), 2031).is_err());
    }
}

#[cfg(test)]
mod billing_period_refusal_tests {
    use super::*;
    use axum::http::StatusCode;
    use time::macros::date;

    async fn edmd(status: StatusCode, body: serde_json::Value) -> EdmdClient {
        let app = axum::Router::new().route(
            "/api/v1/billing-period/{malo_id}",
            axum::routing::get(move || {
                let body = body.clone();
                async move { (status, axum::Json(body)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        EdmdClient::new(&format!("http://{addr}"), None)
    }

    /// The operator has to learn which reading is missing. Answered as `502`,
    /// the refusal reads as an outage and is retried for ever.
    #[tokio::test]
    async fn an_interval_across_the_edge_names_itself_and_is_not_an_outage() {
        let refusal = serde_json::json!({
            "error": "crosses", "code": "interval_crosses_period",
            "malo_id": "51238696012",
            "interval_from": "2026-06-30T22:00:00Z", "interval_to": "2027-06-30T22:00:00Z",
            "period_from": "2026-07-01", "period_to": "2026-12-31",
        });
        let edmd = edmd(StatusCode::UNPROCESSABLE_ENTITY, refusal).await;
        let (from, to) = (date!(2026 - 07 - 01), date!(2026 - 12 - 31));
        let strom =
            resolve_strom_meter(&CalculateRequest::default(), "51238696012", from, to, &edmd)
                .await
                .expect_err("no quantity for a divided interval");
        assert_eq!(strom.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(strom.code(), "METER_INTERVAL_CROSSES_PERIOD");
        assert_eq!(strom.body()["error"]["interval_to"], "2027-06-30T22:00:00Z");

        let gas = edmd
            .get_gas_billing_period("51238696012", from, to)
            .await
            .expect_err("gas reads the same route");
        assert_eq!(
            billing_period_refused(&gas).code(),
            "METER_INTERVAL_CROSSES_PERIOD"
        );
    }

    #[tokio::test]
    async fn an_edmd_fault_stays_an_upstream_error() {
        let edmd = edmd(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({})).await;
        let err = edmd
            .get_billing_period("51238696012", date!(2026 - 07 - 01), date!(2026 - 12 - 31))
            .await
            .expect_err("edmd failed");
        assert_eq!(
            billing_period_refused(&err).status(),
            StatusCode::BAD_GATEWAY
        );
    }
}
