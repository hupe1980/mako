//! GPKE PARTIN Kommunikationsdaten workflow — master data exchange (GPKE Teil 4).
//!
//! Handles inbound PARTIN messages that exchange Strom market participant
//! communication data (Kommunikationsdaten) between LF, NB, MSB, and ÜNB.
//!
//! ## Prüfidentifikatoren handled
//!
//! | PID   | Description                            | Direction       | Domain      |
//! |-------|----------------------------------------|-----------------|-------------|
//! | 37000 | Kommunikationsdaten des LF Strom       | LF → NB/MSB     | GPKE Teil 4 |
//! | 37001 | Kommunikationsdaten des NB Strom       | NB → LF         | GPKE Teil 4 |
//! | 37002 | Kommunikationsdaten des MSB Strom      | MSB → NB · LF · ÜNB · MSB · ESA | GPKE Teil 4 |
//! | 37003 | Kommunikationsdaten des MSBN Strom     | MSBN → LF       | GPKE Teil 4 |
//! | 37004 | Kommunikationsdaten des MSBA Strom     | MSBA → LF       | GPKE Teil 4 |
//! | 37005 | Kommunikationsdaten des ÜNB Strom      | ÜNB → LF        | GPKE Teil 4 |
//! | 37006 | Kommunikationsdaten des ESA Strom      | ESA → LF/NB/MSB | GPKE Teil 4 |
//!
//! Gas PARTIN PIDs 37008–37014 are handled by `mako-geli-gas` (`geli-gas-partin`).
//! Gas party GLNs differ from Strom party GLNs; keeping them separate ensures
//! a Strom-only deployment never pollutes the PartnerStore with Gas records.
//!
//! ## Regulatory basis
//!
//! - **BDEW GPKE Teil 4** — Stamm- und Bewegungsdaten Strom
//! - **PARTIN 1.x** — EDI@Energy party information format

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    error::WorkflowError,
    types::{MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID set ───────────────────────────────────────────────────────────────────

/// Stable workflow name for the PARTIN Kommunikationsdaten workflow.
pub const WORKFLOW_NAME: &str = "gpke-partin";

/// PARTIN Prüfidentifikatoren for Strom market participants — each names the
/// role whose Kommunikationsdaten it carries (Anwendungsübersicht der
/// Prüfidentifikatoren 4.0, lfd. Nr. 25780–26040).
///
/// - 37000: Kommunikationsdaten des LF
/// - 37001: Kommunikationsdaten des NB
/// - 37002: Kommunikationsdaten des MSB
/// - 37003: Kommunikationsdaten des BKV
/// - 37004: Kommunikationsdaten des BIKO
/// - 37005: Kommunikationsdaten des ÜNB
/// - 37006: Kommunikationsdaten des ESA
///
/// Gas PARTIN PIDs (37008–37014) are owned by `mako-geli-gas` (`geli-gas-partin`).
pub const PARTIN_STROM_PIDS: &[u32] = &[37000, 37001, 37002, 37003, 37004, 37005, 37006];

/// The PARTIN a Bilanzkreisverantwortlicher receives: the NB's 37001, the
/// BIKO's 37004 and the ÜNB's 37005 (Anwendungsübersicht der
/// Prüfidentifikatoren 4.0, lfd. Nr. 25850, 25970, 26010). Its own 37003 it
/// sends.
pub const BKV_EMPFANG_PIDS: &[u32] = &[37001, 37004, 37005];

// ── Domain data ───────────────────────────────────────────────────────────────

/// Data captured when a PARTIN message is received.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct KommunikationsdatenData {
    /// BDEW Prüfidentifikator of the inbound PARTIN.
    pub pruefidentifikator: Pruefidentifikator,
    /// GLN of the sending market participant.
    pub sender: MarktpartnerCode,
    /// EDIFACT document date (YYYYMMDD).
    pub document_date: String,
    /// EDIFACT message reference.
    pub message_ref: MessageRef,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the PARTIN Kommunikationsdaten workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum KommunikationsdatenEvent {
    /// Inbound PARTIN received.
    PartinErhalten {
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the sending party.
        sender: MarktpartnerCode,
        /// Document date (YYYYMMDD).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// AHB validation passed; communication data is usable.
    ValidationPassed {
        /// Message reference of the validated PARTIN.
        message_ref: MessageRef,
    },
    /// AHB validation failed.
    ValidationFailed {
        /// Human-readable validation error summary.
        reason: String,
    },
}

impl EventPayload for KommunikationsdatenEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::PartinErhalten { .. } => "KommunikationsdatenPartinErhalten",
            Self::ValidationPassed { .. } => "KommunikationsdatenValidationPassed",
            Self::ValidationFailed { .. } => "KommunikationsdatenValidationFailed",
        }
    }

    /// The inbound PARTIN is the one message; neither validation outcome queues anything.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::PartinErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ValidationPassed { .. } | Self::ValidationFailed { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of a PARTIN Kommunikationsdaten process stream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum KommunikationsdatenState {
    /// No events yet.
    #[default]
    New,
    /// PARTIN received; awaiting validation.
    PartinErhalten(KommunikationsdatenData),
    /// Validation passed; data available (terminal).
    ValidationPassed(KommunikationsdatenData),
    /// Validation failed (terminal).
    ValidationFailed {
        /// Validation error reason.
        reason: String,
    },
}

/// A PARTIN is settled once it is validated: each message is its own
/// process, so the next one for the same key spawns rather than being fed into
/// a finished one (whose receive command refuses anything but `New`).
impl mako_engine::workflow::OccupiesBusinessKey for KommunikationsdatenState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // Received, not yet validated — never left standing by one
            // command, so read as live.
            Self::PartinErhalten(_) => true,
            Self::New | Self::ValidationPassed(_) | Self::ValidationFailed { .. } => false,
        }
    }
}

impl KommunikationsdatenState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::PartinErhalten(_) => "PartinErhalten",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::ValidationFailed { .. } => "ValidationFailed",
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the PARTIN Kommunikationsdaten workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum KommunikationsdatenCommand {
    /// Inbound PARTIN message received.
    ReceivePartin {
        /// BDEW Prüfidentifikator of the inbound PARTIN.
        pid: Pruefidentifikator,
        /// GLN of the sending party.
        sender: MarktpartnerCode,
        /// EDIFACT document date.
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if AHB validation passed.
        validation_passed: bool,
        /// Human-readable validation errors (if any).
        validation_errors: Vec<String>,
    },
}

impl CommandPayload for KommunikationsdatenCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// PARTIN Kommunikationsdaten workflow — handles inbound PARTIN for all roles.
///
/// Records inbound PARTIN messages exchanging market participant communication
/// data (AS4 endpoints, GLNs, contact addresses) between LF, NB, MSB, and ÜNB.
pub struct GpkePartinWorkflow;

impl Workflow for GpkePartinWorkflow {
    type State = KommunikationsdatenState;
    type Event = KommunikationsdatenEvent;
    type Command = KommunikationsdatenCommand;

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            KommunikationsdatenEvent::PartinErhalten {
                pruefidentifikator,
                sender,
                document_date,
                message_ref,
            } => KommunikationsdatenState::PartinErhalten(KommunikationsdatenData {
                pruefidentifikator: *pruefidentifikator,
                sender: sender.clone(),
                document_date: document_date.clone(),
                message_ref: message_ref.clone(),
            }),
            KommunikationsdatenEvent::ValidationPassed { .. } => match state {
                KommunikationsdatenState::PartinErhalten(data) => {
                    KommunikationsdatenState::ValidationPassed(data)
                }
                other => other,
            },
            KommunikationsdatenEvent::ValidationFailed { reason } => {
                KommunikationsdatenState::ValidationFailed {
                    reason: reason.clone(),
                }
            }
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            KommunikationsdatenCommand::ReceivePartin {
                pid,
                sender,
                document_date,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, KommunikationsdatenState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !PARTIN_STROM_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a Strom PARTIN PID (37000–37006); Gas PARTIN (37008–37014) is handled by mako-geli-gas",
                    )));
                }
                let mut events = vec![KommunikationsdatenEvent::PartinErhalten {
                    pruefidentifikator: pid,
                    sender,
                    document_date,
                    message_ref: message_ref.clone(),
                }];
                if validation_passed {
                    events.push(KommunikationsdatenEvent::ValidationPassed { message_ref });
                } else {
                    events.push(KommunikationsdatenEvent::ValidationFailed {
                        reason: validation_errors.join("; "),
                    });
                }
                Ok(events.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verlauf_states_the_inbound_partin() {
        let erhalten = KommunikationsdatenEvent::PartinErhalten {
            pruefidentifikator: Pruefidentifikator::new(37_000).unwrap(),
            sender: MarktpartnerCode::new("9900357000004"),
            document_date: "20260101".to_owned(),
            message_ref: MessageRef::new("PARTIN-1"),
        };
        assert_eq!(
            erhalten.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(37_000),
                message_ref: Some("PARTIN-1".to_owned()),
            })
        );
        assert_eq!(
            KommunikationsdatenEvent::ValidationPassed {
                message_ref: MessageRef::new("PARTIN-1"),
            }
            .verlauf(),
            None
        );
        assert_eq!(
            KommunikationsdatenEvent::ValidationFailed {
                reason: "x".to_owned(),
            }
            .verlauf(),
            None,
            "a failed validation queues no APERAK here"
        );
    }
}
