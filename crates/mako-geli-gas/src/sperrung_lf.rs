//! LF side of the Sperrprozess Gas — [`mako_engine::sperrung_lf`] under the
//! BDEW-AWH Sperrprozesse Gas V1.0 (22.09.2022) Kap. 3.2–3.4, S. 5–23. GeLi Gas
//! 3.0 (BK7-24-01-009) contains no Sperrprozess.
//!
//! The NB answers „spätestens jedoch innerhalb eines WT nach Eingang des
//! Sperrauftrags" (Kap. 3.2.2 Nr. 2, S. 9; Kap. 3.3.2 Nr. 2, S. 17);
//! [`mako_fristen::antwort`] holds the number. The order may be cancelled until
//! the NB has carried it out (Kap. 3.4.1, S. 21).

use mako_engine::{sperrung_lf::SperrSparte, types::Sparte};

pub use mako_engine::sperrung_lf::{
    ExecutionStatus, IFTSTA_SPERRUNG_PID, ORDRSP_SPERRUNG_PIDS, ORDRSP_STORNO_PIDS,
    SPERRUNG_ANFRAGE_PIDS, SperrungAuftragData, SperrungLfCommand, SperrungLfEvent,
    SperrungLfState,
};

/// Stable workflow name.
pub const WORKFLOW_NAME: &str = "geli-gas-sperrung-lf";

/// Deadline label of the NB's answer window on the order.
pub const ANTWORT_WINDOW_LABEL: &str = "geli-gas-sperrung-lf-antwort";

/// The Sperrprozess in the Sparte Gas.
pub struct SperrenGas;

impl SperrSparte for SperrenGas {
    const SPARTE: Sparte = Sparte::Gas;
    const WORKFLOW_NAME: &'static str = WORKFLOW_NAME;
    const ANTWORT_WINDOW_LABEL: &'static str = ANTWORT_WINDOW_LABEL;
}

/// The LF side of the Sperrprozess in the Sparte Gas.
pub type GeliGasSperrungLfWorkflow = mako_engine::sperrung_lf::SperrungLfWorkflow<SperrenGas>;
