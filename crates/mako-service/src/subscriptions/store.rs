//! The endpoint and delivery tables, and the statements over them.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

/// Endpoint and delivery schema installed by [`super::ensure_schema`].
/// Both secrets sign during rotation. Commit position orders pending deliveries of the same key.
pub const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS webhook_endpoints (
    id                         UUID        PRIMARY KEY,
    tenant                     TEXT        NOT NULL,
    name                       TEXT        NOT NULL,
    url                        TEXT        NOT NULL,
    event_types                TEXT[]      NOT NULL DEFAULT '{}',
    extensions                 JSONB       NOT NULL DEFAULT '{}',
    owner                      TEXT        NOT NULL CHECK (owner IN ('config', 'api')),
    partner                    TEXT,
    active                     BOOLEAN     NOT NULL DEFAULT true,
    deactivated_reason         TEXT,
    secret                     TEXT,
    previous_secret            TEXT,
    previous_secret_expires_at TIMESTAMPTZ,
    version                    BIGINT      NOT NULL DEFAULT 1,
    created_at                 TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at                 TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, name),
    -- Only the service's default ERP receiver can run unsigned in development.
    CONSTRAINT webhook_endpoints_signed CHECK (
        (owner = 'config' AND name = 'default' AND secret IS NULL)
        OR (secret IS NOT NULL AND btrim(secret) <> '')
    ),
    CONSTRAINT webhook_endpoints_rotation CHECK (
        (previous_secret IS NULL AND previous_secret_expires_at IS NULL)
        OR (secret IS NOT NULL AND previous_secret IS NOT NULL
            AND btrim(previous_secret) <> '' AND previous_secret <> secret
            AND previous_secret_expires_at IS NOT NULL)
    ),
    CONSTRAINT webhook_endpoints_partner_api CHECK (owner = 'api' OR partner IS NULL)
);
CREATE TABLE IF NOT EXISTS webhook_deliveries (
    id               UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant           TEXT        NOT NULL,
    endpoint_id      UUID        NOT NULL REFERENCES webhook_endpoints (id) ON DELETE CASCADE,
    event_source     TEXT        NOT NULL,
    event_id         TEXT        NOT NULL,
    ce_type          TEXT        NOT NULL,
    event_txid       BIGINT      NOT NULL,
    event_seq        BIGINT      NOT NULL,
    ordering_key     TEXT,
    attempts         SMALLINT    NOT NULL DEFAULT 0,
    next_attempt_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    delivered_at     TIMESTAMPTZ,
    dead_lettered_at TIMESTAMPTZ,
    last_status      SMALLINT,
    last_error       TEXT,
    latency_ms       INTEGER,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (endpoint_id, event_seq)
);
CREATE INDEX IF NOT EXISTS webhook_deliveries_due ON webhook_deliveries (event_txid, event_seq)
    WHERE delivered_at IS NULL AND dead_lettered_at IS NULL;
CREATE INDEX IF NOT EXISTS webhook_deliveries_key ON webhook_deliveries (endpoint_id, ordering_key, event_txid, event_seq)
    WHERE delivered_at IS NULL AND dead_lettered_at IS NULL AND ordering_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS webhook_deliveries_log ON webhook_deliveries (endpoint_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS event_outbox_window ON event_outbox (event_tenant, created_at)
    WHERE kind = 'cloudevent' AND upstream IS NULL;
-- A window replay can add a delivery for a historical event, and both
-- replay routes can reset an existing one. Neither writes event_outbox.
-- Signal the same listener on commit. Identical notifications from one
-- transaction coalesce even when a replay queues a whole window.
CREATE OR REPLACE TRIGGER webhook_deliveries_insert_notify
    AFTER INSERT ON webhook_deliveries
    REFERENCING NEW TABLE AS inserted
    FOR EACH STATEMENT EXECUTE FUNCTION event_outbox_notify();
CREATE OR REPLACE TRIGGER webhook_deliveries_replay_notify
    AFTER UPDATE ON webhook_deliveries
    REFERENCING NEW TABLE AS inserted
    FOR EACH STATEMENT EXECUTE FUNCTION event_outbox_notify();";

/// Who owns an endpoint.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    /// The service's config names it (`default`); listed, delivered to and
    /// replayable, never writable through the API.
    Config,
    /// Registered through the API.
    Api,
}

impl Owner {
    fn parse(s: &str) -> Self {
        if s == "config" {
            Self::Config
        } else {
            Self::Api
        }
    }
}

/// A webhook endpoint, as listed. Its secrets are never part of it.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, utoipa::ToSchema,
)]
pub struct Endpoint {
    /// The endpoint's id.
    #[schemars(extend("format" = "uuid"))]
    #[schema(format = Uuid)]
    pub id: String,
    /// Unique per service; `default` is the config URL.
    pub name: String,
    /// Where deliveries are POSTed.
    pub url: String,
    /// `mako_events::matches` patterns; empty matches every type.
    pub event_types: Vec<String>,
    /// The patterns of `event_types` that match no event type mako emits.
    /// They deliver nothing; replace them.
    pub patterns_matching_nothing: Vec<String>,
    /// CloudEvent extensions an event must carry with these values
    /// (`marktsparte`, `marktrole`).
    pub extensions: BTreeMap<String, String>,
    /// `config` or `api`.
    pub owner: Owner,
    /// The Vertriebspartner the endpoint is bound to; it receives only events
    /// stamped with that partner.
    pub partner: Option<String>,
    /// Whether deliveries are made. A `410 Gone` deactivates an endpoint.
    pub active: bool,
    /// Why the endpoint was deactivated (`gone`).
    pub deactivated_reason: Option<String>,
    /// Until when the previous secret still signs, after a rotation.
    #[schemars(extend("format" = "date-time"))]
    #[schema(format = DateTime)]
    pub previous_secret_expires_at: Option<String>,
    /// The version `If-Match` names.
    pub version: i64,
    /// When the endpoint was registered.
    #[schemars(extend("format" = "date-time"))]
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// An endpoint as the fan-out and delivery read it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct EndpointRow {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    pub event_types: Vec<String>,
    pub extensions: serde_json::Value,
    pub owner: String,
    pub partner: Option<String>,
    pub active: bool,
    pub deactivated_reason: Option<String>,
    pub previous_secret_expires_at: Option<OffsetDateTime>,
    pub version: i64,
    pub created_at: OffsetDateTime,
}

pub(crate) const ENDPOINT_COLS: &str = "id, name, url, event_types, extensions, owner, partner, \
     active, deactivated_reason, previous_secret_expires_at, version, created_at";

/// Parse the stored envelope before marking any delivery obligation as fanned out.
pub(crate) fn delivery_event(
    envelope: &serde_json::Value,
) -> Result<mako_events::envelope::Event, sqlx::Error> {
    // Subscription filters inspect context attributes. A large business payload
    // must not exhaust the codec's event limit or be copied once per endpoint.
    let attributes: BTreeMap<_, _> = envelope
        .as_object()
        .ok_or_else(|| sqlx::Error::Protocol("stored CloudEvent is not an object".into()))?
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "data" | "data_base64"))
        .collect();
    let bytes = serde_json::to_vec(&attributes).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    mako_events::envelope::json::from_slice(&bytes).map_err(|e| sqlx::Error::Decode(Box::new(e)))
}

impl EndpointRow {
    pub fn extensions(&self) -> BTreeMap<String, String> {
        self.extensions
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn owner(&self) -> Owner {
        Owner::parse(&self.owner)
    }

    /// Compile the endpoint selection once per batch.
    pub fn filters(&self) -> Result<mako_events::envelope::filter::Filters, sqlx::Error> {
        use mako_events::envelope::filter::{Filter, Filters};

        let invalid = |e| sqlx::Error::Decode(Box::new(e));
        let mut filters = Vec::new();
        if !self.event_types.is_empty() && !self.event_types.iter().any(|p| p == "*") {
            let types = self
                .event_types
                .iter()
                .map(|pattern| match pattern.strip_suffix('*') {
                    Some(prefix) => Filter::prefix("type", prefix),
                    None => Filter::exact("type", pattern),
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?;
            filters.push(Filter::any(types).map_err(invalid)?);
        }
        let extensions: BTreeMap<String, String> = serde_json::from_value(self.extensions.clone())
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        for (key, value) in extensions {
            filters.push(Filter::exact(&key, &value).map_err(invalid)?);
        }
        Ok(Filters::new(filters))
    }

    pub fn partner_accepts(&self, event: &mako_events::envelope::Event) -> bool {
        self.partner.as_deref().is_none_or(|partner| {
            event
                .extension(super::PARTNER_EXTENSION)
                .and_then(|v| v.as_str())
                == Some(partner)
        })
    }

    pub fn into_endpoint(self) -> Endpoint {
        let extensions = self.extensions();
        let owner = self.owner();
        Endpoint {
            id: self.id.to_string(),
            name: self.name,
            url: self.url,
            patterns_matching_nothing: super::silent_patterns(&self.event_types),
            event_types: self.event_types,
            extensions,
            owner,
            partner: self.partner,
            active: self.active,
            deactivated_reason: self.deactivated_reason,
            previous_secret_expires_at: self.previous_secret_expires_at.map(rfc3339),
            version: self.version,
            created_at: rfc3339(self.created_at),
        }
    }
}

/// A delivery's state.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    /// Owed: not yet attempted, or retrying.
    Pending,
    /// Accepted by the endpoint with a 2xx.
    Delivered,
    /// Given up after its attempts, or refused with `410 Gone`.
    DeadLettered,
}

/// One event to one endpoint.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, utoipa::ToSchema,
)]
pub struct Delivery {
    /// The delivery's id — what a single replay names.
    #[schemars(extend("format" = "uuid"))]
    #[schema(format = Uuid)]
    pub id: String,
    /// The endpoint delivered to.
    #[schemars(extend("format" = "uuid"))]
    #[schema(format = Uuid)]
    pub endpoint_id: String,
    /// The CloudEvent source that scopes the event ID.
    pub event_source: String,
    /// The CloudEvent `id`, sent as `webhook-id`.
    pub event_id: String,
    /// The CloudEvent `type`.
    pub event_type: String,
    /// The aggregate the event is about; deliveries of one key arrive in order.
    pub ordering_key: Option<String>,
    /// `pending`, `delivered` or `dead_lettered`.
    pub status: DeliveryStatus,
    /// Attempts made.
    pub attempts: i16,
    /// The HTTP status of the last attempt; absent when it got no answer.
    pub last_status: Option<i16>,
    /// Why the last attempt failed: `endpoint_not_allowed`, `connect_failed`,
    /// `timeout`, `request_failed`, `http_status`, `endpoint_gone` or `internal`.
    pub last_error: Option<String>,
    /// How long the last answered attempt took, in milliseconds.
    pub latency_ms: Option<i32>,
    /// When the next attempt is due, while pending.
    #[schemars(extend("format" = "date-time"))]
    #[schema(format = DateTime)]
    pub next_attempt_at: Option<String>,
    /// When the delivery was created.
    #[schemars(extend("format" = "date-time"))]
    #[schema(format = DateTime)]
    pub created_at: String,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct DeliveryRow {
    pub id: Uuid,
    pub endpoint_id: Uuid,
    pub event_source: String,
    pub event_id: String,
    pub ce_type: String,
    pub ordering_key: Option<String>,
    pub attempts: i16,
    pub next_attempt_at: OffsetDateTime,
    pub delivered_at: Option<OffsetDateTime>,
    pub dead_lettered_at: Option<OffsetDateTime>,
    pub last_status: Option<i16>,
    pub last_error: Option<String>,
    pub latency_ms: Option<i32>,
    pub created_at: OffsetDateTime,
}

pub(crate) const DELIVERY_COLS: &str = "id, endpoint_id, event_source, event_id, ce_type, ordering_key, \
     attempts, next_attempt_at, delivered_at, dead_lettered_at, last_status, last_error, \
     latency_ms, created_at";

impl DeliveryRow {
    pub fn into_delivery(self) -> Delivery {
        let status = if self.delivered_at.is_some() {
            DeliveryStatus::Delivered
        } else if self.dead_lettered_at.is_some() {
            DeliveryStatus::DeadLettered
        } else {
            DeliveryStatus::Pending
        };
        Delivery {
            id: self.id.to_string(),
            endpoint_id: self.endpoint_id.to_string(),
            event_source: self.event_source,
            event_id: self.event_id,
            event_type: self.ce_type,
            ordering_key: self.ordering_key,
            status,
            attempts: self.attempts,
            last_status: self.last_status,
            last_error: self.last_error,
            latency_ms: self.latency_ms,
            next_attempt_at: (status == DeliveryStatus::Pending)
                .then(|| rfc3339(self.next_attempt_at)),
            created_at: rfc3339(self.created_at),
        }
    }
}

/// `t` as RFC 3339.
pub(crate) fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// A fresh Standard Webhooks secret: `whsec_` and 32 random bytes in base64.
pub(crate) fn new_secret() -> String {
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// One config-owned endpoint as [`sync_config`] writes it.
pub(crate) struct ConfigOwned<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub secret: Option<&'a str>,
    pub previous: Option<(&'a str, OffsetDateTime)>,
    pub event_types: &'a [String],
    pub extensions: serde_json::Value,
}

/// Upsert every config-owned endpoint and deactivate the config-owned ones
/// `owned` no longer names, in one transaction.
pub(crate) async fn sync_config(
    pool: &PgPool,
    tenant: &str,
    owned: &[ConfigOwned<'_>],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for e in owned {
        sqlx::query(
            "INSERT INTO webhook_endpoints (id, tenant, name, url, owner, secret, event_types, extensions, previous_secret, previous_secret_expires_at)
             VALUES ($1, $2, $3, $4, 'config', $5, $6, $7, $8, $9)
             ON CONFLICT (tenant, name) DO UPDATE
                SET url = EXCLUDED.url, secret = EXCLUDED.secret,
                    previous_secret = EXCLUDED.previous_secret,
                    previous_secret_expires_at = EXCLUDED.previous_secret_expires_at,
                    event_types = EXCLUDED.event_types,
                    extensions = EXCLUDED.extensions,
                    active = true, deactivated_reason = NULL,
                    version = webhook_endpoints.version + 1, updated_at = now()
              WHERE webhook_endpoints.owner = 'config' AND (
                    webhook_endpoints.url IS DISTINCT FROM EXCLUDED.url
                 OR webhook_endpoints.secret IS DISTINCT FROM EXCLUDED.secret
                 OR webhook_endpoints.previous_secret IS DISTINCT FROM EXCLUDED.previous_secret
                 OR webhook_endpoints.previous_secret_expires_at IS DISTINCT FROM EXCLUDED.previous_secret_expires_at
                 OR webhook_endpoints.event_types IS DISTINCT FROM EXCLUDED.event_types
                 OR webhook_endpoints.extensions IS DISTINCT FROM EXCLUDED.extensions
                 OR NOT webhook_endpoints.active)",
        )
        .bind(Uuid::new_v4())
        .bind(tenant)
        .bind(e.name)
        .bind(e.url)
        .bind(e.secret)
        .bind(e.event_types)
        .bind(&e.extensions)
        .bind(e.previous.map(|p| p.0))
        .bind(e.previous.map(|p| p.1))
        .execute(&mut *tx)
        .await?;
    }
    let names: Vec<&str> = owned.iter().map(|e| e.name).collect();
    // ON CONFLICT locks even the skipped rows until commit. A name collision
    // must never transfer a partner's queued deliveries to a different receiver.
    if let Some(name) = sqlx::query_scalar::<_, String>(
        "SELECT name FROM webhook_endpoints
          WHERE tenant = $1 AND owner = 'api' AND name = ANY($2) ORDER BY name LIMIT 1",
    )
    .bind(tenant)
    .bind(&names)
    .fetch_optional(&mut *tx)
    .await?
    {
        return Err(sqlx::Error::Protocol(format!(
            "webhook endpoint {name:?} is owned by the API"
        )));
    }
    sqlx::query(
        "UPDATE webhook_endpoints
            SET active = false, deactivated_reason = 'config_removed',
                version = version + 1, updated_at = now()
          WHERE tenant = $1 AND owner = 'config' AND active AND NOT (name = ANY($2))",
    )
    .bind(tenant)
    .bind(&names)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
