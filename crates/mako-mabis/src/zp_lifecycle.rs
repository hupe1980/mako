//! MaBiS-Zählpunkt lifecycle — activation and deactivation of MaBiS-ZP,
//! Zuordnungsermächtigung, and the Ausfallarbeitsüberführungszeitreihen (AAÜZ)
//! series.
//!
//! # Process overview
//!
//! An **Anfrage** activates or deactivates a MaBiS-Zählpunkt for one series;
//! depending on the family the counterparty returns an **Antwort** and may
//! forward a **Weiterleitung** to a third party.
//!
//! ```text
//! Anfrage ──→ (Antwort) ──→ (Weiterleitung)
//!  step 1        step 2          step 4
//! ```
//!
//! # Both directions live here
//!
//! Which side of that line a deployment stands on is a property of the
//! *series*, not of the workflow, so this module models both:
//!
//! - **Requester** — [`ZpLifecycleCommand::SendAnfrage`] raises the
//!   Aktivierung/Deaktivierung and [`ZpLifecycleCommand::ReceiveAntwort`]
//!   consumes the answer. A Netzbetreiber activates its own MaBiS-Zählpunkte
//!   at the BIKO (BK6-24-174 Anlage 3 Kap. 5.2.2, 9.2.2, 10.4.2, 11.2.2,
//!   12.2.2, 17.3.3.1.2, 17.3.3.2.2, 17.3.5.1.2, 17.3.5.2.2, Nr. 1).
//! - **Answering party** — [`ZpLifecycleCommand::ReceiveAnfrage`],
//!   [`ZpLifecycleCommand::SendAntwort`] and
//!   [`ZpLifecycleCommand::SendWeiterleitung`].
//!
//! Both are reachable in one deployment because the **Netzzeitreihe axis is
//! NB → NB**: the verantwortlicher NB activates the MaBiS-ZP at the
//! benachbarter NB, so a Netzbetreiber both sends 55062/55063 and receives
//! them (Kap. 5.2.2 Nr. 1 and Nr. 4).
//!
//! ## Prozessschritt 2 is a published 1-Werktag window
//!
//! Every Use-Case in this family that has an Antwort step states it as
//! „Unverzüglich, spätestens jedoch **1 WT nach Erhalt** der Aktivierung"
//! resp. „der Deaktivierung", and the Hinweis adds that an Ablehnung „erfolgt
//! … **mit einer Begründung**". Hence [`ZpLifecycleCommand::ReceiveAntwort`]
//! refuses a rejection that carries none, exactly as
//! [`ZpLifecycleCommand::SendAntwort`] does.
//!
//! The window itself is published per Anfrage PID in
//! [`mako_fristen::antwort`] for the four monatliche-AAÜZ Use-Cases, whose
//! Anfrage codes belong to one series each. It is **not** published for
//! 55062/55063: those are shared by eleven series, five of which have no
//! Antwort step at all, and the „1 WT" that appears in *their* SD is a
//! Vorlauffrist „1 WT **vor** dem Versand" — a different clock in the opposite
//! direction.
//!
//! A family without an Antwort is **record-only**: the message is validated
//! and stored, and the process is terminal on arrival — request/response
//! would manufacture a deadline the AHB never defines.
//!
//! # Prüfidentifikatoren
//!
//! Verified against the BDEW *Anwendungsübersicht Prüfidentifikatoren 4.0*
//! (01.04.2026), sheet *Prüf-ID Prozessschritt* — the Prozessschritt column is
//! what distinguishes an Anfrage (1) from an Antwort (2) and a Weiterleitung
//! (4).
//!
//! ## 55062 / 55063 / 55064 are generic codes, not one process
//!
//! **55062 „Aktivierung von ZP" and 55063 „Deaktivierung von ZP" are used for
//! eleven different Summenzeitreihen**, answered out of **twelve different
//! Entscheidungsbäumen** — a series with two directions gets one tree per
//! direction:
//!
//! | Serie | Achse | Antwort | EBD Aktivierung | EBD Deaktivierung |
//! |-------|-------|--------:|-----------------|-------------------|
//! | Netzzeitreihe | NB (verantw.) → NB (benachbart) | 55064 | `E_0020` | `E_0010` |
//! | Netzzeitreihe | NB (verantw.) → BIKO | 55064 | `E_0024` | `E_0009` |
//! | Lieferantensummenzeitreihe | NB → LF | — | — | — |
//! | Lieferantensummenzeitreihe | ÜNB → LF | — | — | — |
//! | Bilanzierungsgebietssummenzeitreihe | ÜNB → BIKO | 55064 | `E_0015` | `E_0035` |
//! | Bilanzkreissummenzeitreihe | NB → BIKO | 55064 | `E_0034` | `E_0018` |
//! | Bilanzkreissummenzeitreihe | ÜNB → BIKO | 55064 | `E_0011` | `E_0012` |
//! | Deltazeitreihenübertrag | ÜNB → BIKO | 55064 | `E_0027` | `E_0028` |
//! | Abrechnungssummenzeitreihe | BIKO → NB / BKV / ÜNB | — | — | — |
//! | tägliche Bilanzierungsgebietssummenzeitreihe | ÜNB → NB | — | — | — |
//! | tägliche Bilanzkreissummenzeitreihe | ÜNB → BKV | — | — | — |
//!
//! None of the following is derivable from the PID:
//!
//! - **Whether an Antwort is owed** — six series owe a 55064, five are
//!   record-only. Answering "55062 → 55064" invents five obligations; never
//!   answering drops six.
//! - **Which Codeliste the answer comes from** — per series *and* direction.
//! - **The Weiterleitung** — Prozessschritt 4 re-uses 55062/55063, addressed to
//!   the downstream party.
//!
//! [`ZpSerie`] therefore carries the series *and* its axis, and it is an
//! explicit input: the MaBiS-Zählpunkt is created **for** one Summenzeitreihe,
//! so the caller always knows which.
//!
//! ## The series with their own codes
//!
//! | Serie | Anfrage | Antwort | EBD | Weiterleitung |
//! |-------|--------:|--------:|-----|--------------:|
//! | Zuordnungsermächtigung (BKV → NB) | 55071 / 55072 | — | — | — |
//! | tägliche AAÜZ (NB (ANB) → ÜNB) | 55197 / 55198 | — | — | — |
//! | LF-AASZR (NB (ANB) → LF) | 55199 / 55200 | — | — | — |
//! | monatliche AAÜZ, BKV des LF (NB (ANB) → BIKO) | 55203 / 55206 | 55204 / 55207 | `E_0071` / `E_0072` | 55205 / 55208 |
//! | monatliche AAÜZ, BKV des anfNB (NB (ANB) → BIKO) | 55209 / 55212 | 55210 / 55213 | `E_0078` / `E_0079` | 55211 / 55214 |
//!
//! ## The tägliche AAÜZ expires on 30.09.2026
//!
//! 55197/55198 implement MaBiS Anlage 1 **Kapitel 17.2**, which BK6-23-241
//! Tenorziffer 5 repeals with the end of **30.09.2026**. Unlike the rest of
//! Kapitel 17 it is *not* republished as the Anlage zur BilAReM: 17.2 and
//! 17.3.2.1 are the two parts that simply stop. [`ZpSerie::endet_am`] carries
//! the date so a deployment can refuse to activate a Zählpunkt for a series
//! that will not exist when the month it settles is due.
//!
//! # Not in this family
//!
//! 55218 and 55220 (Abr.-Daten NNA) sit in the same numeric neighbourhood but
//! belong to **GPKE Teil 2**, not MaBiS. 55215–55217, 55219, 55221 and 55222
//! are unassigned. Neither group is routed here.
//!
//! # Regulatory basis
//!
//! - **BNetzA BK6-24-174 Anlage 3 (MaBiS)** — Bilanzkreisabrechnung, ZP
//!   activation and the AAÜZ series
//! - **UTILMD AHB Strom S2.1 / S2.2** — message format
//!
//! # State machine
//!
//! Two arms leave `New`, one per direction.
//!
//! ```text
//! New
//!  ├─ AnfrageErhalten ─┬─ (validation failed) ─→ ValidationFailed  (terminal)
//!  │   (we answer)     ├─ (no Antwort PID)    ─→ Erfasst           (terminal)
//!  │                   └─ AntwortGesendet ────┬─ (abgelehnt) ──────→ Abgelehnt (terminal)
//!  │                                          └─ (bestätigt) ──────→ Bestaetigt
//!  │                                               └─ WeiterleitungGesendet → Weitergeleitet (terminal)
//!  └─ AnfrageGesendet ─── AntwortErhalten ────┬─ (abgelehnt) ──────→ Abgelehnt         (terminal)
//!      (we ask)                               └─ (bestätigt) ──────→ AntwortBestaetigt (terminal)
//! ```
//!
//! The two positive outcomes are separate states because only the **answering**
//! party forwards. `SendWeiterleitung` is Prozessschritt 4 of the party that
//! ran the Prüfung — „Der BIKO leitet nur den nicht abgelehnten MaBiS-ZP an den
//! BKV … weiter" — so a requester that reached agreement by *receiving* an
//! Antwort must not be able to reach it. Folding both into `Bestaetigt` would
//! make that dispatch representable.

//! # On the wire
//!
//! `BGM+Z07` „Aktivierung/Deaktivierung von MaBiS-ZP" — not the `E01` an
//! Anmeldung uses, because a Zählpunkt is activated rather than angemeldet.
//! The object is a **MaBiS-Zählpunkt** in `SG5 LOC+Z15` and no Marktlokation;
//! the date is `SG4 DTM+158` Bilanzierungsbeginn on an Aktivierung and
//! `DTM+159` Bilanzierungsende on a Deaktivierung, never a Vertragsdatum
//! (UTILMD AHB Strom 2.2 Kap. 13.3).
//!
//! A 55064 carries the tree and its decision in SG4 STS+E01. The issued series and operation determine which tree applies.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::{
    error::WorkflowError,
    outbox::PendingOutbox,
    payload::UtilmdPayload,
    types::{BillingPeriod, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── Family table ──────────────────────────────────────────────────────────────

/// Whether the Anfrage activates or deactivates the series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZpVorgang {
    /// Aktivierung — the MaBiS-ZP starts contributing to the series.
    Aktivierung,
    /// Deaktivierung — the MaBiS-ZP stops contributing.
    Deaktivierung,
}

/// Which MaBiS series — and on which axis — the Anfrage activates or
/// deactivates.
///
/// The axis is part of the identity, not decoration: the Netzzeitreihe is
/// activated twice, once toward the neighbouring NB and once toward the BIKO,
/// and the two are answered out of different Entscheidungsbäume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZpSerie {
    /// Netzzeitreihe, verantwortlicher NB → benachbarter NB.
    NetzzeitreiheNachbarNb,
    /// Netzzeitreihe, verantwortlicher NB → BIKO.
    NetzzeitreiheBiko,
    /// Lieferantensummenzeitreihe (Kategorie A), NB → LF.
    LieferantensummenzeitreiheNb,
    /// Lieferantensummenzeitreihe (Kategorie B), ÜNB → LF.
    LieferantensummenzeitreiheUenb,
    /// Bilanzierungsgebietssummenzeitreihe, ÜNB → BIKO, weitergeleitet an den NB.
    Bilanzierungsgebietssummenzeitreihe,
    /// Bilanzkreissummenzeitreihe (Kategorie A), NB → BIKO, weitergeleitet an den BKV.
    BilanzkreissummenzeitreiheNb,
    /// Bilanzkreissummenzeitreihe (Kategorie B), ÜNB → BIKO, weitergeleitet an den BKV.
    BilanzkreissummenzeitreiheUenb,
    /// Deltazeitreihenübertrag, ÜNB → BIKO, weitergeleitet an den NB.
    Deltazeitreihenuebertrag,
    /// Abrechnungssummenzeitreihe, BIKO → NB / BKV / ÜNB.
    Abrechnungssummenzeitreihe,
    /// Tägliche Bilanzierungsgebietssummenzeitreihe, ÜNB → NB.
    TaeglicheBgSzr,
    /// Tägliche Bilanzkreissummenzeitreihe, ÜNB → BKV.
    TaeglicheBkSzr,
    /// Zuordnungsermächtigung des BKV beim NB (55071/55072).
    Zuordnungsermaechtigung,
    /// Tägliche Ausfallarbeitsüberführungszeitreihe (55197/55198), NB (ANB) → ÜNB.
    ///
    /// MaBiS Kap. 17.2 — repealed with the end of 30.09.2026 and **not**
    /// republished as the Anlage zur BilAReM.
    TaeglicheAauez,
    /// Lieferantenausfallarbeitssummenzeitreihe (55199/55200), NB (ANB) → LF.
    LfAaszr,
    /// Monatliche AAÜZ, forwarded to the BKV of the Lieferant (55203–55208).
    MonatlicheAauezBkvLf,
    /// Monatliche AAÜZ, forwarded to the BKV of the anfordernder NB (55209–55214).
    MonatlicheAauezBkvAnfNb,
    /// Zuordnung des Zählpunkts der **Netzgangzeitreihe** zur Netzzeitreihe
    /// (55235/55236/55237), verantwortlicher NB → benachbarter NB, informiert
    /// an den ÜNB.
    ///
    /// The NZR-EMob leg: a Modell-2 Übergabestelle's Netzgangzeitreihe has to
    /// be assigned to the receiving NB's Netzzeitreihe before any value flows
    /// (BDEW AWH Ergänzung MaBiS Netzgangzeitreihe Kap. 1.8.2). It is **MaBiS
    /// rather than Modell 2** — UTILMD AHB Strom 2.2 Kap. 13.16, answered from
    /// `E_0102`/`E_0103` — which is why it lives here and not in `mako-emob`.
    ///
    /// Unlike the 55062/55063 families this one has its own Anfrage codes, so
    /// [`Self::from_wire`] never returns it: there is nothing to disambiguate.
    NetzgangzeitreiheNzr,
}

/// Last day the tägliche AAÜZ process exists — BK6-23-241 Tenorziffer 5 repeals
/// MaBiS Anlage 1 Kap. 17.2 with the end of this day.
///
/// The tägliche AAÜZ **is** Kap. 17.2, so this is
/// [`crate::zeitreihen::KAPITEL_17_2_ENDE`] under the name the Zählpunkt side
/// asks for it by, not a second reading of the Tenor.
pub const TAEGLICHE_AAUEZ_ENDE: time::Date = crate::zeitreihen::KAPITEL_17_2_ENDE;

impl ZpSerie {
    /// Canonical BDEW name of the series, including its axis.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NetzzeitreiheNachbarNb => "Netzzeitreihe (NB → benachbarter NB)",
            Self::NetzzeitreiheBiko => "Netzzeitreihe (NB → BIKO)",
            Self::LieferantensummenzeitreiheNb => "Lieferantensummenzeitreihe (NB → LF)",
            Self::LieferantensummenzeitreiheUenb => "Lieferantensummenzeitreihe (ÜNB → LF)",
            Self::Bilanzierungsgebietssummenzeitreihe => "Bilanzierungsgebietssummenzeitreihe",
            Self::BilanzkreissummenzeitreiheNb => "Bilanzkreissummenzeitreihe (NB → BIKO)",
            Self::BilanzkreissummenzeitreiheUenb => "Bilanzkreissummenzeitreihe (ÜNB → BIKO)",
            Self::Deltazeitreihenuebertrag => "Deltazeitreihenübertrag",
            Self::Abrechnungssummenzeitreihe => "Abrechnungssummenzeitreihe",
            Self::TaeglicheBgSzr => "tägliche Bilanzierungsgebietssummenzeitreihe",
            Self::TaeglicheBkSzr => "tägliche Bilanzkreissummenzeitreihe",
            Self::Zuordnungsermaechtigung => "Zuordnungsermächtigung",
            Self::TaeglicheAauez => "tägliche AAÜZ",
            Self::LfAaszr => "LF-AASZR",
            Self::MonatlicheAauezBkvLf => "monatliche AAÜZ (BKV des LF)",
            Self::MonatlicheAauezBkvAnfNb => "monatliche AAÜZ (BKV des anfordernden NB)",
            Self::NetzgangzeitreiheNzr => "Zuordnung ZP der NGZ zur NZR",
        }
    }

    /// The last day this series exists, where a Festlegung ends it.
    ///
    /// Only the tägliche AAÜZ has one: BK6-23-241 Tenorziffer 5 repeals MaBiS
    /// Anlage 1 Kap. 17.2 with the end of 30.09.2026, and — unlike Kap. 17.1
    /// and 17.3 — it is not republished as the Anlage zur BilAReM.
    #[must_use]
    pub fn endet_am(self) -> Option<time::Date> {
        match self {
            Self::TaeglicheAauez => Some(TAEGLICHE_AAUEZ_ENDE),
            _ => None,
        }
    }

    /// Whether the series still exists on `date`.
    #[must_use]
    pub fn gilt_am(self, date: time::Date) -> bool {
        self.endet_am().is_none_or(|ende| date <= ende)
    }

    /// The Summenzeitreihe this activated MaBiS-ZP carries.
    ///
    /// A MSCONS 13003 names its series only through the MaBiS-ZP in `SG6
    /// LOC+172` — the column carries no `CCI` (MSCONS AHB 3.2 Kap. 8.3.3, S.
    /// 94–97) — and the ZP is activated before any version is sent: „Der NB hat
    /// den MaBiS-ZP für die LF-SZR (Kategorie A) beim LF für den betrachteten
    /// Zeitraum aktiviert" (BK6-24-174 Anlage 3 Kap. 7.4.1, S. 83). The
    /// activation is therefore the record a receiver reads the series from.
    ///
    /// `None` for what is no Summenzeitreihe: the Zuordnungsermächtigung and the
    /// Zuordnung of a Netzgangzeitreihe.
    #[must_use]
    pub fn zeitreihe(self) -> Option<crate::zeitreihen::Zeitreihe> {
        use crate::zeitreihen::{Familie as F, Kategorie as K, Zeitreihe};
        let (familie, kategorie) = match self {
            Self::NetzzeitreiheNachbarNb | Self::NetzzeitreiheBiko => (F::Nzr, None),
            Self::LieferantensummenzeitreiheNb => (F::LfSzr, Some(K::A)),
            Self::LieferantensummenzeitreiheUenb => (F::LfSzr, Some(K::B)),
            Self::Bilanzierungsgebietssummenzeitreihe => (F::BgSzr, Some(K::B)),
            Self::TaeglicheBgSzr => (F::BgSzr, Some(K::C)),
            Self::BilanzkreissummenzeitreiheNb => (F::BkSzr, Some(K::A)),
            Self::BilanzkreissummenzeitreiheUenb => (F::BkSzr, Some(K::B)),
            Self::TaeglicheBkSzr => (F::BkSzr, Some(K::C)),
            Self::Deltazeitreihenuebertrag => (F::Dzue, None),
            Self::Abrechnungssummenzeitreihe => (F::Abrechnungssummenzeitreihe, None),
            Self::TaeglicheAauez => (F::TaeglicheAauez, None),
            Self::LfAaszr => (F::LfAaszr, None),
            Self::MonatlicheAauezBkvLf | Self::MonatlicheAauezBkvAnfNb => (F::Aauez, None),
            Self::Zuordnungsermaechtigung | Self::NetzgangzeitreiheNzr => return None,
        };
        Zeitreihe::new(familie, kategorie).ok()
    }

    /// The Marktrolle (BDEW abbreviation) this series' Aktivierung and
    /// Deaktivierung is forwarded to in Prozessschritt 4, or `None` when the
    /// series has no Weiterleitung.
    ///
    /// Anwendungsübersicht der Prüfidentifikatoren 4.0 (19.11.2026): the
    /// Bilanzierungsgebietssummenzeitreihe and the Deltazeitreihenübertrag go
    /// BIKO → NB (lfd. Nr. 7250/7300, S. 15; 8040/8090, S. 19), the
    /// Bilanzkreissummenzeitreihe of either Kategorie BIKO → BKV (7520/7570,
    /// S. 16; 7740/7790, S. 17), and the monatliche AAÜZ BIKO → BKV on their own
    /// codes 55205/55208 and 55211/55214 (9670/9720, S. 24; 9870/9920, S. 25);
    /// the Zuordnung des ZP der Netzgangzeitreihe is the verantwortlicher NB's
    /// Information an den ÜNB (19150/19190, S. 31). The recipient records the
    /// forward and owes no answer; read as an Anfrage, the shared 55062/55063
    /// would be answered with a 55064 to the BIKO, which is not the party that
    /// asked.
    #[must_use]
    pub const fn weiterleitung_an(self) -> Option<&'static str> {
        match self {
            Self::Bilanzierungsgebietssummenzeitreihe | Self::Deltazeitreihenuebertrag => {
                Some("NB")
            }
            Self::BilanzkreissummenzeitreiheNb
            | Self::BilanzkreissummenzeitreiheUenb
            | Self::MonatlicheAauezBkvLf
            | Self::MonatlicheAauezBkvAnfNb => Some("BKV"),
            Self::NetzgangzeitreiheNzr => Some("ÜNB"),
            _ => None,
        }
    }

    /// Resolve the series from what the UTILMD actually carries.
    ///
    /// The two codes together are the discriminator 55062/55063 lack:
    ///
    /// - `cav` — `SG10 CCI+++ZB4` / `CAV` DE 7111 „Bezeichnung der
    ///   Summenzeitreihe" ([`crate::zeitreihen::zeitreihe_aus_cav`]).
    /// - `verantwortlicher` — `SG10 CCI+6` DE 7037, the role responsible for
    ///   the series ([`crate::zeitreihen::rolle_aus_cci`]).
    ///
    /// The Verantwortliche is needed because two pairs of families share a CAV
    /// code and differ only in who owns the series: the BK-SZR is `Z97`/`Z99`
    /// whether the NB or the ÜNB aggregates it, and the LF-SZR likewise. Those
    /// pairs answer out of different Entscheidungsbäume, so collapsing them
    /// would send a code from the wrong tree.
    ///
    /// Returns `None` when the pair names no family here — including every
    /// series with its own Anfrage PID (Zuordnungsermächtigung, AAÜZ, LF-AASZR),
    /// which is not activated with 55062/55063 at all.
    #[must_use]
    pub fn from_wire(cav: &str, verantwortlicher: &str) -> Option<Self> {
        use crate::zeitreihen::{Aggregationsebene as E, Familie as F, Kategorie as K, Rolle};
        let (zeitreihe, ebene) = crate::zeitreihen::zeitreihe_aus_cav(cav)?;
        let rolle = crate::zeitreihen::rolle_aus_cci(verantwortlicher)?;
        Some(
            match (zeitreihe.familie(), zeitreihe.kategorie(), ebene, rolle) {
                (F::Nzr, _, _, Rolle::Nb) => {
                    // Both Netzzeitreihe legs are the verantwortlicher NB's, and
                    // the AHB does not distinguish them here — the recipient
                    // does. `from_wire` therefore returns the BIKO leg, and a
                    // caller that knows it is answering a neighbouring NB names
                    // `NetzzeitreiheNachbarNb` explicitly.
                    Self::NetzzeitreiheBiko
                }
                (F::LfSzr, Some(K::A), _, _) => Self::LieferantensummenzeitreiheNb,
                (F::LfSzr, Some(K::B), _, _) => Self::LieferantensummenzeitreiheUenb,
                (F::BgSzr, Some(K::B), _, _) => Self::Bilanzierungsgebietssummenzeitreihe,
                (F::BgSzr, Some(K::C), _, _) => Self::TaeglicheBgSzr,
                (F::BkSzr, Some(K::A), _, _) => Self::BilanzkreissummenzeitreiheNb,
                (F::BkSzr, Some(K::B), Some(E::Bilanzierungsgebiet), _) => {
                    Self::BilanzkreissummenzeitreiheUenb
                }
                (F::BkSzr, Some(K::C), _, _) => Self::TaeglicheBkSzr,
                (F::Dzue, _, _, _) => Self::Deltazeitreihenuebertrag,
                (F::Abrechnungssummenzeitreihe, _, _, _) => Self::Abrechnungssummenzeitreihe,
                _ => return None,
            },
        )
    }
}

/// One row of the Anfrage → Antwort → Weiterleitung table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZpFamilie {
    /// Series and axis this row describes.
    pub serie: ZpSerie,
    /// Whether this row activates or deactivates.
    pub vorgang: ZpVorgang,
    /// Inbound Anfrage Prüfidentifikator (Prozessschritt 1).
    pub anfrage: u32,
    /// Outbound Antwort PID (Prozessschritt 2), when the AHB defines one.
    pub antwort: Option<u32>,
    /// EBD the answering party runs to build that Antwort.
    ///
    /// Always `Some` exactly when [`Self::antwort`] is: an answer PID without a
    /// decision tree would be a code with no Codeliste to read it against.
    pub antwort_ebd: Option<&'static str>,
    /// Outbound Weiterleitung PID (Prozessschritt 4), when the AHB defines one.
    ///
    /// For the series that share 55062/55063 this is the **same code again**,
    /// re-addressed to the downstream party.
    pub weiterleitung: Option<u32>,
}

/// Every Anfrage this workflow accepts, with its answer tree and forwarding PID.
///
/// This table is the single source of truth: the workflow never computes an
/// answer PID or an EBD from the request. BDEW does not number these `+1/+2` —
/// 55062 and 55063 share the Antwort 55064 across eleven series, and each
/// (series, axis, direction) reads it out of a different tree.
pub const ZP_FAMILIEN: &[ZpFamilie] = &[
    // ── Series sharing the generic 55062 / 55063 / 55064 codes ──────────────
    ZpFamilie {
        serie: ZpSerie::NetzzeitreiheNachbarNb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0020"),
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::NetzzeitreiheNachbarNb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0010"),
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::NetzzeitreiheBiko,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0024"),
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::NetzzeitreiheBiko,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0009"),
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LieferantensummenzeitreiheNb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LieferantensummenzeitreiheNb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LieferantensummenzeitreiheUenb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LieferantensummenzeitreiheUenb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::Bilanzierungsgebietssummenzeitreihe,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0015"),
        // Prozessschritt 4: the BIKO re-sends 55062 to the NB.
        weiterleitung: Some(55062),
    },
    ZpFamilie {
        serie: ZpSerie::Bilanzierungsgebietssummenzeitreihe,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0035"),
        weiterleitung: Some(55063),
    },
    ZpFamilie {
        serie: ZpSerie::BilanzkreissummenzeitreiheNb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0034"),
        weiterleitung: Some(55062),
    },
    ZpFamilie {
        serie: ZpSerie::BilanzkreissummenzeitreiheNb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0018"),
        weiterleitung: Some(55063),
    },
    ZpFamilie {
        serie: ZpSerie::BilanzkreissummenzeitreiheUenb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0011"),
        weiterleitung: Some(55062),
    },
    ZpFamilie {
        serie: ZpSerie::BilanzkreissummenzeitreiheUenb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0012"),
        weiterleitung: Some(55063),
    },
    ZpFamilie {
        serie: ZpSerie::Deltazeitreihenuebertrag,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: Some(55064),
        antwort_ebd: Some("E_0027"),
        weiterleitung: Some(55062),
    },
    ZpFamilie {
        serie: ZpSerie::Deltazeitreihenuebertrag,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: Some(55064),
        antwort_ebd: Some("E_0028"),
        weiterleitung: Some(55063),
    },
    ZpFamilie {
        serie: ZpSerie::Abrechnungssummenzeitreihe,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::Abrechnungssummenzeitreihe,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheBgSzr,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheBgSzr,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheBkSzr,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55062,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheBkSzr,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55063,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    // ── Series with their own codes ─────────────────────────────────────────
    ZpFamilie {
        serie: ZpSerie::Zuordnungsermaechtigung,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55071,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::Zuordnungsermaechtigung,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55072,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheAauez,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55197,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::TaeglicheAauez,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55198,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LfAaszr,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55199,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::LfAaszr,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55200,
        antwort: None,
        antwort_ebd: None,
        weiterleitung: None,
    },
    ZpFamilie {
        serie: ZpSerie::MonatlicheAauezBkvLf,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55203,
        antwort: Some(55204),
        antwort_ebd: Some("E_0071"),
        weiterleitung: Some(55205),
    },
    ZpFamilie {
        serie: ZpSerie::MonatlicheAauezBkvLf,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55206,
        antwort: Some(55207),
        antwort_ebd: Some("E_0072"),
        weiterleitung: Some(55208),
    },
    ZpFamilie {
        serie: ZpSerie::MonatlicheAauezBkvAnfNb,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55209,
        antwort: Some(55210),
        antwort_ebd: Some("E_0078"),
        weiterleitung: Some(55211),
    },
    ZpFamilie {
        serie: ZpSerie::MonatlicheAauezBkvAnfNb,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55212,
        antwort: Some(55213),
        antwort_ebd: Some("E_0079"),
        weiterleitung: Some(55214),
    },
    // ── NZR-EMob: Zuordnung des ZP der NGZ zur NZR (AHB Strom 2.2 Kap. 13.16) ─
    //
    // One Antwort code for both directions — 55237 answers the Zuordnung out of
    // `E_0102` and the Beendigung out of `E_0103`, which is exactly why the
    // Antwort PID and the EBD are separate columns in this table.
    //
    // The Weiterleitung is the **same code re-addressed to the ÜNB**: the AHB
    // gives 55235/55236 two recipients („NB an NB" and „NB an ÜNB") while 55237
    // is „NB an NB" only, and the AWH sequences the ÜNB copy *after* the answer
    // (Lfd 19150 follows 19130). `SendWeiterleitung` requires `Bestaetigt`, so
    // that ordering is the state machine's rather than a convention.
    ZpFamilie {
        serie: ZpSerie::NetzgangzeitreiheNzr,
        vorgang: ZpVorgang::Aktivierung,
        anfrage: 55235,
        antwort: Some(55237),
        antwort_ebd: Some("E_0102"),
        weiterleitung: Some(55235),
    },
    ZpFamilie {
        serie: ZpSerie::NetzgangzeitreiheNzr,
        vorgang: ZpVorgang::Deaktivierung,
        anfrage: 55236,
        antwort: Some(55237),
        antwort_ebd: Some("E_0103"),
        weiterleitung: Some(55236),
    },
];

/// Look up the family for one series and Vorgang.
///
/// This is the only lookup: the Anfrage PID alone does **not** identify a
/// family, because 55062/55063 are shared by eleven series with five different
/// answer obligations between them.
#[must_use]
pub fn familie_for(serie: ZpSerie, vorgang: ZpVorgang) -> Option<&'static ZpFamilie> {
    ZP_FAMILIEN
        .iter()
        .find(|f| f.serie == serie && f.vorgang == vorgang)
}

/// Every series that uses `anfrage` as its Anfrage PID.
///
/// Useful for diagnostics — an inbound 55062 is ambiguous until the caller says
/// which Summenzeitreihe its MaBiS-Zählpunkt belongs to.
#[must_use]
pub fn serien_fuer_pid(anfrage: u32) -> Vec<ZpSerie> {
    ZP_FAMILIEN
        .iter()
        .filter(|f| f.anfrage == anfrage)
        .map(|f| f.serie)
        .collect()
}

/// Whether `pid` is an **Antwort** code of some family (Prozessschritt 2).
///
/// Asked after [`serien_fuer_pid`]: the two spaces do not overlap today, and
/// the Anfrage question is the one that must be answered first, because for the
/// eleven generic series Prozessschritt 4 re-uses the *request* code.
#[must_use]
pub fn ist_antwort_pid(pid: u32) -> bool {
    ZP_FAMILIEN.iter().any(|f| f.antwort == Some(pid))
}

/// Whether `pid` is a **Weiterleitung** code of some family (Prozessschritt 4).
///
/// `true` for 55062/55063/55235/55236 as well, which are Anfrage codes
/// re-addressed downstream — so a caller routing an inbound message asks
/// [`serien_fuer_pid`] first and this only for what is left.
#[must_use]
pub fn ist_weiterleitung_pid(pid: u32) -> bool {
    ZP_FAMILIEN.iter().any(|f| f.weiterleitung == Some(pid))
}

/// The Summenzeitreihen whose Prozessschritt-4 code is `pid` and whose
/// Weiterleitung is addressed to `rolle` (see [`ZpSerie::weiterleitung_an`]).
///
/// Non-empty means a `pid` arriving at a deployment acting as `rolle` is a
/// forward to record, not an Anfrage to answer.
#[must_use]
pub fn weiterleitungen_an(pid: u32, rolle: &str) -> Vec<ZpSerie> {
    ZP_FAMILIEN
        .iter()
        .filter(|f| f.weiterleitung == Some(pid) && f.serie.weiterleitung_an() == Some(rolle))
        .map(|f| f.serie)
        .collect()
}

/// Every PID this workflow is registered for — Anfragen, Antworten and
/// Weiterleitungen alike.
///
/// The Antwort and Weiterleitung PIDs are registered because mako may sit on
/// either side: as the answering party it *emits* them, and as the requesting
/// party it *receives* them.
#[must_use]
pub fn all_pids() -> Vec<u32> {
    let mut v: Vec<u32> = ZP_FAMILIEN
        .iter()
        .flat_map(|f| [Some(f.anfrage), f.antwort, f.weiterleitung])
        .flatten()
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Resolves the reply code within the request’s decision tree. An unknown pair has no verdict.
#[must_use]
pub fn antwort_ist_zustimmung(ebd: &str, code: &str) -> Option<bool> {
    mako_pruefung::mabis::codes::lookup(ebd, code).and_then(|c| c.ist_zustimmung())
}

/// Stable workflow name for process routing.
pub const WORKFLOW_NAME: &str = "mabis-zp-lifecycle";

// ── Domain data ───────────────────────────────────────────────────────────────

/// BGM DE1004 and IDE DE7402 of one MaBiS-ZP request.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ZpRequestReference {
    /// The other Z15 of the NGZ/NZR assignment (UTILMD AHB Strom 2.2 ch. 13.16 p. 933).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_point: Option<String>,
    /// Document number assigned by the requesting party.
    pub document: String,
    /// Transaction number returned in the answer's SG6 RFF+TN.
    pub transaction: String,
}

impl ZpRequestReference {
    fn identifies(&self, series: ZpSerie, primary: &str) -> bool {
        !self.document.trim().is_empty()
            && !self.transaction.trim().is_empty()
            && crate::MabisZaehlpunktId::new(primary).is_ok()
            && match (series, self.related_point.as_deref()) {
                (ZpSerie::NetzgangzeitreiheNzr, Some(related)) => {
                    related != primary && crate::MabisZaehlpunktId::new(related).is_ok()
                }
                (ZpSerie::NetzgangzeitreiheNzr, None) | (_, Some(_)) => false,
                (_, None) => true,
            }
    }
}

/// Data captured when a lifecycle Anfrage is received.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ZpLifecycleData {
    /// The peer's recorded reply code and explanation, for exact redelivery.
    pub reply: Option<(String, Option<String>)>,
    /// Original document and transaction of the request.
    pub original: Option<ZpRequestReference>,
    /// Prüfidentifikator of the inbound Anfrage.
    pub pruefidentifikator: Pruefidentifikator,
    /// Activation or deactivation.
    pub vorgang: ZpVorgang,
    /// Series affected.
    pub serie: ZpSerie,
    /// MaBiS-Zählpunkt the Anfrage refers to.
    pub mabis_zp_id: String,
    /// GLN of the requesting party.
    pub sender: MarktpartnerCode,
    /// GLN of the receiving party.
    pub receiver: MarktpartnerCode,
    /// Billing period the activation takes effect in.
    pub billing_period: BillingPeriod,
    /// EDIFACT document date (`YYYYMMDD`).
    pub document_date: String,
    /// EDIFACT message reference of the Anfrage.
    pub message_ref: MessageRef,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the MaBiS-ZP lifecycle workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum ZpLifecycleEvent {
    /// Inbound Anfrage received and recorded.
    AnfrageErhalten {
        /// The request’s BGM document and IDE transaction numbers.
        original: Option<ZpRequestReference>,
        /// Prüfidentifikator of the Anfrage.
        pruefidentifikator: Pruefidentifikator,
        /// Activation or deactivation.
        vorgang: ZpVorgang,
        /// Series affected.
        serie: ZpSerie,
        /// MaBiS-Zählpunkt the Anfrage refers to.
        mabis_zp_id: String,
        /// GLN of the requesting party.
        sender: MarktpartnerCode,
        /// GLN of the receiving party.
        receiver: MarktpartnerCode,
        /// Billing period the activation takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// The Ermächtigung of a 55071 / 55072.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zuordnungsermaechtigung: Option<ZuordnungsermaechtigungAngaben>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Outbound Anfrage dispatched to the answering party.
    AnfrageGesendet {
        /// The request’s BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// Prüfidentifikator of the Anfrage, taken from [`ZP_FAMILIEN`].
        pruefidentifikator: Pruefidentifikator,
        /// Activation or deactivation.
        vorgang: ZpVorgang,
        /// Series affected.
        serie: ZpSerie,
        /// MaBiS-Zählpunkt the Anfrage names.
        mabis_zp_id: crate::MabisZaehlpunktId,
        /// GLN of this participant, the requesting party.
        sender: MarktpartnerCode,
        /// GLN of the answering party.
        empfaenger: MarktpartnerCode,
        /// Billing period the activation takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Outbound 55071 / 55072 queued to the NB (terminal: nothing is owed).
    ZuordnungsermaechtigungGesendet {
        /// The message's BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// 55071 or 55072.
        pruefidentifikator: Pruefidentifikator,
        /// Aktivierung or Deaktivierung.
        vorgang: ZpVorgang,
        /// MP-ID of this BKV.
        sender: MarktpartnerCode,
        /// MP-ID of the NB.
        empfaenger: MarktpartnerCode,
        /// The Ermächtigung as sent.
        zuordnungsermaechtigung: ZuordnungsermaechtigungAngaben,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Inbound Antwort to an Anfrage this participant sent.
    AntwortErhalten {
        /// The peer's decision code (STS DE 9013).
        code: String,
        /// Antwort Prüfidentifikator that arrived.
        antwort_pid: Pruefidentifikator,
        /// EBD the Antwortcode was read against — `SG4 STS+E01` DE 1131.
        ebd: String,
        /// `true` when the Anfrage was confirmed.
        bestaetigt: bool,
        /// Begründung, when `bestaetigt` is `false`.
        grund: Option<String>,
        /// EDIFACT message reference of the Antwort.
        message_ref: MessageRef,
    },
    /// Anfrage recorded with no Antwort obligation (terminal for that family).
    Erfasst {
        /// Reference of the recorded message.
        message_ref: MessageRef,
    },
    /// Outbound Antwort dispatched.
    AntwortGesendet {
        /// Antwort Prüfidentifikator actually sent.
        antwort_pid: Pruefidentifikator,
        /// EBD the Antwortcode was read against — recorded because 55064 is
        /// answered out of twelve different trees.
        ebd: String,
        /// `true` when the Anfrage was confirmed.
        bestaetigt: bool,
        /// Rejection reason, when `bestaetigt` is `false`.
        grund: Option<String>,
    },
    /// Inbound Weiterleitung (Prozessschritt 4) recorded by the party it is
    /// forwarded to (terminal). Only a Vorgang the answering party did not
    /// refuse is forwarded, so the forward is the confirmation: nothing is owed
    /// in reply.
    WeiterleitungErhalten {
        /// The forward's BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// Prüfidentifikator of the Weiterleitung.
        pruefidentifikator: Pruefidentifikator,
        /// Activation or deactivation.
        vorgang: ZpVorgang,
        /// Series affected.
        serie: ZpSerie,
        /// MaBiS-Zählpunkt the Weiterleitung names, as it arrived.
        mabis_zp_id: String,
        /// MP-ID of the forwarding party.
        sender: MarktpartnerCode,
        /// MP-ID of this participant.
        receiver: MarktpartnerCode,
        /// Billing period the Vorgang takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Outbound Weiterleitung dispatched to the downstream BKV.
    WeiterleitungGesendet {
        /// Weiterleitung Prüfidentifikator actually sent.
        weiterleitung_pid: Pruefidentifikator,
        /// GLN of the BKV the Weiterleitung was addressed to.
        empfaenger: MarktpartnerCode,
    },
    /// Inbound message failed AHB validation (terminal).
    ValidationFailed {
        /// Human-readable summary of validation errors.
        reason: String,
    },
}

impl EventPayload for ZpLifecycleEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnfrageErhalten { .. } => "MabisZpAnfrageErhalten",
            Self::AnfrageGesendet { .. } => "MabisZpAnfrageGesendet",
            Self::ZuordnungsermaechtigungGesendet { .. } => {
                "MabisZpZuordnungsermaechtigungGesendet"
            }
            Self::AntwortErhalten { .. } => "MabisZpAntwortErhalten",
            Self::Erfasst { .. } => "MabisZpErfasst",
            Self::AntwortGesendet { .. } => "MabisZpAntwortGesendet",
            Self::WeiterleitungErhalten { .. } => "MabisZpWeiterleitungErhalten",
            Self::WeiterleitungGesendet { .. } => "MabisZpWeiterleitungGesendet",
            Self::ValidationFailed { .. } => "MabisZpValidationFailed",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnfrageErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AnfrageGesendet {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::ZuordnungsermaechtigungGesendet {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AntwortErhalten {
                antwort_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(antwort_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::WeiterleitungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AntwortGesendet { antwort_pid, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(antwort_pid.as_u32()),
                message_ref: None,
            }),
            Self::WeiterleitungGesendet {
                weiterleitung_pid, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(weiterleitung_pid.as_u32()),
                message_ref: None,
            }),
            Self::Erfasst { .. } | Self::ValidationFailed { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of a MaBiS-ZP lifecycle process stream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(tag = "status", content = "data")]
pub enum ZpLifecycleState {
    /// No events yet.
    #[default]
    New,
    /// Anfrage received; an Antwort is owed.
    AnfrageErhalten(Box<ZpLifecycleData>),
    /// Anfrage sent; the answering party owes the Antwort.
    ///
    /// Also the resting state of a family with no Antwort PID: the message was
    /// sent and nothing further is owed in either direction.
    AnfrageGesendet(Box<ZpLifecycleData>),
    /// The answering party confirmed an Anfrage this participant sent
    /// (terminal).
    ///
    /// Distinct from [`Self::Bestaetigt`] because Prozessschritt 4 belongs to
    /// the party that ran the Prüfung, never to the requester.
    AntwortBestaetigt(Box<ZpLifecycleData>),
    /// Anfrage recorded; the family defines no Antwort (terminal).
    Erfasst(Box<ZpLifecycleData>),
    /// Antwort sent confirming the Anfrage.
    Bestaetigt(Box<ZpLifecycleData>),
    /// Antwort sent rejecting the Anfrage (terminal).
    Abgelehnt {
        /// The outbound request when the peer issues the refusal.
        sent_request: Option<Box<ZpLifecycleData>>,
        /// Rejection reason.
        grund: String,
    },
    /// Weiterleitung dispatched to the downstream BKV (terminal).
    Weitergeleitet(Box<ZpLifecycleData>),
    /// Inbound message failed AHB validation (terminal).
    ValidationFailed {
        /// Validation error summary.
        reason: String,
    },
}

impl mako_engine::workflow::OccupiesBusinessKey for ZpLifecycleState {
    /// Occupied while an Antwort is owed in either direction, and while a
    /// confirmed Anfrage may still be forwarded; settled once confirmed to the
    /// requester, recorded, refused, forwarded or invalid.
    fn occupies_business_key(&self) -> bool {
        matches!(
            self,
            Self::AnfrageErhalten(_) | Self::AnfrageGesendet(_) | Self::Bestaetigt(_)
        )
    }
}

impl ZpLifecycleState {
    /// Original issued by this participant, including its concluded reply.
    #[must_use]
    pub fn sent_request(&self) -> Option<&ZpLifecycleData> {
        match self {
            Self::AnfrageGesendet(d) | Self::AntwortBestaetigt(d) => Some(d),
            Self::Abgelehnt { sent_request, .. } => sent_request.as_deref(),
            _ => None,
        }
    }

    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AnfrageErhalten(_) => "AnfrageErhalten",
            Self::AnfrageGesendet(_) => "AnfrageGesendet",
            Self::AntwortBestaetigt(_) => "AntwortBestaetigt",
            Self::Erfasst(_) => "Erfasst",
            Self::Bestaetigt(_) => "Bestaetigt",
            Self::Abgelehnt { .. } => "Abgelehnt",
            Self::Weitergeleitet(_) => "Weitergeleitet",
            Self::ValidationFailed { .. } => "ValidationFailed",
        }
    }

    /// The recorded Anfrage data, when the state carries any.
    #[must_use]
    pub fn data(&self) -> Option<&ZpLifecycleData> {
        match self {
            Self::AnfrageErhalten(d)
            | Self::AnfrageGesendet(d)
            | Self::AntwortBestaetigt(d)
            | Self::Erfasst(d)
            | Self::Bestaetigt(d)
            | Self::Weitergeleitet(d) => Some(d),
            Self::New | Self::Abgelehnt { .. } | Self::ValidationFailed { .. } => None,
        }
    }
}

// ── Zuordnungsermächtigung ────────────────────────────────────────────────────

/// What a 55071 / 55072 says beyond its MaBiS header: the Ermächtigung's key
/// and the day it starts or ends.
///
/// BK6-24-174 Anlage 3 (MaBiS) Kap. 10.2.1 (S. 119): „Die Ermächtigung erfolgt
/// je ZRT, BG, BK und LF ab einem bestimmten Zeitpunkt"; the BKV is the
/// sender. The NB keeps it as the Prüfgrundlage of `E_0622` Prüfschritt 60
/// („Dem NB liegt die Zuordnungsermächtigung vor und diese dient als
/// Prüfungsgrundlage für die GPKE", same page).
///
/// Every value is the counterparty's as it arrived — the inbound side stays
/// representable and is refused explicitly, never by an unconstructible type.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ZuordnungsermaechtigungAngaben {
    /// `SG12 NAD+VY` — the Lieferant the Ermächtigung names.
    pub lf_mp_id: String,
    /// `SG10 CCI+Z19` DE 7037 — the Bilanzkreis.
    pub bilanzkreis: String,
    /// `SG10 CCI+Z20` DE 7037 — the Bilanzierungsgebiet.
    pub bilanzierungsgebiet: String,
    /// `SG10 CCI+15++Z21` / `CAV` DE 7111 — the Zeitreihentyp.
    pub zeitreihentyp: String,
    /// The German day (`YYYYMMDD`) the Ermächtigung begins (`DTM+158`
    /// Bilanzierungsbeginn, 55071) or no longer covers (`DTM+159`
    /// Bilanzierungsende = Deaktivierungsdatum, 55072).
    pub datum: String,
    /// The German day (`YYYYMMDD`) of the message's `DTM+137`.
    pub nachrichtendatum: String,
}

impl ZuordnungsermaechtigungAngaben {
    /// The value a 55071/55072 must carry and does not, named.
    fn fehlend(&self) -> Vec<&'static str> {
        [
            ("SG12 NAD+VY (Lieferant)", &self.lf_mp_id),
            ("SG10 CCI+Z19 (Bilanzkreis)", &self.bilanzkreis),
            (
                "SG10 CCI+Z20 (Bilanzierungsgebiet)",
                &self.bilanzierungsgebiet,
            ),
            ("SG10 CCI+15++Z21 CAV (Zeitreihentyp)", &self.zeitreihentyp),
            ("SG4 DTM+158/159", &self.datum),
        ]
        .into_iter()
        .filter(|(_, v)| v.trim().is_empty())
        .map(|(name, _)| name)
        .collect()
    }
}

/// The `ProcessCompleted` payload a 55071 / 55072 leaves for the NB's
/// `marktd`, which keys the Ermächtigung on (BKV, LF, BK, BG, ZRT).
///
/// `vorgang` says whether `datum` opens the Ermächtigung or ends it.
#[must_use]
pub fn zuordnungsermaechtigung_payload(
    pid: Pruefidentifikator,
    vorgang: ZpVorgang,
    bkv: &MarktpartnerCode,
    z: &ZuordnungsermaechtigungAngaben,
) -> serde_json::Value {
    serde_json::json!({
        "pid":                 pid.as_u32(),
        "serie":               ZpSerie::Zuordnungsermaechtigung,
        "vorgang":             vorgang,
        "bkv_mp_id":           bkv.as_str(),
        "lf_mp_id":            z.lf_mp_id,
        "bilanzkreis":         z.bilanzkreis,
        "bilanzierungsgebiet": z.bilanzierungsgebiet,
        "zeitreihentyp":       z.zeitreihentyp,
        "datum":               z.datum,
        "nachrichtendatum":    z.nachrichtendatum,
    })
}

/// The Zuordnungsermächtigung a BKV issues on 55071 / 55072 — its (ZRT, BG,
/// BK, LF) key and the day.
///
/// Typed where [`ZuordnungsermaechtigungAngaben`] keeps strings: these values
/// are the BKV's own, so a Bilanzierungsgebiet in the Bilanzkreis field is
/// unconstructible rather than an Ermächtigung the NB checks every Anmeldung
/// against.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Zuordnungsermaechtigung {
    /// `SG12 NAD+VY` — the Lieferant ermächtigt to assign into the BK.
    pub lf: MarktpartnerCode,
    /// `SG10 CCI+Z19` — the Bilanzkreis.
    pub bilanzkreis: crate::BilanzkreisId,
    /// `SG10 CCI+Z20` — the Bilanzierungsgebiet.
    pub bilanzierungsgebiet: crate::BilanzierungsgebietId,
    /// `SG10 CCI+15++Z21` / `CAV` DE 7111 — the Zeitreihentyp code.
    pub zeitreihentyp: String,
    /// The German day the Ermächtigung begins (55071) or ends (55072).
    pub datum: time::Date,
}

impl Zuordnungsermaechtigung {
    /// The MaBiS rules on the day, for a message sent on `heute`.
    ///
    /// BK6-24-174 Anlage 3 (MaBiS): an Aktivierung „kann im
    /// Bilanzierungsmonat rückwirkend zum 1. des Bilanzierungsmonats erteilt
    /// werden" (Kap. 10.2.2 Nr. 1, S. 120); a Deaktivierung „kann nur zum 1.
    /// eines Bilanzierungsmonats 00:00 Uhr beendet werden" and „muss
    /// spätestens 5 WT vor dem angestrebten Deaktivierungsdatum erfolgen"
    /// (Kap. 10.3.2 Nr. 1, S. 122).
    fn verstoss(&self, vorgang: ZpVorgang, heute: time::Date) -> Option<String> {
        match vorgang {
            ZpVorgang::Aktivierung => {
                let monatserster = heute.replace_day(1).expect("day 1 exists");
                (self.datum < monatserster).then(|| {
                    format!(
                        "eine Aktivierung reicht höchstens bis zum {monatserster} zurück, nicht bis zum {}",
                        self.datum
                    )
                })
            }
            ZpVorgang::Deaktivierung => {
                if self.datum.day() != 1 {
                    return Some(format!(
                        "eine Deaktivierung endet nur zum 1. eines Bilanzierungsmonats, nicht zum {}",
                        self.datum
                    ));
                }
                let spaetestens = mako_fristen::checked_sub_werktage(
                    self.datum,
                    mako_fristen::vorlauf::ZUORDNUNGSERMAECHTIGUNG_DEAKTIVIERUNG_VORLAUF_WT,
                    mako_fristen::HolidayCalendar::BdewMaKo,
                )?;
                (heute > spaetestens).then(|| {
                    format!(
                        "eine Deaktivierung zum {} muss bis zum {spaetestens} gesendet sein",
                        self.datum
                    )
                })
            }
        }
    }

    /// The string form the NB's side records.
    #[must_use]
    pub fn angaben(&self, nachrichtendatum: time::Date) -> ZuordnungsermaechtigungAngaben {
        let tag = |d: time::Date| format!("{:04}{:02}{:02}", d.year(), d.month() as u8, d.day());
        ZuordnungsermaechtigungAngaben {
            lf_mp_id: self.lf.as_str().to_owned(),
            bilanzkreis: self.bilanzkreis.to_string(),
            bilanzierungsgebiet: self.bilanzierungsgebiet.to_string(),
            zeitreihentyp: self.zeitreihentyp.clone(),
            datum: tag(self.datum),
            nachrichtendatum: tag(nachrichtendatum),
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the MaBiS-ZP lifecycle workflow.
///
/// `Workflow::handle()` is pure — no I/O, no EDIFACT parsing, no store access.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum ZpLifecycleCommand {
    /// Inbound Anfrage received from the AS4 layer.
    ReceiveAnfrage {
        /// The request’s BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// Prüfidentifikator of the inbound UTILMD.
        ///
        /// Checked against the family, not used to find it: 55062/55063 are
        /// shared by eleven series.
        pid: Pruefidentifikator,
        /// Which Summenzeitreihe — and axis — the MaBiS-Zählpunkt belongs to.
        ///
        /// An explicit input because the PID does not carry it. A MaBiS-ZP is
        /// created **for** one Summenzeitreihe, so the adapter always knows.
        serie: ZpSerie,
        /// Activation or deactivation, from the message content.
        vorgang: ZpVorgang,
        /// MaBiS-Zählpunkt the Anfrage refers to, as it arrived.
        ///
        /// Deliberately a `String` and not
        /// [`MabisZaehlpunktId`](crate::MabisZaehlpunktId): this is a
        /// counterparty's value. Requiring the validated type would make a
        /// malformed Meldepunkt unconstructible, and the workflow could then
        /// neither record what arrived nor answer it with a proper Ablehnung.
        /// The outbound side — [`crate::Summenzeitreihe`] — uses the type,
        /// because that value is ours to get right.
        mabis_zp_id: String,
        /// GLN of the requesting party.
        sender: MarktpartnerCode,
        /// GLN of the receiving party.
        receiver: MarktpartnerCode,
        /// Billing period the activation takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if AHB profile validation passed.
        validation_passed: bool,
        /// Validation errors collected by the AHB validator.
        validation_errors: Vec<String>,
    },
    /// Inbound Weiterleitung (Prozessschritt 4): a MaBiS-ZP's Aktivierung or
    /// Deaktivierung forwarded to this participant, which records it and
    /// answers nothing ([`ZpSerie::weiterleitung_an`]).
    ///
    /// The fields are those of [`Self::ReceiveAnfrage`]; `pid` must be the
    /// series' Weiterleitung code — for the series sharing 55062/55063 the same
    /// code again, for the monatliche AAÜZ 55205/55208/55211/55214.
    ReceiveWeiterleitung {
        /// The forward's BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// Prüfidentifikator of the inbound UTILMD.
        pid: Pruefidentifikator,
        /// Which Summenzeitreihe — and axis — the MaBiS-Zählpunkt belongs to.
        serie: ZpSerie,
        /// Activation or deactivation.
        vorgang: ZpVorgang,
        /// MaBiS-Zählpunkt, as it arrived.
        mabis_zp_id: String,
        /// MP-ID of the forwarding party.
        sender: MarktpartnerCode,
        /// MP-ID of this participant.
        receiver: MarktpartnerCode,
        /// Billing period the Vorgang takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if AHB profile validation passed.
        validation_passed: bool,
        /// Validation errors collected by the AHB validator.
        validation_errors: Vec<String>,
    },
    /// Inbound 55071 / 55072 — a BKV activates or deactivates a
    /// Zuordnungsermächtigung at this NB.
    ///
    /// Its own command because the message is no MaBiS-Zählpunkt Anfrage: it
    /// names no Zählpunkt and no Abrechnungszeitraum, but the (ZRT, BG, BK, LF)
    /// key and a day (UTILMD AHB Strom 2.2 Kap. 13.5), which the NB keeps as
    /// the Prüfgrundlage of `E_0622` Prüfschritt 60.
    ReceiveZuordnungsermaechtigung {
        /// Prüfidentifikator of the inbound UTILMD — 55071 or 55072.
        pid: Pruefidentifikator,
        /// Aktivierung (55071) or Deaktivierung (55072).
        vorgang: ZpVorgang,
        /// MP-ID of the BKV (`NAD+MS`).
        sender: MarktpartnerCode,
        /// MP-ID of the NB (`NAD+MR`).
        receiver: MarktpartnerCode,
        /// EDIFACT document date as it arrived.
        document_date: String,
        /// The Ermächtigung's key and day, as they arrived.
        angaben: ZuordnungsermaechtigungAngaben,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if AHB profile validation passed.
        validation_passed: bool,
        /// Validation errors collected by the AHB validator.
        validation_errors: Vec<String>,
    },
    /// Send a 55071 / 55072 as the BKV to the NB.
    ///
    /// No Antwort follows: MaBiS Kap. 10.2.2 / 10.3.2 has the NB clear an
    /// error manually with the BKV, so the process ends once the message is
    /// queued.
    SendZuordnungsermaechtigung {
        /// Aktivierung (55071) or Deaktivierung (55072).
        vorgang: ZpVorgang,
        /// The key and the day.
        ermaechtigung: Zuordnungsermaechtigung,
        /// MP-ID of this BKV.
        sender: MarktpartnerCode,
        /// MP-ID of the NB.
        empfaenger: MarktpartnerCode,
        /// `BGM` DE 1004 and `IDE+24` DE 7402.
        original: ZpRequestReference,
        /// The German day the message is sent — the MaBiS date rules read it.
        heute: time::Date,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Raise the Aktivierung/Deaktivierung as the requesting party.
    ///
    /// The Prüfidentifikator is **not** an input: on this side it is ours to
    /// get right, and [`ZP_FAMILIEN`] already pairs it with the (series,
    /// Vorgang) the caller names.
    SendAnfrage {
        /// The validated UNH–UNT when the issuer supplies a complete document.
        reviewed_message: Option<String>,
        /// The request’s BGM document and IDE transaction numbers.
        original: ZpRequestReference,
        /// Which Summenzeitreihe — and axis — the MaBiS-Zählpunkt belongs to.
        serie: ZpSerie,
        /// Activation or deactivation.
        vorgang: ZpVorgang,
        /// MaBiS-Zählpunkt to activate or deactivate.
        ///
        /// The validated [`MabisZaehlpunktId`](crate::MabisZaehlpunktId) rather
        /// than the `String`
        /// [`ReceiveAnfrage`](Self::ReceiveAnfrage) keeps: this value is
        /// **ours**, produced from mako's own master data, so a Bilanzierungs­
        /// gebiet EIC in the Meldepunkt field must be a compile-time
        /// impossibility rather than a settlement filed against the wrong
        /// point. The same reasoning [`crate::Summenzeitreihe`] is built on.
        mabis_zp_id: crate::MabisZaehlpunktId,
        /// GLN of this participant.
        sender: MarktpartnerCode,
        /// GLN of the party that answers — the BIKO, or the benachbarter NB on
        /// the Netzzeitreihe axis.
        empfaenger: MarktpartnerCode,
        /// Billing period the activation takes effect in.
        billing_period: BillingPeriod,
        /// EDIFACT document date (`YYYYMMDD`) — the Bilanzierungsbeginn on an
        /// Aktivierung, the Bilanzierungsende on a Deaktivierung.
        document_date: String,
        /// EDIFACT message reference of the Anfrage.
        message_ref: MessageRef,
    },
    /// Apply the Antwort to an Anfrage this participant sent.
    ///
    /// Prozessschritt 2 of every Use-Case in this family: „Unverzüglich,
    /// spätestens jedoch 1 WT nach Erhalt der Aktivierung" resp. „der
    /// Deaktivierung".
    ReceiveAntwort {
        /// The peer's decision code (STS DE 9013).
        code: String,
        /// Antwort Prüfidentifikator of the inbound UTILMD.
        ///
        /// Checked against the family the Anfrage was sent for: an answer
        /// carrying another family's code is a routing error, not a variant.
        pid: Pruefidentifikator,
        /// `true` when the Anfrage was confirmed.
        ///
        /// A cluster, not a code. The inbound `SG4 STS+E01` DE 9013 is resolved
        /// against the Entscheidungsbaum DE 1131 names *before* the command is
        /// built, because the same code means opposite things in two trees.
        bestaetigt: bool,
        /// Begründung — required when `bestaetigt` is `false`.
        ///
        /// „Im Falle einer Ablehnung der Aktivierung durch den BIKO, erfolgt
        /// diese mit einer Begründung", so a rejection without one is an
        /// incomplete answer rather than a terse one.
        grund: Option<String>,
        /// EBD the Antwortcode was read against — `SG4 STS+E01` DE 1131.
        ebd: String,
        /// EDIFACT message reference of the Antwort.
        message_ref: MessageRef,
    },
    /// Send the Antwort for a received Anfrage.
    SendAntwort {
        /// `true` to confirm, `false` to reject.
        ///
        /// A cluster, not a code. `SG4 STS+E01` DE 9013 stays unstated until
        /// the twelve Entscheidungsbäume a 55064 is answered out of are
        /// catalogued in `mako_pruefung`: only `E_0010` and `E_0020` have
        /// walks today, and inventing a code for the other ten would put a
        /// fabricated Prüfschritt on a message that settles a
        /// Bilanzkreisabrechnung.
        bestaetigt: bool,
        /// Rejection reason — required when `bestaetigt` is `false`.
        grund: Option<String>,
    },
    /// Forward the confirmed activation to the downstream BKV.
    SendWeiterleitung {
        /// GLN of the BKV to forward to.
        empfaenger: MarktpartnerCode,
    },
}

impl CommandPayload for ZpLifecycleCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// MaBiS-ZP lifecycle workflow.
///
/// Handles activation and deactivation of the MaBiS-Zählpunkt, the
/// Zuordnungsermächtigung, and the AAÜZ/LF-AASZR series. See the module
/// documentation for the PID table and the state machine.
pub struct MabisZpLifecycleWorkflow;

impl Workflow for MabisZpLifecycleWorkflow {
    type State = ZpLifecycleState;
    type Event = ZpLifecycleEvent;
    type Command = ZpLifecycleCommand;

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            ZpLifecycleEvent::AnfrageErhalten {
                original,
                pruefidentifikator,
                vorgang,
                serie,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
                ..
            } => ZpLifecycleState::AnfrageErhalten(Box::new(ZpLifecycleData {
                reply: None,
                original: original.clone(),
                pruefidentifikator: *pruefidentifikator,
                vorgang: *vorgang,
                serie: *serie,
                mabis_zp_id: mabis_zp_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                billing_period: billing_period.clone(),
                document_date: document_date.clone(),
                message_ref: message_ref.clone(),
            })),

            ZpLifecycleEvent::WeiterleitungErhalten {
                original,
                pruefidentifikator,
                vorgang,
                serie,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
            } => ZpLifecycleState::Erfasst(Box::new(ZpLifecycleData {
                reply: None,
                original: Some(original.clone()),
                pruefidentifikator: *pruefidentifikator,
                vorgang: *vorgang,
                serie: *serie,
                mabis_zp_id: mabis_zp_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                billing_period: billing_period.clone(),
                document_date: document_date.clone(),
                message_ref: message_ref.clone(),
            })),

            ZpLifecycleEvent::ZuordnungsermaechtigungGesendet {
                original,
                pruefidentifikator,
                vorgang,
                sender,
                empfaenger,
                zuordnungsermaechtigung,
                message_ref,
            } => ZpLifecycleState::Erfasst(Box::new(ZpLifecycleData {
                reply: None,
                original: Some(original.clone()),
                pruefidentifikator: *pruefidentifikator,
                vorgang: *vorgang,
                serie: ZpSerie::Zuordnungsermaechtigung,
                mabis_zp_id: String::new(),
                sender: sender.clone(),
                receiver: empfaenger.clone(),
                billing_period: BillingPeriod::new(
                    zuordnungsermaechtigung.datum.get(..6).unwrap_or(""),
                ),
                document_date: zuordnungsermaechtigung.nachrichtendatum.clone(),
                message_ref: message_ref.clone(),
            })),

            ZpLifecycleEvent::AnfrageGesendet {
                original,
                pruefidentifikator,
                vorgang,
                serie,
                mabis_zp_id,
                sender,
                empfaenger,
                billing_period,
                document_date,
                message_ref,
            } => ZpLifecycleState::AnfrageGesendet(Box::new(ZpLifecycleData {
                reply: None,
                original: Some(original.clone()),
                pruefidentifikator: *pruefidentifikator,
                vorgang: *vorgang,
                serie: *serie,
                // One shape for both directions: `ZpLifecycleData` records what
                // is on the wire, and the wire carries a Zählpunktbezeichnung
                // either way. The typed identifier is what the *command* takes,
                // which is where a wrong value can still be refused.
                mabis_zp_id: mabis_zp_id.as_str().to_owned(),
                sender: sender.clone(),
                receiver: empfaenger.clone(),
                billing_period: billing_period.clone(),
                document_date: document_date.clone(),
                message_ref: message_ref.clone(),
            })),

            ZpLifecycleEvent::AntwortErhalten {
                bestaetigt,
                code,
                grund,
                ..
            } => match state {
                ZpLifecycleState::AnfrageGesendet(mut d) => {
                    d.reply = Some((code.clone(), grund.clone()));
                    if *bestaetigt {
                        ZpLifecycleState::AntwortBestaetigt(d)
                    } else {
                        ZpLifecycleState::Abgelehnt {
                            sent_request: Some(d),
                            grund: grund.clone().unwrap_or_default(),
                        }
                    }
                }
                other => other,
            },

            ZpLifecycleEvent::Erfasst { .. } => match state {
                ZpLifecycleState::AnfrageErhalten(d) => ZpLifecycleState::Erfasst(d),
                other => other,
            },

            ZpLifecycleEvent::AntwortGesendet {
                bestaetigt, grund, ..
            } => match state {
                ZpLifecycleState::AnfrageErhalten(d) => {
                    if *bestaetigt {
                        ZpLifecycleState::Bestaetigt(d)
                    } else {
                        ZpLifecycleState::Abgelehnt {
                            sent_request: None,
                            grund: grund.clone().unwrap_or_default(),
                        }
                    }
                }
                other => other,
            },

            ZpLifecycleEvent::WeiterleitungGesendet { .. } => match state {
                ZpLifecycleState::Bestaetigt(d) => ZpLifecycleState::Weitergeleitet(d),
                other => other,
            },

            ZpLifecycleEvent::ValidationFailed { reason } => ZpLifecycleState::ValidationFailed {
                reason: reason.clone(),
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            ZpLifecycleCommand::ReceiveAnfrage {
                original,
                pid,
                serie,
                vorgang,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, ZpLifecycleState::New) {
                    // Idempotent: a redelivered Anfrage is a no-op.
                    return Ok(vec![].into());
                }

                if !original.identifies(serie, mabis_zp_id.as_str()) {
                    return Err(WorkflowError::rejected(
                        "a MaBiS-ZP request requires BGM, IDE and the delivery points of its series",
                    ));
                }

                let Some(familie) = familie_for(serie, vorgang) else {
                    return Err(WorkflowError::rejected(format!(
                        "{} kennt keinen Vorgang {vorgang:?}",
                        serie.label()
                    )));
                };

                // 55062/55063 are shared by eleven series, so the PID cannot
                // identify the family — but it can still contradict it, and a
                // 55197 filed against the Netzzeitreihe is a routing error, not
                // a variant.
                if familie.anfrage != pid.as_u32() {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} passt nicht zu {} / {vorgang:?} — erwartet {}",
                        serie.label(),
                        familie.anfrage
                    )));
                }

                // A series a Festlegung has repealed cannot be activated for a
                // Bilanzierungsmonat that starts after it ends: BK6-23-241
                // Tenorziffer 5 repeals the tägliche AAÜZ with the end of
                // 30.09.2026, and a MaBiS-ZP activated into October contributes
                // to a Summenzeitreihe that no longer exists — the Abrechnung
                // never arrives and nothing else says why.
                if vorgang == ZpVorgang::Aktivierung
                    && let Some(beginn) = abrechnungszeitraum_beginn(billing_period.as_str())
                    && !serie.gilt_am(beginn)
                {
                    return Err(WorkflowError::rejected(format!(
                        "{} endet am {} und kann für den Abrechnungszeitraum {} \
                         nicht mehr aktiviert werden",
                        serie.label(),
                        serie
                            .endet_am()
                            .expect("gilt_am was false, so there is an end date"),
                        billing_period.as_str()
                    )));
                }

                if !validation_passed {
                    return Ok(vec![ZpLifecycleEvent::ValidationFailed {
                        reason: validation_errors.join("; "),
                    }]
                    .into());
                }

                // A 55071 / 55072 carries an Ermächtigung, not a Zählpunkt;
                // recorded through this arm the NB would hold an authorisation
                // it cannot check an Anmeldung against.
                if serie == ZpSerie::Zuordnungsermaechtigung {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} ist eine Zuordnungsermächtigung und wird mit ihren \
                         Angaben (ZRT, BG, BK, LF) empfangen, nicht als MaBiS-ZP-Anfrage"
                    )));
                }

                let erhalten = ZpLifecycleEvent::AnfrageErhalten {
                    original: Some(original),
                    pruefidentifikator: pid,
                    vorgang: familie.vorgang,
                    serie: familie.serie,
                    mabis_zp_id,
                    sender,
                    receiver,
                    billing_period,
                    document_date,
                    zuordnungsermaechtigung: None,
                    message_ref: message_ref.clone(),
                };

                // A family with no Antwort PID is terminal on arrival. Leaving
                // it in `AnfrageErhalten` would model an obligation the AHB
                // does not define.
                if familie.antwort.is_none() {
                    return Ok(vec![erhalten, ZpLifecycleEvent::Erfasst { message_ref }].into());
                }

                Ok(vec![erhalten].into())
            }

            ZpLifecycleCommand::ReceiveWeiterleitung {
                original,
                pid,
                serie,
                vorgang,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, ZpLifecycleState::New) {
                    // Idempotent: a redelivered Weiterleitung is a no-op.
                    return Ok(vec![].into());
                }
                if !original.identifies(serie, mabis_zp_id.as_str()) {
                    return Err(WorkflowError::rejected(
                        "a MaBiS-ZP Weiterleitung requires BGM, IDE and the delivery points of its series",
                    ));
                }
                let familie = familie_for(serie, vorgang)
                    .filter(|f| f.weiterleitung == Some(pid.as_u32()))
                    .ok_or_else(|| {
                        WorkflowError::rejected(format!(
                            "PID {pid} ist keine Weiterleitung von {} / {vorgang:?}",
                            serie.label()
                        ))
                    })?;
                if !validation_passed {
                    return Ok(vec![ZpLifecycleEvent::ValidationFailed {
                        reason: validation_errors.join("; "),
                    }]
                    .into());
                }
                Ok(vec![ZpLifecycleEvent::WeiterleitungErhalten {
                    original,
                    pruefidentifikator: pid,
                    vorgang: familie.vorgang,
                    serie: familie.serie,
                    mabis_zp_id,
                    sender,
                    receiver,
                    billing_period,
                    document_date,
                    message_ref,
                }]
                .into())
            }

            ZpLifecycleCommand::ReceiveZuordnungsermaechtigung {
                pid,
                vorgang,
                sender,
                receiver,
                document_date,
                angaben,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, ZpLifecycleState::New) {
                    // Idempotent: a redelivered Anfrage is a no-op.
                    return Ok(vec![].into());
                }
                let familie = familie_for(ZpSerie::Zuordnungsermaechtigung, vorgang)
                    .filter(|f| f.anfrage == pid.as_u32())
                    .ok_or_else(|| {
                        WorkflowError::rejected(format!(
                            "PID {pid} ist keine Zuordnungsermächtigung ({vorgang:?})"
                        ))
                    })?;
                if !validation_passed {
                    return Ok(vec![ZpLifecycleEvent::ValidationFailed {
                        reason: validation_errors.join("; "),
                    }]
                    .into());
                }
                // The NB checks every Strom Anmeldung against this, so one that
                // names no complete key authorises nothing and is refused.
                let fehlend = angaben.fehlend();
                if !fehlend.is_empty() {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid}: der Zuordnungsermächtigung fehlt {}",
                        fehlend.join(", ")
                    )));
                }
                let payload = zuordnungsermaechtigung_payload(pid, vorgang, &sender, &angaben);
                let events = vec![
                    ZpLifecycleEvent::AnfrageErhalten {
                        original: None,
                        pruefidentifikator: pid,
                        vorgang: familie.vorgang,
                        serie: familie.serie,
                        mabis_zp_id: String::new(),
                        sender,
                        receiver,
                        billing_period: BillingPeriod::new(angaben.datum.get(..6).unwrap_or("")),
                        document_date,
                        zuordnungsermaechtigung: Some(angaben),
                        message_ref: message_ref.clone(),
                    },
                    // No Antwort: MaBiS Kap. 10.2.2 / 10.3.2 has the NB clear an
                    // error manually with the BKV, not answer.
                    ZpLifecycleEvent::Erfasst { message_ref },
                ];
                // The NB's marktd keeps the Ermächtigung from this
                // notification; nothing else carries it off the process.
                Ok(WorkflowOutput {
                    events,
                    outbox: vec![PendingOutbox::new("ProcessCompleted", "", payload)],
                    deadlines: Vec::new(),
                })
            }

            ZpLifecycleCommand::SendZuordnungsermaechtigung {
                vorgang,
                ermaechtigung,
                sender,
                empfaenger,
                original,
                heute,
                message_ref,
            } => {
                if !matches!(state, ZpLifecycleState::New) {
                    // Idempotent: a retried dispatch is a no-op.
                    return Ok(vec![].into());
                }
                let familie = familie_for(ZpSerie::Zuordnungsermaechtigung, vorgang)
                    .expect("both Vorgänge of the Zuordnungsermächtigung are families");
                if original.document.trim().is_empty() || original.transaction.trim().is_empty() {
                    return Err(WorkflowError::rejected(
                        "a Zuordnungsermächtigung requires BGM and IDE numbers",
                    ));
                }
                if ermaechtigung.zeitreihentyp.trim().is_empty() {
                    return Err(WorkflowError::rejected(
                        "a Zuordnungsermächtigung requires its Zeitreihentyp",
                    ));
                }
                if let Some(verstoss) = ermaechtigung.verstoss(vorgang, heute) {
                    return Err(WorkflowError::rejected(verstoss));
                }
                let pid = Pruefidentifikator::new(familie.anfrage).map_err(|e| {
                    WorkflowError::rejected(format!("invalid Anfrage PID {}: {e}", familie.anfrage))
                })?;
                let angaben = ermaechtigung.angaben(heute);
                // UTILMD AHB Strom 2.2 Kap. 13.5: `SG4 DTM+158` / `159`, one
                // `SG8 SEQ+Z22` with the Bilanzierungsgebiet, Bilanzkreis and
                // Zeitreihentyp, and the Lieferant in `SG12 NAD+VY`.
                let cci = |kategorie: &str, wert: &str| mako_engine::payload::StammdatenSegment {
                    tag: "CCI".into(),
                    elemente: vec![vec![kategorie.into()], vec![], vec![wert.into()]],
                };
                let mut payload = UtilmdPayload {
                    pid: familie.anfrage,
                    document_number: Some(original.document.clone()),
                    vorgangsnummer: Some(original.transaction.clone()),
                    sender: sender.as_str().to_owned(),
                    receiver: Some(empfaenger.as_str().to_owned()),
                    beteiligte_marktpartner: vec![ermaechtigung.lf.as_str().to_owned()],
                    stammdaten: mako_engine::payload::Stammdaten {
                        bloecke: vec![mako_engine::payload::StammdatenBlock {
                            seq: "Z22".into(),
                            zeitraum_id: None,
                            segmente: vec![
                                cci("Z20", ermaechtigung.bilanzierungsgebiet.as_ref()),
                                cci("Z19", ermaechtigung.bilanzkreis.as_ref()),
                                cci("15", "Z21"),
                                mako_engine::payload::StammdatenSegment {
                                    tag: "CAV".into(),
                                    elemente: vec![vec![ermaechtigung.zeitreihentyp.clone()]],
                                },
                            ],
                        }],
                        ..Default::default()
                    },
                    ..Default::default()
                };
                match vorgang {
                    ZpVorgang::Aktivierung => {
                        payload.bilanzierungsbeginn = Some(angaben.datum.clone());
                    }
                    ZpVorgang::Deaktivierung => {
                        payload.bilanzierungsende = Some(angaben.datum.clone());
                    }
                }
                Ok(WorkflowOutput {
                    events: vec![ZpLifecycleEvent::ZuordnungsermaechtigungGesendet {
                        original,
                        pruefidentifikator: pid,
                        vorgang,
                        sender,
                        empfaenger: empfaenger.clone(),
                        zuordnungsermaechtigung: angaben,
                        message_ref,
                    }],
                    outbox: vec![PendingOutbox::typed(empfaenger.as_str(), &payload)],
                    deadlines: vec![],
                })
            }

            ZpLifecycleCommand::SendAnfrage {
                reviewed_message,
                original,
                serie,
                vorgang,
                mabis_zp_id,
                sender,
                empfaenger,
                billing_period,
                document_date,
                message_ref,
            } => {
                if !matches!(state, ZpLifecycleState::New) {
                    // Idempotent: a retried dispatch is a no-op.
                    return Ok(vec![].into());
                }

                if !original.identifies(serie, mabis_zp_id.as_str()) {
                    return Err(WorkflowError::rejected(
                        "a MaBiS-ZP request requires BGM, IDE and the delivery points of its series",
                    ));
                }

                let Some(familie) = familie_for(serie, vorgang) else {
                    return Err(WorkflowError::rejected(format!(
                        "{} kennt keinen Vorgang {vorgang:?}",
                        serie.label()
                    )));
                };

                // The same end-date rule the receiving side applies, and it
                // binds harder here: refusing our *own* Aktivierung inside the
                // submission window is cheaper than a Summenzeitreihe the BIKO
                // will never settle.
                if vorgang == ZpVorgang::Aktivierung
                    && let Some(beginn) = abrechnungszeitraum_beginn(billing_period.as_str())
                    && !serie.gilt_am(beginn)
                {
                    return Err(WorkflowError::rejected(format!(
                        "{} endet am {} und kann für den Abrechnungszeitraum {} \
                         nicht mehr aktiviert werden",
                        serie.label(),
                        serie
                            .endet_am()
                            .expect("gilt_am was false, so there is an end date"),
                        billing_period.as_str()
                    )));
                }

                let pid = Pruefidentifikator::new(familie.anfrage).map_err(|e| {
                    WorkflowError::rejected(format!("invalid Anfrage PID {}: {e}", familie.anfrage))
                })?;

                // The keys are the UTILMD renderer's, and the same ones
                // `SendAntwort` writes: a MaBiS Vorgang names a MaBiS-Zählpunkt
                // and no Marktlokation, and `SG4 DTM+158` carries the
                // Bilanzierungsbeginn on an Aktivierung, `DTM+159` the
                // Bilanzierungsende on a Deaktivierung (UTILMD AHB Strom 2.2
                // Kap. 13.3).
                let mut payload = UtilmdPayload {
                    pid: familie.anfrage,
                    document_number: Some(original.document.clone()),
                    related_mabis_point: original.related_point.clone(),
                    vorgangsnummer: Some(original.transaction.clone()),
                    sender: sender.as_str().to_owned(),
                    receiver: Some(empfaenger.as_str().to_owned()),
                    mabis_zaehlpunkt: Some(mabis_zp_id.as_str().to_owned()),
                    ..Default::default()
                };
                match vorgang {
                    ZpVorgang::Aktivierung => {
                        payload.bilanzierungsbeginn = Some(document_date.clone());
                    }
                    ZpVorgang::Deaktivierung => {
                        payload.bilanzierungsende = Some(document_date.clone());
                    }
                }
                let outbox = if let Some(wire) = reviewed_message {
                    PendingOutbox::typed(
                        empfaenger.as_str(),
                        &mako_engine::payload::CompleteUtilmdPayload {
                            pid: familie.anfrage,
                            sender: sender.as_str().into(),
                            receiver: empfaenger.as_str().into(),
                            vorgangsnummer: original.transaction.clone(),
                            nachricht: wire,
                        },
                    )
                } else {
                    PendingOutbox::typed(empfaenger.as_str(), &payload)
                };

                Ok(WorkflowOutput {
                    events: vec![ZpLifecycleEvent::AnfrageGesendet {
                        original,
                        pruefidentifikator: pid,
                        vorgang: familie.vorgang,
                        serie: familie.serie,
                        mabis_zp_id,
                        sender,
                        empfaenger,
                        billing_period,
                        document_date,
                        message_ref,
                    }],
                    outbox: vec![outbox],
                    deadlines: vec![],
                })
            }

            ZpLifecycleCommand::ReceiveAntwort {
                pid,
                code,
                bestaetigt,
                grund,
                ebd,
                message_ref,
            } => {
                let data = state.sent_request().ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "ReceiveAntwort requires state AnfrageGesendet, got {}",
                        state.label()
                    ))
                })?;
                let familie = familie_for(data.serie, data.vorgang).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "keine Familie für {} / {:?}",
                        data.serie.label(),
                        data.vorgang
                    ))
                })?;

                // A record-only family has no Prozessschritt 2, so an answer to
                // one is a message the Festlegung does not define. Applying it
                // would close a process on an obligation that never existed.
                let Some(antwort_pid_code) = familie.antwort else {
                    return Err(WorkflowError::rejected(format!(
                        "{} (Anfrage {}) definiert keine Antwort",
                        familie.serie.label(),
                        familie.anfrage
                    )));
                };

                if antwort_pid_code != pid.as_u32() {
                    return Err(WorkflowError::rejected(format!(
                        "Antwort-PID {pid} passt nicht zu {} / {:?} — erwartet {antwort_pid_code}",
                        familie.serie.label(),
                        familie.vorgang
                    )));
                }

                if familie.antwort_ebd != Some(ebd.as_str())
                    || antwort_ist_zustimmung(&ebd, &code) != Some(bestaetigt)
                {
                    return Err(WorkflowError::rejected(
                        "the decision does not belong to the issued MaBiS-ZP request",
                    ));
                }
                if let Some((accepted_code, accepted_reason)) = &data.reply {
                    if accepted_code == &code && accepted_reason == &grund {
                        return Ok(vec![].into());
                    }
                    return Err(WorkflowError::rejected(
                        "a different reply is already recorded",
                    ));
                }
                if !bestaetigt && grund.as_ref().is_none_or(|g| g.trim().is_empty()) {
                    return Err(WorkflowError::rejected(
                        "a rejecting Antwort requires a reason".to_owned(),
                    ));
                }

                Ok(vec![ZpLifecycleEvent::AntwortErhalten {
                    code,
                    antwort_pid: pid,
                    ebd,
                    bestaetigt,
                    grund,
                    message_ref,
                }]
                .into())
            }

            ZpLifecycleCommand::SendAntwort { bestaetigt, grund } => {
                let ZpLifecycleState::AnfrageErhalten(data) = state else {
                    return Err(WorkflowError::rejected(format!(
                        "SendAntwort requires state AnfrageErhalten, got {}",
                        state.label()
                    )));
                };

                let familie = familie_for(data.serie, data.vorgang).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "keine Familie für {} / {:?}",
                        data.serie.label(),
                        data.vorgang
                    ))
                })?;

                let (Some(antwort_pid_code), Some(ebd)) = (familie.antwort, familie.antwort_ebd)
                else {
                    return Err(WorkflowError::rejected(format!(
                        "{} (Anfrage {}) definiert keine Antwort",
                        familie.serie.label(),
                        familie.anfrage
                    )));
                };

                if !bestaetigt && grund.as_ref().is_none_or(|g| g.trim().is_empty()) {
                    return Err(WorkflowError::rejected(
                        "a rejecting Antwort requires a reason".to_owned(),
                    ));
                }

                let antwort_pid = Pruefidentifikator::new(antwort_pid_code).map_err(|e| {
                    WorkflowError::rejected(format!("invalid Antwort PID {antwort_pid_code}: {e}"))
                })?;

                // The keys are the UTILMD renderer's. A MaBiS Vorgang names a
                // **MaBiS-Zählpunkt** and no Marktlokation, so the ZP is the
                // primary `SG5 LOC+Z15`; the answer travels back the way the
                // Anfrage came, so the parties swap.
                let mut payload = UtilmdPayload {
                    pid: antwort_pid_code,
                    related_mabis_point: data
                        .original
                        .as_ref()
                        .and_then(|r| r.related_point.clone()),
                    referenz_vorgangsnummer: Some(
                        data.original
                            .as_ref()
                            .ok_or_else(|| {
                                WorkflowError::rejected(
                                    "the MaBiS-ZP request has no original transaction",
                                )
                            })?
                            .transaction
                            .clone(),
                    ),
                    sender: data.receiver.as_str().to_owned(),
                    receiver: Some(data.sender.as_str().to_owned()),
                    mabis_zaehlpunkt: Some(data.mabis_zp_id.clone()),
                    // `SG4 STS+E01` DE 1131 — the tree this answer belongs to.
                    // 55064 is answered out of twelve of them, so the Antwort
                    // is unreadable without it. DE 9013 is not stated: see
                    // `SendAntwort`.
                    antwort_codeliste: Some(ebd.to_owned()),
                    bemerkung: grund.clone(),
                    ..Default::default()
                };
                // `SG4 DTM+158` on an answer to an Aktivierung, `DTM+159` on
                // one to a Deaktivierung (UTILMD AHB Strom 2.2 Kap. 13.3,
                // Bedingungen `[30]`/`[34]`). The lifecycle has no
                // Vertragsdatum: a Zählpunkt has no contract.
                match data.vorgang {
                    ZpVorgang::Aktivierung => {
                        payload.bilanzierungsbeginn = Some(data.document_date.clone());
                    }
                    ZpVorgang::Deaktivierung => {
                        payload.bilanzierungsende = Some(data.document_date.clone());
                    }
                }
                let outbox = PendingOutbox::typed(data.sender.as_str(), &payload);

                Ok(WorkflowOutput {
                    events: vec![ZpLifecycleEvent::AntwortGesendet {
                        antwort_pid,
                        ebd: ebd.to_owned(),
                        bestaetigt,
                        grund,
                    }],
                    outbox: vec![outbox],
                    deadlines: vec![],
                })
            }

            ZpLifecycleCommand::SendWeiterleitung { empfaenger } => {
                let ZpLifecycleState::Bestaetigt(data) = state else {
                    return Err(WorkflowError::rejected(format!(
                        "SendWeiterleitung requires state Bestaetigt, got {}",
                        state.label()
                    )));
                };

                let familie = familie_for(data.serie, data.vorgang).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "keine Familie für {} / {:?}",
                        data.serie.label(),
                        data.vorgang
                    ))
                })?;

                let Some(weiterleitung) = familie.weiterleitung else {
                    return Err(WorkflowError::rejected(format!(
                        "{} (Anfrage {}) definiert keine Weiterleitung",
                        familie.serie.label(),
                        familie.anfrage
                    )));
                };

                let weiterleitung_pid = Pruefidentifikator::new(weiterleitung).map_err(|e| {
                    WorkflowError::rejected(format!(
                        "invalid Weiterleitung PID {weiterleitung}: {e}"
                    ))
                })?;

                let outbox = PendingOutbox::typed(
                    empfaenger.as_str(),
                    &UtilmdPayload {
                        pid: weiterleitung,
                        sender: data.receiver.as_str().to_owned(),
                        receiver: Some(empfaenger.as_str().to_owned()),
                        related_mabis_point: data
                            .original
                            .as_ref()
                            .and_then(|r| r.related_point.clone()),
                        mabis_zaehlpunkt: Some(data.mabis_zp_id.clone()),
                        bilanzierungsbeginn: Some(data.document_date.clone()),
                        ..Default::default()
                    },
                );

                Ok(WorkflowOutput {
                    events: vec![ZpLifecycleEvent::WeiterleitungGesendet {
                        weiterleitung_pid,
                        empfaenger,
                    }],
                    outbox: vec![outbox],
                    deadlines: vec![],
                })
            }
        }
    }
}

/// First day of the month a [`BillingPeriod`] names, where it names one.
///
/// The value is a counterparty's and its shape is AHB-dependent — `YYYYMM` or
/// `YYYYMMDD-YYYYMMDD` — so only the leading `YYYYMM` is read, and anything else
/// answers `None`. A period that cannot be read is not evidence of a period out
/// of range.
fn abrechnungszeitraum_beginn(period: &str) -> Option<time::Date> {
    // `YYYYMM`, `YYYY-MM` and `YYYYMMDD-YYYYMMDD` all appear across AHB
    // versions, so the separator is ignored and the leading six digits are read.
    let digits: String = period
        .chars()
        .filter(char::is_ascii_digit)
        .take(6)
        .collect();
    if digits.len() != 6 {
        return None;
    }
    let year: i32 = digits[..4].parse().ok()?;
    let month = time::Month::try_from(digits[4..6].parse::<u8>().ok()?).ok()?;
    time::Date::from_calendar_date(year, month, 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp(s: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(s)
    }

    fn receive(serie: ZpSerie, vorgang: ZpVorgang) -> ZpLifecycleCommand {
        let pid = familie_for(serie, vorgang).expect("in the table").anfrage;
        receive_with_pid(serie, vorgang, pid)
    }

    fn receive_with_pid(serie: ZpSerie, vorgang: ZpVorgang, pid: u32) -> ZpLifecycleCommand {
        ZpLifecycleCommand::ReceiveAnfrage {
            original: ZpRequestReference {
                document: "DOC-1".into(),
                transaction: "TX-1".into(),
                related_point: (serie == ZpSerie::NetzgangzeitreiheNzr)
                    .then(|| "DE0004096999000000000000000000009".into()),
            },
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            serie,
            vorgang,
            mabis_zp_id: "DE0001112223334445556667778889990".to_owned(),
            sender: mp("9900123456789"),
            receiver: mp("9900987654321"),
            billing_period: BillingPeriod::new("2026-07"),
            document_date: "20260701".to_owned(),
            message_ref: MessageRef::new("MSG-1"),
            validation_passed: true,
            validation_errors: vec![],
        }
    }

    fn receive_ermaechtigung(vorgang: ZpVorgang) -> ZpLifecycleCommand {
        let pid = familie_for(ZpSerie::Zuordnungsermaechtigung, vorgang)
            .expect("in the table")
            .anfrage;
        ZpLifecycleCommand::ReceiveZuordnungsermaechtigung {
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            vorgang,
            sender: mp("9900123456789"),
            receiver: mp("9900987654321"),
            document_date: "202607011000+00".to_owned(),
            angaben: ermaechtigung(),
            message_ref: MessageRef::new("MSG-1"),
            validation_passed: true,
            validation_errors: vec![],
        }
    }

    fn ermaechtigung() -> ZuordnungsermaechtigungAngaben {
        ZuordnungsermaechtigungAngaben {
            lf_mp_id: "9900357000004".to_owned(),
            bilanzkreis: "11XBK-LF-------9".to_owned(),
            bilanzierungsgebiet: "11YB-TENNET----U".to_owned(),
            zeitreihentyp: "SLS".to_owned(),
            datum: "20260801".to_owned(),
            nachrichtendatum: "20260701".to_owned(),
        }
    }

    fn receive_for_period(serie: ZpSerie, vorgang: ZpVorgang, period: &str) -> ZpLifecycleCommand {
        let mut cmd = receive(serie, vorgang);
        if let ZpLifecycleCommand::ReceiveAnfrage {
            ref mut billing_period,
            ..
        } = cmd
        {
            *billing_period = BillingPeriod::new(period);
        }
        cmd
    }

    const ZP: &str = "DE0001112223334445556667778889990";

    fn send(serie: ZpSerie, vorgang: ZpVorgang) -> ZpLifecycleCommand {
        ZpLifecycleCommand::SendAnfrage {
            reviewed_message: None,
            original: ZpRequestReference {
                document: "DOC-1".into(),
                transaction: "TX-1".into(),
                related_point: (serie == ZpSerie::NetzgangzeitreiheNzr)
                    .then(|| "DE0004096999000000000000000000009".into()),
            },
            serie,
            vorgang,
            mabis_zp_id: crate::MabisZaehlpunktId::new(ZP).expect("33 characters"),
            sender: mp("9900987654321"),
            empfaenger: mp("9900123456789"),
            billing_period: BillingPeriod::new("2026-07"),
            document_date: "20260701".to_owned(),
            message_ref: MessageRef::new("MSG-OUT-1"),
        }
    }

    /// Drive `serie`/`vorgang` to `AnfrageGesendet`.
    fn gesendet(serie: ZpSerie, vorgang: ZpVorgang) -> ZpLifecycleState {
        let out = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, send(serie, vorgang))
            .expect("accepted");
        fold(&out.events)
    }

    fn antwort(pid: u32, bestaetigt: bool, grund: Option<&str>) -> ZpLifecycleCommand {
        let ebd = if pid == 55210 { "E_0078" } else { "E_0071" };
        let code = if bestaetigt {
            mako_pruefung::mabis::codes::zustimmung(ebd).unwrap().code
        } else {
            ["A01", "A02", "A03", "A04", "A05", "A06"]
                .into_iter()
                .find(|code| antwort_ist_zustimmung(ebd, code) == Some(false))
                .unwrap()
        };
        ZpLifecycleCommand::ReceiveAntwort {
            code: code.into(),
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            bestaetigt,
            grund: grund.map(ToOwned::to_owned),
            ebd: ebd.into(),
            message_ref: MessageRef::new("MSG-IN-1"),
        }
    }

    fn fold(events: &[ZpLifecycleEvent]) -> ZpLifecycleState {
        events.iter().fold(ZpLifecycleState::default(), |s, e| {
            MabisZpLifecycleWorkflow::apply(s, e)
        })
    }

    // ── Table integrity ─────────────────────────────────────────────────────

    #[test]
    fn verlauf_states_the_messages_and_nothing_else() {
        assert_eq!(
            ZpLifecycleEvent::AntwortGesendet {
                antwort_pid: Pruefidentifikator::const_new(55064),
                ebd: "E_0001".to_owned(),
                bestaetigt: true,
                grund: None,
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55064),
                message_ref: None,
            })
        );
        assert_eq!(
            ZpLifecycleEvent::Erfasst {
                message_ref: MessageRef::new("UTILMD-1"),
            }
            .verlauf(),
            None
        );
    }

    #[test]
    fn every_series_has_exactly_one_row_per_vorgang() {
        for f in ZP_FAMILIEN {
            for vorgang in [ZpVorgang::Aktivierung, ZpVorgang::Deaktivierung] {
                let rows = ZP_FAMILIEN
                    .iter()
                    .filter(|r| r.serie == f.serie && r.vorgang == vorgang)
                    .count();
                assert_eq!(rows, 1, "{} / {vorgang:?}", f.serie.label());
            }
        }
    }

    #[test]
    fn an_antwort_pid_always_comes_with_its_tree() {
        // An answer code without a Codeliste to read it against is not an
        // answer — 55064 alone says nothing.
        for f in ZP_FAMILIEN {
            assert_eq!(
                f.antwort.is_some(),
                f.antwort_ebd.is_some(),
                "{} / {:?}",
                f.serie.label(),
                f.vorgang
            );
            if let Some(tree) = f.antwort_ebd {
                assert!(
                    mako_pruefung::mabis::MABIS_TREES
                        .iter()
                        .any(|(id, codes)| *id == tree && !codes.is_empty()),
                    "{tree} has no reply codes"
                );
            }
        }
    }

    #[test]
    fn the_generic_codes_are_shared_by_eleven_series() {
        // This is the fact the whole module is shaped around: 55062/55063 do
        // not identify a process.
        let akt = serien_fuer_pid(55062);
        let deakt = serien_fuer_pid(55063);
        assert_eq!(akt.len(), 11, "55062 is shared: {akt:?}");
        assert_eq!(deakt.len(), 11, "55063 is shared: {deakt:?}");
    }

    #[test]
    fn the_shared_antwort_pid_reads_out_of_twelve_different_trees() {
        let mut ebds: Vec<&str> = ZP_FAMILIEN
            .iter()
            .filter(|f| f.antwort == Some(55064))
            .map(|f| f.antwort_ebd.expect("paired"))
            .collect();
        let total = ebds.len();
        ebds.sort_unstable();
        ebds.dedup();
        assert_eq!(
            total, 12,
            "twelve (series, direction) pairs answer with 55064"
        );
        assert_eq!(ebds.len(), 12, "and no two of them share a tree: {ebds:?}");
    }

    #[test]
    fn six_of_the_eleven_generic_series_answer_and_five_do_not() {
        let generic = |with_antwort: bool| {
            ZP_FAMILIEN
                .iter()
                .filter(|f| f.anfrage == 55062 && f.antwort.is_some() == with_antwort)
                .count()
        };
        assert_eq!(
            generic(true),
            6,
            "an implementation that never answers 55062 drops six obligations"
        );
        assert_eq!(
            generic(false),
            5,
            "modelling 55062 → 55064 invents five obligations"
        );
    }

    #[test]
    fn the_generic_weiterleitung_re_uses_the_request_code() {
        // Prozessschritt 4 is another 55062/55063 to the downstream party, not
        // a distinct PID.
        for f in ZP_FAMILIEN.iter().filter(|f| f.anfrage == 55062) {
            if let Some(w) = f.weiterleitung {
                assert_eq!(w, 55062, "{}", f.serie.label());
            }
        }
    }

    #[test]
    fn all_pids_covers_anfragen_answers_and_weiterleitungen() {
        let pids = all_pids();
        for f in ZP_FAMILIEN {
            assert!(pids.contains(&f.anfrage));
            for p in [f.antwort, f.weiterleitung].into_iter().flatten() {
                assert!(pids.contains(&p), "{p} missing from all_pids()");
            }
        }
        let expected: Vec<u32> = vec![
            55062, 55063, 55064, 55071, 55072, 55197, 55198, 55199, 55200, 55203, 55204, 55205,
            55206, 55207, 55208, 55209, 55210, 55211, 55212, 55213, 55214,
            // NZR-EMob Zuordnung des ZP der NGZ zur NZR (AHB Kap. 13.16).
            55235, 55236, 55237,
        ];
        assert_eq!(pids, expected);
    }

    /// The NZR-EMob Zuordnung des ZP der NGZ zur NZR — its own Anfrage codes,
    /// one shared Antwort code, two different trees.
    #[test]
    fn the_ngz_zuordnung_answers_one_pid_out_of_two_trees() {
        let auf = familie_for(ZpSerie::NetzgangzeitreiheNzr, ZpVorgang::Aktivierung)
            .expect("Zuordnung is a family");
        let ab = familie_for(ZpSerie::NetzgangzeitreiheNzr, ZpVorgang::Deaktivierung)
            .expect("Beendigung is a family");

        assert_eq!((auf.anfrage, ab.anfrage), (55235, 55236));

        // One Antwort code for both directions. Reading the tree off the
        // Antwort PID would therefore be impossible — which is exactly why the
        // EBD is its own column and the workflow never derives it.
        assert_eq!(auf.antwort, ab.antwort, "55237 answers both");
        assert_eq!(auf.antwort, Some(55237));
        assert_eq!(auf.antwort_ebd, Some("E_0102"));
        assert_eq!(ab.antwort_ebd, Some("E_0103"));
        assert_ne!(auf.antwort_ebd, ab.antwort_ebd);

        // The ÜNB copy is the same code re-addressed, sent only once the
        // neighbouring NB has confirmed (AHB Kap. 13.16 gives 55235/55236 two
        // recipients and 55237 one).
        assert_eq!(auf.weiterleitung, Some(55235));
        assert_eq!(ab.weiterleitung, Some(55236));

        // It has its own Anfrage codes, so it is never resolved off the
        // 55062/55063 SG10 discriminator.
        assert!(!serien_fuer_pid(55062).contains(&ZpSerie::NetzgangzeitreiheNzr));
        assert_eq!(serien_fuer_pid(55235), vec![ZpSerie::NetzgangzeitreiheNzr]);

        // MaBiS, not Modell 2 — it outlives no Festlegung end date.
        assert_eq!(ZpSerie::NetzgangzeitreiheNzr.endet_am(), None);
    }

    #[test]
    fn the_two_monatliche_families_forward_to_different_recipients() {
        // Identical process, different Weiterleitung code and a different EBD —
        // the only things separating them, and the reason they are not merged.
        let lf = familie_for(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung).unwrap();
        let nb = familie_for(ZpSerie::MonatlicheAauezBkvAnfNb, ZpVorgang::Aktivierung).unwrap();
        assert_eq!(lf.weiterleitung, Some(55205));
        assert_eq!(nb.weiterleitung, Some(55211));
        assert_eq!(lf.antwort_ebd, Some("E_0071"));
        assert_eq!(nb.antwort_ebd, Some("E_0078"));
    }

    // ── Prozessschritt 4 received ──────────────────────────────────────────

    fn forward(serie: ZpSerie, vorgang: ZpVorgang, pid: u32) -> ZpLifecycleCommand {
        let ZpLifecycleCommand::ReceiveAnfrage {
            original,
            serie,
            vorgang,
            mabis_zp_id,
            sender,
            receiver,
            billing_period,
            document_date,
            message_ref,
            validation_passed,
            validation_errors,
            ..
        } = receive_with_pid(serie, vorgang, pid)
        else {
            unreachable!("receive_with_pid builds ReceiveAnfrage")
        };
        ZpLifecycleCommand::ReceiveWeiterleitung {
            original,
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            serie,
            vorgang,
            mabis_zp_id,
            sender,
            receiver,
            billing_period,
            document_date,
            message_ref,
            validation_passed,
            validation_errors,
        }
    }

    /// Every series with a Weiterleitung names who receives it, and only those.
    #[test]
    fn each_forwarded_series_names_its_recipient() {
        for f in ZP_FAMILIEN {
            assert_eq!(
                f.weiterleitung.is_some(),
                f.serie.weiterleitung_an().is_some(),
                "{}",
                f.serie.label()
            );
        }
        assert_eq!(
            ZpSerie::BilanzkreissummenzeitreiheNb.weiterleitung_an(),
            Some("BKV")
        );
        assert_eq!(
            ZpSerie::BilanzkreissummenzeitreiheUenb.weiterleitung_an(),
            Some("BKV")
        );
        assert_eq!(
            ZpSerie::MonatlicheAauezBkvAnfNb.weiterleitung_an(),
            Some("BKV")
        );
        assert_eq!(
            ZpSerie::Deltazeitreihenuebertrag.weiterleitung_an(),
            Some("NB")
        );
        assert_eq!(
            ZpSerie::NetzgangzeitreiheNzr.weiterleitung_an(),
            Some("ÜNB")
        );
    }

    /// A received forward is recorded and owes nothing: no outbox, terminal,
    /// and no Antwort can follow it.
    #[test]
    fn a_received_weiterleitung_is_recorded_without_an_answer() {
        for (serie, vorgang, pid) in [
            (
                ZpSerie::BilanzkreissummenzeitreiheNb,
                ZpVorgang::Aktivierung,
                55062,
            ),
            (
                ZpSerie::BilanzkreissummenzeitreiheUenb,
                ZpVorgang::Deaktivierung,
                55063,
            ),
            (ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung, 55205),
            (
                ZpSerie::MonatlicheAauezBkvAnfNb,
                ZpVorgang::Deaktivierung,
                55214,
            ),
        ] {
            let out = MabisZpLifecycleWorkflow::handle(
                &ZpLifecycleState::New,
                forward(serie, vorgang, pid),
            )
            .expect("a forward is recorded");
            assert!(out.outbox.is_empty(), "{pid}");
            let state = fold(&out.events);
            let ZpLifecycleState::Erfasst(data) = &state else {
                panic!("{pid}: {state:?}")
            };
            assert_eq!((data.serie, data.vorgang), (serie, vorgang));
            let answer = ZpLifecycleCommand::SendAntwort {
                bestaetigt: true,
                grund: None,
            };
            assert!(
                MabisZpLifecycleWorkflow::handle(&state, answer).is_err(),
                "{pid}: no Antwort follows a forward"
            );
        }
    }

    /// The code must be the series' Weiterleitung: a 55203 is the BIKO's
    /// Anfrage, not its forward, and a series without a forward has none.
    #[test]
    fn a_weiterleitung_on_a_foreign_code_is_refused() {
        for (serie, vorgang, pid) in [
            (ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung, 55203),
            (
                ZpSerie::Abrechnungssummenzeitreihe,
                ZpVorgang::Aktivierung,
                55062,
            ),
            (
                ZpSerie::BilanzkreissummenzeitreiheNb,
                ZpVorgang::Aktivierung,
                55063,
            ),
        ] {
            assert!(
                MabisZpLifecycleWorkflow::handle(
                    &ZpLifecycleState::New,
                    forward(serie, vorgang, pid)
                )
                .is_err(),
                "{pid} for {}",
                serie.label()
            );
        }
    }

    // ── The 30.09.2026 cut ──────────────────────────────────────────────────

    #[test]
    fn only_the_taegliche_aauez_expires() {
        for f in ZP_FAMILIEN {
            let expected = f.serie == ZpSerie::TaeglicheAauez;
            assert_eq!(
                f.serie.endet_am().is_some(),
                expected,
                "{}",
                f.serie.label()
            );
        }
        let ende = TAEGLICHE_AAUEZ_ENDE;
        assert!(ZpSerie::TaeglicheAauez.gilt_am(ende));
        assert!(!ZpSerie::TaeglicheAauez.gilt_am(ende.next_day().unwrap()));
        // Everything else is unaffected by the Kap.-17 repeal.
        assert!(ZpSerie::LfAaszr.gilt_am(ende.next_day().unwrap()));
    }

    // ── Behaviour ───────────────────────────────────────────────────────────

    /// A 55071 is record-only — no Antwort — and still leaves the NB's marktd
    /// the Ermächtigung it checks every Anmeldung against: BKV, LF, BK, BG,
    /// ZRT and the day it begins.
    #[test]
    fn a_55071_is_recorded_and_hands_the_ermaechtigung_to_marktd() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive_ermaechtigung(ZpVorgang::Aktivierung),
        )
        .expect("accepted");
        assert_eq!(fold(&out.events).label(), "Erfasst");
        let [entry] = &out.outbox[..] else {
            panic!("one notification, got {:?}", out.outbox);
        };
        assert_eq!(&*entry.message_type, "ProcessCompleted");
        let p = &entry.payload;
        assert_eq!(p["pid"], 55071);
        assert_eq!(p["vorgang"], "aktivierung");
        assert_eq!(p["bkv_mp_id"], "9900123456789");
        assert_eq!(p["lf_mp_id"], "9900357000004");
        assert_eq!(p["bilanzkreis"], "11XBK-LF-------9");
        assert_eq!(p["bilanzierungsgebiet"], "11YB-TENNET----U");
        assert_eq!(p["zeitreihentyp"], "SLS");
        assert_eq!(p["datum"], "20260801");
    }

    /// A 55072 hands over its Deaktivierungsdatum the same way.
    #[test]
    fn a_55072_hands_the_deaktivierung_to_marktd() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive_ermaechtigung(ZpVorgang::Deaktivierung),
        )
        .expect("accepted");
        assert_eq!(out.outbox[0].payload["pid"], 55072);
        assert_eq!(out.outbox[0].payload["vorgang"], "deaktivierung");
    }

    /// A 55071 with an incomplete Ermächtigung authorises nothing and is
    /// refused by name; one arriving as a MaBiS-ZP Anfrage, without its
    /// Angaben, is refused as well.
    #[test]
    fn a_55071_without_its_ermaechtigung_is_refused() {
        let mut cmd = receive_ermaechtigung(ZpVorgang::Aktivierung);
        if let ZpLifecycleCommand::ReceiveZuordnungsermaechtigung {
            ref mut angaben, ..
        } = cmd
        {
            angaben.bilanzkreis.clear();
        }
        let err =
            MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd).expect_err("refused");
        assert!(format!("{err}").contains("CCI+Z19"), "{err}");

        MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::Zuordnungsermaechtigung, ZpVorgang::Aktivierung),
        )
        .expect_err("a 55071 without its Angaben is refused");
    }

    #[test]
    fn a_family_without_an_antwort_is_terminal_on_arrival() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::LfAaszr, ZpVorgang::Aktivierung),
        )
        .expect("accepted");
        let state = fold(&out.events);
        assert_eq!(state.label(), "Erfasst");
        assert!(out.outbox.is_empty(), "record-only family must not emit");

        let err = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendAntwort {
                bestaetigt: true,
                grund: None,
            },
        )
        .expect_err("must reject");
        assert!(format!("{err}").contains("Antwort"), "got: {err}");
    }

    #[test]
    fn the_same_pid_answers_or_does_not_depending_on_the_series() {
        // Both arrive as 55062. One owes a 55064, the other is terminal — the
        // single fact a PID-keyed table cannot represent.
        let owes = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(
                ZpSerie::Bilanzierungsgebietssummenzeitreihe,
                ZpVorgang::Aktivierung,
            ),
        )
        .expect("accepted");
        assert_eq!(fold(&owes.events).label(), "AnfrageErhalten");

        let terminal = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::TaeglicheBkSzr, ZpVorgang::Aktivierung),
        )
        .expect("accepted");
        assert_eq!(fold(&terminal.events).label(), "Erfasst");
    }

    #[test]
    fn the_antwort_carries_the_tree_it_was_read_against() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::Deltazeitreihenuebertrag, ZpVorgang::Deaktivierung),
        )
        .expect("accepted");
        let state = fold(&out.events);
        let antwort = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendAntwort {
                bestaetigt: true,
                grund: None,
            },
        )
        .expect("answered");
        assert_eq!(antwort.outbox[0].payload["pid"], 55064);
        assert_eq!(antwort.outbox[0].payload["antwort_codeliste"], "E_0028");
    }

    #[test]
    fn anfrage_antwort_weiterleitung_happy_path() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung),
        )
        .expect("accepted");
        let state = fold(&out.events);
        assert_eq!(state.label(), "AnfrageErhalten");

        let antwort = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendAntwort {
                bestaetigt: true,
                grund: None,
            },
        )
        .expect("pruefung");
        assert_eq!(antwort.outbox.len(), 1);
        assert_eq!(antwort.outbox[0].payload["pid"], 55204);
        assert_eq!(antwort.outbox[0].payload["antwort_codeliste"], "E_0071");
        assert_eq!(
            antwort.outbox[0].recipient.as_ref(),
            "9900123456789",
            "the Antwort goes back to the requesting party"
        );

        let state = antwort
            .events
            .iter()
            .fold(state, MabisZpLifecycleWorkflow::apply);
        assert_eq!(state.label(), "Bestaetigt");

        let out = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendWeiterleitung {
                empfaenger: mp("9900555555555"),
            },
        )
        .expect("weiterleitung");
        assert_eq!(out.outbox[0].payload["pid"], 55205);
    }

    // ── Requester side ──────────────────────────────────────────────────────

    #[test]
    fn sending_an_anfrage_emits_the_familys_pid_and_one_utilmd() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            send(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung),
        )
        .expect("accepted");

        assert_eq!(out.outbox.len(), 1);
        assert_eq!(out.outbox[0].payload["pid"], 55203);
        assert_eq!(out.outbox[0].payload["mabis_zaehlpunkt"], ZP);
        assert_eq!(out.outbox[0].payload["bilanzierungsbeginn"], "20260701");
        assert_eq!(out.outbox[0].recipient.as_ref(), "9900123456789");

        let state = fold(&out.events);
        assert_eq!(state.label(), "AnfrageGesendet");
        assert_eq!(state.data().expect("carries data").mabis_zp_id, ZP);
    }

    /// A Deaktivierung states `SG4 DTM+159` Bilanzierungsende, never a
    /// Bilanzierungsbeginn (UTILMD AHB Strom 2.2 Kap. 13.3).
    #[test]
    fn a_sent_deaktivierung_states_the_bilanzierungsende() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            send(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Deaktivierung),
        )
        .expect("accepted");
        assert_eq!(out.outbox[0].payload["pid"], 55206);
        assert_eq!(out.outbox[0].payload["bilanzierungsende"], "20260701");
        assert!(out.outbox[0].payload.get("bilanzierungsbeginn").is_none());
    }

    /// The end-date rule binds on the side that *sends*, too: activating a
    /// repealed series is refused inside the submission window rather than
    /// discovered when the Abrechnung never arrives.
    #[test]
    fn a_repealed_series_cannot_be_sent_for_a_period_after_its_end() {
        let mut cmd = send(ZpSerie::TaeglicheAauez, ZpVorgang::Aktivierung);
        if let ZpLifecycleCommand::SendAnfrage {
            ref mut billing_period,
            ..
        } = cmd
        {
            *billing_period = BillingPeriod::new("202610");
        }
        let err = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd)
            .expect_err("the series is repealed with the end of 30.09.2026");
        assert!(format!("{err}").contains("2026-09-30"), "got: {err}");
    }

    #[test]
    fn a_confirming_antwort_closes_the_process_the_anfrage_opened() {
        let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
        let out = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
            .expect("the BIKO confirmed");
        assert!(out.outbox.is_empty(), "an answer is not answered");

        let state = out
            .events
            .iter()
            .fold(state, MabisZpLifecycleWorkflow::apply);
        assert_eq!(state.label(), "AntwortBestaetigt");
    }

    /// The requester must not be able to run Prozessschritt 4: „Der BIKO leitet
    /// nur den nicht abgelehnten MaBiS-ZP an den BKV … weiter" — the
    /// Weiterleitung is the answering party's step.
    #[test]
    fn a_requester_cannot_forward_what_it_asked_for() {
        let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
        let out = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
            .expect("confirmed");
        let state = out
            .events
            .iter()
            .fold(state, MabisZpLifecycleWorkflow::apply);

        let err = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendWeiterleitung {
                empfaenger: mp("9900555555555"),
            },
        )
        .expect_err("only the answering party forwards");
        assert!(format!("{err}").contains("Bestaetigt"), "got: {err}");
    }

    #[test]
    fn a_rejecting_antwort_carries_its_begruendung_into_the_state() {
        let state = gesendet(ZpSerie::MonatlicheAauezBkvAnfNb, ZpVorgang::Aktivierung);
        let out = MabisZpLifecycleWorkflow::handle(
            &state,
            antwort(55210, false, Some("Bilanzierungsgebiet nicht gültig")),
        )
        .expect("rejections are applied");
        let state = out
            .events
            .iter()
            .fold(state, MabisZpLifecycleWorkflow::apply);
        assert_eq!(state.label(), "Abgelehnt");
        let ZpLifecycleState::Abgelehnt { grund, .. } = state else {
            panic!("expected Abgelehnt");
        };
        assert_eq!(grund, "Bilanzierungsgebiet nicht gültig");
    }

    /// „Im Falle einer Ablehnung … erfolgt diese mit einer Begründung"
    /// (BK6-24-174 Anlage 3 SD Nr. 2, Hinweis). A bare refusal is an incomplete
    /// answer, and accepting it drops the only lead the NB gets for the manual
    /// Fehlerklärung of Prozessschritt 3.
    #[test]
    fn an_inbound_rejection_without_a_begruendung_is_refused() {
        let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
        for grund in [None, Some("   ")] {
            let err = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, false, grund))
                .expect_err("must refuse");
            assert!(format!("{err}").contains("reason"), "got: {err}");
        }
    }

    /// A record-only family has no Prozessschritt 2, so there is no answer to
    /// apply — accepting one would close a process on an obligation the
    /// Festlegung never created.
    #[test]
    fn a_record_only_family_takes_no_antwort() {
        let state = gesendet(ZpSerie::LfAaszr, ZpVorgang::Aktivierung);
        let err = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
            .expect_err("55199 owes no answer");
        let msg = format!("{err}");
        assert!(msg.contains("definiert keine Antwort"), "got: {msg}");
        assert!(msg.contains("55199"), "the error names the Anfrage: {msg}");
    }

    /// An answer code from another family is a routing error, not a variant.
    #[test]
    fn an_antwort_pid_that_contradicts_the_family_is_refused() {
        let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
        let err = MabisZpLifecycleWorkflow::handle(&state, antwort(55210, true, None))
            .expect_err("55210 answers the anfNB family");
        assert!(format!("{err}").contains("55204"), "got: {err}");
    }

    #[test]
    fn an_antwort_without_a_question_is_refused_and_a_redelivered_one_is_a_no_op() {
        // Nothing was sent, so there is no Anfrage this answers.
        let err =
            MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, antwort(55204, true, None))
                .expect_err("an orphan answer");
        assert!(format!("{err}").contains("AnfrageGesendet"), "got: {err}");

        // Delivered twice, applied once.
        let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
        let out = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
            .expect("confirmed");
        let state = out
            .events
            .iter()
            .fold(state, MabisZpLifecycleWorkflow::apply);
        let again = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
            .expect("idempotent");
        assert!(again.events.is_empty());
    }

    /// The two directions are separate processes over one family table: the
    /// answering side never reaches `AnfrageGesendet` and the requesting side
    /// never reaches `Bestaetigt`.
    #[test]
    fn the_two_directions_do_not_share_a_positive_state() {
        let answering = {
            let out = MabisZpLifecycleWorkflow::handle(
                &ZpLifecycleState::New,
                receive(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung),
            )
            .expect("accepted");
            let state = fold(&out.events);
            let out = MabisZpLifecycleWorkflow::handle(
                &state,
                ZpLifecycleCommand::SendAntwort {
                    bestaetigt: true,
                    grund: None,
                },
            )
            .expect("answered");
            out.events
                .iter()
                .fold(state, MabisZpLifecycleWorkflow::apply)
        };
        assert_eq!(answering.label(), "Bestaetigt");

        let requesting = {
            let state = gesendet(ZpSerie::MonatlicheAauezBkvLf, ZpVorgang::Aktivierung);
            let out = MabisZpLifecycleWorkflow::handle(&state, antwort(55204, true, None))
                .expect("confirmed");
            out.events
                .iter()
                .fold(state, MabisZpLifecycleWorkflow::apply)
        };
        assert_eq!(requesting.label(), "AntwortBestaetigt");
    }

    /// The PID-space questions the ingest dispatcher asks, in the order it must
    /// ask them: for the eleven generic series Prozessschritt 4 re-uses the
    /// request code, so 55062 is both.
    #[test]
    fn the_generic_request_codes_are_also_weiterleitung_codes() {
        for pid in [55062_u32, 55063] {
            assert!(!serien_fuer_pid(pid).is_empty(), "{pid} is an Anfrage");
            assert!(ist_weiterleitung_pid(pid), "{pid} is also a Weiterleitung");
            assert!(!ist_antwort_pid(pid), "{pid} is never an Antwort");
        }
        for pid in [55064_u32, 55204, 55207, 55210, 55213, 55237] {
            assert!(ist_antwort_pid(pid), "{pid} is an Antwort");
            assert!(serien_fuer_pid(pid).is_empty(), "{pid} is no Anfrage");
            assert!(!ist_weiterleitung_pid(pid), "{pid} is no Weiterleitung");
        }
        for pid in [55205_u32, 55208, 55211, 55214] {
            assert!(ist_weiterleitung_pid(pid), "{pid} is a Weiterleitung");
            assert!(!ist_antwort_pid(pid), "{pid} is no Antwort");
            assert!(serien_fuer_pid(pid).is_empty(), "{pid} is no Anfrage");
        }
    }

    /// The Cluster comes from the **pair**, never from the code alone.
    ///
    /// `A12` is the Zustimmung of `E_0020` and an Ablehnung („MaBiS-ZP bereits
    /// aktiviert") in `E_0071`. A resolver keyed on the code would answer
    /// „aktiviert" to a refusal, and the missing Summenzeitreihe would be the
    /// only symptom. A code the tree does not publish resolves to `None` rather
    /// than defaulting in either direction.
    #[test]
    fn the_antwort_cluster_needs_both_the_tree_and_the_code() {
        for ebd in ["E_0020", "E_0071", "E_0072", "E_0078", "E_0079"] {
            let zustimmung = mako_pruefung::mabis::codes::zustimmung(ebd)
                .unwrap_or_else(|| panic!("{ebd} publishes a Zustimmung"));
            assert_eq!(
                antwort_ist_zustimmung(ebd, zustimmung.code),
                Some(true),
                "{ebd} {}",
                zustimmung.code
            );
        }

        // The same code, opposite meanings.
        assert_eq!(antwort_ist_zustimmung("E_0020", "A12"), Some(true));
        assert_eq!(antwort_ist_zustimmung("E_0071", "A12"), Some(false));

        // Neither an unknown tree nor an unpublished code is guessed.
        assert_eq!(antwort_ist_zustimmung("E_0020", "ZZZ"), None);
        assert_eq!(
            antwort_ist_zustimmung("E_0072", "A13"),
            None,
            "A13 is the Aktivierung trees' Zustimmung; E_0072 stops at A07"
        );
        assert_eq!(antwort_ist_zustimmung("E_9999", "A01"), None);
    }

    #[test]
    fn a_rejecting_antwort_requires_a_reason() {
        let out = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive(ZpSerie::NetzzeitreiheBiko, ZpVorgang::Aktivierung),
        )
        .expect("accepted");
        let state = fold(&out.events);
        let err = MabisZpLifecycleWorkflow::handle(
            &state,
            ZpLifecycleCommand::SendAntwort {
                bestaetigt: false,
                grund: None,
            },
        )
        .expect_err("must reject");
        assert!(format!("{err}").contains("reason"), "got: {err}");
    }

    #[test]
    fn a_pid_that_contradicts_the_series_is_rejected() {
        // 55197 is the tägliche AAÜZ; filing it against the Netzzeitreihe is a
        // routing error, not a variant.
        let err = MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            receive_with_pid(ZpSerie::NetzzeitreiheBiko, ZpVorgang::Aktivierung, 55197),
        )
        .expect_err("must reject");
        assert!(format!("{err}").contains("55062"), "got: {err}");
    }

    #[test]
    fn validation_failure_is_terminal_and_emits_nothing() {
        let cmd = match receive(ZpSerie::NetzzeitreiheBiko, ZpVorgang::Aktivierung) {
            ZpLifecycleCommand::ReceiveAnfrage {
                original,
                pid,
                serie,
                vorgang,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
                ..
            } => ZpLifecycleCommand::ReceiveAnfrage {
                original,
                pid,
                serie,
                vorgang,
                mabis_zp_id,
                sender,
                receiver,
                billing_period,
                document_date,
                message_ref,
                validation_passed: false,
                validation_errors: vec!["SG6 LOC missing".to_owned()],
            },
            other => other,
        };
        let out = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd).expect("accepted");
        assert!(out.outbox.is_empty());
        assert_eq!(fold(&out.events).label(), "ValidationFailed");
    }

    #[test]
    fn a_redelivered_anfrage_is_a_no_op() {
        let cmd = receive(ZpSerie::NetzzeitreiheBiko, ZpVorgang::Aktivierung);
        let out = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd.clone())
            .expect("accepted");
        let state = fold(&out.events);
        let again = MabisZpLifecycleWorkflow::handle(&state, cmd).expect("idempotent");
        assert!(again.events.is_empty());
        assert!(again.outbox.is_empty());
    }

    /// BK6-23-241 Tenorziffer 5 repeals MaBiS Anlage 1 Kap. 17.2 with the end of
    /// 30.09.2026, so a MaBiS-ZP cannot be activated for a Bilanzierungsmonat
    /// that starts after it. Accepting one books a Zählpunkt into a
    /// Summenzeitreihe that never settles, and nothing downstream says why.
    #[test]
    fn a_repealed_series_cannot_be_activated_after_its_end() {
        let cmd = receive_for_period(ZpSerie::TaeglicheAauez, ZpVorgang::Aktivierung, "202610");
        let out = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd);
        let err = out.expect_err("an activation past the repeal is refused");
        assert!(
            format!("{err}").contains("endet am 2026-09-30"),
            "the refusal names the date: {err}"
        );
    }

    /// The last month the series exists still activates.
    #[test]
    fn the_final_month_of_a_repealed_series_still_activates() {
        let cmd = receive_for_period(ZpSerie::TaeglicheAauez, ZpVorgang::Aktivierung, "202609");
        assert!(MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd).is_ok());
    }

    /// A Deaktivierung is how a repealed series is wound down, so the guard
    /// must not refuse one.
    #[test]
    fn a_deaktivierung_is_not_bound_by_the_end_date() {
        let cmd = receive_for_period(ZpSerie::TaeglicheAauez, ZpVorgang::Deaktivierung, "202610");
        assert!(MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd).is_ok());
    }

    /// Every other series is open-ended and unaffected.
    #[test]
    fn a_series_with_no_end_date_activates_in_any_period() {
        let cmd = receive_for_period(ZpSerie::TaeglicheBkSzr, ZpVorgang::Aktivierung, "209912");
        assert!(MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, cmd).is_ok());
    }

    /// A period whose shape the AHB version changed is not evidence of a period
    /// out of range, so the guard stands down rather than inventing a refusal.
    #[test]
    fn an_unreadable_abrechnungszeitraum_does_not_refuse() {
        let okt = time::Date::from_calendar_date(2026, time::Month::October, 1).unwrap();
        for shape in ["202610", "2026-10", "20261001-20261031"] {
            assert_eq!(
                super::abrechnungszeitraum_beginn(shape),
                Some(okt),
                "{shape}"
            );
        }
        for bad in ["2026", "", "202613"] {
            assert_eq!(super::abrechnungszeitraum_beginn(bad), None, "{bad:?}");
        }
    }

    fn tag(y: i32, m: time::Month, d: u8) -> time::Date {
        time::Date::from_calendar_date(y, m, d).expect("a day")
    }

    fn sende_ermaechtigung(
        vorgang: ZpVorgang,
        datum: time::Date,
        heute: time::Date,
    ) -> Result<WorkflowOutput<ZpLifecycleEvent>, WorkflowError> {
        MabisZpLifecycleWorkflow::handle(
            &ZpLifecycleState::New,
            ZpLifecycleCommand::SendZuordnungsermaechtigung {
                vorgang,
                ermaechtigung: Zuordnungsermaechtigung {
                    lf: mp("9900357000004"),
                    bilanzkreis: crate::BilanzkreisId::new("11XBK-LF-------9").expect("an EIC"),
                    bilanzierungsgebiet: crate::BilanzierungsgebietId::new("11YB-TENNET----U")
                        .expect("an EIC"),
                    zeitreihentyp: "SLS".into(),
                    datum,
                },
                sender: mp("9900000000019"),
                empfaenger: mp("9900357000011"),
                original: ZpRequestReference {
                    document: "DOK1".into(),
                    transaction: "VORGANG1".into(),
                    related_point: None,
                },
                heute,
                message_ref: MessageRef::new("M1"),
            },
        )
    }

    /// The BKV's 55071 carries the key in `SEQ+Z22`, the LF in `NAD+VY`
    /// and the day in `DTM+158`, and ends the process: no Antwort follows.
    #[test]
    fn a_bkv_sends_its_zuordnungsermaechtigung_and_owes_nothing_more() {
        use mako_engine::workflow::OccupiesBusinessKey as _;
        let out = sende_ermaechtigung(
            ZpVorgang::Aktivierung,
            tag(2026, time::Month::August, 1),
            tag(2026, time::Month::July, 20),
        )
        .expect("accepted");
        let [outbox] = out.outbox.as_slice() else {
            panic!("one message");
        };
        let payload: UtilmdPayload =
            serde_json::from_value(outbox.payload.clone()).expect("a UTILMD payload");
        assert_eq!(payload.pid, 55_071);
        assert_eq!(payload.bilanzierungsbeginn.as_deref(), Some("20260801"));
        assert_eq!(payload.beteiligte_marktpartner, ["9900357000004"]);
        let block = &payload.stammdaten.bloecke[0];
        assert_eq!(block.seq, "Z22");
        let werte: Vec<_> = block.segmente.iter().map(|s| s.elemente.clone()).collect();
        assert!(werte.contains(&vec![
            vec!["Z19".into()],
            vec![],
            vec!["11XBK-LF-------9".into()]
        ]));
        assert!(werte.contains(&vec![
            vec!["Z20".into()],
            vec![],
            vec!["11YB-TENNET----U".into()]
        ]));
        assert!(werte.contains(&vec![vec!["SLS".to_owned()]]));
        let state = fold(&out.events);
        assert_eq!(state.label(), "Erfasst");
        assert!(!state.occupies_business_key());
    }

    /// MaBiS Kap. 10.2.2 / 10.3.2: an Aktivierung reaches back to the 1. of
    /// the current month at most; a Deaktivierung ends on a 1. only, at least
    /// 5 WT ahead.
    #[test]
    fn the_mabis_date_rules_refuse_the_bkvs_own_message() {
        let heute = tag(2026, time::Month::July, 20);
        assert!(
            sende_ermaechtigung(
                ZpVorgang::Aktivierung,
                tag(2026, time::Month::July, 1),
                heute
            )
            .is_ok()
        );
        assert!(
            sende_ermaechtigung(
                ZpVorgang::Aktivierung,
                tag(2026, time::Month::June, 30),
                heute
            )
            .is_err()
        );
        assert!(
            sende_ermaechtigung(
                ZpVorgang::Deaktivierung,
                tag(2026, time::Month::August, 15),
                heute
            )
            .is_err()
        );
        assert!(
            sende_ermaechtigung(
                ZpVorgang::Deaktivierung,
                tag(2026, time::Month::August, 1),
                heute
            )
            .is_ok()
        );
        // 01.08.2026 is a Saturday: the fifth Werktag before it is Mon 27.07.,
        // the last day the Deaktivierung may be sent.
        let erster = tag(2026, time::Month::August, 1);
        assert!(
            sende_ermaechtigung(
                ZpVorgang::Deaktivierung,
                erster,
                tag(2026, time::Month::July, 27)
            )
            .is_ok()
        );
        let err = sende_ermaechtigung(
            ZpVorgang::Deaktivierung,
            erster,
            tag(2026, time::Month::July, 28),
        )
        .expect_err("too late");
        assert!(err.to_string().contains("2026-07-27"), "{err}");
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use crate::zeitreihen::{
        Aggregationsebene, Familie, Kategorie, Rolle, Zeitreihe, cav_aus_zeitreihe, cci_aus_rolle,
    };

    #[test]
    fn the_wire_codes_resolve_the_series_a_shared_pid_cannot() {
        /// One row: the Tabelle-1 identity, its Aggregationsebene where it has
        /// one, the responsible role, and the family it must resolve to.
        type Fall = (
            Familie,
            Option<Kategorie>,
            Option<Aggregationsebene>,
            Rolle,
            ZpSerie,
        );
        let cases: &[Fall] = &[
            (
                Familie::BgSzr,
                Some(Kategorie::B),
                None,
                Rolle::Uenb,
                ZpSerie::Bilanzierungsgebietssummenzeitreihe,
            ),
            (
                Familie::BgSzr,
                Some(Kategorie::C),
                None,
                Rolle::Uenb,
                ZpSerie::TaeglicheBgSzr,
            ),
            (
                Familie::BkSzr,
                Some(Kategorie::A),
                None,
                Rolle::Nb,
                ZpSerie::BilanzkreissummenzeitreiheNb,
            ),
            (
                Familie::BkSzr,
                Some(Kategorie::B),
                Some(Aggregationsebene::Bilanzierungsgebiet),
                Rolle::Uenb,
                ZpSerie::BilanzkreissummenzeitreiheUenb,
            ),
            (
                Familie::BkSzr,
                Some(Kategorie::C),
                None,
                Rolle::Uenb,
                ZpSerie::TaeglicheBkSzr,
            ),
            (
                Familie::LfSzr,
                Some(Kategorie::A),
                None,
                Rolle::Nb,
                ZpSerie::LieferantensummenzeitreiheNb,
            ),
            (
                Familie::LfSzr,
                Some(Kategorie::B),
                Some(Aggregationsebene::Bilanzierungsgebiet),
                Rolle::Uenb,
                ZpSerie::LieferantensummenzeitreiheUenb,
            ),
            (
                Familie::Dzue,
                None,
                None,
                Rolle::Uenb,
                ZpSerie::Deltazeitreihenuebertrag,
            ),
            (
                Familie::Nzr,
                None,
                None,
                Rolle::Nb,
                ZpSerie::NetzzeitreiheBiko,
            ),
            (
                Familie::Abrechnungssummenzeitreihe,
                None,
                None,
                Rolle::Biko,
                ZpSerie::Abrechnungssummenzeitreihe,
            ),
        ];
        for &(familie, kategorie, ebene, rolle, expected) in cases {
            let z = Zeitreihe::new(familie, kategorie).expect("Tabelle-1 row");
            let cav = cav_aus_zeitreihe(z, ebene).expect("has a CAV code");
            let cci = cci_aus_rolle(rolle).expect("has a CCI code");
            assert_eq!(
                ZpSerie::from_wire(cav, cci),
                Some(expected),
                "CAV {cav} / CCI {cci}"
            );
        }
    }

    #[test]
    fn every_resolved_series_has_a_family_row() {
        for cav in [
            "Z95", "Z96", "Z97", "Z99", "ZA0", "ZA1", "ZA3", "ZA4", "ZA5", "ZA6",
        ] {
            for cci in ["ZA8", "ZA9", "ZB7"] {
                if let Some(serie) = ZpSerie::from_wire(cav, cci) {
                    for vorgang in [ZpVorgang::Aktivierung, ZpVorgang::Deaktivierung] {
                        assert!(
                            familie_for(serie, vorgang).is_some(),
                            "{cav}/{cci} → {serie:?} / {vorgang:?} has no family row"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn an_unknown_code_resolves_to_nothing_rather_than_a_neighbour() {
        assert_eq!(
            ZpSerie::from_wire("ZG7", "ZA9"),
            None,
            "eMob is not MaBiS Tabelle 1"
        );
        assert_eq!(ZpSerie::from_wire("ZZZ", "ZA9"), None);
        assert_eq!(ZpSerie::from_wire("Z95", "ZZZ"), None);
    }

    #[test]
    fn the_series_with_their_own_pids_are_not_reachable_from_the_generic_codes() {
        // The Zuordnungsermächtigung, the AAÜZ families and the LF-AASZR are
        // activated with 55071/55072, 55197–55200 and 55203–55214, not with 55062/55063, so
        // no CAV code names them.
        let unreachable = [
            ZpSerie::Zuordnungsermaechtigung,
            ZpSerie::TaeglicheAauez,
            ZpSerie::LfAaszr,
            ZpSerie::MonatlicheAauezBkvLf,
            ZpSerie::MonatlicheAauezBkvAnfNb,
        ];
        for cav in [
            "Z95", "Z96", "Z97", "Z98", "Z99", "ZA0", "ZA1", "ZA2", "ZA3", "ZA4", "ZA5", "ZA6",
        ] {
            for cci in ["ZA8", "ZA9", "ZB7"] {
                if let Some(s) = ZpSerie::from_wire(cav, cci) {
                    assert!(!unreachable.contains(&s), "{cav}/{cci} → {s:?}");
                }
            }
        }
    }
}

#[cfg(test)]
mod zeitreihe_tests {
    use super::*;

    /// Every series activated with 55062/55063 names a Tabelle-1 row, and the
    /// Kategorie follows the Verantwortliche (MaBiS Kap. 2, Tabelle 1).
    #[test]
    fn every_activated_series_names_its_summenzeitreihe() {
        use crate::zeitreihen::{Familie, Kategorie};
        for f in ZP_FAMILIEN {
            let z = f.serie.zeitreihe();
            match f.serie {
                ZpSerie::Zuordnungsermaechtigung | ZpSerie::NetzgangzeitreiheNzr => {
                    assert!(z.is_none(), "{:?}", f.serie);
                }
                _ => assert!(z.is_some(), "{:?}", f.serie),
            }
        }
        let lf = ZpSerie::LieferantensummenzeitreiheUenb
            .zeitreihe()
            .expect("LF-SZR");
        assert_eq!(
            (lf.familie(), lf.kategorie()),
            (Familie::LfSzr, Some(Kategorie::B))
        );
    }
}
