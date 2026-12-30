#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
//! `edmd` — Energy Data Management daemon.
//!
//! ## Architecture
//!
//! `edmd` is an L3 application service that receives MSCONS process-completion
//! events from `marktd` via webhook fan-out and stores meter data receipts in
//! a PostgreSQL database (monthly RANGE partitions).  It **never** connects to `makod` directly.
//!
//! ```text
//! makod ──(CloudEvents)──► marktd ──(webhook fan-out)──► edmd POST /webhook
//!                                                             │
//!                                                  filter makopid ∈ ALL_MSCONS_PIDS
//!                                                        (here, not in marktd)
//!                                                             │
//!                                                   TimeSeriesRepository::store_receipt()
//!                                                             │
//!                                                       PostgreSQL (partitioned)
//! ```
//!
//! ## Routes
//!
//! | Method | Path | Description |
//! |--------|------|-------------|
//! | POST   | `/webhook` | Inbound `MarktEvent` from `marktd` (MSCONS only; other types → 204) |
//! | GET    | `/api/v1/deliveries/{malo_id}` | BO4E `Energiemenge` array for a MaLo |
//! | GET    | `/api/v1/billing-period/{malo_id}` | `MeterBillingPeriod` (spitzenleistung, brennwert, zustandszahl) |
//! | PUT    | `/api/v1/tagesgewichte/{sparte}` | Daily weights that divide an interval at a date without a reading |
//! | GET    | `/api/v1/imbalance/{malo_id}/{year}/{month}` | Mehr-/Mindermengen imbalance report |
//! | GET    | `/api/v1/lastgang/{malo_id}` | BO4E `Lastgang` time series (grouped by OBIS register) |
//! | GET    | `/api/v1/zeitreihe/{malo_id}` | BO4E `Zeitreihe` time series (commodity metadata) |
//! | GET    | `/health/live` | Liveness probe |
//! | GET    | `/health/ready` | Readiness probe (PostgreSQL ping) |
//! | GET    | `/metrics` | Prometheus metrics |
//!
//! ## Configuration
//!
//! | Flag | Env | Default |
//! |---|---|---|
//! | `--listen` | `EDMD_LISTEN` | `0.0.0.0:8380` |
//! | `--database-url` | `EDMD_DATABASE_URL` | *(required)* |
//! | `--marktd-url` | `EDMD_MARKTD_URL` | `http://localhost:8180` | URL of `marktd` for subscription registration |
//! | `--subscriber-id` | `EDMD_SUBSCRIBER_ID` | `edmd` |
//! | `--webhook-url` | `EDMD_WEBHOOK_URL` | *(required)* |
//! | `--webhook-secret` | `EDMD_WEBHOOK_SECRET` | *(optional)* |
//! | `--inbound-secret` | `EDMD_INBOUND_SECRET` | *(optional)* |

mod events;

pub mod api;
pub mod bundesland_cache;
mod calendar;
pub mod config;
pub mod confirmation;
pub mod domain;
pub mod handler;
mod imsys;
pub mod kafka_ingest;
pub mod mcp_server;
mod mscons_ingest;
pub(crate) mod outbox;
pub mod reads;
pub mod server;
pub mod smgw;
/// BSI TR-03109 SMGW domain model — rehomed from `metering` 0.17. See the module docs.
pub mod smgw_model;
pub mod store;
pub mod surveillance;

mod daemon;
pub use daemon::Edmd;
