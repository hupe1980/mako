//! NB side of the Sperrprozess Gas — [`mako_engine::sperrung_nb`] under the
//! BDEW-AWH Sperrprozesse Gas V1.0 (22.09.2022) Kap. 3.2–3.4, S. 5–23. GeLi Gas
//! 3.0 (BK7-24-01-009) contains no Sperrprozess.
//!
//! The NB answers the order (Kap. 3.2.2 Nr. 2, S. 9; Kap. 3.3.2 Nr. 2, S. 17)
//! and its Stornierung (Kap. 3.4.2 Nr. 2, S. 23) within one Werktag — the
//! numbers Strom states, so [`mako_fristen::antwort`] holds one row for both
//! Sparten. Gas acknowledges no accepted ORDERS: its APERAK is the
//! Verarbeitbarkeitsfehlermeldung alone (APERAK AHB 1.1 Kap. 2.3).

use mako_engine::{
    sperrung_nb::{CodeRegel, SperrSparteNb},
    types::Sparte,
};

pub use crate::sperrung_lf::SperrenGas;
pub use mako_engine::sperrung_nb::{
    ANTWORT_PIDS, Ausfuehrung, Baeume, MSB_ANTWORT_PIDS, ORDCHG_STORNIERUNG_PIDS, SPERRUNG_PIDS,
    STORNIERUNG_PID, STORNIERUNGSANTWORT_PIDS, SperrungNbCommand, SperrungNbData, SperrungNbEvent,
    SperrungNbState, StatusKopie, Treffpunkt, Vorgaben,
};

/// Stable workflow name.
pub const WORKFLOW_NAME: &str = "geli-gas-sperrung-nb";

/// Deadline label of the NB's answer window on the order.
pub const ANTWORT_WINDOW_LABEL: &str = "geli-gas-sperrung-nb-antwort";

/// Deadline label of the NB's answer window on the Stornierung.
pub const STORNIERUNG_WINDOW_LABEL: &str = "geli-gas-sperrung-nb-stornierung";

impl SperrSparteNb for SperrenGas {
    const SPARTE: Sparte = Sparte::Gas;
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

/// The NB side of the Sperrprozess in the Sparte Gas.
pub type GeliGasSperrungNbWorkflow = mako_engine::sperrung_nb::SperrungNbWorkflow<SperrenGas>;
