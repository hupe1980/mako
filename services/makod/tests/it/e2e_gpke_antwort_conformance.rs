//! Every GPKE Antwortnachricht mako sends must pass its own AHB.
//!
//! `e2e_ahb_conformance.rs` validates BDEW's **example files**; it never
//! renders one. `e2e_outbox_render_contract.rs` renders and re-parses, which
//! proves the bytes are EDIFACT and not JSON — it does not ask whether the
//! Anwendungsfall is complete. Neither catches a 55002 Bestätigung — the answer
//! to the seeded 55001 (`tools/mako-seed`), the message the whole NB STP path
//! exists to produce — that renders and re-parses cleanly with any of these
//! AHB errors:
//!
//! - no `SG4 STS+7` Transaktionsgrund, or one echoing the Anmeldung's `ZW4`,
//!   which 55002 does not admit (`ZW6`/`ZW7`/`ZAP`);
//! - no `SG6 RFF+TN`, so nothing ties the answer to the Vorgang it answers;
//! - no `SG6 RFF+Z60`, so the LFN is not told which Produktpaket the NB will
//!   implement;
//! - behind `ZW7`, no `SG5 LOC+Z17` and no `SG8 SEQ+Z98`/`SEQ+ZF3` blocks, so
//!   the LFN learns neither the Messlokation nor its Messstellenbetreiber.
//!
//! Only the AHB says otherwise, so this renders each answer and validates it.

use edi_energy::EdiEnergyMessage as _;
use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
use mako_engine::outbox::OutboxMessage;
use makod::config::PartyConfig;
use makod::edifact_renderer::{RenderError, render_to_wire_bytes};
use makod::party_registry::MpIdRegistry;

const NB: &str = "9900357000004";
const LFN: &str = "9900987654321";
const MSB: &str = "9903456000009";
const MALO: &str = "51238696012";
const MELO: &str = "DE00056266802AO6G56M11SN51G21M24S";

fn registry() -> MpIdRegistry {
    MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: NB.to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: LFN.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("valid registry")
}

fn outbox(payload: serde_json::Value) -> OutboxMessage {
    OutboxMessage::new(
        StreamId::new("process/gpke-antwort-test"),
        ProcessId::new(),
        TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        "UTILMD",
        LFN,
        payload,
    )
}

/// The answer payload `GpkeSupplierChangeWorkflow` enqueues, per PID.
///
/// Built from [`mako_gpke::AntwortForm`] — the same table the workflow gates
/// on — so this cannot drift into testing a payload nothing produces. The
/// per-PID differences are the point: an Ablehnung carries no Lokation, no
/// date and no Produktpaket, and 55005/55006 carry no Ergänzung at all.
pub(super) fn antwort_payload(pid: u32, accepted: bool) -> serde_json::Value {
    let form = mako_gpke::AntwortForm::of(pid).unwrap_or_else(|| panic!("PID {pid} has a form"));
    let _ = accepted;
    let mut p = serde_json::json!({
        "pid":                     pid,
        "sender":                  NB,
        "receiver":                LFN,
        "antwort_code":            if form.lokationsdaten { "A51" } else { "A01" },
        // The Entscheidungsbaum the Antwortcode was resolved in: `E_0607` for
        // the Abmeldungs-Antworten, `E_0623`/`E_0622` for the Anmeldung's.
        "antwort_codeliste":       match pid {
            55005 | 55006 => "E_0607",
            _ if form.lokationsdaten => "E_0623",
            _ => "E_0622",
        },
        "document_code":           form.document_code,
        "referenz_vorgangsnummer": "VORGANG0001",
        "transaktionsgrund":       if matches!(pid, 55078 | 55080) { "E03" } else { "E01" },
        // Stated unconditionally, as the workflow does: the renderer drops it
        // where the column lists no place for the qualifier the PID rides.
        "process_date":            "20261001",
    });
    // `SG4 STS+7` DE 9013 element 3, exactly as the workflow decides it.
    let ergaenzung: Option<&str> = if form.klassifiziert_malo {
        Some("ZW7")
    } else {
        form.ergaenzung.or(if form.lokationsdaten {
            Some("ZW0") // 55078 echoes the erzeugende Anmeldung's own code
        } else {
            None
        })
    };
    if let Some(e) = ergaenzung {
        p["transaktionsgrund_ergaenzung"] = serde_json::json!(e);
    }
    if form.lokationsdaten {
        p["malo"] = serde_json::json!(MALO);
        p["geplantes_produktpaket"] = serde_json::json!("1");
        p["messlokationen"] = serde_json::json!([{
            "melo_id": MELO,
            "msb": { "mp_id": MSB, "rolle": "Z39", "grundlage": "Z19", "gmsb_mp_id": MSB },
        }]);
        p["malo_msb"] = serde_json::json!({ "mp_id": MSB, "rolle": "Z39", "grundlage": "Z19", "gmsb_mp_id": MSB });
    }
    p
}

fn render_and_validate(payload: serde_json::Value) -> String {
    let pid = payload["pid"].as_u64().expect("pid");
    let msg = outbox(payload);
    let rendered = render_to_wire_bytes(&msg, &registry())
        .unwrap_or_else(|e| panic!("PID {pid} must render: {e}"));
    let wire = String::from_utf8(rendered.bytes.clone()).expect("utf-8");
    let parsed = edi_energy::parse(&rendered.bytes).expect("rendered UTILMD must parse");
    let report = parsed.validate().expect("validation must run");
    assert!(
        report.is_sendable(),
        "PID {pid} does not pass its own AHB:\n{}\n{}",
        wire.replace('\'', "'\n"),
        report
            .sending_refusals()
            .map(|i| format!("  [{}] {}", i.rule_id.as_deref().unwrap_or("-"), i.message))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    wire
}

/// UTILMD AHB Strom 2.2, chap. 8.2, pp. 65–66.
#[test]
fn a_bounded_confirmation_restates_both_the_end_and_its_reason() {
    let mut payload = antwort_payload(55_002, true);
    payload["fixed_term"] = serde_json::json!({"end":"20261101","reason":"E03"});
    let wire = render_and_validate(payload);
    assert!(wire.contains("DTM+93:202610312300?+00:303"), "{wire}");
    assert!(wire.contains("STS+7++E01+ZW7+E03"), "{wire}");
}

/// UTILMD AHB Strom 2.2, chap. 8.3, pp. 84, 86, 92–93.
#[test]
fn the_dated_tranche_confirmation_renders_the_parent_id_and_exact_share() {
    use mako_engine::{
        types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
        workflow::Workflow,
    };
    use mako_gpke::{
        GpkeSupplierChangeWorkflow, SupplierChangeCommand, SupplierChangeEvent, SupplierChangeState,
    };
    let tranche_id = "10001234558";
    for case in ["ZW1", "ZW2"] {
        let state = [
            SupplierChangeEvent::Initiated {
                location_id: MaLo::new(if case == "ZW1" { tranche_id } else { MALO }),
                new_supplier: MarktpartnerCode::new(LFN),
                grid_operator: MarktpartnerCode::new(NB),
                document_date: "20261001".into(),
                fixed_term: None,
                process_date: "20261101".into(),
                transaktionsgrund: Some("E03".into()),
                transaktionsgrund_ergaenzung: Some(case.into()),
                tranchengroesse_prozent: (case == "ZW2").then(|| "37.50".into()),
                message_ref: MessageRef::new("MSG1"),
                vorgangsnummer: "VORGANG1".into(),
                produktpaket_id: Some("1".into()),
                pruefidentifikator: Pruefidentifikator::const_new(55_077),
            },
            SupplierChangeEvent::ValidationPassed {
                message_ref: MessageRef::new("MSG1"),
            },
        ]
        .iter()
        .fold(
            SupplierChangeState::default(),
            GpkeSupplierChangeWorkflow::apply,
        );
        let send = |antwort| {
            GpkeSupplierChangeWorkflow::handle(
                &state,
                SupplierChangeCommand::SendAntwort {
                    antwort,
                    obligations: vec![],
                    displacements: None,
                    lfa_lieferende: None,
                },
            )
        };
        let mut answer = mako_gpke::LfAntwort::zustimmung("A58", "E_0623").with_messlokation(
            MELO,
            mako_gpke::ZugeordneterMsb {
                mp_id: MSB.into(),
                rolle: "Z39".into(),
                grundlage: "Z19".into(),
                gmsb_mp_id: MSB.into(),
            },
        );
        assert!(send(answer.clone()).is_err());
        answer.tranche = Some(Box::new(mako_gpke::wechselprozesse::ConfirmedTranche {
            parent: MaLo::new(MALO),
            tranche: mako_gpke::NeuanlageTranche {
                tranche_id: MaLo::new(tranche_id),
                basis: "ZD1".into(),
                prozent: Some("37.5".into()),
            },
        }));
        if case == "ZW2" {
            let mut changed = answer.clone();
            changed.tranche.as_mut().unwrap().tranche.prozent = Some("38".into());
            assert!(send(changed).is_err());
        }
        let output = send(answer).unwrap();
        let payload = output
            .outbox
            .iter()
            .find(|msg| msg.message_type.as_ref() == "UTILMD")
            .unwrap();
        let wire = render_and_validate(payload.payload.clone());
        for segment in [
            format!("LOC+Z16+{MALO}"),
            format!("LOC+Z21+{tranche_id}"),
            "SEQ+Z15".into(),
            "CCI+Z37++ZD1".into(),
        ] {
            assert!(wire.contains(&segment), "{segment}: {wire}");
        }
        assert!(
            wire.contains("QTY+11:37.5:P1") || wire.contains("QTY+11:37,5:P1"),
            "{wire}"
        );
    }
}

/// 55002 — Bestätigung Anmeldung verbrauchende MaLo.
#[test]
fn bestaetigung_anmeldung_passes_the_ahb() {
    let wire = render_and_validate(antwort_payload(55002, true));

    // The answer's own classification, not the Anmeldung's `ZW4`.
    assert!(wire.contains("STS+7++E01+ZW7'"), "{wire}");
    // The Antwortcode with the Entscheidungsbaum it was resolved in.
    assert!(wire.contains("STS+E01++A51:E_0623'"), "{wire}");
    // What it answers, and which Produktpaket the NB will implement.
    assert!(wire.contains("RFF+TN:VORGANG0001'"), "{wire}");
    assert!(wire.contains("RFF+Z60:1'"), "{wire}");
    // Behind `ZW7`: the Messlokation, and the MSB of both Lokationen.
    assert!(wire.contains(&format!("LOC+Z17+{MELO}'")), "{wire}");
    assert!(wire.contains("SEQ+Z98'"), "{wire}");
    assert!(wire.contains("SEQ+ZF3'"), "{wire}");
    assert!(wire.contains(&format!("RFF+Z19:{MELO}'")), "{wire}");
    assert!(wire.contains(&format!("CAV+Z91:{MSB}::Z39:Z19'")), "{wire}");
    // `CAV+ZF0` has one place: the Messlokations-Datenblock.
    assert_eq!(wire.matches("CAV+ZF0:").count(), 1, "{wire}");
}

/// Validity is the receiver's question; what this file asks is whether the
/// answer may be sent. A Marktlokations-ID with a wrong check digit leaves the
/// 55002 valid — a Formatbedingung finding is a warning — and the receiver
/// answers it „Z35 Format nicht eingehalten" (APERAK AHB 1.1 Kap. 2.1.2.1,
/// S. 12), so it bars sending.
#[test]
fn a_formatbedingung_finding_bars_the_answer() {
    let mut payload = antwort_payload(55002, true);
    payload["malo"] = serde_json::json!("51238696782");
    let rendered = render_to_wire_bytes(&outbox(payload), &registry()).expect("renders");
    let report = edi_energy::parse(&rendered.bytes)
        .expect("parses")
        .validate()
        .expect("validation runs");
    assert!(report.is_valid(), "{:?}", report.errors());
    assert!(!report.is_sendable());
    assert!(
        report
            .sending_refusals()
            .filter_map(|i| i.rule_id())
            .any(|r| r.starts_with("FMT-55002-") && r.ends_with("-950")),
        "{:?}",
        report.sending_refusals().collect::<Vec<_>>()
    );
}

/// The other five Antwort-PIDs `response_pid_for` derives.
#[test]
fn every_derived_antwort_pid_passes_the_ahb() {
    for (pid, accepted) in [
        (55003, false), // Ablehnung Anmeldung verb. MaLo
        (55005, true),  // Bestätigung Abmeldung
        (55006, false), // Ablehnung Abmeldung
        (55078, true),  // Bestätigung Anmeldung erz. MaLo
        (55080, false), // Ablehnung Anmeldung erz. MaLo
    ] {
        render_and_validate(antwort_payload(pid, accepted));
    }

    // An Ablehnung states no Lokation: everything the NB would have told the
    // LFN about the Marktlokation is what it is declining to supply.
    let ablehnung = render_and_validate(antwort_payload(55003, false));
    assert!(!ablehnung.contains("LOC+"), "{ablehnung}");
    assert!(!ablehnung.contains("SEQ+"), "{ablehnung}");
    assert!(!ablehnung.contains("RFF+Z60"), "{ablehnung}");
    assert!(ablehnung.contains("STS+7++E01+ZW4'"), "{ablehnung}");
}

/// `ZW7` says the Marktlokation is metered. An answer that says so and names
/// no Messlokation is incomplete in a way only the counterparty would notice,
/// so the renderer refuses it here.
#[test]
fn a_gemessene_malo_without_its_messlokation_is_refused() {
    let mut payload = antwort_payload(55002, true);
    payload["messlokationen"] = serde_json::json!([]);

    match render_to_wire_bytes(&outbox(payload), &registry()) {
        Err(RenderError::MissingField { field, .. }) => {
            assert!(field.contains("messlokationen"), "{field}");
        }
        Err(other) => panic!("expected MissingField, got {other}"),
        Ok(r) => panic!(
            "a ZW7 answer with no Messlokation reached the wire: {}",
            String::from_utf8_lossy(&r.bytes)
        ),
    }
}

/// The `SG8` blocks a `ZW7` answer opens make „Zugeordneter Marktpartner" Muss.
#[test]
fn a_gemessene_malo_without_its_messstellenbetreiber_is_refused() {
    let mut payload = antwort_payload(55002, true);
    payload.as_object_mut().expect("object").remove("malo_msb");

    match render_to_wire_bytes(&outbox(payload), &registry()) {
        Err(RenderError::MissingField { field, .. }) => {
            assert!(field.contains("malo_msb"), "{field}");
        }
        Err(other) => panic!("expected MissingField, got {other}"),
        Ok(r) => panic!(
            "a ZW7 answer with no MSB reached the wire: {}",
            String::from_utf8_lossy(&r.bytes)
        ),
    }
}
