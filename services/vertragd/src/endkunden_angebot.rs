//! Reading the frozen Endkunden-Angebot an online order accepts from
//! `productd` (`GET /api/v1/endkunden-angebote/{id}`).
//!
//! `productd` prices and freezes the offer; `vertragd` only checks an order
//! against it and keeps the copy it accepted on the Bestellung, so a later
//! acceptance (`mit_annahme`) concludes exactly what was ordered.

use anyhow::{Context as _, Result};
use mako_service::http::Upstream;
use serde::Deserialize;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// One price line of the offer.
#[derive(Debug, Clone, Deserialize)]
pub struct Preis {
    pub art: String,
    pub bezeichnung: String,
    pub einheit: String,
    pub wert: String,
}

/// The fields of a frozen offer an order is checked against. A response, so
/// it reads tolerantly: a field `productd` adds is not an error here.
#[derive(Debug, Clone, Deserialize)]
pub struct EndkundenAngebot {
    pub lf_mp_id: String,
    pub id: Uuid,
    pub product_code: String,
    pub product_version: String,
    /// `STROM` | `GAS`.
    pub sparte: String,
    pub items: Vec<PricedPoint>,
    pub lieferbeginn_fruehestens: Date,
    #[serde(with = "time::serde::rfc3339")]
    pub gueltig_bis: OffsetDateTime,
    pub content_sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PricedPoint {
    pub id: String,
    pub malo_id: Option<String>,
    pub nb_mp_id: String,
    pub verbrauch_kwh: rust_decimal::Decimal,
    pub preise: Vec<Preis>,
}

/// Client for `productd`.
pub struct ProductdClient {
    up: Upstream,
}

impl ProductdClient {
    #[must_use]
    pub fn new(base_url: &str, api_key: Option<String>, http: reqwest::Client) -> Self {
        Self {
            up: Upstream::new(
                "productd",
                base_url,
                api_key.map(secrecy::SecretString::from),
                http,
            ),
        }
    }

    /// The offer as stored, and its raw JSON; `None` for an unknown id.
    ///
    /// # Errors
    ///
    /// Propagates transport failures and an answer that is not an offer.
    pub async fn angebot(&self, id: Uuid) -> Result<Option<(EndkundenAngebot, serde_json::Value)>> {
        let raw: Option<serde_json::Value> = self
            .up
            .json(self.up.get(&format!("/api/v1/endkunden-angebote/{id}")))
            .await
            .context("productd GET endkunden-angebot")?;
        raw.map(|raw| {
            let typed = serde_json::from_value(raw.clone())
                .context("productd answered with no Endkunden-Angebot")?;
            Ok((typed, raw))
        })
        .transpose()
    }
}

/// Every way an order disagrees with the offer it accepts, as stable codes —
/// the order's MaLo-ID, the hash, the validity, the Lieferbeginn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abweichung {
    /// `angebot_hash_abweichend`.
    Hash,
    /// `angebot_abgelaufen`.
    Abgelaufen,
    /// `malo_id_abweichend`.
    MaloId,
    /// `lieferbeginn_zu_frueh` with the earliest date.
    LieferbeginnZuFrueh(Date),
}

/// Check an order against its offer.
#[must_use]
pub fn pruefe(
    angebot: &EndkundenAngebot,
    sha256: &str,
    items: &[(&str, Option<&str>)],
    lieferbeginn: Date,
    jetzt: OffsetDateTime,
) -> Option<Abweichung> {
    if angebot.content_sha256 != sha256 {
        return Some(Abweichung::Hash);
    }
    if jetzt > angebot.gueltig_bis {
        return Some(Abweichung::Abgelaufen);
    }
    let covered: std::collections::HashMap<_, _> = angebot
        .items
        .iter()
        .map(|i| (i.id.as_str(), i.malo_id.as_deref()))
        .collect();
    if covered.len() != angebot.items.len()
        || items.len() != covered.len()
        || items.iter().any(|(id, malo)| covered.get(id) != Some(malo))
    {
        return Some(Abweichung::MaloId);
    }
    (lieferbeginn < angebot.lieferbeginn_fruehestens).then_some(Abweichung::LieferbeginnZuFrueh(
        angebot.lieferbeginn_fruehestens,
    ))
}

/// What a customer's tariff switch asks of the offer it accepts.
#[derive(Debug, Clone, Copy)]
pub struct Wechsel<'a> {
    pub lf_mp_id: &'a str,
    pub sparte: &'a str,
    pub malo_id: Option<&'a str>,
    pub wirksamkeit: Date,
}

/// Check a customer's switch against the offer; the refusal is
/// `(code, message)`.
///
/// The offer must price exactly this supply point: a price quoted for several
/// is not one the customer can take for one of them.
///
/// # Errors
///
/// The first rule the switch breaks.
pub fn pruefe_wechsel(
    angebot: &EndkundenAngebot,
    wechsel: Wechsel<'_>,
    jetzt: OffsetDateTime,
) -> Result<(), (&'static str, &'static str)> {
    if angebot.lf_mp_id != wechsel.lf_mp_id {
        return Err((
            "offer_identity_mismatch",
            "the offer belongs to another supplier",
        ));
    }
    if angebot.sparte != wechsel.sparte {
        return Err((
            "offer_commodity_mismatch",
            "the offer is for another commodity than the contract component",
        ));
    }
    if wechsel.malo_id.is_none()
        || !matches!(angebot.items.as_slice(), [p] if p.malo_id.as_deref() == wechsel.malo_id)
    {
        return Err((
            "malo_id_abweichend",
            "the offer does not price exactly this Marktlokation",
        ));
    }
    if jetzt > angebot.gueltig_bis {
        return Err(("angebot_abgelaufen", "the offer has expired"));
    }
    if wechsel.wirksamkeit <= mako_fristen::berlin_date(jetzt) {
        return Err((
            "effective_date_not_future",
            "a tariff switch takes effect after today",
        ));
    }
    if wechsel.wirksamkeit < angebot.lieferbeginn_fruehestens {
        return Err((
            "lieferbeginn_zu_frueh",
            "the offer does not apply before its earliest start",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    /// Each field a customer could bend is refused on its own.
    #[test]
    fn a_switch_takes_only_a_live_offer_for_its_own_supply_point_and_a_later_day() {
        let mut offer = angebot();
        offer.items.truncate(1);
        offer.lieferbeginn_fruehestens = date!(2026 - 11 - 20);
        offer.gueltig_bis = datetime!(2026-11-29 22:59 UTC);
        let malo = offer.items[0].malo_id.clone();
        let sparte = offer.sparte.clone();
        let gut = Wechsel {
            lf_mp_id: "9900000000001",
            sparte: &sparte,
            malo_id: malo.as_deref(),
            wirksamkeit: date!(2026 - 12 - 01),
        };
        let jetzt = datetime!(2026-11-19 23:30 UTC); // 20.11. in Berlin
        let code = |o: &EndkundenAngebot, w| pruefe_wechsel(o, w, jetzt).err().map(|(c, _)| c);
        assert_eq!(code(&offer, gut), None);
        for (w, expected) in [
            (
                Wechsel {
                    lf_mp_id: "9900000000002",
                    ..gut
                },
                "offer_identity_mismatch",
            ),
            (
                Wechsel {
                    sparte: "WAERME",
                    ..gut
                },
                "offer_commodity_mismatch",
            ),
            (
                Wechsel {
                    malo_id: Some("51238696020"),
                    ..gut
                },
                "malo_id_abweichend",
            ),
            (
                Wechsel {
                    malo_id: None,
                    ..gut
                },
                "malo_id_abweichend",
            ),
            (
                Wechsel {
                    wirksamkeit: date!(2026 - 11 - 20),
                    ..gut
                },
                "effective_date_not_future",
            ),
        ] {
            assert_eq!(code(&offer, w), Some(expected), "{w:?}");
        }
        let mut later = offer.clone();
        later.lieferbeginn_fruehestens = date!(2026 - 12 - 02);
        assert_eq!(code(&later, gut), Some("lieferbeginn_zu_frueh"));
        let mut expired = offer.clone();
        expired.gueltig_bis = datetime!(2026-11-19 22:59 UTC);
        assert_eq!(code(&expired, gut), Some("angebot_abgelaufen"));
        let mut portfolio = offer.clone();
        portfolio.items.push(offer.items[0].clone());
        assert_eq!(code(&portfolio, gut), Some("malo_id_abweichend"));
    }

    fn angebot() -> EndkundenAngebot {
        EndkundenAngebot {
            id: Uuid::nil(),
            lf_mp_id: "9900000000001".into(),
            product_code: "STROM-OEKO-24".to_owned(),
            product_version: "v".to_owned(),
            sparte: "STROM".to_owned(),
            items: vec![PricedPoint {
                id: "supply-1".into(),
                malo_id: Some("51238696012".into()),
                nb_mp_id: "9900000000001".into(),
                verbrauch_kwh: 3500.into(),
                preise: vec![],
            }],
            lieferbeginn_fruehestens: date!(2027 - 02 - 01),
            gueltig_bis: datetime!(2026-11-29 23:59:59 +01:00),
            content_sha256: "aa".to_owned(),
        }
    }

    const JETZT: OffsetDateTime = datetime!(2026-11-15 19:00 +01:00);

    #[test]
    fn a_matching_order_passes() {
        let a = angebot();
        assert_eq!(
            pruefe(
                &a,
                "aa",
                &[("supply-1", Some("51238696012"))],
                date!(2027 - 02 - 01),
                JETZT
            ),
            None
        );
    }

    #[test]
    fn an_order_for_another_malo_than_its_offer_is_refused() {
        let a = angebot();
        assert_eq!(
            pruefe(
                &a,
                "aa",
                &[("supply-1", Some("51238696020"))],
                date!(2027 - 02 - 01),
                JETZT
            ),
            Some(Abweichung::MaloId)
        );
        assert_eq!(
            pruefe(
                &a,
                "aa",
                &[("supply-1", None)],
                date!(2027 - 02 - 01),
                JETZT
            ),
            Some(Abweichung::MaloId)
        );
    }

    #[test]
    fn an_expired_or_altered_offer_is_refused() {
        let a = angebot();
        assert_eq!(
            pruefe(
                &a,
                "bb",
                &[("supply-1", Some("51238696012"))],
                date!(2027 - 02 - 01),
                JETZT
            ),
            Some(Abweichung::Hash)
        );
        assert_eq!(
            pruefe(
                &a,
                "aa",
                &[("supply-1", Some("51238696012"))],
                date!(2027 - 02 - 01),
                datetime!(2026-11-30 00:00 +01:00)
            ),
            Some(Abweichung::Abgelaufen)
        );
    }

    #[test]
    fn a_lieferbeginn_before_the_offers_earliest_names_it() {
        let a = angebot();
        assert_eq!(
            pruefe(
                &a,
                "aa",
                &[("supply-1", Some("51238696012"))],
                date!(2027 - 01 - 31),
                JETZT
            ),
            Some(Abweichung::LieferbeginnZuFrueh(date!(2027 - 02 - 01)))
        );
    }
}
