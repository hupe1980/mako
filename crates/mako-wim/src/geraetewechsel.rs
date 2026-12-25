//! WiM Messstellenbetrieb — MSB change workflow (PIDs 55039, 55042, 55051, 55168).
//!
//! Covers the four MSB-Wechsel use cases of BK6-24-174 WiM Strom Teil 1: the
//! Kündigung between outgoing and incoming Messstellenbetreiber (Kap. 2.2), the
//! Anmeldung of the incoming MSB at the Netzbetreiber (Kap. 2.3), the Abmeldung
//! (Kap. 2.4), and the Verpflichtungsanfrage the NB puts to the grundzuständiger
//! MSB when a Zuordnungslücke looms (Kap. 2.5).
//!
//! # Two clocks, never one
//!
//! An inbound order starts two independent timers, and treating them as one is
//! the classic error here:
//!
//! | Clock | Window | Basis |
//! |---|---|---|
//! | **APERAK** — technical acknowledgement | 45 minutes (Strom UTILMD) | APERAK AHB Kap. 2.4.1 |
//! | **Antwort** — business Bestätigung/Ablehnung | **1 / 3 / 5 / 7 WT, per PID** | WiM Teil 1 Kap. 2.2.2 / 2.3.2 / 2.4.2 / 2.5.2 |
//!
//! The business window is never flat: see [`antwort_frist_werktage`]. Sizing all
//! four at 5 WT escalates the Abmeldung (7 WT) two days early against a
//! counterparty still inside its window, and lets a missed Verpflichtungsanfrage
//! (1 WT) run four days undetected.
//!
//! # Regulatory basis
//!
//! - **MsbG** — Messstellenbetriebsgesetz (Smart-Meter-Rollout)
//! - **BNetzA BK6-24-174**, Anlage 2a — WiM Strom Teil 1 (Lesefassung)
//! - **UTILMD S2.x** — EDI@Energy message format for metering processes
//! - **APERAK 2.x** — application error acknowledgement

use std::collections::HashMap;

use crate::commissioning::{
    self, CommissioningCommand, CommissioningEvent, CommissioningState, WimCommissioningWorkflow,
};

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::payload::{AperakPayload, IftstaPayload, UtilmdPayload};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Sparte},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use mako_fristen::{HolidayCalendar, deadline_at_werktage};
use time::OffsetDateTime;

/// Stable workflow name used as the `WorkflowId.name` and in the `ProcessRegistry`.
pub const WORKFLOW_NAME: &str = "wim-device-change";

/// Deadline label for **our** obligation to answer an inbound MSB-Wechsel order.
///
/// Despite the process name, this is *not* the APERAK window. Two different
/// clocks run on an inbound order and conflating them is the mistake this
/// naming exists to prevent:
///
/// | Clock | Window | Label |
/// |---|---|---|
/// | Technical acknowledgement (APERAK) | **45 minutes**, Strom UTILMD (APERAK AHB Kap. 2.4.1) | `mako_fristen::APERAK_STROM_WINDOW_LABEL` |
/// | Business answer (Bestätigung/Ablehnung) | **1 / 3 / 5 / 7 WT**, per PID | this label |
///
/// Size it with [`antwort_frist_werktage`] — never a flat window:
///
/// ```rust,ignore
/// let wt = antwort_frist_werktage(pid).expect("a WiM MSB-Wechsel request PID");
/// let due = mako_fristen::deadline_at_werktage(
///     received_at, wt, HolidayCalendar::BdewMaKo,
/// );
/// let deadline = Deadline::new(process.stream_id().clone(), ..., ANTWORT_FRIST_WINDOW_LABEL, due);
/// ```
pub const ANTWORT_FRIST_WINDOW_LABEL: &str = "wim-device-change-antwort-frist";

/// Prüfidentifikatoren that carry a WiM MSB-Wechsel UTILMD, **in both Sparten**.
///
/// Directions are per *Anwendungsübersicht der Prüfidentifikatoren* 4.0, the
/// BK6-24-174 WiM Strom Teil 1 Lesefassung and the BDEW *AWH Wechselprozesse im
/// Messwesen Gas 2.0* (gültig ab 01.10.2026). Note that they are **not**
/// uniformly „MSB → NB" — the Kündigung never reaches the NB at all, and the
/// Verpflichtungsanfrage addresses the gMSB:
///
/// | Strom | Gas   | Process                              | Von  | An   |
/// |-------|-------|--------------------------------------|------|------|
/// | 55039 | 44039 | Kündigung MSB                        | MSBN | MSBA |
/// | 55042 | 44042 | Anmeldung MSB (Beginn Messstellenbetrieb) | MSBN | NB |
/// | 55051 | 44051 | Ende MSB (Abmeldung)                 | MSBA | NB   |
/// | 55168 | 44168 | Verpflichtungsanfrage / Aufforderung | NB   | gMSB |
///
/// **One process family, two Sparten.** AWH WiM Gas 2.0 restates WiM Strom
/// Teil 1 use-case for use-case, Frist for Frist and Prüfschritt for
/// Prüfschritt; only the UTILMD PID namespace, the Antwort-Codeliste
/// (`G_00xx` against `S_00xx`), the APERAK regime and the Zuordnungszeitpunkt
/// (06:00 Uhr Gastag against 00:00) differ. They are therefore one workflow
/// parameterised by [`Sparte`], not two.
///
/// The Kündigung is on the **contract layer** between the two MSB and is
/// explicitly *non-constitutive*: WiM Strom Teil 1 Kap. 2.1.3 and AWH WiM Gas
/// 2.0 Kap. 3.1.2 c both state that a switch is effected solely by the
/// successful Anmeldung MSBN → NB. Never gate 55042/44042 on a 55040/44040
/// Bestätigung — they are independent channels.
///
/// Used both to validate inbound UTILMD and to constrain the outbound
/// [`DeviceChangeCommand::InitiateDeviceChange`] order.
pub const DEVICE_CHANGE_PIDS: &[u32] = &[
    55_039, 55_042, 55_051, 55_168, // WiM Strom Teil 1
    44_039, 44_042, 44_051, 44_168, // AWH WiM Gas 2.0
];

/// The Sparte a WiM MSB-Wechsel Prüfidentifikator belongs to.
///
/// The UTILMD legs split by namespace — 55xxx Strom, 44xxx Gas — and that is
/// the only place the Sparte is legible from the PID alone. Every other leg of
/// the same Use-Cases (ORDERS 17001/17002/17009, ORDRSP 19001–19004/19015/19016,
/// REQOTE 35001, QUOTES 15001, IFTSTA 21007–21013/21036, INSRPT 23001–23008)
/// runs on a Sparte-neutral AHB and the same PID in both, so there the Sparte
/// comes from the interchange recipient's MP-ID and travels in the command —
/// see [`crate::geraeteubernahme::GeraeteubernahmeData::sparte`].
///
/// Returns `None` for a PID outside the family — including the answer PIDs,
/// which [`antwort_pid_meaning`] resolves to their request first.
#[must_use]
pub fn wim_sparte(pid: u32) -> Option<Sparte> {
    match pid {
        55_039 | 55_042 | 55_051 | 55_168 => Some(Sparte::Strom),
        44_039 | 44_042 | 44_051 | 44_168 => Some(Sparte::Gas),
        _ => None,
    }
}

/// The Transaktionsgründe an inbound WiM MSB-Wechsel message may state, per
/// Prüfidentifikator.
///
/// `SG4 STS+7` DE 9013 is **Muss on every one of the twelve PIDs** — the
/// Anfrage *and* both answers, in both Sparten (UTILMD AHB Strom 2.2 Kap. 10,
/// Gas 1.2 Kap. 6). The answer echoes the Grund the request stated; a WiM
/// answer that omits the segment is rejected before any Antwortcode is read.
///
/// | Anwendungsfall | Strom | Gas |
/// |---|---|---|
/// | Kündigung | `E03` `ZR9` | `E03` `ZR9` |
/// | Anmeldung | `E01` `E02` `E03` `ZJ4` | `E01` `E02` `E03` |
/// | Ende MSB | `E01` `E03` `Z33` `ZG9` `ZH1` `ZH2` | `E01` `E03` `Z33` `ZG9` `ZH1` `ZH2` |
/// | Verpflichtungsanfrage | `E01` `E02` `E03` | `E01` `E02` `E03` |
///
/// `ZJ4` „Übernahme aufgrund nicht erfolgtem iMS-Einbau" is Strom-only. The
/// last three are an [Aufhebung einer zukünftigen Zuordnung](ist_aufhebung).
///
/// **A WiM Anfrage carries no Ergänzung.** Of the family only the Strom
/// Bestätigung Ende MSB 55052 has a third `STS+7` element, and there it is
/// `ZZB` / `ZZC` „Stilllegung incl. / excl. Stilllegung MaLo" (UTILMD AHB
/// Strom 2.2 Kap. 10.4, S. 801); GPKE's `ZW4` („verbrauchende Marktlokation")
/// has no element here.
#[must_use]
pub fn transaktionsgruende(pid: u32) -> &'static [&'static str] {
    // Resolve an answer PID to the request whose Grund it echoes.
    let request = if wim_sparte(pid).is_some() {
        pid
    } else {
        match antwort_pid_meaning(pid) {
            Some((r, _)) => r,
            None => return &[],
        }
    };
    match request {
        55_039 => &["E03", "ZR9"],
        44_039 => &["E03", "ZR9"],
        55_042 => &["E01", "E02", "E03", "ZJ4"],
        44_042 => &["E01", "E02", "E03"],
        55_051 | 44_051 => &["E01", "E03", "Z33", "ZG9", "ZH1", "ZH2"],
        55_168 | 44_168 => &["E01", "E02", "E03"],
        _ => &[],
    }
}

/// Whether an Ende MSB states the Aufhebung einer zukünftigen Zuordnung: wegen
/// Auszug des Kunden (`ZG9`), Stilllegung (`ZH1`) or aufgehobenem
/// Vertragsverhältnis (`ZH2`).
///
/// It names the Zuordnungsbeginn the NB confirmed (`DTM+92`) and no Ende
/// (`DTM+93`): UTILMD AHB Strom 2.2 Kap. 10.4, S. 800, and Gas 1.2 Kap. 6.4,
/// S. 276, `[7]` / `[11]` / `[577]`.
#[must_use]
pub fn ist_aufhebung(transaktionsgrund: &str) -> bool {
    matches!(transaktionsgrund, "ZG9" | "ZH1" | "ZH2")
}

/// The Transaktionsgrund a WiM message defaults to when the caller states none.
///
/// `E03` „Wechsel" is published by all four Anwendungsfälle in both Sparten and
/// is the case every one of them describes — a Kündigung, an Anmeldung, an
/// Abmeldung and a Verpflichtungsanfrage all arise from a Wechsel des
/// Messstellenbetreibers unless the caller says otherwise. It is the only code
/// that can be defaulted without asserting a Sachverhalt (`E02` Neuanlage,
/// `Z33` Auszug, `ZR9` Vertrag mit Anschlussnehmer) the process did not report.
pub const TRANSAKTIONSGRUND_WECHSEL: &str = "E03";

/// UTILMD 44183 — „Ende MSB von NB", the Gas NB informing the MSB that the
/// Messlokation is being stilllegt (AWH WiM Gas 2.0 Kap. 3.7).
///
/// An **information without an answer**: UTILMD AHB Gas 1.2 Kap. 6.4 gives it a
/// `STS+7` with the single Transaktionsgrund `Z33` („Auszug wegen
/// Stilllegung"), `DTM+93`, a Meldepunkt and a Prüfidentifikator — and no
/// `STS+E01`, no `RFF+TN` and no answer Prüfidentifikator. Handled by
/// [`DeviceChangeCommand::ReceiveInformation`], which records it and leaves the
/// state alone.
///
/// It has no Strom twin: the equivalent notice there is an IFTSTA.
pub const ENDE_MSB_VOM_NB_PID: u32 = 44_183;

/// The hour of day at which a WiM Zuordnung takes effect.
///
/// Strom assigns at **00:00 Uhr** (WiM Strom Teil 1 Kap. 2.1.1), Gas at
/// **06:00 Uhr** — the Gastag boundary (AWH WiM Gas 2.0 Kap. 3.1.1: „… mit dem
/// Zeitpunkt 06:00 Uhr zu. Die Zuordnung des MSBA endet entsprechend zu diesem
/// Zeitpunkt"). Assigning a Gas Messlokation from midnight hands the MSBN six
/// hours of a Gastag that still belongs to the MSBA, and every value in that
/// window is then attributed to the wrong party.
#[must_use]
pub const fn zuordnungs_stunde(sparte: Sparte) -> u8 {
    match sparte {
        Sparte::Strom => 0,
        Sparte::Gas => 6,
    }
}

/// Antwortfrist in Werktagen for the counterparty's business response.
///
/// **These differ per process** — a single flat window would fire early for the
/// Kündigung and late for the Abmeldung. From BK6-24-174 WiM Teil 1
/// ("Unverzüglich, jedoch spätester ÜT ist der *n*. WT nach dem ÜT von Nr. 1"):
///
/// | Request | Antwort | Frist | Fundstelle |
/// |---------|---------|-------|------------|
/// | 55039   | 55040/55041 | **3 WT** | Kap. 2.2.2 Nr. 2 |
/// | 55042   | 55043/55044 | **5 WT** | Kap. 2.3.2 Nr. 2 |
/// | 55051   | 55052/55053 | **7 WT** | Kap. 2.4.2 Nr. 2 |
/// | 55168   | 55169/55170 | **1 WT** | Kap. 2.4.2 Nr. 4 |
///
/// A view on [`mako_fristen::antwort::WIM`], which is the same table
/// `makod` registers the deadline from, `processd` sizes its operator queue by
/// and raises the breach alert against.
///
/// Distinct from the APERAK window, which is **45 minutes** for UTILMD in Strom
/// (APERAK AHB Kap. 2.4.1) — see [`ANTWORT_FRIST_WINDOW_LABEL`].
///
/// Returns `None` when `request_pid` is not a WiM MSB-Wechsel request.
#[must_use]
pub fn antwort_frist_werktage(request_pid: u32) -> Option<u32> {
    use mako_fristen::antwort::FristShape;
    if !DEVICE_CHANGE_PIDS.contains(&request_pid) {
        return None;
    }
    match mako_fristen::antwort::antwort_obligation(request_pid)?.frist {
        FristShape::EndOfWerktag(n) => Some(n),
        _ => None,
    }
}

/// Deadline label for the counterparty's response window on an **outbound**
/// MSB-Wechsel order (WiM BK6-24-174).
///
/// Sized per PID via [`antwort_frist_werktage`] — 3 / 5 / 7 / 1 WT, never flat.
///
/// Registered by the caller alongside [`DeviceChangeCommand::InitiateDeviceChange`].
/// Distinct from [`ANTWORT_FRIST_WINDOW_LABEL`], which tracks *our* obligation to
/// acknowledge an inbound message; this one tracks *their* obligation to answer ours.
pub const AUFTRAG_ANTWORT_WINDOW_LABEL: &str = "wim-device-change-auftrag-antwort";

/// Response Prüfidentifikatoren for the WiM MSB-Wechsel, as
/// `(antwort_pid, request_pid, is_confirmed)`.
///
/// | Request | Bestätigung | Ablehnung |
/// |---------|-------------|-----------|
/// | 55039   | 55040       | 55041     |
/// | 55042   | 55043       | 55044     |
/// | 55051   | 55052       | 55053     |
/// | 55168   | 55169       | 55170     |
///
/// These close an order opened with [`DeviceChangeCommand::InitiateDeviceChange`].
///
/// The UTILMD AHB defines every one of these as a full Anwendungsfall — Strom
/// 2.2 Kap. 10.1–10.4, Gas 1.2 Kap. 6.1–6.5 — each as one table with a column
/// per Prüfidentifikator. Every answer carries `SG4 STS+E01` (Status der
/// Antwort) with the Prüfschritt code in DE 9013.
///
/// **DE 1131 names a Codeliste, not the Entscheidungsbaum.** The AHB column
/// reads „Codeliste Strom Nr. `S_0090`", not „EBD Nr. `E_0200`", and the
/// **cluster** picks which of the pair: `S_0090` on the Bestätigung, `S_0054`
/// on the Ablehnung. Ask [`mako_pruefung::codes::AntwortCode::wire_codeliste`]
/// for the wire value — `wim_ebd` returns the tree a code is *resolved* against,
/// which is a different thing and never goes on the wire for this family.
///
/// | Request | Bestätigung DE 1131 | Ablehnung DE 1131 |
/// |---|---|---|
/// | 55039 / 44039 | `S_0090` / `G_0052` | `S_0054` / `G_0051` |
/// | 55042 / 44042 | `S_0055` / `G_0054` | `S_0056` / `G_0053` |
/// | 55051 / 44051 | `S_0059` / `G_0058` | `S_0060` / `G_0057` |
/// | 55168 / 44168 | `S_0063` / `G_0070` | `S_0064` / `G_0071` |
pub const DEVICE_CHANGE_ANTWORT_PIDS: &[(u32, u32, bool)] = &[
    // WiM Strom Teil 1 — UTILMD AHB Strom 2.2 Kap. 10.1–10.4.
    (55_040, 55_039, true),
    (55_041, 55_039, false),
    (55_043, 55_042, true),
    (55_044, 55_042, false),
    (55_052, 55_051, true),
    (55_053, 55_051, false),
    (55_169, 55_168, true),
    (55_170, 55_168, false),
    // AWH WiM Gas 2.0 — UTILMD AHB Gas 1.2 Kap. 6.1–6.5.
    (44_040, 44_039, true),
    (44_041, 44_039, false),
    (44_043, 44_042, true),
    (44_044, 44_042, false),
    (44_052, 44_051, true),
    (44_053, 44_051, false),
    (44_169, 44_168, true),
    // PID-Übersicht 4.0 Lesefassung Stand 12.08.2026, Tabelle 1 Lfd. Nr. 39260
    // (S. 76, Änd-ID 27363): „Ablehnung Verpflichtungsanfrage", gMSB → NB.
    (44_170, 44_168, false),
];

/// Resolve a response PID to `(request_pid, is_confirmed)`.
///
/// Returns `None` when `pid` is not a WiM MSB-Wechsel response.
#[must_use]
pub fn antwort_pid_meaning(pid: u32) -> Option<(u32, bool)> {
    DEVICE_CHANGE_ANTWORT_PIDS
        .iter()
        .find(|(antwort, _, _)| *antwort == pid)
        .map(|(_, request, confirmed)| (*request, *confirmed))
}

/// The Entscheidungsbaum that decides the answer to an MSB-Wechsel request.
///
/// The alphabets are disjoint and none of them is a GPKE one: a rejection is
/// `ZC9` / `Z29` / `Z34` / `E11` / `E17` / `Z09` here, never `A02` or `A05`.
/// Resolve a code with [`mako_pruefung::codes::lookup`] against the tree this
/// returns — a code alone identifies no meaning.
#[must_use]
pub fn wim_ebd(request_pid: u32) -> Option<&'static str> {
    use mako_pruefung::codes as c;
    match request_pid {
        // WiM Strom (EBD 4.3 Kap. 8) — codes ride the `S_00xx` Codelisten.
        55_039 => Some(c::EBD_KUENDIGUNG_MSB),
        55_042 => Some(c::EBD_ANMELDUNG_MSB),
        55_051 => Some(c::EBD_ABMELDUNG_MSB),
        55_168 => Some(c::EBD_VERPFLICHTUNGSANFRAGE),
        // WiM Gas (EBD 4.3 Kap. 14) — codes ride the `G_00xx` Codelisten and
        // share nothing with the Strom trees beyond the spelling of `E15`.
        44_039 => Some(c::EBD_KUENDIGUNG_MSB_GAS),
        44_042 => Some(c::EBD_ANMELDUNG_MSB_GAS),
        44_051 => Some(c::EBD_ABMELDUNG_MSB_GAS),
        44_168 => Some(c::EBD_VERPFLICHTUNGSANFRAGE_GAS),
        _ => None,
    }
}

/// The outbound answer PID for an inbound MSB-Wechsel request.
///
/// The inverse of [`antwort_pid_meaning`]: this one is used when *we* answer,
/// that one when the counterparty does.
///
/// Returns `None` when `request_pid` is not a WiM MSB-Wechsel request.
#[must_use]
pub fn antwort_pid_for(request_pid: u32, bestaetigt: bool) -> Option<u32> {
    DEVICE_CHANGE_ANTWORT_PIDS
        .iter()
        .find(|(_, request, confirmed)| *request == request_pid && *confirmed == bestaetigt)
        .map(|(antwort, _, _)| *antwort)
}

/// The IFTSTA Prüfidentifikatoren this workflow correlates — the MSB-Wechsel
/// status messages of WiM Strom Teil 1 and AWH WiM Gas 2.0.
///
/// Directions are the *Anwendungsübersicht der Prüfidentifikatoren* 4.0's, read
/// off the Absender/Empfänger columns. They are worth stating precisely,
/// because the numeric order of the Gesamtvorgang leg is the reverse of the
/// reading order and the same PID serves several Prozessschritte:
///
/// | PID | Prozessschritt | Von → An |
/// |---|---|---|
/// | 21007 | Beginn MSB 3/4 — Information über die vorläufige Bestätigung | NB → MSBA, NB → LF |
/// | 21009 | Beginn MSB 7 — Mitteilung über den Gesamtvorgang, **gescheitert** | **MSBN → NB** |
/// | 21010 | Beginn MSB 7 — Mitteilung über den Gesamtvorgang, **erfolgreich** | **MSBN → NB** |
/// | 21010 | Verpflichtung gMSB 3 — Bestätigung der Übernahme | gMSB → NB |
/// | 21010 | Gerätewechsel 3 — Zeitpunkt der Übernahme des Messstellenbetriebs | MSBN → MSBA |
/// | 21011 | Beginn MSB 8 — Antwort auf die Mitteilung (`E_0232`) | **NB → MSBN** |
/// | 21011 | Beginn MSB 14/15 — Information über das Scheitern (`E_0232`) | NB → MSBA, NB → LF |
/// | 21012 | Beginn MSB 8 — Antwort auf die Mitteilung, erfolgreich | **NB → MSBN** |
/// | 21013 | Beginn MSB 16/17/18 — Mitteilung über das Scheitern | NB → MSBN / MSBA / LF |
/// | 21015 | Informationsmeldung (**Gas only, FV2025-10-01 only**) | NB → MSBA |
/// | 21018 | Verpflichtung gMSB 4 — Information über die Verpflichtung | NB → MSBA |
/// | 21036 | Gerätewechsel 6 — Zeitpunkt des Geräteausbaus | MSBN → MSBA |
///
/// **21015 is routed only because `fv20251001` still publishes it.** IFTSTA AHB
/// 2.1 Änd-ID 27061 removes the Anwendungsfall („wird gemäß AWH WiM Gas 2.0
/// nicht mehr benötigt"), so it is in neither Anwendungsübersicht 4.0 nor the
/// `fv20261001` profile. EDIFACT has no Übergangsfrist (Allgemeine
/// Festlegungen Kap. 2.5) — an interchange is entirely on one format version — so a
/// counterparty on FV2025-10-01 may still send one, and dropping it would
/// dead-letter a conformant message. It goes when `fv20251001` does.
///
/// **21018 is Strom-only from AHB 2.1** (Änd-ID 27062), for the same reason.
/// The Einbau eines iMS is a Strom process on 21029 → 21030/21031 under
/// `E_0233` — [`crate::ersteinbau`], not this workflow.
///
/// **21029–21032 are not MSB-Wechsel and are not here.** 21029/21030/21031
/// belong to the Ersteinbau eines iMS in eine bestehende Messlokation
/// (Kap. 3.5), where 21030/21031 are a real answer under `E_0233` rather than a
/// status line — [`crate::ersteinbau`] owns them. 21032 „Antwort auf das
/// Angebot" is the LF's answer in the Rechnungsabwicklung über den LF
/// (`E_0205`/`E_0208`) and belongs to [`crate::rechnungsabwicklung`].
///
/// **21025/21027 are the Durchführungsmeldung**, not a Wechsel status: the MSB
/// reports that a Messlokationsänderung failed, to the LF (21025) resp. the NB
/// (21027) under `E_0286`. [`crate::technik_aenderung`] owns them.
pub const IFTSTA_PIDS: &[u32] = &[
    21_007, 21_009, 21_010, 21_011, 21_012, 21_013, 21_015, 21_018, 21_036,
];

/// The five IFTSTA PIDs of the **Mitteilung über Gesamtvorgang** — the leg that
/// makes a Zuordnung constitutive (WiM Teil 1 Kap. 2.3.2 Nr. 7/8, 14–18).
///
/// The Anmeldebestätigung 55043 is *vorläufig*. Kap. 2.1.1: the NB assigns the
/// MSBN „zu dem Tag des vom MSBN mitgeteilten Termins des erfolgreichen
/// Abschlusses des Gesamtvorgangs … mit dem Zeitpunkt 00:00 Uhr", and the
/// MSBA's Zuordnung ends at the same instant. Until that report arrives the
/// MSBA stays assigned, and if the Gesamtvorgang fails it stays assigned for
/// good.
///
/// | PID | Meaning | Von → An |
/// |---|---|---|
/// | 21009 | Statusmeldung (**gescheitert**) | MSBN → NB |
/// | 21010 | Statusmeldung (**erfolgreich**) | MSBN → NB |
/// | 21011 | Statusmeldung (MSB-Scheitermeldung) | NB → MSBN / MSBA / LF |
/// | 21012 | Statusmeldung (**erfolgreich**) | NB → MSBN |
/// | 21013 | Statusmeldung (gescheitert) | NB → MSBN / MSBA / LF |
///
/// Source: IFTSTA AHB 2.1 Kap. 6.2. Note that 21009 is the *failure* report and
/// 21010 the success — the numeric order is the reverse of the reading order.
pub const GESAMTVORGANG_PIDS: &[u32] = &[21_009, 21_010, 21_011, 21_012, 21_013];

/// IFTSTA 21010 — „Statusmeldung (erfolgreich) vom MSBN an NB".
///
/// Carries the Zuordnungsbeginn in `SG15 DTM+2380` under Bedingung `[521]`
/// („Zeitpunkt, ab dem der MSBN tatsächlich den Messstellenbetrieb übernimmt").
pub const GESAMTVORGANG_ERFOLG_PID: u32 = 21_010;

/// IFTSTA 21009 — „Statusmeldung (gescheitert) vom MSBN an NB".
pub const GESAMTVORGANG_SCHEITERN_PID: u32 = 21_009;

/// IFTSTA 21012 — the NB's positive answer; the Zuordnung has been made.
pub const ZUORDNUNG_ERFOLG_PID: u32 = 21_012;

/// IFTSTA 21011 — the NB's answer recording an MSB-Scheitermeldung.
pub const ZUORDNUNG_SCHEITERN_PID: u32 = 21_011;

/// IFTSTA 21013 — the NB reporting that no Gesamtvorgang report arrived at all
/// (Kap. 2.3.2 Nr. 16, spätester ÜT der 11. WT nach dem bestätigten
/// Zuordnungsbeginn).
pub const GESAMTVORGANG_AUSGEBLIEBEN_PID: u32 = 21_013;

/// Our obligation as MSBN to report the Gesamtvorgang — 10 Werktage after the
/// Zuordnungsbeginn the NB confirmed (Kap. 2.3.2 Nr. 7).
pub const GESAMTVORGANG_MELDUNG_WINDOW_LABEL: &str = "wim-gesamtvorgang-meldung";

/// The MSBN's report window as the NB watches it — closing with the 10. WT
/// after the confirmed Zuordnungsbeginn (Kap. 2.3.2 Nr. 7). Its lapse is the
/// NB's cue for the 21013 „Mitteilung über das Scheitern des Gesamtvorgangs",
/// due by the 11. WT (Nr. 16): „Es liegt nach maximaler Frist des
/// Gesamtvorgangs zu Geräteübernahme/Gerätewechsel keine Meldung des MSBN beim
/// NB vor." Closing it with the 11. WT would leave the 21013 no day to ride.
pub const GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL: &str = "wim-gesamtvorgang-ausbleiben";

/// Our obligation as NB to answer a Gesamtvorgang report — 1 Werktag
/// (Kap. 2.3.2 Nr. 8).
pub const ZUORDNUNG_ANTWORT_WINDOW_LABEL: &str = "wim-gesamtvorgang-antwort";

/// Werktage the MSBN has to report the Gesamtvorgang (Kap. 2.3.2 Nr. 7) —
/// the `wim.mitteilung-gesamtvorgang` row of [`mako_fristen::vorlauf`].
pub const GESAMTVORGANG_MELDUNG_WT: u32 = mako_fristen::vorlauf::MITTEILUNG_GESAMTVORGANG_WT;

/// A Gesamtvorgang IFTSTA as its answer names it: `BGM` DE 1004 in `RFF+ACW`
/// and `SG14 CNI` DE 1490 in `RFF+ADY` (IFTSTA MIG 2.1 Nr 00021 / 00022, Muss
/// on 21011 / 21012 by IFTSTA AHB 2.1 Kap. 6.2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IftstaReferenz {
    /// `BGM` DE 1004 of the report.
    pub dokumentennummer: String,
    /// `SG14 CNI` DE 1490 of the Vorgang in it.
    pub vorgangsnummer: String,
}

/// The expected removal reading and its last permissible Berlin receipt day.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RemovalReadingDeadline {
    /// MSCONS Prüfidentifikator for the addressed sector.
    pub pid: u32,
    /// Cutoff for receipt of the reading.
    pub due_on: time::Date,
}

/// Dated evidence for an IFTSTA 21036 received by the MSBA.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RemovalNotice {
    /// SG15 DTM+293.
    #[serde(with = "time::serde::rfc3339")]
    pub removed_at: OffsetDateTime,
    /// Original interchange receipt.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    /// Last permissible Berlin receipt day.
    pub due_on: time::Date,
    /// Whether the original Berlin receipt day exceeds the cutoff.
    pub overdue: bool,
    /// Reading cutoff when the receiving party identifies a sector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<RemovalReadingDeadline>,
}

impl RemovalNotice {
    /// Resolve the notice deadline using the removal instant and original receipt.
    #[must_use]
    pub fn from_receipt(
        removed_at: OffsetDateTime,
        received_at: OffsetDateTime,
        sector: Option<Sparte>,
    ) -> Option<Self> {
        let rule = mako_fristen::vorlauf::vorlauf("wim.meter-removal-notice")?;
        let removal_day = mako_fristen::checked_in_berlin(removed_at)?.date();
        let cutoff = |row: &mako_fristen::vorlauf::VorlaufObligation| {
            row.shape
                .latest_report_date(removal_day, HolidayCalendar::BdewMaKo)
        };
        let due_on = cutoff(rule)?;
        let reading = match sector {
            Some(sector) => {
                let (rule, pid) = match sector {
                    Sparte::Strom => {
                        let row =
                            mako_fristen::vorlauf::vorlauf("wim.meter-removal-reading-strom")?;
                        (row, row.pid?)
                    }
                    Sparte::Gas => {
                        let row = mako_fristen::vorlauf::vorlauf("wim.meter-removal-reading-gas")?;
                        (row, row.pid_gas?)
                    }
                };
                Some(RemovalReadingDeadline {
                    pid,
                    due_on: cutoff(rule)?,
                })
            }
            None => None,
        };
        Some(Self {
            reading,
            removed_at,
            received_at,
            due_on,
            overdue: mako_fristen::checked_in_berlin(received_at)?.date() > due_on,
        })
    }
}

/// SG14 business identity and the SG15 reference on an independently received status copy.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StatusNotice {
    /// The reported removal and its receipt deadline on PID 21036.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal: Option<RemovalNotice>,
    /// SG14 Messlokation.
    pub location: MeLo,
    /// This BGM and CNI.
    pub document: IftstaReferenz,
    /// Referenced document on a 21011 copy.
    pub original_document: Option<String>,
    /// Step-one TN on an LF's 21007, or ADY on a 21011.
    pub original_transaction: Option<String>,
}

/// The parties the NB informs of a gescheiterter Gesamtvorgang beside the
/// MSBN: „Information über Scheitern der Zuordnung" to the MSBA (Kap. 2.3.2
/// Nr. 17) and to the LF (Nr. 18), parallel to the 21013 of Nr. 16.
///
/// `None` names a party that could not be resolved when the Anmeldung was
/// confirmed; the lapse escalates it rather than skipping it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Informationsempfaenger {
    /// The MSBA — the MSB assigned to the Messlokation before the change.
    pub msba: Option<MarktpartnerCode>,
    /// The LF of the Messlokation's Marktlokation.
    pub lf: Option<MarktpartnerCode>,
}

/// What a Gesamtvorgang IFTSTA transmitted on the ÜT of `received_at` breaches,
/// measured by the catalogued `row` after the Zuordnungsbeginn the NB
/// confirmed. A missing anchor leaves an explicit finding.
///
/// IFTSTA 21009/21010 and 21013 are answered by no Entscheidungsbaum that
/// publishes `E17` (`E_0232` carries `Z66` alone), so a late one is not
/// refused: the finding rides the event, for the party that decides next.
fn gesamtvorgang_fristverletzung(
    row: Option<&'static mako_fristen::vorlauf::VorlaufObligation>,
    received_at: OffsetDateTime,
    bestaetigter_zuordnungsbeginn: Option<&str>,
) -> Option<String> {
    let Some(row) = row else {
        return Some("Meldefrist im Fristenkatalog nicht verfügbar".to_owned());
    };
    let Some(bestaetigt) = bestaetigter_zuordnungsbeginn.and_then(crate::parse_yyyymmdd) else {
        return Some(format!(
            "Meldefrist nicht prüfbar: bestätigter Zuordnungsbeginn fehlt oder ist ungültig ({})",
            row.source
        ));
    };
    let uet = mako_fristen::berlin_date(received_at);
    match row.shape.check(uet, bestaetigt, HolidayCalendar::BdewMaKo) {
        mako_fristen::vorlauf::VorlaufVerdict::ReportOverdue {
            latest_uet,
            overdue_wt,
        } => Some(format!(
            "{} am {uet} übertragen, {overdue_wt} WT nach dem spätesten ÜT {latest_uet} zum bestätigten \
             Zuordnungsbeginn {bestaetigt} ({})",
            row.name, row.source
        )),
        mako_fristen::vorlauf::VorlaufVerdict::Unavailable(_) => Some(format!(
            "Meldefrist zum bestätigten Zuordnungsbeginn {bestaetigt} nicht berechenbar ({})",
            row.source
        )),
        _ => None,
    }
}

/// Report and non-arrival windows run from the same confirmed Zuordnungsbeginn.
fn gesamtvorgang_deadline(
    label: &'static str,
    confirmed: Option<&str>,
) -> Result<PendingDeadline, WorkflowError> {
    let anchor = confirmed
        .and_then(crate::parse_yyyymmdd)
        .ok_or_else(|| WorkflowError::rejected("missing or invalid confirmed Zuordnungsbeginn"))?;
    let due = mako_fristen::checked_add_werktage(
        anchor,
        GESAMTVORGANG_MELDUNG_WT,
        HolidayCalendar::BdewMaKo,
    )
    .ok_or_else(|| {
        WorkflowError::rejected("Gesamtvorgang deadline outside the supported calendar")
    })?;
    Ok(PendingDeadline::new(label, berlin_cutoff(due)))
}

fn handle_equipment(
    state: &DeviceChangeState,
    cmd: CommissioningCommand,
) -> Result<WorkflowOutput<DeviceChangeEvent>, WorkflowError> {
    let DeviceChangeState::GmsbCommissioning(duty) = state else {
        return Err(WorkflowError::rejected("no confirmed gMSB self-assignment"));
    };
    let output = WimCommissioningWorkflow::handle(duty, cmd)?;
    Ok(output
        .events
        .into_iter()
        .map(DeviceChangeEvent::Commissioning)
        .collect::<Vec<_>>()
        .into())
}

/// What an outbound MSB-Wechsel order states beside its object and its date.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub struct Auftragsangaben {
    /// `SG4 STS+7` DE 9013, one of [`transaktionsgruende`]; absent means
    /// [`TRANSAKTIONSGRUND_WECHSEL`].
    pub transaktionsgrund: Option<String>,
    /// A Kündigung „zum nächstmöglichen Termin": the date rides `DTM+471`
    /// instead of `DTM+93` (UTILMD AHB Strom 2.2 Kap. 10.1, S. 671, `[12]` /
    /// `[18]`).
    pub naechstmoeglich: bool,
    /// The MSBN's Versicherung on an Anmeldung that the Anschlussnutzer
    /// commissioned it (`SG4 AGR+9:Z04`; BK6-24-174 Anlage 2a Kap. 2.3.2 Nr. 1).
    pub beauftragung: bool,
    /// The names and addresses, and on a Verpflichtungsanfrage the whole
    /// record, the order's column makes Muss.
    pub stammdaten: mako_engine::payload::Stammdaten,
}

/// The notice period an Ablehnung Vertragsbindung (`Z12`) states beside the
/// date the contract can still be terminated to (UTILMD AHB Strom 2.2 Kap.
/// 10.1, S. 672, `[16]` / `[35]`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub struct Vertragsbindung {
    /// `SG4 DTM+Z01`.
    pub frist: mako_engine::payload::Kuendigungsfrist,
    /// `SG4 DTM+Z10`, exactly when the Frist runs to a Termin.
    pub termin: Option<mako_engine::payload::Kuendigungstermin>,
}

/// Whether the answer `antwort_pid` carries the sender's record of the
/// Messlokation: the Bestätigungen of a Kündigung, of a Beginn and of a
/// Verpflichtungsanfrage (UTILMD AHB Strom 2.2 Kap. 10.1–10.3, Gas 1.2 Kap.
/// 6.1–6.3). The Bestätigung Ende MSB and every Ablehnung carry none.
#[must_use]
pub const fn antwort_traegt_stammdaten(antwort_pid: u32) -> bool {
    matches!(
        antwort_pid,
        55_040 | 55_043 | 55_169 | 44_040 | 44_043 | 44_169
    )
}

/// A record that names Lokationen names the Messlokation the Vorgang is about;
/// one about another Messlokation would send two objects in one Vorgang.
fn check_record_names(
    record: &mako_engine::payload::Stammdaten,
    melo_id: &MeLo,
) -> Result<(), WorkflowError> {
    if record.lokationen.is_empty() || record.lokationen.iter().any(|l| l.id == melo_id.as_str()) {
        return Ok(());
    }
    Err(WorkflowError::rejected(format!(
        "the Stammdaten name {:?} and not the Messlokation {} the Vorgang is about",
        record
            .lokationen
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        melo_id.as_str()
    )))
}

/// Whether the answer to `request_pid` can be given under `code`. A gMSB
/// commits to the Zuordnungsende the 55168/44168 names, so `Z01` „mit
/// Terminänderung" has no date to move it to.
#[must_use]
pub fn antwort_code_zulaessig(request_pid: u32, code: &str) -> bool {
    !(matches!(request_pid, 55_168 | 44_168) && code == "Z01")
}

/// Whether an answer under `code` names another date than the order asked for:
/// `Z01`, `Z12` and `Z14` each say so, and an answer that asserts a date names
/// it.
#[must_use]
pub fn antwort_nennt_termin(code: &str) -> bool {
    matches!(code, "Z01" | "Z12" | "Z14")
}

/// Whether the answer to `request_pid` under `code` states the contract's
/// Kündigungsfrist (`SG4 DTM+Z01`): a Kündigung refused with `Z12`, and no
/// other (UTILMD AHB Strom 2.2 Kap. 10.1, S. 672, `[16]`).
#[must_use]
pub fn antwort_nennt_frist(request_pid: u32, code: &str) -> bool {
    matches!(request_pid, 55_039 | 44_039) && code == "Z12"
}

#[expect(
    clippy::too_many_arguments,
    reason = "the fields of one command, passed through once"
)]
fn handle_answer(
    state: &DeviceChangeState,
    messlokation: Option<MeLo>,
    bestaetigt: bool,
    antwort_code: &str,
    bemerkung: Option<String>,
    abweichender_termin: Option<String>,
    master_data: Option<mako_engine::payload::Stammdaten>,
    closure_includes_malo: Option<bool>,
    vertragsbindung: Option<Vertragsbindung>,
) -> Result<WorkflowOutput<DeviceChangeEvent>, WorkflowError> {
    let data = match state {
        DeviceChangeState::ValidationPassed(d) | DeviceChangeState::AperakSent(d) => d,
        _ => {
            return Err(WorkflowError::invalid_state(
                "ValidationPassed or AperakSent",
                state.status_str(),
            ));
        }
    };
    if data.device_category.is_some() {
        return Err(WorkflowError::rejected(
            "a REST order cannot receive a UTILMD answer",
        ));
    }
    // An order that named only the Gerät is answered about the Messlokation
    // the answering party found for it.
    let benannt = match (data.melo_id.as_str().is_empty(), messlokation) {
        (false, Some(m)) if m != data.melo_id => {
            return Err(WorkflowError::rejected(format!(
                "the order names the Messlokation {}, not {}",
                data.melo_id.as_str(),
                m.as_str()
            )));
        }
        (true, None) => {
            return Err(WorkflowError::rejected(
                "the order names no Messlokation; the answer must (UTILMD AHB Gas 1.2 \
                 Kap. 6.1–6.2, SG5 LOC+172 Muss)",
            ));
        }
        (true, named) => named,
        (false, _) => None,
    };
    let benannte_daten = benannt.as_ref().map(|melo| DeviceChangeData {
        melo_id: melo.clone(),
        ..data.clone()
    });
    let data = benannte_daten.as_ref().unwrap_or(data);
    let request_pid = data.pruefidentifikator.as_u32();

    // The code decides the PID, not the other way round: an EBD
    // publishes each code in exactly one cluster, and a Zustimmung
    // code on an Ablehnung PID is refused here rather than being
    // rendered into an answer nobody can read.
    let ebd = wim_ebd(request_pid).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "PID {request_pid} is not answered by a WiM Entscheidungsbaum"
        ))
    })?;
    let code = mako_pruefung::codes::lookup(ebd, antwort_code).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "Antwortcode {antwort_code:?} is not published in {ebd}"
        ))
    })?;
    if code.ist_zustimmung() != Some(bestaetigt) {
        return Err(WorkflowError::rejected(format!(
            "{ebd} publishes {} in the {} cluster",
            code.code,
            code.cluster.label()
        )));
    }
    let antwort_pid = antwort_pid_for(request_pid, bestaetigt)
        .ok_or_else(|| WorkflowError::rejected(format!("PID {request_pid} has no answer PID")))?;

    if !antwort_code_zulaessig(request_pid, code.code) {
        return Err(WorkflowError::rejected(format!(
            "the answer to a {request_pid} keeps the Zuordnungsende it names, so {ebd} {} \
             does not apply",
            code.code
        )));
    }

    // `Z01`, `Z12` and `Z14` each mean „to a different date than
    // you asked for". An answer that asserts one without naming the
    // date is incomplete — `Z12`'s own Anmerkung says the
    // nächstmöglicher Kündigungszeitpunkt must be carried in `DTM`.
    if abweichender_termin.is_none() && antwort_nennt_termin(code.code) {
        return Err(WorkflowError::rejected(format!(
            "{ebd} {} ({}) requires `abweichender_termin` — the answer states a \
                         date change and must name the date",
            code.code, code.bedeutung
        )));
    }

    // The answer date: the deviating one where the code declares
    // one, otherwise the date the order asked for.
    let process_date = abweichender_termin
        .clone()
        .or_else(|| data.process_date.clone())
        .unwrap_or_else(|| data.document_date.clone());

    // `SG4 STS+E01`: DE 9013 the Prüfschritt code, DE 1131 the
    // **Codeliste** it comes from — `S_0090`/`G_0052` and friends,
    // not the EBD number. The tree stays in the event for the audit
    // trail; only the Codeliste goes on the wire.
    let codeliste = code.wire_codeliste().ok_or_else(|| {
        WorkflowError::rejected(format!(
            "{ebd} {} names no Codeliste for DE 1131",
            code.code
        ))
    })?;
    // `SG4 STS+7` is Muss on the answer too, and it echoes the
    // Grund the request stated — the AHB marks the same code list
    // on all three Prüfidentifikatoren of every Anwendungsfall.
    // Where the source carried none (the REST channel), `E03`
    // „Wechsel" is the only code all four Use-Cases publish and
    // the only one that asserts nothing extra.
    let grund = data
        .transaktionsgrund
        .clone()
        .unwrap_or_else(|| TRANSAKTIONSGRUND_WECHSEL.to_owned());
    if closure_includes_malo.is_some() && (antwort_pid != 55052 || grund != "Z33") {
        return Err(WorkflowError::rejected(
            "closure_includes_malo requires a 55052 confirmation of Z33",
        ));
    }
    if !transaktionsgruende(request_pid).contains(&grund.as_str()) {
        return Err(WorkflowError::rejected(format!(
            "Transaktionsgrund {grund:?} is not published for PID {request_pid} \
                         (expected one of {:?})",
            transaktionsgruende(request_pid)
        )));
    }
    let mut duty = None;
    if matches!(antwort_pid, 55169 | 44169) {
        let master = master_data.as_ref().ok_or_else(|| {
            WorkflowError::rejected(
                "the confirmation requires the assigned MSB in the Messlokation master data",
            )
        })?;
        if abweichender_termin.is_some() {
            return Err(WorkflowError::rejected(
                "the commitment uses the date of the original 55168",
            ));
        }
        let sector = wim_sparte(request_pid).expect("known assignment PID");
        if commissioning::self_assignment(sector, master, &data.melo_id, &data.grid_operator)? {
            let source = commissioning::Commitment {
                document: data
                    .document_number
                    .clone()
                    .ok_or_else(|| WorkflowError::rejected("missing original BGM document"))?,
                sector,
                nb: data.incoming_msb.clone(),
                gmsb: data.grid_operator.clone(),
                melo: data.melo_id.clone(),
                transaction: data
                    .vorgangsnummer
                    .clone()
                    .ok_or_else(|| WorkflowError::rejected("missing original NB transaction"))?,
                assignment_end: data
                    .process_date
                    .as_deref()
                    .and_then(crate::parse_yyyymmdd)
                    .ok_or_else(|| WorkflowError::rejected("missing original NB assignment end"))?,
            };
            duty = Some(WimCommissioningWorkflow::handle(
                &CommissioningState::New,
                CommissioningCommand::Open(source),
            )?);
        }
    } else if master_data.is_some() && !antwort_traegt_stammdaten(antwort_pid) {
        return Err(WorkflowError::rejected(format!(
            "the answer {antwort_pid} carries no Stammdaten"
        )));
    }
    if let Some(record) = &master_data {
        check_record_names(record, &data.melo_id)?;
    }
    let kuendigung = matches!(request_pid, 55_039 | 44_039);
    let gebunden = antwort_nennt_frist(request_pid, code.code);
    match &vertragsbindung {
        None if gebunden => {
            return Err(WorkflowError::rejected(format!(
                "{ebd} Z12 states the contract's Kündigungsfrist in SG4 DTM+Z01 (UTILMD AHB \
                 Strom 2.2 Kap. 10.1, S. 672, [16]; Gas 1.2 Kap. 6.1)"
            )));
        }
        Some(_) if !gebunden => {
            return Err(WorkflowError::rejected(
                "a Kündigungsfrist belongs only to a Kündigung refused with Z12",
            ));
        }
        Some(v) if v.frist.nennt_termin() != v.termin.is_some() => {
            return Err(WorkflowError::rejected(format!(
                "the Kündigungsfrist {:?} and the Kündigungstermin contradict each other: a \
                 Frist ending in T names one in SG4 DTM+Z10 and no other does (UTILMD AHB \
                 Strom 2.2 Kap. 10.1, S. 672, [35])",
                v.frist.as_str()
            )));
        }
        _ => {}
    }
    // On a Kündigung the date's qualifier follows the code: `Z01` moves the
    // Vertragsende (`DTM+471`, `[13]` / `[18]`), `Z12` names the date the
    // contract can still be terminated to (`DTM+157`, `[16]`).
    let aufhebung = ist_aufhebung(&grund);
    if aufhebung && abweichender_termin.is_some() {
        return Err(WorkflowError::rejected(
            "an Aufhebung einer zukünftigen Zuordnung keeps the Zuordnungsbeginn the NB \
             confirmed (UTILMD AHB Strom 2.2 Kap. 10.4, Gas 1.2 Kap. 6.4, [577])",
        ));
    }
    if code.code == "E17" && matches!(request_pid, 55_051 | 44_051) && !aufhebung {
        return Err(WorkflowError::rejected(format!(
            "{ebd} publishes E17 only for the Transaktionsgründe ZG9/ZH1/ZH2; a short lead \
             time is confirmed with Z01"
        )));
    }
    let dtm_qualifier = match code.code {
        "Z01" if kuendigung => Some("471"),
        "Z12" if kuendigung => Some("157"),
        _ if aufhebung => Some("92"),
        _ => None,
    };
    // `ZC9` says the sender knows no such Messlokation for this MSB, so the
    // Strom answer names none (`SG5 LOC+Z17`, `[253]`).
    let ohne_lokation = code.code == "ZC9" && wim_sparte(request_pid) == Some(Sparte::Strom);
    let payload = UtilmdPayload {
        stammdaten: master_data.unwrap_or_default(),
        pid: antwort_pid,
        // We answer, so the roles invert: the party that received
        // the order is the sender of its answer.
        sender: data.grid_operator.as_str().to_owned(),
        receiver: Some(data.incoming_msb.as_str().to_owned()),
        melo: (!ohne_lokation).then(|| data.melo_id.as_str().to_owned()),
        process_date: Some(process_date.clone()),
        dtm_qualifier: dtm_qualifier.map(str::to_owned),
        kuendigungsfrist: vertragsbindung.as_ref().map(|v| v.frist.clone()),
        kuendigungstermin: vertragsbindung.and_then(|v| v.termin),
        transaktionsgrund: Some(grund),
        transaktionsgrund_ergaenzung: closure_includes_malo
            .map(|included| if included { "ZZB" } else { "ZZC" }.to_owned()),
        antwort_code: Some(code.code.to_owned()),
        antwort_codeliste: Some(codeliste.to_owned()),
        // `SG6 RFF+TN` „Referenz Vorgangsnummer (aus
        // Anfragenachricht)", Muss on every answer column (UTILMD
        // AHB Strom 2.2 Kap. 10, Gas 1.2 Kap. 6). The answer's own
        // `IDE+24` is a fresh number: the MIG requires DE 7402 to be
        // unique across every Vorgang sent.
        referenz_vorgangsnummer: data.vorgangsnummer.clone(),
        ..Default::default()
    };

    let mut events: Vec<_> = benannt
        .into_iter()
        .map(|melo_id| DeviceChangeEvent::MesslokationBenannt { melo_id })
        .collect();
    let outbox = PendingOutbox::typed(data.incoming_msb.as_str(), &payload).caused_by(events.len());

    // A confirmed Anmeldung is *vorläufig*: the Zuordnung follows the
    // MSBN's Gesamtvorgang report, due by the 10. WT after the
    // confirmed Zuordnungsbeginn (Kap. 2.3.2 Nr. 7). If none has
    // arrived when that closes, the NB reports the Scheitern itself
    // by the 11. WT (Nr. 16).
    let mut deadlines = if bestaetigt && matches!(request_pid, 55_042 | 44_042) {
        let anchor = abweichender_termin
            .as_deref()
            .or(data.process_date.as_deref());
        vec![gesamtvorgang_deadline(
            GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL,
            anchor,
        )?]
    } else {
        vec![]
    };

    events.push(DeviceChangeEvent::AntwortGesendet {
        pruefidentifikator: Pruefidentifikator::new(antwort_pid)
            .map_err(WorkflowError::rejected)?,
        bestaetigt,
        antwort_code: code.code.to_owned(),
        antwort_ebd: ebd.to_owned(),
        bemerkung,
        abweichender_termin,
        closure_includes_malo,
    });
    if let Some(opened) = duty {
        events.extend(
            opened
                .events
                .into_iter()
                .map(DeviceChangeEvent::Commissioning),
        );
        deadlines.extend(opened.deadlines);
    }
    Ok(WorkflowOutput::with_outbox_and_deadlines(
        events,
        vec![outbox],
        deadlines,
    ))
}

/// Both parties check the reported date against the NB's confirmed date (WiM Teil 1 Kap. 2.3.2 Nr. 5/6).
fn check_realisierungskorridor(
    reported: &str,
    confirmed: Option<&str>,
) -> Result<(), WorkflowError> {
    let date = crate::parse_yyyymmdd(reported)
        .ok_or_else(|| WorkflowError::rejected("invalid reported Zuordnungsbeginn"))?;
    let anchor = confirmed
        .and_then(crate::parse_yyyymmdd)
        .ok_or_else(|| WorkflowError::rejected("missing or invalid confirmed Zuordnungsbeginn"))?;
    let corridor = mako_fristen::vorlauf::realisierungskorridor(anchor, HolidayCalendar::BdewMaKo)
        .ok_or_else(|| {
            WorkflowError::rejected("Realisierungskorridor outside the supported calendar")
        })?;
    if !corridor.contains(&date) {
        return Err(WorkflowError::rejected(format!(
            "reported Zuordnungsbeginn {date} outside the Realisierungskorridor {}..={} around {anchor}",
            corridor.start(),
            corridor.end()
        )));
    }
    Ok(())
}

/// The Gas APERAK *sending* deadline for a Verarbeitbarkeitsfehlermeldung
/// decided after the order's arrival — nächster Werktag **12:00** in a
/// Folgeprozess, **3 Werktage** in an Initialprozess (APERAK AHB 1.1 Kap. 2.3.1).
///
/// The Prüfidentifikator picks the window, because that is what the BDEW made
/// the discriminator — see [`mako_fristen::GAS_INITIALPROZESS_PIDS`]. Every
/// other APERAK window is opened by the ingest door on receipt.
fn gas_aperak_deadline(pid: u32, received_at: OffsetDateTime) -> PendingDeadline {
    let (label, due) = mako_fristen::aperak_gas_due_at(pid, received_at);
    PendingDeadline::new(label, due)
}

/// The end of a calendar date in Europe/Berlin: a Frist naming a Werktag runs
/// to the end of that day.
fn berlin_cutoff(date: time::Date) -> OffsetDateTime {
    mako_fristen::end_of_day_berlin(date)
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the WiM Gerätewechsel workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum DeviceChangeEvent {
    /// Commissioning facts on a gMSB’s self-assignment.
    Commissioning(CommissioningEvent),
    /// Process initiated by a valid UTILMD Anmeldung Messstellenbetrieb.
    Initiated {
        /// BGM document identifier, absent for API orders.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document_number: Option<String>,
        /// Messlokation EIC code.
        melo_id: MeLo,
        /// GLN of the incoming Messstellenbetreiber.
        incoming_msb: MarktpartnerCode,
        /// GLN of the grid operator (Netzbetreiber).
        grid_operator: MarktpartnerCode,
        /// Physical device identifier.
        device_id: DeviceId,
        /// Equipment category from the API-Webdienste order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_category: Option<String>,
        /// Document date from UTILMD or the API order.
        document_date: String,
        /// EDIFACT message reference (UNH/BGM).
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// `IDE+24` DE 7402 — the Vorgangsnummer the answer must echo.
        #[serde(default)]
        vorgangsnummer: Option<String>,
        /// `SG4 DTM` — the date the order asks for (YYYYMMDD).
        #[serde(default)]
        process_date: Option<String>,
        /// `SG4 STS+7` DE 9013 — the Transaktionsgrund the order stated.
        ///
        /// Muss on the Anfrage and on both answers, so the answer echoes it —
        /// see [`transaktionsgruende`].
        #[serde(default)]
        transaktionsgrund: Option<String>,
        /// When the order arrived — the anchor of the APERAK window, which a
        /// later [`DeviceChangeCommand::DispatchAperak`] may still have to
        /// open. `None` for an order raised over the command API, which no
        /// APERAK answers.
        #[serde(default, with = "time::serde::rfc3339::option")]
        received_at: Option<OffsetDateTime>,
    },
    /// EDIFACT message passed profile validation (no rule violations).
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// A positive or negative APERAK was dispatched.
    ///
    /// The **technical** acknowledgement only (APERAK AHB 1.1 Kap. 2.1.1,
    /// BGM+312 / BGM+313), due 45 minutes after receipt for Strom UTILMD. It
    /// says the message could be processed — it decides nothing. The business
    /// decision is [`Self::AntwortGesendet`].
    AperakDispatched {
        /// `true` for positive (accepted), `false` for negative (rejected).
        positive: bool,
        /// Rejection reason (only set when `positive = false`).
        reason: Option<String>,
    },
    /// The answering party named the Messlokation of an order that identified
    /// it by Gerätenummer or address alone.
    MesslokationBenannt {
        /// The Messlokation the answer is about.
        melo_id: MeLo,
    },
    /// The **business** Bestätigung or Ablehnung was dispatched as a UTILMD on
    /// the answer Prüfidentifikator.
    ///
    /// This, not [`Self::AperakDispatched`], is what discharges
    /// [`ANTWORT_FRIST_WINDOW_LABEL`] and what the counterparty's EBD engine
    /// reads.
    AntwortGesendet {
        /// The answer PID — 55040/55041, 55043/55044, 55052/55053, 55169/55170.
        pruefidentifikator: Pruefidentifikator,
        /// `true` for a Bestätigung, `false` for an Ablehnung.
        bestaetigt: bool,
        /// `SG4 STS+E01` DE 9013 — the code from the EBD named below.
        antwort_code: String,
        /// `SG4 STS+E01` DE 1131 — the Entscheidungsbaum the code comes from.
        antwort_ebd: String,
        /// The operator's note. Not on the wire: no WiM answer column lists an
        /// `FTX`.
        bemerkung: Option<String>,
        /// The date the answer confirms, when it differs from the requested
        /// one (`Z01` „Zustimmung mit Terminänderung", `Z12` nächstmöglicher
        /// Kündigungstermin).
        abweichender_termin: Option<String>,
        /// The scope stated on a 55052 closure, when supplied.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closure_includes_malo: Option<bool>,
    },
    /// The MSBN reported the outcome of the Gesamtvorgang (IFTSTA 21009/21010).
    ///
    /// „Erfolgreicher Abschluss des Gesamtvorgangs" is the situation that MSBA
    /// and MSBN have agreed on every technical installation the MSBN needs —
    /// through a Geräteübernahme, a Gerätewechsel, or both (Kap. 2.3.2 Nr. 5).
    /// The date it carries becomes the Zuordnungsbeginn.
    GesamtvorgangGemeldet {
        /// `true` for 21010 (erfolgreich), `false` for 21009 (gescheitert).
        erfolgreich: bool,
        /// `SG15 DTM+2380` — the day the MSBN actually takes over, 00:00 Uhr.
        /// `None` on a Scheitermeldung, which reports no takeover date.
        zuordnungsbeginn: Option<String>,
        /// Whether this party sent the report (MSBN side) or received it (NB).
        outbound: bool,
        /// EDIFACT message reference of the IFTSTA.
        message_ref: MessageRef,
        /// The Frist an inbound report breached — transmitted after the 10. WT
        /// nach dem bestätigten Zuordnungsbeginn (Kap. 2.3.2 Nr. 7). The NB
        /// decides the Zuordnung knowing it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fristverletzung: Option<String>,
        /// `BGM` / `CNI` of an inbound report, for the answer's `RFF+ACW` /
        /// `RFF+ADY`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        referenz: Option<IftstaReferenz>,
    },
    /// The NB recorded whom a 21013 informs beside the MSBN (Kap. 2.3.2
    /// Nr. 17 / 18).
    InformationsempfaengerErmittelt {
        /// The MSBA and the LF, each `None` where unresolved.
        empfaenger: Informationsempfaenger,
    },
    /// The NB answered the Gesamtvorgang report (IFTSTA 21011/21012/21013).
    ///
    /// On 21012 the Zuordnung is made: the MSBN is assigned from
    /// `zuordnungsbeginn` 00:00 and the MSBA's assignment ends at the same
    /// instant (Kap. 2.1.1). On 21011/21013 the MSBA stays assigned.
    ZuordnungEntschieden {
        /// The answering PID — 21012, 21011 or 21013.
        pruefidentifikator: Pruefidentifikator,
        /// `true` only for 21012.
        zugeordnet: bool,
        /// The Zuordnungsbeginn the NB confirmed, on 21012.
        zuordnungsbeginn: Option<String>,
        /// Whether this party sent the answer (NB side) or received it (MSBN).
        outbound: bool,
        /// The Frist an inbound 21013 breached — transmitted after the 11. WT
        /// nach dem bestätigten Zuordnungsbeginn (Kap. 2.3.2 Nr. 16).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fristverletzung: Option<String>,
    },
    /// Meter device physically changed; new MSB is active.
    Completed {
        /// Physical device identifier confirmed at completion.
        device_id: DeviceId,
    },
    /// Process was rejected and closed.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed that no Festlegung gives an outcome: the process waits
    /// on in [`DeviceChangeState::FristAbgelaufen`].
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
    /// Independently addressed WiM notice (IFTSTA or Gas UTILMD 44183).
    InformationEmpfangen {
        /// Prüfidentifikator of the informational message.
        pid: Pruefidentifikator,
        /// Sender party code (GLN).
        sender: MarktpartnerCode,
        /// Receiver party code (GLN).
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// The wire transaction of an IFTSTA notice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<StatusNotice>,
    },
    /// An **outbound** MSB-Wechsel order was dispatched by this party.
    ///
    /// Distinct from [`Self::Initiated`], which records an inbound UTILMD we
    /// *received*. Conflating the two would make the event log claim we were
    /// sent a message we in fact sent — the audit trail must record direction.
    AuftragGesendet {
        /// Messlokation the order applies to.
        melo_id: MeLo,
        /// GLN of this party (the order sender).
        sender: MarktpartnerCode,
        /// GLN of the counterparty (NB or nMSB, depending on PID).
        receiver: MarktpartnerCode,
        /// Requested execution date (YYYYMMDD, German local time).
        process_date: String,
        /// EDIFACT message reference of the outbound UTILMD.
        message_ref: MessageRef,
        /// Prüfidentifikator (55039, 55042, 55051, or 55168).
        pruefidentifikator: Pruefidentifikator,
    },
    /// The counterparty answered our outbound order (Bestätigung or Ablehnung).
    ///
    /// Closes the loop opened by [`Self::AuftragGesendet`] and absorbs the
    /// 5-Werktage response deadline.
    AntwortEmpfangen {
        /// Response Prüfidentifikator — see [`DEVICE_CHANGE_ANTWORT_PIDS`].
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the answering counterparty.
        sender: MarktpartnerCode,
        /// EDIFACT message reference of the inbound response.
        message_ref: MessageRef,
        /// `true` for a Bestätigung, `false` for an Ablehnung.
        is_confirmed: bool,
        /// Rejection reason, when the counterparty supplied one.
        reason: Option<String>,
        /// The date the answer states when it moves ours — `Z01` on a
        /// Bestätigung, `Z12` on a Kündigungsablehnung. It replaces the
        /// requested date for everything downstream.
        #[serde(default)]
        bestaetigter_termin: Option<String>,
    },
}

impl EventPayload for DeviceChangeEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AuftragGesendet { .. } => "WimDeviceChangeAuftragGesendet",
            Self::AntwortEmpfangen { .. } => "WimDeviceChangeAntwortEmpfangen",
            Self::Initiated { .. } => "WimDeviceChangeInitiated",
            Self::ValidationPassed { .. } => "WimDeviceChangeValidationPassed",
            Self::AperakDispatched { .. } => "WimDeviceChangeAperakDispatched",
            Self::Commissioning(event) => event.event_type(),
            Self::MesslokationBenannt { .. } => "WimDeviceChangeMesslokationBenannt",
            Self::AntwortGesendet { .. } => "WimDeviceChangeAntwortGesendet",
            Self::GesamtvorgangGemeldet { .. } => "WimDeviceChangeGesamtvorgangGemeldet",
            Self::InformationsempfaengerErmittelt { .. } => {
                "WimDeviceChangeInformationsempfaengerErmittelt"
            }
            Self::ZuordnungEntschieden { .. } => "WimDeviceChangeZuordnungEntschieden",
            Self::Completed { .. } => "WimDeviceChangeCompleted",
            Self::Rejected { .. } => "WimDeviceChangeRejected",
            Self::DeadlineExpired { .. } => "WimDeviceChangeDeadlineExpired",
            Self::InformationEmpfangen { .. } => "WimDeviceChangeInformationEmpfangen",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::Commissioning(event @ CommissioningEvent::Started { .. }) => event.verlauf(),
            Self::Commissioning(_) => None,
            Self::Initiated {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::InformationEmpfangen {
                pid: pruefidentifikator,
                message_ref,
                ..
            }
            | Self::AntwortEmpfangen {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AuftragGesendet {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AntwortGesendet {
                pruefidentifikator, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            // The APERAK names no Prüfidentifikator of its own.
            Self::AperakDispatched { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            Self::GesamtvorgangGemeldet {
                outbound,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: if *outbound {
                    Richtung::Ausgang
                } else {
                    Richtung::Eingang
                },
                pid: None,
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ZuordnungEntschieden {
                pruefidentifikator,
                outbound,
                ..
            } => Some(Verlauf {
                richtung: if *outbound {
                    Richtung::Ausgang
                } else {
                    Richtung::Eingang
                },
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            Self::ValidationPassed { .. }
            | Self::MesslokationBenannt { .. }
            | Self::InformationsempfaengerErmittelt { .. }
            | Self::Completed { .. }
            | Self::Rejected { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }

    /// The answer this party sent states its `STS+E01` code and the EBD it is
    /// drawn from; the wire Codeliste (`S_`/`G_`) is resolved from it on read.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet {
                antwort_code,
                antwort_ebd,
                ..
            } => Some(Antwortcode::new(
                antwort_code.clone(),
                Some(antwort_ebd.clone()),
            )),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data set at `Initiated` time and carried through every later state.
///
/// All fields are structurally guaranteed to be present once the process moves
/// past `New` — no `unwrap()` required downstream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeviceChangeData {
    /// BGM document identifier on an inbound UTILMD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_number: Option<String>,
    /// EIC/MeLo code for the metering location.
    pub melo_id: MeLo,
    /// Market partner code (GLN) of the incoming MSB.
    pub incoming_msb: MarktpartnerCode,
    /// Market partner code (GLN) of the grid operator.
    pub grid_operator: MarktpartnerCode,
    /// Device identifier.
    pub device_id: DeviceId,
    /// Equipment category from the API-Webdienste order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_category: Option<String>,
    /// Document date from UTILMD or the API order.
    pub document_date: String,
    /// BDEW Prüfidentifikator.
    pub pruefidentifikator: Pruefidentifikator,
    /// Original UTILMD message reference. The APERAK has to name the message
    /// it answers (`RFF+ACW`), so it is carried from `Initiated` onward.
    pub message_ref: MessageRef,
    /// `IDE+24` DE 7402 of the inbound order.
    ///
    /// The answer must echo it — that is how the counterparty correlates a
    /// Bestätigung to the Vorgang it sent, and the message reference is not a
    /// substitute: one interchange can carry several Vorgänge.
    #[serde(default)]
    pub vorgangsnummer: Option<String>,
    /// The date the order asks for (`SG4 DTM+76`, YYYYMMDD).
    ///
    /// Carried because the answer states a date too, and because it is the
    /// anchor every Vorlauffrist check in
    /// [`mako_fristen::vorlauf`] measures against.
    #[serde(default)]
    pub process_date: Option<String>,
    /// The Zuordnungsbeginn the NB **confirmed** (YYYYMMDD).
    ///
    /// Distinct from [`Self::process_date`], which is what the order *asked*
    /// for: a Bestätigung may carry `Z01` and move it. Everything downstream —
    /// the Realisierungskorridor, the Gesamtvorgang windows and the
    /// 21013's 11. WT — measures against this one.
    #[serde(default)]
    pub bestaetigter_zuordnungsbeginn: Option<String>,
    /// The date the MSBN reported for the actual Zuordnung (WiM Teil 1 Kap. 2.3.2 Nr. 7).
    #[serde(default)]
    pub gemeldeter_zuordnungsbeginn: Option<String>,
    /// When the order arrived — the anchor of the Gas APERAK window that a
    /// Verarbeitbarkeitsfehlermeldung sent after validation opens.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub received_at: Option<OffsetDateTime>,
    /// `SG4 STS+7` DE 9013 — the Transaktionsgrund the order stated.
    ///
    /// Muss on the Anfrage **and** on both answers, so the answer has to echo
    /// what arrived rather than restate a default. `None` on a stream opened
    /// before the field existed, and on the REST channel, which carries no
    /// EDIFACT Transaktionsgrund; both fall back to
    /// [`TRANSAKTIONSGRUND_WECHSEL`] at render time.
    #[serde(default)]
    pub transaktionsgrund: Option<String>,
    /// The Gesamtvorgang report received (NB side) — what 21011 / 21012 name
    /// in `RFF+ACW` / `RFF+ADY`.
    #[serde(default)]
    pub gesamtvorgang_referenz: Option<IftstaReferenz>,
    /// The MSBA and LF a 21013 also goes to (Kap. 2.3.2 Nr. 17 / 18); `None`
    /// until recorded after the Bestätigung.
    #[serde(default)]
    pub informationsempfaenger: Option<Informationsempfaenger>,
}

/// Current state of a WiM Gerätewechsel process stream.
///
/// Modelled as an enum-per-variant to eliminate all `Option`-unwraps:
/// each variant carries exactly the data that is structurally available at
/// that stage. Invalid states are unrepresentable.
///
/// # Lifecycle
///
/// ```text
/// New → Initiated → ValidationPassed → AperakSent → Completed
///                                    ↘ Rejected
///     ↘ Rejected (failed validation at Initiated step)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum DeviceChangeState {
    /// No events yet; stream exists but process has not started.
    #[default]
    New,
    /// One independent market notice, filed under its addressed document number.
    NoticeRecorded,
    /// The addressed 21036 records when the meter was removed.
    RemovalRecorded(RemovalNotice),
    /// Outbound MSB-Wechsel order dispatched; awaiting the counterparty's answer.
    AuftragGesendet(DeviceChangeData),
    /// Counterparty confirmed our outbound order; awaiting the physical device swap.
    AuftragBestaetigt(DeviceChangeData),
    /// UTILMD received and `Initiated` event applied.
    Initiated(DeviceChangeData),
    /// EDIFACT validation passed; APERAK not yet dispatched.
    ValidationPassed(DeviceChangeData),
    /// Positive APERAK dispatched; the business answer is still owed.
    AperakSent(DeviceChangeData),
    /// The business Bestätigung/Ablehnung went out; awaiting the physical
    /// device swap (or, for an Ablehnung, nothing further).
    AntwortGesendet(DeviceChangeData),
    /// The gMSB confirmed its own assignment on 55169/44169.
    GmsbCommissioning(CommissioningState),
    /// The Gesamtvorgang outcome has been reported and the Zuordnung is not
    /// decided yet — the NB owes its answer within one Werktag.
    GesamtvorgangGemeldet(DeviceChangeData),
    /// Device physically changed; new MSB is active.
    Completed(DeviceChangeData),
    /// Process rejected (validation failure or negative APERAK).
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Teil 1 Kap. 2 states the answer windows (3 / 5 / 7 / 1 WT), the
    /// 10-WT Gesamtvorgang and the 1-WT Zuordnungsantwort, but no consequence
    /// of the counterpart — or this party — missing one, so the lapse is a
    /// Frist breach for the operator, not a rejection. Every command `offen`
    /// accepts is still accepted, and the next event moves the process on.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<DeviceChangeState>,
    },
}

impl mako_engine::workflow::OccupiesBusinessKey for DeviceChangeState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // Outbound order awaiting an answer, or an inbound order being
            // worked through validation, APERAK and the physical swap.
            Self::AuftragGesendet(_)
            | Self::AuftragBestaetigt(_)
            | Self::Initiated(_)
            | Self::ValidationPassed(_)
            | Self::AperakSent(_)
            | Self::AntwortGesendet(_)
            | Self::GesamtvorgangGemeldet(_) => true,
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            // Terminal. A meter can be changed more than once, so a completed
            // Gerätewechsel must not retire the MeLo.
            Self::NoticeRecorded
            | Self::RemovalRecorded(_)
            | Self::New
            | Self::GmsbCommissioning(_)
            | Self::Completed(_)
            | Self::Rejected { .. } => false,
        }
    }
}

impl DeviceChangeState {
    /// Whether this open Anmeldung owns the addressed Gesamtvorgang message (IFTSTA AHB 2.1 ch. 6.2, pp. 18–20).
    #[must_use]
    pub fn expects_gesamtvorgang(
        &self,
        pid: u32,
        sender: &str,
        receiver: &str,
        location: &str,
        answer_to: Option<&IftstaReferenz>,
    ) -> bool {
        let (data, from_msb) = match (self.offen(), pid) {
            (
                Self::AntwortGesendet(data),
                GESAMTVORGANG_ERFOLG_PID | GESAMTVORGANG_SCHEITERN_PID,
            ) => (data, true),
            (Self::AuftragBestaetigt(data), GESAMTVORGANG_AUSGEBLIEBEN_PID) => (data, false),
            (Self::GesamtvorgangGemeldet(data), ZUORDNUNG_ERFOLG_PID | ZUORDNUNG_SCHEITERN_PID)
                if answer_to.is_some() && data.gesamtvorgang_referenz.as_ref() == answer_to =>
            {
                (data, false)
            }
            _ => return false,
        };
        let (msb, nb) = if from_msb {
            (sender, receiver)
        } else {
            (receiver, sender)
        };
        matches!(data.pruefidentifikator.as_u32(), 55_042 | 44_042)
            && data.melo_id.as_str() == location
            && data.incoming_msb.as_str() == msb
            && data.grid_operator.as_str() == nb
    }

    /// Stable string label for the current variant.
    #[must_use]
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::NoticeRecorded => "NoticeRecorded",
            Self::RemovalRecorded(_) => "RemovalRecorded",
            Self::AuftragGesendet(_) => "AuftragGesendet",
            Self::AuftragBestaetigt(_) => "AuftragBestaetigt",
            Self::Initiated(_) => "Initiated",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AperakSent(_) => "AperakSent",
            Self::AntwortGesendet(_) => "AntwortGesendet",
            Self::GmsbCommissioning(s) => s.status(),
            Self::GesamtvorgangGemeldet(_) => "GesamtvorgangGemeldet",
            Self::Completed(_) => "Completed",
            Self::Rejected { .. } => "Rejected",
            Self::FristAbgelaufen { .. } => "FristAbgelaufen",
        }
    }

    /// The state the process is waiting in — itself, unless a window lapsed.
    #[must_use]
    pub fn offen(&self) -> &Self {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.offen(),
            other => other,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the WiM Gerätewechsel workflow.
///
/// **All domain values must be pre-extracted by the transport layer** before
/// constructing a command. `Workflow::handle()` is pure — no I/O, no EDIFACT
/// parsing, no external calls. See the crate-level doc for a construction
/// example.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum DeviceChangeCommand {
    /// A witnessed first equipment request on this gMSB’s confirmed self-assignment.
    RecordEquipmentStart {
        /// Originating child process.
        child: mako_engine::ids::ProcessId,
        /// Actual first market document.
        request: commissioning::EquipmentRequest,
        /// First market receipt.
        received_at: OffsetDateTime,
    },
    /// ERP instructs this party to **send** a WiM MSB-Wechsel order.
    ///
    /// Emits [`DeviceChangeEvent::AuftragGesendet`] plus a `UTILMD` outbox entry.
    /// The caller registers the counterparty-response deadline
    /// ([`AUFTRAG_ANTWORT_WINDOW_LABEL`]) alongside it, sized per process via
    /// [`antwort_frist_werktage`] — 3 / 5 / 7 / 1 WT, **not** one flat window.
    ///
    /// Direction is per-PID and not a uniform "MSB → NB" split — see
    /// [`DEVICE_CHANGE_PIDS`] for the table. In particular 55039 never reaches
    /// the NB (MSBN → MSBA) and 55168 addresses the gMSB.
    ///
    /// The command itself is role-agnostic; `makod`'s command API enforces which
    /// Marktrolle may issue which PID.
    InitiateDeviceChange {
        /// Prüfidentifikator; must be one of [`DEVICE_CHANGE_PIDS`].
        pid: Pruefidentifikator,
        /// GLN of this party (order sender).
        sender: MarktpartnerCode,
        /// GLN of the counterparty (order receiver).
        receiver: MarktpartnerCode,
        /// Messlokation the order applies to.
        melo_id: MeLo,
        /// Requested execution date (YYYYMMDD, German local time).
        process_date: String,
        /// EDIFACT message reference of the outbound UTILMD.
        message_ref: MessageRef,
        /// What the order states beside its object and its date.
        angaben: Auftragsangaben,
    },
    /// Inbound Bestätigung / Ablehnung answering our outbound order.
    ///
    /// Emits [`DeviceChangeEvent::AntwortEmpfangen`] and closes the
    /// [`AUFTRAG_ANTWORT_WINDOW_LABEL`] deadline by leaving `AuftragGesendet`.
    ReceiveAntwort {
        /// Response Prüfidentifikator — see [`DEVICE_CHANGE_ANTWORT_PIDS`].
        pid: Pruefidentifikator,
        /// GLN of the answering counterparty.
        sender: MarktpartnerCode,
        /// EDIFACT message reference of the inbound response.
        message_ref: MessageRef,
        /// Rejection reason, when the counterparty supplied one.
        reason: Option<String>,
        /// `SG4 DTM` on an answer that moves the date (`Z01`, `Z12`).
        bestaetigter_termin: Option<String>,
    },
    /// Inbound UTILMD accepted from the AS4 layer. Domain fields extracted and
    /// validation performed by the caller before constructing this command.
    ReceiveUtilmd {
        /// BGM document identifier of the received UTILMD.
        document_number: String,
        /// BDEW Prüfidentifikator.
        pid: Pruefidentifikator,
        /// GLN of the message sender (nMSB).
        sender: MarktpartnerCode,
        /// GLN of the message receiver (NB).
        receiver: MarktpartnerCode,
        /// Messlokation EIC code.
        melo_id: MeLo,
        /// Physical device identifier.
        device_id: DeviceId,
        /// EDIFACT document date (YYYYMMDD).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `IDE+24` DE 7402 — the Vorgangsnummer the answer must echo.
        ///
        /// Not the message reference: one interchange can carry several
        /// Vorgänge, so echoing `UNH` would correlate the answer to the wrong
        /// one whenever a counterparty batches.
        vorgangsnummer: Option<String>,
        /// `SG4 DTM` — the date the order asks for (YYYYMMDD).
        ///
        /// Which qualifier carries it depends on the Anwendungsfall: `DTM+93`
        /// (Datum Vertragsende, XOR `DTM+471`) on a Kündigung and an Ende MSB,
        /// `DTM+76` (Lieferdatum/-zeit, geplant) on an Anmeldung and a
        /// Verpflichtungsanfrage.
        process_date: Option<String>,
        /// The date rides `DTM+471`: a Kündigung „zum nächstmöglichen Termin".
        naechstmoeglich: bool,
        /// `SG4 AGR+9:Z04` — the MSBN states that the Anschlussnutzer
        /// commissioned it.
        beauftragung: bool,
        /// `SG4 STS+7` DE 9013 — the Transaktionsgrund the order stated.
        ///
        /// Muss on every WiM MSB-Wechsel Prüfidentifikator, and the answer
        /// echoes it. `None` from a source that has no such field (the REST
        /// channel), where the render-time default applies.
        transaktionsgrund: Option<String>,
        /// `true` if `msg.validate()` returned a report with no errors.
        validation_passed: bool,
        /// Human-readable validation issue strings for the `Rejected` event.
        validation_errors: Vec<String>,
        /// UTC wall-clock time when the inbound UTILMD was received.
        ///
        /// Sizes both clocks the arrival starts: the APERAK sending window
        /// (45 min in Strom, the Initial-/Folgeprozess split in Gas) and the
        /// business Antwortfrist (3 / 5 / 7 / 1 Werktage per PID).
        received_at: OffsetDateTime,
    },
    /// Inbound iMS Universalbestellprozess order received via REST
    /// (BDEW API-Webdienste Strom, valid 2026-01-29+, PIDs 11021–11023).
    ///
    /// Used when the Netzbetreiber orders an iMS installation from the MSB
    /// through the REST channel rather than via EDIFACT/AS4. The caller is
    /// responsible for validating the request before constructing this command.
    ReceiveRestOrder {
        /// REST transaction UUID (idempotency key; carried through to events).
        tx_id: String,
        /// 13-digit GLN of the Netzbetreiber (order sender).
        sender_mp_id: MarktpartnerCode,
        /// EIC of the Messlokation at which the device should be installed.
        melo_id: MeLo,
        /// Requested device category (e.g. `"iMSys"`, `"mME"`, `"mME+KME"`).
        device_category: String,
        /// Requested installation date.
        process_date: time::Date,
    },
    /// Dispatch the APERAK — the technical acknowledgement, on its own clock.
    ///
    /// Strom: **45 Minuten** for a UTILMD (Sonntag 12:00 on a Saturday), both
    /// polarities. Gas: **only** the Verarbeitbarkeitsfehlermeldung, by the
    /// next Werktag 12:00 or, on an Initialprozess, within 3 Werktagen
    /// (APERAK AHB 1.1 Kap. 2.3.1/Kap. 2.4.1). A `positive: true` in Gas is refused.
    DispatchAperak {
        /// `true` for positive APERAK, `false` for negative.
        positive: bool,
        /// Rejection reason (required when `positive = false`).
        reason: Option<String>,
    },
    /// Dispatch the **business** Bestätigung or Ablehnung as a UTILMD on the
    /// answer Prüfidentifikator.
    ///
    /// This is the message the Festlegung means by „Antwort": UTILMD 55040 /
    /// 55043 / 55052 / 55169 (Bestätigung) or 55041 / 55044 / 55053 / 55170
    /// (Ablehnung), carrying `SG4 STS+E01` with a code from the process's
    /// Entscheidungsbaum.
    ///
    /// **It is not the APERAK.** That is a transport-level statement that the
    /// message could be processed, due in 45 minutes; this is the decision, due
    /// in 3 / 5 / 7 / 1 Werktagen.
    ///
    /// `antwort_code` is resolved against the process's own Entscheidungsbaum
    /// ([`mako_pruefung::codes`]) before anything is enqueued, so a code from
    /// the wrong tree is refused here rather than becoming an unparseable
    /// answer on the wire.
    DispatchAntwort {
        /// The Messlokation the answer is about, where the order named only
        /// the Gerät or an address; required exactly then.
        messlokation: Option<MeLo>,
        /// `true` for a Bestätigung, `false` for an Ablehnung.
        bestaetigt: bool,
        /// `SG4 STS+E01` DE 9013. Must be published in the request PID's EBD
        /// and in the matching cluster.
        antwort_code: String,
        /// The operator's note, kept on the event and never sent: no WiM answer
        /// column lists an `FTX` (UTILMD AHB Strom 2.2 Kap. 10, Gas 1.2 Kap. 6).
        bemerkung: Option<String>,
        /// The date the answer confirms when it differs from the requested one
        /// — `Z01` „Zustimmung mit Terminänderung" and `Z12` (nächstmöglicher
        /// Kündigungstermin) both require it.
        abweichender_termin: Option<String>,
        /// For a confirmed Z33 closure, whether its MaLo also closes (UTILMD AHB Strom ch. 10.4).
        closure_includes_malo: Option<bool>,
        /// The contract's notice period, Muss beside `Z12`.
        vertragsbindung: Option<Vertragsbindung>,
        /// The sender's record of the Messlokation, on the confirmations that
        /// carry one — see [`antwort_traegt_stammdaten`].
        stammdaten: Option<mako_engine::payload::Stammdaten>,
    },
    /// Report the outcome of the Gesamtvorgang as the **MSBN**
    /// (IFTSTA 21010 erfolgreich / 21009 gescheitert, Kap. 2.3.2 Nr. 7).
    ///
    /// The date is what makes the Zuordnung: the NB assigns the MSBN from it,
    /// 00:00 Uhr, and ends the MSBA's assignment at the same instant
    /// (Kap. 2.1.1). It must lie inside the ±9-Werktage Realisierungskorridor
    /// around the Zuordnungsbeginn the NB confirmed, which this command checks.
    MeldeGesamtvorgang {
        /// BGM document number assigned by the sending MSBN.
        document_id: String,
        /// `true` for the erfolgreicher Abschluss, `false` for the Scheitern.
        erfolgreich: bool,
        /// `SG15 DTM+2380` (YYYYMMDD) — required when `erfolgreich`.
        zuordnungsbeginn: Option<String>,
    },
    /// Inbound Gesamtvorgang report from the MSBN, as the **NB**.
    ReceiveGesamtvorgang {
        /// 21010 (erfolgreich) or 21009 (gescheitert).
        pid: Pruefidentifikator,
        /// The takeover date the report carries.
        zuordnungsbeginn: Option<String>,
        /// `BGM` DE 1004 / `SG14 CNI` DE 1490 of the report — what the answer
        /// names in `RFF+ACW` / `RFF+ADY`.
        referenz: Option<IftstaReferenz>,
        /// EDIFACT message reference of the IFTSTA.
        message_ref: MessageRef,
        /// Übertragungszeitpunkt at which this IFTSTA arrived — the anchor of
        /// the Kap. 2.3.2 Nr. 8 „1. WT nach dem ÜT von Nr. 7" window. An input
        /// rather than a clock read: `handle` is pure, so a retried or replayed
        /// command must arm the identical Frist.
        received_at: OffsetDateTime,
    },
    /// Decide the Zuordnung as the **NB** (IFTSTA 21012 / 21011, Nr. 8).
    ///
    /// `zugeordnet = false` records the MSB-Scheitermeldung: the MSBA stays
    /// assigned and continues the Messstellenbetrieb or starts an Ende MSB of
    /// its own (Nr. 14).
    DispatchZuordnung {
        /// `true` for 21012, `false` for 21011.
        zugeordnet: bool,
    },
    /// Record whom a 21013 informs beside the MSBN, as the **NB** — the MSBA
    /// (Kap. 2.3.2 Nr. 17) and the LF (Nr. 18), resolved at the transport
    /// boundary after the Bestätigung. A `None` is escalated at the lapse.
    RecordInformationsempfaenger {
        /// The MSBA and the LF.
        empfaenger: Informationsempfaenger,
    },
    /// Inbound Zuordnungsantwort from the NB, as the **MSBN**
    /// (IFTSTA 21012 / 21011 / 21013).
    ReceiveZuordnungsantwort {
        /// 21012, 21011 or 21013.
        pid: Pruefidentifikator,
        /// The Zuordnungsbeginn the NB confirmed, on 21012.
        zuordnungsbeginn: Option<String>,
        /// When the IFTSTA arrived — the ÜT a 21013 is judged on.
        received_at: OffsetDateTime,
    },
    /// Mark the device change as completed once the physical swap is confirmed.
    Complete {
        /// Physical device identifier confirmed at completion.
        device_id: DeviceId,
    },
    /// A registered deadline fired and was dispatched by the scheduler.
    ///
    /// Acts only while the window the label names is still open — see
    /// [`WimDeviceChangeWorkflow::on_deadline`] for the table — and is a no-op
    /// otherwise.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
    /// Received a WiM message that informs without asking for anything.
    ///
    /// Covers the IFTSTA Statusmeldungen and the Gas UTILMD
    /// [`ENDE_MSB_VOM_NB_PID`]. Constructed by the `makod` adapters on an
    /// inbound EDIFACT message.
    ReceiveInformation {
        /// Prüfidentifikator of the informational message.
        pid: Pruefidentifikator,
        /// Sender party code (GLN).
        sender: MarktpartnerCode,
        /// Receiver party code (GLN).
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// Whether the message passed AHB validation.
        validation_passed: bool,
        /// Validation errors collected by the AHB validator.
        validation_errors: Vec<String>,
        /// The wire transaction of an IFTSTA notice.
        status: Option<StatusNotice>,
    },
}

impl CommandPayload for DeviceChangeCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// WiM Messstellenbetrieb (PIDs 55039, 55042, 55051, 55168) workflow.
///
/// Covers the four Use-Cases of WiM Strom Teil 1 Kap. 2 and the IFTSTA
/// Gesamtvorgang leg that closes them. An inbound order is acknowledged with an
/// APERAK within 45 minutes and answered with a UTILMD within 3 / 5 / 7 / 1
/// Werktagen; on a 55042 the Zuordnung then follows the Gesamtvorgang report.
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<WimDeviceChangeWorkflow>(
///     tenant_id,
///     WorkflowId::new("wim-device-change", "FV2025-10-01"),
/// );
/// ```
pub struct WimDeviceChangeWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// Each window belongs to one waiting state — the table on
/// [`WimDeviceChangeWorkflow::on_deadline`]. Once the process leaves it, the
/// window is discharged, and a firing on the healthy path does nothing. A
/// lapsed window does not lapse twice.
fn window_open(label: &str, state: &DeviceChangeState) -> bool {
    use DeviceChangeState as S;
    match label {
        commissioning::WINDOW_LABEL => {
            matches!(state, S::GmsbCommissioning(CommissioningState::Open(_)))
        }
        ANTWORT_FRIST_WINDOW_LABEL => {
            matches!(
                state,
                S::Initiated(_) | S::ValidationPassed(_) | S::AperakSent(_)
            )
        }
        AUFTRAG_ANTWORT_WINDOW_LABEL => matches!(state, S::AuftragGesendet(_)),
        GESAMTVORGANG_MELDUNG_WINDOW_LABEL => matches!(state, S::AuftragBestaetigt(_)),
        GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL => matches!(state, S::AntwortGesendet(_)),
        ZUORDNUNG_ANTWORT_WINDOW_LABEL => matches!(state, S::GesamtvorgangGemeldet(_)),
        _ => false,
    }
}

impl Workflow for WimDeviceChangeWorkflow {
    type State = DeviceChangeState;
    type Event = DeviceChangeEvent;
    type Command = DeviceChangeCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[
        commissioning::WINDOW_LABEL,
        ANTWORT_FRIST_WINDOW_LABEL,
        AUFTRAG_ANTWORT_WINDOW_LABEL,
        GESAMTVORGANG_MELDUNG_WINDOW_LABEL,
        GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL,
        ZUORDNUNG_ANTWORT_WINDOW_LABEL,
    ];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    /// The APERAK of an order that passed validation is the operator's to
    /// decide (`DispatchAperak`), after the receipt.
    const APERAK_AFTER_RECEIPT: bool = true;

    /// Deadline compensation for the windows this workflow arms.
    ///
    /// | Label | Open while | Frist | Lapse |
    /// |---|---|---|---|
    /// | [`ANTWORT_FRIST_WINDOW_LABEL`] | `Initiated` / `ValidationPassed` / `AperakSent` | 3 / 5 / 7 / 1 WT per PID | `FristAbgelaufen` |
    /// | [`AUFTRAG_ANTWORT_WINDOW_LABEL`] | `AuftragGesendet` | the counterparty's, same numbers | `FristAbgelaufen` |
    /// | [`GESAMTVORGANG_MELDUNG_WINDOW_LABEL`] | `AuftragBestaetigt` | 10 WT nach dem bestätigten Zuordnungsbeginn | `FristAbgelaufen` |
    /// | [`GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL`] | `AntwortGesendet` | the MSBN's 10 WT | IFTSTA 21013 to the MSBN, then `Rejected` — „Der MSBA bleibt der einzelnen Messlokation zugeordnet" (Kap. 2.3.2 Nr. 16) |
    /// | [`ZUORDNUNG_ANTWORT_WINDOW_LABEL`] | `GesamtvorgangGemeldet` | 1 WT | `FristAbgelaufen` |
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| DeviceChangeCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            DeviceChangeState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            DeviceChangeEvent::Commissioning(event) => {
                let current = match state {
                    DeviceChangeState::GmsbCommissioning(current) => current,
                    DeviceChangeState::AntwortGesendet(_)
                        if matches!(event, CommissioningEvent::Committed(_)) =>
                    {
                        CommissioningState::New
                    }
                    other => return other,
                };
                DeviceChangeState::GmsbCommissioning(WimCommissioningWorkflow::apply(
                    current, event,
                ))
            }
            DeviceChangeEvent::AuftragGesendet {
                melo_id,
                sender,
                receiver,
                process_date,
                message_ref,
                pruefidentifikator,
            } => DeviceChangeState::AuftragGesendet(DeviceChangeData {
                document_number: None,
                // An outbound order states its own Grund; the workflow carries
                // the default until the caller supplies one.
                transaktionsgrund: None,
                melo_id: melo_id.clone(),
                // On an outbound order this party is the sender; `incoming_msb`
                // and `grid_operator` are populated by PID direction so the
                // projection stays meaningful either way.
                incoming_msb: sender.clone(),
                grid_operator: receiver.clone(),
                device_id: DeviceId::new(""),
                device_category: None,
                document_date: process_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                message_ref: message_ref.clone(),
                vorgangsnummer: Some(message_ref.as_str().to_owned()),
                process_date: Some(process_date.clone()),
                bestaetigter_zuordnungsbeginn: None,
                gemeldeter_zuordnungsbeginn: None,
                // An outbound order is answered, not acknowledged, by this party.
                received_at: None,
                gesamtvorgang_referenz: None,
                informationsempfaenger: None,
            }),
            DeviceChangeEvent::AntwortEmpfangen {
                is_confirmed,
                reason,
                bestaetigter_termin,
                ..
            } => match state {
                DeviceChangeState::AuftragGesendet(mut data) => {
                    if *is_confirmed {
                        // A `Z01` Bestätigung moves the date; everything
                        // downstream measures against what the NB confirmed,
                        // not against what we asked for.
                        data.bestaetigter_zuordnungsbeginn
                            .clone_from(bestaetigter_termin);
                        DeviceChangeState::AuftragBestaetigt(data)
                    } else {
                        DeviceChangeState::Rejected {
                            reason: reason
                                .clone()
                                .unwrap_or_else(|| "Auftrag vom Marktpartner abgelehnt".to_owned()),
                        }
                    }
                }
                other => other,
            },
            DeviceChangeEvent::Initiated {
                melo_id,
                document_number,
                incoming_msb,
                grid_operator,
                device_id,
                device_category,
                document_date,
                message_ref,
                pruefidentifikator,
                vorgangsnummer,
                process_date,
                transaktionsgrund,
                received_at,
            } => DeviceChangeState::Initiated(DeviceChangeData {
                document_number: document_number.clone(),
                transaktionsgrund: transaktionsgrund.clone(),
                melo_id: melo_id.clone(),
                incoming_msb: incoming_msb.clone(),
                grid_operator: grid_operator.clone(),
                device_id: device_id.clone(),
                device_category: device_category.clone(),
                document_date: document_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                message_ref: message_ref.clone(),
                vorgangsnummer: vorgangsnummer.clone(),
                process_date: process_date.clone(),
                bestaetigter_zuordnungsbeginn: None,
                gemeldeter_zuordnungsbeginn: None,
                received_at: *received_at,
                gesamtvorgang_referenz: None,
                informationsempfaenger: None,
            }),
            DeviceChangeEvent::ValidationPassed { .. } => {
                if let DeviceChangeState::Initiated(data) = state {
                    DeviceChangeState::ValidationPassed(data)
                } else {
                    state
                }
            }
            DeviceChangeEvent::MesslokationBenannt { melo_id } => match state {
                DeviceChangeState::ValidationPassed(mut data) => {
                    data.melo_id = melo_id.clone();
                    DeviceChangeState::ValidationPassed(data)
                }
                DeviceChangeState::AperakSent(mut data) => {
                    data.melo_id = melo_id.clone();
                    DeviceChangeState::AperakSent(data)
                }
                _ => state,
            },
            DeviceChangeEvent::AperakDispatched { positive, .. } => match state {
                DeviceChangeState::ValidationPassed(data) => {
                    if *positive {
                        DeviceChangeState::AperakSent(data)
                    } else {
                        DeviceChangeState::Rejected {
                            reason: "negative APERAK".to_owned(),
                        }
                    }
                }
                _ => state,
            },
            DeviceChangeEvent::AntwortGesendet {
                bestaetigt,
                abweichender_termin,
                ..
            } => match state {
                DeviceChangeState::ValidationPassed(mut data)
                | DeviceChangeState::AperakSent(mut data) => {
                    if *bestaetigt {
                        data.bestaetigter_zuordnungsbeginn = abweichender_termin
                            .clone()
                            .or_else(|| data.process_date.clone());
                        DeviceChangeState::AntwortGesendet(data)
                    } else {
                        // An Ablehnung is terminal for us: the counterparty
                        // must start a new Vorgang, and nothing further is
                        // owed on this one.
                        DeviceChangeState::Rejected {
                            reason: "Ablehnung versendet".to_owned(),
                        }
                    }
                }
                other => other,
            },
            DeviceChangeEvent::InformationsempfaengerErmittelt { empfaenger } => match state {
                DeviceChangeState::AntwortGesendet(mut data) => {
                    data.informationsempfaenger = Some(empfaenger.clone());
                    DeviceChangeState::AntwortGesendet(data)
                }
                other => other,
            },
            DeviceChangeEvent::GesamtvorgangGemeldet {
                erfolgreich,
                zuordnungsbeginn,
                referenz,
                ..
            } => match state {
                DeviceChangeState::AntwortGesendet(mut data)
                | DeviceChangeState::AuftragBestaetigt(mut data) => {
                    if referenz.is_some() {
                        data.gesamtvorgang_referenz.clone_from(referenz);
                    }
                    if *erfolgreich {
                        data.gemeldeter_zuordnungsbeginn
                            .clone_from(zuordnungsbeginn);
                        DeviceChangeState::GesamtvorgangGemeldet(data)
                    } else {
                        // „Bei Mitteilung des Scheiterns des Gesamtvorgangs
                        // bleibt der MSBA der einzelnen Messlokation zugeordnet."
                        DeviceChangeState::Rejected {
                            reason: "Gesamtvorgang gescheitert — der MSBA bleibt zugeordnet"
                                .to_owned(),
                        }
                    }
                }
                other => other,
            },
            DeviceChangeEvent::ZuordnungEntschieden { zugeordnet, .. } => match state {
                // A 21013: no report arrived, and „Der MSBA bleibt der
                // einzelnen Messlokation zugeordnet" (Kap. 2.3.2 Nr. 16).
                DeviceChangeState::AuftragBestaetigt(_) if !*zugeordnet => {
                    DeviceChangeState::Rejected {
                        reason: "Gesamtvorgang ausgeblieben — der MSBA bleibt zugeordnet"
                            .to_owned(),
                    }
                }
                DeviceChangeState::GesamtvorgangGemeldet(data) => {
                    if *zugeordnet {
                        DeviceChangeState::Completed(data)
                    } else {
                        DeviceChangeState::Rejected {
                            reason: "Zuordnung nicht erfolgt — der MSBA bleibt zugeordnet"
                                .to_owned(),
                        }
                    }
                }
                other => other,
            },
            DeviceChangeEvent::Completed { device_id } => match state {
                DeviceChangeState::AperakSent(mut data)
                | DeviceChangeState::AntwortGesendet(mut data)
                | DeviceChangeState::GesamtvorgangGemeldet(mut data)
                | DeviceChangeState::AuftragBestaetigt(mut data) => {
                    data.device_id = device_id.clone();
                    DeviceChangeState::Completed(data)
                }
                other => other,
            },
            DeviceChangeEvent::Rejected { reason } => DeviceChangeState::Rejected {
                reason: reason.clone(),
            },
            DeviceChangeEvent::DeadlineExpired { label, .. } => match state {
                DeviceChangeState::New
                | DeviceChangeState::Completed(_)
                | DeviceChangeState::Rejected { .. } => state,
                _ => DeviceChangeState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                },
            },

            DeviceChangeEvent::InformationEmpfangen {
                pid,
                status:
                    Some(StatusNotice {
                        removal: Some(notice),
                        ..
                    }),
                ..
            } if pid.as_u32() == 21_036 => DeviceChangeState::RemovalRecorded(notice.clone()),
            DeviceChangeEvent::InformationEmpfangen { .. } => DeviceChangeState::NoticeRecorded,
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A lapsed window changes nothing about what the process accepts; only
        // the timeout itself asks about the lapse.
        let lapsed = state;
        let state = state.offen();
        match command {
            DeviceChangeCommand::InitiateDeviceChange {
                pid,
                sender,
                receiver,
                melo_id,
                process_date,
                message_ref,
                angaben,
            } => {
                if !matches!(state, DeviceChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                if !DEVICE_CHANGE_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a WiM MSB-Wechsel PID (55039, 55042, 55051, 55168), got {pid}",
                    )));
                }

                let grund = angaben
                    .transaktionsgrund
                    .unwrap_or_else(|| TRANSAKTIONSGRUND_WECHSEL.to_owned());
                let gruende = transaktionsgruende(pid.as_u32());
                if !gruende.contains(&grund.as_str()) {
                    return Err(WorkflowError::rejected(format!(
                        "Transaktionsgrund {grund:?} is not published for PID {pid} (expected \
                         one of {gruende:?})"
                    )));
                }
                if angaben.naechstmoeglich && !matches!(pid.as_u32(), 55_039 | 44_039) {
                    return Err(WorkflowError::rejected(format!(
                        "only a Kündigung MSB (55039/44039) names the nächstmöglicher Termin, \
                         not {pid}"
                    )));
                }

                if angaben.beauftragung && !matches!(pid.as_u32(), 55_042 | 44_042) {
                    return Err(WorkflowError::rejected(format!(
                        "only an Anmeldung MSB (55042/44042) states the Beauftragung, not {pid}"
                    )));
                }

                check_record_names(&angaben.stammdaten, &melo_id)?;

                // A Gas Anmeldung for an Einzug in Neuanlage names no
                // Messlokation: its address identifies it (UTILMD AHB Gas 1.2
                // Kap. 6.2, S. 248, `[78]`).
                let ohne_lokation = pid.as_u32() == 44_042 && grund == "E02";
                let dtm_qualifier = if angaben.naechstmoeglich {
                    Some("471")
                } else if ist_aufhebung(&grund) {
                    Some("92")
                } else {
                    None
                };
                let outbox = PendingOutbox::typed(
                    receiver.as_str(),
                    &UtilmdPayload {
                        transaktionsgrund: Some(grund),
                        beauftragung: angaben.beauftragung,
                        dtm_qualifier: dtm_qualifier.map(str::to_owned),
                        stammdaten: angaben.stammdaten,
                        pid: pid.as_u32(),
                        sender: sender.as_str().to_owned(),
                        receiver: Some(receiver.as_str().to_owned()),
                        melo: (!ohne_lokation).then(|| melo_id.as_str().to_owned()),
                        process_date: Some(process_date.clone()),
                        vorgangsnummer: Some(message_ref.as_str().to_owned()),
                        message_ref: Some(message_ref.as_str().to_owned()),
                        ..Default::default()
                    },
                )
                .caused_by(0);

                let event = DeviceChangeEvent::AuftragGesendet {
                    melo_id,
                    sender,
                    receiver,
                    process_date,
                    message_ref,
                    pruefidentifikator: pid,
                };
                Ok(WorkflowOutput::with_outbox(vec![event], vec![outbox]))
            }

            DeviceChangeCommand::ReceiveAntwort {
                pid,
                sender,
                message_ref,
                reason,
                bestaetigter_termin,
            } => {
                let DeviceChangeState::AuftragGesendet(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AuftragGesendet",
                        state.status_str(),
                    ));
                };

                let Some((request_pid, is_confirmed)) = antwort_pid_meaning(pid.as_u32()) else {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a WiM MSB-Wechsel Antwort (expected one of \
                         55040, 55041, 55043, 55044, 55052, 55053, 55169, 55170)",
                    )));
                };

                // The answer must belong to the order we actually sent. Without this
                // check a 55043 (Anmeldung confirmed) could silently close a 55039
                // (Kündigung) order and the audit trail would claim the wrong process
                // completed.
                if request_pid != data.pruefidentifikator.as_u32() {
                    return Err(WorkflowError::rejected(format!(
                        "Antwort PID {pid} answers request {request_pid}, but this process \
                         sent {}",
                        data.pruefidentifikator,
                    )));
                }

                if sender != data.grid_operator {
                    return Err(WorkflowError::rejected(
                        "answer sender differs from the original recipient",
                    ));
                }
                // UTILMD AHB Strom 2.2 pp. 676–677 and Gas 1.2 p. 247 require DTM+76 on the confirmation.
                if is_confirmed
                    && matches!(request_pid, 55_042 | 44_042)
                    && bestaetigter_termin
                        .as_deref()
                        .and_then(crate::parse_yyyymmdd)
                        .is_none()
                {
                    return Err(WorkflowError::rejected(
                        "MSB assignment confirmation requires its own planned start date",
                    ));
                }

                // A Bestätigung on an Anmeldung opens the Gesamtvorgang leg:
                // Kap. 2.3.2 Nr. 7 gives us 10 Werktage from the confirmed
                // Zuordnungsbeginn to report its outcome, and until we do the
                // MSBA stays assigned.
                let events = vec![DeviceChangeEvent::AntwortEmpfangen {
                    pruefidentifikator: pid,
                    sender,
                    message_ref,
                    is_confirmed,
                    reason,
                    bestaetigter_termin: bestaetigter_termin.clone(),
                }];
                if is_confirmed && request_pid == 55_042 {
                    let anchor = bestaetigter_termin.as_deref();
                    let deadline =
                        gesamtvorgang_deadline(GESAMTVORGANG_MELDUNG_WINDOW_LABEL, anchor)?;
                    Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        vec![],
                        vec![deadline],
                    ))
                } else {
                    Ok(events.into())
                }
            }

            DeviceChangeCommand::ReceiveRestOrder {
                tx_id,
                sender_mp_id,
                melo_id,
                device_category,
                process_date,
            } => {
                if !matches!(state, DeviceChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                // PID 55042 (WiM MSB Anmeldung Strom) is the canonical EDIFACT process
                // identifier for iMSys Universalbestellprozess Anmeldung regardless of
                // transport channel.  REST (API-Webdienste Strom) and EDIFACT (UTILMD)
                // both initiate the same underlying MaKo process; 55042 keeps the audit
                // trail consistent and avoids phantom PIDs in the event store.
                let pid = Pruefidentifikator::new(55_042).map_err(|e| {
                    WorkflowError::rejected(format!(
                        "constant PID 55042 (WiM Anmeldung MSB) invalid: {e}"
                    ))
                })?;
                // REST orders carry no EDIFACT device ID; use the tx_id as a
                // provisional placeholder until the MSB assigns a device EIC.
                let device_id = DeviceId::new(&*tx_id);
                let message_ref = MessageRef::new(&*tx_id);
                Ok(vec![
                    DeviceChangeEvent::Initiated {
                        melo_id,
                        document_number: None,
                        incoming_msb: sender_mp_id,
                        grid_operator: MarktpartnerCode::new(""),
                        device_id,
                        device_category: Some(device_category),
                        document_date: process_date.to_string(),
                        message_ref: message_ref.clone(),
                        pruefidentifikator: pid,
                        // Nor a Transaktionsgrund: the API-Webdienste payload
                        // has no field for `SG4 STS+7`, so the render-time
                        // default applies.
                        transaktionsgrund: None,
                        received_at: None,
                        // The REST channel carries no EDIFACT Vorgangsnummer;
                        // the transaction id is what the counterparty echoes.
                        vorgangsnummer: Some(tx_id.clone()),
                        process_date: Some(process_date.to_string()),
                    },
                    // REST-sourced orders are structurally valid by definition
                    // (the HTTP layer validated the JSON payload); emit
                    // ValidationPassed immediately.
                    DeviceChangeEvent::ValidationPassed { message_ref },
                ]
                .into())
            }

            DeviceChangeCommand::ReceiveUtilmd {
                document_number,
                pid,
                transaktionsgrund,
                sender,
                receiver,
                melo_id,
                device_id,
                document_date,
                message_ref,
                vorgangsnummer,
                process_date,
                validation_passed,
                validation_errors,
                received_at,
                naechstmoeglich,
                beauftragung,
            } => {
                let valid = |s: &str| !s.trim().is_empty() && s.chars().count() <= 35;
                if validation_passed
                    && (!valid(&document_number) || !vorgangsnummer.as_deref().is_some_and(valid))
                {
                    return Err(WorkflowError::rejected(
                        "a valid UTILMD needs its BGM document number and IDE transaction",
                    ));
                }
                if !matches!(state, DeviceChangeState::New) {
                    if matches!(pid.as_u32(), 55168 | 44168) && validation_passed {
                        let same = match state {
                            DeviceChangeState::GmsbCommissioning(duty) => {
                                duty.commitment().is_some_and(|c| {
                                    c.document == document_number
                                        && wim_sparte(pid.as_u32()) == Some(c.sector)
                                        && c.nb == sender
                                        && c.gmsb == receiver
                                        && c.melo == melo_id
                                        && Some(c.transaction.as_str()) == vorgangsnummer.as_deref()
                                        && Some(c.assignment_end)
                                            == process_date
                                                .as_deref()
                                                .and_then(crate::parse_yyyymmdd)
                                })
                            }
                            DeviceChangeState::Initiated(d)
                            | DeviceChangeState::ValidationPassed(d)
                            | DeviceChangeState::AperakSent(d)
                            | DeviceChangeState::AntwortGesendet(d) => {
                                d.pruefidentifikator == pid
                                    && d.document_number.as_deref()
                                        == Some(document_number.as_str())
                                    && d.incoming_msb == sender
                                    && d.grid_operator == receiver
                                    && d.melo_id == melo_id
                                    && d.vorgangsnummer == vorgangsnummer
                                    && d.process_date == process_date
                                    && d.transaktionsgrund == transaktionsgrund
                            }
                            _ => false,
                        };
                        if same {
                            return Ok(vec![].into());
                        }
                    }
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                // PID guard: reject any PID not in the WiM MSB-Wechsel family.
                // `WimModule` registers exactly `DEVICE_CHANGE_PIDS`; this guard
                // is defence-in-depth for direct callers.
                if wim_sparte(pid.as_u32()).is_none() {
                    return Err(WorkflowError::rejected(format!(
                        "PID {} is not a WiM Messstellenbetrieb PID (expected one of {DEVICE_CHANGE_PIDS:?})",
                        pid.as_u32()
                    )));
                }
                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();

                // Every order of the family is somebody's decision: the NB
                // answers an Anmeldung and an Ende, the MSB a Kündigung and a
                // Verpflichtungsanfrage (BK6-24-174 Anlage 2a Kap. 2.2–2.4).
                let decision = validation_passed.then(|| {
                    let code = pid.as_u32();
                    let gas = wim_sparte(code) == Some(Sparte::Gas);
                    PendingOutbox::new(
                        "ProcessInitiated",
                        "",
                        serde_json::json!({
                            "pid": code, "melo_id": melo_id, "vorgangsnummer": vorgangsnummer,
                            "document_number": document_number,
                            "process_date": process_date, "own_mp_id": receiver,
                            "own_role": if matches!(code % 1000, 42 | 51) { "NB" } else { "MSB" },
                            "partner_mp_id": sender, "answer_context": "owed",
                            "sparte": if gas { "GAS" } else { "STROM" },
                            "transaktionsgrund": transaktionsgrund,
                            "naechstmoeglicher_termin": naechstmoeglich,
                            "beauftragung": beauftragung,
                            "geraetenummer":
                                (!device_id.as_str().is_empty()).then(|| device_id.as_str()),
                        }),
                    )
                    .caused_by(0)
                });
                let mut events = vec![DeviceChangeEvent::Initiated {
                    document_number: Some(document_number),
                    melo_id,
                    incoming_msb: sender,
                    grid_operator: receiver,
                    device_id,
                    device_category: None,
                    document_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    vorgangsnummer,
                    process_date,
                    transaktionsgrund,
                    received_at: Some(received_at),
                }];
                if validation_passed {
                    events.push(DeviceChangeEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    // The APERAK is dispatched by the ERP, never auto-emitted here:
                    // DispatchAperak is the single decision point for both the
                    // positive (BGM+312) and the negative (BGM+313) one.
                    //
                    // Deadlines registered atomically with the events:
                    //   1. Strom only: the APERAK *sending* deadline (APERAK AHB
                    //      1.1 Kap. 2.4.1) — 45 min, a Saturday arrival = Sunday
                    //      noon — retired when the Anerkennungsmeldung goes out.
                    //      Gas sends no APERAK for a processable message (Kap. 2.3),
                    //      so a Gas window here could only fire.
                    //   2. The *business answer* deadline — Bestätigung or Ablehnung.
                    //      Sized per PID (3 / 5 / 7 / 1 WT), never flat: see
                    //      `antwort_frist_werktage`. The PID guard above already
                    //      rejected anything outside the family, so the lookup
                    //      cannot fail here.
                    let frist_wt = antwort_frist_werktage(pid.as_u32())
                        .expect("PID guard above restricts this to the MSB-Wechsel family");
                    let process_dl = PendingDeadline::new(
                        ANTWORT_FRIST_WINDOW_LABEL,
                        deadline_at_werktage(received_at, frist_wt, HolidayCalendar::BdewMaKo),
                    );
                    Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        decision.into_iter().collect(),
                        vec![process_dl],
                    ))
                } else {
                    let reason = validation_errors.join("; ");
                    events.push(DeviceChangeEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 — mandatory per APERAK AHB 1.1 Kap. 2.1.1. The
                    // ingest door opens its delivery window beside it.
                    let outbox = vec![
                        PendingOutbox::aperak_fehler(
                            receiver_gln.as_str(),
                            sender_mp_id.as_str(),
                            message_ref.as_str(),
                            mako_engine::erc::codes::Z29,
                            reason,
                        )
                        .caused_by(0),
                    ];
                    Ok(WorkflowOutput::with_outbox(events, outbox))
                }
            }

            DeviceChangeCommand::DispatchAperak { positive, reason } => {
                let data = match state {
                    DeviceChangeState::ValidationPassed(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "ValidationPassed",
                            state.status_str(),
                        ));
                    }
                };
                if data.device_category.is_some() {
                    return Err(WorkflowError::rejected(
                        "a REST order cannot receive an APERAK",
                    ));
                }
                // The APERAK is the **technical** acknowledgement and decides
                // nothing about the business case; the Bestätigung/Ablehnung is
                // `DispatchAntwort`, on its own 3/5/7/1-Werktage clock.
                //
                //   positive = true  → BGM+312 Anerkennungsmeldung
                //   positive = false → BGM+313 Verarbeitbarkeitsfehlermeldung
                //
                // **Only Strom has both.** In Gas the APERAK reports
                // „ausschließlich" errors (APERAK AHB 1.1 Kap. 2.3): a processable
                // message is acknowledged by the Frist lapsing in silence. The
                // decision is still recorded — the ERP made one — but the entry
                // carries `suppress_wire` so nothing reaches the wire.
                let sparte = wim_sparte(data.pruefidentifikator.as_u32()).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "PID {} is not a WiM Messstellenbetrieb PID",
                        data.pruefidentifikator
                    ))
                })?;
                // `sender` = grid_operator: the answering party sends the APERAK
                // back to the party that sent the order, naming that order.
                let from = data.grid_operator.as_str();
                let to = data.incoming_msb.as_str();
                let orig = data.message_ref.as_str();
                let aperak = if positive {
                    let ok = AperakPayload::anerkennung(from, to, orig);
                    if mako_fristen::aperak_hat_anerkennungsmeldung(sparte == Sparte::Gas) {
                        ok
                    } else {
                        ok.off_the_wire()
                    }
                } else {
                    // The Fehlermeldung says what could not be processed
                    // (`FTX+ABO`); the ERP decided it and must say why.
                    let why = reason.clone().ok_or_else(|| {
                        WorkflowError::validation(
                            "a Verarbeitbarkeitsfehlermeldung needs its reason (FTX+ABO)",
                        )
                    })?;
                    AperakPayload::fehler(from, to, orig, mako_engine::erc::codes::Z29, why)
                };
                let outbox_entry = PendingOutbox::typed(to, &aperak).caused_by(0);
                // The ingest door opened the Strom APERAK window on receipt. It
                // opened no Gas one — a processable Gas message is acknowledged
                // by silence — so a Verarbeitbarkeitsfehlermeldung decided only
                // now opens its window here, anchored on the order's arrival
                // (APERAK AHB 1.1 Kap. 2.3.1).
                let window: Vec<PendingDeadline> = data
                    .received_at
                    .filter(|_| sparte == Sparte::Gas && !positive)
                    .map(|received_at| {
                        gas_aperak_deadline(data.pruefidentifikator.as_u32(), received_at)
                    })
                    .into_iter()
                    .collect();
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![DeviceChangeEvent::AperakDispatched { positive, reason }],
                    vec![outbox_entry],
                    window,
                ))
            }

            DeviceChangeCommand::DispatchAntwort {
                messlokation,
                bestaetigt,
                antwort_code,
                bemerkung,
                abweichender_termin,
                closure_includes_malo,
                vertragsbindung,
                stammdaten,
            } => handle_answer(
                state,
                messlokation,
                bestaetigt,
                &antwort_code,
                bemerkung,
                abweichender_termin,
                stammdaten,
                closure_includes_malo,
                vertragsbindung,
            ),
            DeviceChangeCommand::RecordEquipmentStart {
                child,
                request,
                received_at,
            } => handle_equipment(
                state,
                CommissioningCommand::RecordStart {
                    child,
                    request,
                    received_at,
                },
            ),
            // ── Mitteilung über Gesamtvorgang (Kap. 2.3.2 Nr. 7/8) ──────────
            DeviceChangeCommand::MeldeGesamtvorgang {
                document_id,
                erfolgreich,
                zuordnungsbeginn,
            } => {
                if document_id.trim().is_empty() || document_id.chars().count() > 35 {
                    return Err(WorkflowError::rejected(
                        "BGM document ID must be 1–35 characters",
                    ));
                }

                let DeviceChangeState::AuftragBestaetigt(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AuftragBestaetigt",
                        state.status_str(),
                    ));
                };
                if !matches!(data.pruefidentifikator.as_u32(), 55_042 | 44_042) {
                    return Err(WorkflowError::rejected(format!(
                        "the Gesamtvorgang belongs to the Beginn Messstellenbetrieb \
                         (55042 Strom / 44042 Gas); this process is {}",
                        data.pruefidentifikator
                    )));
                }

                let mut payload = IftstaPayload {
                    pid: if erfolgreich {
                        GESAMTVORGANG_ERFOLG_PID
                    } else {
                        GESAMTVORGANG_SCHEITERN_PID
                    },
                    document_id: Some(document_id.clone()),
                    sender: Some(data.incoming_msb.as_str().to_owned()),
                    receiver: Some(data.grid_operator.as_str().to_owned()),
                    melo: Some(data.melo_id.as_str().to_owned()),
                    // The takeover day on 21010's `DTM+293` begins at the
                    // Sparte's own boundary.
                    sparte: wim_sparte(data.pruefidentifikator.as_u32()),
                    ..Default::default()
                };

                if erfolgreich {
                    let Some(ref beginn) = zuordnungsbeginn else {
                        return Err(WorkflowError::rejected(
                            "an erfolgreicher Gesamtvorgang must name the Zuordnungsbeginn \
                             (SG15 DTM+2380) — it is the date the NB assigns from"
                                .to_owned(),
                        ));
                    };
                    check_realisierungskorridor(
                        beginn,
                        data.bestaetigter_zuordnungsbeginn.as_deref(),
                    )?;
                    payload.zuordnungsbeginn = Some(beginn.clone());
                }

                let message_ref = data.message_ref.clone();
                Ok(WorkflowOutput::with_outbox(
                    vec![DeviceChangeEvent::GesamtvorgangGemeldet {
                        erfolgreich,
                        zuordnungsbeginn,
                        outbound: true,
                        message_ref,
                        fristverletzung: None,
                        referenz: Some(IftstaReferenz {
                            dokumentennummer: document_id,
                            vorgangsnummer: "1".into(),
                        }),
                    }],
                    vec![PendingOutbox::typed(data.grid_operator.as_str(), &payload).caused_by(0)],
                ))
            }

            DeviceChangeCommand::ReceiveGesamtvorgang {
                pid,
                zuordnungsbeginn,
                referenz,
                message_ref,
                received_at,
            } => {
                let DeviceChangeState::AntwortGesendet(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.status_str(),
                    ));
                };
                let erfolgreich = match pid.as_u32() {
                    GESAMTVORGANG_ERFOLG_PID => true,
                    GESAMTVORGANG_SCHEITERN_PID => false,
                    other => {
                        return Err(WorkflowError::rejected(format!(
                            "PID {other} is not a Gesamtvorgang report (expected \
                             {GESAMTVORGANG_ERFOLG_PID} erfolgreich or \
                             {GESAMTVORGANG_SCHEITERN_PID} gescheitert)"
                        )));
                    }
                };
                // Kap. 2.3.2 Nr. 7 — „spätester ÜT ist der 10. WT nach dem in
                // Nr. 2 vom NB bestätigten Zuordnungsbeginn".
                let fristverletzung = gesamtvorgang_fristverletzung(
                    mako_fristen::vorlauf::vorlauf("wim.mitteilung-gesamtvorgang"),
                    received_at,
                    data.bestaetigter_zuordnungsbeginn.as_deref(),
                );
                let events = vec![DeviceChangeEvent::GesamtvorgangGemeldet {
                    erfolgreich,
                    zuordnungsbeginn,
                    outbound: false,
                    message_ref,
                    fristverletzung,
                    referenz,
                }];
                if erfolgreich {
                    // Kap. 2.3.2 Nr. 8 — „Unverzüglich, jedoch spätester ÜT ist
                    // der 1. WT nach dem ÜT von Nr. 7." The ÜT of Nr. 7 is when
                    // this IFTSTA arrived, which the command carries; reading
                    // the clock here would anchor a regulatory Frist to
                    // whenever `handle` happened to run. The window is the
                    // 21010 row of `mako_fristen::antwort`.
                    let due = mako_fristen::antwort::antwort_deadline(
                        GESAMTVORGANG_ERFOLG_PID,
                        received_at,
                    )
                    .ok_or_else(|| {
                        WorkflowError::rejected(format!(
                            "mako_fristen::antwort publishes no window for \
                             {GESAMTVORGANG_ERFOLG_PID}"
                        ))
                    })?;
                    Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        vec![],
                        vec![PendingDeadline::new(ZUORDNUNG_ANTWORT_WINDOW_LABEL, due)],
                    ))
                } else {
                    Ok(events.into())
                }
            }

            DeviceChangeCommand::DispatchZuordnung { zugeordnet } => {
                let DeviceChangeState::GesamtvorgangGemeldet(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "GesamtvorgangGemeldet",
                        state.status_str(),
                    ));
                };
                let sparte = wim_sparte(data.pruefidentifikator.as_u32()).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "PID {} is not a WiM Messstellenbetrieb PID",
                        data.pruefidentifikator
                    ))
                })?;
                let pid = if zugeordnet {
                    ZUORDNUNG_ERFOLG_PID
                } else {
                    ZUORDNUNG_SCHEITERN_PID
                };
                // `RFF+ACW` / `RFF+ADY` — Muss on 21011 and 21012: the answer
                // names the report it answers (IFTSTA AHB 2.1 Kap. 6.2).
                let Some(ref referenz) = data.gesamtvorgang_referenz else {
                    return Err(WorkflowError::rejected(
                        "the Zuordnungsantwort must name the Gesamtvorgang report it answers \
                         (RFF+ACW / RFF+ADY), and none was recorded with its BGM and CNI"
                            .to_owned(),
                    ));
                };
                let mut payload = IftstaPayload {
                    pid,
                    sender: Some(data.grid_operator.as_str().to_owned()),
                    receiver: Some(data.incoming_msb.as_str().to_owned()),
                    melo: Some(data.melo_id.as_str().to_owned()),
                    sparte: Some(sparte),
                    referenz_nachricht: Some(referenz.dokumentennummer.clone()),
                    referenz_vorgang: Some(referenz.vorgangsnummer.clone()),
                    ..Default::default()
                };
                if !zugeordnet {
                    // `Z66` „MSB-Scheitermeldung liegt vor" — the one code
                    // `E_0232` / `E_2003` publish, under `S_0057` / `G_0055`.
                    let tree = match sparte {
                        Sparte::Strom => mako_pruefung::codes::EBD_GESAMTVORGANG,
                        Sparte::Gas => mako_pruefung::codes::EBD_GESAMTVORGANG_GAS,
                    };
                    payload.antwort_code = Some("Z66".to_owned());
                    payload.antwort_codeliste = Some(
                        mako_pruefung::codes::wire_codeliste(
                            tree,
                            mako_pruefung::codes::Cluster::Ablehnung,
                        )
                        .unwrap_or(tree)
                        .to_owned(),
                    );
                }
                if zugeordnet {
                    let Some(ref beginn) = data.gemeldeter_zuordnungsbeginn else {
                        return Err(WorkflowError::rejected(
                            "the Zuordnung needs the Zuordnungsbeginn the MSBN reported — \
                             without it there is no date to assign from"
                                .to_owned(),
                        ));
                    };
                    check_realisierungskorridor(
                        beginn,
                        data.bestaetigter_zuordnungsbeginn.as_deref(),
                    )?;
                    payload.zuordnungsbeginn = Some(beginn.clone());
                }
                let mut outbox = Vec::new();
                if zugeordnet {
                    outbox.push(
                        PendingOutbox::typed(data.incoming_msb.as_str(), &payload).caused_by(0),
                    );
                } else {
                    // The 21011 is „NB an MSBN / MSBA / LF": the MSBN gets the
                    // answer (Kap. 2.3.2 Nr. 8), the MSBA (Nr. 14) and the LF
                    // (Nr. 15) the Information über das Scheitern der
                    // Zuordnung, each the same message. A party nobody
                    // resolved is escalated by name, never skipped.
                    let empfaenger = data.informationsempfaenger.clone().unwrap_or_default();
                    for (rolle, nr, mp_id) in [
                        ("MSBN", 8, Some(data.incoming_msb.clone())),
                        ("MSBA", 14, empfaenger.msba),
                        ("LF", 15, empfaenger.lf),
                    ] {
                        match mp_id {
                            Some(mp_id) => {
                                let p = IftstaPayload {
                                    receiver: Some(mp_id.as_str().to_owned()),
                                    ..payload.clone()
                                };
                                outbox.push(PendingOutbox::typed(mp_id.as_str(), &p).caused_by(0));
                            }
                            None => outbox.push(
                                PendingOutbox::new(
                                    mako_engine::outbox::PROCESS_FAILED,
                                    "",
                                    serde_json::json!({
                                        "pid":    ZUORDNUNG_SCHEITERN_PID,
                                        "reason": format!(
                                            "IFTSTA 21011 an den {rolle} nicht versandt: kein \
                                             {rolle} zur Messlokation {} ermittelt (WiM Teil 1 \
                                             Kap. 2.3.2 Nr. {nr})",
                                            data.melo_id.as_str(),
                                        ),
                                        "undelivered_message_type": "IFTSTA",
                                        "recipient_role": rolle,
                                    }),
                                )
                                .caused_by(0),
                            ),
                        }
                    }
                }
                // A confirmed Zuordnung is a market-data fact, not just a
                // message: `marktd` derives the per-Messlokation MSB timeline
                // from this event (`derive_msb_zuordnung`), which is why it
                // carries the MeLo, the MSB and the date rather than only the
                // process UUID.
                if zugeordnet {
                    outbox.push(
                        PendingOutbox::new(
                            "ProcessCompleted",
                            "",
                            serde_json::json!({
                                "pid":              pid,
                                "melo_id":          data.melo_id.as_str(),
                                "msb_mp_id":        data.incoming_msb.as_str(),
                                "zuordnungsbeginn": data.gemeldeter_zuordnungsbeginn,
                                // 00:00 in Strom, 06:00 in Gas — the Gastag
                                // boundary. `marktd` keys the timeline on the
                                // date; the hour is what tells a consumer which
                                // instant that date starts at.
                                "zuordnung_stunde": zuordnungs_stunde(sparte),
                                "sparte":           sparte,
                                "outcome":          "zugeordnet",
                            }),
                        )
                        .caused_by(0),
                    );
                }

                Ok(WorkflowOutput::with_outbox(
                    vec![DeviceChangeEvent::ZuordnungEntschieden {
                        pruefidentifikator: Pruefidentifikator::new(pid)
                            .map_err(WorkflowError::rejected)?,
                        zugeordnet,
                        zuordnungsbeginn: data.gemeldeter_zuordnungsbeginn.clone(),
                        outbound: true,
                        fristverletzung: None,
                    }],
                    outbox,
                ))
            }

            DeviceChangeCommand::RecordInformationsempfaenger { empfaenger } => {
                let DeviceChangeState::AntwortGesendet(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.status_str(),
                    ));
                };
                if !matches!(data.pruefidentifikator.as_u32(), 55_042 | 44_042) {
                    return Err(WorkflowError::rejected(format!(
                        "only a confirmed Beginn Messstellenbetrieb (55042 / 44042) can end in a \
                         21013; this process is {}",
                        data.pruefidentifikator
                    )));
                }
                Ok(vec![DeviceChangeEvent::InformationsempfaengerErmittelt { empfaenger }].into())
            }

            DeviceChangeCommand::ReceiveZuordnungsantwort {
                pid,
                zuordnungsbeginn,
                received_at,
            } => {
                let zugeordnet = match pid.as_u32() {
                    ZUORDNUNG_ERFOLG_PID => true,
                    ZUORDNUNG_SCHEITERN_PID | GESAMTVORGANG_AUSGEBLIEBEN_PID => false,
                    other => {
                        return Err(WorkflowError::rejected(format!(
                            "PID {other} is not a Zuordnungsantwort (expected \
                             {ZUORDNUNG_ERFOLG_PID}, {ZUORDNUNG_SCHEITERN_PID} or \
                             {GESAMTVORGANG_AUSGEBLIEBEN_PID})"
                        )));
                    }
                };
                // 21011/21012 answer a report the MSBN sent; 21013 says none
                // arrived, so it meets an MSBN that has reported nothing
                // (Kap. 2.3.2 Nr. 16).
                let fristverletzung = match state {
                    DeviceChangeState::GesamtvorgangGemeldet(data)
                        if pid.as_u32() != GESAMTVORGANG_AUSGEBLIEBEN_PID =>
                    {
                        if zugeordnet {
                            // WiM Teil 1 Kap. 2.3.2 Nr. 8, p. 29 assigns the MSBN
                            // from the date of the successful report in step 7.
                            let reported = data
                                .gemeldeter_zuordnungsbeginn
                                .as_deref()
                                .and_then(crate::parse_yyyymmdd);
                            if reported.is_none()
                                || reported
                                    != zuordnungsbeginn.as_deref().and_then(crate::parse_yyyymmdd)
                            {
                                return Err(WorkflowError::rejected(
                                    "the confirmed Zuordnung must name the date reported by the MSBN",
                                ));
                            }
                        }
                        None
                    }
                    DeviceChangeState::AuftragBestaetigt(data)
                        if pid.as_u32() == GESAMTVORGANG_AUSGEBLIEBEN_PID =>
                    {
                        // „Spätester ÜT ist der 11. WT nach dem in Nr. 2 vom NB
                        // bestätigten Zuordnungsbeginn."
                        gesamtvorgang_fristverletzung(
                            mako_fristen::vorlauf::vorlauf("wim.scheitern-gesamtvorgang"),
                            received_at,
                            data.bestaetigter_zuordnungsbeginn.as_deref(),
                        )
                    }
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            if pid.as_u32() == GESAMTVORGANG_AUSGEBLIEBEN_PID {
                                "AuftragBestaetigt"
                            } else {
                                "GesamtvorgangGemeldet"
                            },
                            state.status_str(),
                        ));
                    }
                };
                Ok(vec![DeviceChangeEvent::ZuordnungEntschieden {
                    pruefidentifikator: pid,
                    zugeordnet,
                    zuordnungsbeginn,
                    outbound: false,
                    fristverletzung,
                }]
                .into())
            }

            DeviceChangeCommand::Complete { device_id } => {
                // Reachable from both directions: `AntwortGesendet` closes an
                // inbound order we answered, `AuftragBestaetigt` an outbound
                // order the counterparty confirmed. `AperakSent` is *not* a
                // completion state — an acknowledged order whose business
                // answer never went out is exactly the failure this split
                // exists to make visible.
                if !matches!(
                    state,
                    DeviceChangeState::AntwortGesendet(_) | DeviceChangeState::AuftragBestaetigt(_)
                ) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet or AuftragBestaetigt",
                        state.status_str(),
                    ));
                }
                Ok(vec![DeviceChangeEvent::Completed { device_id }].into())
            }

            DeviceChangeCommand::TimeoutExpired { deadline_id, label }
                if label.as_ref() == commissioning::WINDOW_LABEL =>
            {
                handle_equipment(state, CommissioningCommand::Timeout(deadline_id))
            }
            DeviceChangeCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                if &*label == GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL
                    && let DeviceChangeState::AntwortGesendet(data) = state
                {
                    // The one lapse the Festlegung decides: „Es liegt nach
                    // maximaler Frist des Gesamtvorgangs … keine Meldung des
                    // MSBN beim NB vor. Der MSBA bleibt der einzelnen
                    // Messlokation zugeordnet." (Kap. 2.3.2 Nr. 16) — and the
                    // NB says so on IFTSTA 21013: to the MSBN (Nr. 16) and, in
                    // parallel, to the MSBA (Nr. 17) and the LF (Nr. 18). A
                    // party nobody resolved is escalated, never skipped.
                    let empfaenger = data.informationsempfaenger.clone().unwrap_or_default();
                    let mut outbox = Vec::new();
                    for (rolle, mp_id) in [
                        ("MSBN", Some(data.incoming_msb.clone())),
                        ("MSBA", empfaenger.msba),
                        ("LF", empfaenger.lf),
                    ] {
                        match mp_id {
                            Some(mp_id) => outbox.push(
                                PendingOutbox::typed(
                                    mp_id.as_str(),
                                    &IftstaPayload {
                                        pid: GESAMTVORGANG_AUSGEBLIEBEN_PID,
                                        sender: Some(data.grid_operator.as_str().to_owned()),
                                        receiver: Some(mp_id.as_str().to_owned()),
                                        melo: Some(data.melo_id.as_str().to_owned()),
                                        ..Default::default()
                                    },
                                )
                                .caused_by(0),
                            ),
                            None => outbox.push(
                                PendingOutbox::new(
                                    mako_engine::outbox::PROCESS_FAILED,
                                    "",
                                    serde_json::json!({
                                        "pid":    GESAMTVORGANG_AUSGEBLIEBEN_PID,
                                        "reason": format!(
                                            "IFTSTA 21013 an den {rolle} nicht versandt: kein {rolle} \
                                             zur Messlokation {} ermittelt (WiM Teil 1 Kap. 2.3.2 \
                                             Nr. {})",
                                            data.melo_id.as_str(),
                                            if rolle == "MSBA" { 17 } else { 18 },
                                        ),
                                        "undelivered_message_type": "IFTSTA",
                                        "recipient_role": rolle,
                                    }),
                                )
                                .caused_by(0),
                            ),
                        }
                    }
                    return Ok(WorkflowOutput::with_outbox(
                        vec![DeviceChangeEvent::Rejected {
                            reason: "Gesamtvorgang ausgeblieben — der MSBA bleibt zugeordnet \
                                     (WiM Teil 1 Kap. 2.3.2 Nr. 16)"
                                .to_owned(),
                        }],
                        outbox,
                    ));
                }
                Ok(vec![DeviceChangeEvent::DeadlineExpired { deadline_id, label }].into())
            }

            DeviceChangeCommand::ReceiveInformation {
                pid,
                sender,
                receiver,
                message_ref,
                status,
                ..
            } => {
                if !matches!(state, DeviceChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                Ok(vec![DeviceChangeEvent::InformationEmpfangen {
                    pid,
                    sender,
                    receiver,
                    message_ref,
                    status,
                }]
                .into())
            }
        }
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// Read-model record for a single WiM Gerätewechsel process stream.
///
/// Uses a type-state design so field access never requires `Option::unwrap`:
/// the `Active` variant carries all domain fields that are structurally
/// guaranteed to exist once the process moves past `New`.
#[derive(Debug)]
pub enum DeviceChangeRecord {
    /// No `Initiated` event applied yet.
    New {
        /// Total events applied so far (should be 0).
        event_count: usize,
    },
    /// Independently addressed notice from a market participant.
    Notice {
        /// PID of the received notice.
        pid: Pruefidentifikator,
        /// Location, references and removal evidence from the original message.
        detail: Option<StatusNotice>,
        /// Total events applied.
        event_count: usize,
    },
    /// `Initiated` event applied; process fields now available.
    Active {
        /// Current lifecycle stage.
        status: &'static str,
        /// Messlokation EIC code.
        melo_id: MeLo,
        /// GLN of the incoming Messstellenbetreiber.
        incoming_msb: MarktpartnerCode,
        /// GLN of the grid operator.
        grid_operator: MarktpartnerCode,
        /// Physical device identifier (updated on `Completed`).
        device_id: DeviceId,
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// Total events applied.
        event_count: usize,
    },
}

impl DeviceChangeRecord {
    /// Current lifecycle status label, suitable for logging and serialisation.
    #[must_use]
    pub fn status(&self) -> &'static str {
        match self {
            Self::New { .. } => "New",
            Self::Notice {
                detail:
                    Some(StatusNotice {
                        removal: Some(_), ..
                    }),
                ..
            } => "RemovalRecorded",
            Self::Notice { .. } => "NoticeRecorded",
            Self::Active { status, .. } => status,
        }
    }

    /// Total events applied to this stream.
    #[must_use]
    pub fn event_count(&self) -> usize {
        match self {
            Self::New { event_count }
            | Self::Notice { event_count, .. }
            | Self::Active { event_count, .. } => *event_count,
        }
    }

    /// Domain data for this record if it has been initiated, or `None` if `New`.
    #[must_use]
    pub fn active_data(&self) -> Option<DeviceChangeRecordData<'_>> {
        match self {
            Self::New { .. } | Self::Notice { .. } => None,
            Self::Active {
                melo_id,
                incoming_msb,
                grid_operator,
                device_id,
                pruefidentifikator,
                ..
            } => Some(DeviceChangeRecordData {
                melo_id,
                incoming_msb,
                grid_operator,
                device_id,
                pruefidentifikator,
            }),
        }
    }
}

/// Borrowed view of the domain fields in an `Active` `DeviceChangeRecord`.
#[derive(Debug, Clone, Copy)]
pub struct DeviceChangeRecordData<'a> {
    /// Messlokation EIC code.
    pub melo_id: &'a MeLo,
    /// GLN of the incoming Messstellenbetreiber.
    pub incoming_msb: &'a MarktpartnerCode,
    /// GLN of the grid operator.
    pub grid_operator: &'a MarktpartnerCode,
    /// Physical device identifier.
    pub device_id: &'a DeviceId,
    /// BDEW Prüfidentifikator.
    pub pruefidentifikator: &'a Pruefidentifikator,
}

impl Default for DeviceChangeRecord {
    fn default() -> Self {
        Self::New { event_count: 0 }
    }
}

/// In-process read model that tracks status across all WiM Gerätewechsel
/// streams. Feed via [`mako_engine::projection::ProjectionRunner`].
#[derive(Debug, Default)]
pub struct DeviceChangeProjection {
    /// Map of stream ID → record.
    pub records: HashMap<String, DeviceChangeRecord>,
    /// Highest event sequence number processed.
    pub last_seq: u64,
}

impl Projection for DeviceChangeProjection {
    fn name(&self) -> &'static str {
        "DeviceChangeProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);

        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();

        let Ok(event) = WimDeviceChangeWorkflow::decode_event(
            &envelope.event_type,
            envelope.schema_version,
            envelope.payload.clone(),
        ) else {
            return;
        };

        // Increment event count on every decoded event.
        match record {
            DeviceChangeRecord::New { event_count }
            | DeviceChangeRecord::Notice { event_count, .. } => *event_count += 1,
            DeviceChangeRecord::Active { event_count, .. } => *event_count += 1,
        }

        match event {
            DeviceChangeEvent::MesslokationBenannt { melo_id: named } => {
                if let DeviceChangeRecord::Active { melo_id, .. } = record {
                    *melo_id = named.clone();
                }
            }
            DeviceChangeEvent::Commissioning(event) => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    match event {
                        CommissioningEvent::Committed(_) => *status = "GmsbCommissioning",
                        CommissioningEvent::Overdue(_) => *status = "FristAbgelaufen",
                        CommissioningEvent::Started { .. } => *status = "EquipmentStarted",
                        CommissioningEvent::Redelivered => {}
                    }
                }
            }
            DeviceChangeEvent::AuftragGesendet {
                melo_id,
                sender,
                receiver,
                pruefidentifikator,
                ..
            } => {
                let count = record.event_count();
                *record = DeviceChangeRecord::Active {
                    status: "AuftragGesendet",
                    melo_id,
                    incoming_msb: sender,
                    grid_operator: receiver,
                    device_id: DeviceId::new(""),
                    pruefidentifikator,
                    event_count: count,
                };
            }
            DeviceChangeEvent::Initiated {
                melo_id,
                incoming_msb,
                grid_operator,
                device_id,
                pruefidentifikator,
                ..
            } => {
                let count = record.event_count();
                *record = DeviceChangeRecord::Active {
                    status: "Initiated",
                    melo_id,
                    incoming_msb,
                    grid_operator,
                    device_id,
                    pruefidentifikator,
                    event_count: count,
                };
            }
            DeviceChangeEvent::ValidationPassed { .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = "ValidationPassed";
                }
            }
            DeviceChangeEvent::AntwortEmpfangen { is_confirmed, .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = if is_confirmed {
                        "AuftragBestaetigt"
                    } else {
                        "Rejected"
                    };
                }
            }
            DeviceChangeEvent::AperakDispatched { positive, .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = if positive { "AperakSent" } else { "Rejected" };
                }
            }
            DeviceChangeEvent::AntwortGesendet { bestaetigt, .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = if bestaetigt {
                        "AntwortGesendet"
                    } else {
                        "Rejected"
                    };
                }
            }
            DeviceChangeEvent::GesamtvorgangGemeldet { erfolgreich, .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = if erfolgreich {
                        "GesamtvorgangGemeldet"
                    } else {
                        "Rejected"
                    };
                }
            }
            DeviceChangeEvent::ZuordnungEntschieden { zugeordnet, .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = if zugeordnet { "Completed" } else { "Rejected" };
                }
            }
            DeviceChangeEvent::Completed { device_id } => {
                if let DeviceChangeRecord::Active {
                    status,
                    device_id: d,
                    ..
                } = record
                {
                    *status = "Completed";
                    *d = device_id;
                }
            }
            DeviceChangeEvent::Rejected { .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = "Rejected";
                }
            }
            DeviceChangeEvent::DeadlineExpired { .. } => {
                if let DeviceChangeRecord::Active { status, .. } = record {
                    *status = "FristAbgelaufen";
                }
            }
            DeviceChangeEvent::InformationEmpfangen { pid, status, .. } => {
                *record = DeviceChangeRecord::Notice {
                    pid,
                    detail: status,
                    event_count: record.event_count(),
                };
            }
            DeviceChangeEvent::InformationsempfaengerErmittelt { .. } => {
                // Informational — does not change the status label.
            }
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_receive_cmd(pid: u32, validation_passed: bool) -> DeviceChangeCommand {
        DeviceChangeCommand::ReceiveUtilmd {
            naechstmoeglich: false,
            beauftragung: false,

            document_number: "BGM-TEST-1".to_owned(),
            transaktionsgrund: Some("E03".to_owned()),
            pid: Pruefidentifikator::new(pid).expect("test pid must be in range"),
            sender: MarktpartnerCode::new("4012345000023"),
            receiver: MarktpartnerCode::new("9900357000004"),
            melo_id: MeLo::new("DE0000000001234567890000000000001"),
            device_id: DeviceId::new("ZHR-12345678"),
            document_date: "20250115".to_owned(),
            message_ref: MessageRef::new("MSG-WIM-001"),
            vorgangsnummer: Some("VG-WIM-001".to_owned()),
            process_date: Some("20250201".to_owned()),
            validation_passed,
            validation_errors: if validation_passed {
                vec![]
            } else {
                vec!["AHB rule violation".to_owned()]
            },
            received_at: time::OffsetDateTime::now_utc(),
        }
    }

    #[test]
    fn validated_utilmd_requires_both_market_identifiers() {
        for (document, transaction) in [("", Some("IDE")), ("BGM", None), ("BGM", Some(" "))] {
            let mut cmd = make_receive_cmd(55168, true);
            let DeviceChangeCommand::ReceiveUtilmd {
                document_number,
                vorgangsnummer,
                ..
            } = &mut cmd
            else {
                unreachable!()
            };
            *document_number = document.into();
            *vorgangsnummer = transaction.map(str::to_owned);
            assert!(WimDeviceChangeWorkflow::handle(&DeviceChangeState::New, cmd).is_err());
        }
    }

    #[test]
    fn removal_notice_accepts_the_last_berlin_day_of_the_window() {
        let removed = time::macros::datetime!(2026-12-18 07:00 UTC);
        let on_time = RemovalNotice::from_receipt(
            removed,
            time::macros::datetime!(2026-12-23 22:59 UTC),
            Some(Sparte::Strom),
        )
        .unwrap();
        let late = RemovalNotice::from_receipt(
            removed,
            time::macros::datetime!(2026-12-23 23:00 UTC),
            Some(Sparte::Gas),
        )
        .unwrap();
        assert_eq!(on_time.due_on, time::macros::date!(2026 - 12 - 23));
        let electricity = on_time.reading.as_ref().unwrap();
        let gas = late.reading.as_ref().unwrap();
        assert_eq!(
            (electricity.pid, electricity.due_on),
            (13017, time::macros::date!(2027 - 01 - 12))
        );
        assert_eq!(
            (gas.pid, gas.due_on),
            (13002, time::macros::date!(2027 - 01 - 04))
        );
        assert!(
            RemovalNotice::from_receipt(removed, removed, None)
                .unwrap()
                .reading
                .is_none()
        );
        assert!(!on_time.overdue);
        assert!(late.overdue);
    }

    #[test]
    fn rest_order_keeps_the_category_and_date_separate() {
        let requested_date = time::macros::date!(2026 - 12 - 14);
        let events = WimDeviceChangeWorkflow::handle(
            &DeviceChangeState::New,
            DeviceChangeCommand::ReceiveRestOrder {
                tx_id: "order-1".into(),
                sender_mp_id: MarktpartnerCode::new("9900357000004"),
                melo_id: MeLo::new("DE0000000001234567890000000000001"),
                device_category: "mME+KME".into(),
                process_date: requested_date,
            },
        )
        .unwrap();
        let state = events
            .iter()
            .fold(DeviceChangeState::New, WimDeviceChangeWorkflow::apply);
        let DeviceChangeState::ValidationPassed(data) = &state else {
            panic!("expected a validated order")
        };
        assert_eq!(data.device_category.as_deref(), Some("mME+KME"));
        assert_eq!(data.document_date, requested_date.to_string());
        for command in [
            DeviceChangeCommand::DispatchAperak {
                positive: true,
                reason: None,
            },
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        ] {
            assert!(WimDeviceChangeWorkflow::handle(&state, command).is_err());
        }
    }

    #[test]
    fn happy_path_new_to_completed() {
        let state = DeviceChangeState::default();

        let events = WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(55042, true))
            .expect("should accept valid PID 55042");
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], DeviceChangeEvent::Initiated { pruefidentifikator, .. } if pruefidentifikator.as_u32() == 55042)
        );
        assert!(matches!(
            &events[1],
            DeviceChangeEvent::ValidationPassed { .. }
        ));

        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::ValidationPassed(_)),
            "expected ValidationPassed, got {}",
            state.status_str()
        );

        let events = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAperak {
                positive: true,
                reason: None,
            },
        )
        .expect("dispatch APERAK");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::AperakSent(_)),
            "expected AperakSent"
        );

        // The APERAK acknowledges; it does not answer. The business
        // Bestätigung is a UTILMD 55043 carrying `E15` from `E_0201`.
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("dispatch Antwort");
        let wire = &out.outbox[0];
        assert_eq!(&*wire.message_type, "UTILMD");
        assert_eq!(wire.payload["pid"], 55_043);
        assert_eq!(wire.payload["antwort_code"], "E15");
        // The tree is the event's (`antwort_ebd`); the wire names the
        // Codeliste only.
        assert!(wire.payload.get("antwort_tree").is_none());
        assert_eq!(wire.payload["referenz_vorgangsnummer"], "VG-WIM-001");
        assert!(
            wire.payload.get("vorgangsnummer").is_none(),
            "the answer's IDE+24 is its own, never the order's"
        );
        // The answer inverts the roles of the order it answers.
        assert_eq!(wire.payload["sender"], "9900357000004");
        assert_eq!(wire.payload["receiver"], "4012345000023");

        let events = out.events.clone();
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::AntwortGesendet(_)),
            "expected AntwortGesendet, got {}",
            state.status_str()
        );

        let events = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::Complete {
                device_id: DeviceId::new("ZHR-99999999"),
            },
        )
        .expect("complete");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::Completed(d) if d.device_id == DeviceId::new("ZHR-99999999")),
            "expected Completed with new device_id",
        );
    }

    /// A Gas order that passed validation registered no APERAK window; the
    /// Verarbeitbarkeitsfehlermeldung the ERP decides afterwards opens one,
    /// anchored on the order's arrival. A positive decision sends nothing and
    /// opens nothing.
    #[test]
    fn a_late_gas_verarbeitbarkeitsfehlermeldung_opens_its_window() {
        let state = DeviceChangeState::default();
        let received =
            WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(44_042, true)).expect("valid");
        assert!(
            received
                .deadlines
                .iter()
                .all(|d| !mako_fristen::is_delivery_window(&d.label)),
            "a processable Gas message arms no APERAK window"
        );
        let state = received.iter().fold(state, WimDeviceChangeWorkflow::apply);

        let negative = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAperak {
                positive: false,
                reason: Some("Z29".to_owned()),
            },
        )
        .expect("negative APERAK");
        let windows: Vec<&str> = negative
            .deadlines
            .iter()
            .map(|d| d.label.as_str())
            .collect();
        assert_eq!(windows.len(), 1, "{windows:?}");
        assert!(mako_fristen::is_delivery_window(windows[0]), "{windows:?}");

        let positive = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAperak {
                positive: true,
                reason: None,
            },
        )
        .expect("positive decision");
        assert!(positive.deadlines.is_empty());
    }

    /// An acknowledged order whose business answer never went out is not a
    /// completed process: only the Antwort discharges the Antwortfrist.
    #[test]
    fn an_aperak_alone_does_not_complete_the_process() {
        let state = DeviceChangeState::default();
        let events =
            WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(55_042, true)).expect("valid");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        let events = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAperak {
                positive: true,
                reason: None,
            },
        )
        .expect("aperak");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::Complete {
                device_id: DeviceId::new("ZHR-1"),
            },
        )
        .expect_err("an unanswered order cannot complete");
        assert!(err.to_string().contains("AntwortGesendet"), "{err}");
    }

    /// One Vorgang is about one Messlokation: the one the order names.
    #[test]
    fn an_answer_about_another_messlokation_is_refused() {
        let state = answered_state(55_042);
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: Some(MeLo::new("DE00056266802AO6G56M11SN51G21M25T")),
                bestaetigt: false,
                antwort_code: "A01".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect_err("the order names another Messlokation");
        assert!(
            err.to_string()
                .contains("not DE00056266802AO6G56M11SN51G21M25T"),
            "{err}"
        );
    }

    /// A code from another Entscheidungsbaum never reaches the wire. `A02` is
    /// the GPKE „Marktlokation existiert nicht"; `E_0201` does not publish it.
    #[test]
    fn a_foreign_antwortcode_is_refused_before_the_wire() {
        let state = answered_state(55_042);
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: false,
                antwort_code: "A02".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect_err("A02 is not in E_0201");
        assert!(err.to_string().contains("E_0201"), "{err}");
    }

    /// `Z01`/`Z12` assert a date change, so the answer must name the date.
    #[test]
    fn a_terminaenderung_must_name_its_date() {
        let state = answered_state(55_039);
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: false,
                antwort_code: "Z12".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect_err("Z12 without a date");
        assert!(err.to_string().contains("abweichender_termin"), "{err}");

        let refuse = |vertragsbindung| {
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchAntwort {
                    messlokation: None,
                    bestaetigt: false,
                    antwort_code: "Z12".to_owned(),
                    bemerkung: Some("Vertragsbindung bis 30.06.".to_owned()),
                    closure_includes_malo: None,
                    abweichender_termin: Some("20260630".to_owned()),
                    vertragsbindung,
                    stammdaten: None,
                },
            )
        };
        let bindung = |frist: &str, termin: Option<&str>| {
            Some(Vertragsbindung {
                frist: frist.to_owned().try_into().expect("ZZRB"),
                termin: termin.map(|t| t.to_owned().try_into().expect("MMDD")),
            })
        };
        // `Z12` states the Kündigungsfrist, and the Termin exactly when the
        // Frist runs to one (UTILMD AHB Strom 2.2 Kap. 10.1, `[16]` / `[35]`).
        assert!(refuse(None).is_err());
        assert!(refuse(bindung("01MT", None)).is_err());
        assert!(refuse(bindung("03MQ", Some("0501"))).is_err());
        let out = refuse(bindung("01MT", Some("0501"))).expect("Z12 with its Frist");
        let sent = &out.outbox[0].payload;
        assert_eq!(sent["pid"], 55_041);
        assert_eq!(sent["process_date"], "20260630");
        assert_eq!(sent["dtm_qualifier"], "157");
        assert_eq!(sent["kuendigungsfrist"], "01MT");
        assert_eq!(sent["kuendigungstermin"], "0501");
        // The note stays on the event: no WiM answer column lists an `FTX`.
        assert!(sent.get("bemerkung").is_none());
        assert!(matches!(
            &out.events[0],
            DeviceChangeEvent::AntwortGesendet { bemerkung: Some(b), .. } if b.contains("30.06.")
        ));
    }

    /// An Aufhebung einer zukünftigen Zuordnung names the confirmed
    /// Zuordnungsbeginn (`DTM+92`), and its answer neither moves it nor is
    /// refused `E17` for an ordinary Ende (UTILMD AHB Strom 2.2 Kap. 10.4).
    #[test]
    fn an_aufhebung_names_the_confirmed_beginn() {
        let order = |pid: u32, grund: &str| {
            WimDeviceChangeWorkflow::handle(
                &DeviceChangeState::default(),
                DeviceChangeCommand::InitiateDeviceChange {
                    pid: Pruefidentifikator::new(pid).expect("valid"),
                    sender: MarktpartnerCode::new("4012345000023"),
                    receiver: MarktpartnerCode::new("9900357000004"),
                    melo_id: MeLo::new("DE0000000001234567890000000000001"),
                    process_date: "20260601".to_owned(),
                    message_ref: MessageRef::new("MSG-OUT-1"),
                    angaben: Auftragsangaben {
                        transaktionsgrund: Some(grund.to_owned()),
                        ..Default::default()
                    },
                },
            )
        };
        for pid in [55_051, 44_051] {
            let sent = |grund| order(pid, grund).expect(grund).outbox[0].payload.clone();
            for grund in ["ZG9", "ZH1", "ZH2"] {
                assert_eq!(sent(grund)["dtm_qualifier"], "92", "{pid} {grund}");
            }
            assert!(sent("Z33").get("dtm_qualifier").is_none());
            assert!(order(pid, "ZZB").is_err(), "an Ergänzung is no Grund");
        }
        // The Gas Anmeldung for a Neuanlage names no Messlokation.
        let sent = |pid, grund| order(pid, grund).expect(grund).outbox[0].payload.clone();
        assert!(sent(44_042, "E02").get("melo").is_none());
        assert!(sent(44_042, "E01").get("melo").is_some());
        assert!(sent(55_042, "E02").get("melo").is_some());

        let answer = |grund: &str, bestaetigt, code: &str, termin: Option<&str>| {
            let mut state = answered_state(55_051);
            let DeviceChangeState::ValidationPassed(data) = &mut state else {
                panic!("ValidationPassed")
            };
            data.transaktionsgrund = Some(grund.to_owned());
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchAntwort {
                    messlokation: None,
                    bestaetigt,
                    antwort_code: code.to_owned(),
                    bemerkung: None,
                    abweichender_termin: termin.map(str::to_owned),
                    closure_includes_malo: None,
                    vertragsbindung: None,
                    stammdaten: None,
                },
            )
        };
        let confirmed = answer("ZG9", true, "E15", None).expect("confirmed");
        assert_eq!(confirmed.outbox[0].payload["dtm_qualifier"], "92");
        assert!(answer("ZG9", true, "Z01", Some("20260701")).is_err());
        assert!(answer("ZG9", false, "E17", None).is_ok());
        assert!(answer("E03", false, "E17", None).is_err());
    }

    // ── Mitteilung über Gesamtvorgang (Kap. 2.3.2 Nr. 7/8) ───────────────

    /// Drive an outbound 55042 to `AuftragBestaetigt`, carrying the
    /// Zuordnungsbeginn the counterparty confirmed.
    fn auftrag_bestaetigt(bestaetigter_termin: Option<&str>) -> DeviceChangeState {
        let state = DeviceChangeState::default();
        let events = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::InitiateDeviceChange {
                pid: Pruefidentifikator::new(55_042).expect("valid"),
                sender: MarktpartnerCode::new("4012345000023"),
                receiver: MarktpartnerCode::new("9900357000004"),
                melo_id: MeLo::new("DE0000000001234567890000000000001"),
                process_date: "20260601".to_owned(),
                message_ref: MessageRef::new("MSG-OUT-1"),
                angaben: Auftragsangaben::default(),
            },
        )
        .expect("initiate");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::ReceiveAntwort {
                pid: Pruefidentifikator::new(55_043).expect("valid"),
                sender: MarktpartnerCode::new("9900357000004"),
                message_ref: MessageRef::new("MSG-ANT-1"),
                reason: None,
                bestaetigter_termin: Some(bestaetigter_termin.unwrap_or("20260601").to_owned()),
            },
        )
        .expect("antwort");
        out.events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply)
    }

    /// The Anmeldebestätigung is vorläufig, so confirming one opens the
    /// 10-Werktage window in which the MSBN owes its Gesamtvorgang report.
    #[test]
    fn a_confirmed_anmeldung_opens_the_gesamtvorgang_window() {
        let state = DeviceChangeState::default();
        let events = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::InitiateDeviceChange {
                pid: Pruefidentifikator::new(55_042).expect("valid"),
                sender: MarktpartnerCode::new("4012345000023"),
                receiver: MarktpartnerCode::new("9900357000004"),
                melo_id: MeLo::new("DE0000000001234567890000000000001"),
                process_date: "20260601".to_owned(),
                message_ref: MessageRef::new("MSG-OUT-1"),
                angaben: Auftragsangaben::default(),
            },
        )
        .expect("initiate");
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::ReceiveAntwort {
                pid: Pruefidentifikator::new(55_043).expect("valid"),
                sender: MarktpartnerCode::new("9900357000004"),
                message_ref: MessageRef::new("MSG-ANT-1"),
                reason: None,
                bestaetigter_termin: Some("20260601".into()),
            },
        )
        .expect("antwort");
        assert!(
            out.deadlines
                .iter()
                .any(|d| d.label == GESAMTVORGANG_MELDUNG_WINDOW_LABEL),
            "a confirmed 55042 must open the 10-Werktage Gesamtvorgang window"
        );
    }

    /// `Z01` moves the date, and everything downstream measures against the
    /// moved one — the Realisierungskorridor included.
    #[test]
    fn a_terminaenderung_moves_the_confirmed_zuordnungsbeginn() {
        let DeviceChangeState::AuftragBestaetigt(data) = auftrag_bestaetigt(Some("20260701"))
        else {
            panic!("expected AuftragBestaetigt");
        };
        assert_eq!(
            data.bestaetigter_zuordnungsbeginn.as_deref(),
            Some("20260701")
        );
        assert_eq!(data.process_date.as_deref(), Some("20260601"));
    }

    /// The date the MSBN reports becomes the Zuordnungsbeginn, so it may not
    /// fall outside the ±9-Werktage Realisierungskorridor.
    #[test]
    fn the_gesamtvorgang_date_must_lie_in_the_realisierungskorridor() {
        let state = auftrag_bestaetigt(None);
        let inside = mako_fristen::add_werktage(
            time::Date::from_calendar_date(2026, time::Month::June, 1).expect("valid"),
            9,
            HolidayCalendar::BdewMaKo,
        );
        let outside = mako_fristen::add_werktage(inside, 1, HolidayCalendar::BdewMaKo);
        let fmt = |d: time::Date| format!("{:04}{:02}{:02}", d.year(), d.month() as u8, d.day());

        assert!(
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::MeldeGesamtvorgang {
                    document_id: "REPORT-1".into(),
                    erfolgreich: true,
                    zuordnungsbeginn: Some(fmt(inside)),
                },
            )
            .is_ok()
        );
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::MeldeGesamtvorgang {
                document_id: "REPORT-1".into(),
                erfolgreich: true,
                zuordnungsbeginn: Some(fmt(outside)),
            },
        )
        .expect_err("one Werktag past the corridor");
        assert!(err.to_string().contains("Realisierungskorridor"), "{err}");
    }

    /// An erfolgreicher Gesamtvorgang without a date names no day to assign
    /// from, so it cannot go out.
    #[test]
    fn an_erfolgreicher_gesamtvorgang_must_name_its_date() {
        let err = WimDeviceChangeWorkflow::handle(
            &auftrag_bestaetigt(None),
            DeviceChangeCommand::MeldeGesamtvorgang {
                document_id: "REPORT-1".into(),
                erfolgreich: true,
                zuordnungsbeginn: None,
            },
        )
        .expect_err("no date");
        assert!(err.to_string().contains("DTM+2380"), "{err}");
    }

    #[test]
    fn the_report_needs_a_valid_anchor_and_its_answer_keeps_the_reported_date() {
        let DeviceChangeState::AuftragBestaetigt(mut data) = auftrag_bestaetigt(None) else {
            panic!("expected AuftragBestaetigt");
        };
        let send = |date: &str| DeviceChangeCommand::MeldeGesamtvorgang {
            document_id: "REPORT-1".into(),
            erfolgreich: true,
            zuordnungsbeginn: Some(date.to_owned()),
        };
        let state = DeviceChangeState::AuftragBestaetigt(data.clone());
        let out =
            WimDeviceChangeWorkflow::handle(&state, send("20260602")).expect("inside corridor");
        let reported = out
            .events
            .iter()
            .fold(state.clone(), WimDeviceChangeWorkflow::apply);
        for date in [None, Some("20260601"), Some("2026xx0602")] {
            let answer = DeviceChangeCommand::ReceiveZuordnungsantwort {
                pid: Pruefidentifikator::new(ZUORDNUNG_ERFOLG_PID).unwrap(),
                zuordnungsbeginn: date.map(str::to_owned),
                received_at: time::macros::datetime!(2026-06-03 08:00 UTC),
            };
            assert!(WimDeviceChangeWorkflow::handle(&reported, answer).is_err());
        }
        assert!(WimDeviceChangeWorkflow::handle(&state, send("2026xx0602")).is_err());
        data.bestaetigter_zuordnungsbeginn = None;
        let missing = DeviceChangeState::AuftragBestaetigt(data);
        assert!(WimDeviceChangeWorkflow::handle(&missing, send("20260602")).is_err());
        let failure = WimDeviceChangeWorkflow::handle(
            &missing,
            DeviceChangeCommand::ReceiveZuordnungsantwort {
                pid: Pruefidentifikator::new(GESAMTVORGANG_AUSGEBLIEBEN_PID).unwrap(),
                zuordnungsbeginn: None,
                received_at: time::macros::datetime!(2026-06-03 08:00 UTC),
            },
        )
        .expect("an informational failure notice is recorded");
        assert!(
            matches!(&failure.events[0], DeviceChangeEvent::ZuordnungEntschieden {
            zugeordnet: false, fristverletzung: Some(reason), ..
        } if reason.contains("nicht prüfbar"))
        );
    }

    /// „Bei Mitteilung des Scheiterns des Gesamtvorgangs bleibt der MSBA der
    /// einzelnen Messlokation zugeordnet." The process ends without a Zuordnung.
    #[test]
    fn a_gescheiterter_gesamtvorgang_leaves_the_msba_assigned() {
        let state = auftrag_bestaetigt(None);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::MeldeGesamtvorgang {
                document_id: "REPORT-1".into(),
                erfolgreich: false,
                zuordnungsbeginn: None,
            },
        )
        .expect("Scheitern");
        assert_eq!(out.outbox[0].payload["pid"], GESAMTVORGANG_SCHEITERN_PID);
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::Rejected { reason } if reason.contains("MSBA")),
            "got {}",
            state.status_str()
        );
    }

    /// A Gesamtvorgang report transmitted after the 10. WT nach dem bestätigten
    /// Zuordnungsbeginn (Kap. 2.3.2 Nr. 7) is recorded with its Fristverletzung;
    /// one on the 10. WT is not. `E_0232` publishes no `E17`, so neither is
    /// refused.
    #[test]
    fn a_late_gesamtvorgang_report_carries_its_fristverletzung() {
        let out = WimDeviceChangeWorkflow::handle(
            &answered_state(55_042),
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("Bestätigung");
        let state = out
            .events
            .iter()
            .fold(answered_state(55_042), WimDeviceChangeWorkflow::apply);
        let DeviceChangeState::AntwortGesendet(ref data) = state else {
            panic!("expected AntwortGesendet, got {}", state.status_str());
        };
        let bestaetigt = data
            .bestaetigter_zuordnungsbeginn
            .as_deref()
            .and_then(crate::parse_yyyymmdd)
            .expect("a confirmed Zuordnungsbeginn");
        let zehnter = mako_fristen::add_werktage(
            bestaetigt,
            mako_fristen::vorlauf::MITTEILUNG_GESAMTVORGANG_WT,
            HolidayCalendar::BdewMaKo,
        );
        let fristverletzung = |tag: time::Date| {
            let out = WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::ReceiveGesamtvorgang {
                    pid: Pruefidentifikator::new(GESAMTVORGANG_ERFOLG_PID).expect("valid"),
                    zuordnungsbeginn: Some(data.bestaetigter_zuordnungsbeginn.clone().unwrap()),
                    referenz: Some(IftstaReferenz {
                        dokumentennummer: "IFT-1".to_owned(),
                        vorgangsnummer: "1".to_owned(),
                    }),
                    message_ref: MessageRef::new("MSG-IFT-1"),
                    received_at: mako_fristen::berlin_at(tag, time::macros::time!(23:30)),
                },
            )
            .expect("a late report is not refused");
            match &out.events[0] {
                DeviceChangeEvent::GesamtvorgangGemeldet {
                    fristverletzung, ..
                } => fristverletzung.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(fristverletzung(zehnter), None, "the 10. WT is in time");
        let spaet = fristverletzung(mako_fristen::add_werktage(
            zehnter,
            1,
            HolidayCalendar::BdewMaKo,
        ))
        .expect("the 11. WT is late");
        assert!(spaet.contains("Kap. 2.3.2 Nr. 7"), "{spaet}");
    }

    /// The MSBN's report is due by the 10. WT after the confirmed
    /// Zuordnungsbeginn (Kap. 2.3.2 Nr. 7); when that window closes with
    /// nothing reported, the NB owes the 21013 „Mitteilung über das Scheitern
    /// des Gesamtvorgangs" by the 11. WT (Nr. 16). The lapse queues it to the
    /// MSBN and ends the process with the MSBA assigned.
    #[test]
    fn an_unreported_msb_wechsel_sends_its_21013() {
        let state = answered_state(55_042);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("Bestätigung");
        let ausbleiben = out
            .deadlines
            .iter()
            .find(|d| d.label == GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL)
            .expect("the Ausbleiben window");
        let zehnter = mako_fristen::add_werktage(
            time::macros::date!(2025 - 02 - 01),
            mako_fristen::vorlauf::MITTEILUNG_GESAMTVORGANG_WT,
            HolidayCalendar::BdewMaKo,
        );
        assert_eq!(
            ausbleiben.due_at,
            mako_fristen::end_of_day_berlin(zehnter),
            "the window is the MSBN's: it closes with the 10. WT, leaving the 11. for the 21013"
        );
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);

        let fired = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL.into(),
            },
        )
        .expect("the lapse is decided");
        let iftsta = fired
            .outbox
            .iter()
            .find(|o| &*o.message_type == "IFTSTA")
            .expect("the lapse queues the 21013");
        assert_eq!(iftsta.payload["pid"], GESAMTVORGANG_AUSGEBLIEBEN_PID);
        assert_eq!(iftsta.payload["sender"], "9900357000004", "the NB sends it");
        assert_eq!(iftsta.payload["receiver"], "4012345000023", "to the MSBN");
        assert_eq!(iftsta.payload["melo"], "DE0000000001234567890000000000001");
        let ended = fired
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&ended, DeviceChangeState::Rejected { reason } if reason.contains("MSBA")),
            "got {}",
            ended.status_str()
        );
    }

    /// The 21013 goes to the MSBN (Kap. 2.3.2 Nr. 16) and in parallel to the
    /// MSBA (Nr. 17) and the LF (Nr. 18); a party nobody resolved is
    /// escalated by name, never skipped.
    #[test]
    fn the_21013_reaches_msbn_msba_and_lf_and_escalates_a_missing_one() {
        let lapse = |empfaenger: Option<Informationsempfaenger>| {
            let state = answered_state(55_042);
            let out = WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchAntwort {
                    messlokation: None,
                    bestaetigt: true,
                    antwort_code: "E15".to_owned(),
                    bemerkung: None,
                    closure_includes_malo: None,
                    abweichender_termin: None,
                    vertragsbindung: None,
                    stammdaten: None,
                },
            )
            .expect("Bestätigung");
            let mut state = out
                .events
                .iter()
                .fold(state, WimDeviceChangeWorkflow::apply);
            if let Some(empfaenger) = empfaenger {
                let out = WimDeviceChangeWorkflow::handle(
                    &state,
                    DeviceChangeCommand::RecordInformationsempfaenger { empfaenger },
                )
                .expect("recorded");
                state = out
                    .events
                    .iter()
                    .fold(state, WimDeviceChangeWorkflow::apply);
            }
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::TimeoutExpired {
                    deadline_id: DeadlineId::new(),
                    label: GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL.into(),
                },
            )
            .expect("lapse")
            .outbox
        };
        let empfaenger_von = |outbox: &[PendingOutbox]| {
            outbox
                .iter()
                .filter(|o| &*o.message_type == "IFTSTA")
                .map(|o| {
                    assert_eq!(o.payload["pid"], GESAMTVORGANG_AUSGEBLIEBEN_PID);
                    assert_eq!(o.payload["receiver"].as_str(), Some(&*o.recipient));
                    o.recipient.to_string()
                })
                .collect::<Vec<_>>()
        };
        let eskaliert = |outbox: &[PendingOutbox]| {
            outbox
                .iter()
                .filter(|o| &*o.message_type == mako_engine::outbox::PROCESS_FAILED)
                .map(|o| {
                    o.payload["recipient_role"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };

        let alle = lapse(Some(Informationsempfaenger {
            msba: Some(MarktpartnerCode::new("9900000000010")),
            lf: Some(MarktpartnerCode::new("9900000000027")),
        }));
        assert_eq!(
            empfaenger_von(&alle),
            ["4012345000023", "9900000000010", "9900000000027"]
        );
        assert!(eskaliert(&alle).is_empty());

        let ohne_lf = lapse(Some(Informationsempfaenger {
            msba: Some(MarktpartnerCode::new("9900000000010")),
            lf: None,
        }));
        assert_eq!(empfaenger_von(&ohne_lf), ["4012345000023", "9900000000010"]);
        assert_eq!(eskaliert(&ohne_lf), ["LF"]);

        let nichts = lapse(None);
        assert_eq!(empfaenger_von(&nichts), ["4012345000023"]);
        assert_eq!(eskaliert(&nichts), ["MSBA", "LF"]);
    }

    /// A 21011 / 21012 names the report it answers (`RFF+ACW` / `RFF+ADY`)
    /// and, on 21011, its `E_0232` code under `S_0057`.
    #[test]
    fn the_zuordnungsantwort_names_the_report_it_answers() {
        let state = answered_state(55_042);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("Bestätigung");
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::ReceiveGesamtvorgang {
                pid: Pruefidentifikator::new(GESAMTVORGANG_ERFOLG_PID).expect("valid"),
                zuordnungsbeginn: Some("20250203".to_owned()),
                referenz: Some(IftstaReferenz {
                    dokumentennummer: "IFT-0815".to_owned(),
                    vorgangsnummer: "3".to_owned(),
                }),
                message_ref: MessageRef::new("UNH-1"),
                received_at: time::macros::datetime!(2025-02-03 09:00 UTC),
            },
        )
        .expect("report");
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        let abgelehnt = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchZuordnung { zugeordnet: false },
        )
        .expect("21011");
        let p = &abgelehnt.outbox[0].payload;
        assert_eq!(p["pid"], ZUORDNUNG_SCHEITERN_PID);
        assert_eq!(p["referenz_nachricht"], "IFT-0815");
        assert_eq!(p["referenz_vorgang"], "3");
        assert_eq!(p["antwort_code"], "Z66");
        assert_eq!(p["antwort_codeliste"], "S_0057");
    }

    /// The 21011 is addressed „NB an MSBN / MSBA / LF" (IFTSTA AHB 2.1 Kap.
    /// 6.2, S. 19; WiM Teil 1 Kap. 2.3.2 Nr. 8, 14, 15): the MSBA and the LF
    /// learn of the Scheitern as the MSBN does, each with the same report
    /// reference and code. A party nobody resolved is escalated by name.
    #[test]
    fn the_21011_reaches_msbn_msba_and_lf_and_escalates_a_missing_one() {
        let scheitern = |empfaenger: Option<Informationsempfaenger>| {
            let state = answered_state(55_042);
            let out = WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchAntwort {
                    messlokation: None,
                    bestaetigt: true,
                    antwort_code: "E15".to_owned(),
                    bemerkung: None,
                    closure_includes_malo: None,
                    abweichender_termin: None,
                    vertragsbindung: None,
                    stammdaten: None,
                },
            )
            .expect("Bestätigung");
            let mut state = out
                .events
                .iter()
                .fold(state, WimDeviceChangeWorkflow::apply);
            if let Some(empfaenger) = empfaenger {
                let out = WimDeviceChangeWorkflow::handle(
                    &state,
                    DeviceChangeCommand::RecordInformationsempfaenger { empfaenger },
                )
                .expect("recorded");
                state = out
                    .events
                    .iter()
                    .fold(state, WimDeviceChangeWorkflow::apply);
            }
            let out = WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::ReceiveGesamtvorgang {
                    pid: Pruefidentifikator::new(GESAMTVORGANG_ERFOLG_PID).expect("valid"),
                    zuordnungsbeginn: Some("20250203".to_owned()),
                    referenz: Some(IftstaReferenz {
                        dokumentennummer: "IFT-0815".to_owned(),
                        vorgangsnummer: "3".to_owned(),
                    }),
                    message_ref: MessageRef::new("UNH-1"),
                    received_at: time::macros::datetime!(2025-02-03 09:00 UTC),
                },
            )
            .expect("report");
            let state = out
                .events
                .iter()
                .fold(state, WimDeviceChangeWorkflow::apply);
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchZuordnung { zugeordnet: false },
            )
            .expect("21011")
            .outbox
        };
        let empfaenger_von = |outbox: &[PendingOutbox]| {
            outbox
                .iter()
                .filter(|o| &*o.message_type == "IFTSTA")
                .map(|o| {
                    assert_eq!(o.payload["pid"], ZUORDNUNG_SCHEITERN_PID);
                    assert_eq!(o.payload["receiver"].as_str(), Some(&*o.recipient));
                    assert_eq!(o.payload["referenz_nachricht"], "IFT-0815");
                    assert_eq!(o.payload["antwort_code"], "Z66");
                    o.recipient.to_string()
                })
                .collect::<Vec<_>>()
        };
        let eskaliert = |outbox: &[PendingOutbox]| {
            outbox
                .iter()
                .filter(|o| &*o.message_type == mako_engine::outbox::PROCESS_FAILED)
                .map(|o| {
                    o.payload["recipient_role"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        let alle = scheitern(Some(Informationsempfaenger {
            msba: Some(MarktpartnerCode::new("9900000000010")),
            lf: Some(MarktpartnerCode::new("9900000000027")),
        }));
        assert_eq!(
            empfaenger_von(&alle),
            ["4012345000023", "9900000000010", "9900000000027"]
        );
        assert!(eskaliert(&alle).is_empty());
        let nichts = scheitern(None);
        assert_eq!(empfaenger_von(&nichts), ["4012345000023"]);
        assert_eq!(eskaliert(&nichts), ["MSBA", "LF"]);
    }

    /// A 21013 says no report arrived, so it meets the MSBN in
    /// `AuftragBestaetigt` and leaves the MSBA assigned (Kap. 2.3.2 Nr. 16);
    /// one transmitted after the 11. WT carries its Fristverletzung.
    #[test]
    fn a_21013_ends_an_unreported_msbn_side() {
        let state = auftrag_bestaetigt(None);
        let bestaetigt = time::macros::date!(2026 - 06 - 01);
        let elfter = mako_fristen::add_werktage(
            bestaetigt,
            mako_fristen::vorlauf::SCHEITERN_GESAMTVORGANG_WT,
            HolidayCalendar::BdewMaKo,
        );
        let receive = |tag: time::Date| {
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::ReceiveZuordnungsantwort {
                    pid: Pruefidentifikator::new(GESAMTVORGANG_AUSGEBLIEBEN_PID).expect("valid"),
                    zuordnungsbeginn: None,
                    received_at: mako_fristen::berlin_at(tag, time::macros::time!(10:00)),
                },
            )
            .expect("a 21013 is applied to an MSBN that reported nothing")
        };
        let in_time = receive(elfter);
        assert!(matches!(
            &in_time.events[0],
            DeviceChangeEvent::ZuordnungEntschieden {
                zugeordnet: false,
                fristverletzung: None,
                ..
            }
        ));
        let ended = in_time
            .events
            .iter()
            .fold(state.clone(), WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&ended, DeviceChangeState::Rejected { reason } if reason.contains("MSBA")),
            "got {}",
            ended.status_str()
        );
        let late = receive(mako_fristen::add_werktage(
            elfter,
            1,
            HolidayCalendar::BdewMaKo,
        ));
        assert!(matches!(
            &late.events[0],
            DeviceChangeEvent::ZuordnungEntschieden {
                fristverletzung: Some(f),
                ..
            } if f.contains("Kap. 2.3.2 Nr. 16")
        ));
    }

    /// The NB side: a Gesamtvorgang report opens the 1-Werktag answer window,
    /// and the Zuordnung carries the date the MSBN named.
    #[test]
    fn the_nb_answers_the_gesamtvorgang_and_assigns_from_the_reported_date() {
        // Confirm an inbound 55042 first.
        let state = answered_state(55_042);
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "Z01".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: Some("20250501".to_owned()),
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("Bestätigung");
        let ausbleiben = out
            .deadlines
            .iter()
            .find(|d| d.label == GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL)
            .expect("confirming an Anmeldung must arm the Ausbleiben window");
        // The window names a Werktag, so it runs to the end of that day, not
        // to an hour inside it.
        assert_eq!(
            ausbleiben.due_at,
            mako_fristen::end_of_day_berlin(mako_fristen::berlin_date(ausbleiben.due_at))
        );
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);

        // Inside the corridor around the vorläufig confirmed 2025-05-01.
        let gemeldet = mako_fristen::add_werktage(
            time::Date::from_calendar_date(2025, time::Month::May, 1).expect("valid"),
            5,
            HolidayCalendar::BdewMaKo,
        );
        let gemeldet_str = format!(
            "{:04}{:02}{:02}",
            gemeldet.year(),
            gemeldet.month() as u8,
            gemeldet.day()
        );
        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::ReceiveGesamtvorgang {
                pid: Pruefidentifikator::new(GESAMTVORGANG_ERFOLG_PID).expect("valid"),
                zuordnungsbeginn: Some(gemeldet_str.clone()),
                referenz: Some(IftstaReferenz {
                    dokumentennummer: "IFT-1".to_owned(),
                    vorgangsnummer: "1".to_owned(),
                }),
                message_ref: MessageRef::new("MSG-IFT-1"),
                received_at: time::macros::datetime!(2026-02-02 09:00 UTC),
            },
        )
        .expect("report");
        assert!(
            out.deadlines
                .iter()
                .any(|d| d.label == ZUORDNUNG_ANTWORT_WINDOW_LABEL)
        );
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        assert!(matches!(
            &state,
            DeviceChangeState::GesamtvorgangGemeldet(_)
        ));

        let out = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchZuordnung { zugeordnet: true },
        )
        .expect("Zuordnung");
        assert_eq!(&*out.outbox[0].message_type, "IFTSTA");
        assert_eq!(out.outbox[0].payload["pid"], ZUORDNUNG_ERFOLG_PID);
        assert_eq!(out.outbox[0].payload["zuordnungsbeginn"], gemeldet_str);
        // `marktd` derives the per-Messlokation MSB timeline from this second
        // entry, so it must carry the MeLo, the MSB and the date.
        let derived = &out.outbox[1];
        assert_eq!(&*derived.message_type, "ProcessCompleted");
        assert_eq!(derived.payload["pid"], ZUORDNUNG_ERFOLG_PID);
        assert_eq!(
            derived.payload["melo_id"],
            "DE0000000001234567890000000000001"
        );
        assert_eq!(derived.payload["msb_mp_id"], "4012345000023");
        assert_eq!(derived.payload["zuordnungsbeginn"], gemeldet_str);
        let state = out
            .events
            .iter()
            .fold(state, WimDeviceChangeWorkflow::apply);
        assert!(matches!(&state, DeviceChangeState::Completed(d)
                if d.gemeldeter_zuordnungsbeginn.as_deref() == Some(gemeldet_str.as_str())
                    && d.bestaetigter_zuordnungsbeginn.as_deref() == Some("20250501")));
    }

    /// The NB commits the Zuordnung, so it checks the corridor itself rather
    /// than trusting the MSBN's arithmetic — assigning from a date outside it
    /// puts the registry and the market on different days.
    #[test]
    fn the_nb_refuses_to_assign_from_a_date_outside_the_korridor() {
        let state = answered_state(55_042);
        let state = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAntwort {
                messlokation: None,
                bestaetigt: true,
                antwort_code: "E15".to_owned(),
                bemerkung: None,
                closure_includes_malo: None,
                abweichender_termin: None,
                vertragsbindung: None,
                stammdaten: None,
            },
        )
        .expect("Bestätigung")
        .events
        .iter()
        .fold(state, WimDeviceChangeWorkflow::apply);

        let state = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::ReceiveGesamtvorgang {
                pid: Pruefidentifikator::new(GESAMTVORGANG_ERFOLG_PID).expect("valid"),
                // A year past the vorläufig confirmed 2025-02-01.
                zuordnungsbeginn: Some("20260210".to_owned()),
                referenz: Some(IftstaReferenz {
                    dokumentennummer: "IFT-1".to_owned(),
                    vorgangsnummer: "1".to_owned(),
                }),
                message_ref: MessageRef::new("MSG-IFT-2"),
                received_at: time::macros::datetime!(2026-02-02 09:00 UTC),
            },
        )
        .expect("the report is recorded even when its date is wrong")
        .events
        .iter()
        .fold(state, WimDeviceChangeWorkflow::apply);

        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchZuordnung { zugeordnet: true },
        )
        .expect_err("out of corridor");
        assert!(err.to_string().contains("Realisierungskorridor"), "{err}");

        // …and refusing the Zuordnung outright is always available.
        assert!(
            WimDeviceChangeWorkflow::handle(
                &state,
                DeviceChangeCommand::DispatchZuordnung { zugeordnet: false },
            )
            .is_ok()
        );
    }

    /// The numeric order of the IFTSTA PIDs is the reverse of the reading
    /// order: 21009 is the failure and 21010 the success (IFTSTA AHB 2.1 Kap. 6.2).
    #[test]
    fn the_gesamtvorgang_pids_are_not_in_reading_order() {
        assert_eq!(GESAMTVORGANG_SCHEITERN_PID, 21_009);
        assert_eq!(GESAMTVORGANG_ERFOLG_PID, 21_010);
        assert_eq!(ZUORDNUNG_SCHEITERN_PID, 21_011);
        assert_eq!(ZUORDNUNG_ERFOLG_PID, 21_012);
        assert_eq!(GESAMTVORGANG_AUSGEBLIEBEN_PID, 21_013);
        for pid in GESAMTVORGANG_PIDS {
            assert!(
                IFTSTA_PIDS.contains(pid),
                "{pid} must route to this workflow"
            );
        }
    }

    /// Drive a process to the point where it owes an answer.
    fn answered_state(pid: u32) -> DeviceChangeState {
        let state = DeviceChangeState::default();
        let events =
            WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(pid, true)).expect("valid");
        events.iter().fold(state, WimDeviceChangeWorkflow::apply)
    }

    #[test]
    fn wrong_pid_is_rejected() {
        let state = DeviceChangeState::default();
        let err = WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(55001, true))
            .expect_err("should reject wrong PID");
        let msg = err.to_string();
        assert!(
            msg.contains("55001"),
            "error should mention the supplied PID: {msg}"
        );
    }

    #[test]
    fn validation_failure_rejects_process() {
        let state = DeviceChangeState::default();
        let events = WimDeviceChangeWorkflow::handle(&state, make_receive_cmd(55042, false))
            .expect("should still produce events");
        assert!(matches!(&events[1], DeviceChangeEvent::Rejected { .. }));
        let state = events.iter().fold(state, WimDeviceChangeWorkflow::apply);
        assert!(
            matches!(&state, DeviceChangeState::Rejected { .. }),
            "expected Rejected"
        );
    }

    #[test]
    fn dispatch_aperak_in_wrong_state_is_rejected() {
        // Status is New (not ValidationPassed)
        let state = DeviceChangeState::default();
        let err = WimDeviceChangeWorkflow::handle(
            &state,
            DeviceChangeCommand::DispatchAperak {
                positive: true,
                reason: None,
            },
        )
        .expect_err("should reject dispatch in wrong state");
        assert!(err.to_string().contains("ValidationPassed"), "{err}");
    }
}

#[cfg(test)]
mod verlauf_tests {
    use super::*;
    use mako_engine::types::{MessageRef, Pruefidentifikator};

    fn pid(p: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(p).expect("valid PID")
    }

    fn stated(richtung: Richtung, pid: Option<u32>, message_ref: Option<&str>) -> Verlauf {
        Verlauf {
            richtung,
            pid,
            message_ref: message_ref.map(str::to_owned),
        }
    }

    #[test]
    fn the_sent_answer_states_its_code_and_ebd_and_an_order_states_none() {
        let gesendet = DeviceChangeEvent::AntwortGesendet {
            pruefidentifikator: pid(55_041),
            bestaetigt: false,
            antwort_code: "A01".into(),
            antwort_ebd: mako_pruefung::codes::EBD_KUENDIGUNG_MSB.into(),
            bemerkung: None,
            abweichender_termin: None,
            closure_includes_malo: None,
        };
        assert_eq!(
            gesendet.antwort(),
            Some(Antwortcode::new(
                "A01",
                Some(mako_pruefung::codes::EBD_KUENDIGUNG_MSB)
            ))
        );
        let auftrag = DeviceChangeEvent::AuftragGesendet {
            melo_id: MeLo::new("DE0000000001234567890000000000001"),
            sender: MarktpartnerCode::new("9900000000001"),
            receiver: MarktpartnerCode::new("9900000000002"),
            process_date: "20270101".into(),
            message_ref: MessageRef::new("UTILMD-2"),
            pruefidentifikator: pid(55_039),
        };
        assert_eq!(auftrag.antwort(), None);
    }

    #[test]
    fn verlauf_states_the_messages_and_only_the_messages() {
        let empfangen = DeviceChangeEvent::AntwortEmpfangen {
            pruefidentifikator: pid(55_043),
            sender: MarktpartnerCode::new("9900000000001"),
            message_ref: MessageRef::new("UTILMD-1"),
            is_confirmed: true,
            reason: None,
            bestaetigter_termin: None,
        };
        assert_eq!(
            empfangen.verlauf(),
            Some(stated(Richtung::Eingang, Some(55_043), Some("UTILMD-1")))
        );
        let zuordnung = |outbound| DeviceChangeEvent::ZuordnungEntschieden {
            pruefidentifikator: pid(21_012),
            zugeordnet: true,
            zuordnungsbeginn: None,
            outbound,
            fristverletzung: None,
        };
        assert_eq!(
            zuordnung(true).verlauf(),
            Some(stated(Richtung::Ausgang, Some(21_012), None))
        );
        assert_eq!(
            zuordnung(false).verlauf(),
            Some(stated(Richtung::Eingang, Some(21_012), None))
        );
        let aperak = DeviceChangeEvent::AperakDispatched {
            positive: true,
            reason: None,
        };
        assert_eq!(
            aperak.verlauf(),
            Some(stated(Richtung::Ausgang, None, None))
        );
        assert_eq!(
            DeviceChangeEvent::Rejected { reason: "x".into() }.verlauf(),
            None
        );
    }
}
