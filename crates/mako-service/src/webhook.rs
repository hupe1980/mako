//! Standard Webhooks for UTF-8 event bodies. HTTP receivers check freshness
//! and deduplicate on the returned ID. Retained Kafka records use detached
//! signature verification because their delivery can outlast the HTTP window.

use axum::http::HeaderMap;
use base64::Engine as _;
use standardwebhooks::{Webhook, WebhookError as SdkError};

pub use standardwebhooks::{
    HEADER_WEBHOOK_ID as ID_HEADER, HEADER_WEBHOOK_SIGNATURE as SIGNATURE_HEADER,
    HEADER_WEBHOOK_TIMESTAMP as TIMESTAMP_HEADER,
};

/// Maximum clock skew for an HTTP delivery, in either direction.
pub const TOLERANCE: std::time::Duration = std::time::Duration::from_mins(5);

/// A verified message ID for the receiver to deduplicate on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WebhookId(pub String);

impl WebhookId {
    /// The `webhook-id` header value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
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

impl From<WebhookError> for axum::http::StatusCode {
    fn from(_: WebhookError) -> Self {
        Self::UNAUTHORIZED
    }
}

/// A refused webhook is `401` naming why — never a bare status.
impl From<WebhookError> for crate::ApiError {
    fn from(e: WebhookError) -> Self {
        Self::unauthorized(e.to_string())
    }
}

/// Sign the exact UTF-8 body using raw key bytes.
///
/// # Errors
///
/// Refuses an empty key or a non-UTF-8 body.
#[must_use = "a signing failure must stop delivery"]
pub fn sign(secret: &[u8], id: &str, timestamp: i64, body: &[u8]) -> Result<String, WebhookError> {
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
        None => secret.as_bytes().to_vec(),
    };
    if key.is_empty() {
        return Err(SdkError::EmptySecret.into());
    }
    Ok(key)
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
) -> Result<Option<WebhookId>, WebhookError> {
    verify_request(
        secret.map(signing_key).transpose()?.as_deref(),
        headers,
        body,
    )
}

/// Verify an inbound webhook using raw key bytes and return the id to deduplicate on.
///
/// `secret = None` disables verification (dev mode) and yields whatever
/// `webhook-id` the request carried, or `None` when it carried none.
///
/// # Errors
///
/// Refuses malformed headers, stale timestamps, empty keys, invalid UTF-8 and mismatched signatures.
#[must_use = "a failed verification must refuse the delivery"]
pub fn verify_request(
    secret: Option<&[u8]>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<WebhookId>, WebhookError> {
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
) -> Result<Option<WebhookId>, WebhookError> {
    if let Some(key) = secret {
        verify_at(key, headers, body, Some(now))?;
    }
    Ok(headers
        .get(ID_HEADER)
        .and_then(|id| id.to_str().ok())
        .map(|id| WebhookId(id.to_owned())))
}

#[must_use = "a failed verification must refuse the delivery"]
fn verify_at(
    secret: &[u8],
    headers: &HeaderMap,
    body: &[u8],
    received_at: Option<i64>,
) -> Result<(), WebhookError> {
    let webhook = Webhook::from_bytes(secret.to_vec())?;
    let timestamp: i64 = headers
        .get(TIMESTAMP_HEADER)
        .ok_or(SdkError::MissingHeader("timestamp"))?
        .to_str()
        .map_err(|_| SdkError::InvalidHeader("timestamp"))?
        .parse()
        .map_err(|_| SdkError::InvalidTimestamp)?;
    // The SDK computes now - timestamp and now + tolerance with signed arithmetic.
    let now = received_at
        .unwrap_or(timestamp)
        .min(i64::MAX - TOLERANCE.as_secs().cast_signed());
    now.checked_sub(timestamp)
        .ok_or(SdkError::InvalidTimestamp)?;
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
        let expected = Ok(Some(WebhookId(id.into())));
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
        for secret in ["", "whsec_"] {
            assert_eq!(signing_key(secret), Err(SdkError::EmptySecret.into()));
        }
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
            Ok(Some(WebhookId(
                "de.mako.engine.process.initiated/42".to_owned()
            )))
        );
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
    fn dev_mode_still_surfaces_the_id() {
        let mut h = HeaderMap::new();
        h.insert(HeaderName::from_static(ID_HEADER), "m".parse().unwrap());
        assert_eq!(
            verify_request(None, &h, b"{}"),
            Ok(Some(WebhookId("m".to_owned())))
        );
        assert_eq!(verify_request(None, &HeaderMap::new(), b"{}"), Ok(None));
    }

    #[test]
    fn every_refusal_is_a_401() {
        assert_eq!(
            StatusCode::from(WebhookError::from(SdkError::InvalidSignature)),
            StatusCode::UNAUTHORIZED
        );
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
