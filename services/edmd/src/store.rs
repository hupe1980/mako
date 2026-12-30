//! Meterstore-backed storage layer for `edmd`: `TimeSeriesRepository` +
//! `Typ2Repository`.
//!
//! `edmd`'s authoritative meter-data store. The hot (recent) window lives in
//! PostgreSQL and the settled history in Apache Iceberg — both tiers owned by a
//! [`MeterStore`], which routes each interval to the tier that owns it and
//! version-resolves reads across the watermark. edmd keeps its own `PgPool` for
//! the *business* tables that are not readings (`meter_data_receipts`,
//! `meter_read_corrections`, `estimated_read_confirmations`,
//! `meter_billing_periods`, reading orders, SMGW, …), so each repository holds
//! **both** handles.
//!
//! Storage split:
//! - **`meter_reads`** (resolved) / `meter_reads_versions` (raw audit trail) →
//!   owned by `MeterStore`, both tiers created by `store.create_tables()`.
//! - **`esa_typ2_reads`** → a second, independent `MeterStore` table for the
//!   non-authoritative ESA "Werte nach Typ 2" stream (never billed).
//! - **edmd business tables** → stay in edmd's own `PgPool`.

use crate::calendar::{as_time, as_timestamp, meter_duration};
use std::collections::HashMap;
use std::sync::Arc;

use datafusion::scalar::ScalarValue;
use rust_decimal::Decimal;
use sqlx::{PgPool, Row};
use time::{Date, OffsetDateTime};

use metering::{MeterInterval, ObisCode};
use meterstore::delivery::{MeasurementSeries, MeasurementSource};
use meterstore::encode::StoredSeries;
use meterstore::{
    ApplicationStatement, MeterCatalog, MeterStore, MeterStoreBuilder, PostgresHot, ScopedVersion,
    SubjectRegistry, TableConfig, Version, VersionScope,
};

/// The cold-tier object-store credentials type, owned by `meterstore`. Re-exported
/// so `edmd.toml` config maps onto it and callers need not depend on `meterstore`
/// by name for this one struct.
pub use meterstore::WarehouseAuth;

use crate::domain::abgrenzung::{Tagesgewichte, bis_kante};
use crate::domain::validation::ValidatedReads;
use crate::domain::{
    BillingPeriodQuery, CorrectionRecord, EnergyDirection, ImbalanceReport, Messtyp,
    MeterBillingPeriod, MeterDataReceipt, MeterRead, MeterReading, QualityFlag, Sparte,
    TimeSeriesQuery, Typ2DeliveryPath, Typ2Read,
    error::EdmError,
    messtyp_as_str, messtyp_from_str,
    repository::{TimeSeriesRepository, Typ2Repository},
    storage_instant,
};

/// Map a `meterstore` failure onto edmd's error type, **keeping whether a retry
/// could ever work**.
///
/// `meterstore` separates the two: `IntegrityViolation` is a refused delivery —
/// an overlapping span, a restated value, a second network operator on one
/// reading — and no retry changes it, because the message has to change.
/// Everything transient (`Storage`, `LockTimeout`, an object store that could
/// not be reached) is retryable. Flattening both into one variant would make an
/// ingest door answer `5xx` to a delivery that can never be stored, and the
/// fan-out would redeliver it for as long as its retry budget allows.
fn store_err(e: meterstore::Error) -> EdmError {
    if e.is_retryable() {
        return EdmError::Database(e.to_string());
    }
    match &e {
        meterstore::Error::PredecessorMismatch { .. } => EdmError::Rejected {
            detail: "reading changed during correction".into(),
            constraint: Some("predecessor_mismatch".into()),
        },
        meterstore::Error::SubjectSuppressed => EdmError::Rejected {
            detail: e.to_string(),
            constraint: Some("subject_suppressed".into()),
        },
        meterstore::Error::MixedTierBatch { watermark, .. } => EdmError::MixedTierBatch {
            watermark: as_time(watermark.get()),
        },
        meterstore::Error::IntegrityViolation { constraint, .. } => EdmError::Rejected {
            detail: e.to_string(),
            constraint: constraint.clone(),
        },
        meterstore::Error::Encode { what, .. } if what == "value" => EdmError::Rejected {
            detail: e.to_string(),
            constraint: Some("quantity_precision".into()),
        },
        meterstore::Error::Encode { .. } | meterstore::Error::VersionScopeMismatch { .. } => {
            input_err(e)
        }
        _ => EdmError::Internal(e.to_string()),
    }
}

/// Run one meterstore write again while its failure is retryable, at most
/// [`WRITE_ATTEMPTS`] times.
///
/// Two deliveries for different MaLos land in the same tables, so one of them
/// can give up on a lock (`LockTimeout`) or exhaust meterstore's own retry of a
/// serialization failure (`ConcurrentWrite`). Answering that to the sender turns
/// ordinary parallel ingest into failed deliveries. Repeating is safe after any
/// retryable failure, an unknown `Storage` outcome included: meterstore runs no
/// statement for a write whose rows are already stored (`append_with`,
/// *Retrying*).
async fn write_again_on_conflict<T, F, Fut>(mut write: F) -> meterstore::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = meterstore::Result<T>>,
{
    let mut attempt = 1;
    loop {
        match write().await {
            Err(e) if attempt < WRITE_ATTEMPTS && e.is_retryable() => {
                tracing::debug!(attempt, error = %e, "meterstore write aborted; running it again");
                tokio::time::sleep(std::time::Duration::from_millis(25 << attempt)).await;
                attempt += 1;
            }
            outcome => return outcome,
        }
    }
}

/// How often [`write_again_on_conflict`] runs one write before answering.
const WRITE_ATTEMPTS: u32 = 5;

/// Map a **`sqlx`** failure — edmd's own PostgreSQL pool, not meterstore's.
///
/// Split the same way and for the same reason: a lost connection or a deadlock
/// is worth another attempt, while a column that is not there or will not decode
/// is a schema/code disagreement that no retry resolves. Redelivering the second
/// is a loop, and the loop hides the mismatch that caused it.
fn pg_err(e: sqlx::Error) -> EdmError {
    match &e {
        sqlx::Error::ColumnDecode { .. }
        | sqlx::Error::ColumnNotFound(_)
        | sqlx::Error::ColumnIndexOutOfBounds { .. }
        | sqlx::Error::TypeNotFound { .. } => EdmError::Internal(e.to_string()),
        _ => EdmError::Database(e.to_string()),
    }
}

/// The same mapping for the failures that are **not** meterstore's.
///
/// A MeLo that is not a Zählpunktbezeichnung, an OBIS code that will not parse:
/// statements about the *input*, none of them fixed by a retry. They were
/// `Internal` before, which reads as "edmd is broken" for what is in fact a
/// malformed delivery from a counterparty — and, once the two are told apart by
/// retryability, would have been the wrong answer as well as the wrong word.
fn input_err(e: impl std::fmt::Display) -> EdmError {
    EdmError::Rejected {
        detail: e.to_string(),
        constraint: None,
    }
}

fn store_timestamp(at: OffsetDateTime) -> Result<metering::prelude::Timestamp, EdmError> {
    as_timestamp(at).map_err(input_err)
}

/// Parse the reporting Marktpartner-ID with its issuer's check digit.
fn operator_code(id: &str) -> Result<metering::ids::BdewCode, EdmError> {
    id.parse()
        .map_err(|e: metering::ParseError| EdmError::Rejected {
            detail: format!("sender MP-ID {id:?} is not a BDEW-Codenummer: {e}"),
            constraint: None,
        })
}

/// The operator that assigned a reading's version: its `sender_mp_id`, or
/// for a reading edmd produced itself, the deployment's own MSB.
///
/// The tenant is a data-isolation key, not a Marktpartner-ID, so it never
/// stands in for a missing operator; a reading that names none is refused.
fn reading_operator(
    sender_mp_id: Option<&str>,
    own_operator: Option<&metering::ids::BdewCode>,
) -> Result<metering::ids::BdewCode, EdmError> {
    match (sender_mp_id, own_operator) {
        (Some(id), _) => operator_code(id),
        (None, Some(own)) => Ok(*own),
        (None, None) => Err(EdmError::Rejected {
            detail: "sender_mp_id is required, or [identity] own_mp_id for readings edmd \
                     produces itself: the version scope is the operator's BDEW-Codenummer"
                .to_owned(),
            constraint: None,
        }),
    }
}

/// Parse a MaLo-ID at the store boundary.
///
/// `metering::MaloId` enforces the BDEW Bildungsvorschrift — eleven digits, a
/// Vergabestelle in 1–9, and the Anwendungshilfe check digit — so this is the
/// point where a string stops being a string. edmd's own query types keep
/// `String` deliberately: they are built from HTTP parameters and a
/// counterparty-supplied value has to be *reportable*, not un-representable.
/// Validating here rather than at construction means a malformed ID is one
/// named refusal at the boundary that cares, instead of an opaque store error.
fn malo(id: &str) -> Result<metering::MaloId, EdmError> {
    id.parse()
        .map_err(|e: metering::ParseError| EdmError::InvalidMaloId {
            malo_id: id.to_owned(),
            reason: e.to_string(),
        })
}

/// The UTC window a settlement period covers, for one commodity.
///
/// The balancing day is **not** the calendar day for gas: a Gastag runs 06:00 to
/// 06:00 Berlin (GaBi Gas, following Art. 3 Nr. 6 VO (EU) 312/2014), so a gas
/// period aggregated over calendar days carries six hours of the wrong day —
/// every day, not only across a DST transition. Electricity balances on the
/// calendar day.
///
/// Both boundaries come from `metering`'s [`DayBoundary`](metering::DayBoundary),
/// which resolves them through the Berlin zone rather than a fixed offset, so a
/// period containing a DST transition is 23 or 25 hours long as it should be.
///
/// # Errors
///
/// [`EdmError::Rejected`] for a date outside the calendar's supported years —
/// a period that has no balancing day has nothing to aggregate over.
fn period_window(
    sparte: Sparte,
    from: Date,
    to: Date,
) -> Result<(OffsetDateTime, OffsetDateTime), EdmError> {
    let boundary = crate::domain::vee::day_boundary(sparte);
    match (
        crate::calendar::meter_date(from).and_then(|d| boundary.day(d)),
        crate::calendar::meter_date(to).and_then(|d| boundary.day(d)),
    ) {
        (Some(first), Some(last)) => Ok((as_time(first.start()), as_time(last.end()))),
        _ => Err(input_err(format!(
            "{from} – {to} lies outside the years the calendar covers"
        ))),
    }
}

/// How far before a period an interval reaching into it is searched for.
///
/// The bound keeps the archive scan finite. An interval that began earlier is
/// not found; the period then reports the days as uncovered (`coverage_pct`).
const CROSSING_LOOKBACK: time::Duration = time::Duration::days(3 * 366);

/// The refusal of a period whose edge divides `span`.
fn crosses(
    malo_id: &str,
    (interval_from, interval_to): (OffsetDateTime, OffsetDateTime),
    (period_from, period_to): (Date, Date),
) -> EdmError {
    EdmError::IntervalCrossesPeriod {
        malo_id: malo_id.to_owned(),
        interval_from,
        interval_to,
        period_from,
        period_to,
    }
}

/// The Bezug intervals that overlap `[from, to)` without lying inside it.
///
/// A store range selects by interval **start**, so an interval that crosses an
/// edge is either returned whole or not at all: the energy of an annual reading
/// lands in the period it starts in, and the next period holds nothing.
fn crossing_intervals(
    spans: impl IntoIterator<Item = (OffsetDateTime, OffsetDateTime, Option<ObisCode>)>,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    spans
        .into_iter()
        .filter(|(_, _, code)| {
            EnergyDirection::Bezug.matches(*code)
                && code.is_none_or(crate::domain::register::is_energy_register)
        })
        .map(|(start, end, _)| (start, end))
        .filter(|(start, end)| *start < to && *end > from && (*start < from || *end > to))
        .collect()
}

/// The deployment's subject registry, or the configuration fault that left it
/// without one. Every edmd table is built with the registry, so a store without
/// it is a construction error, never a reading to store unattributed.
fn registry(store: &MeterStore) -> Result<&SubjectRegistry, EdmError> {
    store.subject_registry().ok_or_else(|| {
        EdmError::Internal(
            "the meter store carries no subject registry: an Art. 17 erasure could \
             not reach what it would store"
                .to_owned(),
        )
    })
}

/// The catalogue binds every table to the deployment tenant.
pub(crate) const TENANT_COL: &str = "tenant";

/// The tenant identity as the store binds it, for [`SeriesQuery::column_eq`].
fn tenant_scope(tenant: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(tenant.to_owned()))
}

// Enrolment precedes append, so a foreign subject must fail before either write.
fn require_tenant(store: &MeterStore, tenant: &str) -> Result<(), EdmError> {
    if !store
        .row_scope()
        .iter()
        .any(|(name, value)| name == TENANT_COL && value == &tenant_scope(tenant))
    {
        return Err(input_err("delivery outside the catalogue tenant"));
    }
    Ok(())
}

/// The erasure-subject natural id for one MaLo **within a tenant**.
///
/// A MaLo-ID is not unique across tenants, so the subject that Article 17 erasure
/// unlinks must be qualified by tenant — otherwise two tenants' readings for the
/// same MaLo would share one mapping and erasing either would unlink both.
#[must_use]
pub fn subject_natural_id(tenant: &str, malo_id: &str) -> String {
    format!("{tenant}:{malo_id}")
}

/// Physical (raw, versioned) table name for the authoritative meter reads.
pub const READS_TABLE: &str = "meter_reads_versions";
/// Physical (raw, versioned) table name for the ESA Typ-2 store.
pub const TYP2_TABLE: &str = "esa_typ2_reads_versions";

/// The Zählerstandsgang table — register values at instants, not energy over
/// spans.
///
/// A separate table because `value` means two different things: summing
/// Zählerstände gives a number with no meaning that looks exactly like a
/// consumption total, so `meterstore` keeps the two time models apart and
/// refuses `append` here and `append_readings` there.
pub const ZSG_TABLE: &str = "meter_readings_versions";

// ─────────────────────────────────────────────────────────────────────────────
// Store construction
// ─────────────────────────────────────────────────────────────────────────────

/// Fractional places shared by measurement storage, the billing cache and Arrow exports.
pub(crate) const QUANTITY_SCALE: i8 = 5;
pub(crate) const QUANTITY_PRECISION: u8 = 18;

/// Exact scaled integer accepted by SQL audit columns and Arrow exports.
#[must_use = "an unrepresentable quantity must be refused"]
pub(crate) fn quantity_mantissa(value: Decimal) -> Result<i128, EdmError> {
    let mut scaled = value;
    let places = u32::from(QUANTITY_SCALE.unsigned_abs());
    scaled.rescale(places);
    if scaled.scale() != places
        || scaled != value
        || scaled.mantissa().unsigned_abs() >= 10_u128.pow(u32::from(QUANTITY_PRECISION))
    {
        return Err(EdmError::Rejected {
            detail: format!(
                "{value} does not fit NUMERIC({QUANTITY_PRECISION},{QUANTITY_SCALE}) exactly"
            ),
            constraint: Some("quantity_precision".into()),
        });
    }
    Ok(scaled.mantissa())
}

/// meterstore tiering knobs, supplied by edmd's `[archive]` config.
///
/// meterstore is a library edmd links in-process and reads no config of its own, so
/// these come from `edmd.toml` rather than being hardcoded here. Only operator-tunable
/// knobs live in config; the identity/subject columns, catalog name and namespace
/// are edmd invariants and stay fixed in [`build_stores`].
#[derive(Debug, Clone, Copy)]
pub struct TieringConfig {
    /// How long an interval stays mutable in the hot tier before it settles.
    pub settlement_lag: time::Duration,
    /// How far each archival sweep advances the tiering watermark — and, with
    /// it, the hot table's partition granularity. One step, because two could
    /// only ever express the mistake of disagreeing.
    pub archival_step: time::Duration,
    /// Target Parquet file size in the cold tier, in bytes.
    pub cold_file_target_bytes: usize,
    /// How long a DDL statement waits for its lock before giving up.
    ///
    /// Partition creation runs on the **write path** and the archival detach on
    /// its own schedule; PostgreSQL queues locks in arrival order, so either can
    /// stall every reader and writer behind it. Timed out, the statement gives
    /// up having changed nothing.
    pub ddl_lock_timeout: time::Duration,
}

impl Default for TieringConfig {
    fn default() -> Self {
        Self {
            settlement_lag: time::Duration::weeks(1),
            archival_step: time::Duration::DAY,
            cold_file_target_bytes: 512 * 1024 * 1024,
            ddl_lock_timeout: time::Duration::seconds(3),
        }
    }
}

/// The `SqlCatalog` metadata namespace key and the Iceberg namespace the cold
/// tables live in — edmd invariants, so they are fixed here rather than in config.
const CATALOG_NAME: &str = "meterstore";
const CATALOG_NAMESPACE: &str = "metering";
/// meterstore's own pool (hot tier and subject registry), counted against the
/// server's `max_connections` beside edmd's business pool and the catalog's.
const METERSTORE_POOL_MAX: u32 = 10;

/// The `SqlCatalog`'s own metadata pool, bound small: this single catalog (shared
/// by every table) plus edmd's main pool and meterstore's hot tier must not
/// exhaust PostgreSQL's connection slots (the `SqlCatalog` default is 10).
const CATALOG_POOL_MAX: u32 = 4;

/// Open all three tables under one tenant scope and retain the Iceberg REST facade.
pub async fn build_stores(
    tenant: &str,
    database_url: &str,
    warehouse_uri: Option<&str>,
    tiering: TieringConfig,
    auth: &WarehouseAuth,
    erasure_keys: &[Vec<u8>],
) -> anyhow::Result<(MeterCatalog, Option<meterstore::ColdTier>)> {
    let cold_tier = if let Some(warehouse_uri) = warehouse_uri {
        Some(
            meterstore::IcebergSqlCatalog {
                database_url,
                warehouse_uri,
                catalog_name: CATALOG_NAME,
                namespace: CATALOG_NAMESPACE,
                file_target_bytes: tiering.cold_file_target_bytes,
                metadata_pool_max_connections: CATALOG_POOL_MAX,
                auth,
            }
            .build()
            .await?,
        )
    } else {
        None
    };
    let cold = cold_tier.as_ref().map(meterstore::ColdTier::cold);
    // meterstore owns its pool: `Database` applies its TLS rule and frees a
    // dropped lease's advisory lock at check-in, and no sqlx type crosses its
    // API. Sized on its own, beside edmd's business pool and the catalog's.
    let database = meterstore::Database::connect_with(
        database_url,
        &meterstore::DatabaseOptions::new()
            .max_connections(METERSTORE_POOL_MAX)
            .application_name(Some("edmd-meterstore".to_owned())),
    )
    .await?;
    // One hot tier serves every table: `PostgresHot` takes the table as a method
    // argument, so a single handle over one pool covers both.
    let hot = Arc::new(
        PostgresHot::new(database.clone())
            .ddl_lock_timeout(meter_duration(tiering.ddl_lock_timeout)),
    );

    // `meter_reads` is authoritative and carries the GDPR subject registry;
    // `esa_typ2_reads` is the non-authoritative ESA stream (never billed).
    use meterstore::config::TimeModel;
    // One registry for the three tables, as the model requires: they enrol the
    // same `(tenant, MaLo)` identifier, so one erasure must unlink all of them.
    let registry = subject_registry(&database, erasure_keys)?.with_namespace(tenant)?;
    let reads = table_builder(
        cold.as_ref(),
        &hot,
        &registry,
        READS_TABLE,
        true,
        tiering,
        TimeModel::Interval,
    )
    .await?;
    let typ2 = table_builder(
        cold.as_ref(),
        &hot,
        &registry,
        TYP2_TABLE,
        false,
        tiering,
        TimeModel::Interval,
    )
    .await?;
    // The Zählerstandsgang. BK6-24-174 makes it the *primary* record — the MSB
    // transmits register values and derives the Lastgang from them — so it is
    // tiered like any other measurement rather than growing without bound in the
    // hot tier beside the intervals it produced.
    let zsg = table_builder(
        cold.as_ref(),
        &hot,
        &registry,
        ZSG_TABLE,
        true,
        tiering,
        TimeModel::Point,
    )
    .await?;

    let catalog = MeterCatalog::builder()
        .table(reads)
        .table(typ2)
        .table(zsg)
        .build()
        .await?;
    catalog.create_tables().await?; // hot + registry (cold already provisioned)

    anyhow::ensure!(
        registry.orphaned_suppressions().await?.is_empty(),
        "Missing suppression keys for identity.tenant. Restore the original keys in privacy.retired_erasure_secrets alongside privacy.erasure_secret"
    );

    Ok((catalog.scoped(TENANT_COL, tenant).await?, cold_tier))
}

/// The subject registry, with the suppression key ring when one is configured.
///
/// Without a key an erasure destroys the mapping and nothing more: the next
/// delivery for the same MaLo registers a fresh one and the linkage Article 17
/// destroyed is back. `keys[0]` writes new tombstones and every key is checked,
/// so rotation is additive — a retired key keeps recognising the erasures it
/// recorded, which is why it can never simply be dropped.
fn subject_registry(
    database: &meterstore::Database,
    erasure_keys: &[Vec<u8>],
) -> anyhow::Result<SubjectRegistry> {
    if erasure_keys.is_empty() {
        tracing::warn!(
            "edmd: no [privacy] erasure_secret — an Art. 17 erasure can be undone by the \
             next delivery for the same MaLo, because nothing records that it happened"
        );
        return Ok(SubjectRegistry::new(database.clone()));
    }
    let refs: Vec<&[u8]> = erasure_keys.iter().map(Vec::as_slice).collect();
    Ok(SubjectRegistry::with_erasure_keys(database.clone(), &refs)?)
}

/// from the newest contributing delivery on read (§4.2) — declaring them here is
/// what stops the store round-trip dropping them.
///
/// Every table carries a nullable `subject_ref` **subject** column and a
/// [`SubjectRegistry`] for GDPR Art. 17 erasure: a Typ-2 value is
/// non-authoritative for settlement, which says nothing about whether it is
/// personal data, and the Zählerstandsgang is the primary measurement. One
/// registry spans them, so one erasure unlinks all three. `with_subject` selects
/// only the ingestion-provenance columns, which the Typ-2 stream does not carry.
/// Provision the Iceberg table from the exact contract shared with PostgreSQL and the writer.
async fn table_builder(
    cold: Option<&Arc<meterstore::IcebergCold>>,
    hot: &Arc<PostgresHot>,
    registry: &SubjectRegistry,
    table_name: &str,
    authoritative: bool,
    tiering: TieringConfig,
    time_model: meterstore::config::TimeModel,
) -> anyhow::Result<MeterStoreBuilder> {
    use meterstore::arrow::datatypes::{DataType, Field};

    // Declared checks apply both to the encoded rows and to PostgreSQL. Replay
    // equality also covers origin and allocation, which qualify the asserted value.
    let source_codes: Vec<&str> = crate::domain::IngestionSource::ALL
        .iter()
        .map(|s| s.as_str())
        .collect();
    let delivery_paths: Vec<&str> = crate::domain::Typ2DeliveryPath::ALL
        .iter()
        .map(|p| p.as_str())
        .collect();
    let mut config = TableConfig::new(table_name)
        // A Zählerstandsgang is instants, a Lastgang spans. `identify_by_melo`
        // follows the model: a register belongs to the *meter*, so two meters
        // under one Marktlokation carry the same OBIS code at the same instants
        // and the Messlokation is what tells their readings apart.
        .time_model(time_model)
        .value_scale(QUANTITY_SCALE)
        .require_single_tier(true)
        .archival_step(meter_duration(tiering.archival_step))
        .settlement_lag(meter_duration(tiering.settlement_lag))
        .identity_column(Field::new("tenant", DataType::Utf8, false))
        .assert_on(meterstore::ReplayField::Quality)
        .assert_on(meterstore::ReplayField::Unit)
        // Sparte and MSCONS PID qualify the measurement independently of its unit.
        .assertion_column(Field::new("market_context", DataType::Utf8, false))
        .assertion_column(meterstore::checked_column(
            "sender_mp_id",
            meterstore::ValueCheck::Bdew,
            true,
        ))
        // Every store carries the GDPR subject reference. A Typ-2 value is
        // non-authoritative for settlement, which says nothing about whether it
        // is personal data: it is a quarter-hourly consumption series against a
        // MaLo-ID, exactly like the authoritative one, and § 60 Abs. 6 MsbG's
        // deletion duty makes no exception for it — nor for the register
        // readings the intervals are derived from. `SubjectRegistry` is a single
        // `meterstore_subject_map` over one pool, so a subject registered by any
        // of them is the same subject and one erasure unlinks all three.
        .subject_column("subject_ref");
    if time_model.has_interval_end() {
        config = config.assert_on(meterstore::ReplayField::Span);
    }
    if authoritative && time_model.has_interval_end() {
        // Equal numbers from different writers must not count as our own retry.
        config = config.assertion_column(Field::new("write_ref", DataType::Utf8, true));
    }
    config = if authoritative {
        // The authoritative store: ingestion provenance and the MaBiS delivery
        // label, plus the GDPR subject reference.
        config
            .assertion_column(meterstore::coded_column("source", &source_codes, true))
            .assertion_column(Field::new("allocation_version", DataType::Utf8, true))
            // Who obtained the value (`STS+Z33`/`Z83`), beside — not inside —
            // the quality flag: quality says how good a value is, the origin
            // who read it. NULL is a delivery that states none.
            .assertion_column(meterstore::coded_column(
                "ablesung_herkunft",
                crate::domain::AblesungHerkunft::CODES,
                true,
            ))
    } else {
        // The ESA Typ-2 stream carries neither — but it does carry the transport
        // it arrived on (Codeliste 1.4 Kap. 4.6: MSCONS backend vs. direct from
        // the SMGW over SM-PKI). Without the column the field was write-only:
        // every Typ-2 value read back as `MSCONS_BACKEND` whatever it was
        // delivered by, and the model documented a column that did not exist.
        config
            .assertion_column(meterstore::coded_column(
                "delivery_path",
                &delivery_paths,
                true,
            ))
            // Two subscriptions may deliver the same OBIS slot at one MaLo.
            .identity_column(Field::new("bestellung_ref", DataType::Utf8, false))
    };
    let config = config.build()?;
    let builder = MeterStore::builder().hot(hot.clone());
    let builder = if let Some(cold) = cold {
        // The provider loads the Iceberg schema eagerly.
        cold.create_table_for(&config).await?;
        builder.cold(cold.clone(), cold.table_provider(table_name).await?)
    } else {
        builder.without_warehouse()
    }
    .table(config)
    .subject_registry(registry.clone());
    Ok(builder)
}

// ─────────────────────────────────────────────────────────────────────────────
// Authoritative time-series repository
// ─────────────────────────────────────────────────────────────────────────────

/// Meterstore-backed authoritative time-series store.
///
/// `store` owns `meter_reads` across both tiers; `pool` owns edmd's business
/// tables (audit, confirmations, billing-period cache).
#[derive(Clone)]
pub struct MeterStoreTimeSeriesRepository {
    store: MeterStore,
    /// The Zählerstandsgang table — a **point** store, keyed by Messlokation.
    zsg: MeterStore,
    pool: PgPool,
    /// The deployment's own MSB, operator of readings that name no sender.
    own_operator: Option<metering::ids::BdewCode>,
}

impl MeterStoreTimeSeriesRepository {
    /// Wrap the interval store, the Zählerstandsgang store and edmd's
    /// business-table pool.
    #[must_use]
    pub fn new(store: MeterStore, zsg: MeterStore, pool: PgPool) -> Self {
        Self {
            store,
            zsg,
            pool,
            own_operator: None,
        }
    }

    /// Name the deployment's own MSB MP-ID as the operator of readings that
    /// carry no `sender_mp_id`; `None` leaves such readings refused.
    ///
    /// # Errors
    ///
    /// When `own_mp_id` is not a BDEW-Codenummer.
    pub fn with_own_operator(mut self, own_mp_id: Option<&str>) -> Result<Self, EdmError> {
        self.own_operator = own_mp_id.map(operator_code).transpose()?;
        Ok(self)
    }

    /// The Zählerstandsgang store (register values at instants).
    #[must_use]
    pub fn zsg_store(&self) -> &MeterStore {
        &self.zsg
    }

    /// The edmd business-table pool (readiness probe, metrics, audit queries).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The underlying store (OLAP `sql`/`query`, `as_of`, `subject_registry`).
    #[must_use]
    pub fn store(&self) -> &MeterStore {
        &self.store
    }

    /// The meter and register an invoice's opening/closing Zählerstand is about.
    ///
    /// "Dominant" is the register carrying the most readings, which for a ZSG is
    /// the one the Lastgang is derived from. A prosumer reports a feed-in
    /// register too, and an invoice's Zählerstand is about the consumption meter
    /// the customer can walk up to and read.
    async fn dominant_register(
        &self,
        malo_id: &str,
        tenant: &str,
    ) -> Result<Option<(String, String)>, EdmError> {
        let deliveries = self
            .zsg
            .readings(malo(malo_id)?)
            .map_err(store_err)?
            .column_eq(TENANT_COL, tenant_scope(tenant))
            .map_err(store_err)?
            .deliveries()
            .await
            .map_err(store_err)?;

        let mut counts: std::collections::BTreeMap<(String, String), usize> =
            std::collections::BTreeMap::new();
        for d in deliveries {
            let Some(melo) = d.melo_id.as_ref() else {
                continue;
            };
            *counts
                .entry((melo.as_str().to_owned(), d.obis_code.to_string()))
                .or_default() += d.readings.len();
        }
        // Most readings wins; the key breaks a tie deterministically.
        Ok(counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(k, _)| k))
    }

    /// The origin every billable reading of a period states, or `None`.
    ///
    /// Read per interval off the version-resolved relation, because a read
    /// through `collect_by_channel` folds attribute columns from the newest
    /// contributing delivery and would lend one delivery's origin to every
    /// interval of the channel. A period answers with an origin only when each
    /// of its billable readings states the same one: a period one reading of
    /// which the customer took and another of which nobody named has no single
    /// Ablesungsart, and the invoice reports it as missing.
    async fn period_herkunft(
        &self,
        malo_id: &str,
        tenant: &str,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Option<crate::domain::AblesungHerkunft>, EdmError> {
        let billable = billable_qualities()
            .iter()
            .map(|q| format!("'{}'", quality_to_str(*q)))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            r#"SELECT "ablesung_herkunft" AS herkunft, COUNT(*) AS n
                 FROM "{table}"
                WHERE "tenant" = $1 AND "malo_id" = $2
                  AND "from" >= $3 AND "to" <= $4
                  AND "quality" IN ({billable})
                GROUP BY "ablesung_herkunft""#,
            table = self.store.resolved_table(),
        );
        let rows = self
            .store
            .query_with_params(
                &sql,
                vec![
                    ScalarValue::Utf8(Some(tenant.to_owned())),
                    ScalarValue::Utf8(Some(malo_id.to_owned())),
                    crate::server::ts_param(from),
                    crate::server::ts_param(to),
                ],
            )
            .await
            .and_then(|r| r.to_json())
            .map_err(store_err)?;
        Ok(match rows.as_slice() {
            [only] => only
                .get("herkunft")
                .and_then(serde_json::Value::as_str)
                .and_then(crate::domain::AblesungHerkunft::parse),
            _ => None,
        })
    }

    /// The billable Bezug intervals that cross an edge of the period.
    ///
    /// `reads` are the intervals starting inside `window`; those starting before
    /// it are looked up here, because a range read never returns them.
    async fn crossing_intervals(
        &self,
        malo_id: &str,
        tenant: &str,
        reads: &[MeterRead],
        (from, to): (OffsetDateTime, OffsetDateTime),
    ) -> Result<Vec<(OffsetDateTime, OffsetDateTime)>, EdmError> {
        let billable = billable_qualities()
            .iter()
            .map(|q| format!("'{}'", quality_to_str(*q)))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            r#"SELECT "from" AS von, "to" AS bis, "obis_code" AS obis
                 FROM "{table}"
                WHERE "tenant" = $1 AND "malo_id" = $2
                  AND "from" >= $3 AND "from" < $4 AND "to" > $4
                  AND "quality" IN ({billable})
                ORDER BY "from""#,
            table = self.store.resolved_table(),
        );
        let rows = self
            .store
            .query_with_params(
                &sql,
                vec![
                    ScalarValue::Utf8(Some(tenant.to_owned())),
                    ScalarValue::Utf8(Some(malo_id.to_owned())),
                    crate::server::ts_param(from - CROSSING_LOOKBACK),
                    crate::server::ts_param(from),
                ],
            )
            .await
            .and_then(|r| r.to_json())
            .map_err(store_err)?;
        let instant = |v: &serde_json::Value| {
            crate::surveillance::json_timestamp(v).ok_or_else(|| {
                EdmError::Internal(format!("unreadable interval bound {v} for MaLo {malo_id}"))
            })
        };
        let mut spans = Vec::with_capacity(rows.len() + reads.len());
        for row in &rows {
            let obis = row["obis"].as_str().and_then(|s| s.parse().ok());
            spans.push((instant(&row["von"])?, instant(&row["bis"])?, obis));
        }
        spans.extend(reads.iter().filter(|r| r.quality.is_billable()).map(|r| {
            let obis = r.obis_code.as_deref().and_then(|s| s.parse().ok());
            (r.dtm_from, r.dtm_to, obis)
        }));
        Ok(crossing_intervals(spans, from, to))
    }

    /// The weights of the days `spans` cover.
    async fn tagesgewichte(
        &self,
        tenant: &str,
        sparte: Sparte,
        spans: &[(OffsetDateTime, OffsetDateTime)],
    ) -> Result<Tagesgewichte, EdmError> {
        let tag = |at: Option<OffsetDateTime>| at.map(mako_fristen::berlin_date);
        let rows: Vec<(Date, Decimal)> = sqlx::query_as(
            "SELECT tag, gewicht FROM tagesgewichte
              WHERE tenant = $1 AND sparte = $2 AND tag BETWEEN $3 - 1 AND $4",
        )
        .bind(tenant)
        .bind(sparte.as_str())
        .bind(tag(spans.iter().map(|s| s.0).min()))
        .bind(tag(spans.iter().map(|s| s.1).max()))
        .fetch_all(&self.pool)
        .await
        .map_err(pg_err)?;
        Ok(Tagesgewichte(rows.into_iter().collect()))
    }

    /// The register at `kante`, computed between the readings around it with the
    /// share the energy is divided by, so the bill's Zählerstände and its kWh
    /// agree. The last reading before it where no later one is stored; `None`
    /// across a Zählerwechsel, where the register runs backwards.
    async fn zaehlerstand_am(
        &self,
        q: &BillingPeriodQuery,
        (melo, register): (&str, &str),
        kante: OffsetDateTime,
        gewichte: &Tagesgewichte,
    ) -> Result<Option<Decimal>, EdmError> {
        let nachbar = async |bedingung: &str| -> Result<Option<_>, EdmError> {
            let sql = format!(
                r#"SELECT "from" AS am, CAST("value" AS VARCHAR) AS stand
                     FROM "{table}"
                    WHERE "tenant" = $1 AND "malo_id" = $2 AND "melo_id" = $3
                      AND "obis_code" = $4 AND {bedingung}
                    LIMIT 1"#,
                table = self.zsg.resolved_table(),
            );
            let text = |s: &str| ScalarValue::Utf8(Some(s.to_owned()));
            let rows = self
                .zsg
                .query_with_params(
                    &sql,
                    vec![
                        text(&q.tenant),
                        text(&q.malo_id),
                        text(melo),
                        text(register),
                        crate::server::ts_param(kante),
                    ],
                )
                .await
                .and_then(|r| r.to_json())
                .map_err(store_err)?;
            Ok(rows.first().and_then(|r| {
                Some((
                    crate::surveillance::json_timestamp(&r["am"])?,
                    r["stand"].as_str()?.parse::<Decimal>().ok()?,
                ))
            }))
        };
        let Some((von, vorher)) = nachbar(r#""from" <= $5 ORDER BY "from" DESC"#).await? else {
            return Ok(None);
        };
        if von == kante {
            return Ok(Some(vorher));
        }
        let Some((bis, nachher)) = nachbar(r#""from" > $5 ORDER BY "from" ASC"#).await? else {
            return Ok(Some(vorher));
        };
        Ok(gewichte
            .anteil_vor(kante, (von, bis), |d| period_window(q.sparte, d, d).ok())
            .filter(|_| nachher >= vorher)
            .map(|anteil| vorher + bis_kante(nachher - vorher, anteil)))
    }

    /// The Zählerstände at the edges of a period an interval was divided for.
    async fn abgegrenzte_zaehlerstaende(
        &self,
        q: &BillingPeriodQuery,
        (from, to): (OffsetDateTime, OffsetDateTime),
        gewichte: &Tagesgewichte,
    ) -> Result<crate::domain::PeriodZaehlerstaende, EdmError> {
        let Some((melo, register)) = self.dominant_register(&q.malo_id, &q.tenant).await? else {
            return Ok(crate::domain::PeriodZaehlerstaende::default());
        };
        let register = (melo.as_str(), register.as_str());
        Ok(crate::domain::PeriodZaehlerstaende {
            anfang: self.zaehlerstand_am(q, register, from, gewichte).await?,
            ende: self.zaehlerstand_am(q, register, to, gewichte).await?,
            herkunft: None,
        })
    }

    /// The period's readings with every crossing interval cut at the edges, and
    /// `true` when one was.
    ///
    /// # Errors
    ///
    /// [`EdmError::IntervalCrossesPeriod`] when a day of a crossing interval has
    /// no weight.
    async fn abgegrenzte_reads(
        &self,
        q: &BillingPeriodQuery,
        reads: Vec<MeterRead>,
        window: (OffsetDateTime, OffsetDateTime),
    ) -> Result<(Vec<MeterRead>, Tagesgewichte, bool), EdmError> {
        let spans = self
            .crossing_intervals(&q.malo_id, &q.tenant, &reads, window)
            .await?;
        let Some(erster) = spans.iter().map(|s| s.0).min() else {
            return Ok((reads, Tagesgewichte::default(), false));
        };
        let gewichte = self.tagesgewichte(&q.tenant, q.sparte, &spans).await?;
        let (from, to) = window;
        // The scan selects by interval start, so the one reaching into the
        // period is read from its own beginning.
        let reads = if erster < from {
            read_all_channels(
                &self.store,
                &q.malo_id,
                &q.tenant,
                erster,
                to,
                Some(q.sparte),
                true,
            )
            .await?
        } else {
            reads
        };
        let mut out = Vec::with_capacity(reads.len());
        for mut read in reads {
            let span = (read.dtm_from, read.dtm_to);
            if span.1 <= from || span.0 >= to {
                continue;
            }
            if span.0 < from || span.1 > to {
                let bis = |kante| {
                    gewichte
                        .anteil_vor(kante, span, |d| period_window(q.sparte, d, d).ok())
                        .map(|anteil| bis_kante(read.quantity_kwh, anteil))
                };
                let (Some(vor), Some(ende)) = (bis(from), bis(to)) else {
                    return Err(crosses(&q.malo_id, span, (q.period_from, q.period_to)));
                };
                read.quantity_kwh = ende - vor;
                read.dtm_from = span.0.max(from);
                read.dtm_to = span.1.min(to);
            }
            out.push(read);
        }
        Ok((out, gewichte, true))
    }

    /// Aggregate a billing period from the resolved series and re-cache it.
    ///
    /// The read-through half of [`TimeSeriesRepository::billing_period`], split
    /// out so the cache-hit path can fall back to it — a cached row whose Sparte,
    /// quality, Messtyp or Arbeitsmenge does not decode is a row edmd did not
    /// write, and answering from it would put a guessed commodity, a
    /// non-billable flag or a zero consumption on an invoice.
    async fn recompute_billing_period(
        &self,
        q: &BillingPeriodQuery,
    ) -> Result<Option<MeterBillingPeriod>, EdmError> {
        // On-the-fly aggregation from the resolved series, over the commodity's
        // own balancing period (Gastag for Gas).
        let (from_ts, to_ts) = period_window(q.sparte, q.period_from, q.period_to)?;
        // Billable qualities only (§ 40a Abs. 2 EnWG), pushed into the scan.
        let reads: Vec<MeterRead> = read_all_channels(
            &self.store,
            &q.malo_id,
            &q.tenant,
            from_ts,
            to_ts,
            Some(q.sparte),
            true,
        )
        .await?;
        let (reads, gewichte, abgegrenzt) =
            self.abgegrenzte_reads(q, reads, (from_ts, to_ts)).await?;
        if reads.is_empty() {
            return Ok(None);
        }

        // The Arbeitsmenge is the **Bezug**, projected onto one canonical set of
        // registers: the resolved read spans every channel, and a prosumer's
        // Einspeisung or a dual-tariff meter's HT/NT split beside its total would
        // otherwise be summed into the invoiced figure (`domain::register`).
        let intervals = crate::domain::energy_intervals(&reads, EnergyDirection::Bezug);
        let total_kwh: Decimal = intervals.iter().map(MeterInterval::value).sum();
        // The tariff split, reported when the meter actually delivers one. It is
        // read off the HT/NT registers rather than the total, so it stays `None`
        // for a single-tariff meter instead of claiming a zero NT quantity.
        // Tarifstufe 1 is HT, 2 is NT (`ObisCode::tariff`).
        let tariff_sum = |stage: u8| -> Option<Decimal> {
            let sum: Decimal = reads
                .iter()
                .filter(|r| r.quality.is_billable())
                .filter_map(|r| {
                    let c: metering::ObisCode = r.obis_code.as_deref()?.parse().ok()?;
                    (c.is_import()
                        && crate::domain::register::is_energy_register(c)
                        && c.tariff() == Some(stage))
                    .then_some(r.quantity_kwh)
                })
                .sum();
            (sum != Decimal::ZERO).then_some(sum)
        };
        let arbeitsmenge_ht_kwh = tariff_sum(1);
        let arbeitsmenge_nt_kwh = tariff_sum(2);
        let Some(sparte) = reads.first().map(|r| r.sparte) else {
            return Ok(None);
        };
        let first_interval_min = intervals
            .first()
            .map(|iv| iv.duration().as_secs().unsigned_abs() / 60);
        // Two facts decide the Messtyp, and the interval length is only one of
        // them. An RLM meter and an intelligentes Messsystem both deliver a
        // quarter-hour series, so length alone can never name the iMSys — and
        // an iMSys that is never named makes the § 40b Abs. 3 monthly
        // Abrechnungsinformation undeliverable, § 41a dynamic billing
        // impossible and § 14a Modul 3 unbillable.
        //
        // The second fact is provenance: `IngestionSource::DirectPush` is the
        // Smart-Meter-Gateway door (`POST /api/v1/meter-reads/rlm/{malo}`,
        // reached over SM-PKI), so a value that arrived through it came from a
        // metering system within § 2 Satz 1 Nr. 7 MsbG. That is a recorded fact
        // about the delivery, not an inference from the shape of the data.
        let via_smgw = reads
            .iter()
            .any(|r| r.source == crate::domain::IngestionSource::DirectPush);
        let messtyp = match first_interval_min {
            Some(m) if m <= 15 && via_smgw => Messtyp::IMsys,
            Some(m) if m <= 60 => Messtyp::Rlm,
            _ => Messtyp::Slp,
        };
        // Peak demand is a **power**: the interval's energy divided by its own
        // length in hours. Hard-coding the ÷¼ h of a quarter-hour grid meant an
        // hourly RLM series — legitimate, and the norm for Gas — reported no
        // Leistungsmaximum at all, because no interval matched the filter.
        let spitzenleistung_kw = if messtyp == Messtyp::Rlm && sparte == Sparte::Strom {
            intervals.iter().filter_map(MeterInterval::demand_kw).max()
        } else {
            None
        };
        let worst_quality = crate::domain::worst_quality(&intervals);
        let ablesung_herkunft = self
            .period_herkunft(&q.malo_id, &q.tenant, from_ts, to_ts)
            .await?;

        // How much of the period the billable readings actually cover, measured
        // against the requested window rather than against the extent of the
        // data — measured against the data, a month whose last week never
        // arrived reports 100 %. A duration ratio in exact arithmetic, so it is
        // right at every resolution and on both DST days. The projection folds
        // tariff registers and so spans more than one channel, which is why it
        // is measured here rather than through `metering::aggregate`, whose
        // input is one channel's series.
        let coverage_pct = {
            let covered: i64 = intervals
                .iter()
                .map(|iv| {
                    (as_time(iv.to()).min(to_ts) - as_time(iv.from()).max(from_ts))
                        .whole_seconds()
                        .max(0)
                })
                .sum();
            let expected = (to_ts - from_ts).whole_seconds().max(1);
            (Decimal::from(covered) * Decimal::ONE_HUNDRED / Decimal::from(expected))
                .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
                .clamp(Decimal::ZERO, Decimal::ONE_HUNDRED)
        };

        // § 40 Abs. 2 Nr. 6 EnWG: an energy invoice must show the opening and
        // closing register reading. They come from the Zählerstandsgang, which
        // is why edmd stores it (BK6-24-174) — an aggregate that cannot fill
        // them builds an invoice missing a statutory line item.
        let zaehlerstaende = if abgegrenzt {
            self.abgegrenzte_zaehlerstaende(q, (from_ts, to_ts), &gewichte)
                .await
        } else {
            self.period_zaehlerstaende(&q.malo_id, from_ts, to_ts, &q.tenant)
                .await
        }
        .unwrap_or_else(|e| {
            // A missing pair is a gap on the invoice, not a wrong
            // Arbeitsmenge — so the aggregate still answers, and says so.
            tracing::warn!(
                malo_id = %q.malo_id, error = %e,
                "edmd: could not read the period's Zählerstände (§ 40 Abs. 2 Nr. 6 EnWG)"
            );
            crate::domain::PeriodZaehlerstaende::default()
        });
        let (zaehlerstand_anfang, zaehlerstand_ende) = (zaehlerstaende.anfang, zaehlerstaende.ende);
        // The Ablesungsart is that of the Zählerstände the invoice states when
        // it states both; otherwise that of the period's values.
        let ablesung_herkunft = if zaehlerstand_anfang.is_some() && zaehlerstand_ende.is_some() {
            zaehlerstaende.herkunft
        } else {
            ablesung_herkunft
        };

        let result = MeterBillingPeriod {
            malo_id: q.malo_id.clone(),
            period_from: q.period_from,
            period_to: q.period_to,
            messtyp,
            sparte,
            arbeitsmenge_kwh: total_kwh,
            arbeitsmenge_ht_kwh,
            arbeitsmenge_nt_kwh,
            spitzenleistung_kw,
            brennwert_kwh_per_m3: None,
            zustandszahl: None,
            coverage_pct,
            zaehlerstand_anfang,
            zaehlerstand_ende,
            quality: worst_quality,
            abgegrenzt,
            ablesung_herkunft,
            lastprofil: None,
            profil_typ: None,
        };

        // A divided interval is not cached: it rests on the weights beside the
        // readings, and only a reading evicts a cached window.
        if abgegrenzt {
            return Ok(Some(result));
        }

        // Cache the computed aggregate.
        //
        // The conflict target is the index's **column list**, not
        // `ON CONSTRAINT mbp_tenant_period_unique`. That name belongs to a
        // `CREATE UNIQUE INDEX`, and `ON CONFLICT ON CONSTRAINT` only accepts a
        // *table constraint*, so `ON CONFLICT ON CONSTRAINT` here makes
        // PostgreSQL reject every one of these statements with
        // "constraint … does not exist" — and a rejection discarded by
        // `let _ =` leaves the cache permanently empty while every billing read
        // recomputes from the resolved series.
        let cached = sqlx::query(
            // The tariff split is cached with the total. It is read back by the
            // cache-hit branch above, so leaving it out of the write made the
            // *same* period answer with an HT/NT split on the computing request
            // and without one on every request after it.
            r"INSERT INTO meter_billing_periods
                  (malo_id, period_from, period_to, messtyp, sparte,
                   arbeitsmenge_kwh, spitzenleistung_kw, quality, tenant,
                   arbeitsmenge_ht_kwh, arbeitsmenge_nt_kwh,
                   zaehlerstand_anfang, zaehlerstand_ende, coverage_pct,
                   ablesung_herkunft)
              VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
              ON CONFLICT (malo_id, period_from, period_to, tenant)
              DO UPDATE SET messtyp             = EXCLUDED.messtyp,
                            sparte              = EXCLUDED.sparte,
                            arbeitsmenge_kwh    = EXCLUDED.arbeitsmenge_kwh,
                            spitzenleistung_kw  = EXCLUDED.spitzenleistung_kw,
                            quality             = EXCLUDED.quality,
                            arbeitsmenge_ht_kwh = EXCLUDED.arbeitsmenge_ht_kwh,
                            arbeitsmenge_nt_kwh = EXCLUDED.arbeitsmenge_nt_kwh,
                            zaehlerstand_anfang = EXCLUDED.zaehlerstand_anfang,
                            zaehlerstand_ende   = EXCLUDED.zaehlerstand_ende,
                            coverage_pct        = EXCLUDED.coverage_pct,
                            ablesung_herkunft   = EXCLUDED.ablesung_herkunft,
                            computed_at         = now()",
        )
        .bind(&result.malo_id)
        .bind(result.period_from)
        .bind(result.period_to)
        .bind(messtyp_as_str(result.messtyp))
        .bind(result.sparte.as_str())
        .bind(result.arbeitsmenge_kwh)
        .bind(result.spitzenleistung_kw)
        .bind(quality_to_str(result.quality))
        .bind(&q.tenant)
        .bind(result.arbeitsmenge_ht_kwh)
        .bind(result.arbeitsmenge_nt_kwh)
        .bind(result.zaehlerstand_anfang)
        .bind(result.zaehlerstand_ende)
        .bind(result.coverage_pct)
        .bind(
            result
                .ablesung_herkunft
                .map(crate::domain::AblesungHerkunft::as_str),
        )
        .execute(&self.pool)
        .await;
        // A failed cache write is not a failed read — the aggregate is correct
        // either way — but it must be visible, not swallowed.
        if let Err(e) = cached {
            tracing::warn!(
                malo_id = %q.malo_id, error = %e,
                "edmd: could not cache the computed billing period"
            );
        }

        Ok(Some(result))
    }

    /// The displacements of a late delivery whose SQL effects are due, each with
    /// the value it displaced.
    ///
    /// A write that changed the current value is due. So is a `Duplicate` whose
    /// own row is still the current one: the resend of a delivery whose second
    /// transaction failed after the cold append, which meterstore answers as a
    /// duplicate. Its displaced value is read as known just before its own
    /// transaction time; `late_delivery_effects` then decides whether the
    /// effects already committed.
    async fn late_effects<'d>(
        &self,
        displacements: &'d [meterstore::session::Displacement],
    ) -> Result<Vec<(&'d meterstore::session::Displacement, Option<Prior>)>, EdmError> {
        let mut due = Vec::new();
        for d in displacements {
            if d.effect.changed_current_value() {
                let prior = d.superseded.as_ref().map(|p| Prior {
                    value: p.value,
                    quality: p.quality,
                });
                due.push((d, prior));
            } else if d.effect == meterstore::session::Effect::Duplicate
                && d.current() == &d.written
            {
                due.push((d, self.known_before(d).await?));
            }
        }
        Ok(due)
    }

    /// The value of `d`'s reading as known just before `d` was recorded.
    async fn known_before(
        &self,
        d: &meterstore::session::Displacement,
    ) -> Result<Option<Prior>, EdmError> {
        let Some(tenant) = d
            .identity
            .iter()
            .find(|(k, _)| k == "tenant")
            .map(|(_, v)| v)
        else {
            return Err(EdmError::Internal(
                "a measurement displacement lacks the tenant identity".into(),
            ));
        };
        let before = as_time(d.written.recorded_at) - time::Duration::microseconds(1);
        let store = self
            .store
            .as_known_at(store_timestamp(before)?)
            .await
            .map_err(store_err)?;
        let from = as_time(d.from);
        let to = d.to.map_or(from + time::Duration::minutes(15), as_time);
        let reads = read_all_channels(&store, &d.malo_id, tenant, from, to, None, false).await?;
        Ok(reads
            .into_iter()
            .find(|r| r.dtm_from == from && r.obis_code.as_deref() == Some(d.obis_code.as_str()))
            .map(|r| Prior {
                value: r.quantity_kwh,
                quality: r.quality,
            }))
    }

    /// As [`TimeSeriesRepository::query`], but reading the data **as it was known
    /// at** `as_of` — the § 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD) point-in-time (bitemporal)
    /// reconstruction.
    ///
    /// Backed by meterstore's `as_known_at`, which pins the row-level `recorded_at`
    /// transaction-time axis across **both** tiers and re-runs version resolution
    /// under that ceiling. So a correction delivered after `as_of`, **and an
    /// interval first stored after it**, are both invisible — the value returned is
    /// the one that was in force at that instant. Set membership is
    /// reconstructed, not overlaid: reverting corrected values from an audit
    /// table alone cannot hide a later-inserted interval.
    pub async fn query_as_of(
        &self,
        q: &TimeSeriesQuery,
        as_of: OffsetDateTime,
    ) -> Result<Vec<MeterRead>, EdmError> {
        let store = self
            .store
            .as_known_at(store_timestamp(as_of)?)
            .await
            .map_err(store_err)?;
        read_all_channels(&store, &q.malo_id, &q.tenant, q.from, q.to, q.sparte, false).await
    }
}

/// Map a stored [`MeterRead`] to a meterstore [`StoredSeries`] (one interval).
///
/// **Version scope carries the network operator (BDEW Codenummer), never the
/// tenant** — `sender_mp_id`; a reading without one is refused. The scope is derived from the
/// *interval* (`VersionScope::for_interval`), so a July reading corrected in
/// August still lands in July's scope.
/// The meterstore version a delivery resolves under.
///
/// Resolution has to follow the version the network operator assigned, not the
/// order deliveries arrived in — otherwise replaying an original after its
/// correction landed gives the stale value the higher version and supersedes
/// the correction. So a stated version is used as stated, through
/// `Version::mscons`: the strict constructor, so a malformed label fails at the
/// boundary instead of entering the resolved view, where a short version still
/// orders — wrongly but silently — within its scope.
///
/// A delivery that states none falls back to [`Version::arrival`], which derives
/// one from transaction time and reports `is_well_formed() == false` — the fact
/// that separates "the operator said so" from "we assigned one".
///
/// This is not a substitute for the wire version. Between two unversioned
/// deliveries, arrival order still decides, and a replayed original still wins.
/// Only a version off the wire fixes that, and the `process.completed` payload
/// does not carry one yet.
fn version_of(mscons: Option<u128>, recorded_at: OffsetDateTime) -> Result<Version, EdmError> {
    match mscons {
        Some(v) => Version::mscons(v).map_err(store_err),
        None => Version::arrival(store_timestamp(recorded_at)?).map_err(store_err),
    }
}

/// The next representable instant after `at`, for an inclusive upper bound.
///
/// meterstore's ranges are half-open `[from, to)`, and two of edmd's reading
/// questions are inclusive: "every Zählerstand in this window" and "the last one
/// **at or before** this bound" — a reading dated exactly at a period end did
/// hold at the period end, and § 40 Abs. 2 Nr. 6 EnWG puts that number on an
/// invoice. Instants are stored at microsecond precision, so one microsecond is
/// the smallest step that cannot skip a stored value.
fn inclusive_end(at: OffsetDateTime) -> OffsetDateTime {
    at + time::Duration::microseconds(1)
}

/// Read each interval with the assertion attributes of its own resolved delivery.
async fn interval_deliveries(
    store: &MeterStore,
    malo_id: &str,
    tenant: &str,
    from: OffsetDateTime,
    to: OffsetDateTime,
    sparte: Option<Sparte>,
    billable_only: bool,
) -> Result<Vec<StoredSeries>, EdmError> {
    let mut query = store
        .series(malo(malo_id)?)
        .map_err(store_err)?
        .column_eq(TENANT_COL, tenant_scope(tenant))
        .map_err(store_err)?
        .range(store_timestamp(from)?, store_timestamp(to)?);
    if billable_only {
        query = query.quality_in(&billable_qualities());
    }
    let mut deliveries = query.collect_deliveries().await.map_err(store_err)?;
    if let Some(sparte) = sparte {
        deliveries.retain(|d| d.sparte == sparte);
    }
    Ok(deliveries)
}

async fn read_all_channels(
    store: &MeterStore,
    malo_id: &str,
    tenant: &str,
    from: OffsetDateTime,
    to: OffsetDateTime,
    sparte: Option<Sparte>,
    billable_only: bool,
) -> Result<Vec<MeterRead>, EdmError> {
    let deliveries =
        interval_deliveries(store, malo_id, tenant, from, to, sparte, billable_only).await?;
    Ok(deliveries
        .iter()
        .flat_map(|d| {
            series_to_reads(
                &d.series,
                &d.extra,
                d.sparte,
                tenant,
                Some(as_time(d.recorded_at)),
            )
        })
        .collect())
}

// A register's default cadence may differ from the actual delivered grid.
fn interval_resolution(from: OffsetDateTime, to: OffsetDateTime) -> Option<metering::Resolution> {
    let span = to - from;
    if span.subsec_nanoseconds() != 0 {
        return None;
    }
    metering::Resolution::from_seconds(span.whole_seconds().try_into().ok()?)
}

/// A logical register is identified by its measuring location and OBIS code.
fn delivery_source(
    source: crate::domain::IngestionSource,
    operator: metering::ids::BdewCode,
    channel: &str,
    obis: Option<&str>,
    pid: Option<u32>,
) -> Result<MeasurementSource, EdmError> {
    use crate::domain::IngestionSource as Source;
    Ok(match source {
        Source::Mscons => MeasurementSource::Mscons {
            pid: pid
                .filter(|p| *p != 0)
                .ok_or_else(|| input_err("MSCONS delivery requires a PID"))?,
            message_ref: None,
            sender_mp_id: operator,
        },
        Source::Manual | Source::Estimated => MeasurementSource::ManualEntry {
            operator_id: operator.to_string(),
            reason: source.as_str().into(),
        },
        Source::DirectPush | Source::DirectGas | Source::ApiImport | Source::IotPush => {
            MeasurementSource::DeviceLog {
                device_id: channel.to_owned(),
                register: obis.map(str::to_owned),
            }
        }
        Source::AutoSubstitute | Source::Correction => {
            return Err(input_err("missing substitute or correction provenance"));
        }
    })
}

fn read_to_stored(
    r: &MeterRead,
    authored: Option<MeasurementSource>,
    arrival: Option<OffsetDateTime>,
    own: Option<&metering::ids::BdewCode>,
) -> Result<StoredSeries, EdmError> {
    quantity_mantissa(r.quantity_kwh)?;
    // An empty or reversed span carries no energy over time and is refused at
    // the boundary, before it can enter either tier.
    let interval = r.interval().map_err(input_err)?;
    let obis = r
        .obis_code
        .as_deref()
        .map(str::parse::<ObisCode>)
        .transpose()
        .map_err(input_err)?;
    // The operator that assigned the MSCONS version — the BDEW Codenummer of the
    // reporting NB/MSB, not the tenant.
    let operator = reading_operator(r.sender_mp_id.as_deref(), own)?;
    // The Bilanzierungsmonat the version scope names is Sparte-dependent: gas
    // balances on the Gastag, so 01.02. 03:00 still belongs to January.
    let scope = VersionScope::for_interval(operator, store_timestamp(r.dtm_from)?, r.sparte)
        .map_err(input_err)?;
    let recorded_at = storage_instant(r.valid_from_tx.unwrap_or_else(OffsetDateTime::now_utc));
    let version = version_of(r.mscons_version, arrival.unwrap_or(recorded_at))?;

    let source = match authored {
        Some(source) => source,
        None => delivery_source(
            r.source,
            operator,
            r.melo_id.as_deref().unwrap_or(&r.malo_id),
            r.obis_code.as_deref(),
            Some(r.pid),
        )?,
    };
    let mut series = MeasurementSeries::new(
        malo(&r.malo_id)?,
        obis,
        vec![interval],
        source,
        store_timestamp(recorded_at)?,
    );
    // A MeLo is optional on a reading; when present it must be a real
    // Zählpunktbezeichnung, so a malformed one is refused here rather than
    // stored as a string nobody can resolve.
    series.resolution = interval_resolution(r.dtm_from, r.dtm_to);
    series.melo_id = r
        .melo_id
        .as_deref()
        .map(|m| {
            m.parse::<metering::MeloId>()
                .map_err(|e: metering::ParseError| input_err(format!("not a MeLo-ID: {m} ({e})")))
        })
        .transpose()?;

    Ok(StoredSeries::of(
        r.sparte,
        series,
        ScopedVersion::new(scope, version),
        store_timestamp(recorded_at)?,
    )
    .in_unit(crate::domain::register::stored_unit(r.sparte, obis))
    .with_extra(
        "market_context",
        ScalarValue::Utf8(Some(format!("{} {}", r.sparte.as_str(), r.pid))),
    )
    .with_extra("tenant", ScalarValue::Utf8(Some(r.tenant.clone())))
    // Provenance the MeasurementSeries cannot carry — recovered verbatim on
    // read-back rather than defaulted (see `series_to_reads`).
    .with_extra(
        "source",
        ScalarValue::Utf8(Some(r.source.as_str().to_owned())),
    )
    .with_extra("sender_mp_id", ScalarValue::Utf8(r.sender_mp_id.clone()))
    .with_extra(
        "allocation_version",
        ScalarValue::Utf8(Some(r.allocation_version.clone())),
    )
    .with_extra(
        "ablesung_herkunft",
        ScalarValue::Utf8(r.ablesung_herkunft.map(|h| h.as_str().to_owned())),
    ))
}

/// Only displacements that become current affect billing and confirmation.
fn reading_effects(
    source: crate::domain::IngestionSource,
) -> Result<Vec<ApplicationStatement>, EdmError> {
    Ok(vec![
        ApplicationStatement::new(
            r#"UPDATE estimated_read_confirmations c
          SET status='BESTAETIGT', resolved_at=now(), resolved_by=$1
          FROM meterstore_written w
          WHERE w.effect IN ('INSERTED','SUPERSEDED') AND w.quality IN ('MEASURED','CORRECTED')
            AND c.tenant=w.identity->>'tenant' AND c.malo_id=w.malo_id
            AND c.dtm_from=w."from" AND c.obis_code_norm=w.obis_code
            AND c.status IN ('OFFEN','UEBERFAELLIG')"#,
        )
        .map_err(store_err)?
        .bind(source.as_str()),
        ApplicationStatement::new(
            r#"INSERT INTO estimated_read_confirmations
              (tenant, malo_id, dtm_from, dtm_to, obis_code_norm, quality)
            SELECT identity->>'tenant', malo_id, "from", "to", obis_code, quality
              FROM meterstore_written WHERE effect IN ('INSERTED','SUPERSEDED')
              AND quality IN ('ESTIMATED','SUBSTITUTED')
            ON CONFLICT (tenant, malo_id, dtm_from, obis_code_norm) DO NOTHING"#,
        )
        .map_err(store_err)?,
        ApplicationStatement::new(
            r#"DELETE FROM meter_billing_periods p USING meterstore_written w
          WHERE w.effect IN ('INSERTED','SUPERSEDED')
            AND p.tenant=w.identity->>'tenant' AND p.malo_id=w.malo_id
            AND p.period_from <= (w."to" AT TIME ZONE 'Europe/Berlin')::date
            AND p.period_to >= (w."from" AT TIME ZONE 'Europe/Berlin')::date"#,
        )
        .map_err(store_err)?,
    ])
}

pub(crate) struct ObservedReading {
    pub read: MeterRead,
    pub version: ScopedVersion,
}

impl MeterStoreTimeSeriesRepository {
    pub(crate) async fn substitution_inputs(
        &self,
        q: &TimeSeriesQuery,
    ) -> Result<Vec<ObservedReading>, EdmError> {
        let deliveries = interval_deliveries(
            &self.store,
            &q.malo_id,
            &q.tenant,
            q.from,
            q.to,
            q.sparte,
            false,
        )
        .await?;
        Ok(deliveries
            .iter()
            .flat_map(|d| {
                series_to_reads(
                    &d.series,
                    &d.extra,
                    d.sparte,
                    &q.tenant,
                    Some(as_time(d.recorded_at)),
                )
                .into_iter()
                .map(|read| ObservedReading {
                    read,
                    version: d.version.clone(),
                })
            })
            .collect())
    }

    async fn enrol(
        &self,
        reads: &[MeterRead],
        stored: &mut [StoredSeries],
    ) -> Result<(), EdmError> {
        // Keyed on `(natural id, retention epoch)`: § 60 Abs. 6 MsbG comes due
        // per value, so a subject reference belongs to one collection year and a
        // batch straddling New Year carries two. The instant is the reading's
        // own, never `now()` — a backfill of 2024 must carry 2024's reference.
        let mut subjects: HashMap<(String, i32), String> = HashMap::new();
        for (r, delivery) in reads.iter().zip(stored) {
            let natural = subject_natural_id(&r.tenant, &r.malo_id);
            let start = store_timestamp(r.dtm_from)?;
            let key = (
                natural.clone(),
                meterstore::erasure::retention_epoch(start, r.sparte),
            );
            let subject = match subjects.get(&key) {
                Some(s) => s.clone(),
                None => {
                    let s = registry(&self.store)?
                        .register(&natural, start, r.sparte)
                        .await
                        .map_err(store_err)?
                        .as_str()
                        .to_owned();
                    subjects.insert(key, s.clone());
                    s
                }
            };
            delivery
                .extra
                .insert("subject_ref".into(), ScalarValue::Utf8(Some(subject)));
        }

        Ok(())
    }

    pub(crate) async fn store_substitutes(
        &self,
        validated: ValidatedReads,
        observed: HashMap<OffsetDateTime, ObservedReading>,
        evidence: HashMap<OffsetDateTime, metering::vee::substitute::Substitute>,
        operator: String,
        land: Option<String>,
    ) -> Result<(), EdmError> {
        let reads = validated.as_slice();
        let mut stored = Vec::with_capacity(reads.len());
        let mut starts = Vec::with_capacity(reads.len());
        let mut reasons = Vec::with_capacity(reads.len());
        for r in reads {
            require_tenant(&self.store, &r.tenant)?;
            let slot = evidence
                .get(&r.dtm_from)
                .filter(|s| storage_instant(as_time(s.to)) == r.dtm_to && s.value == r.quantity_kwh)
                .ok_or_else(|| input_err("substitute lacks matching calculation evidence"))?;
            starts.push(slot.from);
            reasons.push(slot.reason.as_str().to_owned());
            let mut delivery = read_to_stored(
                r,
                Some(MeasurementSource::from(slot)),
                None,
                self.own_operator.as_ref(),
            )?
            .with_extra(
                "write_ref",
                ScalarValue::Utf8(Some(uuid::Uuid::new_v4().to_string())),
            );
            let obis = normalise_obis(r.obis_code.as_deref());
            if let Some(prior) = observed.get(&r.dtm_from) {
                let old = &prior.read;
                if old.quality.is_billable()
                    || old.dtm_to != r.dtm_to
                    || old.malo_id != r.malo_id
                    || old.tenant != r.tenant
                    || old.sparte != r.sparte
                    || normalise_obis(old.obis_code.as_deref()) != obis
                    || Some(old.quantity_kwh) != slot.original
                {
                    return Err(input_err("substitute does not match a rejected reading"));
                }
                delivery.version = prior.version.clone();
            } else {
                if slot.original.is_some() {
                    return Err(input_err("missing substitute predecessor"));
                }
                delivery.version =
                    ScopedVersion::new(delivery.version.scope().clone(), Version::ABSENT);
            }
            stored.push(delivery);
        }
        self.enrol(reads, &mut stored).await?;
        // A run targets one register. Pair its reasons with the actual
        // displacements by instant, independently of storage order.
        let mut statements = reading_effects(crate::domain::IngestionSource::AutoSubstitute)?;
        statements.push(ApplicationStatement::new(r#"WITH logged AS (
            INSERT INTO substitute_value_log
                (malo_id, dtm_from, dtm_to, reason, substitute_kwh, original_kwh, created_by, tenant, bundesland)
            SELECT w.malo_id, w."from", w."to", r.reason, w.value, w.prior_value, $3, w.identity->>'tenant', $4
            FROM meterstore_written w JOIN unnest($1::timestamptz[], $2::text[]) r(start_at, reason)
              ON w."from"=r.start_at WHERE w.effect IN ('INSERTED','SUPERSEDED')
            RETURNING dtm_from, reason
        )
        INSERT INTO meter_read_corrections
            (malo_id, dtm_from, dtm_to, obis_code_norm, original_kwh, original_quality,
             corrected_kwh, corrected_quality, reason, source, corrected_by, tenant)
        SELECT w.malo_id, w."from", w."to", w.obis_code, w.prior_value, w.prior_quality,
               w.value, w.quality, l.reason, 'AUTO_SUBSTITUTE', $3, w.identity->>'tenant'
          FROM meterstore_written w JOIN logged l ON w."from"=l.dtm_from
         WHERE w.effect='SUPERSEDED'"#).map_err(store_err)?
            .bind(starts).bind(reasons).bind(operator).bind(land));
        self.store
            .correct_if_current_with(&stored, &statements)
            .await
            .map_err(store_err)?;
        Ok(())
    }
}

impl TimeSeriesRepository for MeterStoreTimeSeriesRepository {
    async fn store_receipt(&self, receipt: &MeterDataReceipt) -> Result<(), EdmError> {
        // Receipts remain an edmd business table — unchanged from pg/timeseries.
        sqlx::query(
            r"INSERT INTO meter_data_receipts
                  (process_id, pid, malo_id, sender_mp_id, message_ref, received_at, tenant)
              VALUES ($1, $2, $3, $4, $5, $6, $7)
              ON CONFLICT (process_id) DO NOTHING",
        )
        .bind(receipt.process_id)
        .bind(receipt.pid as i32)
        .bind(&receipt.malo_id)
        .bind(&receipt.sender_mp_id)
        .bind(&receipt.message_ref)
        .bind(receipt.received_at)
        .bind(&receipt.tenant)
        .execute(&self.pool)
        .await
        .map_err(pg_err)?;
        Ok(())
    }

    async fn store_reads(&self, reads: ValidatedReads) -> Result<(), EdmError> {
        let arrival = reads.arrival;
        let reads = reads.as_slice();
        if reads.is_empty() {
            return Ok(());
        }
        // Which door this batch came in by. Every caller builds a batch from one
        // ingest path, so the first row names it for the whole write; it is what
        // the § 147 AO audit rows below are attributed to.
        let batch_source = reads[0].source;
        if reads.iter().any(|r| r.source != batch_source) {
            return Err(input_err("one delivery must have one ingestion source"));
        }
        // Enrol each distinct MaLo as an erasure subject and stamp the pseudonymous
        // reference on every row it owns. meterstore refuses a write whose
        // subject_ref does not resolve to a live mapping, and Article 17 erasure
        // works by destroying that mapping — so registration has to precede the
        // append. `register` is idempotent, so a re-ingest is one lookup per MaLo.
        let mut stored = reads
            .iter()
            .map(|r| {
                require_tenant(&self.store, &r.tenant)?;
                read_to_stored(r, None, arrival, self.own_operator.as_ref())
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.enrol(reads, &mut stored).await?;
        let authored = batch_source.is_edmd_authored();
        let watermark = self.store.watermark().await.map_err(store_err)?.get();
        if authored
            || stored
                .iter()
                .all(|d| d.series.intervals[0].from() >= watermark)
        {
            let mut statements = reading_effects(batch_source)?;
            statements.push(
                ApplicationStatement::new(
                    r#"INSERT INTO meter_read_corrections
                (malo_id, dtm_from, dtm_to, obis_code_norm, original_kwh, original_quality,
                 corrected_kwh, corrected_quality, reason, source, corrected_by, tenant)
                SELECT malo_id, "from", "to", obis_code, prior_value, prior_quality,
                       value, quality, $1, $2, $3, identity->>'tenant'
                  FROM meterstore_written WHERE effect='SUPERSEDED'"#,
                )
                .map_err(store_err)?
                .bind(format!(
                    "Neulieferung über {} überschreibt gespeichertes Intervall (§ 146 Abs. 4 AO)",
                    batch_source.as_str()
                ))
                .bind(correction_source_of(batch_source))
                .bind(format!("edmd-ingest:{}", batch_source.as_str())),
            );
            if authored {
                // A manual entry without a reviewed predecessor may only fill
                // an empty slot. Replacements use the correction endpoint.
                for row in &mut stored {
                    row.version = ScopedVersion::new(row.version.scope().clone(), Version::ABSENT);
                }
                write_again_on_conflict(|| {
                    self.store.correct_if_current_with(&stored, &statements)
                })
                .await
                .map_err(store_err)?;
            } else {
                write_again_on_conflict(|| self.store.append_with(&stored, &statements))
                    .await
                    .map_err(store_err)?;
            }
            return Ok(());
        }
        // Late market deliveries retain wire ordering. Routed append returns
        // their displacements after publication, so SQL follows separately —
        // the cold tier cannot join a PostgreSQL transaction.
        let displacements = self
            .store
            .append(&stored)
            .await
            .map_err(store_err)?
            .displacements;
        let effects = self.late_effects(&displacements).await?;

        // ── § 60 Abs. 6 audit + § 60 Abs. 1 confirmation, from displacements ──
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        for (d, prior) in &effects {
            let tenant = d
                .identity
                .iter()
                .find(|(k, _)| k == "tenant")
                .map(|(_, v)| v)
                .ok_or_else(|| {
                    EdmError::Internal(
                        "a measurement displacement lacks the tenant identity".into(),
                    )
                })?;

            // The marker is what makes a resend complete a second transaction
            // that failed: present, the effects below committed already.
            let fresh = sqlx::query(
                r"INSERT INTO late_delivery_effects (tenant, malo_id, obis_code_norm, dtm_from, recorded_at)
                  VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            )
            .bind(tenant)
            .bind(&d.malo_id)
            .bind(&d.obis_code)
            .bind(as_time(d.from))
            .bind(as_time(d.written.recorded_at))
            .execute(&mut *tx)
            .await
            .map_err(pg_err)?
            .rows_affected()
                == 1;
            if !fresh {
                continue;
            }

            if let Some(prior) = prior {
                // A prior value stopped being current → immutable audit row.
                // § 146 Abs. 4 AO requires the superseded figure to stay
                // recoverable; the row is reconstructed from the write's own
                // report, never from a second read (which would race exactly
                // when two corrections arrive together).
                sqlx::query(
                    r"INSERT INTO meter_read_corrections
                          (malo_id, dtm_from, dtm_to, obis_code_norm,
                           original_kwh, original_quality, corrected_kwh, corrected_quality,
                           reason, source, corrected_by, tenant)
                      VALUES ($1,$2,$9,$3,$4,$5,$6,$7,$10,$11,$12,$8)",
                )
                .bind(&d.malo_id)
                .bind(as_time(d.from))
                .bind(&d.obis_code)
                .bind(prior.value)
                .bind(quality_to_str(prior.quality))
                .bind(d.written.value)
                .bind(quality_to_str(d.written.quality))
                .bind(tenant)
                .bind(d.to.map(as_time))
                .bind(format!(
                    "Neulieferung über {door} überschreibt gespeichertes Intervall \
                     (§ 146 Abs. 4 AO)",
                    door = batch_source.as_str()
                ))
                .bind(correction_source_of(batch_source))
                .bind(format!("edmd-ingest:{}", batch_source.as_str()))
                .execute(&mut *tx)
                .await
                .map_err(pg_err)?;
            }

            // § 60 Abs. 1: a measured/corrected value discharges an open
            // confirmation; an estimated/substituted one opens the obligation.
            match d.written.quality {
                QualityFlag::Measured | QualityFlag::Corrected => {
                    sqlx::query(
                        r"UPDATE estimated_read_confirmations
                          SET status='BESTAETIGT', resolved_at=now(), resolved_by=$5
                          WHERE tenant=$4 AND malo_id=$1 AND dtm_from=$2 AND obis_code_norm=$3
                            AND status IN ('OFFEN','UEBERFAELLIG')",
                    )
                    .bind(&d.malo_id)
                    .bind(as_time(d.from))
                    .bind(&d.obis_code)
                    .bind(tenant)
                    .bind(batch_source.as_str())
                    .execute(&mut *tx)
                    .await
                    .map_err(pg_err)?;
                }
                QualityFlag::Estimated | QualityFlag::Substituted => {
                    sqlx::query(
                        r"INSERT INTO estimated_read_confirmations
                              (tenant, malo_id, dtm_from, dtm_to, obis_code_norm, quality)
                          VALUES ($1,$2,$3,$6,$4,$5)
                          ON CONFLICT (tenant, malo_id, dtm_from, obis_code_norm) DO NOTHING",
                    )
                    .bind(tenant)
                    .bind(&d.malo_id)
                    .bind(as_time(d.from))
                    .bind(&d.obis_code)
                    .bind(quality_to_str(d.written.quality))
                    .bind(d.to.map(as_time))
                    .execute(&mut *tx)
                    .await
                    .map_err(pg_err)?;
                }
                _ => {}
            }
        }

        // Invalidate any cached billing-period aggregate the readings fall inside
        // — unchanged obligation from pg/timeseries.
        let periods: Vec<(String, String, OffsetDateTime, OffsetDateTime)> = {
            let mut acc: std::collections::HashMap<(&str, &str), (OffsetDateTime, OffsetDateTime)> =
                std::collections::HashMap::new();
            for r in reads {
                let e = acc
                    .entry((r.tenant.as_str(), r.malo_id.as_str()))
                    .or_insert((r.dtm_from, r.dtm_to));
                e.0 = e.0.min(r.dtm_from);
                e.1 = e.1.max(r.dtm_to);
            }
            acc.into_iter()
                .map(|((t, m), (from, to))| (t.to_owned(), m.to_owned(), from, to))
                .collect()
        };
        for (tenant, malo_id, from, to) in periods {
            sqlx::query(
                r"DELETE FROM meter_billing_periods
                  WHERE tenant = $1 AND malo_id = $2
                    AND period_from <= $4::date AND period_to >= $3::date",
            )
            .bind(tenant)
            .bind(&malo_id)
            // Period bounds are Berlin calendar dates, so the reads' overlap
            // window must be expressed in Berlin days too.
            .bind(mako_fristen::berlin_date(from))
            .bind(mako_fristen::berlin_date(to))
            .execute(&mut *tx)
            .await
            .map_err(pg_err)?;
        }

        tx.commit().await.map_err(pg_err)
    }

    async fn query(&self, q: &TimeSeriesQuery) -> Result<Vec<MeterRead>, EdmError> {
        read_all_channels(
            &self.store,
            &q.malo_id,
            &q.tenant,
            q.from,
            q.to,
            q.sparte,
            false,
        )
        .await
    }

    async fn receipts(
        &self,
        malo_id: &str,
        from: OffsetDateTime,
        to: OffsetDateTime,
        tenant: &str,
    ) -> Result<Vec<MeterDataReceipt>, EdmError> {
        // Business table — unchanged from pg/timeseries.
        let rows = sqlx::query(
            r"SELECT process_id, pid, malo_id, sender_mp_id, message_ref, received_at, tenant
              FROM meter_data_receipts
              WHERE malo_id = $1 AND received_at >= $2 AND received_at <= $3 AND tenant = $4
              ORDER BY received_at DESC",
        )
        .bind(malo_id)
        .bind(from)
        .bind(to)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(pg_err)?;
        rows.into_iter().map(|row| row_to_receipt(&row)).collect()
    }

    async fn imbalance(
        &self,
        malo_id: &str,
        from: Date,
        to: Date,
        tenant: &str,
        sparte: Sparte,
        bilanziert_kwh: Decimal,
    ) -> Result<ImbalanceReport, EdmError> {
        // Aggregate over the tier-split resolved series. The window is the
        // commodity's balancing period: calendar days for Strom, the
        // 06:00–06:00 Gastag for Gas.
        let (from_ts, to_ts) = period_window(sparte, from, to)?;
        // Only billable qualities enter the saldo — the FAULTY/UNKNOWN filter is
        // pushed into the scan rather than applied after materialising the
        // series.
        let reads = read_all_channels(
            &self.store,
            malo_id,
            tenant,
            from_ts,
            to_ts,
            Some(sparte),
            true,
        )
        .await?;
        // The saldo settles what was metered in the period against what was
        // booked for it, so a divided interval has no place in it.
        if let Some(span) = self
            .crossing_intervals(malo_id, tenant, &reads, (from_ts, to_ts))
            .await?
            .first()
        {
            return Err(crosses(malo_id, *span, (from, to)));
        }
        if reads.is_empty() {
            return Err(EdmError::NoData {
                malo_id: malo_id.to_owned(),
                from: from.to_string(),
                to: to.to_string(),
            });
        }
        // A Mehr-/Mindermengensaldo settles the **grid draw**, so the series is
        // projected onto the Bezug registers before it is summed. The resolved
        // read spans every channel the measuring point reported, and folding
        // those together would settle a prosumer's Bezug plus its Einspeisung,
        // or a dual-tariff meter's consumption twice over (`domain::register`).
        let intervals = crate::domain::energy_intervals(&reads, EnergyDirection::Bezug);
        let gemessen: Decimal = intervals.iter().map(MeterInterval::value).sum();
        // The GPKE Kap. 8.4 arithmetic and its sign convention come from
        // `metering`, not from a second implementation here.
        let saldo = metering::billing::imbalance::ImbalanceSaldo::new(gemessen, bilanziert_kwh)
            .ok_or_else(|| {
                input_err(format!(
                    "the saldo of {gemessen} kWh against {bilanziert_kwh} kWh leaves the decimal range"
                ))
            })?;
        // The worst quality that actually contributed, not a fixed `UNKNOWN` —
        // a saldo built partly from Ersatzwerte is a different fact from one
        // built entirely from measurements, and the settlement side must see it.
        let quality = crate::domain::worst_quality(&intervals);
        Ok(ImbalanceReport {
            malo_id: malo_id.to_owned(),
            period_from: from,
            period_to: to,
            sparte,
            gemessen_kwh: saldo.actual_kwh(),
            bilanziert_kwh: saldo.bilanziert_kwh(),
            mehrmenge_kwh: saldo.mehr_kwh(),
            mindermenge_kwh: saldo.minder_kwh(),
            delta_kwh: saldo.delta_kwh(),
            delta_pct: saldo.delta_pct(),
            quality,
            interval_count: intervals.len(),
        })
    }

    async fn latest_read(
        &self,
        malo_id: &str,
        tenant: &str,
    ) -> Result<Option<MeterRead>, EdmError> {
        // The newest interval is resolved with `ORDER BY from DESC LIMIT 1` at the
        // storage layer rather than by loading the whole history and taking the
        // maximum in memory.
        let resolved = self
            .store
            .series(malo(malo_id)?)
            .map_err(store_err)?
            .column_eq(TENANT_COL, tenant_scope(tenant))
            .map_err(store_err)?
            .latest_resolved()
            .await
            .map_err(store_err)?;
        Ok(resolved.and_then(|r| {
            series_to_reads(&r.series, &r.extra, r.sparte, tenant, None)
                .into_iter()
                .next()
        }))
    }

    async fn billing_period(
        &self,
        q: &BillingPeriodQuery,
    ) -> Result<Option<MeterBillingPeriod>, EdmError> {
        // 1. Cached aggregate (business table).
        let pre = sqlx::query(
            r"SELECT messtyp, sparte, arbeitsmenge_kwh, spitzenleistung_kw,
                     arbeitsmenge_ht_kwh, arbeitsmenge_nt_kwh,
                     brennwert_kwh_per_m3, zustandszahl,
                     zaehlerstand_anfang, zaehlerstand_ende, quality, coverage_pct,
                     ablesung_herkunft
              FROM meter_billing_periods
              WHERE malo_id = $1 AND period_from = $2 AND period_to = $3 AND tenant = $4",
        )
        .bind(&q.malo_id)
        .bind(q.period_from)
        .bind(q.period_to)
        .bind(&q.tenant)
        .fetch_optional(&self.pool)
        .await
        .map_err(pg_err)?;

        if let Some(row) = pre {
            let dec = |c: &str| row.try_get::<Option<Decimal>, _>(c).ok().flatten();
            // A cache row that cannot be decoded is not a cache miss and not a
            // zero — it is a row edmd did not write, and answering from it would
            // put a guessed Sparte, a non-billable quality, an SLP
            // classification or a zero consumption on an invoice. The read falls
            // through to the on-the-fly aggregation instead, which recomputes
            // from the resolved series and rewrites the row.
            let decoded = (|| {
                let sparte = str_to_sparte(&row.try_get::<String, _>("sparte").ok()?)?;
                let quality = str_to_quality(&row.try_get::<String, _>("quality").ok()?)?;
                let messtyp = messtyp_from_str(&row.try_get::<String, _>("messtyp").ok()?)?;
                // The billed quantity belongs to the same invariant: a cached
                // row whose Arbeitsmenge does not decode is not a zero-
                // consumption period, and answering with one bills the standing
                // charges and states no consumption at all.
                let arbeitsmenge_kwh = row.try_get::<Decimal, _>("arbeitsmenge_kwh").ok()?;
                let coverage_pct = row.try_get::<Decimal, _>("coverage_pct").ok()?;
                // NULL is a period whose readings state no origin; a label
                // edmd does not know is a row it did not write.
                let ablesung_herkunft =
                    match row.try_get::<Option<String>, _>("ablesung_herkunft").ok()? {
                        None => None,
                        Some(h) => Some(crate::domain::AblesungHerkunft::parse(&h)?),
                    };
                Some((
                    sparte,
                    quality,
                    messtyp,
                    arbeitsmenge_kwh,
                    coverage_pct,
                    ablesung_herkunft,
                ))
            })();
            let Some((sparte, quality, messtyp, arbeitsmenge_kwh, coverage_pct, ablesung_herkunft)) =
                decoded
            else {
                tracing::warn!(
                    malo_id = %q.malo_id,
                    "edmd: cached billing period holds an unreadable sparte/quality/messtyp/\
                     arbeitsmenge — recomputing"
                );
                return self.recompute_billing_period(q).await;
            };
            return Ok(Some(MeterBillingPeriod {
                malo_id: q.malo_id.clone(),
                period_from: q.period_from,
                period_to: q.period_to,
                messtyp,
                sparte,
                arbeitsmenge_kwh,
                coverage_pct,
                arbeitsmenge_ht_kwh: dec("arbeitsmenge_ht_kwh"),
                arbeitsmenge_nt_kwh: dec("arbeitsmenge_nt_kwh"),
                spitzenleistung_kw: dec("spitzenleistung_kw"),
                brennwert_kwh_per_m3: dec("brennwert_kwh_per_m3"),
                zustandszahl: dec("zustandszahl"),
                zaehlerstand_anfang: dec("zaehlerstand_anfang"),
                zaehlerstand_ende: dec("zaehlerstand_ende"),
                quality,
                abgegrenzt: false,
                ablesung_herkunft,
                lastprofil: None,
                profil_typ: None,
            }));
        }

        self.recompute_billing_period(q).await
    }

    async fn record_gas_quality(
        &self,
        q: &crate::domain::GasQualityRecord,
    ) -> Result<u64, EdmError> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;

        // 1. The delivery itself. A re-delivery for the same period supersedes
        //    the previous values rather than appending a second row — the grid
        //    operator's latest published Brennwert for a month is the one that
        //    settles it.
        sqlx::query(
            r"INSERT INTO gas_quality_data
                  (malo_id, period_from, period_to, brennwert_kwh_per_m3,
                   zustandszahl, source_pid, tenant)
              VALUES ($1,$2,$3,$4,$5,$6,$7)
              ON CONFLICT (malo_id, period_from, period_to, tenant) DO UPDATE
                  SET brennwert_kwh_per_m3 =
                          COALESCE(EXCLUDED.brennwert_kwh_per_m3,
                                   gas_quality_data.brennwert_kwh_per_m3),
                      zustandszahl =
                          COALESCE(EXCLUDED.zustandszahl, gas_quality_data.zustandszahl),
                      source_pid  = COALESCE(EXCLUDED.source_pid, gas_quality_data.source_pid),
                      received_at = now()",
        )
        .bind(&q.malo_id)
        .bind(q.period_from)
        .bind(q.period_to)
        .bind(q.brennwert_kwh_per_m3)
        .bind(q.zustandszahl)
        .bind(q.source_pid.map(|p| p as i32))
        .bind(&q.tenant)
        .execute(&mut *tx)
        .await
        .map_err(pg_err)?;

        // 2. Backfill cached billing-period aggregates that overlap the period
        //    and are still missing their gas factors. Bounded by the delivery's
        //    own period: an unqualified update patched every period the MaLo
        //    ever had with whatever month happened to arrive last.
        let result = sqlx::query(
            r"UPDATE meter_billing_periods
              SET brennwert_kwh_per_m3 = COALESCE($2, brennwert_kwh_per_m3),
                  zustandszahl        = COALESCE($3, zustandszahl)
              WHERE malo_id = $1 AND tenant = $4
                AND period_from <= $6 AND period_to >= $5
                AND (brennwert_kwh_per_m3 IS NULL OR zustandszahl IS NULL)",
        )
        .bind(&q.malo_id)
        .bind(q.brennwert_kwh_per_m3)
        .bind(q.zustandszahl)
        .bind(&q.tenant)
        .bind(q.period_from)
        .bind(q.period_to)
        .execute(&mut *tx)
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(result.rows_affected())
    }

    async fn store_corrections(
        &self,
        tenant: &str,
        records: &[CorrectionRecord],
    ) -> Result<Vec<uuid::Uuid>, EdmError> {
        use crate::domain::CorrectionSource;

        require_tenant(&self.store, tenant)?;
        if records.is_empty() {
            return Ok(Vec::new());
        }
        if records.iter().any(|r| r.correction_id.is_some()) {
            let watermark = self.store.watermark().await.map_err(store_err)?.get();
            if records.iter().any(|r| r.dtm_from < as_time(watermark)) {
                self.store.resolve_intents().await.map_err(store_err)?;
            }
        }
        let mut statements = reading_effects(crate::domain::IngestionSource::Correction)?;
        let mut stored = Vec::with_capacity(records.len());
        let mut ids = Vec::with_capacity(records.len());
        let mut seen_ids = std::collections::HashSet::new();
        for rec in records {
            quantity_mantissa(rec.original_kwh)?;
            quantity_mantissa(rec.corrected_kwh)?;
            let from = storage_instant(rec.dtm_from);
            let to = storage_instant(rec.dtm_to);
            if from >= to {
                return Err(input_err(
                    "correction interval must span at least one stored microsecond",
                ));
            }
            // 1. Immutable audit row — the original value is carried by the
            //    correction request itself. § 147 Abs. 1 AO / GoBD: the record
            //    of the superseded figure is a Buchungsbeleg and must stay
            //    unveränderbar (§ 146 Abs. 4 AO).
            let source_str = match rec.source {
                CorrectionSource::MsconsUpdate => "MSCONS_UPDATE",
                CorrectionSource::Operator => "OPERATOR",
                CorrectionSource::AutoSubstitute => "AUTO_SUBSTITUTE",
                CorrectionSource::ImsysDirectPush => "IMSYS_DIRECT_PUSH",
                CorrectionSource::Other => "OTHER",
            };
            let obis_norm = normalise_obis(rec.obis_code.as_deref());
            let correction_id = rec.correction_id.unwrap_or_else(uuid::Uuid::new_v4);
            if !seen_ids.insert(correction_id) {
                return Err(input_err("duplicate correction_id in batch"));
            }
            ids.push(correction_id);
            // Meterstore compares assertion columns for retries. Equal amounts
            // alone cannot identify the author or the reason for a correction.
            use sha2::{Digest, Sha256};
            let write_ref = hex::encode(Sha256::digest(
                serde_json::to_vec(&(tenant, correction_id, rec)).map_err(input_err)?,
            ));
            // Receipts remain authoritative after a later value wins the slot.
            if rec.correction_id.is_some() {
                let recorded: Option<Option<String>> = sqlx::query_scalar(
                    "SELECT write_ref FROM meter_read_corrections WHERE tenant=$1 AND correction_id=$2"
                ).bind(tenant).bind(correction_id).fetch_optional(&self.pool).await.map_err(pg_err)?;
                if let Some(reference) = recorded {
                    if reference.as_deref() == Some(write_ref.as_str()) {
                        continue;
                    }
                    return Err(input_err(
                        "correction_id already used for a different request",
                    ));
                }
            }
            let receipt = ApplicationStatement::new(
                r"INSERT INTO meter_read_corrections
                      (malo_id, dtm_from, dtm_to, obis_code_norm,
                       original_kwh, original_quality, corrected_kwh, corrected_quality,
                       reason, source, corrected_by, process_id, pid, tenant, correction_id, write_ref)
                  VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12::text::uuid,$13::bigint::int,$14,$15::text::uuid,$16)",
            ).map_err(store_err)?
            .bind(&rec.malo_id)
            .bind(store_timestamp(from)?)
            .bind(store_timestamp(to)?)
            .bind(&obis_norm)
            .bind(rec.original_kwh)
            .bind(quality_to_str(rec.original_quality))
            .bind(rec.corrected_kwh)
            .bind(quality_to_str(rec.corrected_quality))
            .bind(&rec.reason)
            .bind(source_str)
            .bind(rec.corrected_by.clone())
            .bind(rec.process_id.map(|id| id.to_string()))
            .bind(rec.pid)
            .bind(tenant)
            .bind(correction_id.to_string()).bind(&write_ref);

            // The stored register, month and parties identify exactly one value to
            // replace. A wider range can otherwise borrow an adjacent slot’s metadata.
            let original = self
                .store
                .series(malo(&rec.malo_id)?)
                .map_err(store_err)?
                .column_eq(TENANT_COL, tenant_scope(tenant))
                .map_err(store_err)?
                // The correction is about one register, so the read is too: a
                // measuring point reporting import beside export has two rows
                // at these instants and a series can describe only one.
                .obis(rec.obis_code.as_deref().unwrap_or_default())
                .map_err(store_err)?
                .range(store_timestamp(from)?, store_timestamp(to)?)
                .collect_deliveries()
                .await
                .map_err(store_err)?;
            let [original] = original.as_slice() else {
                return Err(input_err(
                    "a correction must match exactly one stored delivery",
                ));
            };
            let [interval] = original.series.intervals.as_slice() else {
                return Err(input_err("a correction must identify one stored interval"));
            };
            if interval.from() != store_timestamp(from)?
                || interval.to() != store_timestamp(to)?
                || interval.value() != rec.original_kwh
                || interval.quality() != rec.original_quality
            {
                return Err(input_err(
                    "the original span, quantity and quality must match the stored reading",
                ));
            }
            statements.push(receipt);

            let sparte = original.sparte;
            let operator = extra_str(&original.extra, "sender_mp_id");
            let corrected = MeterRead {
                malo_id: rec.malo_id.clone(),
                melo_id: original.series.melo_id.map(|m| m.to_string()),
                dtm_from: from,
                dtm_to: to,
                quantity_kwh: rec.corrected_kwh,
                quality: rec.corrected_quality,
                pid: rec.pid.unwrap_or(0),
                sparte,
                obis_code: rec.obis_code.clone(),
                tenant: tenant.to_owned(),
                source: crate::domain::IngestionSource::Correction,
                push_session: None,
                quality_warnings: None,
                // Preserve the original operator so the correction lands in the same
                // version scope as the value it supersedes (see the read above).
                sender_mp_id: operator,
                allocation_version: "CORRECTION".to_owned(),
                valid_from_tx: Some(OffsetDateTime::now_utc()),
                mscons_version: None,
                ablesung_herkunft: None,
            };
            // A correction is another write to the subject store, so it carries
            // the same pseudonymous reference; `register` returns the existing one.
            let subject = registry(&self.store)?
                .register(
                    &subject_natural_id(tenant, &rec.malo_id),
                    store_timestamp(from)?,
                    sparte,
                )
                .await
                .map_err(store_err)?;
            // Submit all corrected values together after preparing every interval.
            let mut successor = read_to_stored(
                &corrected,
                Some(MeasurementSource::RetroactiveCorrection {
                    correction_ref: correction_id.to_string(),
                    corrected_by: rec
                        .corrected_by
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| input_err("correction requires an actor"))?,
                }),
                None,
                self.own_operator.as_ref(),
            )?
            .with_extra(
                "subject_ref",
                ScalarValue::Utf8(Some(subject.as_str().to_owned())),
            );
            successor
                .extra
                .insert("write_ref".into(), ScalarValue::Utf8(Some(write_ref)));
            // Compare against the exact version whose amount and quality we checked.
            successor.version = original.version.clone();
            stored.push(successor);
        }
        if !stored.is_empty() {
            self.store
                .correct_if_current_with(&stored, &statements)
                .await
                .map_err(store_err)?;
        }
        Ok(ids)
    }

    async fn store_readings_versioned(
        &self,
        readings: &[MeterReading],
        mscons_version: Option<u128>,
        arrival: OffsetDateTime,
    ) -> Result<u64, EdmError> {
        if readings.is_empty() {
            return Ok(0);
        }
        // One series carries a single subject, register, version scope and set of
        // assertion attributes. Each can vary within a delivered batch.
        #[derive(Eq, Hash, PartialEq)]
        struct RegisterDelivery<'a> {
            tenant: &'a str,
            malo: metering::MaloId,
            melo: metering::MeloId,
            obis: ObisCode,
            sparte: Sparte,
            scope: VersionScope,
            source: crate::domain::IngestionSource,
            sender: Option<&'a str>,
            mscons_pid: Option<u32>,
            origin: Option<crate::domain::AblesungHerkunft>,
        }

        let mut groups = HashMap::new();
        for r in readings {
            require_tenant(&self.zsg, &r.tenant)?;
            quantity_mantissa(r.zaehlerstand)?;
            let operator = reading_operator(r.sender_mp_id.as_deref(), self.own_operator.as_ref())?;
            let at = storage_instant(r.read_at);
            let key = RegisterDelivery {
                tenant: &r.tenant,
                malo: malo(&r.malo_id)?,
                melo: r
                    .melo_id
                    .as_deref()
                    .ok_or_else(|| input_err("a Zählerstand must name its Messlokation"))?
                    .parse()
                    .map_err(input_err)?,
                obis: r
                    .obis_code
                    .as_deref()
                    .ok_or_else(|| input_err("a Zählerstand must name its OBIS register"))?
                    .parse()
                    .map_err(input_err)?,
                sparte: r.sparte,
                scope: VersionScope::for_interval(operator, store_timestamp(at)?, r.sparte)
                    .map_err(input_err)?,
                source: r.source,
                sender: r.sender_mp_id.as_deref(),
                mscons_pid: r.mscons_pid,
                origin: r.ablesung_herkunft,
            };
            let obis_code = Some(key.obis);
            groups.entry(key).or_insert_with(Vec::new).push(
                metering::series::reading::MeterReading {
                    at: store_timestamp(at)?,
                    value: r.zaehlerstand,
                    quality: r.quality,
                    obis_code,
                },
            );
        }

        let mut deliveries = Vec::with_capacity(groups.len());
        let recorded_at = storage_instant(OffsetDateTime::now_utc());
        let version = version_of(mscons_version, arrival)?;
        for (key, mut values) in groups {
            values.sort_by_key(|v| v.at);
            let subject = registry(&self.zsg)?
                .register(
                    &subject_natural_id(key.tenant, key.malo.as_str()),
                    values[0].at,
                    key.sparte,
                )
                .await
                .map_err(store_err)?;
            let cadence = metering::series::reading::detect_reading_cadence(&values);
            let operator = key.scope.operator();
            let source = delivery_source(
                key.source,
                operator,
                &key.melo.to_string(),
                Some(&key.obis.to_string()),
                key.mscons_pid,
            )?;
            let mut stored = meterstore::encode::StoredReadings::new(
                key.malo,
                key.obis,
                key.sparte,
                values,
                source,
                ScopedVersion::new(key.scope, version),
                store_timestamp(recorded_at)?,
            )
            // A register carries its native unit. Only differences pass through conversion.
            .in_unit(crate::domain::register::register_unit(
                key.sparte,
                Some(key.obis),
            ))
            .with_melo_id(key.melo)
            .with_extra(
                "market_context",
                ScalarValue::Utf8(Some(key.sparte.as_str().to_owned())),
            )
            .with_extra(
                "subject_ref",
                ScalarValue::Utf8(Some(subject.as_str().into())),
            )
            .with_extra(TENANT_COL, ScalarValue::Utf8(Some(key.tenant.into())))
            .with_extra(
                "source",
                ScalarValue::Utf8(Some(key.source.as_str().into())),
            )
            .with_extra(
                "sender_mp_id",
                ScalarValue::Utf8(key.sender.map(str::to_owned)),
            )
            .with_extra(
                "ablesung_herkunft",
                ScalarValue::Utf8(key.origin.map(|h| h.as_str().into())),
            );
            if let Some(cadence) = cadence {
                stored = stored.at_cadence(cadence);
            }
            deliveries.push(stored);
        }
        let outcome = self
            .zsg
            .append_readings(&deliveries)
            .await
            .map_err(store_err)?;
        Ok(outcome.hot_rows + outcome.cold_rows)
    }

    async fn readings(
        &self,
        malo_id: &str,
        from: OffsetDateTime,
        to: OffsetDateTime,
        tenant: &str,
    ) -> Result<Vec<MeterReading>, EdmError> {
        // Every register of every meter under the Marktlokation. `collect` reads
        // one channel of one meter; `deliveries` is the multi-channel shape.
        let deliveries = self
            .zsg
            .readings(malo(malo_id)?)
            .map_err(store_err)?
            .column_eq(TENANT_COL, tenant_scope(tenant))
            .map_err(store_err)?
            // The trait's window is inclusive on both ends.
            .range(store_timestamp(from)?, store_timestamp(inclusive_end(to))?)
            .deliveries()
            .await
            .map_err(store_err)?;

        let mut out: Vec<MeterReading> = Vec::new();
        for d in deliveries {
            for r in &d.readings {
                out.push(MeterReading {
                    malo_id: d.malo_id.as_str().to_owned(),
                    read_at: as_time(r.at),
                    zaehlerstand: r.value,
                    quality: r.quality,
                    sparte: d.sparte,
                    obis_code: Some(d.obis_code.to_string()),
                    melo_id: d.melo_id.as_ref().map(|m| m.as_str().to_owned()),
                    tenant: tenant.to_owned(),
                    source: extra_str(&d.extra, "source")
                        .map_or_else(crate::domain::IngestionSource::default, |s| {
                            crate::domain::IngestionSource::from_db_str(&s)
                        }),
                    sender_mp_id: extra_str(&d.extra, "sender_mp_id"),
                    mscons_pid: match &d.source {
                        MeasurementSource::Mscons { pid, .. } => Some(*pid),
                        _ => None,
                    },
                    push_session: None,
                    ablesung_herkunft: extra_str(&d.extra, "ablesung_herkunft")
                        .as_deref()
                        .and_then(crate::domain::AblesungHerkunft::parse),
                });
            }
        }
        out.sort_by_key(|r| r.read_at);
        Ok(out)
    }

    async fn period_zaehlerstaende(
        &self,
        malo_id: &str,
        from: OffsetDateTime,
        to: OffsetDateTime,
        tenant: &str,
    ) -> Result<crate::domain::PeriodZaehlerstaende, EdmError> {
        let Some((melo, register)) = self.dominant_register(malo_id, tenant).await? else {
            return Ok(crate::domain::PeriodZaehlerstaende::default());
        };
        // "At or before", on both ends. A Zählerstand dated after the period end
        // did not hold at the period end, and reporting it as the closing
        // reading overstates the period on an invoice a customer checks against
        // the meter. `until(bound).latest()` is exactly that, resolved at the
        // storage layer rather than by folding the history in memory.
        let at_or_before = async |bound: OffsetDateTime| -> Result<Option<Decimal>, EdmError> {
            Ok(self
                .zsg
                .readings(malo(malo_id)?)
                .map_err(store_err)?
                .column_eq(TENANT_COL, tenant_scope(tenant))
                .map_err(store_err)?
                .melo(melo.as_str())
                .map_err(store_err)?
                .obis(&register)
                .map_err(store_err)?
                // "At or before": a Zählerstand dated exactly at the bound held
                // at the bound.
                .until(store_timestamp(inclusive_end(bound))?)
                .latest()
                .await
                .map_err(store_err)?
                .map(|r| r.value))
        };
        let anfang = at_or_before(from).await?;
        let ende = at_or_before(to).await?;
        // Who read the two registers the invoice states. Read per reading off
        // the resolved relation, the same „at or before" bound, because the
        // attribute fold of a range read lends the newest delivery's origin
        // to every reading in it.
        let herkunft_at = async |bound: OffsetDateTime| -> Result<Option<String>, EdmError> {
            let sql = format!(
                r#"SELECT "ablesung_herkunft" AS herkunft
                     FROM "{table}"
                    WHERE "tenant" = $1 AND "malo_id" = $2 AND "melo_id" = $3
                      AND "obis_code" = $4 AND "from" < $5
                    ORDER BY "from" DESC
                    LIMIT 1"#,
                table = self.zsg.resolved_table(),
            );
            let rows = self
                .zsg
                .query_with_params(
                    &sql,
                    vec![
                        ScalarValue::Utf8(Some(tenant.to_owned())),
                        ScalarValue::Utf8(Some(malo_id.to_owned())),
                        ScalarValue::Utf8(Some(melo.clone())),
                        ScalarValue::Utf8(Some(register.clone())),
                        crate::server::ts_param(inclusive_end(bound)),
                    ],
                )
                .await
                .and_then(|r| r.to_json())
                .map_err(store_err)?;
            Ok(rows
                .first()
                .and_then(|r| r.get("herkunft"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned))
        };
        let herkunft = match (anfang.is_some(), ende.is_some()) {
            (true, true) => {
                let (a, e) = (herkunft_at(from).await?, herkunft_at(to).await?);
                // One Ablesungsart for both registers, or none stated.
                match (a, e) {
                    (Some(a), Some(e)) if a == e => crate::domain::AblesungHerkunft::parse(&a),
                    _ => None,
                }
            }
            _ => None,
        };
        Ok(crate::domain::PeriodZaehlerstaende {
            anfang,
            ende,
            herkunft,
        })
    }
}

// ── Zählerstandsgang (BK6-24-174) ────────────────────────────────────────────

// ─────────────────────────────────────────────────────────────────────────────
// ESA "Werte nach Typ 2" store — its own meterstore table (never billed).
// ─────────────────────────────────────────────────────────────────────────────

/// Meterstore-backed ESA "Werte nach Typ 2" store.
#[derive(Clone)]
pub struct MeterStoreTyp2Repository {
    store: MeterStore,
    /// The deployment's own MSB, operator of every Typ-2 push.
    own_operator: Option<metering::ids::BdewCode>,
}

impl MeterStoreTyp2Repository {
    /// Wrap the Typ-2 meterstore table.
    #[must_use]
    pub fn new(store: MeterStore) -> Self {
        Self {
            store,
            own_operator: None,
        }
    }

    /// Name the deployment's own MSB MP-ID as the operator of Typ-2 values that
    /// carry no `sender_mp_id`; `None` leaves them refused.
    ///
    /// # Errors
    ///
    /// When `own_mp_id` is not a BDEW-Codenummer.
    pub fn with_own_operator(mut self, own_mp_id: Option<&str>) -> Result<Self, EdmError> {
        self.own_operator = own_mp_id.map(operator_code).transpose()?;
        Ok(self)
    }

    /// The underlying store.
    #[must_use]
    pub fn store(&self) -> &MeterStore {
        &self.store
    }
}

fn typ2_to_stored(
    r: &Typ2Read,
    own: Option<&metering::ids::BdewCode>,
) -> Result<StoredSeries, EdmError> {
    if r.bestellung_ref
        .as_deref()
        .is_none_or(|id| id.trim().is_empty())
    {
        return Err(input_err("Typ-2 delivery requires bestellung_ref"));
    }
    quantity_mantissa(r.quantity_kwh)?;
    let obis = r
        .obis_code
        .as_deref()
        .map(str::parse::<ObisCode>)
        .transpose()
        .map_err(input_err)?;
    let mut interval = MeterInterval::new(
        store_timestamp(storage_instant(r.dtm_from))?,
        store_timestamp(storage_instant(r.dtm_to))?,
        r.quantity_kwh,
        r.quality,
    )
    .map_err(input_err)?;
    if let Some(code) = obis {
        interval = interval.with_obis(code);
    }
    let operator = reading_operator(r.sender_mp_id.as_deref(), own)?;
    let scope = VersionScope::for_interval(operator, store_timestamp(r.dtm_from)?, r.sparte)
        .map_err(input_err)?;
    let recorded_at = storage_instant(r.received_at.unwrap_or_else(OffsetDateTime::now_utc));
    // Typ-2 values are stored as delivered and never corrected, so arrival order
    // is the only order there is — but it still has to be an order, hence the
    // millisecond resolution (see `version_of`): two deliveries in the same
    // second are two versions rather than one merge-key conflict.
    let version = version_of(None, recorded_at)?;
    let source = match r.delivery_path {
        Typ2DeliveryPath::MsconsBackend => MeasurementSource::Mscons {
            pid: r.pid,
            message_ref: None,
            sender_mp_id: operator,
        },
        Typ2DeliveryPath::SmgwDirect => MeasurementSource::DeviceLog {
            device_id: r
                .melo_id
                .clone()
                .ok_or_else(|| input_err("direct Typ-2 delivery requires melo_id"))?,
            register: r.obis_code.clone(),
        },
    };
    let mut series = MeasurementSeries::new(
        malo(&r.malo_id)?,
        obis,
        vec![interval],
        source,
        store_timestamp(recorded_at)?,
    );
    // A MeLo is optional on a reading; when present it must be a real
    // Zählpunktbezeichnung, so a malformed one is refused here rather than
    // stored as a string nobody can resolve.
    series.resolution = interval_resolution(r.dtm_from, r.dtm_to);
    series.melo_id = r
        .melo_id
        .as_deref()
        .map(|m| {
            m.parse::<metering::MeloId>()
                .map_err(|e: metering::ParseError| input_err(format!("not a MeLo-ID: {m} ({e})")))
        })
        .transpose()?;
    Ok(StoredSeries::of(
        r.sparte,
        series,
        ScopedVersion::new(scope, version),
        store_timestamp(recorded_at)?,
    )
    .in_unit(crate::domain::register::stored_unit(r.sparte, obis))
    .with_extra(
        "market_context",
        ScalarValue::Utf8(Some(format!("{} {}", r.sparte.as_str(), r.pid))),
    )
    .with_extra("tenant", ScalarValue::Utf8(Some(r.tenant.clone())))
    // The reporting operator's MP-ID and the transport the value arrived on,
    // both recovered on read-back. `source` and `allocation_version` do not
    // apply to the non-authoritative Typ-2 stream and are not declared for it.
    .with_extra("sender_mp_id", ScalarValue::Utf8(r.sender_mp_id.clone()))
    .with_extra(
        "delivery_path",
        ScalarValue::Utf8(Some(r.delivery_path.as_str().to_owned())),
    )
    .with_extra(
        "bestellung_ref",
        ScalarValue::Utf8(r.bestellung_ref.clone()),
    ))
}

impl Typ2Repository for MeterStoreTyp2Repository {
    async fn store_typ2_reads(&self, reads: &[Typ2Read]) -> Result<(), EdmError> {
        if reads.is_empty() {
            return Ok(());
        }
        for r in reads {
            require_tenant(&self.store, &r.tenant)?;
        }
        // Same erasure enrolment as the authoritative store, and deliberately the
        // same natural id: one `(tenant, MaLo)` subject, one mapping, so a single
        // Article 17 erasure unlinks the Typ-2 readings along with the billed
        // ones. Without it the ESA stream was the one place an erased MaLo stayed
        // named. `register_subject` is idempotent, so this is one lookup per MaLo.
        let mut subjects: HashMap<(String, i32), String> = HashMap::new();
        let mut stored = reads
            .iter()
            .map(|r| typ2_to_stored(r, self.own_operator.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        for (r, delivery) in reads.iter().zip(&mut stored) {
            let natural = subject_natural_id(&r.tenant, &r.malo_id);
            let start = store_timestamp(r.dtm_from)?;
            let key = (
                natural.clone(),
                meterstore::erasure::retention_epoch(start, r.sparte),
            );
            let subject = match subjects.get(&key) {
                Some(s) => s.clone(),
                None => {
                    let s = registry(&self.store)?
                        .register(&natural, start, r.sparte)
                        .await
                        .map_err(store_err)?
                        .as_str()
                        .to_owned();
                    subjects.insert(key, s.clone());
                    s
                }
            };
            delivery
                .extra
                .insert("subject_ref".into(), ScalarValue::Utf8(Some(subject)));
        }
        self.store.append(&stored).await.map_err(store_err)?;
        Ok(())
    }

    async fn query_typ2(&self, q: &TimeSeriesQuery) -> Result<Vec<Typ2Read>, EdmError> {
        let deliveries = interval_deliveries(
            &self.store,
            &q.malo_id,
            &q.tenant,
            q.from,
            q.to,
            q.sparte,
            false,
        )
        .await?;
        Ok(deliveries
            .iter()
            .flat_map(|d| series_to_typ2(d, &q.tenant))
            .collect())
    }
}

// ── mapping helpers ─────────────────────────────────────────────────────────

/// The `meter_read_corrections.source` category an ingest door falls into.
///
/// The audit row records *who* superseded a stored value, so it is derived from
/// the ingestion source rather than filed as a blanket `MSCONS_UPDATE`. Filed
/// that way, an Ersatzwert overwriting a faulty slot and an SMGW re-push
/// correcting one both read, in the § 147 AO trail, as an EDIFACT redelivery
/// that never happened.
fn correction_source_of(source: crate::domain::IngestionSource) -> &'static str {
    use crate::domain::IngestionSource as S;
    match source {
        S::Mscons => "MSCONS_UPDATE",
        S::DirectPush | S::DirectGas => "IMSYS_DIRECT_PUSH",
        S::AutoSubstitute => "AUTO_SUBSTITUTE",
        S::Manual | S::Estimated => "OPERATOR",
        // An API import, an IoT uplink, or a value written by the correction
        // endpoint (which files its own row) — none of them is one of the four
        // named categories, and guessing would put a false one in the trail.
        S::ApiImport | S::IotPush | S::Correction => "OTHER",
    }
}

/// The § 40a Abs. 2 EnWG billable quality set — every flag except `FAULTY` and
/// `UNKNOWN`. A reading carrying either flag determines no actual consumption,
/// so a bill covering that slot rests on a Verbrauchsschätzung or an Ersatzwert
/// instead, expressly labelled (§ 40a Abs. 2 Satz 3 EnWG). Derived from [`metering::QualityFlag::is_billable`] so it cannot
/// drift from the domain rule, and passed to
/// [`SeriesQuery::quality_in`](meterstore::SeriesQuery::quality_in) to push the
/// filter into the scan instead of re-deriving `NOT IN ('FAULTY','UNKNOWN')` at
/// each call site.
fn billable_qualities() -> Vec<QualityFlag> {
    QualityFlag::ALL
        .iter()
        .copied()
        .filter(|q| q.is_billable())
        .collect()
}

/// A stored string attribute column, or `None` when absent / NULL.
fn extra_str(extra: &std::collections::BTreeMap<String, ScalarValue>, key: &str) -> Option<String> {
    match extra.get(key) {
        Some(ScalarValue::Utf8(v) | ScalarValue::LargeUtf8(v)) => v.clone(),
        _ => None,
    }
}

fn series_to_reads(
    series: &MeasurementSeries,
    extra: &std::collections::BTreeMap<String, ScalarValue>,
    sparte: Sparte,
    tenant: &str,
    recorded_at: Option<OffsetDateTime>,
) -> Vec<MeterRead> {
    let pid = match &series.source {
        MeasurementSource::Mscons { pid, .. } => *pid,
        _ => 0,
    };
    let source = extra_str(extra, "source")
        .map_or_else(crate::domain::IngestionSource::default, |s| {
            crate::domain::IngestionSource::from_db_str(&s)
        });
    let sender_mp_id = extra_str(extra, "sender_mp_id");
    let allocation_version =
        extra_str(extra, "allocation_version").unwrap_or_else(|| "INITIAL".to_owned());
    let ablesung_herkunft = extra_str(extra, "ablesung_herkunft")
        .as_deref()
        .and_then(crate::domain::AblesungHerkunft::parse);
    series
        .intervals
        .iter()
        .map(|iv| MeterRead {
            malo_id: series.malo_id.to_string(),
            melo_id: series.melo_id.as_ref().map(ToString::to_string),
            dtm_from: as_time(iv.from()),
            dtm_to: as_time(iv.to()),
            quantity_kwh: iv.value(),
            quality: iv.quality(),
            pid,
            sparte,
            obis_code: iv.obis().map(|o| o.to_string()),
            tenant: tenant.to_string(),
            source,
            push_session: None,
            quality_warnings: None,
            sender_mp_id: sender_mp_id.clone(),
            allocation_version: allocation_version.clone(),
            valid_from_tx: recorded_at,
            mscons_version: None,
            ablesung_herkunft,
        })
        .collect()
}

fn series_to_typ2(resolved: &StoredSeries, tenant: &str) -> Vec<Typ2Read> {
    let series = &resolved.series;
    let pid = match &series.source {
        MeasurementSource::Mscons { pid, .. } => *pid,
        _ => 13027,
    };
    let sender_mp_id = extra_str(&resolved.extra, "sender_mp_id");
    let bestellung_ref = extra_str(&resolved.extra, "bestellung_ref");
    let delivery_path = extra_str(&resolved.extra, "delivery_path")
        .map_or(Typ2DeliveryPath::MsconsBackend, |p| {
            Typ2DeliveryPath::from_db_str(&p)
        });
    series
        .intervals
        .iter()
        .map(|iv| Typ2Read {
            malo_id: series.malo_id.to_string(),
            melo_id: series.melo_id.as_ref().map(ToString::to_string),
            dtm_from: as_time(iv.from()),
            dtm_to: as_time(iv.to()),
            quantity_kwh: iv.value(),
            quality: iv.quality(),
            pid,
            sparte: resolved.sparte,
            obis_code: iv.obis().map(|o| o.to_string()),
            tenant: tenant.to_string(),
            delivery_path,
            sender_mp_id: sender_mp_id.clone(),
            bestellung_ref: bestellung_ref.clone(),
            received_at: Some(as_time(resolved.recorded_at)),
        })
        .collect()
}

fn row_to_receipt(row: &sqlx::postgres::PgRow) -> Result<MeterDataReceipt, EdmError> {
    Ok(MeterDataReceipt {
        process_id: row.try_get("process_id").map_err(pg_err)?,
        pid: row.try_get::<i32, _>("pid").map_err(pg_err)? as u32,
        malo_id: row.try_get("malo_id").map_err(pg_err)?,
        sender_mp_id: row.try_get("sender_mp_id").map_err(pg_err)?,
        message_ref: row.try_get("message_ref").map_err(pg_err)?,
        received_at: row.try_get("received_at").map_err(pg_err)?,
        tenant: row.try_get("tenant").map_err(pg_err)?,
    })
}

/// Canonical form of an OBIS code as it enters the audit-row key.
///
/// [`crate::domain::normalise_obis_code`] and nothing else — the store, the
/// validator and the BO4E export each had their own copy, and a merge key that
/// normalises differently from the group it is validated in is two registers
/// wearing one name.
use crate::domain::normalise_obis_code as normalise_obis;

/// The canonical wire spelling of a quality flag, shared with the API surface so
/// a response cannot invent a different vocabulary than the one stored.
///
/// [`QualityFlag::as_str`] and nothing else: a hand-written `match` here would be
/// a second copy of a vocabulary `metering` publishes, free to drift from the
/// `FromStr` that reads it back and the DB `CHECK` that constrains it.
pub(crate) fn quality_to_str(q: QualityFlag) -> &'static str {
    q.as_str()
}

/// Read a `quality` column back, or `None` when the value is not one edmd wrote.
///
/// `metering`'s `FromStr` refuses unknown input deliberately: an unrecognised
/// status is not `Unknown` — which is a statement about the *measurement* — but
/// a parse failure, which is a statement about the *storage*. Mapping a
/// corrupted or newly-added code onto `Unknown` — which is non-billable — would
/// let a cache row that fails to decode silently remove a period's Arbeitsmenge
/// from every bill.
fn str_to_quality(s: &str) -> Option<QualityFlag> {
    s.parse().ok()
}

/// Read a `sparte` column back, or `None` when the value is not one edmd wrote.
///
/// Same reasoning: defaulting to `Strom` relabelled a cached gas period as
/// electricity, and the Sparte decides the unit and the balancing day.
fn str_to_sparte(s: &str) -> Option<Sparte> {
    s.parse().ok()
}

#[cfg(test)]
mod tests {

    use super::*;
    use time::macros::datetime;

    /// An annual reading belongs to neither side of 1 January as a whole; the
    /// year it covers, and a register that is not Bezug energy, stay billable.
    #[test]
    fn an_interval_is_billed_only_by_a_period_that_contains_it() {
        let (von, bis) = (
            datetime!(2026-06-30 22:00 UTC),
            datetime!(2027-06-30 22:00 UTC),
        );
        let neujahr = datetime!(2026-12-31 23:00 UTC);
        let bezug = || vec![(von, bis, "1-0:1.8.0".parse::<ObisCode>().ok())];
        assert_eq!(crossing_intervals(bezug(), von, neujahr), [(von, bis)]);
        assert_eq!(crossing_intervals(bezug(), neujahr, bis), [(von, bis)]);
        assert_eq!(crossing_intervals(bezug(), von, bis), []);
        // Touching an edge is not crossing it.
        assert_eq!(
            crossing_intervals(bezug(), bis, bis + time::Duration::days(1)),
            []
        );
        let einspeisung = vec![(von, bis, "1-0:2.8.0".parse::<ObisCode>().ok())];
        assert_eq!(crossing_intervals(einspeisung, von, neujahr), []);
        assert!(!crossing_intervals(vec![(von, bis, None)], von, neujahr).is_empty());
    }

    /// The wire version, when there is one, is what resolution orders by — so a
    /// correction stays superseding no matter when a replay of the original
    /// arrives.
    #[test]
    fn a_wire_version_outranks_arrival_order() {
        let original = version_of(Some(20_260_701_100_000), datetime!(2026-07-01 10:00 UTC))
            .expect("well-formed MSCONS version");
        // The correction was issued earlier in wall-clock terms than the replay
        // of the original, which lands a month later.
        let correction = version_of(Some(20_260_702_090_000), datetime!(2026-07-02 09:00 UTC))
            .expect("well-formed MSCONS version");
        let replay = version_of(Some(20_260_701_100_000), datetime!(2026-08-15 12:00 UTC))
            .expect("well-formed MSCONS version");

        assert!(correction.get() > original.get());
        assert_eq!(
            replay.get(),
            original.get(),
            "a replay carries the version it was issued under, not the one it \
             arrived at, so it cannot supersede the correction"
        );
        assert!(replay.get() < correction.get());
    }

    /// A version MSCONS would not have issued fails at the boundary rather than
    /// entering the resolved view, where a short version still orders — wrongly
    /// but silently — within its scope.
    #[test]
    fn a_malformed_wire_version_is_refused() {
        assert!(version_of(Some(7), datetime!(2026-07-01 10:00 UTC)).is_err());
    }

    /// Without a wire version, arrival time stands in — in milliseconds, so two
    /// writes in the same second are two versions rather than one
    /// `(merge_key, version)` conflict on the hot tier.
    #[test]
    fn the_arrival_time_fallback_separates_writes_inside_one_second() {
        let first = version_of(None, datetime!(2026-07-01 10:00:00.100 UTC)).expect("version");
        let second = version_of(None, datetime!(2026-07-01 10:00:00.200 UTC)).expect("version");
        assert!(first.get() < second.get());
    }

    /// The fallback stays *below* the MSCONS band on purpose: a delivery that
    /// states its version must beat one that does not, in either arrival order.
    /// Finer than milliseconds would cross into 14+ digits and the two schemes
    /// would interleave by accident.
    #[test]
    fn a_stated_version_always_outranks_the_arrival_time_fallback() {
        let fallback = version_of(None, datetime!(2026-07-01 10:00:00.100 UTC)).expect("version");
        assert!(
            !fallback.is_well_formed(),
            "13 digits — deliberately not a well-formed MSCONS version"
        );

        // The smallest version MSCONS could assign, arriving before the
        // fallback was written, still wins.
        let smallest_stated =
            version_of(Some(10_000_000_000_000), datetime!(2020-01-01 0:00 UTC)).expect("version");
        assert!(smallest_stated.get() > fallback.get());
    }

    /// Gas balances on the Gastag, electricity on the calendar day.
    ///
    /// The failure this pins is silent and daily: aggregating a gas Lastgang
    /// over calendar days books the 00:00–06:00 draw into the neighbouring
    /// Bilanzierungstag. Not a DST edge case — every day of the year, six hours
    /// of it, on a settlement figure the BIKO reconciles.
    #[test]
    fn a_gas_period_runs_on_the_gastag_and_strom_on_the_calendar_day() {
        use time::macros::{date, datetime};

        let day = date!(2026 - 01 - 15);

        let (from, to) = period_window(Sparte::Strom, day, day).expect("in the calendar");
        assert_eq!(
            from,
            datetime!(2026-01-14 23:00 UTC),
            "Strom starts 00:00 Berlin"
        );
        assert_eq!(to, datetime!(2026-01-15 23:00 UTC));

        let (from, to) = period_window(Sparte::Gas, day, day).expect("in the calendar");
        assert_eq!(
            from,
            datetime!(2026-01-15 5:00 UTC),
            "Gas starts 06:00 Berlin"
        );
        assert_eq!(to, datetime!(2026-01-16 5:00 UTC));

        // Six hours apart, which is the whole point.
        let strom = period_window(Sparte::Strom, day, day).expect("in the calendar");
        let gas = period_window(Sparte::Gas, day, day).expect("in the calendar");
        assert_eq!((gas.0 - strom.0).whole_hours(), 6);
    }

    /// The long Gastag is the one named after the **Saturday**.
    ///
    /// The clocks change at 03:00 local on the Sunday, which lies *inside* the
    /// gas day that began 06:00 on Saturday — so Saturday's Gastag is 25 hours
    /// and Sunday's is a normal 24. A period keyed on the Sunday would be the
    /// intuitive guess and the wrong one.
    #[test]
    fn the_long_gastag_belongs_to_the_saturday() {
        use time::macros::date;

        let saturday = date!(2026 - 10 - 24);
        let sunday = date!(2026 - 10 - 25);

        let (from, to) = period_window(Sparte::Gas, saturday, saturday).expect("in the calendar");
        assert_eq!(
            (to - from).whole_hours(),
            25,
            "Saturday's Gastag is 25 hours"
        );

        let (from, to) = period_window(Sparte::Gas, sunday, sunday).expect("in the calendar");
        assert_eq!((to - from).whole_hours(), 24, "Sunday's is an ordinary day");

        // Electricity's long day *is* the Sunday — the two calendars differ.
        let (from, to) = period_window(Sparte::Strom, sunday, sunday).expect("in the calendar");
        assert_eq!((to - from).whole_hours(), 25);
    }
}

/// A reading's value and quality before a write displaced it.
struct Prior {
    value: Decimal,
    quality: QualityFlag,
}

#[cfg(test)]
mod write_again_tests {
    use super::{WRITE_ATTEMPTS, write_again_on_conflict};
    use std::cell::Cell;

    /// A retryable failure is run again until the write commits or the attempts
    /// run out; a refusal is answered at once.
    #[tokio::test]
    async fn only_a_retryable_failure_runs_again() {
        let calls = Cell::new(0);
        let outcome = write_again_on_conflict(|| {
            calls.set(calls.get() + 1);
            async {
                if calls.get() < 3 {
                    Err(meterstore::Error::ConcurrentWrite)
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert!(outcome.is_ok());
        assert_eq!(calls.get(), 3);

        let calls = Cell::new(0);
        let outcome: meterstore::Result<()> = write_again_on_conflict(|| {
            calls.set(calls.get() + 1);
            async { Err(meterstore::Error::Storage("connection reset".into())) }
        })
        .await;
        assert!(matches!(outcome, Err(meterstore::Error::Storage(_))));
        assert_eq!(calls.get(), WRITE_ATTEMPTS);

        let calls = Cell::new(0);
        let _ = write_again_on_conflict(|| {
            calls.set(calls.get() + 1);
            async { Err::<(), _>(meterstore::Error::config("refused")) }
        })
        .await;
        assert_eq!(calls.get(), 1);
    }
}
