//! Exercise the public Control Measures client across a mutual TLS connection.

use bp256::pkcs8::DecodePrivateKey as _;
use energy_api::{
    client::control_measures::ControlMeasuresClient,
    models::electricity::{CommandRegular, LocationId, RequestMeta},
    transport::{content_security::ContentSigningKey, http::TlsConfig},
};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        server::WebPkiClientVerifier,
    },
};

const ROOT: &str = include_str!("../fixtures/control-measures/transport-root.pem");
const PEER: &str = include_str!("../fixtures/control-measures/transport-peer.pem");
const KEY: &str = include_str!("../fixtures/control-measures/transport-peer-key.pem");

#[test]
fn signed_order_reaches_only_its_mutual_tls_peer() {
    // Proxy variables are process-wide. The child isolates them from parallel tests.
    if std::env::var_os("MAKO_TEST_CONTROL_DELIVERY").is_none() {
        let proxy = "http://127.0.0.1:1";
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "control_delivery::signed_order_reaches_only_its_mutual_tls_peer",
            ])
            .env("MAKO_TEST_CONTROL_DELIVERY", "1")
            .env("HTTPS_PROXY", proxy)
            .env("https_proxy", proxy)
            .env("ALL_PROXY", proxy)
            .env_remove("no_proxy")
            .env_remove("NO_PROXY")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(deliver());
}

async fn deliver() {
    let mut store = RootCertStore::empty();
    store
        .add(CertificateDer::from_pem_slice(ROOT.as_bytes()).unwrap())
        .unwrap();
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(store), provider.clone())
        .build()
        .unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(PEER.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
        )
        .unwrap();
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", peer.local_addr().unwrap());
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("https://{}/elsewhere", other.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (socket, _) = peer.accept().await.unwrap();
        let mut tls = TlsAcceptor::from(Arc::new(config))
            .accept(socket)
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(tls.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(bytes).unwrap();
        assert!(headers.starts_with("POST /[Post]/steuerbefehl/initialZustand/?"));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("\r\nx-bdew-signature:")
        );
        tls.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {redirect}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        tls.shutdown().await.unwrap();
    });
    let config = TlsConfig::from_pem(PEER, KEY, vec![ROOT.to_owned()]);
    let client = ControlMeasuresClient::new(
        url.parse().unwrap(),
        &config,
        ContentSigningKey::from_pkcs8_der(include_bytes!(
            "../fixtures/control-measures/signer.pkcs8"
        ))
        .unwrap(),
        include_bytes!("../fixtures/control-measures/signer.der"),
    )
    .unwrap();
    let result = client
        .initial_zustand(
            &LocationId::NetworkLocation("E1234848431".parse().unwrap()),
            &CommandRegular {
                execution_time_from: "2026-09-01T00:00:00Z".into(),
            },
            RequestMeta::new(None),
        )
        .await;
    assert!(
        matches!(result, Err(energy_api::Error::Protocol(ref message)) if message.contains("307")),
        "{result:?}"
    );
    server.await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), other.accept())
            .await
            .is_err()
    );
}
