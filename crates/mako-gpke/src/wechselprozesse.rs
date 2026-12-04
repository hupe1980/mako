//! GPKE Wechselprozesse Strom — UTILMD-based connection processes.
//!
//! Covers all GPKE processes that use the UTILMD S2.x message format. The
//! authoritative PID list is the UTILMD AHB S2.1/S2.2 (EDI@Energy).
//!
//! # Which Festlegung
//!
//! | Festlegung | Carries |
//! |---|---|
//! | **BK6-24-174** | GPKE **Teil 1–3** = Anlagen 1a–1c; WiM Strom Teil 1/2 = Anlagen 2a/2b; MaBiS = Anlage 3 |
//! | **BK6-22-024** | LFW24 (§ 20a EnWG); GPKE **Teil 4** = Anlage 1d |
//!
//! Everything in this module is Teil 1–3, so cite BK6-24-174.
//!
//! # The answer windows are clock times, not durations
//!
//! § 20a EnWG requires the *switch* to complete within 24 hours, and GPKE meets
//! that with a chain of wall-clock instants on the **first Werktag after the
//! ÜT** — 07:00 Information über existierende Zuordnung, 09:00 LFA-Antwort,
//! 11:00 Bestätigung, 12:00 Beendigung der Zuordnung. GPKE Teil 1 Kap. 7
//! („Fristenberechnung") defines WT, T, Zuordnungsbeginn, ÜT and ÜZ, and no
//! duration at all.
//!
//! Read as a per-message deadline the statutory 24 hours is wrong in both
//! directions — a Friday-afternoon Anmeldung expires on Saturday, a
//! Tuesday-11:00 Frist reads healthy until Tuesday night. Every window here
//! comes from [`mako_fristen::antwort`].
//!
//! This module implements the **receiving-party perspective** (Netzbetreiber / NB):
//! the system receives inbound ANFRAGE messages and emits outbound ANTWORT messages.
//!
//! # Prüfidentifikatoren (LFW24 UTILMD AHB S2.1/S2.2)
//!
//! ## Inbound ANFRAGE — routed to this workflow
//!
//! | PID   | Process name (AHB)                              | Direction  |
//! |-------|-------------------------------------------------|------------|
//! | 55001 | Anmeldung verb. MaLo                            | LF → NB   |
//! | 55004 | Abmeldung                                       | LF → NB   |
//!
//! ## Outbound ANTWORT — derived by this workflow, NOT routed as inbound
//!
//! The AHB usually lays an Anwendungsfall out as a triple of adjacent PID
//! columns `(Anfrage, Bestätigung, Ablehnung)`, but **the pairs are not
//! arithmetic**: 55077 is rejected with 55080, because 55079 is unassigned.
//! `response_pid_for` is the mapping; deriving one with `+1` / `+2` puts an
//! unassigned Prüfidentifikator on the wire.
//!
//! | PID   | Process name (AHB)                              | Derived from |
//! |-------|-------------------------------------------------|--------------|
//! | 55002 | Bestätigung Anmeldung verb. MaLo (NB → LF)      | 55001 accept |
//! | 55003 | Ablehnung Anmeldung verb. MaLo (NB → LF)        | 55001 reject |
//! | 55005 | Bestätigung Abmeldung (NB → LF)                 | 55004 accept |
//! | 55006 | Ablehnung Abmeldung (NB → LF)                   | 55004 reject |
//!
//!
//! ORDERS Sperrung (PIDs 17115/17116/17117) is handled by `GpkeSperrungWorkflow` — see
//! the [`sperrung`][crate::sperrung] module.
//!
//! **PID 55555** is "Anfrage Daten der individuellen Bestellung" (GPKE Teil 4) —
//! a separate UTILMD data-request process, not a Sperrung PID.
//!
//!
//! **PIDs 55007–55009 — NB-initiated Lieferende:** These PIDs are **present**
//! in UTILMD AHB Strom 2.1 (FV2025-10-01) and are handled by the separate
//! [`super::lf_abmeldung::GpkeLfAbmeldungWorkflow`] (LF-side). They are NOT
//! registered here. PIDs 55013–55015 (Ersatz-/Grundversorgung) are handled by
//! [`super::eog::GpkeEogWorkflow`]; 55010–55012 (Anfrage zur Beendigung der
//! Zuordnung — the NB Abmeldeanfrage) by
//! [`super::beendigung_zuordnung::GpkeBeendigungZuordnungWorkflow`].
//!
//! # Regulatory basis
//!
//! - **BDEW GPKE** — Geschäftsprozesse zur Kundenbelieferung mit Elektrizität
//! - **BK6-24-174** — the BNetzA Festlegung that states every window below
//!   (GPKE Teil 2, SD Lieferbeginn / Lieferende / Kündigung)
//! - **UTILMD S2.1/S2.2** — EDI@Energy message format for grid connection processes
//! - **APERAK** — technical acknowledgement, **45 Minuten** (Sonntag 12:00 on a Saturday)
//!   (APERAK AHB 1.1 Kap. 2.4.1), a different clock from the business answer

use std::collections::HashMap;

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    deadline::Deadline,
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

/// `ZW7` „Gemessene Marktlokation" — the `SG4 STS+7` DE 9013 Ergänzung of a
/// Bestätigung that names the Messlokationen behind the Marktlokation.
pub(crate) const GEMESSENE_MALO: &str = "ZW7";

/// The two locations and share on 55078 (UTILMD AHB Strom 2.2, chap. 8.3, pp. 84, 86, 92–93).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConfirmedTranche {
    /// Parent Marktlokation in SG5 LOC+Z16.
    pub parent: MaLo,
    /// SG5 LOC+Z21 and its SG8 SEQ+Z15 share.
    pub tranche: crate::NeuanlageTranche,
}

/// `ZW6` „Pauschale Marktlokation".
///
/// What a Bestätigung naming no Messlokation says, and the only thing it *can*
/// say: `ZW7` obliges an `SG5 LOC+Z17` for every Messlokation the Energiemenge
/// is computed from (Bedingung `[483]` ∧ `[623]`), so an answer with none is
/// not a gemessene Marktlokation as far as the wire is concerned. `ZAP`
/// „Ruhende Marktlokation" is the third code and the NB states it explicitly
/// through [`crate::LfAntwort::malo_art`].
const PAUSCHALE_MALO: &str = "ZW6";

// ── PID set ───────────────────────────────────────────────────────────────────

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "gpke-supplier-change";

/// Inbound ANFRAGE PIDs handled by this workflow as a receiving NB/LFA.
///
/// Only these PIDs are routed to `GpkeSupplierChangeWorkflow` by the engine.
/// The corresponding outbound ANTWORT PIDs (55002/55003, 55005/55006, 55078, 55080)
/// are derived internally by `response_pid_for` and stored in the `AntwortGesendet` event.
///
/// | PID   | Process (LFW24 AHB name)                          | AHB profile  |
/// |-------|---------------------------------------------------|--------------|
/// | 55001 | Anfrage Lieferbeginn verb. MaLo (LFN → NB)        | S2.1–S2.2 ✅ |
/// | 55004 | Abmeldung / Lieferende verb. MaLo (LFN → NB)      | S2.1–S2.2 ✅ |
/// | 55077 | Anmeldung Lieferbeginn erz. MaLo (LFN → NB)       | S2.1–S2.2 ✅ |
///
/// ORDERS Sperrung (PIDs 17115/17116/17117) is handled by `GpkeSperrungWorkflow`
/// (see `sperrung` module). **PID 55555** is the GPKE Teil 4 data request
/// („Anfrage Daten der individuellen Bestellung", `gpke-anfrage-bestellung`) and
/// **PID 55557** the Änderung MSB-Abrechnungsdaten der MaLo, which is an
/// ordinary Teil-4 Stammdatenänderung answered 55559 by
/// `GpkeStammdatenaenderungWorkflow`. **PIDs 55007–55015** are NB-initiated;
/// 55007–55009 route to `GpkeLfAbmeldungWorkflow`.
pub const UTILMD_PIDS: &[u32] = &[
    55001, // Anmeldung verb. MaLo (LF → NB); answers 55002/55003
    55004, // Abmeldung (LF → NB); answers 55005/55006
    55077, // Anmeldung Lieferbeginn erz. MaLo (LFN → NB, BK6-24-174)
];

/// Latest 55038 ÜZ is noon on the first Werktag after the Anmeldung (GPKE Teil 2, chapter 2.1.2 step 13, p. 24).
pub const AUFHEBUNG_LABEL: &str = "gpke-lieferbeginn-meldepflicht-55038";

/// The subset of [`UTILMD_PIDS`] this workflow can carry to completion.
///
/// `SendAntwort` derives its outbound PID from `response_pid_for`, which knows
/// only these four. Spawning a process for a PID it cannot answer produces one
/// that sits until its registered deadline and then transitions to
/// `Rejected` without anything having gone wrong — worse than not accepting the
/// message, because it manufactures a false rejection.
pub const UTILMD_ANFRAGE_PIDS: &[u32] = &[55001, 55004, 55077];

/// IFTSTA GPKE Prüfidentifikatoren — PIDs 21024–21028, 21033, 21035.
///
/// These are the Vollzugsmeldung and Statusmeldung messages exchanged by LF,
/// NB/LFA in the GPKE supplier-change (Wechsel) process (BK6-24-174, LFW24).
/// All are routed to `"gpke-supplier-change"` for correlation via conversation
/// ID (CI tag).
///
/// GPKE IFTSTA messages are informational: they confirm that a physical switch
/// has been executed (Vollzugsmeldung) or report on process status.
/// They do not drive state transitions in the supplier-change state machine
/// but are recorded in the event log for audit purposes.
///
/// **AHB-authoritative routing (IFTSTA AHB fv20251001/fv20261001):**
/// PIDs 21024–21028 are labeled "GPKE / Vollzugsmeldung" in the AHB.
/// Earlier pid-reference.md entries attributing them to WiM Gas / GeLi Gas
/// were incorrect. The AHB profile is the single source of truth.
///
/// | PID   | AHB-Name | Richtung |
/// |-------|---|---|
/// | 21024 | GPKE / Vollzugsmeldung Lieferantenwechsel | NB → LF |
/// | 21025 | GPKE / Vollzugsmeldung Einzug | NB → LF |
/// | 21026 | GPKE / Vollzugsmeldung Auszug | NB → LF |
/// | 21027 | GPKE / Vollzugsmeldung Netznutzung | NB → LF |
/// | 21028 | GPKE / Vollzugsmeldung | NB → LF |
/// | 21033 | Ablehnung der Anfrage (GPKE Teil 3, Bestellung einer Konfiguration) | MSB → NB/LF |
/// | 21035 | GPKE Teil 2 / Rückmeldung an Lieferstelle | MSB → LF |
/// | 21045 | EnFG Informationen (GPKE Teil 4) | LF → NB |
/// | 21047 | Bearbeitungsstandsmeldung (GPKE Teil 2/4) | NB → LF · NB → ÜNB · MSB → NB |
pub const IFTSTA_PIDS: &[u32] = &[
    21_024, 21_025, 21_026, 21_027, 21_028, 21_033,
    21_035, // Rückmeldung an Lieferstelle (GPKE Teil 2, MSB → LF) — pid-reference.md
    21_045, // EnFG Informationen (GPKE Teil 4, LF → NB)
    21_047, // Bearbeitungsstandsmeldung (GPKE Teil 2/4) — pid-reference.md
];

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE supplier-change workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SupplierChangeEvent {
    /// A 55038 for one displaced LFZ was queued.
    AufhebungGesendet(mako_engine::lf_vorgang::DisplacedSupplier),
    /// Process initiated by a valid UTILMD Lieferbeginn.
    Initiated {
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// GLN of the new supplier (nLF).
        new_supplier: MarktpartnerCode,
        /// GLN of the grid operator (NB).
        grid_operator: MarktpartnerCode,
        /// EDIFACT document date (YYYYMMDD).
        document_date: String,
        /// Process-specific date (e.g. Lieferbeginn-Datum, DTM 163), `YYYYMMDD`.
        #[serde(default)]
        process_date: String,
        /// The original 55001 fixed supply term, when the LFN states one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
        /// SG4 STS Transaktionsgrund (DE9013), when transmitted.
        #[serde(default)]
        transaktionsgrund: Option<String>,
        /// SG4 STS Transaktionsgrundergänzung (DE9013 element 3).
        #[serde(default)]
        transaktionsgrund_ergaenzung: Option<String>,
        /// Requested percentage for a new Tranche (ZW2).
        #[serde(default)]
        tranchengroesse_prozent: Option<String>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `IDE+24` DE 7402 — the sender's Vorgangsnummer, echoed by the
        /// answer in `SG6 RFF+TN`.
        #[serde(default)]
        vorgangsnummer: String,
        /// `SG8 SEQ+Z79` DE 1050 — the Produktpaket-ID, echoed in `RFF+Z60`.
        #[serde(default)]
        produktpaket_id: Option<String>,
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
    },
    /// EDIFACT message passed profile validation (no rule violations).
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Outbound UTILMD business response (55002/55003/55005/55006/55078/55080) was sent
    /// to the counterparty. The response PID is derived from the anfrage PID and
    /// the `accepted` flag by `response_pid_for`.
    AntwortGesendet {
        /// Confirmed future assignments displaced by this decision.
        #[serde(default)]
        displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
        /// Digest of the approved market facts and Fall b boundary for an exact confirmation retry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmation_digest: Option<String>,
        /// Dated Tranche facts bound to the committed confirmation and its retry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tranche: Option<Box<ConfirmedTranche>>,
        /// Derived outbound UTILMD response PID.
        response_pid: Option<Pruefidentifikator>,
        /// `true` if the request was accepted, `false` if rejected.
        accepted: bool,
        /// Earlier LFA end confirmed with this Anmeldung (Fall b).
        #[serde(default)]
        lfa_lieferende: Option<String>,
        /// Rejection reason (only set when `accepted = false`).
        reason: Option<String>,
    },
    /// Supply relationship became active.
    Activated,
    /// Process was rejected and closed.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A registered deadline expired before the process completed.
    ///
    /// Stored in the event log for audit and read-model purposes.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
    /// Received a GPKE IFTSTA Vollzugsmeldung or Statusmeldung (PIDs 21024–21028, 21033).
    ///
    /// These PIDs carry GPKE-domain completion confirmations (Vollzugsmeldungen)
    /// and status notifications. Informational — does not drive state transitions;
    /// recorded for audit purposes.
    VollzugsmeldungReceived {
        /// IFTSTA Prüfidentifikator (21024–21028 or 21033).
        pid: Pruefidentifikator,
        /// Sender party code (GLN).
        sender: MarktpartnerCode,
        /// Receiver party code (GLN).
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
}

/// Identifies the complete confirmation within its parent process and actor.
///
/// # Errors
/// Returns a workflow error if the typed decision cannot be encoded.
#[must_use = "a confirmation must bind the complete decision"]
pub fn confirmation_digest(
    answer: &crate::LfAntwort,
    lfa_lieferende: Option<&str>,
) -> Result<String, WorkflowError> {
    use sha2::{Digest, Sha256};
    let facts = serde_json::to_vec(&(answer, lfa_lieferende))
        .map_err(|e| WorkflowError::other(format!("cannot encode confirmation: {e}")))?;
    Ok(hex::encode(Sha256::digest(facts)))
}

impl EventPayload for SupplierChangeEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AufhebungGesendet(_) => "SupplierChangeAufhebungGesendet",
            Self::Initiated { .. } => "SupplierChangeInitiated",
            Self::ValidationPassed { .. } => "SupplierChangeValidationPassed",
            Self::AntwortGesendet { .. } => "SupplierChangeAntwortGesendet",
            Self::Activated => "SupplierChangeActivated",
            Self::Rejected { .. } => "SupplierChangeRejected",
            Self::DeadlineExpired { .. } => "SupplierChangeDeadlineExpired",
            Self::VollzugsmeldungReceived { .. } => "SupplierChangeVollzugsmeldungReceived",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AufhebungGesendet(_) => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55_038),
                message_ref: None,
            }),
            Self::Initiated {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            // `handle` queues the UTILMD answer only when `response_pid_for`
            // names one; without a PID nothing was sent.
            Self::AntwortGesendet { response_pid, .. } => response_pid.map(|pid| Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pid.as_u32()),
                message_ref: None,
            }),
            Self::VollzugsmeldungReceived {
                pid, message_ref, ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::Activated | Self::DeadlineExpired { .. } => None,
            // `ValidationPassed` is emitted only beside the APERAK 312
            // Anerkennungsmeldung `handle` queues for it, `Rejected` only beside
            // the APERAK 313 Verarbeitbarkeitsfehlermeldung; an APERAK carries
            // no Prüfidentifikator.
            Self::ValidationPassed { .. } | Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
        }
    }
    // schema_version defaults to 1; increment and add an upcast arm on next
    // backward-incompatible payload layout change.
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data set at `Initiated` time and carried through every later state.
///
/// All fields are structurally guaranteed to be present once the process moves
/// past `New` — no `unwrap()` required downstream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InitiatedData {
    /// EIC/MaLo code for the supply location.
    pub location_id: MaLo,
    /// Market partner code (GLN) of the new supplier.
    pub new_supplier: MarktpartnerCode,
    /// Market partner code (GLN) of the responsible grid operator.
    pub grid_operator: MarktpartnerCode,
    /// EDIFACT document date string from the UTILMD (`YYYYMMDD`).
    pub document_date: String,
    /// Process-specific date (e.g. Lieferbeginn-Datum, DTM 163) from the UTILMD (`YYYYMMDD`).
    #[serde(default)]
    pub process_date: String,
    /// The original 55001 fixed supply term, when the LFN states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
    /// LFZ assignments still awaiting 55038.
    #[serde(default)]
    pub displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
    /// Earlier LFA end in the committed positive answer, when applicable.
    #[serde(default)]
    pub lfa_lieferende: Option<String>,
    /// SG4 STS Transaktionsgrund (DE9013), when transmitted.
    #[serde(default)]
    pub transaktionsgrund: Option<String>,
    /// BDEW Prüfidentifikator — identifies the process family and step.
    pub pruefidentifikator: Pruefidentifikator,
    /// `SG4 STS+7` DE 9013 element 3 of the **Anfrage**.
    ///
    /// Echoed by the Bestätigung Anmeldung erzeugende MaLo (55078), whose
    /// column admits the same `ZW0`/`ZW1`/`ZW2` as the 55077 it answers: what
    /// kind of Erzeugung the Marktlokation is has not changed between the two.
    /// The verbrauchende pair does *not* echo it — 55002 admits `ZW6`/`ZW7`/
    /// `ZAP` and the Anmeldung says `ZW4`.
    #[serde(default)]
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// Requested percentage for a new Tranche (ZW2).
    #[serde(default)]
    pub tranchengroesse_prozent: Option<String>,
    /// `SG8 SEQ+Z79` DE 1050 of the **Anfrage** — the Produktpaket-ID it
    /// offers.
    ///
    /// `SG6 RFF+Z60` „Informativ zur Umsetzung geplantes Produktpaket" is Muss
    /// on a Bestätigung Anmeldung, and unless the NB names a different package
    /// it is implementing the one it was asked for. Carrying it here is what
    /// lets the answer state it without the ERP having to repeat it.
    #[serde(default)]
    pub produktpaket_id: Option<String>,
    /// `IDE+24` DE 7402 of the inbound Vorgang.
    ///
    /// `SG6 RFF+TN` „Referenz Vorgangsnummer (aus Anfragenachricht)" is Muss on
    /// every Antwortnachricht, and the answer's own `IDE+24` must be a *fresh*
    /// number — so this is the only thing that ties the two together.
    #[serde(default)]
    pub vorgangsnummer: String,
    /// `UNH` DE 0062 of the inbound UTILMD — what `SG2 RFF+ACE` of its APERAK
    /// quotes; Muss in both APERAK Anwendungsfälle.
    pub message_ref: MessageRef,
}

/// Current state of a GPKE supplier-change process stream.
///
/// Modelled as an enum-per-variant to eliminate all `Option`-unwraps:
/// each variant carries exactly the data that is structurally available at
/// that stage. Invalid states are unrepresentable.
///
/// # Lifecycle
///
/// ```text
/// New → Initiated → ValidationPassed → AntwortGesendet → Active
///                                    ↘ Rejected (negative Antwort or deadline)
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum SupplierChangeState {
    /// No events yet. Stream exists but process has not started.
    #[default]
    New,
    /// UTILMD received and `Initiated` event applied.
    Initiated(InitiatedData),
    /// EDIFACT validation passed; UTILMD business response not yet sent.
    ValidationPassed(InitiatedData),
    /// Outbound UTILMD business response sent; awaiting supply activation.
    AntwortGesendet {
        /// Process data from the Anfrage.
        data: InitiatedData,
        /// Derived outbound response PID (e.g. 55002 for an accepted 55001).
        response_pid: Option<Pruefidentifikator>,
    },
    /// Supply relationship is active (or Kündigung is complete).
    Active(InitiatedData),
    /// Process rejected (validation failure or negative Antwort).
    Rejected {
        /// Human-readable rejection reason for read models and auditing.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// BK6-24-174 GPKE Teil 2 states the NB's per-PID answer window and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<SupplierChangeState>,
    },
}

impl mako_engine::workflow::OccupiesBusinessKey for SupplierChangeState {
    /// Occupied while the Anfrage is still owed the Netzbetreiber's answer.
    ///
    /// The answer is the last step of the Vorgang this process holds: the NB's
    /// Zuordnung (Prozessschritt 5) or Ablehnung (6) of an Anmeldung, „spätester
    /// ÜZ ist 11:00 Uhr des 1. WT nach dem ÜT von Nr. 1" (BK6-24-174 GPKE Teil 2
    /// Kap. 2.1.2, S. 21–22), and the Beendigung (2) or Ablehnung (3) of an
    /// Abmeldung by 06:00 Uhr (Kap. 2.5.1.2, S. 55). Everything after it is a
    /// Use-Case of its own (ref Abrechnungsdaten, Beendigung der Zuordnung des
    /// LFA). So `AntwortGesendet`, `Active` and `Rejected` are settled: a second
    /// Anmeldung on the MaLo, and the later Lieferende 55004 that reuses this
    /// workflow name on it, open a process of their own instead of being fed to
    /// an answered one that refuses them.
    fn occupies_business_key(&self) -> bool {
        match self {
            // A lapsed window leaves the answer owed.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            Self::Initiated(_) | Self::ValidationPassed(_) => true,
            Self::New | Self::AntwortGesendet { .. } | Self::Active(_) | Self::Rejected { .. } => {
                false
            }
        }
    }
}

impl SupplierChangeState {
    /// Stable string label for the current variant.
    ///
    /// Used in read models and structured log output without deserializing
    /// the full enum.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Initiated(_) => "Initiated",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AntwortGesendet { .. } => "AntwortGesendet",
            Self::Active(_) => "Active",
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

    /// Return `Some(&InitiatedData)` when the process has been initiated,
    /// or `None` when it is still `New` or `Rejected`.
    #[must_use]
    pub fn initiated_data(&self) -> Option<&InitiatedData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.initiated_data(),
            Self::Initiated(d) | Self::ValidationPassed(d) | Self::Active(d) => Some(d),
            Self::AntwortGesendet { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE supplier-change workflow.
///
/// **All domain values must be pre-extracted by the transport layer** before
/// constructing a command. `Workflow::handle()` is pure — no I/O, no EDIFACT
/// parsing, no external calls. See the crate-level doc for a construction
/// example.
#[derive(Clone)]
// `ReceiveUtilmd` is far larger than the other variants — it carries every
// `SG4` fact the trees branch on, and boxing it would put an allocation on the
// hot ingest path for no benefit: a command is constructed once, moved once and
// dropped.
pub enum SupplierChangeCommand {
    /// Queue the 55038s owed by the confirmed Anmeldung.
    SendAufhebungen,
    /// Inbound UTILMD accepted from the AS4 layer. Domain fields extracted and
    /// validation performed by the caller before constructing this command.
    ReceiveUtilmd {
        /// BDEW Prüfidentifikator.
        pid: Pruefidentifikator,
        /// GLN of the message sender (nLF).
        sender: MarktpartnerCode,
        /// GLN of the message receiver (NB).
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// EDIFACT document date (YYYYMMDD).
        document_date: String,
        /// Process-specific date (e.g. Lieferbeginn-Datum, DTM 163), `YYYYMMDD`.
        process_date: String,
        /// The original 55001 fixed supply term, when the LFN states one.
        fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
        /// Bilanzierungsgebiet EIC, from the UTILMD `SG10 CCI+Z20` — „Bilanzierungsgebiet,
        /// in dem die Marktlokation liegt" (MIG Strom Nr 00123). The value is DE 7037
        /// itself and the characteristic has no `CAV`.
        ///
        /// Used by `processd` NB check 4 (bilanzierungsgebiet consistency).
        /// `None` when the message does not state it.
        ///
        /// Propagated verbatim into the `ProcessInitiated` outbox message so that
        /// `processd` can use it directly without a `marktd` fallback round-trip.
        bilanzierungsgebiet: Option<String>,
        /// The Bilanzkreis the Anmeldung registers into — the Produktpaket's
        /// `SG8 SEQ+Z79` / `PIA+5+9991000002082:Z11` / `SG10 CAV+ZV4`
        /// (UTILMD AHB Strom 2.2 Kap. 5.3). processd checks it against the
        /// Zuordnungsermächtigungen on file (`E_0622` Prüfschritt 60).
        bilanzkreis: Option<String>,
        /// Bilanzierungsmethode extracted from UTILMD `TM+EM` segment.
        ///
        /// `"SLP"` | `"RLM"` | `"IMS"` — maps to BO4E `Bilanzierungsmethode`.
        /// Populated from TM+EM qualifier: Z01=SLP, Z02=RLM, Z04=IMS.
        /// Used by `marktd` to update `malo.bilanzierungsmethode` on receipt of
        /// `de.mako.engine.process.initiated`.
        bilanzierungsmethode: Option<String>,
        /// Gas GaBi RLM Fallgruppe from UTILMD `TM+Z10` segment.
        ///
        /// Only set for Gas RLM MaLos. Populated from TM qualifier Z10 + category code.
        /// Stored in `marktd` `malo.fallgruppe` for Gas GaBi MMM billing.
        fallgruppe: Option<String>,
        /// SG4 STS Transaktionsgrund (DE9013, category 7) — e.g. `E01`
        /// Ein-/Auszug (Umzug), `E03` Lieferantenwechsel, `Z33`, `E06`.
        ///
        /// Drives the `mako-pruefung` date-plausibility rules: GPKE permits a
        /// retroactive Lieferbeginn for Ein-/Auszug but not for a regular
        /// Wechsel. Propagated into the `ProcessInitiated` outbox payload.
        transaktionsgrund: Option<String>,
        /// SG4 `STS+7` DE 9013 **element 3** — the Transaktionsgrundergänzung.
        ///
        /// It is a *different composite* from the Anmeldegrund in element 2, not
        /// a second `STS+7` segment: `STS+7++E03:ZW3` carries both, so this is
        /// the raw Ergänzung rather than anything derived from element 2.
        ///
        /// The element holds **two disjoint code spaces** and the
        /// Prüfidentifikator decides which one applies (UTILMD AHB Strom 2.2):
        ///
        /// - the *object* — `ZW4` verbrauchende, `ZW3` erzeugende, `ZW5`
        ///   Tranche, `ZAP` ruhende Marktlokation — which `processd` maps onto
        ///   `mako_pruefung::Marktlokationsart`, deciding which of `E_0622`'s
        ///   two code spaces answers;
        /// - the *Geschäftsvorfall* — `ZW0`/`ZW1`/`ZW2` on 55077/55078, which
        ///   `E_0622` Prüfschritte 300/310 branch on and which makes the `SG8`
        ///   Tranchengröße mandatory on Geschäftsvorfall 3.
        transaktionsgrund_ergaenzung: Option<String>,
        /// SG10 `CCI+Z22` DE 7037 — the Veräußerungsform of an erzeugende
        /// Marktlokation (`Z90` Einspeise-/Ausfallvergütung, `Z91` Marktprämie,
        /// `Z92` sonstige Direktvermarktung, `Z94` KWKG-Vergütung).
        ///
        /// One of the two facts `E_0622` Prüfschritte 400–830 choose the
        /// Vorlauffrist from; the other (the *bestehende* Veräußerungsform) is
        /// the NB's own register.
        veraeusserungsform: Option<String>,
        /// `SG8` **Tranchengröße** as a percentage — Produkt-Code
        /// `9991000002090` with the Produkteigenschaft „prozentuale Aufteilung".
        ///
        /// Muss on a Geschäftsvorfall 3 (`STS+7++xxx+ZW2`), which is the
        /// Anmeldung that forms a new Tranche, and the share `E_0623`
        /// Prüfschritte 510–530 measure the freed Tranchen against. Verbatim
        /// off the wire: the Aufteilungsfaktor and Technische-Ressourcen forms
        /// of the same product are not percentages and arrive as `None`.
        tranchengroesse_prozent: Option<String>,
        /// `SG4 IDE+24` DE 7402 — the sender's **Vorgangsnummer** for this
        /// Anmeldung.
        ///
        /// Carried through because the NB's own Meldepflicht needs it: UTILMD
        /// AHB Strom Kap. 8.11 marks `SG6 RFF+TN` „Referenz Vorgangsnummer (aus
        /// Anfragenachricht)" **Muss** on PID 55036, and that reference is the
        /// only thing tying the Information über existierende Zuordnung to the
        /// Anmeldung that triggered it.
        vorgangsnummer: Option<String>,
        /// `SG8 SEQ+Z79` DE 1050 — the Produktpaket-ID the Anmeldung offers.
        ///
        /// Echoed by the Bestätigung in `SG6 RFF+Z60`, where the AHB marks it
        /// Muss. `None` on an Anwendungsfall that carries no Produktpaket.
        produktpaket_id: Option<String>,
        /// `SG12 NAD+Z09` — the Letztverbraucher the LFN named in its Anmeldung.
        ///
        /// Carried through because the NB copies it into the Anfrage zur
        /// Beendigung der Zuordnung: UTILMD AHB Strom Bedingung `[279]` marks
        /// `SG12 NAD+Z09` **Muss** on a 55010 whose Ergänzung is `ZW4`/`ZAP`,
        /// and `[572]` says it is „der Kundenname aus der Anmeldung Lieferant
        /// neu". It is the fact `E_0624` Prüfschritt 30 tells an Einzug from a
        /// Wechsel by — without it that whole arm of the LFA's tree escalates.
        kunde_name: Option<String>,
        /// `NAD` DE 3045 alongside it — `Z01` Personenname, `Z02`
        /// Firmenbezeichnung. Without it the five DE 3036 components cannot be
        /// read back into a person or a company.
        kunde_namensformat: Option<String>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if `msg.validate()` returned a report with no errors.
        validation_passed: bool,
        /// Human-readable validation issue strings for the `Rejected` event.
        validation_errors: Vec<String>,
    },
    /// Send the outbound UTILMD business response to the counterparty.
    ///
    /// The workflow derives the correct response PID from the anfrage PID and
    /// the `accepted` flag:
    /// - 55001 (Anmeldung / Lieferbeginn) → 55002 (accepted) / 55003 (rejected)
    /// - 55004 (Abmeldung / Lieferende)   → 55005 (accepted) / 55006 (rejected)
    /// - 55077 (Anmeldung erz. MaLo)      → 55078 (accepted) / 55080 (rejected)
    ///
    /// The answer window is a **wall-clock instant on the first Werktag after
    /// the Übertragungstag**, not a duration: 11:00 Uhr for a Lieferbeginn
    /// (55001 / 55077), 06:00 Uhr for an Abmeldung (55004) — BK6-24-174 GPKE
    /// Teil 2, SD Lieferbeginn Nr. 5/6 and SD Lieferende von LF an NB Nr. 2/3.
    /// [`mako_fristen::antwort::antwort_deadline`] resolves it.
    ///
    /// # Further messages the Bestätigung owes
    ///
    /// A confirmed Anmeldung freezes each displaced future assignment.
    SendAntwort {
        /// The NB's answer: the resolved EBD Antwortcode and its cluster.
        ///
        /// `SG4 STS+E01` is Muss on every Antwortnachricht and the AHB
        /// restricts the code to the named tree's cluster, so the answer is a
        /// code — not a boolean with a free-text reason. The Bestätigung of a
        /// Lieferbeginn is `A51` / `A58` out of `E_0623`, the Ablehnung one of
        /// `E_0622`'s; Gas answers out of `G_0011` / `G_0012`.
        antwort: crate::LfAntwort,
        /// The dated LFZ assignments identified by the NB on confirmation.
        displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
        /// Additional protocol messages committed with a positive decision.
        obligations: Vec<PendingOutbox>,
        /// **Fall b** — the Zuordnungsende the Altlieferant answered with, when
        /// it is *earlier* than the Zuordnungsbeginn this Bestätigung confirms
        /// (`E_0624` `A34`, „teilt sein Lieferendedatum in der Antwort mit"),
        /// `YYYYMMDD`.
        ///
        /// Not a segment of the 55002: it is a fact about the days between the
        /// two dates, which no supplier covers, and § 38 Abs. 1 EnWG attaches
        /// to that interval. It rides the `ProcessCompleted` notification the
        /// Bestätigung queues ([`ANMELDUNG_ANTWORT_PIDS`]), where marktd's
        /// supply projection reads it beside the Zuordnungsbeginn.
        ///
        /// `None` on every other answer, which is the ordinary case: the LFA
        /// releases the Marktlokation exactly at the Zuordnungsbeginn and there
        /// is no gap.
        lfa_lieferende: Option<String>,
    },
    /// Mark the supply relationship as active after all checks pass.
    Activate,
    /// A registered deadline fired and was dispatched by the scheduler.
    ///
    /// The workflow records a `DeadlineExpired` event and transitions to
    /// `Rejected` unless the process has already reached a terminal state
    /// (`Active` or `Rejected`), in which case this command is a no-op.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
    /// Received a GPKE IFTSTA Vollzugsmeldung or Statusmeldung (PIDs 21024–21028, 21033).
    ///
    /// Constructed by the IFTSTA adapter in `makod` when an inbound AS4
    /// IFTSTA message with a GPKE-domain PID arrives, or via the
    /// `"gpke.vollzugsmeldung.empfangen"` REST command.
    ReceiveVollzugsmeldung {
        /// IFTSTA Prüfidentifikator (21024–21028 or 21033).
        pid: Pruefidentifikator,
        /// Sender party code (GLN).
        sender: MarktpartnerCode,
        /// Receiver party code (GLN).
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// Whether the IFTSTA message passed AHB validation.
        validation_passed: bool,
        /// Validation errors collected by the AHB validator.
        validation_errors: Vec<String>,
    },
}

impl CommandPayload for SupplierChangeCommand {}

// ── Response PID derivation ───────────────────────────────────────────────────

/// The answers to an Anmeldung — Bestätigung 55002 / 55078, Ablehnung 55003 /
/// 55080 — each of which queues a `ProcessCompleted` notification beside its
/// UTILMD.
///
/// The NB's supply projection (marktd) moves the announced supplier on it:
/// the Bestätigung makes it the supplier of record, the Ablehnung withdraws the
/// announcement. On a Bestätigung in **Fall b** — GPKE Teil 2 Kap. 2.1.2 Nr. 4
/// (S. 21): „der LFA bestätigt die Anfrage zu einem Zuordnungsende, das vor dem
/// Zuordnungsbeginn des LFN liegt", answered with `E_0624` `A34`, under which
/// the LFA ends supply and states its Lieferendedatum in the answer (EBD 4.3
/// Kap. 6.6.3, S. 82) — the notification also carries that
/// Lieferende as `lfa_lieferende`: the days up to the Zuordnungsbeginn are
/// supplied by nobody, and marktd announces them as the § 38 Abs. 1 EnWG gap.
pub const ANMELDUNG_ANTWORT_PIDS: &[u32] = &[55_002, 55_003, 55_078, 55_080];

/// The answers to an Abmeldung — Bestätigung 55005, Ablehnung 55006 — each of
/// which queues a `ProcessCompleted` beside its UTILMD, naming the Lieferant
/// that sent the Abmeldung as `old_supplier`.
///
/// On the 55005 the NB's supply projection (marktd) ends that Lieferant's
/// assignment at the Lieferende the Abmeldung asked for and announces the § 38
/// Abs. 1 EnWG gap when no successor covers the days after it; the Ablehnung
/// moves nothing and carries the code a reader of the process wants.
pub const ABMELDUNG_ANTWORT_PIDS: &[u32] = &[55_005, 55_006];

/// Derive the outbound UTILMD response PID from the inbound ANFRAGE PID.
///
/// | Anfrage | Anwendungsfall | accepted=true | accepted=false |
/// |---------|----------------|---------------|----------------|
/// | 55001   | Anmeldung verb. MaLo | 55002   | 55003          |
/// | 55004   | Abmeldung            | 55005   | 55006          |
/// | 55077   | Anmeldung erz. MaLo  | 55078   | 55080          |
///
/// The UTILMD AHB Strom lays each Anwendungsfall out as a **triple** of adjacent
/// PID columns — `(Anfrage, Bestätigung, Ablehnung)` with the header reading
/// `LF an NB / NB an LF / NB an LF` — so the response is `anfrage + 1` to accept
/// and `anfrage + 2` to reject. Verified against AHB Strom 2.1 Kap. 55001/Kap. 55004 and
/// 2.2; `pid-reference.md` carries the same mapping.
///
/// Note: PID 55079 does not exist in BDEW UTILMD AHB Strom (no such PID
/// assigned), which is why 55077 rejects with 55080.
pub(crate) fn response_pid_for(anfrage_pid: u32, accepted: bool) -> Option<Pruefidentifikator> {
    let code: u32 = match anfrage_pid {
        55001 => {
            if accepted {
                55002 // Bestätigung Anmeldung verb. MaLo (NB an LF)
            } else {
                55003 // Ablehnung Anmeldung verb. MaLo (NB an LF)
            }
        }
        55004 => {
            if accepted {
                55005 // Bestätigung Abmeldung (NB an LF)
            } else {
                55006 // Ablehnung Abmeldung (NB an LF)
            }
        }
        55016 => {
            if accepted {
                55017 // Bestätigung Kündigung (LFA → LFN)
            } else {
                55018 // Ablehnung Kündigung (LFA → LFN)
            }
        }
        55077 => {
            if accepted {
                55078 // Bestätigung Anmeldung erz. MaLo (NB → LFN)
            } else {
                55080 // Ablehnung Anmeldung erz. MaLo (NB → LFN); 55079 is unassigned
            }
        }
        _ => return None,
    };
    Pruefidentifikator::new(code).ok()
}

// ── Deadline label constants ──────────────────────────────────────────────────

/// Deadline label for the **business answer window** the NB owes on an inbound
/// Anfrage.
///
/// The window is per-Prüfidentifikator and is a wall-clock instant on the first
/// Werktag after the Übertragungstag — 11:00 Uhr for a Lieferbeginn, 06:00 Uhr
/// for an Abmeldung (BK6-24-174 GPKE Teil 2). It is **not** 24 wall-clock
/// hours: that number is in no Festlegung and it is wrong in both directions,
/// firing on a Saturday for a Friday Anmeldung and reporting a Tuesday-morning
/// Frist as still running until Tuesday night.
///
/// It is also **not** the APERAK *sending* deadline (45 min, Sonntag 12:00 for a Saturday arrival, per
/// APERAK AHB 1.1 Kap. 2.4.1 — see `mako_fristen::APERAK_STROM_WINDOW_LABEL`),
/// which runs beside it on the same message.
///
/// Register the deadline immediately after `ReceiveUtilmd` is processed:
/// ```rust,ignore
/// let due = mako_fristen::antwort::antwort_deadline(pid, received).expect("published");
/// let deadline = Deadline::new(process.stream_id().clone(), ..., GPKE_PROCESS_RESPONSE_LABEL, due);
/// deadline_store.register(&deadline).await?;
/// ```
///
/// The scheduler fires `on_deadline` → `SupplierChangeCommand::TimeoutExpired`
/// when the window lapses.
pub const GPKE_PROCESS_RESPONSE_LABEL: &str = "gpke-antwortfrist";

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Lieferbeginn Strom (PID 55001) workflow.
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<GpkeSupplierChangeWorkflow>(
///     tenant_id,
///     WorkflowId::new("gpke-supplier-change", "FV2025-10-01"),
/// );
/// ```
pub struct GpkeSupplierChangeWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the NB still owes its UTILMD Bestätigung
/// or Ablehnung (`Initiated`, `ValidationPassed`).
fn window_open(label: &str, state: &SupplierChangeState) -> bool {
    if label == AUFHEBUNG_LABEL {
        return !matches!(state, SupplierChangeState::FristAbgelaufen { label: elapsed, .. } if elapsed == label)
            && state
                .initiated_data()
                .and_then(|d| d.displacements.as_ref())
                .is_some_and(|d| !d.assignments.is_empty());
    }
    label == GPKE_PROCESS_RESPONSE_LABEL
        && matches!(
            state,
            SupplierChangeState::Initiated(_) | SupplierChangeState::ValidationPassed(_)
        )
}

impl Workflow for GpkeSupplierChangeWorkflow {
    type State = SupplierChangeState;
    type Event = SupplierChangeEvent;
    type Command = SupplierChangeCommand;

    const DEADLINE_LABELS: &'static [&'static str] =
        &[GPKE_PROCESS_RESPONSE_LABEL, AUFHEBUNG_LABEL];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    /// Deadline compensation for GPKE regulatory timeouts.
    ///
    /// | Label | State guard | Command emitted | BNetzA rule |
    /// |---|---|---|---|
    /// | [`GPKE_PROCESS_RESPONSE_LABEL`] | `Initiated` or `ValidationPassed` | `TimeoutExpired` → `FristAbgelaufen` | BK6-24-174 GPKE Teil 2 — the per-PID Antwortfrist |
    ///
    /// Every other state absorbs a late-firing deadline as a no-op: once the
    /// UTILMD answer is out the window is discharged.
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| SupplierChangeCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            SupplierChangeState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            SupplierChangeEvent::Initiated {
                location_id,
                new_supplier,
                grid_operator,
                document_date,
                process_date,
                fixed_term,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                tranchengroesse_prozent,
                pruefidentifikator,
                message_ref,
                vorgangsnummer,
                produktpaket_id,
                ..
            } => SupplierChangeState::Initiated(InitiatedData {
                displacements: None,
                location_id: location_id.clone(),
                new_supplier: new_supplier.clone(),
                grid_operator: grid_operator.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                fixed_term: fixed_term.clone(),
                lfa_lieferende: None,
                transaktionsgrund: transaktionsgrund.clone(),
                transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
                tranchengroesse_prozent: tranchengroesse_prozent.clone(),
                pruefidentifikator: *pruefidentifikator,
                vorgangsnummer: vorgangsnummer.clone(),
                produktpaket_id: produktpaket_id.clone(),
                message_ref: message_ref.clone(),
            }),
            SupplierChangeEvent::ValidationPassed { .. } => {
                // Transition to ValidationPassed, carrying forward InitiatedData.
                match state {
                    SupplierChangeState::Initiated(data) => {
                        SupplierChangeState::ValidationPassed(data)
                    }
                    other => other, // defensive: no-op on unexpected state
                }
            }
            SupplierChangeEvent::AufhebungGesendet(sent) => {
                let clear = |data: &mut InitiatedData| {
                    if let Some(d) = data.displacements.as_mut() {
                        d.assignments.retain(|assignment| assignment != sent);
                    }
                };
                match state {
                    SupplierChangeState::AntwortGesendet {
                        mut data,
                        response_pid,
                    } => {
                        clear(&mut data);
                        SupplierChangeState::AntwortGesendet { data, response_pid }
                    }
                    SupplierChangeState::Active(mut data) => {
                        clear(&mut data);
                        SupplierChangeState::Active(data)
                    }
                    other => other,
                }
            }
            SupplierChangeEvent::AntwortGesendet {
                displacements,
                accepted,
                response_pid,
                lfa_lieferende,
                ..
            } => {
                if *accepted {
                    match state {
                        SupplierChangeState::ValidationPassed(mut data) => {
                            data.lfa_lieferende.clone_from(lfa_lieferende);
                            data.displacements.clone_from(displacements);
                            SupplierChangeState::AntwortGesendet {
                                response_pid: *response_pid,
                                data,
                            }
                        }
                        other => other,
                    }
                } else {
                    SupplierChangeState::Rejected {
                        reason: "Anfrage abgelehnt".to_owned(),
                    }
                }
            }
            SupplierChangeEvent::Activated => match state {
                SupplierChangeState::AntwortGesendet { data, .. } => {
                    SupplierChangeState::Active(data)
                }
                other => other,
            },
            SupplierChangeEvent::Rejected { reason } => SupplierChangeState::Rejected {
                reason: reason.clone(),
            },
            SupplierChangeEvent::DeadlineExpired { label, .. } => match state {
                SupplierChangeState::Initiated(_) | SupplierChangeState::ValidationPassed(_) => {
                    SupplierChangeState::FristAbgelaufen {
                        label: label.to_string(),
                        offen: Box::new(state),
                    }
                }
                other => other,
            },

            // Informational GPKE Vollzugsmeldung/Statusmeldung — no state change.
            SupplierChangeEvent::VollzugsmeldungReceived { .. } => state,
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
            SupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender,
                receiver,
                location_id,
                document_date,
                process_date,
                fixed_term,
                bilanzierungsgebiet,
                bilanzkreis,
                bilanzierungsmethode,
                fallgruppe,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                veraeusserungsform,
                tranchengroesse_prozent,
                vorgangsnummer,
                produktpaket_id,
                kunde_name,
                kunde_namensformat,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, SupplierChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                // PID guard — accepts only inbound ANFRAGE PIDs per UTILMD AHB S2.1/S2.2.
                // Response PIDs 55002/55003, 55005/55006 are outbound; they are derived
                // internally by response_pid_for() and stored in AntwortGesendet events.
                // ORDERS Sperrung (17115/17116/17117) is routed to GpkeSperrungWorkflow.
                // PID 55555 is "Anfrage Daten der individuellen Bestellung" (GPKE Teil 4).
                //
                // PIDs 55007–55009 (NB-seitiges Lieferende, NB→LF) are routed to
                // GpkeLfAbmeldungWorkflow (lf_abmeldung module) — NOT this workflow.
                // DO NOT add 55007–55009 to UTILMD_PIDS here.
                if !UTILMD_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an inbound ANFRAGE PID (55001, 55004 or 55077), \
                         got {pid}. Response PIDs (55002/55003, 55005/55006) \
                         are outbound only. ORDERS Sperrung (17115/17116/17117) \
                         routes to GpkeSperrungWorkflow.",
                    )));
                }
                if validation_passed && let Some(term) = &fixed_term {
                    let fmt = time::macros::format_description!("[year][month][day]");
                    let start = time::Date::parse(&process_date, fmt).ok();
                    let end = time::Date::parse(&term.end, fmt).ok();
                    if pid.as_u32() != 55_001
                        || !matches!(term.reason.as_str(), "E01" | "E03")
                        || start.zip(end).is_none_or(|(start, end)| start >= end)
                    {
                        return Err(WorkflowError::rejected(
                            "the bounded 55001 requires a later exclusive end and an E01 or E03 reason",
                        ));
                    }
                }
                let mut events = vec![SupplierChangeEvent::Initiated {
                    location_id: location_id.clone(),
                    new_supplier: sender.clone(),
                    grid_operator: receiver.clone(),
                    document_date,
                    process_date: process_date.clone(),
                    fixed_term: fixed_term.clone(),
                    transaktionsgrund: transaktionsgrund.clone(),
                    transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
                    tranchengroesse_prozent: tranchengroesse_prozent.clone(),
                    message_ref: message_ref.clone(),
                    vorgangsnummer: vorgangsnummer.clone().unwrap_or_default(),
                    produktpaket_id: produktpaket_id.clone(),
                    pruefidentifikator: pid,
                }];
                if validation_passed {
                    events.push(SupplierChangeEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                } else {
                    events.push(SupplierChangeEvent::Rejected {
                        reason: validation_errors.join("; "),
                    });
                }

                // Notify the NB ERP that a new Lieferbeginn/Lieferende/Kündigung
                // Anfrage has arrived and is awaiting the NB decision.
                // The OutboxErpWorker delivers this as a CloudEvent
                // (`de.mako.engine.process.initiated`) to the configured ERP webhook URL
                // so the ERP can review and then call
                // `gpke.lieferbeginn.bestaetigen` / `gpke.lieferbeginn.ablehnen`
                // via the command API.
                //
                // Only emitted when validation passed — rejected interchanges do
                // not require any NB action.
                let outbox = if validation_passed {
                    vec![
                        PendingOutbox::new(
                            "ProcessInitiated",
                            receiver.as_str(),
                            serde_json::json!({
                                "pid":                   pid.as_u32(),
                                "malo_id":               location_id.as_str(),
                                "new_supplier":          sender.as_str(),
                                "grid_operator":         receiver.as_str(),
                                "process_date":          process_date,
                                "fixed_term":            fixed_term,
                                // bilanzierungsgebiet is consumed by processd NB check 4.
                                // Populated by the makod adapter from `CCI+Z20`.
                                "bilanzierungsgebiet":   bilanzierungsgebiet,
                                // The Bilanzkreis E_0622 Prüfschritt 60 holds
                                // against the Zuordnungsermächtigungen.
                                "bilanzkreis":           bilanzkreis,
                                // bilanzierungsmethode and fallgruppe are consumed by
                                // marktd to update malo columns.
                                "bilanzierungsmethode":  bilanzierungsmethode,
                                "fallgruppe":            fallgruppe,
                                // SG4 STS Transaktionsgrund — consumed by processd
                                // `mako-pruefung` (date-plausibility rules).
                                "transaktionsgrund":     transaktionsgrund,
                                // SG4 STS+7 DE 9013 element 3 and SG10 CCI+Z22
                                // DE 7037 — `processd` derives the Marktlokationsart
                                // and the angemeldete Veräußerungsform from them,
                                // which together pick one of E_0622's six published
                                // Vorlauffristen.
                                "transaktionsgrund_ergaenzung": transaktionsgrund_ergaenzung,
                                "veraeusserungsform":    veraeusserungsform,
                                // `SG8` Produkt-Code 9991000002090 — the share
                                // the LFN registers. `E_0623` Prüfschritt 520
                                // measures the freed Tranchen against it, and
                                // there is no safe default for it.
                                "tranchengroesse_prozent": tranchengroesse_prozent,
                                // `SG4 IDE+24` DE 7402 — what `SG6 RFF+TN` on
                                // the NB's 55036 Meldepflicht must echo.
                                "vorgangsnummer":        vorgangsnummer,
                                // `SG12 NAD+Z09` — what the NB's own 55010 must
                                // carry (Bedingung [279]/[572]).
                                "kunde_name":            kunde_name,
                                "kunde_namensformat":    kunde_namensformat,
                            }),
                        )
                        // Caused by ValidationPassed (index 1), not Initiated (index 0),
                        // so the ERP event correlates to the event that confirms the
                        // message was parseable and process-able.
                        .caused_by(1),
                        // APERAK BGM+312 (Anerkennungsmeldung) — mandatory per
                        // APERAK AHB 1.1 Kap. 2.4: both Anerkennung and rejection must always
                        // be sent for Strom (unlike Gas, where silence = acceptance).
                        // Frist (UTILMD/ORDERS): 45 Min (APERAK AHB 1.1 Kap. 2.4.1).
                        // Saturday UTILMD/ORDERS: Sonntag 12 Uhr; other: nächster Werktag 12 Uhr.
                        PendingOutbox::aperak_anerkennung(
                            receiver.as_str(),
                            sender.as_str(),
                            message_ref.as_str(),
                        )
                        .caused_by(1),
                    ]
                } else {
                    // AHB validation failed — emit APERAK BGM+313
                    // (Verarbeitbarkeitsfehlermeldung) back to the new supplier.
                    // APERAK AHB 1.1 Kap. 2.1.1: mandatory rejection APERAK on validation failure.
                    // Caused by Initiated (index 0) — no ValidationPassed event in this path.
                    vec![
                        PendingOutbox::aperak_fehler(
                            receiver.as_str(),
                            sender.as_str(),
                            message_ref.as_str(),
                            mako_engine::erc::codes::Z29,
                            validation_errors.join("; "),
                        )
                        .caused_by(0),
                    ]
                };

                // The APERAK's delivery window is the ingest door's, derived
                // from the message (APERAK AHB 1.1 Kap. 2.4.1).
                Ok(WorkflowOutput::with_outbox(events, outbox))
            }

            // Fall b (`lfa_lieferende`) is not a segment of the 55002 and has
            // no place in the UTILMD payload: it rides the `ProcessCompleted`
            // notification — see the command.
            SupplierChangeCommand::SendAntwort {
                antwort,
                obligations,
                displacements,
                lfa_lieferende,
            } => {
                let accepted = antwort.zustimmung;
                let data = match state {
                    SupplierChangeState::ValidationPassed(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "ValidationPassed",
                            state.label(),
                        ));
                    }
                };
                let response_pid = response_pid_for(data.pruefidentifikator.as_u32(), accepted);
                if displacements.is_some()
                    && !(accepted && matches!(data.pruefidentifikator.as_u32(), 55_001 | 55_077))
                {
                    return Err(WorkflowError::rejected(
                        "only a confirmed Anmeldung can displace an LFZ",
                    ));
                }
                let events = vec![SupplierChangeEvent::AntwortGesendet {
                    displacements: displacements.clone(),
                    tranche: antwort.tranche.clone(),
                    confirmation_digest: (accepted && obligations.is_empty())
                        .then(|| confirmation_digest(&antwort, lfa_lieferende.as_deref()))
                        .transpose()?,
                    response_pid,
                    accepted,
                    reason: antwort.bemerkung.clone(),
                    lfa_lieferende: lfa_lieferende.clone(),
                }];

                // Always enqueue the UTILMD response back to the new supplier
                // (55002/55003/55005/55006/55078/55080).
                let mut outbox: Vec<PendingOutbox> = vec![];
                if let Some(rpid) = response_pid {
                    // The Bestätigung and the Ablehnung of one Anfrage are
                    // different Anwendungsfälle, not one message with a
                    // different code: an Ablehnung's Prüfschablone admits no
                    // Lokation, no date and no Produktpaket, and sending them
                    // anyway is eleven `NOT-PERMITTED` findings at the LFN.
                    let form = crate::AntwortForm::of(rpid.as_u32());
                    let lokationsdaten = form.is_some_and(|f| f.lokationsdaten);
                    let mut payload = mako_engine::payload::UtilmdPayload {
                        pid: rpid.as_u32(),
                        sender: data.grid_operator.as_str().to_owned(),
                        receiver: Some(data.new_supplier.as_str().to_owned()),
                        // `SG4 STS+E01++<code>:<ebd>` — Muss on every
                        // Antwortnachricht. Without it the renderer emits a
                        // well-formed UTILMD that states no Grund at all.
                        antwort_code: Some(antwort.antwort_code.clone()),
                        antwort_codeliste: antwort.ebd.clone(),
                        // `SG6 RFF+TN` — Muss on every Antwortnachricht: the
                        // answer's own `IDE+24` is a fresh number, so this is
                        // the only thing that ties it to the Anfrage.
                        referenz_vorgangsnummer: Some(data.vorgangsnummer.clone()),
                        // `SG4 DTM` — the renderer drops it where the column
                        // lists no place for the qualifier this PID rides
                        // (every Ablehnung), so it is stated unconditionally
                        // rather than gated by a second copy of that table.
                        process_date: Some(data.process_date.clone()),
                        // `SG4 STS+7` — the Anfrage's Transaktionsgrund. Its
                        // Ergänzung is decided below, per Anwendungsfall.
                        transaktionsgrund: data.transaktionsgrund.clone(),
                        // `FTX+ACB` — the Erläuterung the catch-all codes
                        // require and every Ablehnung benefits from.
                        bemerkung: antwort.bemerkung.clone(),
                        // `BGM` DE 1001 — `E02` on the Abmeldungs-Antworten.
                        document_code: Some(form.map_or("E01", |f| f.document_code).to_owned()),
                        ..Default::default()
                    };
                    // `SG4 STS+7` DE 9013 element 3. Three cases, and only one
                    // of them is the NB's own judgement:
                    //   • 55002 — the NB classifies the Marktlokation
                    //     (`ZW6` pauschal / `ZW7` gemessen / `ZAP` ruhend);
                    //   • 55003 / 55080 — the column fixes one code;
                    //   • 55078 — the erzeugende Anmeldung's own `ZW0`/`ZW1`/
                    //     `ZW2` is echoed, because it says what kind of
                    //     Erzeugung it is and that has not changed;
                    //   • 55005 / 55006 — the column admits none at all.
                    let ergaenzung = match form {
                        // The NB's classification, and it follows the data the
                        // answer actually carries: naming the Messlokationen
                        // *is* saying the Marktlokation is gemessen, and naming
                        // none is saying it is not. An explicit `malo_art`
                        // overrides — `ZAP` „Ruhende Marktlokation" has no
                        // other spelling.
                        Some(f) if f.klassifiziert_malo => {
                            Some(antwort.malo_art.clone().unwrap_or_else(|| {
                                if antwort.messlokationen.is_empty() {
                                    PAUSCHALE_MALO.to_owned()
                                } else {
                                    GEMESSENE_MALO.to_owned()
                                }
                            }))
                        }
                        Some(f) => f.ergaenzung.map(ToOwned::to_owned).or_else(|| {
                            f.lokationsdaten
                                .then(|| data.transaktionsgrund_ergaenzung.clone())
                                .flatten()
                        }),
                        None => None,
                    };
                    payload.transaktionsgrund_ergaenzung = ergaenzung;
                    if lokationsdaten {
                        // `SG5 LOC+Z16` — the Marktlokation the NB confirms.
                        payload.malo = Some(data.location_id.as_str().to_owned());
                        payload.fixed_term.clone_from(&data.fixed_term);
                        // `SG6 RFF+Z60` — which Produktpaket-ID the NB will
                        // implement.
                        // The NB names a package only when it is implementing
                        // a different one; otherwise it is the one the
                        // Anmeldung offered.
                        payload.geplantes_produktpaket = antwort
                            .geplantes_produktpaket
                            .clone()
                            .or_else(|| data.produktpaket_id.clone());
                        // `SG5 LOC+Z17` + `SG8 SEQ+Z98`/`SEQ+ZF3` — the
                        // Messlokationen and the Messstellenbetreiber of each.
                        payload.messlokationen = antwort
                            .messlokationen
                            .iter()
                            .map(crate::AntwortMesslokation::to_payload)
                            .collect();
                        payload.malo_msb = antwort
                            .malo_msb
                            .as_ref()
                            .map(crate::ZugeordneterMsb::to_payload);
                    }
                    let needs_tranche = rpid.as_u32() == 55_078
                        && matches!(
                            data.transaktionsgrund_ergaenzung.as_deref(),
                            Some("ZW1" | "ZW2")
                        );
                    match (needs_tranche, antwort.tranche.as_deref()) {
                        (true, Some(assignment)) => {
                            let original =
                                if data.transaktionsgrund_ergaenzung.as_deref() == Some("ZW1") {
                                    &assignment.tranche.tranche_id
                                } else {
                                    &assignment.parent
                                };
                            if original != &data.location_id
                                || assignment.parent == assignment.tranche.tranche_id
                            {
                                return Err(WorkflowError::rejected(
                                    "the confirmed Tranche does not belong to this application",
                                ));
                            }
                            if data.transaktionsgrund_ergaenzung.as_deref() == Some("ZW2")
                                && let Some(requested) = data.tranchengroesse_prozent.as_deref()
                                && (assignment.tranche.basis != "ZD1"
                                    || assignment
                                        .tranche
                                        .prozent
                                        .as_deref()
                                        .and_then(crate::neuanlage::percentage_hundredths)
                                        != crate::neuanlage::percentage_hundredths(
                                            &requested.replace(',', "."),
                                        ))
                            {
                                return Err(WorkflowError::rejected(
                                    "the new Tranche share differs from the Anmeldung",
                                ));
                            }
                            let errors = assignment.tranche.maengel();
                            if !errors.is_empty() {
                                return Err(WorkflowError::rejected(errors.join(", ")));
                            }
                            payload.malo = Some(assignment.parent.as_str().to_owned());
                            payload.stammdaten = assignment.tranche.stammdaten();
                        }
                        (true, None) => {
                            return Err(WorkflowError::rejected(
                                "55078 requires the allocated Tranche and its share",
                            ));
                        }
                        (false, Some(_)) => {
                            return Err(WorkflowError::rejected("this answer carries no Tranche"));
                        }
                        (false, None) => {}
                    }
                    outbox.push(PendingOutbox::typed(data.new_supplier.as_str(), &payload));
                    if ABMELDUNG_ANTWORT_PIDS.contains(&rpid.as_u32()) {
                        // The Lieferant that sent the Abmeldung is the one
                        // whose assignment ends at `process_date`.
                        outbox.push(PendingOutbox::new(
                            "ProcessCompleted",
                            "",
                            serde_json::json!({
                                "pid":           rpid.as_u32(),
                                "malo_id":       data.location_id.as_str(),
                                "old_supplier":  data.new_supplier.as_str(),
                                "grid_operator": data.grid_operator.as_str(),
                                "process_date":  data.process_date,
                                "accepted":      accepted,
                                "outcome":       if accepted { "accepted" } else { "rejected" },
                                "antwortcode":   antwort.antwort_code,
                                "codeliste":     antwort.ebd,
                            }),
                        ));
                    }
                    if ANMELDUNG_ANTWORT_PIDS.contains(&rpid.as_u32()) {
                        // `accepted`/`outcome` are the verdict: the event type
                        // says only that the process is terminal.
                        let mut completed = serde_json::json!({
                            "pid":           rpid.as_u32(),
                            "malo_id":       data.location_id.as_str(),
                            "new_supplier":  data.new_supplier.as_str(),
                            "grid_operator": data.grid_operator.as_str(),
                            "process_date":  data.process_date,
                            "accepted":      accepted,
                            "outcome":       if accepted { "accepted" } else { "rejected" },
                            "antwortcode":   antwort.antwort_code,
                            "codeliste":     antwort.ebd,
                        });
                        if let Some(d) = &displacements {
                            completed["displaced_assignments"] = serde_json::json!(d.assignments);
                        }
                        if let Some(assignment) = &antwort.tranche {
                            completed["confirmed_tranche"] = serde_json::json!({
                                "parent": assignment.parent.as_str(),
                                "id": assignment.tranche.tranche_id.as_str(),
                                "basis": assignment.tranche.basis,
                                "percentage": assignment.tranche.prozent,
                            });
                        }
                        // Fall b, and only on a Bestätigung: an Ablehnung leaves
                        // the Altlieferant where it was, so no interval opens.
                        if accepted && let Some(ende) = lfa_lieferende.as_deref() {
                            completed["lfa_lieferende"] = serde_json::json!(ende);
                        }
                        outbox.push(PendingOutbox::new("ProcessCompleted", "", completed));
                    }
                }
                if accepted {
                    outbox.extend(obligations);
                }
                let deadlines = displacements
                    .into_iter()
                    .map(|d| mako_engine::workflow::PendingDeadline::new(AUFHEBUNG_LABEL, d.due_at))
                    .collect();
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    events, outbox, deadlines,
                ))
            }
            SupplierChangeCommand::SendAufhebungen => {
                let data = state.initiated_data().ok_or_else(|| {
                    WorkflowError::rejected("missing originating supplier confirmation")
                })?;
                let displaced = data.displacements.as_ref().ok_or_else(|| {
                    WorkflowError::rejected("the confirmation has no displaced assignments")
                })?;
                let mut out = WorkflowOutput::events(Vec::new());
                for d in &displaced.assignments {
                    let msg = crate::zuordnungsmeldung::meldung_payload(
                        crate::zuordnungsmeldung::Zuordnungsmeldung::Aufhebung,
                        &data.grid_operator,
                        &d.supplier,
                        &d.location,
                        d.tranche.then_some("Z21"),
                        crate::zuordnungsmeldung::grund::AUFHEBUNG_FRUEHERE_ANMELDUNG,
                        Some(&d.start),
                        std::slice::from_ref(&data.new_supplier),
                        None,
                    );
                    let index = out.events.len();
                    out.events
                        .push(SupplierChangeEvent::AufhebungGesendet(d.clone()));
                    out.outbox
                        .push(PendingOutbox::typed(d.supplier.as_str(), &msg).caused_by(index));
                }
                Ok(out)
            }

            SupplierChangeCommand::Activate => {
                if !matches!(state, SupplierChangeState::AntwortGesendet { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.label(),
                    ));
                }
                Ok(vec![SupplierChangeEvent::Activated].into())
            }

            SupplierChangeCommand::TimeoutExpired { deadline_id, label } => {
                // Idempotent: a state whose window is closed absorbs the event
                // without error, so a late-firing deadline does not corrupt a
                // process that answered in time.
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }

                if label.as_ref() == AUFHEBUNG_LABEL {
                    return Ok(
                        vec![SupplierChangeEvent::DeadlineExpired { deadline_id, label }].into(),
                    );
                }
                // Compensation: enqueue an AntwortfristAbgelaufen outbox entry so the
                // OutboxErpWorker notifies the ERP that the answer window
                // published for this Prüfidentifikator lapsed unanswered
                // (BK6-24-174 GPKE Teil 2).
                // The outbox entry is persisted atomically with DeadlineExpired
                // via Process::run → one WriteBatch.
                let mut outbox: Vec<PendingOutbox> = vec![];
                if let Some(data) = state.initiated_data() {
                    outbox.push(PendingOutbox::new(
                        "AntwortfristAbgelaufen",
                        data.new_supplier.as_str(),
                        serde_json::json!({
                            "pid":          data.pruefidentifikator.as_u32(),
                            "malo":         data.location_id.as_str(),
                            "new_supplier": data.new_supplier.as_str(),
                            "grid_operator": data.grid_operator.as_str(),
                            "deadline_label": label.as_ref(),
                            "deadline_id":  deadline_id,
                        }),
                    ));
                }

                let event = SupplierChangeEvent::DeadlineExpired { deadline_id, label };
                if outbox.is_empty() {
                    Ok(vec![event].into())
                } else {
                    Ok(WorkflowOutput::with_outbox(vec![event], outbox))
                }
            }

            SupplierChangeCommand::ReceiveVollzugsmeldung {
                pid,
                sender,
                receiver,
                message_ref,
                ..
            } => {
                // GPKE Vollzugsmeldungen and Statusmeldungen are informational.
                // Accept in any state (the process may be Active or Rejected
                // when a late Vollzugsmeldung arrives) and record for audit.
                Ok(vec![SupplierChangeEvent::VollzugsmeldungReceived {
                    pid,
                    sender,
                    receiver,
                    message_ref,
                }]
                .into())
            }
        }
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// Business data available once the process has been initiated.
///
/// All fields are guaranteed present once the `Initiated` event has been applied.
/// Use [`SupplierChangeRecord::details`] to access this.
#[derive(Debug, Clone)]
pub struct InitiatedDetails {
    /// EIC/MaLo supply location code.
    pub location_id: MaLo,
    /// New supplier GLN.
    pub new_supplier: MarktpartnerCode,
    /// Grid operator GLN.
    pub grid_operator: MarktpartnerCode,
    /// BDEW Prüfidentifikator (e.g. 55001).
    pub pruefidentifikator: Pruefidentifikator,
}

/// Read-model record for a single supplier-change process stream.
///
/// Starts in the `New` state (no business data yet). Once the `Initiated` event
/// is applied, [`details`][Self::details] carries the full `InitiatedDetails`.
/// Callers downstream of `Initiated` can call `details().expect("…")` or match on it.
#[derive(Debug)]
pub struct SupplierChangeRecord {
    /// Current lifecycle status label (e.g. `"Initiated"`, `"Active"`).
    pub status: &'static str,
    /// Business data populated on `Initiated`; `None` while still in `New` state.
    pub details: Option<InitiatedDetails>,
    /// Total events processed for this stream.
    pub event_count: usize,
}

impl Default for SupplierChangeRecord {
    fn default() -> Self {
        Self {
            status: "New",
            details: None,
            event_count: 0,
        }
    }
}

/// In-process read model that tracks status across all GPKE supplier-change
/// streams. Feed via [`mako_engine::projection::ProjectionRunner`].
#[derive(Debug, Default)]
pub struct SupplierChangeProjection {
    /// Map of stream ID → record.
    pub records: HashMap<String, SupplierChangeRecord>,
    /// Highest event sequence number processed.
    pub last_seq: u64,
}

impl Projection for SupplierChangeProjection {
    fn name(&self) -> &'static str {
        "SupplierChangeProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);

        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        record.event_count += 1;

        let Ok(event) = envelope.decode::<SupplierChangeEvent>() else {
            return;
        };

        match event {
            SupplierChangeEvent::Initiated {
                location_id,
                new_supplier,
                grid_operator,
                pruefidentifikator,
                ..
            } => {
                record.status = "Initiated";
                record.details = Some(InitiatedDetails {
                    location_id,
                    new_supplier,
                    grid_operator,
                    pruefidentifikator,
                });
            }
            SupplierChangeEvent::ValidationPassed { .. } => {
                record.status = "ValidationPassed";
            }
            SupplierChangeEvent::AntwortGesendet { accepted, .. } => {
                record.status = if accepted {
                    "AntwortGesendet"
                } else {
                    "Rejected"
                };
            }
            SupplierChangeEvent::Activated => {
                record.status = "Active";
            }
            SupplierChangeEvent::Rejected { .. } => {
                record.status = "Rejected";
            }
            SupplierChangeEvent::DeadlineExpired { .. } => {
                record.status = "FristAbgelaufen";
            }
            SupplierChangeEvent::AufhebungGesendet(_)
            | SupplierChangeEvent::VollzugsmeldungReceived { .. } => {
                // Informational — does not change the status label.
            }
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
    fn verlauf_states_the_aperak_queued_beside_a_rejection() {
        assert_eq!(
            SupplierChangeEvent::Rejected {
                reason: "x".to_owned(),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            })
        );
        assert_eq!(
            SupplierChangeEvent::ValidationPassed {
                message_ref: MessageRef::new("REF-1"),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            "the APERAK 312 queued beside ValidationPassed"
        );
    }

    #[test]
    fn verlauf_states_no_answer_where_none_was_queued() {
        let sent = SupplierChangeEvent::AntwortGesendet {
            displacements: None,
            tranche: None,
            confirmation_digest: None,
            response_pid: Some(Pruefidentifikator::new(55_002).unwrap()),
            accepted: true,
            reason: None,
            lfa_lieferende: None,
        };
        assert_eq!(
            sent.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55_002),
                message_ref: None,
            })
        );
        let unsent = SupplierChangeEvent::AntwortGesendet {
            displacements: None,
            tranche: None,
            confirmation_digest: None,
            response_pid: None,
            accepted: true,
            reason: None,
            lfa_lieferende: None,
        };
        assert_eq!(unsent.verlauf(), None, "no PID, no UTILMD queued");
    }

    /// The MaLo is held only while the NB's answer is owed (GPKE Teil 2
    /// Kap. 2.1.2 Prozessschritt 5/6, Kap. 2.5.1.2 Prozessschritt 2/3).
    #[test]
    fn the_malo_is_occupied_only_while_the_answer_is_owed() {
        use mako_engine::workflow::OccupiesBusinessKey as _;
        let data = InitiatedData {
            displacements: None,
            lfa_lieferende: None,
            fixed_term: None,
            location_id: MaLo::new("51238696012"),
            new_supplier: MarktpartnerCode::new("9900000000003"),
            grid_operator: MarktpartnerCode::new("9900357000004"),
            document_date: "20261001".to_owned(),
            process_date: "20261101".to_owned(),
            transaktionsgrund: None,
            pruefidentifikator: Pruefidentifikator::const_new(55_001),
            transaktionsgrund_ergaenzung: None,
            tranchengroesse_prozent: None,
            produktpaket_id: None,
            vorgangsnummer: "V1".to_owned(),
            message_ref: MessageRef::new("M1"),
        };
        for (state, occupied) in [
            (SupplierChangeState::Initiated(data.clone()), true),
            (SupplierChangeState::ValidationPassed(data.clone()), true),
            (
                SupplierChangeState::FristAbgelaufen {
                    label: "x".to_owned(),
                    offen: Box::new(SupplierChangeState::ValidationPassed(data.clone())),
                },
                true,
            ),
            (SupplierChangeState::New, false),
            (
                SupplierChangeState::AntwortGesendet {
                    data: data.clone(),
                    response_pid: Some(Pruefidentifikator::const_new(55_002)),
                },
                false,
            ),
            (SupplierChangeState::Active(data), false),
            (
                SupplierChangeState::Rejected {
                    reason: "x".to_owned(),
                },
                false,
            ),
        ] {
            assert_eq!(state.occupies_business_key(), occupied, "{}", state.label());
        }
    }

    /// The Anmeldung's Bilanzkreis reaches processd on `ProcessInitiated`:
    /// `E_0622` Prüfschritt 60 holds it against the Zuordnungsermächtigungen
    /// on file, and without it the walk has nothing to check.
    #[test]
    fn the_bilanzkreis_rides_the_process_initiated() {
        let receive = SupplierChangeCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::const_new(55_001),
            sender: MarktpartnerCode::new("9900000000003"),
            receiver: MarktpartnerCode::new("9900357000004"),
            location_id: MaLo::new("51238696012"),
            document_date: "20261001".to_owned(),
            fixed_term: None,
            process_date: "20261101".to_owned(),
            bilanzierungsgebiet: Some("11YB-TENNET----U".to_owned()),
            bilanzkreis: Some("11XBK-LF-------9".to_owned()),
            bilanzierungsmethode: None,
            fallgruppe: None,
            transaktionsgrund: Some("E03".to_owned()),
            transaktionsgrund_ergaenzung: None,
            veraeusserungsform: None,
            tranchengroesse_prozent: None,
            vorgangsnummer: None,
            produktpaket_id: Some("1".to_owned()),
            kunde_name: None,
            kunde_namensformat: None,
            message_ref: MessageRef::new("ANM-001"),
            validation_passed: true,
            validation_errors: vec![],
        };
        let out = GpkeSupplierChangeWorkflow::handle(&SupplierChangeState::default(), receive)
            .expect("Anmeldung accepted");
        let initiated = out
            .outbox
            .iter()
            .find(|o| &*o.message_type == "ProcessInitiated")
            .expect("a ProcessInitiated is queued");
        assert_eq!(initiated.payload["bilanzkreis"], "11XBK-LF-------9");
    }
}
