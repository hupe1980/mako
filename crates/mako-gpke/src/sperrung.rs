//! NB side of the Sperrprozess Strom — [`mako_engine::sperrung_nb`] under GPKE
//! Teil 2 Kap. 3.5.1–3.5.3 (BK6-24-174 Anlage 1b, S. 103–115).
//!
//! The NB answers the order and its Stornierung „spätester ÜT ist der 1. WT
//! nach dem ÜT" (Kap. 3.5.1.2 / 3.5.2.2 / 3.5.3.2 Nr. 2) and reports the
//! outcome by the 1. WT after it; [`mako_fristen::antwort`] holds the answer
//! windows. The MSB's 3-WT window on the Anfrage Sperrung 17116 is the MSB's,
//! in [`crate::sperrung_msb`].

use mako_engine::{
    sperrung_nb::{CodeRegel, SperrSparteNb},
    types::Sparte,
};

pub use crate::sperrung_lf::SperrenStrom;
pub use mako_engine::sperrung_nb::{
    ANTWORT_PIDS, Ausfuehrung, Baeume, MSB_ANTWORT_PIDS, ORDCHG_STORNIERUNG_PIDS, SPERRUNG_PIDS,
    STORNIERUNG_PID, STORNIERUNGSANTWORT_PIDS, SperrungNbCommand, SperrungNbData, SperrungNbEvent,
    SperrungNbState, StatusKopie, Treffpunkt, Vorgaben,
};

/// Stable workflow name.
pub const WORKFLOW_NAME: &str = "gpke-sperrung";

/// Deadline label of the NB's answer window on the order.
pub const ANTWORT_WINDOW_LABEL: &str = "gpke-sperrung-window";

/// Deadline label of the NB's answer window on the Stornierung.
pub const STORNIERUNG_WINDOW_LABEL: &str = "gpke-sperrung-stornierung-window";

impl SperrSparteNb for SperrenStrom {
    const SPARTE: Sparte = Sparte::Strom;
    const WORKFLOW_NAME: &'static str = WORKFLOW_NAME;
    const ANTWORT_WINDOW_LABEL: &'static str = ANTWORT_WINDOW_LABEL;
    const STORNIERUNG_WINDOW_LABEL: &'static str = STORNIERUNG_WINDOW_LABEL;

    fn regel(codeliste: &str, code: &str) -> Option<CodeRegel> {
        let code = mako_pruefung::codes::lookup(codeliste, code)?;
        Some(CodeRegel {
            zustimmung: code.ist_zustimmung()?,
            bemerkung: code.braucht_bemerkung,
        })
    }
}

/// The NB side of the Sperrprozess in the Sparte Strom.
pub type GpkeSperrungWorkflow = mako_engine::sperrung_nb::SperrungNbWorkflow<SperrenStrom>;
