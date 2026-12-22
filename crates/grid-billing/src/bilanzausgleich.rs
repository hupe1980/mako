//! Redispatch without bilanzieller Ausgleich in the Verteilernetz: BNetzA
//! Festlegung **BK8-26-001-A** (Beschluss 10.12.2026).
//!
//! In the Prognosemodell the Verteilernetzbetreiber (VNB) does not balance a
//! measure, so the plant's Bilanzkreisverantwortlicher does. Three figures
//! follow, and each is a function here:
//!
//! | Function | Rule | Tenorziffer |
//! |---|---|---|
//! | [`aufwendungsersatz`] | what the VNB pays the Anlagenbetreiber | 1, 2 (S. 2–3) |
//! | [`quartalswerte`] | the quarter's Ausfallarbeit, and the share with a timely Vorab-Information | 3.3, 4 (S. 4–5) |
//! | [`kostenanerkennung`] | how much of the payment the Erlösobergrenze recognises | 3.4, 3.5 (S. 4) |
//!
//! ```text
//! Mischpreis        = 72,5 % × ID-AEP + 27,5 % × reBAP            (Tz. 2.3)
//! Aufwendungsersatz = Σ Ausfallarbeit × (Mischpreis + 1,35 €/MWh)  (Tz. 2.2, 2.6)
//! ```
//!
//! The § 13a Abs. 2 EnWG compensation ([`crate::redispatch`]) is a separate
//! claim beside this one (Rn. 111, S. 32).
//!
//! # Negative measures only
//!
//! Tz. 2.4 applies the *Mischpreis* with its sign, so a negative price turns
//! the payment round; the Pauschale is a „pauschalen Aufschlag" on it (Rn. 125,
//! S. 35) and stays an addition. BilAReM counts the Mehrarbeit of a *positive*
//! measure as negative Ausfallarbeit, and there the ruling is silent: Tz. 2.2
//! read literally would charge the operator the Pauschale for a cost it bore. A negative
//! Ausfallarbeit is therefore refused rather than settled on a reading the text
//! does not state.

use std::collections::BTreeSet;

use bilarem::balancing::{Prices, reimbursement};
use bilarem::{QuarterHour, deadlines::FORECAST_PRE_INFORMATION};
use billing::Rounding::HalfAwayFromZero;
use jiff::Timestamp;
use rust_decimal::{Decimal, dec};
use serde::{Deserialize, Serialize};
use time::{Date, Month};

use crate::{EuroAmount, error::BillingError};

/// Overheadkosten-Pauschale in EUR/MWh (Tz. 2.6, S. 3); the Mischpreis and the
/// amount per quarter hour are `bilarem::balancing`'s.
pub use bilarem::balancing::OVERHEAD_EUR_MWH as OVERHEADKOSTEN_EUR_MWH;
/// Toleranzschwelle: the late share that costs the VNB nothing (Tz. 3.4, S. 4).
pub const TOLERANZSCHWELLE: Decimal = dec!(0.20);
/// Selbstbehalt in EUR/MWh on the volume above the Toleranzschwelle (Tz. 3.4, S. 4).
pub const SELBSTBEHALT_EUR_MWH: Decimal = dec!(3.90);
/// The first calendar year the Selbstbehalt applies to (Tz. 5, S. 5).
pub const SELBSTBEHALT_AB_JAHR: i16 = 2028;
/// Below this own Ausfallarbeit a quarter need not be published (Tz. 4 Satz 6, S. 5).
pub const VEROEFFENTLICHUNG_AB_MWH: Decimal = dec!(10000);
/// First calendar year of the Festlegung: Bekanntgabe 01.01.2027 (Tz. 6 Satz 2, S. 5).
pub const ERSTES_JAHR: i16 = 2027;
/// Last calendar year: „bis zum 31.12.2031 befristet" (Tz. 6 Satz 3, S. 5).
pub const LETZTES_JAHR: i16 = 2031;

fn refuse(reason: impl Into<String>) -> BillingError {
    BillingError::InvalidInput {
        reason: reason.into(),
    }
}

/// bilarem refuses only an overflow or a quarter hour outside 2027–2031, which
/// [`im_geltungszeitraum`] has already refused; either way nothing is settled.
fn bilarem_err(e: bilarem::Error) -> BillingError {
    match e {
        bilarem::Error::Overflow { .. } => overflow(None),
        other => refuse(other.to_string()),
    }
}

const fn overflow(input_value: Option<Decimal>) -> BillingError {
    BillingError::MonetaryOverflow { input_value }
}

fn im_geltungszeitraum(jahr: i16) -> Result<(), BillingError> {
    if (ERSTES_JAHR..=LETZTES_JAHR).contains(&jahr) {
        return Ok(());
    }
    Err(refuse(format!(
        "{jahr} lies outside BK8-26-001-A, which applies from 01.01.2027 to 31.12.2031 (Tz. 6)"
    )))
}

fn add(a: Decimal, b: Decimal) -> Result<Decimal, BillingError> {
    a.checked_add(b).ok_or(overflow(Some(a)))
}

fn mul(a: Decimal, b: Decimal) -> Result<Decimal, BillingError> {
    a.checked_mul(b).ok_or(overflow(Some(a)))
}

/// Round a finished sum to the cent. The ruling states no rounding, so nothing
/// is rounded before the total.
fn cents(value: Decimal) -> Result<Decimal, BillingError> {
    let rounded = HalfAwayFromZero.round(value, 2);
    EuroAmount::from_decimal(rounded).map_err(|_| overflow(Some(value)))?;
    Ok(rounded)
}

/// The first few entries of a refusal's list and how many follow.
fn liste(items: &[String]) -> String {
    let head = items.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    match items.len().saturating_sub(5) {
        0 => head,
        rest => format!("{head} and {rest} more"),
    }
}

// ── Aufwendungsersatz (Tz. 1, 2) ──────────────────────────────────────────────

/// The facts that decide whether the Festlegung covers a plant (Tz. 1, S. 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts of Tz. 1"
)]
pub struct Anwendungsbereich {
    /// Connected to an Elektrizitätsverteilernetz (Tz. 1.1).
    pub am_verteilernetz: bool,
    /// The VNB balances the measure itself, i.e. the plant is in the
    /// Planwertmodell (Tz. 1.1; Rn. 93, S. 27).
    pub bilanzieller_ausgleich_durch_vnb: bool,
    /// The ÜNB markets the power under § 19 Abs. 1 Nr. 2 EEG (Tz. 1.2).
    pub vermarktung_durch_uenb: bool,
    /// Connected to the 16,7-Hz-Bahnstromnetz only (Rn. 94, S. 27).
    pub nur_bahnstromnetz: bool,
}

impl Anwendungsbereich {
    /// Refuses a plant the Festlegung does not cover.
    ///
    /// # Errors
    ///
    /// [`BillingError::InvalidInput`] naming the Tenorziffer that excludes it.
    pub fn pruefen(self) -> Result<(), BillingError> {
        let grund = if !self.am_verteilernetz {
            "the plant is not connected to an Elektrizitätsverteilernetz (Tz. 1.1)"
        } else if self.bilanzieller_ausgleich_durch_vnb {
            "the VNB performs the bilanzieller Ausgleich itself (Tz. 1.1)"
        } else if self.vermarktung_durch_uenb {
            "the ÜNB markets the power under § 19 Abs. 1 Nr. 2 EEG (Tz. 1.2)"
        } else if self.nur_bahnstromnetz {
            "the plant is connected to the 16,7-Hz-Bahnstromnetz only (Rn. 94)"
        } else {
            return Ok(());
        };
        Err(refuse(format!("BK8-26-001-A does not apply: {grund}")))
    }
}

/// Which intraday index a price is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IntradayIndex {
    /// Index Ausgleichsenergiepreis, the rule (Tz. 2.3).
    IdAep,
    /// The ID1, stated by the caller to stand in because the trading volume
    /// yielded no ID-AEP for the quarter hour (Rn. 107, S. 30). An ID-AEP not
    /// yet at hand is a missing price, not this case.
    Id1WeilIdAepNichtBestimmbar,
}

/// The intraday price of one quarter hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntradayPreis {
    /// The index the price is taken from.
    pub index: IntradayIndex,
    /// The price in EUR/MWh, signed.
    pub eur_mwh: Decimal,
}

/// One quarter hour of a measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viertelstunde {
    /// Start of the quarter hour.
    pub beginn: QuarterHour,
    /// Ausfallarbeit in kWh, net of marktbedingte Abregelungen reported before
    /// this quarter hour began and of Nichtbeanspruchbarkeiten (Tz. 2.5).
    pub ausfallarbeit_kwh: Decimal,
    /// The intraday price; `None` refuses the settlement.
    pub intraday: Option<IntradayPreis>,
    /// The reBAP in EUR/MWh, signed; `None` refuses the settlement.
    pub rebap_eur_mwh: Option<Decimal>,
}

/// One settled quarter hour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AbgerechneteViertelstunde {
    /// Start of the quarter hour.
    pub beginn: QuarterHour,
    /// Ausfallarbeit in MWh.
    pub ausfallarbeit_mwh: Decimal,
    /// The index the intraday share rests on.
    pub index: IntradayIndex,
    /// Mischpreis in EUR/MWh, without the Pauschale.
    pub mischpreis_eur_mwh: Decimal,
    /// `Ausfallarbeit × (Mischpreis + Pauschale)`, unrounded.
    pub betrag_eur: Decimal,
}

/// The Aufwendungsersatz of the settled quarter hours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Aufwendungsersatz {
    /// Total Ausfallarbeit in MWh.
    pub ausfallarbeit_mwh: Decimal,
    /// The Mischpreis component, unrounded.
    pub mischpreis_eur: Decimal,
    /// The Pauschale component, unrounded.
    pub overheadkosten_eur: Decimal,
    /// The payment, rounded kaufmännisch to the cent. Positive: the VNB pays
    /// the Anlagenbetreiber; negative: the Anlagenbetreiber pays the VNB (Tz. 2.4).
    pub betrag_eur: Decimal,
    /// The quarter hours in time order.
    pub viertelstunden: Vec<AbgerechneteViertelstunde>,
}

/// The Aufwendungsersatz for the quarter hours of one plant (Tz. 2, S. 2–3).
///
/// # Errors
///
/// [`BillingError::InvalidInput`] outside the scope or the period of the
/// Festlegung, without quarter hours, for a quarter hour given twice or with
/// negative Ausfallarbeit, and for a missing price, naming the quarter hours;
/// [`BillingError::MonetaryOverflow`] beyond the representable amount.
pub fn aufwendungsersatz(
    bereich: Anwendungsbereich,
    viertelstunden: &[Viertelstunde],
) -> Result<Aufwendungsersatz, BillingError> {
    bereich.pruefen()?;
    if viertelstunden.is_empty() {
        return Err(refuse("no quarter hours to settle"));
    }
    let mut sorted = viertelstunden.to_vec();
    sorted.sort_unstable_by_key(|v| v.beginn);

    let mut gesehen = BTreeSet::new();
    let mut fehlend = Vec::new();
    for v in &sorted {
        im_geltungszeitraum(v.beginn.berlin_date().year())?;
        if !gesehen.insert(v.beginn) {
            return Err(refuse(format!("quarter hour {} is given twice", v.beginn)));
        }
        if v.ausfallarbeit_kwh.is_sign_negative() && !v.ausfallarbeit_kwh.is_zero() {
            return Err(refuse(format!(
                "quarter hour {} has negative Ausfallarbeit (a positive measure); BK8-26-001-A \
                 does not state how the Overheadkosten-Pauschale applies to it",
                v.beginn
            )));
        }
        if v.intraday.is_none() {
            fehlend.push(format!("ID-AEP {}", v.beginn));
        }
        if v.rebap_eur_mwh.is_none() {
            fehlend.push(format!("reBAP {}", v.beginn));
        }
    }
    if !fehlend.is_empty() {
        return Err(refuse(format!("missing prices: {}", liste(&fehlend))));
    }

    let (mut menge, mut misch, mut overhead) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    let mut abgerechnet = Vec::with_capacity(sorted.len());
    for v in sorted {
        let (Some(intraday), Some(rebap)) = (v.intraday, v.rebap_eur_mwh) else {
            return Err(refuse(format!("missing prices: {}", v.beginn)));
        };
        let mwh = mul(v.ausfallarbeit_kwh, dec!(0.001))?;
        let preise = Prices {
            id_aep_eur_mwh: intraday.eur_mwh,
            rebap_eur_mwh: rebap,
        };
        let preis = preise.mixed_eur_mwh().map_err(bilarem_err)?;
        let betrag = reimbursement(v.beginn, v.ausfallarbeit_kwh, preise).map_err(bilarem_err)?;
        let pauschale = mul(mwh, OVERHEADKOSTEN_EUR_MWH)?;
        let energie = betrag
            .checked_sub(pauschale)
            .ok_or(overflow(Some(betrag)))?;
        menge = add(menge, mwh)?;
        misch = add(misch, energie)?;
        overhead = add(overhead, pauschale)?;
        abgerechnet.push(AbgerechneteViertelstunde {
            beginn: v.beginn,
            ausfallarbeit_mwh: mwh,
            index: intraday.index,
            mischpreis_eur_mwh: preis,
            betrag_eur: betrag,
        });
    }
    Ok(Aufwendungsersatz {
        ausfallarbeit_mwh: menge,
        mischpreis_eur: misch,
        overheadkosten_eur: overhead,
        betrag_eur: cents(add(misch, overhead)?)?,
        viertelstunden: abgerechnet,
    })
}

// ── Rechtzeitigkeit und Transparenz (Tz. 3.3, 4) ──────────────────────────────

/// A calendar quarter (Berlin) within the Festlegung's period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Quartal {
    jahr: i16,
    quartal: i8,
}

impl Quartal {
    /// The quarter `quartal` (1–4) of `jahr`.
    ///
    /// # Errors
    ///
    /// [`BillingError::InvalidInput`] off 1–4 or outside 2027–2031 (Tz. 6).
    pub fn new(jahr: i16, quartal: i8) -> Result<Self, BillingError> {
        im_geltungszeitraum(jahr)?;
        if !(1..=4).contains(&quartal) {
            return Err(refuse(format!("quarter {quartal} is not one of 1 to 4")));
        }
        Ok(Self { jahr, quartal })
    }

    /// The calendar year.
    #[must_use]
    pub const fn jahr(self) -> i16 {
        self.jahr
    }

    /// The quarter's number, 1–4.
    #[must_use]
    pub const fn nummer(self) -> i8 {
        self.quartal
    }

    /// The quarter's last day.
    #[must_use]
    pub const fn letzter_tag(self) -> Date {
        let jahr = self.jahr as i32;
        let (monat, tag) = match self.quartal {
            1 => (Month::March, 31),
            2 => (Month::June, 30),
            3 => (Month::September, 30),
            _ => (Month::December, 31),
        };
        match Date::from_calendar_date(jahr, monat, tag) {
            Ok(date) => date,
            Err(_) => Date::MAX,
        }
    }

    /// The last day to publish: „spätestens drei Monate nach Ablauf des
    /// Kalenderquartals" (Tz. 4 Satz 3, S. 5), for the first quarter of 2027 the
    /// 30.06.2027 (Rn. 180, S. 49).
    #[must_use]
    pub const fn veroeffentlichung_bis(self) -> Date {
        let naechstes = match self.quartal {
            4 => Self {
                jahr: self.jahr + 1,
                quartal: 1,
            },
            q => Self {
                jahr: self.jahr,
                quartal: q + 1,
            },
        };
        naechstes.letzter_tag()
    }

    fn enthaelt(self, q: QuarterHour) -> bool {
        kalenderquartal(q) == (self.jahr, self.quartal)
    }
}

fn kalenderquartal(q: QuarterHour) -> (i16, i8) {
    let tag = q.berlin_date();
    (tag.year(), (tag.month() - 1) / 3 + 1)
}

/// One adjustment of a TechnischeRessource in a negative measure, as instructed.
///
/// Adjustments of the same TR that follow each other without a gap are one
/// measure, however many notices announced them (Rn. 149, S. 41).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anpassung {
    /// The TechnischeRessource.
    pub tr_id: String,
    /// First quarter hour.
    pub von: QuarterHour,
    /// The quarter hour the adjustment ends before.
    pub bis: QuarterHour,
    /// Ausfallarbeit in kWh.
    pub ausfallarbeit_kwh: Decimal,
    /// An upstream Netzbetreiber requested it, so it bears the cost
    /// (§ 14 Abs. 1c Satz 2 EnWG; Tz. 3.5).
    pub vom_vorgelagerten_nb_angefordert: bool,
    /// When each Vorab-Information reached the Empfangsbereich of the
    /// Anlagenbetreiber — not when it was created (Rn. 144, S. 40).
    pub vorab_informationen: Vec<Timestamp>,
}

/// The figures of one quarter (Tz. 4, S. 4–5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Quartalswerte {
    /// The quarter.
    #[serde(flatten)]
    pub quartal: Quartal,
    /// Ausfallarbeit in MWh of the measures the VNB instructed for its own
    /// Netzengpässe.
    pub ausfallarbeit_mwh: Decimal,
    /// Of that, with a timely Vorab-Information.
    pub rechtzeitig_mwh: Decimal,
}

impl Quartalswerte {
    /// Whether the figures must be published: not below 10 GWh (Tz. 4 Satz 6, S. 5).
    #[must_use]
    pub fn veroeffentlichungspflichtig(&self) -> bool {
        self.ausfallarbeit_mwh >= VEROEFFENTLICHUNG_AB_MWH
    }
}

/// Whether the measure starting at `beginn` was announced in time.
///
/// The *last* notice received before the start decides, so an early but
/// superseded one does not count; none before the start is late (Tz. 3.3, S. 4;
/// Rn. 150, S. 41–42).
fn rechtzeitig(beginn: QuarterHour, zugaenge: impl Iterator<Item = Timestamp>) -> bool {
    zugaenge
        .filter(|zugang| *zugang < beginn.start())
        .max()
        .is_some_and(|letzte| beginn.start().duration_since(letzte) >= FORECAST_PRE_INFORMATION)
}

/// The own Ausfallarbeit of a quarter and its timely share (Tz. 3.3, 3.5, 4).
///
/// Adjustments outside the quarter are read only to find where a measure
/// running into it began; pass those that adjoin the quarter. One that crosses
/// a quarter's boundary is refused: split it there, the two halves still form
/// one measure.
///
/// # Errors
///
/// [`BillingError::InvalidInput`] for an adjustment that ends before it starts,
/// crosses a quarter, overlaps another of its TR or has negative Ausfallarbeit;
/// [`BillingError::MonetaryOverflow`] beyond the representable energy.
pub fn quartalswerte(
    quartal: Quartal,
    anpassungen: &[Anpassung],
) -> Result<Quartalswerte, BillingError> {
    let mut sorted: Vec<&Anpassung> = anpassungen.iter().collect();
    sorted.sort_unstable_by(|a, b| (&a.tr_id, a.von).cmp(&(&b.tr_id, b.von)));
    for a in &sorted {
        let ort = format!("TR {} from {}", a.tr_id, a.von);
        let Some(letzte) = a.bis.prev().filter(|letzte| *letzte >= a.von) else {
            return Err(refuse(format!(
                "{ort}: the adjustment ends before it starts"
            )));
        };
        if kalenderquartal(a.von) != kalenderquartal(letzte) {
            return Err(refuse(format!(
                "{ort}: the adjustment crosses a calendar quarter; split it at the boundary"
            )));
        }
        if a.ausfallarbeit_kwh.is_sign_negative() && !a.ausfallarbeit_kwh.is_zero() {
            return Err(refuse(format!(
                "{ort}: negative Ausfallarbeit; Tz. 3.4 counts negative measures only"
            )));
        }
    }
    if let Some(paar) = sorted
        .windows(2)
        .find(|p| p[0].tr_id == p[1].tr_id && p[1].von < p[0].bis)
    {
        return Err(refuse(format!(
            "TR {}: the adjustments from {} and {} overlap",
            paar[0].tr_id, paar[0].von, paar[1].von
        )));
    }

    let (mut gesamt, mut timely) = (Decimal::ZERO, Decimal::ZERO);
    for massnahme in sorted.chunk_by(|a, b| a.tr_id == b.tr_id && a.bis == b.von) {
        let puenktlich = rechtzeitig(
            massnahme[0].von,
            massnahme
                .iter()
                .flat_map(|a| a.vorab_informationen.iter().copied()),
        );
        for a in massnahme {
            if a.vom_vorgelagerten_nb_angefordert || !quartal.enthaelt(a.von) {
                continue;
            }
            let mwh = mul(a.ausfallarbeit_kwh, dec!(0.001))?;
            gesamt = add(gesamt, mwh)?;
            if puenktlich {
                timely = add(timely, mwh)?;
            }
        }
    }
    Ok(Quartalswerte {
        quartal,
        ausfallarbeit_mwh: gesamt,
        rechtzeitig_mwh: timely,
    })
}

// ── Kostenanerkennung (Tz. 3.4, 3.5, 5) ───────────────────────────────────────

/// How much of a year's Aufwendungsersatz the Erlösobergrenze recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Kostenanerkennung {
    /// The calendar year.
    pub jahr: i16,
    /// Ausfallarbeit in MWh of the VNB's own measures.
    pub ausfallarbeit_mwh: Decimal,
    /// Of that, with a late Vorab-Information.
    pub verspaetet_mwh: Decimal,
    /// 20 % of `ausfallarbeit_mwh` (Tz. 3.4).
    pub toleranz_mwh: Decimal,
    /// The late volume above the Toleranzschwelle.
    pub uebersteigend_mwh: Decimal,
    /// Selbstbehalt in EUR, rounded to the cent; zero before 2028 (Tz. 5).
    pub selbstbehalt_eur: Decimal,
    /// The Aufwendungsersatz the year paid, as given.
    pub aufwendungsersatz_eur: Decimal,
    /// `aufwendungsersatz_eur − selbstbehalt_eur`.
    pub anerkennungsfaehig_eur: Decimal,
}

/// The year's recognised cost from its four quarters (Tz. 3.4, S. 4).
///
/// The quarters carry no Ausfallarbeit an upstream Netzbetreiber requested, so
/// the Toleranzschwelle applies after its deduction (Tz. 3.5 Satz 2). The cost of
/// that energy is recognised in full (Tz. 3.1 Satz 2) and may be part of
/// `aufwendungsersatz_eur`.
///
/// # Errors
///
/// [`BillingError::InvalidInput`] outside 2027–2031 or unless `quartale` holds
/// each quarter of `jahr` once; [`BillingError::MonetaryOverflow`].
pub fn kostenanerkennung(
    jahr: i16,
    quartale: &[Quartalswerte],
    aufwendungsersatz_eur: Decimal,
) -> Result<Kostenanerkennung, BillingError> {
    im_geltungszeitraum(jahr)?;
    let gegeben: Vec<(i16, i8)> = {
        let mut q: Vec<_> = quartale
            .iter()
            .map(|w| (w.quartal.jahr, w.quartal.quartal))
            .collect();
        q.sort_unstable();
        q
    };
    if gegeben != [(jahr, 1), (jahr, 2), (jahr, 3), (jahr, 4)] {
        return Err(refuse(format!(
            "the Toleranzschwelle is annual: {jahr} needs the figures of each quarter once, got {}",
            gegeben
                .iter()
                .map(|(j, q)| format!("{j} Q{q}"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let (mut gesamt, mut verspaetet) = (Decimal::ZERO, Decimal::ZERO);
    for w in quartale {
        gesamt = add(gesamt, w.ausfallarbeit_mwh)?;
        verspaetet = add(verspaetet, w.ausfallarbeit_mwh - w.rechtzeitig_mwh)?;
    }
    let toleranz = mul(gesamt, TOLERANZSCHWELLE)?;
    let uebersteigend = (verspaetet - toleranz).max(Decimal::ZERO);
    let selbstbehalt = if jahr < SELBSTBEHALT_AB_JAHR {
        Decimal::ZERO
    } else {
        cents(mul(uebersteigend, SELBSTBEHALT_EUR_MWH)?)?
    };
    Ok(Kostenanerkennung {
        jahr,
        ausfallarbeit_mwh: gesamt,
        verspaetet_mwh: verspaetet,
        toleranz_mwh: toleranz,
        uebersteigend_mwh: uebersteigend,
        selbstbehalt_eur: selbstbehalt,
        aufwendungsersatz_eur,
        anerkennungsfaehig_eur: cents(add(aufwendungsersatz_eur, -selbstbehalt)?)?,
    })
}

#[cfg(test)]
mod tests;
