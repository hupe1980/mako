//! `invoicd` — INVOIC plausibility check and settlement for the Lieferant role.
//!
//! # What it does
//!
//! Every INVOIC a market partner sends the LF arrives as a
//! `de.mako.engine.process.initiated` CloudEvent from `marktd`. `invoicd` checks it
//! against the reference data the PID calls for, records the result, and
//! answers the counterparty — accept or dispute — through `makod`.
//!
//! ```text
//! marktd ──POST /webhook──► invoicd ──disposition_for(pid)──► check
//!                              │                          │
//!                        marktd price sheets ─────────────┘
//!                              │
//!                    persist receipt (§ 147 AO)
//!                              │
//!                     makod ◄──answer command
//!                              │
//!                       ERP webhook ◄── de.mako.invoic.receipt.*
//! ```
//!
//! # Two invariants
//!
//! **Persist before dispatch.** A received INVOIC is a Buchungsbeleg (§ 147
//! Abs. 3 AO, § 14b UStG, 8-year retention). The receipt is written before the
//! answer is sent, and a failed write aborts the dispatch rather than answering
//! an invoice that is not in the audit trail.
//!
//! **Nothing is dropped.** An event that cannot become a receipt goes to
//! `invoic_dlq` with the reason, and `mako_invoice_dlq_open` counts them.
//!
//! # Modules
//!
//! | Module | Purpose |
//! |---|---|
//! | [`routing`] | Which PID is checked how and answered with what |
//! | [`handler`] | The inbound webhook pipeline |
//! | [`server`] | Router, operator API, [`mako_service::Daemon`] impl |
//! | [`pg`] | The receipt store |
//! | [`payment_overdue`] | `de.mako.invoic.payment.overdue` worker |
//! | [`mcp_server`] | Read-only MCP surface |
//!
//! # Configuration
//!
//! Loaded via `mako_service::load_config("invoicd")`: `invoicd.toml` (path
//! overridable with `INVOICD_CONFIG`) as the base layer, with any key
//! overridable by an `INVOICD_`-prefixed environment variable (`__` separates
//! nested sections, e.g. `INVOICD_DATABASE__URL`). See [`config`].
//!
//! `marktd` delivers `de.mako.engine.process.initiated` to `POST /webhook` through
//! the webhook endpoint its own configuration names for invoicd; invoicd does
//! not register itself. No PID filter is applied: every fan-out arrives and
//! [`routing::disposition_for`] decides whether it is checked, refused into
//! `invoic_dlq`, or not an INVOIC.
//!
//! The events invoicd emits reach the ERP — the endpoint `default`,
//! `[erp] webhook_url` — and every endpoint registered under
//! `/api/v1/webhooks/endpoints`; `GET /api/v1/events` reads them as a feed.

#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]

mod events;

pub mod config;
pub mod handler;
pub mod mcp_server;
pub mod payment_overdue;
pub mod pg;
pub mod routing;
pub mod server;
