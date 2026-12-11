#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `productd` — Product and Tariff Catalog daemon (LF role).
//!
//! Port: `:9080`
//!
//! ## Crate layout
//!
//! | Module | Purpose |
//! |---|---|
//! | `daemon` | the [`Productd`] daemon `mako_service::run` starts |
//! | `endkunden_angebot` | the frozen, all-in priced B2C offer an online order cites |
//! | `config` | see module docs |
//! | `handlers` | see module docs |
//! | `pg` | see module docs |

mod events;

pub mod behg;
pub mod bo4e_angebot;
pub mod config;
pub mod daemon;
pub mod endkunden_angebot;
pub mod handlers;
pub mod mcp_server;
pub mod pg;

pub use daemon::Productd;
