//! Combined-role (VIU) loopback round-trip and FV-coexistence dispatch.
//!
//! A combined-role deployment sends messages to itself: `BdewAs4Sender`
//! detects `recipient == own MP-ID`, renders the Übertragungsdatei, re-parses
//! it, and dispatches in-process — no HTTP, no self-signed-cert failure.
//! This test drives the **real** sender loopback branch end to end and
//! asserts a process exists afterwards.
//!
//! The FV-coexistence tests prove the property the annual release window
//! depends on: one running instance dispatches messages under both active
//! format versions without a restart, and an unknown format version is a
//! structured error, not a panic.

use std::sync::Arc;

use crate::support;

const OWN_NB: &str = "9900001000001";
const OWN_LF: &str = "9900001000002";

/// Build an `MpIdRegistry` where both NB and LF MP-IDs are our own.
pub(super) fn viu_registry() -> makod::party_registry::MpIdRegistry {
    hosted_registry(OWN_NB, OWN_LF)
}

pub(super) fn hosted_registry(nb: &str, lf: &str) -> makod::party_registry::MpIdRegistry {
    use makod::config::PartyConfig;
    makod::party_registry::MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: nb.to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: lf.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("valid VIU registry")
}

pub(super) fn local_sender(
    store: &mako_engine::store_slatedb::SlateDbStore,
    registry: &Arc<makod::party_registry::MpIdRegistry>,
) -> makod::as4_sender::BdewAs4Sender {
    sender_with_routes(
        store,
        registry,
        &[
            // 55001 — Anmeldung Lieferbeginn (LF → NB), spawn-capable on the NB side.
            (55001, "gpke-supplier-change"),
            (44037, mako_geli_gas::zuordnungsmeldung::WORKFLOW_NAME),
            (44038, mako_geli_gas::zuordnungsmeldung::WORKFLOW_NAME),
            (44007, mako_geli_gas::WORKFLOW_NAME),
            (55002, "gpke-lf-anmeldung"),
            (55037, "gpke-zuordnungsmeldung"),
            (55240, mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME),
        ],
    )
}

fn sender_with_routes(
    store: &mako_engine::store_slatedb::SlateDbStore,
    registry: &Arc<makod::party_registry::MpIdRegistry>,
    routes: &[(u32, &'static str)],
) -> makod::as4_sender::BdewAs4Sender {
    let tenant = mako_engine::ids::TenantId::from_tenant(registry.primary_mp_id());
    // Dispatcher + loopback state, mirroring `main.rs` wiring.
    let dispatcher = Arc::new(makod::ingest_dispatcher::EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    ));
    let mut pid_router = mako_engine::pid_router::PidRouter::new();
    for (pid, workflow) in routes {
        pid_router.register(*pid, *workflow);
    }
    let platform = Arc::new(edi_energy::Platform::with_all_profiles());
    let loopback = Arc::new(makod::edifact_api::EdifactApiState {
        platform: Arc::clone(&platform),
        pid_router,
        mp_id_registry: Arc::clone(registry),
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        max_body_bytes: 1024 * 1024,
        partner_store: None,
        tenant_id: tenant,
        dl_sink: Arc::new(store.as_dead_letter_sink(tenant)),
        dispatcher: Some(Arc::clone(&dispatcher)),
        contrl_ack: None,
    });

    // Real sender with test SM-PKI material — the loopback opens no
    // connection, but constructing the clients proves the production wiring.
    let ca = asx::testkit::pki::TestCa::sm_pki();
    let party = ca.bdew_party(OWN_LF);
    let clients = makod::as4_clients::As4Clients::build(makod::as4_clients::As4Setup {
        domain: mako_as4::MessageIdDomain::parse("as4.viu.test").unwrap(),
        trust_anchor: ca.anchor(),
        crl_signer: ca
            .crl_signer("CCRL-S(Root)", asx::testkit::pki::KeyAlg::EcBrainpoolP256r1)
            .certificate(),
        identities: vec![mako_as4::LocalIdentity {
            mp_id: OWN_LF.to_owned(),
            agency: "293".to_owned(),
            signer: party.signing.key_pair(),
            decrypter: party.encryption.key_pair(),
            retired_decrypters: Vec::new(),
            tls: party.tls.key_pair(),
        }],
        partners: mako_as4::PartnerDirectory::default(),
        unbekannte_absender: makod::config::UnbekannteAbsender::NurKonfigurierte,
        de0004_ausnahmen: std::collections::BTreeMap::new(),
    })
    .expect("clients build");
    let malo_sender = makod::malo_ident_sender::MaloIdentSender::new(
        makod::malo_cache::SlateDbMaloCache::new(store.clone(), tenant),
        reqwest::Client::new(),
        std::collections::HashMap::new(),
        None,
        store.clone(),
        // No TR-03116-3 signing key: the loopback has no counterparty to
        // present one to.
        None,
    );
    makod::as4_sender::BdewAs4Sender::new(
        clients,
        makod::as4_evidence::As4Evidence::new(store.clone(), tenant),
        malo_sender,
        Arc::clone(registry),
        Some(loopback),
        platform,
    )
}

/// A sendable 55001 from our own LF to our own NB.
fn anmeldung_55001(malo: &str) -> serde_json::Value {
    serde_json::json!({
        "pid": 55001,
        "sender": OWN_LF,
        "receiver": OWN_NB,
        "malo": malo,
        "process_date": "2026-03-01",
        // `SG8 SEQ+Z79` is Muss on 55001 (UTILMD AHB Strom 2.1 Kap. 5.3): the NB
        // cannot assign the Marktlokation without a Bilanzkreis, so a command
        // that omits it renders a message the pre-send gate dead-letters.
        "bilanzkreis": "11XBK-EEG------Q",
        // The rest of the 55001 column: the Transaktionsgrund, the
        // Marktlokation's Gruppenzuordnung, the Kunde's EnFG-Grundlage,
        // and the Kunde with a Korrespondenzanschrift.
        "transaktionsgrund": "E03",
        "kundengruppe": "Z15",
        "enfg_grundlage": "ZG0",
        "kunde_name": "Mustermann, Max",
        "kunde_anschrift": { "strasse": "Musterstr. 1", "plz": "10115", "ort": "Berlin", "land": "DE" },
    })
}

/// The full loopback round-trip: a UTILMD outbox message addressed to our own
/// NB MP-ID is rendered, re-parsed, and dispatched in-process; afterwards the
/// process registry holds the spawned process for the MaLo.
#[tokio::test]
async fn loopback_round_trip_spawns_process() {
    use mako_engine::ids::TenantId;
    use mako_engine::registry::ProcessRegistry as _;
    use mako_engine::store_slatedb::SlateDbStore;

    let _ = tracing_subscriber::fmt()
        .with_env_filter("info,makod=debug")
        .try_init();
    let registry = Arc::new(viu_registry());
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(registry.primary_mp_id());

    let sender = local_sender(&store, &registry);

    // A UTILMD 55001 addressed to OUR OWN NB MP-ID.
    let malo = "51238696781";
    let mut msg = support::outbox_message("UTILMD", OWN_NB, anmeldung_55001(malo));

    // The rendered UTILMD must pass its own AHB profile — the pre-send gate
    // dead-letters anything that does not.
    {
        let r = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry).unwrap();
        let parsed = edi_energy::Platform::with_all_profiles()
            .parse(&r.bytes)
            .unwrap();
        use edi_energy::EdiEnergyMessage as _;
        let report = parsed.validate().unwrap();
        assert!(
            report.is_sendable(),
            "rendered UTILMD 55001 violates its AHB profile: {:?}",
            report.sending_refusals().collect::<Vec<_>>()
        );
    }
    use mako_engine::builder::As4Sender as _;
    msg.tenant_id = tenant;
    sender.send(&msg).await.expect("loopback delivery succeeds");

    // The dispatch spawned a process — visible via the correlated (MaLo) index.
    let found = store
        .as_process_registry()
        .lookup_correlated(tenant, malo)
        .await
        .expect("registry lookup");
    assert!(
        found
            .iter()
            .any(|id| id.workflow_id.name.as_ref() == "gpke-supplier-change"),
        "loopback dispatch must spawn a gpke-supplier-change process for the MaLo; got: {found:?}"
    );
}

/// A self-addressed message that reaches no workflow ends as a dead letter the
/// operator can read. Acknowledged without one, a message the sender's process
/// counts as delivered would exist nowhere.
#[tokio::test]
async fn a_self_addressed_message_no_workflow_takes_is_dead_lettered() {
    use mako_engine::{builder::As4Sender as _, ids::TenantId, store_slatedb::SlateDbStore};

    let registry = Arc::new(viu_registry());
    let tenant = TenantId::from_tenant(registry.primary_mp_id());
    let cases: [(&str, &[(u32, &'static str)]); 2] = [
        ("unknown_pid", &[]),
        ("not_dispatchable", &[(55001, "no-such-workflow")]),
    ];
    for (reason, routes) in cases {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let mut msg = support::outbox_message("UTILMD", OWN_NB, anmeldung_55001("51238696781"));
        msg.tenant_id = tenant;
        sender_with_routes(&store, &registry, routes)
            .send(&msg)
            .await
            .unwrap_or_else(|e| panic!("{reason}: settled by its dead letter, got {e}"));
        let letters = store.list_dead_letters(10).await.unwrap();
        assert_eq!(letters.len(), 1, "{reason}: {letters:?}");
        assert_eq!(letters[0].reason_label, reason, "{letters:?}");
    }
}

/// One instance, both active FVs: the same UTILMD wire dispatches under
/// `FV2025-10-01` and `FV2026-10-01` through the same static registry — the
/// property the ~7-day annual transition window depends on.
#[test]
fn same_instance_dispatches_both_active_fvs() {
    use std::any::Any;

    let registry = viu_registry();
    let msg = support::outbox_message(
        "UTILMD",
        OWN_NB,
        serde_json::json!({
            "pid": 55001,
            "sender": OWN_LF,
            "receiver": OWN_NB,
            "malo": "51238696781",
            "process_date": "2026-03-01",
        }),
    );
    let rendered = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry).expect("render");
    let parsed = edi_energy::Platform::with_all_profiles()
        .parse(&rendered.bytes)
        .expect("parse");

    for fv in ["FV2025-10-01", "FV2026-10-01"] {
        let fv = mako_engine::version::FormatVersion::new(fv);
        let cmd = makod::adapters::gpke_registry().dispatch(&parsed as &dyn Any, &fv);
        assert!(
            cmd.is_ok(),
            "UTILMD 55001 must dispatch under {fv:?}: {:?}",
            cmd.err()
        );
    }
}

/// An unknown format version is a structured error, never a panic or a
/// silent fallback.
#[test]
fn unknown_fv_is_a_structured_error() {
    use std::any::Any;

    let registry = viu_registry();
    let msg = support::outbox_message(
        "UTILMD",
        OWN_NB,
        serde_json::json!({
            "pid": 55001,
            "sender": OWN_LF,
            "receiver": OWN_NB,
            "malo": "51238696781",
            "process_date": "2026-03-01",
        }),
    );
    let rendered = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry).expect("render");
    let parsed = edi_energy::Platform::with_all_profiles()
        .parse(&rendered.bytes)
        .expect("parse");

    let future_fv = mako_engine::version::FormatVersion::new("FV2031-10-01");
    let result = makod::adapters::gpke_registry().dispatch(&parsed as &dyn Any, &future_fv);
    assert!(
        result.is_err(),
        "an unregistered FV must produce a structured dispatch error"
    );
}

/// A hosted LF must accept the matching application before local delivery is evidenced.
#[tokio::test]
async fn a_local_lieferbeginn_confirmation_requires_its_matching_recipient_commit() {
    use mako_engine::{
        builder::As4Sender as _,
        ids::{ProcessIdentity, TenantId},
        registry::ProcessRegistry as _,
        store_slatedb::SlateDbStore,
        version::WorkflowId,
    };
    use makod::as4_evidence::{As4Evidence, DeliveryKind};
    let nb = "9900357000004";
    let lf = "4012345000023";
    let malo = "51238696012";
    let tenant = TenantId::from_tenant(nb);
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let registry = Arc::new(hosted_registry(nb, lf));
    let sender = local_sender(&store, &registry);
    let ledger = As4Evidence::new(store.clone(), tenant);
    let mut payload = super::e2e_gpke_antwort_conformance::antwort_payload(55_002, true);
    payload["sender"] = nb.into();
    payload["receiver"] = lf.into();
    payload["malo"] = malo.into();
    payload["referenz_vorgangsnummer"] = "SUPPLIER-TX".into();
    let mut msg = support::outbox_message("UTILMD", lf, payload);
    msg.tenant_id = tenant;
    msg.workflow_name = "gpke-supplier-change".into();
    assert!(sender.send(&msg).await.is_err());
    assert!(
        ledger
            .delivery_leg(msg.process_id, 55_002)
            .await
            .unwrap()
            .is_none()
    );
    let process =
        super::erp_response_dispatch::initiate_lf_anmeldung(&store, tenant, malo, 55_001).await;
    store
        .as_process_registry()
        .register_correlated(
            tenant,
            &mako_gpke::utilmd_transaction_key(55_001, lf, nb, "SUPPLIER-TX"),
            process,
            ProcessIdentity::new(
                process,
                tenant,
                WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01"),
            ),
        )
        .await
        .unwrap();
    sender.send(&msg).await.unwrap();
    let leg = ledger
        .delivery_leg(msg.process_id, 55_002)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(leg.kind, DeliveryKind::Local);
    assert_eq!(leg.recipient, lf);
    assert_eq!(leg.cause_event_id, msg.causation_event_id);
    assert!(leg.receipt_id.is_none());
}

/// The LF response window belongs to the first evidenced delivery of this assignment end.
#[tokio::test]
async fn a_local_assignment_end_retains_its_first_delivery() {
    use mako_engine::{builder::As4Sender as _, ids::TenantId, store_slatedb::SlateDbStore};
    use makod::as4_evidence::{As4Evidence, DeliveryKind};

    let registry = Arc::new(viu_registry());
    let tenant = TenantId::from_tenant(OWN_NB);
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let sender = local_sender(&store, &registry);
    let evidence = As4Evidence::new(store, tenant);
    let mut entry = support::outbox_message(
        "UTILMD",
        OWN_LF,
        serde_json::json!({
            "pid":55240, "sender":OWN_NB, "receiver":OWN_LF, "malo":"51238696012",
            "document_code":"E44", "document_number":"REQ-55240", "vorgangsnummer":"TX-55240",
            "transaktionsgrund":"E03", "process_date":"20270201", "dtm_qualifier":"93", "bilanzierungsende":"20270201"
        }),
    );
    entry.tenant_id = tenant;
    entry.workflow_name = mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME.into();
    sender.send(&entry).await.unwrap();
    let first = evidence
        .delivery_leg(entry.process_id, 55240)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.kind, DeliveryKind::Local);
    assert_eq!(first.recipient, OWN_LF);
    assert_eq!(first.cause_event_id, entry.causation_event_id);
    sender.send(&entry).await.unwrap();
    assert_eq!(
        evidence
            .delivery_leg(entry.process_id, 55240)
            .await
            .unwrap(),
        Some(first)
    );
}

/// A recipient commit can survive a crash before the sender records local delivery.
#[tokio::test]
async fn a_local_lieferbeginn_notice_recovers_the_original_commit_after_restart() {
    use mako_engine::{
        builder::As4Sender as _,
        ids::{ProcessId, TenantId},
        registry::ProcessRegistry as _,
        store_slatedb::{KvNamespace, SlateDbStore},
    };
    use makod::as4_evidence::{As4Evidence, DeliveryKind};

    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(viu_registry());
    let tenant = TenantId::from_tenant(OWN_NB);
    let parent = ProcessId::new();
    let mut msg = support::outbox_message(
        "UTILMD",
        OWN_LF,
        serde_json::json!({
            "pid": 55037, "document_code": "E02", "sender": OWN_NB, "receiver": OWN_LF,
            "malo": "51238696012", "lokationstyp": "Z16", "transaktionsgrund": "ZC8",
            "process_date": "20261101", "anmeldung_process_id": parent,
        }),
    );
    msg.tenant_id = tenant;
    msg.workflow_name = "gpke-beendigung-zuordnung".into();
    let store = SlateDbStore::open_local(dir.path()).await.unwrap();
    let evidence = As4Evidence::new(store.clone(), tenant);
    let wire = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry).unwrap();
    assert!(
        !String::from_utf8(wire.bytes)
            .unwrap()
            .contains(&parent.to_string())
    );
    local_sender(&store, &registry).send(&msg).await.unwrap();
    let original = evidence.delivery_leg(parent, 55037).await.unwrap().unwrap();
    assert_eq!(original.kind, DeliveryKind::Local);
    assert_eq!(original.receipt_id, None);
    assert_eq!(original.outbox_id, msg.message_id);
    assert_eq!(original.cause_event_id, msg.causation_event_id);
    assert_eq!(original.recipient, OWN_LF);
    assert!(
        evidence
            .outbound(&msg.message_id.to_string())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        As4Evidence::new(store.clone(), TenantId::new())
            .delivery_leg(parent, 55037)
            .await
            .unwrap()
            .is_none()
    );

    // Recreate the boundary just after the recipient commits its receipt key.
    store
        .kv_delete(
            KvNamespace::new("as4ev/"),
            &format!("{tenant}/delivery/{parent}/55037/local"),
        )
        .await
        .unwrap();
    drop(evidence);
    store.close().await.unwrap();
    drop(store);
    let store = SlateDbStore::open_local(dir.path()).await.unwrap();
    local_sender(&store, &registry).send(&msg).await.unwrap();
    let evidence = As4Evidence::new(store.clone(), tenant);
    assert_eq!(
        evidence.delivery_leg(parent, 55037).await.unwrap(),
        Some(original)
    );
    let recipients = store
        .as_process_registry()
        .lookup_correlated(tenant, "51238696012")
        .await
        .unwrap();
    assert_eq!(recipients.len(), 1);
    store
        .as_process_registry()
        .remove_correlated(
            tenant,
            &format!("local-delivery:{}", msg.message_id),
            recipients[0].process_id,
        )
        .await
        .unwrap();
    assert!(evidence.delivery_leg(parent, 55037).await.is_err());
    store.close().await.unwrap();
}
