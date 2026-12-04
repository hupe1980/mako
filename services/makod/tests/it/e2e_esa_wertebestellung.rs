//! End-to-end loopback: ESA Wertebestellung handshake (WiM Strom Teil 2 Kap. 4)
//! driven through the **real** command dispatcher, outbox, EDIFACT renderer and
//! ingest dispatcher.
//!
//! What it proves: every step after the opening REQOTE correlates by the
//! Belegnummer its own Zuordnungsschlüssel names, because a conformant ORDERS,
//! ORDCHG or ORDRSP of Kapitel 4 carries **no location at all**.
//!
//! ```text
//!   ESA (tenant A)                                   MSB (tenant B)
//!   ─────────────────────────────────────────────────────────────────
//!   esa.werteanfrage.stellen ─ REQOTE 35003 ─►   spawn (LOC+172, ZO-T17)
//!            (resume by RFF+AAV) ◄─ QUOTES 15003 ─ wim.wertebestellung.anbieten
//!   esa.bestellung.beauftragen ─ ORDERS 17007 ─► resume by RFF+AAG (ZG-T24)
//!            (resume by RFF+ON) ◄─ ORDRSP 19011 ─ …bestellung-beantworten
//!   esa.stornierung.beauftragen ─ ORDCHG 39002 ─► resume by RFF+ON (ZG-T51)
//!            (resume by RFF+ACW) ◄─ ORDRSP 19013 ─ …stornierung-beantworten
//! ```
//!
//! Both roles share one store; each role owns its own tenant, command state and
//! ingest dispatcher, exactly as two market partners would. Party identifiers
//! are `mp_id`s (BDEW/DVGW market-participant codes), never "GLN".

use std::sync::Arc;

use edi_energy::{AnyMessage, EdiEnergyMessage as _};
use mako_engine::{ids::TenantId, outbox::OutboxStore, store_slatedb::SlateDbStore};
use makod::commands_api::{CommandsApiState, DispatchError, DispatchOutcome, dispatch_command};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const ESA_MP_ID: &str = "9905550000005";
const MSB_MP_ID: &str = "9900357000004";
const MALO_ID: &str = "51238696012"; // 11-digit Marktlokations-ID

/// Build a `CommandsApiState` over the shared store for one market role.
fn command_state(
    store: &Arc<SlateDbStore>,
    tenant: TenantId,
    sender_mp_id: &str,
    marktrolle: &str,
) -> CommandsApiState {
    CommandsApiState {
        tenant_id: tenant,
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::support::single_party(sender_mp_id),
        configured_marktrollen: vec![marktrolle.to_uppercase()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
            (**store).clone(),
            tenant,
        )),
        maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((**store).clone()),
        store: Arc::clone(store),
        marktd_client: None,
    }
}

async fn consent_registry(
    active: bool,
    pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
) -> Arc<mako_markt::marktd_client::MarktdClient> {
    use axum::{Router, extract::Query, routing::get};
    use mako_markt::repository::{ConsentCode, ConsentDecision};
    use std::collections::HashMap;

    let app = Router::new().route(
        "/api/v1/esa/consent-check",
        get(move |Query(query): Query<HashMap<String, String>>| {
            let pause = pause.clone();
            async move {
                if let Some((checking, resume)) = pause {
                    checking.notify_one();
                    resume.notified().await;
                }
                let code = if query.get("esa_mp_id").map(String::as_str) != Some(ESA_MP_ID)
                    || query.get("msb_mp_id").map(String::as_str) != Some(MSB_MP_ID)
                    || query.get("location_id").map(String::as_str) != Some(MALO_ID)
                    || query.get("perspective").map(String::as_str) != Some("esa_outbound")
                {
                    ConsentCode::NoConsent
                } else if active {
                    ConsentCode::Active
                } else {
                    ConsentCode::Revoked
                };
                axum::Json(ConsentDecision::from_code(code))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Arc::new(mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        "test-key".into(),
        reqwest::Client::new(),
    ))
}

fn party_registry() -> makod::party_registry::MpIdRegistry {
    use makod::config::PartyConfig;
    makod::party_registry::MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: ESA_MP_ID.to_owned(),
            roles: vec!["ESA".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: MSB_MP_ID.to_owned(),
            roles: vec!["MSB".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("valid registry")
}

/// Drain every pending outbox entry, render it to wire, parse it, and hand it to
/// the matching role's ingest dispatcher. Returns the ingest outcomes in order.
///
/// This exercises the true relay path: workflow → outbox → renderer → parser →
/// ingest, with the `workflow_name` the runtime's `PidRouter` would assign.
async fn relay_pending(
    store: &Arc<SlateDbStore>,
    registry: &makod::party_registry::MpIdRegistry,
    dispatcher_esa: &EdifactIngestDispatcher,
    dispatcher_msb: &EdifactIngestDispatcher,
) -> Vec<IngestOutcome> {
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&**store, 100, now)
        .await
        .expect("pending outbox");
    let mut outcomes = Vec::new();
    for om in &pending {
        // ERP notices feed processd and APERAK acknowledges delivery. Neither advances the ESA handshake.
        if matches!(&*om.message_type, "ProcessInitiated" | "APERAK") {
            OutboxStore::acknowledge(&**store, om.message_id)
                .await
                .expect("acknowledge");
            continue;
        }
        let wire = makod::edifact_renderer::render_to_wire_bytes(om, registry)
            .unwrap_or_else(|e| panic!("render {} failed: {e:?}", om.message_type));
        let msg = edi_energy::parse(&wire.bytes)
            .unwrap_or_else(|e| panic!("parse {} failed: {e:?}", om.message_type));
        let pid = detect_pid(&msg);
        // Route to (workflow_name, target dispatcher) the way the PidRouter would.
        let (workflow_name, dispatcher) = match (&*om.message_type, pid) {
            // 35003 is ESA-specific and registers straight to the
            // wertebestellung workflow — it never passes through the
            // Preisanfrage stream.
            ("REQOTE", 35003) => ("wim-wertebestellung", dispatcher_msb),
            ("QUOTES", 15003) => ("esa-wertebestellung", dispatcher_esa),
            ("ORDERS", 17007 | 17008) => ("wim-wertebestellung", dispatcher_msb),
            ("ORDCHG", 39002) => ("wim-wertebestellung", dispatcher_msb),
            ("ORDRSP", 19011..=19014) => ("esa-wertebestellung", dispatcher_esa),
            other => panic!("unexpected outbox message {other:?}"),
        };
        if matches!(pid, 35003 | 15003) {
            let document = msg
                .segments()
                .iter()
                .find(|s| s.tag == "BGM")
                .and_then(|b| b.component_str(1, 0))
                .unwrap();
            assert_ne!(
                msg.message_ref(),
                document,
                "the envelope and the business document have independent identities"
            );
        }
        if pid == 15003 {
            let valid = std::str::from_utf8(&wire.bytes).unwrap();
            let raw = |tag: &str, qualifier: &str| {
                msg.segments()
                    .iter()
                    .find(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier))
                    .unwrap()
            };
            let sender = raw("NAD", "MS").component_str(1, 0).unwrap();
            let receiver = raw("NAD", "MR").component_str(1, 0).unwrap();
            let location = raw("LOC", "172").component_str(1, 0).unwrap();
            for wrong in [
                valid.replacen("RFF+AAV:", "RFF+ZZZ:", 1),
                valid.replacen("RFF+AAV:", "RFF+AAV:unrelated'RFF+AAV:", 1),
                valid.replacen("RFF+AAV:", "RFF+AAV:other-", 1),
                // Keep the interchange address consistent with NAD so this exercises process selection.
                valid.replace(sender, "9900357000028"),
                valid.replace(receiver, "9900357000028"),
                valid.replacen(&format!("LOC+172+{location}"), "LOC+172+51238696781", 1),
                valid.replacen("NAD+DP'", "NAD+ZZZ'", 1),
            ] {
                assert_ne!(wrong, valid);
                let changed = edi_energy::parse(wrong.as_bytes()).unwrap();
                let outcome = dispatcher
                    .dispatch(
                        &changed,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await
                    .unwrap();
                assert!(
                    matches!(outcome, IngestOutcome::Skipped { .. }),
                    "wrong party, location or original must not move this request: {outcome:?}"
                );
            }
        }
        let outcome = dispatcher
            .dispatch(&msg, workflow_name, pid, time::OffsetDateTime::now_utc())
            .await
            .unwrap_or_else(|e| panic!("dispatch {} failed: {e:?}", om.message_type));
        outcomes.push(outcome);
        OutboxStore::acknowledge(&**store, om.message_id)
            .await
            .expect("acknowledge");
    }
    outcomes
}

fn detect_pid(msg: &AnyMessage) -> u32 {
    use edi_energy::EdiEnergyMessage as _;
    msg.detect_pruefidentifikator()
        .expect("PID detectable")
        .as_u32()
}

#[tokio::test]
async fn esa_ordrsp_answer_correlates_by_order_reference_not_malo() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::from_tenant(ESA_MP_ID);
    let tenant_msb = TenantId::from_tenant(MSB_MP_ID);

    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, tenant_msb, MSB_MP_ID, "MSB");

    let dispatcher_esa = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_esa,
    );
    // No ESA-partner registration is needed: REQOTE 35003 is ESA-specific
    // (REQOTE AHB 1.2 Kap. 4.3, Kommunikation *ESA an MSB*), so the MSB routes it on
    // the Prüfidentifikator alone — the Preisanfrage family uses
    // 35001/35002/35004/35005 and the two never share a PID.
    let dispatcher_msb = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_msb,
    );

    let registry = party_registry();

    // 1. ESA originates the Werteanfrage (REQOTE 35003) for the Pflicht
    //    Messprodukt „ESA, Marktlokation Wirkarbeit Lastgang ¼ h".
    let request = serde_json::json!({
        "contact": "Messservice", "contact_comm": "esa@example.de",
        "msb_mp_id": MSB_MP_ID, "malo_id": MALO_ID,
        "messprodukt": "9991000003056", "wunschtermin": "2026-03-01",
    });
    let active = esa.marktd_client.take();
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.werteanfrage.stellen",
            &request
        )
        .await,
        Err(DispatchError::MarktdUnavailable(_))
    ));
    assert!(
        OutboxStore::pending(
            &*store,
            100,
            time::OffsetDateTime::now_utc() + time::Duration::days(1)
        )
        .await
        .unwrap()
        .is_empty()
    );
    esa.marktd_client = active;
    let out = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &request,
    )
    .await
    .expect("werteanfrage");
    assert!(matches!(out, DispatchOutcome::Spawned { .. }), "{out:?}");

    // REQOTE relayed to the MSB spawns its wim-wertebestellung process.
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Spawned { .. }]),
        "REQOTE must spawn the MSB process; got {outcomes:?}"
    );

    // 2. MSB answers with a QUOTES 15003 Angebot; the ESA resumes by the
    //    REQOTE Belegnummer it echoes in `RFF+AAV` (`ZG-T16`).
    // The Angebot is a **priced** offer: UC 4.1.1 has the ESA asking for „die
    // Übermittlung von Werten und die damit verbundenen Kosten", and QUOTES AHB
    // 1.1a Kap. 4.3 makes `SG4 CUX`, the `PIA+Z02` Artikel-IDs, the `SG31 PRI+CAL`
    // prices and the `PIA+5 …:SRW` OBIS-Kennzahlen all Muss. That is also what
    // tells an Angebot from an Ablehnung — `DTM+273` is Muss on both.
    dispatch_command(
        &msb,
        mako_engine::envelope::Akteur::System,
        "wim.wertebestellung.anbieten",
        &serde_json::json!({
            "contact": "Messservice", "contact_comm": "msb@example.de",
            "malo_id": MALO_ID,
            "obis": ["1-1:1.29.0"],
            "preise": [{ "artikel_id": "9990001100002", "betrag": "0.004500" }],
        }),
    )
    .await
    .expect("anbieten");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Dispatched { .. }]),
        "QUOTES must resume the ESA process by RFF+AAV; got {outcomes:?}"
    );

    let order = serde_json::json!({"malo_id": MALO_ID});
    let active = esa.marktd_client.take();
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &order
        )
        .await,
        Err(DispatchError::MarktdUnavailable(_))
    ));
    esa.marktd_client = Some(consent_registry(false, None).await);
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &order
        )
        .await,
        Err(DispatchError::EsaConsentDenied(_))
    ));
    esa.marktd_client = active;
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &serde_json::json!({"malo_id": MALO_ID, "msb_mp_id": ESA_MP_ID})
        )
        .await,
        Err(DispatchError::InvalidPayload(_))
    ));
    assert!(
        OutboxStore::pending(
            &*store,
            100,
            time::OffsetDateTime::now_utc() + time::Duration::days(1)
        )
        .await
        .unwrap()
        .iter()
        .all(|message| message.message_type.as_ref() != "ORDERS")
    );

    // 3. ESA places the Bestellung (ORDERS 17007). It references the Angebot in
    //    `RFF+AAG` — its published Zuordnungsschlüssel — and carries no LOC;
    //    the ESA process is indexed under the order Belegnummer for the answer.
    let checking = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    esa.marktd_client =
        Some(consent_registry(true, Some((checking.clone(), resume.clone()))).await);
    let place_order = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.bestellung.beauftragen",
        &order,
    );
    let concurrent_withdrawal = async {
        checking.notified().await;
        let stop = dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.abbestellung.beauftragen",
            &order,
        );
        tokio::pin!(stop);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut stop)
                .await
                .is_err(),
            "a withdrawal cannot settle during the order's active consent lookup"
        );
        resume.notify_one();
        assert!(matches!(stop.await, Err(DispatchError::EsaStopPending)));
    };
    let (placed, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(place_order, concurrent_withdrawal)
    })
    .await
    .expect("order and withdrawal complete");
    placed.expect("bestellung");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Dispatched { .. }]),
        "ORDERS must resume the MSB process; got {outcomes:?}"
    );

    // 4. MSB confirms the Bestellung with an ORDRSP 19011 — which carries NO
    //    LOC. It must still resume the ESA process, via the `RFF+ON` reference
    //    to the ORDERS (`ZG-T14`). `A11` is `E_0256`'s only Zustimmungscode,
    //    and its Cluster — not a boolean — is what selects 19011 over 19012.
    dispatch_command(
        &msb,
        mako_engine::envelope::Akteur::System,
        "wim.wertebestellung.bestellung-beantworten",
        &serde_json::json!({ "malo_id": MALO_ID, "antwort_code": "A11" }),
    )
    .await
    .expect("bestellung-beantworten");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "esa-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDRSP 19011 must resume the ESA process by RFF+ON; got {outcomes:?}"
    );

    // 5. ESA cancels the not-yet-delivered Bestellung (ORDCHG 39002). The
    //    Stornierung carries NO LOC — it references the original Bestellung in
    //    RFF+ON, and must resume the *same* MSB subscription process (39002 is
    //    consolidated onto the wertebestellung lifecycle, not a standalone flow).
    dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.stornierung.beauftragen",
        &serde_json::json!({ "malo_id": MALO_ID }),
    )
    .await
    .expect("stornierung");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "wim-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDCHG 39002 must resume the MSB process by RFF+ON; got {outcomes:?}"
    );

    // 6. MSB confirms the Stornierung (ORDRSP 19013) — again no LOC; the ESA
    //    resumes by the ORDCHG's Belegnummer echoed in RFF+ACW.
    // `A04` — „Stornierung wird bestätigt", the Zustimmungscode of `E_0257`.
    dispatch_command(
        &msb,
        mako_engine::envelope::Akteur::System,
        "wim.wertebestellung.stornierung-beantworten",
        &serde_json::json!({ "malo_id": MALO_ID, "antwort_code": "A04" }),
    )
    .await
    .expect("stornierung-beantworten");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "esa-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDRSP 19013 must resume the ESA process by RFF+ACW; got {outcomes:?}"
    );
}

/// Two different Kapitel-4.6 Messprodukte at the **same** Marktlokation are two
/// subscriptions, not a duplicate.
///
/// The catalogue offers `9991 00000 305 6` (Wirkarbeit Lastgang ¼ h) and
/// `9991 00000 314 7` (Energiemenge über ein Zeitintervall) for a Marktlokation,
/// and nothing in WiM Teil 2 limits an ESA to one at a time — so the duplicate
/// guard is keyed on the (Meldepunkt, Messprodukt) pair, not the location.
#[tokio::test]
async fn two_messprodukte_at_one_marktlokation_are_two_subscriptions() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::new();
    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);

    let order = |messprodukt: &str| {
        serde_json::json!({
            "contact": "ESA", "contact_comm": "esa@example.de",
            "msb_mp_id": MSB_MP_ID,
            "malo_id": MALO_ID,
            "messprodukt": messprodukt,
            "wunschtermin": "2026-03-01",
        })
    };

    let first = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003056"),
    )
    .await
    .expect("Lastgang order");
    assert!(
        matches!(first, DispatchOutcome::Spawned { .. }),
        "{first:?}"
    );

    // A second Werteanfrage for the *same* product is the duplicate the guard
    // exists for.
    let dup = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003056"),
    )
    .await
    .expect_err("same product must be refused as a duplicate");
    assert!(
        format!("{dup:?}").contains("DuplicateProcess"),
        "expected a duplicate, got {dup:?}"
    );

    // A different product at the same location is a separate subscription.
    let second = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003147"),
    )
    .await
    .expect("Energiemenge order must not collide with the Lastgang order");
    assert!(
        matches!(second, DispatchOutcome::Spawned { .. }),
        "{second:?}"
    );
    assert_ne!(
        format!("{first:?}"),
        format!("{second:?}"),
        "the two orders must be distinct processes"
    );
}

/// A location-wide withdrawal stops each product once, including orders awaiting confirmation.
#[tokio::test]
async fn a_widerruf_stops_every_subscription_at_the_location() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::from_tenant(ESA_MP_ID);
    let tenant_msb = TenantId::from_tenant(MSB_MP_ID);
    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, tenant_msb, MSB_MP_ID, "MSB");
    let dispatcher_esa = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_esa,
    );
    let dispatcher_msb = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_msb,
    );
    let registry = party_registry();

    // Two subscriptions at one Marktlokation, both driven to a running delivery
    // — and deliberately one of each Abo mode. A one-shot is *stornierbar,
    // nicht abbestellbar* (`E_0254` Prüfschritt 1 answers its Beendigung with
    // `A01` by construction), so a Widerruf that only knows how to send a 17008
    // would fail for it — and failing to stop is the one outcome GDPR
    // Art. 7(3) does not allow.
    let withdrawal = serde_json::json!({
        "malo_id": MALO_ID, "esa_mp_id": ESA_MP_ID, "grund": "einwilligung_widerrufen",
    });
    const PRODUKTE: [(&str, &str); 2] = [("9991000003056", "Z01"), ("9991000003147", "Z03")];
    for (messprodukt, abonnement) in PRODUKTE {
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.werteanfrage.stellen",
            &serde_json::json!({
            "contact": "Messservice", "contact_comm": "esa@example.de",
                "msb_mp_id": MSB_MP_ID,
                "malo_id": MALO_ID,
                "messprodukt": messprodukt,
                "abonnement": abonnement,
                "wunschtermin": "2026-03-01",
            }),
        )
        .await
        .expect("werteanfrage");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        dispatch_command(
            &msb,
            mako_engine::envelope::Akteur::System,
            "wim.wertebestellung.anbieten",
            &serde_json::json!({
            "contact": "Messservice", "contact_comm": "msb@example.de",
                "malo_id": MALO_ID,
                "messprodukt": messprodukt,
                "obis": ["1-1:1.29.0"],
                "preise": [{ "artikel_id": "9990001100002", "betrag": "0.004500" }],
            }),
        )
        .await
        .expect("anbieten");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &serde_json::json!({ "malo_id": MALO_ID, "messprodukt": messprodukt }),
        )
        .await
        .expect("bestellung");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        if abonnement == "Z03" {
            let refuse = |payload| {
                dispatch_command(
                    &esa,
                    mako_engine::envelope::Akteur::System,
                    "esa.abbestellung.beauftragen",
                    payload,
                )
            };
            let malformed = serde_json::json!({"malo_id": MALO_ID, "messprodukt": false});
            assert!(matches!(
                refuse(&malformed).await,
                Err(DispatchError::InvalidPayload(_))
            ));
            let invalid_end = serde_json::json!({"malo_id": MALO_ID, "beendigung_zum": false});
            assert!(matches!(
                refuse(&invalid_end).await,
                Err(DispatchError::InvalidPayload(_))
            ));
            let other_party = serde_json::json!({"malo_id": MALO_ID, "esa_mp_id": MSB_MP_ID});
            assert!(matches!(
                refuse(&other_party).await,
                Err(DispatchError::ProcessNotFound { .. })
            ));
            assert!(matches!(
                refuse(&withdrawal).await,
                Err(DispatchError::EsaStopPending)
            ));
            assert!(matches!(
                refuse(&withdrawal).await,
                Err(DispatchError::EsaStopPending)
            ));
            let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
            let pending = OutboxStore::pending(&*store, 100, now).await.unwrap();
            assert_eq!(
                pending.iter().filter(|m| m.payload["pid"] == 17008).count(),
                1
            );
        }

        dispatch_command(
            &msb,
            mako_engine::envelope::Akteur::System,
            "wim.wertebestellung.bestellung-beantworten",
            &serde_json::json!({
                "malo_id": MALO_ID,
                "messprodukt": messprodukt,
                "antwort_code": "A11",
            }),
        )
        .await
        .expect("bestellung-beantworten");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    }

    esa.marktd_client = Some(Arc::new(crate::support::unreachable_marktd()));
    for _ in 0..2 {
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.abbestellung.beauftragen",
            &withdrawal,
        )
        .await
        .expect("finish withdrawal");
    }

    // One stop message per subscription, not one for the location — and each in
    // the shape its own Abo mode admits.
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&*store, 100, now)
        .await
        .expect("pending outbox");
    let count = |mt: &str, pid: u64| {
        pending
            .iter()
            .filter(|om| &*om.message_type == mt && om.payload["pid"].as_u64() == Some(pid))
            .count()
    };
    assert_eq!(
        count("ORDERS", 17008),
        0,
        "the first stop is already on the wire"
    );
    assert_eq!(
        count("ORDCHG", 39002),
        1,
        "the one-shot subscription is stopped with an ORDCHG 39002, not a 17008 \
         E_0254 would refuse with A01"
    );
}
