//! The INVOIC settle/dispute state machine, tested once.
//!
//! What each family chooses — its PIDs, its two role capabilities, its deadline
//! label — is tested in that family's own crate. What the process *does* is
//! tested here, once, for all four.
//!
//! ```text
//! ── Recipient (payer) ─────────────────────────────────────────────────────
//! New ──ReceiveInvoic──► InvoicReceived ──[valid]──► ValidationPassed ──SettleInvoice──► Settled
//!                                        ╰─[invalid]──► Rejected        ╰─DisputeInvoice──► Disputed
//!
//! ── Issuer ────────────────────────────────────────────────────────────────
//! New ──SendInvoic──► InvoicSent ──ReceiveRemadv 33001──► PaymentConfirmed
//!                                ╰─ReceiveRemadv 33002/3/4──► PaymentDisputed
//!
//! Any non-terminal state ──TimeoutExpired──► Rejected
//! ```

use mako_engine::process::{RunOptions, RunOutcome};
use mako_engine::{
    event_store::InMemoryEventStore,
    ids::{DeadlineId, TenantId},
    process::Process,
    types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
};
use mako_invoic::{InvoicCommand, InvoicFamily, InvoicState, InvoicWorkflow};

// ── Test families ─────────────────────────────────────────────────────────────

/// A family that plays both roles and exchanges COMDIS — the GPKE/WiM shape.
struct BothRoles;

impl InvoicFamily for BothRoles {
    const WORKFLOW_NAME: &'static str = "test-both-roles";
    const DEADLINE_LABEL: &'static str = "test-settlement-deadline";
    const DEADLINE_LABELS: &'static [&'static str] = &[
        Self::DEADLINE_LABEL,
        mako_invoic::COMDIS_WINDOW_LABEL,
        mako_invoic::SECOND_REMADV_LABEL,
    ];
    const INVOIC_PIDS: &'static [u32] = &[31002, 31009];
    const SENDS_INVOIC: bool = true;
    const CORRECTNESS_INVOICE_PIDS: &'static [u32] = &[31002, 31009];
}

/// A family that only ever receives invoices — the GaBi Gas shape.
struct PayerOnly;

impl InvoicFamily for PayerOnly {
    const WORKFLOW_NAME: &'static str = "test-payer-only";
    const DEADLINE_LABEL: &'static str = "test-payer-deadline";
    const INVOIC_PIDS: &'static [u32] = &[31010];
    const SENDS_INVOIC: bool = false;
    const CORRECTNESS_INVOICE_PIDS: &'static [u32] = &[];
}

/// A family with no correctness round.
struct NoComdis;

impl InvoicFamily for NoComdis {
    const WORKFLOW_NAME: &'static str = "test-no-comdis";
    const DEADLINE_LABEL: &'static str = "test-no-comdis-deadline";
    const INVOIC_PIDS: &'static [u32] = &[31005];
    const SENDS_INVOIC: bool = true;
    const CORRECTNESS_INVOICE_PIDS: &'static [u32] = &[];
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn process<F: InvoicFamily>() -> Process<InvoicWorkflow<F>, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new(F::WORKFLOW_NAME, "FV2025-10-01"),
    )
}

fn issuer() -> MarktpartnerCode {
    MarktpartnerCode::new("9900357000004")
}

fn payer() -> MarktpartnerCode {
    MarktpartnerCode::new("4012345000023")
}

fn pid(p: u32) -> Pruefidentifikator {
    Pruefidentifikator::new(p).unwrap()
}

fn original_invoice() -> mako_invoic::InvoiceParties {
    mako_invoic::InvoiceParties {
        sender: issuer(),
        recipient: payer(),
        invoice_ref: MessageRef::new("INV-2026-001"),
    }
}

fn receive(p: u32, validation_passed: bool) -> InvoicCommand {
    InvoicCommand::ReceiveInvoic {
        second_answer_due: None,
        pid: pid(p),
        sender: issuer(),
        recipient: payer(),
        invoice_ref: MessageRef::new("INV-2026-001"),
        document_date: "20260601".to_owned(),
        validation_passed,
        validation_errors: if validation_passed {
            vec![]
        } else {
            vec!["INVOIC AHB segment MOA+77 missing mandatory net amount".to_owned()]
        },
        rechnung: None,
        bestellung_ref: Some("ESABE0000000001".to_owned()),
        rechnungstyp: Some("KON".to_owned()),
    }
}

fn send(p: u32) -> InvoicCommand {
    InvoicCommand::SendInvoic {
        issued_wim: (p == 31009).then_some(mako_invoic::WimInvoiceTerms {
            issued_dtm: "202606010000+00".into(),
            payer_role: mako_invoic::WimPayer::Lf,
            due_date: time::macros::date!(2026 - 07 - 01),
            technology_change: false,
            amount_due: 90.into(),
        }),
        pid: pid(p),
        sender: issuer(),
        recipient: payer(),
        document_date: "20260601".to_owned(),
        invoice_ref: MessageRef::new("INV-2026-002"),
        nachricht: NACHRICHT.to_owned(),
    }
}

/// A message as the transport boundary hands it over; the workflow does not
/// read it, only carries it.
const NACHRICHT: &str = "UNH+INV1+INVOIC:D:06A:UN:2.8e'BGM+380+INV-2026-002+9'UNT+3+INV1'";

/// A validated invoice is announced to `invoicd` naming its receiver
/// (NAD+MR): `invoicd` refuses an announcement without it rather than check
/// the invoice under a configured default.
#[tokio::test]
async fn the_check_announcement_names_the_receiver() {
    let p = process::<BothRoles>();
    let ran = p
        .run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    let initiated = ran
        .outbox
        .iter()
        .find(|o| &*o.message_type == "ProcessInitiated")
        .expect("a validated invoice is announced");
    assert_eq!(initiated.payload["receiver_gln"], payer().as_str());
    assert_eq!(initiated.payload["sender_mp_id"], issuer().as_str());
}

/// The issuer's `SendInvoic` enqueues the message it carries as the
/// one `INVOIC` outbox entry of the write that records `InvoicSent`, addressed
/// to the payer.
#[tokio::test]
async fn send_invoic_enqueues_the_message_it_carries() {
    let p = process::<BothRoles>();
    let ran = p.run(send(31002), RunOptions::system()).await.unwrap();
    assert!(
        ran.events.iter().any(|e| &*e.event_type == "InvoicSent"),
        "{:?}",
        ran.events
    );
    let invoic: Vec<_> = ran
        .outbox
        .iter()
        .filter(|o| &*o.message_type == "INVOIC")
        .collect();
    assert_eq!(invoic.len(), 1, "{:?}", ran.outbox);
    assert_eq!(invoic[0].payload["nachricht"], NACHRICHT);
    assert_eq!(invoic[0].payload["receiver"], payer().as_str());
    assert_eq!(invoic[0].payload["sender"], issuer().as_str());
    assert_eq!(&*invoic[0].recipient, payer().as_str());
    <mako_engine::payload::InvoicPayload as mako_engine::payload::OutboundPayload>::from_payload(
        &invoic[0].payload,
    )
    .expect("the INVOIC reads back as its typed payload");
}

/// A `SendInvoic` that carries no message is refused: recording it as sent
/// would leave the process waiting on a REMADV to an invoice nobody received.
#[tokio::test]
async fn send_invoic_without_a_message_is_refused() {
    let p = process::<BothRoles>();
    let mut cmd = send(31002);
    if let InvoicCommand::SendInvoic { nachricht, .. } = &mut cmd {
        nachricht.clear();
    }
    assert!(p.run(cmd, RunOptions::system()).await.is_err());
    assert!(matches!(p.state().await.unwrap(), InvoicState::New));
}

fn remadv(p: u32) -> InvoicCommand {
    InvoicCommand::ReceiveRemadv {
        antworten: Vec::new(),
        pid: pid(p),
        remadv_ref: MessageRef::new("REM-2026-001"),
        recipient: issuer(),
        invoice_ref: MessageRef::new("INV-2026-002"),
        sender: payer(),
    }
}

fn timeout(label: &str) -> InvoicCommand {
    InvoicCommand::TimeoutExpired {
        deadline_id: DeadlineId::new(),
        label: label.into(),
    }
}

// ── The recipient's leg ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_valid_invoice_opens_the_settlement_window() {
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    let state = p.state().await.unwrap();
    assert!(
        matches!(state, InvoicState::ValidationPassed(_)),
        "{}",
        state.label()
    );
}

#[tokio::test]
async fn a_failing_validation_rejects_the_process() {
    let p = process::<BothRoles>();
    p.run(receive(31002, false), RunOptions::system())
        .await
        .unwrap();
    let state = p.state().await.unwrap();
    match state {
        InvoicState::Rejected { reason } => assert!(reason.contains("MOA+77"), "{reason}"),
        other => panic!("expected Rejected, got {}", other.label()),
    }
}

/// A validated invoice tells `invoicd` it is ready for plausibility checking.
/// Without it, nothing downstream learns the invoice exists.
#[tokio::test]
async fn a_validated_invoice_announces_itself() {
    let p = process::<BothRoles>();
    let (_, outbox) = p
        .run(receive(31002, true), RunOptions::system())
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    let initiated = outbox
        .iter()
        .find(|o| &*o.message_type == "ProcessInitiated")
        .expect("a validated invoice emits ProcessInitiated");
    assert_eq!(
        initiated.payload["workflow"], "test-both-roles",
        "the payload names the family so a consumer can tell them apart"
    );
    assert_eq!(initiated.payload["pid"], 31002);
}

/// An invoice that fails validation announces nothing — there is no invoice to
/// check.
#[tokio::test]
async fn a_rejected_invoice_announces_nothing() {
    let p = process::<BothRoles>();
    let (_, outbox) = p
        .run(receive(31002, false), RunOptions::system())
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    assert!(
        !outbox
            .iter()
            .any(|o| &*o.message_type == "ProcessInitiated"),
        "{outbox:?}"
    );
}

#[tokio::test]
async fn settling_and_disputing_both_complete_the_process() {
    for (settle, expected) in [(true, "Settled"), (false, "Disputed")] {
        let p = process::<BothRoles>();
        p.run(receive(31002, true), RunOptions::system())
            .await
            .unwrap();
        let cmd = if settle {
            InvoicCommand::SettleInvoice {
                message_ref: MessageRef::new("REMADV-1"),
            }
        } else {
            InvoicCommand::DisputeInvoice {
                message_ref: MessageRef::new("REMADV-1"),
                reason: "Netzentgelt weicht vom Preisblatt ab".to_owned(),
                antwort: Some(mako_invoic::RemadvAntwort {
                    ebd: "E_0406".to_owned(),
                    befunde: vec![mako_invoic::RemadvBefund {
                        code: "A70".to_owned(),
                        ebene: "summe".to_owned(),
                        positionsnummer: None,
                        detail: None,
                    }],
                    remadv_pid: 33_003,
                }),
            }
        };
        let (_, outbox) = p
            .run(cmd, RunOptions::system())
            .await
            .map(|ran| (ran.events, ran.outbox))
            .unwrap();
        assert_eq!(p.state().await.unwrap().label(), expected);
        let completed = outbox
            .iter()
            .find(|o| &*o.message_type == "ProcessCompleted")
            .expect("an answered invoice emits ProcessCompleted");
        assert_eq!(
            completed.payload["outcome"],
            if settle { "settled" } else { "disputed" }
        );
        assert_eq!(completed.payload["invoice_ref"], "INV-2026-001");
    }
}

/// **The answer the market sees.** `ProcessCompleted` notifies this operator's
/// own ERP and reaches no counterparty; the REMADV is the one the market waits
/// on, and WiM Teil 2 UC 4.5.2 Nr. 2 and its Teil 1 counterparts put it on a
/// hard Frist.
#[tokio::test]
async fn an_answered_invoice_puts_a_remadv_on_the_wire() {
    // Zahlungsavis: BGM `481`, PID 33001, and no AJT — agreement carries no
    // Antwortcode (REMADV AHB 1.0a Kap. 3.1.1).
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    let (_, outbox) = p
        .run(
            InvoicCommand::SettleInvoice {
                message_ref: MessageRef::new("REMADV-OK"),
            },
            RunOptions::system(),
        )
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    let avis = outbox
        .iter()
        .find(|o| &*o.message_type == "REMADV")
        .expect("a settled invoice answers the issuer");
    assert_eq!(avis.payload["pid"], 33_001);
    assert_eq!(avis.payload["document_code"], "481");
    <mako_engine::payload::RemadvPayload as mako_engine::payload::OutboundPayload>::from_payload(
        &avis.payload,
    )
    .expect("the REMADV reads back as its typed payload");
    assert!(
        avis.payload.get("antwort_code").is_none(),
        "{:?}",
        avis.payload
    );
    // A REMADV travels back up the invoice: the payer answers the issuer, so
    // sender and receiver are the mirror of the INVOIC's.
    assert_eq!(avis.payload["receiver"], issuer().as_str());
    assert_eq!(avis.payload["sender"], payer().as_str());
    assert_eq!(&*avis.recipient, issuer().as_str());

    // Nicht-Zahlungsavis: BGM `239`, the tree's own Prüfidentifikator, and the
    // `AJT` naming both the code and the tree that publishes it.
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    let (_, outbox) = p
        .run(
            InvoicCommand::DisputeInvoice {
                message_ref: MessageRef::new("REMADV-NOK"),
                reason: "Rechnungsbetrag ≠ Summe der Positionen".to_owned(),
                antwort: Some(mako_invoic::RemadvAntwort {
                    ebd: "E_0406".to_owned(),
                    befunde: vec![mako_invoic::RemadvBefund {
                        code: "A70".to_owned(),
                        ebene: "summe".to_owned(),
                        positionsnummer: None,
                        detail: None,
                    }],
                    remadv_pid: 33_003,
                }),
            },
            RunOptions::system(),
        )
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    let abweisung = outbox
        .iter()
        .find(|o| &*o.message_type == "REMADV")
        .expect("a disputed invoice answers the issuer");
    assert_eq!(abweisung.payload["pid"], 33_003);
    assert_eq!(abweisung.payload["document_code"], "239");
    assert_eq!(abweisung.payload["antwort_code"], "A70");
    assert_eq!(abweisung.payload["antwort_codeliste"], "E_0406");
    assert!(abweisung.payload["ablehnungsgrund"].is_string());
}

/// The payer's checking service learns of the COMDIS: the second round
/// (`E_0266`) is walked there, so the COMDIS goes out as a `ProcessInitiated`
/// for the same process, naming PID 29001, the invoice it answers and the
/// COMDIS itself.
#[tokio::test]
async fn a_comdis_announces_the_second_round() {
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    p.run(
        InvoicCommand::DisputeInvoice {
            message_ref: MessageRef::new("REMADV-1"),
            reason: "Preis weicht ab".to_owned(),
            antwort: None,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    let ran = p
        .run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COMDIS-1"),
            },
            RunOptions::system(),
        )
        .await
        .unwrap();
    let initiated = ran
        .outbox
        .iter()
        .find(|o| &*o.message_type == "ProcessInitiated")
        .expect("the second round is announced");
    assert_eq!(initiated.payload["pid"], 29001);
    assert_eq!(initiated.payload["invoice_ref"], "INV-2026-001");
    assert_eq!(initiated.payload["comdis_ref"], "COMDIS-1");
    assert_eq!(initiated.payload["sender_mp_id"], issuer().as_str());
}

/// **The second round.** WiM Teil 2 Kap. 4.5.2 Nr. 3/4: the issuer answers a
/// Nicht-Zahlungsavis with a COMDIS 29001 claiming its invoice was correct, and
/// the payer owes another answer — by the Zahlungsziel, under `E_0266` rather
/// than `E_0264` (whose Prüfschritt 1, `A25`, asks whether the COMDIS actually
/// rebutted the objections).
///
/// Without it `ComdisRejected` is terminal in practice, and the round that
/// either releases the payment or ends in bilateral clearing never runs.
#[tokio::test]
async fn a_comdis_reopens_the_answer_for_a_second_round() {
    // Round one: refuse.
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    p.run(
        InvoicCommand::DisputeInvoice {
            message_ref: MessageRef::new("REMADV-1"),
            reason: "Preis weicht ab".to_owned(),
            antwort: None,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "Disputed");

    // The issuer insists.
    p.run(
        InvoicCommand::ReceiveComdis {
            antwort: None,
            original: original_invoice(),
            comdis_ref: MessageRef::new("COMDIS-1"),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "ComdisRejected");

    // Round two: concede — and a REMADV goes out for it, because the issuer is
    // waiting on one just as it was in round one.
    let (_, outbox) = p
        .run(
            InvoicCommand::SettleInvoice {
                message_ref: MessageRef::new("REMADV-2"),
            },
            RunOptions::system(),
        )
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "Settled");
    let avis = outbox
        .iter()
        .find(|o| &*o.message_type == "REMADV")
        .expect("the second answer also reaches the market");
    assert_eq!(avis.payload["pid"], 33_001);
}

/// …and the second round may refuse again (`E_0266` `A25`). A **third** round
/// is not published — „kommt es zu einer erneuten Ablehnung durch den MSB, ist
/// eine bilaterale Klärung notwendig" — so the process rests in `Disputed`.
#[tokio::test]
async fn the_second_round_may_refuse_again() {
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    p.run(
        InvoicCommand::DisputeInvoice {
            message_ref: MessageRef::new("REMADV-1"),
            reason: "Preis weicht ab".to_owned(),
            antwort: None,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    p.run(
        InvoicCommand::ReceiveComdis {
            antwort: None,
            original: original_invoice(),
            comdis_ref: MessageRef::new("COMDIS-1"),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    let (_, outbox) = p
        .run(
            InvoicCommand::DisputeInvoice {
                message_ref: MessageRef::new("REMADV-2"),
                reason: "Einwände nicht entkräftet".to_owned(),
                antwort: Some(mako_invoic::RemadvAntwort {
                    ebd: "E_0266".to_owned(),
                    befunde: vec![mako_invoic::RemadvBefund {
                        code: "A25".to_owned(),
                        ebene: "kopf".to_owned(),
                        positionsnummer: None,
                        detail: None,
                    }],
                    remadv_pid: 33_003,
                }),
            },
            RunOptions::system(),
        )
        .await
        .map(|ran| (ran.events, ran.outbox))
        .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "Disputed");
    let abweisung = outbox
        .iter()
        .find(|o| &*o.message_type == "REMADV")
        .expect("the second refusal reaches the market too");
    // `A25` is undefined in `E_0264`; naming the wrong tree loses the fact that
    // this is a second round.
    assert_eq!(abweisung.payload["antwort_codeliste"], "E_0266");
    assert_eq!(abweisung.payload["antwort_code"], "A25");
    assert!(
        p.run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COMDIS-2"),
            },
            RunOptions::system()
        )
        .await
        .is_err()
    );
    assert_eq!(p.state().await.unwrap().label(), "Disputed");
}

#[tokio::test]
async fn an_invoice_cannot_be_settled_before_it_validates() {
    let p = process::<BothRoles>();
    assert!(
        p.run(
            InvoicCommand::SettleInvoice {
                message_ref: MessageRef::new("REMADV-1")
            },
            RunOptions::system()
        )
        .await
        .is_err(),
        "settling a process with no invoice in it must fail"
    );
}

#[tokio::test]
async fn a_foreign_pid_is_refused() {
    let p = process::<BothRoles>();
    let err = p
        .run(receive(31011, true), RunOptions::system())
        .await
        .expect_err("31011 does not belong to this family");
    assert!(format!("{err}").contains("31011"), "{err}");
}

// ── The issuer's leg ──────────────────────────────────────────────────────────

#[tokio::test]
async fn an_outbound_invoice_awaits_its_remadv() {
    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    assert_eq!(p.state().await.unwrap().label(), "InvoicSent");
}

/// **REMADV AHB 1.0a Kap. 3 — settlement is „ganz oder gar nicht".** Only 33001
/// confirms; 33002, 33003 and 33004 are all Abweisungen.
///
/// Losing the distinction books a refused invoice as paid, so the command
/// carries the PID and the state has a `PaymentDisputed` to land in.
#[tokio::test]
async fn only_33001_confirms_payment() {
    for (remadv_pid, expected) in [
        (33001, "PaymentConfirmed"),
        (33002, "PaymentDisputed"),
        (33003, "PaymentDisputed"),
        (33004, "PaymentDisputed"),
    ] {
        let p = process::<BothRoles>();
        p.run(send(31009), RunOptions::system()).await.unwrap();
        p.run(remadv(remadv_pid), RunOptions::system())
            .await
            .unwrap();
        assert_eq!(
            p.state().await.unwrap().label(),
            expected,
            "REMADV {remadv_pid}"
        );
    }
}

#[tokio::test]
async fn a_remadv_without_an_outbound_invoice_is_refused() {
    let p = process::<BothRoles>();
    assert!(p.run(remadv(33001), RunOptions::system()).await.is_err());
}

#[tokio::test]
async fn a_non_remadv_pid_cannot_answer_an_invoice() {
    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    assert!(p.run(remadv(29001), RunOptions::system()).await.is_err());
}

/// The first answer stands: a second REMADV does not overwrite it.
#[tokio::test]
async fn a_late_remadv_does_not_overwrite_the_first_answer() {
    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    p.run(remadv(33002), RunOptions::system()).await.unwrap();
    // The state is no longer InvoicSent, so the second is refused outright.
    assert!(p.run(remadv(33001), RunOptions::system()).await.is_err());
    assert_eq!(p.state().await.unwrap().label(), "PaymentDisputed");
}

// ── Deadlines ─────────────────────────────────────────────────────────────────

/// An unanswered invoice whose window closes is a Frist breach the operator
/// sees, not a rejection: no Festlegung gives the payer's silence an outcome,
/// and the REMADV is still owed.
#[tokio::test]
async fn an_unanswered_invoice_lapses_when_the_window_closes() {
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    p.run(timeout(BothRoles::DEADLINE_LABEL), RunOptions::system())
        .await
        .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "FristAbgelaufen");
}

/// A deadline that fires after the answer was given changes nothing. Deadlines
/// are never cancelled, so they fire on the healthy path too.
#[tokio::test]
async fn a_deadline_firing_after_the_answer_is_absorbed() {
    for terminal in ["Settled", "PaymentDisputed"] {
        let p = process::<BothRoles>();
        if terminal == "Settled" {
            p.run(receive(31002, true), RunOptions::system())
                .await
                .unwrap();
            p.run(
                InvoicCommand::SettleInvoice {
                    message_ref: MessageRef::new("REMADV-1"),
                },
                RunOptions::system(),
            )
            .await
            .unwrap();
        } else {
            p.run(send(31009), RunOptions::system()).await.unwrap();
            p.run(remadv(33002), RunOptions::system()).await.unwrap();
        }
        p.run(timeout(BothRoles::DEADLINE_LABEL), RunOptions::system())
            .await
            .unwrap();
        assert_eq!(p.state().await.unwrap().label(), terminal);
    }
}

// ── Role capabilities ─────────────────────────────────────────────────────────

/// A family that never issues an invoice must not be able to reach the issuer
/// states. Accepting an inbound REMADV there inverts the direction of the
/// conversation: after *receiving* an invoice, this platform sends the REMADV.
#[tokio::test]
async fn a_payer_only_family_refuses_the_issuer_leg() {
    let p = process::<PayerOnly>();
    let err = p
        .run(send(31010), RunOptions::system())
        .await
        .expect_err("issuer leg");
    assert!(format!("{err}").contains("issuer role"), "{err}");

    let p = process::<PayerOnly>();
    let err = p
        .run(remadv(33001), RunOptions::system())
        .await
        .expect_err("inbound REMADV");
    assert!(format!("{err}").contains("never issues"), "{err}");
}

/// A family with no COMDIS leg refuses one rather than recording a message its
/// process does not publish.
#[tokio::test]
async fn a_family_without_comdis_refuses_one() {
    let p = process::<NoComdis>();
    p.run(receive(31005, true), RunOptions::system())
        .await
        .unwrap();
    let err = p
        .run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COM-1"),
            },
            RunOptions::system(),
        )
        .await
        .expect_err("this family publishes no COMDIS leg");
    assert!(format!("{err}").contains("COMDIS"), "{err}");
}

/// A COMDIS refuses a REMADV **we** sent, and we send one as the *payer*. The
/// issuer's states are therefore not places one can arrive: there we would be
/// the sender, so an inbound one is a routing error. `handle` and `apply` admit
/// exactly the same states: an event `apply` would ignore is refused outright.
#[tokio::test]
async fn a_comdis_is_refused_in_the_issuers_states() {
    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    let err = p
        .run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COM-1"),
            },
            RunOptions::system(),
        )
        .await
        .expect_err("in InvoicSent we are the issuer — we send COMDIS, not receive it");
    assert!(format!("{err}").contains("InvoicSent"), "{err}");

    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    p.run(remadv(33001), RunOptions::system()).await.unwrap();
    assert!(
        p.run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COM-1"),
            },
            RunOptions::system()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn only_a_previously_disputed_invoice_accepts_a_correctness_notice() {
    for answer in [None, Some(true), Some(false)] {
        let p = process::<BothRoles>();
        p.run(receive(31002, true), RunOptions::system())
            .await
            .unwrap();
        match answer {
            Some(true) => p
                .run(
                    InvoicCommand::SettleInvoice {
                        message_ref: MessageRef::new("REMADV-1"),
                    },
                    RunOptions::system(),
                )
                .await
                .unwrap(),
            Some(false) => p
                .run(
                    InvoicCommand::DisputeInvoice {
                        message_ref: MessageRef::new("REMADV-1"),
                        reason: "Preisblatt".to_owned(),
                        antwort: None,
                    },
                    RunOptions::system(),
                )
                .await
                .unwrap(),
            None => RunOutcome::default(),
        };
        let before = p.state().await.unwrap().label();
        let result = p
            .run(
                InvoicCommand::ReceiveComdis {
                    antwort: None,
                    original: original_invoice(),
                    comdis_ref: MessageRef::new("COM-1"),
                },
                RunOptions::system(),
            )
            .await;
        if answer == Some(false) {
            result.unwrap();
            assert_eq!(p.state().await.unwrap().label(), "ComdisRejected");
        } else {
            assert!(result.is_err());
            assert_eq!(p.state().await.unwrap().label(), before);
        }
    }
}

/// A COMDIS can only refuse a REMADV that could have been sent.
#[tokio::test]
async fn a_comdis_before_any_invoice_is_refused() {
    let p = process::<BothRoles>();
    assert!(
        p.run(
            InvoicCommand::ReceiveComdis {
                antwort: None,
                original: original_invoice(),
                comdis_ref: MessageRef::new("COM-1"),
            },
            RunOptions::system()
        )
        .await
        .is_err()
    );
}

// ── The facts survive ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_invoice_facts_survive_replay() {
    let p = process::<BothRoles>();
    p.run(receive(31002, true), RunOptions::system())
        .await
        .unwrap();
    let state = p.state().await.unwrap();
    let data = state.data().expect("an invoice was received");
    assert_eq!(data.pruefidentifikator.as_u32(), 31002);
    assert_eq!(data.sender.as_str(), issuer().as_str());
    assert_eq!(data.recipient.as_str(), payer().as_str());
    assert_eq!(data.invoice_ref.as_str(), "INV-2026-001");
    assert_eq!(data.document_date, "20260601");
}

#[test]
fn the_issuer_window_follows_the_original_payment_date() {
    use mako_engine::workflow::Workflow;
    use mako_invoic::{COMDIS_WINDOW_LABEL, WimInvoiceTerms, WimPayer};
    use time::macros::date;
    type W = InvoicWorkflow<BothRoles>;
    for payer_role in [WimPayer::Nb, WimPayer::Esa, WimPayer::Lf] {
        let mut cmd = send(31009);
        let InvoicCommand::SendInvoic { issued_wim, .. } = &mut cmd else {
            unreachable!()
        };
        *issued_wim = Some(WimInvoiceTerms {
            issued_dtm: "202606010000+00".into(),
            payer_role,
            due_date: date!(2026 - 04 - 08),
            technology_change: false,
            amount_due: 90.into(),
        });
        let issued = W::apply(
            InvoicState::New,
            &W::handle(&InvoicState::New, cmd).unwrap().events[0],
        );
        let confirmed = W::handle(&issued, remadv(33001)).unwrap();
        assert!(confirmed.deadlines.is_empty());
        let mut missing = send(31009);
        let InvoicCommand::SendInvoic { issued_wim, .. } = &mut missing else {
            unreachable!()
        };
        *issued_wim = None;
        assert!(W::handle(&InvoicState::New, missing).is_err());
        let mut wrong_doc = remadv(33002);
        let InvoicCommand::ReceiveRemadv { invoice_ref, .. } = &mut wrong_doc else {
            unreachable!()
        };
        *invoice_ref = MessageRef::new("other");
        assert!(W::handle(&issued, wrong_doc).is_err());
        let mut wrong = remadv(33002);
        let InvoicCommand::ReceiveRemadv { sender, .. } = &mut wrong else {
            unreachable!()
        };
        *sender = issuer();
        assert!(W::handle(&issued, wrong).is_err());
        let refusal = W::handle(&issued, remadv(33002)).unwrap();
        if payer_role == WimPayer::Lf {
            assert!(refusal.deadlines.is_empty());
            continue;
        }
        let [deadline] = refusal.deadlines.as_slice() else {
            panic!("one COMDIS deadline")
        };
        assert_eq!(deadline.label, COMDIS_WINDOW_LABEL);
        assert_eq!(
            deadline.due_at,
            mako_fristen::end_of_day_berlin(date!(2026 - 04 - 02))
        );
        let refused = W::apply(issued, &refusal.events[0]);
        let terms = refused.data().unwrap().issued_wim.as_ref().unwrap();
        let (role, tree) = terms.correctness_tree().unwrap();
        let profile = edi_energy::ReleaseRegistry::global()
            .profile_for_date_and_track(
                edi_energy::MessageType::Comdis,
                date!(2026 - 04 - 01),
                edi_energy::ReleaseTrack::Short,
            )
            .unwrap();
        let validated = |invoice_ref| {
            edi_energy::builders::ComdisBuilder::new(profile.release().clone())
                .sender(issuer().as_str())
                .receiver(payer().as_str())
                .document_id("C1")
                .message_ref("C1")
                .document_date("202604011000+00")
                .invoice_correctness(
                    &edi_energy::builders::InvoiceCorrectness {
                        invoice_ref,
                        amount_due: "90",
                        ebd: tree,
                        contact: "Messwesen",
                        contact_comm: "me@example.org",
                        reason: "The ordered price applies.",
                    },
                    profile,
                    role,
                )
                .unwrap()
        };
        let notice = |sent_at| InvoicCommand::SendCorrectnessNotice {
            notice: validated("INV-2026-002"),
            sent_at,
        };
        assert!(
            W::handle(
                &refused,
                InvoicCommand::SendCorrectnessNotice {
                    notice: validated("OTHER"),
                    sent_at: deadline.due_at
                }
            )
            .is_err()
        );
        assert!(W::handle(&refused, notice(deadline.due_at + time::Duration::SECOND)).is_err());
        let sent = W::handle(&refused, notice(deadline.due_at)).unwrap();
        assert_eq!(sent.outbox.len(), 1);
        assert_eq!(&*sent.outbox[0].message_type, "COMDIS");
        let answered = W::apply(refused.clone(), &sent.events[0]);
        assert!(
            W::handle(&answered, timeout(COMDIS_WINDOW_LABEL))
                .unwrap()
                .events
                .is_empty()
        );
        assert!(W::handle(&answered, remadv(33002)).is_err());
        let mut second = remadv(33002);
        let InvoicCommand::ReceiveRemadv { remadv_ref, .. } = &mut second else {
            unreachable!()
        };
        *remadv_ref = MessageRef::new("REM-2");
        assert!(W::handle(&answered, second).unwrap().deadlines.is_empty());
        let lapse = W::handle(&refused, timeout(COMDIS_WINDOW_LABEL)).unwrap();
        let expired = W::apply(refused, &lapse.events[0]);
        assert!(matches!(expired, InvoicState::FristAbgelaufen { .. }));
        assert!(W::handle(&expired, notice(deadline.due_at)).is_err());
    }
}

/// WiM Strom Teil 1 Kap. 6.2 Nr. 4, p. 90, and Teil 2 Kap. 4.5.2 Nr. 4, p. 80.
#[tokio::test]
async fn the_second_payer_round_keeps_the_original_payment_date_and_closes_once() {
    let due = time::macros::date!(2026 - 07 - 01);
    let p = process::<BothRoles>();
    let mut invoice = receive(31009, true);
    if let InvoicCommand::ReceiveInvoic {
        second_answer_due, ..
    } = &mut invoice
    {
        *second_answer_due = Some(due);
    }
    p.run(invoice, RunOptions::system()).await.unwrap();
    let refuse = || InvoicCommand::DisputeInvoice {
        message_ref: MessageRef::new("REM-1"),
        reason: "Incorrect amount".to_owned(),
        antwort: None,
    };
    let notice = |reference| InvoicCommand::ReceiveComdis {
        antwort: None,
        original: mako_invoic::InvoiceParties {
            sender: issuer(),
            recipient: payer(),
            invoice_ref: MessageRef::new(reference),
        },
        comdis_ref: MessageRef::new("COM-1"),
    };
    assert!(
        p.run(notice("INV-2026-001"), RunOptions::system())
            .await
            .is_err()
    );
    p.run(refuse(), RunOptions::system()).await.unwrap();
    assert!(p.run(notice("OTHER"), RunOptions::system()).await.is_err());
    let result = p
        .run(notice("INV-2026-001"), RunOptions::system())
        .await
        .unwrap();
    assert_eq!(result.deadlines.len(), 1);
    assert_eq!(
        result.deadlines[0].label(),
        mako_invoic::SECOND_REMADV_LABEL
    );
    assert_eq!(
        result.deadlines[0].due_at(),
        mako_fristen::end_of_day_berlin(due)
    );
    assert!(!p.state().await.unwrap().is_terminal());
    p.run(
        timeout(mako_invoic::SECOND_REMADV_LABEL),
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "FristAbgelaufen");
    p.run(refuse(), RunOptions::system()).await.unwrap();
    assert!(
        p.run(notice("INV-2026-001"), RunOptions::system())
            .await
            .is_err()
    );
    p.run(
        timeout(mako_invoic::SECOND_REMADV_LABEL),
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert_eq!(p.state().await.unwrap().label(), "Disputed");
}

/// A Nicht-Zahlungsavis states why: every `AJT` the payer sent is on the
/// event, code and EBD together, and the envelope's answer is the first
/// (REMADV MIG 2.9e, SG7 `AJT` DE 4465 / DE 1082, S. 20). Without them the
/// issuer's history shows a refusal and not what it objected to.
#[tokio::test]
async fn a_refusing_remadv_keeps_its_antwortcodes_on_the_event() {
    use mako_engine::envelope::Antwortcode;
    use mako_invoic::InvoicEvent;

    let p = process::<BothRoles>();
    p.run(send(31009), RunOptions::system()).await.unwrap();
    let mut refusal = remadv(33003);
    let InvoicCommand::ReceiveRemadv { antworten, .. } = &mut refusal else {
        unreachable!()
    };
    *antworten = vec![
        Antwortcode::new("A02", Some("E_0406")),
        Antwortcode::new("A70", Some("E_0406")),
    ];
    let ran = p.run(refusal, RunOptions::system()).await.unwrap();
    let event: InvoicEvent = serde_json::from_value(ran.events[0].payload.clone()).unwrap();
    let InvoicEvent::RemadvReceived { antworten, .. } = &event else {
        panic!("expected RemadvReceived");
    };
    assert_eq!(
        antworten,
        &[
            Antwortcode::new("A02", Some("E_0406")),
            Antwortcode::new("A70", Some("E_0406")),
        ]
    );
    assert_eq!(
        ran.events[0].antwort,
        Some(Antwortcode::new("A02", Some("E_0406")))
    );
}

/// The COMDIS 29001 names the reason the issuer holds its invoice correct in
/// `SG3 AJT` (COMDIS MIG 1.0g, S. 16–17); the payer's event keeps it.
#[tokio::test]
async fn a_received_comdis_keeps_its_antwortcode_on_the_event() {
    use mako_engine::envelope::Antwortcode;
    use mako_invoic::InvoicEvent;

    let p = process::<BothRoles>();
    p.run(receive(31009, true), RunOptions::system())
        .await
        .unwrap();
    p.run(
        InvoicCommand::DisputeInvoice {
            message_ref: MessageRef::new("REMADV-1"),
            reason: "Preis weicht ab".to_owned(),
            antwort: None,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    let ran = p
        .run(
            InvoicCommand::ReceiveComdis {
                antwort: Some(Antwortcode::new("Z58", Some("S_0109"))),
                original: original_invoice(),
                comdis_ref: MessageRef::new("COMDIS-1"),
            },
            RunOptions::system(),
        )
        .await
        .unwrap();
    let event: InvoicEvent = serde_json::from_value(ran.events[0].payload.clone()).unwrap();
    assert!(matches!(
        &event,
        InvoicEvent::ComdisAbLehnungReceived { antwort: Some(a), .. }
            if a == &Antwortcode::new("Z58", Some("S_0109"))
    ));
    assert_eq!(
        ran.events[0].antwort,
        Some(Antwortcode::new("Z58", Some("S_0109")))
    );
}

/// A stored history written without the answer fields replays: both are
/// optional on the record, so a `RemadvReceived` or `ComdisAblehnungReceived`
/// that names no `AJT` deserialises to none.
#[test]
fn events_recorded_without_an_antwortcode_still_deserialise() {
    use mako_invoic::InvoicEvent;

    let remadv: InvoicEvent = serde_json::from_value(serde_json::json!({
        "type": "RemadvReceived",
        "data": {
            "pid": 33002,
            "remadv_ref": "REM-1",
            "sender": "9900987654321",
            "is_confirmed": false,
            "comdis_due": null,
        }
    }))
    .unwrap();
    assert!(matches!(
        remadv,
        InvoicEvent::RemadvReceived { antworten, .. } if antworten.is_empty()
    ));
    let comdis: InvoicEvent = serde_json::from_value(serde_json::json!({
        "type": "ComdisAbLehnungReceived",
        "data": { "comdis_ref": "COMDIS-1" }
    }))
    .unwrap();
    assert!(matches!(
        comdis,
        InvoicEvent::ComdisAbLehnungReceived { antwort: None, .. }
    ));
}
