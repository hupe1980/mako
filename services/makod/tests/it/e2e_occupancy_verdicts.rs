//! On the ingest path a settled process does not block its business key, and a
//! live one does.
//!
//! The correlation index is append-only, so an entry proves a process once
//! existed and never that one still runs. Resuming on the entry alone feeds a
//! second initiating message into a finished process, whose initiating command
//! refuses anything outside its initial state: the message is dead-lettered and
//! no process can ever spawn for that key again. Each arm therefore asks the
//! verdict its workflow's crate publishes (`OccupiesBusinessKey`).

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const SENDER: &str = "4012345000023";
const OWN: &str = "4078901000029";

/// A Marktlokation for the families whose skeleton leaves `LOC+172` empty.
const MALO: &str = "51238696781";

/// The skeleton of `pid` with its `LOC+172` naming [`MALO`] — the business key
/// an MSCONS is correlated by.
fn located(mt: edi_energy::MessageType, pid: u32) -> edi_energy::AnyMessage {
    let wire = String::from_utf8(skeleton(mt, pid)).expect("UTF-8");
    let at = wire.find("LOC+172").expect("the skeleton has a LOC+172");
    let end = at + wire[at..].find('\'').expect("segment terminator");
    let wire = format!("{}LOC+172+{MALO}{}", &wire[..at], &wire[end..]);
    edi_energy::parse(wire.as_bytes()).expect("the located skeleton parses")
}

fn fixture(mt: edi_energy::MessageType, pid: u32) -> edi_energy::AnyMessage {
    edi_energy::parse(&skeleton(mt, pid)).expect("the skeleton parses")
}

fn skeleton(mt: edi_energy::MessageType, pid: u32) -> Vec<u8> {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five digits");
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .expect("a profile carries the PID");
    let af = profile.anwendungsfall(pid).expect("carried");
    profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: SENDER.to_owned(),
                receiver: OWN.to_owned(),
            },
        )
        .expect("skeleton")
}

async fn dispatcher() -> EdifactIngestDispatcher {
    let store = SlateDbStore::open_in_memory().await.expect("store");
    EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant("stadtwerke-test"),
    )
}

/// Two messages of `pid` for one business key: the first settles its process
/// on receipt, so the second must open a new one.
async fn second_spawns(mt: edi_energy::MessageType, pid: u32, workflow: &str) {
    second_spawns_of(fixture(mt, pid), pid, workflow).await;
}

async fn second_spawns_of(msg: edi_energy::AnyMessage, pid: u32, workflow: &str) {
    let d = dispatcher().await;
    let first = d
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .expect("first");
    let IngestOutcome::Spawned { process_id: a, .. } = first else {
        panic!("the first {pid} spawns: {first:?}");
    };
    let second = d
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await;
    match second {
        Ok(IngestOutcome::Spawned { process_id: b, .. }) => assert_ne!(a, b),
        other => panic!(
            "a second {pid} for a settled {workflow} process must spawn a new one, got {other:?}"
        ),
    }
}

/// Independent profile definitions carry their own BGM; an addressed redelivery stays on its first process.
#[tokio::test]
async fn a_settled_clearingliste_does_not_block_the_next_one() {
    let d = dispatcher().await;
    let wire = String::from_utf8(skeleton(edi_energy::MessageType::Utilmd, 55073)).unwrap();
    let receive = async |wire: String| {
        d.dispatch(
            &edi_energy::parse(wire.as_bytes()).unwrap(),
            "mabis-clearingliste",
            55073,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap()
    };
    let first = receive(wire.clone()).await;
    let IngestOutcome::Spawned { process_id: id, .. } = first else {
        panic!("{first:?}");
    };
    let replay = receive(
        wire.replace("UNH+1+", "UNH+AGAIN+")
            .replace("+1'UNZ", "+AGAIN'UNZ"),
    )
    .await;
    assert!(
        matches!(
            replay,
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ),
        "{replay:?}"
    );
    let changed = wire.replace("DTM+137:202609302200", "DTM+137:202610012200");
    assert_ne!(wire, changed);
    assert!(
        d.dispatch(
            &edi_energy::parse(changed.as_bytes()).unwrap(),
            "mabis-clearingliste",
            55073,
            time::OffsetDateTime::now_utc()
        )
        .await
        .is_err()
    );
    let next = wire.replace("DOK55073", "ANOTHER");
    assert_ne!(wire, next);
    assert!(matches!(receive(next).await,IngestOutcome::Spawned {process_id,..} if process_id!=id));
}

#[tokio::test]
async fn a_billing_arrangement_requires_an_issued_offer() {
    let d = dispatcher().await;
    let order = located(edi_energy::MessageType::Orders, 17005);
    assert!(matches!(
        d.dispatch(
            &order,
            "wim-rechnungsabwicklung",
            17005,
            time::OffsetDateTime::now_utc()
        )
        .await
        .unwrap(),
        IngestOutcome::Skipped { .. }
    ));
}

/// GPKE EoG: a Zuordnung being answered still holds the MaLo, so a second one
/// is not a new process.
#[tokio::test]
async fn a_live_eog_zuordnung_still_blocks_the_malo() {
    let d = dispatcher().await;
    let msg = fixture(edi_energy::MessageType::Utilmd, 55013);
    let first = d
        .dispatch(&msg, "gpke-eog", 55013, time::OffsetDateTime::now_utc())
        .await
        .expect("first");
    assert!(matches!(first, IngestOutcome::Spawned { .. }), "{first:?}");
    let second = d
        .dispatch(&msg, "gpke-eog", 55013, time::OffsetDateTime::now_utc())
        .await;
    assert!(
        !matches!(second, Ok(IngestOutcome::Spawned { .. })),
        "a live EoG Zuordnung must not be duplicated: {second:?}"
    );
}

/// Independent Strom deliveries at one point are identified by their BGM numbers.
#[tokio::test]
async fn electricity_readings_distinguish_an_independent_document_from_a_replay() {
    let d = dispatcher().await;
    let wire = String::from_utf8(skeleton(edi_energy::MessageType::Mscons, 13025)).unwrap();
    let wire = wire.replace("LOC+172'", "LOC+172+51238696012'");
    let receive = async |wire: &str| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        d.dispatch(
            &msg,
            "gpke-messwerte",
            13025,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap()
    };
    let IngestOutcome::Spawned {
        process_id: first, ..
    } = receive(&wire).await
    else {
        panic!("first delivery")
    };
    assert!(matches!(
        receive(&wire).await,
        IngestOutcome::Skipped {
            reason: "receipt_already_dispatched",
            ..
        }
    ));
    let next = wire.replace("DOK13025", "OTHER");
    assert_ne!(wire, next);
    assert!(
        matches!(receive(&next).await, IngestOutcome::Spawned {process_id,..} if process_id != first)
    );
}

/// A gas delivery is independent by BGM and addressed parties, including after settlement.
#[tokio::test]
async fn gas_readings_distinguish_an_independent_document_from_a_replay() {
    let d = dispatcher().await;
    for pid in [13002, 13007, 13008, 13009] {
        let wire = String::from_utf8(skeleton(edi_energy::MessageType::Mscons, pid)).unwrap();
        let receive = async |wire: String| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            d.dispatch(
                &msg,
                "geli-gas-mscons",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap()
        };
        let result = receive(wire.clone()).await;
        let IngestOutcome::Spawned {
            process_id: first, ..
        } = result
        else {
            panic!("{pid}: {result:?}")
        };
        assert!(matches!(
            receive(wire.clone()).await,
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ));
        let next = wire.replace(&format!("DOK{pid}"), "OTHER");
        assert_ne!(wire, next);
        assert!(
            matches!(receive(next).await,IngestOutcome::Spawned{process_id,..} if process_id!=first)
        );
    }
}

/// Dispatch `msg`, settle the process it spawned with the `settle` commands,
/// and dispatch it again: a settled process must not hold the key.
async fn settled_then_second_spawns<W>(
    msg: edi_energy::AnyMessage,
    pid: u32,
    workflow: &str,
    settle: Vec<W::Command>,
) where
    W: mako_engine::workflow::Workflow + 'static,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: serde::Serialize,
{
    use mako_engine::registry::ProcessRegistry as _;
    let store = SlateDbStore::open_in_memory().await.expect("store");
    let d = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant("stadtwerke-test"),
    );
    let first = d
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .expect("first");
    let IngestOutcome::Spawned { process_id: a, .. } = first else {
        panic!("the first {pid} spawns: {first:?}");
    };
    let location = makod::ingest_dispatcher::extract_malo_from_msg(&msg);
    let key = match (pid, location.as_str()) {
        (55022, _) => {
            let edi_energy::AnyMessage::Utilmd(u) = &msg else {
                unreachable!()
            };
            serde_json::json!([
                "strom-withdrawal",
                pid,
                SENDER,
                OWN,
                u.bgm().unwrap().document_id,
                u.transactions()[0].vorgangsnummer().unwrap()
            ])
            .to_string()
        }
        (44022, _) => {
            let edi_energy::AnyMessage::Utilmd(withdrawal) = &msg else {
                panic!("44022 is a UTILMD");
            };
            let transaction = withdrawal.transactions()[0].vorgangsnummer().unwrap();
            format!(
                "gas-withdrawal:{}",
                serde_json::json!([SENDER, OWN, transaction])
            )
        }
        (_, "") => makod::ingest_dispatcher::extract_sender_key(&msg),
        (_, location) => location.to_owned(),
    };
    let identity = store
        .as_process_registry()
        .lookup_correlated(TenantId::from_tenant("stadtwerke-test"), &key)
        .await
        .expect("lookup")
        .into_iter()
        .find(|i| i.process_id == a)
        .expect("the spawned process is indexed");
    let process = mako_engine::process::Process::<W, Arc<SlateDbStore>>::from_identity(
        Arc::new(store.clone()),
        identity,
    );
    for cmd in settle {
        process
            .run(cmd, mako_engine::process::RunOptions::system())
            .await
            .expect("the process settles");
    }
    // The original reference remains occupied after settlement; a new inquiry has a new reference.
    let msg = if matches!(pid, 17103 | 55010 | 35001 | 44022 | 44112 | 55022) {
        let duplicate = d
            .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
            .await;
        if pid == 44022 {
            assert!(matches!(
                duplicate,
                Ok(IngestOutcome::Skipped {
                    reason: "withdrawal_already_recorded",
                    ..
                })
            ));
        } else {
            assert!(!matches!(duplicate, Ok(IngestOutcome::Spawned { .. })));
        }
        let (mt, original, next) = if pid == 17103 {
            (edi_energy::MessageType::Orders, "DOK17103", "NEXT17103")
        } else if pid == 35001 {
            (edi_energy::MessageType::Reqote, "BGM+311+", "BGM+311+NEXT")
        } else {
            (edi_energy::MessageType::Utilmd, "IDE+24+", "IDE+24+NEXT")
        };
        let wire = String::from_utf8(skeleton(mt, pid)).unwrap();
        assert!(wire.contains(original));
        let mut wire = wire.replacen(original, next, 1);
        if pid == 44112 {
            wire = wire.replacen("BGM+E03+", "BGM+E03+NEXT", 1);
        }
        if pid == 44022 {
            wire = wire.replacen("DOK44022", "NEXT44022", 1);
        }
        edi_energy::parse(wire.as_bytes()).unwrap()
    } else {
        msg
    };
    let second = d
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await;
    match second {
        Ok(IngestOutcome::Spawned { process_id: b, .. }) => assert_ne!(a, b),
        other => panic!(
            "a second {pid} for a settled {workflow} process must spawn a new one, got {other:?}"
        ),
    }
}

/// GPKE Stammdatenänderung: an Änderung answered with its Rückmeldung is
/// settled (`StammdatenState::is_terminal`).
#[tokio::test]
async fn an_answered_stammdatenaenderung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeStammdatenaenderungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55616),
        55616,
        "gpke-stammdatenaenderung",
        vec![mako_gpke::StammdatenCommand::SendRueckmeldung {
            qualitaet: mako_gpke::Qualitaet::Uebernommen,
        }],
    )
    .await;
}

/// GeLi Gas Stammdatenänderung: an Änderung answered with its Zustimmung is
/// settled (`GasStammdatenState::is_terminal`).
#[tokio::test]
async fn an_answered_gas_stammdatenaenderung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_geli_gas::GeliGasStammdatenaenderungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 44112),
        44112,
        "geli-gas-stammdatenaenderung",
        vec![mako_geli_gas::GasStammdatenCommand::SendAntwort {
            antwort_code: "E15".to_owned(),
        }],
    )
    .await;
}

/// GPKE Kündigung (LFA side): a Kündigung answered with an Ablehnung is
/// settled, so the next one for the Marktlokation is a new Vorgang.
#[tokio::test]
async fn a_refused_kuendigung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeKuendigungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55016),
        55016,
        "gpke-kuendigung",
        vec![mako_gpke::KuendigungCommand::SendAntwort {
            antwort: mako_gpke::LfAntwort::ablehnung("A35", "E_0624"),
        }],
    )
    .await;
}

/// GPKE Beendigung der Zuordnung (LFA side): the same for a 55010.
#[tokio::test]
async fn a_refused_beendigung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeBeendigungZuordnungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55010),
        55010,
        "gpke-beendigung-zuordnung",
        vec![mako_gpke::BeendigungZuordnungCommand::SendAntwort {
            antwort: mako_gpke::LfAntwort::ablehnung("A35", "E_0624"),
        }],
    )
    .await;
}

/// GPKE Ankündigung Zuordnung (LF side): the same for a 55607.
#[tokio::test]
async fn a_refused_ankuendigung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeAnkuendigungZuordnungLfWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55607),
        55607,
        "gpke-ankuendigung-zuordnung-lf",
        vec![mako_gpke::AnkuendigungZuordnungLfCommand::SendAntwort {
            antwort: mako_gpke::LfAntwort {
                bemerkung: Some("Testfall".to_owned()),
                ..mako_gpke::LfAntwort::ablehnung("A99", "E_0603")
            },
        }],
    )
    .await;
}

/// GPKE Neuanlage (NB side): the same for a 55600.
#[tokio::test]
async fn a_refused_neuanlage_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeNeuanlageWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55600),
        55600,
        "gpke-neuanlage",
        vec![mako_gpke::NeuanlageCommand::SendAntwort {
            antwort: mako_gpke::LfAntwort::ablehnung("A03", "E_0608"),
            marktlokation: None,
            tranche: None,
        }],
    )
    .await;
}

/// GPKE Stornierung: an Anfrage Stornierung answered with its Ablehnung is
/// settled, so the next one for the Vorgang is its own process.
#[tokio::test]
async fn a_refused_stornierung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_gpke::GpkeStornierungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 55022),
        55022,
        "gpke-stornierung",
        vec![mako_gpke::GpkeStornierungCommand::SendAntwort {
            ablehnung: Some(mako_gpke::StornoAblehnung::SchonBeantwortet),
        }],
    )
    .await;
}

/// A distinct equipment quotation request at the same MeLo opens a new case after settlement.
#[tokio::test]
async fn a_concluded_preisanfrage_does_not_block_the_next_one() {
    let request = fixture(edi_energy::MessageType::Reqote, 35001);
    let doc = String::from_utf8(skeleton(edi_energy::MessageType::Quotes, 15001))
        .unwrap()
        .replace("REF15001", "DOK35001");
    let header = doc
        .split_once("UNH+")
        .unwrap()
        .1
        .split("UNZ+")
        .next()
        .unwrap();
    let wire = format!("UNH+{header}")
        .replace(SENDER, "TEMP")
        .replace(OWN, SENDER)
        .replace("TEMP", OWN);
    let profile = edi_energy::ReleaseRegistry::global()
        .profile_for_date_and_track(
            edi_energy::MessageType::Quotes,
            time::macros::date!(2026 - 10 - 01),
            edi_energy::ReleaseTrack::Short,
        )
        .unwrap();
    let loc = makod::ingest_dispatcher::extract_malo_from_msg(&request);
    let offer = edi_energy::builders::QuotationDocument::parse(
        &wire,
        profile,
        15001,
        (OWN, SENDER),
        loc.as_str(),
        Some("DOK35001"),
        Some("MSB"),
    )
    .unwrap();
    settled_then_second_spawns::<mako_wim::WimPreisanfrageWorkflow>(
        fixture(edi_energy::MessageType::Reqote, 35001),
        35001,
        "wim-preisanfrage",
        vec![
            mako_wim::PreisanfrageCommand::SendAngebot(offer),
            mako_wim::PreisanfrageCommand::Abschliessen,
        ],
    )
    .await;
}

/// Replaying a refused 44022 leaves the decision intact. A new withdrawal IDE opens a new case.
#[tokio::test]
async fn a_refused_gas_stornierung_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_geli_gas::GeliGasStornierungWorkflow>(
        fixture(edi_energy::MessageType::Utilmd, 44022),
        44022,
        "geli-gas-stornierung",
        vec![mako_geli_gas::GeliGasStornierungCommand::SendAntwort {
            ablehnung: Some(mako_geli_gas::StornoAblehnung::Sonstiges {
                bemerkung: "Ursprungsvorgang unbekannt".into(),
            }),
        }],
    )
    .await;
}

/// GPKE PARTIN: Kommunikationsdaten are keyed on the Marktpartner that sends
/// them, and a validated message is settled.
#[tokio::test]
async fn a_settled_partin_does_not_block_the_next_one() {
    second_spawns(edi_energy::MessageType::Partin, 37000, "gpke-partin").await;
}

/// GeLi Gas PARTIN: the same.
#[tokio::test]
async fn a_settled_gas_partin_does_not_block_the_next_one() {
    second_spawns(edi_energy::MessageType::Partin, 37008, "geli-gas-partin").await;
}

/// GPKE UTILTS: keyed on its `LOC+172`, settled once validated.
#[tokio::test]
async fn a_settled_utilts_does_not_block_the_next_one() {
    second_spawns(edi_energy::MessageType::Utilts, 25001, "gpke-utilts").await;
}

/// WiM Preisliste: keyed on the MSB that publishes it, settled once recorded.
#[tokio::test]
async fn a_recorded_preisliste_does_not_block_the_next_one() {
    settled_then_second_spawns::<mako_wim::WimPreislisteWorkflow>(
        fixture(edi_energy::MessageType::Pricat, 27002),
        27002,
        "wim-preisliste",
        vec![mako_wim::PreislisteCommand::Aufzeichnen],
    )
    .await;
}

#[tokio::test]
async fn gas_data_requests_at_one_point_keep_their_own_documents() {
    let d = dispatcher().await;
    let wire = String::from_utf8(skeleton(edi_energy::MessageType::Orders, 17103)).unwrap();
    let receive = async |wire: &str| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        d.dispatch(
            &msg,
            mako_geli_gas::GELI_GAS_DATENABRUF_WORKFLOW_NAME,
            17103,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap()
    };
    let IngestOutcome::Spawned {
        process_id: first, ..
    } = receive(&wire).await
    else {
        panic!("first order")
    };
    assert!(matches!(
        receive(&wire).await,
        IngestOutcome::Skipped {
            reason: "receipt_already_dispatched",
            ..
        }
    ));
    let next = wire.replace("DOK17103", "OTHER");
    assert_ne!(wire, next);
    assert!(
        matches!(receive(&next).await, IngestOutcome::Spawned { process_id, .. } if process_id != first)
    );
}
