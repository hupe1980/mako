//! Authenticate the signed target and the EMT.API content certificate before dispatch.

use super::ControlMeasuresHandler;
use crate::server::{empty_body, one_header};
use crate::{Error, transport::content_security as cs};
use axum::{
    Router,
    extract::{OriginalUri, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use base64ct::{Base64, Encoding};
use ecdsa::signature::hazmat::PrehashVerifier as _;
use pki_types::{
    AlgorithmIdentifier, CertificateDer, InvalidSignature, SignatureVerificationAlgorithm,
    TrustAnchor, UnixTime, alg_id,
};
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::sync::Arc;
use url::Url;

/// Authenticate each request against the public HTTPS origin and DER trust anchors.
/// The handler owns deduplication and any local freshness policy. On a callback,
/// `referenceId` identifies the order and `meta.reference_id()` identifies the callback across retries.
pub fn verified_router<S: ControlMeasuresHandler>(
    handler: Arc<S>,
    origin: Url,
    roots: &[Vec<u8>],
    intermediates: &[Vec<u8>],
) -> Result<Router, Error> {
    if roots.is_empty()
        || origin.scheme() != "https"
        || origin.host().is_none()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !origin.username().is_empty()
        || origin.password().is_some()
    {
        return Err(Error::Protocol(
            "verified router needs an HTTPS origin and trust anchors".into(),
        ));
    }
    let anchors = roots
        .iter()
        .map(|der| {
            webpki::anchor_from_trusted_cert(&CertificateDer::from(der.as_slice()))
                .map(|anchor| anchor.to_owned())
                .map_err(|e| Error::Signature(e.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let trust = Arc::new(Trust {
        origin: origin.origin().ascii_serialization(),
        anchors,
        intermediates: intermediates
            .iter()
            .cloned()
            .map(CertificateDer::from)
            .collect(),
    });
    Ok(super::routes(handler)
        .route_layer(middleware::from_fn_with_state(trust, verify))
        .route_layer(middleware::from_fn(empty_body)))
}

struct Trust {
    origin: String,
    anchors: Vec<TrustAnchor<'static>>,
    intermediates: Vec<CertificateDer<'static>>,
}

async fn verify(
    State(trust): State<Arc<Trust>>,
    OriginalUri(uri): OriginalUri,
    req: Request,
    next: Next,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let signed_uri = format!("{}{path}", trust.origin);
    if !authenticates(&trust, &signed_uri, req.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(req).await
}

fn authenticates(trust: &Trust, uri: &str, headers: &axum::http::HeaderMap) -> bool {
    let checked = || -> Option<()> {
        let header = |key| one_header(headers, key).ok().flatten();
        let encoded = header(cs::HEADER_CERT)?
            .strip_prefix(':')?
            .strip_suffix(':')?;
        let der = CertificateDer::from(Base64::decode_vec(encoded).ok()?);
        let cert = webpki::EndEntityCert::try_from(&der).ok()?;
        let mut algorithms = webpki::ALL_VERIFICATION_ALGS.to_vec();
        algorithms.extend(
            BRAINPOOL_CA
                .iter()
                .map(|alg| alg as &dyn SignatureVerificationAlgorithm),
        );
        cert.verify_for_usage(
            &algorithms,
            &trust.anchors,
            &trust.intermediates,
            UnixTime::now(),
            webpki::KeyUsage::client_auth(),
            None,
            None,
        )
        .ok()?;
        let key = cs::certificate_key(der.as_ref()).ok()?;
        cs::verify_request(
            &cs::SignedInputs {
                uri,
                payload: &[],
                creation_date_time: header("creationDateTime")?,
                transaction_id: header("transactionId")?,
                initial_transaction_id: one_header(headers, "initialTransactionId").ok()?,
            },
            header(cs::HEADER_DIGEST)?,
            header(cs::HEADER_SIGNATURE)?,
            &key,
        )
        .ok()
    };
    checked().is_some()
}

// RFC 5639 §4.1 names both CA curves; webpki checks the path and certificate constraints.
#[derive(Debug)]
struct BrainpoolCa {
    wide: bool,
    hash: AlgorithmIdentifier,
}
const BRAINPOOL_CA: [BrainpoolCa; 3] = [
    BrainpoolCa {
        wide: false,
        hash: alg_id::ECDSA_SHA256,
    },
    BrainpoolCa {
        wide: true,
        hash: alg_id::ECDSA_SHA384,
    },
    BrainpoolCa {
        wide: true,
        hash: alg_id::ECDSA_SHA512,
    },
];

impl SignatureVerificationAlgorithm for BrainpoolCa {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        // DER id-ecPublicKey followed by the named-curve OID.
        if self.wide {
            AlgorithmIdentifier::from_slice(
                b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x09\x2b\x24\x03\x03\x02\x08\x01\x01\x0b",
            )
        } else {
            AlgorithmIdentifier::from_slice(
                b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x09\x2b\x24\x03\x03\x02\x08\x01\x01\x07",
            )
        }
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        self.hash
    }
    fn verify_signature(
        &self,
        key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        if self.wide {
            let key = ecdsa::VerifyingKey::<bp384::BrainpoolP384r1>::from_sec1_bytes(key)
                .map_err(|_| InvalidSignature)?;
            let signature = ecdsa::Signature::from_der(signature).map_err(|_| InvalidSignature)?;
            if self.hash == alg_id::ECDSA_SHA384 {
                key.verify_prehash(&Sha384::digest(message), &signature)
            } else {
                key.verify_prehash(&Sha512::digest(message), &signature)
            }
            .map_err(|_| InvalidSignature)
        } else {
            let key =
                cs::ContentVerifyingKey::from_sec1_bytes(key).map_err(|_| InvalidSignature)?;
            let signature = ecdsa::Signature::from_der(signature).map_err(|_| InvalidSignature)?;
            key.verify_prehash(&Sha256::digest(message), &signature)
                .map_err(|_| InvalidSignature)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::electricity::{CommandRegular, LocationId, RequestMeta, StatePositive};
    use axum::{body::Body, http::Request};
    use bp256::pkcs8::DecodePrivateKey as _;
    use tower::ServiceExt as _;

    const ROOT: &[u8] = include_bytes!("../../../tests/fixtures/control-measures/root.der");
    const CERT: &[u8] = include_bytes!("../../../tests/fixtures/control-measures/signer.der");
    const KEY: &[u8] = include_bytes!("../../../tests/fixtures/control-measures/signer.pkcs8");
    const PATH: &str = "/[Post]/steuerbefehl/initialZustand/?locationId=E1234848431&commandRegular=%7B%22executionTimeFrom%22%3A%222026-09-01T00%3A00%3A00Z%22%7D";
    const TX: &str = "00000000-0000-4000-8000-000000000002";
    const ORIGINAL: &str = "00000000-0000-4000-8000-000000000001";
    const CREATED: &str = "2026-09-01T00:00:00Z";

    struct Receiver;
    impl ControlMeasuresHandler for Receiver {
        async fn on_initial_zustand(
            &self,
            meta: RequestMeta,
            _: LocationId,
            _: CommandRegular,
        ) -> Result<(), Error> {
            assert_eq!(meta.reference_id().to_string(), ORIGINAL);
            assert_eq!(meta.transaction_id.to_string(), TX);
            Ok(())
        }
    }

    fn request(body: Body) -> Request<Body> {
        signed_request(PATH, body)
    }

    fn signed_request(path: &str, body: Body) -> Request<Body> {
        let inputs = cs::SignedInputs {
            uri: &format!("https://msb.example{path}"),
            payload: &[],
            creation_date_time: CREATED,
            transaction_id: TX,
            initial_transaction_id: Some(ORIGINAL),
        };
        let key = cs::ContentSigningKey::from_pkcs8_der(KEY).unwrap();
        let (digest, signature) = cs::sign_request(&inputs, &key).unwrap();
        Request::post(path)
            .header(cs::HEADER_CERT, cs::cert_header_value(CERT))
            .header(cs::HEADER_SIGNATURE, signature)
            .header(cs::HEADER_DIGEST, digest)
            .header("creationDateTime", CREATED)
            .header("transactionId", TX)
            .header("initialTransactionId", ORIGINAL)
            .body(body)
            .unwrap()
    }

    #[tokio::test]
    async fn a_signed_callback_can_reach_the_handler_twice_with_the_same_identity() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Callback(AtomicUsize);
        const ORDER: &str = "00000000-0000-4000-8000-000000000003";
        impl ControlMeasuresHandler for Callback {
            async fn on_positive_antwort(
                &self,
                meta: RequestMeta,
                reference: String,
                _: LocationId,
                _: StatePositive,
            ) -> Result<(), Error> {
                assert_eq!(reference, ORDER);
                assert_eq!(meta.reference_id().to_string(), ORIGINAL);
                assert_eq!(meta.transaction_id.to_string(), TX);
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }
        let handler = Arc::new(Callback(AtomicUsize::new(0)));
        let router = verified_router(
            handler.clone(),
            Url::parse("https://msb.example").unwrap(),
            &[ROOT.to_vec()],
            &[],
        )
        .unwrap();
        let path = format!(
            "/[Post]/steuerbefehl/positiveAntwort/?referenceId={ORDER}&locationId=C1137355923&resultPositive=%7B%22statePositive%22%3A%22succeeded%22%7D"
        );
        let (mut parts, _) = signed_request(&path, Body::empty()).into_parts();
        for _ in 0..2 {
            let response = router
                .clone()
                .oneshot(Request::from_parts(parts.clone(), Body::empty()))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }
        parts
            .headers
            .insert("creationDateTime", "2026-09-01T00:01:00Z".parse().unwrap());
        let response = router
            .oneshot(Request::from_parts(parts, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(handler.0.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn signed_retry_requires_the_chain_target_headers_and_empty_body() {
        let receiver = verified_router(
            Arc::new(Receiver),
            Url::parse("https://msb.example").unwrap(),
            &[ROOT.to_vec()],
            &[],
        )
        .unwrap();
        let status = |r: Request<Body>| {
            let receiver = receiver.clone();
            async move { receiver.oneshot(r).await.unwrap().status() }
        };
        assert_eq!(status(request(Body::empty())).await, StatusCode::ACCEPTED);
        assert_eq!(
            status(request(Body::from("x"))).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let mut declared = request(Body::empty());
        declared
            .headers_mut()
            .insert("content-length", "1".parse().unwrap());
        declared.headers_mut().remove(cs::HEADER_CERT);
        assert_eq!(status(declared).await, StatusCode::PAYLOAD_TOO_LARGE);
        let mut wrong_target = request(Body::empty());
        *wrong_target.uri_mut() = format!("{PATH}&extra=1").parse().unwrap();
        assert_eq!(status(wrong_target).await, StatusCode::UNAUTHORIZED);
        let mut missing = request(Body::empty());
        missing.headers_mut().remove(cs::HEADER_SIGNATURE);
        assert_eq!(status(missing).await, StatusCode::UNAUTHORIZED);
        let mut bad = request(Body::empty());
        bad.headers_mut()
            .insert("initialTransactionId", TX.parse().unwrap());
        assert_eq!(status(bad).await, StatusCode::UNAUTHORIZED);
        let mut tls_signer = request(Body::empty());
        let tls = include_bytes!("../../../tests/fixtures/control-measures/tls.der");
        tls_signer
            .headers_mut()
            .insert(cs::HEADER_CERT, cs::cert_header_value(tls).parse().unwrap());
        assert_eq!(status(tls_signer).await, StatusCode::UNAUTHORIZED);
        use pki_types::pem::PemObject as _;
        let other_root = CertificateDer::from_pem_slice(include_bytes!(
            "../../../tests/fixtures/control-measures/transport-root.pem"
        ))
        .unwrap();
        let other_trust = verified_router(
            Arc::new(Receiver),
            Url::parse("https://msb.example").unwrap(),
            &[other_root.to_vec()],
            &[],
        )
        .unwrap();
        assert_eq!(
            other_trust
                .oneshot(request(Body::empty()))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut wrong_signer = request(Body::empty());
        wrong_signer.headers_mut().insert(
            cs::HEADER_CERT,
            cs::cert_header_value(ROOT).parse().unwrap(),
        );
        assert_eq!(status(wrong_signer).await, StatusCode::UNAUTHORIZED);
    }
}
