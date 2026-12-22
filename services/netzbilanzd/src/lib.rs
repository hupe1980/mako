#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `netzbilanzd` — the NB-role outbound billing daemon.
//!
//! Port: `:8680`
//!
//! Generates, checks and dispatches the invoices a Netzbetreiber owes its
//! counterparties: Netznutzungsentgelt and Konzessionsabgabe (NN-Rechnung,
//! PID 31002), the Mehr-/Mindermengensaldo (31005), the MSB-Rechnung (31009,
//! issued by the Messstellenbetreiber) and GeLi Gas abrechnungswürdige
//! Handlungen (31011); it carries the Redispatch 2.0 cost sheets; and it files
//! the Netzbetreiber's MaBiS Summenzeitreihen (MSCONS 13003) with the BIKO.
//!
//! ## Crate layout
//!
//! | Module | Purpose |
//! |---|---|
//! | [`request`] | the billing request model — one variant per settlement kind |
//! | [`billing`] | the seam between a request and the pure `grid-billing` engine |
//! | [`zahlungsziel`] | the due date an invoice is issued with, and its published bounds |
//! | [`pg`] | tenant-scoped persistence, invoice numbering, lifecycle transitions |
//! | [`handlers`] | the billing REST surface |
//! | [`autorun`] | convenience endpoints that source their inputs from `edmd` / `marktd` |
//! | [`kostenblatt`] | Redispatch 2.0 Kostenblatt and §13a Vergütung |
//! | [`ausfallarbeit_api`] | the stateless BilAReM Kap.-3 compute surface |
//! | [`bilanzausgleich_api`] | Aufwendungsersatz, Vorab-Information figures and cost recognition (BK8-26-001-A) |
//! | [`mabis`] | MaBiS Summenzeitreihen — aggregation, filing, BIKO responses |
//! | [`mcp_server`] | read-only MCP tooling |
//! | [`config`] | configuration |
//! | [`daemon`] | the [`Netzbilanzd`] daemon `mako_service::run` starts |

mod events;

pub mod ausfallarbeit_api;
pub mod autorun;
pub mod bilanzausgleich_api;
pub mod billing;
pub mod config;
pub mod daemon;
pub mod handlers;
pub mod hydrogen;
pub mod kostenblatt;
pub mod mabis;
pub mod mcp_server;
pub mod pg;
pub mod request;
pub mod zahlungsziel;

pub use daemon::Netzbilanzd;
