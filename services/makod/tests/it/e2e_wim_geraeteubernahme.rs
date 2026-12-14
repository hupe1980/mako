//! End-to-end test: MSBN → MSBA WiM Geräteübernahme Bestellung (ORDERS 17001).
//!
//! The abgebender Messstellenbetreiber (MSBA) receives the Bestellung against a
//! standing QUOTES 15001 Angebot and answers with ORDRSP 19001 or 19002 — the
//! **cluster of the Antwortcode** picking which.
//!
//! ```text
//!   MSBN ERP (wire fixture)                    MSBA ERP (MockMsba)
//!   ─────────────────────────────────────────────────────────────────
//!                        ──── ORDERS 17001 ───►
//!                                               receive_bestellung(wire)
//!                                                 → adapter: ReceiveOrders
//!                                                 → state: ValidationPassed
//!                                               antworten("Z13")
//!                                                 → ORDRSP 19001, AJT Z13:S_0067
//!                                                 → state: Beantwortet
//!   ─────────────────────────────────────────────────────────────────
//! ```
//!
//! # Regulatory context
//!
//! - **ORDERS 17001** Bestellung Geräteübernahme (MSBN → MSBA). The
//!   *Anforderung* that precedes it is REQOTE 35001 and belongs to
//!   `wim-preisanfrage` — 17001 is not both.
//! - **Antwortfrist 2 Werktage** nach dem ÜT der Bestellung (WiM Strom Teil 1
//!   Kap. 3.2.2 Nr. 4 / AWH WiM Gas 2.0 Kap. 4.2.2 Nr. 4). Not five: no WiM
//!   chapter states five for this step.
//! - **`SG2 AJT`** carries DE 4465 (the Prüfschritt code) and DE 1082 (the
//!   **Codeliste**, `S_0067`/`S_0068` in Strom, `G_0061`/`G_0074` in Gas) —
//!   ORDRSP AHB 1.1b Kap. 4. Not the EBD number.
//! - Saturdays, Sundays and public holidays are not Werktage.

use mako_engine::process::RunOptions;
use std::any::Any;

use super::{ScenarioStore, replay::Process};
use edi_energy::{EdiEnergyMessage, Platform};
use mako_engine::{
    ids::TenantId,
    types::Sparte,
    version::{FormatVersion, WorkflowId},
};
use mako_wim::geraeteubernahme::{Ansprechpartner, AntwortAngaben, Kommunikationsweg};
use mako_wim::{
    GERAETEUBERNAHME_ORDRSP_DEADLINE_LABEL, GeraeteubernahmeCommand, GeraeteubernahmeState,
    WimGeraeteubernahmeWorkflow,
};
use makod::adapters::wim_geraeteubernahme_registry;

// ── Constants ─────────────────────────────────────────────────────────────────

const MSBN_ID: &str = "9900357000004"; // incoming MSB (sender of ORDERS)
const MSBA_ID: &str = "4012345000023"; // outgoing MSB (receiver, this party)
const FV: &str = "FV2025-10-01";

// ── ORDERS 17001 wire fixture ─────────────────────────────────────────────────
//
// Minimal EDIFACT ORDERS — Bestellung Geräteübernahme (PID 17001).
// Direction: MSBN (NAD+MS) → MSBA (NAD+MR).
// `DTM+203` carries the Übernahmezeitpunkt — `[UB3]` in ORDERS AHB 1.1b
// Kap. 4.9.2, a day boundary: 01.03.2025 00:00 MEZ is `202502282300` UTC;
// `DTM+137` is the document date.
const ORDERS_17001_BYTES: &[u8] = b"\
UNB+UNOC:3+9900357000004:500+4012345000023:14+250115:0800+WIM-GT-001'\
UNH+MSG-001+ORDERS:D:09B:UN:1.4b'\
BGM+Z10+00017001'\
DTM+137:202501150800?+00:303'\
DTM+203:202502282300?+00:303'\
RFF+AAG:AN-001'\
RFF+Z13:17001'\
NAD+MS+9900357000004::293'\
NAD+MR+4012345000023::293'\
LIN+1'\
RFF+Z03:8'\
UNS+S'\
UNT+12+MSG-001'\
UNZ+1+WIM-GT-001'";

// ── Mock MSBA ERP backend ─────────────────────────────────────────────────────

/// Simulates the **MSBA ERP** receiving a WiM Geräteübernahme Bestellung.
struct MockMsba<S: ScenarioStore> {
    process: Process<WimGeraeteubernahmeWorkflow, S>,
    platform: Platform,
    fv: FormatVersion,
    sparte: Sparte,
}

impl<S: ScenarioStore> MockMsba<S> {
    async fn new(sparte: Sparte) -> Self {
        Self {
            process: Process::new(
                S::fresh().await,
                TenantId::from_tenant(MSBA_ID),
                WorkflowId::new("wim-geraeteubernahme", FV),
            ),
            platform: Platform::with_all_profiles(),
            fv: FormatVersion::new(FV),
            sparte,
        }
    }

    /// Adapt the wire bytes, forcing the AHB verdict.
    ///
    /// The minimal fixture does not satisfy every profile rule; AHB conformance
    /// is tested separately in the `edi-energy` suite.
    fn adapt(&self, wire: &[u8], validation_passed: bool) -> GeraeteubernahmeCommand {
        let raw = self.platform.parse(wire).expect("parse ORDERS wire bytes");
        let unh_ref = raw.message_ref().to_owned();
        assert!(!unh_ref.is_empty(), "UNH message_ref must be non-empty");

        let cmd = wim_geraeteubernahme_registry(super::replay::RECEIVED_AT, self.sparte)
            .dispatch(&raw as &dyn Any, &self.fv)
            .expect("adapt ORDERS 17001 to GeraeteubernahmeCommand");

        match cmd {
            GeraeteubernahmeCommand::ReceiveOrders {
                pid,
                sender,
                receiver,
                bezug,
                document_date,
                termin,
                message_ref,
                orders_nummer,
                content_digest,
                sparte,
                received_at,
                ..
            } => {
                assert_eq!(pid.as_u32(), 17001, "adapter must extract PID 17001");
                assert_eq!(sender.as_str(), MSBN_ID, "sender must be the MSBN");
                assert_eq!(receiver.as_str(), MSBA_ID, "receiver must be the MSBA");
                assert_eq!(
                    bezug,
                    mako_wim::geraeteubernahme::Bestellbezug::Angebot {
                        angebotsnummer: Some("AN-001".into()),
                        positionen: vec!["8".into()],
                    }
                );
                assert_eq!(
                    message_ref.as_str(),
                    unh_ref.as_str(),
                    "adapter must preserve the UNH message_ref",
                );
                // `BGM` DE 1004 — what the ORDRSP's `SG1 RFF+ON` names.
                assert_eq!(orders_nummer, "00017001", "BGM DE 1004 of the ORDERS");
                GeraeteubernahmeCommand::ReceiveOrders {
                    pid,
                    sender,
                    receiver,
                    bezug,
                    document_date,
                    termin,
                    message_ref,
                    orders_nummer,
                    content_digest,
                    validation_passed,
                    validation_errors: if validation_passed {
                        vec![]
                    } else {
                        vec!["missing required offer reference".to_owned()]
                    },
                    sparte,
                    received_at,
                }
            }
            _ => panic!("expected GeraeteubernahmeCommand::ReceiveOrders"),
        }
    }

    async fn receive_bestellung(&self, wire: &[u8]) {
        self.process
            .run(self.adapt(wire, true), RunOptions::system())
            .await
            .expect("execute ReceiveOrders 17001");
    }

    /// Answer with an Antwortcode; the cluster picks 19001 or 19002.
    async fn antworten(&self, code: &str) {
        self.process
            .run(
                GeraeteubernahmeCommand::DispatchAntwort {
                    antwort_code: code.to_owned(),
                    bemerkung: None,
                    // `SG6 CTA`/`COM` is Muss on 19001 and 19002 (ORDRSP AHB
                    // 1.1b Kap. 4.9.2, Hinweis `[500]`).
                    angaben: AntwortAngaben {
                        ansprechpartner: Some(Ansprechpartner {
                            name: "Technik MSBA".to_owned(),
                            kommunikation: vec![Kommunikationsweg::Email(
                                "technik@msba.example".to_owned(),
                            )],
                        }),
                        ..AntwortAngaben::default()
                    },
                },
                RunOptions::system(),
            )
            .await
            .unwrap_or_else(|e| panic!("execute DispatchAntwort {code}: {e}"));
    }

    async fn state(&self) -> GeraeteubernahmeState {
        self.process.state().await.expect("must load state")
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

store_scenario!(wim_geraeteubernahme_bestellung_is_confirmed);
/// The happy path: a Bestellung is confirmed with `Z13` on ORDRSP 19001.
async fn wim_geraeteubernahme_bestellung_is_confirmed<S: ScenarioStore>() {
    let msba = MockMsba::<S>::new(Sparte::Strom).await;

    msba.receive_bestellung(ORDERS_17001_BYTES).await;
    let state = msba.state().await;
    assert!(
        matches!(state, GeraeteubernahmeState::ValidationPassed(_)),
        "after ReceiveOrders the MSBA owes an answer; got: {state:?}",
    );

    msba.antworten("Z13").await;
    let state = msba.state().await;
    assert!(
        matches!(state, GeraeteubernahmeState::Beantwortet(_)),
        "a Zustimmung leaves the process awaiting the physical transfer; got: {state:?}",
    );
}

store_scenario!(wim_geraeteubernahme_bestellung_is_refused);
/// `Z32` „Bestellumfang übersteigt Angebotsumfang" is an Ablehnung, so it rides
/// 19002 and closes the process — the cluster decides, not the caller.
async fn wim_geraeteubernahme_bestellung_is_refused<S: ScenarioStore>() {
    let msba = MockMsba::<S>::new(Sparte::Strom).await;

    msba.receive_bestellung(ORDERS_17001_BYTES).await;
    msba.antworten("Z32").await;

    let state = msba.state().await;
    assert!(
        matches!(state, GeraeteubernahmeState::Abgelehnt { .. }),
        "an Ablehnungscode closes the process; got: {state:?}",
    );
}

store_scenario!(wim_geraeteubernahme_gas_uses_its_own_tree);
/// The same ORDERS answered in Gas resolves against `E_2011`, and `S_0067` is
/// not a code list the Gas market publishes.
async fn wim_geraeteubernahme_gas_uses_its_own_tree<S: ScenarioStore>() {
    let msba = MockMsba::<S>::new(Sparte::Gas).await;

    msba.receive_bestellung(&orders_17001("202503010500")).await;
    msba.antworten("Z13").await;

    let state = msba.state().await;
    assert!(
        matches!(state, GeraeteubernahmeState::Beantwortet(_)),
        "Gas publishes Z13 in E_2011 through G_0061; got: {state:?}",
    );
}

store_scenario!(wim_geraeteubernahme_refuses_a_foreign_code);
/// A code from another tree never reaches the wire: `ZB4` belongs to the
/// Gerätewechselabsicht (`E_0204`), not to the Bestellung.
async fn wim_geraeteubernahme_refuses_a_foreign_code<S: ScenarioStore>() {
    let msba = MockMsba::<S>::new(Sparte::Strom).await;

    msba.receive_bestellung(ORDERS_17001_BYTES).await;
    let err = msba
        .process
        .run(
            GeraeteubernahmeCommand::DispatchAntwort {
                antwort_code: "ZB4".to_owned(),
                bemerkung: None,
                angaben: AntwortAngaben::default(),
            },
            RunOptions::system(),
        )
        .await
        .expect_err("ZB4 is not published in E_0247");
    assert!(err.to_string().contains("E_0247"), "{err}");
}

store_scenario!(wim_geraeteubernahme_validation_failure_rejects);
async fn wim_geraeteubernahme_validation_failure_rejects<S: ScenarioStore>() {
    let msba = MockMsba::<S>::new(Sparte::Strom).await;

    msba.process
        .run(msba.adapt(ORDERS_17001_BYTES, false), RunOptions::system())
        .await
        .expect("execute");

    let state = msba.state().await;
    assert!(
        matches!(state, GeraeteubernahmeState::Abgelehnt { .. }),
        "validation failure must reject; got: {state:?}",
    );
}

#[test]
fn a_17009_keeps_each_device_reference_and_the_meldepunkt() {
    let wire = String::from_utf8(ORDERS_17001_BYTES.to_vec()).unwrap()
        .replace("BGM+Z10", "BGM+Z13")
        .replace("RFF+AAG:AN-001'", "")
        .replace("RFF+Z13:17001", "RFF+Z13:17009")
        .replace("LIN+1'RFF+Z03:8'", "LOC+172+DE0001000001234567890000000000001'LIN+1'CCI+++Z25'RFF+Z09:GER-A'LIN+2'CCI+++Z25'RFF+Z09:GER-B'")
        .replace("UNT+12+", "UNT+16+");
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let cmd = wim_geraeteubernahme_registry(time::OffsetDateTime::now_utc(), Sparte::Strom)
        .dispatch(&msg, &FormatVersion::new(FV))
        .unwrap();
    let GeraeteubernahmeCommand::ReceiveOrders { bezug, .. } = cmd else {
        panic!("expected ORDERS")
    };
    let mako_wim::geraeteubernahme::Bestellbezug::Wechsel {
        melo_id,
        geraetenummern,
    } = bezug
    else {
        panic!("expected Gerätewechsel")
    };
    assert_eq!(
        melo_id.unwrap().as_str(),
        "DE0001000001234567890000000000001"
    );
    assert_eq!(
        geraetenummern
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["GER-A", "GER-B"]
    );
}

/// An ORDERS 17001 with `DTM+203` set to `stamp` (`CCYYMMDDHHMM`, UTC).
fn orders_17001(stamp: &str) -> Vec<u8> {
    String::from_utf8(ORDERS_17001_BYTES.to_vec())
        .expect("fixture is ASCII")
        .replace("DTM+203:202502282300", &format!("DTM+203:{stamp}"))
        .into_bytes()
}

/// The adapter's `termin` for an ORDERS 17001 read in `sparte`.
fn termin_of(wire: &[u8], sparte: Sparte) -> Result<Option<String>, String> {
    let raw = Platform::with_all_profiles()
        .parse(wire)
        .expect("parse ORDERS wire bytes");
    match wim_geraeteubernahme_registry(time::OffsetDateTime::now_utc(), sparte)
        .dispatch(&raw as &dyn Any, &FormatVersion::new(FV))
    {
        Ok(GeraeteubernahmeCommand::ReceiveOrders { termin, .. }) => Ok(termin),
        Ok(_) => panic!("expected ReceiveOrders"),
        Err(e) => Err(e.to_string()),
    }
}

/// The Übernahmezeitpunkt is a `303` day boundary (`[UB3]`): the UTC instant
/// the German day begins — 00:00 Europe/Berlin in Strom, the Gastag's 06:00 in
/// Gas (Allgemeine Festlegungen V6.1d Kap. 3.1). It reads back as the German
/// date, never as its first eight digits, which in Strom are the day before.
#[test]
fn a_17001_on_the_first_of_january_reads_as_that_date() {
    assert_eq!(
        termin_of(&orders_17001("202612312300"), Sparte::Strom),
        Ok(Some("20270101".to_owned())),
    );
    assert_eq!(
        termin_of(&orders_17001("202701010500"), Sparte::Gas),
        Ok(Some("20270101".to_owned())),
    );
    // Summer time: 01.07.2027 00:00 MESZ.
    assert_eq!(
        termin_of(&orders_17001("202706302200"), Sparte::Strom),
        Ok(Some("20270701".to_owned())),
    );
}

/// An instant that begins no German day in the Sparte is refused, never
/// rounded to one: UTC midnight is 01:00 Berlin.
#[test]
fn a_17001_termin_that_begins_no_day_is_refused() {
    let err = termin_of(&orders_17001("202701010000"), Sparte::Strom)
        .expect_err("UTC midnight begins no Strom day");
    assert!(err.contains("DTM+203"), "{err}");
    // A Strom day boundary is not a Gastag's.
    assert!(termin_of(&orders_17001("202612312300"), Sparte::Gas).is_err());
}

#[test]
fn wim_geraeteubernahme_deadline_label_is_canonical() {
    assert_eq!(
        GERAETEUBERNAHME_ORDRSP_DEADLINE_LABEL, "wim-geraeteubernahme-ordrsp-deadline",
        "deadline label must match the canonical form expected by deadline_dispatch.rs",
    );
}

#[tokio::test]
async fn the_msba_distinguishes_order_documents_and_request_pids() {
    use mako_engine::store_slatedb::SlateDbStore;
    use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use std::sync::Arc;

    let store = SlateDbStore::open_in_memory().await.unwrap();
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(MSBA_ID),
    );
    let profile = edi_energy::ReleaseRegistry::global()
        .profile(
            edi_energy::MessageType::Orders,
            &edi_energy::Release::new("1.4c"),
        )
        .unwrap();
    let mut ids = std::collections::HashSet::new();
    for (pid, document) in [(17001, "ORDER-A"), (17001, "ORDER-B"), (17009, "ORDER-A")] {
        let bytes = profile
            .skeleton_interchange(
                profile.anwendungsfall(pid).unwrap(),
                &edi_energy::SkeletonParties {
                    sender: MSBN_ID.into(),
                    receiver: MSBA_ID.into(),
                },
            )
            .unwrap();
        let original = String::from_utf8(bytes).unwrap();
        let bgm = original
            .split('\'')
            .find(|s| s.starts_with("BGM+"))
            .unwrap();
        let mut elements: Vec<_> = bgm.split('+').collect();
        elements[2] = document;
        let wire = original.replacen(bgm, &elements.join("+"), 1);
        let message = edi_energy::parse(wire.as_bytes()).unwrap();
        let result = dispatcher
            .dispatch(
                &message,
                "wim-geraeteubernahme",
                pid,
                time::macros::datetime!(2026-11-02 09:00 UTC),
            )
            .await
            .unwrap();
        let IngestOutcome::Spawned { process_id, .. } = result else {
            panic!("expected new order: {result:?}")
        };
        assert!(ids.insert(process_id));
        use mako_engine::deadline::DeadlineStore as _;
        let stream =
            mako_engine::ids::StreamId::for_process(TenantId::from_tenant(MSBA_ID), &process_id);
        let windows = || async {
            store
                .as_deadline_store()
                .for_stream(&stream)
                .await
                .unwrap()
                .into_iter()
                .filter(|d| d.label() == GERAETEUBERNAHME_ORDRSP_DEADLINE_LABEL)
                .map(|d| (d.deadline_id(), d.due_at()))
                .collect::<Vec<_>>()
        };
        let original_windows = windows().await;
        let trailer = wire.split('\'').find(|s| s.starts_with("UNT+")).unwrap();
        let count = trailer.split('+').nth(1).unwrap();
        let retry = wire
            .replace(&format!("UNH+{}+", message.message_ref()), "UNH+RETRY+")
            .replace(trailer, &format!("UNT+{count}+RETRY"));
        let later = time::macros::datetime!(2026-11-05 09:00 UTC);
        let repeated = edi_energy::parse(retry.as_bytes()).unwrap();
        assert_eq!(repeated.message_ref(), "RETRY");
        let outcome = dispatcher
            .dispatch(&repeated, "wim-geraeteubernahme", pid, later)
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id: existing, .. } if existing == process_id),
            "{outcome:?}"
        );
        assert_eq!(windows().await, original_windows);
        use mako_engine::outbox::OutboxStore as _;
        let acks: Vec<_> = store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.process_id == process_id && m.message_type.as_ref() == "APERAK")
            .map(|m| m.payload)
            .collect();
        assert_eq!(acks.len(), 2);
        for id in [message.message_ref(), repeated.message_ref()] {
            let ack = acks
                .iter()
                .find(|p| p["orig_message_ref"] == id)
                .expect("one acknowledgement per delivery");
            assert_eq!(ack["orig_document_number"], document);
            assert_eq!(ack["orig_document_date"].as_str().unwrap().len(), 12);
        }

        if pid == 17001 {
            assert_eq!(original_windows.len(), 1);
            let conflicting = wire.replace("RFF+AAG:", "RFF+AAG:OTHER");
            assert_ne!(conflicting, wire);
            let changed = edi_energy::parse(conflicting.as_bytes()).unwrap();
            let err = dispatcher
                .dispatch(&changed, "wim-geraeteubernahme", pid, later)
                .await
                .expect_err("changed order contents");
            assert!(err.to_string().contains("different content"), "{err}");
        }
    }
    assert_eq!(ids.len(), 3);
}

/// The MSBA's receiving workflow only handles requests. Replies belong to the MSBN.
#[tokio::test]
async fn the_msba_request_workflow_skips_msbn_replies() {
    use std::sync::Arc;

    use mako_engine::store_slatedb::SlateDbStore;
    use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(MSBN_ID),
    );
    for pid in [19_001_u32, 19_002, 19_015, 19_016] {
        let code = edi_energy::Pruefidentifikator::new(pid).expect("a Prüfidentifikator");
        let profile = edi_energy::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.has_anwendungsfall(code))
            .max_by_key(|p| p.valid_from())
            .expect("an ORDRSP profile carries the PID");
        let wire = profile
            .skeleton_interchange(
                profile.anwendungsfall(pid).expect("the column"),
                &edi_energy::profile::SkeletonParties {
                    sender: MSBA_ID.to_owned(),
                    receiver: MSBN_ID.to_owned(),
                },
            )
            .expect("skeleton");
        let msg = edi_energy::parse(&wire).expect("the ORDRSP parses");
        let outcome = dispatcher
            .dispatch(
                &msg,
                "wim-geraeteubernahme",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap_or_else(|e| panic!("{pid}: {e}"));
        assert!(
            matches!(outcome, IngestOutcome::Skipped { .. }) && outcome.coverage_gap().is_some(),
            "{pid}: {outcome:?}"
        );
    }
}
