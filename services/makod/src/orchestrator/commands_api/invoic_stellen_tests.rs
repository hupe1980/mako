//! The INVOIC-issuing commands start their process and send the invoice.
//!
//! Each command builds the INVOIC from its `rechnung`, validates it, and spawns
//! the issuing process in the write that records `InvoicSent` and enqueues the
//! message. A second command for the same `invoice_ref` is the same invoice and
//! reaches the same process.

use std::sync::Arc;

use axum::{Router, extract::Path, response::IntoResponse as _, routing::get};
use mako_engine::outbox::OutboxStore as _;
use secrecy::SecretString;

use super::*;
use crate::orchestrator::invoic_ausgang::fixtures::{
    LF, NB, abschlagsrechnung, mmm_selbst_ausgestellt, nn_rechnung, stornorechnung,
};
use mako_markt::marktd_client::MarktdClient;

/// A stand-in marktd recording every partner as an extractable E-Rechnung
/// partner with Zustimmung, so the § 14 UStG check admits the INVOIC.
async fn marktd() -> MarktdClient {
    let app = Router::new().route(
        "/api/v1/partners/{mp_id}",
        get(|Path(mp_id): Path<String>| async move {
            axum::Json(serde_json::json!({
                "mp_id": mp_id, "edi_zustimmung": true, "edi_extrahierbar": true,
            }))
            .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stand-in marktd");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    MarktdClient::new(
        format!("http://{addr}"),
        SecretString::from("test-key"),
        reqwest::Client::new(),
    )
}

pub(super) const MSB: &str = "9900555000005";

pub(super) fn invoice_parties() -> Arc<crate::party_registry::MpIdRegistry> {
    let parties = [(NB, "NB"), (MSB, "MSB"), ("9807317000007", "GMSB")].map(|(id, role)| {
        crate::core::config::PartyConfig {
            mp_id: id.into(),
            roles: vec![role.into()],
            primary: role == "NB",
            agency: None,
            as4: None,
        }
    });
    Arc::new(crate::party_registry::MpIdRegistry::from_config(&parties).unwrap())
}

pub(super) async fn nb_state() -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    CommandsApiState {
        tenant_id: mako_engine::ids::TenantId::from_tenant(NB),
        tenant: "stadtwerke-test".to_owned(),
        parties: invoice_parties(),
        configured_marktrollen: vec!["NB".into(), "MSB".into()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            mako_engine::ids::TenantId::from_tenant(NB),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: Some(Arc::new(marktd().await)),
    }
}

/// The payload `netzbilanzd` sends for `rechnung`.
fn payload(rechnung: &rubo4e::current::Rechnung) -> serde_json::Value {
    serde_json::json!({
        "invoice_ref":      rechnung.rechnungsnummer,
        "sender_mp_id":     NB,
        "recipient_mp_id":  LF,
        "msb_mp_id":        NB,
        "nb_mp_id":         LF,
        "zugehoeriges_dokument": "MSCONSLS0001",
        "preise_mp_id":     NB,
        "rechnung":         rechnung,
    })
}

async fn outbox(
    state: &CommandsApiState,
    message_type: &str,
) -> Vec<mako_engine::outbox::OutboxMessage> {
    state
        .store
        .pending_now(1_000)
        .await
        .expect("read outbox")
        .into_iter()
        .filter(|m| m.message_type.as_ref() == message_type)
        .collect()
}

/// Render an outbox entry as makod sends it and parse and validate the
/// interchange against its own AHB column.
fn wire_valid(
    state: &CommandsApiState,
    msg: &mako_engine::outbox::OutboxMessage,
    sender: &str,
) -> String {
    let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(msg, &state.parties)
        .unwrap_or_else(|e| panic!("INVOIC renders: {e}"));
    assert_eq!(&*rendered.sender_mp_id, sender);
    assert_eq!(&*rendered.receiver_mp_id, LF);
    let wire = String::from_utf8_lossy(&rendered.bytes).into_owned();
    edi_energy::EdiEnergyMessage::validate(&edi_energy::parse(wire.as_bytes()).expect("parse"))
        .expect("validate")
        .into_error_result()
        .unwrap_or_else(|e| panic!("must be AHB-conformant: {e:#?}\n{wire}"));
    wire
}

/// `invoic.nne.stellen` (31002) spawns the `gpke-abrechnung`
/// process, which leaves exactly one INVOIC outbox entry whose interchange
/// parses and validates; the same `invoice_ref` again does not spawn a second
/// process and sends no second INVOIC.
#[tokio::test]
async fn invoic_nne_stellen_spawns_once_and_sends_one_valid_invoic() {
    let state = nb_state().await;
    let p = payload(&nn_rechnung());
    let first = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne.stellen",
        &p,
    )
    .await;
    let Ok(DispatchOutcome::Spawned { process_id }) = first else {
        panic!("expected a spawn, got {first:?}");
    };
    let sent = outbox(&state, "INVOIC").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    let wire = wire_valid(&state, &sent[0], NB);
    assert!(wire.contains("RFF+Z13:31002'"), "{wire}");
    assert!(wire.contains("MOA+203:80'"), "{wire}");

    let again = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne.stellen",
        &p,
    )
    .await;
    match again {
        Err(DispatchError::DuplicateInvoice {
            process_id: existing,
            invoice_ref,
        }) => {
            assert_eq!(existing, process_id);
            assert_eq!(invoice_ref, "NNE-2026-0001");
        }
        other => panic!("expected the first process, got {other:?}"),
    }
    assert_eq!(outbox(&state, "INVOIC").await.len(), 1, "no second INVOIC");
}

#[tokio::test]
async fn the_same_number_can_be_issued_to_two_payers_and_selected_by_process() {
    let state = nb_state().await;
    let mut command = payload(&nn_rechnung());
    let mut issued = Vec::new();
    for payer in [LF, "9900089000001"] {
        command["recipient_mp_id"] = payer.into();
        let result = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "invoic.nne.stellen",
            &command,
        )
        .await;
        let Ok(DispatchOutcome::Spawned { process_id }) = result else {
            panic!("{result:?}");
        };
        issued.push(process_id);
    }
    assert_ne!(issued[0], issued[1]);
    let key = crate::ingest_dispatcher::rechnungssteller_key("NNE-2026-0001");
    assert!(matches!(
        decision_identity(&state, &key, "gpke-abrechnung", &command).await,
        Err(DispatchError::AmbiguousProcess { .. })
    ));
    for process_id in issued {
        let selection = serde_json::json!({ "process_id": process_id });
        assert_eq!(
            decision_identity(&state, &key, "gpke-abrechnung", &selection)
                .await
                .unwrap()
                .process_id,
            process_id
        );
        assert!(
            decision_identity(&state, &key, "wim-invoic", &selection)
                .await
                .is_err()
        );
    }
    assert_eq!(outbox(&state, "INVOIC").await.len(), 2);
}

/// `invoic.nne-abschlag.stellen` (31001): the Abschlagsrechnung spawns and sends a valid INVOIC.
#[tokio::test]
async fn invoic_nne_abschlag_stellen_spawns_and_sends_a_valid_invoic() {
    let state = nb_state().await;
    let mut p = payload(&abschlagsrechnung());
    // The 31001 column has no Lieferschein and no Preise des Netzbetreibers.
    p.as_object_mut().map(|o| {
        o.remove("zugehoeriges_dokument");
        o.remove("preise_mp_id")
    });
    let r = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne-abschlag.stellen",
        &p,
    )
    .await;
    assert!(matches!(r, Ok(DispatchOutcome::Spawned { .. })), "{r:?}");
    let sent = outbox(&state, "INVOIC").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    let wire = wire_valid(&state, &sent[0], NB);
    assert!(wire.contains("RFF+Z13:31001'"), "{wire}");
}

/// `invoic.mmm.stellen` sends the NB's selbst ausgestellte Rechnung — the
/// Mehrmenge — as 31006 (`BGM+389`), the Mindermenge as 31005: „… 31005 …
/// zur Abrechnung der Mindermenge und … 31006 … zur Abrechnung der
/// Mehrmenge" (INVOIC AHB 1.0b Kap. 3, S. 5).
#[tokio::test]
async fn invoic_mmm_stellen_sends_a_mehrmenge_as_31006() {
    let state = nb_state().await;
    let mut p = payload(&mmm_selbst_ausgestellt());
    p.as_object_mut().map(|o| {
        o.remove("zugehoeriges_dokument");
        o.remove("preise_mp_id")
    });
    let r = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.mmm.stellen",
        &p,
    )
    .await;
    assert!(matches!(r, Ok(DispatchOutcome::Spawned { .. })), "{r:?}");
    let sent = outbox(&state, "INVOIC").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    let wire = wire_valid(&state, &sent[0], NB);
    assert!(wire.contains("BGM+389+MMS-2026-0001+9'"), "{wire}");
    assert!(wire.contains("RFF+Z13:31006'"), "{wire}");
}

/// A Stornorechnung goes out as 31004 — `BGM+457`, `RFF+OI` — whichever
/// door it came through, under the workflow that owns the PID.
#[tokio::test]
async fn a_storno_through_invoic_nne_stellen_goes_out_as_31004() {
    let state = nb_state().await;
    let original = nn_rechnung();
    let mut p = payload(&stornorechnung(&original));
    p["original_rechnungsdatum"] = "2026-02-15T00:00:00Z".into();
    let r = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne.stellen",
        &p,
    )
    .await;
    let Ok(DispatchOutcome::Spawned { process_id }) = r else {
        panic!("expected a spawn, got {r:?}");
    };
    let sent = outbox(&state, "INVOIC").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    let wire = wire_valid(&state, &sent[0], NB);
    assert!(wire.contains("BGM+457+STO-2026-0001+9'"), "{wire}");
    assert!(wire.contains("RFF+Z13:31004'"), "{wire}");
    let ids = state
        .store
        .as_process_registry()
        .lookup_correlated(
            state.tenant_id,
            &crate::ingest_dispatcher::rechnungssteller_key("STO-2026-0001"),
        )
        .await
        .expect("lookup");
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].process_id, process_id);
    assert_eq!(
        ids[0].workflow_id.name.as_ref(),
        mako_wim::invoic::WORKFLOW_NAME
    );
}

#[tokio::test]
async fn only_the_configured_strom_msb_can_issue_31009() {
    let state = nb_state().await;
    for sender in [Some(NB), Some("9807317000007"), Some(LF), None] {
        let mut command = payload(&nn_rechnung());
        command["msb_mp_id"] = MSB.into();
        command["sender_mp_id"] = sender.into();
        let result = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.msb-rechnung.stellen",
            &command,
        )
        .await;
        assert!(
            matches!(result, Err(DispatchError::InvalidPayload(_))),
            "{result:?}"
        );
    }
    for sector in [Some(rubo4e::current::Sparte::Gas), None] {
        let mut invoice = nn_rechnung();
        invoice.sparte = sector;
        let mut command = payload(&invoice);
        command["sender_mp_id"] = MSB.into();
        let result = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.msb-rechnung.stellen",
            &command,
        )
        .await;
        assert!(
            matches!(result, Err(DispatchError::InvalidPayload(_))),
            "{result:?}"
        );
    }
    assert!(outbox(&state, "INVOIC").await.is_empty());
}

/// No issuing command answers `process_not_found` for a new
/// `invoice_ref`. Each reaches the builder: the 31002-shaped Rechnung is a
/// spawn under its own column or a refusal naming the places the other
/// columns require.
#[tokio::test]
async fn no_issuing_command_answers_process_not_found() {
    for command in [
        "invoic.nne-abschlag.stellen",
        "invoic.nne.stellen",
        "invoic.mmm.stellen",
        "wim.msb-rechnung.stellen",
        "invoic.sonstige-leistung.stellen",
    ] {
        let state = nb_state().await;
        let mut command_payload = payload(&nn_rechnung());
        if command == "wim.msb-rechnung.stellen" {
            command_payload["sender_mp_id"] = MSB.into();
        }
        let r = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            command,
            &command_payload,
        )
        .await;
        assert!(
            matches!(
                r,
                Ok(DispatchOutcome::Spawned { .. })
                    | Err(DispatchError::InvoicNichtDarstellbar { .. })
            ),
            "{command}: {r:?}"
        );
    }
}

/// A Rechnung the AHB refuses is refused to the caller with its
/// places, and nothing is spawned or sent.
#[tokio::test]
async fn an_invalid_rechnung_is_refused_and_nothing_is_sent() {
    let state = nb_state().await;
    let r = rubo4e::current::Rechnung {
        marktlokation: None,
        ..nn_rechnung()
    };
    match dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne.stellen",
        &payload(&r),
    )
    .await
    {
        Err(DispatchError::InvoicNichtDarstellbar { places, .. }) => {
            assert!(places.contains(&"00029".to_owned()), "{places:?}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(outbox(&state, "INVOIC").await.is_empty());
    let ids = state
        .store
        .as_process_registry()
        .lookup_correlated(
            state.tenant_id,
            &crate::ingest_dispatcher::rechnungssteller_key("NNE-2026-0001"),
        )
        .await
        .expect("lookup");
    assert!(ids.is_empty(), "{ids:?}");
}

/// The process is found by `invoice_ref` and the REMADV answers the printed
/// Rechnungsnummer, so the two must be one value.
#[tokio::test]
async fn an_invoice_ref_that_is_not_the_rechnungsnummer_is_refused() {
    let state = nb_state().await;
    let mut p = payload(&nn_rechnung());
    p["invoice_ref"] = "SOMETHING-ELSE".into();
    let r = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "invoic.nne.stellen",
        &p,
    )
    .await;
    assert!(matches!(r, Err(DispatchError::InvalidPayload(_))), "{r:?}");
}

/// An NB that is also the LF's makod sends its Netznutzungsrechnung to its own
/// LF. The two sides of the invoice are two processes: the delivered copy opens
/// the LF's own `gpke-abrechnung` and leaves the NB's invoicer process as it was,
/// though both carry the same document number. Each records the role it acts
/// in — the command's, and the role of the own MP-ID the copy is addressed to —
/// which is what a Cedar policy keeps the two apart by.
#[tokio::test]
async fn an_invoice_to_the_own_lf_opens_the_payers_process_beside_the_invoicers() {
    let state = nb_state().await;
    let Ok(DispatchOutcome::Spawned {
        process_id: steller,
    }) = super::in_rolle(
        "NB",
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "invoic.nne.stellen",
            &payload(&nn_rechnung()),
        ),
    )
    .await
    else {
        panic!("the NB's invoice spawns");
    };
    let sent = outbox(&state, "INVOIC").await;
    let wire = wire_valid(&state, &sent[0], NB);
    let msg = edi_energy::parse(wire.as_bytes()).expect("parses");

    let parteien = crate::party_registry::MpIdRegistry::from_config(&[
        crate::core::config::PartyConfig {
            mp_id: NB.to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        crate::core::config::PartyConfig {
            mp_id: LF.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("NB and LF, one code each");
    let dispatcher = crate::ingest_dispatcher::EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.store.as_snapshot_store(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(Arc::new(parteien));
    let outcome = dispatcher
        .dispatch(
            &msg,
            "gpke-abrechnung",
            31002,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("the own LF receives it");
    assert!(
        matches!(
            outcome,
            crate::ingest_dispatcher::IngestOutcome::Spawned { .. }
        ),
        "{outcome:?}"
    );

    let registry = state.store.as_process_registry();
    let empfaenger = registry
        .lookup_correlated(
            state.tenant_id,
            &crate::ingest_dispatcher::rechnungsempfaenger_key("NNE-2026-0001"),
        )
        .await
        .expect("lookup");
    assert_eq!(empfaenger.len(), 1, "{empfaenger:?}");
    assert_ne!(
        empfaenger[0].process_id, steller,
        "two sides, two processes"
    );
    assert_eq!(empfaenger[0].rolle.as_deref(), Some("LF"));
    let steller_side = registry
        .lookup_correlated(
            state.tenant_id,
            &crate::ingest_dispatcher::rechnungssteller_key("NNE-2026-0001"),
        )
        .await
        .expect("lookup");
    assert_eq!(steller_side.len(), 1);
    assert_eq!(steller_side[0].process_id, steller);
    assert_eq!(steller_side[0].rolle.as_deref(), Some("NB"));
}

async fn refused_invoice() -> (CommandsApiState, rubo4e::current::Rechnung) {
    use mako_engine::{
        process::RunOptions,
        types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
    };
    let state = nb_state().await;
    let mut invoice = crate::orchestrator::invoic_ausgang::fixtures::msb_rechnung();
    let due_date = mako_fristen::heute() + time::Duration::days(30);
    let midnight = mako_fristen::berlin_midnight(due_date).to_offset(time::UtcOffset::UTC);
    invoice.faelligkeitsdatum = Some(midnight);
    let mut command = payload(&invoice);
    command.as_object_mut().unwrap().remove("preise_mp_id");
    command
        .as_object_mut()
        .unwrap()
        .remove("zugehoeriges_dokument");
    command["sender_mp_id"] = MSB.into();
    command["payer_role"] = "NB".into();
    command["rechnungstyp"] = "MSB".into();
    let issue = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.msb-rechnung.stellen",
        &command,
    )
    .await;
    assert!(
        matches!(issue, Ok(DispatchOutcome::Spawned { .. })),
        "{issue:?}"
    );
    let sent = outbox(&state, "INVOIC").await;
    assert_eq!(sent.len(), 1);
    let wire = wire_valid(&state, &sent[0], MSB);
    assert!(wire.contains("RFF+Z13:31009'"), "{wire}");
    let wire_due = crate::orchestrator::invoic_ausgang::dtm303(midnight).replace('+', "?+");
    assert!(wire.contains(&format!("DTM+265:{wire_due}:303'")), "{wire}");
    let invoice_ref = invoice.rechnungsnummer.clone().unwrap();
    let key = crate::ingest_dispatcher::rechnungssteller_key(&invoice_ref);
    let id = find_identity(&state, &key, mako_wim::invoic::WORKFLOW_NAME)
        .await
        .unwrap();
    let process = mako_engine::process::Process::<WimInvoicWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        id,
    );
    let mako_invoic::InvoicState::InvoicSent(data) = process.state().await.unwrap() else {
        panic!("issued invoice must retain its terms");
    };
    assert_eq!(data.issued_wim.unwrap().due_date, due_date);
    process
        .run(
            InvoicCommand::ReceiveRemadv {
                pid: Pruefidentifikator::new(33003).unwrap(),
                remadv_ref: MessageRef::new("REM-1"),
                invoice_ref: MessageRef::new(invoice_ref.as_str()),
                sender: MarktpartnerCode::new(LF),
                recipient: MarktpartnerCode::new(MSB),
            },
            RunOptions::system(),
        )
        .await
        .unwrap();
    (state, invoice)
}

/// fristen-and-deadlines/SR-032 — the deadline is discharged by the original issuer's validated COMDIS.
#[tokio::test]
async fn correctness_notice_uses_the_retained_invoice_and_refuses_invalid_input() {
    let (state, invoice) = refused_invoice().await;
    let invoice_ref = invoice.rechnungsnummer.unwrap();
    let mut request = serde_json::json!({"invoice_ref": invoice_ref, "reason":"The agreed price applies.", "contact":"Messwesen", "contact_comm":"invalid"});
    let name = "wim.mitteilung-rechnung-korrekt";
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            name,
            &request
        )
        .await
        .is_err()
    );
    assert!(outbox(&state, "COMDIS").await.is_empty());
    request["contact_comm"] = "messwesen@example.org".into();
    let answer = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        name,
        &request,
    )
    .await;
    assert!(
        matches!(answer, Ok(DispatchOutcome::Dispatched { .. })),
        "{answer:?}"
    );
    let entries = outbox(&state, "COMDIS").await;
    assert_eq!(entries.len(), 1);
    let wire = wire_valid(&state, &entries[0], MSB);
    for segment in [
        "RFF+Z13:29001'",
        "DOC+380+MSB-2026-0001'",
        "MOA+9:3.69'",
        "AJT+A99+E_0567'",
        "FTX+ACB+++The agreed price applies.'",
    ] {
        assert!(wire.contains(segment), "{segment}: {wire}");
    }
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            name,
            &request
        )
        .await
        .is_err()
    );
    assert_eq!(outbox(&state, "COMDIS").await.len(), 1);
}

/// A validated reversal closes the original deadline in the same write as its 31004.
#[tokio::test]
async fn accepting_a_refusal_sends_one_cancellation_and_discharges_the_original() {
    let (state, original) = refused_invoice().await;
    let mut reversal = stornorechnung(&original);
    let cancel = |r: &rubo4e::current::Rechnung| {
        let mut p = payload(r);
        p.as_object_mut().unwrap().remove("preise_mp_id");
        p.as_object_mut().unwrap().remove("zugehoeriges_dokument");
        p["original_rechnungsdatum"] = original
            .rechnungsdatum
            .unwrap()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
            .into();
        p["sender_mp_id"] = MSB.into();
        p["payer_role"] = "NB".into();
        p["rechnungstyp"] = "MSB".into();
        p
    };
    let dispatch = async |p: serde_json::Value| {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.msb-rechnung.stellen",
            &p,
        )
        .await
    };
    let mut wrong_date = cancel(&reversal);
    wrong_date["original_rechnungsdatum"] = "2020-01-01T00:00:00Z".into();
    assert!(dispatch(wrong_date).await.is_err());
    let amount = reversal.zu_zahlen.clone();
    reversal.zu_zahlen = original.zu_zahlen.clone();
    assert!(dispatch(cancel(&reversal)).await.is_err());
    reversal.zu_zahlen = amount;
    let outcome = dispatch(cancel(&reversal)).await;
    assert!(
        matches!(outcome, Ok(DispatchOutcome::Dispatched { .. })),
        "{outcome:?}"
    );
    assert!(dispatch(cancel(&reversal)).await.is_err());
    let original_key = crate::ingest_dispatcher::rechnungssteller_key(
        original.rechnungsnummer.as_deref().unwrap(),
    );
    let id = find_identity(&state, &original_key, mako_wim::invoic::WORKFLOW_NAME)
        .await
        .unwrap();
    let process = mako_engine::process::Process::<WimInvoicWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        id,
    );
    assert_eq!(process.state().await.unwrap().label(), "Cancelled");
    assert!(outbox(&state, "COMDIS").await.is_empty());
    let messages = outbox(&state, "INVOIC").await;
    assert_eq!(messages.len(), 2);
    assert!(
        messages
            .iter()
            .any(|entry| wire_valid(&state, entry, MSB).contains("RFF+OI:MSB-2026-0001'"))
    );
}
