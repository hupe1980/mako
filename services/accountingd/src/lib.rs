#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `accountingd` — Massenkontokorrent / Customer Account Ledger daemon (LF role).
//!
//! Port: `:9380`
//!
//! ## Crate layout
//!
//! | Module | Purpose |
//! |---|---|
//! | `clients` | `vertragd` (who the customer is) and `outputd` (the document) |
//! | `daemon` | the [`Accountingd`] daemon `mako_service::run` starts |
//! | `config` | TOML + env configuration |
//! | `guthaben` | the Guthaben a Schlussrechnung owes back (§ 40c Abs. 3 EnWG) |
//! | `enfg` | the EEG/KWKG payments made, for the EnFG Belastungsausgleich |
//! | `handlers` | the REST surface |
//! | `ledger` | the `doubleentry`-backed Kontokorrent and its GL chart |
//! | `mahnung` | a dunning case projected onto the page a customer receives |
//! | `pg` | PostgreSQL persistence for the customer/SEPA satellites |
//! | `sepa` | pain.001/.007/.008, camt and pain.002 |
//! | `sperr` | the §§ 41f/41g EnWG disconnection sequence |
//! | `unmatched` | bank lines no account claimed, until an operator assigns them |

mod events;

pub mod booking;
pub mod clients;
pub mod config;
pub mod daemon;
pub mod eeg_auszahlung;
pub mod enfg;
pub mod guthaben;
pub mod handlers;
pub mod ledger;
pub mod mahnung;
pub mod mcp_server;
pub mod openapi;
pub mod pg;
pub mod reads;
pub mod sepa;
pub mod sperr;
pub mod suspension_evidence;
pub mod unmatched;

pub use daemon::Accountingd;
