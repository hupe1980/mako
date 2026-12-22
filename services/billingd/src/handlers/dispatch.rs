//! Category dispatch via `BillingEngine` — quantities and invoice assembly.

use super::*;

// ── Category dispatch via BillingEngine ──────────────────────────────────────

/// The caller-supplied meter input for a delivery mako reads from nowhere else.
///
/// Only for a category whose provider **prices a delivered quantity**: an
/// absent block defaults to zero, so the invoice charges the standing charges,
/// bills nothing for the commodity and reads as an ordinary document.
///
/// A category billed per month and per event — HEMS, Energiedienstleistung, and
/// an e-mobility product that prices no charging energy — has no such quantity.
/// Its provider derives the month count from the billed period and treats an
/// absent event count as no events, which is what a pure-subscription product
/// is: `Quantities::empty_energy_sources` leaves those categories out for the
/// same reason. Refusing them would reject a correct Grundgebühr invoice.
///
/// # Errors
///
/// `422 NO_METER_DATA` when it is absent.
fn require_meter<T>(supplied: Option<T>, category: &str, malo_id: &str) -> BillingResult<T> {
    supplied.ok_or_else(|| {
        BillingError::unprocessable(
            "NO_METER_DATA",
            format!(
                "no quantity supplied for {category} MaLo {malo_id}: mako holds no \
                 meter source for this category, so the reading has to arrive with \
                 the request. Billing it as zero would charge the Grundpreis and \
                 leave the whole period's consumption uninvoiced."
            ),
        )
    })
}

/// Build the `Quantities` for a billing request by resolving meter data.
pub(crate) async fn build_quantities(
    deps: &BillingDeps,
    sharing_community_id: Option<&str>,
    tariff: &Product,
    req: &CalculateRequest,
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
) -> BillingResult<(Quantities, Option<serde_json::Value>)> {
    let mut sharing_trace = None;
    let (edmd, marktd, productd) = (&deps.edmd, &deps.marktd, &deps.productd);
    let mut q = Quantities {
        ..Default::default()
    };

    match tariff.category_str() {
        "STROM" | "WAERMEPUMPE" | "WALLBOX" => {
            let is_dynamic = match tariff {
                Product::Strom(p) => p.dynamic_epex,
                Product::Waermepumpe(p) | Product::Wallbox(p) => p.base.dynamic_epex,
                _ => false,
            };
            // The meter reading is resolved either way. A dynamic tariff
            // prices from the Lastgang, but the §40 Abs. 2 Nr. 6 register
            // readings, the §40a estimation flag and the `metering_mode` all
            // live here — and without the metering mode
            // `DynamicElectricityProvider::validate_warnings` cannot apply the
            // §41a Abs. 1 iMSys guard at all.
            q.electricity =
                Some(resolve_strom_meter(req, malo_id, period_from, period_to, edmd).await?);
            if is_dynamic {
                q.dynamic_intervals =
                    fetch_dynamic_intervals(malo_id, period_from, period_to, edmd).await?;
                q.dynamic_epex_prices = fetch_epex_prices(period_from, period_to, productd).await?;
                // Without intervals the dynamic provider prices nothing: the
                // invoice comes back carrying the Grundpreis and no energy at
                // all — no Arbeitspreis, no Stromsteuer, no NNE-Arbeitspreis —
                // and looks entirely ordinary. That is the §41a twin of the
                // priceless-product defect, and it must be refused, not billed.
                if q.dynamic_intervals.is_empty() {
                    return Err(BillingError::unprocessable(
                        "SECT41A_NO_LASTGANG",
                        format!(
                            "§41a EnWG: no 15-minute Lastgang for MaLo {malo_id} in \
                             {period_from}..{period_to}. A dynamic tariff is billed per \
                             market time unit and cannot be billed without one — import \
                             the MSCONS interval data or switch the customer to a \
                             fixed-price product."
                        ),
                    ));
                }
            }
        }
        "GAS" => {
            let mut meter = req.gas_meter.clone().unwrap_or_default();
            enrich_gas_meter(&mut meter, malo_id, period_from, period_to, edmd, marktd).await?;
            q.gas = Some(meter);
        }
        // Neither `edmd` nor `marktd` holds a quantity for these: the request is
        // their only source, so an absent delivery is a refusal and never a
        // zero. A Fernwärme month billed as Grundpreis alone leaves the whole
        // month's heat uninvoiced, reads as an ordinary invoice, and scores in
        // the risk gate's SAMPLE band, so nothing holds it. The metered
        // categories above refuse a missing reading; so do these.
        "WAERME" => {
            q.heat = Some(require_meter(req.waerme_meter.clone(), "WAERME", malo_id)?);
        }
        "WASSER" => {
            q.wasser = Some(require_meter(req.wasser_meter.clone(), "WASSER", malo_id)?);
        }
        "SOLAR" => {
            q.solar = Some(require_meter(req.solar_meter.clone(), "SOLAR", malo_id)?);
        }
        "EEG" => {
            q.eeg = Some(require_meter(req.eeg_meter.clone(), "EEG", malo_id)?);
        }
        // `EinspeisungProvider` reads `Quantities::einspeisung`; the same
        // `eeg_meter` body carries it, because a Direktvermarktung settlement
        // states the same fed-in kWh.
        "EINSPEISUNG" => {
            q.einspeisung = Some(require_meter(
                req.eeg_meter.clone(),
                "EINSPEISUNG",
                malo_id,
            )?);
        }
        // Billed per month and per event: the month count comes from the billed
        // period and an absent event count is no events, so a pure-subscription
        // product bills a correct Grundgebühr invoice from no block at all.
        "HEMS" => {
            q.hems = req.hems_meter.clone();
        }
        "ENERGIEDIENSTLEISTUNG" => {
            q.service = req.service_meter.clone();
        }
        // Charging energy is the one e-mobility figure only the caller holds,
        // so it is required exactly when the product prices it. A service- and
        // session-priced product carries no kWh and needs no block.
        "EMOBILITY" => {
            let prices_energy = matches!(
                tariff,
                Product::Emobility(p) if p.emobility_kwh_price_ct.is_some()
            );
            q.emobility = if prices_energy {
                Some(require_meter(
                    req.emobility_meter.clone(),
                    "EMOBILITY",
                    malo_id,
                )?)
            } else {
                req.emobility_meter.clone()
            };
        }
        // §42c EnWG: a sharing participant is an ordinary supply customer whose
        // bill carries a credit for their allocated community share. Both halves
        // come from edmd — the residual supply and the participant's sum of
        // capped quarter-hour shares — and a period without the allocation is
        // refused: billed without it, the invoice charges the full supply and
        // drops the § 42c credit, and reads like an ordinary bill.
        "SHARING" => {
            let plant = sharing_community_id.ok_or_else(|| {
                BillingError::unprocessable(
                    "SHARING_COMMUNITY_MISSING",
                    "The supply contract must name the sharing plant's MeLo.",
                )
            })?;
            q.electricity =
                Some(resolve_strom_meter(req, malo_id, period_from, period_to, edmd).await?);
            let (allocation, trace) = edmd
                .get_sharing_allocation(malo_id, plant, period_from, period_to)
                .await?
                .ok_or_else(|| {
                    BillingError::unprocessable(
                        "SHARING_ALLOCATION_MISSING",
                        format!(
                            "§42c EnWG: edmd holds no community allocation for MaLo {malo_id} \
                             in {period_from}..{period_to} — no COMMUNITY_SHARE rule names \
                             it. Billed without it, \
                             the invoice would charge the full supply and drop the \
                             community credit."
                        ),
                    )
                })?;
            q.energy_share = Some(allocation);
            sharing_trace = Some(trace);
        }
        other => {
            // Every `Product` variant is named above. A category that is not is
            // a productd/billingd version skew, and billing it as electricity
            // would issue a plausible-looking invoice for the wrong product.
            return Err(BillingError::unprocessable(
                "UNKNOWN_CATEGORY",
                format!("no quantity source for product category {other}"),
            ));
        }
    }
    require_coverage(deps.cfg.as_ref(), &q, malo_id, period_from, period_to)?;
    Ok((q, sharing_trace))
}

/// The § 14a EnWG reductions a controllable load is billed, selected by the
/// module state `vertragd` records for the period.
///
/// BK8-22/010-A: Modul 1 (pauschale Reduzierung) and Modul 2 (prozentuale
/// Reduzierung des Arbeitspreises) are the two forms of the base module, and
/// Modul 3 (zeitvariable Netzentgelte) is offered beside Modul 1. The product
/// states what each reduction is worth; the record states which the customer
/// holds. A module the record does not name is dropped from the product, and a
/// module it names that the product does not price is refused — billing the
/// period without it would charge the full Netzentgelt the customer was
/// relieved of. A combination the Festlegung does not offer is passed through,
/// so the engine's `MODUL1_AND_MODUL2` refuses it.
///
/// # Errors
///
/// `422` — no state recorded for the whole period (`SECT14A_MODUL_UNBEKANNT`),
/// a change of state inside it (`SECT14A_MODULWECHSEL_IM_ZEITRAUM`), a
/// recorded module the product does not price (`SECT14A_MODUL_OHNE_PREIS`), or
/// Modul 3, whose HT/ST/NT band rates and band quantities billingd does not
/// yet resolve (`SECT14A_MODUL3_OHNE_BAENDER`).
pub(crate) fn select_sect14a(
    product: &energy_billing::ControllableLoadProduct,
    slices: &[crate::clients::Sect14aSlice],
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
) -> BillingResult<energy_billing::ControllableLoadProduct> {
    let end = period_to.next_day().unwrap_or(period_to);
    let slice = match slices {
        [one] if one.gueltig_von <= period_from && one.gueltig_bis.is_none_or(|b| b >= end) => one,
        [] | [_] => {
            return Err(BillingError::unprocessable(
                "SECT14A_MODUL_UNBEKANNT",
                format!(
                    "§ 14a EnWG: vertragd records no Netzentgelt module for MaLo {malo_id} over \
                     the whole of {period_from}..{period_to}. Which of Modul 1, 2 and 3 the \
                     Anschlussnutzer holds decides the reduction billed — record it \
                     (POST /api/v1/malo/{malo_id}/sect14a)."
                ),
            ));
        }
        _ => {
            return Err(BillingError::unprocessable(
                "SECT14A_MODULWECHSEL_IM_ZEITRAUM",
                format!(
                    "§ 14a EnWG: the Netzentgelt module of MaLo {malo_id} changes inside \
                     {period_from}..{period_to} ({} recorded states); bill each part \
                     separately.",
                    slices.len()
                ),
            ));
        }
    };
    let holds = |m: &str| slice.module.iter().any(|x| x == m);
    if holds("MODUL_3") {
        return Err(BillingError::unprocessable(
            "SECT14A_MODUL3_OHNE_BAENDER",
            format!(
                "§ 14a EnWG Modul 3 (zeitvariable Netzentgelte, BK8-22/010-A) is recorded for \
                 MaLo {malo_id}, and billingd resolves neither the HT/ST/NT band rates nor the \
                 band quantities yet. Billing a flat Netzentgelt instead would price a tariff \
                 the customer is not on."
            ),
        ));
    }
    let mut chosen = product.clone();
    for (modul, priced, field) in [
        (
            "MODUL_1",
            product.sect14a_modul1_pauschale_eur_per_year.is_some(),
            &mut chosen.sect14a_modul1_pauschale_eur_per_year,
        ),
        (
            "MODUL_2",
            product.sect14a_modul2_nne_reduktion_ct_per_kwh.is_some(),
            &mut chosen.sect14a_modul2_nne_reduktion_ct_per_kwh,
        ),
    ] {
        match (holds(modul), priced) {
            (true, false) => {
                return Err(BillingError::unprocessable(
                    "SECT14A_MODUL_OHNE_PREIS",
                    format!(
                        "§ 14a EnWG: MaLo {malo_id} holds {modul}, and its product prices no \
                         reduction for it — the customer would be billed the Netzentgelt \
                         the module relieves them of."
                    ),
                ));
            }
            (false, _) => *field = None,
            (true, true) => {}
        }
    }
    // The bands are Modul 3's alone.
    chosen.sect14a_modul3_nne_ht_ct_per_kwh = None;
    chosen.sect14a_modul3_nne_st_ct_per_kwh = None;
    chosen.sect14a_modul3_nne_nt_ct_per_kwh = None;
    Ok(chosen)
}

/// Refuse a period below the operator's coverage floor.
///
/// A sum over the readings that arrived says nothing about the ones that did
/// not: a month delivered up to the 3rd yields a plausible Arbeitsmenge and
/// bills as a complete month.
///
/// § 40a Abs. 2 EnWG nonetheless makes such a period billable — the invoice
/// „darf … auf einer Verbrauchsschätzung beruhen" where the supplier cannot
/// determine the actual consumption for reasons it does not answer for, stated
/// prominently on the document with its ground and its factors. So there is no
/// statutory floor to enforce, the engine's `MENGE_UNVOLLSTAENDIG` finding
/// carries the labelling duty, and this gate binds only where an operator set
/// `min_meter_coverage_pct` themselves. Unset, nothing is refused: one late
/// MSCONS day in a 31-day month reports 96.77 %, and refusing it spends the
/// § 40c Abs. 2 EnWG six weeks waiting for a reading.
///
/// A source that states no coverage is not gated — the figure is a claim about
/// completeness, and its absence is not the claim that the period is short.
fn require_coverage(
    cfg: &BillingdConfig,
    q: &Quantities,
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
) -> BillingResult<()> {
    let Some(minimum) = cfg.min_meter_coverage_pct() else {
        return Ok(());
    };
    for (label, pct) in [
        ("Strom", q.electricity.as_ref().and_then(|m| m.coverage_pct)),
        ("Gas", q.gas.as_ref().and_then(|m| m.coverage_pct)),
    ] {
        let Some(pct) = pct.filter(|p| *p < minimum) else {
            continue;
        };
        return Err(BillingError::unprocessable(
            "INCOMPLETE_METER_DATA",
            format!(
                "{label} MaLo {malo_id}: only {pct} % of {period_from}..{period_to} is \
                 covered by billable readings, below the operator's floor of \
                 {minimum} %. Either the missing readings arrive, or the gap is \
                 estimated under § 40a Abs. 2 EnWG and the estimate stated on the \
                 invoice."
            ),
        ));
    }
    Ok(())
}

/// Resolve everything a period needs and run it through the engine.
///
/// Quantities (meter data per category), the §40 contract facts from vertragd,
/// the Zählernummer from marktd and the §40 Abs. 2 Nr. 7/8 comparison figures
/// come together in one [`BillingContext`]; the engine turns that plus the
/// [`Product`] into an [`Invoice`]. The only clock in the pipeline is the §40c
/// deadline check at the end — the engine itself is clock-free by design.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
async fn dispatch_invoice(
    deps: &BillingDeps,
    tariff: &Product,
    req: &CalculateRequest,
    malo_id: &str,
    rechnungsnummer: &str,
    period_from: time::Date,
    period_to: time::Date,
    rates: &RegulatoryRates,
    run: RunId<'_>,
) -> BillingResult<Billed> {
    let cfg = deps.cfg.as_ref();
    let (edmd, marktd, vertragd) = (&deps.edmd, &deps.marktd, &deps.vertragd);
    let grid = req.grid.clone().unwrap_or_default();
    // § 14a EnWG: the reductions a controllable load is billed are the modules
    // the Anschlussnutzer holds, as vertragd records them — not whatever the
    // product happens to price.
    let selected;
    let tariff = match tariff {
        Product::Waermepumpe(p) | Product::Wallbox(p) => {
            let slices = vertragd
                .get_sect14a(malo_id, &req.lf_mp_id, period_from, period_to)
                .await?;
            let chosen = select_sect14a(p, &slices, malo_id, period_from, period_to)?;
            selected = match tariff {
                Product::Waermepumpe(_) => Product::Waermepumpe(chosen),
                _ => Product::Wallbox(chosen),
            };
            &selected
        }
        other => other,
    };

    let electricity = matches!(
        tariff.category_str(),
        "STROM" | "WAERMEPUMPE" | "WALLBOX" | "SOLAR" | "SHARING"
    );
    // The same contract identifies the buyer and supplies the reseller evidence.
    // An unreadable contract cannot establish the VAT treatment of an electricity supply.
    let vertrag = vertragd
        .get_supply_contract(malo_id, &req.lf_mp_id, period_from, period_to, electricity)
        .await?;

    let buyer = vertrag
        .as_ref()
        .and_then(|contract| contract.rechnungsempfaenger.as_ref());
    let requested = req.recipient_electricity_reseller
        || electricity && buyer.is_some_and(|buyer| buyer.stromwiederverkaeufer);
    let issuer_evidence = cfg
        .electricity_reseller_issuers
        .iter()
        .find(|(id, _)| ***id == req.lf_mp_id)
        .map_or(&[][..], |(_, evidence)| evidence.as_slice());
    let reverse_charge = electricity_reverse_charge(
        requested,
        electricity,
        issuer_evidence,
        buyer.map_or(&[][..], |buyer| {
            buyer.electricity_reseller_evidence.as_slice()
        }),
        period_from,
        period_to,
    )?;
    let plant = vertrag
        .as_ref()
        .and_then(|v| v.komponente.as_ref())
        .and_then(|c| c.sharing_community_id.as_deref());
    let (quantities, sharing_trace) =
        build_quantities(deps, plant, tariff, req, malo_id, period_from, period_to).await?;

    // §40 Abs. 2 Nr. 6 EnWG — meter identity. The device registry (marktd)
    // is the authority: MaLo → Lokationszuordnung → MeLo → Zähler. Soft
    // dependency, logged when missing.
    let zaehler_id = resolve_zaehlernummer(marktd, malo_id).await;
    if zaehler_id.is_none() {
        tracing::warn!(%malo_id, "billingd: no Zählernummer resolvable via marktd — invoice will lack §40 Abs. 2 Nr. 6 meter identity");
    }

    // §40 Abs. 2 Nr. 7/8 EnWG — consumption comparison. Prior-year kWh from
    // edmd (same window one year earlier); the comparable-customer-group
    // value comes from operator config (Stromspiegel/BDEW reference data),
    // pro-rated to the billing period's length.
    let verbrauchshistorie =
        resolve_verbrauchshistorie(cfg, edmd, malo_id, period_from, period_to).await;
    // § 14 Abs. 4 Nr. 1 UStG's Leistungsempfänger, and — from that party's own
    // classification — whether § 14 Abs. 2 Satz 2 Nr. 1 owes it an E-Rechnung.
    let leistungsempfaenger = vertrag.as_ref().and_then(|v| {
        v.rechnungsempfaenger
            .as_ref()
            .map(crate::clients::Rechnungsempfaenger::as_context_party)
    });
    let vertragsinformationen = vertrag.as_ref().map(|v| {
        energy_billing::Vertragsinformationen {
            vertragsdauer: Some(match v.vertrag.vertragsende {
                Some(ende) => format!("{} bis {ende}", v.vertrag.vertragsbeginn),
                None => format!("unbefristet seit {}", v.vertrag.vertragsbeginn),
            }),
            kuendigungsfrist: Some(match v.vertrag.kuendigungsfrist_monate {
                1 => "1 Monat".to_owned(),
                n => format!("{n} Monate"),
            }),
            naechstmoeglicher_kuendigungstermin: v.naechstmoeglicher_kuendigungstermin,
            // The next settlement covers the period after this one, in the same
            // cadence — so a January bill states 28 February, not 3 March.
            naechster_abrechnungstermin: next_abrechnungstermin(period_from, period_to),
        }
    });

    // The day this document is issued. The engine is clock-free by design, so
    // it cannot know it — and two statutory facts hang off it: § 14 Abs. 4
    // Nr. 3 UStG's Ausstellungsdatum, and the § 40c Abs. 1 EnWG Fälligkeit two
    // weeks after the request reaches the customer. Derived from the period end
    // instead, a catch-up run and every late Schlussrechnung issued invoices
    // that were already overdue on arrival, which the dunning downstream acted
    // on.
    let issue_date = mako_fristen::heute();

    let ctx = BillingContext {
        malo_id: malo_id.to_owned(),
        lf_mp_id: req.lf_mp_id.clone(),
        rechnungsnummer: rechnungsnummer.to_owned(),
        issue_date: Some(issue_date),
        period: BillingPeriod::new(period_from, period_to)
            .expect("parse_period guarantees from <= to"),
        // §40c EnWG: a Schlussrechnung (end of supply) settles the account;
        // the engine renders rechnungsart = SCHLUSSRECHNUNG and deducts the
        // paid Abschläge below from the Zahlbetrag.
        invoice_type: if req.schlussrechnung {
            InvoiceType::Final
        } else {
            InvoiceType::Initial
        },
        abschlage: req.abschlaege.clone(),
        // §14 Abs. 5 Satz 2 UStG — how the settling invoice presents the
        // advances. Both forms are lawful and the customer pays the same;
        // `Endrechnung` (the default) states the whole supply and deducts the
        // advances with their tax, `Restrechnung` invoices only the remainder,
        // which is what the BMF recommends for e-invoices (Schreiben v.
        // 15.10.2024, Rn. 48) because EN 16931's core profiles have nowhere to
        // carry per-advance tax. Per request, falling back to the operator's
        // configured default.
        settlement_form: req.settlement_form.unwrap_or(cfg.settlement_form()),
        reverse_charge,
        regulatory_rates: rates.clone(),
        // § 14 Abs. 4 Nr. 1 UStG's Leistungsempfänger, on the context so that
        // the BO4E `Rechnung` and the EN 16931 model name the same party from
        // the same field. Carried alongside the priced invoice instead, it
        // reaches the EN 16931 map only, and the BO4E document mako stores and
        // publishes names a recipient with no name at all.
        rechnungsempfaenger: leistungsempfaenger,
        contract_id: vertrag.as_ref().map(|v| {
            v.vertrag
                .vertrags_nr
                .clone()
                .unwrap_or_else(|| v.vertrag.id.clone())
        }),
        // §36 / §38 / §41b EnWG — which supply regime this contract is under.
        //
        // Not cosmetic. `BillingContext::vertragsart` defaults to
        // `Sondervertrag`, and nothing here ever set it, so the engine's
        // § 38 Abs. 4 EnWG guard — an Ersatzversorgung ends three months after
        // supply began, and a period past that is refused — could not fire from
        // the service at all: every invoice, Ersatzversorgung included, was
        // billed as a freely negotiated contract, and the `mako:vertragsart`
        // ZusatzAttribut that discloses the GVV regime said SONDERVERTRAG.
        //
        // `vertragd` stores it (`versorgungsvertraege.vertragsart`, `NOT NULL`
        // under a CHECK) and serves it on this same by-malo answer, so it costs
        // no extra round trip. A MaLo with no contract in `vertragd` keeps the
        // engine default, which claims no regime.
        vertragsart: vertrag
            .as_ref()
            .map(|v| v.vertrag.regime())
            .unwrap_or_default(),
        // §41 EnWG pro-rata: clip the billable days to the contract term.
        //
        // Also the anchor for the § 38 Abs. 4 EnWG three-month limit above: the
        // engine measures from `vertragsbeginn` and falls back to the period's
        // own first day, which can only report the limit early, never miss it.
        vertragsbeginn: vertrag.as_ref().map(|v| v.vertrag.vertragsbeginn),
        vertragsende: vertrag.as_ref().and_then(|v| v.vertrag.vertragsende),
        vertragsinformationen,
        // §40 Abs. 2 Nr. 6 EnWG — Zählernummer from the marktd device registry.
        zaehler_id,
        // §40 Abs. 2 Nr. 7/8 EnWG — Vorjahresverbrauch + Vergleichsgruppe.
        verbrauchshistorie,
        // §40 Abs. 2 Nr. 1/9/10/11/12 EnWG — supplier contact from config;
        // the statutory Schlichtungsstelle/BNetzA/Beratung hints come from
        // the engine defaults.
        verbraucherinformationen: Some(energy_billing::Verbraucherinformationen {
            lieferant_name: cfg.seller_name().map(str::to_owned),
            lieferant_anschrift: cfg
                .seller
                .as_ref()
                .and_then(crate::config::SellerConfig::anschrift),
            lieferant_kontakt: cfg
                .seller
                .as_ref()
                .and_then(crate::config::SellerConfig::kontakt),
            ..Default::default()
        }),
        // Propagate minimum invoice from product definition (productd) to billing context.
        minimum_invoice_eur_brutto: tariff.minimum_invoice_eur_brutto(),
        // §42 EnWG — the product's Stromkennzeichnung, structured, so the
        // invoice can state the fuel mix and the mandatory CO₂ figure.
        energiequellen: tariff.energiequellen().cloned(),
        // §41 Abs. 1 Nr. 5 EnWG — Netzbetreiber identification on invoice.
        nb_mp_id: req.nb_mp_id.clone(),
        // The run this invoice belongs to, when it belongs to one — a §40b
        // sweep, a Sammelrechnung, a GGV batch. `None` for a single on-demand
        // calculation, which is a run of one and needs no group identity.
        billing_run_id: run.0.map(ToOwned::to_owned),
        ..Default::default()
    };

    let rated = tariff
        .rate(&deps.cfg.tenant, ctx, &grid, &quantities)?
        .with_booked_tax_rates(&req.booked_tax_rates)?;
    let mut rated_charges = crate::rating::documents(&rated)?;
    if let Some(trace) = sharing_trace {
        for line in &mut rated_charges {
            if line["extensions"]["energy"]["category"] == "ENERGY_SHARE"
                && line.get("quantity").is_some()
            {
                crate::rating::attach_sharing_trace(line, &trace)?;
            }
        }
    }
    let mut invoice = rated.into_invoice()?;

    // § 40c Abs. 2 EnWG — an Abrechnung must reach the customer within six weeks
    // of the end of the billed period, a Schlussrechnung within six weeks of the
    // end of the Lieferverhältnis, and **three weeks** where §40b Abs. 1 monthly
    // billing applies. The engine is clock-free by design, so the deadline is
    // checked here, where a clock legitimately exists: issue time is what the
    // law measures.
    //
    // The three-week rule keys on the agreed **cadence**, not on how long this
    // period happens to be. Inferring it from the day count made every short
    // period monthly — a ten-day move-out Schlussrechnung, entitled to six
    // weeks, was warned about after three.
    let deadline_weeks = sect40c_art(req.schlussrechnung, req.monatliche_abrechnung).wochen();
    let deadline = sect40c_due_on(req, period_to);
    let today = issue_date;
    if today > deadline {
        tracing::warn!(
            %malo_id,
            %period_to,
            %deadline,
            "billingd: invoice issued after the §40c EnWG deadline"
        );
        invoice.warnings.push(energy_billing::BillingWarning {
            code: "SECT40C_DEADLINE_EXCEEDED",
            severity: energy_billing::WarningSeverity::Warning,
            message: format!(
                "issued {today}, after the §40c EnWG deadline of {deadline} \
                 ({deadline_weeks} weeks past the period end {period_to})"
            ),
        });
    }
    Ok(Billed {
        invoice,
        rated_charges,
    })
}

// BMF, USt 1 TH (09.04.2026), section I, para. 1, pp. 1–2. Billing checks evidence for each supply leg.
fn electricity_reverse_charge(
    requested: bool,
    electricity: bool,
    issuer: &[mako_markt::domain::ElectricityResellerEvidence],
    recipient: &[mako_markt::domain::ElectricityResellerEvidence],
    from: time::Date,
    until: time::Date,
) -> BillingResult<bool> {
    if !requested {
        return Ok(false);
    }
    if !electricity {
        return Err(BillingError::unprocessable(
            "RESELLER_SUPPLY_INAPPLICABLE",
            "Electricity reverse charge requires an electricity supply.",
        ));
    }
    use crate::error::{ResellerEvidenceGap, ResellerEvidenceReason, ResellerParty};
    let mut findings = Vec::new();
    for (party, documents) in [
        (ResellerParty::Issuer, issuer),
        (ResellerParty::Recipient, recipient),
    ] {
        let mut ordered: Vec<_> = documents.iter().filter(|doc| doc.is_valid()).collect();
        ordered.sort_unstable_by_key(|doc| doc.valid_from);
        let mut cursor = from;
        let covered = ordered.into_iter().any(|doc| {
            if doc.valid_from > cursor || doc.valid_until < cursor {
                return false;
            }
            if doc.valid_until >= until {
                return true;
            }
            cursor = doc
                .valid_until
                .next_day()
                .expect("the supply leg ends later");
            false
        });
        if !covered {
            let reason = if documents.is_empty() {
                ResellerEvidenceReason::Missing
            } else if documents.iter().all(|doc| doc.valid_until < from) {
                ResellerEvidenceReason::Expired
            } else {
                ResellerEvidenceReason::OutsideValidity
            };
            findings.push(ResellerEvidenceGap { party, reason });
        }
    }
    if findings.is_empty() {
        Ok(true)
    } else {
        let parties = findings
            .iter()
            .map(|item| match item.party {
                ResellerParty::Issuer => "issuer",
                ResellerParty::Recipient => "recipient",
            })
            .collect::<Vec<_>>()
            .join(" and ");
        Err(BillingError::unprocessable_with(
            "RESELLER_EVIDENCE_REQUIRED",
            format!(
                "Electricity reseller evidence does not cover the supply period for the {parties}."
            ),
            serde_json::json!({"evidence":findings,"from":from.to_string(),"until":until.to_string()}),
        ))
    }
}

/// One leg of a billing period: the product in force, and the days it covers.
///
/// A period with no price change is one leg. A Tarifwechsel splits it.
pub(crate) struct TariffLeg {
    pub(crate) tariff: Product,
    pub(crate) from: time::Date,
    /// Inclusive.
    pub(crate) to: time::Date,
    /// Override this leg's electricity meter reading.
    ///
    /// The scheduled sweep leaves it `None` and each leg is read from `edmd`
    /// for its own dates. A caller that already holds the split readings — the
    /// Tarifwechsel endpoint — supplies them here instead.
    pub(crate) meter: Option<MeterInput>,
}

/// The product legs covering a period, ready for [`dispatch_invoice_multi`].
///
/// One leg per product assignment in force inside the period, split further at
/// every statutory rate boundary. A request that states its own product is one
/// leg, since the caller has named the price for the whole period.
///
/// This is the only way to price a period correctly: an invoice covers a period,
/// and both a Tarifwechsel (§ 41 Abs. 5 EnWG, a contract fact `vertragd` owns)
/// and a VAT or levy Stichtag divide it into parts with different prices.
/// Resolving one product "as of" a single day charges that day's price for every
/// day of the period.
///
/// # Errors
///
/// `422 NO_ACTIVE_PRODUCT` when the MaLo has no assignment covering the period
/// or an assigned code has no version valid on its leg's first day; `502` when
/// `vertragd` or `productd` is unreachable.
pub(crate) async fn resolve_legs(
    req: &CalculateRequest,
    deps: &BillingDeps,
    malo_id: &str,
    from: time::Date,
    to: time::Date,
) -> BillingResult<Vec<TariffLeg>> {
    let cfg = deps.cfg.as_ref();
    if let Some(tariff) = req.tariff.clone() {
        return Ok(split_on_rate_boundaries(
            cfg,
            vec![TariffLeg {
                tariff,
                from,
                to,
                meter: None,
            }],
        ));
    }
    let slices = deps
        .vertragd
        .get_product_slices(malo_id, &req.lf_mp_id, from, to)
        .await?;
    if slices.is_empty() {
        return Err(BillingError::unprocessable(
            "NO_ACTIVE_PRODUCT",
            format!("MaLo {malo_id} has no product assignment in {from}..{to} in vertragd"),
        ));
    }
    // One round trip prices every leg: asking productd per leg is an N+1 on
    // every invoice, and two calls could disagree if the catalogue changed
    // between them.
    let anfragen: Vec<crate::clients::ProductAnfrage> = slices
        .iter()
        .map(|s| crate::clients::ProductAnfrage {
            product_code: s.product_code.clone(),
            as_of: s.gueltig_von.max(from),
            // A Preisstaffel is selected by the year the contract states, not
            // by the period being billed — see `ProductSlice`.
            jahresverbrauch_kwh: s.jahresverbrauch_kwh,
        })
        .collect();
    // No `map_err` here: `resolve_products` already says whether the fault is
    // productd's (502) or the catalogue's (422). Re-wrapping it as `upstream`
    // would send an operator to a healthy service.
    let produkte = deps
        .productd
        .resolve_products(&req.lf_mp_id, &anfragen)
        .await?;
    let mut legs = Vec::with_capacity(slices.len());
    for (slice, produkt) in slices.iter().zip(produkte) {
        let am = slice.gueltig_von.max(from);
        let tariff = produkt.ok_or_else(|| {
            BillingError::unprocessable(
                "NO_ACTIVE_PRODUCT",
                format!(
                    "product {} assigned to MaLo {malo_id} has no version valid on {am} \
                     in productd",
                    slice.product_code
                ),
            )
        })?;
        legs.push(TariffLeg {
            tariff,
            from: am,
            to: slice.last_day(to),
            meter: None,
        });
    }
    Ok(split_on_rate_boundaries(cfg, legs))
}

/// Split legs further wherever a statutory rate boundary, or an adjustment of
/// the product's own price clause, falls inside one.
///
/// A period that crosses a VAT or levy Stichtag has no single correct rate: the
/// gas period crossing 31.03.2024 is 7 % before and 19 % after, and billing it
/// whole overcharges one part by twelve points while reading exactly like a
/// correct invoice downstream. The engine's answer to a price change and its
/// answer to a rate change are the same — bill the parts and merge them — so a
/// Tarifwechsel leg and a tax-boundary leg are the same kind of thing.
///
/// A leg whose meter reading was **supplied by the caller** is never split:
/// its consumption cannot be apportioned across the boundary without inventing
/// a reading. Those keep their whole span, and the rate resolution refuses them
/// with the Stichtage named, which is the honest outcome.
pub(crate) fn split_on_rate_boundaries(
    cfg: &BillingdConfig,
    legs: Vec<TariffLeg>,
) -> Vec<TariffLeg> {
    let mut out = Vec::with_capacity(legs.len());
    for leg in legs {
        if leg.meter.is_some() {
            out.push(leg);
            continue;
        }
        let mut stichtage = cfg.steuer_stichtage(leg.tariff.category_str(), leg.from, leg.to);
        stichtage.extend(leg.tariff.price_adjustments_inside(leg.from, leg.to));
        stichtage.sort_unstable();
        if stichtage.is_empty() {
            out.push(leg);
            continue;
        }
        // Each Stichtag is the first day of the next regime.
        let mut start = leg.from;
        for tag in stichtage {
            if tag <= start || tag > leg.to {
                continue;
            }
            out.push(TariffLeg {
                tariff: leg.tariff.clone(),
                from: start,
                to: tag - time::Duration::days(1),
                meter: None,
            });
            start = tag;
        }
        out.push(TariffLeg {
            tariff: leg.tariff,
            from: start,
            to: leg.to,
            meter: None,
        });
    }
    out
}

/// How a multi-leg period is filed: what product it was billed under, and the
/// statutory rates the risk gate scores it against.
pub(crate) struct LegSummary {
    /// The product code, or every code the period touched when it was split.
    pub(crate) product_code: String,
    /// `TARIFWECHSEL` for a split period, else the product's own category.
    pub(crate) category: String,
}

impl LegSummary {
    /// Summarise the legs of a period for the billing record.
    #[must_use]
    pub(crate) fn of(legs: &[TariffLeg]) -> Self {
        let codes: Vec<&str> = legs
            .iter()
            .map(|l| l.tariff.product_code().unwrap_or(l.tariff.category_str()))
            .collect();
        match legs {
            // A period with one product is filed under it.
            [only] => Self {
                product_code: codes.first().map_or_else(String::new, |c| (*c).to_owned()),
                category: only.tariff.category_str().to_owned(),
            },
            // A split period names every product it touched, in order, so the
            // record says which prices the document actually contains.
            _ => Self {
                product_code: codes.join("+"),
                category: "TARIFWECHSEL".to_owned(),
            },
        }
    }
}

/// Bill a period that may contain a price change, as one document.
///
/// Each leg is billed under **its own** product, its own statutory rates and
/// its own meter reading, and the legs are merged into a single invoice —
/// § 41 Abs. 1 Nr. 4 EnWG wants the old and the new price itemised with the
/// periods they applied to, which is exactly what the merged positions carry.
///
/// A single-leg period takes the same path with one leg, so there is one
/// billing pipeline rather than two that can drift apart. Reading the meter per
/// leg is the part that cannot be skipped: billing both halves from the whole
/// period's consumption prices the wrong kWh at each price.
///
/// # Errors
///
/// Propagates whatever the underlying single-leg billing reports; a period with
/// no legs at all is a caller error, and so is a split period whose quantities
/// arrive as one period total (`TARIFWECHSEL_OHNE_TEILMENGEN`).
pub(crate) async fn dispatch_invoice_multi(
    deps: &BillingDeps,
    legs: &[TariffLeg],
    req: &CalculateRequest,
    malo_id: &str,
    rechnungsnummer: &str,
    run: RunId<'_>,
) -> BillingResult<Billed> {
    let Some((_, rest)) = legs.split_first() else {
        return Err(BillingError::bad_request(
            "NO_TARIFF_LEG",
            "a billing period needs at least one product assignment",
        ));
    };
    if !rest.is_empty() {
        refuse_unapportionable_quantities(legs, req, malo_id)?;
    }

    // The legs carry `/A`, `/B`, … for the trace; only the merged document is
    // issued, so only it consumes a number from the § 14 Abs. 4 Nr. 4 UStG
    // series.
    let leg_nr = |i: usize| {
        if rest.is_empty() {
            rechnungsnummer.to_owned()
        } else {
            format!(
                "{rechnungsnummer}/{}",
                (b'A' + u8::try_from(i).unwrap_or(0)) as char
            )
        }
    };

    // How the period's days divide among its legs: the ratio a quantity stated
    // once for the whole period is apportioned by.
    let leg_days: Vec<u32> = legs
        .iter()
        .map(|l| u32::try_from((l.to - l.from).whole_days() + 1).unwrap_or(1))
        .collect();

    let last = legs.len() - 1;
    let mut billed: Option<Billed> = None;
    for (i, leg) in legs.iter().enumerate() {
        let share = if rest.is_empty() {
            energy_billing::DayApportionment::whole()
        } else {
            energy_billing::DayApportionment::new(&leg_days, i)
        };
        let next = bill_leg(deps, leg, req, malo_id, &leg_nr(i), run, i == last, &share).await?;
        billed = Some(match billed {
            None => next,
            // The recipient travels **on** the invoice's context, and `merge`
            // keeps the first leg's — the same customer throughout a split
            // period.
            Some(mut acc) => {
                acc.rated_charges.extend(next.rated_charges);
                acc.invoice = acc.invoice.merge(next.invoice)?;
                acc
            }
        });
    }
    let billed = billed.expect("legs is non-empty");
    if !rest.is_empty() {
        billed.invoice.assert_valid();
        tracing::info!(
            %malo_id, legs = legs.len(), %rechnungsnummer,
            "billingd: period billed across a Tarifwechsel"
        );
    }
    Ok(billed)
}

/// Refuse a split period whose electricity or gas quantity arrives as one
/// figure for the whole of it.
///
/// Each leg is priced at its own tariff and its own statutory rates, so it needs
/// its own quantity. For electricity and gas the caller has a way to give it
/// one, and so is asked for it rather than having a period total divided:
///
/// - **`meter`** — [`TariffLeg::meter`] carries a reading per leg, which is the
///   shape the Tarifwechsel endpoint already sends. Omitted entirely, each leg
///   is read from `edmd` for its own dates.
/// - **`gas_meter`** carrying a volume or a kWh figure — omitted, `edmd`
///   answers per leg with the Brennwert and Zustandszahl that applied to those
///   days, which no apportionment of a period total can reconstruct.
///
/// Every other category is apportioned by days instead — see
/// [`energy_billing::DayApportionment`] — because mako reads it from nowhere
/// else and there is no per-leg field to fill in.
fn refuse_unapportionable_quantities(
    legs: &[TariffLeg],
    req: &CalculateRequest,
    malo_id: &str,
) -> BillingResult<()> {
    // One leg is one price for the whole period, so the period total *is* the
    // leg's quantity and there is nothing to apportion. Refusing here would
    // reject every ordinary single-tariff invoice.
    if legs.len() < 2 {
        return Ok(());
    }
    let mut carried: Vec<&str> = Vec::new();
    if req
        .solar_meter
        .as_ref()
        .is_some_and(|meter| meter.additional_supply_kwh.is_some())
    {
        carried.push("solar_meter");
    }
    if req.meter.is_some() && legs.iter().any(|l| l.meter.is_none()) {
        carried.push("meter");
    }
    // A gas block with no quantity in it states only conversion factors; the
    // reading itself still comes from edmd, per leg.
    if req
        .gas_meter
        .as_ref()
        .is_some_and(|m| m.messung_qm3 != Decimal::ZERO || m.kwh_hs.is_some())
    {
        carried.push("gas_meter");
    }
    if carried.is_empty() {
        return Ok(());
    }
    let spans: Vec<String> = legs
        .iter()
        .map(|l| format!("{}..{}", l.from, l.to))
        .collect();
    Err(BillingError::unprocessable(
        "TARIFWECHSEL_OHNE_TEILMENGEN",
        format!(
            "MaLo {malo_id}: the period splits into {} legs ({}) and the request states \
             {} for the period as a whole. Each leg is priced at its own tariff and \
             statutory rates, so it needs its own reading — supply the readings per leg, \
             omit them so edmd answers per leg, or bill the legs as separate periods.",
            legs.len(),
            spans.join(", "),
            carried.join(", "),
        ),
    ))
}

/// Bill one leg under its own statutory rates and its own share of the period.
///
/// Advances belong to the whole invoice. Only the last leg deducts them.
///
/// `share` is this leg's part of the quantities the caller stated once for the
/// whole period. mako has no other source for them and [`TariffLeg`] has no
/// field to carry them per leg, so they are apportioned by days rather than
/// refused or invented — see [`energy_billing::DayApportionment`], which also
/// says which figures are sums over days and which are carried whole. On a
/// one-leg period the share is the whole and nothing is touched.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
async fn bill_leg(
    deps: &BillingDeps,
    leg: &TariffLeg,
    req: &CalculateRequest,
    malo_id: &str,
    rechnungsnummer: &str,
    run: RunId<'_>,
    is_last: bool,
    share: &energy_billing::DayApportionment,
) -> BillingResult<Billed> {
    // A leg inside a VAT or levy window carries that window's rate — which is
    // the other reason a period is split, and why the rates are resolved per
    // leg rather than once for the whole period.
    // The nEHS certificate price is a series, read at the leg's own start: a
    // period split at a BEHG Stichtag is split precisely because the CO₂ price
    // changed inside it.
    let nehs = fetch_nehs_price(leg.tariff.category_str(), leg.from, &deps.productd).await;
    let rates = deps
        .cfg
        .try_regulatory_rates_for_period(leg.tariff.category_str(), leg.from, leg.to, nehs)
        .map_err(|e| BillingError::unprocessable("REGULATORY_RATES", e.to_string()))?;
    // The leg's own dates, its own reading where the caller supplied one, and
    // its share of every period total.
    let leg_req = CalculateRequest {
        period_from: leg.from.to_string(),
        period_to: leg.to.to_string(),
        meter: leg.meter.clone().or_else(|| req.meter.clone()),
        waerme_meter: req.waerme_meter.as_ref().map(|m| m.apportioned(share)),
        wasser_meter: req.wasser_meter.as_ref().map(|m| m.apportioned(share)),
        solar_meter: req.solar_meter.as_ref().map(|m| m.apportioned(share)),
        eeg_meter: req.eeg_meter.as_ref().map(|m| m.apportioned(share)),
        hems_meter: req.hems_meter.as_ref().map(|m| m.apportioned(share)),
        emobility_meter: req.emobility_meter.as_ref().map(|m| m.apportioned(share)),
        service_meter: req.service_meter.as_ref().map(|m| m.apportioned(share)),
        abschlaege: if is_last {
            req.abschlaege.clone()
        } else {
            Vec::new()
        },
        ..req.clone()
    };
    dispatch_invoice(
        deps,
        &leg.tariff,
        &leg_req,
        malo_id,
        rechnungsnummer,
        leg.from,
        leg.to,
        &rates,
        run,
    )
    .await
}

/// A priced period.
///
/// The party it is addressed to rides on `invoice.context.rechnungsempfaenger`,
/// which is what both document maps read. A second field here would reach the
/// EN 16931 map only, leaving the BO4E `Rechnung` mako stores and publishes
/// with a Rechnungsempfänger that has no name and no address.
///
/// It is `None` when `vertragd` is unreachable or the MaLo is uncontracted: the
/// document is then addressed to the Marktlokation and carries the resulting
/// BR-DE-8/9 findings, which is the documented degradation rather than a failed
/// billing run.
pub(crate) struct Billed {
    pub(crate) rated_charges: Vec<serde_json::Value>,
    pub(crate) invoice: Invoice,
}

/// Resolve the Zählernummer serving a MaLo via the marktd device registry:
/// MaLo → Lokationszuordnung (B5 graph) → MeLo → Zähler.
///
/// Returns the first registered Zähler of the first linked MeLo — the common
/// single-meter case. Multi-meter locations carry their per-meter identity in
/// `MeterInput::zaehlernummer` from the caller instead.
pub(crate) async fn resolve_zaehlernummer(
    marktd: &Arc<mako_markt::marktd_client::MarktdClient>,
    malo_id: &str,
) -> Option<String> {
    let edges = marktd.get_lokationen(malo_id, "malo", None).await.ok()?;
    let melo_id = edges
        .iter()
        .find(|e| e.nach_typ == mako_markt::domain::Lokationstyp::Melo)
        .map(|e| e.nach_id.clone())
        .or_else(|| {
            edges
                .iter()
                .find(|e| e.von_typ == mako_markt::domain::Lokationstyp::Melo)
                .map(|e| e.von_id.clone())
        })?;
    marktd
        .list_zaehler_ids(&melo_id)
        .await
        .ok()?
        .into_iter()
        .next()
}

/// The same calendar date one year earlier, clamped to the end of the month.
///
/// 29 February has no counterpart in a common year. Subtracting 365 days landed
/// on **1 March** — one day *past* the missing date, so the comparison window
/// (§40 Abs. 2 Nr. 7 EnWG) started after it should. Clamping to 28 February
/// keeps the window on the right side of the boundary.
pub(crate) fn year_earlier(d: time::Date) -> time::Date {
    let year = d.year() - 1;
    d.replace_year(year).unwrap_or_else(|_| {
        time::Date::from_calendar_date(year, time::Month::February, 28)
            .expect("28 February exists in every year")
    })
}

/// §40 Abs. 1 EnWG — when the next settlement falls due.
///
/// A period that spans whole calendar months advances by that many **months**,
/// so the January bill of a monthly contract announces 28 February and the
/// Q1 bill announces 30 June. Anything else (a move-in fragment, a Teilzeitraum)
/// advances by its own day count, which is the only meaning it has.
///
/// Adding the day count unconditionally — what this replaced — turned every
/// monthly invoice into an announcement three days into the month after next.
pub(crate) fn next_abrechnungstermin(from: time::Date, to: time::Date) -> Option<time::Date> {
    let next_start = to.next_day()?;
    if let Some(months) = whole_months(from, to) {
        // The next period is `months` long and starts the day after this one
        // ends; its last day is the day before the month after that.
        return next_start
            .checked_add(time::Duration::days(0))
            .and_then(|s| add_months(s, months))
            .and_then(time::Date::previous_day);
    }
    let days = (to - from).whole_days() + 1;
    next_start.checked_add(time::Duration::days(days - 1))
}

/// How many whole calendar months the period covers, if it covers whole ones.
fn whole_months(from: time::Date, to: time::Date) -> Option<i32> {
    if from.day() != 1 || to.next_day()?.day() != 1 {
        return None;
    }
    let months = (to.year() - from.year()) * 12 + i32::from(u8::from(to.month()))
        - i32::from(u8::from(from.month()))
        + 1;
    (months > 0).then_some(months)
}

/// Advance a first-of-month date by `months`.
fn add_months(d: time::Date, months: i32) -> Option<time::Date> {
    let zero_based = i32::from(u8::from(d.month())) - 1 + months;
    let year = d.year() + zero_based.div_euclid(12);
    let month = time::Month::try_from(u8::try_from(zero_based.rem_euclid(12) + 1).ok()?).ok()?;
    time::Date::from_calendar_date(year, month, 1).ok()
}

/// §40 Abs. 2 Nr. 7/8 EnWG — assemble the consumption comparison.
///
/// Prior-year consumption comes from edmd (soft dependency); the
/// comparable-customer-group annual value comes from operator config and is
/// pro-rated to the billing period. Returns `None` when neither source
/// yields a figure, so the engine omits the comparison positions instead of
/// rendering empty ones.
pub(crate) async fn resolve_verbrauchshistorie(
    cfg: &BillingdConfig,
    edmd: &Arc<EdmdClient>,
    malo_id: &str,
    period_from: time::Date,
    period_to: time::Date,
) -> Option<energy_billing::Verbrauchshistorie> {
    let vorjahr_kwh = match edmd
        .get_billing_period(malo_id, year_earlier(period_from), year_earlier(period_to))
        .await
    {
        Ok(Some(m)) if m.arbeitsmenge_kwh > Decimal::ZERO => Some(m.arbeitsmenge_kwh),
        Ok(_) => None,
        Err(e) => {
            tracing::debug!(%malo_id, error = %e, "billingd: no prior-year consumption from edmd");
            None
        }
    };

    let bundesdurchschnitt_kwh = cfg.vergleichsgruppe_kwh_pro_jahr.map(|annual| {
        let days = Decimal::from((period_to - period_from).whole_days() + 1);
        let year_days = Decimal::from(time::util::days_in_year(period_from.year()));
        billing::Rounding::HalfAwayFromZero.round(annual * days / year_days, 0)
    });

    if vorjahr_kwh.is_none() && bundesdurchschnitt_kwh.is_none() {
        return None;
    }
    Some(energy_billing::Verbrauchshistorie {
        vorjahr_kwh,
        bundesdurchschnitt_kwh,
        kundengruppe: cfg.vergleichsgruppe_label.clone(),
    })
}

/// § 40c Abs. 2 EnWG — the last day the invoice for a period ending
/// `period_to` may reach the customer; for a Schlussrechnung `period_to` is the
/// last day of supply.
pub(crate) fn sect40c_due_on(req: &CalculateRequest, period_to: time::Date) -> time::Date {
    mako_fristen::vorlauf::abrechnung_faellig(
        period_to,
        sect40c_art(req.schlussrechnung, req.monatliche_abrechnung),
    )
}

/// § 40c Abs. 2 EnWG — which deadline the invoice is owed under. The short
/// one follows the agreed **cadence**, not the length of the period billed.
const fn sect40c_art(
    schlussrechnung: bool,
    monatliche_abrechnung: bool,
) -> mako_fristen::vorlauf::Abrechnungsart {
    use mako_fristen::vorlauf::Abrechnungsart;
    if schlussrechnung {
        Abrechnungsart::Schlussrechnung
    } else if monatliche_abrechnung {
        Abrechnungsart::Monatlich
    } else {
        Abrechnungsart::Turnus
    }
}

#[cfg(test)]
mod reseller_tests {
    #[test]
    fn reverse_charge_requires_both_parties_to_cover_the_supply() {
        use mako_markt::domain::ElectricityResellerEvidence;
        use time::macros::date;
        let from = date!(2026 - 07 - 01);
        let until = date!(2026 - 07 - 31);
        let evidence = |valid_from, valid_until| ElectricityResellerEvidence {
            reference: "verified-document".into(),
            valid_from,
            valid_until,
        };
        let valid = [evidence(from, until)];
        let expired = [evidence(date!(2025 - 01 - 01), date!(2026 - 06 - 30))];
        let check = |issuer: &[ElectricityResellerEvidence],
                     recipient: &[ElectricityResellerEvidence]| {
            super::electricity_reverse_charge(true, true, issuer, recipient, from, until)
        };
        assert!(check(&valid, &valid).unwrap());
        let renewed = [
            evidence(date!(2026 - 07 - 16), until),
            evidence(from, date!(2026 - 07 - 15)),
        ];
        assert!(check(&renewed, &valid).unwrap());
        for (issuer, recipient, expected) in [
            (
                &[][..],
                &[][..],
                serde_json::json!([{"party":"issuer","reason":"missing"},{"party":"recipient","reason":"missing"}]),
            ),
            (
                &expired[..],
                &valid[..],
                serde_json::json!([{"party":"issuer","reason":"expired"}]),
            ),
            (
                &valid[..],
                &expired[..],
                serde_json::json!([{"party":"recipient","reason":"expired"}]),
            ),
            (
                &valid[..],
                &renewed[..1],
                serde_json::json!([{"party":"recipient","reason":"outside_validity"}]),
            ),
        ] {
            let refusal = check(issuer, recipient).unwrap_err();
            assert_eq!(
                refusal.status(),
                axum::http::StatusCode::UNPROCESSABLE_ENTITY
            );
            assert_eq!(refusal.code(), "RESELLER_EVIDENCE_REQUIRED");
            assert_eq!(refusal.body()["error"]["evidence"], expected);
        }
        assert!(!super::electricity_reverse_charge(false, true, &[], &[], from, until).unwrap());
        assert_eq!(
            super::electricity_reverse_charge(true, false, &valid, &valid, from, until)
                .unwrap_err()
                .code(),
            "RESELLER_SUPPLY_INAPPLICABLE"
        );
    }
}

#[cfg(test)]
mod termin_tests {
    use super::{next_abrechnungstermin, year_earlier};
    use time::macros::date;

    /// A monthly period announces the end of the following month — the previous
    /// day-count arithmetic announced 3 March for a January bill.
    #[test]
    fn a_calendar_month_advances_by_a_month() {
        assert_eq!(
            next_abrechnungstermin(date!(2026 - 01 - 01), date!(2026 - 01 - 31)),
            Some(date!(2026 - 02 - 28))
        );
        assert_eq!(
            next_abrechnungstermin(date!(2026 - 02 - 01), date!(2026 - 02 - 28)),
            Some(date!(2026 - 03 - 31))
        );
    }

    /// A quarter advances by a quarter, and a year by a year.
    #[test]
    fn multi_month_periods_keep_their_cadence() {
        assert_eq!(
            next_abrechnungstermin(date!(2026 - 01 - 01), date!(2026 - 03 - 31)),
            Some(date!(2026 - 06 - 30))
        );
        assert_eq!(
            next_abrechnungstermin(date!(2025 - 01 - 01), date!(2025 - 12 - 31)),
            Some(date!(2026 - 12 - 31))
        );
    }

    /// A fragment has no cadence to keep, so it advances by its own length.
    #[test]
    fn a_partial_period_advances_by_its_day_count() {
        // 10 days (12–21 June) → the next 10 days end on 1 July.
        assert_eq!(
            next_abrechnungstermin(date!(2026 - 06 - 12), date!(2026 - 06 - 21)),
            Some(date!(2026 - 07 - 01))
        );
    }

    /// 29 February clamps back to 28 February, not forward to 1 March.
    #[test]
    fn the_leap_day_clamps_backwards() {
        assert_eq!(year_earlier(date!(2024 - 02 - 29)), date!(2023 - 02 - 28));
        assert_eq!(year_earlier(date!(2026 - 07 - 19)), date!(2025 - 07 - 19));
    }
}

#[cfg(test)]
mod sect40c_tests {
    use super::sect40c_art;

    /// § 40c Abs. 2: six weeks is the rule.
    #[test]
    fn an_ordinary_abrechnung_has_six_weeks() {
        assert_eq!(sect40c_art(false, false).wochen(), 6);
    }

    /// Three weeks only where §40b Abs. 1 monthly billing applies.
    #[test]
    fn monthly_billing_has_three_weeks() {
        assert_eq!(sect40c_art(false, true).wochen(), 3);
    }

    /// A Schlussrechnung has six weeks from the end of the Lieferverhältnis,
    /// however short the final period is — the rule this replaced inferred
    /// "monthly" from the day count and warned about a ten-day move-out bill
    /// three weeks early.
    #[test]
    fn a_schlussrechnung_keeps_six_weeks_even_on_a_monthly_contract() {
        assert_eq!(sect40c_art(true, false).wochen(), 6);
        assert_eq!(sect40c_art(true, true).wochen(), 6);
    }
}

#[cfg(test)]
mod leg_summary_tests {
    use super::{LegSummary, TariffLeg};
    use energy_billing::Product;
    use time::macros::date;

    /// A config with no pinned VAT rate, so the statutory windows apply.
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

    fn gas_leg(from: time::Date, to: time::Date) -> TariffLeg {
        let tariff: Product = serde_json::from_value(serde_json::json!({
            "category": "GAS",
            "product_code": "GAS-BASIS",
            "gas_arbeitspreis_ct_per_kwh_hs": "9",
        }))
        .expect("a minimal GAS product");
        TariffLeg {
            tariff,
            from,
            to,
            meter: None,
        }
    }

    fn leg(code: &str) -> TariffLeg {
        let tariff: Product = serde_json::from_value(serde_json::json!({
            "category": "STROM",
            "product_code": code,
            "arbeitspreis_ct_per_kwh": "30",
        }))
        .expect("a minimal STROM product");
        TariffLeg {
            tariff,
            from: date!(2026 - 03 - 01),
            to: date!(2026 - 03 - 31),
            meter: None,
        }
    }

    #[test]
    fn a_single_leg_is_filed_under_its_own_product_and_category() {
        let s = LegSummary::of(&[leg("STROM-BASIS")]);
        assert_eq!(s.product_code, "STROM-BASIS");
        assert_eq!(s.category, "STROM");
    }

    #[test]
    fn a_leg_whose_reading_the_caller_supplied_is_never_split() {
        // Its consumption cannot be apportioned across the boundary without
        // inventing a reading; the rate resolution then refuses it by name.
        let mut l = gas_leg(date!(2024 - 03 - 01), date!(2024 - 04 - 30));
        l.meter = Some(energy_billing::MeterInput::default());
        let out = super::split_on_rate_boundaries(&cfg(), vec![l]);
        assert_eq!(out.len(), 1, "nothing can apportion a supplied reading");
    }

    /// Gas carried 7 % USt until 31.03.2024 and 19 % after (§ 28 Abs. 5/6
    /// UStG). A March–April period has no correct single rate; billing it whole
    /// charged the March portion — legally 7 % — at 19 %, and the result reads
    /// exactly like a correct invoice downstream.
    #[test]
    fn a_gas_period_crossing_the_vat_window_is_split_at_the_stichtag() {
        let out = super::split_on_rate_boundaries(
            &cfg(),
            vec![gas_leg(date!(2024 - 03 - 01), date!(2024 - 04 - 30))],
        );
        assert_eq!(out.len(), 2, "one leg per rate regime");
        assert_eq!(out[0].from, date!(2024 - 03 - 01));
        assert_eq!(out[0].to, date!(2024 - 03 - 31));
        assert_eq!(out[1].from, date!(2024 - 04 - 01));
        assert_eq!(out[1].to, date!(2024 - 04 - 30));
        assert_eq!(
            out[0].to.next_day().unwrap(),
            out[1].from,
            "the legs tile the period with no gap and no shared day"
        );
    }

    /// An annual Fernwärme invoice covers a year end, and the § 10 BEHG step
    /// there is the gas levy: a heat product's CO₂ cost is its own CO2KostAufG
    /// § 3 figure and is the same on both sides. Splitting there would yield two
    /// legs priced identically, so the period stays whole.
    #[test]
    fn a_year_crossing_waerme_period_stays_one_leg() {
        let tariff: Product = serde_json::from_value(serde_json::json!({
            "category": "WAERME",
            "product_code": "WAERME-BASIS",
            "waerme_arbeitspreis_ct_per_kwh": "11",
        }))
        .expect("a minimal WAERME product");
        let out = super::split_on_rate_boundaries(
            &cfg(),
            vec![TariffLeg {
                tariff,
                from: date!(2025 - 07 - 01),
                to: date!(2026 - 06 - 30),
                meter: None,
            }],
        );
        assert_eq!(out.len(), 1, "one CO₂ rate governs the whole heat year");
    }

    /// A gas price clause that adjusts inside the period has two prices: each
    /// part is billed at its own, from its own reading. Heat stays whole, and
    /// the engine refuses it with the date: § 24 Abs. 3 AVBFernwärmeV asks for a
    /// seasonal apportionment that days do not give.
    #[test]
    fn a_price_clause_adjustment_splits_gas_and_not_heat() {
        let clause = serde_json::json!({
            "base_price_ct_per_kwh": "8", "base_date": "2025-01-01",
            "fixed_share": "0.5", "price_decimals": 2, "index_lag_months": 0,
            "adjustment_dates": [{"month": 5, "day": 1}],
            "indices": [{"name": "TTF", "weight": "0.5", "base_value": "30"}],
        });
        let legs = |category: &str, key: &str| {
            let tariff: Product = serde_json::from_value(serde_json::json!({
                "category": category, "product_code": "P-KLAUSEL", key: clause,
            }))
            .expect("a product with a clause");
            super::split_on_rate_boundaries(
                &cfg(),
                vec![TariffLeg {
                    tariff,
                    from: date!(2026 - 04 - 01),
                    to: date!(2026 - 06 - 30),
                    meter: None,
                }],
            )
            .into_iter()
            .map(|l| (l.from, l.to))
            .collect::<Vec<_>>()
        };
        assert_eq!(
            legs("GAS", "gas_indexed_price"),
            [
                (date!(2026 - 04 - 01), date!(2026 - 04 - 30)),
                (date!(2026 - 05 - 01), date!(2026 - 06 - 30)),
            ]
        );
        assert_eq!(legs("WAERME", "waerme_indexed_price").len(), 1);
    }

    #[test]
    fn a_period_inside_one_rate_regime_stays_one_leg() {
        let out = super::split_on_rate_boundaries(&cfg(), vec![leg("STROM-BASIS")]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].from, date!(2026 - 03 - 01));
        assert_eq!(out[0].to, date!(2026 - 03 - 31));
    }

    #[test]
    fn a_split_period_names_every_product_it_touched() {
        // The record has to say which prices the document actually contains;
        // filing it under one of the two hid the other from every later query.
        let s = LegSummary::of(&[leg("STROM-ALT"), leg("STROM-NEU")]);
        assert_eq!(s.product_code, "STROM-ALT+STROM-NEU");
        assert_eq!(s.category, "TARIFWECHSEL");
    }
}

#[cfg(test)]
mod quantity_source_tests {
    use super::{TariffLeg, refuse_unapportionable_quantities, require_coverage, require_meter};
    use crate::handlers::CalculateRequest;
    use energy_billing::{MeterInput, Product, Quantities, WaermeMeterInput};
    use rust_decimal::dec;
    use time::macros::date;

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

    /// One leg for January, a second for February — the shape of a period split
    /// by a price change or a levy Stichtag.
    fn strom_legs(n: usize) -> Vec<TariffLeg> {
        let tariff: Product = serde_json::from_value(serde_json::json!({
            "category": "STROM",
            "product_code": "STROM-BASIS",
            "arbeitspreis_ct_per_kwh": "30",
        }))
        .expect("a minimal STROM product");
        let spans = [
            (date!(2026 - 01 - 01), date!(2026 - 01 - 31)),
            (date!(2026 - 02 - 01), date!(2026 - 02 - 28)),
        ];
        spans
            .into_iter()
            .take(n)
            .map(|(from, to)| TariffLeg {
                tariff: tariff.clone(),
                from,
                to,
                meter: None,
            })
            .collect()
    }

    /// A category mako reads from nowhere else has to be told the quantity: an
    /// all-zero default bills the Grundpreis and calls the period settled.
    #[test]
    fn a_category_with_no_meter_source_refuses_a_missing_reading() {
        let err = require_meter::<WaermeMeterInput>(None, "WAERME", "51238696781")
            .expect_err("no source, no invoice");
        assert_eq!(err.code(), "NO_METER_DATA");
        assert!(
            require_meter(Some(WaermeMeterInput::default()), "WAERME", "51238696781").is_ok(),
            "a supplied reading is billed, zero or not"
        );
    }

    /// Each leg of a split period is priced at its own tariff, so it needs its
    /// own quantity: one period total cannot be divided into them.
    #[test]
    fn a_split_period_refuses_a_period_total_quantity() {
        let req = CalculateRequest {
            meter: Some(MeterInput::default()),
            ..Default::default()
        };
        let err = refuse_unapportionable_quantities(&strom_legs(2), &req, "51238696781")
            .expect_err("nothing can apportion a period total across two prices");
        assert_eq!(err.code(), "TARIFWECHSEL_OHNE_TEILMENGEN");
    }

    /// A period with one price has one tariff to price its total at.
    #[test]
    fn an_unsplit_period_takes_a_period_total_quantity() {
        let req = CalculateRequest {
            meter: Some(MeterInput::default()),
            ..Default::default()
        };
        assert!(refuse_unapportionable_quantities(&strom_legs(1), &req, "51238696781").is_ok());
    }

    /// A caller that supplied a reading **per leg** has apportioned it already.
    #[test]
    fn legs_carrying_their_own_readings_are_billed() {
        let req = CalculateRequest {
            meter: Some(MeterInput::default()),
            ..Default::default()
        };
        let mut legs = strom_legs(2);
        for leg in &mut legs {
            leg.meter = Some(MeterInput::default());
        }
        assert!(refuse_unapportionable_quantities(&legs, &req, "51238696781").is_ok());
    }

    /// § 40a Abs. 2 EnWG lets a period the supplier cannot fully measure be
    /// billed on a labelled estimate, so mako gates nothing until an operator
    /// sets a floor. One late MSCONS day in a 31-day month reports 96.77 %, and
    /// refusing it spends the § 40c Abs. 2 six weeks waiting for a reading.
    #[test]
    fn an_unconfigured_coverage_floor_refuses_nothing() {
        for pct in [dec!(96.77), dec!(9.68), dec!(0)] {
            let q = Quantities {
                electricity: Some(MeterInput {
                    arbeitsmenge_kwh: dec!(500),
                    coverage_pct: Some(pct),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(
                require_coverage(
                    &cfg(),
                    &q,
                    "51238696781",
                    date!(2026 - 01 - 01),
                    date!(2026 - 01 - 31),
                )
                .is_ok(),
                "coverage {pct} % is billable as a § 40a Abs. 2 estimate"
            );
        }
    }

    /// An operator who sets a floor gets one: below it the period is refused,
    /// at it and above it billed.
    #[test]
    fn a_configured_coverage_floor_binds_below_itself() {
        let mut cfg = cfg();
        cfg.min_meter_coverage_pct = Some(dec!(95));
        let with = |pct| Quantities {
            electricity: Some(MeterInput {
                arbeitsmenge_kwh: dec!(500),
                coverage_pct: Some(pct),
                ..Default::default()
            }),
            ..Default::default()
        };
        let err = require_coverage(
            &cfg,
            &with(dec!(9.68)),
            "51238696781",
            date!(2026 - 01 - 01),
            date!(2026 - 01 - 31),
        )
        .expect_err("three days of readings are under the operator's floor");
        assert_eq!(err.code(), "INCOMPLETE_METER_DATA");
        assert!(
            require_coverage(
                &cfg,
                &with(dec!(95)),
                "51238696781",
                date!(2026 - 01 - 01),
                date!(2026 - 01 - 31),
            )
            .is_ok(),
            "the floor itself is covered enough"
        );
    }

    /// A Fernwärme period is billed from the caller's figures alone — mako reads
    /// heat from nowhere else and a leg carries no heat reading of its own — so
    /// a split period apportions the period total rather than refusing it.
    /// Refusing it would leave the caller nothing to do: the heat block is
    /// required, and its presence would be the ground for the refusal.
    #[test]
    fn a_split_period_bills_a_caller_only_quantity_by_apportioning_it() {
        let req = CalculateRequest {
            waerme_meter: Some(WaermeMeterInput {
                kwh_waerme: dec!(12000),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(
            refuse_unapportionable_quantities(&strom_legs(2), &req, "51238696781").is_ok(),
            "a heat period total is apportioned, not refused"
        );
    }

    /// The legs of a split period sum back to the quantity the caller stated,
    /// each in proportion to its days — 31 of 59 and 28 of 59 here.
    #[test]
    fn apportioned_legs_sum_back_to_the_period_total() {
        let legs = strom_legs(2);
        let days: Vec<u32> = legs
            .iter()
            .map(|l| u32::try_from((l.to - l.from).whole_days() + 1).expect("a short leg"))
            .collect();
        assert_eq!(days, vec![31, 28]);
        let total = dec!(12000);
        let parts: Vec<_> = (0..legs.len())
            .map(|i| {
                WaermeMeterInput {
                    kwh_waerme: total,
                    ..Default::default()
                }
                .apportioned(&energy_billing::DayApportionment::new(&days, i))
                .kwh_waerme
            })
            .collect();
        assert_eq!(
            parts.iter().copied().sum::<rust_decimal::Decimal>(),
            total,
            "no kWh is created or lost by the split: {parts:?}"
        );
        assert!(
            parts[0] > parts[1],
            "the longer leg carries more: {parts:?}"
        );
    }

    /// A gas block that carries only conversion factors states no quantity, so
    /// edmd still answers per leg and there is nothing to refuse.
    #[test]
    fn a_gas_block_without_a_reading_does_not_block_a_split_period() {
        let req = CalculateRequest {
            gas_meter: Some(energy_billing::GasMeterInput {
                brennwert_kwh_per_qm3: Some(dec!(11.5)),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(refuse_unapportionable_quantities(&strom_legs(2), &req, "51238696781").is_ok());
        let with_reading = CalculateRequest {
            gas_meter: Some(energy_billing::GasMeterInput {
                messung_qm3: dec!(900),
                ..Default::default()
            }),
            ..Default::default()
        };
        let err = refuse_unapportionable_quantities(&strom_legs(2), &with_reading, "51238696781")
            .expect_err("edmd holds the Brennwert of each leg's own days");
        assert_eq!(err.code(), "TARIFWECHSEL_OHNE_TEILMENGEN");
    }

    /// A fully delivered period bills, and a source that states no coverage
    /// makes no claim about completeness either way.
    #[test]
    fn full_coverage_and_an_unstated_coverage_both_bill() {
        for pct in [Some(dec!(100)), None] {
            let q = Quantities {
                electricity: Some(MeterInput {
                    arbeitsmenge_kwh: dec!(500),
                    coverage_pct: pct,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(
                require_coverage(
                    &cfg(),
                    &q,
                    "51238696781",
                    date!(2026 - 01 - 01),
                    date!(2026 - 01 - 31),
                )
                .is_ok(),
                "coverage {pct:?} must bill"
            );
        }
    }
}

/// The § 38 Abs. 4 EnWG three-month limit, from `vertragd`'s answer to the wire.
///
/// `BillingContext::vertragsart` was never set anywhere in `billingd`, so it was
/// `Sondervertrag` on every invoice the service produced. The engine's Pass 0
/// refuses an Ersatzversorgung period past three months
/// (`ERSATZVERSORGUNG_UEBER_3_MONATE`, `WarningSeverity::Error` →
/// `EngineError::ValidationBlocked`), but that branch is gated on
/// `vertragsart == Ersatzversorgung` — so the whole guard was dead in
/// production: a substitute supply running past its statutory end billed
/// cleanly, as a freely negotiated contract, and the `mako:vertragsart`
/// ZusatzAttribut disclosed the wrong regime.
///
/// These build the context the way [`bill_one`] builds it — regime and
/// Vertragsbeginn out of the same `vertragd` answer — and run it through the
/// engine and this service's own error mapping.
#[cfg(test)]
mod ersatzversorgung_limit_tests {
    use crate::clients::VertragByMalo;
    use energy_billing::{
        BillingContext, BillingEngine, BillingPeriod, InvoiceType, Quantities, RegulatoryRates,
    };
    use rust_decimal::dec;
    use time::macros::date;

    fn vertrag(vertragsart: &str, vertragsbeginn: &str) -> VertragByMalo {
        serde_json::from_value(serde_json::json!({
            "vertrag": {
                "id": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
                "vertrags_nr": "VV-2026-00000001",
                "vertragsart": vertragsart,
                "vertragsbeginn": vertragsbeginn,
                "vertragsende": null,
                "kuendigungsfrist_monate": 1,
            },
            "naechstmoeglicher_kuendigungstermin": null,
        }))
        .expect("by-malo answer")
    }

    /// The two lines `bill_one` sets from the contract answer, in isolation.
    fn context(v: &VertragByMalo, from: time::Date, to: time::Date) -> BillingContext {
        BillingContext {
            malo_id: "51238696781".to_owned(),
            lf_mp_id: "9900111000002".to_owned(),
            rechnungsnummer: "RE-2026-0001".to_owned(),
            issue_date: Some(to),
            period: BillingPeriod::new(from, to).expect("period"),
            invoice_type: InvoiceType::Initial,
            regulatory_rates: RegulatoryRates::default(),
            vertragsart: v.vertrag.regime(),
            vertragsbeginn: Some(v.vertrag.vertragsbeginn),
            vertragsende: v.vertrag.vertragsende,
            ..Default::default()
        }
    }

    fn quantities() -> Quantities {
        Quantities {
            electricity: Some(energy_billing::MeterInput {
                arbeitsmenge_kwh: dec!(500),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// Supply that began on 1 January cannot lawfully still be Ersatzversorgung
    /// in May, so the invoice for May is refused — as a 422 the caller can act
    /// on, naming the code.
    #[test]
    fn an_ersatzversorgung_past_three_months_is_refused_through_the_service() {
        let v = vertrag("ERSATZVERSORGUNG", "2026-01-01");
        let ctx = context(&v, date!(2026 - 05 - 01), date!(2026 - 05 - 31));
        let err = BillingEngine::new()
            .bill(ctx, &quantities())
            .expect_err("§ 38 Abs. 4 EnWG bars a fourth month of Ersatzversorgung");

        let mapped: crate::error::BillingError = err.into();
        assert_eq!(
            mapped.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        let body = mapped.body();
        assert_eq!(body["error"]["code"], "VALIDATION_BLOCKED");
        assert!(
            body["error"]["warnings"]
                .as_array()
                .expect("warnings")
                .iter()
                .any(|w| w["code"] == "ERSATZVERSORGUNG_UEBER_3_MONATE"),
            "the refusal must name the statutory limit: {body}"
        );
    }

    /// The first three months bill normally — the guard is a limit, not a ban.
    #[test]
    fn an_ersatzversorgung_inside_three_months_bills() {
        let v = vertrag("ERSATZVERSORGUNG", "2026-01-01");
        let ctx = context(&v, date!(2026 - 02 - 01), date!(2026 - 02 - 28));
        BillingEngine::new()
            .bill(ctx, &quantities())
            .expect("February is inside the three months");
    }

    /// …and the regime has to come off the wire for any of it to happen.
    ///
    /// This is the state `billingd` shipped in: nothing set `vertragsart`, so
    /// the same period billed cleanly as a Sondervertrag. Fails if the field is
    /// dropped again.
    #[test]
    fn without_the_regime_the_statutory_limit_cannot_fire() {
        let v = vertrag("ERSATZVERSORGUNG", "2026-01-01");
        let mut ctx = context(&v, date!(2026 - 05 - 01), date!(2026 - 05 - 31));
        ctx.vertragsart = energy_billing::Vertragsart::Sondervertrag;
        assert!(
            BillingEngine::new().bill(ctx, &quantities()).is_ok(),
            "a Sondervertrag has no three-month limit — which is exactly why the \
             regime must be read from vertragd rather than defaulted"
        );
    }

    /// `bill_one` must actually set it. The engine guard and the wire field are
    /// both in place; the seam between them is one line, and it is the line
    /// that was missing.
    #[test]
    fn bill_one_sets_the_regime_from_the_contract() {
        let src = include_str!("dispatch.rs");
        let start = src
            .find("let ctx = BillingContext {")
            .expect("bill_one's context");
        let body = &src[start..start + 4000];
        assert!(
            body.contains("vertragsart:") && body.contains("regime()"),
            "bill_one must set BillingContext::vertragsart from the vertragd answer"
        );
    }
}

#[cfg(test)]
mod sharing_allocation_tests {
    use super::build_quantities;
    use crate::clients::{BillingDeps, EdmdClient, OutputdClient, ProductdClient, VertragdClient};
    use crate::handlers::CalculateRequest;
    use energy_billing::{MeterInput, Product};
    use rust_decimal::dec;
    use std::sync::Arc;
    use time::macros::date;

    /// An edmd that knows the participant `51238696012` and no other MaLo.
    const PLANT: &str = "DE0001234567890000000000000000001";

    async fn edmd() -> String {
        allocation_server(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "malo_id": "51238696012",
                "community_id": "DE0001234567890000000000000000001",
                "interval_count": 2976,
                "allocated_kwh": "123.456789",
                "total_production_kwh": "900",
                "total_pool_kwh": "900",
                "total_allocated_kwh": "800",
                "unallocated_kwh": "100",
                "consumption_kwh": "124",
                "net_grid_draw_kwh": "0.543211",
            }),
        )
        .await
    }

    async fn allocation_server(
        status: axum::http::StatusCode,
        response: serde_json::Value,
    ) -> String {
        use axum::routing::get;
        let app = axum::Router::new().route(
            "/api/v1/sharing/participants/{malo_id}/allocation",
            get(
                move |axum::extract::Path(malo): axum::extract::Path<String>,
                      axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let mut body = response.clone();
                    if status.is_success() {
                        body.as_object_mut()
                            .unwrap()
                            .entry("malo_id")
                            .or_insert(serde_json::json!(malo));
                        if let Some(count) = body["interval_count"].as_u64() && count > 0 && body.get("trace").is_none() {
                            let mut values = vec![serde_json::json!("0"); count as usize];
                            values[0] = body["allocated_kwh"].clone();
                            body["trace"] = serde_json::json!({"from":query["from"], "step_minutes":15,"unit":"KWH","values":values});
                        }
                        for key in ["from", "to", "community_id"] {
                            body.as_object_mut()
                                .unwrap()
                                .entry(key)
                                .or_insert(serde_json::json!(query[key]));
                        }
                    }
                    async move {
                        if malo == "51238696012" {
                            (status, axum::Json(body)).into_response()
                        } else {
                            axum::http::StatusCode::NOT_FOUND.into_response()
                        }
                    }
                },
            ),
        );
        let app = app.route("/api/v1/vertraege/by-malo/{id}", get(|| async { axum::Json(serde_json::json!({
            "vertrag":{"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","vertrags_nr":"VV-1","vertragsart":"SONDERVERTRAG","vertragsbeginn":"2026-01-01","kuendigungsfrist_monate":1},
            "komponente":{"sharing_community_id":PLANT}
        })) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    use axum::response::IntoResponse as _;

    fn deps(edmd_url: &str) -> BillingDeps {
        let cfg: crate::config::BillingdConfig = serde_json::from_value(serde_json::json!({
            "database": { "url": "postgres://localhost/x" },
            "tenant": "9900357000004",
            "productd_url": "http://127.0.0.1:9",
            "edmd_url": edmd_url,
            "marktd_url": "http://127.0.0.1:9"
        }))
        .expect("config parses");
        BillingDeps {
            cfg: Arc::new(cfg),
            productd: Arc::new(ProductdClient::new("http://127.0.0.1:9", None)),
            edmd: Arc::new(EdmdClient::new(edmd_url, None)),
            marktd: Arc::new(mako_markt::marktd_client::MarktdClient::new(
                "http://127.0.0.1:9",
                secrecy::SecretString::from(String::new()),
                reqwest::Client::new(),
            )),
            vertragd: Arc::new(VertragdClient::new(edmd_url, None)),
            outputd: Arc::new(OutputdClient::new("http://127.0.0.1:9", None)),
            accountingd: None,
        }
    }

    fn sharing() -> Product {
        serde_json::from_value(serde_json::json!({
            "category": "SHARING",
            "strom": { "arbeitspreis_ct_per_kwh": "30" },
            "sharing_credit_ct_per_kwh": "12",
        }))
        .expect("a SHARING product")
    }

    fn req() -> CalculateRequest {
        CalculateRequest {
            lf_mp_id: "9900357000004".into(),
            meter: Some(MeterInput {
                arbeitsmenge_kwh: dec!(300),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// **Invariant: the § 42c credit is edmd's allocation, never a figure the
    /// caller hands in.** The credited kWh are the participant's sum of
    /// capped quarter-hour shares as edmd serves them, and the community is
    /// the one edmd names.
    #[tokio::test]
    async fn a_sharing_period_credits_edmds_allocation() {
        let url = edmd().await;
        let (q, _) = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            date!(2026 - 07 - 01),
            date!(2026 - 07 - 31),
        )
        .await
        .expect("billed");
        let share = q.energy_share.expect("the allocation reaches the product");
        assert_eq!(share.allocated_kwh, dec!(123.456789));
        assert_eq!(
            share.gemeinschaft_id.as_deref(),
            Some("DE0001234567890000000000000000001")
        );
    }

    #[tokio::test]
    async fn a_balanced_trace_cannot_authorize_an_impossible_credit() {
        use axum::http::StatusCode;
        use serde_json::json;
        let day = date!(2026 - 03 - 29);
        // Signed generation can fall below the sum of the clamped pools.
        let balance = json!({
            "interval_count":92, "allocated_kwh":"2",
            "total_production_kwh":"-1", "total_pool_kwh":"5",
            "total_allocated_kwh":"3","unallocated_kwh":"2",
            "consumption_kwh":"3","net_grid_draw_kwh":"1"
        });
        let bill = async |reply| {
            let url = allocation_server(StatusCode::OK, reply).await;
            build_quantities(
                &deps(&url),
                Some(PLANT),
                &sharing(),
                &req(),
                "51238696012",
                day,
                day,
            )
            .await
        };
        let (q, _) = bill(balance.clone()).await.expect("92 quarters");
        let share = q.energy_share.unwrap();
        assert_eq!(share.allocated_kwh, dec!(2));
        assert_eq!(share.total_plant_generation_kwh, Some(dec!(-1)));
        for (field, value) in [
            ("total_pool_kwh", json!("1")),
            ("total_pool_kwh", json!("-1")),
            ("total_production_kwh", json!("5.01")),
            ("total_production_kwh", json!(null)),
            ("total_allocated_kwh", json!("1")),
            ("unallocated_kwh", json!("-1")),
            ("consumption_kwh", json!("-1")),
            ("net_grid_draw_kwh", json!("0")),
            ("consumption_kwh", json!("3.00000000000000000000000000001")),
            ("total_pool_kwh", json!(5)),
            ("consumption_kwh", json!("3_0")),
            (
                "total_allocated_kwh",
                json!("79228162514264337593543950335"),
            ),
        ] {
            let mut reply = balance.clone();
            reply[field] = value;
            let err = bill(reply).await.expect_err(field);
            assert_eq!(err.code(), "SHARING_BALANCE_INVALID", "{field}");
        }
        let mut reply = balance;
        reply["total_allocated_kwh"] = json!("1");
        reply["unallocated_kwh"] = json!("4");
        assert_eq!(
            bill(reply)
                .await
                .expect_err("participant exceeds community")
                .code(),
            "SHARING_BALANCE_INVALID"
        );
    }

    #[tokio::test]
    async fn a_sharing_total_must_equal_its_quarters() {
        let url = allocation_server(axum::http::StatusCode::OK, serde_json::json!({
            "interval_count":96, "allocated_kwh":"1",
            "trace":{"from":"2026-07-01T22:00:00Z","step_minutes":15,"unit":"KWH","values":vec!["0";96]}
        })).await;
        let day = date!(2026 - 07 - 02);
        let error = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "SHARING_TRACE_INVALID");
    }

    /// **Invariant: a SHARING period without an allocation is refused.**
    /// Billed without one, the invoice charges the full supply and drops the
    /// § 42c credit, and reads like an ordinary bill.
    #[tokio::test]
    async fn a_sharing_period_without_an_allocation_is_refused() {
        let url = edmd().await;
        let err = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696020",
            date!(2026 - 07 - 01),
            date!(2026 - 07 - 31),
        )
        .await
        .expect_err("no allocation, no invoice");
        assert_eq!(err.code(), "SHARING_ALLOCATION_MISSING");
    }

    #[tokio::test]
    async fn an_incomplete_or_refused_allocation_never_becomes_an_invoice_credit() {
        use axum::http::StatusCode;
        use serde_json::json;
        let day = date!(2026 - 10 - 25);
        let unavailable = json!({"code":"sharing_quarter_unavailable","melo_id":"DE0001234567890000000000000000001",
            "interval_from":"2026-10-25T01:00:00Z","direction":"EXPORT"});
        let url = allocation_server(StatusCode::UNPROCESSABLE_ENTITY, unavailable).await;
        let err = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect_err("a refused quarter prevents the credit");
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err.code(), "sharing_quarter_unavailable");
        assert_eq!(err.body()["error"]["interval_from"], "2026-10-25T01:00:00Z");
        let url = allocation_server(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"code":"sharing_roster_changes", "virtual_malo_id":"10001234558",
                    "community_id":"DE0001234567890000000000000000001","valid_from":"2026-10-25"}),
        )
        .await;
        let err = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect_err("a changing roster prevents the credit");
        assert_eq!(err.code(), "sharing_roster_changes");
        assert_eq!(err.body()["error"]["valid_from"], "2026-10-25");
        assert_eq!(err.body()["error"]["virtual_malo_id"], "10001234558");
        let url = allocation_server(
            StatusCode::OK,
            json!({"interval_count":96,"allocated_kwh":"0"}),
        )
        .await;
        let err = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect_err("the autumn clock change requires 100 quarters");
        assert_eq!(err.code(), "SHARING_ALLOCATION_INCOMPLETE");
        assert_eq!(err.body()["error"]["expected_intervals"], 100);
        let url = allocation_server(
            StatusCode::OK,
            json!({"interval_count":100,"allocated_kwh":"0",
                "total_production_kwh":"-2","total_pool_kwh":"0",
                "total_allocated_kwh":"0","unallocated_kwh":"0",
                "consumption_kwh":"3","net_grid_draw_kwh":"3"}),
        )
        .await;
        let (q, _) = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect("complete zero generation is billable");
        assert_eq!(q.energy_share.unwrap().allocated_kwh, dec!(0));
        let url = allocation_server(StatusCode::SERVICE_UNAVAILABLE, json!({})).await;
        let err = build_quantities(
            &deps(&url),
            Some(PLANT),
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect_err("an unavailable source stops the invoice");
        assert_eq!(err.code(), "UPSTREAM_UNAVAILABLE");
    }

    #[tokio::test]
    async fn sharing_evidence_must_match_the_agreement_and_both_window_bounds() {
        use axum::http::StatusCode;
        use serde_json::json;
        let day = date!(2026 - 10 - 25);
        let err = build_quantities(
            &deps("http://127.0.0.1:9"),
            None,
            &sharing(),
            &req(),
            "51238696012",
            day,
            day,
        )
        .await
        .expect_err("unbound contract");
        assert_eq!(err.code(), "SHARING_COMMUNITY_MISSING");
        for (key, value, code) in [
            (
                "malo_id",
                json!("51238696020"),
                "SHARING_ALLOCATION_MISMATCH",
            ),
            (
                "community_id",
                json!("DE0001234567890000000000000000002"),
                "SHARING_ALLOCATION_MISMATCH",
            ),
            (
                "from",
                json!("2026-10-24T21:45:00Z"),
                "SHARING_ALLOCATION_MISMATCH",
            ),
            ("to", json!(null), "SHARING_ALLOCATION_MISMATCH"),
            (
                "allocated_kwh",
                json!("-0.1"),
                "SHARING_ALLOCATION_NEGATIVE",
            ),
        ] {
            let mut reply = json!({"allocated_kwh":"0","interval_count":100});
            reply[key] = value;
            let url = allocation_server(StatusCode::OK, reply).await;
            let err = build_quantities(
                &deps(&url),
                Some(PLANT),
                &sharing(),
                &req(),
                "51238696012",
                day,
                day,
            )
            .await
            .expect_err("different or invalid evidence");
            assert_eq!(err.code(), code, "{key}");
        }
        for (code, key, value) in [
            ("sharing_window_unaligned", "until", "2026-10-25T01:03:00Z"),
            ("sharing_total_unrepresentable", "malo_id", "51238696020"),
            ("sharing_roster_unavailable", "community_id", PLANT),
        ] {
            let mut reply = json!({"code":code});
            reply[key] = json!(value);
            let status = if code == "sharing_window_unaligned" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            let url = allocation_server(status, reply).await;
            let err = build_quantities(
                &deps(&url),
                Some(PLANT),
                &sharing(),
                &req(),
                "51238696012",
                day,
                day,
            )
            .await
            .expect_err("refusal");
            assert_eq!(err.code(), code);
            assert_eq!(err.body()["error"][key], value);
        }
    }

    /// **Invariant: the share edmd allocates is the credit on the invoice, and
    /// the invoice's gross — what accountingd books — carries it.**
    ///
    /// The `de.mako.billing.rechnung.erstellt` fields accountingd reads are pinned
    /// in `tests/fixtures/sharing_rechnung_erstellt.json`; accountingd's
    /// `sharing_booking` test books that fixture through its webhook and
    /// asserts the receivable equals its `gesamtbrutto`. Regenerate with
    /// `BLESS_SHARING_FIXTURE=1` and read the diff.
    #[tokio::test]
    async fn the_allocated_share_is_the_credit_accountingd_books() {
        use super::{RunId, dispatch_invoice};
        let url = edmd().await;
        let deps = deps(&url);
        let (from, to) = (date!(2026 - 07 - 01), date!(2026 - 07 - 31));
        let rates = deps
            .cfg
            .try_regulatory_rates_for_period("SHARING", from, to, None)
            .expect("July 2026 has one rate");
        let invoice = dispatch_invoice(
            &deps,
            &sharing(),
            &req(),
            "51238696012",
            "RE-2026-000042",
            from,
            to,
            &rates,
            RunId::NONE,
        )
        .await
        .expect("billed")
        .invoice;
        let credit = invoice
            .positions
            .iter()
            .find(|p| p.category == energy_billing::PositionCategory::EnergyShare)
            .expect("the § 42c credit is on the invoice");
        assert_eq!(
            credit.quantity,
            dec!(123.456789),
            "edmd's allocation, unchanged"
        );
        assert_eq!(
            credit.net_eur,
            dec!(-14.81),
            "123.456789 kWh × 12 ct, credited"
        );

        let ce = crate::handlers::rechnung_erstellt_ce(
            "stadtwerke-musterstadt",
            uuid::Uuid::nil(),
            "51238696012",
            "9900357000004",
            &invoice.to_rechnung_json().unwrap(),
            false,
        )
        .unwrap();
        let data = serde_json::to_value(&ce).expect("serialises")["data"].clone();
        let rechnung = &data["rechnung"];
        let contract = serde_json::json!({
            "malo_id": data["malo_id"],
            "lf_mp_id": data["lf_mp_id"],
            "is_correction": data["is_correction"],
            "rechnung": {
                "rechnungsnummer": rechnung["rechnungsnummer"],
                "gesamtbrutto": rechnung["gesamtbrutto"],
                "zuZahlen": rechnung["zuZahlen"],
            },
        });
        assert_eq!(
            contract["rechnung"]["gesamtbrutto"]["wert"],
            invoice.brutto_eur.to_string(),
            "the event carries the invoice's gross, credit included"
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sharing_rechnung_erstellt.json");
        let rendered = serde_json::to_string_pretty(&contract).expect("json") + "\n";
        if std::env::var_os("BLESS_SHARING_FIXTURE").is_some() {
            std::fs::write(&path, &rendered).expect("bless");
        }
        let pinned = std::fs::read_to_string(&path)
            .expect("the fixture exists — run with BLESS_SHARING_FIXTURE=1");
        assert_eq!(rendered, pinned, "accountingd books the pinned fixture");
    }

    /// A request body carrying its own allocation is refused at the door.
    #[test]
    fn a_body_naming_an_allocation_is_refused() {
        let err = serde_json::from_value::<CalculateRequest>(serde_json::json!({
            "period_from": "2026-07-01",
            "period_to": "2026-07-31",
            "energy_share": { "allocated_kwh": "500" },
        }))
        .expect_err("the allocation is edmd's");
        assert!(err.to_string().contains("energy_share"), "{err}");
    }
}

#[cfg(test)]
mod sect14a_selection_tests {
    use super::select_sect14a;
    use crate::clients::Sect14aSlice;
    use energy_billing::ControllableLoadProduct;
    use rust_decimal::dec;
    use time::macros::date;

    /// A product pricing both base modules — what a catalogue offering either
    /// carries.
    fn product() -> ControllableLoadProduct {
        ControllableLoadProduct {
            sect14a_modul1_pauschale_eur_per_year: Some(dec!(110)),
            sect14a_modul2_nne_reduktion_ct_per_kwh: Some(dec!(4.5)),
            ..Default::default()
        }
    }

    fn slice(module: &[&str], von: time::Date, bis: Option<time::Date>) -> Sect14aSlice {
        Sect14aSlice {
            module: module.iter().map(|m| (*m).to_owned()).collect(),
            gueltig_von: von,
            gueltig_bis: bis,
        }
    }

    fn select(slices: &[Sect14aSlice]) -> crate::error::BillingResult<ControllableLoadProduct> {
        select_sect14a(
            &product(),
            slices,
            "51238696012",
            date!(2026 - 11 - 01),
            date!(2026 - 11 - 30),
        )
    }

    /// **Invariant: the reduction billed is the module the customer holds,
    /// never every module the product prices.** A Modul 1 customer on a
    /// product that also prices Modul 2 is billed Modul 1 alone, and the
    /// other way round.
    #[test]
    fn the_recorded_module_selects_the_reduction() {
        let m1 = select(&[slice(&["MODUL_1"], date!(2026 - 11 - 01), None)]).expect("Modul 1");
        assert_eq!(m1.sect14a_modul1_pauschale_eur_per_year, Some(dec!(110)));
        assert_eq!(m1.sect14a_modul2_nne_reduktion_ct_per_kwh, None);

        let m2 = select(&[slice(&["MODUL_2"], date!(2026 - 10 - 01), None)]).expect("Modul 2");
        assert_eq!(m2.sect14a_modul1_pauschale_eur_per_year, None);
        assert_eq!(m2.sect14a_modul2_nne_reduktion_ct_per_kwh, Some(dec!(4.5)));
    }

    /// No recorded state, a state covering part of the period, and a change
    /// inside it are each refused rather than billed on a guess.
    #[test]
    fn an_unknown_or_changing_state_is_refused() {
        let code = |slices: &[Sect14aSlice]| select(slices).expect_err("refused").code();
        assert_eq!(code(&[]), "SECT14A_MODUL_UNBEKANNT");
        assert_eq!(
            code(&[slice(&["MODUL_1"], date!(2026 - 11 - 10), None)]),
            "SECT14A_MODUL_UNBEKANNT"
        );
        assert_eq!(
            code(&[
                slice(
                    &["MODUL_1"],
                    date!(2026 - 11 - 01),
                    Some(date!(2026 - 11 - 15))
                ),
                slice(
                    &["MODUL_2"],
                    date!(2026 - 11 - 15),
                    Some(date!(2026 - 12 - 01))
                ),
            ]),
            "SECT14A_MODULWECHSEL_IM_ZEITRAUM"
        );
    }

    /// A recorded module the product prices no reduction for is refused, and
    /// Modul 3 is refused until its band rates and quantities are resolved —
    /// a flat Netzentgelt would price a tariff the customer is not on.
    #[test]
    fn an_unpriced_module_and_modul_3_are_refused() {
        let unpriced = select_sect14a(
            &ControllableLoadProduct::default(),
            &[slice(&["MODUL_1"], date!(2026 - 11 - 01), None)],
            "51238696012",
            date!(2026 - 11 - 01),
            date!(2026 - 11 - 30),
        )
        .expect_err("no price for the module held");
        assert_eq!(unpriced.code(), "SECT14A_MODUL_OHNE_PREIS");
        assert_eq!(
            select(&[slice(&["MODUL_1", "MODUL_3"], date!(2026 - 11 - 01), None)])
                .expect_err("Modul 3")
                .code(),
            "SECT14A_MODUL3_OHNE_BAENDER"
        );
    }

    /// An unoffered pair is passed through as recorded, so the engine's
    /// `MODUL1_AND_MODUL2` refuses it on the billing path.
    #[test]
    fn an_unoffered_pair_reaches_the_engine_guard() {
        use energy_billing::{BillingProvider as _, ControllableLoadProvider, WarningSeverity};
        let both = select(&[slice(&["MODUL_1", "MODUL_2"], date!(2026 - 11 - 01), None)])
            .expect("passed through");
        let provider = ControllableLoadProvider::new(both, energy_billing::GridInput::default());
        let ctx = energy_billing::BillingContext::default();
        let warnings = provider.validate_warnings(&ctx, &energy_billing::Quantities::default());
        assert!(
            warnings
                .iter()
                .any(|w| w.code == "MODUL1_AND_MODUL2" && w.severity == WarningSeverity::Error),
            "{warnings:?}"
        );
    }
}
