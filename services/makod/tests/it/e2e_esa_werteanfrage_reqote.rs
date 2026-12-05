//! The ESA Werteanfrage must reach the wire with the ESA's own inputs.
//!
//! `esa.werteanfrage.stellen` takes a Messprodukt and an Ansprechpartner from
//! the caller. REQOTE AHB 1.1 Kap. 4.3 makes both **Muss** on PID 35003: `SG27 PIA`
//! carries the Messprodukt (`4347 = 5`, `7143 = Z11`) and `SG14 CTA+IC`/`COM`
//! the contact. A renderer that substituted a placeholder would send a request
//! for a product the ESA never ordered — so these are pinned end to end,
//! through the production renderer rather than a hand-written fixture.

use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
use mako_engine::outbox::OutboxMessage;
use makod::config::PartyConfig;
use makod::edifact_renderer::render_to_wire_bytes;
use makod::party_registry::MpIdRegistry;

const ESA: &str = "9905550000005";
const MSB: &str = "9900357000004";

fn registry() -> MpIdRegistry {
    MpIdRegistry::from_config(&[PartyConfig {
        mp_id: ESA.to_owned(),
        roles: vec!["ESA".to_owned()],
        primary: true,
        agency: None,
        as4: None,
    }])
    .expect("registry")
}

fn render_bytes(payload: serde_json::Value) -> Result<Vec<u8>, String> {
    let msg = OutboxMessage::new(
        StreamId::new("process/esa-werteanfrage"),
        ProcessId::new(),
        TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        "REQOTE",
        MSB,
        payload,
    );
    render_to_wire_bytes(&msg, &registry())
        .map(|out| out.bytes)
        .map_err(|e| e.to_string())
}

pub(super) fn render(payload: serde_json::Value) -> Result<String, String> {
    render_bytes(payload).map(|wire| String::from_utf8(wire).expect("ASCII fixture"))
}

pub(super) fn werteanfrage() -> serde_json::Value {
    serde_json::json!({
        "pid": 35003_u32,
        "sender": ESA,
        "receiver": MSB,
        "location": "51238696012",
        "messprodukt": "9991000003056",
        "wunschtermin": "2026-09-01",
        "contact": "Acme ESA Service",
        "contact_comm": "mako@acme-esa.example",
    })
}

#[test]
fn the_esa_request_accepts_an_electricity_market_id_or_gs1_gln() {
    let adapter = makod::adapters::wim_wertebestellung_registry(
        time::macros::datetime!(2026-10-05 09:00 UTC),
    );
    let fv = mako_engine::version::FormatVersion::new("FV2026-10-01");
    let wire = render(werteanfrage()).unwrap();
    for (party, nad_code, unb_code, valid) in [
        ("4012345000023", "9", "14", true),
        ("9870123456789", "332", "502", false),
        ("10XDE-EON-NETZ-C", "9", "14", false),
    ] {
        let changed = wire
            .replace(&format!("{ESA}:500"), &format!("{party}:{unb_code}"))
            .replace(
                &format!("NAD+MS+{ESA}::293"),
                &format!("NAD+MS+{party}::{nad_code}"),
            );
        let accepted = edi_energy::parse(changed.as_bytes())
            .is_ok_and(|message| adapter.dispatch(&message, &fv).is_ok());
        assert_eq!(accepted, valid, "{party}");
    }
}

#[test]
fn the_msb_uses_the_ingress_instant_and_requires_the_requested_start() {
    use mako_wim::wertebestellung::WertebestellungCommand;

    let received = time::macros::datetime!(2026-08-28 22:30 UTC);
    let adapter = makod::adapters::wim_wertebestellung_registry(received);
    let fv = mako_engine::version::FormatVersion::new("FV2026-04-01");
    let wire = render(werteanfrage()).expect("35003 renders");
    let message = edi_energy::parse(wire.as_bytes()).unwrap();
    let WertebestellungCommand::ReceiveAnfrage {
        quittung,
        gegenstand,
        ..
    } = adapter.dispatch(&message, &fv).unwrap()
    else {
        panic!("expected a Werteanfrage");
    };
    assert_eq!(quittung.received_at, received);
    assert_eq!(gegenstand.wunschtermin, time::macros::date!(2026 - 09 - 01));

    let without_start = wire.replace("DTM+76:", "DTM+999:");
    let incomplete = edi_energy::parse(without_start.as_bytes()).unwrap();
    let error = adapter.dispatch(&incomplete, &fv).unwrap_err();
    assert!(error.to_string().contains("DTM+76"), "{error}");
}

#[test]
fn the_ordered_messprodukt_reaches_the_wire_unchanged() {
    let wire = render(werteanfrage()).expect("35003 renders");
    assert!(
        wire.contains("PIA+5+9991000003056:Z11"),
        "SG27 PIA must carry the caller's Messprodukt with DE 7143 = Z11:\n{wire}"
    );
    assert!(
        wire.contains("LIN+1+Z67"),
        "SG27 LIN 1229 = Z67 introduces the Messprodukt line:\n{wire}"
    );
}

#[test]
fn the_ansprechpartner_reaches_the_wire_unchanged() {
    let wire = render(werteanfrage()).expect("35003 renders");
    assert!(
        wire.contains("CTA+IC+:Acme ESA Service"),
        "SG14 CTA+IC must carry the caller's contact:\n{wire}"
    );
    assert!(
        wire.contains("COM+mako@acme-esa.example:EM"),
        "SG14 COM must carry the caller's communication address:\n{wire}"
    );
}

#[test]
fn a_werteanfrage_without_a_messprodukt_is_refused_rather_than_defaulted() {
    let mut payload = werteanfrage();
    payload
        .as_object_mut()
        .expect("object")
        .remove("messprodukt");
    let err = render(payload).expect_err("no Messprodukt must not render");
    assert!(
        err.contains("messprodukt"),
        "the error must name the missing field, not silently substitute a \
         placeholder product: {err}"
    );
}

/// REQOTE AHB 1.1 Kap. 4.3 gives both header dates as DE 2379 `303`
/// (`CCYYMMDDHHMMZZZ`) with condition `[931]` fixing the zone to `+00`. A `303`
/// without its zone is a value mako's own parser rejects.
#[test]
fn both_header_dates_are_303_with_the_931_zone() {
    let wire = render(werteanfrage()).expect("35003 renders");
    let dtm137 = wire
        .split('\'')
        .find(|s| s.starts_with("DTM+137"))
        .expect("DTM+137 present");
    assert!(
        dtm137.ends_with("+00:303"),
        "DTM+137 must be a zoned 303 stamp: {dtm137}"
    );
    assert!(
        wire.contains("DTM+76:202608312200?+00:303"),
        "DTM+76 must carry the Wunschtermin as a zoned 303 stamp:\n{wire}"
    );
}

/// `BGM DE 1004` is a Dokumentennummer; the Prüfidentifikator travels in
/// `SG1 RFF+Z13`. Putting the PID in BGM leaves the message unroutable.
#[test]
fn the_pruefidentifikator_travels_in_rff_z13_not_bgm() {
    let wire = render(werteanfrage()).expect("35003 renders");
    assert!(wire.contains("RFF+Z13:35003"), "RFF+Z13 missing:\n{wire}");
    assert!(
        !wire.contains("BGM+Z57+35003"),
        "BGM DE 1004 must be a Dokumentennummer, not the PID:\n{wire}"
    );
}

#[test]
fn the_msb_receives_the_complete_smgw_target_from_the_requested_line() {
    use mako_wim::wertebestellung::WertebestellungCommand;

    let mut payload = werteanfrage();
    let issuer = format!("CN={} + Stadtwerk", "A".repeat(508));
    let subject = format!("CN={}?:EMT", "B".repeat(510));
    payload["messprodukt"] = "9991000001216".into();
    payload["location"] = "DE00056266802AO6G56M11SN51G21M24S".into();
    payload["smgw"] = serde_json::json!({
        "uri_ipv4": "https://192.0.2.1:443",
        "uri_ipv6": "https://[2001:db8::1]:443",
        "zertifikat_aussteller": issuer, "zertifikat_nutzer": subject,
        "schwellwerte": [{"position_code": "9991000001042", "oberer": "207.22", "unterer": "168.81"}]
    });
    let adapter = makod::adapters::wim_wertebestellung_registry(
        time::macros::datetime!(2026-08-28 22:30 UTC),
    );
    let fv = mako_engine::version::FormatVersion::new("FV2026-10-01");
    let dispatch = |wire: &str| {
        let message = edi_energy::parse(wire.as_bytes()).unwrap();
        let WertebestellungCommand::ReceiveAnfrage { gegenstand, .. } =
            adapter.dispatch(&message, &fv).unwrap()
        else {
            panic!("expected Werteanfrage")
        };
        gegenstand
    };
    let wire = render(payload.clone()).unwrap();
    let report =
        edi_energy::EdiEnergyMessage::validate(&edi_energy::parse(wire.as_bytes()).unwrap())
            .unwrap();
    assert!(
        report.is_sendable(),
        "{:?}",
        report.sending_refusals().collect::<Vec<_>>()
    );
    let order = dispatch(&wire);
    let target = order.smgw.unwrap();
    assert_eq!(serde_json::to_value(target).unwrap(), payload["smgw"]);

    // Moving the delivery group to another LIN must not attach it to the order.
    let other_line = wire.replace("LIN+1+Z68", "LIN+1+Z67");
    assert!(
        adapter
            .dispatch(&edi_energy::parse(other_line.as_bytes()).unwrap(), &fv)
            .is_err()
    );
    let invalid_name = wire.replace("FTX+Z23+++", "FTX+Z23+++a:b:c:d:e:");
    assert!(dispatch(&invalid_name).smgw.is_none());

    let start = wire.find("FTX+Z17+++").unwrap() + "FTX+Z17+++".len();
    let end = start + wire[start..].find('\'').unwrap();
    for incomplete in [":v6", "v4:", "v4", " :v6", "v4: "] {
        let mut changed = wire.clone();
        changed.replace_range(start..end, incomplete);
        assert!(dispatch(&changed).smgw.is_none(), "{incomplete:?}");
    }

    let latin1 = format!("CN={}", "ä".repeat(512));
    payload["smgw"]["zertifikat_nutzer"] = latin1.clone().into();
    let bytes = render_bytes(payload.clone()).unwrap();
    assert!(bytes.contains(&0xe4));
    let message = edi_energy::parse(&bytes).unwrap();
    let WertebestellungCommand::ReceiveAnfrage { gegenstand, .. } =
        adapter.dispatch(&message, &fv).unwrap()
    else {
        panic!("expected Werteanfrage")
    };
    assert_eq!(gegenstand.smgw.unwrap().zertifikat_nutzer, latin1);

    payload["smgw"]["zertifikat_nutzer"] = "B".repeat(2561).into();
    assert!(render(payload).unwrap_err().contains("FTX+Z23"));
}
