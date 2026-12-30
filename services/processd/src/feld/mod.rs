//! The Feldauftrag: one work order for everything at a meter or a connection
//! that needs a person on site.
//!
//! A workforce tool, an ERP or a person in the Desk works it over these routes
//! and the `de.mako.feld.*` events; no tool is named here. A tool reads
//! `GET /api/v1/feldauftraege/arten` once and has the JSON Schema of every
//! kind's result, so a kind added later needs no change in it.
//!
//! An order opens by hand, or from the market: an Auftrag Änderung der Technik
//! (ORDERS 17011) the Messstellenbetreiber confirmed is a visit it owes, and
//! the result goes back to its process in makod, which tells the ordering
//! party of a failure (IFTSTA 21027 / 21025).
//!
//! | Method | Path | Cedar action | Description |
//! |---|---|---|---|
//! | `GET`  | `/api/v1/feldauftraege/arten` | `read-feldauftrag` | Every kind with the schema of its result |
//! | `GET`  | `/api/v1/feldauftraege` | `read-feldauftrag` | The orders of the caller's Marktrollen, the first due on top |
//! | `POST` | `/api/v1/feldauftraege` | `create-feldauftrag` | Open an order by hand |
//! | `GET`  | `/api/v1/feldauftraege/{id}` | `read-feldauftrag` | One order |
//! | `PUT`  | `/api/v1/feldauftraege/{id}/planung` | `report-feldauftrag` | The tool's reference and the appointment |
//! | `POST` | `/api/v1/feldauftraege/{id}/ergebnis` | `report-feldauftrag` | What came of the visit |
//! | `PUT`  | `/api/v1/feldauftraege/{id}/stornierung` | `create-feldauftrag` | Withdraw an order opened by hand |

pub mod ergebnis;
pub mod events;
pub mod handlers;
pub mod ingest;
pub mod model;
pub mod pg;
