//! GaBi Gas Rechnung — the INVOIC billing family of gas balancing.
//!
//! The process lives in [`mako_invoic`]; this module declares which PIDs belong
//! to GaBi Gas and which roles a GaBi Gas deployment plays.
//!
//! # Covered Prüfidentifikatoren (INVOIC AHB, BK7-24-01-008 GaBi Gas 2.1)
//!
//! | PID   | Process                                                          | Direction   |
//! |-------|------------------------------------------------------------------|-------------|
//! | 31010 | Kapazitätsrechnung                                                | NB → KN     |
//! | 31007 | Aggreg. MMM-Rechnung Gas                                          | NB → MGV    |
//! | 31008 | Aggreg. MMM-Rechnung Gas, selbst ausgestellt                      | NB → MGV    |
//!
//! 31010 is the Kapazitätsabrechnung an Ausspeisepunkten zu Letztverbrauchern:
//! „Kommunikation von NB an KN“ (INVOIC AHB 1.0b Kap. 3.1.4; Anwendungsübersicht
//! der Prüfidentifikatoren 4.0 — Sender NB, Empfänger KN, the Kapazitätsnutzer).
//!
//! PIDs 31007/31008 belong here and not to `mako-gpke`: the MGV
//! (Marktgebietsverantwortlicher) is a Gas-only market role with no Strom
//! counterpart.
//!
//! # This family receives invoices; it does not issue them
//!
//! All three PIDs arrive *at* the role this platform plays — the KN receives
//! the Kapazitätsrechnung, the MGV the aggregated MMM-Rechnung — and nothing
//! here renders one. [`mako_invoic::InvoicFamily::SENDS_INVOIC`] is therefore
//! `false`, so `SendInvoic` and `ReceiveRemadv` are refused: after *receiving*
//! an invoice this platform is the one that **sends** the REMADV, and no
//! REMADV PID routes here.
//!
//! COMDIS AHB 1.0h ch. 9, p. 6 lists NB → LF and MSB → LF/NB/ESA.
//! Neither a capacity user nor a market area manager receives that notice.
//!
//! # Regulatory basis
//!
//! - **BK7-24-01-008** — GaBi Gas 2.1
//! - **INVOIC AHB 1.0** — the invoice message format
//! - **COMDIS AHB 1.0** — Ablehnung eines Zahlungsavis

use mako_invoic::{InvoicFamily, InvoicWorkflow};

/// GaBi Gas billing Prüfidentifikatoren.
pub const GABI_GAS_INVOIC_PIDS: &[u32] = &[
    31010, // Kapazitätsrechnung (NB → KN)
    31007, // Aggreg. MMM-Rechnung Gas (NB → MGV)
    31008, // Aggreg. MMM-Rechnung Gas, selbst ausgestellt (NB → MGV)
];

/// Workflow key used for PID router registration.
pub const WORKFLOW_NAME: &str = "gabi-gas-invoic";

/// Deadline label for the settlement response window.
pub const SETTLEMENT_WINDOW_LABEL: &str = "gabi-gas-invoic-settlement-deadline";

/// The GaBi Gas billing family — payer side only.
pub struct GaBiGasInvoic;

impl InvoicFamily for GaBiGasInvoic {
    const WORKFLOW_NAME: &'static str = WORKFLOW_NAME;
    const DEADLINE_LABEL: &'static str = SETTLEMENT_WINDOW_LABEL;
    const INVOIC_PIDS: &'static [u32] = GABI_GAS_INVOIC_PIDS;
    const SENDS_INVOIC: bool = false;
    const CORRECTNESS_INVOICE_PIDS: &'static [u32] = &[];
}

/// The GaBi Gas billing workflow (PIDs 31010, 31007, 31008).
pub type GaBiGasInvoicWorkflow = InvoicWorkflow<GaBiGasInvoic>;
