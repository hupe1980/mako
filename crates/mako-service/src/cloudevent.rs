//! Structured CloudEvents 1.0 and signed delivery using Standard Webhooks.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

/// Makod publishes under the UUID of its engine tenant.
#[must_use]
pub fn engine_source(tenant: &str) -> String {
    // The ERP adapter test pins this wire namespace to TenantId::from_tenant.
    const NAMESPACE: Uuid = Uuid::from_u128(0x7e4a_6b1c_2d3e_5f60_8a9b_0c1d_2e3f_4a5b);
    source(
        "makod",
        &Uuid::new_v5(&NAMESPACE, tenant.as_bytes()).to_string(),
    )
}

/// The source URN for a service and tenant.
#[must_use]
pub fn source(service: &str, tenant: &str) -> String {
    format!("urn:mako:{service}:tenant:{tenant}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum SpecVersion {
    #[serde(rename = "1.0")]
    V1,
}

/// A `CloudEvents` 1.0 structured-mode JSON envelope.
///
/// Construct with [`CloudEvent::new`]; add optional attributes with the builder
/// methods. Serialises to the structured-mode JSON body every mako webhook
/// speaks (`Content-Type: application/cloudevents+json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudEvent<E = serde_json::Map<String, Value>> {
    /// `CloudEvents` spec version — always `"1.0"`.
    specversion: SpecVersion,
    /// Event id. Defaults to a fresh UUID v7; override with [`CloudEvent::with_id`]
    /// to carry an upstream idempotency key scoped to the source.
    pub id: String,
    /// Emitting `source` URI — build with [`source`].
    pub source: String,
    /// `CloudEvents` `type` — pass a `mako_events` catalogue constant.
    #[serde(rename = "type")]
    pub ce_type: String,
    /// Occurrence time, encoded as RFC 3339.
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// Business subject (MaLo-ID, process id, …). Present on nearly every event;
    /// drop it with [`CloudEvent::without_subject`] for the rare subjectless one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Aggregate used for ordered delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partitionkey: Option<String>,
    /// Minimum handling classification of the published fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataclassification: Option<String>,
    /// Regulatory regime applying to the event's data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataregulation: Option<String>,
    /// Personal data category under that regime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datacategory: Option<String>,
    /// Media type of `data` — defaults to `application/json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datacontenttype: Option<String>,
    /// Optional schema URI for `data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataschema: Option<String>,
    /// `CloudEvents` extension attributes (§3.3: lowercase-alphanumeric keys),
    /// serialised flat alongside the core attributes — e.g. `makopid`,
    /// `makoconvid`, `traceparent`. Empty for most domain events.
    #[serde(
        flatten,
        serialize_with = "serialize_extensions",
        bound(serialize = "E: Serialize")
    )]
    pub extensions: E,
    /// Event payload (typically a BO4E object).
    pub data: Value,
}

/// Attributes emitted directly by the envelope. Extension keys must never
/// collide with these — a collision makes `#[serde(flatten)]` emit the key
/// twice, which any receiver rejects with a "duplicate field" parse error.
const RESERVED_ATTRS: [&str; 14] = [
    "specversion",
    "id",
    "source",
    "type",
    "time",
    "subject",
    "datacontenttype",
    "dataschema",
    "data",
    "data_base64",
    "partitionkey",
    "dataclassification",
    "dataregulation",
    "datacategory",
];

// A typed extension or direct map mutation can bypass the builder. Check the
// serialized names before flattening so JSONB cannot overwrite a core field.
fn serialize_extensions<E: Serialize, S: serde::Serializer>(
    extensions: &E,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::Error as _;
    let value = serde_json::to_value(extensions).map_err(S::Error::custom)?;
    if RESERVED_ATTRS.iter().any(|key| value.get(*key).is_some()) {
        return Err(S::Error::custom(
            "CloudEvent extension shadows a core attribute",
        ));
    }
    value.serialize(serializer)
}

/// Check handling labels before accepting an event from a JSON webhook.
#[must_use]
pub fn accepts_handling(event: &Value) -> bool {
    let Some(kind) = event["type"]
        .as_str()
        .filter(|kind| !kind.trim().is_empty())
    else {
        return false;
    };
    for key in ["dataregulation", "datacategory"] {
        if event.get(key).is_some_and(|v| !v.is_string()) {
            return false;
        }
    }
    if kind == mako_events::vertrag::PARTY_ERASED
        && (event.get("subject").is_some() || event.get("partitionkey").is_some())
    {
        return false;
    }
    valid_labels(
        kind,
        event["dataclassification"].as_str(),
        event["dataregulation"].as_str(),
        event["datacategory"].as_str(),
    )
}

fn valid_labels(
    kind: &str,
    classification: Option<&str>,
    regulation: Option<&str>,
    category: Option<&str>,
) -> bool {
    let Some(policy) = mako_events::data_handling(kind) else {
        return false;
    };
    labels_meet(
        policy.classification(),
        policy.personal_category(),
        classification,
        regulation,
        category,
    )
}

fn labels_meet(
    floor: &str,
    minimum: Option<&str>,
    classification: Option<&str>,
    regulation: Option<&str>,
    category: Option<&str>,
) -> bool {
    const CLASSES: [&str; 4] = ["public", "internal", "confidential", "restricted"];
    const CATEGORIES: [&str; 4] = ["non-sensitive", "standard", "sensitive", "special-category"];
    let at_least = |levels: &[&str], actual: Option<&str>, minimum: &str| {
        levels
            .iter()
            .skip_while(|&&v| v != minimum)
            .any(|&v| Some(v) == actual)
    };
    if !at_least(&CLASSES, classification, floor) {
        return false;
    }
    let Some(list) = regulation else {
        return minimum.is_none() && category.is_none();
    };
    let mut regulations = list.split(',').map(str::trim);
    !regulations.clone().any(str::is_empty)
        && (minimum.is_none() || regulations.any(|item| item == "GDPR"))
        && at_least(&CATEGORIES, category, minimum.unwrap_or("non-sensitive"))
}

impl<E> CloudEvent<E> {
    /// Verify the catalogue floor and any stricter handling chosen for this event.
    #[must_use]
    pub fn has_valid_handling(&self) -> bool {
        if self.ce_type == mako_events::vertrag::PARTY_ERASED
            && (self.subject.is_some() || self.partitionkey.is_some())
        {
            return false;
        }
        valid_labels(
            &self.ce_type,
            self.dataclassification.as_deref(),
            self.dataregulation.as_deref(),
            self.datacategory.as_deref(),
        )
    }

    pub(crate) fn check_catalogue(&self) -> Result<(), serde_json::Error> {
        if self.id.trim().is_empty()
            || self.source.trim().is_empty()
            || self.ce_type.trim().is_empty()
        {
            return Err(serde::ser::Error::custom(
                "missing CloudEvent identity or type",
            ));
        }
        // SDK users outside de.mako declare their own schema and handling.
        let external = !self.ce_type.starts_with("de.mako.")
            && self
                .dataschema
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && labels_meet(
                "public",
                None,
                self.dataclassification.as_deref(),
                self.dataregulation.as_deref(),
                self.datacategory.as_deref(),
            );
        if !external && !self.has_valid_handling() {
            return Err(serde::ser::Error::custom(
                "invalid CloudEvent handling metadata",
            ));
        }
        Ok(())
    }

    /// Build an envelope whose extension fields are declared by the producer.
    #[must_use]
    pub fn new_with_extensions(
        source: impl Into<String>,
        ce_type: impl Into<String>,
        subject: impl Into<String>,
        data: Value,
        extensions: E,
    ) -> Self {
        let source = source.into();
        let ce_type = ce_type.into();
        let subject = subject.into();
        let handling = mako_events::data_handling(&ce_type);
        let personal = handling.and_then(mako_events::DataHandling::personal_category);
        let subject = (!subject.is_empty() && ce_type != mako_events::vertrag::PARTY_ERASED)
            .then_some(subject);
        let partitionkey = subject.clone();
        Self {
            specversion: SpecVersion::V1,
            id: Uuid::now_v7().to_string(),
            source,
            ce_type,
            time: OffsetDateTime::now_utc(),
            subject,
            partitionkey,
            dataclassification: handling.map(|policy| policy.classification().to_owned()),
            dataregulation: personal.map(|_| "GDPR".to_owned()),
            datacategory: personal.map(str::to_owned),
            datacontenttype: Some("application/json".into()),
            dataschema: None,
            extensions,
            data,
        }
    }

    /// Select the business aggregate when it differs from the event subject.
    #[must_use]
    pub fn with_partition_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if self.ce_type != mako_events::vertrag::PARTY_ERASED && !key.is_empty() {
            self.partitionkey = Some(key);
        }
        self
    }
}

impl CloudEvent {
    /// Construct a structured-mode `CloudEvent` with the canonical defaults:
    /// `specversion = "1.0"`, `id` = fresh UUID v7, `time` = now (RFC3339 UTC),
    /// `datacontenttype = "application/json"`.
    #[must_use]
    pub fn new(
        source: impl Into<String>,
        ce_type: impl Into<String>,
        subject: impl Into<String>,
        data: Value,
    ) -> Self {
        Self::new_with_extensions(source, ce_type, subject, data, serde_json::Map::new())
    }

    /// Construct an event with no `subject` — for the rare event that has no
    /// single business subject (a tenant-wide alert, a batch summary). Same
    /// defaults as [`CloudEvent::new`] otherwise.
    #[must_use]
    pub fn new_subjectless(
        source: impl Into<String>,
        ce_type: impl Into<String>,
        data: Value,
    ) -> Self {
        Self::new(source, ce_type, String::new(), data)
    }

    /// Override the auto-generated `id` — e.g. to carry an upstream idempotency
    /// key so the receiver dedups on the originating command, not on delivery.
    #[must_use]
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Override `time` with the event's *occurrence* time (reading timestamp,
    /// invoice date) rather than the emission time. Formatted RFC3339 internally,
    /// so it can never be set to a malformed string.
    #[must_use]
    pub fn with_time(mut self, occurred_at: OffsetDateTime) -> Self {
        self.time = occurred_at.to_offset(time::UtcOffset::UTC);
        self
    }

    /// Override `datacontenttype` — e.g. `"application/xml"` for an `XRechnung`
    /// payload carried as a JSON string in `data`. Defaults to `application/json`.
    #[must_use]
    pub fn with_datacontenttype(mut self, content_type: impl Into<String>) -> Self {
        self.datacontenttype = Some(content_type.into());
        self
    }

    /// Set the optional `dataschema` URI.
    #[must_use]
    pub fn with_dataschema(mut self, dataschema: impl Into<String>) -> Self {
        self.dataschema = Some(dataschema.into());
        self
    }

    /// Add a `CloudEvents` extension attribute (§3.3: `key` must be lowercase
    /// alphanumeric). Chainable. A `None`-valued option is skipped, so
    /// `.extension_opt("makoerc", erc)` is a no-op when `erc` is `None`.
    ///
    /// Serialization rejects an extension that shadows a core attribute.
    #[must_use]
    pub fn extension(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.extensions.insert(key.to_owned(), value.into());
        self
    }

    /// Add an extension attribute only when `value` is `Some`.
    #[must_use]
    pub fn extension_opt(self, key: &str, value: Option<impl Into<Value>>) -> Self {
        match value {
            Some(v) => self.extension(key, v),
            None => self,
        }
    }

    /// Drop the `subject` — for the rare event that has no business subject.
    #[must_use]
    pub fn without_subject(mut self) -> Self {
        self.subject = None;
        self
    }

    /// Serialise to the JSON bytes sent on the wire.
    ///
    /// # Errors
    ///
    /// Returns the `serde_json` error if the `data` payload cannot be encoded.
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        self.check_catalogue()?;
        serde_json::to_vec(self)
    }
}

// ── Typed payloads ──────────────────────────────────────────────────────────

/// Where the JSON Schema of each event type's `data` is published:
/// `{SCHEMA_BASE}{type}.json`, generated by `cargo xtask event-catalog`.
pub const SCHEMA_BASE: &str = "https://hupe1980.github.io/mako/schemas/events/v1/";

/// The published schema URL of `ce_type`'s `data`.
#[must_use]
pub fn schema_url(ce_type: &str) -> String {
    format!("{SCHEMA_BASE}{ce_type}.json")
}

/// Binds a payload to its event type, producer schema and optional shared profile.
pub trait EventPayload: Serialize + schemars::JsonSchema {
    /// The `mako_events` constant this payload is the `data` of.
    const TYPE: &'static str;
    /// Shared profile URI when the payload implements an external schema.
    const DATASCHEMA: Option<&'static str> = None;
}

/// The JSON Schema of `P`, with `$id` its published URL — the content of
/// `events/<type>.json`.
#[must_use]
pub fn event_schema<P: EventPayload>() -> (&'static str, Value) {
    let mut schema = schemars::generate::SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<P>()
        .to_value();
    if let Some(obj) = schema.as_object_mut() {
        obj.insert("$id".to_owned(), Value::String(schema_url(P::TYPE)));
        if let Some(uri) = P::DATASCHEMA {
            obj.insert("x-dataschema".to_owned(), Value::from(uri));
        }
    }
    (P::TYPE, schema)
}

/// Hold `dir` (a crate's `events/`) to `schemas`, one `<type>.json` per entry
/// and no other file; `BLESS_MCP_SNAPSHOT=1` rewrites the directory.
///
/// # Errors
///
/// The files that are stale, missing or not bound to a payload, by name.
pub fn compare_event_schemas(
    dir: &std::path::Path,
    schemas: &[(&str, Value)],
) -> Result<(), String> {
    let bless = std::env::var_os("BLESS_MCP_SNAPSHOT").is_some();
    if bless {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut problems = Vec::new();
    let mut expected = std::collections::BTreeSet::new();
    for (ty, schema) in schemas {
        let name = format!("{ty}.json");
        let mut text = serde_json::to_string_pretty(schema).unwrap_or_default();
        text.push('\n');
        let path = dir.join(&name);
        if bless {
            std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
        } else if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            problems.push(format!("{} is stale or missing", path.display()));
        }
        expected.insert(name);
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !expected.contains(&name) {
                if bless {
                    std::fs::remove_file(entry.path()).ok();
                } else {
                    problems.push(format!(
                        "{} is bound to no payload type",
                        entry.path().display()
                    ));
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{}\nrerun with BLESS_MCP_SNAPSHOT=1 and `cargo xtask event-catalog` if the change is intended",
            problems.join("\n")
        ))
    }
}

impl CloudEvent {
    /// A CloudEvent carrying `payload`, its `type` the payload's binding and
    /// its `dataschema` the binding's published schema.
    ///
    /// # Errors
    ///
    /// The `serde_json` error if the payload cannot be encoded.
    pub fn typed<P: EventPayload>(
        source: impl Into<String>,
        subject: impl Into<String>,
        payload: &P,
    ) -> Result<Self, serde_json::Error> {
        Ok(
            Self::new(source, P::TYPE, subject, serde_json::to_value(payload)?)
                .with_dataschema(P::DATASCHEMA.map_or_else(|| schema_url(P::TYPE), str::to_owned)),
        )
    }
}

// ── Outbound publishing ─────────────────────────────────────────────────────

/// Errors from [`post_ce_with_retry`].
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// The envelope could not be serialised — a bug in the payload, not transport.
    #[error("CloudEvent serialisation failed: {0}")]
    Serialise(String),
    /// Webhook signing failed before the first delivery attempt.
    #[error("CloudEvent signing failed: {0}")]
    Signing(#[from] crate::webhook::WebhookError),
    /// Delivery failed. `permanent` distinguishes a receiver rejection the caller
    /// should **dead-letter immediately** (a 3xx/4xx — retrying identical bytes
    /// cannot help) from an exhausted transient failure (5xx/429/network) the
    /// caller may reschedule.
    #[error("CloudEvent delivery failed after {attempts} attempt(s){}: {last}", if *.permanent { " (permanent)" } else { "" })]
    Delivery {
        /// Delivery attempts made, the last included.
        attempts: u32,
        /// The last attempt's failure.
        last: String,
        /// The receiver refused the event (3xx/4xx): dead-letter, do not retry.
        permanent: bool,
    },
}

impl PublishError {
    /// Whether the outbox should dead-letter the delivery immediately.
    #[must_use]
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            PublishError::Delivery {
                permanent: true,
                ..
            }
        )
    }
}

/// Whether a non-2xx answer leaves the delivery owed rather than refused.
///
/// A 408 (the receiver timed out waiting for the request), a 429 (throttled)
/// and every 5xx say nothing about the request itself, so the same bytes may
/// succeed later. Any other 3xx/4xx is the receiver refusing these bytes.
#[must_use]
pub(crate) fn is_transient_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429) || status.is_server_error()
}

/// POST a [`CloudEvent`] to `url`, signed and retried.
///
/// - **Signs** the exact serialised bytes with [Standard Webhooks] when `secret`
///   is `Some` — `webhook-id`, `webhook-timestamp` and
///   `webhook-signature: v1,<base64>` over `{id}.{timestamp}.{body}`
///   ([`crate::webhook::headers`]). The bytes signed are the bytes sent, so a
///   body serialised twice can never diverge from its signature.
///
///   Each attempt signs its current timestamp. The event ID and body stay
///   stable so the receiver can recognise a redelivery.
/// - **Retries** up to 3 attempts with exponential back-off (200 ms, 400 ms) on
///   transient failures (transport errors, HTTP 408, 429, and 5xx). A permanent
///   4xx (except 408 and 429) is returned immediately without wasting retries — the receiver
///   rejected the event and re-sending the same bytes cannot change that.
/// - Sends `Content-Type: application/cloudevents+json`.
///
/// This is the single-target ERP/webhook emitter used by the L2/L3 services for
/// fire-once events. `marktd`'s multi-subscriber fan-out keeps its own
/// DLQ-backed delivery loop instead.
///
/// # Errors
///
/// [`PublishError::Serialise`] if the envelope cannot be encoded;
/// [`PublishError::Signing`] if signing fails, or [`PublishError::Delivery`] if delivery fails.
pub async fn post_ce_with_retry(
    client: &reqwest::Client,
    url: &str,
    event: &CloudEvent,
    secret: Option<&[u8]>,
) -> Result<(), PublishError> {
    post_ce_for_reply(client, url, event, secret)
        .await
        .map(|_| ())
}

/// [`post_ce_with_retry`], returning the receiver's JSON answer.
///
/// `Ok(None)` when the receiver answered 2xx with a body that is empty or not
/// JSON: the delivery succeeded, and only the reply is missing.
///
/// # Errors
///
/// As [`post_ce_with_retry`].
pub async fn post_ce_for_reply(
    client: &reqwest::Client,
    url: &str,
    event: &CloudEvent,
    secret: Option<&[u8]>,
) -> Result<Option<serde_json::Value>, PublishError> {
    deliver(client, url, event, secret.map(DeliveryKey::Raw)).await
}

enum DeliveryKey<'a> {
    Raw(&'a [u8]),
    Configured(&'a crate::webhook::SigningKeys),
}

impl crate::webhook::SigningKeys {
    /// Deliver an event, choosing active keys again on every attempt.
    ///
    /// # Errors
    /// As [`post_ce_with_retry`].
    #[must_use = "delivery errors must reach the outbox"]
    pub async fn post_ce_with_retry(
        &self,
        client: &reqwest::Client,
        url: &str,
        event: &CloudEvent,
    ) -> Result<(), PublishError> {
        deliver(client, url, event, Some(DeliveryKey::Configured(self)))
            .await
            .map(|_| ())
    }
}

async fn deliver(
    client: &reqwest::Client,
    url: &str,
    event: &CloudEvent,
    secret: Option<DeliveryKey<'_>>,
) -> Result<Option<serde_json::Value>, PublishError> {
    let body = event
        .to_bytes()
        .map_err(|e| PublishError::Serialise(e.to_string()))?;
    let mut last = String::new();
    for attempt in 0u32..3 {
        let mut req = client
            .post(url)
            .header("Content-Type", "application/cloudevents+json")
            .body(body.clone());
        req = crate::webhook::with_traceparent(req, event.extensions.get("traceparent"));
        if let Some(key) = &secret {
            let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
            let headers = match key {
                DeliveryKey::Raw(bytes) => {
                    crate::webhook::headers(bytes, &event.id, timestamp, &body)?
                }
                DeliveryKey::Configured(keys) => keys.headers(&event.id, timestamp, &body)?,
            };
            for (name, value) in headers {
                req = req.header(name, value);
            }
        } else {
            req = req.header(crate::webhook::ID_HEADER, &event.id);
        }
        match req.send().await {
            Ok(r) if r.status().is_success() => return Ok(r.json().await.ok()),
            Ok(r) => {
                let status = r.status();
                last = format!("HTTP {status}");
                // Only 408, 429 and 5xx are transient. Everything
                // else — 3xx (redirects are disabled, so a 3xx is a misconfigured
                // endpoint) and 4xx — is permanent: the receiver rejected these
                // exact bytes, so retrying the same request cannot change that.
                let transient = is_transient_status(status);
                if !transient {
                    return Err(PublishError::Delivery {
                        attempts: attempt + 1,
                        last,
                        permanent: true,
                    });
                }
            }
            Err(e) => last = e.to_string(),
        }
        if attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(200 * (1 << attempt))).await;
        }
    }
    Err(PublishError::Delivery {
        attempts: 3,
        last,
        permanent: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, schemars::JsonSchema)]
    struct Probe {
        malo_id: String,
        reading: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        estimate: Option<i64>,
    }

    impl EventPayload for Probe {
        const TYPE: &'static str = "de.mako.probe";
    }

    #[test]
    fn typed_sets_type_and_dataschema() {
        let ce = CloudEvent::typed(
            source("testd", "t1"),
            "51238696012",
            &Probe {
                malo_id: "51238696012".into(),
                reading: None,
                estimate: None,
            },
        )
        .unwrap();
        assert_eq!(ce.ce_type, "de.mako.probe");
        assert_eq!(
            ce.dataschema.as_deref(),
            Some("https://hupe1980.github.io/mako/schemas/events/v1/de.mako.probe.json")
        );
        assert_eq!(ce.data["malo_id"], "51238696012");
        let (ty, schema) = event_schema::<Probe>();
        assert_eq!(ty, "de.mako.probe");
        assert_eq!(schema["$id"], ce.dataschema.unwrap().as_str());
        assert!(schema["properties"]["malo_id"].is_object(), "{schema}");
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&Value::from("reading")));
        assert!(!required.contains(&Value::from("estimate")));
        assert_eq!(ce.data.get("reading"), Some(&Value::Null));
        assert!(ce.data.get("estimate").is_none());
    }

    #[test]
    fn a_stale_schema_file_fails() {
        let dir = std::env::temp_dir().join(format!("events-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let schemas = [event_schema::<Probe>()];
        assert!(
            compare_event_schemas(&dir, &schemas).is_err(),
            "a missing file passed"
        );
        let mut text = serde_json::to_string_pretty(&schemas[0].1).unwrap();
        text.push('\n');
        std::fs::write(dir.join("de.mako.probe.json"), &text).unwrap();
        compare_event_schemas(&dir, &schemas).unwrap();
        std::fs::write(
            dir.join("de.mako.probe.json"),
            text.replace("malo_id", "maloId"),
        )
        .unwrap();
        let stale = compare_event_schemas(&dir, &schemas).unwrap_err();
        assert!(stale.contains("de.mako.probe.json"), "{stale}");
        std::fs::write(dir.join("de.mako.probe.json"), &text).unwrap();
        std::fs::write(dir.join("de.mako.other.json"), "{}").unwrap();
        let unbound = compare_event_schemas(&dir, &schemas).unwrap_err();
        assert!(unbound.contains("bound to no payload"), "{unbound}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn handling_can_only_be_raised_from_the_catalogue_floor() {
        let mut event = CloudEvent::new(
            "urn:test",
            mako_events::mako::PROCESS_COMPLETED,
            "subject",
            Value::Null,
        );
        assert!(event.has_valid_handling());
        let mut unknown = event.clone();
        unknown.ce_type = "undeclared".into();
        assert!(!unknown.has_valid_handling());
        for (class, regulation, category) in [
            (None, "GDPR", "standard"),
            (Some("internal"), "GDPR", "standard"),
            (Some("public"), "GDPR", "standard"),
            (Some("restricted"), "NOTGDPR", "sensitive"),
            (Some("restricted"), "GDPR,", "standard"),
            (Some("restricted"), "GDPR", "non-sensitive"),
            (Some("restricted"), "GDPR", "unknown"),
        ] {
            event.dataclassification = class.map(str::to_owned);
            event.dataregulation = Some(regulation.into());
            event.datacategory = Some(category.into());
            assert!(event.to_bytes().is_err());
            assert!(!super::accepts_handling(
                &serde_json::to_value(&event).unwrap()
            ));
        }
        event.dataregulation = Some("ISO-27001, GDPR".into());
        event.datacategory = Some("special-category".into());
        assert!(super::accepts_handling(
            &serde_json::from_slice(&event.to_bytes().unwrap()).unwrap()
        ));
    }

    #[test]
    fn publishing_checks_the_final_envelope() {
        let sample = || {
            CloudEvent::new(
                source("vertragd", "t1"),
                mako_events::vertrag::AKTIV,
                "contract",
                serde_json::json!({}),
            )
        };
        let mut event = sample();
        event.ce_type = "de.mako.unknown".into();
        event.dataschema = Some("urn:test".into());
        assert!(event.to_bytes().is_err());
        event.ce_type = "org.example.started".into();
        assert!(event.to_bytes().is_ok());
        event.dataclassification = Some("unclassified".into());
        assert!(event.to_bytes().is_err());
        event.dataclassification = Some("internal".into());
        event.dataschema = None;
        assert!(event.to_bytes().is_err());
        for key in super::RESERVED_ATTRS {
            let event = sample().extension(key, "shadow");
            assert!(event.to_bytes().is_err(), "{key}");
            assert!(serde_json::to_value(event).is_err(), "{key}");
        }
        let mut event = sample();
        event.ce_type = mako_events::vertrag::PARTY_ERASED.into();
        assert!(event.to_bytes().is_err());
        assert!(!super::accepts_handling(
            &serde_json::to_value(event).unwrap()
        ));
    }

    #[test]
    fn source_is_a_urn() {
        assert_eq!(
            source("billingd", "stadtwerke-musterstadt"),
            "urn:mako:billingd:tenant:stadtwerke-musterstadt"
        );
    }

    #[test]
    fn new_sets_canonical_defaults() {
        let ce = CloudEvent::new(
            source("billingd", "stadtwerke-musterstadt"),
            mako_events::billing::RECHNUNG_ERSTELLT,
            "51238696012",
            serde_json::json!({"lf_mp_id":"9900357000028", "malo_id":"51238696012"}),
        );
        assert_eq!(ce.datacontenttype.as_deref(), Some("application/json"));
        assert_eq!(ce.subject.as_deref(), Some("51238696012"));
        assert_eq!(Uuid::parse_str(&ce.id).unwrap().get_version_num(), 7);
        let wire = serde_json::to_value(&ce).unwrap();
        assert_eq!(wire["specversion"], "1.0");
        assert!(
            OffsetDateTime::parse(
                wire["time"].as_str().unwrap(),
                &time::format_description::well_known::Rfc3339
            )
            .is_ok()
        );
    }

    #[test]
    fn serialises_type_as_type_and_flattens_extensions() {
        let ce = CloudEvent::new(
            source("makod", "9900000000001"),
            mako_events::mako::PROCESS_COMPLETED,
            "proc-1",
            serde_json::json!({}),
        )
        .with_id("idem-key-1")
        .extension("makopid", 55003u32)
        .extension_opt("makoerc", Some("E01"))
        .extension_opt("absent", Option::<&str>::None);

        let v = serde_json::to_value(&ce).unwrap();
        assert_eq!(v["type"], mako_events::mako::PROCESS_COMPLETED);
        assert_eq!(v["id"], "idem-key-1");
        assert_eq!(v["makopid"], 55003);
        assert_eq!(v["makoerc"], "E01");
        assert!(v.get("absent").is_none());
        // Extensions are flat, not nested under `extensions`.
        assert!(v.get("extensions").is_none());
    }

    #[test]
    fn roundtrips_through_json() {
        let ce = CloudEvent::new(
            source("edmd", "9900000000001"),
            mako_events::messwert::READING_QUALITY_WARNING,
            "DE0002",
            serde_json::json!({"grade": "F"}),
        )
        .extension("makopid", 55003u32);
        let bytes = ce.to_bytes().unwrap();
        let back: CloudEvent = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back.ce_type, ce.ce_type);
        assert_eq!(back.extensions.get("makopid").unwrap(), 55003);
        assert_eq!(back.data["grade"], "F");
    }

    #[test]
    fn erasure_cannot_partition_or_reidentify_a_subject() {
        let event = CloudEvent::new(
            source("vertragd", "tenant"),
            mako_events::vertrag::PARTY_ERASED,
            "customer",
            serde_json::json!({}),
        )
        .with_partition_key("customer");
        let wire = serde_json::to_value(event).unwrap();
        assert!(wire.get("partitionkey").is_none());
        assert!(wire.get("subject").is_none());
        assert_eq!(wire["dataregulation"], "GDPR");
        assert_eq!(wire["datacategory"], "standard");
    }

    #[test]
    fn without_subject_omits_it() {
        let ce = CloudEvent::new(
            source("processd", "9900000000001"),
            mako_events::obs::DEADLINE_APPROACHING,
            "",
            serde_json::json!({}),
        )
        .without_subject();
        let v = serde_json::to_value(&ce).unwrap();
        assert!(v.get("subject").is_none());
    }

    #[test]
    fn new_subjectless_omits_subject() {
        let ce = CloudEvent::new_subjectless(
            source("processd", "t1"),
            mako_events::obs::STP_PARITY_ALERT,
            serde_json::json!({}),
        );
        assert!(ce.subject.is_none());
        assert!(serde_json::to_value(&ce).unwrap().get("subject").is_none());
    }

    #[test]
    fn extensions_serialise_flat_and_round_trip_without_duplicates() {
        let ce = CloudEvent::new(
            source("edmd", "t"),
            mako_events::mako::PROCESS_COMPLETED,
            "s",
            serde_json::json!({"real": 1}),
        )
        .extension("makopid", 5u32);
        let v = serde_json::to_value(&ce).unwrap();
        assert_eq!(v["makopid"], 5);
        assert_eq!(v["data"]["real"], 1);
        // Round-trips — proof there is no duplicate `data`/`id`/… key.
        let back: CloudEvent = serde_json::from_slice(&ce.to_bytes().unwrap()).unwrap();
        assert_eq!(back.extensions.get("makopid").unwrap(), 5);
    }

    #[test]
    fn typed_extensions_cannot_replace_the_event_source() {
        #[derive(serde::Serialize)]
        struct Extensions {
            #[serde(rename = "source")]
            origin: &'static str,
        }

        let event = CloudEvent::new_with_extensions(
            source("vertragd", "t1"),
            mako_events::vertrag::AKTIV,
            "contract",
            serde_json::json!({}),
            Extensions {
                origin: "urn:mako:vertragd:tenant:t2",
            },
        );
        assert!(serde_json::to_value(event).is_err());
    }

    #[test]
    fn with_time_and_datacontenttype_override_defaults() {
        let t = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
        let ce = CloudEvent::new(
            source("accountingd", "t"),
            mako_events::mako::PROCESS_COMPLETED,
            "s",
            serde_json::json!("<xml/>"),
        )
        .with_time(t)
        .with_datacontenttype("application/xml");
        assert_eq!(
            serde_json::to_value(&ce).unwrap()["time"],
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(ce.datacontenttype.as_deref(), Some("application/xml"));
    }
}

#[cfg(test)]
mod publish_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Captured {
        statuses: Vec<u16>,
        first_response_delay: std::time::Duration,
        requests: Mutex<Vec<(axum::http::HeaderMap, axum::body::Bytes)>>,
    }

    async fn handler(
        axum::extract::State(cap): axum::extract::State<Arc<Captured>>,
        headers: axum::http::HeaderMap,
        body: axum::body::Bytes,
    ) -> axum::http::StatusCode {
        let n = {
            let mut requests = cap.requests.lock().unwrap();
            let n = requests.len();
            requests.push((headers, body));
            n
        };
        if n == 0 && !cap.first_response_delay.is_zero() {
            tokio::time::sleep(cap.first_response_delay).await;
        }
        let code = *cap
            .statuses
            .get(n)
            .unwrap_or_else(|| cap.statuses.last().unwrap());
        axum::http::StatusCode::from_u16(code).unwrap()
    }

    /// Spawn a one-route test server that replies with `statuses[call]` (clamped
    /// to the last) on each POST and records each request.
    async fn spawn(statuses: Vec<u16>) -> (String, Arc<Captured>) {
        spawn_with_delay(statuses, std::time::Duration::ZERO).await
    }

    async fn spawn_with_delay(
        statuses: Vec<u16>,
        first_response_delay: std::time::Duration,
    ) -> (String, Arc<Captured>) {
        let cap = Arc::new(Captured {
            statuses,
            first_response_delay,
            ..Default::default()
        });
        let app = axum::Router::new()
            .route("/hook", axum::routing::post(handler))
            .with_state(Arc::clone(&cap));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/hook"), cap)
    }

    fn sample() -> CloudEvent {
        CloudEvent::new(
            source("billingd", "t1"),
            mako_events::billing::RECHNUNG_ERSTELLT,
            "51238696012",
            serde_json::json!({"lf_mp_id":"9900357000028", "malo_id":"51238696012"}),
        )
    }

    #[tokio::test]
    async fn signs_and_sends_canonical_headers_and_exact_body() {
        let (url, cap) = spawn(vec![200]).await;
        let ce = sample();
        let expected_body = ce.to_bytes().unwrap();
        post_ce_with_retry(&crate::http::default_client(), &url, &ce, Some(b"secret"))
            .await
            .unwrap();
        let requests = cap.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let (headers, body) = &requests[0];
        assert_eq!(headers["content-type"], "application/cloudevents+json");
        assert_eq!(body.as_ref(), expected_body);
        assert_eq!(
            crate::webhook::verify_request(Some(b"secret"), headers, body)
                .unwrap()
                .as_str(),
            ce.id
        );
        assert!(crate::webhook::verify_request(Some(b"other"), headers, body).is_err());
    }

    #[tokio::test]
    async fn each_retry_signs_its_send_time_and_preserves_the_event() {
        let (url, cap) =
            spawn_with_delay(vec![503, 503, 200], std::time::Duration::from_secs(1)).await;
        let ce = sample();

        post_ce_with_retry(&crate::http::default_client(), &url, &ce, Some(b"secret"))
            .await
            .unwrap();
        let requests = cap.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_ne!(
            requests[0].0[crate::webhook::TIMESTAMP_HEADER],
            requests[1].0[crate::webhook::TIMESTAMP_HEADER]
        );
        for (headers, body) in requests.iter() {
            assert_eq!(headers[crate::webhook::ID_HEADER], ce.id.as_str());
            assert_eq!(body, &requests[0].1);
            crate::webhook::verify_request(Some(b"secret"), headers, body).unwrap();
        }
    }

    #[tokio::test]
    async fn an_empty_configured_key_stops_delivery_before_the_post() {
        let (url, capture) = spawn(vec![200]).await;
        let result =
            post_ce_with_retry(&crate::http::default_client(), &url, &sample(), Some(b"")).await;
        assert!(matches!(
            result,
            Err(PublishError::Signing(crate::webhook::WebhookError(
                standardwebhooks::WebhookError::EmptySecret
            )))
        ));
        assert_eq!(capture.requests.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn no_signature_header_without_secret() {
        let (url, cap) = spawn(vec![200]).await;
        let ce = sample();
        post_ce_with_retry(&crate::http::default_client(), &url, &ce, None)
            .await
            .unwrap();
        let requests = cap.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let (headers, _) = &requests[0];
        assert!(!headers.contains_key(crate::webhook::SIGNATURE_HEADER));
        assert_eq!(headers[crate::webhook::ID_HEADER], ce.id.as_str());
    }

    #[tokio::test]
    async fn retries_5xx_then_succeeds() {
        let (url, cap) = spawn(vec![503, 503, 200]).await;
        post_ce_with_retry(&crate::http::default_client(), &url, &sample(), None)
            .await
            .unwrap();
        assert_eq!(cap.requests.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn returns_err_after_exhausting() {
        let (url, cap) = spawn(vec![503]).await;
        let err = post_ce_with_retry(&crate::http::default_client(), &url, &sample(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, PublishError::Delivery { attempts: 3, .. }));
        assert!(
            !err.is_permanent(),
            "exhausted transient failure is not permanent"
        );
        assert_eq!(cap.requests.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn skips_retry_on_permanent_4xx() {
        let (url, cap) = spawn(vec![400]).await;
        let err = post_ce_with_retry(&crate::http::default_client(), &url, &sample(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, PublishError::Delivery { attempts: 1, .. }));
        assert!(err.is_permanent(), "a 4xx must be classified permanent");
        assert_eq!(cap.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn retries_on_429() {
        let (url, cap) = spawn(vec![429, 200]).await;
        post_ce_with_retry(&crate::http::default_client(), &url, &sample(), None)
            .await
            .unwrap();
        assert_eq!(cap.requests.lock().unwrap().len(), 2);
    }
}
