//! The payment for electricity after the support has ended — ausgeförderte
//! Anlagen, § 3 Nr. 3a EEG.
//!
//! Until 31.12.2032 the Netzbetreiber owes the Jahresmarktwert, at most
//! 10 ct/kWh, less the value the Übertragungsnetzbetreiber publish for the year,
//! which is halved once the plant has an intelligentes Messsystem, and never
//! less than nothing: § 23b, § 25 Abs. 2, § 53 Abs. 4 and § 100 Abs. 7 EEG 2023,
//! from 2027 § 23b, § 25 Abs. 2, § 53 Abs. 3 and § 100 Abs. 5 EEG 2027. The rules
//! and the published values are the `eeg` crate's.

use rust_decimal::Decimal;
use time::Date;

use crate::ErzeugungsArt;

/// What decides whether a plant is paid after its support, and how much.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AusgefoerderteAnlage {
    /// Date of commissioning; the claim exists only for plants before 2021.
    pub inbetriebnahme: Date,
    /// Installed capacity in kW; the claim ends at 100 kW.
    pub leistung_kw: Decimal,
    /// Energy source; onshore wind has no claim.
    pub erzeugungsart: ErzeugungsArt,
    /// Whether the plant had a claim to the Einspeisevergütung on 31.12.2020.
    /// `None` is an open fact and refuses.
    pub verguetungsanspruch_ende_2020: Option<bool>,
    /// The day the intelligente Messsystem was installed; `None` = not installed.
    pub imesys_seit: Option<Date>,
}

/// The rate for a delivery day and the provisions it rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Weitergabe {
    /// Rate in ct/kWh after cap and deduction, never negative.
    pub satz_ct: Decimal,
    /// The value the Übertragungsnetzbetreiber publish for the year, unhalved.
    pub abzug_ct: Decimal,
    /// The provisions, in the order they apply.
    pub rechtsgrundlage: String,
}

/// Why no rate can be stated. Never a zero payment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeineWeitergabe {
    /// The rule refuses the plant, misses a fact or has no value for the year.
    #[error("no payment after the support can be stated: {0}")]
    Regel(#[from] eeg::Error),
    /// The plant is not an EEG plant.
    #[error("a KWK-Anlage under the KWKG has no § 23b EEG claim")]
    KeineEegAnlage,
}

impl AusgefoerderteAnlage {
    /// The rate for `tag` at the plant's own Jahresmarktwert, before the cap.
    ///
    /// # Errors
    ///
    /// [`KeineWeitergabe`] when the plant has no claim on that day, a fact is
    /// open, or the year's deduction is not published yet.
    pub fn weitergabe(
        &self,
        tag: Date,
        jahresmarktwert_ct: Decimal,
    ) -> Result<Weitergabe, KeineWeitergabe> {
        let mut plant = eeg::Plant::new(
            self.technologie()?,
            eeg::Kilowatt::new(self.leistung_kw)?,
            eeg::Date::try_from(self.inbetriebnahme)?,
        )
        .with_smart_meter(match self.imesys_seit {
            Some(seit) => eeg::SmartMeter::Installed(eeg::Date::try_from(seit)?),
            None => eeg::SmartMeter::None,
        });
        if let Some(anspruch) = self.verguetungsanspruch_ende_2020 {
            plant = plant.with_tariff_on_2020_12_31(anspruch);
        }
        let tag = eeg::Date::try_from(tag)?;
        let satz = plant.post_support_tariff(tag, eeg::Price::ct_per_kwh(jahresmarktwert_ct))?;
        Ok(Weitergabe {
            satz_ct: satz.value().as_ct_per_kwh(),
            abzug_ct: eeg::AnnualDeduction::on(tag)?.amount.as_ct_per_kwh(),
            rechtsgrundlage: satz.basis().to_string(),
        })
    }

    fn technologie(&self) -> Result<eeg::Technology, KeineWeitergabe> {
        use eeg::{Fuel, Solar, Technology as T};
        Ok(match self.erzeugungsart {
            ErzeugungsArt::SolarAufdach
            | ErzeugungsArt::SolarMieterstrom
            | ErzeugungsArt::SolarStecker => T::Solar(Solar::Building {
                full_feed_in: false,
            }),
            ErzeugungsArt::SolarFreiflaeche | ErzeugungsArt::SolarAgriPv => T::Solar(Solar::Other),
            ErzeugungsArt::WindOnshore => T::WindOnshore,
            ErzeugungsArt::WindOffshore => T::WindOffshore,
            ErzeugungsArt::Biomasse | ErzeugungsArt::BiomassHolz => T::Biomass(Fuel::Other),
            ErzeugungsArt::Biogas => T::Biomass(Fuel::Biogas),
            ErzeugungsArt::Biomethan => T::Biomass(Fuel::Biomethane),
            ErzeugungsArt::Klaergas | ErzeugungsArt::Grubengas | ErzeugungsArt::Deponiegas => {
                T::Gas
            }
            ErzeugungsArt::Wasserkraft | ErzeugungsArt::Gezeiten => T::Hydro,
            ErzeugungsArt::Geothermie => T::Geothermal,
            ErzeugungsArt::Kwk => return Err(KeineWeitergabe::KeineEegAnlage),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;
    use time::macros::date;

    fn dach() -> AusgefoerderteAnlage {
        AusgefoerderteAnlage {
            inbetriebnahme: date!(2005 - 06 - 01),
            leistung_kw: dec!(5),
            erzeugungsart: ErzeugungsArt::SolarAufdach,
            verguetungsanspruch_ende_2020: Some(true),
            imesys_seit: None,
        }
    }

    /// The published value for 2026 is 0.228 ct/kWh; with an iMSys, half of it.
    #[test]
    fn the_annual_market_value_less_the_published_deduction() {
        let w = dach().weitergabe(date!(2026 - 03 - 01), dec!(4.5)).unwrap();
        assert_eq!(w.satz_ct, dec!(4.272));
        assert_eq!(w.abzug_ct, dec!(0.228));
        assert!(w.rechtsgrundlage.contains("23b"), "{}", w.rechtsgrundlage);
        let mit = AusgefoerderteAnlage {
            imesys_seit: Some(date!(2025 - 05 - 01)),
            ..dach()
        };
        let w = mit.weitergabe(date!(2026 - 03 - 01), dec!(4.5)).unwrap();
        assert_eq!(w.satz_ct, dec!(4.386));
    }

    #[test]
    fn capped_at_ten_cents_and_never_below_zero() {
        let satz = |ct| {
            dach()
                .weitergabe(date!(2026 - 03 - 01), ct)
                .unwrap()
                .satz_ct
        };
        assert_eq!(satz(dec!(25)), dec!(9.772));
        assert_eq!(satz(dec!(-0.5)), dec!(0));
    }

    /// Each of these is a plant the rule does not pay; none may settle at zero.
    #[test]
    fn a_plant_without_the_claim_is_refused() {
        let faelle = [
            AusgefoerderteAnlage {
                verguetungsanspruch_ende_2020: None,
                ..dach()
            },
            AusgefoerderteAnlage {
                verguetungsanspruch_ende_2020: Some(false),
                ..dach()
            },
            AusgefoerderteAnlage {
                leistung_kw: dec!(100.1),
                ..dach()
            },
            AusgefoerderteAnlage {
                erzeugungsart: ErzeugungsArt::WindOnshore,
                ..dach()
            },
            // Supported until 31.12.2026.
            AusgefoerderteAnlage {
                inbetriebnahme: date!(2006 - 06 - 01),
                ..dach()
            },
        ];
        for f in faelle {
            assert!(
                f.weitergabe(date!(2026 - 03 - 01), dec!(4.5)).is_err(),
                "{f:?}"
            );
        }
        // No deduction is published for 2028, and the claim ends with 2032.
        assert!(dach().weitergabe(date!(2028 - 01 - 01), dec!(4.5)).is_err());
        assert!(dach().weitergabe(date!(2033 - 01 - 01), dec!(4.5)).is_err());
    }
}
