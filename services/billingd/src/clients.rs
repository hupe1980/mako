//! HTTP clients for external service calls in `billingd`.

use anyhow::{Context as _, Result};
use mako_service::http::Upstream;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::sync::Arc;

use energy_billing::{DynamicInterval, MeterInput, Product};

/// Address a peer service, sharing the daemon's HTTP client.
///
/// Every catalogue, contract and metering route these clients call is
/// authenticated, so a deployment without a credential gets 401s on the lookups
/// every invoice depends on rather than a diagnosable failure.
fn upstream(name: &'static str, base_url: &str, api_key: Option<String>) -> Upstream {
    Upstream::new(
        name,
        base_url,
        api_key.map(secrecy::SecretString::from),
        mako_service::http::default_client(),
    )
}

// ── ProductdClient ─────────────────────────────────────────────────────────────

pub struct ProductdClient {
    up: Upstream,
}

impl ProductdClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Self {
        Self {
            up: upstream("productd", base_url, api_key),
        }
    }

    /// `POST /api/v1/products/{lf_mp_id}/resolve`
    ///
    /// The product definitions for a list of (code, date) pairs, in one round
    /// trip. A period split by a Tarifwechsel needs one version per leg, each
    /// valid on that leg's own dates; asking per leg is an N+1 on every invoice.
    ///
    /// A code with no version valid on its date comes back as `None` **in
    /// place**, so the caller can name which leg is unpriceable rather than
    /// getting a shorter list than it asked for.
    /// The product definitions for a list of legs, each priced at the quantity
    /// its contract states.
    pub async fn resolve_products(
        &self,
        lf_mp_id: &str,
        anfragen: &[ProductAnfrage],
    ) -> crate::error::BillingResult<Vec<Option<Product>>> {
        if anfragen.is_empty() {
            return Ok(Vec::new());
        }
        let path = format!("/api/v1/products/{lf_mp_id}/resolve");
        let body = serde_json::json!({
            "anfragen": anfragen
                .iter()
                .map(|a| serde_json::json!({
                    "product_code": a.product_code,
                    "as_of": a.as_of.to_string(),
                }))
                .collect::<Vec<_>>(),
        });
        let payload: serde_json::Value = self
            .up
            .json(self.up.post(&path).json(&body))
            .await
            .context("productd POST products/resolve")
            .and_then(|p| p.context("productd knows no products for this Lieferant"))
            .map_err(|e| crate::error::BillingError::upstream("productd", e))?;
        let mut out = Vec::with_capacity(anfragen.len());
        for (entry, anfrage) in payload
            .get("produkte")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .zip(anfragen)
        {
            let product = entry.get("product").filter(|p| !p.is_null());
            out.push(match product {
                Some(p) => Some(extract_tariff_from_product_data(
                    p.get("data"),
                    Some(p),
                    anfrage.jahresverbrauch_kwh,
                )?),
                None => None,
            });
        }
        Ok(out)
    }

    /// `GET /api/v1/nehs-prices/latest?date=…` — most recent nEHS certificate
    /// price (EUR/t CO₂) at or before `date`, with the date it was set. Since
    /// 2026 the nEHS price is auction-formed (§10 Abs. 1 BEHG); billingd
    /// prices the Gas CO₂ component from this series where the point lies in
    /// the period's own year.
    pub async fn get_latest_nehs_price(
        &self,
        date: time::Date,
    ) -> Result<Option<crate::config::NehsPreis>> {
        let request = self
            .up
            .get("/api/v1/nehs-prices/latest")
            .query(&[("date", date.to_string())]);
        let Some(body) = self
            .up
            .json::<serde_json::Value>(request)
            .await
            .context("productd GET nehs-prices latest")?
        else {
            return Ok(None);
        };
        let eur_per_t = body
            .get("eur_per_t")
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_f64().map(|f| f.to_string()))
            })
            .and_then(|s| s.parse::<Decimal>().ok());
        let datum = body
            .get("price_date")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| {
                time::Date::parse(s, &time::format_description::well_known::Iso8601::DATE).ok()
            });
        Ok(eur_per_t
            .zip(datum)
            .map(|(eur_per_t, datum)| crate::config::NehsPreis { datum, eur_per_t }))
    }

    /// Fetch §41a EPEX spot prices for `[period_from, period_to]`, keyed on the
    /// UTC start instant of each 15-minute market time unit (the DST-safe key
    /// used by `energy-billing`). productd returns 15-min points (legacy hourly
    /// data is expanded server-side).
    pub async fn get_epex_prices(
        &self,
        period_from: time::Date,
        period_to: time::Date,
    ) -> Result<HashMap<time::OffsetDateTime, Decimal>> {
        use time::format_description::well_known::Rfc3339;
        let mut map = HashMap::new();
        let mut day = period_from;
        while day <= period_to {
            let path = format!("/api/v1/epex-prices/{day}/quarter-hourly");
            let body: serde_json::Value = match self
                .up
                .json(self.up.get(&path))
                .await
                .context("productd GET epex-prices quarter-hourly")?
            {
                Some(b) => b,
                None => {
                    tracing::warn!(date = %day, "billingd: EPEX prices not found for date");
                    day = day.next_day().unwrap_or(day);
                    continue;
                }
            };
            let entries = body
                .get("prices")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            for entry in &entries {
                let Some(mtu_start) = entry
                    .get("mtu_start")
                    .and_then(|v| v.as_str())
                    .and_then(|s| time::OffsetDateTime::parse(s, &Rfc3339).ok())
                else {
                    continue;
                };
                // A missing or unparsable price is an error, not 0 ct/kWh: a
                // zero silently bills the interval free of charge. The §41a path
                // refuses to bill an interval it has no price for, so surfacing
                // the failure here keeps that guard reachable.
                let price_ct = decimal_from_json(entry.get("price_ct_kwh")).ok_or_else(|| {
                    anyhow::anyhow!(
                        "productd epex: price_ct_kwh missing or not a decimal for MTU {mtu_start}"
                    )
                })?;
                map.insert(mtu_start, price_ct);
            }
            day = day.next_day().unwrap_or(day);
        }
        Ok(map)
    }
}

/// Decode a JSON value as `rust_decimal::Decimal`.
///
/// Accepts both string (`"25.5"`) and JSON number (`25.5`) representations.
/// A nested object such as `{"wert": "25.5"}` is not BO4E and is refused.
fn decimal_from_json(v: Option<&serde_json::Value>) -> Option<Decimal> {
    match v? {
        serde_json::Value::String(s) => s.parse().ok(),
        serde_json::Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// Extract `TariffInput` from a `ProductRow.data` JSONB and the product metadata.
///
/// ## Preistyp — canonical ALLCAPS
///
/// `productd` normalises all `preistyp` values to canonical ALLCAPS on PUT
/// (enforced by `normalize_tarifpreisblatt()`).  Commodity disambiguation uses
/// the product-level `category` field so that a single `GRUNDPREIS` position
/// maps to the correct `TariffInput` field for STROM, GAS, and WAERME.
///
/// | preistyp | category | TariffInput field |
/// |---|---|---|
/// | `GRUNDPREIS` | `GAS` | `gas_grundpreis_ct_per_day` |
/// | `GRUNDPREIS` | `WAERME` | `waerme_grundpreis_eur_per_month` |
/// | `GRUNDPREIS` | any other | `grundpreis_ct_per_day` |
/// | `ARBEITSPREIS_EINTARIF` | `GAS` | `gas_arbeitspreis_ct_per_kwh_hs` |
/// | `ARBEITSPREIS_EINTARIF` | `WAERME` | `waerme_arbeitspreis_ct_per_kwh` |
/// | `ARBEITSPREIS_EINTARIF` | `SOLAR` | `solar_arbeitspreis_ct_per_kwh` |
/// | `ARBEITSPREIS_EINTARIF` | any other | `arbeitspreis_ct_per_kwh` |
/// | `ARBEITSPREIS_HT` / `ARBEITSPREIS_NT` | — | HT/NT fields |
/// | `LEISTUNGSPREIS` | `WAERME` | `waerme_leistungspreis_eur_per_kw_month` |
/// | mako extensions | — | see constants in `productd::handlers` |
///
/// ## Price extraction
///
/// `preisstaffeln[0].preis` is a scalar `Decimal` (string or JSON number) after
/// `productd` normalisation.  The first staffel is the base price.
///
/// Regulatory overrides (`energiesteuer_gas_ct_per_kwh_override`, etc.) may be stored
/// as top-level keys in `data`.
fn extract_tariff_from_product_data(
    data: Option<&serde_json::Value>,
    product: Option<&serde_json::Value>,
    jahresverbrauch_kwh: Option<Decimal>,
) -> crate::error::BillingResult<Product> {
    let category = product
        .and_then(|p| p.get("category"))
        .and_then(|v| v.as_str())
        .unwrap_or("STROM")
        .to_owned();
    let register_count = product.and_then(|p| p.get("register_count")).cloned();
    let dynamic_epex = product
        .and_then(|p| p.get("dyn_source"))
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    let preispositionen = data
        .and_then(|d| d.get("tarifpreise").or_else(|| d.get("preispositionen")))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Regulatory overrides stored as top-level keys in data (optional).
    let get_decimal = |key: &str| -> Option<Decimal> {
        data.and_then(|d| d.get(key))
            .and_then(|v| decimal_from_json(Some(v)))
    };

    let mut grundpreis_ct_per_day: Option<Decimal> = None;
    let mut arbeitspreis_ct_per_kwh: Option<Decimal> = None;
    let mut arbeitspreis_ht_ct_per_kwh: Option<Decimal> = None;
    let mut arbeitspreis_nt_ct_per_kwh: Option<Decimal> = None;
    let mut sect14a_modul1_pauschale_eur_per_year: Option<Decimal> = None;
    let mut sect14a_steuerungsentschaedigung_eur_per_kw_year: Option<Decimal> = None;
    let mut gas_grundpreis_ct_per_day: Option<Decimal> = None;
    let mut gas_arbeitspreis_ct_per_kwh_hs: Option<Decimal> = None;
    let mut waerme_grundpreis_eur_per_month: Option<Decimal> = None;
    let mut waerme_arbeitspreis_ct_per_kwh: Option<Decimal> = None;
    let mut waerme_leistungspreis_eur_per_kw_month: Option<Decimal> = None;
    let mut solar_arbeitspreis_ct_per_kwh: Option<Decimal> = None;
    let mut grundversorgung_arbeitspreis_ct_per_kwh: Option<Decimal> = None;
    let mut gemeinschaft_rabatt_ct_per_kwh: Option<Decimal> = None;
    let mut eeg_verguetungssatz_ct_per_kwh: Option<Decimal> = None;
    let mut eeg_marktpraemie_ct_per_kwh: Option<Decimal> = None;
    let mut eeg_managementpraemie_ct_per_kwh: Option<Decimal> = None;
    let mut marktwert_ct_per_kwh: Option<Decimal> = None;
    let mut vermarktungsgebuehr_ct_per_kwh: Option<Decimal> = None;
    let mut hems_subscription_eur_per_month_from_code: Option<Decimal> = None;
    let mut hems_optimization_event_eur: Option<Decimal> = None;
    let mut hems_readout_event_eur: Option<Decimal> = None;
    let mut emobility_service_fee_eur_from_code: Option<Decimal> = None;
    let mut emobility_kwh_price_ct_from_code: Option<Decimal> = None;
    let mut emobility_session_fee_eur: Option<Decimal> = None;
    let mut emobility_roaming_fee_eur: Option<Decimal> = None;
    let mut service_fee_eur: Option<Decimal> = None;
    let mut service_event_price_eur: Option<Decimal> = None;
    // Priced positions this mapper has no field for. A silently dropped
    // position is money the customer is not charged (or not credited), and it
    // looks exactly like a product that never had one — the same failure shape
    // as `KEIN_ARBEITSPREIS`, which is why that one is an Error-severity engine
    // finding. A catalog may legitimately carry positions billingd does not
    // model, so these are reported rather than refused; a position it *does*
    // model and cannot price is a refusal, below.
    let mut dropped: Vec<String> = Vec::new();

    for pp in &preispositionen {
        // ALLCAPS after productd normalisation. A BO4E-defined type sits in
        // `preistyp`; a mako extension (EEG_MARKTPRAEMIE, HEMS_*, EMOBILITY_*)
        // sits in the `mako:preistyp` ZusatzAttribut, because writing it into
        // BO4E's own enum field made the stored Tarifpreisblatt invalid BO4E.
        let pt = mako_markt::bo4e::position_preistyp(pp);

        // preisstaffeln[0].preis is a scalar Decimal (string or number); a
        // nested {"wert": "..."} object is not BO4E and is never stored.
        //
        // **A retail `Product` is flat-priced by construction** — its fields are
        // scalars (`arbeitspreis_ct_per_kwh`, `grundpreis_ct_per_day`), with no
        // room for a tier boundary. So a position carrying *several*
        // `preisstaffeln` cannot be represented, and taking the first silently
        // billed every kWh at tier 1's price: a 2-tier tariff whose second tier
        // is cheaper over-charged every customer past the boundary, with nothing
        // in the invoice showing it. BO4E's own tier semantics are subtler still
        // — a quantity falling *between* two tiers „rutscht in die obere Zone",
        // which `rubo4e`'s `PreisstaffelSliceExt::select_for` implements and
        // `invoic-checker` uses on the grid side.
        //
        // With a quantity the tier is decided; without one it cannot be, and a
        // tiered position is then one of two things: one billingd bills, which
        // it must refuse, or one it has no field for anyway, which stays a
        // report. The match below is what tells those apart — the position runs
        // through it with no price, and whether an arm reports it as unmapped
        // is the answer. Reading the match rather than keeping a second list of
        // the preistypen it bills is what stops the two drifting apart.
        let staffeln = pp.get("preisstaffeln").and_then(|v| v.as_array());
        let tiers = staffeln.map_or(0, Vec::len);
        let preis = if tiers > 1 {
            // A Leistungspreis is tiered by **kW**, not by kWh, and billingd
            // resolves no demand figure — so it is left unpriced and refused
            // rather than selected with the wrong unit. `productd`'s Angebot,
            // which does carry `leistung_kw`, is where a tiered one is priced.
            (pt != "LEISTUNGSPREIS")
                .then_some(jahresverbrauch_kwh)
                .flatten()
                .and_then(|menge| select_tier(staffeln, menge))
        } else {
            staffeln
                .and_then(|a| a.first())
                .and_then(|s| decimal_from_json(s.get("preis")))
        };
        let unpriced_tier = tiers > 1 && preis.is_none();
        let unmapped_before = dropped.len();

        match (pt, category.as_str()) {
            ("GRUNDPREIS", "GAS") => gas_grundpreis_ct_per_day = preis,
            ("GRUNDPREIS", "WAERME") => waerme_grundpreis_eur_per_month = preis,
            ("GRUNDPREIS", _) => grundpreis_ct_per_day = preis,

            ("ARBEITSPREIS_EINTARIF", "GAS") => gas_arbeitspreis_ct_per_kwh_hs = preis,
            ("ARBEITSPREIS_EINTARIF", "WAERME") => waerme_arbeitspreis_ct_per_kwh = preis,
            ("ARBEITSPREIS_EINTARIF", "SOLAR") => solar_arbeitspreis_ct_per_kwh = preis,
            ("ARBEITSPREIS_EINTARIF", _) => arbeitspreis_ct_per_kwh = preis,

            ("ARBEITSPREIS_HT", _) => arbeitspreis_ht_ct_per_kwh = preis,
            ("ARBEITSPREIS_NT", _) => arbeitspreis_nt_ct_per_kwh = preis,

            ("LEISTUNGSPREIS", "WAERME") => waerme_leistungspreis_eur_per_kw_month = preis,
            // Strom and Gas take their demand charge from the typed `data`
            // keys (`leistungspreis_strom_ct_per_kw_month`,
            // `gas_leistungspreis_ct_per_kw_month`), which state the unit.
            // A `LEISTUNGSPREIS` *position* cannot be mapped there: productd
            // normalises `preis` to a bare scalar, so the BO4E `einheit` is
            // gone by the time it reaches here — and Wärme's field is
            // EUR/kW/month while Strom's is ct/kW/month. Guessing would risk a
            // hundredfold error on a demand charge, so it is reported instead.
            ("LEISTUNGSPREIS", other) => dropped.push(format!("LEISTUNGSPREIS ({other})")),

            ("ZUSATZSTROM_ARBEITSPREIS", "SOLAR") => arbeitspreis_ct_per_kwh = preis,
            ("SOLAR_ARBEITSPREIS", _) => solar_arbeitspreis_ct_per_kwh = preis,
            // The Mieterstromzuschlag (§ 21 Abs. 3 EEG) is the plant operator's
            // claim against the Netzbetreiber, settled by `einsd`. A catalog
            // position claiming to be one on a *retail* product is a modelling
            // error, so it is reported rather than billed to the tenant.
            ("MIETERSTROM_AUFSCHLAG", _) => dropped.push(
                "MIETERSTROM_AUFSCHLAG (§ 21 Abs. 3 EEG is settled by einsd, not billed to the tenant)"
                    .to_owned(),
            ),
            ("GRUNDVERSORGUNG_ARBEITSPREIS", _) => {
                grundversorgung_arbeitspreis_ct_per_kwh = preis
            }
            ("GEMEINSCHAFT_RABATT", _) => gemeinschaft_rabatt_ct_per_kwh = preis,
            ("EEG_VERGUETUNG", _) => eeg_verguetungssatz_ct_per_kwh = preis,
            ("EEG_MARKTPRAEMIE", _) => eeg_marktpraemie_ct_per_kwh = preis,
            ("EEG_MANAGEMENTPRAEMIE", _) => eeg_managementpraemie_ct_per_kwh = preis,
            // § 6 Abs. 1 KWKG: the Zuschlag is the KWK-Anlagenbetreiber's claim
            // „gegenüber dem Netzbetreiber", settled by `einsd`. A Lieferant's
            // product crediting one pays it a second time, so it is reported.
            ("KWKG_ZUSCHLAG", _) => dropped.push(
                "KWKG_ZUSCHLAG (§ 6 Abs. 1 KWKG is the Netzbetreiber's, settled by einsd)"
                    .to_owned(),
            ),
            ("MARKTWERT", _) => marktwert_ct_per_kwh = preis,
            ("VERMARKTUNGSGEBUEHR", _) => vermarktungsgebuehr_ct_per_kwh = preis,
            ("STEUERUNGSRABATT_MODUL1", _) => sect14a_modul1_pauschale_eur_per_year = preis,
            // A Steuerungsentschädigung pays for a dimming that happened; it
            // is not one of the three BK8-22/010-A modules, which are all
            // Netzentgelt reductions.
            ("STEUERUNGSENTSCHAEDIGUNG", _) => {
                sect14a_steuerungsentschaedigung_eur_per_kw_year = preis
            }
            ("HEMS_PLATTFORMGEBUEHR", _) => hems_subscription_eur_per_month_from_code = preis,
            ("HEMS_OPTIMIERUNGSEVENT", _) => hems_optimization_event_eur = preis,
            ("HEMS_AUSLESUNG", _) => hems_readout_event_eur = preis,
            ("EMOBILITY_SERVICEGEBUEHR", _) => emobility_service_fee_eur_from_code = preis,
            ("EMOBILITY_ARBEITSPREIS", _) => emobility_kwh_price_ct_from_code = preis,
            ("EMOBILITY_SESSION", _) => emobility_session_fee_eur = preis,
            ("EMOBILITY_ROAMING", _) => emobility_roaming_fee_eur = preis,
            ("SERVICE_GEBUEHR", _) => service_fee_eur = preis,
            ("SERVICE_EVENT", _) => service_event_price_eur = preis,
            ("", _) => {}
            (other, _) => dropped.push((*other).to_owned()),
        }

        // The arm took the price, and no tier could be selected for it.
        //
        // Not reported through `dropped` like an unmapped preistyp: that
        // channel is for a position billingd has no field for, which a catalog
        // may legitimately carry. This is a position billingd *bills* — an
        // Arbeitspreis, a Grundpreis — that would go missing from the invoice
        // altogether, reconciling to nothing and reading exactly like a product
        // that never had one.
        //
        // Two ways to get here, and the message says which: the contract states
        // no Jahresverbrauch, or it states one that falls below every tier's
        // floor.
        if unpriced_tier && !pt.is_empty() && dropped.len() == unmapped_before {
            let named = product
                .and_then(|p| p.get("product_code"))
                .and_then(|v| v.as_str())
                .unwrap_or("<unnamed>");
            let why = if pt == "LEISTUNGSPREIS" {
                "a Leistungspreis is tiered by kW and billingd resolves no demand figure".to_owned()
            } else {
                jahresverbrauch_kwh.map_or_else(
                    || {
                        "the contract states no jahresverbrauch_kwh, and a Preisstaffel is \
                         selected by one"
                            .to_owned()
                    },
                    |menge| format!("no Preisstaffel covers {menge} kWh/a"),
                )
            };
            return Err(crate::error::BillingError::unprocessable(
                "TARIFSTAFFEL_OHNE_MENGE",
                format!(
                    "product {named} carries {pt} with {tiers} Preisstaffeln and {why}, so \
                     this product cannot be billed"
                ),
            ));
        }
    }

    let stated = |key: &str| product.and_then(|p| p.get(key));
    // productd keeps the settings that are not prices in the product's
    // `abrechnung`, typed and checked when the catalog was written.
    let setting = |key: &str| {
        product
            .and_then(|p| p.get("abrechnung"))
            .and_then(|a| a.get(key))
            .filter(|v| !v.is_null())
    };
    // A tax treatment the catalog states, or nothing — then the category's own
    // rule applies: `SOLAR` refuses (its Stromsteuer turns on the plant), every
    // other supply is taxed at the Regelsatz. A stated value that does not
    // parse refuses the product: billing it at either rate would substitute a
    // treatment for the one the operator declared.
    let tarif = |key: &'static str| -> crate::error::BillingResult<Option<serde_json::Value>> {
        let Some(v) = setting(key) else {
            return Ok(None);
        };
        let parsed = if key == "stromsteuer_tarif" {
            serde_json::from_value::<energy_billing::StromsteuerTarif>(v.clone()).map(drop)
        } else {
            serde_json::from_value::<energy_billing::EnergiesteuerTarif>(v.clone()).map(drop)
        };
        parsed.map_err(|e| {
            crate::error::BillingError::unprocessable(
                "STEUERTARIF_UNLESBAR",
                format!("the catalog's {key} is not one billingd can bill: {e}"),
            )
        })?;
        Ok(Some(v.clone()))
    };
    if category == "SOLAR"
        && (grundversorgung_arbeitspreis_ct_per_kwh.is_some()
            || data.is_some_and(|d| d.get("grundversorgung_arbeitspreis_ct_per_kwh").is_some()))
    {
        return Err(crate::error::BillingError::unprocessable(
            "MIETERSTROM_TARIFF_INCOMPLETE",
            "use abrechnung.solar_supply with the dated base and consumption prices",
        ));
    }
    if category == "SOLAR"
        && grundpreis_ct_per_day.is_some()
        && setting("solar_supply")
            .and_then(|s| s.get("kind"))
            .and_then(|v| v.as_str())
            == Some("residential_mieterstrom")
    {
        return Err(crate::error::BillingError::unprocessable(
            "MIETERSTROM_BASE_PRICE_DUPLICATE",
            "state the residential contract base price once in solar_supply.base_net_eur_per_day",
        ));
    }
    let stromsteuer_tarif = tarif("stromsteuer_tarif")?;
    if category == "SOLAR" && stromsteuer_tarif.is_none() {
        return Err(crate::error::BillingError::unprocessable(
            "SOLAR_STROMSTEUER_UNBESTIMMT",
            "the SOLAR product states no stromsteuer_tarif. § 9 Abs. 1 Nr. 3 StromStG turns \
             on the plant and on who supplies, so the catalog states it: \
             {\"art\":\"KLEINANLAGE\", …} with the plant's facts, or {\"art\":\"REGEL\"}",
        ));
    }
    if category == "SOLAR" && setting("solar_supply").is_none() {
        return Err(crate::error::BillingError::unprocessable(
            "SOLAR_SUPPLY_REQUIRED",
            "set abrechnung.solar_supply on the SOLAR product",
        ));
    }
    let energiesteuer_tarif = tarif("energiesteuer_tarif")?;
    let steuerentlastungen = setting("steuerentlastungen").and_then(|v| {
        serde_json::from_value::<Vec<energy_billing::Steuerentlastung>>(v.clone()).ok()
    });
    let energiequellen = setting("energiequellen")
        .and_then(|v| serde_json::from_value::<energy_billing::EnergieQuellen>(v.clone()).ok());

    // What the catalog's priced positions fill, keyed by the product field.
    let mut priced = present(serde_json::json!({
        "grundpreis_ct_per_day": grundpreis_ct_per_day,
        "arbeitspreis_ct_per_kwh": arbeitspreis_ct_per_kwh,
        "arbeitspreis_ht_ct_per_kwh": arbeitspreis_ht_ct_per_kwh,
        "arbeitspreis_nt_ct_per_kwh": arbeitspreis_nt_ct_per_kwh,
        "sect14a_modul1_pauschale_eur_per_year": sect14a_modul1_pauschale_eur_per_year,
        "sect14a_steuerungsentschaedigung_eur_per_kw_year": sect14a_steuerungsentschaedigung_eur_per_kw_year,
        "gas_grundpreis_ct_per_day": gas_grundpreis_ct_per_day,
        "gas_arbeitspreis_ct_per_kwh_hs": gas_arbeitspreis_ct_per_kwh_hs,
        "waerme_grundpreis_eur_per_month": waerme_grundpreis_eur_per_month,
        "waerme_arbeitspreis_ct_per_kwh": waerme_arbeitspreis_ct_per_kwh,
        "waerme_leistungspreis_eur_per_kw_month": waerme_leistungspreis_eur_per_kw_month,
        "solar_arbeitspreis_ct_per_kwh": solar_arbeitspreis_ct_per_kwh,
        "grundversorgung_arbeitspreis_ct_per_kwh": grundversorgung_arbeitspreis_ct_per_kwh
            .or_else(|| get_decimal("grundversorgung_arbeitspreis_ct_per_kwh")),
        "gemeinschaft_rabatt_ct_per_kwh": gemeinschaft_rabatt_ct_per_kwh,
        "eeg_verguetungssatz_ct_per_kwh": eeg_verguetungssatz_ct_per_kwh,
        "eeg_marktpraemie_ct_per_kwh": eeg_marktpraemie_ct_per_kwh,
        "eeg_managementpraemie_ct_per_kwh": eeg_managementpraemie_ct_per_kwh,
        "marktwert_ct_per_kwh": marktwert_ct_per_kwh,
        "vermarktungsgebuehr_ct_per_kwh": vermarktungsgebuehr_ct_per_kwh,
        "hems_subscription_eur_per_month": get_decimal("hems_subscription_eur_per_month")
            .or(hems_subscription_eur_per_month_from_code),
        "hems_optimization_event_eur": hems_optimization_event_eur,
        "hems_readout_event_eur": hems_readout_event_eur,
        "emobility_service_fee_eur": get_decimal("emobility_service_fee_eur")
            .or(emobility_service_fee_eur_from_code),
        "emobility_kwh_price_ct": get_decimal("emobility_kwh_price_ct")
            .or(emobility_kwh_price_ct_from_code),
        "emobility_session_fee_eur": emobility_session_fee_eur,
        "emobility_roaming_fee_eur": emobility_roaming_fee_eur,
        "service_fee_eur": service_fee_eur,
        "service_event_price_eur": service_event_price_eur,
    }));
    // What the catalog states outright: product metadata and typed `data` keys.
    let mut rest = present(serde_json::json!({
        "solar_supply": setting("solar_supply"),
        "product_code": stated("product_code").and_then(|v| v.as_str()),
        "register_count": register_count,
        "leistungspreis_strom_ct_per_kw_month": get_decimal("leistungspreis_strom_ct_per_kw_month"),
        "sect14a_modul2_nne_reduktion_ct_per_kwh": get_decimal("sect14a_modul2_nne_reduktion_ct_per_kwh"),
        "sect14a_steuerungsentschaedigung_ct_per_kwh": get_decimal("sect14a_steuerungsentschaedigung_ct_per_kwh"),
        "gas_leistungspreis_ct_per_kw_month": get_decimal("gas_leistungspreis_ct_per_kw_month"),
        // Raw, so a clause that does not parse refuses the product instead of
        // leaving it to a static price.
        "gas_indexed_price": setting("gas_indexed_price"),
        "waerme_indexed_price": setting("waerme_indexed_price"),
        "energiesteuer_tarif": energiesteuer_tarif,
        "waerme_leistungspreis_eur_per_kw_year": get_decimal("waerme_leistungspreis_eur_per_kw_year"),
        "waerme_erneuerbar_anteil_pct": get_decimal("waerme_erneuerbar_anteil_pct"),
        "waerme_co2_kosten_ct_per_kwh": get_decimal("waerme_co2_kosten_ct_per_kwh"),
        "waerme_co2_emission_g_per_kwh": get_decimal("waerme_co2_emission_g_per_kwh"),
        "waerme_ets_anteil_pct": get_decimal("waerme_ets_anteil_pct"),
        "wasser_grundpreis_eur_per_month": get_decimal("wasser_grundpreis_eur_per_month"),
        "wasser_mengenpreis_eur_per_m3": get_decimal("wasser_mengenpreis_eur_per_m3"),
        "schmutzwasser_eur_per_m3": get_decimal("schmutzwasser_eur_per_m3"),
        "niederschlagswasser_eur_per_m2_year": get_decimal("niederschlagswasser_eur_per_m2_year"),
        "abwasser_regime": data.and_then(|d| d.get("abwasser_regime")),
        "dynamic_epex": dynamic_epex,
        "dynamic_epex_floor_ct_kwh": get_decimal("dynamic_epex_floor_ct_kwh"),
        "dynamic_epex_cap_ct_kwh": get_decimal("dynamic_epex_cap_ct_kwh"),
        "dynamic_aufschlag_ct_per_kwh": get_decimal("dynamic_aufschlag_ct_per_kwh"),
        "dynamic_price_source": stated("dyn_source").and_then(|v| v.as_str()),
        "auf_abschlag_ct_per_kwh": get_decimal("auf_abschlag_ct_per_kwh"),
        "auf_abschlag_eur_per_month": get_decimal("auf_abschlag_eur_per_month"),
        "msb_gebuehr_ct_per_day": get_decimal("msb_gebuehr_ct_per_day"),
        "block_tiers": setting("block_tiers"),
        "minimum_invoice_eur_brutto": get_decimal("minimum_invoice_eur_brutto"),
        "indexed_price": setting("indexed_price"),
        "seasonal_prices": setting("seasonal_prices"),
        "anlage_kwp": get_decimal("anlage_kwp"),
        "stromsteuer_tarif": stromsteuer_tarif,
        "steuerentlastungen": steuerentlastungen,
        "preisgarantie_bis": setting("preisgarantie_bis").and_then(|v| v.as_str()),
        "energiesteuer_gas_ct_per_kwh_override": get_decimal("energiesteuer_gas_ct_per_kwh_override"),
        "behg_gas_ct_per_kwh_override": get_decimal("behg_gas_ct_per_kwh_override"),
        "mwst_rate_override": get_decimal("mwst_rate_override"),
        "sharing_credit_ct_per_kwh": get_decimal("sharing_credit_ct_per_kwh"),
        "sharing_description": setting("sharing_description").and_then(|v| v.as_str()),
        "energiequellen": energiequellen,
    }));

    // Each category is given its own fields and no other, so its variant can
    // refuse an unknown key — a misspelt one included.
    let mut take = |keys: &[&str]| {
        let mut out = serde_json::Map::new();
        for &k in keys {
            if let Some(v) = priced.remove(k).or_else(|| rest.remove(k)) {
                out.insert(k.to_owned(), v);
            }
        }
        out
    };
    let mut body = match category.as_str() {
        "WAERMEPUMPE" | "WALLBOX" => {
            let strom = take(STROM_FIELDS);
            let mut body = take(SECT14A_FIELDS);
            body.insert("strom".to_owned(), strom.into());
            body
        }
        "SHARING" => {
            let strom = take(STROM_FIELDS);
            let mut body = take(SHARING_FIELDS);
            body.insert("strom".to_owned(), strom.into());
            body
        }
        "GAS" => take(GAS_FIELDS),
        "WAERME" => take(WAERME_FIELDS),
        "WASSER" => take(WASSER_FIELDS),
        "SOLAR" => take(SOLAR_FIELDS),
        "EEG" => take(EEG_FIELDS),
        "EINSPEISUNG" => take(EINSPEISUNG_FIELDS),
        "HEMS" => take(HEMS_FIELDS),
        "EMOBILITY" => take(EMOBILITY_FIELDS),
        "ENERGIEDIENSTLEISTUNG" => take(SERVICE_FIELDS),
        _ => take(STROM_FIELDS),
    };
    body.insert("category".to_owned(), category.clone().into());
    // A priced position this category has no field for bills nothing.
    dropped.extend(priced.keys().map(|k| format!("{k} (no {category} field)")));

    if !dropped.is_empty() {
        tracing::warn!(
            category = %category,
            product_code = product
                .and_then(|p| p.get("product_code"))
                .and_then(|v| v.as_str())
                .unwrap_or("<unnamed>"),
            dropped = %dropped.join(", "),
            "billingd: productd product carries priced positions this mapper has no field for — \
             they are absent from every invoice for this product. Either the preistyp is \
             misspelled in the catalog, or billingd needs a mapping for it."
        );
    }

    serde_json::from_value::<Product>(body.into()).map_err(|e| {
        crate::error::BillingError::upstream(
            "productd",
            format!("product deserialization from productd JSONB: {e}"),
        )
    })
}

/// The non-null members of a JSON object.
fn present(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match v {
        serde_json::Value::Object(m) => m.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => serde_json::Map::new(),
    }
}

// The fields of each `energy_billing::Product` variant that the catalog fills.
// A field outside its category's list never reaches that variant, which
// refuses unknown keys.
const STROM_FIELDS: &[&str] = &[
    "product_code",
    "grundpreis_ct_per_day",
    "arbeitspreis_ct_per_kwh",
    "arbeitspreis_ht_ct_per_kwh",
    "arbeitspreis_nt_ct_per_kwh",
    "register_count",
    "leistungspreis_strom_ct_per_kw_month",
    "block_tiers",
    "indexed_price",
    "seasonal_prices",
    "dynamic_epex",
    "dynamic_epex_floor_ct_kwh",
    "dynamic_epex_cap_ct_kwh",
    "dynamic_aufschlag_ct_per_kwh",
    "dynamic_price_source",
    "auf_abschlag_ct_per_kwh",
    "auf_abschlag_eur_per_month",
    "msb_gebuehr_ct_per_day",
    "stromsteuer_tarif",
    "steuerentlastungen",
    "mwst_rate_override",
    "preisgarantie_bis",
    "minimum_invoice_eur_brutto",
    "anlage_kwp",
    "energiequellen",
];
const SECT14A_FIELDS: &[&str] = &[
    "sect14a_modul2_nne_reduktion_ct_per_kwh",
    "sect14a_steuerungsentschaedigung_ct_per_kwh",
    "sect14a_modul1_pauschale_eur_per_year",
    "sect14a_steuerungsentschaedigung_eur_per_kw_year",
];
const SHARING_FIELDS: &[&str] = &["sharing_credit_ct_per_kwh", "sharing_description"];
const GAS_FIELDS: &[&str] = &[
    "product_code",
    "gas_grundpreis_ct_per_day",
    "gas_arbeitspreis_ct_per_kwh_hs",
    "gas_leistungspreis_ct_per_kw_month",
    "gas_indexed_price",
    "seasonal_prices",
    "energiesteuer_tarif",
    "steuerentlastungen",
    "auf_abschlag_ct_per_kwh",
    "auf_abschlag_eur_per_month",
    "mwst_rate_override",
    "energiesteuer_gas_ct_per_kwh_override",
    "behg_gas_ct_per_kwh_override",
    "preisgarantie_bis",
    "minimum_invoice_eur_brutto",
];
const WAERME_FIELDS: &[&str] = &[
    "product_code",
    "waerme_grundpreis_eur_per_month",
    "waerme_leistungspreis_eur_per_kw_year",
    "waerme_leistungspreis_eur_per_kw_month",
    "waerme_arbeitspreis_ct_per_kwh",
    "waerme_indexed_price",
    "waerme_erneuerbar_anteil_pct",
    "waerme_co2_kosten_ct_per_kwh",
    "waerme_co2_emission_g_per_kwh",
    "waerme_ets_anteil_pct",
    "mwst_rate_override",
    "minimum_invoice_eur_brutto",
];
const WASSER_FIELDS: &[&str] = &[
    "product_code",
    "wasser_grundpreis_eur_per_month",
    "wasser_mengenpreis_eur_per_m3",
    "schmutzwasser_eur_per_m3",
    "niederschlagswasser_eur_per_m2_year",
    "abwasser_regime",
    "mwst_rate_override",
];
const SOLAR_FIELDS: &[&str] = &[
    "product_code",
    "solar_arbeitspreis_ct_per_kwh",
    "arbeitspreis_ct_per_kwh",
    "solar_supply",
    "gemeinschaft_rabatt_ct_per_kwh",
    "stromsteuer_tarif",
    "anlage_kwp",
    "mwst_rate_override",
    "minimum_invoice_eur_brutto",
];
const EEG_FIELDS: &[&str] = &[
    "product_code",
    "eeg_verguetungssatz_ct_per_kwh",
    "eeg_marktpraemie_ct_per_kwh",
    "eeg_managementpraemie_ct_per_kwh",
    "anlage_kwp",
    "mwst_rate_override",
];
const EINSPEISUNG_FIELDS: &[&str] = &[
    "product_code",
    "marktwert_ct_per_kwh",
    "vermarktungsgebuehr_ct_per_kwh",
    "mwst_rate_override",
];
const HEMS_FIELDS: &[&str] = &[
    "product_code",
    "hems_subscription_eur_per_month",
    "hems_optimization_event_eur",
    "hems_readout_event_eur",
    "mwst_rate_override",
];
const EMOBILITY_FIELDS: &[&str] = &[
    "product_code",
    "emobility_service_fee_eur",
    "emobility_kwh_price_ct",
    "emobility_session_fee_eur",
    "emobility_roaming_fee_eur",
    "mwst_rate_override",
];
const SERVICE_FIELDS: &[&str] = &[
    "product_code",
    "service_fee_eur",
    "service_event_price_eur",
    "mwst_rate_override",
];

/// The price of the Preisstaffel that applies at `menge`.
///
/// BO4E's own rule, through `rubo4e`'s `select_for`: the tightest tier whose
/// ceiling is still at or above the quantity, so a quantity in the gap between
/// two tiers „rutscht in die obere Zone". `None` below the lowest stated floor,
/// where the product prices nothing at all, and for a tier list that does not
/// read as BO4E — the catalogue is refused rather than approximated.
fn select_tier(staffeln: Option<&Vec<serde_json::Value>>, menge: Decimal) -> Option<Decimal> {
    use rubo4e::convenience::PreisstaffelSliceExt as _;
    let tiers: Vec<rubo4e::current::Preisstaffel> =
        serde_json::from_value(serde_json::Value::Array(staffeln?.clone())).ok()?;
    tiers.select_for(menge).and_then(|s| s.preis)
}

/// One leg to price: which product, on which day, at which annual consumption.
#[derive(Debug, Clone)]
pub struct ProductAnfrage {
    pub product_code: String,
    /// The day whose catalogue version applies — the leg's first.
    pub as_of: time::Date,
    /// The contract's annual consumption, which selects a Preisstaffel.
    pub jahresverbrauch_kwh: Option<Decimal>,
}

/// One valid-time slice of a MaLo's product assignment, clipped to the period.
///
/// Comes from `vertragd`: which product a customer is on is a contract fact,
/// agreed under § 41 Abs. 5 EnWG, so it lives with the contract. The product's
/// *prices* come from `productd`, resolved by code and date.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProductSlice {
    pub product_code: String,
    pub gueltig_von: time::Date,
    /// Exclusive end; `None` when the slice runs past the requested period.
    #[serde(default)]
    pub gueltig_bis: Option<time::Date>,
    /// The annual consumption in kWh the tariff was agreed against — a
    /// contract fact `vertragd` holds, and what selects a Preisstaffel.
    ///
    /// Not the billed period's consumption: a tier is agreed against the
    /// *expected* year, so a cold quarter does not move a customer into a
    /// cheaper band and a warm one does not move them out of it. `None` where
    /// the contract states none, which only a tiered product needs.
    #[serde(default)]
    pub jahresverbrauch_kwh: Option<Decimal>,
}

impl ProductSlice {
    /// The last day this slice covers. `gueltig_bis` is exclusive.
    #[must_use]
    pub fn last_day(&self, period_to: time::Date) -> time::Date {
        self.gueltig_bis
            .and_then(|to| to.previous_day())
            .map_or(period_to, |d| d.min(period_to))
    }
}

#[derive(Debug, serde::Deserialize)]
struct SliceResponse {
    slice_count: usize,
    fully_covered: bool,
    slices: Vec<ProductSlice>,
}

impl SliceResponse {
    fn into_period(
        self,
        from: time::Date,
        to: time::Date,
    ) -> crate::error::BillingResult<Vec<ProductSlice>> {
        let mut next = Some(from);
        let mut last = None;
        let contiguous = self.slices.iter().all(|slice| {
            let start = slice.gueltig_von.max(from);
            let end = slice.last_day(to);
            let adjacent = next == Some(start) && start <= end;
            next = end.next_day();
            last = Some(end);
            adjacent
        });
        if self.slice_count != self.slices.len()
            || (!self.slices.is_empty() && (!self.fully_covered || !contiguous || last != Some(to)))
        {
            return Err(crate::error::BillingError::unprocessable(
                "INCOMPLETE_PRODUCT_ASSIGNMENT",
                "product assignments must cover each day of the billing period exactly once",
            ));
        }
        Ok(self.slices)
    }
}

/// The `[from, to)` instants of a billing period, as the German calendar means it.
///
/// A billing period is a run of German calendar days, so its bounds are Berlin
/// midnights. UTC midnights sit an hour into the German day: the window would
/// drop the period's first four quarter-hours and pick up four belonging to the
/// next one. Both DST months are covered, because Berlin days tile the timeline
/// whatever their length.
fn lastgang_window(
    period_from: time::Date,
    period_to: time::Date,
) -> (time::OffsetDateTime, time::OffsetDateTime) {
    (
        mako_fristen::berlin_midnight(period_from),
        mako_fristen::berlin_midnight(period_to + time::Duration::days(1)),
    )
}

#[cfg(test)]
mod lastgang_window_tests {
    use super::lastgang_window;
    use time::macros::{date, datetime};

    /// A § 41a period is billed per market time unit on the German calendar day.
    #[test]
    fn the_window_is_bounded_by_berlin_midnights() {
        // January — CET, so German midnight is 23:00 UTC the day before.
        let (from, to) = lastgang_window(date!(2026 - 01 - 01), date!(2026 - 01 - 31));
        assert_eq!(from, datetime!(2025-12-31 23:00 UTC));
        assert_eq!(to, datetime!(2026-01-31 23:00 UTC));

        // July — CEST, so it is 22:00 UTC the day before.
        let (from, to) = lastgang_window(date!(2026 - 07 - 01), date!(2026 - 07 - 31));
        assert_eq!(from, datetime!(2026-06-30 22:00 UTC));
        assert_eq!(to, datetime!(2026-07-31 22:00 UTC));
    }

    /// Consecutive periods tile without gap or overlap, DST months included.
    #[test]
    fn consecutive_periods_tile_across_both_transitions() {
        let (_, march_end) = lastgang_window(date!(2026 - 03 - 01), date!(2026 - 03 - 31));
        let (april_start, _) = lastgang_window(date!(2026 - 04 - 01), date!(2026 - 04 - 30));
        assert_eq!(
            march_end, april_start,
            "no quarter-hour is billed twice or lost"
        );

        let (october_start, october_end) =
            lastgang_window(date!(2026 - 10 - 01), date!(2026 - 10 - 31));
        // October 2026 has the fall-back day, so the month is 25 hours longer
        // than 31 × 24 h.
        assert_eq!((october_end - october_start).whole_hours(), 31 * 24 + 1);
    }
}

#[cfg(test)]
mod slice_tests {
    use super::ProductSlice;
    use time::macros::date;

    fn slice(from: time::Date, to: Option<time::Date>) -> ProductSlice {
        ProductSlice {
            product_code: "P".into(),
            gueltig_von: from,
            gueltig_bis: to,
            jahresverbrauch_kwh: None,
        }
    }

    #[test]
    fn an_exclusive_end_becomes_an_inclusive_last_day() {
        // vertragd reports [01-03, 15-03); the leg it bills ends on the 14th.
        // Reading the exclusive bound as the last day billed the 15th twice —
        // once under each tariff.
        let s = slice(date!(2026 - 03 - 01), Some(date!(2026 - 03 - 15)));
        assert_eq!(s.last_day(date!(2026 - 03 - 31)), date!(2026 - 03 - 14));
    }

    #[test]
    fn an_open_slice_ends_with_the_period() {
        let s = slice(date!(2026 - 03 - 01), None);
        assert_eq!(s.last_day(date!(2026 - 03 - 31)), date!(2026 - 03 - 31));
    }

    #[test]
    fn a_slice_running_past_the_period_is_clipped_to_it() {
        let s = slice(date!(2026 - 03 - 01), Some(date!(2026 - 06 - 01)));
        assert_eq!(s.last_day(date!(2026 - 03 - 31)), date!(2026 - 03 - 31));
    }

    #[test]
    fn a_gap_overlap_or_partial_product_assignment_refuses_the_whole_invoice() {
        let from = date!(2026 - 03 - 01);
        let to = date!(2026 - 03 - 31);
        let cut = date!(2026 - 03 - 15);
        for second in [cut.previous_day().unwrap(), cut.next_day().unwrap()] {
            let roster = super::SliceResponse {
                slice_count: 2,
                fully_covered: true,
                slices: vec![slice(from, Some(cut)), slice(second, None)],
            };
            assert_eq!(
                roster.into_period(from, to).unwrap_err().code(),
                "INCOMPLETE_PRODUCT_ASSIGNMENT"
            );
        }
        let partial = super::SliceResponse {
            slice_count: 1,
            fully_covered: false,
            slices: vec![slice(from, Some(cut))],
        };
        assert!(partial.into_period(from, to).is_err());
        let whole = super::SliceResponse {
            slice_count: 2,
            fully_covered: true,
            slices: vec![slice(from, Some(cut)), slice(cut, None)],
        };
        assert_eq!(whole.into_period(from, to).unwrap().len(), 2);
    }

    #[test]
    fn consecutive_slices_tile_the_period_without_a_gap_or_an_overlap() {
        let period_to = date!(2026 - 03 - 31);
        let a = slice(date!(2026 - 03 - 01), Some(date!(2026 - 03 - 15)));
        let b = slice(date!(2026 - 03 - 15), Some(date!(2026 - 04 - 01)));
        assert_eq!(a.last_day(period_to), date!(2026 - 03 - 14));
        assert_eq!(
            b.gueltig_von,
            a.last_day(period_to).next_day().unwrap(),
            "the second leg starts the day after the first ends"
        );
        assert_eq!(b.last_day(period_to), period_to);
    }
}

// ── EdmdClient ────────────────────────────────────────────────────────────────

/// One slice of a MaLo's recorded § 14a EnWG module state, from `vertragd`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Sect14aSlice {
    /// `MODUL_1`, `MODUL_2`, `MODUL_3` — as recorded, sorted.
    pub module: Vec<String>,
    pub gueltig_von: time::Date,
    /// Exclusive.
    pub gueltig_bis: Option<time::Date>,
}

pub struct EdmdClient {
    up: Upstream,
}

// Edmd emits decimal strings. A JSON number may already have lost precision.
fn sharing_kwh(value: &serde_json::Value) -> Option<Decimal> {
    let raw = value.as_str()?;
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if !digits.starts_with(|c: char| c.is_ascii_digit())
        || digits.ends_with('.')
        || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'.')
    {
        return None;
    }
    Decimal::from_str_exact(raw).ok()
}

/// Reconcile the community and member balances before accepting a credit.
fn sharing_generation(body: &serde_json::Value, allocated: Decimal) -> Option<Decimal> {
    let nonnegative = |key: &str| sharing_kwh(&body[key]).filter(|n| *n >= Decimal::ZERO);
    let production = sharing_kwh(&body["total_production_kwh"])?;
    let pool = nonnegative("total_pool_kwh")?;
    let total = nonnegative("total_allocated_kwh")?;
    let residual = nonnegative("unallocated_kwh")?;
    let demand = nonnegative("consumption_kwh")?;
    let grid = nonnegative("net_grid_draw_kwh")?;
    // Each plant is clamped in each quarter, so signed production may be negative.
    (production <= pool
        && allocated <= total
        && billing::exact::add(total, residual).ok()? == pool
        && billing::exact::add(allocated, grid).ok()? == demand)
        .then_some(production)
}

impl EdmdClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Self {
        Self {
            up: upstream("edmd", base_url, api_key),
        }
    }

    /// `GET /api/v1/billing-period/{malo_id}?from=…&to=…`
    pub async fn get_billing_period(
        &self,
        malo_id: &str,
        period_from: time::Date,
        period_to: time::Date,
    ) -> Result<Option<MeterInput>> {
        // `sparte` selects the day boundary edmd aggregates on; omitting it
        // defaults to Strom's calendar day. Stated rather than defaulted, so the
        // gas twin below cannot be copied without noticing it.
        let path = format!("/api/v1/billing-period/{malo_id}");
        let request = self.up.get(&path).query(&[
            ("from", period_from.to_string()),
            ("to", period_to.to_string()),
            ("sparte", "strom".to_owned()),
        ]);
        let Some(body) = self
            .up
            .json::<serde_json::Value>(request)
            .await
            .context("edmd GET billing-period")?
        else {
            return Ok(None);
        };
        // The billed quantity is the one field the invoice cannot do without:
        // an unreadable one defaulted to zero bills the Grundpreis and states
        // no consumption, which reads exactly like a period the customer did
        // not use. An answer edmd cannot express is an upstream fault, not a
        // zero-consumption month.
        let arbeitsmenge_kwh =
            decimal_from_json(body.get("arbeitsmenge_kwh")).ok_or_else(|| {
                anyhow::anyhow!(
                    "edmd billing-period for MaLo {malo_id} in {period_from}..{period_to} \
                 states no readable arbeitsmenge_kwh"
                )
            })?;
        let meter = MeterInput {
            arbeitsmenge_kwh,
            arbeitsmenge_ht_kwh: decimal_from_json(body.get("arbeitsmenge_ht_kwh")),
            arbeitsmenge_nt_kwh: decimal_from_json(body.get("arbeitsmenge_nt_kwh")),
            spitzenleistung_kw: decimal_from_json(body.get("spitzenleistung_kw")),
            steuerung_stunden: decimal_from_json(body.get("steuerung_stunden")),
            // §40 Abs. 2 Nr. 6 EnWG — start/end register readings for the bill.
            zaehlerstand_von: decimal_from_json(body.get("zaehlerstand_anfang")),
            zaehlerstand_bis: decimal_from_json(body.get("zaehlerstand_ende")),
            // §40a EnWG — how the readings were determined: edmd collapses the
            // contributing reads to a worst-quality flag; anything that is not
            // a real measurement must be labeled as estimated on the bill.
            is_estimated: quality_is_estimated(&body),
            abgegrenzt: ist_abgegrenzt(&body),
            metering_mode: metering_mode_from_messtyp(&body),
            // § 40 Abs. 2 Nr. 6 EnWG — the *Art* of the reading, as far as
            // edmd's data actually determines it.
            ablesungsart: ablesungsart_from(&body),
            // How much of the period the readings actually cover — the fact a
            // sum over what arrived cannot carry. Below 100 the invoice rests
            // in part on a § 40a Abs. 2 EnWG estimate.
            coverage_pct: decimal_from_json(body.get("coverage_pct")),
            ..Default::default()
        };
        Ok(Some(meter))
    }

    /// `GET /api/v1/sharing/participants/{malo_id}/allocation?from=&to=` — the
    /// § 42c EnWG community allocation this MaLo's participant is credited.
    ///
    /// The figure is edmd's sum of the participant's capped quarter-hour
    /// shares over the Berlin days `period_from..=period_to`. `None` when no
    /// community names the MaLo.
    ///
    /// # Errors
    ///
    /// A missing quarter, a transport failure or an invalid allocation response.
    #[must_use = "a refused allocation prevents billing"]
    pub async fn get_sharing_allocation(
        &self,
        malo_id: &str,
        community_id: &str,
        period_from: time::Date,
        period_to: time::Date,
    ) -> Result<
        Option<(energy_billing::EnergyShareMeterInput, serde_json::Value)>,
        crate::error::BillingError,
    > {
        use crate::error::BillingError;
        use mako_service::http::UpstreamError;

        let (from_dt, to_dt) = lastgang_window(period_from, period_to);
        let rfc3339 = time::format_description::well_known::Rfc3339;
        let path = format!("/api/v1/sharing/participants/{malo_id}/allocation");
        let request = self.up.get(&path).query(&[
            ("community_id", community_id.to_owned()),
            ("from", from_dt.format(&rfc3339).context("format from")?),
            ("to", to_dt.format(&rfc3339).context("format to")?),
        ]);
        let body = match self.up.json::<serde_json::Value>(request).await {
            Ok(Some(body)) => body,
            Ok(None) => return Ok(None),
            Err(UpstreamError::Status {
                status: reqwest::StatusCode::UNPROCESSABLE_ENTITY | reqwest::StatusCode::BAD_REQUEST,
                body,
                ..
            }) => {
                let detail: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let refusal = match detail["code"].as_str() {
                    Some("sharing_quarter_unavailable") => Some((
                        "sharing_quarter_unavailable",
                        &["malo_id", "melo_id", "direction", "interval_from"][..],
                    )),
                    Some("sharing_roster_changes") => Some((
                        "sharing_roster_changes",
                        &["community_id", "virtual_malo_id", "valid_from", "valid_to"][..],
                    )),
                    Some("sharing_roster_unavailable") => {
                        Some(("sharing_roster_unavailable", &["community_id"][..]))
                    }
                    Some("sharing_window_unaligned") => {
                        Some(("sharing_window_unaligned", &["from", "until"][..]))
                    }
                    Some("sharing_total_unrepresentable") => Some((
                        "sharing_total_unrepresentable",
                        &["community_id", "malo_id"][..],
                    )),
                    _ => None,
                };
                if let Some((code, keys)) = refusal {
                    let mut fields = serde_json::Map::new();
                    for key in keys {
                        if let Some(value) = detail.get(key) {
                            fields.insert((*key).to_owned(), value.clone());
                        }
                    }
                    return Err(BillingError::unprocessable_with(
                        code,
                        "edmd refused the community allocation.",
                        fields.into(),
                    ));
                }
                return Err(BillingError::unprocessable(
                    "SHARING_ALLOCATION_REFUSED",
                    format!("The community allocation for MaLo {malo_id} was refused."),
                ));
            }
            Err(error) => return Err(BillingError::upstream("edmd", error)),
        };
        let instant = |key: &str| {
            body[key]
                .as_str()
                .and_then(|s| time::OffsetDateTime::parse(s, &rfc3339).ok())
        };
        if body["malo_id"] != malo_id
            || body["community_id"] != community_id
            || instant("from") != Some(from_dt)
            || instant("to") != Some(to_dt)
        {
            return Err(BillingError::unprocessable_with(
                "SHARING_ALLOCATION_MISMATCH",
                "The allocation does not match the contracted plant, supply point and billing window.",
                serde_json::json!({"malo_id":malo_id, "community_id":community_id,
                    "from":from_dt.format(&rfc3339).context("format from")?, "to":to_dt.format(&rfc3339).context("format to")?}),
            ));
        }
        let expected = (to_dt - from_dt).whole_minutes() / 15;
        let received = body
            .get("interval_count")
            .and_then(serde_json::Value::as_i64);
        if received != Some(expected) || expected <= 0 {
            return Err(BillingError::unprocessable_with(
                "SHARING_ALLOCATION_INCOMPLETE",
                "The allocation does not cover the billing period.",
                serde_json::json!({"malo_id": malo_id, "expected_intervals": expected, "received_intervals": received}),
            ));
        }
        let invalid_balance = || {
            BillingError::unprocessable_with(
                "SHARING_BALANCE_INVALID",
                "The sharing totals must reconcile with the participant credit and the community pool.",
                serde_json::json!({"malo_id":malo_id,"community_id":community_id}),
            )
        };
        let allocated_kwh = sharing_kwh(&body["allocated_kwh"]).ok_or_else(invalid_balance)?;
        if allocated_kwh < rust_decimal::Decimal::ZERO {
            return Err(BillingError::unprocessable_with(
                "SHARING_ALLOCATION_NEGATIVE",
                "allocated energy must be nonnegative",
                serde_json::json!({"malo_id":malo_id,"allocated_kwh":allocated_kwh}),
            ));
        }
        let trace = &body["trace"];
        let values = trace["values"].as_array();
        let sum = values.and_then(|rows| {
            rows.iter()
                .try_fold(rust_decimal::Decimal::ZERO, |sum, row| {
                    let quantity = sharing_kwh(row)?;
                    (quantity >= rust_decimal::Decimal::ZERO).then_some(())?;
                    billing::exact::add(sum, quantity).ok()
                })
        });
        let trace_from = trace["from"]
            .as_str()
            .and_then(|s| time::OffsetDateTime::parse(s, &rfc3339).ok());
        if trace_from != Some(from_dt)
            || trace["step_minutes"] != 15
            || trace["unit"] != "KWH"
            || values.map(Vec::len) != usize::try_from(expected).ok()
            || sum != Some(allocated_kwh)
        {
            return Err(BillingError::unprocessable(
                "SHARING_TRACE_INVALID",
                "The quarter-hour quantities must cover the billing window and sum exactly to the allocation.",
            ));
        }
        let production = sharing_generation(&body, allocated_kwh).ok_or_else(invalid_balance)?;
        let trace = serde_json::json!({"from":from_dt.to_offset(time::UtcOffset::UTC).format(&rfc3339).context("format UTC start")?,
            "step_minutes":15,"unit":"KWH","values":trace["values"]});
        Ok(Some((
            energy_billing::EnergyShareMeterInput {
                allocated_kwh,
                total_plant_generation_kwh: Some(production),
                // Capping each quarter at consumption gives no fixed fraction for the period.
                allocation_fraction: None,
                gemeinschaft_id: Some(community_id.to_owned()),
            },
            trace,
        )))
    }

    /// Fetch the MaLo's quarter-hour **Bezug** series for §41a dynamic billing.
    ///
    /// Calls `GET /api/v1/energy/{malo_id}?direction=BEZUG` with **RFC 3339**
    /// bounds (edmd rejects bare dates: an unparsable bound silently widened the
    /// window to epoch..now).
    ///
    /// # Why not `/api/v1/lastgang`
    ///
    /// That endpoint returns one BO4E object **per OBIS register**, and a
    /// billed figure is not a sum over registers: a prosumer's Einspeisung
    /// (`1-0:2.8.x`) is not grid draw, a dual-tariff meter's `1.8.1`/`1.8.2`
    /// decompose the `1.8.0` they would be added to, and `1-0:1.6.0` is a
    /// peak-demand register in **kW**. Which registers a figure is about is
    /// `edmd`'s `domain::register` decision, and `/energy` serves it already
    /// made.
    ///
    /// Returns an empty Vec when the MaLo has no Bezugs-series.
    pub async fn get_lastgang(
        &self,
        malo_id: &str,
        period_from: time::Date,
        period_to: time::Date,
    ) -> Result<Vec<DynamicInterval>> {
        let (from_dt, to_dt) = lastgang_window(period_from, period_to);
        let rfc3339 = time::format_description::well_known::Rfc3339;
        let path = format!("/api/v1/energy/{malo_id}");
        let request = self.up.get(&path).query(&[
            ("from", from_dt.format(&rfc3339).context("format from")?),
            ("to", to_dt.format(&rfc3339).context("format to")?),
            ("direction", "BEZUG".to_owned()),
        ]);
        let Some(body) = self
            .up
            .json::<serde_json::Value>(request)
            .await
            .context("edmd GET energy series")?
        else {
            return Ok(Vec::new());
        };
        let mut intervals: Vec<DynamicInterval> = body["intervals"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|iv| {
                let kwh = decimal_from_json(iv.get("kwh"))?;
                let ts = time::OffsetDateTime::parse(
                    iv.get("start")?.as_str()?,
                    &time::format_description::well_known::Rfc3339,
                )
                .ok()?;
                Some(DynamicInterval {
                    timestamp_utc: ts,
                    kwh,
                })
            })
            .collect();
        // edmd returns the series in order; the price lookup depends on it, and
        // a §41a bill that silently mis-prices because an upstream sort changed
        // is not a failure mode worth keeping.
        intervals.sort_by_key(|i| i.timestamp_utc);
        Ok(intervals)
    }

    /// `GET /api/v1/billing-period/{malo_id}?from=&to=` — Gas billing period.
    ///
    /// Extracts gas-specific fields from the `MeterBillingPeriod` response:
    /// `messung_qm3`, `brennwert_kwh_per_m3`, `zustandszahl`, `spitzenleistung_kw`.
    ///
    /// Returns `None` when the endpoint returns 404 or the response does not contain
    /// a `messung_qm3` field (i.e. the MaLo is not a gas meter).
    ///
    /// The same `/api/v1/billing-period/{malo_id}` endpoint is used for both Strom
    /// (`get_billing_period`) and Gas — the two methods extract different fields from
    /// the same response schema.
    pub async fn get_gas_billing_period(
        &self,
        malo_id: &str,
        period_from: time::Date,
        period_to: time::Date,
    ) -> Result<Option<GasBillingPeriod>> {
        // The Gastag runs 06:00–06:00 (GaBi Gas). Without `sparte=gas` edmd
        // aggregates over the calendar day, so a monthly gas invoice would bill
        // six hours of the previous month and drop six hours of its own.
        let path = format!("/api/v1/billing-period/{malo_id}");
        let request = self.up.get(&path).query(&[
            ("from", period_from.to_string()),
            ("to", period_to.to_string()),
            ("sparte", "gas".to_owned()),
        ]);
        let Some(body) = self
            .up
            .json::<serde_json::Value>(request)
            .await
            .context("edmd GET billing-period (gas)")?
        else {
            return Ok(None);
        };

        // edmd's `MeterBillingPeriod` identifies the commodity via `sparte` and
        // reports gas energy as `arbeitsmenge_kwh` (kWh_Hs) with the applied
        // `brennwert_kwh_per_m3`/`zustandszahl` alongside — it never emits a
        // raw `messung_qm3` volume. The old volume-based detection therefore
        // matched nothing, and gas MaLos silently fell back to defaults.
        let sparte = body.get("sparte").and_then(|v| v.as_str()).unwrap_or("");
        if sparte != "GAS" {
            return Ok(None);
        }

        Ok(Some(GasBillingPeriod {
            kwh_hs: decimal_from_json(body.get("arbeitsmenge_kwh")),
            brennwert_kwh_per_qm3: decimal_from_json(body.get("brennwert_kwh_per_m3")),
            zustandszahl: decimal_from_json(body.get("zustandszahl")),
            spitzenleistung_kw: decimal_from_json(body.get("spitzenleistung_kw")),
            // §40 Abs. 2 Nr. 6 EnWG — register readings (m³ at the gas meter).
            zaehlerstand_von: decimal_from_json(body.get("zaehlerstand_anfang")),
            zaehlerstand_bis: decimal_from_json(body.get("zaehlerstand_ende")),
            is_estimated: quality_is_estimated(&body),
            abgegrenzt: ist_abgegrenzt(&body),
            coverage_pct: decimal_from_json(body.get("coverage_pct")),
        }))
    }

    /// `GET /api/v1/gas-quality/{malo_id}` — MSCONS PID 13007 gas quality data.
    ///
    /// Returns the DSO-published Abrechnungsbrennwert and Zustandszahl for all
    /// billing periods stored for this MaLo.  These values convert gas volume
    /// (m³) to energy (kWh_Hs) per §25 Nr. 4 MessEV / DVGW G 685:
    ///
    /// `kWh_Hs = m³ × brennwert_kwh_per_m3 × zustandszahl`
    ///
    /// Returns `None` on 404 (MaLo has no gas quality data yet).
    /// Returns `Ok(Some(vec![]))` when the response is empty.
    pub async fn get_gas_quality(&self, malo_id: &str) -> Result<Option<Vec<GasQualityRecord>>> {
        let path = format!("/api/v1/gas-quality/{malo_id}");
        let Some(body) = self
            .up
            .json::<serde_json::Value>(self.up.get(&path))
            .await
            .context("edmd GET gas-quality")?
        else {
            return Ok(None);
        };
        let records: Vec<GasQualityRecord> = body
            .get("gas_quality")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        use time::format_description::well_known::Iso8601;
                        let period_from = r
                            .get("period_from")
                            .and_then(|v| v.as_str())
                            .and_then(|s| time::Date::parse(s, &Iso8601::DEFAULT).ok())?;
                        let period_to = r
                            .get("period_to")
                            .and_then(|v| v.as_str())
                            .and_then(|s| time::Date::parse(s, &Iso8601::DEFAULT).ok())?;
                        let brennwert = decimal_from_json(r.get("brennwert_kwh_per_m3"))?;
                        let zustandszahl = decimal_from_json(r.get("zustandszahl"))?;
                        Some(GasQualityRecord {
                            period_from,
                            period_to,
                            brennwert_kwh_per_m3: brennwert,
                            zustandszahl,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(records))
    }
}

/// Gas meter data extracted from `edmd GET /api/v1/billing-period/{malo_id}`.
///
/// Contains the gas-specific fields of a `MeterBillingPeriod`: the volume reading
/// in m³ plus the DSO-supplied conversion factors for m³ → kWh_Hs.
#[derive(Debug, Clone)]
pub struct GasBillingPeriod {
    /// Gas energy in kWh_Hs — edmd's `arbeitsmenge_kwh` for `sparte = GAS`
    /// (the Brennwert conversion is already applied by the DSO's MSCONS data).
    pub kwh_hs: Option<Decimal>,
    /// Abrechnungsbrennwert in kWh/m³ (from edmd, sourced from MSCONS PID 13007).
    pub brennwert_kwh_per_qm3: Option<Decimal>,
    /// Zustandszahl — dimensionless volume conversion factor.
    pub zustandszahl: Option<Decimal>,
    /// Peak demand in kW (Spitzenleistung) for Gas RLM billing.
    pub spitzenleistung_kw: Option<Decimal>,
    /// Register reading at period start, m³ (§40 Abs. 2 Nr. 6 EnWG).
    pub zaehlerstand_von: Option<Decimal>,
    /// Register reading at period end, m³ (§40 Abs. 2 Nr. 6 EnWG).
    pub zaehlerstand_bis: Option<Decimal>,
    /// The period's worst quality flag was an estimate/Ersatzwert (§40a EnWG).
    pub is_estimated: bool,
    /// edmd divided a reading interval at the period's edge (§ 12 Abs. 2 GasGVV).
    pub abgegrenzt: bool,
    /// Share of the period covered by billable readings, 0–100. Below 100 the
    /// invoice rests in part on a § 40a Abs. 2 EnWG Verbrauchsschätzung.
    pub coverage_pct: Option<Decimal>,
}

/// The § 40 Abs. 2 Nr. 6 EnWG Ablesungsart, as far as edmd's data determines it.
///
/// MSCONS quality answers *how good* a value is, edmd's `ablesung_herkunft`
/// *who obtained it*:
///
/// - anything that is not a real measurement is `Rechnerisch`, and so is a
///   Zählerstand computed between two readings;
/// - a measured value on an iMSys or RLM meter is `Fernauslesung` by definition;
/// - a measured **SLP** value the delivery marks as a customer read
///   (`STS+Z33`/`Z83`, served as `KUNDENSELBSTABLESUNG`) is
///   `Kundenselbstablesung`;
/// - a measured SLP value whose delivery states no origin could be a
///   Messstellenbetreiber read or a customer self-read.
///
/// The last stays `Unbekannt` rather than guessing — that is the distinction the
/// statute cares about — and the engine's `ABLESUNGSART_FEHLT` warning reports
/// that the datum is missing upstream.
fn ablesungsart_from(body: &serde_json::Value) -> energy_billing::Ablesungsart {
    use energy_billing::{Ablesungsart, MeteringMode};
    if quality_is_estimated(body) || ist_abgegrenzt(body) {
        return Ablesungsart::Rechnerisch;
    }
    match metering_mode_from_messtyp(body) {
        MeteringMode::Imsys | MeteringMode::Rlm => Ablesungsart::Fernauslesung,
        MeteringMode::Slp => match body.get("ablesung_herkunft").and_then(|v| v.as_str()) {
            Some("KUNDENSELBSTABLESUNG") => Ablesungsart::Kundenselbstablesung,
            _ => Ablesungsart::Unbekannt,
        },
    }
}

/// `true` when the period's collapsed quality flag means the value was not a
/// real measurement (§40a EnWG: estimation must be labeled on the bill).
fn quality_is_estimated(body: &serde_json::Value) -> bool {
    matches!(
        body.get("quality").and_then(|v| v.as_str()),
        Some("ESTIMATED" | "SUBSTITUTED" | "CALCULATED" | "PRELIMINARY")
    )
}

/// Whether edmd divided a reading interval at an edge of the period.
fn ist_abgegrenzt(body: &serde_json::Value) -> bool {
    body.get("abgegrenzt").and_then(serde_json::Value::as_bool) == Some(true)
}

/// Map edmd's `messtyp` (SLP/RLM/IMSYS) onto the engine's `MeteringMode`.
fn metering_mode_from_messtyp(body: &serde_json::Value) -> energy_billing::MeteringMode {
    match body.get("messtyp").and_then(|v| v.as_str()) {
        Some("RLM") => energy_billing::MeteringMode::Rlm,
        Some("IMSYS") => energy_billing::MeteringMode::Imsys,
        _ => energy_billing::MeteringMode::Slp,
    }
}

/// One gas quality record from `edmd GET /api/v1/gas-quality/{malo_id}`.
///
/// Represents one row of MSCONS PID 13007 data (Gasbeschaffenheitsdaten)
/// published by the DSO.  The `brennwert_kwh_per_m3 × zustandszahl` product
/// gives the kWh content per m³ of gas for a specific billing period.
#[derive(Debug, Clone)]
pub struct GasQualityRecord {
    /// Billing period covered by this quality record.
    pub period_from: time::Date,
    /// Billing period end (inclusive).
    pub period_to: time::Date,
    /// Abrechnungsbrennwert in kWh/m³ (MSCONS QTY+Z08).
    pub brennwert_kwh_per_m3: Decimal,
    /// Zustandszahl — dimensionless compressibility/temperature factor (MSCONS QTY+Z10).
    pub zustandszahl: Decimal,
}

/// Minimal HTTP client for querying `vertragd` contract data.
///
/// Used by `billingd` to:
/// - List active MaLo IDs for a Rahmenvertrag (Sammelrechnung)
pub struct VertragdClient {
    /// Every contract route there is authenticated — the responses carry
    /// customer master data and the buyer terms an invoice is addressed to — so
    /// a deployment without a credential gets 401s rather than silently
    /// unaddressed invoices.
    up: Upstream,
}

fn supply_lookup_error(error: mako_service::http::UpstreamError) -> crate::error::BillingError {
    if let mako_service::http::UpstreamError::Status { status, .. } = &error
        && *status == reqwest::StatusCode::CONFLICT
    {
        crate::error::BillingError::conflict(
            "AMBIGUOUS_SUPPLY_PERIOD",
            "more than one supply component covers this issuer and billing period",
        )
    } else {
        crate::error::BillingError::upstream("vertragd", error)
    }
}

impl VertragdClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Self {
        Self {
            up: upstream("vertragd", base_url, api_key),
        }
    }

    /// `GET /api/v1/rahmenvertraege/{id}/malos`
    ///
    /// Returns the list of active MaLo IDs and their active product codes
    /// for a Rahmenvertrag.  Used by the Sammelrechnung endpoint to enumerate
    /// the sites to consolidate.
    pub async fn get_rahmenvertrag_malos(
        &self,
        rahmenvertrag_id: &str,
    ) -> Result<RahmenvertragSites> {
        let path = format!("/api/v1/rahmenvertraege/{rahmenvertrag_id}/malos");
        Ok(self
            .up
            .json(self.up.get(&path))
            .await
            .context("vertragd GET rahmenvertrag malos")?
            .unwrap_or_default())
    }

    /// `GET /api/v1/malo/{malo_id}/produkte?from=…&to=…`
    ///
    /// The product-assignment slices covering a billing period, in order.
    ///
    /// An invoice covers a period and a Tarifwechsel inside it splits that
    /// period, so every billing path asks in this form: more than one slice
    /// means the period contains a price change, and each part is billed under
    /// the product that was in force for it.
    ///
    /// The mapping lives in `vertragd` because agreeing it *is* a contract act
    /// (§ 41 Abs. 5 EnWG); `productd` then prices each code.
    pub async fn get_product_slices(
        &self,
        malo_id: &str,
        lf_mp_id: &str,
        from: time::Date,
        to: time::Date,
    ) -> crate::error::BillingResult<Vec<ProductSlice>> {
        let path = format!("/api/v1/malo/{malo_id}/produkte");
        let request = self.up.get(&path).query(&[
            ("from", from.to_string()),
            ("to", to.to_string()),
            ("lf_mp_id", lf_mp_id.to_owned()),
        ]);
        match self
            .up
            .json::<SliceResponse>(request)
            .await
            .map_err(supply_lookup_error)?
        {
            Some(response) => response.into_period(from, to),
            None => Ok(Vec::new()),
        }
    }

    /// `GET /api/v1/malo/{malo_id}/sect14a?from=…&to=…`
    ///
    /// The § 14a EnWG module state recorded for the MaLo's supply over a
    /// billing period, as ordered slices clipped to it. Empty when none is
    /// recorded.
    pub async fn get_sect14a(
        &self,
        malo_id: &str,
        lf_mp_id: &str,
        from: time::Date,
        to: time::Date,
    ) -> crate::error::BillingResult<Vec<Sect14aSlice>> {
        #[derive(serde::Deserialize)]
        struct Answer {
            slices: Vec<Sect14aSlice>,
        }
        let path = format!("/api/v1/malo/{malo_id}/sect14a");
        let request = self.up.get(&path).query(&[
            ("from", from.to_string()),
            ("to", to.to_string()),
            ("lf_mp_id", lf_mp_id.to_owned()),
        ]);
        Ok(self
            .up
            .json::<Answer>(request)
            .await
            .map_err(supply_lookup_error)?
            .map(|a| a.slices)
            .unwrap_or_default())
    }

    /// `GET /api/v1/vertraege/by-malo/{malo_id}`
    ///
    /// The active Versorgungsvertrag behind a MaLo — the source of the §40
    /// Abs. 1 EnWG contract facts (Vertragsdauer, Kündigungsfrist, next
    /// possible Kündigungstermin) the invoice must state. `Ok(None)` when the
    /// MaLo has no active contract in vertragd.
    pub async fn get_vertrag_by_malo(&self, malo_id: &str) -> Result<Option<VertragByMalo>> {
        let path = format!("/api/v1/vertraege/by-malo/{malo_id}");
        self.up
            .json(self.up.get(&path))
            .await
            .context("vertragd GET vertrag by malo")
    }

    /// Contract and invoice recipient for this issuer and inclusive supply interval.
    pub async fn get_supply_contract(
        &self,
        malo_id: &str,
        lf_mp_id: &str,
        from: time::Date,
        to: time::Date,
        require_reseller_status: bool,
    ) -> crate::error::BillingResult<Option<VertragByMalo>> {
        let path = format!("/api/v1/vertraege/by-malo/{malo_id}");
        match self
            .up
            .json(self.up.get(&path).query(&[
                ("from", from.to_string()),
                ("to", to.to_string()),
                ("lf_mp_id", lf_mp_id.to_owned()),
            ]))
            .await
        {
            Ok(contract) => Ok(contract),
            Err(e) if require_reseller_status || e.is_status() => Err(supply_lookup_error(e)),
            Err(e) => {
                tracing::warn!(%malo_id, error=%e, "supply contract and channel addresses unavailable");
                Ok(None)
            }
        }
    }

    /// `GET /api/v1/ggv/{ggv_id}/betreiber`
    ///
    /// The § 42b GGV operator behind the community id — the BG-7 buyer of the
    /// bundled GGV Sammelrechnung. A Kunde in vertragd (the operator has no
    /// MP-ID and never appears in MaKo), so this is the same buyer master
    /// every other e-invoice path resolves from. `Ok(None)` until a Betreiber
    /// is recorded; the bundle then ships with its buyer findings, exactly as
    /// an unconfigured retail buyer does.
    pub async fn get_ggv_betreiber(&self, ggv_id: &str) -> Result<Option<Rechnungsempfaenger>> {
        #[derive(serde::Deserialize)]
        struct Answer {
            rechnungsempfaenger: Option<Rechnungsempfaenger>,
        }
        let path = format!("/api/v1/ggv/{ggv_id}/betreiber");
        Ok(self
            .up
            .json::<Answer>(self.up.get(&path))
            .await
            .context("vertragd GET ggv betreiber")?
            .and_then(|a| a.rechnungsempfaenger))
    }

    /// `GET /api/v1/aggregatorvertraege?sr_id={sr_id}&on={date}`
    ///
    /// The §41e EnWG Aggregatorvertrag in force for a SteuerbareRessource on
    /// `on_date`. `billingd` keeps no copy of this contract — it is Contract-
    /// context master data owned by `vertragd`.
    ///
    /// The date is the day the dispatch was *executed*, not the day the webhook
    /// is processed, so a replayed or delayed event still bills under the
    /// contract that was in force when the flexibility was delivered.
    /// `Ok(None)` when no contract was in force.
    pub async fn get_aggregatorvertrag(
        &self,
        sr_id: &str,
        on_date: time::Date,
    ) -> Result<Option<Aggregatorvertrag>> {
        let request = self
            .up
            .get("/api/v1/aggregatorvertraege")
            .query(&[("sr_id", sr_id.to_owned()), ("on", on_date.to_string())]);
        self.up
            .json(request)
            .await
            .context("vertragd GET aggregatorvertrag")
    }

    /// `GET /api/v1/vertraege/billing-candidates`
    ///
    /// Current supplies and components that ended in the requested inclusive window.
    pub async fn get_billing_candidates(
        &self,
        from: time::Date,
        through: time::Date,
    ) -> Result<Vec<BillingCandidate>> {
        #[derive(serde::Deserialize)]
        struct Feed {
            ended_from: time::Date,
            ended_through: time::Date,
            count: usize,
            candidates: Vec<BillingCandidate>,
        }
        let feed: Feed = self
            .up
            .json(
                self.up
                    .get("/api/v1/vertraege/billing-candidates")
                    .query(&[("ended_from", from), ("ended_through", through)]),
            )
            .await
            .context("vertragd GET billing-candidates")?
            .context("vertragd candidate feed is missing")?;
        anyhow::ensure!(
            feed.count == feed.candidates.len(),
            "vertragd candidate count disagrees with its rows"
        );
        anyhow::ensure!(
            feed.ended_from == from && feed.ended_through == through,
            "vertragd enumerated a different range"
        );
        for row in &feed.candidates {
            anyhow::ensure!(
                matches!(
                    row.abrechnungszyklus.as_str(),
                    "MONATLICH" | "VIERTELJAEHRLICH" | "HALBJAEHRLICH" | "JAEHRLICH"
                ),
                "vertragd returned an unknown billing cadence"
            );
            anyhow::ensure!(
                row.lieferende.is_none_or(|end| row.lieferbeginn <= end),
                "vertragd returned a reversed supply interval"
            );
            anyhow::ensure!(
                !row.beendet
                    || row
                        .lieferende
                        .is_some_and(|end| (from..=through).contains(&end)),
                "an ended supply falls outside the enumerated window"
            );
        }
        Ok(feed.candidates)
    }
}

/// One entry of `GET /api/v1/vertraege/billing-candidates`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct BillingCandidate {
    pub malo_id: String,
    pub lf_mp_id: String,
    #[serde(default)]
    pub nb_mp_id: Option<String>,
    pub sparte: String,
    /// §40b EnWG cadence: MONATLICH / VIERTELJAEHRLICH / HALBJAEHRLICH / JAEHRLICH.
    pub abrechnungszyklus: String,
    pub vertragsbeginn: time::Date,
    #[serde(default)]
    pub vertragsende: Option<time::Date>,
    pub lieferbeginn: time::Date,
    #[serde(default)]
    pub lieferende: Option<time::Date>,
    /// Supply has ended: the period up to `lieferende` is owed an
    /// Abschlussrechnung (§ 40c Abs. 2 Satz 1 EnWG).
    pub beendet: bool,
}

/// Response of `GET /api/v1/vertraege/by-malo/{malo_id}`.
#[derive(Debug, serde::Deserialize)]
pub struct VertragByMalo {
    pub komponente: Option<BilledComponent>,
    /// The contract row — only the fields billing needs are read.
    pub vertrag: VertragFacts,
    /// The BG-7 buyer behind the MaLo, when vertragd has a Kunde on file.
    ///
    /// `billingd` keeps no customer master. Without this the e-invoice buyer is
    /// synthesised from the MaLo-ID and the document fails XRechnung on its
    /// address terms — see `einvoice::buyer_party`.
    #[serde(default)]
    pub rechnungsempfaenger: Option<Rechnungsempfaenger>,
    /// Next possible Kündigungstermin, computed by vertragd as of today.
    pub naechstmoeglicher_kuendigungstermin: Option<time::Date>,
}

/// Contract component selected for the issuer and billing period.
#[derive(Debug, serde::Deserialize)]
pub struct BilledComponent {
    pub sharing_community_id: Option<rubo4e::identifiers::MeloId>,
}

/// BG-7 BUYER terms owned by `vertragd`, mirrored here for e-invoicing.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Rechnungsempfaenger {
    /// BT-44 buyer name.
    pub name: Option<String>,
    /// BT-50 address line.
    pub line1: Option<String>,
    /// BT-53 post code.
    pub post_code: Option<String>,
    /// BT-52 city.
    pub city: Option<String>,
    /// BT-55 country code.
    pub country: Option<String>,
    /// BT-48 buyer VAT identifier (B2B only).
    pub vat_id: Option<String>,
    /// The customer requests electricity reseller treatment.
    #[serde(default)]
    pub stromwiederverkaeufer: bool,
    #[serde(default)]
    pub electricity_reseller_evidence: Vec<mako_markt::domain::ElectricityResellerEvidence>,
    /// Where an electronic document reaches them. No EN 16931 BT carries it;
    /// it is here because the party an invoice is addressed to is the party it
    /// is sent to, and resolving those separately is how a document ends up
    /// addressed to one person and delivered to another.
    #[serde(default)]
    pub email: Option<String>,
    /// Whether this party is a Unternehmer receiving for his Unternehmen
    /// (§ 14 Abs. 2 Satz 2 Nr. 1 UStG), as `vertragd` classifies the
    /// Rechnungsempfänger itself — not the contract it is billed under.
    /// Absent = not recorded, which the § 27 Abs. 38 UStG paper path refuses.
    #[serde(default)]
    pub unternehmer: Option<bool>,
}

impl Rechnungsempfaenger {
    /// The address half, as the billing engine's own type.
    ///
    /// The engine names the recipient on **both** the BO4E `Rechnung` and the
    /// EN 16931 model from this one field, so the two views of one invoice
    /// cannot name different parties.
    ///
    /// `stromwiederverkaeufer` and `email` stay here: one decides § 13b reverse
    /// charge and the other decides delivery, and neither is part of naming the
    /// party.
    #[must_use]
    pub fn as_context_party(&self) -> energy_billing::Rechnungsempfaenger {
        energy_billing::Rechnungsempfaenger {
            name: self.name.clone(),
            line1: self.line1.clone(),
            post_code: self.post_code.clone(),
            city: self.city.clone(),
            country: self.country.clone(),
            vat_id: self.vat_id.clone(),
            unternehmer: self.unternehmer,
        }
    }
}

/// The contract facts billingd puts on the invoice (§40 Abs. 1 EnWG).
#[derive(Debug, serde::Deserialize)]
pub struct VertragFacts {
    /// vertragd's contract UUID — the invoice's `contract_id` fallback.
    pub id: String,
    /// Human-readable contract number, preferred for `contract_id`.
    pub vertrags_nr: Option<String>,
    /// Which supply regime governs the contract: `GRUNDVERSORGUNG` (§ 36 EnWG),
    /// `ERSATZVERSORGUNG` (§ 38 EnWG) or `SONDERVERTRAG` (§ 41b EnWG).
    ///
    /// A stored fact in `vertragd`, not a guess: the engine's § 38 Abs. 4 EnWG
    /// three-month guard and the GVV disclosure on the document both branch on
    /// it, and `BillingContext::vertragsart` defaults to `Sondervertrag` — so a
    /// field nobody sets makes an Ersatzversorgung indistinguishable from a
    /// freely negotiated contract and the statutory limit unreachable.
    ///
    /// `Option` for the wire only: an older `vertragd` that does not send it
    /// leaves the engine on its own default. See [`Self::regime`].
    #[serde(default)]
    pub vertragsart: Option<String>,
    /// Contract start — enables §41 pro-rata clipping on first invoices.
    pub vertragsbeginn: time::Date,
    /// Contract end when befristet; `None` for unbefristete Verträge.
    pub vertragsende: Option<time::Date>,
    /// Notice period in months.
    pub kuendigungsfrist_monate: i32,
}

impl VertragFacts {
    /// The contract's supply regime as the billing engine models it.
    ///
    /// An unrecognised or absent value falls back to `Sondervertrag` — the
    /// regime with the least statutory privilege, the same choice `vertragd`
    /// makes for an omitted `vertragsart`. Falling back to Grundversorgung or
    /// Ersatzversorgung would claim a regime on the customer's behalf; falling
    /// back the other way only forgoes a disclosure, and the mismatch is
    /// logged where it is read.
    #[must_use]
    pub fn regime(&self) -> energy_billing::Vertragsart {
        match self.vertragsart.as_deref() {
            Some("GRUNDVERSORGUNG") => energy_billing::Vertragsart::Grundversorgung,
            Some("ERSATZVERSORGUNG") => energy_billing::Vertragsart::Ersatzversorgung,
            Some("SONDERVERTRAG") | None => energy_billing::Vertragsart::Sondervertrag,
            Some(other) => {
                tracing::warn!(
                    vertragsart = other,
                    "billingd: vertragd sent an unknown Vertragsart — billing as SONDERVERTRAG,                      so no § 36 / § 38 EnWG regime is claimed on the customer's behalf"
                );
                energy_billing::Vertragsart::Sondervertrag
            }
        }
    }
}

/// The sites under a Rahmenvertrag plus the holder the bundled invoice addresses.
///
/// A Sammelrechnung bills the **framework-contract holder**, not any one site's
/// supply customer, so the BG-7 buyer cannot be derived from the MaLo list and
/// travels with it.
#[derive(Debug, Default, serde::Deserialize)]
pub struct RahmenvertragSites {
    #[serde(default)]
    pub malos: Vec<RahmenvertragMaloEntry>,
    #[serde(default)]
    pub rechnungsempfaenger: Option<Rechnungsempfaenger>,
}

/// One active supply site within a Rahmenvertrag.
#[derive(Debug, serde::Deserialize)]
pub struct RahmenvertragMaloEntry {
    pub malo_id: String,
    pub product_code: Option<String>,
}

/// A §41e EnWG Aggregatorvertrag as returned by `vertragd`.
///
/// Mirrors `vertragd::pg::AggregatorvertragRow`; only the fields `billingd`
/// needs to settle a dispatch are modelled.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Aggregatorvertrag {
    pub sr_id: String,
    pub vpp_id: String,
    pub malo_id: String,
    /// Aggregator market-partner ID — the invoicing party.
    pub aggregator_mp_id: String,
    pub capacity_price_eur_per_kwh: rust_decimal::Decimal,
}

// ── OutputdClient ─────────────────────────────────────────────────────────────

/// What `outputd` answered: the ZUGFeRD PDF and the template that rendered it.
pub struct RenderedDocument {
    pub pdf: Vec<u8>,
    /// `X-Mako-Template-Hash` — pin this next to the record so the document is
    /// reproducible for as long as it must be kept (§ 147 AO / GoBD).
    pub template_hash: String,
}

/// Why a render did not come back — split so the HTTP layer can answer with a
/// status that names the right party. outputd's deterministic refusals (no
/// template rolled out, a payload it cannot carry) are the *request's* fault
/// and re-occur on every retry: reporting them as a gateway error points the
/// operator at infrastructure and invites retries that cannot succeed.
#[derive(Debug, thiserror::Error)]
pub enum OutputdError {
    /// outputd answered 4xx: the request (or the record behind it) is at
    /// fault, and the message says what to fix. Relay as `422`.
    #[error("outputd refused the render ({status}): {message}")]
    Refused {
        status: reqwest::StatusCode,
        message: String,
    },
    /// Transport failure or an outputd 5xx — the renderer, not the request.
    /// Report as `502`.
    #[error(transparent)]
    Unavailable(#[from] anyhow::Error),
}

/// What [`OutputdClient::render_invoice`] sends.
#[derive(Clone, Copy)]
pub struct RenderInvoiceRequest<'a> {
    pub model: &'a en16931::Invoice,
    /// The CII payload embedded beside the page.
    pub xml: &'a str,
    pub specification_id: &'a str,
    /// A pinned template, or `None` for the tenant's current one.
    pub template_hash: Option<&'a str>,
    pub date: time::Date,
    pub ident: &'a str,
    /// The public Nachrechnen link the page prints with its QR code.
    pub nachrechnen_url: Option<&'a str>,
}

/// Client for `outputd`, the customer-document renderer.
///
/// billingd owns what an invoice *says* (the stored EN 16931 model and the CII
/// rendered from it); outputd owns what it *looks like* (the operator's Typst
/// template, the PDF/A-3 carrier, the publish gate) — and, because it is the
/// side the gate runs on, the projection of the model onto what a template may
/// print. This client carries the model and the payload across that boundary
/// and brings back the PDF plus the template hash to pin.
pub struct OutputdClient {
    up: Upstream,
}

impl OutputdClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Self {
        // The shared 30 s request timeout stays above outputd's 20 s render
        // budget (which already includes queueing for a render slot), so a slow
        // render surfaces as outputd's own diagnostic rather than a transport
        // error here.
        Self {
            up: upstream("outputd", base_url, api_key),
        }
    }

    /// `POST /api/v1/render/INVOICE`.
    ///
    /// `template_hash = None` renders with the tenant's current template —
    /// outputd resolves it and names it in the response, which is what the
    /// caller then pins. `Some(hash)` reproduces a pinned document.
    ///
    /// Errors carry outputd's own message (a `Refused` names the missing
    /// template or the payload defect), prefixed so a log line says which hop
    /// failed.
    pub async fn render_invoice(
        &self,
        req: &RenderInvoiceRequest<'_>,
    ) -> Result<RenderedDocument, OutputdError> {
        let RenderInvoiceRequest {
            model,
            xml,
            specification_id,
            template_hash,
            date,
            ident,
            nachrechnen_url,
        } = *req;
        // The **semantic model**, not a projected view. outputd owns the
        // projection onto what a template may print, and it owns it once: the
        // publish gate proves every operator template against that projection,
        // so a second copy on this side is a contract the gate cannot see.
        let body = serde_json::json!({
            "model": model,
            "template_hash": template_hash,
            "attachment": { "xml": xml, "specification_id": specification_id },
            "date": date.to_string(),
            "ident": ident,
            "nachrechnen_url": nachrechnen_url,
        });
        // Not `Upstream::send`: it maps a 404 to absence, and here a 404 *is*
        // the answer — outputd saying the pinned template does not exist, which
        // is a refusal the caller must see with its message.
        let resp = self
            .up
            .post("/api/v1/render/INVOICE")
            .json(&body)
            .send()
            .await
            .context("outputd POST render")?;
        let status = resp.status();
        if status.is_client_error() {
            let message = resp.text().await.unwrap_or_default();
            return Err(OutputdError::Refused { status, message });
        }
        if !status.is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!("outputd render failed ({status}): {msg}").into());
        }
        let template_hash = resp
            .headers()
            .get("X-Mako-Template-Hash")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
            .context("outputd response is missing X-Mako-Template-Hash")?;
        let pdf = resp.bytes().await.context("outputd render body")?.to_vec();
        Ok(RenderedDocument { pdf, template_hash })
    }

    /// `POST /api/v1/render/{kind}` for a kind rendered from its own view — a
    /// Gebührenbescheid. Same refusal and template-hash contract as
    /// [`Self::render_invoice`].
    ///
    /// # Errors
    ///
    /// Transport failures and outputd's own refusals.
    pub async fn render_view(
        &self,
        kind: &str,
        view: &serde_json::Value,
        template_hash: Option<&str>,
        date: time::Date,
        ident: &str,
    ) -> Result<RenderedDocument, OutputdError> {
        let body = serde_json::json!({
            "view": view,
            "template_hash": template_hash,
            "date": date.to_string(),
            "ident": ident,
        });
        let resp = self
            .up
            .post(&format!("/api/v1/render/{kind}"))
            .json(&body)
            .send()
            .await
            .context("outputd POST render")?;
        let status = resp.status();
        if status.is_client_error() {
            let message = resp.text().await.unwrap_or_default();
            return Err(OutputdError::Refused { status, message });
        }
        if !status.is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!("outputd render failed ({status}): {msg}").into());
        }
        let template_hash = resp
            .headers()
            .get("X-Mako-Template-Hash")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
            .context("outputd response is missing X-Mako-Template-Hash")?;
        let pdf = resp.bytes().await.context("outputd render body")?.to_vec();
        Ok(RenderedDocument { pdf, template_hash })
    }

    /// `POST /api/v1/documents/issue/INVOICE` — render, **record** and queue for
    /// delivery.
    ///
    /// The difference from [`Self::render_invoice`] is not the bytes but that
    /// they are kept and sent — which is what makes "reproduce exactly what was
    /// issued" (§ 14b Abs. 1 UStG, § 147 Abs. 3 AO) and "did the customer receive it"
    /// answerable. Idempotent on the Rechnungsnummer.
    ///
    /// # Errors
    ///
    /// Propagates transport failures and outputd's own refusals.
    pub async fn issue_invoice(&self, req: &IssueInvoiceRequest<'_>) -> Result<IssuedDocument> {
        let body = serde_json::json!({
            "model":       req.model,
            "attachment":  { "xml": req.xml, "specification_id": req.specification_id },
            "template_hash": req.template_hash,
            "date":        req.date.to_string(),
            "ident":       req.ident,
            "subject_ref": req.rechnungsnummer,
            "malo_id":     req.malo_id,
            "kunden_nr":   req.kunden_nr,
            "recipient":   req.recipient,
            "channels":    req.channels,
            "nachrechnen_url": req.nachrechnen_url,
        });
        self.up
            .json(self.up.post("/api/v1/documents/issue/INVOICE").json(&body))
            .await
            .context("outputd POST document INVOICE")?
            .context("outputd answered 404 for the document endpoint — is it on this version?")
    }
}

impl OutputdClient {
    /// `POST /api/v1/documents/issue/{kind}` for a kind rendered from its own
    /// view — a Gebührenbescheid. The same record-and-queue endpoint, channels
    /// and idempotency on `subject_ref` as [`Self::issue_invoice`].
    ///
    /// # Errors
    ///
    /// Propagates transport failures and outputd's own refusals.
    pub async fn issue_view(&self, req: &IssueViewRequest<'_>) -> Result<IssuedDocument> {
        let body = serde_json::json!({
            "view":          req.view,
            "template_hash": req.template_hash,
            "date":          req.date.to_string(),
            "ident":         req.ident,
            "subject_ref":   req.subject_ref,
            "malo_id":       req.malo_id,
            "kunden_nr":     null,
            "recipient":     req.recipient,
            "channels":      req.channels,
        });
        let path = format!("/api/v1/documents/issue/{}", req.kind);
        self.up
            .json(self.up.post(&path).json(&body))
            .await
            .with_context(|| format!("outputd POST document {}", req.kind))?
            .context("outputd answered 404 for the document endpoint — is it on this version?")
    }
}

/// A document rendered from its own view, to issue and deliver.
#[derive(Debug)]
pub struct IssueViewRequest<'a> {
    /// The outputd kind — `GEBUEHRENBESCHEID`.
    pub kind: &'a str,
    pub view: &'a serde_json::Value,
    pub template_hash: Option<&'a str>,
    pub date: time::Date,
    pub ident: String,
    /// outputd's idempotency key — the Bescheid number.
    pub subject_ref: &'a str,
    pub malo_id: &'a str,
    pub recipient: serde_json::Value,
    pub channels: Vec<String>,
}

/// An invoice to issue and deliver.
#[derive(Debug)]
pub struct IssueInvoiceRequest<'a> {
    pub model: &'a en16931::Invoice,
    pub xml: String,
    pub specification_id: &'a str,
    /// The template the record already pins, so a re-issue reproduces it.
    pub template_hash: Option<&'a str>,
    pub date: time::Date,
    pub ident: String,
    /// The § 14 Abs. 4 Nr. 4 UStG Rechnungsnummer — outputd's idempotency key.
    pub rechnungsnummer: &'a str,
    pub malo_id: &'a str,
    pub kunden_nr: Option<&'a str>,
    pub recipient: serde_json::Value,
    pub channels: Vec<String>,
    /// The public Nachrechnen link the letter prints with its QR code
    /// ([`crate::nachrechnen::public_link`]).
    pub nachrechnen_url: Option<String>,
}

/// What outputd recorded for an issued document.
#[derive(Debug, serde::Deserialize)]
pub struct IssuedDocument {
    pub document_id: uuid::Uuid,
    pub template_hash: String,
}

impl serde::Serialize for IssuedDocument {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct as _;
        let mut st = s.serialize_struct("IssuedDocument", 2)?;
        st.serialize_field("document_id", &self.document_id)?;
        st.serialize_field("template_hash", &self.template_hash)?;
        st.end()
    }
}

// ── BillingDeps ───────────────────────────────────────────────────────────────

/// Everything a calculation needs from outside this process.
///
/// One `Extension` instead of six. Taking `cfg`, `productd`, `edmd`, `marktd`,
/// `vertragd` and `outputd` as separate extractors pushes nearly every function
/// in the service past clippy's argument limit, and the `allow` for that is a
/// workaround for a lint that is right.
pub struct BillingDeps {
    pub cfg: Arc<crate::config::BillingdConfig>,
    pub productd: Arc<ProductdClient>,
    pub edmd: Arc<EdmdClient>,
    pub marktd: Arc<mako_markt::marktd_client::MarktdClient>,
    pub vertragd: Arc<VertragdClient>,
    pub outputd: Arc<OutputdClient>,
    /// The Massenkontokorrent. `None` when no `accountingd_url` is configured —
    /// a deployment that runs its own receivables elsewhere. The §40b sweep
    /// then cannot settle advances and says so instead of guessing zero.
    pub accountingd: Option<Arc<AccountingdClient>>,
}

impl BillingDeps {
    /// The operator's tenant — the resource identity every Cedar check and
    /// every query scopes on.
    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.cfg.tenant
    }
}

// ── AccountingdClient ─────────────────────────────────────────────────────────

/// Client for `accountingd`, the Massenkontokorrent.
///
/// One read, and it does not invert the service graph: `accountingd` is
/// downstream of `billingd` for *events*, and billingd never asks it to compute
/// anything. What it asks for is the advance-payment register — which Abschläge
/// this Marktlokation paid and at which VAT rate, which only the ledger knows
/// and which § 40 Abs. 1 EnWG / § 14 Abs. 5 Satz 2 UStG make part of a lawful
/// settling invoice. The same read SAP IS-U billing makes against FI-CA.
pub struct AccountingdClient {
    up: Upstream,
}

impl AccountingdClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Self {
        Self {
            up: upstream("accountingd", base_url, api_key),
        }
    }

    /// Advances booked to the invoice issuer’s account for the supplied period.
    ///
    /// The advances a settling invoice for `[from, to]` may deduct: received
    /// (§ 14 Abs. 5 Satz 2 UStG „vereinnahmte Teilentgelte"), not already
    /// absorbed by an earlier settlement, oldest first, each with its rate.
    ///
    /// # Errors
    ///
    /// Propagates transport and deserialisation failures. A `404` — the MaLo
    /// has no Kundenkonto — is `Ok(None)`, which is a different fact from
    /// accountingd being unreachable.
    pub async fn get_abschlaege(
        &self,
        malo_id: &str,
        lf_mp_id: &str,
        from: time::Date,
        to: time::Date,
    ) -> Result<Option<Vec<energy_billing::AbschlagDeduction>>> {
        let path = format!("/api/v1/accounts/{malo_id}/abschlaege");
        let request = self.up.get(&path).query(&[
            ("lf_mp_id", lf_mp_id.to_owned()),
            ("from", from.to_string()),
            ("to", to.to_string()),
        ]);
        self.up
            .json(request)
            .await
            .context("accountingd GET abschlaege")
    }
}

#[cfg(test)]
mod vertragsart_tests {
    use super::{VertragByMalo, extract_tariff_from_product_data};
    use energy_billing::{Product, Vertragsart};
    use rust_decimal::dec;

    /// The by-malo answer `vertragd` actually serves, trimmed to what this
    /// client reads. `versorgungsvertraege.vertragsart` is `NOT NULL` under a
    /// CHECK over exactly these three values, and the handler serialises the
    /// whole row — so the field is on the wire and was simply never read.
    fn answer(vertragsart: serde_json::Value) -> VertragByMalo {
        serde_json::from_value(serde_json::json!({
            "vertrag": {
                "id": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
                "vertrags_nr": "VV-2026-00000001",
                "vertragsart": vertragsart,
                "vertragsbeginn": "2026-01-01",
                "vertragsende": null,
                "kuendigungsfrist_monate": 1,
            },
            "naechstmoeglicher_kuendigungstermin": null,
        }))
        .expect("the by-malo answer must deserialise")
    }

    #[test]
    fn the_supply_regime_comes_off_the_wire() {
        for (wire, expected) in [
            ("GRUNDVERSORGUNG", Vertragsart::Grundversorgung),
            ("ERSATZVERSORGUNG", Vertragsart::Ersatzversorgung),
            ("SONDERVERTRAG", Vertragsart::Sondervertrag),
        ] {
            assert_eq!(
                answer(serde_json::json!(wire)).vertrag.regime(),
                expected,
                "{wire} must reach the engine as itself"
            );
        }
    }

    /// The Unternehmer status belongs to the party the invoice names: a B2B
    /// Rechnungsempfänger on a contract recorded as `B2C` is classified as an
    /// Unternehmer, and a block that does not carry the status leaves it
    /// unrecorded rather than read off the contract.
    #[test]
    fn the_recipient_is_classified_from_its_own_block() {
        let on_b2c_contract = |rechnungsempfaenger: serde_json::Value| -> VertragByMalo {
            serde_json::from_value(serde_json::json!({
                "vertrag": {
                    "id": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
                    "kundentyp": "B2C",
                    "vertragsbeginn": "2026-01-01",
                    "vertragsende": null,
                    "kuendigungsfrist_monate": 1,
                },
                "rechnungsempfaenger": rechnungsempfaenger,
                "naechstmoeglicher_kuendigungstermin": null,
            }))
            .expect("the by-malo answer must deserialise")
        };
        let party = |v: VertragByMalo| {
            v.rechnungsempfaenger
                .expect("the block is on the wire")
                .as_context_party()
        };
        assert_eq!(
            party(on_b2c_contract(serde_json::json!({
                "name": "Muster GmbH", "unternehmer": true
            })))
            .unternehmer,
            Some(true),
        );
        assert_eq!(
            party(on_b2c_contract(
                serde_json::json!({ "name": "Muster GmbH" })
            ))
            .unternehmer,
            None,
        );
    }

    // ── Tiered Preisstaffeln ──────────────────────────────────────────────

    fn map(tarifpreise: serde_json::Value, category: &str) -> crate::error::BillingResult<Product> {
        map_at(tarifpreise, category, None)
    }

    fn map_at(
        tarifpreise: serde_json::Value,
        category: &str,
        jahresverbrauch_kwh: Option<rust_decimal::Decimal>,
    ) -> crate::error::BillingResult<Product> {
        let data = serde_json::json!({ "tarifpreise": tarifpreise });
        let mut product = serde_json::json!({ "product_code": "P-TIER", "category": category });
        // A SOLAR product states its Stromsteuer; these tests are about prices.
        if category == "SOLAR" {
            product["abrechnung"] = serde_json::json!({ "solar_supply":{"kind":"other"}, "stromsteuer_tarif": { "art": "REGEL" } });
        }
        extract_tariff_from_product_data(Some(&data), Some(&product), jahresverbrauch_kwh)
    }

    fn tiered() -> serde_json::Value {
        serde_json::json!([{
            "preistyp": "ARBEITSPREIS_EINTARIF",
            "preisstaffeln": [
                { "staffelgrenzeVon": "0",    "staffelgrenzeBis": "5000", "preis": "25.00" },
                { "staffelgrenzeVon": "5001", "staffelgrenzeBis": "50000", "preis": "22.00" }
            ]
        }])
    }

    /// § 6 Abs. 1 KWKG gives the KWK-Anlagenbetreiber the Zuschlag „gegenüber
    /// dem Netzbetreiber", which einsd settles; a Lieferant's EEG product that
    /// carries one in its catalog does not credit it a second time.
    #[test]
    fn a_kwkg_zuschlag_position_is_not_credited_by_the_lieferant() {
        let product = map(
            serde_json::json!([
                { "preistyp": "EEG_VERGUETUNG", "preisstaffeln": [{ "preis": "8.11" }] },
                { "preistyp": "KWKG_ZUSCHLAG", "preisstaffeln": [{ "preis": "8.00" }] }
            ]),
            "EEG",
        )
        .expect("the Vergütung maps");
        let json = serde_json::to_string(&product).expect("serialize");
        assert!(!json.contains("kwkg"), "{json}");
        assert!(json.contains("eeg_verguetungssatz_ct_per_kwh"), "{json}");
    }

    /// The contract's annual consumption picks the tier.
    fn position(preistyp: &str, preis: &str) -> serde_json::Value {
        serde_json::json!({ "preistyp": preistyp, "preisstaffeln": [{ "preis": preis }] })
    }

    /// A § 14a product reads its supply's prices under `strom`, so the variant
    /// refuses a key it does not define instead of dropping it.
    #[test]
    fn a_controllable_load_carries_its_supply_under_strom() {
        for category in ["WAERMEPUMPE", "WALLBOX"] {
            let p = map(
                serde_json::json!([
                    position("ARBEITSPREIS_EINTARIF", "21.5"),
                    position("STEUERUNGSRABATT_MODUL1", "110"),
                ]),
                category,
            )
            .unwrap_or_else(|e| panic!("{category} maps: {e}"));
            let (Product::Waermepumpe(c) | Product::Wallbox(c)) = p else {
                panic!("{category} maps to a controllable load");
            };
            assert_eq!(c.base.arbeitspreis_ct_per_kwh, Some(dec!(21.5)));
            assert_eq!(c.sect14a_modul1_pauschale_eur_per_year, Some(dec!(110)));
        }
    }

    #[test]
    fn residential_catalogue_preserves_both_supply_prices_and_the_reference() {
        let data = serde_json::json!({"tarifpreise": [
            {"zusatzAttribute":[{"name":"mako:preistyp","wert":"SOLAR_ARBEITSPREIS"}],"preisstaffeln":[{"preis":"25"}]},
            {"zusatzAttribute":[{"name":"mako:preistyp","wert":"ZUSATZSTROM_ARBEITSPREIS"}],"preisstaffeln":[{"preis":"40"}]}
        ]});
        let product = serde_json::json!({"product_code":"SOLAR-R","category":"SOLAR","abrechnung":{
            "stromsteuer_tarif":{"art":"REGEL"},
            "solar_supply":{"kind":"residential_mieterstrom","reference":"GV-1",
                "valid_from":"2026-01-01","valid_to":"2026-12-31","base_net_eur_per_day":"0.2",
                "reference_base_gross_eur_per_day":"0.5","reference_energy_gross_ct_per_kwh":"36"}
        }});
        let Product::Solar(solar) =
            extract_tariff_from_product_data(Some(&data), Some(&product), None).unwrap()
        else {
            panic!("expected solar product")
        };
        assert_eq!(solar.solar_arbeitspreis_ct_per_kwh, Some(dec!(25)));
        assert_eq!(solar.arbeitspreis_ct_per_kwh, Some(dec!(40)));
        let energy_billing::SolarSupply::ResidentialMieterstrom(snapshot) = solar.solar_supply
        else {
            panic!("expected residential snapshot")
        };
        assert_eq!(snapshot.reference, "GV-1");
        let mut duplicate = data;
        duplicate["tarifpreise"]
            .as_array_mut()
            .unwrap()
            .push(position("GRUNDPREIS", "50"));
        assert_eq!(
            extract_tariff_from_product_data(Some(&duplicate), Some(&product), None)
                .unwrap_err()
                .code(),
            "MIETERSTROM_BASE_PRICE_DUPLICATE"
        );
    }

    fn clause() -> serde_json::Value {
        serde_json::json!({
            "base_price_ct_per_kwh": "8", "base_date": "2026-01-01",
            "fixed_share": "0.2", "price_decimals": 2, "index_lag_months": 3,
            "adjustment_dates": [{"month": 1, "day": 1}],
            "indices": [
                {"name": "Erdgas", "element": "cost", "fuel_cost": true,
                 "weight": "0.5", "base_value": "100"},
                {"name": "Wärmepreisindex", "element": "market", "fuel_cost": false,
                 "weight": "0.3", "base_value": "80"},
            ],
        })
    }

    /// The catalog's price clause reaches the product it prices, and one that
    /// does not parse refuses the product instead of leaving a static price.
    #[test]
    fn a_price_clause_reaches_its_product_or_refuses_it() {
        let data = serde_json::json!({ "tarifpreise": [position("ARBEITSPREIS_EINTARIF", "9")] });
        for (category, key) in [
            ("STROM", "indexed_price"),
            ("GAS", "gas_indexed_price"),
            ("WAERME", "waerme_indexed_price"),
        ] {
            let mut product = serde_json::json!({
                "product_code": "P-KLAUSEL", "category": category,
                "abrechnung": { key: clause() },
            });
            let mapped = extract_tariff_from_product_data(Some(&data), Some(&product), None)
                .unwrap_or_else(|e| panic!("{category} maps: {e}"));
            let json = serde_json::to_value(&mapped).unwrap();
            assert_eq!(json[key]["indices"][0]["name"], "Erdgas", "{category}");

            product["abrechnung"][key]["fixed_shar"] = "0.2".into();
            assert!(
                extract_tariff_from_product_data(Some(&data), Some(&product), None).is_err(),
                "{category}: an unreadable clause must not bill the static price"
            );
        }
    }

    /// Water prices are `data` keys of the catalog product.
    #[test]
    fn a_water_product_carries_its_prices() {
        let data = serde_json::json!({
            "wasser_grundpreis_eur_per_month": "8.50",
            "wasser_mengenpreis_eur_per_m3": "2.10",
            "schmutzwasser_eur_per_m3": "2.60",
            "niederschlagswasser_eur_per_m2_year": "0.90",
            "abwasser_regime": "PRIVATE_LAW_CHARGE",
        });
        let product = serde_json::json!({ "product_code": "WASSER-BASIS", "category": "WASSER" });
        let Product::Wasser(w) =
            extract_tariff_from_product_data(Some(&data), Some(&product), None).expect("maps")
        else {
            panic!("a WASSER entry maps to Product::Wasser")
        };
        assert_eq!(w.wasser_grundpreis_eur_per_month, Some(dec!(8.50)));
        assert_eq!(w.wasser_mengenpreis_eur_per_m3, Some(dec!(2.10)));
        assert_eq!(w.schmutzwasser_eur_per_m3, Some(dec!(2.60)));
        assert_eq!(w.niederschlagswasser_eur_per_m2_year, Some(dec!(0.90)));
        assert_eq!(
            w.abwasser_regime,
            energy_billing::AbwasserRegime::PrivateLawCharge
        );
    }

    /// A SOLAR catalog entry that states no Stromsteuer treatment is refused,
    /// a malformed one too, and a stated one is passed as stated.
    #[test]
    fn solar_takes_the_stromsteuer_the_catalog_states_and_refuses_none() {
        let data = serde_json::json!({ "tarifpreise": [position("SOLAR_ARBEITSPREIS", "25")] });
        let unstated = serde_json::json!({ "product_code": "SOLAR-?", "category": "SOLAR" });
        let err = extract_tariff_from_product_data(Some(&data), Some(&unstated), None)
            .expect_err("no treatment is right for every SOLAR supply");
        assert!(
            format!("{err:?}").contains("SOLAR_STROMSTEUER_UNBESTIMMT"),
            "{err:?}"
        );
        let typo = serde_json::json!({
            "product_code": "SOLAR-X", "category": "SOLAR",
            "abrechnung": { "stromsteuer_tarif": { "art": "KLEINANLAGE", "energietraeger": "SONNE" } },
        });
        let err = extract_tariff_from_product_data(Some(&data), Some(&typo), None)
            .expect_err("a malformed claim is not billed at any rate");
        assert!(err.to_string().contains("stromsteuer_tarif"), "{err}");

        let product = serde_json::json!({
            "product_code": "SOLAR-REGEL", "category": "SOLAR",
            "abrechnung": { "solar_supply":{"kind":"other"}, "stromsteuer_tarif": { "art": "REGEL" } },
        });
        let Product::Solar(solar) =
            extract_tariff_from_product_data(Some(&data), Some(&product), None).expect("maps")
        else {
            panic!("a SOLAR entry maps to Product::Solar")
        };
        assert_eq!(
            solar.stromsteuer_tarif,
            energy_billing::StromsteuerTarif::Regel {}
        );
    }

    /// A position the category has no field for is not handed to a variant
    /// that would refuse the whole product for it.
    #[test]
    fn a_position_outside_its_category_does_not_refuse_the_product() {
        let p = map(
            serde_json::json!([
                position("SOLAR_ARBEITSPREIS", "25"),
                position("GRUNDPREIS", "12"),
            ]),
            "SOLAR",
        )
        .expect("a SOLAR product with a Grundpreis position still maps");
        assert!(matches!(p, Product::Solar(_)));
    }

    #[test]
    fn a_tiered_position_bills_at_the_tier_the_year_falls_in() {
        for (jahr, expected) in [(dec!(3500), dec!(25.00)), (dec!(20000), dec!(22.00))] {
            let p = map_at(tiered(), "GAS", Some(jahr))
                .unwrap_or_else(|e| panic!("{jahr} kWh/a must price: {e}"));
            let Product::Gas(gas) = p else {
                panic!("a GAS catalogue entry maps to Product::Gas")
            };
            assert_eq!(
                gas.gas_arbeitspreis_ct_per_kwh_hs,
                Some(expected),
                "at {jahr}"
            );
        }
    }

    /// BO4E's own rule: a year in the gap between two tiers „rutscht in die
    /// obere Zone".
    #[test]
    fn a_year_between_two_tiers_takes_the_upper_one() {
        let p = map_at(tiered(), "GAS", Some(dec!(5000.6))).expect("prices");
        let Product::Gas(gas) = p else {
            panic!("a GAS catalogue entry maps to Product::Gas")
        };
        assert_eq!(gas.gas_arbeitspreis_ct_per_kwh_hs, Some(dec!(22.00)));
    }

    /// A year below every tier's floor prices nothing, and that is a refusal.
    #[test]
    fn a_year_under_every_floor_refuses_the_product() {
        let staffeln = serde_json::json!([{
            "preistyp": "ARBEITSPREIS_EINTARIF",
            "preisstaffeln": [
                { "staffelgrenzeVon": "1000", "staffelgrenzeBis": "5000", "preis": "25.00" },
                { "staffelgrenzeVon": "5001", "staffelgrenzeBis": "50000", "preis": "22.00" }
            ]
        }]);
        let err =
            map_at(staffeln, "GAS", Some(dec!(500))).expect_err("no Preisstaffel covers 500 kWh/a");
        assert!(
            err.to_string().contains("no Preisstaffel covers"),
            "the message must say which quantity found no tier: {err}"
        );
    }

    /// A tiered price on a position billingd bills stops the invoice when the
    /// contract states no year to select with.
    ///
    /// Before, it was pushed onto `dropped` and became one log line: the
    /// invoice went out with no Arbeitspreis at all, which reads exactly like
    /// a product that never had one.
    #[test]
    fn a_tiered_billed_position_refuses_the_product() {
        let err = map(tiered(), "GAS").expect_err("a tiered Arbeitspreis needs a quantity");
        let message = err.to_string();
        assert!(
            matches!(
                err,
                crate::error::BillingError::Unprocessable { code, .. }
                    if code == "TARIFSTAFFEL_OHNE_MENGE"
            ),
            "expected a 422 naming the catalogue, got {message}"
        );
        assert!(
            message.contains("P-TIER"),
            "{message} must name the product"
        );
    }

    /// A single Staffel is the flat case and prices as before.
    #[test]
    fn one_staffel_is_the_flat_price() {
        let p = map(
            serde_json::json!([
                { "preistyp": "GRUNDPREIS",            "preisstaffeln": [{ "preis": "9.90" }] },
                { "preistyp": "ARBEITSPREIS_EINTARIF", "preisstaffeln": [{ "preis": "28.40" }] }
            ]),
            "STROM",
        )
        .expect("a flat product prices");
        let Product::Strom(strom) = p else {
            panic!("a STROM catalogue entry maps to Product::Strom")
        };
        assert_eq!(strom.arbeitspreis_ct_per_kwh, Some(dec!(28.40)));
        assert_eq!(strom.grundpreis_ct_per_day, Some(dec!(9.90)));
    }

    /// A Leistungspreis is tiered by kW, and billingd has no kW.
    ///
    /// Selecting it with the annual *kWh* would put a demand charge on the
    /// invoice off a quantity three orders of magnitude away from the one the
    /// tiers are stated in — the same hundredfold risk that keeps the Strom and
    /// Gas Leistungspreis unmapped here at all.
    #[test]
    fn a_tiered_leistungspreis_is_refused_not_selected_by_kwh() {
        let staffeln = serde_json::json!([
            { "preistyp": "ARBEITSPREIS_EINTARIF", "preisstaffeln": [{ "preis": "9.00" }] },
            { "preistyp": "LEISTUNGSPREIS", "preisstaffeln": [
                { "staffelgrenzeVon": "0",   "staffelgrenzeBis": "100", "preis": "60.00" },
                { "staffelgrenzeVon": "101", "staffelgrenzeBis": "500", "preis": "48.00" }
            ]}
        ]);
        let err = map_at(staffeln, "WAERME", Some(dec!(20000)))
            .expect_err("20 000 kWh/a says nothing about a kW tier");
        assert!(
            err.to_string().contains("tiered by kW"),
            "the message must name the unit mismatch: {err}"
        );
    }

    /// A tiered position the mapper has no field for is still only reported.
    ///
    /// The refusal is about a price that would go missing from an invoice, not
    /// about tiers as such: a `LEISTUNGSPREIS` on a Strom product is already
    /// unmappable flat or tiered, so tiering it changes nothing.
    #[test]
    fn a_tiered_unmapped_position_is_only_reported() {
        let p = map(
            serde_json::json!([
                { "preistyp": "ARBEITSPREIS_EINTARIF", "preisstaffeln": [{ "preis": "28.40" }] },
                { "preistyp": "LEISTUNGSPREIS", "preisstaffeln": [
                    { "staffelgrenzeVon": "0",   "staffelgrenzeBis": "100", "preis": "60.00" },
                    { "staffelgrenzeVon": "101", "preis": "48.00" }
                ]}
            ]),
            "STROM",
        )
        .expect("an unmappable position does not stop the invoice");
        let Product::Strom(strom) = p else {
            panic!("a STROM catalogue entry maps to Product::Strom")
        };
        assert_eq!(strom.arbeitspreis_ct_per_kwh, Some(dec!(28.40)));
    }

    /// An absent or unrecognised value claims no statutory regime.
    #[test]
    fn an_unstated_regime_is_a_sondervertrag() {
        assert_eq!(
            answer(serde_json::Value::Null).vertrag.regime(),
            Vertragsart::Sondervertrag
        );
        assert_eq!(
            answer(serde_json::json!("GRUNDVERSORGUNG_NEU"))
                .vertrag
                .regime(),
            Vertragsart::Sondervertrag,
            "an unknown regime must not be guessed into § 36 or § 38"
        );
    }
}

#[cfg(test)]
mod ablesungsart_tests {
    use super::ablesungsart_from;
    use energy_billing::Ablesungsart;

    /// A measured SLP period whose readings the customer took states its
    /// Ablesungsart; one whose delivery names no origin stays `Unbekannt`, so
    /// the invoice reports the § 40 Abs. 2 Nr. 6 EnWG datum as missing.
    #[test]
    fn an_slp_self_read_is_stated_and_an_unnamed_origin_is_not_guessed() {
        let period = |herkunft: Option<&str>| {
            serde_json::json!({
                "messtyp": "SLP", "quality": "MEASURED", "ablesung_herkunft": herkunft,
            })
        };
        let selbst = ablesungsart_from(&period(Some("KUNDENSELBSTABLESUNG")));
        assert_eq!(selbst, Ablesungsart::Kundenselbstablesung);
        assert!(selbst.label().is_some(), "the invoice states it");
        assert_eq!(ablesungsart_from(&period(None)), Ablesungsart::Unbekannt);
    }

    /// A Zählerstand computed between two readings is no measured one, though the
    /// energy it divides was metered.
    #[test]
    fn a_divided_period_is_rechnerisch_and_no_estimate() {
        let period = serde_json::json!({
            "messtyp": "SLP", "quality": "MEASURED", "abgegrenzt": true,
        });
        assert_eq!(ablesungsart_from(&period), Ablesungsart::Rechnerisch);
        assert!(!super::quality_is_estimated(&period));
    }

    /// The origin does not outrank the quality: a substituted value is
    /// rechnerisch ermittelt whoever reported the reading it replaced.
    #[test]
    fn an_estimate_stays_rechnerisch() {
        let period = serde_json::json!({
            "messtyp": "SLP", "quality": "SUBSTITUTED",
            "ablesung_herkunft": "KUNDENSELBSTABLESUNG",
        });
        assert_eq!(ablesungsart_from(&period), Ablesungsart::Rechnerisch);
    }
}
