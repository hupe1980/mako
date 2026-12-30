//! `marktd` library root — exposes all modules for both `main.rs` and tests.

#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]

pub mod bundesland;
pub mod config;
pub mod consent_lifecycle;
pub mod daemon;
pub mod events;
pub mod handlers;
pub mod mcp_server;
pub mod metrics;
pub mod mmma_worker;
pub mod netzanschluss;
pub mod openapi;
pub mod outbox;
pub mod pg;
pub mod reads;
pub mod referenzimport;
pub mod referenzreihen;
pub mod retention;
pub mod state;
