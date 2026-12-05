//! Invoice replies select the original by direction, both market parties and document number.

use mako_engine::process::RunOptions;
use std::sync::Arc;

use edi_energy::AnyMessage;
use mako_engine::event_store::CorrelationEntry;
use mako_engine::{
    ids::{ProcessId, TenantId},
    process::Process,
    store_slatedb::SlateDbStore,
    types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
};
use mako_invoic::InvoicCommand;
use mako_invoic::{InvoicFamily, InvoicWorkflow};
use mako_wim::invoic::WimInvoic;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004"; // UNB recipient (our own party) in the fixture
const INVOICE_REF: &str = "REF001"; // the Rechnungsnummer the REMADV names in DOC DE1004

/// REMADV AHB 1.0a, positive single-invoice payment advice (33001).
const REMADV_33001: &str = "UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+REMADV:D:05A:UN:2.9e'\
BGM+481+ADVICE01'\
DTM+137:202609302200?+00:303'\
RFF+Z13:33001'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::293'\
CUX+2:EUR:11'\
DOC+380+REF001'\
MOA+9:1000'\
MOA+12:1000'\
DTM+137:202609302200?+00:303'\
UNS+S'\
MOA+12:1000'\
UNT+14+1'\
UNZ+1+1'";

/// Build an in-memory dispatcher for the own-party tenant.
async fn make_dispatcher() -> (SlateDbStore, TenantId, EdifactIngestDispatcher) {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    );
    (store, tenant, dispatcher)
}

async fn issue<F: InvoicFamily>(
    pid: u32,
    store: &SlateDbStore,
    tenant: TenantId,
    payer: &str,
    invoice_ref: &str,
) -> ProcessId {
    let workflow_id = WorkflowId::new(F::WORKFLOW_NAME, "FV2026-10-01");
    let process = Process::<InvoicWorkflow<F>, Arc<SlateDbStore>>::new(
        Arc::new(store.clone()),
        tenant,
        workflow_id,
    );
    let process_id = process.process_id();
    process
        .run(
            InvoicCommand::SendInvoic {
                pid: Pruefidentifikator::new(pid).unwrap(),
                sender: MarktpartnerCode::new(OWN_MP),
                recipient: MarktpartnerCode::new(payer),
                issued_wim: (pid == 31009).then_some(mako_invoic::WimInvoiceTerms {
                    issued_dtm: "202606010000+00".into(),
                    payer_role: mako_invoic::WimPayer::Nb,
                    technology_change: false,
                    due_date: time::macros::date!(2025 - 02 - 01),
                    amount_due: 100.into(),
                }),
                document_date: "20250101".into(),
                invoice_ref: MessageRef::new(invoice_ref),
                nachricht: "UNH+1+INVOIC:D:06A:UN:2.8e'UNT+2+1'".to_owned(),
            },
            RunOptions::system().correlations(&[CorrelationEntry {
                tenant_id: tenant,
                tag: makod::ingest_dispatcher::issued_invoice_key(OWN_MP, payer, invoice_ref),
                process_id,
                identity: process.identity(),
            }]),
        )
        .await
        .expect("SendInvoic");
    process_id
}

#[tokio::test]
async fn remadv_routes_to_wim_invoic_despite_wrong_static_resolution() {
    let (store, tenant, dispatcher) = make_dispatcher().await;
    let addressed = issue::<WimInvoic>(31009, &store, tenant, "4012345000023", INVOICE_REF).await;
    let other = issue::<WimInvoic>(31009, &store, tenant, "9900012345674", INVOICE_REF).await;
    assert_ne!(addressed, other);

    let msg = edi_energy::parse(REMADV_33001.as_bytes()).expect("parse REMADV 33001");
    assert!(matches!(msg, AnyMessage::Remadv(_)), "fixture is a REMADV");

    // Dispatch with the WRONG statically-resolved family (last-write-wins could
    // have picked gpke-abrechnung for the Strom-shared REMADV PID).
    let outcome = dispatcher
        .dispatch(
            &msg,
            "gpke-abrechnung",
            33001,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");

    match outcome {
        IngestOutcome::Dispatched {
            workflow_name,
            process_id,
        } => {
            assert_eq!(workflow_name, "wim-invoic");
            assert_eq!(process_id, addressed);
        }
        other => panic!("expected Dispatched to wim-invoic, got {other:?}"),
    }
}

#[tokio::test]
async fn the_issuer_of_a_31011_receives_payment_advice_on_its_own_process() {
    use mako_geli_gas::invoic::GeliGasSperrprozesseInvoic;
    let (store, tenant, dispatcher) = make_dispatcher().await;
    let original =
        issue::<GeliGasSperrprozesseInvoic>(31011, &store, tenant, "4012345000023", INVOICE_REF)
            .await;
    let msg = edi_energy::parse(REMADV_33001.as_bytes()).unwrap();
    let result = dispatcher
        .dispatch(
            &msg,
            "gpke-abrechnung",
            33001,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(result, IngestOutcome::Dispatched { workflow_name: "geli-gas-sperrprozesse-invoic", process_id } if process_id == original),
        "{result:?}"
    );
}

#[tokio::test]
async fn orphan_remadv_is_skipped_not_misrouted() {
    let (_store, _tenant, dispatcher) = make_dispatcher().await;
    // No process registered under REF001 → no correlated owner.

    let msg = edi_energy::parse(REMADV_33001.as_bytes()).expect("parse REMADV 33001");
    let outcome = dispatcher
        .dispatch(
            &msg,
            "gpke-abrechnung",
            33001,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");

    // The static route stands (gpke-abrechnung); with no open GPKE process the
    // REMADV is Skipped — never spawned into the wrong family, never mis-booked.
    assert!(
        matches!(outcome, IngestOutcome::Skipped { .. }),
        "an orphan REMADV must be Skipped, got {outcome:?}"
    );
}

#[tokio::test]
async fn a_wrong_party_or_second_document_cannot_settle_the_addressed_invoice() {
    let (store, tenant, dispatcher) = make_dispatcher().await;
    let original = issue::<WimInvoic>(31009, &store, tenant, "4012345000023", INVOICE_REF).await;
    let sibling = issue::<WimInvoic>(31009, &store, tenant, "4012345000023", "REF002").await;
    for (wire, batch) in [
        (
            REMADV_33001.replace("4012345000023", "4012345000092"),
            false,
        ),
        (
            REMADV_33001.replace("9900357000004", "9900012345674"),
            false,
        ),
        (
            REMADV_33001
                .replace(
                    "UNS+S",
                    "DOC+380+REF002'MOA+9:1000'MOA+12:1000'DTM+137:202609302200?+00:303'UNS+S",
                )
                .replace("UNS+S'MOA+12:1000", "UNS+S'MOA+12:2000")
                .replace("UNT+14", "UNT+18"),
            true,
        ),
    ] {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(&msg, "wim-invoic", 33001, time::OffsetDateTime::now_utc())
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Skipped { .. }),
            "{outcome:?}"
        );
        if batch {
            assert_eq!(
                outcome.coverage_gap(),
                Some(("invoice", "multiple_invoice_documents"))
            );
        }
    }

    for (number, advice, expected) in [
        (INVOICE_REF, "ADVICE01", original),
        ("REF002", "ADVICE02", sibling),
    ] {
        let wire = REMADV_33001
            .replace(INVOICE_REF, number)
            .replace("ADVICE01", advice);
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(&msg, "wim-invoic", 33001, time::OffsetDateTime::now_utc())
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == expected),
            "{outcome:?}"
        );
    }
}
