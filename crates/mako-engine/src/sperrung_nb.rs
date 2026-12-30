//! The NB side of the Sperrprozesse, one workflow for both Sparten.
//!
//! | Step | Message | Direction | Command |
//! |---|---|---|---|
//! | Sperr-/Entsperrauftrag | ORDERS 17115 / 17117 | LF → NB | [`SperrungNbCommand::ReceiveSperrung`] |
//! | Answer to the order | ORDRSP 19116 / 19117 | NB → LF | [`SperrungNbCommand::SendAntwort`] |
//! | The MSB's answer to an Anfrage Sperrung | ORDRSP 19118 / 19119 | MSB → NB | [`SperrungNbCommand::ReceiveMsbAntwort`] |
//! | Auftragsstatus | IFTSTA 21039 | NB → LF, MSB | [`SperrungNbCommand::ReportAusfuehrung`] |
//! | Stornierung | ORDCHG 39000 | LF → NB | [`SperrungNbCommand::ReceiveStornierung`] |
//! | Answer to the Stornierung | ORDRSP 19128 / 19129 | NB → LF | [`SperrungNbCommand::SendStornierungsantwort`] |
//!
//! Strom: BK6-24-174 GPKE Teil 2 Kap. 3.5.1–3.5.3, S. 103–115. Gas: BDEW-AWH
//! Sperrprozesse Gas V1.0 (22.09.2022) Kap. 3.2–3.4, S. 5–23 — GeLi Gas 3.0
//! (BK7-24-01-009) contains no Sperrprozess. The two describe the same steps
//! over the same Prüfidentifikatoren; what differs is the [`SperrSparteNb`]:
//! the Sparte, the Entscheidungsbäume a code is read from, the window labels
//! and whether an accepted ORDERS is acknowledged with an APERAK `BGM+312`.
//!
//! # The two answers
//!
//! The order and its Stornierung each open a window of their own, 1 WT each
//! (`mako_fristen::antwort`, rows 17115 / 17117 / 39000). A Stornierung is
//! answered whatever became of the order: the trees `E_0468` / `E_1006` refuse
//! it with `A06` where the order was refused and with `A05` / `A02` where the
//! act is done, so the state keeps a [`Stornierung`] beside the order and the
//! process stays unfinished until it is answered.

use std::marker::PhantomData;

use crate::envelope::{Antwortcode, Richtung, Verlauf};
use crate::payload::{Einzelkosten, IftstaPayload, OrdrspPayload, SupplierOrderTiming};
use crate::sperrung_lf::{ExecutionStatus, IFTSTA_SPERRUNG_PID};
use crate::types::{Pruefidentifikator, Sparte};
use crate::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

/// ORDERS 17115 „Sperrauftrag", LF → NB.
pub const SPERRAUFTRAG_PID: u32 = 17_115;
/// ORDERS 17117 „Entsperrauftrag", LF → NB.
pub const ENTSPERRAUFTRAG_PID: u32 = 17_117;
/// ORDCHG 39000 „Stornierung Sperr-/Entsperrauftrag", LF → NB (ORDCHG AHB 1.1
/// Kap. 3.1, S. 6–7).
pub const STORNIERUNG_PID: u32 = 39_000;

/// ORDERS the NB receives. The Anfrage Sperrung 17116 runs NB → MSB (ORDERS
/// AHB 1.1b Kap. 4.3, S. 25) and is received by the MSB side.
pub const SPERRUNG_PIDS: &[u32] = &[SPERRAUFTRAG_PID, ENTSPERRAUFTRAG_PID];
/// The cancellation of either order.
pub const ORDCHG_STORNIERUNG_PIDS: &[u32] = &[STORNIERUNG_PID];
/// The MSB's Bestätigung (19118) or Ablehnung (19119) of the NB's Anfrage.
pub const MSB_ANTWORT_PIDS: &[u32] = &[19_118, 19_119];

/// ORDRSP Bestätigung / Ablehnung of the order.
pub const ANTWORT_PIDS: (u32, u32) = (19_116, 19_117);
/// ORDRSP Bestätigung / Ablehnung of the Stornierung.
pub const STORNIERUNGSANTWORT_PIDS: (u32, u32) = (19_128, 19_129);

/// The zustimmende code that announces individual costs in the same message.
const INDIVIDUELLE_KOSTEN: &str = "A09";
/// The Stornierung of an order the NB has refused.
const BEREITS_ABGELEHNT: &str = "A06";

/// What a published answer code obliges the answer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeRegel {
    /// `true` for the Cluster Zustimmung, `false` for Ablehnung.
    pub zustimmung: bool,
    /// The tree requires the reason named.
    pub bemerkung: bool,
}

/// The Entscheidungsbäume of one Sparte's Sperrprozess (EBD 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Baeume {
    /// Sperrauftrag prüfen.
    pub sperrauftrag: &'static str,
    /// Entsperrauftrag prüfen.
    pub entsperrauftrag: &'static str,
    /// Stornierung prüfen.
    pub stornierung: &'static str,
    /// Prüfen, ob Sperrauftrag erfolgreich.
    pub sperrung: &'static str,
    /// The refusal of a confirmed Sperrauftrag after the MSB's answer.
    pub sperrung_verweigert: &'static str,
    /// Prüfen, ob Entsperrauftrag erfolgreich.
    pub entsperrung: &'static str,
}

impl Baeume {
    /// Strom — EBD 4.3 Kap. 6.12–6.14, S. 239–251.
    pub const STROM: Self = Self {
        sperrauftrag: "E_0470",
        entsperrauftrag: "E_0497",
        stornierung: "E_0468",
        sperrung: "E_0472",
        sperrung_verweigert: "E_0501",
        entsperrung: "E_0499",
    };
    /// Gas — EBD 4.3 Kap. 18.2–18.4, S. 810–822.
    pub const GAS: Self = Self {
        sperrauftrag: "E_1000",
        entsperrauftrag: "E_1004",
        stornierung: "E_1006",
        sperrung: "E_1003",
        sperrung_verweigert: "E_1002",
        entsperrung: "E_1005",
    };

    /// The trees of `sparte`.
    #[must_use]
    pub const fn of(sparte: Sparte) -> Self {
        match sparte {
            Sparte::Strom => Self::STROM,
            Sparte::Gas => Self::GAS,
        }
    }

    /// The tree an order of `pid` is checked against.
    #[must_use]
    pub const fn auftrag(&self, pid: u32) -> &'static str {
        if pid == SPERRAUFTRAG_PID {
            self.sperrauftrag
        } else {
            self.entsperrauftrag
        }
    }
}

/// What a Sparte changes in the NB's Sperrprozess.
pub trait SperrSparteNb: Send + Sync + 'static {
    /// The Sparte of the order.
    const SPARTE: Sparte;
    /// The name the workflow is registered and stored under.
    const WORKFLOW_NAME: &'static str;
    /// Label of the NB's answer window on the order.
    const ANTWORT_WINDOW_LABEL: &'static str;
    /// Label of the NB's answer window on the Stornierung.
    const STORNIERUNG_WINDOW_LABEL: &'static str;

    /// The published rule for `code` in the tree `codeliste`, `None` where the
    /// tree does not publish it.
    fn regel(codeliste: &str, code: &str) -> Option<CodeRegel>;
}

/// Whether `code` on the answer to an order of `order_pid` announces individual
/// costs, which the same message then carries (ORDRSP AHB 1.1b Kap. 4.3.1).
#[must_use]
pub fn verlangt_kosten(order_pid: u32, code: &str) -> bool {
    order_pid == SPERRAUFTRAG_PID && code == INDIVIDUELLE_KOSTEN
}

/// Check an answer to an order of `order_pid` against the Sparte's tree and
/// ORDRSP AHB 1.1b Kap. 4.3.1, and name the tree. `freitext` is the reason,
/// absent when blank.
///
/// # Errors
///
/// The tree does not publish the code, or the reason or the costs do not ride
/// with it as the AHB has them.
pub fn antwort_pruefen<S: SperrSparteNb>(
    order_pid: u32,
    code: &str,
    freitext: Option<&str>,
    kosten: Option<&Einzelkosten>,
) -> Result<(CodeRegel, &'static str), WorkflowError> {
    let codeliste = Baeume::of(S::SPARTE).auftrag(order_pid);
    let regel = regel::<S>(codeliste, code)?;
    if regel.bemerkung != freitext.is_some_and(|t| !t.trim().is_empty()) {
        return Err(WorkflowError::validation(format!(
            "{code:?} of {codeliste} {} — SG2 FTX+AAP rides exactly beside the codes whose tree \
             requires the reason (ORDRSP AHB 1.1b Kap. 4.3.1)",
            if regel.bemerkung {
                "requires the reason named"
            } else {
                "carries no free text"
            }
        )));
    }
    if verlangt_kosten(order_pid, code) != kosten.is_some() {
        return Err(WorkflowError::validation(format!(
            "individual costs ride exactly beside {INDIVIDUELLE_KOSTEN} on the answer to a \
             Sperrauftrag — SG27 FTX+ABO is Muss there (ORDRSP AHB 1.1b Kap. 4.3.1)"
        )));
    }
    if let Some(kosten) = kosten {
        kosten.pruefen().map_err(WorkflowError::validation)?;
    }
    Ok((regel, codeliste))
}

/// What the order a Stornierung cancels has come to, as `E_0468` / `E_1006`
/// ask for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auftragsstand {
    /// The NB refused the order.
    Abgelehnt,
    /// The act is reported as done.
    Ausgefuehrt,
    /// Anything else: unanswered, confirmed, or attempted without success.
    Offen,
}

/// Whether a Stornierung received at `eingang` came at latest the day before
/// the fixed Sperrtermin — Prüfschritt 4 of `E_0468` (EBD 4.3 Kap. 6.14.1,
/// S. 250) and its Gas copy in `E_1006` (Kap. 18.4.1). Both days are Berlin
/// calendar days.
#[must_use]
pub fn vor_dem_sperrtag(eingang: time::OffsetDateTime, sperrtermin: time::OffsetDateTime) -> bool {
    mako_fristen::berlin_date(eingang) < mako_fristen::berlin_date(sperrtermin)
}

/// Check an answer to the Stornierung of an order of `order_pid`, and name the
/// tree: Prüfschritt 1/10 settles a refused order before anything else,
/// Prüfschritt 2/20 splits the rest by the kind of order, and the day before
/// the Sperrtermin parts `A03` from `A04`.
///
/// `vor_dem_sperrtag` is [`vor_dem_sperrtag`]'s verdict for an order with a
/// fixed Sperrtermin and `None` for one the NB schedules itself: its planned
/// day is not in the order, so the person answering decides.
///
/// # Errors
///
/// The tree does not publish the code, or it does not answer this order.
pub fn stornierungsantwort_pruefen<S: SperrSparteNb>(
    order_pid: u32,
    stand: Auftragsstand,
    vor_dem_sperrtag: Option<bool>,
    code: &str,
) -> Result<(CodeRegel, &'static str), WorkflowError> {
    let codeliste = Baeume::of(S::SPARTE).stornierung;
    let regel = regel::<S>(codeliste, code)?;
    let passt = if stand == Auftragsstand::Abgelehnt {
        code == BEREITS_ABGELEHNT
    } else if order_pid == SPERRAUFTRAG_PID {
        matches!(code, "A03" | "A04" | "A05")
    } else {
        matches!(code, "A01" | "A02")
    };
    if !passt {
        return Err(WorkflowError::validation(format!(
            "{code:?} of {codeliste} does not answer the Stornierung of a {order_pid} that is \
             {stand:?} (EBD 4.3)"
        )));
    }
    if regel.zustimmung && stand == Auftragsstand::Ausgefuehrt {
        return Err(WorkflowError::validation(format!(
            "{code:?} of {codeliste} confirms a Stornierung that arrived before the act, and the \
             act is reported as done"
        )));
    }
    let falscher_tag = match vor_dem_sperrtag {
        Some(true) => "A04",
        Some(false) => "A03",
        None => "",
    };
    if order_pid == SPERRAUFTRAG_PID && code == falscher_tag {
        return Err(WorkflowError::validation(format!(
            "{code:?} of {codeliste} does not fit the day the Stornierung arrived: A03 is for one \
             received at latest the day before the fixed Sperrtermin, A04 for a later one (EBD 4.3)"
        )));
    }
    Ok((regel, codeliste))
}

// ── Domain data ───────────────────────────────────────────────────────────────

/// `SG2 NAD+Z24` — where the NB meets the LF's Beauftragter.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Treffpunkt {
    /// Free description of the place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hinweis: Option<String>,
    /// Street and house number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strasse: Option<String>,
    /// Postal code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plz: Option<String>,
    /// Town.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ort: Option<String>,
    /// Country code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<String>,
}

/// What the LF's order asks of the field work.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Vorgaben {
    /// The Sperrtermin, the earliest start or the permitted hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<SupplierOrderTiming>,
    /// The meeting point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub treffpunkt: Option<Treffpunkt>,
    /// `FTX+ACB` — the LF's remark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hinweis: Option<String>,
}

/// The LF's Stornierung of the order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stornierung {
    /// `BGM` DE 1004 of the ORDCHG, which the answer echoes in `SG1 RFF+ACW`.
    pub document_number: String,
    /// When the ORDCHG arrived: the answer window and the day `E_0468` /
    /// `E_1006` ask for both count from it.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: time::OffsetDateTime,
    /// The NB still owes the answer.
    pub offen: bool,
}

impl Stornierung {
    /// When the answer is due.
    fn faellig_at(&self) -> time::OffsetDateTime {
        mako_fristen::antwort::operator_window(STORNIERUNG_PID, self.received_at).deadline
    }
}

/// The order as the NB received it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SperrungNbData {
    /// BGM DE 1004 of the original ORDERS.
    pub document_number: String,
    /// Digest of the original ORDERS business segments.
    pub content_digest: String,
    /// NB named by NAD+MR.
    pub receiver: MarktpartnerCode,
    /// MaLo-ID from LOC+172.
    pub location_id: MaLo,
    /// Ordering LF from NAD+MS.
    pub sender: MarktpartnerCode,
    /// `DTM+137` — when the LF issued the order; `None` where the ORDERS
    /// carries no readable one.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub document_date: Option<time::OffsetDateTime>,
    /// 17115 or 17117.
    pub pruefidentifikator: Pruefidentifikator,
    /// What the order asks of the field work.
    pub vorgaben: Vorgaben,
    /// The LF's Stornierung, once one arrived.
    pub stornierung: Option<Stornierung>,
}

impl SperrungNbData {
    fn ist_sperrauftrag(&self) -> bool {
        self.pruefidentifikator.as_u32() == SPERRAUFTRAG_PID
    }

    /// `BGM` DE 1001 — `Z51` „Sperrung" or `Z52` „Entsperrung".
    fn document_code(&self) -> &'static str {
        if self.ist_sperrauftrag() {
            "Z51"
        } else {
            "Z52"
        }
    }

    fn stornierung_offen(&self) -> bool {
        self.stornierung.as_ref().is_some_and(|s| s.offen)
    }

    /// The fixed Sperrtermin (`DTM+203`), where the order names one.
    fn fester_sperrtermin(&self) -> Option<time::OffsetDateTime> {
        match self.vorgaben.timing {
            Some(SupplierOrderTiming::CourtAppointment(at)) => Some(at),
            _ => None,
        }
    }

    /// The notice of a lifecycle step on this order; `pid` is the message it
    /// reports on.
    fn notiz<S: SperrSparteNb>(
        &self,
        kind: &'static str,
        pid: u32,
        extra: serde_json::Value,
    ) -> PendingOutbox {
        let mut data = serde_json::json!({
            "pid": pid,
            "malo_id": self.location_id,
            "sparte": match S::SPARTE {
                Sparte::Strom => "STROM",
                Sparte::Gas => "GAS",
            },
            "own_mp_id": self.receiver,
            "own_role": "NB",
            "partner_mp_id": self.sender,
            "order_reference": self.document_number,
            "answer_context": "owed",
        });
        if let (Some(data), serde_json::Value::Object(extra)) = (data.as_object_mut(), extra) {
            data.extend(extra);
        }
        PendingOutbox::new(kind, "", data)
    }

    /// When the order was issued and its Vorgaben, as the initiated notice
    /// states them: one key per fact, none for a fact the order does not carry.
    fn vorgaben_notiz(&self) -> serde_json::Value {
        let mut data = serde_json::Map::new();
        let mut put = |key: &str, value: serde_json::Value| {
            data.insert(key.to_owned(), value);
        };
        if let Some(at) = self.document_date {
            put("document_date", rfc3339(at));
        }
        match self.vorgaben.timing {
            Some(SupplierOrderTiming::CourtAppointment(at)) => put("ausfuehrung_am", rfc3339(at)),
            Some(SupplierOrderTiming::EarliestStart(at)) => put("fruehestens_am", rfc3339(at)),
            Some(SupplierOrderTiming::Restore(hours)) => {
                put("arbeitszeit", serde_json::json!(hours));
            }
            None => {}
        }
        if let Some(treffpunkt) = &self.vorgaben.treffpunkt {
            put("treffpunkt", serde_json::json!(treffpunkt));
        }
        if let Some(hinweis) = &self.vorgaben.hinweis {
            put("hinweis", hinweis.clone().into());
        }
        data.into()
    }
}

fn rfc3339(at: time::OffsetDateTime) -> serde_json::Value {
    at.format(&time::format_description::well_known::Rfc3339)
        .map_or(serde_json::Value::Null, Into::into)
}

/// The physical outcome of a confirmed order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ausfuehrung {
    /// `Z14` — the act is done.
    Executed {
        /// Actual completion time, `SG15 DTM+293`.
        #[serde(with = "time::serde::rfc3339")]
        completed_at: time::OffsetDateTime,
        /// EBD code of the outcome.
        code: String,
        /// The field team's note, kept with the event and not transmitted.
        #[serde(default)]
        note: Option<String>,
    },
    /// `Z13` — the act could not be carried out.
    Failed {
        /// EBD code of the outcome.
        code: String,
        /// Reason reported by the field team.
        reason: String,
    },
    /// `Z32` — the MSB's answer rules the Sperrung out.
    Refused {
        /// EBD code of the refusal.
        code: String,
        /// The MSB's reason, which the LF is told.
        reason: String,
    },
}

impl Ausfuehrung {
    /// The outcome as the workflow's state and the 21039 state it.
    #[must_use]
    pub const fn status(&self) -> ExecutionStatus {
        match self {
            Self::Executed { .. } => ExecutionStatus::Executed,
            Self::Failed { .. } => ExecutionStatus::Failed,
            Self::Refused { .. } => ExecutionStatus::Rejected,
        }
    }

    /// The EBD code of the outcome.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::Executed { code, .. }
            | Self::Failed { code, .. }
            | Self::Refused { code, .. } => code,
        }
    }

    /// `SG15 STS` as the 21039 for an order of `pid` states this outcome —
    /// IFTSTA AHB 2.1 Kap. 7.2, S. 46–47 — or `None` where the Sparte's trees
    /// do not publish the code for it, or a reason is missing.
    #[must_use]
    pub fn sts(&self, sparte: Sparte, pid: u32) -> Option<Sts> {
        let baeume = Baeume::of(sparte);
        let kategorie = if pid == SPERRAUFTRAG_PID {
            "Z37"
        } else {
            "Z38"
        };
        let ausgefuehrt = if pid == SPERRAUFTRAG_PID {
            baeume.sperrung
        } else {
            baeume.entsperrung
        };
        let (code_4405, codeliste) = match self {
            Self::Executed { .. } => ("Z14", ausgefuehrt),
            Self::Failed { reason, .. } if !reason.trim().is_empty() => ("Z13", ausgefuehrt),
            Self::Refused { reason, .. } if !reason.trim().is_empty() => {
                ("Z32", baeume.sperrung_verweigert)
            }
            _ => return None,
        };
        let (order, status) =
            ExecutionStatus::from_sts(sparte, kategorie, code_4405, self.code(), codeliste)?;
        (order == pid && status == self.status()).then_some(Sts {
            kategorie,
            code: code_4405,
            codeliste,
        })
    }

    /// `SG25 FTX+ACB`, Muss beside exactly these codes (IFTSTA AHB 2.1
    /// Kap. 7.2): Sperrung `A04`–`A06`, Entsperrung `A02`, and the refusal.
    fn bemerkung(&self, pid: u32) -> Option<&str> {
        match self {
            Self::Executed { .. } => None,
            Self::Failed { code, reason } => {
                let muss = if pid == SPERRAUFTRAG_PID {
                    matches!(code.as_str(), "A04" | "A05" | "A06")
                } else {
                    code == "A02"
                };
                muss.then_some(reason)
            }
            Self::Refused { reason, .. } => Some(reason),
        }
    }
}

/// `SG15 STS` of a 21039: DE 9015, DE 4405 and the tree in DE 1131.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sts {
    /// `Z37` Sperren or `Z38` Entsperren.
    pub kategorie: &'static str,
    /// `Z14`, `Z13` or `Z32`.
    pub code: &'static str,
    /// The Entscheidungsbaum the outcome's code comes from.
    pub codeliste: &'static str,
}

/// An addressee of a further copy of the Auftragsstatus.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub struct StatusKopie {
    /// The MSB at the Marktlokation.
    pub mp_id: MarktpartnerCode,
    /// Reference of the copy's IFTSTA.
    pub message_ref: MessageRef,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events of the NB side of the Sperrprozess.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SperrungNbEvent {
    /// ORDERS 17115 / 17117 received from the LF.
    AnweisungErhalten {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// NB named by NAD+MR.
        receiver: MarktpartnerCode,
        /// MaLo-ID from LOC+172.
        location_id: MaLo,
        /// Ordering LF from NAD+MS.
        sender: MarktpartnerCode,
        /// `DTM+137`.
        #[serde(default, with = "time::serde::rfc3339::option")]
        document_date: Option<time::OffsetDateTime>,
        /// UNH DE 0062.
        message_ref: MessageRef,
        /// 17115 or 17117.
        pruefidentifikator: Pruefidentifikator,
        /// What the order asks of the field work.
        vorgaben: Box<Vorgaben>,
    },
    /// An identical order or Stornierung arrived with another transport
    /// reference.
    Redelivered {
        /// PID of the delivery.
        pruefidentifikator: Pruefidentifikator,
        /// UNH DE 0062.
        message_ref: MessageRef,
    },
    /// The ORDERS passed its AHB check. Strom acknowledges it with an APERAK
    /// `BGM+312` queued beside this event.
    ValidationPassed {
        /// UNH DE 0062 of the validated message.
        message_ref: MessageRef,
        /// The APERAK 312 went out with this event.
        anerkannt: bool,
    },
    /// The ORDERS failed its AHB check; the APERAK 313 is queued beside it.
    Rejected {
        /// The findings.
        reason: String,
    },
    /// The NB answered the order with ORDRSP 19116 / 19117.
    AntwortGesendet {
        /// 19116 or 19117 — picked by the code's Cluster.
        pruefidentifikator: Pruefidentifikator,
        /// The code.
        antwort_code: String,
        /// The tree it was read from.
        codeliste: String,
        /// Reference of the outbound ORDRSP.
        message_ref: MessageRef,
    },
    /// ORDRSP 19118 / 19119 received from the MSB.
    MsbAntwortErhalten {
        /// 19118 or 19119.
        pruefidentifikator: Pruefidentifikator,
        /// The MSB agrees to the Sperrung.
        is_confirmed: bool,
        /// UNH DE 0062.
        message_ref: MessageRef,
    },
    /// The NB reported the outcome to the LF with IFTSTA 21039.
    AusfuehrungGemeldet {
        /// The outcome.
        outcome: Ausfuehrung,
        /// Reference of the outbound IFTSTA.
        message_ref: MessageRef,
    },
    /// The successful outcome went to the MSB as well.
    AuftragsstatusAnMsbGesendet {
        /// The MSB addressed.
        msb: MarktpartnerCode,
        /// Reference of the outbound IFTSTA.
        message_ref: MessageRef,
    },
    /// ORDCHG 39000 received from the LF.
    StornierungErhalten {
        /// 39000.
        pruefidentifikator: Pruefidentifikator,
        /// BGM DE 1004 of the ORDCHG.
        document_number: String,
        /// The LF cancelling its order.
        sender: MarktpartnerCode,
        /// UNH DE 0062.
        message_ref: MessageRef,
        /// When the ORDCHG arrived.
        #[serde(with = "time::serde::rfc3339")]
        received_at: time::OffsetDateTime,
    },
    /// The NB answered the Stornierung with ORDRSP 19128 / 19129.
    StornierungBeantwortet {
        /// 19128 or 19129 — picked by the code's Cluster.
        pruefidentifikator: Pruefidentifikator,
        /// The code.
        antwort_code: String,
        /// The tree it was read from.
        codeliste: String,
        /// Reference of the outbound ORDRSP.
        message_ref: MessageRef,
    },
    /// An answer window passed with the answer still owed.
    DeadlineExpired {
        /// The fired deadline.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl EventPayload for SperrungNbEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnweisungErhalten { .. } => "SperrungNbAnweisungErhalten",
            Self::Redelivered { .. } => "SperrungNbRedelivered",
            Self::ValidationPassed { .. } => "SperrungNbValidationPassed",
            Self::Rejected { .. } => "SperrungNbRejected",
            Self::AntwortGesendet { .. } => "SperrungNbAntwortGesendet",
            Self::MsbAntwortErhalten { .. } => "SperrungNbMsbAntwortErhalten",
            Self::AusfuehrungGemeldet { .. } => "SperrungNbAusfuehrungGemeldet",
            Self::AuftragsstatusAnMsbGesendet { .. } => "SperrungNbAuftragsstatusAnMsbGesendet",
            Self::StornierungErhalten { .. } => "SperrungNbStornierungErhalten",
            Self::StornierungBeantwortet { .. } => "SperrungNbStornierungBeantwortet",
            Self::DeadlineExpired { .. } => "SperrungNbDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        let nachricht = |richtung, pid: u32, message_ref: &MessageRef| {
            Some(Verlauf {
                richtung,
                pid: Some(pid),
                message_ref: Some(message_ref.as_str().to_owned()),
            })
        };
        match self {
            Self::AnweisungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::Redelivered {
                pruefidentifikator,
                message_ref,
            }
            | Self::MsbAntwortErhalten {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::StornierungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => nachricht(Richtung::Eingang, pruefidentifikator.as_u32(), message_ref),
            Self::AntwortGesendet {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::StornierungBeantwortet {
                pruefidentifikator,
                message_ref,
                ..
            } => nachricht(Richtung::Ausgang, pruefidentifikator.as_u32(), message_ref),
            Self::AusfuehrungGemeldet { message_ref, .. }
            | Self::AuftragsstatusAnMsbGesendet { message_ref, .. } => {
                nachricht(Richtung::Ausgang, IFTSTA_SPERRUNG_PID.as_u32(), message_ref)
            }
            // The APERAK queued beside it.
            Self::ValidationPassed {
                anerkannt: true, ..
            }
            | Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            Self::ValidationPassed { .. } | Self::DeadlineExpired { .. } => None,
        }
    }

    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet {
                antwort_code,
                codeliste,
                ..
            }
            | Self::StornierungBeantwortet {
                antwort_code,
                codeliste,
                ..
            } => Some(Antwortcode {
                code: antwort_code.clone(),
                codeliste: Some(codeliste.clone()),
            }),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of the NB side of the Sperrprozess.
///
/// ```text
/// New → AnweisungErhalten → ValidationPassed → Bestaetigt → Ausgefuehrt
///                         ↘ Rejected        ↘ Abgelehnt   ↘ Gescheitert
///                                                         ↘ Verweigert
///       (any state with an order that is not Ausgefuehrt or Abgelehnt) → Storniert
/// ```
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum SperrungNbState {
    /// Nothing received yet.
    #[default]
    New,
    /// The ORDERS arrived; its AHB check is recorded in the same batch.
    AnweisungErhalten(SperrungNbData),
    /// The order is valid; the NB owes its answer.
    ValidationPassed(SperrungNbData),
    /// ORDRSP 19116 sent; the act and its report are due.
    Bestaetigt(SperrungNbData),
    /// ORDRSP 19117 sent.
    Abgelehnt(SperrungNbData),
    /// The act is done and reported.
    Ausgefuehrt(SperrungNbData),
    /// The act failed and the failure is reported.
    Gescheitert(SperrungNbData),
    /// The MSB's answer ruled the act out, and the LF knows.
    Verweigert(SperrungNbData),
    /// ORDRSP 19128 sent: the order is withdrawn.
    Storniert(SperrungNbData),
    /// The ORDERS failed its AHB check.
    Rejected {
        /// The declined original remains addressable.
        order: SperrungNbData,
        /// The findings.
        reason: String,
    },
    /// An answer window lapsed while the NB still owed the answer.
    ///
    /// Neither GPKE Teil 2 Kap. 3.5 nor the AWH Sperrprozesse Gas Kap. 3.2–3.4
    /// states a consequence of the NB missing its window. The lapse is a Frist
    /// breach for the operator to act on, not a rejection: every command
    /// `offen` accepts is still accepted, and the breach stands until the late
    /// answer is given.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<SperrungNbState>,
    },
}

impl SperrungNbState {
    /// Stable string label for the current variant.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AnweisungErhalten(_) => "AnweisungErhalten",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::Bestaetigt(_) => "Bestaetigt",
            Self::Abgelehnt(_) => "Abgelehnt",
            Self::Ausgefuehrt(_) => "Ausgefuehrt",
            Self::Gescheitert(_) => "Gescheitert",
            Self::Verweigert(_) => "Verweigert",
            Self::Storniert(_) => "Storniert",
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

    /// Whether the window `label` names has already lapsed.
    fn abgelaufen(&self, window: &str) -> bool {
        match self {
            Self::FristAbgelaufen { label, offen } => label == window || offen.abgelaufen(window),
            _ => false,
        }
    }

    /// Whether the process has ended. An unanswered Stornierung keeps any
    /// outcome open.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Abgelehnt(order)
            | Self::Ausgefuehrt(order)
            | Self::Gescheitert(order)
            | Self::Verweigert(order) => !order.stornierung_offen(),
            Self::Storniert(_) | Self::Rejected { .. } => true,
            Self::New
            | Self::AnweisungErhalten(_)
            | Self::ValidationPassed(_)
            | Self::Bestaetigt(_)
            | Self::FristAbgelaufen { .. } => false,
        }
    }

    /// The order, once one was received.
    #[must_use]
    pub fn sperrung_data(&self) -> Option<&SperrungNbData> {
        match self {
            Self::New => None,
            Self::FristAbgelaufen { offen, .. } => offen.sperrung_data(),
            Self::AnweisungErhalten(order)
            | Self::ValidationPassed(order)
            | Self::Bestaetigt(order)
            | Self::Abgelehnt(order)
            | Self::Ausgefuehrt(order)
            | Self::Gescheitert(order)
            | Self::Verweigert(order)
            | Self::Storniert(order)
            | Self::Rejected { order, .. } => Some(order),
        }
    }

    fn sperrung_data_mut(&mut self) -> Option<&mut SperrungNbData> {
        match self {
            Self::New => None,
            Self::FristAbgelaufen { offen, .. } => offen.sperrung_data_mut(),
            Self::AnweisungErhalten(order)
            | Self::ValidationPassed(order)
            | Self::Bestaetigt(order)
            | Self::Abgelehnt(order)
            | Self::Ausgefuehrt(order)
            | Self::Gescheitert(order)
            | Self::Verweigert(order)
            | Self::Storniert(order)
            | Self::Rejected { order, .. } => Some(order),
        }
    }

    /// The state without its lapses, and the lapsed labels innermost first.
    fn ohne_lapses(self) -> (Self, Vec<String>) {
        match self {
            Self::FristAbgelaufen { label, offen } => {
                let (state, mut labels) = offen.ohne_lapses();
                labels.push(label);
                (state, labels)
            }
            other => (other, Vec::new()),
        }
    }

    /// The transition of `event` on a state without lapses.
    fn nach(self, event: &SperrungNbEvent) -> Self {
        match (self, event) {
            (
                _,
                SperrungNbEvent::AnweisungErhalten {
                    document_number,
                    content_digest,
                    receiver,
                    location_id,
                    sender,
                    document_date,
                    pruefidentifikator,
                    vorgaben,
                    ..
                },
            ) => Self::AnweisungErhalten(SperrungNbData {
                document_number: document_number.clone(),
                content_digest: content_digest.clone(),
                receiver: receiver.clone(),
                location_id: location_id.clone(),
                sender: sender.clone(),
                document_date: *document_date,
                pruefidentifikator: *pruefidentifikator,
                vorgaben: vorgaben.as_ref().clone(),
                stornierung: None,
            }),
            (Self::AnweisungErhalten(order), SperrungNbEvent::ValidationPassed { .. }) => {
                Self::ValidationPassed(order)
            }
            (Self::AnweisungErhalten(order), SperrungNbEvent::Rejected { reason }) => {
                Self::Rejected {
                    order,
                    reason: reason.clone(),
                }
            }
            (
                Self::ValidationPassed(order),
                SperrungNbEvent::AntwortGesendet {
                    pruefidentifikator, ..
                },
            ) => {
                if pruefidentifikator.as_u32() == ANTWORT_PIDS.0 {
                    Self::Bestaetigt(order)
                } else {
                    Self::Abgelehnt(order)
                }
            }
            (Self::Bestaetigt(order), SperrungNbEvent::AusfuehrungGemeldet { outcome, .. }) => {
                match outcome.status() {
                    ExecutionStatus::Executed => Self::Ausgefuehrt(order),
                    ExecutionStatus::Failed => Self::Gescheitert(order),
                    ExecutionStatus::Rejected => Self::Verweigert(order),
                }
            }
            (
                mut state,
                SperrungNbEvent::StornierungErhalten {
                    document_number,
                    received_at,
                    ..
                },
            ) => {
                if let Some(order) = state.sperrung_data_mut() {
                    order.stornierung = Some(Stornierung {
                        document_number: document_number.clone(),
                        received_at: *received_at,
                        offen: true,
                    });
                }
                state
            }
            (
                mut state,
                SperrungNbEvent::StornierungBeantwortet {
                    pruefidentifikator, ..
                },
            ) => {
                let Some(order) = state.sperrung_data_mut() else {
                    return state;
                };
                if let Some(stornierung) = &mut order.stornierung {
                    stornierung.offen = false;
                }
                if pruefidentifikator.as_u32() == STORNIERUNGSANTWORT_PIDS.0 {
                    Self::Storniert(order.clone())
                } else {
                    state
                }
            }
            (state, _) => state,
        }
    }
}

impl crate::workflow::OccupiesBusinessKey for SperrungNbState {
    /// The Marktlokation is held while the NB owes an answer or the act. An
    /// order that ended leaves room for the next one — an Entsperrung follows
    /// every Sperrung.
    fn occupies_business_key(&self) -> bool {
        !matches!(self.offen(), Self::New) && !self.offen().is_terminal()
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands of the NB side of the Sperrprozess.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum SperrungNbCommand {
    /// Inbound ORDERS 17115 / 17117.
    ReceiveSperrung {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// 17115 or 17117.
        pid: Pruefidentifikator,
        /// Ordering LF.
        sender: MarktpartnerCode,
        /// Receiving NB.
        receiver: MarktpartnerCode,
        /// The Marktlokation.
        location_id: MaLo,
        /// `DTM+137` of the ORDERS.
        #[cfg_attr(
            feature = "testing",
            serde(default, with = "time::serde::rfc3339::option")
        )]
        document_date: Option<time::OffsetDateTime>,
        /// UNH DE 0062.
        message_ref: MessageRef,
        /// What the order asks of the field work.
        vorgaben: Box<Vorgaben>,
        /// The AHB check passed.
        validation_passed: bool,
        /// The findings when it did not.
        validation_errors: Vec<String>,
    },
    /// The NB answers the order.
    SendAntwort {
        /// The code; its Cluster picks 19116 or 19117.
        code: String,
        /// `SG2 FTX+AAP`, Muss beside a code whose tree requires the reason.
        freitext: Option<String>,
        /// The individual costs `A09` announces.
        kosten: Option<Einzelkosten>,
        /// Reference of the outbound ORDRSP.
        message_ref: MessageRef,
    },
    /// Inbound ORDRSP 19118 / 19119 from the MSB.
    ReceiveMsbAntwort {
        /// 19118 or 19119.
        pid: Pruefidentifikator,
        /// `true` for 19118.
        is_confirmed: bool,
        /// UNH DE 0062.
        message_ref: MessageRef,
    },
    /// The NB reports the outcome.
    ReportAusfuehrung {
        /// The outcome.
        outcome: Ausfuehrung,
        /// Reference of the IFTSTA to the LF.
        message_ref: MessageRef,
        /// The MSB's copy, sent beside a successful outcome.
        msb: Option<StatusKopie>,
    },
    /// Inbound ORDCHG 39000.
    ReceiveStornierung {
        /// 39000.
        pid: Pruefidentifikator,
        /// BGM DE 1004 of the ORDCHG.
        document_number: String,
        /// The LF cancelling its order.
        sender: MarktpartnerCode,
        /// UNH DE 0062.
        message_ref: MessageRef,
        /// When the ORDCHG arrived.
        #[cfg_attr(feature = "testing", serde(with = "time::serde::rfc3339"))]
        received_at: time::OffsetDateTime,
    },
    /// The NB answers the Stornierung.
    SendStornierungsantwort {
        /// The code; its Cluster picks 19128 or 19129.
        code: String,
        /// Reference of the outbound ORDRSP.
        message_ref: MessageRef,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// The deadline.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl CommandPayload for SperrungNbCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// NB side of the Sperrprozess in the Sparte `S`.
pub struct SperrungNbWorkflow<S>(PhantomData<S>);

/// The one guard a fired deadline passes: does the NB still owe the answer the
/// window `label` names?
fn window_open<S: SperrSparteNb>(label: &str, state: &SperrungNbState) -> bool {
    if label == S::ANTWORT_WINDOW_LABEL {
        matches!(
            state.offen(),
            SperrungNbState::AnweisungErhalten(_) | SperrungNbState::ValidationPassed(_)
        )
    } else if label == S::STORNIERUNG_WINDOW_LABEL {
        state
            .sperrung_data()
            .is_some_and(SperrungNbData::stornierung_offen)
    } else {
        false
    }
}

/// Whether `label` fires now: its window is open and has not lapsed before.
fn lapses<S: SperrSparteNb>(label: &str, state: &SperrungNbState) -> bool {
    window_open::<S>(label, state) && !state.abgelaufen(label)
}

fn pid(value: u32) -> Pruefidentifikator {
    Pruefidentifikator::const_new(value)
}

fn regel<S: SperrSparteNb>(codeliste: &str, code: &str) -> Result<CodeRegel, WorkflowError> {
    S::regel(codeliste, code).ok_or_else(|| {
        WorkflowError::validation(format!(
            "{code:?} is not published in {codeliste} (EBD 4.3)"
        ))
    })
}

impl<S: SperrSparteNb> SperrungNbWorkflow<S> {
    fn receive_sperrung(
        state: &SperrungNbState,
        event: SperrungNbEvent,
        validation_errors: Option<Vec<String>>,
    ) -> Result<WorkflowOutput<SperrungNbEvent>, WorkflowError> {
        let SperrungNbState::AnweisungErhalten(order) = SperrungNbState::New.nach(&event) else {
            unreachable!("an order event opens the order state")
        };
        let SperrungNbEvent::AnweisungErhalten { message_ref, .. } = &event else {
            unreachable!("called with the order event")
        };
        let message_ref = message_ref.clone();
        if validation_errors.is_none()
            && state.sperrung_data().is_some_and(|o| {
                o.content_digest == order.content_digest
                    && o.document_number == order.document_number
                    && o.sender == order.sender
                    && o.receiver == order.receiver
                    && o.pruefidentifikator == order.pruefidentifikator
                    && o.location_id == order.location_id
            })
        {
            return Ok(vec![SperrungNbEvent::Redelivered {
                pruefidentifikator: order.pruefidentifikator,
                message_ref,
            }]
            .into());
        }
        if !matches!(state, SperrungNbState::New) {
            return Err(WorkflowError::invalid_state("New", state.label()));
        }
        if !SPERRUNG_PIDS.contains(&order.pruefidentifikator.as_u32()) {
            return Err(WorkflowError::rejected(format!(
                "expected a Sperrauftrag or Entsperrauftrag (17115 or 17117), got {}",
                order.pruefidentifikator
            )));
        }
        let (nb, lf) = (order.receiver.as_str(), order.sender.as_str());
        if let Some(errors) = validation_errors {
            let reason = errors.join("; ");
            // APERAK BGM+313 — both Sparten (APERAK AHB 1.1 Kap. 2.3, 2.4).
            let aperak = PendingOutbox::aperak_fehler(
                nb,
                lf,
                message_ref.as_str(),
                crate::erc::codes::Z29,
                reason.clone(),
            )
            .caused_by(1);
            return Ok(WorkflowOutput::with_outbox(
                vec![event, SperrungNbEvent::Rejected { reason }],
                vec![aperak],
            ));
        }
        // An accepted Strom ORDERS is acknowledged with BGM+312; Gas has no
        // Anerkennungsmeldung (APERAK AHB 1.1 Kap. 2.3, 2.4).
        let anerkannt = S::SPARTE == Sparte::Strom;
        let mut outbox = vec![
            order
                .notiz::<S>(
                    "ProcessInitiated",
                    order.pruefidentifikator.as_u32(),
                    order.vorgaben_notiz(),
                )
                .caused_by(0),
        ];
        if anerkannt {
            outbox
                .push(PendingOutbox::aperak_anerkennung(nb, lf, message_ref.as_str()).caused_by(1));
        }
        Ok(WorkflowOutput::with_outbox(
            vec![
                event,
                SperrungNbEvent::ValidationPassed {
                    message_ref,
                    anerkannt,
                },
            ],
            outbox,
        ))
    }

    fn send_antwort(
        state: &SperrungNbState,
        code: String,
        freitext: Option<String>,
        kosten: Option<Einzelkosten>,
        message_ref: MessageRef,
    ) -> Result<WorkflowOutput<SperrungNbEvent>, WorkflowError> {
        let SperrungNbState::ValidationPassed(order) = state else {
            return Err(WorkflowError::invalid_state(
                "ValidationPassed",
                state.label(),
            ));
        };
        let (regel, codeliste) = antwort_pruefen::<S>(
            order.pruefidentifikator.as_u32(),
            &code,
            freitext.as_deref(),
            kosten.as_ref(),
        )?;
        let freitext = freitext.filter(|_| regel.bemerkung);
        let answer_pid = if regel.zustimmung {
            ANTWORT_PIDS.0
        } else {
            ANTWORT_PIDS.1
        };
        let ordrsp = PendingOutbox::typed(
            order.sender.as_str(),
            &OrdrspPayload {
                order_reference: Some(order.document_number.clone()),
                antwort_freitext: freitext,
                einzelkosten: kosten,
                ..Self::ordrsp(order, answer_pid, &code, codeliste, &message_ref)
            },
        );
        let order_pid = order.pruefidentifikator.as_u32();
        // A refused order is over; a confirmed one still owes the act.
        let notiz = if regel.zustimmung {
            order.notiz::<S>("ProcessAnswered", order_pid, serde_json::Value::Null)
        } else {
            order.notiz::<S>(
                "ProcessCompleted",
                order_pid,
                serde_json::json!({ "outcome": "rejected" }),
            )
        };
        Ok(WorkflowOutput::with_outbox(
            vec![SperrungNbEvent::AntwortGesendet {
                pruefidentifikator: pid(answer_pid),
                antwort_code: code,
                codeliste: codeliste.to_owned(),
                message_ref,
            }],
            vec![ordrsp, notiz],
        ))
    }

    fn ordrsp(
        order: &SperrungNbData,
        answer_pid: u32,
        code: &str,
        codeliste: &str,
        message_ref: &MessageRef,
    ) -> OrdrspPayload {
        OrdrspPayload {
            pid: Some(answer_pid),
            sender: Some(order.receiver.as_str().to_owned()),
            receiver: Some(order.sender.as_str().to_owned()),
            message_ref: Some(message_ref.as_str().to_owned()),
            document_code: Some(order.document_code().to_owned()),
            document_id: Some(message_ref.as_str().to_owned()),
            antwort_code: Some(code.to_owned()),
            antwort_codeliste: Some(codeliste.to_owned()),
            ..Default::default()
        }
    }

    fn report_ausfuehrung(
        state: &SperrungNbState,
        outcome: &Ausfuehrung,
        message_ref: MessageRef,
        msb: Option<StatusKopie>,
    ) -> Result<WorkflowOutput<SperrungNbEvent>, WorkflowError> {
        let SperrungNbState::Bestaetigt(order) = state else {
            return Err(WorkflowError::invalid_state("Bestaetigt", state.label()));
        };
        let order_pid = order.pruefidentifikator.as_u32();
        let sts = outcome.sts(S::SPARTE, order_pid).ok_or_else(|| {
            WorkflowError::rejected(format!(
                "{:?} is no published outcome of a {order_pid} in this Sparte, or its reason is \
                 missing (EBD 4.3)",
                outcome.code()
            ))
        })?;
        let iftsta = |recipient: &MarktpartnerCode, reference: &MessageRef| {
            PendingOutbox::typed(
                recipient.as_str(),
                &IftstaPayload {
                    pid: IFTSTA_SPERRUNG_PID.as_u32(),
                    sender: Some(order.receiver.as_str().to_owned()),
                    receiver: Some(recipient.as_str().to_owned()),
                    message_ref: Some(reference.as_str().to_owned()),
                    document_id: Some(reference.as_str().to_owned()),
                    sts_kategorie: Some(sts.kategorie.to_owned()),
                    sts_code: Some(sts.code.to_owned()),
                    antwort_code: Some(outcome.code().to_owned()),
                    antwort_codeliste: Some(sts.codeliste.to_owned()),
                    malo: Some(order.location_id.as_str().to_owned()),
                    fertigstellung: match outcome {
                        Ausfuehrung::Executed { completed_at, .. } => Some(*completed_at),
                        _ => None,
                    },
                    bemerkung: outcome.bemerkung(order_pid).map(str::to_owned),
                    ..Default::default()
                },
            )
        };
        let mut outbox = vec![iftsta(&order.sender, &message_ref)];
        let mut events = vec![SperrungNbEvent::AusfuehrungGemeldet {
            outcome: outcome.clone(),
            message_ref,
        }];
        // „Wenn Sperrung erfolgreich": the MSB hears of a success alone (GPKE
        // Teil 2 Kap. 3.5.1.2 Nr. 6, S. 108; AWH Kap. 3.2.2 Nr. 6, S. 13).
        let mut informed = None;
        if let Some(kopie) = msb.filter(|_| outcome.status() == ExecutionStatus::Executed) {
            informed = Some(kopie.mp_id.clone());
            outbox.push(iftsta(&kopie.mp_id, &kopie.message_ref).caused_by(1));
            events.push(SperrungNbEvent::AuftragsstatusAnMsbGesendet {
                msb: kopie.mp_id,
                message_ref: kopie.message_ref,
            });
        }
        let verdict = match outcome.status() {
            ExecutionStatus::Executed => "executed",
            ExecutionStatus::Failed => "failed",
            ExecutionStatus::Rejected => "refused",
        };
        let mut data = serde_json::Map::from_iter([("outcome".to_owned(), verdict.into())]);
        if let Ausfuehrung::Executed { completed_at, .. } = outcome {
            data.insert("completed_at".to_owned(), rfc3339(*completed_at));
        }
        if let Some(msb) = informed {
            data.insert("msb_mp_id".to_owned(), serde_json::json!(msb));
        }
        outbox.push(order.notiz::<S>("ProcessCompleted", order_pid, data.into()));
        Ok(WorkflowOutput::with_outbox(events, outbox))
    }

    fn receive_stornierung(
        state: &SperrungNbState,
        inbound: Pruefidentifikator,
        document_number: String,
        sender: MarktpartnerCode,
        message_ref: MessageRef,
        received_at: time::OffsetDateTime,
    ) -> Result<WorkflowOutput<SperrungNbEvent>, WorkflowError> {
        if inbound.as_u32() != STORNIERUNG_PID {
            return Err(WorkflowError::rejected(format!(
                "expected the Stornierung {STORNIERUNG_PID}, got {inbound}"
            )));
        }
        let Some(order) = state.sperrung_data() else {
            return Err(WorkflowError::invalid_state(
                "a received order",
                state.label(),
            ));
        };
        if order.sender != sender {
            return Err(WorkflowError::rejected(
                "only the LF that placed the order may cancel it",
            ));
        }
        match &order.stornierung {
            Some(known) if known.document_number == document_number => {
                return Ok(vec![SperrungNbEvent::Redelivered {
                    pruefidentifikator: inbound,
                    message_ref,
                }]
                .into());
            }
            Some(known) if known.offen => {
                return Err(WorkflowError::rejected(format!(
                    "the Stornierung {:?} of this order is still unanswered",
                    known.document_number
                )));
            }
            _ => {}
        }
        if matches!(
            state,
            SperrungNbState::Storniert(_) | SperrungNbState::Rejected { .. }
        ) {
            return Err(WorkflowError::invalid_state(
                "an order that is neither storniert nor refused by APERAK",
                state.label(),
            ));
        }
        let notiz = order.notiz::<S>(
            "ProcessInitiated",
            STORNIERUNG_PID,
            serde_json::json!({ "order_pid": order.pruefidentifikator.as_u32() }),
        );
        Ok(WorkflowOutput::with_outbox(
            vec![SperrungNbEvent::StornierungErhalten {
                pruefidentifikator: inbound,
                document_number,
                sender,
                message_ref,
                received_at,
            }],
            vec![notiz],
        ))
    }

    fn send_stornierungsantwort(
        state: &SperrungNbState,
        code: String,
        message_ref: MessageRef,
    ) -> Result<WorkflowOutput<SperrungNbEvent>, WorkflowError> {
        let Some((order, stornierung)) = state
            .sperrung_data()
            .and_then(|o| Some((o, o.stornierung.as_ref().filter(|s| s.offen)?)))
        else {
            return Err(WorkflowError::invalid_state(
                "an unanswered Stornierung",
                state.label(),
            ));
        };
        let stand = match state {
            SperrungNbState::Abgelehnt(_) => Auftragsstand::Abgelehnt,
            SperrungNbState::Ausgefuehrt(_) => Auftragsstand::Ausgefuehrt,
            _ => Auftragsstand::Offen,
        };
        let (regel, codeliste) = stornierungsantwort_pruefen::<S>(
            order.pruefidentifikator.as_u32(),
            stand,
            order
                .fester_sperrtermin()
                .map(|termin| vor_dem_sperrtag(stornierung.received_at, termin)),
            &code,
        )?;
        let answer_pid = if regel.zustimmung {
            STORNIERUNGSANTWORT_PIDS.0
        } else {
            STORNIERUNGSANTWORT_PIDS.1
        };
        let mut outbox = vec![PendingOutbox::typed(
            order.sender.as_str(),
            &OrdrspPayload {
                korrelation_ref: Some(stornierung.document_number.clone()),
                ..Self::ordrsp(order, answer_pid, &code, codeliste, &message_ref)
            },
        )];
        // A withdrawn order ends the process, unless its outcome already did;
        // any other answer closes the Stornierung alone.
        let withdrawn = regel.zustimmung
            && matches!(
                state,
                SperrungNbState::ValidationPassed(_) | SperrungNbState::Bestaetigt(_)
            );
        let order_pid = order.pruefidentifikator.as_u32();
        outbox.push(if withdrawn {
            order.notiz::<S>(
                "ProcessCompleted",
                order_pid,
                serde_json::json!({ "outcome": "cancelled" }),
            )
        } else {
            order.notiz::<S>(
                "ProcessAnswered",
                STORNIERUNG_PID,
                serde_json::json!({ "order_pid": order_pid }),
            )
        });
        Ok(WorkflowOutput::with_outbox(
            vec![SperrungNbEvent::StornierungBeantwortet {
                pruefidentifikator: pid(answer_pid),
                antwort_code: code,
                codeliste: codeliste.to_owned(),
                message_ref,
            }],
            outbox,
        ))
    }
}

impl<S: SperrSparteNb> Workflow for SperrungNbWorkflow<S> {
    type State = SperrungNbState;
    type Event = SperrungNbEvent;
    type Command = SperrungNbCommand;

    const DEADLINE_LABELS: &'static [&'static str] =
        &[S::ANTWORT_WINDOW_LABEL, S::STORNIERUNG_WINDOW_LABEL];
    /// The NB owes both answers; a lapse announces itself.
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(
        deadline: &crate::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        // A deadline is never cancelled, so the one of an answered Stornierung
        // fires while the next one waits: it announces a breach that has not
        // happened and leaves the real one unannounced.
        let ueberholt = deadline.label() == S::STORNIERUNG_WINDOW_LABEL
            && state
                .sperrung_data()
                .and_then(|o| o.stornierung.as_ref())
                .is_some_and(|s| deadline.due_at() < s.faellig_at());
        (!ueberholt && lapses::<S>(deadline.label(), state)).then(|| {
            SperrungNbCommand::TimeoutExpired {
                deadline_id: deadline.deadline_id(),
                label: deadline.label().into(),
            }
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        if let SperrungNbEvent::DeadlineExpired { label, .. } = event {
            return if lapses::<S>(label, &state) {
                SperrungNbState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                }
            } else {
                state
            };
        }
        // A lapse stands until its answer is given: the state moves underneath
        // it, and the lapses whose answer is still owed go back on top.
        let (state, labels) = state.ohne_lapses();
        labels.into_iter().fold(state.nach(event), |state, label| {
            if window_open::<S>(&label, &state) {
                SperrungNbState::FristAbgelaufen {
                    label,
                    offen: Box::new(state),
                }
            } else {
                state
            }
        })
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
            SperrungNbCommand::ReceiveSperrung {
                document_number,
                content_digest,
                pid,
                sender,
                receiver,
                location_id,
                document_date,
                message_ref,
                vorgaben,
                validation_passed,
                validation_errors,
            } => Self::receive_sperrung(
                state,
                SperrungNbEvent::AnweisungErhalten {
                    document_number,
                    content_digest,
                    receiver,
                    location_id,
                    sender,
                    document_date,
                    message_ref,
                    pruefidentifikator: pid,
                    vorgaben,
                },
                (!validation_passed).then_some(validation_errors),
            ),
            SperrungNbCommand::SendAntwort {
                code,
                freitext,
                kosten,
                message_ref,
            } => Self::send_antwort(state, code, freitext, kosten, message_ref),
            SperrungNbCommand::ReceiveMsbAntwort {
                pid,
                is_confirmed,
                message_ref,
            } => {
                if !MSB_ANTWORT_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected the MSB's answer (19118 or 19119), got {pid}"
                    )));
                }
                Ok(vec![SperrungNbEvent::MsbAntwortErhalten {
                    pruefidentifikator: pid,
                    is_confirmed,
                    message_ref,
                }]
                .into())
            }
            SperrungNbCommand::ReportAusfuehrung {
                outcome,
                message_ref,
                msb,
            } => Self::report_ausfuehrung(state, &outcome, message_ref, msb),
            SperrungNbCommand::ReceiveStornierung {
                pid,
                document_number,
                sender,
                message_ref,
                received_at,
            } => Self::receive_stornierung(
                state,
                pid,
                document_number,
                sender,
                message_ref,
                received_at,
            ),
            SperrungNbCommand::SendStornierungsantwort { code, message_ref } => {
                Self::send_stornierungsantwort(state, code, message_ref)
            }
            SperrungNbCommand::TimeoutExpired { deadline_id, label } => {
                if !lapses::<S>(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![SperrungNbEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}
