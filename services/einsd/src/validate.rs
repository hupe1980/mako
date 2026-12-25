//! What a plant registration has to state before it can be settled.
//!
//! `POST /api/v1/anlagen` refuses a registration the settlement could not act on
//! — above all a Marktprämie model with no anzulegender Wert, which would settle
//! to `max(0, 0 − Marktwert)` = EUR 0 every month and be indistinguishable from a
//! month in which nothing was owed.
//!
//! The engine refuses the same thing (`PriceMissing`). Both layers are
//! deliberate: the engine is the last line for a row written straight to the
//! database, and the API is where an operator can still fix it.

use rust_decimal::Decimal;

use crate::models;
use crate::pg::AnlageUpsertRequest;

/// Reject a registration the settlement could not honestly act on.
///
/// # Errors
/// Returns a message naming the field and the rule it broke.
pub fn check(req: &AnlageUpsertRequest) -> Result<(), String> {
    if req.tr_id.trim().is_empty() {
        return Err("tr_id must not be empty".to_owned());
    }
    if let Some(reference) = &req.feed_in_contract
        && !reference
            .strip_prefix("mako:vertrag/")
            .is_some_and(|number| {
                (1..=64).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_graphic())
            })
    {
        return Err("feed_in_contract must be mako:vertrag/<contract number> with 1–64 non-space printable ASCII characters after the slash".to_owned());
    }
    if req.malo_id.trim().is_empty() {
        return Err("malo_id must not be empty".to_owned());
    }
    if req.kwk_bimschg_genehmigung.is_some() && req.kwk_verbindliche_bestellung.is_some() {
        return Err(
            "kwk_bimschg_genehmigung and kwk_verbindliche_bestellung exclude each \
             other: § 6 Abs. 1 Satz 1 Nr. 1 lit. c bb KWKG applies only where no \
             BImSchG-Genehmigung is required"
                .to_owned(),
        );
    }

    // A capacity of zero or less is not a small plant. It drives the §9 band, the
    // §52 Pflichtzahlung (10 €/kW — negative capacity would *credit* the
    // operator), the §44b quota and the §51 exemption, and every one of them
    // silently produces nonsense from it.
    if req.leistung_kwp <= Decimal::ZERO {
        return Err(format!(
            "leistung_kwp must be positive, got {}",
            req.leistung_kwp
        ));
    }
    if req.verguetungssatz_ct < Decimal::ZERO {
        return Err(format!(
            "verguetungssatz_ct must not be negative, got {}",
            req.verguetungssatz_ct
        ));
    }

    if !models::is_known(&req.settlement_model) {
        return Err(format!(
            "unknown settlement_model `{}` — expected one of {}",
            req.settlement_model,
            models::ALL.join(", ")
        ));
    }

    // ── The fields each model cannot be settled without ──────────────────────
    match req.settlement_model.as_str() {
        models::DIREKTVERMARKTUNG if req.direktverm_aw_ct.is_none_or(|aw| aw <= Decimal::ZERO) => {
            return Err(
                "DIREKTVERMARKTUNG needs a positive direktverm_aw_ct: the Marktprämie \
                     is max(0, AW − Marktwert), so without an anzulegender Wert every \
                     month settles to EUR 0"
                    .to_owned(),
            );
        }
        models::AUSSCHREIBUNG => {
            // Either column carries the AW for a tender plant — `zuschlagswert_ct`
            // is the awarded value and takes precedence at settlement.
            let aw = req.zuschlagswert_ct.or(req.direktverm_aw_ct);
            if aw.is_none_or(|aw| aw <= Decimal::ZERO) {
                return Err(
                    "AUSSCHREIBUNG needs a positive zuschlagswert_ct (the awarded \
                     anzulegender Wert) or direktverm_aw_ct — without one the \
                     Marktprämie is max(0, 0 − Marktwert) = EUR 0 every month"
                        .to_owned(),
                );
            }
            if req
                .ausschreibungs_zuschlag_id
                .as_ref()
                .is_none_or(|z| z.trim().is_empty())
            {
                return Err(
                    "AUSSCHREIBUNG needs the ausschreibungs_zuschlag_id: an awarded AW \
                     without the award it came from cannot be audited (§22 EEG 2023)"
                        .to_owned(),
                );
            }
        }
        models::MIETERSTROM if req.mieter_zuschlag_ct.is_none() => {
            return Err(
                "MIETERSTROM needs mieter_zuschlag_ct (§21 Abs. 3 EEG 2023) — \
                     omitting it settles the plant as a plain Einspeisevergütung"
                    .to_owned(),
            );
        }
        models::KWKG_ZUSCHLAG => {
            if req.kwk_foerderdauer_h.is_none() && req.kwk_anlagenart.is_none() {
                return Err("KWKG_ZUSCHLAG needs kwk_foerderdauer_h (§8 Abs. 1–3 \
                     Vollbenutzungsstunden) or kwk_anlagenart to derive them from — \
                     §8 limits the Zuschlag in Vollbenutzungsstunden, and a plant \
                     with neither is never exhausted"
                    .to_owned());
            }
            if req.kwk_anlagenart.as_deref() != Some("NEU")
                && req.kwk_foerderdauer_h.is_none()
                && req.kwk_kostenanteil.is_none()
            {
                return Err(
                    "a modernisierte or nachgerüstete KWK-Anlage needs kwk_kostenanteil — \
                     §8 Abs. 2 and Abs. 3 key the Vollbenutzungsstunden on the share of \
                     the Neuerrichtungskosten the work cost"
                        .to_owned(),
                );
            }
        }
        models::FLEXIBILITAET if req.flex_praemie_ct_kwh.is_none() => {
            return Err("FLEXIBILITAET needs flex_praemie_ct_kwh (§50b EEG 2023)".to_owned());
        }
        _ => {}
    }

    // § 36i EEG starts the support of tendered onshore wind a fixed number of
    // months after the award at the latest. Without the award's date the end of
    // support cannot be derived, and the anniversary would pay too long.
    if req.erzeugungsart == "WIND_ONSHORE"
        && req.ausschreibungs_zuschlag_id.is_some()
        && req.zuschlag_datum.is_none()
    {
        return Err(
            "a WIND_ONSHORE plant with an ausschreibungs_zuschlag_id needs \
             zuschlag_datum: § 36i EEG starts its 20 years a fixed number of \
             months after the award was announced at the latest"
                .to_owned(),
        );
    }
    // § 100 Abs. 8 EEG 2027 reads § 36i by the award's Gebotstermin. The award's
    // date in its place would read a round before a new EEG under the later one.
    if req.erzeugungsart == "WIND_ONSHORE"
        && req.ausschreibungs_zuschlag_id.is_some()
        && req.gebotstermin.is_none()
    {
        return Err(
            "a WIND_ONSHORE plant with an ausschreibungs_zuschlag_id needs \
             gebotstermin: the EEG its § 36i is read from follows the round the \
             award came from (§ 100 Abs. 8 EEG 2027)"
                .to_owned(),
        );
    }
    // The Gebotstermin is the day the bidding closes (§ 3 Nr. 25 EEG 2023) and
    // the bids are opened after it (§ 32 Abs. 1 Satz 2), so no award precedes
    // its round. Swapped dates would count the § 36i months from the wrong day
    // and could pick the wrong EEG under § 100 Abs. 8 EEG 2027. A date that does
    // not parse is refused where the registration is written.
    if req.erzeugungsart == "WIND_ONSHORE"
        && req.ausschreibungs_zuschlag_id.is_some()
        && let Some((gebotstermin, zuschlag_datum)) =
            iso_date(req.gebotstermin.as_deref()).zip(iso_date(req.zuschlag_datum.as_deref()))
        && gebotstermin > zuschlag_datum
    {
        return Err(format!(
            "gebotstermin {gebotstermin} lies after zuschlag_datum {zuschlag_datum}: \
             an award follows the Gebotstermin of its round (§ 3 Nr. 25 and § 32 \
             Abs. 1 Satz 2 EEG 2023)"
        ));
    }

    // ── Technology and statute must agree ────────────────────────────────────
    if let Some(basis) = crate::pg::parse_pilot_wind_basis(req.pilot_wind_basis.as_deref())
        .map_err(|e| format!("{e:#}"))?
        && req.erzeugungsart != basis.technology().to_db_str()
    {
        return Err(format!(
            "pilot_wind_basis requires erzeugungsart {}",
            basis.technology().to_db_str()
        ));
    }
    let ist_kwkg_technologie = req.erzeugungsart == "KWKG";
    let ist_kwkg_modell = req.settlement_model == models::KWKG_ZUSCHLAG;
    if ist_kwkg_technologie != ist_kwkg_modell {
        return Err(format!(
            "erzeugungsart `{}` and settlement_model `{}` disagree: the KWKG is a \
             different statute from the EEG, and a plant on one cannot be settled \
             under the other",
            req.erzeugungsart, req.settlement_model
        ));
    }
    if ist_kwkg_technologie && req.eeg_gesetz != 0 {
        return Err(format!(
            "a KWKG plant carries eeg_gesetz = 0, got {}",
            req.eeg_gesetz
        ));
    }
    if !ist_kwkg_technologie && req.eeg_gesetz == 0 {
        return Err(
            "eeg_gesetz = 0 marks a KWKG plant; an EEG plant carries its law year".to_owned(),
        );
    }

    // The rate table is keyed on the Vergütungsform, so a mismatch finds no rate.
    let kwk_form = req.verguetungsform == "KWK_ZUSCHLAG";
    if kwk_form != ist_kwkg_technologie {
        return Err(format!(
            "verguetungsform `{}` does not belong to erzeugungsart `{}`",
            req.verguetungsform, req.erzeugungsart
        ));
    }

    Ok(())
}

/// What a plant's register row records towards § 6 Abs. 1 Satz 1 Nr. 1 lit. b
/// and c KWKG.
#[derive(Debug, Clone, Copy, Default)]
pub struct KwkLitC {
    /// A KWKAusV-Zuschlag (`ausschreibungs_zuschlag_id`) — lit. b.
    pub ausschreibungszuschlag: bool,
    /// lit. c aa — BImSchG-Genehmigung erteilt am.
    pub bimschg_genehmigung: Option<time::Date>,
    /// lit. c bb — verbindliche Bestellung am.
    pub verbindliche_bestellung: Option<time::Date>,
}

/// A `CCYY-MM-DD` date, or `None` where the field is absent or does not parse.
fn iso_date(value: Option<&str>) -> Option<time::Date> {
    time::Date::parse(value?, &time::format_description::well_known::Iso8601::DATE).ok()
}

/// Refuse a KWKG Zuschlag the plant has no § 6 Abs. 1 Satz 1 Nr. 1 KWKG claim
/// to. Dauerbetrieb after 31.12.2026 opens it only through a KWKAusV-Zuschlag
/// (lit. b) or a BImSchG-Genehmigung or verbindliche Bestellung by that day
/// with Dauerbetrieb within four years of it (lit. c). Without the
/// Dauerbetrieb date nothing can be decided, so that is a refusal too.
///
/// # Errors
/// A message naming the plant and the provision.
pub fn kwkg_anspruch(
    tr_id: &str,
    dauerbetrieb: Option<time::Date>,
    register: KwkLitC,
) -> Result<(), String> {
    use eeg_billing::KwkAnspruchsgrundlage as G;
    let Some(dauerbetrieb) = dauerbetrieb else {
        return Err(format!(
            "KWKG plant {tr_id}: no inbetriebnahme — § 6 Abs. 1 Satz 1 Nr. 1 KWKG decides \
             the claim and § 7 the rate from the Dauerbetrieb date, so neither can be paid \
             without it"
        ));
    };
    let grundlage = if register.ausschreibungszuschlag {
        Some(G::Ausschreibungszuschlag)
    } else {
        register
            .bimschg_genehmigung
            .map(G::BimschgGenehmigung)
            .or(register
                .verbindliche_bestellung
                .map(G::VerbindlicheBestellung))
    };
    eeg_billing::zuschlag_anspruch(dauerbetrieb, grundlage)
        .map_err(|e| format!("KWKG plant {tr_id}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    /// § 6 Abs. 1 Satz 1 Nr. 1 KWKG: Dauerbetrieb after 31.12.2026 without a
    /// lit. b or c basis is refused, by name, until a Novelle is promulgated;
    /// a missing Dauerbetrieb date is refused rather than priced.
    #[test]
    fn a_kwkg_zuschlag_after_2026_is_refused_without_lit_b_or_c() {
        use time::macros::date;
        let keine = KwkLitC::default();
        assert_eq!(
            kwkg_anspruch("TR-K", Some(date!(2026 - 12 - 31)), keine),
            Ok(())
        );
        let refused = kwkg_anspruch("TR-K", Some(date!(2027 - 01 - 01)), keine)
            .expect_err("no § 6 Abs. 1 Satz 1 Nr. 1 claim");
        assert!(refused.contains("TR-K"), "{refused}");
        assert!(
            refused.contains("§ 6 Abs. 1 Satz 1 Nr. 1 KWKG"),
            "{refused}"
        );
        assert!(refused.contains("Novelle"), "{refused}");
        let award = KwkLitC {
            ausschreibungszuschlag: true,
            ..KwkLitC::default()
        };
        assert_eq!(
            kwkg_anspruch("TR-K", Some(date!(2027 - 01 - 01)), award),
            Ok(())
        );
        let genehmigt = KwkLitC {
            bimschg_genehmigung: Some(date!(2026 - 06 - 15)),
            ..KwkLitC::default()
        };
        assert_eq!(
            kwkg_anspruch("TR-K", Some(date!(2030 - 06 - 15)), genehmigt),
            Ok(())
        );
        assert!(kwkg_anspruch("TR-K", Some(date!(2030 - 06 - 16)), genehmigt).is_err());
        let bestellt = KwkLitC {
            verbindliche_bestellung: Some(date!(2026 - 12 - 31)),
            ..KwkLitC::default()
        };
        assert_eq!(
            kwkg_anspruch("TR-K", Some(date!(2027 - 03 - 01)), bestellt),
            Ok(())
        );
        let ohne = kwkg_anspruch("TR-K", None, award).expect_err("no Dauerbetrieb date");
        assert!(ohne.contains("no inbetriebnahme"), "{ohne}");
    }

    /// lit. c aa and bb exclude each other: bb applies only „sofern nach dem
    /// Bundes-Immissionsschutzgesetz keine Genehmigung … erforderlich ist".
    #[test]
    fn a_kwk_plant_states_one_lit_c_basis() {
        let mut req = solar();
        req.kwk_bimschg_genehmigung = Some("2026-06-15".to_owned());
        req.kwk_verbindliche_bestellung = Some("2026-05-01".to_owned());
        assert!(check(&req).is_err());
    }

    fn solar() -> AnlageUpsertRequest {
        serde_json::from_value(serde_json::json!({
            "tr_id": "TR-1",
            "malo_id": "51238696781",
            "eeg_gesetz": 2023,
            "inbetriebnahme": "2024-06-01",
            "leistung_kwp": "9.5",
            "erzeugungsart": "SOLAR_AUFDACH",
            "verguetungssatz_ct": "8.11",
            "settlement_model": "VERGUETUNG",
            "einspeiser_id": "EB-1",
        }))
        .expect("fixture parses")
    }

    #[test]
    fn a_plain_solar_plant_is_accepted() {
        assert!(check(&solar()).is_ok());
    }

    /// The one that mattered: every month would have settled to EUR 0 and emitted
    /// a payout event for it.
    #[test]
    fn direktvermarktung_without_an_aw_is_refused() {
        let req = AnlageUpsertRequest {
            settlement_model: models::DIREKTVERMARKTUNG.to_owned(),
            direktverm_aw_ct: None,
            ..solar()
        };
        let err = check(&req).expect_err("must be refused");
        assert!(err.contains("direktverm_aw_ct"), "{err}");

        let ok = AnlageUpsertRequest {
            direktverm_aw_ct: Some(dec!(7.0)),
            ..req
        };
        assert!(check(&ok).is_ok());
    }

    /// A tender plant may carry its AW in either column — `zuschlagswert_ct` is
    /// the one an operator reaches for, and the settlement now prefers it.
    #[test]
    fn ausschreibung_accepts_the_awarded_value() {
        let base = AnlageUpsertRequest {
            settlement_model: models::AUSSCHREIBUNG.to_owned(),
            ausschreibungs_zuschlag_id: Some("SEE-2024-001234".to_owned()),
            direktverm_aw_ct: None,
            ..solar()
        };
        assert!(check(&base).is_err(), "neither column set");
        assert!(
            check(&AnlageUpsertRequest {
                zuschlagswert_ct: Some(dec!(7.35)),
                ..base
            })
            .is_ok()
        );
    }

    #[test]
    fn ausschreibung_needs_its_award_reference() {
        let req = AnlageUpsertRequest {
            settlement_model: models::AUSSCHREIBUNG.to_owned(),
            zuschlagswert_ct: Some(dec!(7.35)),
            ..solar()
        };
        let err = check(&req).expect_err("must be refused");
        assert!(err.contains("ausschreibungs_zuschlag_id"), "{err}");
    }

    /// Without it the end of support would be the anniversary of a late
    /// commissioning, years past what § 36i pays.
    #[test]
    fn tendered_onshore_wind_states_the_date_of_its_award() {
        let wind = |zuschlag_datum: Option<&str>| AnlageUpsertRequest {
            settlement_model: models::AUSSCHREIBUNG.to_owned(),
            erzeugungsart: "WIND_ONSHORE".to_owned(),
            ausschreibungs_zuschlag_id: Some("WIN-2024-001234".to_owned()),
            zuschlagswert_ct: Some(dec!(7.35)),
            zuschlag_datum: zuschlag_datum.map(str::to_owned),
            gebotstermin: Some("2024-05-01".to_owned()),
            ..solar()
        };
        let err = check(&wind(None)).expect_err("must be refused");
        assert!(err.contains("zuschlag_datum"), "{err}");
        assert!(check(&wind(Some("2024-06-20"))).is_ok());
    }

    /// The Gebotstermin selects the EEG the end of support is read from; the
    /// award's date in its place would read a round before a new EEG under it.
    #[test]
    fn tendered_onshore_wind_states_its_gebotstermin() {
        let wind = |gebotstermin: Option<&str>| AnlageUpsertRequest {
            settlement_model: models::AUSSCHREIBUNG.to_owned(),
            erzeugungsart: "WIND_ONSHORE".to_owned(),
            ausschreibungs_zuschlag_id: Some("WIN-2024-001234".to_owned()),
            zuschlagswert_ct: Some(dec!(7.35)),
            zuschlag_datum: Some("2024-06-20".to_owned()),
            gebotstermin: gebotstermin.map(str::to_owned),
            ..solar()
        };
        let err = check(&wind(None)).expect_err("must be refused");
        assert!(err.contains("gebotstermin"), "{err}");
        assert!(check(&wind(Some("2024-05-01"))).is_ok());
    }

    /// An award follows the Gebotstermin of its round. Swapped dates count the
    /// § 36i months from the wrong day.
    #[test]
    fn tendered_onshore_wind_is_awarded_after_its_gebotstermin() {
        let wind = |gebotstermin: &str, zuschlag_datum: &str| AnlageUpsertRequest {
            settlement_model: models::AUSSCHREIBUNG.to_owned(),
            erzeugungsart: "WIND_ONSHORE".to_owned(),
            ausschreibungs_zuschlag_id: Some("WIN-2024-001234".to_owned()),
            zuschlagswert_ct: Some(dec!(7.35)),
            zuschlag_datum: Some(zuschlag_datum.to_owned()),
            gebotstermin: Some(gebotstermin.to_owned()),
            ..solar()
        };
        let err = check(&wind("2024-06-20", "2024-05-01")).expect_err("must be refused");
        assert!(err.contains("gebotstermin 2024-06-20"), "{err}");
        assert!(err.contains("zuschlag_datum 2024-05-01"), "{err}");
        assert!(check(&wind("2024-05-01", "2024-06-20")).is_ok());
        assert!(check(&wind("2024-05-01", "2024-05-01")).is_ok());
        // Another technology's dates are not this rule's to read.
        let solar_tender = AnlageUpsertRequest {
            erzeugungsart: solar().erzeugungsart,
            ..wind("2024-06-20", "2024-05-01")
        };
        assert!(check(&solar_tender).is_ok());
    }

    #[test]
    fn a_non_positive_capacity_is_refused() {
        for kwp in [dec!(0), dec!(-5)] {
            let req = AnlageUpsertRequest {
                leistung_kwp: kwp,
                ..solar()
            };
            assert!(check(&req).is_err(), "{kwp} must be refused");
        }
    }

    #[test]
    fn the_statutes_must_not_be_mixed() {
        // A solar plant on the KWKG model.
        let req = AnlageUpsertRequest {
            settlement_model: models::KWKG_ZUSCHLAG.to_owned(),
            kwk_anlagenart: Some("NEU".to_owned()),
            ..solar()
        };
        assert!(check(&req).is_err());

        // A KWK plant that forgot its law-year marker.
        let req = AnlageUpsertRequest {
            erzeugungsart: "KWKG".to_owned(),
            settlement_model: models::KWKG_ZUSCHLAG.to_owned(),
            verguetungsform: "KWK_ZUSCHLAG".to_owned(),
            kwk_anlagenart: Some("NEU".to_owned()),
            eeg_gesetz: 2023,
            ..solar()
        };
        assert!(check(&req).is_err());

        // Stated coherently, it is accepted.
        let req = AnlageUpsertRequest {
            erzeugungsart: "KWKG".to_owned(),
            settlement_model: models::KWKG_ZUSCHLAG.to_owned(),
            verguetungsform: "KWK_ZUSCHLAG".to_owned(),
            kwk_anlagenart: Some("NEU".to_owned()),
            eeg_gesetz: 0,
            ..solar()
        };
        assert!(check(&req).is_ok(), "{:?}", check(&req));
    }

    #[test]
    fn a_kwk_plant_without_a_limit_is_refused() {
        let req = AnlageUpsertRequest {
            erzeugungsart: "KWKG".to_owned(),
            settlement_model: models::KWKG_ZUSCHLAG.to_owned(),
            verguetungsform: "KWK_ZUSCHLAG".to_owned(),
            eeg_gesetz: 0,
            ..solar()
        };
        let err = check(&req).expect_err("must be refused");
        assert!(err.contains("kwk_foerderdauer"), "{err}");
    }

    #[test]
    fn mieterstrom_needs_its_zuschlag() {
        let req = AnlageUpsertRequest {
            settlement_model: models::MIETERSTROM.to_owned(),
            ..solar()
        };
        assert!(check(&req).is_err());
    }
}
