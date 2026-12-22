//! WiM Geräteübernahme und Gerätewechsel — the two ORDERS/ORDRSP legs the
//! **abgebender** Messstellenbetreiber (MSBA) answers, in both Sparten.
//!
//! Models WiM Strom Teil 1 (Anlage 2a zu BK6-24-174) Kap. 3.1 and 3.2, and the
//! identical AWH WiM Gas 2.0 Kap. 4.1 and 4.2.
//!
//! # Two Use-Cases, one Messlokation
//!
//! The MSBN may run them in parallel, in either order, or only one of them
//! (WiM Teil 1 Kap. 2.3.2 Nr. 5/6). They concern the same devices at the same
//! Messlokation, so one process stream keyed on the MeLo holds both — but they
//! are **separate exchanges with separate Antwortcodes**, not phases of one.
//!
//! ```text
//! Geräteübernahme (Kap. 3.2 / AWH Gas 4.2)
//!   MSBN ──REQOTE 35001 Anforderung Geräteübernahmeangebot─────────────────▶ MSBA
//!   MSBN ◀─QUOTES 15001 Angebot──────────── 4 WT nach dem ÜT von Nr. 1 ───── MSBA
//!   MSBN ──ORDERS 17001 Bestellung───────── 3 WT nach dem ÜT von Nr. 2 ────▶ MSBA
//!   MSBN ◀─ORDRSP 19001 / 19002──────────── 2 WT nach dem ÜT von Nr. 3 ───── MSBA
//!
//! Gerätewechsel (Kap. 3.1 / AWH Gas 4.1)
//!   MSBN ──ORDERS 17009 Anzeige Gerätewechselabsicht───────────────────────▶ MSBA
//!   MSBN ◀─ORDRSP 19015 / 19016──────────── 2 WT *vor* dem Wechseltermin ─── MSBA
//! ```
//!
//! This workflow owns only what arrives as an ORDERS and leaves as an ORDRSP.
//! The REQOTE 35001 Anforderung and the QUOTES 15001 Angebot belong to
//! [`crate::preisanfrage`], so 17001 is the Bestellung and nothing else; ORDERS
//! **17002** „Weiterverpflichtung" is NB → MSBA with its own Frist and
//! Entscheidungsbaum — [`crate::weiterverpflichtung`].
//!
//! # 19015 divides the labour, 19016 refuses
//!
//! `ZB4` „Eigenausbau wird erfolgen" — the MSBA removes its own devices — and
//! `ZB5` „Kein Eigenausbau des MSBA", where the MSBN does, both agree that the
//! Gerätewechsel happens; they divide the labour, and both ride 19015. The
//! refusals are `E17` (Frist) and `Z07` (Berechtigung), and they ride 19016
//! „Ablehnung Gerätewechselabsicht" — ORDRSP AHB 1.1b Kap. 4.10 (S. 46),
//! Bedingungen `[38]` „Möglicher Wert: ZB4 oder ZB5" and `[39]` „Möglicher
//! Wert: E17 oder Z07". The Codeliste in DE 1082 follows the code, not the PID:
//! the EBD 4.3 Kap. 8.4.1 (S. 540) publishes `ZB4` in `S_0065` and `ZB5` in
//! `S_0066`.
//!
//! A 17009 whose Gerätewechseltermin misses the Mindestvorlaufzeit (Kap. 3.1.2
//! Nr. 1, „frühestens am 4. auf diese Aktion … folgenden WT") is answered
//! with that 19016 and `E17` „Ablehnung wg. Fristüberschreitung" at once: the
//! ORDERS is processable, so it is a business answer, and the APERAK beside it
//! is the Anerkennungsmeldung.
//!
//! # One PID, two Sparten
//!
//! ORDERS and ORDRSP are Sparte-neutral AHBs: 17001, 17009 and the answers
//! 19001/19002/19015/19016 carry the Strom **and** the Gas Use-Case. Nothing in
//! the message body says which — the Sparte is the Sparte of the interchange
//! recipient's MP-ID (BDEW Allgemeine Festlegungen Kap. 2.13) and it decides the
//! Entscheidungsbaum, hence the Codeliste `SG2 AJT` DE 1082 must name:
//!
//! | Leg | Strom tree | Strom DE 1082 | Gas tree | Gas DE 1082 |
//! |---|---|---|---|---|
//! | 17001 → 19001/19002 | `E_0247` | `S_0067` / `S_0068` | `E_2011` | `G_0061` / `G_0074` |
//! | 17009 → 19015/19016 | `E_0204` | `S_0065` / `S_0066` | `E_2007` | `G_0059` / `G_0060` |
//!
//! # Regulatory basis
//!
//! - **WiM Strom Teil 1 Kap. 3.1/3.2** (Anlage 2a zu BK6-24-174)
//! - **AWH WiM Gas 2.0 Kap. 4.1/4.2** (gültig ab 01.10.2026)
//! - **ORDRSP AHB 1.1b Kap. 4** — `SG2 AJT` DE 4465 (code) und DE 1082 (Codeliste)
//! - **EBD 4.3** Kap. 8.4/8.5 (Strom) und 14.4/14.5 (Gas)

use std::collections::HashMap;

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::payload::AperakPayload;
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator, Sparte},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use mako_fristen::HolidayCalendar;
use time::OffsetDateTime;

// ── PID constants ─────────────────────────────────────────────────────────────

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "wim-geraeteubernahme";

/// Inbound ORDERS PIDs routed to this workflow, in **both Sparten**.
///
/// | PID | AHB name | Fundstelle Strom | Fundstelle Gas |
/// |---|---|---|---|
/// | 17001 | Bestellung Geräteübernahme | Kap. 3.2.2 Nr. 3 | AWH 4.2.2 Nr. 3 |
/// | 17009 | Anzeige Gerätewechselabsicht | Kap. 3.1.2 Nr. 1 | AWH 4.1.2 Nr. 1 |
///
/// Neighbouring ORDERS PIDs that are deliberately absent: **17002**
/// (Weiterverpflichtung, NB → MSBA — [`crate::weiterverpflichtung`]), **17005**
/// (Rechnungsabwicklung MSB über LF — [`crate::rechnungsabwicklung`]) and
/// **17011** (Änderung der Technik — [`crate::technik_aenderung`]).
pub const GERAETEUBERNAHME_PIDS: &[u32] = &[17001, 17009];

/// ORDERS 17001 — „Bestellung Geräteübernahme".
///
/// The Bestellung against a standing QUOTES 15001 Angebot. It is the **only**
/// ORDERS in the Geräteübernahme: the Anforderung that precedes it is REQOTE
/// 35001 and belongs to [`crate::preisanfrage`].
pub const BESTELLUNG_PIDS: &[u32] = &[17001];

/// ORDERS 17009 — „Anzeige Gerätewechselabsicht".
pub const ANKUENDIGUNG_PIDS: &[u32] = &[17009];

/// The REQOTE that opens a Geräteübernahme, for cross-referencing only.
///
/// Owned by [`crate::preisanfrage`] — this workflow never sees it, and names it
/// only so the two legs of the Use-Case are legible from one place.
pub const ANFRAGE_PID: Pruefidentifikator = Pruefidentifikator::const_new(35001);

/// QUOTES 15001 — „Geräteübernahmeangebot", answered by [`crate::preisanfrage`].
pub const ANGEBOT_PID: Pruefidentifikator = Pruefidentifikator::const_new(15001);

/// ORDRSP 19001 — „Bestellbestätigung" (positive answer to 17001).
pub const BESTAETIGUNG_PID: Pruefidentifikator = Pruefidentifikator::const_new(19001);

/// ORDRSP 19002 — „Ablehnung der Bestellung" (negative answer to 17001).
pub const ABLEHNUNG_PID: Pruefidentifikator = Pruefidentifikator::const_new(19002);

/// ORDRSP 19015 / 19016 — the MSBA's answer to a Gerätewechselabsicht:
/// 19015 carries `ZB4`/`ZB5`, 19016 the refusals `E17`/`Z07` — see the module
/// docs.
pub const GERAETEWECHSELABSICHT_PIDS: (u32, u32) = (19015, 19016);

/// Werktage for the Geräteübernahmeangebot (Kap. 3.2.2 Nr. 2 / AWH 4.2.2 Nr. 2).
///
/// Owned by [`crate::preisanfrage`]; restated here because the Bestellfrist
/// below is counted from the ÜT of the Angebot.
pub const ANGEBOT_FRIST_WT: u32 = 4;

/// Werktage the MSBN has to order against a standing Angebot
/// (Kap. 3.2.2 Nr. 3 / AWH 4.2.2 Nr. 3).
pub const BESTELLUNG_FRIST_WT: u32 = 3;

/// Werktage for the Bestellbestätigung — „Unverzüglich, jedoch spätester ÜT ist
/// der 2. WT nach dem ÜT von Nr. 3" (Kap. 3.2.2 Nr. 4 / AWH 4.2.2 Nr. 4).
pub const BESTAETIGUNG_FRIST_WT: u32 = 2;

/// The [`mako_fristen::vorlauf`] key for the window in which the MSBA must
/// answer an Anzeige Gerätewechselabsicht
/// (Kap. 3.1.2 Nr. 2 / AWH 4.1.2 Nr. 2 — spätester ÜT ist der 2. WT davor).
///
/// A Vorlauffrist, not an Antwortfrist: it is anchored on the Termin the
/// *message* carries, so it can already be in the past when the Anzeige
/// arrives. That is not an error in the arithmetic — it is a Vorlauffrist the
/// MSBN failed to observe, and `E17` is the code for it.
///
/// Read from the table for the same reason as
/// [`GERAETEWECHSEL_TERMIN_VORLAUF_KEY`]: the `2` was a second copy of the
/// Festlegung here, and the catalogued row — citation and all — was the copy
/// nothing reached.
pub const GERAETEWECHSELABSICHT_ANTWORT_KEY: &str = "wim.antwort-geraetewechselabsicht";

/// The [`mako_fristen::vorlauf`] key for the Mindestvorlaufzeit between the
/// Anzeige der Gerätewechselabsicht and the Gerätewechseltermin
/// (Kap. 3.1.2 Nr. 1 / AWH 4.1.2 Nr. 1 — frühestens am 4. folgenden Werktag).
///
/// The number itself lives in the Vorlauffrist table and is read from there.
/// A copy here was a second place for the Festlegung to be edited, and it was
/// the copy nothing checked against.
pub const GERAETEWECHSEL_TERMIN_VORLAUF_KEY: &str = "wim.geraetewechsel-termin";

/// Deadline label for the ORDRSP answer window on a Bestellung (2 Werktage).
pub const ORDRSP_DEADLINE_LABEL: &str = "wim-geraeteubernahme-ordrsp-deadline";

/// Deadline label for the ORDRSP answer window on a Gerätewechselabsicht.
///
/// Distinct from [`ORDRSP_DEADLINE_LABEL`] because the two are anchored
/// differently — one on the arrival instant, one on a date in the payload — and
/// an operator queue that cannot tell them apart cannot state why an entry is
/// due when it is.
pub const GERAETEWECHSELABSICHT_DEADLINE_LABEL: &str = "wim-geraetewechselabsicht-ordrsp-deadline";

/// The Entscheidungsbaum that answers an inbound ORDERS, per Sparte.
///
/// Returns `None` for a PID this workflow does not answer.
#[must_use]
pub const fn ordrsp_ebd(orders_pid: u32, sparte: Sparte) -> Option<&'static str> {
    use mako_pruefung::codes as c;
    match (orders_pid, sparte) {
        (17001, Sparte::Strom) => Some(c::EBD_BESTELLUNG_GERAETEUEBERNAHME),
        (17001, Sparte::Gas) => Some(c::EBD_BESTELLUNG_GERAETEUEBERNAHME_GAS),
        (17009, Sparte::Strom) => Some(c::EBD_GERAETEWECHSELABSICHT),
        (17009, Sparte::Gas) => Some(c::EBD_GERAETEWECHSELABSICHT_GAS),
        _ => None,
    }
}

/// The ORDRSP answer PID for an inbound ORDERS and the Antwortcode it is
/// answered with.
///
/// The **code picks the PID**, never a boolean the caller passes alongside it.
/// On a Bestellung the code's cluster does: `E_0247`'s Zustimmung rides 19001,
/// its Ablehnung 19002 (ORDRSP AHB 1.1b Kap. 4.9.2). On a Gerätewechselabsicht
/// the cluster does not — `ZB5` sits in the Ablehnungs-Codeliste `S_0066` and
/// still rides the Bestätigung 19015 — so the AHB's own lists decide (Kap.
/// 4.10, S. 46: `[38]` „Möglicher Wert: ZB4 oder ZB5", `[39]` „Möglicher Wert:
/// E17 oder Z07"). `None` for a code neither list names.
#[must_use]
pub fn ordrsp_antwort_pid(
    orders_pid: u32,
    code: &mako_pruefung::codes::AntwortCode,
) -> Option<u32> {
    match (orders_pid, code.code) {
        (17001, _) => Some(if code.ist_zustimmung()? { 19001 } else { 19002 }),
        (17009, "ZB4" | "ZB5") => Some(GERAETEWECHSELABSICHT_PIDS.0),
        (17009, "E17" | "Z07") => Some(GERAETEWECHSELABSICHT_PIDS.1),
        _ => None,
    }
}

/// `true` for the ORDRSP that refuses the order: 19002 „Ablehnung Bestellung"
/// and 19016 „Ablehnung Gerätewechselabsicht". A 19015 with `ZB5` is not one.
#[must_use]
pub const fn ist_ablehnung(antwort_pid: u32) -> bool {
    matches!(antwort_pid, 19002 | 19016)
}

/// `BGM` DE 1001 of the ORDRSP: `Z10` „Geräteübernahme" on 19001/19002 (ORDRSP
/// AHB 1.1b Kap. 4.9.2), `Z13` „Gerätewechselabsicht" on 19015/19016 (Kap.
/// 4.10).
const fn ordrsp_dokumentcode(antwort_pid: u32) -> Option<&'static str> {
    match antwort_pid {
        19001 | 19002 => Some("Z10"),
        19015 | 19016 => Some("Z13"),
        _ => None,
    }
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// References from ORDERS AHB 1.1b, ch. 4.9.2 (pp. 75–76) and 4.10 (pp. 79–80).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "art", rename_all = "snake_case")]
pub enum Bestellbezug {
    /// 17001 references an offer and its ordered positions.
    Angebot {
        /// SG1 RFF+AAG.
        angebotsnummer: Option<String>,
        /// RFF+Z03, in line order.
        positionen: Vec<String>,
    },
    /// 17009 identifies the Messlokation and the devices involved.
    Wechsel {
        /// LOC+172.
        melo_id: Option<MeLo>,
        /// RFF+Z09, in line order.
        geraetenummern: Vec<DeviceId>,
    },
}

/// Correlation key of a confirmed Gerätewechsel at the MSBA: the MSBA's MP-ID
/// and the Messlokation of the 17009. The Nachlauf messages name no ORDERS —
/// a 21010, 21036 or Zählerstand MSCONS finds its chain by these two alone.
#[must_use]
pub fn wechsel_key(msba: &str, melo: &str) -> String {
    format!("wim-geraetewechsel:{msba}:{melo}")
}

/// What the MSBN reports to the MSBA after a confirmed Gerätewechsel (WiM
/// Strom Teil 1 Kap. 3.1.2 Nr. 3, 5 and 6, S. 46–48; AWH WiM Gas 2.0 Kap.
/// 4.1.2, S. 49–50).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Nachlauf {
    /// Nr. 3 — `BGM` DE 1004 of the IFTSTA 21010 „Zeitpunkt Übernahme des
    /// Messstellenbetriebs", due „Unverzüglich nach Übernahme".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uebernahme: Option<String>,
    /// Nr. 6 — the IFTSTA 21036 and its verdict against the 3. WT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ausbau: Option<GemeldeterAusbau>,
    /// Nr. 5 — the Zählerstand MSCONS (13017 Strom, 13002 Gas).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zaehlerstand: Option<Zaehlerstand>,
}

/// A received IFTSTA 21036 and its deadline verdict.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GemeldeterAusbau {
    /// `BGM` DE 1004 of the 21036.
    pub dokument: String,
    /// The removal, its receipt and both cutoffs it anchors.
    pub notice: crate::geraetewechsel::RemovalNotice,
}

/// A received Zählerstand MSCONS and its verdict.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Zaehlerstand {
    /// 13017 (Strom) or 13002 (Gas).
    pub pid: u32,
    /// `BGM` DE 1004 of the MSCONS.
    pub dokument: String,
    /// Original interchange receipt — lateness is measured on it.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    /// Measured against the Ausbau, once one is recorded.
    pub befund: ZaehlerstandBefund,
}

/// The Zählerstand against its Sparte's window after the Ausbau.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "art", rename_all = "snake_case")]
pub enum ZaehlerstandBefund {
    /// Received by the last permissible Berlin day.
    Fristgerecht {
        /// Last permissible receipt day.
        faellig_am: time::Date,
    },
    /// Received after it — a Frist breach by the MSBN.
    Verspaetet {
        /// Last permissible receipt day.
        faellig_am: time::Date,
    },
    /// No 21036 recorded yet: the window has no anchor, so nothing is
    /// measured. A later 21036 measures it.
    Unverankert,
}

/// The message a [`GeraeteubernahmeCommand::ReceiveNachlauf`] carries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "art", rename_all = "snake_case")]
pub enum Nachlaufmeldung {
    /// IFTSTA 21010 „Zeitpunkt Übernahme des Messstellenbetriebs" (Nr. 3).
    Uebernahme,
    /// IFTSTA 21036 „Zeitpunkt des Geräteausbaus" (Nr. 6), `SG15 DTM+293`.
    Ausbau {
        /// The removal instant.
        #[serde(with = "time::serde::rfc3339")]
        removed_at: OffsetDateTime,
    },
    /// Zählerstand MSCONS (Nr. 5): 13017 Strom, 13002 Gas.
    Zaehlerstand {
        /// The MSCONS PID.
        pid: u32,
    },
}

/// The Zählerstand PID of `sparte` (WiM Teil 1 Kap. 3.1.2 Nr. 5; AWH WiM Gas
/// 2.0 Kap. 4.1.2 Nr. 5).
#[must_use]
pub const fn zaehlerstand_pid(sparte: Sparte) -> u32 {
    match sparte {
        Sparte::Strom => 13_017,
        Sparte::Gas => 13_002,
    }
}

fn zaehlerstand_befund(
    nachlauf: &Nachlauf,
    received_at: OffsetDateTime,
) -> Result<ZaehlerstandBefund, WorkflowError> {
    let Some(reading) = nachlauf
        .ausbau
        .as_ref()
        .and_then(|a| a.notice.reading.as_ref())
    else {
        return Ok(ZaehlerstandBefund::Unverankert);
    };
    let eingang = mako_fristen::checked_in_berlin(received_at)
        .ok_or_else(|| WorkflowError::rejected("receipt outside the Berlin calendar"))?
        .date();
    Ok(if eingang > reading.due_on {
        ZaehlerstandBefund::Verspaetet {
            faellig_am: reading.due_on,
        }
    } else {
        ZaehlerstandBefund::Fristgerecht {
            faellig_am: reading.due_on,
        }
    })
}

/// Events emitted by the WiM Geräteübernahme workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum GeraeteubernahmeEvent {
    /// The original ORDERS arrived under a new delivery reference.
    OrderRedelivered {
        /// UNH DE 0062 of this delivery.
        message_ref: MessageRef,
    },
    /// An ORDERS 17001 Bestellung or 17009 Anzeige Gerätewechselabsicht arrived.
    OrdersEmpfangen {
        /// ORDERS PID (17001 or 17009).
        pid: Pruefidentifikator,
        /// MP-ID of the incoming Messstellenbetreiber (MSBN) — the sender.
        msbn: MarktpartnerCode,
        /// MP-ID of this party, the abgebender MSB (MSBA) — the receiver.
        msba: MarktpartnerCode,
        /// Business content independent of the delivery's UNH.
        content_digest: String,
        /// References from the selected ORDERS column.
        bezug: Bestellbezug,
        /// Creation time from DTM+137 in CCYYMMDDHHMM UTC.
        document_date: Option<String>,
        /// The date the order asks for: the Übernahmezeitpunkt on a 17001, the
        /// Gerätewechseltermin on a 17009 (YYYYMMDD).
        termin: Option<String>,
        /// `UNH` DE 0062 of the ORDERS, which the APERAK names in `RFF+ACE`.
        message_ref: MessageRef,
        /// `BGM` DE 1004 of the ORDERS, which the ORDRSP names in `SG1 RFF+ON`
        /// (ORDRSP AHB 1.1b Hinweise `[518]` and `[535]`).
        orders_nummer: String,
        /// Sparte of the interchange — it picks the Entscheidungsbaum.
        sparte: Sparte,
    },
    /// The ORDERS passed AHB validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// The ORDRSP answer went out.
    AntwortGesendet {
        /// 19001/19002 for a Bestellung, 19015/19016 for a Gerätewechselabsicht.
        pruefidentifikator: Pruefidentifikator,
        /// `SG2 AJT` DE 4465 — the Prüfschritt code.
        antwort_code: String,
        /// The Entscheidungsbaum the code was resolved against.
        antwort_ebd: String,
        /// `true` when the answer refuses the order ([`ist_ablehnung`]): the
        /// process ends. A `ZB5` on 19015 is not a refusal.
        abgelehnt: bool,
        /// What the operator reads beside the code — for `E17`, the earliest
        /// Gerätewechseltermin the MSBN could still have named. Never on the
        /// wire: the 19016 has no `FTX`.
        begruendung: Option<String>,
    },
    /// The physical device transfer completed.
    Abgeschlossen {
        /// Gerätenummer confirmed at transfer.
        device_id: DeviceId,
    },
    /// The order was refused before it could be answered (AHB validation).
    Abgelehnt {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A registered deadline fired.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
    /// The MSBN's IFTSTA 21010 reached its Gerätewechsel (Kap. 3.1.2 Nr. 3).
    UebernahmeGemeldet {
        /// `BGM` DE 1004 of the 21010.
        dokument: String,
    },
    /// The MSBN's IFTSTA 21036 reached its Gerätewechsel (Kap. 3.1.2 Nr. 6).
    AusbauGemeldet {
        /// The 21036 and its verdict.
        ausbau: GemeldeterAusbau,
    },
    /// The Zählerstand MSCONS reached its Gerätewechsel (Kap. 3.1.2 Nr. 5).
    ZaehlerstandEmpfangen {
        /// The reading and its verdict.
        zaehlerstand: Zaehlerstand,
    },
    /// A Zählerstand received before the 21036 is measured once it arrives.
    ZaehlerstandBewertet {
        /// The verdict.
        befund: ZaehlerstandBefund,
    },
}

impl EventPayload for GeraeteubernahmeEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::OrderRedelivered { .. } => "WimGeraeteubernahmeOrderRedelivered",
            Self::OrdersEmpfangen { .. } => "WimGeraeteubernahmeOrdersEmpfangen",
            Self::ValidationPassed { .. } => "WimGeraeteubernahmeValidationPassed",
            Self::AntwortGesendet { .. } => "WimGeraeteubernahmeAntwortGesendet",
            Self::Abgeschlossen { .. } => "WimGeraeteubernahmeAbgeschlossen",
            Self::Abgelehnt { .. } => "WimGeraeteubernahmeAbgelehnt",
            Self::DeadlineExpired { .. } => "WimGeraeteubernahmeDeadlineExpired",
            Self::UebernahmeGemeldet { .. } => "WimGeraeteubernahmeUebernahmeGemeldet",
            Self::AusbauGemeldet { .. } => "WimGeraeteubernahmeAusbauGemeldet",
            Self::ZaehlerstandEmpfangen { .. } => "WimGeraeteubernahmeZaehlerstandEmpfangen",
            Self::ZaehlerstandBewertet { .. } => "WimGeraeteubernahmeZaehlerstandBewertet",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::OrdersEmpfangen {
                pid, orders_nummer, ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(orders_nummer.clone()),
            }),
            Self::AntwortGesendet {
                pruefidentifikator, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            Self::UebernahmeGemeldet { dokument } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(21_010),
                message_ref: Some(dokument.clone()),
            }),
            Self::AusbauGemeldet { ausbau } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(21_036),
                message_ref: Some(ausbau.dokument.clone()),
            }),
            Self::ZaehlerstandEmpfangen { zaehlerstand } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(zaehlerstand.pid),
                message_ref: Some(zaehlerstand.dokument.clone()),
            }),
            Self::OrderRedelivered { .. }
            | Self::ValidationPassed { .. }
            | Self::Abgeschlossen { .. }
            | Self::Abgelehnt { .. }
            | Self::DeadlineExpired { .. }
            | Self::ZaehlerstandBewertet { .. } => None,
        }
    }

    /// The ORDRSP states its `AJT` code and the tree it was resolved against;
    /// the wire Codeliste (`S_`/`G_`) is resolved from it on read.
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

/// Business data captured from the inbound ORDERS.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GeraeteubernahmeData {
    /// ORDERS PID (17001 or 17009).
    pub pid: Pruefidentifikator,
    /// MP-ID of the incoming Messstellenbetreiber (MSBN).
    pub msbn: MarktpartnerCode,
    /// MP-ID of this party, the abgebender MSB (MSBA).
    pub msba: MarktpartnerCode,
    /// References from the selected ORDERS column.
    pub bezug: Bestellbezug,
    /// Device confirmed at transfer.
    pub uebernommenes_geraet: Option<DeviceId>,
    /// Creation time from DTM+137 in CCYYMMDDHHMM UTC.
    pub document_date: Option<String>,
    /// Übernahmezeitpunkt (17001) or Gerätewechseltermin (17009).
    pub termin: Option<String>,
    /// EDIFACT message reference of the ORDERS.
    pub message_ref: MessageRef,
    /// `BGM` DE 1004 of the ORDERS, echoed in the ORDRSP's `SG1 RFF+ON`.
    pub orders_nummer: String,
    /// Business content independent of the delivery's UNH.
    pub content_digest: String,
    /// Sparte of the interchange.
    pub sparte: Sparte,
    /// What the MSBN reported after a confirmed 17009.
    #[serde(default)]
    pub nachlauf: Nachlauf,
}

/// State of a single WiM Geräteübernahme / Gerätewechsel process stream.
///
/// ```text
/// New → OrdersEmpfangen → ValidationPassed → Beantwortet → Abgeschlossen
///                       ↘ Abgelehnt (AHB validation)   ↘ Abgelehnt (Ablehnungscode)
///       open answer window → FristAbgelaufen (late answer still accepted)
/// ```
///
/// `Beantwortet` is reached by a Zustimmungscode and `Abgelehnt` by an
/// Ablehnungscode — the cluster decides, not the caller.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum GeraeteubernahmeState {
    /// No events yet.
    #[default]
    New,
    /// ORDERS received; AHB validation result not yet applied.
    OrdersEmpfangen(GeraeteubernahmeData),
    /// Validation passed; the ORDRSP answer is owed.
    ValidationPassed(GeraeteubernahmeData),
    /// A Zustimmung went out; the physical work is outstanding.
    Beantwortet(GeraeteubernahmeData),
    /// Device transfer completed.
    Abgeschlossen(GeraeteubernahmeData),
    /// Refused — AHB validation or an Ablehnungscode.
    Abgelehnt {
        /// Original addressed order.
        order: GeraeteubernahmeData,
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Teil 1 Kap. 3.1.2 / 3.2.2 give the MSBA its ORDRSP windows and no consequence of missing them. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<GeraeteubernahmeState>,
    },
}

impl GeraeteubernahmeState {
    /// Returns `true` if the process is in a terminal state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Abgeschlossen(_) | Self::Abgelehnt { .. })
    }

    /// Stable string label for the current variant.
    #[must_use]
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::OrdersEmpfangen(_) => "OrdersEmpfangen",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::Beantwortet(_) => "Beantwortet",
            Self::Abgeschlossen(_) => "Abgeschlossen",
            Self::Abgelehnt { .. } => "Abgelehnt",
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

impl GeraeteubernahmeState {
    /// The 17009 this process confirmed — `Beantwortet` with `ZB4`/`ZB5`, or
    /// `Abgeschlossen` after it.
    fn bestaetigter_wechsel(&self) -> Option<&GeraeteubernahmeData> {
        match self.offen() {
            Self::Beantwortet(data) | Self::Abgeschlossen(data) if data.pid.as_u32() == 17_009 => {
                Some(data)
            }
            _ => None,
        }
    }

    /// Whether this process takes `meldung` from `sender` to `receiver` about
    /// `location` as the next step of its Gerätewechsel.
    ///
    /// It must be the confirmed 17009 of the same MSBN and MSBA at the same
    /// Messlokation; a Zählerstand must be its Sparte's PID (SR-1402). A
    /// repeat of the recorded document is taken — it changes nothing — and
    /// another document for a step already recorded is not, so a stray
    /// message never overwrites the chain and stays with its own process.
    #[must_use]
    pub fn nimmt_nachlauf(
        &self,
        meldung: &Nachlaufmeldung,
        sender: &str,
        receiver: &str,
        location: &str,
        dokument: &str,
    ) -> bool {
        let Some(data) = self.bestaetigter_wechsel() else {
            return false;
        };
        let Bestellbezug::Wechsel {
            melo_id: Some(melo),
            ..
        } = &data.bezug
        else {
            return false;
        };
        if data.msbn.as_str() != sender
            || data.msba.as_str() != receiver
            || melo.as_str() != location
        {
            return false;
        }
        let n = &data.nachlauf;
        match meldung {
            Nachlaufmeldung::Uebernahme => n.uebernahme.as_deref().is_none_or(|d| d == dokument),
            Nachlaufmeldung::Ausbau { .. } => {
                n.ausbau.as_ref().is_none_or(|a| a.dokument == dokument)
            }
            Nachlaufmeldung::Zaehlerstand { pid } => {
                *pid == zaehlerstand_pid(data.sparte)
                    && n.zaehlerstand
                        .as_ref()
                        .is_none_or(|z| z.dokument == dokument)
            }
        }
    }
}

fn with_nachlauf(
    state: GeraeteubernahmeState,
    record: impl FnOnce(&mut Nachlauf),
) -> GeraeteubernahmeState {
    match state {
        GeraeteubernahmeState::Beantwortet(mut data) => {
            record(&mut data.nachlauf);
            GeraeteubernahmeState::Beantwortet(data)
        }
        GeraeteubernahmeState::Abgeschlossen(mut data) => {
            record(&mut data.nachlauf);
            GeraeteubernahmeState::Abgeschlossen(data)
        }
        other => other,
    }
}

impl mako_engine::workflow::OccupiesBusinessKey for GeraeteubernahmeState {
    fn occupies_business_key(&self) -> bool {
        !matches!(self, Self::New)
    }
}

// ── What the answer states beyond its code ────────────────────────────────────

/// What an ORDRSP answer states beyond its `AJT` code — facts only the MSBA
/// holds, supplied with [`GeraeteubernahmeCommand::DispatchAntwort`].
///
/// ORDRSP AHB 1.1b makes each one Muss on one column and on no other, so the
/// workflow refuses a missing one by name and an inapplicable one too: a
/// segment the column does not list fails the receiver's validation.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AntwortAngaben {
    /// `SG6 CTA`/`COM` — Muss on 19001 and 19002, Hinweis `[500]` „Angabe
    /// eines technischen Ansprechpartners für die Geräteübernahme" (Kap.
    /// 4.9.2, S. 44).
    pub ansprechpartner: Option<Ansprechpartner>,
    /// `SG3 NAD+Z22` „Lieferadresse für Altgeräte" — Muss on 19015 under
    /// `[41]` „wenn SG2 AJT … DE4465 mit Wert ZB5 vorhanden" (Kap. 4.10,
    /// S. 48): where the MSBN removes the devices, it ships them here.
    pub lieferadresse: Option<Lieferadresse>,
    /// `SG3 NAD+VY` — the Eigentümer's MP-ID, Muss on 19016 under `[42]`
    /// „Wenn SG2 AJT+Z07 … vorhanden" (Kap. 4.10, S. 47), Hinweis `[536]`.
    pub eigentuemer: Option<MarktpartnerCode>,
}

/// The MSBA's technischer Ansprechpartner for the Geräteübernahme (`SG6`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ansprechpartner {
    /// `CTA` DE 3412 — the contact's name.
    pub name: String,
    /// One `COM` each; at least one, and each code at most once (`[1P0..1]`).
    pub kommunikation: Vec<Kommunikationsweg>,
}

impl Ansprechpartner {
    /// The `CTA`/`COM` group as the outbound payload carries it.
    #[must_use]
    pub fn to_payload(&self) -> mako_engine::payload::Ansprechpartner {
        mako_engine::payload::Ansprechpartner {
            name: self.name.clone(),
            kommunikation: self
                .kommunikation
                .iter()
                .map(|k| mako_engine::payload::Kommunikationsweg {
                    art: match k {
                        Kommunikationsweg::Email(_) => "email",
                        Kommunikationsweg::Telefon(_) => "telefon",
                        Kommunikationsweg::Telefax(_) => "telefax",
                        Kommunikationsweg::WeiteresTelefon(_) => "weiteres_telefon",
                        Kommunikationsweg::Handy(_) => "handy",
                    }
                    .to_owned(),
                    adresse: k.adresse().to_owned(),
                })
                .collect(),
        }
    }
}

/// A `COM` channel: DE 3155 the code, DE 3148 the address.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "art", content = "adresse", rename_all = "snake_case")]
pub enum Kommunikationsweg {
    /// `EM` Elektronische Post — must contain „@" and „." (`[939]`).
    Email(String),
    /// `TE` Telefon — „+" then digits only (`[940]`).
    Telefon(String),
    /// `FX` Telefax — „+" then digits only (`[940]`).
    Telefax(String),
    /// `AJ` weiteres Telefon — „+" then digits only (`[940]`).
    WeiteresTelefon(String),
    /// `AL` Handy — „+" then digits only (`[940]`).
    Handy(String),
}

impl Kommunikationsweg {
    /// `COM` DE 3155.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Email(_) => "EM",
            Self::Telefon(_) => "TE",
            Self::Telefax(_) => "FX",
            Self::WeiteresTelefon(_) => "AJ",
            Self::Handy(_) => "AL",
        }
    }

    /// `COM` DE 3148.
    #[must_use]
    pub fn adresse(&self) -> &str {
        match self {
            Self::Email(a)
            | Self::Telefon(a)
            | Self::Telefax(a)
            | Self::WeiteresTelefon(a)
            | Self::Handy(a) => a,
        }
    }
}

/// `SG3 NAD+Z22` „Name und Lieferadresse für Altgeräte" (Kap. 4.10, S. 48).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Lieferadresse {
    /// DE 3036 — the company name (DE 3045 `Z02` „Struktur der
    /// Firmenbezeichnung").
    pub name: String,
    /// DE 3042 — Straße und Hausnummer oder Postfach.
    pub strasse: String,
    /// DE 3164 — Ort.
    pub ort: String,
    /// DE 3251 — Postleitzahl; Muss where the country has one (`[40]`).
    pub postleitzahl: Option<String>,
    /// DE 3207 — ISO 3166-1 country code.
    pub land: String,
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the WiM Geräteübernahme workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum GeraeteubernahmeCommand {
    /// An inbound ORDERS 17001 or 17009 accepted from the AS4 layer.
    ///
    /// Domain fields are extracted and AHB validation is performed at the
    /// transport boundary **before** this command is constructed.
    ReceiveOrders {
        /// ORDERS PID (17001 or 17009).
        pid: Pruefidentifikator,
        /// MP-ID of the message sender (MSBN).
        sender: MarktpartnerCode,
        /// MP-ID of the message receiver (this party, MSBA).
        receiver: MarktpartnerCode,
        /// Business content independent of the delivery's UNH.
        content_digest: String,
        /// References from the selected ORDERS column.
        bezug: Bestellbezug,
        /// Creation time from DTM+137 in CCYYMMDDHHMM UTC.
        document_date: Option<String>,
        /// Übernahmezeitpunkt (17001) or Gerätewechseltermin (17009), YYYYMMDD.
        termin: Option<String>,
        /// EDIFACT message reference (`UNH` DE 0062).
        message_ref: MessageRef,
        /// `BGM` DE 1004 of the ORDERS — the ORDRSP names it in `SG1 RFF+ON`.
        orders_nummer: String,
        /// `true` if AHB profile validation succeeded.
        validation_passed: bool,
        /// Validation issues, for the `Abgelehnt` event.
        validation_errors: Vec<String>,
        /// Sparte of the interchange, from the recipient MP-ID.
        sparte: Sparte,
        /// Arrival instant, for the answer deadline.
        received_at: OffsetDateTime,
    },
    /// Send the ORDRSP answer.
    ///
    /// `antwort_code` must be published by the tree [`ordrsp_ebd`] resolves for
    /// this ORDERS and Sparte. The **code** picks 19001 or 19002 (resp. 19015 or
    /// 19016, [`ordrsp_antwort_pid`]) — passing a boolean alongside the code
    /// lets the two disagree, which is how a Zustimmung ends up on an
    /// Ablehnungs-PID.
    DispatchAntwort {
        /// `SG2 AJT` DE 4465 — the Prüfschritt code.
        antwort_code: String,
        /// Free-text Begründung, where the code needs one.
        bemerkung: Option<String>,
        /// What the answer's column makes Muss beyond the code.
        angaben: AntwortAngaben,
    },
    /// A Nachlauf message of a confirmed Gerätewechsel arrived: the 21010,
    /// the 21036 or the Zählerstand MSCONS. Accepted exactly when
    /// [`GeraeteubernahmeState::nimmt_nachlauf`] says so.
    ReceiveNachlauf {
        /// Which message, and what it carries.
        meldung: Nachlaufmeldung,
        /// MP-ID of the sender — the MSBN.
        sender: MarktpartnerCode,
        /// MP-ID of the receiver — this MSBA.
        receiver: MarktpartnerCode,
        /// The Messlokation the message names.
        location: MeLo,
        /// `BGM` DE 1004 of the message.
        dokument: String,
        /// Original interchange receipt.
        received_at: OffsetDateTime,
    },
    /// Confirm that the physical device transfer is complete.
    ConfirmTransfer {
        /// Gerätenummer confirmed at transfer.
        device_id: DeviceId,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl CommandPayload for GeraeteubernahmeCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// WiM Geräteübernahme / Gerätewechsel workflow — the **MSBA side**.
pub struct WimGeraeteubernahmeWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// Both ORDRSP windows are open while the MSBA still owes its answer
/// (`OrdersEmpfangen`, `ValidationPassed`).
fn window_open(label: &str, state: &GeraeteubernahmeState) -> bool {
    matches!(
        label,
        ORDRSP_DEADLINE_LABEL | GERAETEWECHSELABSICHT_DEADLINE_LABEL
    ) && matches!(
        state,
        GeraeteubernahmeState::OrdersEmpfangen(_) | GeraeteubernahmeState::ValidationPassed(_)
    )
}

impl Workflow for WimGeraeteubernahmeWorkflow {
    type State = GeraeteubernahmeState;
    type Event = GeraeteubernahmeEvent;
    type Command = GeraeteubernahmeCommand;

    const DEADLINE_LABELS: &'static [&'static str] =
        &[ORDRSP_DEADLINE_LABEL, GERAETEWECHSELABSICHT_DEADLINE_LABEL];

    /// Deadline compensation for the two ORDRSP answer windows.
    ///
    /// | Label | Open while | Frist |
    /// |---|---|---|
    /// | [`ORDRSP_DEADLINE_LABEL`] | `OrdersEmpfangen` / `ValidationPassed` | 2 WT nach dem ÜT der Bestellung |
    /// | [`GERAETEWECHSELABSICHT_DEADLINE_LABEL`] | `OrdersEmpfangen` / `ValidationPassed` | 2 WT vor dem Gerätewechseltermin |
    ///
    /// Once the ORDRSP is out the window is closed: a `Beantwortet` process
    /// waits for the physical work, not for an answer.
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| GeraeteubernahmeCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            GeraeteubernahmeState::FristAbgelaufen { offen, .. }
                if !matches!(event, GeraeteubernahmeEvent::OrderRedelivered { .. }) =>
            {
                *offen
            }
            other => other,
        };
        match event {
            GeraeteubernahmeEvent::OrdersEmpfangen {
                pid,
                msbn,
                msba,
                bezug,
                document_date,
                termin,
                message_ref,
                orders_nummer,
                content_digest,
                sparte,
            } => GeraeteubernahmeState::OrdersEmpfangen(GeraeteubernahmeData {
                pid: *pid,
                msbn: msbn.clone(),
                msba: msba.clone(),
                bezug: bezug.clone(),
                uebernommenes_geraet: None,
                document_date: document_date.clone(),
                termin: termin.clone(),
                message_ref: message_ref.clone(),
                orders_nummer: orders_nummer.clone(),
                content_digest: content_digest.clone(),
                sparte: *sparte,
                nachlauf: Nachlauf::default(),
            }),
            GeraeteubernahmeEvent::ValidationPassed { .. } => {
                if let GeraeteubernahmeState::OrdersEmpfangen(data) = state {
                    GeraeteubernahmeState::ValidationPassed(data)
                } else {
                    state
                }
            }
            GeraeteubernahmeEvent::AntwortGesendet {
                abgelehnt,
                antwort_code,
                antwort_ebd,
                begruendung,
                ..
            } => match state {
                GeraeteubernahmeState::ValidationPassed(data) => {
                    if *abgelehnt {
                        GeraeteubernahmeState::Abgelehnt {
                            order: data,
                            reason: match begruendung {
                                Some(text) => format!("{antwort_ebd} {antwort_code}: {text}"),
                                None => format!("{antwort_ebd} {antwort_code}"),
                            },
                        }
                    } else {
                        GeraeteubernahmeState::Beantwortet(data)
                    }
                }
                other => other,
            },
            GeraeteubernahmeEvent::Abgeschlossen { device_id } => match state {
                GeraeteubernahmeState::Beantwortet(mut data) => {
                    data.uebernommenes_geraet = Some(device_id.clone());
                    GeraeteubernahmeState::Abgeschlossen(data)
                }
                other => other,
            },
            GeraeteubernahmeEvent::Abgelehnt { reason } => match state {
                GeraeteubernahmeState::OrdersEmpfangen(order) => GeraeteubernahmeState::Abgelehnt {
                    order,
                    reason: reason.clone(),
                },
                other => other,
            },
            GeraeteubernahmeEvent::UebernahmeGemeldet { dokument } => {
                with_nachlauf(state, |n| n.uebernahme = Some(dokument.clone()))
            }
            GeraeteubernahmeEvent::AusbauGemeldet { ausbau } => {
                with_nachlauf(state, |n| n.ausbau = Some(ausbau.clone()))
            }
            GeraeteubernahmeEvent::ZaehlerstandEmpfangen { zaehlerstand } => {
                with_nachlauf(state, |n| n.zaehlerstand = Some(zaehlerstand.clone()))
            }
            GeraeteubernahmeEvent::ZaehlerstandBewertet { befund } => with_nachlauf(state, |n| {
                if let Some(z) = n.zaehlerstand.as_mut() {
                    z.befund = befund.clone();
                }
            }),
            GeraeteubernahmeEvent::OrderRedelivered { .. } => state,
            GeraeteubernahmeEvent::DeadlineExpired { label, .. } => match state {
                GeraeteubernahmeState::OrdersEmpfangen(_)
                | GeraeteubernahmeState::ValidationPassed(_) => {
                    GeraeteubernahmeState::FristAbgelaufen {
                        label: label.to_string(),
                        offen: Box::new(state),
                    }
                }
                other => other,
            },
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
            GeraeteubernahmeCommand::ReceiveOrders {
                pid,
                sender,
                receiver,
                bezug,
                document_date,
                termin,
                message_ref,
                orders_nummer,
                validation_passed,
                validation_errors,
                content_digest,
                sparte,
                received_at,
            } => {
                let validation_error = (!validation_passed).then(|| validation_errors.join("; "));
                let acknowledgement = aperak(
                    &receiver,
                    &sender,
                    message_ref.as_str(),
                    &orders_nummer,
                    document_date.as_deref(),
                    sparte,
                    validation_error.as_deref(),
                );
                let previous = match state {
                    GeraeteubernahmeState::OrdersEmpfangen(order)
                    | GeraeteubernahmeState::ValidationPassed(order)
                    | GeraeteubernahmeState::Beantwortet(order)
                    | GeraeteubernahmeState::Abgeschlossen(order)
                    | GeraeteubernahmeState::Abgelehnt { order, .. } => Some(order),
                    _ => None,
                };
                if let Some(order) = previous {
                    if order.content_digest != content_digest
                        || order.pid != pid
                        || order.msbn != sender
                        || order.msba != receiver
                        || order.sparte != sparte
                        || order.orders_nummer != orders_nummer
                    {
                        return Err(WorkflowError::rejected(
                            "the addressed order already exists with different content",
                        ));
                    }
                    return Ok(WorkflowOutput::with_outbox(
                        vec![GeraeteubernahmeEvent::OrderRedelivered { message_ref }],
                        vec![acknowledgement],
                    ));
                }
                if !GERAETEUBERNAHME_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "PID {} is not answered by this workflow (expected {GERAETEUBERNAHME_PIDS:?})",
                        pid.as_u32(),
                    )));
                }
                if !matches!(
                    (pid.as_u32(), &bezug),
                    (17001, Bestellbezug::Angebot { .. }) | (17009, Bestellbezug::Wechsel { .. })
                ) {
                    return Err(WorkflowError::rejected(
                        "ORDERS references disagree with the PID".to_owned(),
                    ));
                }
                let mut events = vec![GeraeteubernahmeEvent::OrdersEmpfangen {
                    pid,
                    msbn: sender,
                    msba: receiver,
                    bezug,
                    document_date,
                    termin: termin.clone(),
                    message_ref: message_ref.clone(),
                    orders_nummer,
                    content_digest,
                    sparte,
                }];

                if let Some(reason) = validation_error {
                    events.push(GeraeteubernahmeEvent::Abgelehnt { reason });
                    return Ok(WorkflowOutput::with_outbox(events, vec![acknowledgement]));
                }

                // The Mindestvorlaufzeit, before any answer window is opened.
                //
                // Kap. 3.1.2 Nr. 1 puts the Gerätewechseltermin at the 4.
                // Werktag after the Anzeige at the earliest, and Nr. 2 puts the
                // answer 2 Werktage *before* that Termin. A Termin closer than
                // four is a Frist the MSBN missed, and the answer is due now:
                // ORDRSP 19016 with `E17` „Ablehnung wg. Fristüberschreitung"
                // (EBD 4.3 Kap. 8.4.1; ORDRSP AHB 1.1b Kap. 4.10 `[39]`). The
                // ORDERS is processable, so the APERAK is the Anerkennung; the
                // operator reads the earliest Termin the MSBN could still reach.
                let eingang = mako_fristen::checked_in_berlin(received_at)
                    .ok_or_else(|| WorkflowError::rejected("receipt outside the Berlin calendar"))?
                    .date();
                let verdict = (pid.as_u32() == 17_009)
                    .then(|| vorlauf_verdict(termin.as_deref(), eingang))
                    .flatten();
                if matches!(
                    verdict,
                    Some(mako_fristen::vorlauf::VorlaufVerdict::Unavailable(_))
                ) {
                    return Err(WorkflowError::rejected(
                        "the Gerätewechsel notice window cannot be calculated",
                    ));
                }
                if let Some(mako_fristen::vorlauf::VorlaufVerdict::TooLate {
                    shortfall_wt,
                    earliest_possible,
                }) = verdict
                {
                    let begruendung = format!(
                        "Mindestvorlaufzeit nicht eingehalten — der Gerätewechseltermin \
                         liegt {shortfall_wt} Werktage zu früh; frühestmöglicher Termin ist \
                         {earliest_possible} (WiM Teil 1 Kap. 3.1.2 Nr. 1)"
                    );
                    // The data the answer is built from is the one the
                    // `OrdersEmpfangen` just recorded — one source, not a copy.
                    let GeraeteubernahmeState::OrdersEmpfangen(data) =
                        Self::apply(GeraeteubernahmeState::New, &events[0])
                    else {
                        unreachable!("OrdersEmpfangen applies to OrdersEmpfangen")
                    };
                    let (antwort, ordrsp) = ordrsp_antwort(
                        &data,
                        "E17",
                        None,
                        Some(begruendung),
                        &AntwortAngaben::default(),
                    )?;
                    events.push(GeraeteubernahmeEvent::ValidationPassed { message_ref });
                    events.push(antwort);
                    let mut outbox = vec![acknowledgement];
                    outbox.extend(ordrsp.into_iter().map(|o| o.caused_by(2)));
                    return Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        outbox,
                        vec![],
                    ));
                }

                events.push(GeraeteubernahmeEvent::ValidationPassed { message_ref });

                // The business answer is the ORDRSP, and its window depends on
                // which Use-Case the PID opens. The APERAK window beside it is
                // the ingest door's, derived from the message.
                let deadlines = vec![antwort_deadline(pid.as_u32(), termin.as_deref(), eingang)?];

                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    events,
                    vec![acknowledgement],
                    deadlines,
                ))
            }

            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code,
                bemerkung,
                angaben,
            } => {
                let GeraeteubernahmeState::ValidationPassed(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.status_str(),
                    ));
                };
                let (antwort, ordrsp) =
                    ordrsp_antwort(data, &antwort_code, bemerkung.as_deref(), None, &angaben)?;
                Ok(WorkflowOutput::with_outbox(vec![antwort], ordrsp))
            }

            GeraeteubernahmeCommand::ReceiveNachlauf {
                meldung,
                sender,
                receiver,
                location,
                dokument,
                received_at,
            } => {
                if !state.nimmt_nachlauf(
                    &meldung,
                    sender.as_str(),
                    receiver.as_str(),
                    location.as_str(),
                    &dokument,
                ) {
                    return Err(WorkflowError::rejected(
                        "not a step of this confirmed Gerätewechsel",
                    ));
                }
                let Some(data) = state.bestaetigter_wechsel() else {
                    unreachable!("nimmt_nachlauf holds only for a confirmed 17009")
                };
                let n = &data.nachlauf;
                let events = match meldung {
                    Nachlaufmeldung::Uebernahme if n.uebernahme.is_some() => vec![],
                    Nachlaufmeldung::Uebernahme => {
                        vec![GeraeteubernahmeEvent::UebernahmeGemeldet { dokument }]
                    }
                    Nachlaufmeldung::Ausbau { .. } if n.ausbau.is_some() => vec![],
                    Nachlaufmeldung::Ausbau { removed_at } => {
                        let notice = crate::geraetewechsel::RemovalNotice::from_receipt(
                            removed_at,
                            received_at,
                            Some(data.sparte),
                        )
                        .ok_or_else(|| {
                            WorkflowError::rejected("the Ausbau windows cannot be calculated")
                        })?;
                        let ausbau = GemeldeterAusbau { dokument, notice };
                        let mut events = vec![GeraeteubernahmeEvent::AusbauGemeldet {
                            ausbau: ausbau.clone(),
                        }];
                        if let Some(z) = &n.zaehlerstand
                            && z.befund == ZaehlerstandBefund::Unverankert
                        {
                            let verankert = Nachlauf {
                                ausbau: Some(ausbau),
                                ..n.clone()
                            };
                            events.push(GeraeteubernahmeEvent::ZaehlerstandBewertet {
                                befund: zaehlerstand_befund(&verankert, z.received_at)?,
                            });
                        }
                        events
                    }
                    Nachlaufmeldung::Zaehlerstand { .. } if n.zaehlerstand.is_some() => vec![],
                    Nachlaufmeldung::Zaehlerstand { pid } => {
                        vec![GeraeteubernahmeEvent::ZaehlerstandEmpfangen {
                            zaehlerstand: Zaehlerstand {
                                pid,
                                dokument,
                                received_at,
                                befund: zaehlerstand_befund(n, received_at)?,
                            },
                        }]
                    }
                };
                Ok(WorkflowOutput::events(events))
            }

            GeraeteubernahmeCommand::ConfirmTransfer { device_id } => {
                if !matches!(state, GeraeteubernahmeState::Beantwortet(_)) {
                    return Err(WorkflowError::invalid_state(
                        "Beantwortet",
                        state.status_str(),
                    ));
                }
                Ok(vec![GeraeteubernahmeEvent::Abgeschlossen { device_id }].into())
            }

            GeraeteubernahmeCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![GeraeteubernahmeEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

/// The ORDRSP answering `data`'s ORDERS with `antwort_code`, the event that
/// records it, and — on a refusal, which ends the process — the
/// `ProcessCompleted` carrying the code and its Codeliste.
///
/// The code must be published by the tree [`ordrsp_ebd`] names for the ORDERS
/// and Sparte; [`ordrsp_antwort_pid`] picks the PID from it, and `SG2 AJT`
/// carries DE 4465 the code and DE 1082 the **Codeliste** it comes from —
/// `S_0067`/`G_0061` and friends, never the EBD number (ORDRSP AHB 1.1b Kap.
/// 4). `SG1 RFF+ON` names the ORDERS by its `BGM` DE 1004 (Hinweise `[518]`,
/// `[535]`), and `BGM` DE 1001 is the Use-Case's own code. The segments a
/// column makes Muss beyond the code are checked by [`angaben_payload`].
fn ordrsp_antwort(
    data: &GeraeteubernahmeData,
    antwort_code: &str,
    bemerkung: Option<&str>,
    begruendung: Option<String>,
    angaben: &AntwortAngaben,
) -> Result<(GeraeteubernahmeEvent, Vec<PendingOutbox>), WorkflowError> {
    let orders_pid = data.pid.as_u32();
    let tree = ordrsp_ebd(orders_pid, data.sparte).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "ORDERS {orders_pid} has no Entscheidungsbaum in Sparte {}",
            data.sparte
        ))
    })?;
    let code = mako_pruefung::codes::lookup(tree, antwort_code).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "Antwortcode {antwort_code:?} is not published in {tree}"
        ))
    })?;
    if code.braucht_bemerkung && bemerkung.is_none() {
        return Err(WorkflowError::rejected(format!(
            "{tree} {} ({}) requires a written Erläuterung",
            code.code, code.bedeutung
        )));
    }
    let antwort_pid = ordrsp_antwort_pid(orders_pid, code).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "ORDERS {orders_pid} has no ORDRSP answer PID for {tree} {}",
            code.code
        ))
    })?;
    let codeliste = code.wire_codeliste().ok_or_else(|| {
        WorkflowError::rejected(format!("{tree} {} names no Codeliste", code.code))
    })?;

    // No column of ORDRSP AHB 1.1b Kap. 4.9.2 / 4.10 carries a free text
    // beside `AJT`, so the Bemerkung a code requires stays in the process.
    let mut payload = mako_engine::payload::OrdrspPayload {
        pid: Some(antwort_pid),
        sender: Some(data.msba.as_str().to_owned()),
        receiver: Some(data.msbn.as_str().to_owned()),
        antwort_code: Some(code.code.to_owned()),
        antwort_codeliste: Some(codeliste.to_owned()),
        order_reference: Some(data.orders_nummer.clone()),
        document_code: ordrsp_dokumentcode(antwort_pid).map(str::to_owned),
        ..Default::default()
    };
    angaben_payload(&mut payload, data, antwort_pid, code.code, angaben)?;

    let abgelehnt = ist_ablehnung(antwort_pid);
    let mut outbox = vec![PendingOutbox::typed(data.msbn.as_str(), &payload).caused_by(0)];
    // A refusal ends the process here, and the code is the verdict a reader
    // of the process wants beside it — worded within the Codeliste the
    // ORDRSP names, never by a code alone.
    if abgelehnt {
        outbox.push(
            PendingOutbox::new(
                "ProcessCompleted",
                "",
                serde_json::json!({
                    "pid":         antwort_pid,
                    "bestellbezug": data.bezug,
                    "msbn_mp_id":  data.msbn.as_str(),
                    "accepted":    false,
                    "outcome":     "rejected",
                    "antwortcode": code.code,
                    "codeliste":   codeliste,
                }),
            )
            .caused_by(0),
        );
    }
    Ok((
        GeraeteubernahmeEvent::AntwortGesendet {
            pruefidentifikator: Pruefidentifikator::new(antwort_pid)
                .map_err(WorkflowError::rejected)?,
            antwort_code: code.code.to_owned(),
            antwort_ebd: tree.to_owned(),
            abgelehnt,
            begruendung,
        },
        outbox,
    ))
}

/// Write the segments `antwort_pid`'s column makes Muss beyond the code into
/// `payload`, or refuse by name the one the MSBA did not supply.
///
/// * **19001 / 19002** — `DTM+203` Ausführungsdatum (Kap. 4.9.2, S. 43) is the
///   date of the Geräteübernahme the ORDRSP confirms or refuses: „Mittels
///   ORDRSP bestätigt der MSBA die bestellte Geräteübernahme aus der ORDERS"
///   (ORDERS AHB 1.1b Kap. 4.9.1, S. 74), so it is the `DTM+203` of that
///   ORDERS 17001, carried as [`GeraeteubernahmeData::termin`]. `SG6
///   CTA`/`COM` is the MSBA's technischer Ansprechpartner (Hinweis `[500]`).
/// * **19015 with `ZB5`** — `SG3 NAD+Z22` Lieferadresse für Altgeräte (`[41]`).
/// * **19016 with `Z07`** — `SG3 NAD+VY` with the Eigentümer's MP-ID (`[42]`).
fn angaben_payload(
    payload: &mut mako_engine::payload::OrdrspPayload,
    data: &GeraeteubernahmeData,
    antwort_pid: u32,
    code: &str,
    angaben: &AntwortAngaben,
) -> Result<(), WorkflowError> {
    let refuse = |what: &str| {
        Err(WorkflowError::rejected(format!(
            "ORDRSP {antwort_pid} mit {code}: {what} (ORDRSP AHB 1.1b Kap. {})",
            if matches!(antwort_pid, 19001 | 19002) {
                "4.9.2"
            } else {
                "4.10"
            }
        )))
    };
    let bestellung = matches!(antwort_pid, 19001 | 19002);
    match (bestellung, &angaben.ansprechpartner) {
        (true, None) => {
            return refuse("SG6 CTA/COM, der technische Ansprechpartner, ist Muss und fehlt");
        }
        (true, Some(a)) if a.kommunikation.is_empty() => {
            return refuse("SG6 COM ist Muss — der Ansprechpartner nennt keinen Kommunikationsweg");
        }
        (true, Some(a)) => {
            payload.ansprechpartner = Some(a.to_payload());
        }
        (false, Some(_)) => {
            return refuse("SG6 CTA/COM steht nur auf 19001/19002");
        }
        (false, None) => {}
    }
    if bestellung {
        let Some(termin) = &data.termin else {
            return refuse("DTM+203 Ausführungsdatum ist Muss, und die ORDERS 17001 nannte keines");
        };
        payload.ausfuehrungsdatum = Some(termin.clone());
        payload.sparte = Some(data.sparte);
    }
    match (code, &angaben.lieferadresse) {
        ("ZB5", Some(a)) => {
            payload.lieferadresse = Some(mako_engine::payload::Lieferadresse {
                name: a.name.clone(),
                strasse: a.strasse.clone(),
                ort: a.ort.clone(),
                postleitzahl: a.postleitzahl.clone(),
                land: a.land.clone(),
            });
        }
        ("ZB5", None) => {
            return refuse("SG3 NAD+Z22 Lieferadresse für Altgeräte ist Muss [41] und fehlt");
        }
        (_, Some(_)) => return refuse("SG3 NAD+Z22 steht nur neben ZB5 [41]"),
        (_, None) => {}
    }
    match (code, &angaben.eigentuemer) {
        ("Z07", Some(mp)) => {
            payload.eigentuemer = Some(mp.as_str().to_owned());
        }
        ("Z07", None) => {
            return refuse("SG3 NAD+VY mit der MP-ID des Eigentümers ist Muss [42] und fehlt");
        }
        (_, Some(_)) => return refuse("SG3 NAD+VY steht nur neben Z07 [42]"),
        (_, None) => {}
    }
    Ok(())
}

/// The APERAK the receiver owes on an inbound ORDERS.
///
/// `reason` present → Verarbeitbarkeitsfehlermeldung (`BGM+313`);
/// absent → Anerkennungsmeldung (`BGM+312`), which Gas keeps off the
/// wire. `orders_ref` is the acknowledged ORDERS' `UNH` DE 0062.
fn aperak(
    from: &MarktpartnerCode,
    to: &MarktpartnerCode,
    orders_ref: &str,
    document_number: &str,
    document_date: Option<&str>,
    sparte: Sparte,
    reason: Option<&str>,
) -> PendingOutbox {
    let payload = match reason {
        Some(r) => AperakPayload::fehler(
            from.as_str(),
            to.as_str(),
            orders_ref,
            mako_engine::erc::codes::Z29,
            r,
        ),
        // Gas has no Anerkennungsmeldung: a processable message is acknowledged
        // by the Frist lapsing in silence (APERAK AHB 1.1 Kap. 2.3). The decision is
        // still recorded for the ERP; it never reaches the wire.
        None if !mako_fristen::aperak_hat_anerkennungsmeldung(sparte == Sparte::Gas) => {
            AperakPayload::anerkennung(from.as_str(), to.as_str(), orders_ref).off_the_wire()
        }
        None => AperakPayload::anerkennung(from.as_str(), to.as_str(), orders_ref),
    };
    // APERAK AHB 1.1 chapter 3, p. 26: SG2 distinguishes the delivery (ACE),
    // document (AGO) and original document date (DTM+171).
    let payload = payload.referencing(document_number, document_date.map(str::to_owned));
    PendingOutbox::typed(to.as_str(), &payload).caused_by(0)
}

/// The ORDRSP answer deadline, which is anchored differently per Use-Case.
///
/// * **17001 Bestellung** — an *Antwortfrist*: 2 Werktage after the arrival ÜT.
/// * **17009 Anzeige Gerätewechselabsicht** — a *Vorlauffrist*: the 2. Werktag
///   **before** the Gerätewechseltermin the message carries. Conflating the two
///   is how an answer that is already overdue on arrival looks on schedule.
///
/// A 17009 without a Termin cannot be scheduled at all; that is a rejected
/// order, not a default window.
/// The Kap. 3.1.2 Nr. 1 Vorlauffrist verdict for a 17009 Termin, or `None` when
/// the Termin is absent or unparseable — [`antwort_deadline`] refuses those with
/// its own message, and reporting them twice would say the same thing two ways.
fn vorlauf_verdict(
    termin: Option<&str>,
    eingang: time::Date,
) -> Option<mako_fristen::vorlauf::VorlaufVerdict> {
    let datum = termin.and_then(crate::parse_yyyymmdd)?;
    let obligation = mako_fristen::vorlauf::vorlauf(GERAETEWECHSEL_TERMIN_VORLAUF_KEY)
        .expect("the Gerätewechseltermin Vorlauffrist is catalogued");
    Some(
        obligation
            .shape
            .check(eingang, datum, HolidayCalendar::BdewMaKo),
    )
}

fn antwort_deadline(
    orders_pid: u32,
    termin: Option<&str>,
    eingang: time::Date,
) -> Result<PendingDeadline, WorkflowError> {
    match orders_pid {
        17001 => Ok(PendingDeadline::new(
            ORDRSP_DEADLINE_LABEL,
            mako_fristen::end_of_day_berlin(
                mako_fristen::checked_add_werktage(
                    eingang,
                    BESTAETIGUNG_FRIST_WT,
                    HolidayCalendar::BdewMaKo,
                )
                .ok_or_else(|| {
                    WorkflowError::rejected("answer deadline outside the supported calendar")
                })?,
            ),
        )),
        17009 => {
            let Some(datum) = termin.and_then(crate::parse_yyyymmdd) else {
                return Err(WorkflowError::rejected(
                    "eine Anzeige der Gerätewechselabsicht muss den Gerätewechseltermin nennen — \
                     die Antwortfrist wird von ihm aus zurückgerechnet (WiM Teil 1 Kap. 3.1.2 Nr. 2)"
                        .to_owned(),
                ));
            };
            let mako_fristen::vorlauf::VorlaufShape::LatestWerktageBefore(wt) =
                mako_fristen::vorlauf::vorlauf(GERAETEWECHSELABSICHT_ANTWORT_KEY)
                    .expect("wim.antwort-geraetewechselabsicht is catalogued")
                    .shape
            else {
                unreachable!("{GERAETEWECHSELABSICHT_ANTWORT_KEY} is a LatestWerktageBefore window")
            };
            let due = mako_fristen::checked_sub_werktage(datum, wt, HolidayCalendar::BdewMaKo)
                .ok_or_else(|| {
                    WorkflowError::rejected("answer deadline outside the supported calendar")
                })?;
            Ok(PendingDeadline::new(
                GERAETEWECHSELABSICHT_DEADLINE_LABEL,
                mako_fristen::end_of_day_berlin(due),
            ))
        }
        other => Err(WorkflowError::rejected(format!(
            "ORDERS {other} has no ORDRSP answer window in this workflow"
        ))),
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// Read-model record for a single WiM Geräteübernahme process stream.
#[derive(Debug)]
pub enum GeraeteubernahmeRecord {
    /// No `OrdersEmpfangen` event applied yet.
    New {
        /// Total events applied so far (should be 0).
        event_count: usize,
    },
    /// `OrdersEmpfangen` applied; process fields available.
    Active {
        /// Current lifecycle stage.
        status: &'static str,
        /// References from the selected ORDERS column.
        bezug: Bestellbezug,
        /// MP-ID of the incoming Messstellenbetreiber.
        msbn: MarktpartnerCode,
        /// MP-ID of this party (the abgebender MSB).
        msba: MarktpartnerCode,
        /// Device confirmed at transfer.
        uebernommenes_geraet: Option<DeviceId>,
        /// ORDERS PID that opened the process.
        pid: Pruefidentifikator,
        /// Sparte of the interchange.
        sparte: Sparte,
        /// Total events applied.
        event_count: usize,
    },
}

impl GeraeteubernahmeRecord {
    /// Current lifecycle status label.
    #[must_use]
    pub fn status(&self) -> &'static str {
        match self {
            Self::New { .. } => "New",
            Self::Active { status, .. } => status,
        }
    }

    /// Total events applied to this stream.
    #[must_use]
    pub fn event_count(&self) -> usize {
        match self {
            Self::New { event_count } | Self::Active { event_count, .. } => *event_count,
        }
    }

    /// Domain data for this record, or `None` while it is still `New`.
    #[must_use]
    pub fn active_data(&self) -> Option<GeraeteubernahmeRecordData<'_>> {
        match self {
            Self::New { .. } => None,
            Self::Active {
                bezug,
                msbn,
                msba,
                uebernommenes_geraet,
                pid,
                sparte,
                ..
            } => Some(GeraeteubernahmeRecordData {
                bezug,
                msbn,
                msba,
                uebernommenes_geraet: uebernommenes_geraet.as_ref(),
                pid,
                sparte: *sparte,
            }),
        }
    }
}

/// Borrowed view of the domain fields in an `Active` [`GeraeteubernahmeRecord`].
#[derive(Debug, Clone, Copy)]
pub struct GeraeteubernahmeRecordData<'a> {
    /// References from the selected ORDERS column.
    pub bezug: &'a Bestellbezug,
    /// MP-ID of the incoming Messstellenbetreiber.
    pub msbn: &'a MarktpartnerCode,
    /// MP-ID of this party (the abgebender MSB).
    pub msba: &'a MarktpartnerCode,
    /// Device confirmed at transfer.
    pub uebernommenes_geraet: Option<&'a DeviceId>,
    /// ORDERS PID that opened the process.
    pub pid: &'a Pruefidentifikator,
    /// Sparte of the interchange.
    pub sparte: Sparte,
}

impl Default for GeraeteubernahmeRecord {
    fn default() -> Self {
        Self::New { event_count: 0 }
    }
}

/// In-process read model tracking WiM Geräteübernahme streams.
#[derive(Debug, Default)]
pub struct GeraeteubernahmeProjection {
    /// Map of stream ID → record.
    pub records: HashMap<String, GeraeteubernahmeRecord>,
    /// Highest event sequence number processed.
    pub last_seq: u64,
}

impl Projection for GeraeteubernahmeProjection {
    fn name(&self) -> &'static str {
        "GeraeteubernahmeProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);
        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();

        let Ok(event) = envelope.decode::<GeraeteubernahmeEvent>() else {
            return;
        };

        match record {
            GeraeteubernahmeRecord::New { event_count }
            | GeraeteubernahmeRecord::Active { event_count, .. } => *event_count += 1,
        }

        match event {
            GeraeteubernahmeEvent::OrderRedelivered { .. } => {}
            GeraeteubernahmeEvent::OrdersEmpfangen {
                pid,
                msbn,
                msba,
                bezug,
                sparte,
                ..
            } => {
                let count = record.event_count();
                *record = GeraeteubernahmeRecord::Active {
                    status: "OrdersEmpfangen",
                    pid,
                    msbn,
                    msba,
                    bezug,
                    uebernommenes_geraet: None,
                    sparte,
                    event_count: count,
                };
            }
            GeraeteubernahmeEvent::ValidationPassed { .. } => {
                if let GeraeteubernahmeRecord::Active { status, .. } = record {
                    *status = "ValidationPassed";
                }
            }
            GeraeteubernahmeEvent::AntwortGesendet { abgelehnt, .. } => {
                if let GeraeteubernahmeRecord::Active { status, .. } = record {
                    *status = if abgelehnt {
                        "Abgelehnt"
                    } else {
                        "Beantwortet"
                    };
                }
            }
            GeraeteubernahmeEvent::Abgeschlossen { device_id } => {
                if let GeraeteubernahmeRecord::Active {
                    status,
                    uebernommenes_geraet: d,
                    ..
                } = record
                {
                    *status = "Abgeschlossen";
                    *d = Some(device_id);
                }
            }
            GeraeteubernahmeEvent::Abgelehnt { .. } => {
                if let GeraeteubernahmeRecord::Active { status, .. } = record {
                    *status = "Abgelehnt";
                }
            }
            GeraeteubernahmeEvent::DeadlineExpired { .. } => {
                if let GeraeteubernahmeRecord::Active { status, .. } = record {
                    *status = "FristAbgelaufen";
                }
            }
            // The Nachlauf changes no status: the process stays where its
            // ORDRSP left it.
            GeraeteubernahmeEvent::UebernahmeGemeldet { .. }
            | GeraeteubernahmeEvent::AusbauGemeldet { .. }
            | GeraeteubernahmeEvent::ZaehlerstandEmpfangen { .. }
            | GeraeteubernahmeEvent::ZaehlerstandBewertet { .. } => {}
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const MELO: &str = "DE0000000001234567890000000000001";

    fn orders(pid: u32, sparte: Sparte, termin: Option<&str>) -> GeraeteubernahmeCommand {
        GeraeteubernahmeCommand::ReceiveOrders {
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            sender: MarktpartnerCode::new("4012345000023"),
            receiver: MarktpartnerCode::new("9900357000004"),
            bezug: if pid == 17001 {
                Bestellbezug::Angebot {
                    angebotsnummer: Some("AN-1".into()),
                    positionen: vec!["1".into()],
                }
            } else {
                Bestellbezug::Wechsel {
                    melo_id: Some(MeLo::new(MELO)),
                    geraetenummern: vec![DeviceId::new("1ESY1161234567")],
                }
            },
            document_date: Some("202603020900".into()),
            termin: termin.map(str::to_owned),
            message_ref: MessageRef::new("ORD-1"),
            orders_nummer: "ORD-DOC-1".to_owned(),
            content_digest: "test-order".into(),
            validation_passed: true,
            validation_errors: vec![],
            sparte,
            received_at: time::macros::datetime!(2026-03-02 09:00 UTC),
        }
    }

    fn validated(pid: u32, sparte: Sparte, termin: Option<&str>) -> GeraeteubernahmeState {
        let s = GeraeteubernahmeState::default();
        let out = WimGeraeteubernahmeWorkflow::handle(&s, orders(pid, sparte, termin))
            .expect("valid ORDERS");
        out.events
            .iter()
            .fold(s, WimGeraeteubernahmeWorkflow::apply)
    }

    /// What the MSBA states beside `code`: the Ansprechpartner on a
    /// Bestellung, the Lieferadresse beside `ZB5`, the Eigentümer beside `Z07`.
    fn angaben(orders_pid: u32, code: &str) -> AntwortAngaben {
        AntwortAngaben {
            ansprechpartner: (orders_pid == 17001).then(|| Ansprechpartner {
                name: "Technik MSBA".to_owned(),
                kommunikation: vec![Kommunikationsweg::Email("technik@msba.example".to_owned())],
            }),
            lieferadresse: (code == "ZB5").then(|| Lieferadresse {
                name: "MSBA Lager GmbH".to_owned(),
                strasse: "Lagerweg 1".to_owned(),
                ort: "Köln".to_owned(),
                postleitzahl: Some("50667".to_owned()),
                land: "DE".to_owned(),
            }),
            eigentuemer: (code == "Z07").then(|| MarktpartnerCode::new("9900555000005")),
        }
    }

    /// A Gerätewechseltermin closer than the Mindestvorlaufzeit is refused with
    /// `E17` on the ORDRSP 19016 „Ablehnung Gerätewechselabsicht", not with an
    /// APERAK and not with a deadline already behind it.
    ///
    /// Kap. 3.1.2 Nr. 1 puts the Termin at the 4. Werktag after the Anzeige at
    /// the earliest, and Nr. 2 puts the answer 2 Werktage before the Termin. A
    /// Termin closer than four is a Frist the MSBN missed, and `E17` „Ablehnung
    /// wg. Fristüberschreitung" (EBD 4.3 Kap. 8.4.1, S. 540) is its code — a
    /// business answer, which ORDRSP AHB 1.1b Kap. 4.10 (S. 46, Bedingung
    /// `[39]`) puts on 19016. The ORDERS itself is processable, so the APERAK
    /// beside it is the Anerkennungsmeldung, never a Fehlermeldung.
    #[test]
    fn a_termin_inside_the_vorlauffrist_is_refused_with_e17() {
        use mako_engine::payload::OutboundPayload as _;
        // Anzeige on Mon 2026-03-02. The 4. Werktag after it is Fri 2026-03-06.
        for (sparte, codeliste) in [(Sparte::Strom, "S_0066"), (Sparte::Gas, "G_0060")] {
            for (termin, admissible) in [
                ("20260304", false), // Wed — 2 Werktage away
                ("20260305", false), // Thu — 3 Werktage away
                ("20260306", true),  // Fri — exactly 4, „frühestens am 4. WT"
                ("20260401", true),
            ] {
                let out = WimGeraeteubernahmeWorkflow::handle(
                    &GeraeteubernahmeState::default(),
                    orders(17_009, sparte, Some(termin)),
                )
                .expect("the ORDERS is well-formed either way");
                let ordrsp: Vec<_> = out
                    .outbox
                    .iter()
                    .filter(|o| &*o.message_type == "ORDRSP")
                    .collect();
                assert_eq!(
                    ordrsp.len(),
                    usize::from(!admissible),
                    "{sparte} Termin {termin}: expected admissible = {admissible}"
                );
                // No Verarbeitbarkeitsfehlermeldung either way: the ORDERS is
                // processable, and the Frist is a business answer.
                for o in out.outbox.iter().filter(|o| &*o.message_type == "APERAK") {
                    let aperak = AperakPayload::from_payload(&o.payload).expect("an APERAK");
                    assert!(!aperak.is_fehler(), "{sparte} {termin}: {aperak:?}");
                }
                if admissible {
                    continue;
                }
                let payload = &ordrsp[0].payload;
                assert_eq!(payload["pid"], 19_016, "{payload}");
                // The refusal ends the process, and its completion carries the
                // code with the Codeliste the ORDRSP names.
                let completed = out
                    .outbox
                    .iter()
                    .find(|o| &*o.message_type == "ProcessCompleted")
                    .expect("a refusal queues its completion");
                assert_eq!(completed.payload["antwortcode"], "E17");
                assert_eq!(completed.payload["codeliste"], codeliste);
                assert_eq!(completed.payload["accepted"], false);
                assert_eq!(payload["antwort_code"], "E17", "{payload}");
                assert_eq!(payload["antwort_codeliste"], codeliste, "{payload}");
                assert_eq!(payload["order_reference"], "ORD-DOC-1", "{payload}");
                assert_eq!(payload["document_code"], "Z13", "{payload}");

                let state = out.events.iter().fold(
                    GeraeteubernahmeState::default(),
                    WimGeraeteubernahmeWorkflow::apply,
                );
                assert!(state.is_terminal(), "a refused Anzeige does not stay open");
                // The operator sees the earliest Termin still reachable.
                let GeraeteubernahmeState::Abgelehnt { reason, .. } = &state else {
                    panic!("refused states are Abgelehnt");
                };
                assert!(
                    reason.contains("E17") && reason.contains("2026-03-06"),
                    "the refusal names its code and the frühestmöglicher Termin: {reason}"
                );
                // The answer is out, so no ORDRSP window is opened.
                assert!(out.deadlines.is_empty(), "{:?}", out.deadlines);
                let antwort = out
                    .events
                    .iter()
                    .find_map(|e| e.antwort())
                    .expect("the ORDRSP states its code");
                assert_eq!(
                    antwort,
                    Antwortcode::new("E17", Some(ordrsp_ebd(17_009, sparte).expect("tree")))
                );
            }
        }
    }

    /// The Bestellung is answered with an ORDRSP that carries the code **and**
    /// the Codeliste it comes from.
    #[test]
    fn a_bestellung_is_answered_with_an_ordrsp() {
        let out = WimGeraeteubernahmeWorkflow::handle(
            &validated(17001, Sparte::Strom, Some("20260401")),
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "Z13".to_owned(),
                bemerkung: None,
                angaben: angaben(17001, "Z13"),
            },
        )
        .expect("Z13");
        assert_eq!(&*out.outbox[0].message_type, "ORDRSP");
        assert_eq!(out.outbox[0].payload["pid"], 19_001);
        assert_eq!(out.outbox[0].payload["antwort_code"], "Z13");
        assert_eq!(out.outbox[0].payload["antwort_codeliste"], "S_0067");
        assert_eq!(
            out.events[0].antwort().and_then(|a| a.codeliste).as_deref(),
            Some("E_0247")
        );
        // The entry reads back as the ORDRSP's typed payload, naming the
        // ORDERS it answers in `SG1 RFF+ON`.
        use mako_engine::payload::OutboundPayload as _;
        let typed = mako_engine::payload::OrdrspPayload::from_payload(&out.outbox[0].payload)
            .expect("an ORDRSP payload");
        assert!(typed.order_reference.is_some());
        assert_eq!(typed.ausfuehrungsdatum.as_deref(), Some("20260401"));
    }

    /// The cluster picks the PID. `Z32` is an Ablehnung, so it rides 19002 —
    /// deriving the PID from a boolean the caller passes lets the two disagree.
    #[test]
    fn the_cluster_picks_the_answer_pid() {
        let out = WimGeraeteubernahmeWorkflow::handle(
            &validated(17001, Sparte::Strom, Some("20260401")),
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "Z32".to_owned(),
                bemerkung: None,
                angaben: angaben(17001, "Z32"),
            },
        )
        .expect("Z32");
        assert_eq!(out.outbox[0].payload["pid"], 19_002);
        assert_eq!(out.outbox[0].payload["antwort_codeliste"], "S_0068");
    }

    /// One Prüfidentifikator, two Sparten, two Codelisten — the recipient MP-ID
    /// is the only thing that says which.
    #[test]
    fn the_sparte_picks_the_tree_on_a_shared_pid() {
        for (sparte, ebd, codeliste) in [
            (Sparte::Strom, "E_0247", "S_0067"),
            (Sparte::Gas, "E_2011", "G_0061"),
        ] {
            let out = WimGeraeteubernahmeWorkflow::handle(
                &validated(17001, sparte, Some("20260401")),
                GeraeteubernahmeCommand::DispatchAntwort {
                    antwort_code: "Z13".to_owned(),
                    bemerkung: None,
                    angaben: angaben(17001, "Z13"),
                },
            )
            .expect("Z13");
            assert_eq!(
                out.events[0].antwort().and_then(|a| a.codeliste).as_deref(),
                Some(ebd),
                "{sparte}"
            );
            assert_eq!(out.outbox[0].payload["antwort_codeliste"], codeliste);
        }
    }

    /// `ZB4` and `ZB5` divide the labour over who removes the old devices;
    /// neither refuses the Gerätewechsel, so both ride the 19015 „Bestätigung
    /// Gerätewechselabsicht" and leave the process open for the physical work.
    /// 19016 carries the refusals `E17` and `Z07` — ORDRSP AHB 1.1b Kap. 4.10
    /// (S. 46): `[38]` „Möglicher Wert: ZB4 oder ZB5", `[39]` „Möglicher Wert:
    /// E17 oder Z07". The Codeliste in DE 1082 still follows the code
    /// (`ZB5` is `S_0066`'s).
    #[test]
    fn the_geraetewechselabsicht_answer_is_a_division_of_labour() {
        for (code, pid, codeliste, offen) in [
            ("ZB4", 19_015, "S_0065", true),
            ("ZB5", 19_015, "S_0066", true),
            ("Z07", 19_016, "S_0066", false),
        ] {
            let state = validated(17009, Sparte::Strom, Some("20260401"));
            let out = WimGeraeteubernahmeWorkflow::handle(
                &state,
                GeraeteubernahmeCommand::DispatchAntwort {
                    antwort_code: code.to_owned(),
                    bemerkung: None,
                    angaben: angaben(17009, code),
                },
            )
            .unwrap_or_else(|e| panic!("{code}: {e}"));
            assert_eq!(out.outbox[0].payload["pid"], pid, "{code}");
            assert_eq!(
                out.outbox[0].payload["antwort_codeliste"], codeliste,
                "{code}"
            );
            let state = out
                .events
                .iter()
                .fold(state, WimGeraeteubernahmeWorkflow::apply);
            assert_eq!(
                matches!(state, GeraeteubernahmeState::Beantwortet(_)),
                offen,
                "{code}: {}",
                state.status_str()
            );
        }
    }

    const MSBN: &str = "4012345000023";
    const MSBA: &str = "9900357000004";

    /// A 17009 the MSBA confirmed with `ZB5`.
    fn bestaetigt(sparte: Sparte) -> GeraeteubernahmeState {
        let state = validated(17009, sparte, Some("20260401"));
        let out = WimGeraeteubernahmeWorkflow::handle(
            &state,
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "ZB5".to_owned(),
                bemerkung: None,
                angaben: angaben(17009, "ZB5"),
            },
        )
        .expect("ZB5");
        out.events
            .iter()
            .fold(state, WimGeraeteubernahmeWorkflow::apply)
    }

    fn nachlauf(
        meldung: Nachlaufmeldung,
        dokument: &str,
        received_at: OffsetDateTime,
    ) -> GeraeteubernahmeCommand {
        GeraeteubernahmeCommand::ReceiveNachlauf {
            meldung,
            sender: MarktpartnerCode::new(MSBN),
            receiver: MarktpartnerCode::new(MSBA),
            location: MeLo::new(MELO),
            dokument: dokument.to_owned(),
            received_at,
        }
    }

    fn step(
        state: GeraeteubernahmeState,
        command: GeraeteubernahmeCommand,
    ) -> (GeraeteubernahmeState, Vec<GeraeteubernahmeEvent>) {
        let out = WimGeraeteubernahmeWorkflow::handle(&state, command).expect("accepted");
        let state = out
            .events
            .iter()
            .fold(state, WimGeraeteubernahmeWorkflow::apply);
        (state, out.events)
    }

    fn recorded(state: &GeraeteubernahmeState) -> &Nachlauf {
        &state.bestaetigter_wechsel().expect("confirmed").nachlauf
    }

    /// WiM Teil 1 Kap. 3.1.2 Nr. 3 (S. 46): the 21010 reaches the confirmed
    /// 17009 of the same MSBN, MSBA and Messlokation, and no other chain.
    #[test]
    fn a_21010_advances_only_its_own_geraetewechsel() {
        let at = time::macros::datetime!(2026-04-01 08:00 UTC);
        let state = bestaetigt(Sparte::Strom);
        let m = Nachlaufmeldung::Uebernahme;
        assert!(state.nimmt_nachlauf(&m, MSBN, MSBA, MELO, "UEB-1"));
        for (sender, receiver, melo) in [
            ("9900888000001", MSBA, MELO),
            (MSBN, "9900888000001", MELO),
            (MSBN, MSBA, "DE0000000009999999990000000000001"),
        ] {
            assert!(!state.nimmt_nachlauf(&m, sender, receiver, melo, "UEB-1"));
        }
        let bestellung = validated(17001, Sparte::Strom, Some("20260401"));
        assert!(!bestellung.nimmt_nachlauf(&m, MSBN, MSBA, MELO, "UEB-1"));
        let unbeantwortet = validated(17009, Sparte::Strom, Some("20260401"));
        assert!(!unbeantwortet.nimmt_nachlauf(&m, MSBN, MSBA, MELO, "UEB-1"));

        let (state, events) = step(state, nachlauf(m.clone(), "UEB-1", at));
        assert!(matches!(
            &events[..],
            [GeraeteubernahmeEvent::UebernahmeGemeldet { dokument }] if dokument == "UEB-1"
        ));
        assert_eq!(recorded(&state).uebernahme.as_deref(), Some("UEB-1"));
        let (state, again) = step(state, nachlauf(m.clone(), "UEB-1", at));
        assert!(again.is_empty(), "a redelivery changes nothing");
        assert!(!state.nimmt_nachlauf(&m, MSBN, MSBA, MELO, "UEB-2"));
        assert!(
            WimGeraeteubernahmeWorkflow::handle(&state, nachlauf(m, "UEB-2", at)).is_err(),
            "another 21010 does not overwrite the recorded one"
        );
    }

    /// Kap. 3.1.2 Nr. 5 (S. 47–48): Strom 13017 by the 3. WT before the end
    /// of the 28. Tag after the Ausbau; AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 5
    /// (S. 50): Gas 13002 by the 7. WT. A reading after its day is a breach,
    /// and only its Sparte's PID is taken.
    #[test]
    fn a_late_zaehlerstand_per_sparte_records_a_breach() {
        let removed_at = time::macros::datetime!(2026-11-06 09:00 UTC);
        for (sparte, pid, due) in [
            (Sparte::Strom, 13_017, time::macros::date!(2026 - 12 - 01)),
            (Sparte::Gas, 13_002, time::macros::date!(2026 - 11 - 17)),
        ] {
            let other = if pid == 13_017 { 13_002 } else { 13_017 };
            let (state, _) = step(
                bestaetigt(sparte),
                nachlauf(Nachlaufmeldung::Ausbau { removed_at }, "AUS-1", removed_at),
            );
            assert!(
                !state.nimmt_nachlauf(
                    &Nachlaufmeldung::Zaehlerstand { pid: other },
                    MSBN,
                    MSBA,
                    MELO,
                    "ZST-1"
                ),
                "{sparte}: {other} is the other Sparte's reading"
            );
            for (day, befund) in [
                (due, ZaehlerstandBefund::Fristgerecht { faellig_am: due }),
                (
                    due.next_day().unwrap(),
                    ZaehlerstandBefund::Verspaetet { faellig_am: due },
                ),
            ] {
                let (read, _) = step(
                    state.clone(),
                    nachlauf(
                        Nachlaufmeldung::Zaehlerstand { pid },
                        "ZST-1",
                        day.with_hms(12, 0, 0).unwrap().assume_utc(),
                    ),
                );
                let z = recorded(&read).zaehlerstand.as_ref().expect("recorded");
                assert_eq!((z.pid, &z.befund), (pid, &befund), "{sparte} {day}");
            }
        }
    }

    /// A Zählerstand before any 21036 has no anchor and is reported so; the
    /// 21036 measures it when it arrives.
    #[test]
    fn a_zaehlerstand_without_an_ausbau_is_unanchored_until_one_arrives() {
        let removed_at = time::macros::datetime!(2026-11-06 09:00 UTC);
        let late = time::macros::datetime!(2026-12-02 12:00 UTC);
        let (state, _) = step(
            bestaetigt(Sparte::Strom),
            nachlauf(Nachlaufmeldung::Zaehlerstand { pid: 13_017 }, "ZST-1", late),
        );
        assert_eq!(
            recorded(&state).zaehlerstand.as_ref().unwrap().befund,
            ZaehlerstandBefund::Unverankert
        );
        let (state, events) = step(
            state,
            nachlauf(Nachlaufmeldung::Ausbau { removed_at }, "AUS-1", late),
        );
        assert!(matches!(
            events.last(),
            Some(GeraeteubernahmeEvent::ZaehlerstandBewertet { .. })
        ));
        let nachlauf = recorded(&state);
        assert!(nachlauf.ausbau.as_ref().unwrap().notice.overdue);
        assert_eq!(
            nachlauf.zaehlerstand.as_ref().unwrap().befund,
            ZaehlerstandBefund::Verspaetet {
                faellig_am: time::macros::date!(2026 - 12 - 01)
            }
        );
    }

    /// The answer to a Gerätewechselabsicht is a **Vorlauffrist** — the 2. WT
    /// before the Termin the message carries — not two Werktage after arrival.
    #[test]
    fn the_geraetewechselabsicht_window_is_anchored_on_the_termin() {
        let out = WimGeraeteubernahmeWorkflow::handle(
            &GeraeteubernahmeState::default(),
            orders(17009, Sparte::Strom, Some("20260401")),
        )
        .expect("valid 17009");
        let dl = out
            .deadlines
            .iter()
            .find(|d| &*d.label == GERAETEWECHSELABSICHT_DEADLINE_LABEL)
            .expect("the Gerätewechselabsicht window");
        // 2026-04-01 is a Wednesday; two Werktage before is Monday 2026-03-30.
        assert_eq!(dl.due_at.date(), time::macros::date!(2026 - 03 - 30));
        // The Frist names a day, so it runs to the end of it, not to an hour
        // inside it.
        assert_eq!(
            dl.due_at,
            mako_fristen::end_of_day_berlin(time::macros::date!(2026 - 03 - 30))
        );
        // …and it is nowhere near „2 Werktage after arrival" on 2026-03-02.
        assert!(dl.due_at > time::macros::datetime!(2026-03-04 00:00 UTC));
    }

    #[test]
    fn an_unparseable_termin_cannot_open_an_answer_window() {
        for raw in ["x20260401", "2026/04/01", "2026-02-30"] {
            assert!(
                WimGeraeteubernahmeWorkflow::handle(
                    &GeraeteubernahmeState::default(),
                    orders(17009, Sparte::Strom, Some(raw))
                )
                .is_err(),
                "{raw}"
            );
        }
    }

    /// A 17009 that names no Termin has no answer window at all. Defaulting to
    /// „two Werktage from now" would report a Frist the Festlegung does not
    /// state, on a message that is already malformed.
    #[test]
    fn a_geraetewechselabsicht_without_a_termin_is_refused() {
        let err = WimGeraeteubernahmeWorkflow::handle(
            &GeraeteubernahmeState::default(),
            orders(17009, Sparte::Strom, None),
        )
        .expect_err("no Termin");
        assert!(err.to_string().contains("Gerätewechseltermin"), "{err}");
    }

    /// Gas has no Anerkennungsmeldung: a processable Gas ORDERS is acknowledged
    /// by the APERAK Frist lapsing in silence (APERAK AHB 1.1 Kap. 2.3). The
    /// decision is still recorded; `suppress_wire` keeps it off the wire.
    #[test]
    fn gas_suppresses_the_positive_aperak() {
        use mako_engine::payload::OutboundPayload as _;
        let strom = WimGeraeteubernahmeWorkflow::handle(
            &GeraeteubernahmeState::default(),
            orders(17001, Sparte::Strom, Some("20260401")),
        )
        .expect("valid");
        let strom = AperakPayload::from_payload(&strom.outbox[0].payload).expect("an APERAK");
        assert!(!strom.is_fehler());
        assert_eq!(strom.orig_message_ref, "ORD-1");
        assert!(!strom.suppress_wire);

        let gas = WimGeraeteubernahmeWorkflow::handle(
            &GeraeteubernahmeState::default(),
            orders(17001, Sparte::Gas, Some("20260401")),
        )
        .expect("valid");
        assert!(
            AperakPayload::from_payload(&gas.outbox[0].payload)
                .expect("an APERAK")
                .suppress_wire
        );
    }

    /// A code from another tree never reaches the wire. `ZB4` is `E_0204`, not
    /// `E_0247` — and `E_0247` publishes no `ZB4`.
    #[test]
    fn a_foreign_code_is_refused() {
        let err = WimGeraeteubernahmeWorkflow::handle(
            &validated(17001, Sparte::Strom, Some("20260401")),
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "ZB4".to_owned(),
                bemerkung: None,
                angaben: angaben(17001, "ZB4"),
            },
        )
        .expect_err("ZB4 is not an E_0247 code");
        assert!(err.to_string().contains("E_0247"), "{err}");
    }

    /// What a column makes Muss beyond the code is refused by name when the
    /// MSBA does not supply it — ORDRSP AHB 1.1b Kap. 4.9.2 (`SG6 CTA`/`COM`)
    /// and Kap. 4.10 (`[41]` `NAD+Z22` beside `ZB5`, `[42]` `NAD+VY` beside
    /// `Z07`) — and a segment the column does not list is refused as well.
    #[test]
    fn a_missing_or_misplaced_angabe_is_refused_by_name() {
        for (orders_pid, code, angaben, names) in [
            (17001, "Z13", AntwortAngaben::default(), "SG6 CTA/COM"),
            (17009, "ZB5", AntwortAngaben::default(), "NAD+Z22"),
            (17009, "Z07", AntwortAngaben::default(), "NAD+VY"),
            (17009, "ZB4", angaben(17009, "ZB5"), "NAD+Z22"),
            (17009, "ZB4", angaben(17001, "ZB4"), "SG6 CTA/COM"),
        ] {
            let err = WimGeraeteubernahmeWorkflow::handle(
                &validated(orders_pid, Sparte::Strom, Some("20260401")),
                GeraeteubernahmeCommand::DispatchAntwort {
                    antwort_code: code.to_owned(),
                    bemerkung: None,
                    angaben,
                },
            )
            .expect_err(code);
            assert!(err.to_string().contains(names), "{code}: {err}");
        }
    }

    /// A Bestellung answer states the Ausführungsdatum of the ORDERS 17001 it
    /// answers, in the Sparte that reads it as a day boundary.
    #[test]
    fn a_bestellung_answer_carries_the_ausfuehrungsdatum() {
        let out = WimGeraeteubernahmeWorkflow::handle(
            &validated(17001, Sparte::Gas, Some("20260401")),
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "Z32".to_owned(),
                bemerkung: None,
                angaben: angaben(17001, "Z32"),
            },
        )
        .expect("Z32");
        assert_eq!(out.outbox[0].payload["pid"], 19_002);
        assert_eq!(out.outbox[0].payload["ausfuehrungsdatum"], "20260401");
        assert_eq!(out.outbox[0].payload["sparte"], "gas");
        assert_eq!(
            out.outbox[0].payload["ansprechpartner"]["kommunikation"][0]["art"],
            "email"
        );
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
    fn the_ordrsp_states_its_code_and_tree_and_a_completion_states_none() {
        let antwort = GeraeteubernahmeEvent::AntwortGesendet {
            pruefidentifikator: pid(19_001),
            antwort_code: "A01".into(),
            antwort_ebd: "E_0247".into(),
            abgelehnt: false,
            begruendung: None,
        };
        assert_eq!(
            antwort.antwort(),
            Some(Antwortcode::new("A01", Some("E_0247")))
        );
        assert_eq!(
            GeraeteubernahmeEvent::Abgelehnt { reason: "x".into() }.antwort(),
            None
        );
    }

    #[test]
    fn verlauf_states_the_messages_and_only_the_messages() {
        let antwort = GeraeteubernahmeEvent::AntwortGesendet {
            pruefidentifikator: pid(19_001),
            antwort_code: "A01".into(),
            antwort_ebd: "E_0247".into(),
            abgelehnt: false,
            begruendung: None,
        };
        assert_eq!(
            antwort.verlauf(),
            Some(stated(Richtung::Ausgang, Some(19_001), None))
        );
        let validiert = GeraeteubernahmeEvent::ValidationPassed {
            message_ref: MessageRef::new("ORD-1"),
        };
        assert_eq!(validiert.verlauf(), None);
        assert_eq!(
            GeraeteubernahmeEvent::Abgelehnt { reason: "x".into() }.verlauf(),
            None
        );
    }
}
