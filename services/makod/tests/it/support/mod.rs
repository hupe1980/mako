//! Shared fixtures for the renderer conformance tests.

use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
use mako_engine::outbox::OutboxMessage;
use makod::config::PartyConfig;
use makod::party_registry::MpIdRegistry;

/// Latest binding wire for a PID with the supplied parties in both the envelope and NADs.
pub fn profile_wire(mt: edi_energy::MessageType, pid: u32, sender: &str, receiver: &str) -> String {
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five-digit PID");
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .unwrap_or_else(|| panic!("missing {mt} profile for {pid}"));
    let parties = edi_energy::profile::SkeletonParties {
        sender: sender.into(),
        receiver: receiver.into(),
    };
    let bytes = profile
        .skeleton_interchange(profile.anwendungsfall(pid).unwrap(), &parties)
        .unwrap();
    String::from_utf8(bytes).expect("ASCII skeleton")
}

/// Hold a rendered interchange to the pre-send gate's question in the release
/// in force today: an AHB column applied and no finding that bars sending.
#[track_caller]
pub fn assert_sendable(wire: &[u8]) {
    use edi_energy::EdiEnergyMessage as _;
    let report = edi_energy::parse(wire)
        .expect("the interchange parses back")
        .validate_on_date(mako_fristen::heute())
        .expect("a profile is registered");
    assert!(
        report.is_sendable(),
        "the gate refuses: {:#?}\n{}",
        report
            .sending_refusals()
            .map(|issue| &issue.message)
            .collect::<Vec<_>>(),
        String::from_utf8_lossy(wire).replace('\'', "'\n"),
    );
}

/// A registry with one primary party in the NB role.
pub fn registry(mp_id: &str) -> MpIdRegistry {
    let party = PartyConfig {
        mp_id: mp_id.to_owned(),
        roles: vec!["NB".to_owned()],
        primary: true,
        agency: None,
        as4: None,
    };
    MpIdRegistry::from_config(&[party]).expect("test registry")
}

/// An outbox message carrying `payload` for `recipient`.
pub fn outbox_message(
    message_type: &str,
    recipient: &str,
    payload: serde_json::Value,
) -> OutboxMessage {
    OutboxMessage::new(
        StreamId::new("process/conformance"),
        ProcessId::new(),
        TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        message_type,
        recipient,
        payload,
    )
}

/// A rejected durable append must leave both the originating inquiry and its outbox unchanged.
pub async fn assert_notice_append_rollback(
    state: &makod::commands_api::CommandsApiState,
    owner: ProcessId,
    command: &str,
    payload: &serde_json::Value,
) {
    use mako_engine::{envelope::Akteur, event_store::EventStore as _, outbox::OutboxStore as _};
    use makod::commands_api::{CommandsApiState, DispatchError, dispatch_command};

    let stream = StreamId::for_process(state.tenant_id, &owner);
    let version = state.store.load(&stream).await.unwrap().len();
    let before = state.store.pending_now(100).await.unwrap().len();
    let capped = CommandsApiState {
        store: std::sync::Arc::new(
            (*state.store)
                .clone()
                .with_max_stream_events(version as u64),
        ),
        ..state.clone()
    };
    let error = dispatch_command(&capped, Akteur::System, command, payload)
        .await
        .expect_err("store quota");
    assert!(
        matches!(
            error,
            DispatchError::Engine(mako_engine::error::EngineError::StreamQuotaExceeded { .. })
        ),
        "{error:?}"
    );
    assert_eq!(state.store.load(&stream).await.unwrap().len(), version);
    assert_eq!(state.store.pending_now(100).await.unwrap().len(), before);
}

// ── API-Webdienste content signature ─────────────────────────────────────────

/// An API-Webdienste caller's signing key, for a request every test signs the
/// way a counterparty does (Regelungen zum Übertragungsweg für API-Webdienste
/// 1.2, Kap. 3.3).
pub const WEBDIENSTE_CALLER_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGIAgEAMBQGByqGSM49AgEGCSskAwMCCAEBBwRtMGsCAQEEIIdp8Md0BP+Bvxe8
mayoxWud1h4dojF0x6vq8b6sIm5ioUQDQgAEZjxttfRXS/7q6e/L/5twKtuq8AY5
wEY/04iUgojgCGAwUkuaNezmwWsbyD2kKYS7N/eLNvNl7gKUoPpn4HbUiQ==
-----END PRIVATE KEY-----";

/// The test SM-PKI: its root, and the Sub-CA that issues the callers'
/// signature certificates.
static WEBDIENSTE_PKI: std::sync::LazyLock<(asx::testkit::pki::TestCa, asx::testkit::pki::TestCa)> =
    std::sync::LazyLock::new(|| {
        use asx::testkit::pki::{KeyAlg, TestCa};
        let root = TestCa::new("SM-Root", KeyAlg::EcBrainpoolP256r1);
        let sub = root.sub_ca("SM-Sub", KeyAlg::EcBrainpoolP256r1);
        (root, sub)
    });

/// The certificates a request's signature must be issued under.
pub fn webdienste_signers() -> makod::transport::sm_pki::SignerTrust {
    let (root, sub) = &*WEBDIENSTE_PKI;
    let pem = [root.cert_pem(), sub.cert_pem()].concat();
    makod::transport::sm_pki::SignerTrust::from_pem(&String::from_utf8(pem).expect("PEM"))
        .expect("the Sub-CA is issued by the root")
}

/// The certificate over [`WEBDIENSTE_CALLER_KEY`] naming `mp_id`, as DER.
pub fn webdienste_caller_cert(mp_id: &str) -> Vec<u8> {
    use asx::testkit::pki::{IssueOptions, KeyAlg, Nid};
    let leaf = WEBDIENSTE_PKI.1.issue_with_options(
        mp_id,
        KeyAlg::EcBrainpoolP256r1,
        IssueOptions {
            subject: vec![(Nid::ORGANIZATIONALUNITNAME, mp_id.to_owned())],
            key_pem: Some(WEBDIENSTE_CALLER_KEY.as_bytes().to_vec()),
            ..IssueOptions::default()
        },
    );
    let pem = String::from_utf8(leaf.cert_pem.clone()).expect("PEM");
    makod::transport::sm_pki::pem_certificates(&pem)
        .expect("one certificate")
        .remove(0)
}

/// `req` signed with [`WEBDIENSTE_CALLER_KEY`] as an API-Webdienste
/// counterparty signs it: over `https://{Host}{path?query}`, the RFC 8785
/// payload and the `creationDateTime` / `transactionId` headers, which are
/// added when the request does not carry them.
pub async fn webdienste_signed(
    req: axum::http::Request<axum::body::Body>,
) -> axum::http::Request<axum::body::Body> {
    use energy_api::transport::content_security::{self, SignedInputs};
    let (mut parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.expect("body");
    let headers = &mut parts.headers;
    for (name, default) in [
        ("host", "msb.example.de"),
        ("creationDateTime", "2026-09-01T10:00:00.000Z"),
        ("transactionId", "f81d4fae-7dec-11d0-a765-00a0c91e6bf6"),
    ] {
        if !headers.contains_key(name) {
            headers.insert(name, default.parse().expect("header"));
        }
    }
    let text = |name: &str| headers[name].to_str().expect("ascii header").to_owned();
    let (host, created, tx) = (
        text("host"),
        text("creationDateTime"),
        text("transactionId"),
    );
    let payload = if bytes.is_empty() {
        Vec::new()
    } else {
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("a JSON body");
        content_security::canonical_json(&json).expect("canonical")
    };
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let key = content_security::signing_key_from_pem(WEBDIENSTE_CALLER_KEY).expect("test key");
    let (digest, signature) = content_security::sign_request(
        &SignedInputs {
            uri: &format!("https://{host}{path}"),
            payload: &payload,
            creation_date_time: &created,
            transaction_id: &tx,
            initial_transaction_id: headers
                .get("initialTransactionId")
                .map(|v| v.to_str().expect("UUID")),
        },
        &key,
    )
    .expect("sign");
    let headers = &mut parts.headers;
    let der = webdienste_caller_cert(
        headers
            .get(makod::webdienste::CLIENT_MP_ID_HEADER)
            .map_or("9900001000002", |v| v.to_str().expect("ascii header")),
    );
    headers.insert(
        content_security::HEADER_DIGEST,
        digest.parse().expect("header"),
    );
    headers.insert(
        content_security::HEADER_SIGNATURE,
        signature.parse().expect("header"),
    );
    headers.insert(
        content_security::HEADER_CERT,
        content_security::cert_header_value(&der)
            .parse()
            .expect("header"),
    );
    axum::http::Request::from_parts(parts, axum::body::Body::from(bytes))
}

/// A Messlokation of the Gas fixtures' Marktlokation — a Zählpunktbezeichnung, `LOC+172` DE 3225
/// Bedingung `[951]`.
pub const GAS_MELO: &str = "DE0000000000000000000000000000042";

/// A Messlokation of the Strom fixtures' Marktlokation.
pub const STROM_MELO: &str = "DE0000000000000000000000000000043";

/// The Marktgebiet the Gas fixtures' Marktlokation lies in (an Area EIC).
pub const MARKTGEBIET: &str = "37Y005053MH0000R";

fn adresse(strasse: &str, hausnummer: &str) -> mako_markt::utilmd_stammdaten::Anschrift {
    mako_markt::utilmd_stammdaten::Anschrift {
        strasse: Some(strasse.to_owned()),
        hausnummer: Some(hausnummer.to_owned()),
        postleitzahl: Some("10115".to_owned()),
        ort: Some("Berlin".to_owned()),
        ortsteil: None,
        landescode: Some("DE".to_owned()),
    }
}

fn kunde() -> mako_markt::utilmd_stammdaten::Kunde {
    mako_markt::utilmd_stammdaten::Kunde {
        nachname: Some("Muster".to_owned()),
        vorname: Some("Erika".to_owned()),
        organisationsname: None,
        anschrift: Some(adresse("Postweg", "7")),
    }
}

fn netznutzung() -> mako_markt::utilmd_stammdaten::Netznutzungsdaten {
    use mako_markt::utilmd_stammdaten::{
        Abrechnungsvariante, Betriebszustand, NetznutzungZahler, Netznutzungsvertrag,
    };
    mako_markt::utilmd_stammdaten::Netznutzungsdaten {
        valid_from: time::macros::date!(2026 - 01 - 01),
        valid_to: None,
        haushaltskunde: Some(false),
        betriebszustand: Some(Betriebszustand::Regelbetrieb),
        abrechnungstermin: Some("1001".to_owned()),
        abrechnungsjahresbeginn: Some(time::macros::date!(2026 - 01 - 01)),
        naechste_abrechnung_jahr: Some(2027),
        abrechnungsintervall_monate: Some(12),
        abrechnungsvariante: Some(Abrechnungsvariante::ArbeitspreisLeistungspreis),
        gemeinderabatt_prozent: Some(rust_decimal::Decimal::ZERO),
        turnusablesung: Some("05040504".to_owned()),
        netznutzungsvertrag: Some(Netznutzungsvertrag::KundeNb),
        netznutzung_zahler: Some(NetznutzungZahler::Kunde),
    }
}

fn messlokation(
    melo: &str,
    msb: &str,
    zaehler: mako_markt::utilmd_stammdaten::ZaehlerStammdaten,
) -> mako_markt::utilmd_stammdaten::MesslokationStammdaten {
    use mako_markt::utilmd_stammdaten::{Messstellenbetrieb, MsbGrundlage, MsbRolle};
    mako_markt::utilmd_stammdaten::MesslokationStammdaten {
        melo_id: melo.to_owned(),
        messstellenbetrieb: Some(Messstellenbetrieb {
            msb_mp_id: msb.to_owned(),
            rolle: Some(MsbRolle::Grundzustaendig),
            grundlage: Some(MsbGrundlage::Vertrag),
            gmsb_mp_id: Some(msb.to_owned()),
        }),
        zaehler: vec![zaehler],
    }
}

/// `malo`'s UTILMD Stammdaten as marktd serves them for a Gas Marktlokation
/// on 2026-12-01: an RLM Marktlokation in the Niederdruck with one
/// Messlokation, its MSB `msb` and one Balgengaszähler.
pub fn gas_stammdaten(
    malo: &str,
    msb: &str,
) -> mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten {
    use mako_markt::utilmd_stammdaten::{BilanzierungStammdaten, MaloZaehlwerk, ZaehlerStammdaten};
    use rubo4e::current::{
        AbgabeArt, Fallgruppenzuordnung, Gasqualitaet, Netzebene, Prognosegrundlage,
        Zaehlergroesse, Zaehlertyp,
    };
    mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten {
        malo_id: malo.to_owned(),
        sparte: mako_markt::domain::Sparte::Gas,
        stichtag: time::macros::date!(2026 - 12 - 01),
        netzebene: Some(Netzebene::Nd),
        gasqualitaet: Some(Gasqualitaet::HGas),
        marktgebiet: Some(MARKTGEBIET.to_owned()),
        anschrift: Some(adresse("Musterstr.", "1")),
        kunde: Some(kunde()),
        zaehlwerke: vec![MaloZaehlwerk {
            obis_kennzahl: "7-20:99.33.17".to_owned(),
            konzessionsabgabe_satz: Some(AbgabeArt::Sa),
            konzessionsabgabe_eur_kwh: None,
        }],
        bilanzierung: Some(BilanzierungStammdaten {
            prognosegrundlage: Some(Prognosegrundlage::Werte),
            profiltypen: vec![],
            jahresverbrauchsprognose_kwh: None,
            fallgruppe: Some(Fallgruppenzuordnung::GabiRlmMitTagesband),
        }),
        netznutzung: Some(netznutzung()),
        messlokationen: vec![messlokation(
            GAS_MELO,
            msb,
            ZaehlerStammdaten {
                zaehler_id: "Z-GAS-1".to_owned(),
                zaehlernummer: Some("1ABC0012345678".to_owned()),
                zaehlertyp: Some(Zaehlertyp::Balgengaszaehler),
                zaehlergroesse: Some(Zaehlergroesse::G4),
                fernauslesbar: Some(false),
                obis_kennzahlen: vec!["7-20:99.33.17".to_owned()],
            },
        )],
    }
}

/// `malo`'s UTILMD Stammdaten as marktd serves them for a Strom Marktlokation
/// on 2026-12-01: an SLP Marktlokation in the Niederspannung with one
/// Messlokation, its MSB `msb` and one moderne Messeinrichtung.
pub fn strom_stammdaten(
    malo: &str,
    msb: &str,
) -> mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten {
    use mako_markt::utilmd_stammdaten::{BilanzierungStammdaten, ZaehlerStammdaten};
    use rubo4e::current::{Netzebene, Profiltyp, Prognosegrundlage, Zaehlertyp};
    mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten {
        malo_id: malo.to_owned(),
        sparte: mako_markt::domain::Sparte::Strom,
        stichtag: time::macros::date!(2026 - 12 - 01),
        netzebene: Some(Netzebene::Nsp),
        gasqualitaet: None,
        marktgebiet: None,
        anschrift: Some(adresse("Musterstr.", "1")),
        kunde: Some(kunde()),
        zaehlwerke: vec![],
        bilanzierung: Some(BilanzierungStammdaten {
            prognosegrundlage: Some(Prognosegrundlage::Profile),
            profiltypen: vec![Profiltyp::SlpSep],
            jahresverbrauchsprognose_kwh: Some(rust_decimal::Decimal::from(3500)),
            fallgruppe: None,
        }),
        netznutzung: Some(netznutzung()),
        messlokationen: vec![messlokation(
            STROM_MELO,
            msb,
            ZaehlerStammdaten {
                zaehler_id: "Z-STROM-1".to_owned(),
                zaehlernummer: Some("1EMH0012345678".to_owned()),
                zaehlertyp: Some(Zaehlertyp::ModerneMesseinrichtung),
                zaehlergroesse: None,
                fernauslesbar: Some(false),
                obis_kennzahlen: vec!["1-1:1.8.0".to_owned()],
            },
        )],
    }
}

/// A stand-in marktd serving `record` as the UTILMD Stammdaten of whichever
/// Marktlokation is asked for — `None` answers 404, as marktd does for a
/// Marktlokation it does not hold.
pub async fn stub_marktd(
    record: Option<mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten>,
) -> mako_markt::marktd_client::MarktdClient {
    let nb = if record
        .as_ref()
        .is_some_and(|r| r.sparte == mako_markt::domain::Sparte::Gas)
    {
        "9807317000007"
    } else {
        "9900357000004"
    };
    stub_marktd_with_supply(record, nb, Vec::new()).await
}

/// The Test-NB's dated supply history beside its UTILMD master data.
pub async fn stub_marktd_with_supply(
    record: Option<mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten>,
    nb: &'static str,
    assignments: Vec<serde_json::Value>,
) -> mako_markt::marktd_client::MarktdClient {
    use axum::{extract::Path, response::IntoResponse, routing::get};
    let record = std::sync::Arc::new(record);
    let lokationen = std::sync::Arc::clone(&record);
    let app = axum::Router::new()
        .route("/api/v1/versorgung/{malo_id}", get(move |Path(id): Path<String>| {
            let assignments = assignments.clone();
            async move { axum::Json(serde_json::json!({"malo_id":id,"lieferstatus":"Unbeliefert", "zuordnungen":assignments, "lieferende":null,"msb_mp_id":null,"nb_mp_id":nb, "last_process_id":null,"updated_at":"2026-01-01T00:00:00Z","version":1})) }
        }))
        .route(
            "/api/v1/malos/{id}/utilmd-stammdaten",
            get(move |Path(id): Path<String>, axum::extract::Query(query): axum::extract::Query<std::collections::BTreeMap<String, String>>| {
                let record = std::sync::Arc::clone(&record);
                async move {
                    match record.as_ref() {
                        // A Zählpunktbezeichnung names no Marktlokation.
                        Some(_) if id.starts_with("DE") => {
                            axum::http::StatusCode::NOT_FOUND.into_response()
                        }
                        Some(r) => {
                            let mut r = r.clone();
                            r.malo_id = id;
                            r.stichtag = time::Date::parse(&query["stichtag"], time::macros::format_description!("[year]-[month]-[day]")).expect("requested date");
                            axum::Json(r).into_response()
                        }
                        None => axum::http::StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        // Every Messlokation is assigned to the record's Marktlokation.
        .route(
            "/api/v1/melos/{id}/lokationen",
            get(move |Path(id): Path<String>| {
                let record = std::sync::Arc::clone(&lokationen);
                async move {
                    let edges: Vec<serde_json::Value> = record
                        .as_ref()
                        .iter()
                        .map(|r| {
                            serde_json::json!({
                                "id": "00000000-0000-4000-8000-000000000001",
                                "tenant": "t",
                                "von_id": r.malo_id,
                                "von_typ": "MALO",
                                "nach_id": id,
                                "nach_typ": "MELO",
                                "valid_from": null,
                                "valid_to": null,
                                "data": {},
                            })
                        })
                        .collect();
                    axum::Json(edges).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stand-in marktd");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        secrecy::SecretString::from("test-key"),
        reqwest::Client::new(),
    )
}

/// A marktd client pointed at a port nothing listens on.
pub fn unreachable_marktd() -> mako_markt::marktd_client::MarktdClient {
    mako_markt::marktd_client::MarktdClient::new(
        "http://127.0.0.1:9",
        secrecy::SecretString::from("test-key"),
        reqwest::Client::new(),
    )
}

/// The `geli.eog.anmelden` body for `malo` to the E/G `gv_mp_id` — the
/// command's facts only; makod reads the Marktlokation's Stammdaten from
/// marktd.
pub fn geli_eog_anmeldung(malo: &str, gv_mp_id: &str) -> serde_json::Value {
    serde_json::json!({
        "malo_id": malo,
        "gv_mp_id": gv_mp_id,
        "process_date": "2026-12-01",
        "bilanzierungsbeginn": "2026-12-01",
        "transaktionsgrund": "Z36",
    })
}

/// [`registry`] as the commands API holds it.
pub fn single_party(mp_id: &str) -> std::sync::Arc<MpIdRegistry> {
    std::sync::Arc::new(registry(mp_id))
}

/// A one-party registry whose party sends as `role`: the renderer refuses a
/// PID that role may not send.
pub fn single_party_as(mp_id: &str, role: &str) -> std::sync::Arc<MpIdRegistry> {
    std::sync::Arc::new(
        MpIdRegistry::from_config(&[PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: vec![role.to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("test registry"),
    )
}
