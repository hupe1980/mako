//! The Sperr-/Entsperrauftrag execution queue (Netzbetreiber role).
//!
//! The Lieferant's order (ORDERS 17115/17117) is answered here first; confirmed, it is field
//! work, and the field team's report goes to its process in makod. A Stornierung holds the
//! order back until it is answered. makod owns the process, and the queue follows its notices.
//!
//! # Endpoints
//!
//! | Method | Path | Cedar action | Description |
//! |---|---|---|---|
//! | `POST`  | `/api/v1/sperr-orders` | `create-sperr-order` | Create an order by hand |
//! | `GET`   | `/api/v1/sperr-orders` | `read-sperr-order` | The queue (`?schritt=&status=&malo_id=&external_ref=&due=true`), what is due first on top |
//! | `GET`   | `/api/v1/sperr-orders/stats` | `read-sperr-order` | Counters, incl. outstanding IFTSTA |
//! | `GET`   | `/api/v1/sperr-orders/{id}` | `read-sperr-order` | One order, and the codes the caller may answer or report with |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/answer` | `answer-sperr-order` | Confirm or refuse the order → ORDRSP 19116/19117 |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/cancellation-answer` | `answer-sperr-order` | Answer the Stornierung → ORDRSP 19128/19129 |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/execute` | `execute-sperr-order` | Carried out → IFTSTA `Z14` |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/fail` | `execute-sperr-order` | Not carried out → IFTSTA `Z13`, or `Z32` after the MSB's refusal |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/cancel` | `cancel-sperr-order` | Withdraw an operator's own pending order |
//! | `PUT`   | `/api/v1/sperr-orders/{id}/external-ref` | `execute-sperr-order` | Attach the executing system's reference |
//!
//! | Module | Purpose |
//! |---|---|
//! | [`model`](crate::sperr::model) | the typed domain — ORDERS/IFTSTA codes, not loose strings |
//! | [`auswahl`](crate::sperr::auswahl) | the codes a person may choose from on an order |
//! | [`ingest`](crate::sperr::ingest) | makod's notices on an order: arrival, answer, Stornierung, end |
//! | [`handlers`](crate::sperr::handlers) | HTTP routes (all authenticated **and** authorized) |
//! | [`events`](crate::sperr::events) | `de.mako.sperr.*` CloudEvents |
//! | [`worker`](crate::sperr::worker) | the IFTSTA escalation and execution-window sweep |
//! | [`pg`](crate::sperr::pg) | persistence |

pub mod auswahl;
pub mod events;
pub mod handlers;
pub mod ingest;
pub(crate) mod mcp;
pub mod model;
pub mod pg;
pub mod worker;

/// Newtype for the tenant string injected as an Axum `Extension`.
///
/// Using a newtype avoids accidental collisions with other `Extension<String>`
/// values.
#[derive(Clone, Debug)]
pub struct Tenant(pub String);

/// The makod client an answer goes through, injected as an Axum `Extension`.
#[derive(Clone)]
pub struct Makod(pub mako_markt::makod_client::MakodClient);

/// `[policy] msb_vorlauf_lesart`, injected as an Axum `Extension` so an order
/// view states the earliest Sperrtermin under the reading in force.
#[derive(Clone, Copy, Debug)]
pub struct Lesart(pub mako_service::policy::Policy<crate::config::MsbVorlaufLesart>);
