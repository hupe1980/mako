//! §51 EEG — Verringerung des Zahlungsanspruchs bei negativen Preisen.
//!
//! §51 reduces the anzulegender Wert to null for the periods in which the
//! Spotmarktpreis is negative. Two things decide what a plant loses: **which
//! version of §51 governs it**, and how much of its feed-in fell into the
//! qualifying periods. Both live here.
//!
//! ## Commissioning and the awarded tender round
//!
//! Commissioning before 2016 exempts the plant. Otherwise the earlier of
//! commissioning and the awarded Gebotstermin selects the cohort.
//!
//! | Cohort | §51 trigger | kW exemption | §51a extension |
//! |---|---|---|---|
//! | Commissioned before 2016 | never (§100 Abs. 1 Satz 4 EEG 2017) | — | — |
//! | 2016-01-01 – 2020-12-31 | ≥ 6 consecutive hours | Wind < 3 MW · sonstige < 500 kW | none |
//! | 2021-01-01 – 2022-12-31 | ≥ 4 consecutive hours | < 500 kW | ausschreibungspflichtige only |
//! | 2023-01-01 – 2025-02-24 | staged 4-3-2-1 h | < 400 kW | ausschreibungspflichtige only |
//! | ≥ 2025-02-25 | first negative quarter-hour | < 100 kW bis zum Ablauf des iMSys-Jahres · < 2 kW until §85 Abs. 2 Nr. 12 | all plants |
//!
//! Pilotwindenergieanlagen (§3 Nr. 37 EEG 2023) are exempt **up to and including
//! the EEG 2023 Fassung**. The Solarspitzengesetz replaced §51 Abs. 2 wholesale:
//! the Fassung in force since 25.02.2025 exempts only „weniger als 100 Kilowatt"
//! (Nr. 1) and „weniger als 2 Kilowatt" (Nr. 2), and names no plant category.
//!
//! ### Sources
//! - §51 EEG i.d.F. des Solarspitzengesetzes (BGBl. 2025 I Nr. 55), in force 25.02.2025
//! - §51 Abs. 1 EEG 2023 i.d.F. vom 01.01.2023 (staged 4-3-2-1-hour rule)
//! - §51 Abs. 2 EEG 2023 i.d.F. vom 01.01.2023 (400 kW), §51 Abs. 2 EEG 2021 (500 kW)
//! - §51 Abs. 3 Nr. 1/2 EEG 2017 (Wind < 3 MW, sonstige < 500 kW)
//! - §100 Abs. 1 Satz 4 EEG 2017 (§51 first applies to plants from 01.01.2016)
//! - §51a Abs. 1 EEG (Verlängerung des Vergütungszeitraums)
//! - Clearingstelle EEG|KWKG, Häufige Rechtsfrage 264

use crate::technology::ErzeugungsArt;
pub use eeg::{Price, QuarterHour};

/// Inclusive spot-price limit for a zero biogas award (EEG § 51b Satz 1).
pub const BIOGAS_ZERO_AW_LIMIT: Price = Price::ct_per_kwh(Decimal::TWO);
use rust_decimal::{Decimal, dec};
use time::{Date, macros::date};

/// The day the Solarspitzengesetz took effect.
pub const SOLARSPITZENGESETZ_INKRAFTTRETEN: Date = date!(2025 - 02 - 25);

/// Installed capacity below which §51 does not apply until the Bundesnetzagentur
/// has made its Festlegung under §85 Abs. 2 Nr. 12 EEG (§51 Abs. 2 Nr. 2).
///
/// No such Festlegung has been issued, so the exemption is unconditional today.
pub const SECT51_KLEINSTANLAGEN_GRENZE_KW: Decimal = dec!(2);

/// The uplift on the anzulegender Wert for a Bestandsanlage that opts into the
/// Solarspitzengesetz regime: **0,6 ct/kWh** (§100 EEG).
///
/// The operator declares in Textform to the Netzbetreiber that §§ 51 and 51a
/// shall apply, and the declaration takes effect at the earliest at the end of
/// the calendar year in which the plant is fitted with an intelligent metering
/// system. From then on the plant forgoes payment during negative prices and is
/// paid 0,6 ct/kWh more for everything else.
pub const SECT51_OPTIN_ZUSCHLAG_CT_KWH: Decimal = dec!(0.6);

/// When a §100 opt-in declared on `erklaert_am` takes effect.
///
/// The earliest possible date is the **end of the calendar year in which the
/// iMSys is installed** — 1 January of the following year, since a settlement
/// period either lies wholly inside the new regime or wholly outside it. A plant
/// with no iMSys has no effective date at all: the declaration is on file and
/// simply has not started running.
#[must_use]
pub fn optin_wirksam_ab(erklaert_am: Date, imesys_rollout: Option<Date>) -> Option<Date> {
    let imesys = imesys_rollout?;
    let nach_imesys_jahr =
        Date::from_calendar_date(imesys.year() + 1, time::Month::January, 1).ok()?;
    let nach_erklaerung =
        Date::from_calendar_date(erklaert_am.year() + 1, time::Month::January, 1).ok()?;
    Some(nach_imesys_jahr.max(nach_erklaerung))
}

/// § 51 Abs. 2 Nr. 1 EEG — the day the sub-100-kW exemption lapses.
///
/// The exemption covers „Zeiträume **vor dem Ablauf des Kalenderjahres**, in dem
/// die Anlage mit einem intelligenten Messsystem ausgestattet wird", so it runs
/// to the end of the installation year and lapses on 1 January of the year
/// after. A plant with no iMSys keeps it indefinitely and has no such day.
///
/// ```rust
/// use eeg_billing::negativpreis::imesys_befreiung_entfaellt_ab;
/// use time::macros::date;
///
/// // Fitted in March 2026 — exempt for the whole of 2026.
/// assert_eq!(
///     imesys_befreiung_entfaellt_ab(Some(date!(2026 - 03 - 15))),
///     Some(date!(2027 - 01 - 01))
/// );
/// assert_eq!(imesys_befreiung_entfaellt_ab(None), None);
/// ```
#[must_use]
pub fn imesys_befreiung_entfaellt_ab(imesys_rollout: Option<Date>) -> Option<Date> {
    let imesys = imesys_rollout?;
    Date::from_calendar_date(imesys.year() + 1, time::Month::January, 1).ok()
}

/// Whether the § 51 Abs. 2 Nr. 1 sub-100-kW exemption has lapsed for a
/// settlement period beginning on `periodenbeginn`.
///
/// This is what [`NegativpreisRegime::ist_befreit`] takes as `has_imesys`:
/// having an iMSys is not itself the trigger — the turn of the year after it was
/// fitted is. Answers `false` while either date is unknown, which keeps the
/// exemption rather than withholding a payment on a guess.
///
/// ```rust
/// use eeg_billing::negativpreis::imesys_befreiung_entfallen;
/// use time::macros::date;
///
/// let rollout = Some(date!(2026 - 03 - 15));
/// assert!(!imesys_befreiung_entfallen(rollout, Some(date!(2026 - 12 - 01))));
/// assert!(imesys_befreiung_entfallen(rollout, Some(date!(2027 - 01 - 01))));
/// ```
#[must_use]
pub fn imesys_befreiung_entfallen(
    imesys_rollout: Option<Date>,
    periodenbeginn: Option<Date>,
) -> bool {
    match (
        imesys_befreiung_entfaellt_ab(imesys_rollout),
        periodenbeginn,
    ) {
        (Some(ab), Some(periode)) => periode >= ab,
        _ => false,
    }
}

/// Which version of §51 governs a plant.
///
/// Use [`NegativpreisRegime::fuer_periode`] with the awarded bid date for a tender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum NegativpreisRegime {
    /// Inbetriebnahme ≤ 2015-12-31 — §51 never applies (§100 Abs. 1 Satz 4 EEG 2017).
    Keine,
    /// Pre-2021 cohort after the commissioning exemption — §51 EEG 2017: six consecutive hours.
    Eeg2017,
    /// 2021–2022 cohort — §51 EEG 2021: four consecutive hours.
    Eeg2021,
    /// 2023-01-01 – 2025-02-24 cohort — §51 EEG 2023 in its original
    /// form with a staged hour threshold (§ 51 Abs. 1 as at 24 February 2025).
    Eeg2023Gestaffelt,
    /// Cohort from 2025-02-25 — §51 i.d.F. des Solarspitzengesetzes: the
    /// anzulegender Wert falls to null from the **first** negative quarter-hour.
    Solarspitzen,
}

/// Required date evidence for a tender-based § 51 classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MissingTenderDate {
    /// The round that set the tariff is missing.
    #[error("Missing gebotstermin for the awarded tender")]
    BidDate,
    /// The pre-2016 exemption requires physical commissioning.
    #[error("Missing inbetriebnahme for the tender plant")]
    Commissioning,
}

impl NegativpreisRegime {
    /// The §51 version governing a plant in a given billing period.
    ///
    /// `optin_wirksam_ab` is the effective date of a §100 opt-in declaration (see
    /// [`optin_wirksam_ab`]); from that date the plant is under the
    /// Solarspitzengesetz regime whatever its vintage, and earns the
    /// [`SECT51_OPTIN_ZUSCHLAG_CT_KWH`] uplift — once § 100 Abs. 47 EEG 2023 is
    /// approved ([`crate::version::sect100_abs47_anwendbar`]). Until then the
    /// declaration moves nothing and the vintage governs.
    #[must_use]
    pub fn fuer_periode(
        inbetriebnahme: Date,
        bid_date: Option<Date>,
        optin_wirksam_ab: Option<Date>,
        billing_date: Option<Date>,
    ) -> Self {
        Self::fuer_periode_bei(
            inbetriebnahme,
            bid_date,
            optin_wirksam_ab,
            billing_date,
            crate::version::SECT100_ABS47_GENEHMIGT_AB,
        )
    }

    /// [`Self::fuer_periode`] with the § 100 Abs. 47 approval date stated.
    #[must_use]
    pub fn fuer_periode_bei(
        inbetriebnahme: Date,
        bid_date: Option<Date>,
        optin_wirksam_ab: Option<Date>,
        billing_date: Option<Date>,
        abs47_genehmigt_ab: Option<Date>,
    ) -> Self {
        if crate::version::sect100_abs47_anwendbar_ab(abs47_genehmigt_ab, billing_date)
            && let (Some(ab), Some(bd)) = (optin_wirksam_ab, billing_date)
            && bd >= ab
        {
            return Self::Solarspitzen;
        }
        if inbetriebnahme.year() < 2016 {
            return Self::Keine;
        }
        // EEG 2021 § 100 Abs. 1, EEG 2023 § 100 Abs. 1 and 46. The pre-2016
        // exemption uses commissioning alone (EEG 2014 § 24 Abs. 3 Nr. 1).
        let cutoff = bid_date.map_or(inbetriebnahme, |bid| bid.min(inbetriebnahme));
        if cutoff >= SOLARSPITZENGESETZ_INKRAFTTRETEN {
            return Self::Solarspitzen;
        }
        match cutoff.year() {
            ..=2020 => Self::Eeg2017,
            2021..=2022 => Self::Eeg2021,
            _ => Self::Eeg2023Gestaffelt,
        }
    }

    /// The §51 version governing a plant commissioned on `inbetriebnahme`.
    #[must_use]
    pub fn fuer_inbetriebnahme(inbetriebnahme: Date) -> Self {
        Self::fuer_periode(inbetriebnahme, None, None, None)
    }

    /// Minimum qualifying quarter-hours for a run starting in this Berlin delivery year.
    ///
    /// `None` when §51 does not apply to the plant's vintage at all.
    #[must_use]
    pub fn minimum_run_quarters(self, delivery_year: i32) -> Option<usize> {
        match self {
            Self::Keine => None,
            Self::Eeg2017 => Some(24),
            Self::Eeg2021 => Some(16),
            // EEG § 51 Abs. 1 Nr. 1–4, edition of 21 February 2025, p. 83.
            Self::Eeg2023Gestaffelt => Some(match delivery_year {
                ..=2023 => 16,
                2024 | 2025 => 12,
                2026 => 8,
                _ => 4,
            }),
            Self::Solarspitzen => Some(1),
        }
    }

    /// Installed capacity **below** which §51 does not apply.
    ///
    /// `None` when §51 never applies. Under [`Solarspitzen`](Self::Solarspitzen)
    /// the 100-kW figure is transitional — it lapses at the end of the calendar
    /// year in which an iMSys is fitted — which
    /// [`ist_befreit`](Self::ist_befreit) accounts for; the 2-kW floor below it
    /// does not.
    #[must_use]
    pub fn kw_grenze(self, art: Option<ErzeugungsArt>) -> Option<Decimal> {
        match self {
            Self::Keine => None,
            // §51 Abs. 3 Nr. 1 EEG 2017: Wind < 3 MW; Nr. 2: sonstige < 500 kW.
            Self::Eeg2017 => Some(if art.is_some_and(|a| a.is_wind()) {
                dec!(3000)
            } else {
                dec!(500)
            }),
            // EEG 2021 dropped the wind carve-out: 500 kW for everything.
            Self::Eeg2021 => Some(dec!(500)),
            Self::Eeg2023Gestaffelt => Some(dec!(400)),
            Self::Solarspitzen => Some(dec!(100)),
        }
    }

    /// Whether a plant is exempt from §51 on size / technology grounds.
    ///
    /// `leistung_kwp` must be the **aggregated** capacity: §51 Abs. 2 Satz 2
    /// applies §24 to the size test, so §24-linked blocks count as one plant.
    /// A `None` capacity is treated as "large" — an unknown size must not buy an
    /// exemption.
    #[must_use]
    pub fn ist_befreit(
        self,
        leistung_kwp: Option<Decimal>,
        art: Option<ErzeugungsArt>,
        has_imesys: bool,
        ist_pilotwindanlage: bool,
    ) -> bool {
        let Some(grenze) = self.kw_grenze(art) else {
            return true; // §51 does not exist for this vintage
        };
        // Pilotwindenergieanlagen were carved out by the EEG 2021 §51 Abs. 2.
        // The Solarspitzengesetz replaced that Absatz wholesale: the Fassung in
        // force since 25.02.2025 exempts only „weniger als 100 Kilowatt" (Nr. 1)
        // and „weniger als 2 Kilowatt" (Nr. 2), and names no plant category at
        // all. Exempting a pilot turbine under it pays the full anzulegender
        // Wert for quarter-hours the statute values at null.
        if ist_pilotwindanlage && self != Self::Solarspitzen {
            return true;
        }
        let Some(kw) = leistung_kwp else {
            return false;
        };
        if self == Self::Solarspitzen {
            // §51 Abs. 2 Nr. 2: below 2 kW the rule is suspended until the
            // Bundesnetzagentur's §85 Abs. 2 Nr. 12 Festlegung, which does not
            // exist. An iMSys does not lift this one.
            if kw < SECT51_KLEINSTANLAGEN_GRENZE_KW {
                return true;
            }
            // §51 Abs. 2 Nr. 1: the sub-100-kW exemption covers „Zeiträume vor
            // dem Ablauf des Kalenderjahres, in dem die Anlage mit einem
            // intelligenten Messsystem ausgestattet wird" — it survives the
            // installation year and lapses at the turn of the year, which is
            // what `has_imesys` states (see `imesys_befreiung_entfallen`).
            return kw < grenze && !has_imesys;
        }
        kw < grenze
    }

    /// Whether §51a extends the Vergütungszeitraum for the lost quarter-hours.
    ///
    /// Before the Solarspitzengesetz the extension existed only for
    /// ausschreibungspflichtige Anlagen; it now covers every plant §51 reduces.
    #[must_use]
    pub fn verlaengerungsanspruch(self, ist_ausschreibungspflichtig: bool) -> bool {
        match self {
            Self::Keine | Self::Eeg2017 => false,
            Self::Eeg2021 | Self::Eeg2023Gestaffelt => ist_ausschreibungspflichtig,
            Self::Solarspitzen => true,
        }
    }

    /// Short label for audit positions and operator-facing explanations.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Keine => "§51 nicht anwendbar (Inbetriebnahme vor 2016)",
            Self::Eeg2017 => "§51 EEG 2017 (6-Stunden-Regel)",
            Self::Eeg2021 => "§51 EEG 2021 (4-Stunden-Regel)",
            Self::Eeg2023Gestaffelt => "§51 EEG 2023 (nach Lieferjahr gestaffelt)",
            Self::Solarspitzen => "§51 EEG i.d.F. Solarspitzengesetz (ab erster Viertelstunde)",
        }
    }
}

/// One quarter-hour of feed-in overlaid with its day-ahead spot price.
#[derive(Debug, Clone, Copy)]
pub struct NegativpreisInterval {
    /// Interval start on the quarter-hour grid.
    pub start: QuarterHour,
    /// Feed-in (Einspeisung) energy in this quarter-hour, kWh.
    pub feed_in_kwh: Decimal,
    /// Day-ahead price for the delivery interval.
    pub spot_price: Price,
}

/// Result of the §51 overlay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NegativpreisResult {
    /// Feed-in kWh in qualifying negative-price intervals — feeds
    /// `SettleInput.kwh_during_negative_epex` (§51 reduction).
    pub kwh_during_negative: Decimal,
    /// Count of qualifying quarter-hours — feeds
    /// `SettleInput.negative_price_quarter_hours` (§51a extension accrual).
    pub negative_quarter_hours: u64,
}

/// Evidence or arithmetic that prevents determination of the automatic § 51 figures.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OverlayError {
    /// The hourly cohort has no observations.
    #[error("Missing hourly price evidence")]
    Empty,
    /// The supplied quarters cannot form consecutive complete calendar hours.
    #[error("Incomplete calendar hour or nonconsecutive quarters at {0}")]
    IncompleteHour(QuarterHour),
    /// The supplied series ends before the run can be classified.
    #[error("Adjacent hourly prices needed to classify the negative run at {0}")]
    OpenRun(QuarterHour),
    /// The exact calculation exceeds the supported numeric range.
    #[error("Exact settlement arithmetic exceeds the supported range at {0}")]
    OutOfRange(QuarterHour),
}

impl NegativpreisResult {
    fn include(&mut self, interval: &NegativpreisInterval) -> Result<(), OverlayError> {
        self.kwh_during_negative = self
            .kwh_during_negative
            .checked_add(interval.feed_in_kwh.max(Decimal::ZERO))
            .ok_or(OverlayError::OutOfRange(interval.start))?;
        self.negative_quarter_hours += 1;
        Ok(())
    }
}

/// EEG § 100 Abs. 45 Satz 2 (working text of 21 February 2025, p. 133):
/// comparing the exact sum with zero preserves the sign of the four-price mean.
fn negative_hour(start: QuarterHour, prices: [Price; 4]) -> Result<bool, OverlayError> {
    let prices = prices.map(|price| price.as_ct_per_kwh());
    let scale = prices.iter().map(Decimal::scale).max().unwrap_or(0);
    let sum = prices
        .iter()
        .try_fold(0i128, |sum, price| {
            let factor = 10i128.pow(scale - price.scale());
            sum.checked_add(price.mantissa().checked_mul(factor)?)
        })
        .ok_or(OverlayError::OutOfRange(start))?;
    Ok(sum < 0)
}

/// Derive raw § 51 figures from sorted, priced feed-in quarters before plant exemptions.
///
/// # Errors
/// Hourly cohorts require whole consecutive clock hours and enough prices to
/// decide a run at either edge. Arithmetic outside the supported range is refused.
#[must_use = "Use the calculated figures or handle the missing evidence"]
pub fn derive_negativpreis(
    intervals: &[NegativpreisInterval],
    regime: NegativpreisRegime,
) -> Result<NegativpreisResult, OverlayError> {
    derive_negativpreis_with_context(intervals, regime, |_| None)
}

/// Classify metered quarters using adjacent prices only to decide runs at either edge.
///
/// The lookup returns one unambiguous price for the requested quarter. Only
/// `intervals` contribute energy and quarter-hours to the result.
///
/// # Errors
/// Returns an evidence error when the supplied quarters cannot decide the result.
#[must_use = "Use the calculated figures or handle the missing evidence"]
pub fn derive_negativpreis_with_context(
    intervals: &[NegativpreisInterval],
    regime: NegativpreisRegime,
    adjacent_price: impl Fn(QuarterHour) -> Option<Price>,
) -> Result<NegativpreisResult, OverlayError> {
    let mut result = NegativpreisResult::default();
    match regime {
        NegativpreisRegime::Keine => return Ok(result),
        NegativpreisRegime::Solarspitzen => {
            for interval in intervals.iter().filter(|iv| iv.spot_price < Price::ZERO) {
                result.include(interval)?;
            }
            return Ok(result);
        }
        _ => {}
    }

    let first = intervals.first().ok_or(OverlayError::Empty)?.start;
    if first.unix_seconds().rem_euclid(3600) != 0 {
        return Err(OverlayError::IncompleteHour(first));
    }
    if let Some(pair) = intervals
        .windows(2)
        .find(|pair| pair[0].start.next() != pair[1].start)
    {
        return Err(OverlayError::IncompleteHour(pair[0].start.next()));
    }
    let (hours, trailing) = intervals.as_chunks::<4>();
    if let Some(partial) = trailing.first() {
        return Err(OverlayError::IncompleteHour(partial.start));
    }

    let mut run_start = 0;
    for (index, hour) in hours.iter().enumerate() {
        if negative_hour(hour[0].start, hour.map(|iv| iv.spot_price))? {
            continue;
        }
        count_hourly_run(
            intervals,
            regime,
            run_start,
            index * 4,
            &adjacent_price,
            &mut result,
        )?;
        run_start = (index + 1) * 4;
    }
    count_hourly_run(
        intervals,
        regime,
        run_start,
        intervals.len(),
        &adjacent_price,
        &mut result,
    )?;
    Ok(result)
}

fn count_hourly_run(
    intervals: &[NegativpreisInterval],
    regime: NegativpreisRegime,
    start: usize,
    end: usize,
    adjacent_price: &impl Fn(QuarterHour) -> Option<Price>,
    result: &mut NegativpreisResult,
) -> Result<(), OverlayError> {
    let run = &intervals[start..end];
    let Some(first) = run.first() else {
        return Ok(());
    };
    let mut first_hour = first.start;
    let mut quarters = run.len();
    let qualifies = |first: QuarterHour, count| {
        regime
            .minimum_run_quarters(first.berlin_date().year())
            .is_some_and(|minimum| count >= minimum)
    };
    let mut missing = false;
    // Once the observed run qualifies, an earlier December hour can raise
    // the staged minimum by at most that same hour.
    for (open, mut seconds, step) in [
        (start == 0, first.start.unix_seconds() - 3600, -3600),
        (
            end == intervals.len(),
            intervals[end - 1].start.unix_seconds() + 900,
            3600,
        ),
    ] {
        while open && !qualifies(first_hour, quarters) {
            let Ok(hour) = QuarterHour::from_unix_seconds(seconds) else {
                missing = true;
                break;
            };
            let [Some(a), Some(b), Some(c), Some(d)] =
                [0, 1, 2, 3].map(|i| adjacent_price(hour + i))
            else {
                missing = true;
                break;
            };
            if !negative_hour(hour, [a, b, c, d])? {
                break;
            }
            first_hour = first_hour.min(hour);
            quarters += 4;
            seconds += step;
        }
    }
    if qualifies(first_hour, quarters) {
        for interval in run {
            result.include(interval)?;
        }
    } else if missing {
        return Err(OverlayError::OpenRun(first.start));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn qh(n: i64, kwh: &str, neg: bool) -> NegativpreisInterval {
        NegativpreisInterval {
            start: QuarterHour::try_from(datetime!(2026-06-01 00:00 UTC)).unwrap() + n,
            feed_in_kwh: kwh.parse::<Decimal>().unwrap(),
            spot_price: Price::ct_per_kwh(if neg { dec!(-1) } else { dec!(1) }),
        }
    }

    #[test]
    fn tender_cutovers_use_the_awarded_round_and_keep_the_commissioning_exemption() {
        use NegativpreisRegime as R;
        let online = date!(2025 - 06 - 01);
        for (commissioned, bid, expected) in [
            (date!(2015 - 12 - 31), online, R::Keine),
            (date!(2016 - 01 - 01), date!(2015 - 12 - 31), R::Eeg2017),
            (online, date!(2020 - 12 - 31), R::Eeg2017),
            (online, date!(2021 - 01 - 01), R::Eeg2021),
            (online, date!(2022 - 12 - 31), R::Eeg2021),
            (online, date!(2023 - 01 - 01), R::Eeg2023Gestaffelt),
            (online, date!(2025 - 02 - 24), R::Eeg2023Gestaffelt),
            (online, date!(2025 - 02 - 25), R::Solarspitzen),
            (date!(2022 - 12 - 31), online, R::Eeg2021),
        ] {
            assert_eq!(
                R::fuer_periode(commissioned, Some(bid), None, None),
                expected,
                "{commissioned} / {bid}"
            );
        }
    }

    #[test]
    fn the_solarspitzengesetz_boundary_is_a_date_not_a_year() {
        assert_eq!(
            NegativpreisRegime::fuer_inbetriebnahme(date!(2025 - 02 - 24)),
            NegativpreisRegime::Eeg2023Gestaffelt
        );
        assert_eq!(
            NegativpreisRegime::fuer_inbetriebnahme(date!(2025 - 02 - 25)),
            NegativpreisRegime::Solarspitzen
        );
    }

    #[test]
    fn regime_boundaries_follow_the_clearingstelle_table() {
        for (ibn, want) in [
            (date!(2015 - 12 - 31), NegativpreisRegime::Keine),
            (date!(2016 - 01 - 01), NegativpreisRegime::Eeg2017),
            (date!(2020 - 12 - 31), NegativpreisRegime::Eeg2017),
            (date!(2021 - 01 - 01), NegativpreisRegime::Eeg2021),
            (date!(2022 - 12 - 31), NegativpreisRegime::Eeg2021),
            (date!(2023 - 01 - 01), NegativpreisRegime::Eeg2023Gestaffelt),
            (date!(2024 - 01 - 01), NegativpreisRegime::Eeg2023Gestaffelt),
            (date!(2026 - 06 - 01), NegativpreisRegime::Solarspitzen),
        ] {
            assert_eq!(
                NegativpreisRegime::fuer_inbetriebnahme(ibn),
                want,
                "Inbetriebnahme {ibn}"
            );
        }
    }

    #[test]
    fn solarspitzen_counts_a_single_quarter_hour() {
        let ivs = [qh(0, "10", false), qh(1, "12", true), qh(2, "8", false)];
        let r = derive_negativpreis(&ivs, NegativpreisRegime::Solarspitzen).unwrap();
        assert_eq!(r.kwh_during_negative, dec!(12));
        assert_eq!(r.negative_quarter_hours, 1);
    }

    #[test]
    fn staged_threshold_follows_the_berlin_year_of_the_run() {
        let regime = NegativpreisRegime::fuer_inbetriebnahme(date!(2023 - 01 - 01));
        for (start, minimum) in [
            (datetime!(2023-06-01 00:00 UTC), 16),
            (datetime!(2024-06-01 00:00 UTC), 12),
            (datetime!(2025-12-31 22:00 UTC), 12),
            (datetime!(2025-12-31 23:00 UTC), 8),
            (datetime!(2026-12-31 23:00 UTC), 4),
        ] {
            let first = QuarterHour::try_from(start).unwrap();
            let mut intervals: Vec<_> = (-4..minimum + 4)
                .map(|n| NegativpreisInterval {
                    start: first + n,
                    feed_in_kwh: dec!(5),
                    spot_price: Price::ct_per_kwh(if (0..minimum).contains(&n) {
                        dec!(-1)
                    } else {
                        dec!(1)
                    }),
                })
                .collect();
            let result = derive_negativpreis(&intervals, regime).unwrap();
            let last_negative_hour = intervals.len() - 8;
            for iv in &mut intervals[last_negative_hour..last_negative_hour + 4] {
                iv.spot_price = Price::ZERO;
            }
            assert_eq!(
                derive_negativpreis(&intervals, regime).unwrap(),
                NegativpreisResult::default(),
                "{start}"
            );
            assert_eq!(result.negative_quarter_hours, minimum as u64, "{start}");
            assert_eq!(
                result.kwh_during_negative,
                Decimal::from(minimum) * dec!(5),
                "{start}"
            );
        }
    }

    #[test]
    fn separate_runs_in_one_series_use_their_own_delivery_years() {
        let start = QuarterHour::try_from(datetime!(2025-12-31 20:00 UTC)).unwrap();
        let intervals: Vec<_> = (-4..20)
            .map(|n| NegativpreisInterval {
                start: start + n,
                feed_in_kwh: dec!(5),
                spot_price: Price::ct_per_kwh(if n < 0 || (8..12).contains(&n) {
                    dec!(1)
                } else {
                    dec!(-1)
                }),
            })
            .collect();
        let result =
            derive_negativpreis(&intervals, NegativpreisRegime::Eeg2023Gestaffelt).unwrap();
        assert_eq!(result.negative_quarter_hours, 8);
        assert_eq!(result.kwh_during_negative, dec!(40));
    }

    #[test]
    fn eeg2021_requires_four_consecutive_hours() {
        let short: Vec<_> = (0..8).map(|n| qh(n, "5", true)).collect();
        assert_eq!(
            derive_negativpreis(&short, NegativpreisRegime::Eeg2021),
            Err(OverlayError::OpenRun(short[0].start))
        );
        let long: Vec<_> = (0..16).map(|n| qh(n, "5", true)).collect();
        assert_eq!(
            derive_negativpreis(&long, NegativpreisRegime::Eeg2021)
                .unwrap()
                .kwh_during_negative,
            dec!(80)
        );
    }

    #[test]
    fn settling_each_side_of_new_year_counts_only_its_metered_quarters() {
        let january = QuarterHour::try_from(datetime!(2025-12-31 23:00 UTC)).unwrap();
        let regime = NegativpreisRegime::Eeg2023Gestaffelt;
        for (negative_start, expected_quarters) in [(-8, 12), (-4, 0)] {
            let intervals: Vec<_> = (-12..8)
                .map(|i| NegativpreisInterval {
                    start: january + i,
                    spot_price: Price::ct_per_kwh(if (negative_start..4).contains(&i) {
                        dec!(-1)
                    } else {
                        dec!(0)
                    }),
                    feed_in_kwh: if i < 0 { dec!(2) } else { dec!(3) },
                })
                .collect();
            let price_at = |at| {
                intervals
                    .iter()
                    .find(|iv| iv.start == at)
                    .map(|iv| iv.spot_price)
            };
            let whole = derive_negativpreis(&intervals, regime).unwrap();
            let december =
                derive_negativpreis_with_context(&intervals[..12], regime, price_at).unwrap();
            let january =
                derive_negativpreis_with_context(&intervals[12..], regime, price_at).unwrap();
            assert_eq!(whole.negative_quarter_hours, expected_quarters);
            assert_eq!(
                december.negative_quarter_hours + january.negative_quarter_hours,
                expected_quarters
            );
            assert_eq!(
                december.kwh_during_negative + january.kwh_during_negative,
                whole.kwh_during_negative
            );
            if expected_quarters > 0 {
                assert_eq!(
                    (
                        december.negative_quarter_hours,
                        december.kwh_during_negative
                    ),
                    (8, dec!(16))
                );
                assert_eq!(
                    (january.negative_quarter_hours, january.kwh_during_negative),
                    (4, dec!(12))
                );
            }
        }
    }

    #[test]
    fn incomplete_clock_hours_cannot_produce_a_total() {
        let intervals: Vec<_> = (0..12).map(|n| qh(n, "5", true)).collect();
        let regime = NegativpreisRegime::Eeg2021;
        for partial in [&intervals[1..9], &intervals[..11]] {
            assert!(matches!(
                derive_negativpreis(partial, regime),
                Err(OverlayError::IncompleteHour(_))
            ));
        }
        let mut gap = intervals;
        gap.drain(4..8);
        assert!(matches!(
            derive_negativpreis(&gap, regime),
            Err(OverlayError::IncompleteHour(_))
        ));
    }

    #[test]
    fn hourly_means_use_all_four_prices_and_preserve_both_autumn_hours() {
        let start = QuarterHour::try_from(datetime!(2026-10-25 00:00 UTC)).unwrap();
        let prices = [
            dec!(-0.02),
            dec!(-0.01),
            dec!(0.01),
            dec!(0.01),
            dec!(0.01),
            dec!(0.02),
            dec!(-0.01),
            dec!(-0.03),
            dec!(-0.03),
            dec!(0.01),
            dec!(0.01),
            dec!(0.01),
        ];
        let intervals: Vec<_> = prices
            .into_iter()
            .enumerate()
            .map(|(n, price)| NegativpreisInterval {
                start: start + i64::try_from(n).unwrap(),
                feed_in_kwh: Decimal::from(n + 1),
                spot_price: Price::ct_per_kwh(price),
            })
            .collect();
        let r = derive_negativpreis(&intervals, NegativpreisRegime::Eeg2023Gestaffelt).unwrap();
        assert_eq!(
            (r.negative_quarter_hours, r.kwh_during_negative),
            (8, dec!(36))
        );
        let r = derive_negativpreis(&intervals, NegativpreisRegime::Solarspitzen).unwrap();
        assert_eq!(
            (r.negative_quarter_hours, r.kwh_during_negative),
            (5, dec!(27))
        );
    }

    #[test]
    fn unsupported_precision_or_kwh_total_is_an_error() {
        let mut hour = [
            qh(0, "1", true),
            qh(1, "1", true),
            qh(2, "1", true),
            qh(3, "1", true),
        ];
        hour[0].spot_price = Price::ct_per_kwh(Decimal::MAX);
        hour[1].spot_price = Price::ct_per_kwh(Decimal::new(1, 28));
        assert_eq!(
            derive_negativpreis(&hour, NegativpreisRegime::Eeg2021),
            Err(OverlayError::OutOfRange(hour[0].start))
        );
        hour[2].feed_in_kwh = Decimal::MAX;
        assert_eq!(
            derive_negativpreis(&hour, NegativpreisRegime::Solarspitzen),
            Err(OverlayError::OutOfRange(hour[3].start))
        );
    }

    #[test]
    fn negative_feed_in_is_floored() {
        let ivs = [qh(0, "-3", true)];
        assert_eq!(
            derive_negativpreis(&ivs, NegativpreisRegime::Solarspitzen)
                .unwrap()
                .kwh_during_negative,
            dec!(0)
        );
    }

    /// The original EEG 2023 §51 Abs. 2 exempts at **400 kW**; the
    /// post-Solarspitzengesetz 100 kW would reduce plants the statute exempts.
    #[test]
    fn the_original_eeg2023_exemption_is_400_kw() {
        let regime = NegativpreisRegime::fuer_inbetriebnahme(date!(2024 - 03 - 01));
        assert!(regime.ist_befreit(Some(dec!(399)), None, true, false));
        assert!(!regime.ist_befreit(Some(dec!(400)), None, false, false));
    }

    #[test]
    fn solarspitzen_exemptions_are_layered() {
        let r = NegativpreisRegime::Solarspitzen;
        // < 2 kW: exempt until the §85 Abs. 2 Nr. 12 Festlegung, iMSys or not.
        assert!(r.ist_befreit(Some(dec!(1.5)), None, true, false));
        // < 100 kW without iMSys: exempt.
        assert!(r.ist_befreit(Some(dec!(30)), None, false, false));
        // < 100 kW with iMSys: the exemption lapses.
        assert!(!r.ist_befreit(Some(dec!(30)), None, true, false));
        // ≥ 100 kW: never exempt.
        assert!(!r.ist_befreit(Some(dec!(100)), None, false, false));
    }

    #[test]
    fn eeg2017_keeps_the_wind_carve_out() {
        let r = NegativpreisRegime::Eeg2017;
        assert!(r.ist_befreit(
            Some(dec!(2999)),
            Some(ErzeugungsArt::WindOnshore),
            false,
            false
        ));
        assert!(!r.ist_befreit(
            Some(dec!(600)),
            Some(ErzeugungsArt::SolarAufdach),
            false,
            false
        ));
    }

    /// The Pilotwind carve-out ends with the EEG 2023 Fassung.
    ///
    /// § 51 Abs. 2 EEG i.d.F. des Solarspitzengesetzes exempts exactly two
    /// categories — „weniger als 100 Kilowatt" (Nr. 1) and „weniger als 2
    /// Kilowatt" (Nr. 2) — and names no plant type at all. Exempting a 5 MW
    /// pilot turbine under it pays the full anzulegender Wert for every
    /// negative-price quarter-hour the statute values at null.
    #[test]
    fn a_pilotwindanlage_is_exempt_up_to_eeg2023_and_in_scope_after_it() {
        for r in [
            NegativpreisRegime::Eeg2017,
            NegativpreisRegime::Eeg2021,
            NegativpreisRegime::Eeg2023Gestaffelt,
        ] {
            assert!(
                r.ist_befreit(
                    Some(dec!(5000)),
                    Some(ErzeugungsArt::WindOnshore),
                    true,
                    true
                ),
                "{r:?} carried the §3 Nr. 37 carve-out"
            );
        }
        assert!(
            !NegativpreisRegime::Solarspitzen.ist_befreit(
                Some(dec!(5000)),
                Some(ErzeugungsArt::WindOnshore),
                true,
                true
            ),
            "§51 Abs. 2 i.d.F. des Solarspitzengesetzes names only the 100 kW \
             and 2 kW thresholds — a 5 MW pilot turbine is in scope"
        );
    }

    /// An unknown capacity must not buy an exemption.
    #[test]
    fn unknown_capacity_is_not_exempt() {
        assert!(!NegativpreisRegime::Solarspitzen.ist_befreit(None, None, false, false));
    }

    /// §100 opt-in — a Bestandsanlage moves to the Solarspitzengesetz regime, but
    /// only from the turn of the year after its iMSys was installed.
    #[test]
    fn the_optin_takes_effect_at_the_year_end_after_the_imsys() {
        assert_eq!(
            optin_wirksam_ab(date!(2026 - 03 - 01), Some(date!(2026 - 09 - 01))),
            Some(date!(2027 - 01 - 01))
        );
        // Declared long after the iMSys: the declaration is the later of the two.
        assert_eq!(
            optin_wirksam_ab(date!(2028 - 05 - 01), Some(date!(2026 - 09 - 01))),
            Some(date!(2029 - 01 - 01))
        );
        // No iMSys, no effective date — the declaration is on file and idle.
        assert_eq!(optin_wirksam_ab(date!(2026 - 03 - 01), None), None);
    }

    /// Once § 100 Abs. 47 is approved, an effective declaration moves the
    /// plant to §§ 51/51a; the approval date here stands in for the
    /// Commission's decision.
    #[test]
    fn an_effective_optin_moves_a_bestandsanlage_to_the_new_regime() {
        let ibn = date!(2019 - 06 - 01);
        let ab = Some(date!(2027 - 01 - 01));
        let genehmigt = Some(date!(2026 - 06 - 01));
        assert_eq!(
            NegativpreisRegime::fuer_periode_bei(
                ibn,
                None,
                ab,
                Some(date!(2026 - 12 - 01)),
                genehmigt
            ),
            NegativpreisRegime::Eeg2017,
            "before the effective date the old regime still governs"
        );
        assert_eq!(
            NegativpreisRegime::fuer_periode_bei(
                ibn,
                None,
                ab,
                Some(date!(2027 - 01 - 01)),
                genehmigt
            ),
            NegativpreisRegime::Solarspitzen
        );
        assert_eq!(
            NegativpreisRegime::fuer_periode_bei(
                ibn,
                None,
                None,
                Some(date!(2030 - 01 - 01)),
                genehmigt
            ),
            NegativpreisRegime::Eeg2017,
            "without a declaration the vintage governs for the whole Förderdauer"
        );
    }

    /// § 101 Abs. 1 S. 1 EEG 2023: without the Commission's approval of
    /// § 100 Abs. 47 an effective declaration leaves the plant on its own rule.
    #[test]
    fn without_the_abs47_approval_the_vintage_governs() {
        let ibn = date!(2019 - 06 - 01);
        let ab = Some(date!(2027 - 01 - 01));
        assert_eq!(
            NegativpreisRegime::fuer_periode(ibn, None, ab, Some(date!(2027 - 06 - 01))),
            NegativpreisRegime::Eeg2017
        );
        assert_eq!(
            NegativpreisRegime::fuer_periode_bei(ibn, None, ab, Some(date!(2027 - 06 - 01)), None),
            NegativpreisRegime::Eeg2017
        );
    }

    #[test]
    fn sect51a_extension_predates_solarspitzen_only_for_auction_plants() {
        let staffel = NegativpreisRegime::Eeg2023Gestaffelt;
        assert!(staffel.verlaengerungsanspruch(true));
        assert!(!staffel.verlaengerungsanspruch(false));
        assert!(NegativpreisRegime::Solarspitzen.verlaengerungsanspruch(false));
        assert!(!NegativpreisRegime::Eeg2017.verlaengerungsanspruch(true));
    }
}
