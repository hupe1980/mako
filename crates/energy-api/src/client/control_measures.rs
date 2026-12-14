//! Signed MSB calls for Control Measures v1.

use reqwest::StatusCode;
use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use url::Url;

use crate::Error;
use crate::models::electricity::{CommandControl, CommandRegular, LocationId, RequestMeta};
use crate::transport::{
    content_security as cs,
    http::{TlsConfig, build_client},
};

/// Technical outcome of one signed delivery attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    /// The MSB accepted the request for asynchronous processing.
    Accepted,
    /// The HTTP status allows a later attempt with a fresh transaction ID.
    Retryable(StatusCode),
    /// The peer declined the request.
    Rejected(StatusCode),
}

/// Client for a single HTTPS MSB endpoint and EMT.API signing identity.
pub struct ControlMeasuresClient {
    base: Url,
    http: reqwest::Client,
    key: cs::ContentSigningKey,
    certificate: String,
}

impl ControlMeasuresClient {
    /// Configure mutual TLS and verify that the content certificate names the signing key.
    pub fn new(
        base: Url,
        tls: &TlsConfig,
        key: cs::ContentSigningKey,
        certificate: &[u8],
    ) -> Result<Self, Error> {
        if base.scheme() != "https"
            || base.host().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.fragment().is_some()
            || base.query().is_some()
        {
            return Err(Error::Protocol(
                "expected an HTTPS endpoint without credentials, query or fragment".into(),
            ));
        }
        if tls.client_cert_pem.is_none() || tls.client_key_pem.is_none() || tls.accept_invalid_certs
        {
            return Err(Error::Transport(
                "Control Measures requires verified mutual TLS".into(),
            ));
        }
        if cs::certificate_key(certificate)? != *key.verifying_key() {
            return Err(Error::Signature(
                "content key does not match certificate".into(),
            ));
        }
        Ok(Self {
            base,
            http: build_client(tls)?,
            key,
            certificate: cs::cert_header_value(certificate),
        })
    }

    /// Submit a power limit to the MSB.
    pub async fn konfiguration(
        &self,
        location: &LocationId,
        order: &CommandControl,
        meta: RequestMeta,
    ) -> Result<Delivery, Error> {
        self.send("konfiguration", "commandControl", location, order, meta)
            .await
    }

    /// Restore the regular state.
    pub async fn initial_zustand(
        &self,
        location: &LocationId,
        order: &CommandRegular,
        meta: RequestMeta,
    ) -> Result<Delivery, Error> {
        self.send("initialZustand", "commandRegular", location, order, meta)
            .await
    }

    async fn send(
        &self,
        method: &str,
        parameter: &str,
        location: &LocationId,
        order: &impl Serialize,
        meta: RequestMeta,
    ) -> Result<Delivery, Error> {
        let request = self.signed_request(method, parameter, location, order, meta)?;
        let status = self
            .http
            .execute(request)
            .await
            .map_err(delivery_error)?
            .status();
        classify(status)
    }

    fn signed_request(
        &self,
        method: &str,
        parameter: &str,
        location: &LocationId,
        order: &impl Serialize,
        meta: RequestMeta,
    ) -> Result<reqwest::Request, Error> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| Error::Protocol("invalid MSB endpoint".into()))?
            .pop_if_empty()
            .extend(["[Post]", "steuerbefehl", method, ""]);
        url.query_pairs_mut()
            .append_pair("locationId", &location.to_string())
            .append_pair(parameter, &serde_json::to_string(order)?);
        let created = meta
            .creation_date_time
            .format(&Rfc3339)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let tx = meta.transaction_id.to_string();
        let initial = meta.initial_transaction_id.map(|id| id.to_string());
        let inputs = cs::SignedInputs {
            uri: url.as_str(),
            payload: &[],
            creation_date_time: &created,
            transaction_id: &tx,
            initial_transaction_id: initial.as_deref(),
        };
        let (digest, signature) = cs::sign_request(&inputs, &self.key)?;
        let mut req = self
            .http
            .post(url)
            .header("creationDateTime", created)
            .header("transactionId", tx)
            .header(cs::HEADER_DIGEST, digest)
            .header(cs::HEADER_SIGNATURE, signature)
            .header(cs::HEADER_CERT, &self.certificate);
        if let Some(first) = initial {
            req = req.header("initialTransactionId", first);
        }
        req.build()
            .map_err(|e| Error::Transport(e.without_url().to_string()))
    }
}

// The signed URL carries the order. Only fixed diagnostic labels may enter the evidence log.
fn delivery_error(error: reqwest::Error) -> Error {
    use std::{error::Error as _, io};

    if error.is_timeout() {
        return Error::Transport("request timed out".into());
    }
    let mut cause = error.source();
    while let Some(err) = cause {
        if let Some(tls) = err.downcast_ref::<rustls::Error>() {
            let reason = match tls {
                rustls::Error::InvalidCertificate(_) => "TLS certificate verification failed",
                _ => "TLS handshake failed",
            };
            return Error::Transport(reason.into());
        }
        if let Some(io) = err.downcast_ref::<io::Error>() {
            if io.kind() == io::ErrorKind::ConnectionRefused {
                return Error::Transport("connection refused".into());
            }
            cause = io.get_ref().map(|inner| inner as &dyn std::error::Error);
        } else {
            cause = err.source();
        }
    }
    let reason = if error.is_connect() {
        "connection failed"
    } else {
        "request failed"
    };
    Error::Transport(reason.into())
}

fn classify(status: StatusCode) -> Result<Delivery, Error> {
    Ok(match status {
        StatusCode::ACCEPTED => Delivery::Accepted,
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => Delivery::Retryable(status),
        status if status.is_server_error() => Delivery::Retryable(status),
        status if status.is_client_error() => Delivery::Rejected(status),
        _ => return Err(Error::Protocol(format!("unexpected MSB status {status}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bp256::pkcs8::DecodePrivateKey as _;

    #[test]
    fn signs_the_encoded_target_and_original_attempt() {
        let cert = include_bytes!("../../tests/fixtures/control-measures/signer.der");
        let client = ControlMeasuresClient {
            base: Url::parse("https://msb.example/api/").unwrap(),
            http: build_client(&TlsConfig::default()).unwrap(),
            key: cs::ContentSigningKey::from_pkcs8_der(include_bytes!(
                "../../tests/fixtures/control-measures/signer.pkcs8"
            ))
            .unwrap(),
            certificate: cs::cert_header_value(cert),
        };
        let first = RequestMeta::new(None);
        let retry = RequestMeta::new(Some(first.transaction_id));
        let order = CommandRegular {
            execution_time_from: "2026-09-01T00:00:00Z".into(),
        };
        let location = LocationId::NetworkLocation("E1234848431".parse().unwrap());
        let request = client
            .signed_request("initialZustand", "commandRegular", &location, &order, retry)
            .unwrap();
        assert_eq!(
            request.url().path(),
            "/api/[Post]/steuerbefehl/initialZustand/"
        );
        let params: Vec<_> = request.url().query_pairs().collect();
        assert_eq!(params[1].1, serde_json::to_string(&order).unwrap());
        let header = |name| request.headers().get(name).unwrap().to_str().unwrap();
        assert_eq!(
            header("initialTransactionId"),
            first.transaction_id.to_string()
        );
        assert_ne!(header("transactionId"), header("initialTransactionId"));
        let inputs = cs::SignedInputs {
            uri: request.url().as_str(),
            payload: &[],
            creation_date_time: header("creationDateTime"),
            transaction_id: header("transactionId"),
            initial_transaction_id: Some(header("initialTransactionId")),
        };
        cs::verify_request(
            &inputs,
            header(cs::HEADER_DIGEST),
            header(cs::HEADER_SIGNATURE),
            &cs::certificate_key(cert).unwrap(),
        )
        .unwrap();
        assert_eq!(classify(StatusCode::ACCEPTED).unwrap(), Delivery::Accepted);
        assert!(matches!(
            classify(StatusCode::TOO_MANY_REQUESTS),
            Ok(Delivery::Retryable(_))
        ));
        assert!(matches!(
            classify(StatusCode::UNAUTHORIZED),
            Ok(Delivery::Rejected(_))
        ));
        assert!(classify(StatusCode::TEMPORARY_REDIRECT).is_err());
    }
}
