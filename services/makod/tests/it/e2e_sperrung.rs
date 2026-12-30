//! The NB's side of the Sperrprozess from the LF's ORDERS to its own messages,
//! in both Sparten: GPKE Teil 2 Kap. 3.5 (BK6-24-174 Anlage 1b, S. 103–115),
//! BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4.

use super::{ScenarioStore, replay::Process};
use edi_energy::EdiEnergyMessage as _;
use mako_engine::{
    envelope::Akteur,
    ids::{ProcessId, TenantId},
    outbox::{OutboxMessage, OutboxStore as _},
    process::RunOptions,
    store_slatedb::SlateDbStore,
    types::MessageRef,
    version::{FormatVersion, WorkflowId},
};
use mako_gpke::{GpkeSperrungWorkflow, SperrungNbCommand, SperrungNbState, sperrung::Ausfuehrung};
use makod::adapters::gpke_sperrung_registry;
use makod::commands_api::{CommandsApiState, DispatchOutcome, dispatch_command};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
use serde_json::{Value, json};
use std::sync::Arc;

const NB: &str = "9900357000004";
const LF: &str = "4012345000023";
const MALO: &str = "41373559241";
const FV: &str = "FV2026-10-01";

fn wire() -> String {
    super::support::profile_wire(edi_energy::MessageType::Orders, 17115, LF, NB)
}

async fn receive<S: ScenarioStore>(wire: &str) -> Process<GpkeSperrungWorkflow, S> {
    let order = edi_energy::parse(wire.as_bytes()).unwrap();
    let command = gpke_sperrung_registry(super::replay::RECEIVED_AT)
        .dispatch(&order, &FormatVersion::new(FV))
        .unwrap();
    let SperrungNbCommand::ReceiveSperrung {
        sender,
        receiver,
        message_ref,
        document_date,
        ..
    } = &command
    else {
        panic!("expected a supplier order")
    };
    assert!(document_date.is_some(), "DTM+137 is read as an instant");
    assert_eq!(sender.as_str(), LF);
    assert_eq!(receiver.as_str(), NB);
    assert_eq!(message_ref.as_str(), order.message_ref());
    let process = Process::new(
        S::fresh().await,
        TenantId::from_tenant("stadtwerk"),
        WorkflowId::new("gpke-sperrung", FV),
    );
    process.run(command, RunOptions::system()).await.unwrap();
    process
}

/// The order, confirmed under `A08`, reports `outcome`.
async fn report<S: ScenarioStore>(outcome: Ausfuehrung) -> SperrungNbState {
    let process = receive::<S>(&wire()).await;
    assert!(matches!(
        process.state().await.unwrap(),
        SperrungNbState::ValidationPassed(_)
    ));
    for command in [
        SperrungNbCommand::SendAntwort {
            code: "A08".into(),
            freitext: None,
            kosten: None,
            message_ref: MessageRef::new("NB-ORDRSP"),
        },
        SperrungNbCommand::ReportAusfuehrung {
            outcome,
            message_ref: MessageRef::new("NB-IFTSTA"),
            msb: None,
        },
    ] {
        process.run(command, RunOptions::system()).await.unwrap();
    }
    process.state().await.unwrap()
}

store_scenario!(e2e_sperrung_execution_success);
async fn e2e_sperrung_execution_success<S: ScenarioStore>() {
    let state = report::<S>(Ausfuehrung::Executed {
        completed_at: time::macros::datetime!(2026-10-02 12:00 UTC),
        code: "A07".into(),
        note: None,
    })
    .await;
    let SperrungNbState::Ausgefuehrt(order) = state else {
        panic!("expected executed order")
    };
    assert_eq!(order.location_id.as_str(), MALO);
    assert_eq!(order.sender.as_str(), LF);
    assert_eq!(order.pruefidentifikator.as_u32(), 17115);
}

store_scenario!(e2e_sperrung_execution_failure);
async fn e2e_sperrung_execution_failure<S: ScenarioStore>() {
    let state = report::<S>(Ausfuehrung::Failed {
        code: "A01".into(),
        reason: "Zähler unzugänglich".into(),
    })
    .await;
    assert!(matches!(state, SperrungNbState::Gescheitert(_)));
}

store_scenario!(e2e_sperrung_validation_failure);
async fn e2e_sperrung_validation_failure<S: ScenarioStore>() {
    let malformed = wire().replace("LOC+172+", "LOC+7+");
    let process = receive::<S>(&malformed).await;
    assert!(matches!(
        process.state().await.unwrap(),
        SperrungNbState::Rejected { .. }
    ));
}

// ── Through the doors ─────────────────────────────────────────────────────────

/// One Sparte's deployment: its NB, LF and MSB, and its names.
struct Sektor {
    prefix: &'static str,
    workflow: &'static str,
    sparte: &'static str,
    /// The role the NB's MP-ID is configured under.
    rolle: &'static str,
    nb: &'static str,
    lf: &'static str,
    msb: &'static str,
}

const SEKTOREN: [Sektor; 2] = [
    Sektor {
        prefix: "gpke",
        workflow: "gpke-sperrung",
        sparte: "STROM",
        rolle: "NB",
        nb: NB,
        lf: LF,
        msb: "9900077000006",
    },
    Sektor {
        prefix: "geli",
        workflow: "geli-gas-sperrung-nb",
        sparte: "GAS",
        rolle: "GNB",
        nb: "9807317000007",
        lf: "9870012345678",
        msb: "9800077000009",
    },
];

/// A running NB with its store, its doors and its inbound side.
struct Nb {
    sektor: &'static Sektor,
    store: SlateDbStore,
    state: CommandsApiState,
    dispatcher: EdifactIngestDispatcher,
}

impl Nb {
    /// The NB whose marktd assigns the Marktlokation to the Sektor's MSB, or
    /// holds no record of it.
    async fn neu(sektor: &'static Sektor, stammdaten: bool) -> Self {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let mut state = super::erp_response_dispatch::state_over(store.clone(), &["NB", "GNB"]);
        state.parties = super::support::single_party_as(sektor.nb, sektor.rolle);
        let record = stammdaten.then(|| match sektor.sparte {
            "GAS" => super::support::gas_stammdaten(MALO, sektor.msb),
            _ => super::support::strom_stammdaten(MALO, sektor.msb),
        });
        state.marktd_client = Some(Arc::new(super::support::stub_marktd(record).await));
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            store.as_snapshot_store(),
            100,
            state.tenant_id,
        );
        Self {
            sektor,
            store,
            state,
            dispatcher,
        }
    }

    async fn empfange(&self, wire: &str, pid: u32) -> IngestOutcome {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        self.dispatcher
            .dispatch(&msg, self.sektor.workflow, pid, now())
            .await
            .unwrap()
    }

    /// The LF's order, and the document number an answer names.
    async fn auftrag(&self, pid: u32) -> (ProcessId, String) {
        let wire = super::support::profile_wire(
            edi_energy::MessageType::Orders,
            pid,
            self.sektor.lf,
            self.sektor.nb,
        );
        let IngestOutcome::Spawned { process_id, .. } = self.empfange(&wire, pid).await else {
            panic!("a new order opens a process")
        };
        (process_id, belegnummer(&wire))
    }

    async fn stornierung(&self, order: &str) -> String {
        let wire = super::support::profile_wire(
            edi_energy::MessageType::Ordchg,
            39000,
            self.sektor.lf,
            self.sektor.nb,
        );
        let echo = wire.split("RFF+ON:").nth(1).unwrap();
        let echo = echo.split('\'').next().unwrap();
        let wire = wire.replace(&format!("RFF+ON:{echo}'"), &format!("RFF+ON:{order}'"));
        assert!(matches!(
            self.empfange(&wire, 39000).await,
            IngestOutcome::Dispatched { .. }
        ));
        belegnummer(&wire)
    }

    async fn tue(&self, tuer: &str, process_id: ProcessId, body: Value) -> Result<(), String> {
        let mut payload = json!({ "malo_id": MALO, "process_id": process_id });
        let fields = body.as_object().unwrap().clone();
        payload.as_object_mut().unwrap().extend(fields);
        let command = format!("{}.sperrung.{tuer}", self.sektor.prefix);
        match dispatch_command(&self.state, Akteur::System, &command, &payload).await {
            Ok(DispatchOutcome::Dispatched { process_id: id }) if id == process_id => Ok(()),
            Ok(other) => panic!("{command}: {other:?}"),
            Err(e) => Err(format!("{e:?}")),
        }
    }

    async fn queue(&self) -> Vec<OutboxMessage> {
        self.store.pending_now(100).await.unwrap()
    }

    /// The rendered messages of `kind`, each past the pre-send gate, as
    /// recipient and wire.
    async fn gesendet(&self, kind: &str) -> Vec<(String, String)> {
        self.queue()
            .await
            .iter()
            .filter(|m| &*m.message_type == kind)
            .map(|m| {
                let wire = makod::edifact_renderer::render_to_wire_bytes(m, &self.state.parties)
                    .unwrap()
                    .bytes;
                super::support::assert_sendable(&wire);
                (m.recipient.to_string(), String::from_utf8(wire).unwrap())
            })
            .collect()
    }

    /// The ERP's notices of `ty` as CloudEvent data.
    async fn notizen(&self, ty: &str) -> Vec<Value> {
        self.queue()
            .await
            .iter()
            .filter(|m| &*m.message_type == ty)
            .map(|m| {
                let event = makod::erp_adapter::erp_event(m)
                    .expect("a notice for the ERP")
                    .expect("the notice keeps its contract");
                event.payload
            })
            .collect()
    }
}

fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

fn belegnummer(wire: &str) -> String {
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let bgm = msg.segments().iter().find(|s| s.tag == "BGM").unwrap();
    bgm.component_str(1, 0).unwrap().to_owned()
}

fn rfc3339(at: time::OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

/// The order is answered, carried out and reported: to the LF, and to the MSB
/// marktd assigns to the Marktlokation on the day of the act.
#[tokio::test]
async fn an_order_is_confirmed_and_its_success_reaches_the_lf_and_the_msb() {
    for sektor in &SEKTOREN {
        let nb = Nb::neu(sektor, true).await;
        let (id, order) = nb.auftrag(17115).await;
        let opened = &nb.notizen("ProcessInitiated").await[0];
        for (key, want) in [
            ("pid", json!(17115)),
            ("sparte", json!(sektor.sparte)),
            ("own_role", json!("NB")),
            ("partner_mp_id", json!(sektor.lf)),
        ] {
            assert_eq!(opened[key], want, "{key}: {opened}");
        }

        let done = rfc3339(now() - time::Duration::hours(1));
        let ergebnis = json!({ "ergebnis": {
            "status": "executed", "completed_at": done, "code": "A07"
        }});
        nb.tue("ausfuehrung.melden", id, ergebnis.clone())
            .await
            .expect_err("no outcome before the answer");
        nb.tue("beantworten", id, json!({ "antwortcode": "A08" }))
            .await
            .unwrap();
        let ordrsp = nb.gesendet("ORDRSP").await;
        let [(recipient, wire)] = &ordrsp[..] else {
            panic!("one answer: {ordrsp:?}")
        };
        assert_eq!(recipient, sektor.lf);
        assert!(wire.contains(&format!("RFF+ON:{order}'")), "{wire}");
        assert!(wire.contains("RFF+Z13:19116'"), "{wire}");

        for (field, value) in [
            (
                "completed_at",
                json!(rfc3339(now() + time::Duration::hours(1))),
            ),
            ("completed_at", json!("2001-01-01T10:00:00Z")),
            ("code", json!("A01")),
        ] {
            let mut wrong = ergebnis.clone();
            wrong["ergebnis"][field] = value;
            nb.tue("ausfuehrung.melden", id, wrong)
                .await
                .expect_err(field);
        }
        assert!(nb.gesendet("IFTSTA").await.is_empty());
        nb.tue("ausfuehrung.melden", id, ergebnis).await.unwrap();
        let iftsta = nb.gesendet("IFTSTA").await;
        let recipients: std::collections::BTreeSet<_> =
            iftsta.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(recipients, [sektor.lf, sektor.msb].into());
        for (_, wire) in &iftsta {
            assert!(wire.contains("RFF+Z13:21039'"), "{wire}");
            assert!(wire.contains("STS+Z37+Z14"), "{wire}");
        }
        let closed = &nb.notizen("ProcessCompleted").await[0];
        assert_eq!(closed["outcome"], "executed");
        assert_eq!(closed["completed_at"], done);
        assert_eq!(closed["msb_mp_id"], sektor.msb);
    }
}

/// A gap in the master data costs the MSB its copy, never the LF its report.
#[tokio::test]
async fn without_a_known_msb_the_lf_is_still_told() {
    for sektor in &SEKTOREN {
        let nb = Nb::neu(sektor, false).await;
        let (id, _) = nb.auftrag(17117).await;
        nb.tue("beantworten", id, json!({ "antwortcode": "A03" }))
            .await
            .unwrap();
        let ergebnis = json!({
            "status": "executed", "code": "A01",
            "completed_at": rfc3339(now() - time::Duration::hours(1)),
        });
        nb.tue("ausfuehrung.melden", id, json!({ "ergebnis": ergebnis }))
            .await
            .unwrap();
        let iftsta = nb.gesendet("IFTSTA").await;
        assert_eq!(iftsta.len(), 1);
        assert_eq!(iftsta[0].0, sektor.lf);
        let closed = &nb.notizen("ProcessCompleted").await[0];
        assert!(closed.get("msb_mp_id").is_none(), "{closed}");
    }
}

/// The LF's Stornierung is answered on its own document number, and the order
/// it withdraws takes no report any more.
#[tokio::test]
async fn a_stornierung_is_answered_and_withdraws_the_order() {
    for sektor in &SEKTOREN {
        let nb = Nb::neu(sektor, true).await;
        let (id, order) = nb.auftrag(17115).await;
        nb.tue("beantworten", id, json!({ "antwortcode": "A08" }))
            .await
            .unwrap();
        let storno = nb.stornierung(&order).await;
        nb.tue(
            "stornierung.beantworten",
            id,
            json!({ "antwortcode": "A01" }),
        )
        .await
        .expect_err("A01 answers an Entsperrauftrag");
        // The skeleton's fixed Sperrtermin lies before today.
        nb.tue(
            "stornierung.beantworten",
            id,
            json!({ "antwortcode": "A03" }),
        )
        .await
        .expect_err("A03 answers one received before the Sperrtag");
        nb.tue(
            "stornierung.beantworten",
            id,
            json!({ "antwortcode": "A04" }),
        )
        .await
        .unwrap();
        let answers = nb.gesendet("ORDRSP").await;
        let (_, wire) = answers
            .iter()
            .find(|(_, w)| w.contains("RFF+Z13:19128'"))
            .expect("a 19128");
        assert!(wire.contains(&format!("RFF+ACW:{storno}'")), "{wire}");
        assert_eq!(
            nb.notizen("ProcessCompleted").await[0]["outcome"],
            "cancelled"
        );
        let failed = json!({ "ergebnis": {
            "status": "failed", "code": "A01", "reason": "kein Zugang"
        }});
        nb.tue("ausfuehrung.melden", id, failed)
            .await
            .expect_err("the order is withdrawn");
    }
}

/// What the order asks of the field work reaches the NB's queue — ORDERS AHB
/// 1.1b Kap. 4.3.
#[test]
fn the_orders_requirements_are_read_from_the_wire() {
    use mako_engine::payload::{RestorationHours, SupplierOrderTiming};
    let read = |pid: u32, replace: &[(&str, &str)]| {
        let mut wire = super::support::profile_wire(edi_energy::MessageType::Orders, pid, LF, NB);
        for (from, to) in replace {
            assert!(wire.contains(from), "{from} in {wire}");
            wire = wire.replace(from, to);
        }
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let command = gpke_sperrung_registry(super::replay::RECEIVED_AT)
            .dispatch(&msg, &FormatVersion::new(FV))
            .unwrap();
        let SperrungNbCommand::ReceiveSperrung { vorgaben, .. } = command else {
            panic!("an order")
        };
        *vorgaben
    };
    let sperrung = read(17115, &[]);
    assert!(
        matches!(
            sperrung.timing,
            Some(SupplierOrderTiming::CourtAppointment(_) | SupplierOrderTiming::EarliestStart(_))
        ),
        "{sperrung:?}"
    );
    let skeleton = super::support::profile_wire(edi_energy::MessageType::Orders, 17117, LF, NB);
    let imd = if skeleton.contains("IMD++Z53'") {
        "IMD++Z53'"
    } else {
        "IMD++Z54'"
    };
    for (code, hours) in [
        ("IMD++Z53'", RestorationHours::WorkingHours),
        ("IMD++Z54'", RestorationHours::IncludingOutsideWorkingHours),
    ] {
        let timing = read(17117, &[(imd, code)]).timing;
        assert!(
            matches!(&timing, Some(SupplierOrderTiming::Restore(h)) if *h == hours),
            "{timing:?}"
        );
    }
}

/// In a Strom+Gas deployment every Sperrung PID resolves by the recipient's
/// Sparte, whichever module registers first: GPKE and GeLi Gas share ORDERS
/// 17115–17117, ORDRSP 19116–19119 / 19128 / 19129 and ORDCHG 39000 / 39001,
/// and the Sparte-agnostic table is last-wins.
#[test]
fn a_sperrung_pid_routes_by_sparte_in_either_registration_order() {
    use mako_engine::builder::EngineModule;
    use mako_engine::marktrolle::DeploymentRoles;
    use mako_engine::pid_router::PidRouter;
    use mako_engine::types::Sparte;

    let roles = DeploymentRoles::all();
    let gpke: &dyn EngineModule = &mako_gpke::GpkeModule;
    let gas: &dyn EngineModule = &mako_geli_gas::GeliGasModule;
    for order in [[gpke, gas], [gas, gpke]] {
        let mut router = PidRouter::new();
        for m in order {
            m.register_pids_with_roles(&mut router, &roles);
        }
        for pid in [17_115, 17_116, 17_117, 39_000, 39_001, 19_118, 19_119] {
            let strom = router.route_with_sparte(pid, Sparte::Strom).expect("Strom");
            let gas = router.route_with_sparte(pid, Sparte::Gas).expect("Gas");
            assert!(strom.starts_with("gpke-"), "{pid} Strom → {strom}");
            assert!(gas.starts_with("geli-gas-"), "{pid} Gas → {gas}");
        }
        for pid in [19_116, 19_117, 19_128, 19_129] {
            assert_eq!(
                router.route_with_sparte(pid, Sparte::Strom),
                Some("gpke-sperrung-lf"),
                "{pid}"
            );
            assert_eq!(
                router.route_with_sparte(pid, Sparte::Gas),
                Some("geli-gas-sperrung-lf"),
                "{pid}"
            );
        }
    }
}
