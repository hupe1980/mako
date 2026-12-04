//! The Netzbetreiber's Anmeldung decision — `E_0622` (Strom) and `G_0011` (Gas).
//!
//! All checks are **pure functions** — no I/O, no global state, no clock calls.
//! The current instant is always passed as a parameter.
//!
//! # Three trees, three alphabets
//!
//! An Anmeldung is not one decision. `E_0622` Prüfschritt 10 splits Strom into
//! two branches that share **no** Antwortcode, and Gas answers from an entirely
//! different Codeliste:
//!
//! | Anwendungsfall | Tree | „andere Anmeldung in Bearbeitung" | Fristüberschreitung |
//! |---|---|---|---|
//! | Strom, verbrauchende / ruhende MaLo | `E_0622` Prüfschritte 15–70 (16–28 ruhende) | `A06` | `A07` |
//! | Strom, erzeugende MaLo / Tranche | `E_0622` Prüfschritte 220–830 | `A45` | `A34`/`A28`/`A29`/`A30`/`A32`/`A35`/`A44` |
//! | Gas | `E_3005` / `G_0011` | `ZC5` | `E17` |
//!
//! Putting `A06` on a 44003 is not a wrong reason — it is a code the Gas
//! Codeliste does not define, and the counterparty cannot act on it. Every code
//! this module emits is therefore resolved through [`crate::codes`] against the
//! tree that publishes it.
//!
//! # The Bestätigung carries a code too
//!
//! `E_0622` is a **Vorprüfung**: every code it publishes is an Ablehnung. A
//! message that survives it is confirmed out of `E_0623` („Lieferbeginn
//! prüfen") with `A51` (verbrauchende / ruhende MaLo) or `A58` (erzeugende);
//! Gas confirms with `E15` out of `G_0012`. `SG4 STS+E01` is Muss on every
//! Antwortnachricht, so [`NbEntscheidung::Accept`] carries the code rather than
//! leaving the caller to invent one.
//!
//! # Vorlauffristen
//!
//! **Strom, verbrauchende / ruhende Marktlokation** (GPKE Teil 2 Kap. 2.1.2
//! Nr. 1, S. 18): „Unverzüglich nach Vorliegen des Anmeldegrundes, jedoch
//! spätester ÜT ist der Tag vor dem letzten WT vor dem Zuordnungsbeginn."
//! The rule names no exception, so no Anmeldung is retroactive, whatever its
//! Transaktionsgrund. Operationally: at least one full Werktag must lie
//! strictly between the receipt day and the Zuordnungsbeginn. There is no
//! time-of-day cutoff. Violation → `A07` (Prüfschritt 15).
//!
//! **Strom, erzeugende Marktlokation**: six published Fristen, chosen by
//! Geschäftsvorfall and by the pair (bestehende, angemeldete)
//! Veräußerungsform — GPKE Teil 2 Kap. 2.1.1 (S. 15) „Fristen für die Anmeldung
//! (Prozessschritt 1) bei EEG-Marktlokationen und Tranchen von
//! EEG-Marktlokationen", walked as `E_0622` Prüfschritte 300–830:
//!
//! | Fall | Regel | Code |
//! |---|---|---|
//! | Nicht-EEG-/-KWKG, GV 1 / 2 / 3 | Tag vor dem letzten WT | `A34` / `A30` / `A35` |
//! | EEG, GV 1, Veräußerungsformwechsel | Monatserster + 1 Monat | `A27` / `A28` |
//! | EEG, GV 1, Wechsel aus der Ausfallvergütung | Monatserster + 5 WT | `A27` / `A29` |
//! | EEG, GV 2 | Monatserster + 1 Monat | `A31` / `A32` |
//! | EEG, GV 3 | 1 Monat | `A44` |
//!
//! The Monatserster rule is **§ 21b Abs. 1 EEG 2023** with the notice period in
//! **§ 21c** — not § 10c, which is the Solarpaket-I „Zuordnung geringfügiger
//! Verbräuche".
//!
//! **Gas** (AWH GeLi Gas 2.0 V1.2 Kap. 2.2, in force since 01.04.2026):
//! - Lieferantenwechsel (`E03`): future-only, ≥ **10 WT** before the
//!   Lieferbeginn. Violation → `E17`.
//! - Non-Wechsel (`E01` Ein-/Auszug, `E02` Einzug in Neuanlage) with SLP
//!   metering: retroactive up to **6 Wochen** + Bearbeitungsfrist (3 WT).
//! - Non-Wechsel with RLM or SMGW-attached metering: future-only.
//! - Backdated without a readable Transaktionsgrund → **Escalate** (never
//!   auto-reject a potentially lawful move-in — § 20 EnWG).
//!
//! # Where the sources disagree
//!
//! For an EEG-Marktlokation in Geschäftsvorfall 1 or 2 **without** a
//! Veräußerungsformwechsel, GPKE Teil 2's Fristentabelle permits an
//! untermonatlichen Zuordnungsbeginn („DV mit Marktprämie → DV mit Marktprämie")
//! which `E_0622` Prüfschritt 410 / 620 would refuse. That case escalates and
//! names both sources: auto-rejecting against the Festlegung's own table is the
//! § 20 EnWG-unsafe direction.
//!
//! # Regulatory sources
//!
//! - BK6-24-174 GPKE Teil 2 Kap. 2.1 (UC/SD Lieferbeginn) und Kap. 2.1.1 Fristentabelle (S. 15), Kap. 2.1.2 Nr. 1 (S. 18)
//! - Entscheidungsbaum-Diagramme und Codelisten **4.3** (01.04.2026),
//!   Kap. 6.6.1 (`E_0622`), 6.6.4 (`E_0623`), 13.6.1 (`E_3005` / `G_0011`),
//!   13.6.4 (`E_3007` / `G_0012`)
//! - UTILMD MIG Strom S2.2 — `SG10 CCI+Z22` DE 7037 (Veräußerungsform)
//! - AWH GeLi Gas 2.0 V1.2 (26.03.2026) Kap. 2.2
//! - §§ 21b, 21c EEG 2023

use time::{Date, Duration, OffsetDateTime};

use mako_fristen::{self as fristen, HolidayCalendar};
use mako_markt::domain::Sparte;
use mako_markt::repository::{LieferStatus, VersorgungsStatusRecord, ZuordnungsStatus};

use crate::codes::{
    self, AntwortCode, EBD_ANMELDUNG_DIREKT_ABLEHNBAR, EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS,
    EBD_LIEFERBEGINN, EBD_LIEFERBEGINN_GAS,
};

use super::config::NetzCheckConfig;
use super::types::{
    AnmeldungAnfrage, ErzeugungsAnmeldung, Geschaeftsvorfall, MaloGridRecord, Marktlokationsart,
    Messtyp, NbEntscheidung, RejectReason, Veraeusserungsform, ZuordnungsermaechtigungRecord,
};

// ── Regulatory constants ──────────────────────────────────────────────────────

/// Gas Lieferantenwechsel (E03): minimum lead, Anmeldung → Lieferbeginn
/// (AWH GeLi Gas 2.0 V1.2, SD Lieferbeginn Prozessschritt 1).
///
/// Re-exported from [`mako_fristen::vorlauf`], which owns every Frist. This
/// module is behind `role-nb`; the same windows are read by callers that
/// compile no Marktrolle at all.
pub use mako_fristen::vorlauf::{
    GAS_BEARBEITUNGSFRIST_WT_DEFAULT, GAS_RUECKWIRKUNG_WOCHEN, GAS_WECHSEL_VORLAUF_WT,
};

/// The Vorlauffrist of an EEG-Veräußerungsformwechsel, in whole months
/// (§ 21c EEG 2023; GPKE Teil 2 Kap. 2.1.1, S. 15: „Spätester ÜT liegt 1 Monat vor dem
/// Zuordnungsbeginn"). Override via
/// [`NetzCheckConfig::eeg_zuordnung_vorlauf_monate`].
pub const EEG_ZUORDNUNG_VORLAUF_MONATE_DEFAULT: u32 = 1;

/// The **verkürzte** Vorlauffrist, in Werktage, for a plant leaving the
/// Ausfallvergütung (§ 21 Abs. 1 Satz 1 Nr. 3 EEG 2023) — GPKE Teil 2 Kap. 2.1.1 (S. 15), Fristentabelle, letzte
/// Zeile, `E_0622` Prüfschritt 440 („Vorgabe nach EEG: 5 WT vor
/// Zuordnungsbeginn").
pub const EEG_VERKUERZTER_WECHSEL_WT: u32 = 5;

/// The UTILMD `SG4 STS+7` DE 9013 Transaktionsgrundergänzung marking an
/// **erzeugende Marktlokation**, verified against `UTILMD_AHB_Strom_2.2` Kap. 3.
///
/// One of the element's *object* codes. It does not appear on 55077, where the
/// same element carries the Geschäftsvorfall (`ZW0`/`ZW1`/`ZW2`) and the
/// Prüfidentifikator is itself the Anwendungsfall „Anmeldung erzeugende
/// Marktlokation"; the caller maps either onto
/// [`Marktlokationsart::Erzeugend`].
pub const EEG_ERZEUGENDE_MARKTLOKATION_CODE: &str = "ZW3";

// ── Code resolution ───────────────────────────────────────────────────────────

/// Resolve a published Antwortcode, or panic naming the tree.
///
/// Every call site passes a literal pair that a `codes` unit test also asserts,
/// so a typo fails the test suite rather than reaching the wire.
fn code(ebd: &'static str, code: &'static str) -> &'static AntwortCode {
    codes::lookup(ebd, code)
        .unwrap_or_else(|| panic!("{code} is not published by {ebd} — see crate::codes"))
}

/// An `E_0622` Ablehnung.
fn strom(c: &'static str, pruefschritt: u16, detail: String) -> NbEntscheidung {
    NbEntscheidung::Reject(RejectReason::new(
        EBD_ANMELDUNG_DIREKT_ABLEHNBAR,
        code(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, c),
        pruefschritt,
        detail,
    ))
}

/// A `G_0011` (Gas) Ablehnung. The Gas Codelisten carry no DE 1131, so the
/// resolved code reports `ebd: None` even though it is looked up by tree.
fn gas(c: &'static str, pruefschritt: u16, detail: String) -> NbEntscheidung {
    NbEntscheidung::Reject(RejectReason::new(
        EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS,
        code(EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, c),
        pruefschritt,
        detail,
    ))
}

// ── Werktag helpers ───────────────────────────────────────────────────────────
//
// The crate stays pure and clock-free; Werktag arithmetic delegates to the real
// BDEW-MaKo holiday calendar in `mako-fristen` (injected via
// `NetzCheckConfig::holiday_calendar`).

/// `true` when at least one Werktag lies **strictly between** `a` and `b`.
///
/// The operational form of „spätester ÜT ist der Tag vor dem letzten WT vor dem
/// Zuordnungsbeginn": an Anmeldung received on day `a` may carry Zuordnungs-
/// beginn `b` iff a full Werktag separates them.
pub(crate) fn has_werktag_strictly_between(a: Date, b: Date, cal: HolidayCalendar) -> bool {
    fristen::checked_add_werktage(a, 1, cal).is_some_and(|wt| wt < b)
}

pub(super) fn kalendergrenze() -> NbEntscheidung {
    NbEntscheidung::Escalate {
        reason: "Die Frist liegt außerhalb des darstellbaren Kalenders.".into(),
    }
}

// ── evaluate ──────────────────────────────────────────────────────────────────

/// Decide one inbound Anmeldung.
///
/// # Parameters
///
/// - `anfrage` — parsed fields from the `de.mako.engine.process.initiated` CloudEvent.
/// - `versorgung` — current supply state from `GET /api/v1/versorgung/{malo_id}`
///   on `marktd`. `None` if `marktd` returned 404 (MaLo unknown).
/// - `grid` — NB grid topology record from `GET /api/v1/malos/{id}/grid`.
///   `None` when the NB's NIS/GIS data has not yet been imported.
/// - `partner_known` — `true` if the requesting LF MP-ID is in the operator's
///   partner directory.
/// - `now` — current UTC instant (injected by the caller for testability).
/// - `config` — tunables (holiday calendar, Gas Bearbeitungsfrist, EEG lead).
///
/// # Returns
///
/// [`NbEntscheidung::Accept`] with the Zustimmungscode, [`NbEntscheidung::Reject`]
/// with the Ablehnungscode of the tree that governs this Anwendungsfall, or
/// [`NbEntscheidung::Escalate`] when a Prüfschritt needs a fact the projection
/// does not carry.
///
/// # Notes
///
/// This function is **synchronous** and **infallible** — it never panics on
/// caller data and never returns an `Err`. A `marktd` connectivity error is the
/// caller's to retry; do not call `evaluate` with incomplete data.
#[must_use]
pub fn evaluate(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    grid: Option<&MaloGridRecord>,
    partner_known: bool,
    now: OffsetDateTime,
    config: &NetzCheckConfig,
) -> NbEntscheidung {
    // Grid record present. Not a Prüfschritt: the tree assumes the NB knows its
    // own Netzgebiet, so a missing record is a data gap in mako, not a ground
    // for refusing the counterparty (§ 20 EnWG).
    let Some(grid) = grid else {
        return NbEntscheidung::Escalate {
            reason: format!(
                "No grid record found for MaLo {} in the NB's grid topology. \
                 Import NIS/GIS data or provision the record manually via \
                 PUT /api/v1/malos/{}/grid.",
                anfrage.malo_id, anfrage.malo_id
            ),
        };
    };

    // Supply record present. „Nimmt die Marktlokation an der
    // Marktkommunikation teil?" and „Liegt bereits eine in Arbeit befindliche
    // Anmeldung vor?" (E_0622 Prüfschritte 30 and 70, 270 erzeugend; G_0011
    // A16 and ZC5) are answered from it, and marktd records the Anmeldung
    // before this runs — a MaLo it does not know answers neither.
    if versorgung.is_none() {
        return NbEntscheidung::Escalate {
            reason: format!(
                "No supply record for MaLo {} in marktd — whether it takes part in the \
                 market communication and whether another Anmeldung is pending cannot be \
                 answered (E_0622 Prüfschritte 30 and 70).",
                anfrage.malo_id
            ),
        };
    }

    let Some(berlin) = mako_fristen::checked_in_berlin(now) else {
        return kalendergrenze();
    };
    let today = berlin.date();

    match (anfrage.sparte, anfrage.marktlokationsart) {
        (Sparte::Gas, _) => g_0011(anfrage, versorgung, grid, partner_known, today, *config),
        (Sparte::Strom, art) if art.ist_verbrauchend_oder_ruhend() => {
            e_0622_verbrauchend(anfrage, versorgung, grid, partner_known, berlin, *config)
        }
        (Sparte::Strom, _) => {
            e_0622_erzeugend(anfrage, versorgung, grid, partner_known, berlin, *config)
        }
    }
}

// ── E_0622, verbrauchende / ruhende Marktlokation (Prüfschritte 15–70) ────────

/// Check Vorlauf and market participation for a known consuming or ruhende Strom MaLo.
///
/// `ruhend` carries the facts for a ZAP Anmeldung; pass `None` for a consuming MaLo.
/// A surviving request continues at E_0622 Prüfschritt 50 (EBD 4.3, chapter 6.6.1, pp. 72–74).
#[must_use]
pub fn evaluate_anmeldung_teilnahme(
    malo_id: &str,
    stillgelegt: bool,
    ruhend: Option<super::RuhendeAnmeldung>,
    today: Date,
    lieferbeginn: Date,
    calendar: HolidayCalendar,
) -> Option<NbEntscheidung> {
    // ── 15: Wurde die Vorlauffrist eingehalten? ──────────────────────────────
    if !has_werktag_strictly_between(today, lieferbeginn, calendar) {
        return Some(strom(
            "A07",
            15,
            format!(
                "Vorlauffrist not met: requested Zuordnungsbeginn {lieferbeginn} vs receipt day {today}. \
                 GPKE Teil 2 Kap. 2.1.2 Nr. 1 (S. 18): spätester ÜT ist der Tag vor dem \
                 letzten WT vor dem Zuordnungsbeginn — at least one full Werktag must lie \
                 between receipt and Lieferbeginn; no Anmeldung is retroactive, whatever \
                 its Transaktionsgrund."
            ),
        ));
    }

    // ── 16–28: Ruhende Marktlokation ─────────────────────────────────────────
    //
    // Prüfschritt 16 asks whether the Ergänzung names a „Ruhende
    // Marktlokation" — the `ZAP` the caller maps onto `Ruhend`.
    if let Some(facts) = ruhend
        && let Some(entscheidung) = ruhende_marktlokation(malo_id, facts)
    {
        return Some(entscheidung);
    }

    // ── 30: Nimmt die Marktlokation an der Marktkommunikation teil? ──────────
    //
    // The EBD's own Hinweis enumerates the set: „Marktlokationen, die
    // stillgelegt sind bzw. Marktlokationen, die dem Modell 2 zur
    // ladevorgangscharfen bilanziellen Energiemengenzuordnungsmöglichkeit
    // zugeordnet sind." A **ruhende** Marktlokation is not in it — Prüfschritte
    // 16–28 exist precisely to check one, so refusing it here would refuse the
    // Anwendungsfall the tree is built around.
    if stillgelegt {
        return Some(strom(
            "A02",
            30,
            format!(
                "MaLo {} does not participate in market communication \
                 (lieferstatus = {}).",
                malo_id,
                LieferStatus::Stillgelegt
            ),
        ));
    }

    None
}

fn e_0622_verbrauchend(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    grid: &MaloGridRecord,
    partner_known: bool,
    receipt: OffsetDateTime,
    config: NetzCheckConfig,
) -> NbEntscheidung {
    let ruhend = (anfrage.marktlokationsart == Marktlokationsart::Ruhend).then_some(anfrage.ruhend);
    let stillgelegt = versorgung.is_some_and(|vs| vs.lieferstatus == LieferStatus::Stillgelegt);
    if let Some(outcome) = evaluate_anmeldung_teilnahme(
        &anfrage.malo_id,
        stillgelegt,
        ruhend,
        receipt.date(),
        anfrage.process_date,
        config.holiday_calendar,
    ) {
        return outcome;
    }

    // ── 50: Handelt es sich um eine Anmeldung für eine Neuanlage? ────────────
    if let Some(offen) = neuanlage_offen(anfrage, versorgung, 50) {
        return offen;
    }

    // ── 60: Sind alle zwingend notwendigen Anforderungen des LF erfüllt? ─────
    //
    // „Insbesondere die notwendige Zuordnungsermächtigung
    // (Bilanzkreis/Bilanzierungsverfahren) ist vorhanden."
    if let Some(reason) = anforderungen_nicht_erfuellt(anfrage, grid, partner_known) {
        return match reason {
            Anforderung::BilanzierungsgebietUnbekannt => NbEntscheidung::Escalate {
                reason: format!(
                    "UTILMD provides Bilanzierungsgebiet {:?} but the grid record for MaLo {} \
                     has none — the Zuordnungsermächtigung of E_0622 Prüfschritt 60 cannot be \
                     confirmed. Update the record via PUT /api/v1/malos/{}/grid.",
                    anfrage.bilanzierungsgebiet, anfrage.malo_id, anfrage.malo_id
                ),
            },
            Anforderung::Abweichung(detail) => strom("A05", 60, detail),
        };
    }
    if let Some(entscheidung) = zuordnungsermaechtigung_fehlt(anfrage, grid, "A05", 60) {
        return entscheidung;
    }

    // ── 70: Liegt bereits eine in Arbeit befindliche Anmeldung vor? ──────────
    if let Some(verdict) = strom_competing_application(anfrage, versorgung, receipt, false) {
        return verdict;
    }

    // Survived the Vorprüfung: the Bestätigung comes out of E_0623.
    NbEntscheidung::accept(EBD_LIEFERBEGINN, code(EBD_LIEFERBEGINN, "A51"))
}

// ── E_0622, erzeugende Marktlokation / Tranche (Prüfschritte 220–830) ─────────

fn e_0622_erzeugend(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    grid: &MaloGridRecord,
    partner_known: bool,
    receipt: OffsetDateTime,
    config: NetzCheckConfig,
) -> NbEntscheidung {
    let today = receipt.date();
    // ── 220: Handelt es sich um einen „Einzug in Neuanlage"? ─────────────────
    if let Some(offen) = neuanlage_offen(anfrage, versorgung, 220) {
        return offen;
    }

    // The date branch (300–830) is the whole point of this arm and it needs
    // facts the common projection does not carry. Escalating names what is
    // missing; guessing picks one of six published Fristen at random.
    let Some(erz) = anfrage.erzeugung.as_ref() else {
        return NbEntscheidung::Escalate {
            reason: format!(
                "Anmeldung erzeugender Marktlokation {} carries no Geschäftsvorfall and no \
                 Veräußerungsform (UTILMD SG10 CCI+Z22). E_0622 Prüfschritte 300–830 choose \
                 between six published Vorlauffristen on exactly those facts, so the decision \
                 cannot be made without them.",
                anfrage.malo_id
            ),
        };
    };

    // ── 260: Sind alle zwingend notwendigen Anforderungen des LF erfüllt? ────
    if let Some(reason) = anforderungen_nicht_erfuellt(anfrage, grid, partner_known) {
        return match reason {
            Anforderung::BilanzierungsgebietUnbekannt => NbEntscheidung::Escalate {
                reason: format!(
                    "UTILMD provides Bilanzierungsgebiet {:?} but the grid record for MaLo {} \
                     has none — the Zuordnungsermächtigung of E_0622 Prüfschritt 260 cannot be \
                     confirmed.",
                    anfrage.bilanzierungsgebiet, anfrage.malo_id
                ),
            },
            Anforderung::Abweichung(detail) => strom("A25", 260, detail),
        };
    }
    if let Some(entscheidung) = zuordnungsermaechtigung_fehlt(anfrage, grid, "A25", 260) {
        return entscheidung;
    }

    // GPKE Teil 2 Kap. 2.1.2 Nr. 1, p. 19 limits the competing-registration
    // refusal to cases 1 and 2. EBD 4.3 Kap. 6.6.1, p. 76 tests it before
    // selecting the case. A second pending process in case 3 needs NB review.
    if let Some(verdict) = strom_competing_application(anfrage, versorgung, receipt, true) {
        return verdict;
    }

    // ── 400 / 600: „Verändert sich die Veräußerungsform?" ────────────────────
    //
    // Geschäftsvorfall 1 and 2 branch on it, and the answer needs the
    // *bestehende* Veräußerungsform — the NB's own register, not the message.
    // Without it the Monatserster check of Prüfschritt 410 / 620 would refuse an
    // untermonatlichen Wechsel innerhalb derselben Veräußerungsform, which GPKE
    // Teil 2 Kap. 2.1.1 permits. Geschäftsvorfall 3 does not ask the question.
    if matches!(
        erz.geschaeftsvorfall,
        Geschaeftsvorfall::Eins | Geschaeftsvorfall::Zwei
    ) && erz.ist_veraeusserungsformwechsel().is_none()
    {
        return NbEntscheidung::Escalate {
            reason: format!(
                "MaLo {}: the Veräußerungsform in force at the Zuordnungsbeginn is \
                 unknown, so E_0622 Prüfschritt {} (Veräußerungsformwechsel?) cannot \
                 be answered. The angemeldete Form is {} (SG10 CCI+Z22); the \
                 bestehende one comes from the NB's EEG-/KWKG-Register.",
                anfrage.malo_id,
                if erz.geschaeftsvorfall == Geschaeftsvorfall::Eins {
                    400
                } else {
                    600
                },
                erz.angemeldete_veraeusserungsform.wire_code(),
            ),
        };
    }

    // ── 300 / 310: Geschäftsvorfall, then the date branch ────────────────────
    match erz.geschaeftsvorfall {
        Geschaeftsvorfall::Eins => gv1(anfrage, erz, today, config),
        Geschaeftsvorfall::Zwei => gv2(anfrage, erz, today, config),
        Geschaeftsvorfall::Drei => gv3(anfrage, erz, today, config),
    }
    .unwrap_or_else(|| NbEntscheidung::accept(EBD_LIEFERBEGINN, code(EBD_LIEFERBEGINN, "A58")))
}

/// `E_0622` Prüfschritte 400–440 — Geschäftsvorfall 1.
fn gv1(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    today: Date,
    config: NetzCheckConfig,
) -> Option<NbEntscheidung> {
    // 400 → 405 → 406: a Nicht-EEG-/-KWKG-Marktlokation with no
    // Veräußerungsformwechsel takes the ordinary Werktag rule — and, once it
    // passes, the tree leaves for E_0621. It does not fall through to 410.
    match nicht_eeg_werktagsregel(anfrage, erz, today, config, "A34", 406) {
        Arm::NichtZutreffend => {}
        Arm::Bestanden => return None,
        Arm::Ablehnung(d) => return Some(d),
    }
    if let Some(d) = untermonatlich_erlaubt(anfrage, erz, today, 410) {
        return Some(d);
    }
    // 410: Monatserster?
    if anfrage.process_date.day() != 1 {
        return Some(strom(
            "A27",
            410,
            monatserster_detail(anfrage, erz, "Geschäftsvorfall 1"),
        ));
    }
    // 420: verkürzter Wechsel? → 440 (5 WT) : 430 (1 Monat)
    if erz.ausfallverguetung {
        let Some(earliest_ut) = fristen::checked_sub_werktage(
            anfrage.process_date,
            EEG_VERKUERZTER_WECHSEL_WT,
            config.holiday_calendar,
        ) else {
            return Some(kalendergrenze());
        };
        if today > earliest_ut {
            return Some(strom(
                "A29",
                440,
                format!(
                    "Verkürzte Vorlauffrist not met: Zuordnungsbeginn {}, latest ÜT \
                     {earliest_ut} ({EEG_VERKUERZTER_WECHSEL_WT} WT vor dem \
                     Zuordnungsbeginn), receipt {today}. The plant leaves the \
                     Ausfallvergütung (§ 21 Abs. 1 Satz 1 Nr. 3 EEG 2023), for which GPKE Teil 2 \
                     Kap. 2.1.1 fixes the verkürzte Frist.",
                    anfrage.process_date
                ),
            ));
        }
        return None;
    }
    monatsfrist(anfrage, today, config, "A28", 430, "Geschäftsvorfall 1")
}

/// `E_0622` Prüfschritte 600–630 — Geschäftsvorfall 2.
fn gv2(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    today: Date,
    config: NetzCheckConfig,
) -> Option<NbEntscheidung> {
    match nicht_eeg_werktagsregel(anfrage, erz, today, config, "A30", 610) {
        Arm::NichtZutreffend => {}
        Arm::Bestanden => return None,
        Arm::Ablehnung(d) => return Some(d),
    }
    if let Some(d) = untermonatlich_erlaubt(anfrage, erz, today, 620) {
        return Some(d);
    }
    // 620: Monatserster?
    if anfrage.process_date.day() != 1 {
        return Some(strom(
            "A31",
            620,
            monatserster_detail(anfrage, erz, "Geschäftsvorfall 2"),
        ));
    }
    // 630: Vorlauffrist von einem Monat. Geschäftsvorfall 2 has no verkürzter
    // Wechsel — the tree goes straight from 620 to 630.
    monatsfrist(anfrage, today, config, "A32", 630, "Geschäftsvorfall 2")
}

/// `E_0622` Prüfschritte 800–830 — Geschäftsvorfall 3.
///
/// The shape differs: a date that is **not** a Monatserster is not refused
/// outright (there is no `A27`/`A31` here). It is routed to the Nicht-EEG check
/// and, failing that, to the one-month Vorlauffrist.
fn gv3(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    today: Date,
    config: NetzCheckConfig,
) -> Option<NbEntscheidung> {
    // 800 → 805 → 806: only reached when the date is not a Monatserster. A pass
    // here leaves the tree for E_0621; it does not continue to 810.
    if anfrage.process_date.day() != 1 && erz.nicht_eeg_kwkg {
        return (!has_werktag_strictly_between(
            today,
            anfrage.process_date,
            config.holiday_calendar,
        ))
        .then(|| {
            strom(
                "A35",
                806,
                nicht_eeg_detail(anfrage, today, "Geschäftsvorfall 3"),
            )
        });
    }

    // 810: Vorlauffrist von einem Monat.
    monatsfrist(anfrage, today, config, "A44", 810, "Geschäftsvorfall 3")
}

/// What a conditional arm of the tree did.
///
/// A three-way answer, because „passed" and „did not apply" lead to different
/// places: `406` leaves for `E_0621` — it does not fall through to the
/// Monatserster check the next Prüfschritt would run.
enum Arm {
    /// The arm's precondition is false; continue with the next Prüfschritt.
    NichtZutreffend,
    /// The arm applied and passed; the tree is finished with this branch.
    Bestanden,
    /// The arm applied and refused.
    Ablehnung(NbEntscheidung),
}

/// The `405`/`605` → `406`/`610` arm: a „Nicht-EEG-/-KWKG"-Marktlokation
/// without a Veräußerungsformwechsel keeps the ordinary Werktag rule.
fn nicht_eeg_werktagsregel(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    today: Date,
    config: NetzCheckConfig,
    reject_code: &'static str,
    pruefschritt: u16,
) -> Arm {
    // Prüfschritt 400/600 „ja" (a Veräußerungsformwechsel) skips this arm.
    if erz.ist_veraeusserungsformwechsel().unwrap_or(false) || !erz.nicht_eeg_kwkg {
        return Arm::NichtZutreffend;
    }
    if has_werktag_strictly_between(today, anfrage.process_date, config.holiday_calendar) {
        Arm::Bestanden
    } else {
        Arm::Ablehnung(strom(
            reject_code,
            pruefschritt,
            nicht_eeg_detail(anfrage, today, "Nicht-EEG-/-KWKG-Marktlokation"),
        ))
    }
}

/// The one place `E_0622` and GPKE Teil 2's Fristentabelle contradict each
/// other — see the module docs. Returns an `Escalate` rather than the
/// Monatserster refusal the EBD would give.
fn untermonatlich_erlaubt(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    today: Date,
    pruefschritt: u16,
) -> Option<NbEntscheidung> {
    if anfrage.process_date.day() == 1 {
        return None;
    }
    // Only the no-Wechsel case is contested; a Veräußerungsformwechsel is
    // Monatserster in both sources.
    if erz.ist_veraeusserungsformwechsel() != Some(false) {
        return None;
    }
    let permitted = matches!(
        erz.angemeldete_veraeusserungsform,
        Veraeusserungsform::Marktpraemie | Veraeusserungsform::SonstigeDirektvermarktung
    );
    permitted.then(|| NbEntscheidung::Escalate {
        reason: format!(
            "MaLo {}: untermonatlicher Zuordnungsbeginn {} without a Veräußerungsformwechsel \
             (bestehende und angemeldete Veräußerungsform sind beide {}). The published \
             sources disagree — GPKE Teil 2 Kap. 2.1.1 (S. 15) permits it („Der Zuordnungsbeginn darf \
             ein Monatserster oder untermonatlich sein\" / „Spätester ÜT ist der Tag vor dem \
             letzten WT\"), while EBD 4.3 E_0622 Prüfschritt {pruefschritt} would refuse it. \
             mako does not auto-reject against the Festlegung's own Fristentabelle \
             (§ 20 EnWG). Receipt {today}.",
            anfrage.malo_id,
            anfrage.process_date,
            erz.angemeldete_veraeusserungsform.wire_code(),
        ),
    })
}

/// „Ist die Vorlauffrist von einem Monat eingehalten?"
fn monatsfrist(
    anfrage: &AnmeldungAnfrage,
    today: Date,
    config: NetzCheckConfig,
    reject_code: &'static str,
    pruefschritt: u16,
    fall: &str,
) -> Option<NbEntscheidung> {
    let monate = config.eeg_zuordnung_vorlauf_monate;
    let Some(latest_ut) = fristen::subtract_months(anfrage.process_date, monate) else {
        return Some(kalendergrenze());
    };
    (today > latest_ut).then(|| {
        strom(
            reject_code,
            pruefschritt,
            format!(
                "Vorlauffrist not met ({fall}): Zuordnungsbeginn {}, latest ÜT {latest_ut} \
                 ({monate} month(s) ahead per GPKE Teil 2 Kap. 2.1.1 and § 21c EEG 2023), \
                 receipt {today}.",
                anfrage.process_date
            ),
        )
    })
}

fn monatserster_detail(
    anfrage: &AnmeldungAnfrage,
    erz: &ErzeugungsAnmeldung,
    fall: &str,
) -> String {
    format!(
        "Zuordnungsbeginn {} is not the first of a calendar month ({fall}, angemeldete \
         Veräußerungsform {}). A Wechsel der Veräußerungsform is only possible zum ersten \
         Kalendertag eines Monats (§ 21b Abs. 1 EEG 2023; GPKE Teil 2 Kap. 2.1.1).",
        anfrage.process_date,
        erz.angemeldete_veraeusserungsform.wire_code(),
    )
}

fn nicht_eeg_detail(anfrage: &AnmeldungAnfrage, today: Date, fall: &str) -> String {
    format!(
        "Vorlauffrist not met ({fall}): Zuordnungsbeginn {} vs receipt day {today}. Spätester \
         ÜT ist der Tag vor dem letzten WT vor dem Zuordnungsbeginn.",
        anfrage.process_date
    )
}

// ── Shared Prüfschritte ───────────────────────────────────────────────────────

/// `E_0622` Prüfschritte 50 / 220 — „Handelt es sich um eine Anmeldung für
/// eine Neuanlage?" resp. „… um einen ‚Einzug in Neuanlage'?", whose Hinweis
/// defines one: „Marktlokationen, bei denen der NB den Identifikator schon
/// vergeben hat, deren Inbetriebnahme aber noch in der Zukunft liegt" (EBD 4.3
/// Kap. 6.6.1, S. 74).
///
/// No store records a Marktlokation's Inbetriebnahme, so „ja" (`A04` / `A21`)
/// is never stated here. „Nein" is: a Marktlokation that has been supplied —
/// a running Zuordnung, a supply state other than `Unbeliefert`, an agreed
/// Lieferende or a begun Ersatz-/Grundversorgung — is in operation. One that
/// has never been supplied in `marktd`'s record is exactly the case the step
/// asks about, so the walk escalates there.
fn neuanlage_offen(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    pruefschritt: u16,
) -> Option<NbEntscheidung> {
    let in_betrieb = versorgung.is_some_and(|vs| {
        vs.lieferstatus != LieferStatus::Unbeliefert
            || vs
                .zuordnungen
                .iter()
                .any(|z| z.status == ZuordnungsStatus::Aktiv)
            || vs.lieferende.is_some()
            || vs.eog_seit.is_some()
    });
    (!in_betrieb).then(|| NbEntscheidung::Escalate {
        reason: format!(
            "MaLo {} has never been supplied in marktd's record, so whether its \
             Inbetriebnahme still lies ahead — an Anmeldung für eine Neuanlage, „Falscher \
             Prozess“ — cannot be answered (E_0622 Prüfschritt {pruefschritt}, EBD 4.3 \
             Kap. 6.6.1, S. 74).",
            anfrage.malo_id
        ),
    })
}

/// `E_0622` Prüfschritte 18–28 — an Anmeldung of a ruhende Marktlokation
/// (EBD 4.3 Kap. 6.6.1, S. 72 f.). `None` when the walk continues at 30.
fn ruhende_marktlokation(malo_id: &str, r: super::RuhendeAnmeldung) -> Option<NbEntscheidung> {
    let offen = |pruefschritt: u16, frage: &str| {
        Some(NbEntscheidung::Escalate {
            reason: format!(
                "Anmeldung ruhende Marktlokation {malo_id}: {frage} is not recorded (E_0622 \
                 Prüfschritt {pruefschritt}, EBD 4.3 Kap. 6.6.1)."
            ),
        })
    };
    // 18 — „Handelt es sich bei der ‚ruhenden Marktlokation' (SG5 LOC+Z22) im
    // System des Empfängers um eine verbrauchende Marktlokation?"
    match r.ruhende_ist_verbrauchend {
        None => {
            return offen(
                18,
                "whether the ruhende Marktlokation is a verbrauchende one",
            );
        }
        Some(false) => {
            return Some(strom(
                "A09",
                18,
                "Bei der angemeldeten ruhenden Marktlokation handelt es sich nicht um eine \
                 verbrauchende Marktlokation."
                    .to_owned(),
            ));
        }
        Some(true) => {}
    }
    // 19 — Neubildung einer Kundenanlage? „ja" → 20, „nein" → 25.
    let Some(neubildung) = r.neubildung_kundenanlage else {
        return offen(19, "whether the Anmeldung forms a new Kundenanlage");
    };
    // 20 / 27 — the virtueller Summenzähler, asked of the Kundenanlage to be
    // formed (20) or of the existing one (27); „nein" → 30.
    let summenzaehler_schritt = if neubildung {
        20
    } else {
        // 25 — „Handelt es sich bei der … Marktlokation (im SG5 LOC+Z16) um
        // eine Marktlokation ‚Kundenanlage'?"
        match r.z16_ist_kundenanlage {
            None => return offen(25, "whether the Marktlokation of LOC+Z16 is a Kundenanlage"),
            Some(false) => {
                return Some(strom(
                    "A08",
                    25,
                    "Bei der in der Anmeldung genannten Marktlokation (SG5 LOC+Z16) handelt es \
                     sich nicht um eine Kundenanlage."
                        .to_owned(),
                ));
            }
            Some(true) => {}
        }
        // 26 — behind the same Netzlokation(en)?
        match r.gleiche_netzlokationen {
            None => {
                return offen(
                    26,
                    "whether the ruhende Marktlokation lies behind the Kundenanlage's \
                     Netzlokation(en)",
                );
            }
            Some(false) => {
                return Some(strom(
                    "A37",
                    26,
                    "Die zu integrierende Marktlokation befindet sich nicht hinter der/den \
                     gleichen Netzlokation(en) wie die Marktlokation der Kundenanlage."
                        .to_owned(),
                ));
            }
            Some(true) => {}
        }
        27
    };
    match r.virtueller_summenzaehler {
        None => offen(
            summenzaehler_schritt,
            "whether the Kundenanlage's Energiemengen are determined by a virtueller \
             Summenzähler",
        ),
        Some(false) => None,
        // 22 / 28 — „Ist die ‚ruhende Marktlokation' (SG5 LOC+Z22) messtechnisch
        // mittels iMS erfasst?"
        Some(true) => {
            let (schritt, code) = if neubildung { (22, "A47") } else { (28, "A46") };
            match r.ruhende_ims {
                None => offen(
                    schritt,
                    "whether the ruhende Marktlokation is measured by an iMS",
                ),
                Some(false) => Some(strom(
                    code,
                    schritt,
                    "Die Marktlokation entspricht nicht den Anforderungen, da Messtechnische \
                     Einordnung nicht iMS."
                        .to_owned(),
                )),
                Some(true) => None,
            }
        }
    }
}

/// Outcome of the „zwingend notwendige Anforderungen" Prüfschritt.
enum Anforderung {
    /// The message asserts a Bilanzierungsgebiet the grid record cannot confirm.
    BilanzierungsgebietUnbekannt,
    /// A named deviation — the EBD requires it to be spelled out.
    Abweichung(String),
}

fn anforderungen_nicht_erfuellt(
    anfrage: &AnmeldungAnfrage,
    grid: &MaloGridRecord,
    partner_known: bool,
) -> Option<Anforderung> {
    if let (Some(req), Some(have)) = (&anfrage.bilanzierungsgebiet, &grid.bilanzierungsgebiet)
        && req != have
    {
        return Some(Anforderung::Abweichung(format!(
            "Bilanzierungsgebiet mismatch: UTILMD contains '{req}' but the grid record for \
             MaLo {} has '{have}'. Die Zuordnungsermächtigung \
             (Bilanzkreis/Bilanzierungsverfahren) kann nicht erfüllt werden.",
            anfrage.malo_id
        )));
    }
    if anfrage.bilanzierungsgebiet.is_some() && grid.bilanzierungsgebiet.is_none() {
        return Some(Anforderung::BilanzierungsgebietUnbekannt);
    }
    if !partner_known {
        return Some(Anforderung::Abweichung(format!(
            "LF MP-ID {} is not registered in the partner directory, so the Anmeldung cannot \
             be answered over AS4. The LF must publish their MP-ID at bdew-codes.de and \
             register a channel before initiating a Lieferbeginn.",
            anfrage.new_supplier_gln
        )));
    }
    None
}

/// `E_0622` Prüfschritt 60 / 260 — „Insbesondere die notwendige
/// Zuordnungsermächtigung (Bilanzkreis/Bilanzierungsverfahren) ist vorhanden."
///
/// The BKV authorises „je ZRT, BG, BK und LF ab einem bestimmten Zeitpunkt"
/// (BK6-24-174 Anlage 3 Kap. 10.2.1, S. 119), and after a Deaktivierung „können
/// keine Zuordnungen mit Gültigkeit nach dem Deaktivierungsdatum mehr
/// durchgeführt werden" (Kap. 10.3.1, S. 121). So the Anmeldung is covered when
/// an Ermächtigung for its Lieferant, Bilanzkreis and Bilanzierungsgebiet holds
/// on the Zuordnungsbeginn. The Anmeldung names no Zeitreihentyp, so the ZRT is
/// not part of the match.
///
/// `None` from here means covered. An unread store escalates; an Anmeldung
/// without a Bilanzkreis, or one no Ermächtigung covers, is refused with the
/// deviation named — the code's Bemerkung requires it.
fn zuordnungsermaechtigung_fehlt(
    anfrage: &AnmeldungAnfrage,
    grid: &MaloGridRecord,
    code: &'static str,
    pruefschritt: u16,
) -> Option<NbEntscheidung> {
    let Some(ermaechtigungen) = anfrage.zuordnungsermaechtigungen.as_deref() else {
        return Some(NbEntscheidung::Escalate {
            reason: format!(
                "The Zuordnungsermächtigungen for LF {} were not read, so E_0622 Prüfschritt \
                 {pruefschritt} („die notwendige Zuordnungsermächtigung … ist vorhanden\") \
                 cannot be answered.",
                anfrage.new_supplier_gln
            ),
        });
    };
    let Some(bilanzkreis) = anfrage.bilanzkreis.as_deref() else {
        return Some(strom(
            code,
            pruefschritt,
            "Die Anmeldung nennt keinen Bilanzkreis (SG10 CAV+ZV4), daher kann keine \
             Zuordnungsermächtigung die Zuordnung abdecken."
                .to_owned(),
        ));
    };
    let Some(bilanzierungsgebiet) = grid
        .bilanzierungsgebiet
        .as_deref()
        .or(anfrage.bilanzierungsgebiet.as_deref())
    else {
        return Some(NbEntscheidung::Escalate {
            reason: format!(
                "Neither the grid record nor the Anmeldung names a Bilanzierungsgebiet for \
                 MaLo {}, so the Zuordnungsermächtigung of E_0622 Prüfschritt {pruefschritt} \
                 cannot be matched. Update the record via PUT /api/v1/malos/{}/grid.",
                anfrage.malo_id, anfrage.malo_id
            ),
        });
    };
    let lf = anfrage.new_supplier_gln.as_str();
    let tag = anfrage.process_date;
    let passend = |z: &&ZuordnungsermaechtigungRecord| {
        z.lf_mp_id == lf
            && z.bilanzkreis == bilanzkreis
            && z.bilanzierungsgebiet == bilanzierungsgebiet
    };
    if ermaechtigungen
        .iter()
        .filter(passend)
        .any(|z| z.gilt_am(tag))
    {
        return None;
    }
    let detail = match ermaechtigungen
        .iter()
        .filter(passend)
        .max_by_key(|z| z.valid_from)
    {
        Some(z) if z.valid_from > tag => format!(
            "Die Zuordnungsermächtigung des BKV {} für LF {lf}, Bilanzkreis {bilanzkreis} \
             und Bilanzierungsgebiet {bilanzierungsgebiet} gilt erst ab {}; der \
             Zuordnungsbeginn {tag} ist nicht abgedeckt.",
            z.bkv_mp_id, z.valid_from
        ),
        Some(z) => format!(
            "Die Zuordnungsermächtigung des BKV {} für LF {lf}, Bilanzkreis {bilanzkreis} \
             und Bilanzierungsgebiet {bilanzierungsgebiet} ist zum {} deaktiviert; der \
             Zuordnungsbeginn {tag} ist nicht abgedeckt.",
            z.bkv_mp_id,
            z.valid_to.map_or_else(String::new, |d| d.to_string())
        ),
        None => format!(
            "Für LF {lf}, Bilanzkreis {bilanzkreis} und Bilanzierungsgebiet \
             {bilanzierungsgebiet} liegt dem NB keine Zuordnungsermächtigung vor."
        ),
    };
    Some(strom(code, pruefschritt, detail))
}

/// GPKE Teil 2 chapter 2.1.2 step 1, p. 19 orders applications by receipt.
fn strom_competing_application(
    application: &AnmeldungAnfrage,
    supply: Option<&VersorgungsStatusRecord>,
    received: OffsetDateTime,
    generation: bool,
) -> Option<NbEntscheidung> {
    let supply = supply?;
    let new_share = application
        .erzeugung
        .as_ref()
        .is_some_and(|e| e.geschaeftsvorfall == Geschaeftsvorfall::Drei);
    let code = if generation {
        ("A45", 270)
    } else {
        ("A06", 70)
    };
    // PostgreSQL stores the signed receipt to microsecond precision.
    let micros = |time: OffsetDateTime| time.unix_timestamp_nanos().div_euclid(1_000);
    let mut unresolved = false;
    let measured = supply
        .angekuendigte()
        .map(|z| (z.process_id, z.lf_mp_id.as_str(), z.received_at));
    let unmeasured = supply
        .unmeasured_applications
        .iter()
        .map(|r| (Some(r.process_id), r.lf_mp_id.as_str(), Some(r.received_at)));
    for (_, supplier, at) in measured
        .chain(unmeasured)
        .filter(|(id, _, _)| *id != Some(application.process_id))
    {
        match at.map(micros) {
            Some(at) if at < micros(received) => {
                let detail = format!(
                    "An earlier Anmeldung from LF {} is pending on MaLo {}.",
                    supplier, application.malo_id
                );
                return Some(if new_share {
                    NbEntscheidung::Escalate {
                        reason: format!("tranche_competing_registration: {detail}"),
                    }
                } else {
                    strom(code.0, code.1, detail)
                });
            }
            Some(at) if at > micros(received) => {}
            _ => unresolved = true,
        }
    }
    if unresolved {
        return Some(NbEntscheidung::Escalate {
            reason: format!(
                "application_receipt_order_unresolved: Check the original receipt times of the competing Anmeldungen on MaLo {}.",
                application.malo_id
            ),
        });
    }
    if !new_share
        && supply.lieferstatus == LieferStatus::Beliefert
        && !supply.ist_tranchiert()
        && supply
            .aktive_am(application.process_date)
            .any(|z| z.lf_mp_id == application.new_supplier_gln)
    {
        return Some(strom(
            code.0,
            code.1,
            format!(
                "MaLo {} is already supplied by LF {}.",
                application.malo_id, application.new_supplier_gln
            ),
        ));
    }
    None
}

// ── G_0011 — Gas (E_3005) ─────────────────────────────────────────────────────

fn g_0011(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    grid: &MaloGridRecord,
    partner_known: bool,
    today: Date,
    config: NetzCheckConfig,
) -> NbEntscheidung {
    // The AHB is explicit: „Die Prüfungen, die zu den Codes A03, A04, A16 und
    // A17 führen, sind zuerst durchzuführen." A16 is the Gas spelling of
    // „nimmt nicht an der Marktkommunikation teil"; A02 is not a G_0011 code.
    if let Some(vs) = versorgung
        && matches!(
            vs.lieferstatus,
            LieferStatus::Stillgelegt | LieferStatus::Ruhend
        )
    {
        return gas(
            "A16",
            10,
            format!(
                "Identifizierte Marktlokation {} nimmt nicht an der Marktkommunikation teil \
                 (lieferstatus = {}).",
                anfrage.malo_id, vs.lieferstatus
            ),
        );
    }
    if grid.nb_mp_id != anfrage.grid_operator_gln {
        return gas(
            "A04",
            10,
            format!(
                "Marktlokation {} is assigned to NB {} and not to {} at the Eingangsdatum of \
                 the message.",
                anfrage.malo_id, grid.nb_mp_id, anfrage.grid_operator_gln
            ),
        );
    }

    // Fristen — E17.
    if let Some(d) = gas_date_rule(anfrage, today, config) {
        return d;
    }

    // Bilanzierungsproblem — E13, not the Strom A05.
    if let (Some(req), Some(have)) = (&anfrage.bilanzierungsgebiet, &grid.bilanzierungsgebiet)
        && req != have
    {
        return gas(
            "E13",
            20,
            format!(
                "Bilanzierungsgebiet mismatch: UTILMD contains '{req}' but the grid record for \
                 MaLo {} has '{have}' — der Bilanzkreis bzw. der erforderliche Zeitreihentyp \
                 ist in der Zuordnungsermächtigung nicht aufgeführt.",
                anfrage.malo_id
            ),
        );
    }
    if anfrage.bilanzierungsgebiet.is_some() && grid.bilanzierungsgebiet.is_none() {
        return NbEntscheidung::Escalate {
            reason: format!(
                "UTILMD provides Bilanzierungsgebiet {:?} but the grid record for MaLo {} has \
                 none — the Zuordnungsermächtigung cannot be confirmed.",
                anfrage.bilanzierungsgebiet, anfrage.malo_id
            ),
        };
    }

    // Andere Anmeldung in Bearbeitung — ZC5; ein bereits bestätigter Vorgang — Z08.
    if let Some(vs) = versorgung {
        if let Some(rival) = vs.andere_anmeldung_in_bearbeitung(&anfrage.new_supplier_gln) {
            return gas(
                "ZC5",
                30,
                format!(
                    "MaLo {} already has a pending Lieferbeginn from LF {}.",
                    anfrage.malo_id, rival.lf_mp_id
                ),
            );
        }
        if vs.lieferstatus == LieferStatus::Beliefert
            && vs
                .aktive_am(anfrage.process_date)
                .any(|z| z.lf_mp_id == anfrage.new_supplier_gln.as_str())
        {
            return gas(
                "Z08",
                30,
                format!(
                    "MaLo {} is already supplied by LF {} — der angefragte Geschäftsvorfall \
                     wurde bereits bestätigt.",
                    anfrage.malo_id, anfrage.new_supplier_gln
                ),
            );
        }
    }

    if !partner_known {
        return gas(
            "E14",
            40,
            format!(
                "LF MP-ID {} is not registered in the partner directory, so the Anmeldung \
                 cannot be answered over AS4.",
                anfrage.new_supplier_gln
            ),
        );
    }

    NbEntscheidung::accept(EBD_LIEFERBEGINN_GAS, code(EBD_LIEFERBEGINN_GAS, "E15"))
}

/// GeLi Gas 3.0 ch. 3.2.1, p. 8. A date on the receipt day also depends on metering.
pub(super) fn gas_datum_ohne_wechsel(
    requested: Date,
    received: Date,
    metering: Messtyp,
    config: NetzCheckConfig,
) -> Option<bool> {
    if requested > received {
        return Some(true);
    }
    if metering.registrierende_messung() == Some(true) {
        return Some(false);
    }
    let six_weeks = requested.checked_add(Duration::weeks(GAS_RUECKWIRKUNG_WOCHEN))?;
    let until = fristen::checked_add_werktage(
        six_weeks,
        config.gas_bearbeitungsfrist_wt,
        config.holiday_calendar,
    )?;
    if received > until {
        return Some(false);
    }
    metering
        .registrierende_messung()
        .map(|registrierend| !registrierend)
}

/// Gas date rule (Transaktionsgrund-aware) — see module docs. `None` = valid.
fn gas_date_rule(
    anfrage: &AnmeldungAnfrage,
    today: Date,
    config: NetzCheckConfig,
) -> Option<NbEntscheidung> {
    let cal = config.holiday_calendar;
    let d = anfrage.process_date;
    let wechsel_minimum =
        || fristen::vorlauf::fruehester_lieferbeginn(fristen::Sparte::Gas, true, today, cal);
    match anfrage.transaktionsgrund.as_deref() {
        Some("E03") => {
            let Some(earliest) = wechsel_minimum() else {
                return Some(NbEntscheidung::Escalate {
                    reason: "Der früheste Wechseltermin liegt außerhalb des Kalenders.".into(),
                });
            };
            (d < earliest).then(|| gas("E17", 10, format!(
                "Für den Gas-Lieferantenwechsel zum {d} fehlen ab Eingang {today} die erforderlichen \
                 {GAS_WECHSEL_VORLAUF_WT} Werktage. Frühester Termin ist der {earliest} \
                 (AWH GeLi Gas 1.2 Kap. 2.5.2 Nr. 1, S. 39)."
            )))
        }
        Some(_) => match gas_datum_ohne_wechsel(d, today, anfrage.messtyp, config) {
            Some(true) => None,
            Some(false) => Some(gas(
                "E17",
                10,
                format!(
                    "Gasanmeldung zum {d} bei Eingang am {today} und Messart {} außerhalb der zulässigen Frist \
                 (GeLi Gas 3.0 Kap. 3.2.1, S. 8).",
                    anfrage.messtyp
                ),
            )),
            None => Some(NbEntscheidung::Escalate {
                reason: "Prüf die Messart und das zulässige Zeitfenster der Gasanmeldung.".into(),
            }),
        },
        // No readable Transaktionsgrund: never auto-reject a backdated
        // Anmeldung that may be a lawful move-in (§ 20 EnWG) — escalate. A
        // date inside the Wechsel lead is the same question: lawful for an
        // Ein-/Auszug, too close for a Wechsel, and only the Grund says which.
        None if d < today => Some(NbEntscheidung::Escalate {
            reason: format!(
                "Backdated Gas Anmeldung ({d}, receipt {today}) without a readable SG4 STS \
                 Transaktionsgrund — cannot distinguish a lawful retroactive Ein-/Auszug \
                 (6-week window) from an impermissible retroactive Wechsel. Operator review \
                 required.",
            ),
        }),
        None => wechsel_minimum()
            .is_none_or(|earliest| d < earliest)
            .then(|| NbEntscheidung::Escalate {
                reason: format!(
                    "Gas Anmeldung zum {d} (receipt {today}) without a readable SG4 STS \
                     Transaktionsgrund — inside the {GAS_WECHSEL_VORLAUF_WT}-WT lead a \
                     Wechsel (E03) is refused E17 and an Ein-/Auszug is not. Operator \
                     review required.",
                ),
            }),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use mako_markt::repository::{
        LfZuordnung, LieferStatus, VersorgungsStatusRecord, ZuordnungsStatus,
    };
    use time::{Date, Month, OffsetDateTime, macros::datetime};
    use uuid::Uuid;

    use mako_markt::domain::Sparte;

    use super::super::types::Marktlokationsart;

    fn make_anfrage(pid: u32, process_date: Date) -> AnmeldungAnfrage {
        AnmeldungAnfrage {
            pid,
            process_id: Uuid::new_v4(),
            malo_id: "51238696012".to_owned(),
            new_supplier_gln: "9900357000004".to_owned(),
            grid_operator_gln: "9900000000002".to_owned(),
            bilanzierungsgebiet: Some("11YB-TENNET----U".to_owned()),
            process_date,
            sparte: Sparte::Strom,
            messtyp: Messtyp::Slp,
            transaktionsgrund: Some("E03".to_owned()),
            marktlokationsart: Marktlokationsart::Verbrauchend,
            erzeugung: None,
            abmeldeanfrage: crate::nb::Abmeldeanfrage::NichtErforderlich,
            ruhend: crate::nb::types::RuhendeAnmeldung::default(),
            bilanzkreis: Some(BK.to_owned()),
            zuordnungsermaechtigungen: Some(vec![ermaechtigung(
                Date::from_calendar_date(2020, Month::January, 1).unwrap(),
                None,
            )]),
        }
    }

    const BK: &str = "11XBK-LF-------9";

    /// A Zuordnungsermächtigung for the test LF, Bilanzkreis and
    /// Bilanzierungsgebiet, valid `[von, bis)`.
    fn ermaechtigung(von: Date, bis: Option<Date>) -> ZuordnungsermaechtigungRecord {
        ZuordnungsermaechtigungRecord {
            bkv_mp_id: "9900000000019".to_owned(),
            lf_mp_id: "9900357000004".to_owned(),
            bilanzkreis: BK.to_owned(),
            bilanzierungsgebiet: "11YB-TENNET----U".to_owned(),
            zeitreihentyp: "SLS".to_owned(),
            valid_from: von,
            valid_to: bis,
            deaktivierung_nachrichtendatum: None,
        }
    }

    fn make_gas_anfrage(transaktionsgrund: Option<&str>, process_date: Date) -> AnmeldungAnfrage {
        let mut a = make_anfrage(44001, process_date);
        a.sparte = Sparte::Gas;
        a.transaktionsgrund = transaktionsgrund.map(ToOwned::to_owned);
        a
    }

    /// An erzeugende Anmeldung with the facts `E_0622` 300–830 needs.
    fn make_erz_anfrage(
        process_date: Date,
        gv: Geschaeftsvorfall,
        bestehende: Veraeusserungsform,
        angemeldete: Veraeusserungsform,
    ) -> AnmeldungAnfrage {
        let mut a = make_anfrage(55_077, process_date);
        a.marktlokationsart = Marktlokationsart::Erzeugend;
        a.erzeugung = Some(ErzeugungsAnmeldung {
            geschaeftsvorfall: gv,
            angemeldete_veraeusserungsform: angemeldete,
            bestehende_veraeusserungsform: Some(bestehende),
            nicht_eeg_kwkg: false,
            ausfallverguetung: false,
            // Untranchiert: the Anmeldung is for the whole Marktlokation.
            gewuenschter_prozentsatz: None,
            tranchen_prozent: std::collections::BTreeMap::new(),
            direktvermarktungspflichtig: None,
        });
        a
    }

    fn make_grid() -> MaloGridRecord {
        MaloGridRecord {
            malo_id: "51238696012".to_owned(),
            nb_mp_id: "9900000000002".to_owned(),
            bilanzierungsgebiet: Some("11YB-TENNET----U".to_owned()),
            netzgebiet: None,
        }
    }

    fn make_versorgung(
        status: LieferStatus,
        lf_mp_id: Option<String>,
        lf_mp_id_next: Option<String>,
    ) -> VersorgungsStatusRecord {
        VersorgungsStatusRecord {
            unmeasured_applications: vec![],
            malo_id: "51238696012".parse().unwrap(),
            lieferstatus: status,
            zuordnungen: lf_mp_id
                .map(|lf| LfZuordnung::ganz(lf, ZuordnungsStatus::Aktiv))
                .into_iter()
                .chain(lf_mp_id_next.map(|lf| LfZuordnung {
                    process_id: Some(uuid::Uuid::new_v4()),
                    received_at: Some(NOW - time::Duration::minutes(1)),
                    ..LfZuordnung::ganz(lf, ZuordnungsStatus::Angekuendigt)
                }))
                .collect(),
            lieferende: None,
            msb_mp_id: None,
            nb_mp_id: "9900000000002".to_owned(),
            eog_seit: None,
            last_process_id: None,
            updated_at: OffsetDateTime::now_utc(),
            tenant: "9900000000002".to_owned(),
            version: 1,
        }
    }

    fn d(y: i32, m: Month, day: u8) -> Date {
        Date::from_calendar_date(y, m, day).unwrap()
    }

    fn cfg() -> NetzCheckConfig {
        NetzCheckConfig::default()
    }

    const CAL: HolidayCalendar = HolidayCalendar::BdewMaKo;

    // 2026-07-08 10:00 UTC → Berlin date Wed 2026-07-08.
    const NOW: OffsetDateTime = datetime!(2026-07-08 10:00 UTC);
    // Friday receipt for weekend-crossing cases.
    const NOW_FRIDAY: OffsetDateTime = datetime!(2026-07-10 10:00 UTC);

    fn run(
        anfrage: &AnmeldungAnfrage,
        vs: &VersorgungsStatusRecord,
        now: OffsetDateTime,
    ) -> NbEntscheidung {
        evaluate(anfrage, Some(vs), Some(&make_grid()), true, now, &cfg())
    }

    // ── Strom Vorlauffrist (Prüfschritt 15, A07) ─────────────────────────────

    #[test]
    fn strom_accept_full_werktag_between() {
        // ÜT Wed 07-08 → D Fri 07-10: Thu 07-09 lies between. Accept.
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert!(result.is_accept(), "expected Accept, got {result:?}");
    }

    // ── Zuordnungsermächtigung (Prüfschritt 60 / 260, A05 / A25) ─────────────

    /// The refusal `E_0622` publishes for `code` at `schritt`, or a panic.
    fn abgelehnt(result: &NbEntscheidung, code: &str, schritt: u16) -> String {
        match result {
            NbEntscheidung::Reject(r) => {
                assert_eq!(result.antwortcode(), Some(code), "{r:?}");
                assert_eq!(result.ebd(), Some("E_0622"));
                assert_eq!(r.pruefschritt, schritt);
                r.detail.clone()
            }
            other => panic!("expected {code} at Prüfschritt {schritt}, got {other:?}"),
        }
    }

    /// A Bilanzkreis no Zuordnungsermächtigung names is not confirmed: the BKV
    /// authorises „je ZRT, BG, BK und LF" (MaBiS Kap. 10.2.1, S. 119).
    #[test]
    fn an_unauthorised_bilanzkreis_is_refused_a05() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.bilanzkreis = Some("11XBK-STD------Y".to_owned());
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let detail = abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
        assert!(detail.contains("11XBK-STD------Y"), "{detail}");
    }

    /// The Ermächtigung is the LF's: one for another Lieferant covers nothing.
    #[test]
    fn another_lieferants_ermaechtigung_covers_nothing() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.new_supplier_gln = "9900000000026".to_owned();
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
    }

    /// None on file is an answer, and it is a refusal.
    #[test]
    fn no_ermaechtigung_on_file_is_refused() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.zuordnungsermaechtigungen = Some(Vec::new());
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
    }

    /// An unread store is no all-clear either: the step escalates.
    #[test]
    fn an_unread_store_escalates() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.zuordnungsermaechtigungen = None;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert!(
            matches!(result, NbEntscheidung::Escalate { .. }),
            "{result:?}"
        );
    }

    /// An Anmeldung without a Bilanzkreis cannot be covered.
    #[test]
    fn an_anmeldung_without_a_bilanzkreis_is_refused() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.bilanzkreis = None;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
    }

    /// After a 55072, „können keine Zuordnungen mit Gültigkeit nach dem
    /// Deaktivierungsdatum mehr durchgeführt werden" (Kap. 10.3.1, S. 121): a
    /// Zuordnungsbeginn on the Deaktivierungsdatum is refused, the day before
    /// is still covered.
    #[test]
    fn a_deaktivierung_ends_the_cover_on_its_date() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let ende = d(2026, Month::August, 1);
        let mut anfrage = make_anfrage(55001, ende);
        anfrage.zuordnungsermaechtigungen =
            Some(vec![ermaechtigung(d(2026, Month::January, 1), Some(ende))]);
        let detail = abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
        assert!(detail.contains("deaktiviert"), "{detail}");

        anfrage.process_date = d(2026, Month::July, 31);
        assert!(run(&anfrage, &vs, NOW).is_accept());
    }

    /// An Ermächtigung that begins after the Zuordnungsbeginn does not cover it.
    #[test]
    fn an_ermaechtigung_from_a_later_date_does_not_cover() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.zuordnungsermaechtigungen =
            Some(vec![ermaechtigung(d(2026, Month::August, 1), None)]);
        let detail = abgelehnt(&run(&anfrage, &vs, NOW), "A05", 60);
        assert!(detail.contains("erst ab"), "{detail}");
    }

    /// The erzeugende branch asks the same question at Prüfschritt 260 and
    /// answers it with its own code, `A25`.
    #[test]
    fn the_erzeugende_branch_refuses_a25_at_260() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mut anfrage = make_erz_anfrage(
            d(2026, Month::September, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::Marktpraemie,
            Veraeusserungsform::Marktpraemie,
        );
        anfrage.zuordnungsermaechtigungen = Some(Vec::new());
        abgelehnt(&run(&anfrage, &vs, NOW), "A25", 260);
    }

    /// A Bestätigung is not the absence of a code: `SG4 STS+E01` is Muss, and
    /// the code comes from `E_0623`, not from the Vorprüfung `E_0622`.
    #[test]
    fn the_bestaetigung_states_a51_from_e0623() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A51"));
        assert_eq!(result.ebd(), Some("E_0623"));
    }

    #[test]
    fn strom_reject_next_day() {
        // ÜT Wed → D Thu: no Werktag strictly between → A07.
        let anfrage = make_anfrage(55001, d(2026, Month::July, 9));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A07"), "got {result:?}");
        assert_eq!(result.ebd(), Some("E_0622"));
    }

    #[test]
    fn strom_reject_past_date_even_for_einzug() {
        // No Anmeldung is retroactive, whatever its Transaktionsgrund
        // (GPKE Teil 2 Kap. 2.1.2 Nr. 1).
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 7));
        anfrage.transaktionsgrund = Some("E01".to_owned());
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("A07"));
    }

    #[test]
    fn strom_reject_today() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 8));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("A07"));
    }

    #[test]
    fn strom_weekend_pushes_earliest_start() {
        // ÜT Fri 07-10 → D Mon 07-13: only Sat/Sun between → A07.
        let anfrage = make_anfrage(55001, d(2026, Month::July, 13));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert_eq!(run(&anfrage, &vs, NOW_FRIDAY).antwortcode(), Some("A07"));

        // D Tue 07-14: Mon 07-13 lies between → Accept.
        let anfrage = make_anfrage(55001, d(2026, Month::July, 14));
        assert!(run(&anfrage, &vs, NOW_FRIDAY).is_accept());
    }

    #[test]
    fn strom_rule_is_messtyp_independent() {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.messtyp = Messtyp::Rlm;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert!(run(&anfrage, &vs, NOW).is_accept());
    }

    // ── Prüfschritt 30 — Marktkommunikationsteilnahme ────────────────────────

    #[test]
    fn stillgelegt_malo_rejected_a02() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(LieferStatus::Stillgelegt, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A02"), "got {result:?}");
    }

    /// A ruhende Marktlokation **is** an Anmeldung subject: `E_0622`
    /// Prüfschritt 10 routes „verbrauchende oder ruhende" down the same branch
    /// and Prüfschritt 30's Hinweis names only stillgelegte Marktlokationen and
    /// the Modell-2-Zuordnung. Refusing it A02 refused the Anwendungsfall the
    /// tree's Prüfschritte 16–28 exist to check.
    #[test]
    fn a_ruhende_malo_is_not_rejected_a02() {
        let mut anfrage = ruhende_anfrage();
        anfrage.ruhend.virtueller_summenzaehler = Some(false);
        let vs = make_versorgung(LieferStatus::Ruhend, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert!(result.is_accept(), "expected Accept, got {result:?}");
    }

    /// An Anmeldung of a ruhende Marktlokation into an existing Kundenanlage
    /// with every fact of Prüfschritte 18–28 stated as passing.
    fn ruhende_anfrage() -> AnmeldungAnfrage {
        let mut anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        anfrage.marktlokationsart = Marktlokationsart::Ruhend;
        anfrage.ruhend = crate::nb::types::RuhendeAnmeldung {
            ruhende_ist_verbrauchend: Some(true),
            neubildung_kundenanlage: Some(false),
            virtueller_summenzaehler: Some(true),
            ruhende_ims: Some(true),
            z16_ist_kundenanlage: Some(true),
            gleiche_netzlokationen: Some(true),
        };
        anfrage
    }

    /// `E_0622` Prüfschritte 18–28 (EBD 4.3 Kap. 6.6.1, S. 72 f.): each
    /// „nein" refuses with its own code, and each unrecorded fact the walk
    /// reaches escalates naming its step.
    #[test]
    fn the_ruhende_steps_are_walked() {
        let vs = make_versorgung(LieferStatus::Ruhend, None, None);
        assert!(run(&ruhende_anfrage(), &vs, NOW).is_accept());

        let refused = |f: fn(&mut AnmeldungAnfrage), code: &str, schritt: u16| {
            let mut a = ruhende_anfrage();
            f(&mut a);
            let r = run(&a, &vs, NOW);
            assert_eq!(r.antwortcode(), Some(code), "{r:?}");
            assert!(matches!(&r, NbEntscheidung::Reject(rr) if rr.pruefschritt == schritt));
        };
        refused(
            |a| a.ruhend.ruhende_ist_verbrauchend = Some(false),
            "A09",
            18,
        );
        refused(|a| a.ruhend.z16_ist_kundenanlage = Some(false), "A08", 25);
        refused(|a| a.ruhend.gleiche_netzlokationen = Some(false), "A37", 26);
        refused(|a| a.ruhend.ruhende_ims = Some(false), "A46", 28);
        refused(
            |a| {
                a.ruhend.neubildung_kundenanlage = Some(true);
                a.ruhend.ruhende_ims = Some(false);
            },
            "A47",
            22,
        );

        for (f, schritt) in [
            (
                (|a: &mut AnmeldungAnfrage| a.ruhend.ruhende_ist_verbrauchend = None)
                    as fn(&mut AnmeldungAnfrage),
                "18",
            ),
            (|a| a.ruhend.neubildung_kundenanlage = None, "19"),
            (|a| a.ruhend.z16_ist_kundenanlage = None, "25"),
            (|a| a.ruhend.gleiche_netzlokationen = None, "26"),
            (|a| a.ruhend.virtueller_summenzaehler = None, "27"),
            (|a| a.ruhend.ruhende_ims = None, "28"),
        ] {
            let mut a = ruhende_anfrage();
            f(&mut a);
            match run(&a, &vs, NOW) {
                NbEntscheidung::Escalate { reason } => {
                    assert!(
                        reason.contains(&format!("Prüfschritt {schritt}")),
                        "{reason}"
                    );
                }
                other => panic!("Prüfschritt {schritt} unrecorded must escalate: {other:?}"),
            }
        }
    }

    /// `E_0622` Prüfschritte 50 / 220: a Marktlokation never supplied in the
    /// record may be a Neuanlage whose Inbetriebnahme lies ahead, which the
    /// tree refuses as „Falscher Prozess" — no store records it, so the walk
    /// escalates rather than confirm (EBD 4.3 Kap. 6.6.1, S. 74).
    #[test]
    fn a_never_supplied_malo_escalates_at_the_neuanlage_step() {
        let vs = make_versorgung(LieferStatus::Unbeliefert, None, None);
        let r = run(&make_anfrage(55001, d(2026, Month::July, 10)), &vs, NOW);
        assert!(
            matches!(&r, NbEntscheidung::Escalate { reason } if reason.contains("Prüfschritt 50")),
            "{r:?}"
        );
        let mut erz = make_anfrage(55077, d(2026, Month::September, 1));
        erz.marktlokationsart = Marktlokationsart::Erzeugend;
        let r = run(&erz, &vs, NOW);
        assert!(
            matches!(&r, NbEntscheidung::Escalate { reason } if reason.contains("Prüfschritt 220")),
            "{r:?}"
        );
        // Once supplied, it is in operation.
        let mut ended = make_versorgung(LieferStatus::Unbeliefert, None, None);
        ended.lieferende = Some(d(2026, Month::June, 30));
        assert!(run(&make_anfrage(55001, d(2026, Month::July, 10)), &ended, NOW).is_accept());
    }

    // ── Prüfschritt 70 / 270 — andere Anmeldung in Bearbeitung ───────────────

    #[test]
    fn reject_conflicting_supply() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(
            LieferStatus::Beliefert,
            Some("9900111111111".to_owned()),
            Some("9900222222222".to_owned()),
        );
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A06"), "got {result:?}");
    }

    #[test]
    fn competing_anmeldungen_use_receipt_order_even_for_the_same_supplier() {
        let application = make_anfrage(55_001, d(2026, Month::July, 10));
        let mut supply = make_versorgung(
            LieferStatus::Beliefert,
            Some("9900111111111".into()),
            Some(application.new_supplier_gln.clone()),
        );
        let later = NOW + time::Duration::seconds(1);
        for (receipt, expected) in [
            (Some(later), Some("A51")),
            (Some(NOW), None),
            (None, None),
            (Some(NOW - time::Duration::seconds(1)), Some("A06")),
        ] {
            supply.zuordnungen[1].received_at = receipt;
            let decision = run(&application, &supply, NOW);
            assert_eq!(decision.antwortcode(), expected, "{decision:?}");
            if expected.is_none() {
                assert!(
                    matches!(decision, NbEntscheidung::Escalate { reason } if reason.starts_with("application_receipt_order_unresolved:"))
                );
            }
        }
        supply.zuordnungen[1].process_id = Some(application.process_id);
        assert!(run(&application, &supply, NOW).is_accept());
        let prior = mako_markt::repository::ApplicationReceipt {
            process_id: uuid::Uuid::new_v4(),
            lf_mp_id: application.new_supplier_gln.clone(),
            received_at: NOW - time::Duration::seconds(1),
        };
        supply.unmeasured_applications.push(prior);
        assert_eq!(run(&application, &supply, NOW).antwortcode(), Some("A06"));
    }

    #[test]
    fn reject_same_lf_already_active() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(
            LieferStatus::Beliefert,
            Some("9900357000004".to_owned()),
            None,
        );
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("A06"));
    }

    /// The *same condition* on an erzeugende Marktlokation is `A45`. `A06` is
    /// not in that branch, and sending it would be an undefined code.
    #[test]
    fn the_erzeugende_branch_answers_a45_not_a06() {
        let anfrage = make_erz_anfrage(
            d(2026, Month::September, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::Marktpraemie,
            Veraeusserungsform::Marktpraemie,
        );
        let vs = make_versorgung(
            LieferStatus::Beliefert,
            Some("9900111111111".to_owned()),
            Some("9900222222222".to_owned()),
        );
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A45"), "got {result:?}");
    }

    #[test]
    fn a_new_tranche_with_an_independent_pending_registration_needs_review() {
        let anfrage = make_erz_anfrage(
            d(2026, Month::September, 1),
            Geschaeftsvorfall::Drei,
            Veraeusserungsform::Marktpraemie,
            Veraeusserungsform::Marktpraemie,
        );
        let mut vs = make_versorgung(
            LieferStatus::Beliefert,
            Some(anfrage.new_supplier_gln.clone()),
            Some(anfrage.new_supplier_gln.clone()),
        );
        vs.zuordnungen[1].process_id = Some(anfrage.process_id);
        assert!(run(&anfrage, &vs, NOW).is_accept());

        let mut other = vs.zuordnungen[1].clone();
        other.process_id = Some(uuid::Uuid::new_v4());
        vs.zuordnungen.push(other);
        assert!(matches!(run(&anfrage, &vs, NOW),
            NbEntscheidung::Escalate { reason } if reason.starts_with("tranche_competing_registration:")));
    }

    #[test]
    fn reject_unknown_lf_a05() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = evaluate(&anfrage, Some(&vs), Some(&make_grid()), false, NOW, &cfg());
        assert_eq!(result.antwortcode(), Some("A05"), "got {result:?}");
    }

    // ── Erzeugende Marktlokation — the six Vorlauffristen ────────────────────

    /// Without the Geschäftsvorfall and the Veräußerungsformen there is no way
    /// to pick between six published Fristen — escalate rather than guess.
    #[test]
    fn an_erzeugende_anmeldung_without_facts_escalates() {
        let mut anfrage = make_anfrage(55_077, d(2026, Month::September, 1));
        anfrage.marktlokationsart = Marktlokationsart::Erzeugend;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert!(run(&anfrage, &vs, NOW).is_escalate());
    }

    /// GV 1, Veräußerungsformwechsel sonstige DV → Marktprämie: Monatserster
    /// plus one month of lead. 2026-09-01 with receipt 2026-07-08 clears both.
    #[test]
    fn gv1_veraeusserungsformwechsel_accepts_a_monatserster_a_month_ahead() {
        let anfrage = make_erz_anfrage(
            d(2026, Month::September, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert!(result.is_accept(), "got {result:?}");
        assert_eq!(result.antwortcode(), Some("A58"));
    }

    #[test]
    fn gv1_veraeusserungsformwechsel_rejects_a_mid_month_start_a27() {
        let anfrage = make_erz_anfrage(
            d(2026, Month::September, 15),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A27"), "got {result:?}");
    }

    #[test]
    fn gv1_veraeusserungsformwechsel_rejects_a_short_lead_a28() {
        // Receipt 2026-07-08, Zuordnungsbeginn 2026-08-01 → latest ÜT 2026-07-01.
        let anfrage = make_erz_anfrage(
            d(2026, Month::August, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("A28"), "got {result:?}");
    }

    /// A plant leaving the Ausfallvergütung takes the verkürzte 5-WT Frist, so
    /// the same short lead that produces `A28` above is admissible here.
    #[test]
    fn gv1_ausfallverguetung_takes_the_five_werktage_frist() {
        let mut anfrage = make_erz_anfrage(
            d(2026, Month::August, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::Einspeiseverguetung,
            Veraeusserungsform::Marktpraemie,
        );
        anfrage.erzeugung.as_mut().unwrap().ausfallverguetung = true;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        assert!(run(&anfrage, &vs, NOW).is_accept());
    }

    #[test]
    fn gv1_ausfallverguetung_rejects_a_late_ut_a29() {
        // Zuordnungsbeginn Mon 2026-08-03; 5 WT before is Mon 2026-07-27.
        let mut anfrage = make_erz_anfrage(
            d(2026, Month::August, 1),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::Einspeiseverguetung,
            Veraeusserungsform::Marktpraemie,
        );
        anfrage.erzeugung.as_mut().unwrap().ausfallverguetung = true;
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        // Receipt 2026-07-30 is inside the 5-WT window before 2026-08-01.
        let late = datetime!(2026-07-30 10:00 UTC);
        let result = run(&anfrage, &vs, late);
        assert_eq!(result.antwortcode(), Some("A29"), "got {result:?}");
    }

    /// GV 2 has its own codes for the same two questions.
    #[test]
    fn gv2_uses_a31_and_a32() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mid = make_erz_anfrage(
            d(2026, Month::September, 15),
            Geschaeftsvorfall::Zwei,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        assert_eq!(run(&mid, &vs, NOW).antwortcode(), Some("A31"));

        let short = make_erz_anfrage(
            d(2026, Month::August, 1),
            Geschaeftsvorfall::Zwei,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        assert_eq!(run(&short, &vs, NOW).antwortcode(), Some("A32"));
    }

    /// GV 3 has no Monatserster refusal — a mid-month start is checked against
    /// the one-month Vorlauffrist and answered `A44` when it is too late.
    #[test]
    fn gv3_has_no_monatserster_refusal_and_answers_a44() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let ok = make_erz_anfrage(
            d(2026, Month::September, 15),
            Geschaeftsvorfall::Drei,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        assert!(run(&ok, &vs, NOW).is_accept(), "mid-month is fine in GV 3");

        let late = make_erz_anfrage(
            d(2026, Month::July, 20),
            Geschaeftsvorfall::Drei,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::Marktpraemie,
        );
        assert_eq!(run(&late, &vs, NOW).antwortcode(), Some("A44"));
    }

    /// A „Nicht-EEG-/-KWKG"-Marktlokation without a Veräußerungsformwechsel
    /// keeps the ordinary Werktag rule, and its refusal is `A34` in GV 1.
    #[test]
    fn a_nicht_eeg_malo_keeps_the_werktag_rule() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mut anfrage = make_erz_anfrage(
            d(2026, Month::July, 10),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::SonstigeDirektvermarktung,
            Veraeusserungsform::SonstigeDirektvermarktung,
        );
        anfrage.erzeugung.as_mut().unwrap().nicht_eeg_kwkg = true;
        assert!(run(&anfrage, &vs, NOW).is_accept(), "one full WT between");

        anfrage.process_date = d(2026, Month::July, 9);
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("A34"));
    }

    /// Without the bestehende Veräußerungsform, `E_0622` Prüfschritt 400 / 600
    /// cannot be answered — and the Monatserster check behind it would refuse an
    /// untermonatlichen Wechsel that GPKE Teil 2 Kap. 2.1.1 permits.
    #[test]
    fn an_unknown_bestehende_veraeusserungsform_escalates_in_gv1_and_gv2() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        for gv in [Geschaeftsvorfall::Eins, Geschaeftsvorfall::Zwei] {
            let mut anfrage = make_erz_anfrage(
                d(2026, Month::September, 15),
                gv,
                Veraeusserungsform::Marktpraemie,
                Veraeusserungsform::Marktpraemie,
            );
            anfrage
                .erzeugung
                .as_mut()
                .unwrap()
                .bestehende_veraeusserungsform = None;
            let result = run(&anfrage, &vs, NOW);
            assert!(result.is_escalate(), "{gv:?}: got {result:?}");
        }
    }

    /// Geschäftsvorfall 3 never asks the Veräußerungsformwechsel question, so it
    /// decides without the register.
    #[test]
    fn gv3_decides_without_the_bestehende_veraeusserungsform() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mut anfrage = make_erz_anfrage(
            d(2026, Month::September, 15),
            Geschaeftsvorfall::Drei,
            Veraeusserungsform::Marktpraemie,
            Veraeusserungsform::Marktpraemie,
        );
        anfrage
            .erzeugung
            .as_mut()
            .unwrap()
            .bestehende_veraeusserungsform = None;
        assert!(run(&anfrage, &vs, NOW).is_accept());
    }

    /// The contested case: no Veräußerungsformwechsel, EEG plant, untermonatlich.
    /// GPKE Teil 2's Fristentabelle permits it; `E_0622` Prüfschritt 410 would
    /// refuse it `A27`. mako escalates rather than auto-rejecting.
    #[test]
    fn an_untermonatlicher_wechsel_within_the_marktpraemie_escalates() {
        let anfrage = make_erz_anfrage(
            d(2026, Month::September, 15),
            Geschaeftsvorfall::Eins,
            Veraeusserungsform::Marktpraemie,
            Veraeusserungsform::Marktpraemie,
        );
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = run(&anfrage, &vs, NOW);
        assert!(result.is_escalate(), "got {result:?}");
    }

    // ── Gas — G_0011, a different alphabet ───────────────────────────────────

    #[test]
    fn gas_wechsel_needs_ten_werktage() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let anfrage = make_gas_anfrage(Some("E03"), d(2026, Month::July, 15));
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("E17"), "got {result:?}");

        let anfrage = make_gas_anfrage(Some("E03"), d(2026, Month::July, 24));
        assert!(run(&anfrage, &vs, NOW).is_accept());
    }

    #[test]
    fn gas_slp_einzug_may_be_backdated_six_weeks() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let anfrage = make_gas_anfrage(Some("E01"), d(2026, Month::June, 15));
        assert!(run(&anfrage, &vs, NOW).is_accept());

        let anfrage = make_gas_anfrage(Some("E01"), d(2026, Month::April, 1));
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("E17"));
    }

    #[test]
    fn gas_rlm_may_not_be_backdated() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let mut anfrage = make_gas_anfrage(Some("E01"), d(2026, Month::June, 15));
        anfrage.messtyp = Messtyp::Rlm;
        assert_eq!(run(&anfrage, &vs, NOW).antwortcode(), Some("E17"));
    }

    #[test]
    fn gas_backdated_without_transaktionsgrund_escalates() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let anfrage = make_gas_anfrage(None, d(2026, Month::June, 15));
        assert!(run(&anfrage, &vs, NOW).is_escalate());
    }

    /// Every Gas refusal must come from `G_0011`. The Strom codes are not
    /// defined there, so a 44003 carrying `A02` / `A05` / `A06` is a message
    /// the counterparty cannot interpret.
    #[test]
    fn gas_never_answers_with_a_strom_code() {
        let vs_still = make_versorgung(LieferStatus::Stillgelegt, None, None);
        let anfrage = make_gas_anfrage(Some("E03"), d(2026, Month::August, 1));
        let result = run(&anfrage, &vs_still, NOW);
        assert_eq!(result.antwortcode(), Some("A16"), "not A02");

        let vs_conflict = make_versorgung(
            LieferStatus::Beliefert,
            Some("9900111111111".to_owned()),
            Some("9900222222222".to_owned()),
        );
        let result = run(&anfrage, &vs_conflict, NOW);
        assert_eq!(result.antwortcode(), Some("ZC5"), "not A06");

        let mut grid = make_grid();
        grid.bilanzierungsgebiet = Some("11YB-OTHER-----2".to_owned());
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = evaluate(&anfrage, Some(&vs), Some(&grid), true, NOW, &cfg());
        assert_eq!(result.antwortcode(), Some("E13"), "not A05");
    }

    #[test]
    fn the_gas_bestaetigung_states_e15() {
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let anfrage = make_gas_anfrage(Some("E03"), d(2026, Month::August, 1));
        let result = run(&anfrage, &vs, NOW);
        assert_eq!(result.antwortcode(), Some("E15"));
        // The Gas Codelisten are not named in STS DE 1131.
        assert_eq!(result.ebd(), None);
    }

    // ── Escalation on a missing grid record ──────────────────────────────────

    #[test]
    fn missing_grid_record_escalates() {
        let anfrage = make_anfrage(55001, d(2026, Month::July, 10));
        let vs = make_versorgung(LieferStatus::Grundversorgung, None, None);
        let result = evaluate(&anfrage, Some(&vs), None, true, NOW, &cfg());
        assert!(result.is_escalate());
    }

    // ── Date helpers ─────────────────────────────────────────────────────────

    #[test]
    fn werktag_between_examples_from_gpke() {
        // Wed → Fri: Thu lies between.
        assert!(has_werktag_strictly_between(
            d(2026, Month::July, 8),
            d(2026, Month::July, 10),
            CAL
        ));
        // Wed → Thu: nothing between.
        assert!(!has_werktag_strictly_between(
            d(2026, Month::July, 8),
            d(2026, Month::July, 9),
            CAL
        ));
        // Fri → Mon: only the weekend between.
        assert!(!has_werktag_strictly_between(
            d(2026, Month::July, 10),
            d(2026, Month::July, 13),
            CAL
        ));
    }

    #[test]
    fn a_gas_move_on_receipt_day_depends_on_metering() {
        let receipt = d(2026, Month::July, 4);
        let config = NetzCheckConfig::default();
        for (meter, expected) in [
            (Messtyp::Rlm, Some(false)),
            (Messtyp::Imsys, Some(false)),
            (Messtyp::Slp, Some(true)),
            (Messtyp::Unbekannt, None),
        ] {
            assert_eq!(
                gas_datum_ohne_wechsel(receipt, receipt, meter, config),
                expected
            );
            assert_eq!(
                gas_datum_ohne_wechsel(receipt.next_day().unwrap(), receipt, meter, config),
                Some(true)
            );
        }
    }

    #[test]
    fn a_gas_wechsel_requires_ten_complete_werktage_before_delivery() {
        let receipt = d(2016, Month::July, 4);
        let mut request = make_gas_anfrage(Some("E03"), d(2016, Month::July, 18));
        let config = NetzCheckConfig::default();
        assert_eq!(
            gas_date_rule(&request, receipt, config)
                .unwrap()
                .antwortcode(),
            Some("E17")
        );
        request.process_date = d(2016, Month::July, 19);
        assert!(gas_date_rule(&request, receipt, config).is_none());
        request.process_date = time::Date::MAX;
        assert!(
            gas_date_rule(&request, time::Date::MAX, config)
                .unwrap()
                .is_escalate()
        );
    }
}
