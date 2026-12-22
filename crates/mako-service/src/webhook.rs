//! Standard Webhooks for UTF-8 event bodies. HTTP receivers check freshness
//! and bind the returned ID to the event before deduplicating by source and ID.
//! Retained Kafka records use detached
//! signature verification because their delivery can outlast the HTTP window.

use axum::http::HeaderMap;
use base64::Engine as _;
use secrecy::ExposeSecret;
use standardwebhooks::{Webhook, WebhookError as SdkError};

pub use standardwebhooks::{
    HEADER_WEBHOOK_ID as ID_HEADER, HEADER_WEBHOOK_SIGNATURE as SIGNATURE_HEADER,
    HEADER_WEBHOOK_TIMESTAMP as TIMESTAMP_HEADER,
};

/// Maximum clock skew for an HTTP delivery, in either direction.
pub const TOLERANCE: std::time::Duration = std::time::Duration::from_mins(5);

/// W3C Trace Context §3.2.2, version 00. Invalid context must not block delivery.
#[must_use]
pub fn valid_traceparent(value: &str) -> bool {
    let mut parts = value.split('-');
    let valid_id = |part: &str, len| {
        part.len() == len
            && part
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && part.bytes().any(|b| b != b'0')
    };
    parts.next() == Some("00")
        && parts.next().is_some_and(|s| valid_id(s, 32))
        && parts.next().is_some_and(|s| valid_id(s, 16))
        && parts.next().is_some_and(|s| s == "00" || valid_id(s, 2))
        && parts.next().is_none()
}

/// A repeated field is ambiguous even when each value is well formed.
#[must_use]
pub fn request_traceparent(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all("traceparent").iter();
    let value = values.next()?.to_str().ok()?;
    (values.next().is_none() && valid_traceparent(value)).then_some(value)
}

/// Copy only a valid trace context from the signed envelope into the HTTP request.
pub fn with_traceparent(
    request: reqwest::RequestBuilder,
    value: Option<&serde_json::Value>,
) -> reqwest::RequestBuilder {
    match value
        .and_then(serde_json::Value::as_str)
        .filter(|s| valid_traceparent(s))
    {
        Some(tp) => request.header("traceparent", tp),
        None => request,
    }
}

/// A verified message ID for the receiver to deduplicate on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WebhookId(String);

impl WebhookId {
    /// The `webhook-id` header value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Bind a verified delivery to the CloudEvent before claiming its source and ID.
pub fn require_event_id(signed: &WebhookId, event_id: &str) -> crate::ApiResult<()> {
    if signed.as_str() != event_id {
        return Err(
            crate::ApiError::bad_request("webhook-id must match the CloudEvent id")
                .with_code("webhook_id_mismatch"),
        );
    }
    Ok(())
}

impl std::fmt::Display for WebhookId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An SDK error that services render as HTTP 401.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(transparent)]
pub struct WebhookError(#[from] pub standardwebhooks::WebhookError);

/// A refused webhook is `401` naming why — never a bare status.
impl From<WebhookError> for crate::ApiError {
    fn from(e: WebhookError) -> Self {
        Self::unauthorized(e.to_string()).with_code("webhook_signature_invalid")
    }
}

/// Sign the exact UTF-8 body using raw key bytes.
///
/// # Errors
///
/// Refuses an empty key or a non-UTF-8 body.
#[must_use = "a signing failure must stop delivery"]
pub fn sign(secret: &[u8], id: &str, timestamp: i64, body: &[u8]) -> Result<String, WebhookError> {
    std::str::from_utf8(body).map_err(|_| SdkError::InvalidPayload)?;
    if id.trim().is_empty() {
        return Err(SdkError::InvalidHeader("id").into());
    }
    Ok(Webhook::from_bytes(secret.to_vec())?.sign(id, timestamp, body)?)
}

/// The HMAC key a configured or issued secret stands for.
///
/// A Standard Webhooks secret is `whsec_` followed by the key in base64, and
/// unprefixed operator credentials supply their UTF-8 bytes.
///
/// # Errors
///
/// Refuses empty keys and malformed base64 after `whsec_`.
#[must_use = "invalid credentials must stop delivery"]
pub fn signing_key(secret: &str) -> Result<Vec<u8>, WebhookError> {
    let key = match secret.strip_prefix("whsec_") {
        Some(encoded) => base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(SdkError::InvalidSecret)?,
        None if secret.trim().is_empty() => return Err(SdkError::EmptySecret.into()),
        None => secret.as_bytes().to_vec(),
    };
    if key.is_empty() {
        return Err(SdkError::EmptySecret.into());
    }
    Ok(key)
}

/// Outbound keys for one direction. The previous key signs only before its cutoff.
#[derive(Clone)]
pub struct SigningKeys {
    current: secrecy::SecretSlice<u8>,
    previous: Option<(secrecy::SecretSlice<u8>, i64)>,
}

/// Invalid operator credentials. No key material appears in a finding.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The current key cannot sign.
    #[error("invalid current webhook signing key")]
    Current,
    /// The previous key cannot sign.
    #[error("invalid previous webhook signing key")]
    Previous,
    /// Both settings decode to the same key.
    #[error("current and previous webhook signing keys must differ")]
    Duplicate,
}

impl SigningKeys {
    /// Decode both keys once. The cutoff is an exclusive Unix timestamp in seconds.
    ///
    /// # Errors
    /// Rejects empty, malformed or duplicate keys.
    #[must_use = "invalid signing keys must stop startup"]
    pub fn new(current: &str, previous: Option<(&str, i64)>) -> Result<Self, KeyError> {
        let decode = |key: &str| {
            if key.trim().is_empty() {
                return None;
            }
            signing_key(key).ok().map(secrecy::SecretSlice::from)
        };
        let current = decode(current).ok_or(KeyError::Current)?;
        let previous = match previous {
            Some((secret, until)) => {
                let key = decode(secret).ok_or(KeyError::Previous)?;
                if key.expose_secret() == current.expose_secret() {
                    return Err(KeyError::Duplicate);
                }
                Some((key, until))
            }
            None => None,
        };
        Ok(Self { current, previous })
    }

    /// Check for reuse of an inbound credential, including equivalent whsec_ encodings.
    ///
    /// # Errors
    /// Rejects malformed credentials.
    #[must_use = "check direction separation before delivery"]
    pub fn contains(&self, secret: &str) -> Result<bool, WebhookError> {
        let key = secrecy::SecretSlice::from(signing_key(secret)?);
        Ok(self.current.expose_secret() == key.expose_secret()
            || self
                .previous
                .as_ref()
                .is_some_and(|(prev, _)| prev.expose_secret() == key.expose_secret()))
    }

    /// Sign a delivery attempt at its actual send time.
    ///
    /// # Errors
    /// Propagates signing failures.
    #[must_use = "a signing failure must stop delivery"]
    pub fn headers(
        &self,
        id: &str,
        timestamp: i64,
        body: &[u8],
    ) -> Result<[(&'static str, String); 3], WebhookError> {
        let mut result = headers(self.current.expose_secret(), id, timestamp, body)?;
        if let Some((previous, until)) = &self.previous
            && timestamp < *until
        {
            let other = sign(previous.expose_secret(), id, timestamp, body)?;
            result[2].1.push(' ');
            result[2].1.push_str(&other);
        }
        Ok(result)
    }
}

/// Sign with each active rotation key in order and join the signatures with spaces.
///
/// # Errors
///
/// Refuses an empty key set or any signing failure.
#[must_use = "a signing failure must stop delivery"]
pub fn sign_all(
    secrets: &[&str],
    id: &str,
    timestamp: i64,
    body: &[u8],
) -> Result<String, WebhookError> {
    if secrets.is_empty() {
        return Err(SdkError::EmptySecret.into());
    }
    let signatures = secrets
        .iter()
        .map(|secret| sign(&signing_key(secret)?, id, timestamp, body))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(signatures.join(" "))
}

/// Build the ID, timestamp and signature headers for one delivery.
///
/// # Errors
///
/// Propagates a signing failure from [`sign`].
#[must_use = "a signing failure must stop delivery"]
pub fn headers(
    secret: &[u8],
    id: &str,
    timestamp: i64,
    body: &[u8],
) -> Result<[(&'static str, String); 3], WebhookError> {
    Ok([
        (ID_HEADER, id.to_owned()),
        (TIMESTAMP_HEADER, timestamp.to_string()),
        (SIGNATURE_HEADER, sign(secret, id, timestamp, body)?),
    ])
}

/// Build delivery headers from a configured or issued secret.
///
/// # Errors
///
/// Propagates key decoding and signing failures.
#[must_use = "a signing failure must stop delivery"]
pub fn configured_headers(
    secret: &str,
    id: &str,
    timestamp: i64,
    body: &[u8],
) -> Result<[(&'static str, String); 3], WebhookError> {
    headers(&signing_key(secret)?, id, timestamp, body)
}

/// Authenticate a retained Kafka record at its signed timestamp.
///
/// # Errors
///
/// Refuses missing or invalid headers, keys, payloads and signatures.
#[must_use = "a failed verification must refuse the record"]
pub fn verify_retained_record(
    secret: &[u8],
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), WebhookError> {
    verify_at(secret, headers, body, None)
}

/// Verify with the configured Standard Webhooks secret and return the authenticated ID.
///
/// # Errors
///
/// See [`verify_request`] for signature and freshness refusals.
#[must_use = "a failed verification must refuse the delivery"]
pub fn verify_configured_request(
    secret: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<WebhookId, WebhookError> {
    verify_request(
        secret.map(signing_key).transpose()?.as_deref(),
        headers,
        body,
    )
}

/// Bind a verified delivery to the configured publisher before applying it.
///
/// # Errors
/// Returns 401 for a different source, including another service in the same tenant.
#[must_use = "only dispatch events from the expected publisher"]
pub fn require_event_source(event: &serde_json::Value, expected: &str) -> crate::ApiResult<()> {
    if event["source"] != expected {
        return Err(crate::ApiError::unauthorized("unexpected event producer")
            .with_code("event_source_invalid"));
    }
    Ok(())
}

/// Read a forwarded PID without truncation or contradictory routing claims.
///
/// # Errors
/// Refuses malformed or disagreeing PIDs.
#[must_use = "route only on a checked PID"]
pub fn event_pid(event: &serde_json::Value) -> crate::ApiResult<Option<u32>> {
    let invalid = || {
        crate::ApiError::unprocessable("invalid or conflicting event PID")
            .with_code("event_pid_invalid")
    };
    let mut pid = None;
    for value in [event.get("makopid"), event["data"].get("pid")]
        .into_iter()
        .flatten()
    {
        let n = value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(invalid)?;
        if pid.is_some_and(|p| p != n) {
            return Err(invalid());
        }
        pid = Some(n);
    }
    Ok(pid)
}

/// Verify the delivery before parsing JSON, then bind its ID before dispatch.
///
/// # Errors
/// Refuses invalid signatures, incomplete CloudEvents 1.0 envelopes and inconsistent delivery IDs.
#[must_use = "only dispatch an accepted CloudEvent"]
pub fn verify_cloud_event(
    tenant: &str,
    secret: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> crate::ApiResult<serde_json::Value> {
    let signed = verify_configured_request(secret, headers, body)?;
    let event = decode_event(tenant, body)?;
    require_event_id(&signed, event["id"].as_str().unwrap_or_default())?;
    if event["specversion"] != "1.0" {
        return Err(
            crate::ApiError::bad_request("expected CloudEvents specversion 1.0")
                .with_code("event_version_invalid"),
        );
    }
    for field in ["id", "source", "type"] {
        if event[field]
            .as_str()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(crate::ApiError::bad_request(format!(
                "CloudEvent requires a nonempty {field}"
            ))
            .with_code("event_identity_invalid"));
        }
    }
    if event["type"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("de.mako."))
        && !crate::cloudevent::accepts_handling(&event)
    {
        return Err(crate::ApiError::unprocessable(
            "missing or insufficient event handling labels",
        )
        .with_code("event_handling_invalid"));
    }
    Ok(event)
}

/// Decode an authenticated envelope before dispatch or claiming the delivery ID.
///
/// # Errors
/// Rejects ambiguous JSON and contradictory tenant claims.
#[must_use = "dispatch only the checked envelope"]
pub fn decode_event(tenant: &str, body: &[u8]) -> crate::ApiResult<serde_json::Value> {
    let event = parse_envelope(body)?;
    require_event_tenant(tenant, &event)?;
    Ok(event)
}

/// Read a single CloudEvent object for inspection without attaching a deployment.
///
/// # Errors
/// Requires a JSON event with unique member names at every depth (RFC 7493 §2.3).
#[must_use = "inspect only unambiguous envelopes"]
pub fn parse_envelope(body: &[u8]) -> crate::ApiResult<serde_json::Value> {
    use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
    use serde_json::{Map, Value};

    // A signature authenticates the bytes. A repeated name can still give two
    // consumers different owners or amounts for the same signed item.
    struct Unique;
    impl<'de> DeserializeSeed<'de> for Unique {
        type Value = Value;

        fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
            de.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Unique {
        type Value = Value;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON with unique object keys")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
            let mut fields = Map::new();
            while let Some(key) = input.next_key::<String>()? {
                if fields.contains_key(&key) {
                    return Err(serde::de::Error::custom("repeated JSON key"));
                }
                fields.insert(key, input.next_value_seed(Unique)?);
            }
            Ok(Value::Object(fields))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
            let mut items = Vec::new();
            while let Some(value) = input.next_element_seed(Unique)? {
                items.push(value);
            }
            Ok(Value::Array(items))
        }

        fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_str<E>(self, value: &str) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
    }

    let mut json = serde_json::Deserializer::from_slice(body);
    let event = json
        .deserialize_map(Unique)
        .and_then(|event| json.end().map(|()| event))
        .map_err(|_| {
            crate::ApiError::bad_request("expected one CloudEvent with unique JSON keys")
                .with_code("event_envelope_invalid")
        })?;
    if event.get("data_base64").is_some() {
        return Err(
            crate::ApiError::bad_request("expected JSON CloudEvent data")
                .with_code("event_envelope_invalid"),
        );
    }
    Ok(event)
}

/// Match the complete tenant suffix, including any colons in the isolation key.
///
/// # Errors
/// A foreign or malformed tenant claim prevents dispatch.
#[must_use = "a delivery cannot change the receiver's tenant"]
pub fn require_event_tenant(tenant: &str, event: &serde_json::Value) -> crate::ApiResult<()> {
    let foreign = event
        .get("tenantid")
        .is_some_and(|id| id.as_str() != Some(tenant));
    const PREFIX: &str = "urn:mako:";
    let wrong_feed = event["source"].as_str().is_some_and(|source| {
        if !source
            .get(..PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
        {
            return false;
        }
        match source
            .strip_prefix(PREFIX)
            .and_then(|s| s.split_once(":tenant:"))
        {
            Some(("makod", _)) => source != crate::cloudevent::engine_source(tenant),
            Some((service, owner)) => {
                service.trim().is_empty() || service.contains(':') || owner != tenant
            }
            None => true,
        }
    });
    if foreign || wrong_feed {
        return Err(
            crate::ApiError::forbidden("CloudEvent tenant does not match this deployment")
                .with_code("event_tenant_mismatch"),
        );
    }
    Ok(())
}

/// Verify an inbound webhook using raw key bytes and return the id to deduplicate on.
///
/// # Errors
///
/// Refuses malformed headers, stale timestamps, empty keys, invalid UTF-8 and mismatched signatures.
#[must_use = "a failed verification must refuse the delivery"]
pub fn verify_request(
    secret: Option<&[u8]>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<WebhookId, WebhookError> {
    verify_request_at(
        secret,
        headers,
        body,
        time::OffsetDateTime::now_utc().unix_timestamp(),
    )
}

#[must_use = "a failed verification must refuse the delivery"]
fn verify_request_at(
    secret: Option<&[u8]>,
    headers: &HeaderMap,
    body: &[u8],
    now: i64,
) -> Result<WebhookId, WebhookError> {
    verify_at(
        secret.ok_or(SdkError::EmptySecret)?,
        headers,
        body,
        Some(now),
    )?;
    headers
        .get(ID_HEADER)
        .and_then(|id| id.to_str().ok())
        .map(|id| WebhookId(id.to_owned()))
        .ok_or_else(|| SdkError::InvalidHeader("id").into())
}

#[must_use = "a failed verification must refuse the delivery"]
fn verify_at(
    secret: &[u8],
    headers: &HeaderMap,
    body: &[u8],
    received_at: Option<i64>,
) -> Result<(), WebhookError> {
    let webhook = Webhook::from_bytes(secret.to_vec())?;
    std::str::from_utf8(body).map_err(|_| SdkError::InvalidPayload)?;
    // Rotation carries multiple signatures in one field. Repeated fields
    // could give the verifier and the application different identities.
    for (header, field) in [
        (ID_HEADER, "id"),
        (TIMESTAMP_HEADER, "timestamp"),
        (SIGNATURE_HEADER, "signature"),
    ] {
        if headers.get_all(header).iter().nth(1).is_some() {
            return Err(SdkError::InvalidHeader(field).into());
        }
    }
    if headers
        .get(ID_HEADER)
        .is_some_and(|id| id.as_bytes().iter().all(u8::is_ascii_whitespace))
    {
        return Err(SdkError::InvalidHeader("id").into());
    }
    let now = match received_at {
        Some(now) => now,
        None => headers
            .get(TIMESTAMP_HEADER)
            .ok_or(SdkError::MissingHeader("timestamp"))?
            .to_str()
            .map_err(|_| SdkError::InvalidHeader("timestamp"))?
            .parse()
            .map_err(|_| SdkError::InvalidTimestamp)?,
    };
    Ok(webhook.verify_with_timestamp(body, headers, now)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};

    #[test]
    fn configured_keys_are_decoded_once_and_raw_keys_remain_opaque() {
        let id = "fixture";
        let ts = time::OffsetDateTime::now_utc().unix_timestamp();
        let key = b"whsec_AQID";
        let body = b"one event";
        let headers = signed(key, id, ts, body);
        let expected = Ok(WebhookId(id.into()));
        assert_eq!(
            verify_configured_request(Some("whsec_d2hzZWNfQVFJRA=="), &headers, body),
            expected
        );
        assert_eq!(verify_request(Some(key), &headers, body), expected);
        assert_eq!(
            verify_configured_request(Some("whsec_AQID"), &headers, body),
            Err(SdkError::InvalidSignature.into())
        );
    }

    /// A `whsec_` secret signs with its decoded key; any other with its bytes.
    #[test]
    fn a_whsec_secret_signs_with_its_decoded_key() {
        assert_eq!(signing_key("whsec_AQID").unwrap(), vec![1, 2, 3]);
        assert_eq!(signing_key("plain").unwrap(), b"plain".to_vec());
        let h = signed(b"whsec_%%", "m", now(), b"{}");
        assert!(matches!(
            verify_configured_request(Some("whsec_%%"), &h, b"{}"),
            Err(WebhookError(SdkError::InvalidSecret(_)))
        ));
        for secret in ["", "  ", "whsec_"] {
            assert_eq!(signing_key(secret), Err(SdkError::EmptySecret.into()));
        }
    }

    #[test]
    fn trace_context_is_bounded_and_must_identify_a_trace_and_parent() {
        let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert!(valid_traceparent(tp));
        assert!(valid_traceparent(&tp.replace("-01", "-00")));
        for invalid in [
            tp.to_uppercase(),
            tp.replace("00f067aa0ba902b7", "0000000000000000"),
            tp.replace(
                "4bf92f3577b34da6a3ce929d0e0e4736",
                "00000000000000000000000000000000",
            ),
            format!("{tp}-extra"),
            format!("{tp}\r\n"),
            tp.replacen("00-", "ff-", 1),
        ] {
            assert!(!valid_traceparent(&invalid));
        }
    }

    #[test]
    fn overlap_ends_at_the_cutoff_even_for_the_same_event() {
        let keys = SigningKeys::new("next", Some(("whsec_b2xk", 100))).unwrap();
        assert!(keys.contains("old").unwrap());
        assert!(keys.contains("whsec_bmV4dA==").unwrap());
        assert!(!keys.contains("other").unwrap());
        for at in [99, 100, 101] {
            let signed = keys.headers("delivery", at, b"{}").unwrap();
            let expected = if at < 100 {
                &["next", "old"][..]
            } else {
                &["next"][..]
            };
            assert_eq!(
                signed[2],
                (
                    SIGNATURE_HEADER,
                    sign_all(expected, "delivery", at, b"{}").unwrap()
                )
            );
        }
        assert!(matches!(
            SigningKeys::new("old", Some(("whsec_b2xk", 100))),
            Err(KeyError::Duplicate)
        ));
        assert!(SigningKeys::new("  ", None).is_err());
        assert!(SigningKeys::new("next", Some(("whsec_!", 100))).is_err());
    }

    #[test]
    fn two_active_secrets_give_two_signatures() {
        let ts = now();
        let keys = ["old", "new"];
        let mut h = signed(keys[0].as_bytes(), "id-1", ts, b"{}");
        let signatures = sign_all(&keys, "id-1", ts, b"{}").unwrap();
        assert_eq!(signatures.split(' ').count(), 2);
        h.insert(SIGNATURE_HEADER, signatures.parse().unwrap());
        for key in keys {
            assert!(verify_configured_request(Some(key), &h, b"{}").is_ok());
        }
        assert!(verify_request(Some(b"other"), &h, b"{}").is_err());
    }

    fn now() -> i64 {
        time::OffsetDateTime::now_utc().unix_timestamp()
    }

    /// The tolerance as a signed offset, for building out-of-window fixtures.
    fn tolerance_secs() -> i64 {
        i64::try_from(TOLERANCE.as_secs()).expect("the tolerance is minutes, not epochs")
    }

    fn signed(secret: &[u8], id: &str, ts: i64, body: &[u8]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in headers(secret, id, ts, body).unwrap() {
            h.insert(
                HeaderName::from_static(name),
                HeaderValue::from_str(&value).expect("ascii"),
            );
        }
        h
    }

    #[test]
    fn dispatch_requires_a_key_and_a_complete_identity() {
        let valid = serde_json::json!({"specversion":"1.0","id":"one","type":"test.event","source":"urn:test"});
        let receive = |event: &serde_json::Value, sign: bool| {
            let body = serde_json::to_vec(event).unwrap();
            let headers = if sign {
                signed(
                    b"test",
                    "one",
                    time::OffsetDateTime::now_utc().unix_timestamp(),
                    &body,
                )
            } else {
                HeaderMap::new()
            };
            verify_cloud_event("north", sign.then_some("test"), &headers, &body)
        };
        assert!(receive(&valid, false).is_err());
        assert_eq!(receive(&valid, true).unwrap(), valid);
        for field in ["specversion", "id", "source", "type"] {
            let mut event = valid.clone();
            event.as_object_mut().unwrap().remove(field);
            assert!(receive(&event, true).is_err());
            for invalid in [serde_json::Value::Null, "  ".into(), 1.into()] {
                event[field] = invalid;
                assert!(receive(&event, true).is_err());
            }
        }
        let mut future = valid.clone();
        future["specversion"] = "2.0".into();
        assert_eq!(
            receive(&future, true).unwrap_err().code(),
            Some("event_version_invalid")
        );
    }

    #[test]
    fn cloud_event_identity_is_bound_before_dispatch() {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let secret = "local-test-key";
        for id in [
            serde_json::json!("another"),
            serde_json::Value::Null,
            serde_json::json!(42),
            serde_json::json!("evt-A"),
        ] {
            let event = serde_json::json!({"specversion":"1.0","type":"test.event","source":"urn:test","id":id});
            let body = serde_json::to_vec(&event).unwrap();
            let headers = signed(secret.as_bytes(), "evt-A", now, &body);
            let accepted = verify_cloud_event("north", Some(secret), &headers, &body);
            if id == "evt-A" {
                assert_eq!(accepted.unwrap(), event);
            } else {
                assert!(accepted.is_err());
            }
            assert!(verify_cloud_event("north", Some("different-key"), &headers, &body).is_err());
        }
    }

    #[test]
    fn signed_mako_deliveries_must_meet_the_catalogue_floor() {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let event = serde_json::json!({
            "specversion":"1.0","source":"urn:test",
            "id": "delivery", "type": mako_events::mako::PROCESS_COMPLETED,
            "dataclassification": "confidential", "dataregulation": "GDPR",
            "datacategory": "standard"
        });
        let receive = |message: &serde_json::Value| {
            let body = serde_json::to_vec(message).unwrap();
            let headers = signed(b"test", "delivery", now, &body);
            verify_cloud_event("north", Some("test"), &headers, &body)
        };
        receive(&event).unwrap();
        for (field, value) in [
            ("type", "de.mako.unregistered"),
            ("dataclassification", "internal"),
            ("datacategory", "non-sensitive"),
            ("dataregulation", "unknown"),
        ] {
            let mut changed = event.clone();
            changed[field] = value.into();
            assert!(receive(&changed).is_err());
            if field != "type" {
                changed.as_object_mut().unwrap().remove(field);
                assert!(receive(&changed).is_err());
            }
        }
    }

    #[test]
    fn signed_fanout_is_bound_to_the_exact_tenant_before_dispatch() {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        for (owner, claim, valid) in [
            ("north", serde_json::json!("north"), true),
            ("other:tenant:north", serde_json::json!("north"), false),
            ("north", serde_json::json!("south"), false),
            ("north", serde_json::Value::Null, false),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"specversion":"1.0","type":"test.event","source":crate::source("marktd",owner),"tenantid":claim,"id":"one"})).unwrap();
            let headers = signed(b"test", "one", now, &body);
            let result = verify_cloud_event("north", Some("test"), &headers, &body);
            if valid {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().code(), Some("event_tenant_mismatch"));
            }
        }
    }

    #[test]
    fn signed_sources_bind_the_complete_deployment_key() {
        let tenant = "north:tenant:site";
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        for (source, allowed) in [
            (crate::source("productd", tenant), true),
            ("urn:mako:productd".into(), false),
            ("URN:MAKO:productd:tenant:foreign".into(), false),
            (crate::source("productd", "site"), false),
            (crate::source("billingd", "other"), false),
            (crate::source("makod", tenant), false),
            (crate::cloudevent::engine_source(tenant), true),
            (crate::cloudevent::engine_source("other"), false),
            ("urn:partner:tenant:external".to_owned(), true),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"specversion":"1.0","type":"test.event","source":source,"tenantid":tenant,"id":"one"})).unwrap();
            let headers = signed(b"test", "one", now, &body);
            let result = verify_cloud_event(tenant, Some("test"), &headers, &body);
            assert_eq!(result.is_ok(), allowed, "{source}");
            if !allowed {
                assert_eq!(result.unwrap_err().code(), Some("event_tenant_mismatch"));
            }
        }
    }

    #[test]
    fn sibling_items_have_independent_names_and_keep_json_types() {
        let body = br#"{"data":[{"id":18446744073709551615,"v":true},{"id":-1,"v":null},{"id":"a","v":1.25}]}"#;
        assert_eq!(
            parse_envelope(body).unwrap(),
            serde_json::from_slice::<serde_json::Value>(body).unwrap()
        );
    }

    #[test]
    fn signed_envelope_has_one_interpretation() {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        for fields in [
            r#""source":"urn:mako:billingd:tenant:other","sourc\u0065":"urn:test""#,
            r#""source":"urn:test","tenantid":"other","tenantid":"north""#,
            r#""source":"urn:test","id":"one""#,
            r#""source":"urn:test","data":{"id":"a","\u0069d":"b"}"#,
            r#""source":"urn:test","data":[{"aliases":[{"id":"a","id":"b"}]}]"#,
            r#""source":"urn:test","data":{"items":[{"amount":1,"amount":2}]}"#,
            r#""source":"urn:test","data":{},"data_base64":"e30=""#,
            r#""source":"urn:test","data_base64":"e30=""#,
            r#""source":"urn:test","data":{},"data":null"#,
            r#""source":"urn:test"} {}"#,
        ] {
            let body =
                format!(r#"{{"specversion":"1.0","type":"test.event","id":"one",{fields}}}"#);
            let headers = signed(b"test", "one", now, body.as_bytes());
            let err =
                verify_cloud_event("north", Some("test"), &headers, body.as_bytes()).unwrap_err();
            assert_eq!(err.code(), Some("event_envelope_invalid"));
        }
    }

    /// The [Standard Webhooks] reference vector, from the specification's own
    /// example. Pinning it is what makes "we implement the spec" checkable
    /// rather than asserted — a receiver in any other language must agree.
    ///
    /// [Standard Webhooks]: https://www.standardwebhooks.com/
    #[test]
    fn the_reference_vector_matches() {
        let secret = base64::engine::general_purpose::STANDARD
            .decode("MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw")
            .expect("the spec's secret is base64");
        let sig = sign(
            &secret,
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            1_614_265_330,
            br#"{"test": 2432232314}"#,
        )
        .unwrap();
        assert_eq!(sig, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
    }

    /// The signature covers the id and the timestamp, not the body alone.
    ///
    /// Signing the body alone lets a captured POST replay for ever: the id and
    /// the timestamp are what bind a signature to one delivery.
    #[test]
    fn the_signature_covers_the_id_and_the_timestamp() {
        let (secret, body, ts) = (b"s3cr3t".as_slice(), b"{}".as_slice(), now());
        let base = sign(secret, "msg_1", ts, body);
        assert_ne!(base, sign(secret, "msg_2", ts, body), "id is covered");
        assert_ne!(base, sign(secret, "msg_1", ts + 1, body), "ts is covered");
        assert_ne!(base, sign(secret, "msg_1", ts, b"x"), "body is covered");
    }

    /// A replayed request is refused even though its signature is still valid.
    #[test]
    fn a_stale_timestamp_is_refused() {
        let (secret, body) = (b"s3cr3t".as_slice(), b"{}".as_slice());
        let received_at = 1_780_000_000;
        let old = received_at - tolerance_secs() - 1;
        let h = signed(secret, "msg_1", old, body);

        // The signature itself still verifies — which is exactly why the
        // timestamp check has to be the verifier's job and not the caller's.
        verify_retained_record(secret, &h, body).expect("retained record");
        assert_eq!(
            verify_request_at(Some(secret), &h, body, received_at),
            Err(SdkError::TimestampTooOldError.into())
        );
    }

    /// A clock far in the future is refused too: it would extend the window a
    /// captured request stays valid for.
    #[test]
    fn a_future_timestamp_is_refused() {
        let (secret, body) = (b"s3cr3t".as_slice(), b"{}".as_slice());
        let received_at = 1_780_000_000;
        let ahead = received_at + tolerance_secs() + 1;
        assert_eq!(
            verify_request_at(
                Some(secret),
                &signed(secret, "m", ahead, body),
                body,
                received_at
            ),
            Err(SdkError::FutureTimestampError.into())
        );
    }

    /// Modest clock skew between two hosts is accepted in both directions.
    #[test]
    fn skew_inside_the_tolerance_is_accepted() {
        let (secret, body) = (b"s3cr3t".as_slice(), b"{}".as_slice());
        let received_at = 1_780_000_000;
        for offset in [-tolerance_secs(), -1, 0, 1, tolerance_secs()] {
            let ts = received_at + offset;
            assert!(
                verify_request_at(
                    Some(secret),
                    &signed(secret, "m", ts, body),
                    body,
                    received_at
                )
                .is_ok(),
                "offset {offset}s must verify"
            );
        }
    }

    /// The happy path hands back the id, so a receiver has what it needs to
    /// deduplicate without reaching into the headers again.
    #[test]
    fn a_valid_request_returns_the_id_to_deduplicate_on() {
        let (secret, body) = (b"s3cr3t".as_slice(), b"{\"a\":1}".as_slice());
        let h = signed(secret, "de.mako.engine.process.initiated/42", now(), body);
        assert_eq!(
            verify_request(Some(secret), &h, body),
            Ok(WebhookId("de.mako.engine.process.initiated/42".to_owned()))
        );
    }

    #[test]
    fn ambiguous_header_fields_are_refused_even_when_the_first_signature_verifies() {
        let ts = now();
        for field in [ID_HEADER, TIMESTAMP_HEADER, SIGNATURE_HEADER] {
            let mut h = signed(b"key", "m", ts, b"{}");
            h.append(field, HeaderValue::from_static("other"));
            assert!(verify_request(Some(b"key"), &h, b"{}").is_err());
            assert!(verify_retained_record(b"key", &h, b"{}").is_err());
        }
        let mut h = signed(b"key", "m", ts, b"{}");
        h.insert(
            SIGNATURE_HEADER,
            sign_all(&["key", "next"], "m", ts, b"{}")
                .unwrap()
                .parse()
                .unwrap(),
        );
        for key in ["key", "next"] {
            assert!(verify_configured_request(Some(key), &h, b"{}").is_ok());
        }
    }

    #[test]
    fn an_unknown_signature_version_is_skipped() {
        let ts = now();
        let mut h = signed(b"key", "m", ts, b"{}");
        let sig = format!("v1a,ignored {}", h[SIGNATURE_HEADER].to_str().unwrap());
        h.insert(SIGNATURE_HEADER, sig.parse().unwrap());
        assert!(verify_request(Some(b"key"), &h, b"{}").is_ok());
        h.insert(SIGNATURE_HEADER, "v1a,ignored".parse().unwrap());
        assert!(verify_request(Some(b"key"), &h, b"{}").is_err());
    }

    #[test]
    fn a_wrong_secret_or_a_tampered_body_is_refused() {
        let (secret, body, ts) = (b"s3cr3t".as_slice(), b"{}".as_slice(), now());
        let h = signed(secret, "m", ts, body);
        assert_eq!(
            verify_request(Some(b"wrong"), &h, body),
            Err(SdkError::InvalidSignature.into())
        );
        assert_eq!(
            verify_request(Some(secret), &h, b"tampered"),
            Err(SdkError::InvalidSignature.into())
        );
    }

    /// Each missing header is named, so an integrator debugging a 401 learns
    /// which of the three they forgot.
    #[test]
    fn each_missing_header_names_itself() {
        let (secret, body, ts) = (b"s3cr3t".as_slice(), b"{}".as_slice(), now());
        let full = signed(secret, "m", ts, body);
        for (missing, name) in [
            (ID_HEADER, "id"),
            (TIMESTAMP_HEADER, "timestamp"),
            (SIGNATURE_HEADER, "signature"),
        ] {
            let mut h = full.clone();
            h.remove(missing);
            assert_eq!(
                verify_request(Some(secret), &h, body),
                Err(SdkError::MissingHeader(name).into())
            );
        }
    }

    #[test]
    fn a_non_numeric_timestamp_is_a_header_fault() {
        let (secret, body) = (b"s3cr3t".as_slice(), b"{}".as_slice());
        let mut h = signed(secret, "m", now(), body);
        h.insert(
            HeaderName::from_static(TIMESTAMP_HEADER),
            "not-a-number".parse().unwrap(),
        );
        assert_eq!(
            verify_request(Some(secret), &h, body),
            Err(SdkError::InvalidTimestamp.into())
        );
    }

    /// Dev mode verifies nothing and still surfaces the id, so a handler's
    /// deduplication runs in the environment nobody tests too.
    #[test]
    fn missing_key_never_authenticates_an_attacker_supplied_id() {
        for h in [HeaderMap::new(), signed(b"arbitrary", "m", now(), b"{}")] {
            assert_eq!(
                verify_request(None, &h, b"{}"),
                Err(SdkError::EmptySecret.into())
            );
            for key in [None, Some("  ")] {
                assert_eq!(
                    verify_configured_request(key, &h, b"{}"),
                    Err(SdkError::EmptySecret.into())
                );
            }
        }
    }

    #[test]
    fn every_refusal_is_a_401() {
        let error = crate::ApiError::from(WebhookError::from(SdkError::InvalidSignature));
        assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(error.code(), Some("webhook_signature_invalid"));
    }

    /// Agentplane deliveries share these header names and the symmetric signature version.
    #[test]
    fn the_header_names_are_the_spec_s_and_agentplane_s() {
        assert_eq!(ID_HEADER, "webhook-id");
        assert_eq!(TIMESTAMP_HEADER, "webhook-timestamp");
        assert_eq!(SIGNATURE_HEADER, "webhook-signature");
        assert!(sign(b"k", "m", 0, b"{}").unwrap().starts_with("v1,"));
    }

    #[test]
    fn an_empty_body_round_trips() {
        let ts = now();
        assert!(
            verify_request(Some(b"k"), &signed(b"k", "m", ts, b""), b"").is_ok(),
            "an empty body is signable and verifiable like any other"
        );
    }

    #[test]
    fn an_empty_key_refuses_signing_and_verification() {
        let body = b"{}";
        let ts = now();
        assert_eq!(sign(b"", "m", ts, body), Err(SdkError::EmptySecret.into()));
        assert_eq!(
            sign_all(&["key", ""], "m", ts, body),
            Err(SdkError::EmptySecret.into())
        );
        assert_eq!(
            verify_request(Some(b""), &signed(b"key", "m", ts, body), body),
            Err(SdkError::EmptySecret.into())
        );
    }

    #[test]
    fn a_non_utf8_body_refuses_signing_and_verification() {
        let ts = now();
        let headers = signed(b"key", "m", ts, b"{}");
        assert_eq!(
            sign(b"key", "m", ts, &[0xff]),
            Err(SdkError::InvalidPayload.into())
        );
        assert_eq!(
            verify_request(Some(b"key"), &headers, &[0xff]),
            Err(SdkError::InvalidPayload.into())
        );
    }

    #[test]
    fn extreme_timestamps_are_stale_on_http_and_verifiable_on_retained_records() {
        let received_at = 1_780_000_000;
        for ts in [i64::MIN, i64::MAX] {
            let h = signed(b"key", "m", ts, b"{}");
            assert!(verify_request_at(Some(b"key"), &h, b"{}", received_at).is_err());
            verify_retained_record(b"key", &h, b"{}").unwrap();
        }
    }
}
