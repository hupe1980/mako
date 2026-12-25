//! The Geschäftsdatenanfrage Gas reaches its own process on both sides.
//!
//! BK7-24-01-009 Anlage Kap. 4.4 (S. 14): the LF asks the Gasnetzbetreiber
//! with ORDERS 17101, the MSB with 17126; the NB answers within the 10. WT with
//! UTILMD 44035 / 44060 or refuses with ORDRSP 19101 (Anwendungsübersicht der
//! Prüfidentifikatoren 4.0 lfd. Nr. 38480–38580). 19101 is the Strom
//! Geschäftsdatenanfrage's Ablehnung as well. The original addressed order
//! selects the workflow even for a Strom MSB's Anfrage to a Gas NB.

use std::collections::BTreeSet;
use std::sync::Arc;

use edi_energy::EdiEnergyMessage as _;
use mako_engine::deadline::DeadlineStore as _;
use mako_engine::marktrolle::DeploymentRoles;
use mako_engine::outbox::OutboxStore as _;
use mako_engine::pid_router::PidRouter;
use mako_engine::process::Process;
use mako_engine::registry::ProcessRegistry as _;
use mako_engine::types::Sparte;
use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use mako_geli_gas::geschaeftsdatenanfrage::{
    ANTWORT_WINDOW_LABEL, GdaGasState, GeliGasGeschaeftsdatenanfrageWorkflow, WORKFLOW_NAME,
    anfragender_key, netzbetreiber_key,
};
use makod::commands_api::{CommandsApiState, DispatchOutcome, dispatch_command};
use makod::deployment::Rolle;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

// DVGW-Codenummern: NAD DE 3055 `332`.
const GNB_MP: &str = "9807317000007";
const LF_MP: &str = "9870012345678";
const MALO: &str = "51238696012";

fn router_for(rollen: &[Rolle], roles: &DeploymentRoles, reversed: bool) -> PidRouter {
    let rollen: BTreeSet<Rolle> = rollen.iter().copied().collect();
    let mut modules = makod::startup::modules_for(&rollen);
    if reversed {
        modules.reverse();
    }
    let mut router = PidRouter::new();
    for module in modules {
        module.register_pids_with_roles(&mut router, roles);
    }
    router
}

/// The newest profile's skeleton of `pid`, from `sender` to `receiver`.
fn skeleton(pid: u32, sender: &str, receiver: &str) -> String {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five digits");
    let profile = edi_energy::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .unwrap_or_else(|| panic!("no profile carries {pid}"));
    let af = profile.anwendungsfall(pid).expect("the column");
    let bytes = profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: sender.to_owned(),
                receiver: receiver.to_owned(),
            },
        )
        .expect("skeleton");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Replace the first data element after `prefix` with `value`.
fn set_element(wire: &str, prefix: &str, value: &str) -> String {
    let start = wire
        .find(prefix)
        .unwrap_or_else(|| panic!("the message carries {prefix}: {wire}"));
    let at = start + prefix.len();
    let end = at
        + wire[at..]
            .find(['\'', ':', '+'])
            .unwrap_or_else(|| panic!("{prefix} is terminated"));
    format!("{}{value}{}", &wire[..at], &wire[end..])
}

fn parse(wire: &str) -> edi_energy::AnyMessage {
    edi_energy::parse(wire.as_bytes()).unwrap_or_else(|e| panic!("parses: {e}\n{wire}"))
}

async fn party(own: &str, rolle: &str) -> (CommandsApiState, EdifactIngestDispatcher) {
    use makod::{
        cedar_authz::{CedarAuthorizer, DefaultPolicy},
        malo_cache::{MaloIdentResultCache, SlateDbMaloCache},
    };
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant_id = TenantId::from_tenant(own);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant_id,
    );
    let cedar = Arc::new(
        CedarAuthorizer::new(vec![], None, None, None, DefaultPolicy::PermitAll)
            .expect("cedar build"),
    );
    let state = CommandsApiState {
        tenant_id,
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: own.to_owned(),
                roles: vec![
                    match rolle {
                        "LF" => "LFG",
                        "NB" => "GNB",
                        msb => msb,
                    }
                    .to_owned(),
                ],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        ),
        configured_marktrollen: vec![rolle.to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar,
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(store.clone(), tenant_id)),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    };
    (state, dispatcher)
}

async fn state_on(state: &CommandsApiState, key: &str) -> GdaGasState {
    let identity = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, key)
        .await
        .expect("lookup")
        .into_iter()
        .find(|id| id.workflow_id.name.as_ref() == WORKFLOW_NAME)
        .unwrap_or_else(|| panic!("no Geschäftsdatenanfrage Gas on {key}"));
    Process::<GeliGasGeschaeftsdatenanfrageWorkflow, _>::from_identity(
        state.store.clone(),
        identity,
    )
    .state()
    .await
    .expect("state")
}

// ── Routing ───────────────────────────────────────────────────────────────────

/// The Gas NB routes both Anfragen, the LF its answer, and a 19101 addressed
/// to a Gas party reaches the Gas process while a Strom one reaches GPKE — in
/// either module registration order.
#[test]
fn the_gas_geschaeftsdatenanfrage_routes_by_role_and_sparte() {
    let nb = router_for(&[Rolle::NbGas], &DeploymentRoles::nb(), false);
    for pid in [17_101, 17_126] {
        assert_eq!(nb.route(pid), Some(WORKFLOW_NAME), "{pid}");
    }
    let msb = router_for(
        &[Rolle::MsbGas],
        &DeploymentRoles::from_roles([mako_engine::marktrolle::Marktrolle::Msb]),
        false,
    );
    assert_eq!(msb.route(44_060), Some(WORKFLOW_NAME));
    assert_eq!(msb.route(44_035), None);
    assert_eq!(
        msb.route_with_sparte(19_101, Sparte::Gas),
        Some(WORKFLOW_NAME)
    );
    let strom = router_for(
        &[Rolle::MsbStrom],
        &DeploymentRoles::from_roles([mako_engine::marktrolle::Marktrolle::Msb]),
        false,
    );
    assert_eq!(strom.route(55_060), Some(mako_gpke::GDA_WORKFLOW_NAME));
    assert_eq!(
        strom.route_with_sparte(19_101, Sparte::Strom),
        Some(mako_gpke::GDA_WORKFLOW_NAME)
    );
    assert_eq!(strom.route(44_060), Some(WORKFLOW_NAME));
    for pid in [17_101, 17_126, 44_001, 44_035, 44_113] {
        assert_eq!(strom.route(pid), None, "{pid}");
    }
    let lf = router_for(&[Rolle::LfGas], &DeploymentRoles::lf(), false);
    assert_eq!(lf.route(44_035), Some(WORKFLOW_NAME));
    assert_eq!(
        lf.route_with_sparte(19_101, Sparte::Gas),
        Some(WORKFLOW_NAME)
    );

    for reversed in [false, true] {
        let both = router_for(
            &[Rolle::LfStrom, Rolle::LfGas],
            &DeploymentRoles::lf(),
            reversed,
        );
        assert_eq!(
            both.route_with_sparte(19_101, Sparte::Gas),
            Some(WORKFLOW_NAME),
            "Gas 19101, reversed = {reversed}"
        );
        assert_eq!(
            both.route_with_sparte(19_101, Sparte::Strom),
            Some("gpke-geschaeftsdatenanfrage"),
            "Strom 19101, reversed = {reversed}"
        );
    }
}

// ── Anfragender side ──────────────────────────────────────────────────────────

/// An LF sends a 17101 and the NB's 44035 resumes that process by the
/// Anfrage-Nummer it echoes in `SG6 RFF+AAV`.
#[tokio::test]
async fn an_outbound_17101_is_resumed_by_the_44035() {
    let (lf, dispatcher) = party(LF_MP, "LF").await;
    let as_msb = serde_json::json!({"lokation_id": MALO, "nb_mp_id": GNB_MP, "anfragender": "MSB"});
    assert!(matches!(
        dispatch_command(
            &lf,
            mako_engine::envelope::Akteur::System,
            "geli.geschaeftsdatenanfrage.anfragen",
            &as_msb
        )
        .await,
        Err(makod::commands_api::DispatchError::InvalidPayload(_))
    ));
    assert!(lf.store.pending_now(10).await.unwrap().is_empty());
    let outcome = dispatch_command(
        &lf,
        mako_engine::envelope::Akteur::System,
        "geli.geschaeftsdatenanfrage.anfragen",
        &serde_json::json!({
            "lokation_id": MALO,
            "nb_mp_id": GNB_MP,
            "anfrage_nummer": "GDAGAS1",
        }),
    )
    .await
    .expect("anfragen");
    assert!(
        matches!(outcome, DispatchOutcome::Spawned { .. }),
        "{outcome:?}"
    );
    let pending = lf.store.pending_now(10).await.expect("outbox");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message_type.as_ref(), "ORDERS");
    assert_eq!(pending[0].payload["pid"], 17_101);
    assert_eq!(pending[0].payload["document_code"], "Z61");
    // It renders as the ORDERS AHB 1.1b Kap. 4.1.1.2 (S. 10) lays it out and
    // passes its profile.
    let registry =
        makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
            mp_id: LF_MP.to_owned(),
            roles: vec!["LFG".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("one party");
    let wire = makod::edifact_renderer::render_to_wire_bytes(&pending[0], &registry)
        .expect("the 17101 renders");
    let text = String::from_utf8_lossy(&wire.bytes);
    assert!(text.contains("BGM+Z61+GDAGAS1"), "{text}");
    assert!(text.contains("RFF+Z13:17101"), "{text}");
    let report = edi_energy::Platform::with_all_profiles()
        .validate(&parse(&text))
        .expect("validate");
    assert!(
        report.is_sendable(),
        "{text}\n{:?}",
        report.sending_refusals().collect::<Vec<_>>()
    );

    let wire = set_element(&skeleton(44_035, GNB_MP, LF_MP), "RFF+AAV:", "GDAGAS1");
    let outcome = dispatcher
        .dispatch(
            &parse(&wire),
            WORKFLOW_NAME,
            44_035,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    assert!(matches!(
        state_on(&lf, &anfragender_key(LF_MP, GNB_MP, "GDAGAS1")).await,
        GdaGasState::Beantwortet { antwort_pid, .. } if antwort_pid.as_u32() == 44_035
    ));
}

/// A Gas 19101 resumes the Anfragender's process by its `SG1 RFF+ON`.
#[tokio::test]
async fn a_gas_19101_resumes_the_anfragender() {
    let (lf, dispatcher) = party(LF_MP, "LF").await;
    dispatch_command(
        &lf,
        mako_engine::envelope::Akteur::System,
        "geli.geschaeftsdatenanfrage.anfragen",
        &serde_json::json!({
            "lokation_id": MALO,
            "nb_mp_id": GNB_MP,
            "anfrage_nummer": "GDAGAS2",
        }),
    )
    .await
    .expect("anfragen");
    let wire = set_element(&skeleton(19_101, GNB_MP, LF_MP), "RFF+ON:", "GDAGAS2");
    let ajt = wire
        .split('\'')
        .find(|s| s.starts_with("AJT+"))
        .expect("AJT");
    let wire = wire.replace(ajt, "AJT+Z15+G_0049");
    for party in [LF_MP, GNB_MP] {
        let other = wire.replace(party, "9870021400009");
        let result = dispatcher
            .dispatch(
                &parse(&other),
                WORKFLOW_NAME,
                19_101,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(
                result,
                IngestOutcome::Skipped {
                    reason: "process_not_found",
                    ..
                }
            ),
            "{result:?}"
        );
    }
    let outcome = dispatcher
        .dispatch(
            &parse(&wire),
            WORKFLOW_NAME,
            19_101,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    assert!(matches!(
        state_on(&lf, &anfragender_key(LF_MP, GNB_MP, "GDAGAS2")).await,
        GdaGasState::Abgelehnt { .. }
    ));
}

/// A Strom MSB's Gas order remains in GeLi Gas when the shared 19101 returns.
#[tokio::test]
async fn the_original_gas_order_selects_the_workflow_for_a_strom_msbs_refusal() {
    let msb_id = "9903155000006";
    let (mut msb, dispatcher) = party(msb_id, "MSB").await;
    msb.parties = Arc::new(
        makod::party_registry::MpIdRegistry::from_config(&[("MSB", msb_id), ("GMSB", LF_MP)].map(
            |(role, id)| makod::config::PartyConfig {
                mp_id: id.into(),
                roles: vec![role.into()],
                primary: role == "MSB",
                agency: None,
                as4: None,
            },
        ))
        .unwrap(),
    );
    let mut body = serde_json::json!({"lokation_id": "DE0001000001234567890000000000001", "nb_mp_id": GNB_MP, "anfrage_nummer":"METER"});
    let send = async |payload: &serde_json::Value| {
        dispatch_command(
            &msb,
            mako_engine::envelope::Akteur::System,
            "geli.geschaeftsdatenanfrage.anfragen",
            payload,
        )
        .await
    };
    assert!(matches!(
        send(&body).await,
        Err(makod::commands_api::DispatchError::InvalidPayload(_))
    ));
    body["sender_mp_id"] = serde_json::json!(msb_id);
    let DispatchOutcome::Spawned {
        process_id: original,
    } = send(&body).await.unwrap()
    else {
        panic!("expected sent 17126");
    };
    let wire = set_element(&skeleton(19_101, GNB_MP, msb_id), "RFF+ON:", "METER");
    let ajt = wire.split('\'').find(|s| s.starts_with("AJT+")).unwrap();
    let wire = wire.replace(ajt, "AJT+A01+E_3004");
    let reply = dispatcher
        .dispatch(
            &parse(&wire),
            mako_gpke::GDA_WORKFLOW_NAME,
            19_101,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(reply, IngestOutcome::Dispatched {workflow_name:WORKFLOW_NAME, process_id} if process_id == original),
        "{reply:?}"
    );
}

// ── NB side ───────────────────────────────────────────────────────────────────

/// **The Gasnetzbetreiber answers a Lieferant's 17101 from marktd's record**:
/// `geli.geschaeftsdatenanfrage.beantworten` needs no Stammdaten from the
/// caller, and the 44035 it queues passes its profile (UTILMD AHB Gas 1.2
/// Kap. 5.13) — the check the pre-send gate runs.
#[tokio::test]
async fn the_44035_is_built_from_marktds_record_and_passes_its_profile() {
    let (mut nb, dispatcher) = party(GNB_MP, "NB").await;
    nb.marktd_client = Some(Arc::new(
        crate::support::stub_marktd(Some(crate::support::gas_stammdaten(MALO, GNB_MP))).await,
    ));
    let msg = parse(&skeleton(17_101, LF_MP, GNB_MP));
    let nummer = makod::adapters::gda_anfrage_nummer(&msg);
    dispatcher
        .dispatch(
            &msg,
            WORKFLOW_NAME,
            17_101,
            time::macros::datetime!(2026-12-01 09:00 UTC),
        )
        .await
        .expect("dispatch");
    dispatch_command(
        &nb,
        mako_engine::envelope::Akteur::System,
        "geli.geschaeftsdatenanfrage.beantworten",
        &serde_json::json!({
            "anfragender_mp_id": LF_MP,
            "anfrage_nummer": nummer,
            "stichtag": "2026-12-01",
        }),
    )
    .await
    .expect("beantworten");
    let pending = nb.store.pending_now(10).await.expect("outbox");
    let om = pending
        .iter()
        .find(|p| p.message_type.as_ref() == "UTILMD")
        .expect("the 44035 is queued");
    assert_eq!(om.payload["pid"], 44_035);
    let wire = makod::edifact_renderer::render_to_wire_bytes(om, &nb.parties).expect("renders");
    let report = parse(&String::from_utf8_lossy(&wire.bytes))
        .validate_on_date(time::macros::date!(2026 - 12 - 01))
        .expect("the AHB validation runs");
    assert!(
        report.is_sendable(),
        "{:#?}",
        report.sending_refusals().collect::<Vec<_>>()
    );
}

/// **Without marktd's record no 44035 is written**: the command is refused,
/// the process stays open and its 10-WT window keeps running.
#[tokio::test]
async fn a_44035_without_marktds_record_is_refused_and_nothing_is_written() {
    let (nb, dispatcher) = party(GNB_MP, "NB").await;
    let msg = parse(&skeleton(17_101, LF_MP, GNB_MP));
    let nummer = makod::adapters::gda_anfrage_nummer(&msg);
    dispatcher
        .dispatch(
            &msg,
            WORKFLOW_NAME,
            17_101,
            time::macros::datetime!(2026-12-01 09:00 UTC),
        )
        .await
        .expect("dispatch");
    let refused = dispatch_command(
        &nb,
        mako_engine::envelope::Akteur::System,
        "geli.geschaeftsdatenanfrage.beantworten",
        &serde_json::json!({ "anfragender_mp_id": LF_MP, "anfrage_nummer": nummer }),
    )
    .await;
    assert!(
        matches!(
            refused,
            Err(makod::commands_api::DispatchError::MarktdUnavailable(_))
        ),
        "{refused:?}"
    );
    let pending = nb.store.pending_now(10).await.expect("outbox");
    assert!(pending.iter().all(|p| p.message_type.as_ref() != "UTILMD"));
    let key = netzbetreiber_key(LF_MP, GNB_MP, &nummer);
    assert!(matches!(state_on(&nb, &key).await, GdaGasState::Offen(_)));
}

/// An inbound 17101 opens the Gas NB's process with the 10-WT window of
/// Kap. 4.4, and the NB's Ablehnung is drawn from `G_0049`.
#[tokio::test]
async fn an_inbound_17101_opens_the_nbs_process_with_its_ten_werktage() {
    let (nb, dispatcher) = party(GNB_MP, "NB").await;
    let wire = skeleton(17_101, LF_MP, GNB_MP);
    let msg = parse(&wire);
    let nummer = makod::adapters::gda_anfrage_nummer(&msg);
    assert!(!nummer.is_empty(), "the ORDERS names its Anfrage");
    let eingang = time::macros::datetime!(2026-10-02 09:00 UTC);
    let outcome = dispatcher
        .dispatch(&msg, WORKFLOW_NAME, 17_101, eingang)
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Spawned { .. }),
        "{outcome:?}"
    );

    let resent = wire
        .replace(&format!("UNH+{}+", msg.message_ref()), "UNH+RESEND+")
        .replace(&format!("+{}'UNZ+", msg.message_ref()), "+RESEND'UNZ+");
    let resent = parse(&resent);
    assert_ne!(msg.message_ref(), resent.message_ref());
    let outcome = dispatcher
        .dispatch(&resent, WORKFLOW_NAME, 17_101, eingang)
        .await
        .expect("same business order");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    let deadlines: Vec<_> = nb
        .store
        .as_deadline_store()
        .due_now(100)
        .await
        .expect("deadlines")
        .deadlines
        .iter()
        .filter(|d| d.label() == ANTWORT_WINDOW_LABEL)
        .map(mako_engine::deadline::Deadline::due_at)
        .collect();
    assert_eq!(
        deadlines,
        vec![
            mako_fristen::antwort::antwort_deadline(17_101, eingang)
                .expect("17101 has a published Antwortfrist")
        ]
    );

    let key = netzbetreiber_key(LF_MP, GNB_MP, &nummer);
    let offen = state_on(&nb, &key).await;
    assert!(matches!(offen, GdaGasState::Offen(_)), "{offen:?}");
    dispatch_command(
        &nb,
        mako_engine::envelope::Akteur::System,
        "geli.geschaeftsdatenanfrage.ablehnen",
        &serde_json::json!({
            "anfragender_mp_id": LF_MP,
            "anfrage_nummer": nummer,
            "antwortcode": "Z15",
        }),
    )
    .await
    .expect("ablehnen");
    let pending = nb.store.pending_now(10).await.expect("outbox");
    let ordrsp = pending
        .iter()
        .find(|p| p.message_type.as_ref() == "ORDRSP")
        .expect("the 19101 is queued");
    assert_eq!(ordrsp.payload["antwort_codeliste"], "G_0049");
    assert!(matches!(
        state_on(&nb, &key).await,
        GdaGasState::Abgelehnt { .. }
    ));

    let outcome = dispatcher
        .dispatch(&resent, WORKFLOW_NAME, 17_101, eingang)
        .await
        .expect("same order after settlement");
    let IngestOutcome::Dispatched { process_id, .. } = outcome else {
        panic!("{outcome:?}")
    };
    use mako_engine::event_store::EventStore as _;
    let stream = mako_engine::ids::StreamId::for_process(nb.tenant_id, &process_id);
    let history = nb.store.load(&stream).await.unwrap();
    let evidence: Vec<_> = history
        .iter()
        .filter(|event| event.event_type.as_ref() == "GdaGasRedelivered")
        .collect();
    assert_eq!(evidence.len(), 2);
    assert!(
        evidence
            .iter()
            .all(|event| event.verlauf.as_ref().unwrap().message_ref.as_deref() == Some("RESEND"))
    );
    let other_location = set_element(&wire, "LOC+172+", "51238696012");
    let other_location = if other_location == wire {
        set_element(&wire, "LOC+172+", "51238696020")
    } else {
        other_location
    };
    assert!(
        dispatcher
            .dispatch(&parse(&other_location), WORKFLOW_NAME, 17_101, eingang)
            .await
            .is_err()
    );
    assert!(matches!(
        state_on(&nb, &key).await,
        GdaGasState::Abgelehnt { .. }
    ));
    assert_eq!(nb.store.pending_now(10).await.unwrap().len(), pending.len());
}
