//! End-to-end test: nMSB → NB WiM Gerätewechsel (PID 55042).
//!
//! A mock NB (Netzbetreiber) receives a UTILMD S2.1 PID 55042 from the incoming
//! Messstellenbetreiber (nMSB) and dispatches a positive or negative APERAK.
//!
//! # Protocol trace
//!
//! ```text
//!   nMSB ERP (wire fixture)                    NB ERP (MockNb)
//!   ──────────────────────────────────────────────────────────
//!                        ──── UTILMD 55042 ───►
//!                                               receive_utilmd(wire)
//!                                                 → wim_registry adapter
//!                                                 → state: ValidationPassed
//!                                               dispatch_aperak(positive=true)
//!                                                 → DispatchAperak
//!                                                 → state: AperakSent
//!                                               complete_device_change()
//!                                                 → Complete
//!                                                 → state: Completed
//!   ──────────────────────────────────────────────────────────
//! ```
//!
//! # APERAK outbox
//!
//! `DispatchAperak` enqueues exactly one `"Aperak"` [`OutboxMessage`] addressed
//! to the nMSB (the original UTILMD sender).  The payload carries the PID,
//! MeLo, `positive` flag, and `orig_message_ref` so the delivery worker can
//! render and transmit the wire-format APERAK without re-reading the event store.
//!
//! # Regulatory context
//!
//! - **PID 55042**: Anmeldung Messstellenbetrieb (nMSB → NB, WiM AHB S2.1)
//! - **Two clocks.** The **APERAK** acknowledgement is 45 minutes for Strom
//!   UTILMD (APERAK AHB Kap. 2.4.1). The **business answer** is per PID —
//!   55039 3 WT · 55042 5 WT · 55051 7 WT · 55168 1 WT (BK6-24-174 Teil 1
//!   Kap. 2.2.2 / 2.3.2 / 2.4.2 / 2.5.2), via `antwort_frist_werktage`.
//! - **Saturdays, Sundays and federal public holidays are not Werktage**
//!   do not.  This is distinct from GPKE (a clock time on the 1. WT) and GeLi Gas
//!   (10 Werktage).
//! - The NB state machine:
//!   `New → Initiated → ValidationPassed → AperakSent → Completed` (positive)
//!   `New → Initiated → ValidationPassed → Rejected` (negative APERAK)
//!   `New → Initiated → Rejected` (validation failure)
//!
//! AHB validation is bypassed for the inbound `ReceiveUtilmd` because the
//! hand-crafted fixture does not satisfy all S2.1 profile rules.

use mako_engine::payload::OutboundPayload as _;
use mako_engine::process::RunOptions;
use std::any::Any;

use super::{ScenarioStore, replay::Process};
use edi_energy::{EdiEnergyMessage, Platform};
use mako_engine::{
    ids::TenantId,
    outbox::OutboxMessage,
    types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator},
    version::{FormatVersion, WorkflowId},
};
use mako_wim::{DeviceChangeCommand, DeviceChangeState, WimDeviceChangeWorkflow};
use makod::adapters::wim_registry;

// ── Constants ──────────────────────────────────────────────────────────────────

const NMSB_ID: &str = "4012345000023"; // incoming Messstellenbetreiber (nMSB)
const NB_ID: &str = "9900357000004"; // Netzbetreiber (receiver)
const MELO_ID: &str = "DE0001000001234567890000000000001"; // Messlokations-ID
const DEVICE_ID: &str = "ZHR-12345678"; // Zählernummer / Geräte-ID
const FV: &str = "FV2025-10-01";

#[test]
fn the_confirmed_zuordnungsbeginn_is_the_german_supply_day_in_each_sparte() {
    let platform = Platform::with_all_profiles();
    let fv = FormatVersion::parse("FV2026-10-01").unwrap();
    let registry = wim_registry(time::macros::datetime!(2026-10-01 08:00 UTC));
    for wire in [
        include_bytes!("../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55043_bestaetigung_anmeldung_msb.edi").as_slice(),
        include_bytes!("../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44043_bestaetigung_anmeldung_msb_gas.edi").as_slice(),
    ] {
        let raw = platform.parse(wire).expect("parse Bestätigung");
        let command = registry.dispatch(&raw as &dyn Any, &fv).expect("read the confirmed date");
        assert!(matches!(command, DeviceChangeCommand::ReceiveAntwort {
            bestaetigter_termin: Some(day), ..
        } if day == "20261001"));
    }
}

// ── UTILMD S2.1 PID 55042 wire fixture ────────────────────────────────────────
//
// Minimal EDIFACT UTILMD S2.1 Anmeldung Messstellenbetrieb (PID 55042).
// Direction: nMSB (sender NAD+MS) → NB (receiver NAD+MR).
//
// WiM uses Messlokationen (MeLo) rather than Marktlokationen (MaLo) as the
// IDE object.  The LOC+172 segment carries the Zählernummer (device ID).
//
// Source: WiM AHB (BDEW), FV2025-10-01, UTILMD S2.1.
const UTILMD_55042_BYTES: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+250115:0800+WIM-2025-001'\
UNH+MSG-WIM-001+UTILMD:D:11A:UN:S2.1'\
BGM+E01:::+00055042::+9'\
DTM+137:202501150800?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
IDE+24+VORGANG-0001'\
LOC+Z17+DE0001000001234567890000000000001'\
LOC+172+ZHR-12345678::'\
RFF+Z13:55042'\
UNT+10+MSG-WIM-001'\
UNZ+1+WIM-2025-001'";

// ── Mock NB ERP backend ────────────────────────────────────────────────────────

/// Simulates the **Netzbetreiber's ERP** receiving and processing a WiM
/// Gerätewechsel Anmeldung.
///
/// Owns a single `WimDeviceChangeWorkflow` process backed by an isolated store.
struct MockNb<S: ScenarioStore> {
    process: Process<WimDeviceChangeWorkflow, S>,
    platform: Platform,
    fv: FormatVersion,
}

impl<S: ScenarioStore> MockNb<S> {
    async fn new() -> Self {
        Self {
            process: Process::new(
                S::fresh().await,
                TenantId::from_tenant(NB_ID),
                WorkflowId::new("wim-device-change", FV),
            ),
            platform: Platform::with_all_profiles(),
            fv: FormatVersion::new(FV),
        }
    }

    /// ERP notification: receive nMSB's UTILMD 55042 wire bytes, adapt, and
    /// execute.
    ///
    /// AHB validation is forced to `true` — the minimal fixture does not satisfy
    /// all S2.1 profile rules; AHB conformance is tested separately.
    ///
    /// Asserts:
    /// - The adapter correctly extracts PID 55042, sender (nMSB), receiver (NB),
    ///   MeLo ID, and UNH message reference.
    /// - The UNH message reference is non-trivial (not empty, not `"1"`).
    async fn receive_utilmd(&self, wire: &[u8]) {
        let raw = self
            .platform
            .parse(wire)
            .expect("NB: parse nMSB UTILMD 55042 wire");

        let unh_ref = raw.message_ref().to_owned();
        assert!(
            !unh_ref.is_empty(),
            "UNH message_ref must not be empty; got: {unh_ref:?}",
        );

        let cmd = wim_registry(super::replay::RECEIVED_AT)
            .dispatch(&raw as &dyn Any, &self.fv)
            .expect("NB: adapt UTILMD 55042 to DeviceChangeCommand");

        let cmd = match cmd {
            DeviceChangeCommand::ReceiveUtilmd {
                document_number,
                transaktionsgrund,
                pid,
                sender,
                receiver,
                melo_id,
                document_date,
                message_ref,
                ..
            } => {
                assert_eq!(
                    pid.as_u32(),
                    55042,
                    "adapter must extract PID 55042 from wire"
                );
                assert_eq!(
                    sender.as_str(),
                    NMSB_ID,
                    "adapter must extract sender GLN (nMSB) from NAD+MS"
                );
                assert_eq!(
                    receiver.as_str(),
                    NB_ID,
                    "adapter must extract receiver GLN (NB) from NAD+MR"
                );
                assert_eq!(
                    melo_id.as_str(),
                    MELO_ID,
                    "adapter must extract MeLo from IDE+24"
                );
                assert_eq!(
                    message_ref.as_str(),
                    unh_ref.as_str(),
                    "adapter must preserve UNH message_ref for APERAK orig_message_ref",
                );
                // Override validation_passed to bypass AHB profile check.
                DeviceChangeCommand::ReceiveUtilmd {
                    naechstmoeglich: false,
                    beauftragung: false,
                    document_number,
                    transaktionsgrund,
                    pid,
                    sender,
                    receiver,
                    melo_id,
                    device_id: DeviceId::new(DEVICE_ID),
                    document_date,
                    message_ref,
                    vorgangsnummer: Some("VG-E2E-001".to_owned()),
                    process_date: Some("20260401".to_owned()),
                    validation_passed: true,
                    validation_errors: vec![],
                    received_at: super::replay::RECEIVED_AT,
                }
            }
            _ => panic!("expected DeviceChangeCommand::ReceiveUtilmd"),
        };

        self.process
            .run(cmd, RunOptions::system())
            .await
            .expect("NB: execute ReceiveUtilmd 55042");
    }

    /// ERP action: dispatch positive or negative APERAK.
    ///
    /// Returns the `OutboxMessage` entries queued atomically with the
    /// `AperakDispatched` event so callers can assert on the outbox payload.
    ///
    /// `positive = true`  → APERAK accepted → state `AperakSent`
    /// `positive = false` → APERAK rejected → state `Rejected`
    async fn dispatch_aperak(&self, positive: bool, reason: Option<&str>) -> Vec<OutboxMessage> {
        let (_, outbox) = self
            .process
            .run(
                DeviceChangeCommand::DispatchAperak {
                    positive,
                    reason: reason.map(str::to_owned),
                },
                RunOptions::system(),
            )
            .await
            .map(|ran| (ran.events, ran.outbox))
            .expect("NB: execute DispatchAperak");
        outbox
    }

    /// ERP action: dispatch the **business** Bestätigung — UTILMD 55043
    /// carrying `E15` from `E_0201`.
    ///
    /// Distinct from [`Self::dispatch_aperak`], which only says the message
    /// was processable. Returns the outbox entries so callers can assert that a
    /// UTILMD, not an APERAK, reached the wire.
    async fn dispatch_antwort(&self, bestaetigt: bool, code: &str) -> Vec<OutboxMessage> {
        let (_, outbox) = self
            .process
            .run(
                DeviceChangeCommand::DispatchAntwort {
                    messlokation: None,
                    bestaetigt,
                    antwort_code: code.to_owned(),
                    bemerkung: None,
                    closure_includes_malo: None,
                    abweichender_termin: None,
                    vertragsbindung: None,
                    stammdaten: None,
                },
                RunOptions::system(),
            )
            .await
            .map(|ran| (ran.events, ran.outbox))
            .expect("NB: execute DispatchAntwort");
        outbox
    }

    /// ERP action: record physical completion of the meter device change.
    ///
    /// Issued after the nMSB confirms the device has been physically swapped.
    /// Transitions `AntwortGesendet` → `Completed`; an order that was only
    /// acknowledged and never answered cannot reach it.
    async fn complete_device_change(&self) {
        self.process
            .run(
                DeviceChangeCommand::Complete {
                    device_id: DeviceId::new(DEVICE_ID),
                },
                RunOptions::system(),
            )
            .await
            .expect("NB: execute Complete");
    }

    async fn state(&self) -> DeviceChangeState {
        self.process.state().await.unwrap()
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────────

store_scenario!(e2e_wim_geraetewechsel_positive_aperak);
/// WiM Gerätewechsel — the happy path in full
/// (PID 55042 → AperakSent → AntwortGesendet → Completed).
///
/// The NB acknowledges the UTILMD 55042 with an APERAK inside 45 minutes and
/// then answers it with a **UTILMD 55043** inside its 5-Werktage window. Both
/// legs are asserted here because sending only the first is the failure this
/// test exists to catch: the counterparty gets an acknowledged order, no
/// answer, and a Frist that lapses on a process both sides believe is running.
///
/// Per WiM AHB: Saturdays, Sundays and federal public holidays are not Werktage.
/// The MSB-Wechsel windows are 3 / 5 / 7 / 1 Werktage per Prüfidentifikator —
/// distinct from GPKE, which states a wall-clock instant on the 1. Werktag nach
/// dem ÜT, and from GeLi Gas, which runs to the Ablauf des 4. / 3. / 2. Werktags.
async fn e2e_wim_geraetewechsel_positive_aperak<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    // ── NB ERP: receive UTILMD 55042 ──────────────────────────────────────────
    nb.receive_utilmd(UTILMD_55042_BYTES).await;
    let state_after_receive = nb.state().await;
    assert!(
        matches!(state_after_receive, DeviceChangeState::ValidationPassed(_)),
        "NB must be ValidationPassed after ReceiveUtilmd 55042; got: {state_after_receive:?}"
    );

    // ── NB ERP: dispatch the positive answer (55042 → 5 WT) ──
    let aperak_outbox = nb.dispatch_aperak(true, None).await;
    // ── Assert APERAK outbox entry ─────────────────────────────────────────────
    assert_eq!(
        aperak_outbox.len(),
        1,
        "positive DispatchAperak must enqueue exactly one APERAK outbox entry"
    );
    let aperak = &aperak_outbox[0];
    assert_eq!(aperak.message_type.as_ref(), "APERAK");
    assert_eq!(
        aperak.recipient.as_ref(),
        NMSB_ID,
        "Aperak must be addressed to the nMSB sender"
    );
    // The APERAK is typed: an Anerkennungsmeldung naming the UTILMD
    // it acknowledges — never the UTILMD's own Prüfidentifikator.
    let payload = mako_engine::payload::AperakPayload::from_payload(&aperak.payload)
        .expect("an APERAK payload");
    assert!(!payload.is_fehler());
    assert!(
        !payload.is_fehler(),
        "a positive APERAK carries no error code"
    );
    let payload = aperak
        .payload
        .as_object()
        .expect("Aperak payload must be a JSON object");
    assert_eq!(
        payload["orig_message_ref"].as_str().unwrap(),
        "MSG-WIM-001",
        "outbox must reference the original UTILMD message"
    );
    let state_after_aperak = nb.state().await;
    assert!(
        matches!(state_after_aperak, DeviceChangeState::AperakSent(_)),
        "NB must be AperakSent after positive DispatchAperak; got: {state_after_aperak:?}"
    );

    // ── NB ERP: dispatch the business Bestätigung (UTILMD 55043) ──────────────
    let antwort_outbox = nb.dispatch_antwort(true, "E15").await;
    assert_eq!(antwort_outbox.len(), 1);
    let antwort = &antwort_outbox[0];
    assert_eq!(
        antwort.message_type.as_ref(),
        "UTILMD",
        "the business answer is a UTILMD, not an APERAK"
    );
    assert_eq!(antwort.recipient.as_ref(), NMSB_ID);
    let p = antwort
        .payload
        .as_object()
        .expect("UTILMD payload must be a JSON object");
    assert_eq!(p["pid"].as_u64().unwrap(), 55_043);
    assert_eq!(p["antwort_code"].as_str().unwrap(), "E15");
    // `antwort_codeliste` is the DE 1131 wire value — a WiM MSB-Wechsel answer
    // names an `S_00xx` list, not an EBD number. Which Entscheidungsbaum
    // produced the code is the event's `antwort_ebd`, not a wire key.
    assert_eq!(p["antwort_codeliste"].as_str().unwrap(), "S_0055");
    assert!(
        p.get("antwort_tree").is_none(),
        "the tree is the event's, not the wire's"
    );
    assert_eq!(p["melo"].as_str().unwrap(), MELO_ID);
    let state_after_antwort = nb.state().await;
    assert!(
        matches!(state_after_antwort, DeviceChangeState::AntwortGesendet(_)),
        "NB must be AntwortGesendet after the Bestätigung; got: {state_after_antwort:?}"
    );

    // ── NB ERP: record device change completion ────────────────────────────────
    nb.complete_device_change().await;

    let final_state = nb.state().await;
    assert!(
        matches!(final_state, DeviceChangeState::Completed(_)),
        "NB must be Completed after device change; got: {final_state:?}"
    );
    if let DeviceChangeState::Completed(data) = final_state {
        assert_eq!(data.melo_id.as_str(), MELO_ID);
        assert_eq!(data.incoming_msb.as_str(), NMSB_ID);
        assert_eq!(data.grid_operator.as_str(), NB_ID);
        assert_eq!(
            data.pruefidentifikator.as_u32(),
            55042,
            "persisted data must carry PID 55042"
        );
    }
}

store_scenario!(e2e_wim_geraetewechsel_negative_aperak);
/// WiM Gerätewechsel — negative APERAK path (PID 55042 → Rejected).
///
/// NB receives the UTILMD 55042 but rejects the Anmeldung (e.g. the Messlokation
/// is unknown at the NB, or the nMSB is not authorized for this grid area).
///
/// The negative answer runs on the same per-PID window as the positive one.
async fn e2e_wim_geraetewechsel_negative_aperak<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    // ── NB ERP: receive UTILMD 55042 ──────────────────────────────────────────
    nb.receive_utilmd(UTILMD_55042_BYTES).await;
    assert!(
        matches!(nb.state().await, DeviceChangeState::ValidationPassed(_)),
        "NB must be ValidationPassed after ReceiveUtilmd 55042"
    );

    // ── NB ERP: dispatch negative APERAK (nMSB not authorized) ───────────────
    let aperak_outbox = nb
        .dispatch_aperak(
            false,
            Some("nMSB nicht für diese Netzzuständigkeit registriert"),
        )
        .await;
    assert_eq!(
        aperak_outbox.len(),
        1,
        "negative DispatchAperak must also enqueue one APERAK outbox entry"
    );
    let aperak = &aperak_outbox[0];
    assert_eq!(aperak.message_type.as_ref(), "APERAK");
    assert_eq!(aperak.recipient.as_ref(), NMSB_ID);
    let typed = mako_engine::payload::AperakPayload::from_payload(&aperak.payload)
        .expect("an APERAK payload");
    assert!(typed.is_fehler());
    assert_eq!(
        typed.error_code.as_deref(),
        Some(mako_engine::erc::codes::Z29)
    );
    let payload = aperak
        .payload
        .as_object()
        .expect("Aperak payload must be a JSON object");
    assert!(
        payload["reason"]
            .as_str()
            .unwrap()
            .contains("Netzzuständigkeit"),
        "outbox payload must include rejection reason"
    );

    let final_state = nb.state().await;
    assert!(
        matches!(final_state, DeviceChangeState::Rejected { .. }),
        "NB must be Rejected after negative DispatchAperak; got: {final_state:?}"
    );
}

store_scenario!(e2e_wim_geraetewechsel_ahb_validation_failure);
/// WiM Gerätewechsel — AHB validation failure (PID 55042, malformed UTILMD).
///
/// If the received UTILMD 55042 fails AHB validation (e.g. missing mandatory
/// segments), the workflow must immediately transition to `Rejected` without
/// requiring a `DispatchAperak` step.
///
/// This is the built-in validation failure path in `ReceiveUtilmd`: when
/// `validation_passed = false` the workflow emits `Initiated` followed by
/// `Rejected` in a single batch.
async fn e2e_wim_geraetewechsel_ahb_validation_failure<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    // Construct the ReceiveUtilmd command directly with validation_passed=false
    // to simulate a malformed UTILMD 55042 that failed AHB profile checks.
    nb.process
        .run(
            DeviceChangeCommand::ReceiveUtilmd {
                naechstmoeglich: false,
                beauftragung: false,

                document_number: "BGM-TEST-1".to_owned(),
                transaktionsgrund: Some("E03".to_owned()),
                pid: Pruefidentifikator::new(55042).unwrap(),
                sender: MarktpartnerCode::new(NMSB_ID),
                receiver: MarktpartnerCode::new(NB_ID),
                melo_id: MeLo::new(MELO_ID),
                device_id: DeviceId::new(DEVICE_ID),
                document_date: "2025-01-15".to_owned(),
                message_ref: MessageRef::new("MSG-WIM-002"),
                vorgangsnummer: Some("VG-E2E-001".to_owned()),
                process_date: Some("20260401".to_owned()),
                validation_passed: false,
                validation_errors: vec!["UTILMD WiM missing RFF+Z13 Prüfidentifikator".to_owned()],
                received_at: super::replay::RECEIVED_AT,
            },
            RunOptions::system(),
        )
        .await
        .expect("ReceiveUtilmd with invalid message must not panic");

    let final_state = nb.state().await;
    assert!(
        matches!(final_state, DeviceChangeState::Rejected { .. }),
        "invalid UTILMD 55042 must reach Rejected without DispatchAperak; got: {final_state:?}"
    );
}
