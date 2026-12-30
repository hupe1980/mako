//! One JSON document per Kafka record. Interval quantities are in kWh.
//!
//! ```json
//! {
//!   "malo_id": "51238696012",
//!   "sparte": "STROM",
//!   "source": "IOT_PUSH",
//!   "intervals": [
//!     {"from": "2026-07-01T00:00:00Z", "to": "2026-07-01T00:15:00Z",
//!      "value_kwh": "1.25", "quality": "MEASURED", "obis_code": "1-0:1.8.0"}
//!   ]
//! }
//! ```
//!
//! Commit after storage or definite refusal. Uncertain storage outcomes
//! leave the offset uncommitted for redelivery.

use std::time::Duration;

use crate::domain::repository::TimeSeriesRepository;
use crate::domain::{IngestionSource, MeterRead, QualityFlag, Sparte};
use krafka::consumer::{AutoOffsetReset, Consumer};
use krafka::error::ErrorCode;
use krafka::{ConsumerRecord, Kafka, KrafkaError};
use rust_decimal::Decimal;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::config::KafkaIngestConfig;
use crate::store::MeterStoreTimeSeriesRepository;

/// One interval inside a Kafka batch document.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireInterval {
    from: String,
    to: String,
    value_kwh: Decimal,
    #[serde(default, deserialize_with = "present_string")]
    quality: Option<String>,
    #[serde(default)]
    obis_code: Option<String>,
}

/// One Kafka record: a batch of intervals for one MaLo.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireBatch {
    malo_id: String,
    #[serde(default)]
    melo_id: Option<String>,
    #[serde(default)]
    sparte: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    source: Option<String>,
    #[serde(default)]
    sender_mp_id: Option<String>,
    /// MSCONS correction version this batch is delivered under (≥ 14 digits).
    /// Present, it decides resolution; absent, arrival order does.
    #[serde(default)]
    mscons_version: Option<u128>,
    /// Physical capacity ceiling of the metered plant, in kW, enabling
    /// **`CAPACITY`**. Absent, the rule stays off.
    #[serde(default)]
    max_plant_power_kw: Option<Decimal>,
    intervals: Vec<WireInterval>,
}

// A producer may omit a defaulted label. An explicit null cannot assert a measurement.
#[must_use = "reject an invalid label"]
fn present_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    <String as serde::Deserialize>::deserialize(d).map(Some)
}

/// Spawn the Kafka ingest consumer. Runs until `shutdown` is cancelled.
///
/// A quality warning is enqueued on edmd's outbox. A head-end feed is the least
/// supervised ingest door there is, so a V-rule finding on it has to reach the
/// same CloudEvent the REST doors raise, not just the log.
pub fn spawn(
    cfg: KafkaIngestConfig,
    repo: MeterStoreTimeSeriesRepository,
    tenant: String,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            match run_consumer(&cfg, &repo, &tenant, &shutdown).await {
                Ok(()) => break, // clean shutdown
                Err(e) => {
                    error!(error = %e, "edmd kafka-ingest: consumer failed — reconnecting in 5s");
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                }
            }
        }
        info!("edmd kafka-ingest: stopped");
    });
}

async fn run_consumer(
    cfg: &KafkaIngestConfig,
    repo: &MeterStoreTimeSeriesRepository,
    tenant: &str,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let message_secret = cfg.message_key()?;
    let kafka = Kafka::builder(cfg.bootstrap_servers.clone())
        .client_id("edmd-kafka-ingest")
        .connect()
        .await
        .map_err(|e| anyhow::anyhow!("kafka connect: {e}"))?;
    let consumer: Consumer = kafka
        .consumer(cfg.group_id.clone())
        // A fresh group must start at the beginning of the topic: with the
        // client default (`Latest`), every record produced before the group's
        // first commit would be lost — meter readings are not a live feed to
        // tail but a backlog to drain.
        .auto_offset_reset(AutoOffsetReset::Earliest)
        // Offsets are committed manually after a successful store — the
        // at-least-once contract depends on it.
        .enable_auto_commit(false)
        .build()
        .await
        .map_err(|e| anyhow::anyhow!("kafka consumer build: {e}"))?;

    let result = consume(
        &consumer,
        cfg,
        repo,
        tenant,
        message_secret
            .as_ref()
            .map(secrecy::ExposeSecret::expose_secret),
        shutdown,
    )
    .await;
    // Leave the group on every exit, so the reconnect after a failure — or the
    // next instance after a shutdown — is assigned the partitions at once
    // rather than after the session timeout. Auto-commit is off, so closing
    // commits nothing: a batch that failed to store is redelivered.
    if let Err(e) = consumer.close().await {
        warn!(error = %e, "edmd kafka-ingest: consumer close failed");
    }
    result
}

async fn consume(
    consumer: &Consumer,
    cfg: &KafkaIngestConfig,
    repo: &MeterStoreTimeSeriesRepository,
    tenant: &str,
    message_secret: Option<&[u8]>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    consumer
        .subscribe([cfg.topic.as_str()])
        .await
        .map_err(|e| anyhow::anyhow!("kafka subscribe {}: {e}", cfg.topic))?;

    info!(
        topic = %cfg.topic,
        group = %cfg.group_id,
        message_auth = message_secret.is_some(),
        "edmd kafka-ingest: consuming"
    );

    // Positions advance when `poll` returns records and only a commit makes
    // them durable. A commit refused for a rebalance in flight is retried
    // after the next poll, which applies the rebalance — so this stays set
    // until a commit lands, including across polls that return nothing.
    let mut uncommitted = false;
    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let records = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            r = consumer.poll(Duration::from_millis(cfg.poll_ms)) => {
                r.map_err(|e| anyhow::anyhow!("kafka poll: {e}"))?
            }
        };

        let mut stored_batches = 0usize;
        for record in &records {
            let Some(value) = record.value.as_ref() else {
                continue; // tombstone
            };
            // Per-message authentication when configured: unauthenticated
            // records are skipped like poison pills — one forged producer
            // must not wedge the partition, and must not store data either.
            //
            // The signature binds the producer's ID, timestamp and raw value.
            // Retention can delay consumption beyond the HTTP freshness window.
            if let Some(secret) = message_secret
                && !record_signature_verifies(record, value, secret)
            {
                warn!(
                    topic = %record.topic, partition = record.partition,
                    offset = record.offset,
                    "edmd kafka-ingest: message signature missing/invalid — record skipped"
                );
                continue;
            }
            let batch: WireBatch = match serde_json::from_slice(value) {
                Ok(b) => b,
                Err(e) => {
                    // Poison pill: skipping is deliberate — one malformed
                    // producer must not wedge the whole partition.
                    warn!(
                        topic = %record.topic, partition = record.partition,
                        offset = record.offset, error = %e,
                        "edmd kafka-ingest: unparseable record skipped"
                    );
                    continue;
                }
            };
            let reads = match to_reads(tenant, &batch) {
                Ok(reads) => reads,
                Err(refusal) => {
                    // Refused content is a poison pill too: redelivering it
                    // can only be refused again, and would hold back every
                    // record behind it on the partition.
                    warn!(
                        topic = %record.topic, partition = record.partition,
                        offset = record.offset, reason = %refusal,
                        "edmd kafka-ingest: refused record skipped"
                    );
                    continue;
                }
            };
            match store_reads(repo, tenant, &batch, reads).await {
                Ok(n) => {
                    stored_batches += 1;
                    tracing::debug!(intervals = n, "edmd kafka-ingest: batch stored");
                }
                Err(
                    refusal @ (crate::domain::EdmError::Rejected { .. }
                    | crate::domain::EdmError::MixedTierBatch { .. }
                    | crate::domain::EdmError::InvalidMaloId { .. }),
                ) => {
                    warn!(topic = %record.topic, partition = record.partition,
                        offset = record.offset, reason = %refusal,
                        "edmd kafka-ingest: store refused record, skipping");
                }
                Err(e) => {
                    // Storage failure: abort without committing so the batch
                    // (and everything after it) is redelivered.
                    return Err(anyhow::anyhow!("store failed: {e}"));
                }
            }
        }
        uncommitted |= !records.is_empty();
        if !uncommitted {
            continue;
        }

        match consumer.commit().await {
            Ok(()) => uncommitted = false,
            Err(KrafkaError::Broker {
                code: ErrorCode::RebalanceInProgress,
                ..
            }) => {
                tracing::debug!("edmd kafka-ingest: commit deferred — rebalance in progress");
                continue;
            }
            Err(e) => return Err(anyhow::anyhow!("kafka commit: {e}")),
        }
        if stored_batches > 0 {
            info!(
                records = records.len(),
                stored_batches, "edmd kafka-ingest: offsets committed"
            );
        }
    }
}

/// Whether `record` carries Standard Webhooks headers whose signature over
/// `value` verifies under `secret`.
fn record_signature_verifies(record: &ConsumerRecord, value: &[u8], secret: &[u8]) -> bool {
    use mako_service::webhook::{
        ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER, verify_retained_record,
    };

    let mut headers = axum::http::HeaderMap::new();
    for name in [ID_HEADER, TIMESTAMP_HEADER, SIGNATURE_HEADER] {
        let mut values = record.headers.get_all(name);
        let (Some(Some(raw)), None) = (values.next(), values.next()) else {
            return false;
        };
        let Ok(value) = axum::http::HeaderValue::from_bytes(raw) else {
            return false;
        };
        headers.insert(name, value);
    }
    verify_retained_record(secret, &headers, value).is_ok()
}

/// Convert one wire batch into `MeterRead`s, or name why it is refused.
///
/// Pure: everything that can be wrong with a record's *content* is decided
/// here, so the consumer loop can tell a refusal — skipped, because a
/// redelivery would be refused again — from a storage failure, which is
/// redelivered.
fn to_reads(tenant: &str, batch: &WireBatch) -> anyhow::Result<Vec<MeterRead>> {
    anyhow::ensure!(!batch.intervals.is_empty(), "empty interval batch");
    batch.malo_id.parse::<metering::MaloId>()?;
    if let Some(id) = &batch.melo_id {
        id.parse::<metering::MeloId>()?;
    }
    let sparte = match batch.sparte.as_deref() {
        None => {
            return Err(anyhow::anyhow!(
                "malo {}: no sparte; expected one of {:?}",
                batch.malo_id,
                Sparte::CODES
            ));
        }
        Some(raw) => raw.trim().parse::<Sparte>().map_err(|_| {
            anyhow::anyhow!(
                "malo {}: unknown sparte `{raw}`; expected one of {:?}",
                batch.malo_id,
                Sparte::CODES
            )
        })?,
    };
    let source = match batch.source.as_deref().map(str::trim) {
        None => IngestionSource::IotPush,
        Some(raw) => IngestionSource::parse_push_source(raw).ok_or_else(|| {
            anyhow::anyhow!(
                "malo {}: unknown source `{raw}`; expected one of {:?}",
                batch.malo_id,
                IngestionSource::PUSH_SOURCES.map(IngestionSource::as_str)
            )
        })?,
    };

    let mut reads: Vec<MeterRead> = Vec::with_capacity(batch.intervals.len());
    for iv in &batch.intervals {
        // `value_kwh` under a gas volume code would be read back as m³.
        let code: Option<metering::ObisCode> = iv.obis_code.as_deref().and_then(|s| s.parse().ok());
        anyhow::ensure!(
            sparte != Sparte::Gas
                || crate::domain::register::admits_unit(sparte, code, metering::Unit::KiloWattHour),
            "malo {}: {}",
            batch.malo_id,
            crate::domain::register::unit_refusal(sparte, code, metering::Unit::KiloWattHour)
        );
        let (Ok(from), Ok(to)) = (
            OffsetDateTime::parse(&iv.from, &Rfc3339),
            OffsetDateTime::parse(&iv.to, &Rfc3339),
        ) else {
            anyhow::bail!(
                "malo {}: unparseable interval timestamps {:?}..{:?}",
                batch.malo_id,
                iv.from,
                iv.to
            );
        };
        if from >= to {
            anyhow::bail!("malo {}: interval from >= to at {from}", batch.malo_id);
        }
        // An unrecognised flag is refused, exactly as the REST doors refuse it.
        // Defaulting it to `MEASURED` would let a head-end typo turn a
        // non-billable reading into a billable one, on the least supervised
        // ingest door there is.
        let quality = match iv.quality.as_deref() {
            None => QualityFlag::Measured,
            Some(raw) => match crate::server::quality_flag_from_wire(raw) {
                Some(q) => q,
                None => anyhow::bail!(
                    "malo {}: unknown quality `{raw}` at {}",
                    batch.malo_id,
                    iv.from
                ),
            },
        };
        reads.push(MeterRead {
            malo_id: batch.malo_id.clone(),
            melo_id: batch.melo_id.clone(),
            dtm_from: from,
            dtm_to: to,
            quantity_kwh: iv.value_kwh,
            quality,
            pid: 0,
            sparte,
            obis_code: iv.obis_code.clone(),
            tenant: tenant.to_owned(),
            source,
            push_session: None,
            quality_warnings: None,
            sender_mp_id: batch.sender_mp_id.clone(),
            allocation_version: "INITIAL".to_owned(),
            valid_from_tx: None,
            mscons_version: batch.mscons_version,
            ablesung_herkunft: None,
        });
    }
    Ok(reads)
}

/// Run the V-rules over `reads`, store them, and raise the quality warning.
async fn store_reads(
    repo: &MeterStoreTimeSeriesRepository,
    tenant: &str,
    batch: &WireBatch,
    reads: Vec<MeterRead>,
) -> Result<usize, crate::domain::EdmError> {
    let sparte = reads[0].sparte;

    // Same validation pass — and the same quality grade — as every REST ingest path.
    let malo_id = reads[0].malo_id.clone();
    let (validated, validation) = crate::domain::ValidatedReads::validate(
        reads,
        crate::domain::IngestContext::new("KAFKA_INGEST", &malo_id)
            .with_capacity_kw(batch.max_plant_power_kw),
    );
    // A Kafka record carries no session identifier, so the correlation id is
    // minted here and both extensions share it — better an honest per-batch id
    // than a borrowed field that means something else.
    let correlation_id = uuid::Uuid::new_v4().to_string();
    let (period_from, period_to) = crate::domain::batch_period(validated.as_slice());
    let hampel = crate::server::score_batch(validated.as_slice());

    let n = validated.len();
    repo.store_reads(validated).await?;
    if let Some(q) = &hampel {
        q.record(repo.pool(), tenant, &malo_id).await;
    }

    let alert = crate::server::quality_alert::QualityAlert {
        malo_id: &malo_id,
        door: "kafka-ingest",
        correlation_id: &correlation_id,
        causation_id: &correlation_id,
        sparte: Some(sparte.as_str()),
        period_from,
        period_to,
        validation: &validation,
        hampel: hampel.as_ref().map(|q| {
            crate::server::quality_alert::QualityEvidence::Summary(crate::server::hampel_summary(
                &q.report,
            ))
        }),
    };
    crate::server::quality_alert::raise_quality_warning(repo.pool(), tenant, &alert).await;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_batch_parses_the_documented_shape() {
        let json = r#"{
            "malo_id": "51238696781",
            "sparte": "STROM",
            "source": "IOT_PUSH",
            "intervals": [
                {"from": "2026-07-01T00:00:00Z", "to": "2026-07-01T00:15:00Z",
                 "value_kwh": "1.25", "quality": "MEASURED", "obis_code": "1-0:1.8.0"}
            ]
        }"#;
        let batch: WireBatch = serde_json::from_str(json).expect("documented shape parses");
        assert_eq!(batch.malo_id, "51238696781");
        assert_eq!(batch.intervals.len(), 1);
        assert_eq!(batch.intervals[0].value_kwh, rust_decimal::dec!(1.25));
    }

    #[test]
    fn misspelled_or_null_labels_cannot_default_to_measured_iot() {
        let batch = serde_json::json!({
            "malo_id":"51238696012", "sparte":"STROM",
            "intervals":[{"from":"2026-07-01T00:00:00Z","to":"2026-07-01T00:15:00Z","value_kwh":"1.25"}]
        });
        for (field, value) in [
            ("sorce", "MSCONS".into()),
            ("source", serde_json::Value::Null),
        ] {
            let mut input = batch.clone();
            input[field] = value;
            assert!(serde_json::from_value::<WireBatch>(input).is_err());
        }
        for (field, value) in [
            ("qualty", "ESTIMATED".into()),
            ("quality", serde_json::Value::Null),
        ] {
            let mut input = batch.clone();
            input["intervals"][0][field] = value;
            assert!(serde_json::from_value::<WireBatch>(input).is_err());
        }
    }

    /// A refusal is decided before any storage is touched, so the consumer can
    /// skip it rather than abort and have it redelivered without end.
    #[test]
    fn content_refusals_are_decided_without_the_store() {
        let batch = |sparte: &str, quality: &str| -> WireBatch {
            serde_json::from_value(serde_json::json!({
                "malo_id": "51238696012",
                "sparte": sparte,
                "intervals": [
                    {"from": "2026-07-01T00:00:00Z", "to": "2026-07-01T00:15:00Z",
                     "value_kwh": "1.25", "quality": quality}
                ]
            }))
            .expect("wire shape")
        };
        assert_eq!(
            to_reads("T1", &batch("STROM", "MEASURED"))
                .expect("accepted")
                .len(),
            1
        );
        assert!(to_reads("T1", &batch("KOHLE", "MEASURED")).is_err());
        assert!(to_reads("T1", &batch("STROM", "GUESSED")).is_err());
        for (code, accepted) in [("7-1:3.21.0", false), ("7-20:99.33.17", true)] {
            let mut record = batch("GAS", "MEASURED");
            record.intervals[0].obis_code = Some(code.into());
            assert_eq!(to_reads("T1", &record).is_ok(), accepted, "{code}");
        }
        for source in IngestionSource::ALL {
            let mut record = batch("STROM", "MEASURED");
            record.source = Some(source.as_str().into());
            assert_eq!(
                to_reads("T1", &record).is_ok(),
                !source.is_edmd_authored() && source != IngestionSource::Mscons,
                "{source:?}"
            );
        }
    }

    /// A batch naming no Sparte is refused like one naming an unknown Sparte:
    /// filed as electricity, a gas batch lands in the wrong unit.
    #[test]
    fn a_batch_without_a_sparte_is_refused() {
        let batch: WireBatch = serde_json::from_value(serde_json::json!({
            "malo_id": "51238696012",
            "intervals": [
                {"from": "2026-07-01T00:00:00Z", "to": "2026-07-01T00:15:00Z",
                 "value_kwh": "1.25", "quality": "MEASURED"}
            ]
        }))
        .expect("wire shape");
        assert!(to_reads("T1", &batch).is_err());
    }
}
