#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `agentd` — the multi-agent plane for mako.
//!
//! Port: `:9580`
//!
//! ## Crate layout
//!
//! | Module | Purpose |
//! |---|---|
//! | [`builtin`] | The subscription table: which CloudEvent types reach which specialist |
//! | [`config`] | Configuration (`agentd.toml`) |
//! | [`handlers`] | HTTP handlers + `AppState` |
//! | [`plane`] | The agentplane runtime: manifests, labelling, policy, oversight |
//! | [`skills`] | Specialists whose work is computation, written as code |
//!
//! The procedures themselves are not in this crate's code. Each specialist is a
//! manifest under `agents/`, embedded at compile time and covered by a digest:
//! its prompt, model pair, tool grants, ceilings, approval policy and result
//! schema are declared there, so editing what an agent does is a file a reviewer
//! sees in a diff.
pub mod builtin;
pub mod config;
pub mod handlers;
pub mod openapi;
pub mod plane;
pub mod skills;

mod daemon;
pub use daemon::Agentd;
