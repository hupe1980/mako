#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `einsd` — Einspeiser Registry + EEG/KWKG Settlement daemon.
//!
//! Port: `:9180`
//!
//! ## Crate layout
//!
//! | Module | Purpose |
//! |---|---|
//! | `daemon` | the [`Einsd`] daemon `mako_service::run` starts |
//! | `config` | see module docs |
//! | `enfg` | the EnFG ledger and the § 50 Nr. 1 EnFG Mitteilung |
//! | `handlers` | see module docs |
//! | `models` | the settlement-model vocabulary |
//! | `sect52` | §52 Abs. 1 violation detection |
//! | `settle` | the one path that settles a plant for a month |
//! | `validate` | what a registration must state before it can be settled |
//! | `pg` | see module docs |
//! | `pg_einspeiser` | the Anlagenbetreiber — payee, bank details, § 19 UStG election |

mod events;
mod rated_charges;

pub mod config;
pub mod daemon;
pub mod enfg;
pub mod handlers;
pub mod mcp_server;
pub mod models;
pub mod pg;
pub mod pg_einspeiser;
pub mod reads;
pub mod routes;
pub mod sect52;
pub mod settle;
pub mod validate;

pub use daemon::Einsd;
