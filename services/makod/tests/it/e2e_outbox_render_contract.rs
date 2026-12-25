//! A market outbox entry must render as a valid EDIFACT interchange.
//!
//! The AS4 sender dead-letters an entry that cannot render. Rendering each
//! workflow payload and parsing the result detects mismatched fields before
//! a counterparty is left waiting for an answer.

use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
use mako_engine::outbox::OutboxMessage;
use makod::config::PartyConfig;
use makod::edifact_renderer::render_to_wire_bytes;
use makod::party_registry::MpIdRegistry;

const GNB: &str = "9870000000009";
const LFN: &str = "9871111111116";
const MALO: &str = "51238696012";
const MELO: &str = "DE0004096999000000000000000000009";

fn registry() -> MpIdRegistry {
    MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: GNB.to_owned(),
            roles: vec!["GNB".to_owned()],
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

/// A registry whose parties hold the roles a test's messages are sent in:
/// the renderer refuses a PID its sender's role may not send.
fn registry_with(parties: &[(&str, &str)]) -> MpIdRegistry {
    let parties: Vec<PartyConfig> = parties
        .iter()
        .enumerate()
        .map(|(i, (mp_id, role))| PartyConfig {
            mp_id: (*mp_id).to_owned(),
            roles: vec![(*role).to_owned()],
            primary: i == 0,
            agency: None,
            as4: None,
        })
        .collect();
    MpIdRegistry::from_config(&parties).expect("valid registry")
}

fn pid_of(bytes: &[u8]) -> u32 {
    use edi_energy::EdiEnergyMessage as _;
    edi_energy::parse(bytes)
        .expect("rendered bytes must parse as EDIFACT")
        .detect_pruefidentifikator()
        .expect("the rendered interchange must announce its Prüfidentifikator")
        .as_u32()
}

fn outbox(message_type: &str, recipient: &str, payload: serde_json::Value) -> OutboxMessage {
    OutboxMessage::new(
        StreamId::new("process/geli-gas-test"),
        ProcessId::new(),
        TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        message_type,
        recipient,
        payload,
    )
}

/// The Bestätigung Anmeldung NN (44002) must render and re-parse as UTILMD.
#[test]
fn gnb_bestaetigung_renders_to_parseable_utilmd() {
    let msg = outbox(
        "UTILMD",
        LFN,
        serde_json::json!({
            "pid":           44002,
            "malo":          MALO,
            "sender":        GNB,
            "receiver":      LFN,
            "document_date": "20261101",
            "process_date":  "20261101",
        }),
    );

    let rendered = render_to_wire_bytes(&msg, &registry())
        .expect("the GNB answer must have a renderer — it is a UTILMD interchange");

    assert_eq!(
        pid_of(&rendered.bytes),
        44002,
        "the wire message must carry the *answer* PID, not the Anfrage PID"
    );
}

/// The Ablehnung (44003) must render too — the rejection path is not special.
#[test]
fn gnb_ablehnung_renders_to_parseable_utilmd() {
    let msg = outbox(
        "UTILMD",
        LFN,
        serde_json::json!({
            "pid":           44003,
            "bemerkung":     "MaLo nicht im Netzgebiet",
            "malo":          MALO,
            "sender":        GNB,
            "receiver":      LFN,
            "document_date": "20261101",
            "process_date":  "20261101",
        }),
    );

    let rendered = render_to_wire_bytes(&msg, &registry()).expect("Ablehnung must render");
    assert_eq!(pid_of(&rendered.bytes), 44003);
}

/// The LFN reads a rendered GNB answer the way it was meant: a Bestätigung
/// accepts and an Ablehnung refuses. A refusal read as acceptance activates
/// supply on a Marktlokation the GNB turned down.
#[test]
fn the_lfn_reads_a_gnb_answer_as_what_it_says() {
    for (pid, accepted) in [(44002, true), (44003, false)] {
        let msg = outbox(
            "UTILMD",
            LFN,
            serde_json::json!({
                "pid":           pid,
                "malo":          MALO,
                "sender":        GNB,
                "receiver":      LFN,
                "document_date": "20261101",
                "process_date":  "20261101",
            }),
        );
        let rendered = render_to_wire_bytes(&msg, &registry()).expect("renders");
        let parsed = edi_energy::parse(&rendered.bytes).expect("parses");
        let fv = mako_engine::version::FormatVersion::new("FV2025-10-01");
        let cmd = makod::orchestrator::adapters::geli_gas_lf_anmeldung_registry()
            .dispatch(&parsed as &dyn std::any::Any, &fv)
            .expect("the LFN adapter reads the answer");
        let mako_geli_gas::GeliGasLfAnmeldungCommand::HandleAntwort { accepted: read, .. } = cmd
        else {
            panic!("{pid} is an answer");
        };
        assert_eq!(read, accepted, "PID {pid}");
    }
}

/// A GNB-initiated Anfrage (44007 Abmeldung NN vom NB) must render.
#[test]
fn gnb_initiated_anfrage_renders_to_parseable_utilmd() {
    let msg = outbox(
        "UTILMD",
        LFN,
        serde_json::json!({
            "pid":           44007,
            "malo":          MALO,
            "sender":        GNB,
            "receiver":      LFN,
            "document_date": "20261101",
            "process_date":  "20261101",
            "message_ref":   "MSG-001",
        }),
    );

    let rendered = render_to_wire_bytes(&msg, &registry()).expect("Anfrage must render");
    assert_eq!(pid_of(&rendered.bytes), 44007);
}

/// The cancellation names the original transaction (UTILMD AHB Gas 1.2 ch. 5.2, pp. 25–28).
#[test]
fn the_lf_stornierung_renders_to_parseable_utilmd() {
    use mako_engine::types::{MaLo, MarktpartnerCode, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_geli_gas::lf_anmeldung::GasDocument;
    use mako_geli_gas::{
        GeliGasLfAnmeldungCommand, GeliGasLfAnmeldungData, GeliGasLfAnmeldungState,
        GeliGasLfAnmeldungWorkflow,
    };
    let original = GeliGasLfAnmeldungState::Pending(GeliGasLfAnmeldungData {
        document: GasDocument {
            number: "ORIGINAL-DOC".into(),
            transaction: "ORIGINAL-TX".into(),
        },
        cancellation: None,
        pruefidentifikator: Pruefidentifikator::const_new(44_001),
        sender: MarktpartnerCode::new(LFN),
        receiver: MarktpartnerCode::new(GNB),
        malo_id: MaLo::new(MALO),
        process_date: "20261231".into(),
    });
    let out = GeliGasLfAnmeldungWorkflow::handle(
        &original,
        GeliGasLfAnmeldungCommand::RequestCancellation {
            document: GasDocument {
                number: "DOC-1".into(),
                transaction: "TX-1".into(),
            },
        },
    )
    .expect("the original accepts cancellation");
    let entry = out.outbox.first().expect("the Stornierung is sent");
    let msg = outbox(&entry.message_type, GNB, entry.payload.clone());
    let wire = render_to_wire_bytes(&msg, &registry()).expect("the 44022 must render as EDIFACT");
    let text = String::from_utf8_lossy(&wire.bytes);

    assert_eq!(pid_of(&wire.bytes), 44_022);
    assert!(text.contains("BGM+E01+DOC-1'"), "{text}");
    assert!(text.contains("IDE+24+TX-1'"), "{text}");
    assert!(text.contains("RFF+ACW:ORIGINAL-TX'"), "{text}");
    assert!(text.contains("STS+7++E05'"), "{text}");
    assert!(!text.contains("LOC+"), "{text}");
}

#[test]
fn the_old_intent_only_type_names_have_no_renderer() {
    for stale in ["UtilmdAnfrage", "UtilmdAntwort"] {
        let msg = outbox(
            stale,
            LFN,
            serde_json::json!({ "pid": 44002, "malo": MALO, "sender": GNB }),
        );
        assert!(
            render_to_wire_bytes(&msg, &registry()).is_err(),
            "{stale} must not gain a renderer — GeLi Gas emits plain `UTILMD` now, \
             and a message type only this crate understands cannot reach a partner"
        );
    }
}

// ── INSRPT ────────────────────────────────────────────────────────────────────

/// The mailed inspection result preserves the reviewed DOC and its TN predecessor.
#[test]
fn wim_inspection_result_preserves_the_reviewed_doc_and_reference() {
    use edi_energy::EdiEnergyMessage as _;
    let fixture =
        include_str!("../../../../crates/edi-energy/tests/fixtures/insrpt/valid/pid_23012_zs1.edi");
    let reviewed = fixture
        .lines()
        .filter(|l| !l.starts_with("UNB+") && !l.starts_with("UNZ+"))
        .collect::<String>();
    let msg = outbox(
        "INSRPT",
        "9900357000004",
        serde_json::json!({"sender":"4012345000023","receiver":"9900357000004","nachricht":reviewed}),
    );
    let rendered = render_to_wire_bytes(&msg, &registry()).expect("reviewed INSRPT renders");
    assert_eq!(pid_of(&rendered.bytes), 23012);
    assert!(
        std::str::from_utf8(&rendered.bytes)
            .unwrap()
            .contains("RFF+TN:REF23012'")
    );
    let parsed = edi_energy::parse(&rendered.bytes).expect("rendered INSRPT must parse");
    let report = parsed
        .validate_on_date(time::macros::date!(2026 - 11 - 01))
        .expect("validation runs");
    assert!(
        report.is_sendable(),
        "rendered INSRPT must satisfy the AHB, got: {:?}",
        report
            .iter_issues()
            .map(|i| format!(
                "{:?} {} {}",
                i.severity,
                i.rule_id.clone().unwrap_or_default(),
                i.message
            ))
            .collect::<Vec<_>>()
    );
}

// ── MSCONS SG6 LOC qualifiers ─────────────────────────────────────────────────

/// The MaBiS Summenzeitreihe must name its Meldepunkt and its
/// Bilanzierungsgebiet under **different** LOC qualifiers.
///
/// MSCONS AHB 3.2 gives PIDs 13003/13023 three SG6 LOC qualifiers: `172`
/// Meldepunkt (the MaBiS-Zählpunkt), `107` Bilanzierungsgebiet, `237`
/// Bilanzkreis. mako emitted the Bilanzierungsgebiet EIC under `172` and no
/// `107` at all — telling the BIKO a 16-character territory code was the
/// Meldepunkt, and omitting the territory. The message still parsed and still
/// validated, because both fields are free text at the MIG level.
#[test]
fn summenzeitreihe_separates_meldepunkt_from_bilanzierungsgebiet() {
    const MABIS_ZP: &str = "DE0004030099000000000000000012345";
    const BILANZIERUNGSGEBIET: &str = "11YAPG4CTRDNZ--P";

    let msg = outbox(
        "MSCONS",
        LFN,
        serde_json::json!({
            "pid": 13003,
            "mabis_zp_id": MABIS_ZP,
            "obis_code": "1-1:1.29.0",
            "balancing_period": "202606",
            "version": "20260714050000+00",
            "sender_mp_id": GNB,
            "receiver_mp_id": LFN,
            "intervals": [
                { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "7.5" },
            ],
        }),
    );

    let rendered = render_to_wire_bytes(&msg, &registry()).expect("13003 must render");
    let wire = String::from_utf8(rendered.bytes).expect("utf-8");

    assert!(
        wire.contains(&format!("LOC+172+{MABIS_ZP}")),
        "LOC+172 must carry the MaBiS-Zählpunkt:\n{wire}"
    );
    // No MSCONS place carries a Bilanzierungsgebiet: the MaBiS-Zählpunkt
    // identifies it, and a `LOC+107` would fit no place of the structure.
    assert!(!wire.contains("LOC+107"), "{wire}");
    assert!(
        !wire.contains(&format!("LOC+172+{BILANZIERUNGSGEBIET}")),
        "the Bilanzierungsgebiet must never appear as the Meldepunkt:\n{wire}"
    );
}

/// The rendered Summenzeitreihe satisfies its own column.
#[test]
fn the_rendered_summenzeitreihe_still_validates() {
    use edi_energy::EdiEnergyMessage as _;
    let msg = outbox(
        "MSCONS",
        LFN,
        serde_json::json!({
            "pid": 13003,
            "mabis_zp_id": "DE0004030099000000000000000012345",
            "obis_code": "1-1:1.29.0",
            "balancing_period": "202606",
            "version": "20260714050000+00",
            // A Strom Summenzeitreihe: BDEW-issued MP-IDs (`::293`).
            "sender_mp_id": "9900357000004",
            "receiver_mp_id": "9900077000006",
            "intervals": [
                { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "7.5" },
            ],
        }),
    );
    let rendered = render_to_wire_bytes(&msg, &registry()).expect("13003 must render");
    let parsed = edi_energy::parse(&rendered.bytes).expect("must parse");
    // Held against the release the message declares — the one in force on the
    // day it is rendered, which is what the receiver checks it against.
    let report = parsed.validate().expect("validation runs");
    assert!(
        report.is_sendable(),
        "rendered 13003 must satisfy the AHB, got: {:?}",
        report
            .iter_issues()
            .map(|i| format!(
                "{:?} {} {}",
                i.severity,
                i.rule_id.clone().unwrap_or_default(),
                i.message
            ))
            .collect::<Vec<_>>()
    );
}

/// **A WiM Ersteinbau status message is not a 21042.**
///
/// IFTSTA AHB: `LOC` is Muss on 21029/21030/21031, and each Anwendungsfall has
/// its own `BGM` Dokumentenart and `STS`. A renderer that shapes every IFTSTA
/// as the UC-4.4 Umsetzungsstatus (21042: `BGM+Z09`, `STS+Z21+105`
/// „Bestellung beendet") emits a message about a Bestellung when the workflow
/// meant a Vorabinformation zum Ersteinbau, and drops the Messlokation the AHB
/// marks Muss.
#[test]
fn an_ersteinbau_status_names_its_messlokation_and_its_own_anwendungsfall() {
    use mako_engine::types::{MarktpartnerCode, MeLo};
    use mako_engine::workflow::Workflow;
    use mako_wim::ersteinbau::{ErsteinbauCommand, ErsteinbauState, WimErsteinbauWorkflow};

    let out = WimErsteinbauWorkflow::handle(
        &ErsteinbauState::New,
        ErsteinbauCommand::SendVorabinformation {
            short_notice: None,
            sent_on: time::macros::date!(2026 - 01 - 01),
            gmsb: MarktpartnerCode::new(GNB),
            wmsb: MarktpartnerCode::new(LFN),
            melo_id: MeLo::new(MELO),
            umstellungszeitpunkt: time::macros::date!(2027 - 02 - 01),
            message_ref: mako_engine::types::MessageRef::new("MSG-1"),
        },
    )
    .expect("the Vorabinformation is accepted");

    let entry = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "IFTSTA")
        .expect("the Vorabinformation is an IFTSTA");
    let msg = outbox("IFTSTA", LFN, entry.payload.clone());
    // The gMSB announces the Ersteinbau.
    let wire = render_to_wire_bytes(&msg, &registry_with(&[(GNB, "GMSB")])).expect("renders");
    let text = String::from_utf8_lossy(&wire.bytes);

    // IFTSTA AHB 2.1 Kap. 6.7, the 21029 column.
    assert!(text.contains("BGM+Z09"), "{text}");
    assert!(
        text.contains(&format!("LOC+172+{MELO}")),
        "SG14 LOC+172 is Muss and carries the Zählpunktbezeichnung:\n{text}"
    );
    assert!(
        text.contains("STS+Z19+Z17"),
        "the Planungsstatus is „Ersteinbau iMS / geplant\u{201c}, not \u{201e}Bestellung / beendet\u{201c}:\n{text}"
    );
    assert!(
        text.contains("DTM+76:20270201:102"),
        "SG15 DTM+76 carries the planned Umstellungszeitpunkt in CCYYMMDD:\n{text}"
    );
    assert!(text.contains("RFF+Z13:21029"), "{text}");
}

/// Each 21029 retains its originating FV and preparation time across delivery retries.
#[test]
fn each_21029_renders_the_addressed_column_under_its_own_fv() {
    use edi_energy::EdiEnergyMessage as _;

    for (fv, release, prepared) in [
        (
            "FV2025-10-01",
            "2.0g",
            time::macros::datetime!(2026-08-24 12:34 UTC),
        ),
        (
            "FV2026-10-01",
            "2.1",
            time::macros::datetime!(2026-10-24 12:34 UTC),
        ),
    ] {
        for (role, price) in [
            ("MSB", None),
            ("NB", None),
            ("LF", Some("artikel_id")),
            ("LF", Some("preisschluesselstamm")),
        ] {
            let mut payload = serde_json::json!({
                "pid":21029, "sender":"9900077000006", "receiver":"9900357000004",
                "melo":MELO, "umstellungszeitpunkt":"20270415"
            });
            if let Some(qualifier) = price {
                payload["malo"] = MALO.into();
                payload["preisreferenz"] = serde_json::json!({(qualifier):"P1"});
            }
            let mut entry = outbox("IFTSTA", "9900357000004", payload);
            entry.created_at = prepared;
            entry.format_version = Some(mako_engine::version::FormatVersion::new(fv));
            let wire = render_to_wire_bytes(&entry, &registry()).unwrap();
            let text = std::str::from_utf8(&wire.bytes).unwrap();
            let stamp = format!("2026{:02}241234", prepared.month() as u8);
            assert!(
                text.contains(&format!("IFTSTA:D:18A:UN:{release}")),
                "{text}"
            );
            assert!(text.contains(&format!("DTM+137:{stamp}?+00:303")), "{text}");
            assert!(text.contains(&format!("+{}:1234+", &stamp[2..8])), "{text}");
            assert_eq!(text.contains("RFF+AVE:"), role == "LF");
            assert_eq!(text.contains("RFF+Z45:P1"), price == Some("artikel_id"));
            assert_eq!(
                text.contains("RFF+Z17:P1"),
                price == Some("preisschluesselstamm")
            );
            let parsed = edi_energy::parse(&wire.bytes).unwrap();
            let report = parsed
                .validate_on_date_with_partners(
                    mako_fristen::berlin_date(prepared),
                    &edi_energy::profile::PartnerContext::from_roles(
                        Some("MSB".into()),
                        Some(role.into()),
                    ),
                )
                .unwrap();
            assert!(
                report.sending_refusals().next().is_none(),
                "{fv} {role}: {report:?}"
            );
        }
    }
}

/// **An unreported MSB-Wechsel ends with the 21013 the NB owes.**
///
/// WiM Teil 1 Kap. 2.3.2 Nr. 16: with no Gesamtvorgang report after the
/// MSBN's window, the NB sends the „Mitteilung über das Scheitern des
/// Gesamtvorgangs". The lapse of that window queues it, and what it queues
/// renders to a 21013 the pre-send gate lets through — IFTSTA AHB 2.1
/// Kap. 6.2: `STS+Z10+Z13+E17`, `SG14 LOC+172`, `RFF+Z13:21013`.
#[test]
fn an_unreported_msb_wechsel_renders_a_sendable_21013() {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::ids::DeadlineId;
    use mako_engine::types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_wim::geraetewechsel::{
        DeviceChangeCommand as C, DeviceChangeState, GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL,
        WimDeviceChangeWorkflow as W,
    };

    const NB: &str = "9900357000004";
    const MSBN: &str = "9900077000006";
    let step = |state: DeviceChangeState, cmd: C| {
        let out = W::handle(&state, cmd).expect("accepted");
        let state = out.events.iter().fold(state, W::apply);
        (state, out)
    };
    let (state, _) = step(
        DeviceChangeState::default(),
        C::ReceiveUtilmd {
            naechstmoeglich: false,
            beauftragung: false,
            document_number: "BGM-TEST-1".into(),
            transaktionsgrund: Some("E03".to_owned()),
            pid: Pruefidentifikator::new(55_042).expect("valid"),
            sender: MarktpartnerCode::new(MSBN),
            receiver: MarktpartnerCode::new(NB),
            melo_id: MeLo::new(MELO),
            device_id: DeviceId::new("ZHR-1"),
            document_date: "20261102".to_owned(),
            message_ref: MessageRef::new("UTILMD-1"),
            vorgangsnummer: Some("VG-1".to_owned()),
            process_date: Some("20261201".to_owned()),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::macros::datetime!(2026-11-02 09:00 UTC),
        },
    );
    let (state, _) = step(
        state,
        C::DispatchAntwort {
            messlokation: None,
            closure_includes_malo: None,
            bestaetigt: true,
            antwort_code: "E15".to_owned(),
            bemerkung: None,
            abweichender_termin: None,
            vertragsbindung: None,
            stammdaten: None,
        },
    );
    let (_, fired) = step(
        state,
        C::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: GESAMTVORGANG_AUSBLEIBEN_WINDOW_LABEL.into(),
        },
    );
    let entry = fired
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "IFTSTA")
        .expect("the lapse queues the 21013");
    let msg = outbox("IFTSTA", entry.recipient.as_ref(), entry.payload.clone());
    let wire = render_to_wire_bytes(&msg, &registry()).expect("21013 renders");
    let text = String::from_utf8_lossy(&wire.bytes);
    assert!(text.contains("STS+Z10+Z13+E17"), "{text}");
    assert!(text.contains(&format!("LOC+172+{MELO}")), "{text}");
    assert!(text.contains("RFF+Z13:21013"), "{text}");
    assert!(
        text.contains(&format!("NAD+MR+{MSBN}")),
        "to the MSBN:\n{text}"
    );

    let report = edi_energy::parse(&wire.bytes)
        .expect("parses")
        .validate_on_date(mako_fristen::heute())
        .expect("validation runs");
    assert!(
        report.is_sendable(),
        "the pre-send gate refuses the 21013: {:?}",
        report.sending_refusals().collect::<Vec<_>>()
    );
}

/// **The 21011 reaches the MSBN, the MSBA and the LF, and each is sendable.**
///
/// IFTSTA AHB 2.1 Kap. 6.2 (S. 19) addresses the 21011 „NB an MSBN / MSBA /
/// LF"; WiM Teil 1 Kap. 2.3.2 Nr. 8, 14, 15 (S. 28–29) send it to the MSBN
/// and, parallel, the MSBA and the LF.
#[test]
fn a_refused_zuordnung_renders_a_sendable_21011_to_three_recipients() {
    use mako_engine::types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_wim::geraetewechsel::{
        DeviceChangeCommand as C, DeviceChangeState, IftstaReferenz, Informationsempfaenger,
        WimDeviceChangeWorkflow as W,
    };

    const NB: &str = "9900357000004";
    const MSBN: &str = "9900077000006";
    const MSBA: &str = "9900000000010";
    const LF: &str = "9900000000027";
    let step = |state: DeviceChangeState, cmd: C| {
        let out = W::handle(&state, cmd).expect("accepted");
        let state = out.events.iter().fold(state, W::apply);
        (state, out)
    };
    let (state, _) = step(
        DeviceChangeState::default(),
        C::ReceiveUtilmd {
            naechstmoeglich: false,
            beauftragung: false,
            document_number: "BGM-TEST-1".into(),
            transaktionsgrund: Some("E03".to_owned()),
            pid: Pruefidentifikator::new(55_042).expect("valid"),
            sender: MarktpartnerCode::new(MSBN),
            receiver: MarktpartnerCode::new(NB),
            melo_id: MeLo::new(MELO),
            device_id: DeviceId::new("ZHR-1"),
            document_date: "20261102".to_owned(),
            message_ref: MessageRef::new("UTILMD-1"),
            vorgangsnummer: Some("VG-1".to_owned()),
            process_date: Some("20261201".to_owned()),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::macros::datetime!(2026-11-02 09:00 UTC),
        },
    );
    let (state, _) = step(
        state,
        C::DispatchAntwort {
            messlokation: None,
            closure_includes_malo: None,
            bestaetigt: true,
            antwort_code: "E15".to_owned(),
            bemerkung: None,
            abweichender_termin: None,
            vertragsbindung: None,
            stammdaten: None,
        },
    );
    let (state, _) = step(
        state,
        C::RecordInformationsempfaenger {
            empfaenger: Informationsempfaenger {
                msba: Some(MarktpartnerCode::new(MSBA)),
                lf: Some(MarktpartnerCode::new(LF)),
            },
        },
    );
    let (state, _) = step(
        state,
        C::ReceiveGesamtvorgang {
            pid: Pruefidentifikator::new(21_010).expect("valid"),
            zuordnungsbeginn: Some("20261201".to_owned()),
            referenz: Some(IftstaReferenz {
                dokumentennummer: "IFT-0815".to_owned(),
                vorgangsnummer: "1".to_owned(),
            }),
            message_ref: MessageRef::new("IFT-UNH-1"),
            received_at: time::macros::datetime!(2026-12-01 09:00 UTC),
        },
    );
    let (_, out) = step(state, C::DispatchZuordnung { zugeordnet: false });
    let mut recipients = Vec::new();
    for entry in out
        .outbox
        .iter()
        .filter(|o| o.message_type.as_ref() == "IFTSTA")
    {
        let text = sendable_iftsta(entry.recipient.as_ref(), entry.payload.clone());
        assert!(text.contains("RFF+Z13:21011"), "{text}");
        assert!(text.contains("RFF+ACW:IFT-0815"), "{text}");
        assert!(
            text.contains(&format!("NAD+MR+{}", entry.recipient)),
            "{text}"
        );
        recipients.push(entry.recipient.to_string());
    }
    assert_eq!(recipients, [MSBN, MSBA, LF]);
}

/// **The GPKE Bearbeitungsstandsmeldung 21047 renders its own column.**
///
/// IFTSTA AHB 2.1 Kap. 7.7 (S. 61–63): `BGM+Z33`, `STS+Z43+Z47` resp.
/// `Z48` with the `E_0595` code, `RFF+Z13:21047` and `RFF+ACW` the answered
/// UTILMD's `IDE` DE 7402. The workflow's own outbox entry is what renders.
#[test]
fn a_bearbeitungsstand_renders_a_sendable_21047() {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_gpke::abrechnungsdaten::{
        AbrechnungsdatenCommand as C, AbrechnungsdatenState, GpkeAbrechnungsdatenWorkflow as W,
    };

    const NB: &str = "9900357000004";
    const LF: &str = "9900000000027";
    for (code, sendet, status) in [("A02", true, "Z47"), ("A01", false, "Z48")] {
        let out = W::handle(
            &AbrechnungsdatenState::default(),
            C::ReceiveRueckmeldung {
                original_transaction: None,
                pid: Pruefidentifikator::new(55_220).expect("valid"),
                sender: MarktpartnerCode::new(LF),
                receiver: MarktpartnerCode::new(NB),
                location_id: MaLo::new("51238696012"),
                document_date: "20261102".to_owned(),
                message_ref: MessageRef::new("UTILMD-1"),
                vorgangsnummer: "VG-4711".to_owned(),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("received");
        let state = out
            .events
            .iter()
            .fold(AbrechnungsdatenState::default(), W::apply);
        let out = W::handle(
            &state,
            C::SendBearbeitungsstand {
                antwort_code: code.to_owned(),
                codeliste: "E_0595".to_owned(),
                sendet_stammdatenaenderung: sendet,
                bemerkung: None,
            },
        )
        .expect("answered");
        let entry = out
            .outbox
            .iter()
            .find(|o| o.message_type.as_ref() == "IFTSTA")
            .expect("the 21047");
        let text = sendable_iftsta(entry.recipient.as_ref(), entry.payload.clone());
        assert!(text.contains("BGM+Z33"), "{text}");
        assert!(
            text.contains(&format!("STS+Z43+{status}+{code}:E_0595")),
            "{text}"
        );
        assert!(text.contains("RFF+Z13:21047"), "{text}");
        assert!(text.contains("RFF+ACW:VG-4711"), "{text}");
        assert!(
            !text.contains("LOC+"),
            "the column names no Lokation:\n{text}"
        );
    }
}

/// Render `payload` as an IFTSTA and hold it against the pre-send gate.
fn sendable_iftsta(recipient: &str, payload: serde_json::Value) -> String {
    use edi_energy::EdiEnergyMessage as _;
    let msg = outbox("IFTSTA", recipient, payload);
    let wire = render_to_wire_bytes(&msg, &registry()).expect("renders");
    let text = String::from_utf8_lossy(&wire.bytes).into_owned();
    let report = edi_energy::parse(&wire.bytes)
        .expect("parses")
        .validate_on_date(mako_fristen::heute())
        .expect("validation runs");
    assert!(
        report.is_sendable(),
        "the pre-send gate refuses it: {:?}\n{text}",
        report.sending_refusals().collect::<Vec<_>>()
    );
    text
}

/// **Each Gesamtvorgang IFTSTA renders its own column.** IFTSTA AHB 2.1
/// Kap. 6.2: 21009 / 21013 `STS+Z10+Z13`, 21010 / 21012 `STS+Z10+Z14` with
/// `DTM+293` the takeover instant, 21011 / 21012 `RFF+ACW` / `RFF+ADY` naming
/// the report they answer, 21011 its `E_0232` code under `S_0057` (Strom) or
/// `G_0055` (Gas), 21013 `E17`. None of them is the 21042 `STS+Z21+105`.
#[test]
fn every_gesamtvorgang_iftsta_renders_its_own_column() {
    const NB: &str = "9900357000004";
    const MSBN: &str = "9900077000006";
    let base = |pid: u32, sender: &str, receiver: &str| {
        serde_json::json!({
            "pid": pid, "sender": sender, "receiver": receiver,
            "melo": MELO, "sparte": "strom",
        })
    };
    let mut p = base(21_009, MSBN, NB);
    let t = sendable_iftsta(NB, p.clone());
    assert!(
        t.contains("STS+Z10+Z13'") && t.contains("RFF+Z13:21009"),
        "{t}"
    );

    p = base(21_010, MSBN, NB);
    p["zuordnungsbeginn"] = "20261201".into();
    let t = sendable_iftsta(NB, p);
    assert!(t.contains("STS+Z10+Z14'"), "{t}");
    assert!(
        t.contains("DTM+293:202611302300?+00:303"),
        "00:00 Uhr des 01.12. in Strom:\n{t}"
    );

    p = base(21_011, NB, MSBN);
    p["referenz_nachricht"] = "IFT-0815".into();
    p["referenz_vorgang"] = "1".into();
    p["antwort_code"] = "Z66".into();
    p["antwort_codeliste"] = "S_0057".into();
    let t = sendable_iftsta(MSBN, p);
    assert!(t.contains("STS+Z10+Z13+Z66:S_0057"), "{t}");
    assert!(
        t.contains("RFF+ACW:IFT-0815") && t.contains("RFF+ADY:1"),
        "{t}"
    );

    p = base(21_012, NB, MSBN);
    p["referenz_nachricht"] = "IFT-0815".into();
    p["referenz_vorgang"] = "1".into();
    p["zuordnungsbeginn"] = "20261201".into();
    let t = sendable_iftsta(MSBN, p);
    assert!(
        t.contains("STS+Z10+Z14'") && t.contains("RFF+ACW:IFT-0815"),
        "{t}"
    );
    assert!(t.contains("DTM+293:202611302300?+00:303"), "{t}");

    let t = sendable_iftsta(MSBN, base(21_013, NB, MSBN));
    assert!(t.contains("STS+Z10+Z13+E17'"), "{t}");
}

/// A Gas 21011 names its code under `G_0055` and dates nothing: the Gas
/// codelist rides where the MP-ID in `NAD+MR` is a Gas one (`[493]`).
#[test]
fn a_gas_21011_names_its_code_under_g_0055() {
    let t = sendable_iftsta(
        LFN,
        serde_json::json!({
            "pid": 21_011, "sender": GNB, "receiver": LFN, "melo": MELO,
            "sparte": "gas", "referenz_nachricht": "IFT-1", "referenz_vorgang": "1",
            "antwort_code": "Z66", "antwort_codeliste": "G_0055",
        }),
    );
    assert!(t.contains("STS+Z10+Z13+Z66:G_0055"), "{t}");
}

/// **An IFTSTA PID without its own renderer arm is refused**, never rendered
/// in another Anwendungsfall's shape.
#[test]
fn an_unlisted_iftsta_pid_is_refused() {
    let msg = outbox(
        "IFTSTA",
        LFN,
        serde_json::json!({ "pid": 21_007, "sender": GNB, "receiver": LFN, "melo": MELO }),
    );
    let Err(refused) = render_to_wire_bytes(&msg, &registry()) else {
        panic!("21007 has no renderer arm and must be refused");
    };
    assert!(format!("{refused:?}").contains("21007"), "{refused:?}");
}

/// The `E_0233` answers name their Prüfschritt and their cluster's own status.
///
/// 21030 „zugestimmt" (`Z30`) and 21031 „widersprochen" (`Z31`) — IFTSTA AHB
/// 2.1 Kap. 6.7 pins one DE 4405 per Anwendungsfall, and Bedingungen
/// `[47]`/`[48]` pin the DE 9013 code to that Anwendungsfall's EBD cluster.
#[test]
fn the_ersteinbau_answers_carry_their_status_and_their_e_0233_code() {
    for (pid, sts, code) in [(21_030_u32, "Z30", "A01"), (21_031, "Z31", "A04")] {
        let msg = outbox(
            "IFTSTA",
            GNB,
            serde_json::json!({
                "pid": pid,
                "sender": LFN,
                "receiver": GNB,
                "melo": MELO,
                "antwort_code": code,
                "antwort_codeliste": "E_0233",
                "referenz_nachricht": "IFT-21029-1",
                "referenz_vorgang": "1",
            }),
        );
        // The wMSB answers the gMSB's 21029.
        let wire = render_to_wire_bytes(&msg, &registry_with(&[(LFN, "GMSB")])).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(
            text.contains(&format!("STS+Z19+{sts}+{code}:E_0233")),
            "{pid} wants STS+Z19+{sts}+{code}:E_0233:\n{text}"
        );
        assert!(text.contains(&format!("LOC+172+{MELO}")), "{text}");
    }
}

/// **`SG4 STS+E01` DE 1131 has one payload key across every domain crate.**
///
/// The renderers read `antwort_codeliste` and nothing else. A domain crate that
/// spells the wire value differently loses DE 1131 silently: the answer still
/// renders, still parses, and no longer says which Entscheidungsbaum produced
/// its code — which is the only disambiguator where one answer PID carries
/// several trees (55003 carries `E_0622` and `E_0623`, 55239 carries `E_0510`
/// and `E_0513`, ORDRSP 19005/19006 carry four).
///
/// `antwort_tree` is the other half of the pair and deliberately *not* a wire
/// key: it records which tree resolved the code, which for Gas — whose
/// Codelisten the MIG does not name in the segment — is the only thing there is.
#[test]
fn de_1131_is_spelled_one_way_across_the_workspace() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root");

    let mut offenders = Vec::new();
    for dir in ["crates", "services"] {
        let mut stack = vec![root.join(dir)];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "target") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let Ok(src) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    if src.contains("\"antwort_ebd\"") {
                        offenders.push(
                            path.strip_prefix(&root)
                                .unwrap_or(&path)
                                .display()
                                .to_string(),
                        );
                    }
                }
            }
        }
    }
    offenders.sort();
    assert!(
        offenders.is_empty(),
        "these files spell the DE 1131 payload key \"antwort_ebd\"; the renderers read \
         \"antwort_codeliste\", so the Codeliste is dropped on the way to the wire:\n  {}",
        offenders.join("\n  ")
    );
}

/// **A MaBiS-ZP lifecycle answer must reach the wire.**
///
/// UTILMD 55064 answers the Aktivierung/Deaktivierung of a MaBiS-Zählpunkt
/// (BK6-24-174 Anlage 3). The object it names is a **MaBiS-Zählpunkt**, not a
/// Marktlokation, so it rides `SG5 LOC+Z15` — and the Antwortcode is read
/// against the tree that published it, of which 55064 has twelve.
#[test]
fn a_mabis_zp_answer_renders_to_parseable_utilmd() {
    use mako_engine::types::{MarktpartnerCode, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_mabis::zp_lifecycle::{
        MabisZpLifecycleWorkflow, ZpLifecycleCommand, ZpLifecycleState,
    };

    const ZP: &str = "DE0004096999000000000000000000009";

    let received = ZpLifecycleCommand::ReceiveAnfrage {
        original: mako_mabis::zp_lifecycle::ZpRequestReference {
            document: "DOC-1".into(),
            transaction: "TX-1".into(),
            related_point: None,
        },
        pid: Pruefidentifikator::const_new(55_062),
        serie: mako_mabis::ZpSerie::NetzzeitreiheNachbarNb,
        vorgang: mako_mabis::zp_lifecycle::ZpVorgang::Aktivierung,
        mabis_zp_id: ZP.to_owned(),
        sender: MarktpartnerCode::new(GNB),
        receiver: MarktpartnerCode::new(LFN),
        document_date: "20270101".to_owned(),
        billing_period: mako_engine::types::BillingPeriod::new("202701"),
        message_ref: mako_engine::types::MessageRef::new("MSG-1"),
        validation_passed: true,
        validation_errors: Vec::new(),
    };
    let opened = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, received)
        .expect("the Anfrage is accepted");
    let state = opened
        .events
        .iter()
        .fold(ZpLifecycleState::New, MabisZpLifecycleWorkflow::apply);

    let out = MabisZpLifecycleWorkflow::handle(
        &state,
        ZpLifecycleCommand::SendAntwort {
            bestaetigt: true,
            grund: None,
        },
    )
    .expect("the answer is accepted");

    let entry = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "UTILMD")
        .expect("the answer is a UTILMD");
    let msg = outbox("UTILMD", GNB, entry.payload.clone());
    // The verantwortliche NB answers its benachbarter NB's 55062.
    let wire = render_to_wire_bytes(&msg, &registry_with(&[(LFN, "NB")]))
        .expect("the MaBiS-ZP answer must render as EDIFACT");
    let text = String::from_utf8_lossy(&wire.bytes);
    assert!(
        text.contains(&format!("LOC+Z15+{ZP}")),
        "a MaBiS-Zählpunkt rides LOC+Z15, never LOC+Z16:\n{text}"
    );
}

/// **A MaBiS Korrekturliste renders as an `IDE+Z01` list.**
///
/// UTILMD AHB Strom 2.2 Kap. 13.4: the head *is* the Geschäftsvorfall
/// („Alle aufgelisteten IDE+24 sind Bestandteil des Geschäftsvorfalls",
/// Bedingung `[564]`) and each disputed Marktlokation is a member under it.
/// Rendering the head alone would state „keine Korrekturen" — the
/// reconciliation the sender did not give.
#[test]
fn a_mabis_korrekturliste_renders_as_a_list_with_its_positions() {
    use mako_engine::types::MarktpartnerCode;
    use mako_engine::workflow::Workflow;
    use mako_mabis::listenabgleich::Korrekturposition;
    use mako_mabis::listenabgleich::{
        ListenabgleichCommand, ListenabgleichState, MabisListenabgleichWorkflow,
    };
    use mako_pruefung::mabis::Korrekturgrund;

    const ZP: &str = "DE0004096999000000000000000000009";
    const MALO_2: &str = "51238696781";

    let opened = MabisListenabgleichWorkflow::handle(
        &ListenabgleichState::New,
        ListenabgleichCommand::ReceiveListe {
            original_order: None,
            pid: mako_engine::types::Pruefidentifikator::const_new(55_065),
            mabis_zaehlpunkt: ZP.to_owned(),
            zeitreihen_version: "20270115T090000000".to_owned(),
            listennummer: "LST-1".to_owned(),
            sender: MarktpartnerCode::new(GNB),
            receiver: MarktpartnerCode::new(LFN),
            billing_period: mako_engine::types::BillingPeriod::new("202701"),
            message_ref: mako_engine::types::MessageRef::new("MSG-1"),
            validation_passed: true,
            validation_errors: Vec::new(),
        },
    )
    .expect("the list is accepted");
    let state = opened
        .events
        .iter()
        .fold(ListenabgleichState::New, MabisListenabgleichWorkflow::apply);

    let out = MabisListenabgleichWorkflow::handle(
        &state,
        ListenabgleichCommand::SendKorrektur {
            positionen: vec![
                Korrekturposition {
                    referenz_vorgangsnummer: Some("ORIGINAL-1".to_owned()),
                    member: mako_engine::payload::ListenMitglied {
                        malo: MALO.to_owned(),
                        ..Default::default()
                    },
                    grund: Korrekturgrund::Entfallen,
                },
                Korrekturposition {
                    referenz_vorgangsnummer: Some("ORIGINAL-1".to_owned()),
                    member: mako_engine::payload::ListenMitglied {
                        malo: MALO_2.to_owned(),
                        ..Default::default()
                    },
                    grund: Korrekturgrund::FalscheZuordnung,
                },
            ],
            sender_rolle: "NB".to_owned(),
            anforderungsart: Some(mako_mabis::listenabgleich::Anforderungsart::Einzelanforderung),
        },
    )
    .expect("the Korrekturliste is accepted");

    let entry = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "UTILMD")
        .expect("the Korrekturliste is a UTILMD");
    let msg = outbox("UTILMD", GNB, entry.payload.clone());
    let wire =
        render_to_wire_bytes(&msg, &registry()).expect("the Korrekturliste must render as EDIFACT");
    let text = String::from_utf8_lossy(&wire.bytes);

    // Message level: `BGM+Z05` Clearingliste and the Bilanzierungsmonat in 610.
    assert!(text.contains("BGM+Z05+"), "{text}");
    assert!(text.contains("DTM+157:202701:610"), "{text}");
    // The head: the list, its Zählpunkt, the PID, the answered list's number,
    // and the Version der Zeitreihe.
    assert!(text.contains("IDE+Z01+LST-1-K"), "{text}");
    assert!(text.contains(&format!("LOC+Z15+{ZP}")), "{text}");
    assert!(text.contains("RFF+Z13:55066"), "{text}");
    assert!(text.contains("RFF+TN:LST-1"), "{text}");
    assert!(text.contains("SEQ+Z22"), "{text}");
    assert!(text.contains("RFF+AUU:20270115T090000000"), "{text}");
    // Both members, each with its own Antwortcode and Marktlokation.
    assert_eq!(
        text.matches("IDE+24+").count(),
        2,
        "one Vorgang per position:\n{text}"
    );
    assert!(text.contains(&format!("LOC+Z16+{MALO}")), "{text}");
    assert!(text.contains(&format!("LOC+Z16+{MALO_2}")), "{text}");
    assert_eq!(
        text.matches("STS+E01++").count(),
        2,
        "the Antwortcode is per position, not per list:\n{text}"
    );
    assert!(text.contains(":E_0047"), "DE 1131 names the tree:\n{text}");
    // The head carries no `STS+E01` of its own — Bedingung [238] makes the two
    // mutually exclusive, and a head status means the whole list was refused.
    assert!(
        !text.contains("IDE+Z01+LST-1-K'STS+E01"),
        "a list with positions carries no head status:\n{text}"
    );
    // It parses back.
    assert_eq!(pid_of(&wire.bytes), 55_066);
}

/// **A Gesamtablehnung renders: it names no Marktlokation by design.**
///
/// The cluster that carries no positions — the Abonnement was never ordered,
/// the version is not admitted, the Zeitraum is implausible. It refuses the
/// whole list, so there is nothing per-Marktlokation to say, and the single
/// Vorgang this renderer emits is the right shape for it.
#[test]
fn a_mabis_gesamtablehnung_renders_to_parseable_utilmd() {
    use mako_engine::types::MarktpartnerCode;
    use mako_engine::workflow::Workflow;
    use mako_mabis::listenabgleich::{
        ListenabgleichCommand, ListenabgleichState, MabisListenabgleichWorkflow,
    };

    let opened = MabisListenabgleichWorkflow::handle(
        &ListenabgleichState::New,
        ListenabgleichCommand::ReceiveListe {
            original_order: None,
            pid: mako_engine::types::Pruefidentifikator::const_new(55_065),
            mabis_zaehlpunkt: "DE0004096999000000000000000000009".to_owned(),
            zeitreihen_version: "20270115T090000000".to_owned(),
            listennummer: "LST-1".to_owned(),
            sender: MarktpartnerCode::new(GNB),
            receiver: MarktpartnerCode::new(LFN),
            billing_period: mako_engine::types::BillingPeriod::new("202701"),
            message_ref: mako_engine::types::MessageRef::new("MSG-1"),
            validation_passed: true,
            validation_errors: Vec::new(),
        },
    )
    .expect("the list is accepted");
    let state = opened
        .events
        .iter()
        .fold(ListenabgleichState::New, MabisListenabgleichWorkflow::apply);

    let out = MabisListenabgleichWorkflow::handle(
        &state,
        ListenabgleichCommand::SendGesamtAblehnung {
            // `E_0004` — the tree a 55065 is answered out of when the **ÜNB**
            // distributed it under a gültige Abonnierung, with a whole-list
            // Abonnement Prüfschritt.
            sender_rolle: "ÜNB".to_owned(),
            anforderungsart: Some(mako_mabis::listenabgleich::Anforderungsart::Abonnement),
            abonnement_bestellt: Some(false),
            zeitraum_plausibel: Some(true),
            mabis_zp_passt: Some(true),
            version_zugelassen: Some(true),
            innerhalb_clearingphase: Some(true),
        },
    )
    .expect("the Gesamtablehnung is accepted");

    let entry = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "UTILMD")
        .expect("the Gesamtablehnung is a UTILMD");
    let msg = outbox("UTILMD", GNB, entry.payload.clone());
    let wire = render_to_wire_bytes(&msg, &registry())
        .expect("a positionless Ablehnung must render as EDIFACT");
    let text = String::from_utf8_lossy(&wire.bytes);
    assert!(
        text.contains("STS+E01++"),
        "the Antwortcode is on the wire:\n{text}"
    );
}

/// **A Zählerstand Anfrage is answered with a sendable 13017.**
///
/// A 17102 with `IMD++Z12` asks for Zählerstände (ORDERS AHB 1.1b Kap.
/// 4.1.2.1, S. 14); its answer is MSCONS 13017 (Anwendungsübersicht 4.0 lfd.
/// Nr. 25700), whose column (MSCONS AHB 3.2 Kap. 6.3.1, S. 23–29) names the
/// Messlokation in `SG6 LOC+172` with its Zähler in `SG7 RFF+MG` — or, for a
/// value from the iMS, no ID and the Konfigurations-ID in `SG7 RFF+AGK` —
/// one `SG9 LIN`/`PIA` per OBIS, `SG10 QTY` with the Gültigkeitsdatum `DTM+7`
/// (a day boundary, `[UB1]`) and on a wahrer Wert the Ablesedatum `DTM+9`.
#[test]
fn a_zaehlerstand_anfrage_is_answered_with_a_sendable_13017() {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::payload::MsconsZaehlerstand;
    use mako_engine::types::{MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_gpke::datenabruf_msb::{
        DatenabrufMsbCommand as C, DatenabrufMsbState, GpkeDatenabrufMsbWorkflow as W, WerteAnfrage,
    };

    const MSB: &str = "9900555000005";
    const LF: &str = "9900357000004";
    let stand = |obis: &str, ersatz: bool, ablesung: bool| MsconsZaehlerstand {
        obis_code: obis.to_owned(),
        quantity: "12345.000".to_owned(),
        gueltig: "2026-11-01".to_owned(),
        ablesedatum: ablesung.then(|| "2026-11-01".to_owned()),
        ausfuehrungszeitpunkt: ablesung.then(|| "202611010815".to_owned()),
        ersatzwert: ersatz,
        ersatzwert_verfahren: ersatz.then(|| "Z88".to_owned()),
        ersatzwert_grund: ersatz.then(|| "Z74".to_owned()),
    };
    for (geraet, konfiguration, staende) in [
        (
            Some("ZHR-4711"),
            None,
            vec![
                stand("1-1:1.8.1", false, true),
                stand("1-1:1.8.2", true, false),
            ],
        ),
        (None, Some("KONF-1"), vec![stand("1-1:1.8.0", false, false)]),
    ] {
        let out = W::handle(
            &DatenabrufMsbState::default(),
            C::ReceiveAnfrage {
                pid: Pruefidentifikator::new(17_102).expect("valid"),
                anfrage: WerteAnfrage {
                    anfragender: MarktpartnerCode::new(LF),
                    empfaenger: MarktpartnerCode::new(MSB),
                    bgm: "7".to_owned(),
                    leistung: Some("Z12".to_owned()),
                    dokumentennummer: "ANF-4712".to_owned(),
                    lokation_id: MELO.to_owned(),
                    message_ref: MessageRef::new("ORD-2"),
                },
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("received");
        let state = out
            .events
            .iter()
            .fold(DatenabrufMsbState::default(), W::apply);
        let out = W::handle(
            &state,
            C::SendZaehlerstaende {
                geraetenummer: geraet.map(str::to_owned),
                konfigurations_id: konfiguration.map(str::to_owned),
                staende,
                message_ref: MessageRef::new("MSC-2"),
            },
        )
        .expect("answered");
        let ende = out.events.iter().fold(state, W::apply);
        assert!(ende.is_terminal(), "{ende:?}");
        let entry = out
            .outbox
            .iter()
            .find(|o| o.message_type.as_ref() == "MSCONS")
            .expect("the Zählerstände ride an MSCONS");
        let msg = outbox("MSCONS", entry.recipient.as_ref(), entry.payload.clone());
        let wire = render_to_wire_bytes(&msg, &registry()).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes).into_owned();
        assert_eq!(pid_of(&wire.bytes), 13_017, "{text}");
        assert!(text.contains("BGM+7+"), "{text}");
        assert!(text.contains("RFF+AGI:ANF-4712"), "{text}");
        assert!(
            text.contains("DTM+7:202610312300?+00:303"),
            "Gültigkeit 01.11. 00:00 MEZ:\n{text}"
        );
        match geraet {
            Some(g) => {
                assert!(text.contains(&format!("LOC+172+{MELO}")), "{text}");
                assert!(text.contains(&format!("RFF+MG:{g}")), "{text}");
                assert!(text.contains("DTM+9:20261101:102"), "{text}");
                assert!(
                    text.contains("DTM+60:202611010815?+00:303"),
                    "the Gerätewechsel's Ausführungszeitpunkt:\n{text}"
                );
                assert!(text.contains("QTY+67:12345.000"), "{text}");
                assert!(text.contains("STS+Z32++Z88"), "{text}");
            }
            None => {
                assert!(!text.contains(&format!("LOC+172+{MELO}")), "{text}");
                assert!(text.contains("RFF+AGK:KONF-1"), "{text}");
            }
        }
        let report = edi_energy::parse(&wire.bytes)
            .expect("parses")
            .validate_on_date(mako_fristen::heute())
            .expect("validation runs");
        assert!(
            report.is_sendable(),
            "the pre-send gate refuses the 13017: {:?}\n{text}",
            report.sending_refusals().collect::<Vec<_>>()
        );
    }
}

/// **The values of an Anfrage von Werten render as a sendable Lastgang.**
///
/// The MSB answers a 17102 asking for Lastgangdaten (`BGM+7`, `IMD++Z11`) with
/// MSCONS 13018 and one for `BGM+Z48` with 13025 (Anwendungsübersicht der
/// Prüfidentifikatoren 4.0 lfd. Nr. 25670; ORDERS AHB 1.1b Kap. 4.1.2.1,
/// S. 14). MSCONS AHB 3.2 Kap. 7.2.2 (S. 69–75): `UNB` DE 0026 `TL`, `BGM+7`,
/// `SG1 RFF+AGI` the 17102's `BGM` DE 1004, `SG6 LOC+172` and the
/// Messperiode `DTM+163`/`164`. The workflow's own entry is what renders.
#[test]
fn an_anfrage_von_werten_is_answered_with_a_sendable_lastgang() {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::types::{MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow;
    use mako_gpke::datenabruf_msb::{
        DatenabrufMsbCommand as C, DatenabrufMsbState, GpkeDatenabrufMsbWorkflow as W, WerteAnfrage,
    };

    const MSB: &str = "9900555000005";
    const LF: &str = "9900357000004";
    for (bgm, leistung, lokation, mscons) in [
        ("7", Some("Z11"), MELO, 13_018_u32),
        ("Z48", None, "51238696012", 13_025),
    ] {
        let out = W::handle(
            &DatenabrufMsbState::default(),
            C::ReceiveAnfrage {
                pid: Pruefidentifikator::new(17_102).expect("valid"),
                anfrage: WerteAnfrage {
                    anfragender: MarktpartnerCode::new(LF),
                    empfaenger: MarktpartnerCode::new(MSB),
                    bgm: bgm.to_owned(),
                    leistung: leistung.map(str::to_owned),
                    dokumentennummer: "ANF-4711".to_owned(),
                    lokation_id: lokation.to_owned(),
                    message_ref: MessageRef::new("ORD-1"),
                },
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("received");
        let state = out
            .events
            .iter()
            .fold(DatenabrufMsbState::default(), W::apply);
        let wert = |from: &str, to: &str| mako_engine::payload::MsconsRead {
            quantity_kwh: "1.250".to_owned(),
            dtm_from: from.to_owned(),
            dtm_to: to.to_owned(),
            obis_code: Some("1-1:1.29.0".to_owned()),
            ersatzwert: false,
        };
        let out = W::handle(
            &state,
            C::SendWerte {
                werte: vec![
                    wert("202611012300+00", "202611012315+00"),
                    wert("202611012315+00", "202611012330+00"),
                ],
                message_ref: MessageRef::new("MSC-1"),
            },
        )
        .expect("answered");
        let ende = out.events.iter().fold(state, W::apply);
        assert!(ende.is_terminal(), "{ende:?}");
        let entry = out
            .outbox
            .iter()
            .find(|o| o.message_type.as_ref() == "MSCONS")
            .expect("the values ride an MSCONS");
        let msg = outbox("MSCONS", entry.recipient.as_ref(), entry.payload.clone());
        let wire = render_to_wire_bytes(&msg, &registry()).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes).into_owned();
        assert_eq!(pid_of(&wire.bytes), mscons, "{text}");
        assert!(text.contains("RFF+AGI:ANF-4711"), "{text}");
        assert!(text.contains(&format!("LOC+172+{lokation}")), "{text}");
        assert!(text.contains("DTM+163:202611012300?+00:303"), "{text}");
        assert!(text.contains("DTM+164:202611012330?+00:303"), "{text}");
        let report = edi_energy::parse(&wire.bytes)
            .expect("parses")
            .validate_on_date(mako_fristen::heute())
            .expect("validation runs");
        assert!(
            report.is_sendable(),
            "the pre-send gate refuses the {mscons}: {:?}\n{text}",
            report.sending_refusals().collect::<Vec<_>>()
        );
    }
}
