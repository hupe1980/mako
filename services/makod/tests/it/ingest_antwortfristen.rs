//! The windows makod's Gas ingest registers come from a catalogued source, from
//! the instant the message arrived — never from a Werktage literal beside the
//! call site.
//!
//! - ORDERS 17115 / 17117 on the GNB side: „spätester ÜT ist der 1. WT nach dem
//!   ÜT von Nr. 1" (GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2 Nr. 2), the Sparte-neutral
//!   rows of `mako_fristen::antwort` the LF side registers for the same
//!   Auftrag; GeLi Gas 3.0 holds no Sperrprozess.
//! - UTILMD 44022: no Festlegung quantifies the answer to a Stornierung, so the
//!   window is the operating convention `operator_window` names as such.
//! - INVOIC 31011 / 31010: the Zahlungsziel the invoice states in `SG8
//!   DTM+265`, Muss on both (INVOIC AHB 1.0b Kap. 3.1.5, S. 53 / Kap. 3.1.4,
//!   S. 45); an invoice without it is refused.
//!
//! The Sperrauftrag cases arrive Friday 23.10.2026, two days before summer
//! time ends, so a window counted in UTC or in the wrong offset is off by an
//! hour on Monday.

use std::sync::Arc;

use mako_engine::deadline::DeadlineStore as _;
use mako_engine::ids::{StreamId, TenantId};
use mako_engine::store_slatedb::SlateDbStore;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
use time::macros::datetime;

const GNB: &str = "9800357000005";
const LF: &str = "9800555000006";

/// Friday 2026-10-23, 12:00 MESZ.
const RECEIVED_AT: time::OffsetDateTime = datetime!(2026-10-23 10:00 UTC);

/// The skeleton of `pid` in the newest profile of `message` that carries it.
fn skeleton(message: edi_energy::MessageType, pid: u32) -> String {
    addressed_skeleton(message, pid, LF, GNB)
}

fn addressed_skeleton(
    message: edi_energy::MessageType,
    pid: u32,
    sender: &str,
    receiver: &str,
) -> String {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five digits");
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(message)
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .expect("a profile carries the PID");
    let af = profile.anwendungsfall(pid).expect("carried");
    let wire = profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: sender.to_owned(),
                receiver: receiver.to_owned(),
            },
        )
        .expect("skeleton");
    String::from_utf8(wire).expect("UTF-8")
}

/// `wire` with the segment starting `prefix` replaced by `segment`, or removed
/// when `segment` is empty.
fn replace_segment(wire: &str, prefix: &str, segment: &str) -> String {
    let at = wire
        .find(prefix)
        .unwrap_or_else(|| panic!("the skeleton has a {prefix}"));
    let end = at + wire[at..].find('\'').expect("segment terminator") + 1;
    format!("{}{segment}{}", &wire[..at], &wire[end..])
}

fn parse(wire: &str) -> edi_energy::AnyMessage {
    edi_energy::parse(wire.as_bytes()).unwrap_or_else(|e| panic!("parses: {e}\n{wire}"))
}

async fn dispatcher(reader: &str) -> (SlateDbStore, EdifactIngestDispatcher) {
    let store = SlateDbStore::open_in_memory().await.expect("store");
    let d = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(reader),
    );
    (store, d)
}

/// The one deadline labelled `label` that dispatching `msg` to `workflow`
/// registers.
async fn registered_due(
    msg: &edi_energy::AnyMessage,
    workflow: &str,
    pid: u32,
    label: &str,
) -> time::OffsetDateTime {
    let (store, d) = dispatcher(GNB).await;
    due_for(&store, &d, msg, workflow, pid, label).await
}

async fn due_for(
    store: &SlateDbStore,
    d: &EdifactIngestDispatcher,
    msg: &edi_energy::AnyMessage,
    workflow: &str,
    pid: u32,
    label: &str,
) -> time::OffsetDateTime {
    let outcome = d
        .dispatch(msg, workflow, pid, RECEIVED_AT)
        .await
        .expect("dispatched");
    let IngestOutcome::Spawned { process_id, .. } = outcome else {
        panic!("the {pid} spawns: {outcome:?}");
    };
    let deadlines = store
        .as_deadline_store()
        .for_stream(&StreamId::for_process(
            TenantId::from_tenant(GNB),
            &process_id,
        ))
        .await
        .expect("read deadlines");
    let labelled: Vec<_> = deadlines.iter().filter(|d| d.label() == label).collect();
    assert_eq!(labelled.len(), 1, "{deadlines:?}");
    labelled[0].due_at()
}

/// The GNB answers a Gas-Sperr- or Entsperrauftrag by the end of the next
/// Werktag — Monday 26.10.2026, MEZ — not ten Werktage later.
#[tokio::test]
async fn the_gnb_answers_a_sperrauftrag_by_the_next_werktag() {
    for pid in [17_115, 17_117] {
        let msg = parse(&skeleton(edi_energy::MessageType::Orders, pid));
        let due = registered_due(
            &msg,
            mako_geli_gas::sperrung_nb::WORKFLOW_NAME,
            pid,
            mako_geli_gas::GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL,
        )
        .await;
        assert_eq!(
            due,
            datetime!(2026-10-26 23:59:59.999_999_999 +01:00),
            "PID {pid}"
        );
        assert_eq!(
            Some(due),
            mako_fristen::antwort::antwort_deadline(pid, RECEIVED_AT),
            "PID {pid}: the row the LF side registers"
        );
    }
}

/// The answer to a Stornierung is an operating convention, and registered as
/// the one `operator_window` states — not a ten-Werktage window attributed to
/// BK7-24-01-009.
#[tokio::test]
async fn a_stornierungsanfrage_carries_the_operating_convention() {
    let msg = parse(&skeleton(edi_energy::MessageType::Utilmd, 44_022));
    let due = registered_due(
        &msg,
        mako_geli_gas::stornierung::WORKFLOW_NAME,
        44_022,
        mako_geli_gas::STORNIERUNG_RESPONSE_WINDOW_LABEL,
    )
    .await;
    let window = mako_fristen::antwort::operator_window(44_022, RECEIVED_AT);
    assert!(!window.is_regulatory, "no Festlegung quantifies it");
    assert_eq!(due, window.deadline);
}

/// An INVOIC's settlement window is the Zahlungsziel it states.
#[tokio::test]
async fn an_invoic_is_due_at_its_zahlungsziel() {
    for (pid, workflow, label) in [
        (
            31_011,
            "geli-gas-sperrprozesse-invoic",
            mako_geli_gas::SPERRPROZESSE_INVOIC_SETTLEMENT_LABEL,
        ),
        (
            31_010,
            "gabi-gas-invoic",
            mako_gabi_gas::INVOIC_SETTLEMENT_WINDOW_LABEL,
        ),
    ] {
        let wire = replace_segment(
            &skeleton(edi_energy::MessageType::Invoic, pid),
            "DTM+265:",
            "DTM+265:202612042300?+00:303'",
        );
        let due = registered_due(&parse(&wire), workflow, pid, label).await;
        assert_eq!(due, datetime!(2026-12-04 23:00 UTC), "PID {pid}");
    }
}

/// Every invoice family publishes the transport receipt as its process occurrence.
#[tokio::test]
async fn all_invoice_families_publish_the_original_receipt_instant() {
    use mako_engine::outbox::OutboxStore as _;
    let received = datetime!(2026-03-31 22:30 UTC);
    for (pid, workflow) in [
        (31_002, "gpke-abrechnung"),
        (31_003, "wim-invoic"),
        (31_010, "gabi-gas-invoic"),
        (31_011, "geli-gas-sperrprozesse-invoic"),
    ] {
        let wire = skeleton(edi_energy::MessageType::Invoic, pid);
        let (store, dispatcher) = dispatcher(GNB).await;
        let IngestOutcome::Spawned { process_id, .. } = dispatcher
            .dispatch(&parse(&wire), workflow, pid, received)
            .await
            .expect("invoice accepted")
        else {
            panic!("no invoice process for {pid}");
        };
        let messages = store.pending_now(100).await.unwrap();
        let event = messages
            .iter()
            .find(|msg| {
                msg.process_id == process_id && msg.message_type.as_ref() == "ProcessInitiated"
            })
            .unwrap_or_else(|| panic!("no invoice event for {pid}"));
        assert_eq!(event.occurred_at, Some(received), "{pid}");
        assert_eq!(event.payload["pid"], pid);
    }
}

#[tokio::test]
async fn suspension_invoice_correctness_notice_selects_the_disputed_original() {
    use mako_engine::outbox::OutboxStore as _;
    use mako_engine::process::{Process, RunOptions};
    use mako_engine::registry::ProcessRegistry as _;
    use mako_engine::types::MessageRef;
    use mako_geli_gas::GeliGasSperrprozesseInvoicWorkflow;
    use mako_invoic::InvoicCommand;
    use makod::ingest_dispatcher::rechnungsempfaenger_key;

    let pid = 31011;
    let (store, dispatcher) = dispatcher(LF).await;
    let number = "INV-77";
    let invoice = addressed_skeleton(edi_energy::MessageType::Invoic, pid, GNB, LF);
    let wire = invoice.replacen(&format!("DOK{pid}"), number, 1);
    for issuer in [GNB, "9800654000002"] {
        let msg = parse(&wire.replace(GNB, issuer));
        assert!(
            matches!(
                dispatcher
                    .dispatch(&msg, "geli-gas-sperrprozesse-invoic", pid, RECEIVED_AT)
                    .await
                    .unwrap(),
                IngestOutcome::Spawned { .. }
            ),
            "{pid} {issuer}"
        );
    }
    let originals = store
        .as_process_registry()
        .lookup_correlated(TenantId::from_tenant(LF), &rechnungsempfaenger_key(number))
        .await
        .unwrap();
    assert_eq!(originals.len(), 2);
    let mut disputed = None;
    for original in originals {
        let process = Process::<GeliGasSperrprozesseInvoicWorkflow, _>::from_identity(
            Arc::new(store.clone()),
            original,
        );
        if process
            .state()
            .await
            .unwrap()
            .data()
            .unwrap()
            .sender
            .as_str()
            == GNB
        {
            process
                .run(
                    InvoicCommand::DisputeInvoice {
                        message_ref: MessageRef::new("REM-77"),
                        reason: "Invoice amount disputed".into(),
                        antwort: None,
                    },
                    RunOptions::system(),
                )
                .await
                .unwrap();
            disputed = Some(process.process_id());
        }
    }
    let notice = addressed_skeleton(edi_energy::MessageType::Comdis, 29001, GNB, LF);
    let notice = notice.replacen("DOK29001", "NOTICE-77", 1);
    let notice = replace_segment(&notice, "DOC+", "DOC+380+INV-77'");
    let outcome = dispatcher
        .dispatch(&parse(&notice), "wim-invoic", 29001, RECEIVED_AT)
        .await
        .unwrap();
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if Some(process_id) == disputed),
        "{pid}: {outcome:?}"
    );
    let messages = store.pending_now(100).await.unwrap();
    assert!(
        messages
            .iter()
            .any(|message| Some(message.process_id) == disputed
                && message.payload["comdis_ref"] == "NOTICE-77"
                && message.payload["invoice_ref"] == number)
    );
}

/// A Strom COMDIS 29001 reaches the family of the invoice it answers: both
/// Strom billing families register the PID, so the router's name is not the owner.
#[tokio::test]
async fn a_strom_correctness_notice_reaches_the_family_of_the_invoice_it_answers() {
    use mako_engine::process::{Process, RunOptions};
    use mako_engine::registry::ProcessRegistry as _;
    use mako_engine::types::MessageRef;
    use mako_gpke::GpkeAbrechnungWorkflow;
    use mako_invoic::InvoicCommand;
    use mako_wim::WimInvoicWorkflow;
    use makod::ingest_dispatcher::rechnungsempfaenger_key;

    const ISSUER: &str = "9900357000004";
    const PAYER: &str = "9907317000007";
    let dispute = || InvoicCommand::DisputeInvoice {
        message_ref: MessageRef::new("REM-1"),
        reason: "Invoice amount disputed".into(),
        antwort: None,
    };
    for (pid, owner, router_name) in [
        (31_009, "wim-invoic", "gpke-abrechnung"),
        (31_001, "gpke-abrechnung", "wim-invoic"),
        (31_002, "gpke-abrechnung", "wim-invoic"),
    ] {
        let (store, dispatcher) = dispatcher(PAYER).await;
        let registry =
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: PAYER.into(),
                roles: vec!["LF".into()],
                agency: None,
                as4: None,
                primary: true,
            }])
            .expect("configured payer");
        let dispatcher = dispatcher.with_mp_id_registry(Arc::new(registry));
        let number = format!("INV-{pid}");
        let notice_for = |number: &str| {
            let wire = addressed_skeleton(edi_energy::MessageType::Comdis, 29001, ISSUER, PAYER);
            parse(&replace_segment(
                &wire,
                "DOC+",
                &format!("DOC+380+{number}'"),
            ))
        };
        let invoice = addressed_skeleton(edi_energy::MessageType::Invoic, pid, ISSUER, PAYER)
            .replacen(&format!("DOK{pid}"), &number, 1);
        let outcome = dispatcher
            .dispatch(&parse(&invoice), owner, pid, RECEIVED_AT)
            .await
            .unwrap();
        let IngestOutcome::Spawned { process_id, .. } = outcome else {
            panic!("{pid}: {outcome:?}");
        };
        let originals = store
            .as_process_registry()
            .lookup_correlated(
                TenantId::from_tenant(PAYER),
                &rechnungsempfaenger_key(&number),
            )
            .await
            .unwrap();
        let [original] = originals.as_slice() else {
            panic!("{pid}: {originals:?}");
        };
        assert_eq!(original.workflow_id.name.as_ref(), owner, "{pid}");
        let store_arc = Arc::new(store.clone());
        if owner == "wim-invoic" {
            Process::<WimInvoicWorkflow, _>::from_identity(store_arc, original.clone())
                .run(dispute(), RunOptions::system())
                .await
                .unwrap();
        } else {
            Process::<GpkeAbrechnungWorkflow, _>::from_identity(store_arc, original.clone())
                .run(dispute(), RunOptions::system())
                .await
                .unwrap();
        }
        let outcome = dispatcher
            .dispatch(&notice_for(&number), router_name, 29001, RECEIVED_AT)
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                IngestOutcome::Dispatched { process_id: reached, workflow_name }
                    if reached == process_id && workflow_name == owner
            ),
            "{pid}: {outcome:?}"
        );
        // A notice answering an invoice no process holds joins no family.
        let outcome = dispatcher
            .dispatch(&notice_for("INV-ABSENT"), router_name, 29001, RECEIVED_AT)
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    workflow_name: "invoice",
                    reason: "process_not_found",
                }
            ),
            "{pid}: {outcome:?}"
        );
    }
}

/// The dead letter of a held orphan names what the `Skipped` outcome names.
/// A 29001 answering an invoice no process holds belongs to no billing
/// family, so recording it under the PID router's claimant would tell the
/// person reviewing it that a family owns the notice. The registered router
/// name stays on the APERAK deadline, whose labels are per workflow.
#[tokio::test]
async fn a_held_orphan_notice_is_recorded_under_the_label_its_outcome_carries() {
    use mako_engine::outbox::OutboxStore as _;
    use makod::config::UnbekannterVorgang;

    const ISSUER: &str = "9900357000004";
    const PAYER: &str = "9907317000007";
    let registry = || {
        Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: PAYER.into(),
                roles: vec!["LF".into()],
                agency: None,
                as4: None,
                primary: true,
            }])
            .expect("configured payer"),
        )
    };
    let notice = parse(&addressed_skeleton(
        edi_energy::MessageType::Comdis,
        29001,
        ISSUER,
        PAYER,
    ));
    for router_name in ["gpke-abrechnung", "wim-invoic"] {
        let (store, d) = dispatcher(PAYER).await;
        let held = d
            .with_mp_id_registry(registry())
            .with_unbekannter_vorgang(UnbekannterVorgang::ZurPruefung);
        let outcome = held
            .dispatch(&notice, router_name, 29001, RECEIVED_AT)
            .await
            .unwrap();
        let IngestOutcome::Skipped {
            workflow_name: label,
            reason: "process_not_found",
        } = outcome
        else {
            panic!("{router_name}: {outcome:?}");
        };
        assert_eq!(label, "invoice");
        let letters = store.list_dead_letters(10).await.expect("dead letters");
        let [letter] = letters.as_slice() else {
            panic!("{router_name}: {letters:?}");
        };
        assert!(
            letter
                .reason_detail
                .contains(&format!("routed to workflow {label} ")),
            "{router_name}: {}",
            letter.reason_detail
        );
        assert!(
            !letter.reason_detail.contains(router_name),
            "{router_name}: {}",
            letter.reason_detail
        );

        // Answered with Z33 instead, the APERAK deadline is filed under the
        // registered workflow.
        let (store, d) = dispatcher(PAYER).await;
        let answering = d.with_mp_id_registry(registry());
        answering
            .dispatch(&notice, router_name, 29001, RECEIVED_AT)
            .await
            .unwrap();
        let pending = store.pending_now(100).await.unwrap();
        let [aperak] = pending
            .iter()
            .filter(|m| m.message_type.as_ref() == "APERAK")
            .collect::<Vec<_>>()[..]
        else {
            panic!("{router_name}: {pending:?}");
        };
        let deadlines = store
            .as_deadline_store()
            .for_stream(&aperak.stream_id)
            .await
            .expect("read deadlines");
        let [deadline] = deadlines.as_slice() else {
            panic!("{router_name}: {deadlines:?}");
        };
        assert_eq!(deadline.workflow_id().name.as_ref(), router_name);
        assert!(store.list_dead_letters(10).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn gabi_invoices_do_not_open_a_comdis_round() {
    use mako_engine::outbox::OutboxStore as _;
    for pid in [31007, 31008, 31010] {
        let (store, dispatcher) = dispatcher(GNB).await;
        let msg = parse(&skeleton(edi_energy::MessageType::Invoic, pid));
        assert!(matches!(
            dispatcher
                .dispatch(&msg, "gabi-gas-invoic", pid, RECEIVED_AT)
                .await
                .unwrap(),
            IngestOutcome::Spawned { .. }
        ));
        let wire = skeleton(edi_energy::MessageType::Comdis, 29001);
        let notice = parse(&replace_segment(
            &wire,
            "DOC+",
            &format!("DOC+380+DOK{pid}'"),
        ));
        let result = dispatcher
            .dispatch(&notice, "geli-gas-sperrprozesse-invoic", 29001, RECEIVED_AT)
            .await
            .unwrap();
        assert_eq!(
            result.coverage_gap(),
            Some(("gabi-gas-invoic", "invoice_has_no_correctness_round"))
        );
        assert!(
            store
                .pending_now(100)
                .await
                .unwrap()
                .iter()
                .all(|message| message.payload.get("comdis_ref").is_none())
        );
    }
}

/// Without its Fälligkeitsdatum the window cannot be set: the invoice is
/// refused, never given a Werktage count nobody stated.
#[tokio::test]
async fn an_invoic_without_its_zahlungsziel_is_refused() {
    for (pid, workflow) in [
        (31_001, "gpke-abrechnung"),
        (31_002, "gpke-abrechnung"),
        (31_005, "gpke-abrechnung"),
        (31_006, "gpke-abrechnung"),
        (31_003, "wim-invoic"),
        (31_004, "wim-invoic"),
        (31_009, "wim-invoic"),
        (31_007, "gabi-gas-invoic"),
        (31_008, "gabi-gas-invoic"),
        (31_011, "geli-gas-sperrprozesse-invoic"),
        (31_010, "gabi-gas-invoic"),
    ] {
        let wire = replace_segment(
            &skeleton(edi_energy::MessageType::Invoic, pid),
            "DTM+265:",
            "",
        );
        let (_store, d) = dispatcher(GNB).await;
        let refused = d.dispatch(&parse(&wire), workflow, pid, RECEIVED_AT).await;
        assert!(
            matches!(refused, Err(ref e) if e.to_string().contains("DTM+265")),
            "PID {pid}: {refused:?}"
        );
    }
}

#[tokio::test]
async fn the_addressed_31009_payer_selects_the_berlin_cutoff() {
    let own = "9900357000004";
    let wire = replace_segment(
        &super::support::profile_wire(
            edi_energy::MessageType::Invoic,
            31_009,
            "4012345000023",
            own,
        ),
        "DTM+265:",
        "DTM+265:202612062300?+00:303'",
    );
    let msg = parse(&wire);
    let (store, d) = dispatcher(GNB).await;
    let unknown = d.dispatch(&msg, "wim-invoic", 31_009, RECEIVED_AT).await;
    assert!(
        matches!(unknown, Err(ref error) if error.to_string().contains("NAD+MR")),
        "{unknown:?}"
    );
    drop(store);
    for (role, due) in [
        ("NB", datetime!(2026-12-01 23:59:59.999_999_999 +01:00)),
        ("LF", datetime!(2026-12-06 23:00 UTC)),
    ] {
        let (store, d) = dispatcher(GNB).await;
        let registry =
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: own.into(),
                roles: vec![role.into()],
                agency: None,
                as4: None,
                primary: true,
            }])
            .expect("configured payer");
        let d = d.with_mp_id_registry(Arc::new(registry));
        assert_eq!(
            due_for(
                &store,
                &d,
                &msg,
                "wim-invoic",
                31_009,
                mako_wim::INVOIC_SETTLEMENT_WINDOW_LABEL
            )
            .await,
            due,
            "{role}"
        );
    }
}
