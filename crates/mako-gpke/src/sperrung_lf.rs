//! LF side of the Sperrprozess Strom — [`mako_engine::sperrung_lf`] under GPKE
//! Teil 2 Kap. 3.5.1–3.5.3 (BK6-24-174 Anlage 1b, S. 103–115).
//!
//! The NB answers „spätester ÜT ist der 1. WT nach dem ÜT" (Kap. 3.5.1.2 /
//! 3.5.2.2 Nr. 2); [`mako_fristen::antwort`] holds the number.

use mako_engine::{sperrung_lf::SperrSparte, types::Sparte};

pub use mako_engine::sperrung_lf::{
    ExecutionStatus, IFTSTA_SPERRUNG_PID, ORDRSP_SPERRUNG_PIDS, ORDRSP_STORNO_PIDS,
    SPERRUNG_ANFRAGE_PIDS, SperrungAuftragData, SperrungLfCommand, SperrungLfEvent,
    SperrungLfState,
};

/// Stable workflow name.
pub const WORKFLOW_NAME: &str = "gpke-sperrung-lf";

/// Deadline label of the NB's answer window on the order.
pub const ANTWORT_WINDOW_LABEL: &str = "gpke-sperrung-lf-antwort";

/// The Sperrprozess in the Sparte Strom.
pub struct SperrenStrom;

impl SperrSparte for SperrenStrom {
    const SPARTE: Sparte = Sparte::Strom;
    const WORKFLOW_NAME: &'static str = WORKFLOW_NAME;
    const ANTWORT_WINDOW_LABEL: &'static str = ANTWORT_WINDOW_LABEL;
}

/// The LF side of the Sperrprozess in the Sparte Strom.
pub type GpkeSperrungLfWorkflow = mako_engine::sperrung_lf::SperrungLfWorkflow<SperrenStrom>;
