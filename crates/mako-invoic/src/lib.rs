//! The INVOIC settle/dispute state machine, shared by every billing family.
//!
//! Every billing process in German market communication is the same
//! conversation. An invoice is issued; the recipient validates it against the
//! AHB and either settles or disputes it; where this deployment is the
//! *issuer*, a REMADV comes back confirming or refusing payment, and a COMDIS
//! may refuse that REMADV in turn.
//!
//! Nothing in it is commodity-specific: the process is keyed on the invoice
//! reference, and the Sparte only decides which price sheet `invoic-checker`
//! fetches — `invoicd`'s decision, not the workflow's. GPKE, WiM, GaBi Gas and
//! GeLi Gas therefore register an [`InvoicFamily`] here rather than
//! implementing the process.
//!
//! # What a family chooses
//!
//! [`InvoicFamily`] is the whole of the variation — the PID sets, the two role
//! capabilities, the deadline label and the workflow name. Everything else is
//! shared.
//!
//! ```text
//! ── Recipient (payer) ────────────────────────────────────────────────
//! New ──ReceiveInvoic──► InvoicReceived ──[valid]──► ValidationPassed
//!                                        ╰─[invalid]──► Rejected
//! ValidationPassed ──SettleInvoice──► Settled
//!                  ╰─DisputeInvoice──► Disputed
//!
//! ── Issuer ───────────────────────────────────────────────────────────
//! New ──SendInvoic──► InvoicSent ──ReceiveRemadv 33001──► PaymentConfirmed
//!                                ╰─ReceiveRemadv 33002/3/4──► PaymentDisputed
//!
//! ── Payer, after its REMADV was refused ──────────────────────────────
//! Disputed ──ReceiveComdis 29001──► ComdisRejected
//!
//! InvoicReceived / ValidationPassed ──TimeoutExpired──► FristAbgelaufen
//! ```
//!
//! A lapsed settlement window is a Frist breach for the operator, not an
//! outcome: no Festlegung gives the payer's silence one, so the invoice still
//! awaits its REMADV.
//!
//! # Regulatory basis
//!
//! - **INVOIC AHB 1.0** (FV2025-10-01 onwards; AHB 2.8e before) — the invoice
//!   message and its Prüfidentifikatoren.
//! - **REMADV AHB 1.0a Kap. 3** — the payment advice. Settlement is „ganz oder gar
//!   nicht": there are no Teilzahlungen, so 33002/33003/33004 are all
//!   Abweisungen and only 33001 confirms.
//! - **COMDIS AHB 1.0** — the invoicer's refusal of a payer's REMADV (29001).
//! - **APERAK AHB 1.1 Kap. 2.4.1** — the technical acknowledgement: for an INVOIC
//!   the next Werktag 12:00 (the 45 Minuten bind UTILMD and ORDERS). A different clock from the business answer this workflow runs.

#![forbid(unsafe_code)]

use rust_decimal::RoundingStrategy;
use std::collections::HashMap;
use std::marker::PhantomData;

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};
use rubo4e::current::Rechnung;

// ── Shared PID sets ───────────────────────────────────────────────────────────

/// The REMADV Prüfidentifikatoren a payer can answer an invoice with.
///
/// Received by the **invoicer** after sending an INVOIC. Per REMADV AHB 1.0a Kap. 3
/// settlement is „ganz oder gar nicht" — there are no Teilzahlungen, so only
/// 33001 confirms payment and the other three are all Abweisungen.
///
/// | PID   | Name                                                          |
/// |-------|---------------------------------------------------------------|
/// | 33001 | Bestätigung (Zahlungsavis — vollständige Zahlung bestätigt)   |
/// | 33002 | Abweisung (nicht positionsscharf)                             |
/// | 33003 | Strom Abweisung Kopf und Summe (positionsscharf)              |
/// | 33004 | Strom Abweisung Position (positionsscharf)                    |
pub const REMADV_PIDS: &[u32] = &[33001, 33002, 33003, 33004];

/// The single REMADV PID that confirms payment. Everything else disputes it.
pub const REMADV_CONFIRMATION_PID: u32 = 33001;

/// The REMADV a payer **sends** to confirm — the Zahlungsavis. It carries no
/// `AJT` at all (REMADV AHB 1.0a Kap. 3.1.1): agreement needs no Antwortcode.
pub const ZAHLUNGSAVIS_PID: u32 = REMADV_CONFIRMATION_PID;

/// The REMADV a payer sends to refuse an invoice whose tree answers with **one**
/// code — the plain „Abweisung" of REMADV AHB 1.0a Kap. 3.1.1.
///
/// Not the default for every refusal: Kap. 3.1.2's 33003 / 33004 pair is what
/// carries a *set* of codes, and DE 1082 admits a different list of trees on
/// each. [`RemadvAntwort::remadv_pid`] is what picks between them.
pub const ABWEISUNG_PID: u32 = 33002;

/// COMDIS Prüfidentifikator for an inbound Ablehnung of a REMADV (payer side).
///
/// Sent by the invoicer when it refuses the payer's REMADV — e.g. because the
/// stated payment amount is wrong. Source: COMDIS AHB 1.0.
pub const COMDIS_ABLEHNUNG_PID: Pruefidentifikator = Pruefidentifikator::const_new(29001);

/// `true` when `pid` is a REMADV that confirms payment rather than disputing it.
#[must_use]
pub fn remadv_confirms(pid: Pruefidentifikator) -> bool {
    pid.as_u32() == REMADV_CONFIRMATION_PID
}

// ── Family ────────────────────────────────────────────────────────────────────

/// What one billing family chooses. Everything else about the process is shared.
///
/// A family is a zero-sized marker type; [`InvoicWorkflow`] is generic over it.
pub trait InvoicFamily: Send + Sync + 'static {
    /// Canonical workflow name registered in the process engine.
    ///
    /// Used as the `workflow_name` parameter in `spawn_or_resume` /
    /// `dispatch_to_process` calls, and stored on every stream.
    const WORKFLOW_NAME: &'static str;

    /// Deadline label for the settlement response window.
    ///
    /// Register a `Deadline` with this label once the invoice validates; the
    /// recipient must settle or dispute before it fires.
    const DEADLINE_LABEL: &'static str;

    /// All deadline labels owned by this family.
    const DEADLINE_LABELS: &'static [&'static str] = &[Self::DEADLINE_LABEL];

    /// INVOIC Prüfidentifikatoren this family accepts, inbound and outbound.
    const INVOIC_PIDS: &'static [u32];

    /// Whether this deployment can play the **issuer** role for the family —
    /// recording an outbound INVOIC and correlating the payer's REMADV back to
    /// it.
    ///
    /// A family that only ever receives invoices refuses `SendInvoic` and
    /// `ReceiveRemadv` rather than opening a state it cannot reach honestly.
    const SENDS_INVOIC: bool;

    /// Original invoice PIDs with a 29001 reply in the PID overview 4.0, pp. 30, 36, 46–47, 61, 65, 67–68 and 75.
    const CORRECTNESS_INVOICE_PIDS: &'static [u32];

    /// Human-readable PID list, for the rejection message when an unexpected
    /// PID arrives. Defaults to the debug rendering of [`Self::INVOIC_PIDS`].
    #[must_use]
    fn pid_hint() -> String {
        Self::INVOIC_PIDS
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("/")
    }
}

// ── Data carried through the process ──────────────────────────────────────────

/// Issuer response to a refused WiM MSB-Rechnung.
pub const COMDIS_WINDOW_LABEL: &str = "wim-mitteilung-rechnung-korrekt";

/// The payer's second REMADV following the MSB's COMDIS (WiM Teil 1 Kap. 6.2 Nr. 4, pp. 89–90;
/// WiM Teil 2 Kap. 4.5.2 Nr. 4, p. 79).
pub const SECOND_REMADV_LABEL: &str = "wim-second-remadv";

/// Invoice reference and market participants carried in the COMDIS.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub struct InvoiceParties {
    /// Original invoicer.
    pub sender: MarktpartnerCode,
    /// Original payer.
    pub recipient: MarktpartnerCode,
    /// BGM of the originally refused INVOIC.
    pub invoice_ref: MessageRef,
}

/// The billed party named by the MSB settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum WimPayer {
    /// Netzbetreiber, WiM Teil 1 Kap. 6.2.
    Nb,
    /// Energieserviceanbieter, WiM Teil 2 Kap. 4.5.2.
    Esa,
    /// Lieferant, WiM Teil 1 Kap. 3.6.3.8.2.
    Lf,
}

/// Terms printed on the issued MSB-Rechnung (31009).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WimInvoiceTerms {
    /// Original DTM+137 value, repeated by the cancellation in DTM+171.
    pub issued_dtm: String,
    /// Role under which the payer is billed.
    pub payer_role: WimPayer,
    /// Zahlungsziel from SG8 DTM+265.
    pub due_date: time::Date,
    /// An invoice for a change of technology follows the AWH rather than WiM Kap. 6.
    pub technology_change: bool,
    /// Original EUR amount from MOA+9.
    pub amount_due: rust_decimal::Decimal,
}

/// A complete 31004 and the original invoice facts its wire actually names.
#[derive(Clone)]
pub struct InvoiceCancellation {
    original: MessageRef,
    reference: MessageRef,
    original_date: String,
    amount: rust_decimal::Decimal,
    message: mako_engine::payload::InvoicPayload,
}

impl InvoiceCancellation {
    /// Validate one outbound Stornorechnung and read its correlation facts from the same message.
    ///
    /// # Errors
    /// An incomplete, ambiguous or nonconforming cancellation cannot close an invoice.
    #[must_use = "only a valid cancellation can be sent"]
    pub fn from_wire(wire: String, profile: &edi_energy::Profile) -> Result<Self, WorkflowError> {
        let invalid =
            || WorkflowError::rejected("the cancellation must be one validated INVOIC 31004");
        let segments = edifact::from_bytes(wire.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid())?;
        if profile.message_type() != edi_energy::MessageType::Invoic
            || segments.first().is_none_or(|s| {
                s.tag != "UNH"
                    || s.component_str(1, 0) != Some("INVOIC")
                    || s.component_str(1, 4) != Some(profile.release().as_str())
            })
            || segments.last().is_none_or(|s| s.tag != "UNT")
            || segments
                .iter()
                .filter(|s| matches!(s.tag.as_ref(), "UNH" | "UNT" | "UNB" | "UNZ"))
                .count()
                != 2
            || profile
                .validate(&segments, edi_energy::Pruefidentifikator::new(31004).ok())
                .iter()
                .any(edi_energy::profile::validate::bars_sending)
        {
            return Err(invalid());
        }
        let field = |tag: &str, qualifier: &str, element: usize, component: usize| {
            let mut matching = segments
                .iter()
                .filter(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier));
            let value = matching
                .next()?
                .component_str(element, component)?
                .to_owned();
            (matching.next().is_none() && !value.is_empty()).then_some(value)
        };
        if field("RFF", "Z13", 0, 1).as_deref() != Some("31004") {
            return Err(invalid());
        }
        let reference = field("BGM", "457", 1, 0).ok_or_else(invalid)?;
        let original = field("RFF", "OI", 0, 1).ok_or_else(invalid)?;
        let original_date = field("DTM", "171", 0, 1).ok_or_else(invalid)?;
        let amount = field("MOA", "9", 0, 1)
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let sender = field("NAD", "MS", 1, 0).ok_or_else(invalid)?;
        let receiver = field("NAD", "MR", 1, 0).ok_or_else(invalid)?;
        if reference == original {
            return Err(invalid());
        }
        drop(segments);
        Ok(Self {
            original: MessageRef::new(original),
            reference: MessageRef::new(reference),
            original_date,
            amount,
            message: mako_engine::payload::InvoicPayload {
                sender,
                receiver,
                nachricht: wire,
            },
        })
    }
}

impl WimInvoiceTerms {
    /// The payer role and its correctness-notice EBD for the issued charge.
    #[must_use]
    pub fn correctness_tree(&self) -> Option<(&'static str, &'static str)> {
        if self.technology_change {
            return None;
        }
        match self.payer_role {
            WimPayer::Nb => Some(("NB", mako_pruefung::codes::EBD_MSB_NICHT_ZAHLUNGSAVIS_NB)),
            WimPayer::Esa => Some(("ESA", mako_pruefung::codes::EBD_ESA_NICHT_ZAHLUNGSAVIS)),
            WimPayer::Lf => None,
        }
    }

    fn correctness_due(&self) -> Result<Option<time::Date>, WorkflowError> {
        use mako_fristen::vorlauf::{VorlaufShape, esa_comdis_spaetester_uet, vorlauf};
        if self.technology_change {
            return Ok(None);
        }
        let cal = mako_fristen::HolidayCalendar::BdewMaKo;
        let due = match self.payer_role {
            WimPayer::Lf => return Ok(None),
            WimPayer::Esa => esa_comdis_spaetester_uet(self.due_date, cal),
            WimPayer::Nb => {
                vorlauf("wim.mitteilung-rechnung-korrekt").and_then(|row| match row.shape {
                    VorlaufShape::LatestWerktageBefore(wt) => {
                        mako_fristen::checked_sub_werktage(self.due_date, wt, cal)
                    }
                    _ => None,
                })
            }
        };
        due.map(Some)
            .ok_or_else(|| WorkflowError::rejected("the COMDIS cutoff is outside the calendar"))
    }
}

/// The invoice facts a billing stream carries from receipt to settlement.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InvoicData {
    /// Original Berlin Zahlungsziel for the NB or ESA payer's second REMADV.
    pub second_answer_due: Option<time::Date>,
    /// The payer has already answered the MSB's COMDIS.
    #[serde(default)]
    pub second_answered: bool,
    /// Terms of an issued 31009, used when the payer refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_wim: Option<WimInvoiceTerms>,
    /// BDEW Prüfidentifikator of the invoice.
    pub pruefidentifikator: Pruefidentifikator,
    /// MP-ID of the invoice sender (the issuer).
    pub sender: MarktpartnerCode,
    /// MP-ID of the invoice recipient (the payer).
    pub recipient: MarktpartnerCode,
    /// EDIFACT document date from BGM/DTM (`YYYYMMDD`).
    pub document_date: String,
    /// Invoice document number from BGM DE1004 — the REMADV correlation key.
    pub invoice_ref: MessageRef,
    /// BO4E invoice object, translated from EDIFACT by the `makod` adapter.
    ///
    /// `invoicd` reads this from the event store to run `invoic-checker`
    /// without going back to the EDIFACT archive. Absent on the issuer side,
    /// where the document was rendered here rather than parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rechnung: Option<Box<Rechnung>>,
    /// `SG1 RFF+ACE` — the **order this invoice answers**.
    ///
    /// Muss on the WiM- and MSB-Rechnung (INVOIC AHB 1.0b segment 00020). What
    /// it names follows the Rechnungstyp: the ORDERS for `KON`/`TEC`, the
    /// QUOTES for `MSB`.
    ///
    /// A process fact rather than a BO4E field, because BO4E's `Rechnung`
    /// models the document and not the order behind it. `E_0264` Prüfschritt 40
    /// („Basiert die Rechnung auf einer Bestellung?") is what reads it — WiM
    /// Teil 2 UC 4.5.1: „Eine Rechnung referenziert auf die zugrundeliegende
    /// Bestellung."
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bestellung_ref: Option<String>,
    /// `IMD+7081` — the Rechnungstyp, and on PID 31009 the **Use-Case**.
    ///
    /// `KON` „Abrechnung von Konfigurationen (Universalbestellprozess)" is the
    /// ESA billing of WiM Teil 2 Kap. 4.5 stated on the wire; `MSB` is the
    /// Messstellenbetrieb billed toward NB or LF, `TEC` the Änderung der
    /// Technik. One PID, three Use-Cases, three Entscheidungsbäume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rechnungstyp: Option<String>,
}

/// One `AJT` of a Nicht-Zahlungsavis — a published Antwortcode, the Ebene it
/// came from and, on the Positionsebene, the Positionsnummer it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemadvBefund {
    /// `AJT` DE 4465 — the Code des Prüfschritts.
    pub code: String,
    /// `"kopf"`, `"position"` or `"summe"`. The Kopf- and Summenebene ride
    /// REMADV 33003, the Positionsebene 33004.
    pub ebene: String,
    /// `SG26 LIN` Positionsnummer, on a position-level code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positionsnummer: Option<u16>,
    /// The written Erläuterung, where the code's own Hinweis requires one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The market answer a Nicht-Zahlungsavis carries.
///
/// Not a bare code: `AJT` DE 1082 names the **Entscheidungsbaum**, and the same
/// letter means different things across trees — `A70` is the Netznutzungs-
/// Summenprüfung of `E_0406` and is undefined in the ESA tree `E_0264`, whose
/// own total check is `A24`. The tree therefore travels with the codes, and
/// `mako_pruefung::codes::rechnungspruefung` is what picks it from the PID
/// and the recipient's Marktrolle.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemadvAntwort {
    /// `AJT` DE 1082 — the EBD that publishes the codes (`E_0264`, `E_0406`).
    pub ebd: String,
    /// The refusals. Empty is not a refusal and must not reach this type.
    pub befunde: Vec<RemadvBefund>,
    /// The REMADV Prüfidentifikator this answer must ride — **33002** for a
    /// tree that answers with one code, **33003** („Abweisung Kopf und Summe")
    /// or **33004** („Abweisung Position") for one that answers with a set.
    pub remadv_pid: u32,
}

impl RemadvAntwort {
    /// The head code — what a single-`AJT` rendering states.
    #[must_use]
    pub fn erster_code(&self) -> Option<&str> {
        self.befunde.first().map(|b| b.code.as_str())
    }
}

// ── State ─────────────────────────────────────────────────────────────────────

/// Current state of one billing process stream.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum InvoicState {
    /// No events yet.
    #[default]
    New,
    /// INVOIC received; AHB validation pending.
    InvoicReceived(InvoicData),
    /// INVOIC passed AHB validation; awaiting settlement or dispute.
    ValidationPassed(InvoicData),
    /// Invoice settled.
    Settled(InvoicData),
    /// Invoice disputed.
    Disputed {
        /// Invoice facts captured at the time of the dispute.
        data: InvoicData,
        /// Human-readable dispute reason.
        reason: String,
    },
    /// Process rejected — AHB validation failure.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// Outbound INVOIC recorded (issuer role); awaiting the payer's REMADV.
    InvoicSent(InvoicData),
    /// REMADV 33001 received — payment confirmed.
    PaymentConfirmed(InvoicData),
    /// REMADV 33002/33003/33004 received — payment refused.
    PaymentDisputed {
        /// Invoice facts.
        data: InvoicData,
        /// The REMADV PID that refused it.
        remadv_pid: Pruefidentifikator,
        /// Payer's document ID, used to distinguish retransmission from a second answer.
        remadv_ref: MessageRef,
        /// Last Berlin business date for an issuer correctness notice.
        comdis_due: Option<time::Date>,
    },
    /// The issuer accepted the refusal and issued the Stornorechnung.
    Cancelled(InvoicData),
    /// The issuer sent its COMDIS and awaits the payer's second answer.
    CorrectnessNoticeSent {
        /// Original invoice.
        data: InvoicData,
        /// BGM document ID of the refusal this notice addresses.
        refusal_ref: MessageRef,
    },
    /// COMDIS 29001 received — the invoicer refused our REMADV (payer role).
    ComdisRejected(InvoicData),
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// No Festlegung gives the payer's silence past the settlement window an outcome. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<InvoicState>,
    },
}

impl InvoicState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Cancelled(_) => "Cancelled",
            Self::InvoicReceived(_) => "InvoicReceived",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::Settled(_) => "Settled",
            Self::Disputed { .. } => "Disputed",
            Self::Rejected { .. } => "Rejected",
            Self::InvoicSent(_) => "InvoicSent",
            Self::PaymentConfirmed(_) => "PaymentConfirmed",
            Self::PaymentDisputed { .. } => "PaymentDisputed",
            Self::ComdisRejected(_) => "ComdisRejected",
            Self::CorrectnessNoticeSent { .. } => "CorrectnessNoticeSent",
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

    /// The invoice facts, once an invoice has been received or sent.
    #[must_use]
    pub fn data(&self) -> Option<&InvoicData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::InvoicReceived(d)
            | Self::ValidationPassed(d)
            | Self::Settled(d)
            | Self::Cancelled(d)
            | Self::InvoicSent(d)
            | Self::PaymentConfirmed(d)
            | Self::CorrectnessNoticeSent { data: d, .. }
            | Self::ComdisRejected(d) => Some(d),
            Self::Disputed { data, .. } | Self::PaymentDisputed { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }

    /// `true` when the process has reached an outcome and a late deadline must
    /// no longer overwrite it.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Settled(_)
                | Self::Disputed { .. }
                | Self::Rejected { .. }
                | Self::PaymentConfirmed(_)
                | Self::PaymentDisputed {
                    comdis_due: None,
                    ..
                }
                | Self::Cancelled(_)
                | Self::ComdisRejected(InvoicData {
                    second_answer_due: None,
                    ..
                })
        )
    }
}

// ── Events ────────────────────────────────────────────────────────────────────

/// Events emitted by the billing workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum InvoicEvent {
    /// An inbound INVOIC was received and its domain fields extracted.
    InvoicReceived {
        /// The date the eligible payer's second REMADV is due.
        second_answer_due: Option<time::Date>,
        /// Invoice document number from BGM DE1004.
        invoice_ref: MessageRef,
        /// MP-ID of the issuer.
        sender: MarktpartnerCode,
        /// MP-ID of the payer.
        recipient: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// BO4E invoice object for downstream plausibility checking.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rechnung: Option<Box<Rechnung>>,
        /// `SG1 RFF+ACE` — the order this invoice answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bestellung_ref: Option<String>,
        /// `IMD+7081` — the Rechnungstyp, and on 31009 the Use-Case.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rechnungstyp: Option<String>,
    },
    /// AHB validation succeeded; the settlement window opens.
    ValidationPassed {
        /// Invoice reference, so a consumer need not re-read the receive event.
        invoice_ref: MessageRef,
    },
    /// The invoice was accepted and settled — the REMADV Zahlungsavis went
    /// out.
    InvoiceSettled {
        /// The Prüfidentifikator the queued REMADV carries (33001).
        pid: u32,
        /// Belegnummer of the queued REMADV.
        message_ref: MessageRef,
    },
    /// The invoice was disputed — the REMADV Nicht-Zahlungsavis went out.
    InvoiceDisputed {
        /// The Prüfidentifikator the queued REMADV carries (33002–33004).
        pid: u32,
        /// Belegnummer of the queued REMADV.
        message_ref: MessageRef,
        /// Human-readable dispute reason.
        reason: String,
    },
    /// The process was rejected — validation failure or a hard refusal.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// The settlement deadline fired before an answer was given.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label of the expired deadline.
        label: Box<str>,
    },
    /// An outbound INVOIC was recorded (issuer role).
    InvoicSent {
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// MP-ID of the issuer.
        sender: MarktpartnerCode,
        /// MP-ID of the payer.
        recipient: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Invoice reference — the REMADV correlation key.
        invoice_ref: MessageRef,
        /// Issued 31009 terms.
        issued_wim: Option<WimInvoiceTerms>,
    },
    /// The issuer enqueued the Stornorechnung for the refused invoice.
    InvoiceCancelled {
        /// The Stornorechnung’s own Rechnungsnummer.
        invoice_ref: MessageRef,
    },
    /// The issuer enqueued its COMDIS 29001.
    CorrectnessNoticeSent {
        /// COMDIS document reference.
        message_ref: MessageRef,
    },
    /// A REMADV answered the outbound invoice.
    RemadvReceived {
        /// The REMADV Prüfidentifikator.
        pid: Pruefidentifikator,
        /// EDIFACT message reference of the REMADV.
        remadv_ref: MessageRef,
        /// MP-ID of the payer that sent it.
        sender: MarktpartnerCode,
        /// `true` only for PID 33001 — see [`REMADV_PIDS`].
        is_confirmed: bool,
        /// Date of the issuer response, only on the first eligible refusal.
        comdis_due: Option<time::Date>,
        /// Every `AJT` of the REMADV in message order, as received — DE 4465
        /// the Code des Prüfschritts, DE 1082 the EBD or Codeliste that
        /// publishes it (REMADV MIG 2.9e, SG7 `AJT` S. 20, the
        /// Positionsebene S. 28). Neither is checked against a catalogue:
        /// what arrived is what the process records.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        antworten: Vec<Antwortcode>,
    },
    /// A COMDIS 29001 refused our REMADV (payer role).
    ComdisAbLehnungReceived {
        /// BGM document number of the COMDIS.
        comdis_ref: MessageRef,
        /// The `SG3 AJT` of the COMDIS as received — DE 4465 the Code des
        /// Prüfschritts, DE 1082 the EBD or Codeliste (COMDIS MIG 1.0g,
        /// S. 16–17).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antwort: Option<Antwortcode>,
    },
}

impl EventPayload for InvoicEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::InvoicReceived { .. } => "InvoicReceived",
            Self::ValidationPassed { .. } => "InvoicValidationPassed",
            Self::InvoiceSettled { .. } => "InvoiceSettled",
            Self::InvoiceDisputed { .. } => "InvoiceDisputed",
            Self::Rejected { .. } => "InvoicRejected",
            Self::DeadlineExpired { .. } => "InvoicDeadlineExpired",
            Self::InvoicSent { .. } => "InvoicSent",
            Self::RemadvReceived { .. } => "RemadvReceived",
            Self::InvoiceCancelled { .. } => "InvoiceCancelled",
            Self::CorrectnessNoticeSent { .. } => "CorrectnessNoticeSent",
            Self::ComdisAbLehnungReceived { .. } => "ComdisAblehnungReceived",
        }
    }

    /// `InvoiceSettled` and `InvoiceDisputed` are the outbound REMADV the
    /// handler queues beside them.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::InvoicReceived {
                invoice_ref,
                pruefidentifikator,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(invoice_ref.as_str().to_owned()),
            }),
            Self::InvoicSent {
                pruefidentifikator,
                invoice_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(invoice_ref.as_str().to_owned()),
            }),
            Self::RemadvReceived {
                pid, remadv_ref, ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(remadv_ref.as_str().to_owned()),
            }),
            Self::InvoiceCancelled { invoice_ref } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(31004),
                message_ref: Some(invoice_ref.to_string()),
            }),
            Self::CorrectnessNoticeSent { message_ref } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(COMDIS_ABLEHNUNG_PID.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ComdisAbLehnungReceived { comdis_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: None,
                message_ref: Some(comdis_ref.as_str().to_owned()),
            }),
            Self::InvoiceSettled { pid, message_ref }
            | Self::InvoiceDisputed {
                pid, message_ref, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(*pid),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ValidationPassed { .. }
            | Self::Rejected { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }

    /// The first `AJT` an inbound REMADV or COMDIS states. An outbound
    /// Nicht-Zahlungsavis keeps its codes in the queued message, not here.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::RemadvReceived { antworten, .. } => antworten.first().cloned(),
            Self::ComdisAbLehnungReceived { antwort, .. } => antwort.clone(),
            _ => None,
        }
    }
}

// ── Commands ──────────────────────────────────────────────────────────────────

/// Commands accepted by the billing workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum InvoicCommand {
    /// An inbound INVOIC arrived from the transport layer.
    ///
    /// The adapter parses the EDIFACT and runs AHB validation *before*
    /// constructing this command: pass `validation_passed: false` with
    /// `validation_errors` populated and the workflow rejects the process.
    ReceiveInvoic {
        /// Original Zahlungsziel where the receiver owes a second REMADV after COMDIS.
        second_answer_due: Option<time::Date>,
        /// BDEW Prüfidentifikator — must be one of [`InvoicFamily::INVOIC_PIDS`].
        pid: Pruefidentifikator,
        /// MP-ID of the issuer.
        sender: MarktpartnerCode,
        /// MP-ID of the payer.
        recipient: MarktpartnerCode,
        /// Invoice document number from BGM DE1004.
        invoice_ref: MessageRef,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// `true` when AHB profile validation found no errors.
        validation_passed: bool,
        /// Validation issues, empty when `validation_passed`.
        validation_errors: Vec<String>,
        /// BO4E invoice object, when the adapter translated one.
        rechnung: Option<Box<Rechnung>>,
        /// `SG1 RFF+ACE` — the order this invoice answers (INVOIC AHB 1.0b
        /// segment 00020, Muss on the WiM- and MSB-Rechnung).
        bestellung_ref: Option<String>,
        /// `IMD+7081` — the Rechnungstyp; `KON` is the ESA Use-Case.
        rechnungstyp: Option<String>,
    },
    /// **Issuer role:** send an outbound INVOIC and record it, so the payer's
    /// REMADV correlates back to it.
    ///
    /// The workflow builds nothing. The transport boundary builds the INVOIC
    /// from the `Rechnung` and validates it against the Prüfschablone of `pid`
    /// before constructing this command; `handle` enqueues `nachricht` as the
    /// `INVOIC` outbox entry in the same write that records `InvoicSent`.
    SendInvoic {
        /// BDEW Prüfidentifikator of the outbound invoice.
        pid: Pruefidentifikator,
        /// MP-ID of the issuer.
        sender: MarktpartnerCode,
        /// MP-ID of the payer.
        recipient: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Invoice reference — the REMADV correlation key.
        invoice_ref: MessageRef,
        /// Required original billing terms for 31009.
        issued_wim: Option<WimInvoiceTerms>,
        /// The message, `UNH` … `UNT` as EDIFACT text, built and validated
        /// before the command. The renderer only wraps it in the interchange.
        nachricht: String,
    },
    /// **Issuer role:** an inbound REMADV answered the outbound invoice.
    ReceiveRemadv {
        /// The REMADV Prüfidentifikator — 33001 confirms, the rest dispute.
        pid: Pruefidentifikator,
        /// EDIFACT message reference of the REMADV.
        remadv_ref: MessageRef,
        /// MP-ID of the payer that sent it.
        sender: MarktpartnerCode,
        /// Invoicer named in NAD+MR.
        recipient: MarktpartnerCode,
        /// Invoice named in SG5 DOC DE1004.
        invoice_ref: MessageRef,
        /// Every `AJT` of the REMADV in message order, read at the transport
        /// boundary and left as it arrived.
        #[cfg_attr(feature = "testing", serde(default))]
        antworten: Vec<Antwortcode>,
    },
    /// Accept the payer’s refusal by sending the validated 31004 for this invoice.
    // Verified wire evidence must be constructed through its validator, even in fixtures.
    #[cfg_attr(feature = "testing", serde(skip))]
    CancelRefusedInvoice(InvoiceCancellation),
    /// Transmit the validated issuer notice before its deadline.
    #[cfg_attr(feature = "testing", serde(skip))]
    SendCorrectnessNotice {
        /// Notice built and validated by the issuing transport boundary.
        notice: edi_energy::builders::ValidatedInvoiceCorrectness,
        /// Dispatch instant captured by that boundary.
        sent_at: time::OffsetDateTime,
    },
    /// **Payer role:** an inbound COMDIS 29001 refused our REMADV.
    ReceiveComdis {
        /// Issuer, payer and original invoice number from NAD and DOC.
        original: InvoiceParties,
        /// BGM document number of the COMDIS.
        comdis_ref: MessageRef,
        /// The `SG3 AJT` of the COMDIS, left as it arrived.
        #[cfg_attr(feature = "testing", serde(default))]
        antwort: Option<Antwortcode>,
    },
    /// Settle the invoice — REMADV **33001** Zahlungsavis to the issuer.
    SettleInvoice {
        /// Document number of the outbound REMADV.
        message_ref: MessageRef,
    },
    /// Dispute the invoice — a Nicht-Zahlungsavis to the issuer.
    ///
    /// Settlement is „ganz oder gar nicht" (REMADV AHB 1.0a Kap. 3): there is no
    /// Teilzahlung, so this refuses the whole invoice.
    DisputeInvoice {
        /// Belegnummer of the outbound REMADV.
        message_ref: MessageRef,
        /// Human-readable dispute reason — `SG7 FTX+ABO`.
        reason: String,
        /// The published Antwortcode(s) the refusal states, and the tree that
        /// publishes them.
        ///
        /// `SG7 AJT` is **Muss** on every Nicht-Zahlungsavis (REMADV AHB 1.0a
        /// Kap. 3.1.1 / Kap. 3.1.2), so a refusal without one is a message the issuer
        /// cannot act on. `None` is accepted only from a caller that could not
        /// resolve a tree at all, and the renderer then refuses to put an
        /// incomplete answer on the wire.
        antwort: Option<RemadvAntwort>,
    },
    /// The settlement deadline fired before an answer was given.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label of the expired deadline.
        label: Box<str>,
    },
}

impl CommandPayload for InvoicCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// The INVOIC settle/dispute workflow for one [`InvoicFamily`].
pub struct InvoicWorkflow<F: InvoicFamily>(PhantomData<fn() -> F>);

/// An unanswered payer window or an eligible issuer refusal can lapse once.
fn window_open<F: InvoicFamily>(label: &str, state: &InvoicState) -> bool {
    (label == SECOND_REMADV_LABEL
        && matches!(state, InvoicState::ComdisRejected(data) if data.second_answer_due.is_some()))
        || (label == COMDIS_WINDOW_LABEL
            && matches!(
                state,
                InvoicState::PaymentDisputed {
                    comdis_due: Some(_),
                    ..
                }
            ))
        || label == F::DEADLINE_LABEL
            && matches!(
                state,
                InvoicState::InvoicReceived(_) | InvoicState::ValidationPassed(_)
            )
}

impl<F: InvoicFamily> Workflow for InvoicWorkflow<F> {
    type State = InvoicState;
    type Event = InvoicEvent;
    type Command = InvoicCommand;

    const DEADLINE_LABELS: &'static [&'static str] = F::DEADLINE_LABELS;
    const FRIST_LABELS: &'static [&'static str] = F::DEADLINE_LABELS;

    /// Deadline compensation for the settlement window.
    ///
    /// The window runs from receipt to answer, so it only compensates a stream
    /// that has an invoice in hand and has not yet answered.
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open::<F>(deadline.label(), state).then(|| InvoicCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            InvoicState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            InvoicEvent::InvoicReceived {
                invoice_ref,
                sender,
                recipient,
                document_date,
                pruefidentifikator,
                rechnung,
                bestellung_ref,
                rechnungstyp,
                second_answer_due,
            } => InvoicState::InvoicReceived(InvoicData {
                issued_wim: None,
                second_answer_due: *second_answer_due,
                second_answered: false,
                pruefidentifikator: *pruefidentifikator,
                sender: sender.clone(),
                recipient: recipient.clone(),
                document_date: document_date.clone(),
                invoice_ref: invoice_ref.clone(),
                rechnung: rechnung.clone(),
                bestellung_ref: bestellung_ref.clone(),
                rechnungstyp: rechnungstyp.clone(),
            }),

            InvoicEvent::ValidationPassed { .. } => match state {
                InvoicState::InvoicReceived(data) => InvoicState::ValidationPassed(data),
                other => other,
            },

            InvoicEvent::InvoiceSettled { .. } => match state {
                // The **second round**. WiM Teil 2 Kap. 4.5.2 Nr. 4 has the
                // payer answer again after the issuer's COMDIS, and this time
                // conceding: the invoice stands and is paid.
                InvoicState::ComdisRejected(mut data) => {
                    data.second_answered = true;
                    InvoicState::Settled(data)
                }
                InvoicState::ValidationPassed(data) => InvoicState::Settled(data),
                other => other,
            },

            InvoicEvent::InvoiceDisputed { reason, .. } => match state {
                // The second round, refusing again — `E_0266` `A25`, „der MSB
                // konnte nicht alle Einwände entkräften". A third round is not
                // published: „kommt es zu einer erneuten Ablehnung durch den
                // MSB, ist eine bilaterale Klärung notwendig".
                InvoicState::ComdisRejected(mut data) => {
                    data.second_answered = true;
                    InvoicState::Disputed {
                        data,
                        reason: reason.clone(),
                    }
                }
                InvoicState::ValidationPassed(data) => InvoicState::Disputed {
                    data,
                    reason: reason.clone(),
                },
                other => other,
            },

            InvoicEvent::Rejected { reason } => InvoicState::Rejected {
                reason: reason.clone(),
            },

            // A deadline that fires after the process already answered changes
            // nothing — the answer was given in time.
            InvoicEvent::DeadlineExpired { label, .. } => match state {
                _ if window_open::<F>(label, &state) => InvoicState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                },
                other => other,
            },

            InvoicEvent::InvoicSent {
                pruefidentifikator,
                sender,
                recipient,
                document_date,
                invoice_ref,
                issued_wim,
            } => InvoicState::InvoicSent(InvoicData {
                issued_wim: issued_wim.clone(),
                second_answer_due: None,
                second_answered: false,
                pruefidentifikator: *pruefidentifikator,
                sender: sender.clone(),
                recipient: recipient.clone(),
                document_date: document_date.clone(),
                invoice_ref: invoice_ref.clone(),
                rechnung: None,
                // The issuer rendered the document here; the reference it put
                // on the wire is the sender's own and is not read back.
                bestellung_ref: None,
                rechnungstyp: None,
            }),

            InvoicEvent::RemadvReceived {
                pid,
                is_confirmed,
                comdis_due,
                remadv_ref,
                ..
            } => match state {
                InvoicState::InvoicSent(data) | InvoicState::CorrectnessNoticeSent { data, .. } => {
                    if *is_confirmed {
                        InvoicState::PaymentConfirmed(data)
                    } else {
                        InvoicState::PaymentDisputed {
                            remadv_pid: *pid,
                            remadv_ref: remadv_ref.clone(),
                            comdis_due: *comdis_due,
                            data,
                        }
                    }
                }
                other => other,
            },

            InvoicEvent::InvoiceCancelled { .. } => match state {
                InvoicState::PaymentDisputed { data, .. } => InvoicState::Cancelled(data),
                other => other,
            },
            InvoicEvent::CorrectnessNoticeSent { .. } => match state {
                InvoicState::PaymentDisputed {
                    data, remadv_ref, ..
                } => InvoicState::CorrectnessNoticeSent {
                    data,
                    refusal_ref: remadv_ref,
                },
                other => other,
            },
            // Accepted in exactly the states `handle` admits — see the guard
            // there for why those and no others.
            InvoicEvent::ComdisAbLehnungReceived { .. } => match state {
                InvoicState::ValidationPassed(data)
                | InvoicState::Settled(data)
                | InvoicState::Disputed { data, .. } => InvoicState::ComdisRejected(data),
                other => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A late payer answer remains actionable; an issuer notice has a binding cutoff.
        let lapsed = state;
        let state = state.offen();
        match command {
            InvoicCommand::ReceiveInvoic {
                pid,
                sender,
                recipient,
                invoice_ref,
                document_date,
                validation_passed,
                validation_errors,
                rechnung,
                bestellung_ref,
                rechnungstyp,
                second_answer_due,
            } => {
                if !matches!(state, InvoicState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !F::INVOIC_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an INVOIC PID for {} ({}), got {pid}",
                        F::WORKFLOW_NAME,
                        F::pid_hint(),
                    )));
                }
                let mut events = vec![InvoicEvent::InvoicReceived {
                    second_answer_due,
                    invoice_ref: invoice_ref.clone(),
                    sender: sender.clone(),
                    recipient: recipient.clone(),
                    document_date,
                    pruefidentifikator: pid,
                    rechnung: rechnung.clone(),
                    bestellung_ref: bestellung_ref.clone(),
                    rechnungstyp: rechnungstyp.clone(),
                }];
                let mut outbox: Vec<PendingOutbox> = Vec::new();
                if validation_passed {
                    events.push(InvoicEvent::ValidationPassed {
                        invoice_ref: invoice_ref.clone(),
                    });
                    // Tell `invoicd` a validated invoice is ready for
                    // plausibility checking. The BO4E `Rechnung` rides along so
                    // it can run `InvoicCheckEngine::check` straight off the
                    // webhook payload without re-reading the EDIFACT archive.
                    outbox.push(
                        PendingOutbox::new(
                            "ProcessInitiated",
                            recipient.as_str(),
                            serde_json::json!({
                                "pid":          pid.as_u32(),
                                "invoice_ref":  invoice_ref.as_str(),
                                "sender_mp_id": sender.as_str(),
                                // NAD+MR — `invoicd` checks under the receiver
                                // the INVOIC names, never a configured default.
                                "receiver_gln": recipient.as_str(),
                                "workflow":     F::WORKFLOW_NAME,
                                "rechnung":     serde_json::to_value(rechnung.as_deref())
                                    .unwrap_or(serde_json::Value::Null),
                                // The two EDIFACT facts BO4E has no field for.
                                // `E_0264` Prüfschritt 40 needs the first, and
                                // the second states the Use-Case on the wire —
                                // one PID, three of them.
                                "bestellung_ref": bestellung_ref,
                                "rechnungstyp":   rechnungstyp,
                            }),
                        )
                        // Caused by ValidationPassed (index 1).
                        .caused_by(1),
                    );
                } else {
                    events.push(InvoicEvent::Rejected {
                        reason: validation_errors.join("; "),
                    });
                }
                Ok(WorkflowOutput::with_outbox(events, outbox))
            }

            InvoicCommand::SettleInvoice { message_ref } => {
                if !answerable(state) {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed|ComdisRejected",
                        state.label(),
                    ));
                }
                let outbox = vec![
                    remadv_outbox(state, ZAHLUNGSAVIS_PID, &message_ref, None, None),
                    completion_outbox::<F>(state, "settled", None),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![InvoicEvent::InvoiceSettled {
                        pid: ZAHLUNGSAVIS_PID,
                        message_ref,
                    }],
                    outbox,
                ))
            }

            InvoicCommand::DisputeInvoice {
                message_ref,
                reason,
                antwort,
            } => {
                if !answerable(state) {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed|ComdisRejected",
                        state.label(),
                    ));
                }
                // REMADV AHB 1.0a Kap. 3.1.1/Kap. 3.1.2 make `SG7 AJT` Muss on every
                // Nicht-Zahlungsavis, and the Prüfidentifikator follows the
                // shape of the answer: 33002 for a tree that states one code,
                // 33003/33004 for one that states a set. Defaulting to 33002
                // here would put an `E_0264` code on a Prüfidentifikator whose
                // DE 1082 does not admit that tree.
                let pid = antwort.as_ref().map_or(ABWEISUNG_PID, |a| a.remadv_pid);
                let outbox = vec![
                    remadv_outbox(state, pid, &message_ref, Some(&reason), antwort.as_ref()),
                    with_antwort(
                        completion_outbox::<F>(state, "disputed", Some(&reason)),
                        antwort.as_ref(),
                    ),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![InvoicEvent::InvoiceDisputed {
                        pid,
                        message_ref,
                        reason,
                    }],
                    outbox,
                ))
            }

            InvoicCommand::TimeoutExpired { deadline_id, label } => {
                // A deadline that fires after the answer was already given is a
                // no-op, not a rejection.
                if !window_open::<F>(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![InvoicEvent::DeadlineExpired { deadline_id, label }].into())
            }

            InvoicCommand::SendInvoic {
                pid,
                sender,
                recipient,
                document_date,
                invoice_ref,
                issued_wim,
                nachricht,
            } => {
                if !F::SENDS_INVOIC {
                    return Err(WorkflowError::rejected(format!(
                        "{} does not play the issuer role — it receives invoices only",
                        F::WORKFLOW_NAME,
                    )));
                }
                if !matches!(state, InvoicState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !F::INVOIC_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an INVOIC PID for {} ({}), got {pid}",
                        F::WORKFLOW_NAME,
                        F::pid_hint(),
                    )));
                }
                if (pid.as_u32() == 31009) != issued_wim.is_some() {
                    return Err(WorkflowError::rejected(
                        "only PID 31009 requires original WiM billing terms",
                    ));
                }
                // An INVOIC that is not a message cannot be sent, and recording
                // it as sent would leave a process waiting for a REMADV to an
                // invoice the payer never received.
                if !nachricht.starts_with("UNH+") || !nachricht.contains("UNT+") {
                    return Err(WorkflowError::rejected(
                        "SendInvoic carries no INVOIC message (UNH … UNT)".to_owned(),
                    ));
                }
                let outbox = vec![
                    // The message carries its PID and Rechnungsnummer itself;
                    // the entry wraps it for the interchange and names the two
                    // parties its `UNB` repeats.
                    PendingOutbox::typed(
                        recipient.as_str(),
                        &mako_engine::payload::InvoicPayload {
                            nachricht,
                            sender: sender.as_str().to_owned(),
                            receiver: recipient.as_str().to_owned(),
                        },
                    )
                    .caused_by(0),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![InvoicEvent::InvoicSent {
                        pruefidentifikator: pid,
                        sender,
                        recipient,
                        document_date,
                        invoice_ref,
                        issued_wim,
                    }],
                    outbox,
                ))
            }

            InvoicCommand::ReceiveRemadv {
                pid,
                remadv_ref,
                sender,
                recipient,
                invoice_ref,
                antworten,
            } => {
                if !F::SENDS_INVOIC {
                    return Err(WorkflowError::rejected(format!(
                        "{} never issues an invoice, so no REMADV can answer one",
                        F::WORKFLOW_NAME,
                    )));
                }
                let (data, first, previous_ref) = match state {
                    InvoicState::InvoicSent(data) => (data, true, None),
                    InvoicState::CorrectnessNoticeSent { data, refusal_ref } => {
                        (data, false, Some(refusal_ref))
                    }
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "InvoicSent|CorrectnessNoticeSent",
                            state.label(),
                        ));
                    }
                };
                if data.sender != recipient
                    || data.recipient != sender
                    || data.invoice_ref != invoice_ref
                {
                    return Err(WorkflowError::rejected(
                        "REMADV parties or DOC do not match the issued invoice",
                    ));
                }
                if !REMADV_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a REMADV PID (33001–33004), got {pid}",
                    )));
                }
                if previous_ref == Some(&remadv_ref) {
                    return Err(WorkflowError::rejected(
                        "the second REMADV repeats the first refusal document ID",
                    ));
                }
                // REMADV AHB 1.0a Kap. 3 — settlement is „ganz oder gar nicht".
                // Only 33001 confirms; 33002/33003/33004 are all Abweisungen.
                let is_confirmed = remadv_confirms(pid);
                let due = if first
                    && !is_confirmed
                    && let Some(terms) = &data.issued_wim
                {
                    terms.correctness_due()?
                } else {
                    None
                };
                let mut out = WorkflowOutput::events(vec![InvoicEvent::RemadvReceived {
                    pid,
                    remadv_ref,
                    sender,
                    is_confirmed,
                    comdis_due: due,
                    antworten,
                }]);
                if let Some(due) = due {
                    out.deadlines
                        .push(mako_engine::workflow::PendingDeadline::new(
                            COMDIS_WINDOW_LABEL,
                            mako_fristen::end_of_day_berlin(due),
                        ));
                }
                Ok(out)
            }
            InvoicCommand::CancelRefusedInvoice(cancellation) => {
                let InvoicState::PaymentDisputed { data, .. } = state else {
                    return Err(WorkflowError::invalid_state(
                        "PaymentDisputed",
                        state.label(),
                    ));
                };
                if !data.issued_wim.as_ref().is_some_and(|terms| {
                    terms.amount_due == -cancellation.amount
                        && terms.issued_dtm == cancellation.original_date
                }) || data.invoice_ref != cancellation.original
                    || data.sender.as_str() != cancellation.message.sender
                    || data.recipient.as_str() != cancellation.message.receiver
                {
                    return Err(WorkflowError::rejected(
                        "the cancellation must reverse the dated original invoice for the same payer",
                    ));
                }
                Ok(WorkflowOutput::with_outbox(
                    vec![InvoicEvent::InvoiceCancelled {
                        invoice_ref: cancellation.reference,
                    }],
                    vec![
                        PendingOutbox::typed(data.recipient.as_str(), &cancellation.message)
                            .caused_by(0),
                    ],
                ))
            }
            InvoicCommand::SendCorrectnessNotice { notice, sent_at } => {
                let InvoicState::PaymentDisputed {
                    data,
                    comdis_due: Some(due),
                    ..
                } = lapsed
                else {
                    return Err(WorkflowError::invalid_state(
                        "PaymentDisputed with an open COMDIS window",
                        lapsed.label(),
                    ));
                };
                let matches_invoice = data.issued_wim.as_ref().is_some_and(|terms| {
                    terms.correctness_tree().is_some_and(|(_, tree)| {
                        notice.answers(
                            data.sender.as_str(),
                            data.recipient.as_str(),
                            data.invoice_ref.as_str(),
                            &terms.amount_due.normalize().to_string(),
                            tree,
                        )
                    })
                });
                if !matches_invoice {
                    return Err(WorkflowError::rejected(
                        "the validated COMDIS does not answer this invoice",
                    ));
                }
                if sent_at > mako_fristen::end_of_day_berlin(*due) {
                    return Err(WorkflowError::rejected(
                        "the issuer COMDIS deadline has passed",
                    ));
                }
                let (document_id, nachricht) = notice.into_document();
                let message_ref = MessageRef::new(document_id);
                let payload =
                    mako_engine::payload::ComdisPayload(mako_engine::payload::InvoicPayload {
                        sender: data.sender.to_string(),
                        receiver: data.recipient.to_string(),
                        nachricht,
                    });
                Ok(WorkflowOutput::with_outbox(
                    vec![InvoicEvent::CorrectnessNoticeSent { message_ref }],
                    vec![PendingOutbox::typed(data.recipient.as_str(), &payload).caused_by(0)],
                ))
            }

            InvoicCommand::ReceiveComdis {
                comdis_ref,
                original,
                antwort,
            } => {
                if let Some(data) = state.data()
                    && !F::CORRECTNESS_INVOICE_PIDS.contains(&data.pruefidentifikator.as_u32())
                {
                    return Err(WorkflowError::rejected(format!(
                        "invoice PID {} has no COMDIS 29001 reply",
                        data.pruefidentifikator.as_u32()
                    )));
                }
                // COMDIS AHB 1.0h, pp. 7–8 [505]: DOC identifies the previously rejected invoice.
                let InvoicState::Disputed { data, .. } = state else {
                    return Err(WorkflowError::invalid_state("Disputed", state.label()));
                };
                if data.sender != original.sender
                    || data.recipient != original.recipient
                    || data.invoice_ref != original.invoice_ref
                {
                    return Err(WorkflowError::rejected(
                        "the COMDIS parties or DOC do not match the invoice",
                    ));
                }
                if data.second_answered {
                    return Err(WorkflowError::rejected(
                        "the payer has answered the correctness notice",
                    ));
                }
                let second_due = data.second_answer_due;
                let outbox = vec![
                    PendingOutbox::new(
                        "ProcessInitiated",
                        data.recipient.as_str(),
                        serde_json::json!({
                            "pid":          COMDIS_ABLEHNUNG_PID.as_u32(),
                            "invoice_ref":  data.invoice_ref.as_str(),
                            "sender_mp_id": data.sender.as_str(),
                            "workflow":     F::WORKFLOW_NAME,
                            "comdis_ref":   comdis_ref.as_str(),
                        }),
                    )
                    .caused_by(0),
                ];
                let mut out = WorkflowOutput::with_outbox(
                    vec![InvoicEvent::ComdisAbLehnungReceived {
                        comdis_ref,
                        antwort,
                    }],
                    outbox,
                );
                if let Some(due) = second_due {
                    out.deadlines
                        .push(mako_engine::workflow::PendingDeadline::new(
                            SECOND_REMADV_LABEL,
                            mako_fristen::end_of_day_berlin(due),
                        ));
                }
                Ok(out)
            }
        }
    }
}

/// The `ProcessCompleted` outbox entry for a settled or disputed invoice.
/// The states a payer may answer an invoice from.
///
/// `ValidationPassed` is the first round. **`ComdisRejected` is the second**:
/// the issuer answered the payer's Nicht-Zahlungsavis with a COMDIS 29001
/// claiming its invoice was correct, and the payer owes another answer — WiM
/// Teil 2 Kap. 4.5.2 Nr. 4 for an ESA, by the Zahlungsziel, and the tree is
/// `E_0266` rather than `E_0264` (its Prüfschritt 1 asks whether the COMDIS
/// actually rebutted the objections, which `E_0264` does not publish a code
/// for).
///
/// Without this arm `ComdisRejected` is a dead end: the process records the
/// COMDIS and can never answer it, so the round that either releases the
/// payment or ends in bilateral clearing is unreachable.
const fn answerable(state: &InvoicState) -> bool {
    matches!(
        state,
        InvoicState::ValidationPassed(_) | InvoicState::ComdisRejected(_)
    )
}

/// Build the **outbound REMADV** — the answer the invoice issuer is waiting on.
///
/// The market answer and the ERP notification are two different messages with
/// two different audiences: `ProcessCompleted` tells this operator's own ERP
/// what happened, and only this reaches the counterparty. Both go out, because
/// an invoice recorded as answered in the § 147 AO trail and unanswered on the
/// wire is the same invoice.
///
/// The recipient is the invoice's **issuer**: a REMADV travels back up the
/// invoice, so sender and receiver are the mirror of the INVOIC's.
fn remadv_outbox(
    state: &InvoicState,
    pid: u32,
    message_ref: &MessageRef,
    reason: Option<&str>,
    antwort: Option<&RemadvAntwort>,
) -> PendingOutbox {
    let data = state.data();
    let issuer = data.map(|d| d.sender.as_str()).unwrap_or_default();
    let mut payload = mako_engine::payload::RemadvPayload {
        pid: Some(pid),
        sender: Some(
            data.map(|d| d.recipient.as_str())
                .unwrap_or_default()
                .to_owned(),
        ),
        receiver: Some(issuer.to_owned()),
        message_ref: Some(message_ref.as_str().to_owned()),
        // BGM DE 1001: `481` Zahlungsavis, `239` Abgelehnte Forderung
        // (Nicht-Zahlungsavis) — REMADV AHB 1.0a Kap. 3.1.1. The REMADV's own
        // `DTM+137` is the instant it is created; the invoice's date rides
        // `SG5 DTM+137` below, and the issuer correlates by `SG5 DOC`.
        document_code: Some(
            if pid == ZAHLUNGSAVIS_PID {
                "481"
            } else {
                "239"
            }
            .to_owned(),
        ),
        ..Default::default()
    };
    // `SG5` — the invoice being answered, its fälliger Betrag and its
    // Rechnungsdatum, all **Muss** (REMADV AHB 1.0a Kap. 3.1.1 segments
    // 00012–00015). Read off the stored BO4E `Rechnung`: the payer side keeps
    // it precisely so the answer need not go back to the EDIFACT archive.
    //
    // The **Überweisungsbetrag** is not a copy of the fällige Betrag: condition
    // `[926]` fixes it to `0` on an Abweisung, because refusing an invoice
    // transfers nothing, and conditions `[3]`/`[4]` negate it on a Gutschrift.
    if let Some(r) = data.and_then(|d| d.rechnung.as_deref()) {
        let faellig = r
            .zu_zahlen
            .as_ref()
            .or(r.gesamtbrutto.as_ref())
            .and_then(|b| b.wert)
            .unwrap_or_default();
        let gutschrift = r.ist_storno == Some(true);
        let ueberweisung = if pid == ZAHLUNGSAVIS_PID {
            if gutschrift { -faellig } else { faellig }
        } else {
            rust_decimal::Decimal::ZERO
        };
        payload.rechnungsbezug = Some(mako_engine::payload::Rechnungsbezug {
            // `SG5 DOC` DE 1001. A Storno of a self-billed invoice is `Z25`,
            // of an ordinary one `457`; otherwise `389` self-billed and
            // `380` Handelsrechnung.
            dokumentenart: match (gutschrift, r.ist_original == Some(false)) {
                (true, true) => "Z25",
                (true, false) => "457",
                (false, true) => "389",
                (false, false) => "380",
            }
            .to_owned(),
            rechnungsnummer: r.rechnungsnummer.clone().unwrap_or_default(),
            faelliger_betrag: faellig
                .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
                .to_string(),
            ueberweisungsbetrag: ueberweisung
                .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
                .to_string(),
            rechnungsdatum: r
                .rechnungsdatum
                .map(|d| mako_fristen::berlin_date(d).to_string())
                .unwrap_or_default(),
        });
    }
    payload.ablehnungsgrund = reason.map(str::to_owned);
    if let Some(a) = antwort {
        // The summary names the first finding; the wire groups all findings by their invoice level.
        payload.antwort_code = a.erster_code().map(str::to_owned);
        payload.antwort_codeliste = Some(a.ebd.clone());
        payload.antwort_befunde = a
            .befunde
            .iter()
            .map(|b| mako_engine::payload::RemadvBefund {
                code: b.code.clone(),
                ebene: Some(b.ebene.clone()),
                positionsnummer: b.positionsnummer,
                detail: b.detail.clone(),
            })
            .collect();
    }
    PendingOutbox::typed(issuer, &payload)
}

/// `completion` with the head code of a refusal and the tree that publishes
/// it — so a reader of the process sees why, worded within that tree.
fn with_antwort(mut completion: PendingOutbox, antwort: Option<&RemadvAntwort>) -> PendingOutbox {
    if let Some(a) = antwort
        && let Some(code) = a.erster_code()
    {
        completion.payload["antwortcode"] = serde_json::json!(code);
        completion.payload["codeliste"] = serde_json::json!(a.ebd);
    }
    completion
}

fn completion_outbox<F: InvoicFamily>(
    state: &InvoicState,
    outcome: &str,
    reason: Option<&str>,
) -> PendingOutbox {
    let data = state.data();
    let mut payload = serde_json::json!({
        "pid":         data.map_or(0, |d| d.pruefidentifikator.as_u32()),
        "invoice_ref": data.map(|d| d.invoice_ref.to_string()).unwrap_or_default(),
        "workflow":    F::WORKFLOW_NAME,
        "outcome":     outcome,
    });
    if let Some(reason) = reason
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("reason".to_owned(), serde_json::json!(reason));
    }
    PendingOutbox::new("ProcessCompleted", "", payload)
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// Read-model record for a single billing process stream.
#[derive(Debug)]
pub struct InvoicRecord {
    /// Current lifecycle status label.
    pub status: &'static str,
    /// BDEW Prüfidentifikator, once an invoice has been received or sent.
    pub pruefidentifikator: Option<Pruefidentifikator>,
    /// Total events processed for this stream.
    pub event_count: usize,
}

impl Default for InvoicRecord {
    fn default() -> Self {
        Self {
            status: "New",
            pruefidentifikator: None,
            event_count: 0,
        }
    }
}

/// In-process read model tracking billing process streams.
#[derive(Debug, Default)]
pub struct InvoicProjection {
    /// All known billing process records keyed by stream ID.
    pub records: HashMap<String, InvoicRecord>,
    /// Sequence number of the last event applied.
    pub last_seq: u64,
}

impl Projection for InvoicProjection {
    fn name(&self) -> &'static str {
        "InvoicProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);

        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        record.event_count += 1;

        let Ok(event) = envelope.decode::<InvoicEvent>() else {
            return;
        };

        match event {
            InvoicEvent::InvoicReceived {
                pruefidentifikator, ..
            } => {
                record.status = "InvoicReceived";
                record.pruefidentifikator = Some(pruefidentifikator);
            }
            InvoicEvent::ValidationPassed { .. } => record.status = "ValidationPassed",
            InvoicEvent::InvoiceSettled { .. } => record.status = "Settled",
            InvoicEvent::InvoiceDisputed { .. } => record.status = "Disputed",
            InvoicEvent::Rejected { .. } => record.status = "Rejected",
            InvoicEvent::DeadlineExpired { .. } => record.status = "FristAbgelaufen",
            InvoicEvent::InvoicSent {
                pruefidentifikator, ..
            } => {
                record.status = "InvoicSent";
                record.pruefidentifikator = Some(pruefidentifikator);
            }
            InvoicEvent::RemadvReceived { is_confirmed, .. } => {
                record.status = if is_confirmed {
                    "PaymentConfirmed"
                } else {
                    "PaymentDisputed"
                };
            }
            InvoicEvent::InvoiceCancelled { .. } => record.status = "Cancelled",
            InvoicEvent::CorrectnessNoticeSent { .. } => record.status = "CorrectnessNoticeSent",
            InvoicEvent::ComdisAbLehnungReceived { .. } => record.status = "ComdisRejected",
        }
    }

    fn last_sequence(&self) -> Option<u64> {
        if self.last_seq == 0 {
            None
        } else {
            Some(self.last_seq)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verlauf_states_the_messages_and_nothing_else() {
        assert_eq!(
            InvoicEvent::RemadvReceived {
                comdis_due: None,
                pid: Pruefidentifikator::const_new(33001),
                remadv_ref: MessageRef::new("REM-1"),
                sender: MarktpartnerCode::new("9900987654321"),
                is_confirmed: true,
                antworten: Vec::new(),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(33001),
                message_ref: Some("REM-1".to_owned()),
            })
        );
        assert_eq!(
            InvoicEvent::InvoicSent {
                issued_wim: None,
                pruefidentifikator: Pruefidentifikator::const_new(31009),
                sender: MarktpartnerCode::new("9900123456789"),
                recipient: MarktpartnerCode::new("9900987654321"),
                document_date: "20261101".to_owned(),
                invoice_ref: MessageRef::new("INV-1"),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(31009),
                message_ref: Some("INV-1".to_owned()),
            })
        );
        assert_eq!(
            InvoicEvent::InvoiceSettled {
                pid: ZAHLUNGSAVIS_PID,
                message_ref: MessageRef::new("RA-1"),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(33001),
                message_ref: Some("RA-1".to_owned()),
            })
        );
        assert_eq!(
            InvoicEvent::InvoiceDisputed {
                pid: 33002,
                message_ref: MessageRef::new("RA-2"),
                reason: "x".to_owned(),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(33002),
                message_ref: Some("RA-2".to_owned()),
            })
        );
        assert_eq!(
            InvoicEvent::ValidationPassed {
                invoice_ref: MessageRef::new("INV-1"),
            }
            .verlauf(),
            None
        );
    }
}
