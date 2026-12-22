//! Integration tests for typed message fields (Stories 14.1, 15.1, 16.1, 17.1).
//!
//! Verifies that:
//! - `bgm`, `dtm`, `sender`, `receiver`, `uci`, `ref_acw` are correctly
//!   pre-extracted from raw segments in each message type.
//! - Each message type implements `EdifactDeserialize` (parse from segments).
//! - Each message type implements `EdifactSerialize` (round-trip via `serialize()`).

#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl",
    feature = "invoic",
    feature = "remadv",
    feature = "orders",
    feature = "iftsta",
    feature = "insrpt",
    feature = "reqote",
    feature = "partin",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
use edi_energy::EdiEnergyMessage;
#[cfg(feature = "utilmd")]
use edi_energy::EdifactDeserialize;
#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "contrl",
    feature = "aperak",
    feature = "ordrsp"
))]
use edi_energy::{AnyMessage, Platform};

// ── UTILMD typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "utilmd")]
const UTILMD_TYPED: &[u8] = b"\
UNH+MSG001+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01+11001+9'\
DTM+137:202306150000?+00:303'\
DTM+163:20230701:102'\
NAD+MS+9900987654321::293'\
NAD+MR+9900123456789::293'\
UNT+6+MSG001'";

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_bgm_field_extracted() {
    let msg = Platform::with_all_profiles().parse(UTILMD_TYPED).unwrap();
    let AnyMessage::Utilmd(u) = msg else {
        panic!("expected UTILMD")
    };
    let bgm = u.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "E01");
    assert_eq!(bgm.document_id.as_deref(), Some("11001"));
    assert_eq!(bgm.function.as_deref(), Some("9"));
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_dtm_fields_extracted() {
    let msg = Platform::with_all_profiles().parse(UTILMD_TYPED).unwrap();
    let AnyMessage::Utilmd(u) = msg else {
        panic!("expected UTILMD")
    };
    assert_eq!(u.dtm().len(), 2, "should extract 2 DTM segments");
    assert_eq!(u.dtm()[0].qualifier, "137");
    assert_eq!(u.dtm()[0].value.as_deref(), Some("202306150000+00"));
    // DE 2379 `303` (CCYYMMDDHHMMZZZ) — the format every EDI@Energy MIG gives
    // the Dokumentendatum. `?+00` on the wire; the release character is gone by
    // the time the typed field is read.
    assert_eq!(u.dtm()[0].format.as_deref(), Some("303"));
    assert_eq!(u.dtm()[1].qualifier, "163");
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_sender_receiver_extracted() {
    let msg = Platform::with_all_profiles().parse(UTILMD_TYPED).unwrap();
    let AnyMessage::Utilmd(u) = msg else {
        panic!("expected UTILMD")
    };
    let sender = u.sender().expect("sender (NAD+MS) must be present");
    assert_eq!(sender.qualifier, "MS");
    assert_eq!(sender.party_id.as_deref(), Some("9900987654321"));
    let receiver = u.receiver().expect("receiver (NAD+MR) must be present");
    assert_eq!(receiver.qualifier, "MR");
    assert_eq!(receiver.party_id.as_deref(), Some("9900123456789"));
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_round_trip_serialize() {
    let msg = Platform::with_all_profiles().parse(UTILMD_TYPED).unwrap();
    let AnyMessage::Utilmd(u) = msg else {
        panic!("expected UTILMD")
    };
    let bytes = u.serialize().expect("serialize must succeed");
    let msg2 = Platform::with_all_profiles().parse(&bytes).unwrap();
    let AnyMessage::Utilmd(u2) = msg2 else {
        panic!("re-parse must be UTILMD")
    };
    assert_eq!(u.bgm(), u2.bgm(), "BGM should round-trip");
    assert_eq!(u.sender(), u2.sender(), "sender should round-trip");
    assert_eq!(u.receiver(), u2.receiver(), "receiver should round-trip");
    assert_eq!(u.dtm().len(), u2.dtm().len(), "DTM count should round-trip");
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_deserialize_from_segments() {
    // EdifactDeserialize impl: parse from raw segments slice.
    use edifact::from_bytes;
    let segs: Vec<_> = from_bytes(UTILMD_TYPED).collect::<Result<_, _>>().unwrap();
    let u = edi_energy::messages::utilmd::UtilmdMessage::edifact_deserialize(&segs)
        .expect("EdifactDeserialize must succeed");
    assert_eq!(u.message_ref(), "MSG001");
    assert_eq!(u.assoc_code(), "5.5.3a");
    assert_eq!(u.bgm().unwrap().document_id.as_deref(), Some("11001"));
}

// ── MSCONS typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "mscons")]
const MSCONS_TYPED: &[u8] = b"\
UNH+MSG002+MSCONS:D:04B:UN:2.4c'\
BGM+7+13003+9'\
DTM+137:202307010000?+00:303'\
NAD+MS+9900111222333::293'\
NAD+MR+9900444555666::293'\
UNT+5+MSG002'";

#[cfg(feature = "mscons")]
#[test]
fn mscons_typed_fields() {
    let msg = Platform::with_all_profiles().parse(MSCONS_TYPED).unwrap();
    let AnyMessage::Mscons(m) = msg else {
        panic!("expected MSCONS")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "7");
    assert_eq!(bgm.document_id.as_deref(), Some("13003"));
    assert_eq!(m.dtm().len(), 1);
    assert_eq!(
        m.sender().unwrap().party_id.as_deref(),
        Some("9900111222333")
    );
    assert_eq!(
        m.receiver().unwrap().party_id.as_deref(),
        Some("9900444555666")
    );
}

#[cfg(feature = "mscons")]
#[test]
fn mscons_round_trip_serialize() {
    let msg = Platform::with_all_profiles().parse(MSCONS_TYPED).unwrap();
    let AnyMessage::Mscons(m) = msg else {
        panic!("expected MSCONS")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = Platform::with_all_profiles().parse(&bytes).unwrap();
    let AnyMessage::Mscons(m2) = msg2 else {
        panic!("re-parse must be MSCONS")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── APERAK typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "aperak")]
const APERAK_TYPED: &[u8] = b"\
UNH+MSG003+APERAK:D:07B:UN:2.0a'\
BGM+1000++9'\
DTM+137:202308010000?+00:303'\
NAD+MS+9900777888999::293'\
NAD+MR+9900333444555::293'\
RFF+ACW:REF-APER-001'\
UNT+7+MSG003'";

#[cfg(feature = "aperak")]
#[test]
fn aperak_typed_fields_and_ref_acw() {
    let msg = Platform::with_all_profiles().parse(APERAK_TYPED).unwrap();
    let AnyMessage::Aperak(a) = msg else {
        panic!("expected APERAK")
    };
    let bgm = a.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "1000");
    let ref_acw = a.ref_acw().expect("RFF+ACW must be present");
    assert_eq!(ref_acw.qualifier, "ACW");
    assert_eq!(ref_acw.reference.as_deref(), Some("REF-APER-001"));
    assert_eq!(
        a.sender().unwrap().party_id.as_deref(),
        Some("9900777888999")
    );
}

#[cfg(feature = "aperak")]
#[test]
fn aperak_round_trip_serialize() {
    let msg = Platform::with_all_profiles().parse(APERAK_TYPED).unwrap();
    let AnyMessage::Aperak(a) = msg else {
        panic!("expected APERAK")
    };
    let bytes = a.serialize().expect("serialize must succeed");
    let msg2 = Platform::with_all_profiles().parse(&bytes).unwrap();
    let AnyMessage::Aperak(a2) = msg2 else {
        panic!("re-parse must be APERAK")
    };
    assert_eq!(a.bgm(), a2.bgm(), "BGM should round-trip");
    assert_eq!(a.ref_acw(), a2.ref_acw(), "RFF+ACW should round-trip");
}

// ── CONTRL typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "contrl")]
const CONTRL_TYPED: &[u8] = b"\
UNH+MSG004+CONTRL:D:3:UN:1.0a'\
UCI+ICR001+SENDER001+RECEIVER001+4'\
UNT+3+MSG004'";

#[cfg(feature = "contrl")]
#[test]
fn contrl_uci_field_extracted() {
    let msg = Platform::with_all_profiles().parse(CONTRL_TYPED).unwrap();
    let AnyMessage::Contrl(c) = msg else {
        panic!("expected CONTRL")
    };
    let uci = c.uci().expect("UCI must be present");
    assert_eq!(uci.interchange_ref, "ICR001");
    assert_eq!(uci.sender.as_deref(), Some("SENDER001"));
    assert_eq!(uci.recipient.as_deref(), Some("RECEIVER001"));
    assert_eq!(uci.action_code.as_deref(), Some("4"));
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_round_trip_serialize() {
    let msg = Platform::with_all_profiles().parse(CONTRL_TYPED).unwrap();
    let AnyMessage::Contrl(c) = msg else {
        panic!("expected CONTRL")
    };
    let bytes = c.serialize().expect("serialize must succeed");
    let msg2 = Platform::with_all_profiles().parse(&bytes).unwrap();
    let AnyMessage::Contrl(c2) = msg2 else {
        panic!("re-parse must be CONTRL")
    };
    assert_eq!(c.uci(), c2.uci(), "UCI should round-trip");
}

// ── Builder APIs ──────────────────────────────────────────────────────────────

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_builder_constructs_valid_message() {
    use edi_energy::{Pruefidentifikator, Release, builders::UtilmdBuilder};

    let release = Release::new("5.5.3a");
    let pid = Pruefidentifikator::new(11001).unwrap();
    let msg = UtilmdBuilder::new(release)
        .pruefidentifikator(pid)
        .sender("9900987654321")
        .receiver("9900123456789")
        .message_ref("BLDTEST")
        .document_date("202309011000")
        .build()
        .expect("UtilmdBuilder::build must succeed");

    assert_eq!(msg.message_ref(), "BLDTEST");
    assert_eq!(msg.assoc_code(), "5.5.3a");
    let bgm = msg.bgm().expect("BGM must be set");
    // BGM DE 1004 is the Dokumentennummer — the message reference unless one
    // is given; the Prüfidentifikator travels in `SG6 RFF+Z13`.
    assert_eq!(bgm.document_id.as_deref(), Some("BLDTEST"));
    let sender = msg.sender().expect("sender must be set");
    assert_eq!(sender.party_id.as_deref(), Some("9900987654321"));
    let receiver = msg.receiver().expect("receiver must be set");
    assert_eq!(receiver.party_id.as_deref(), Some("9900123456789"));
}

#[cfg(feature = "mscons")]
#[test]
fn mscons_builder_constructs_valid_message() {
    use edi_energy::{Pruefidentifikator, Release, builders::MsconsBuilder};

    let release = Release::new("2.4c");
    let pid = Pruefidentifikator::new(13003).unwrap();
    let msg = MsconsBuilder::new(release)
        .pruefidentifikator(pid)
        .sender("9900111222333")
        .receiver("9900444555666")
        .document_date("202309011000")
        .build()
        .expect("MsconsBuilder::build must succeed");

    // BGM DE 1004 is the **Dokumentennummer** — all sixteen BGM rows of MSCONS
    // AHB 3.2 spell it that way, and none carries a Prüfidentifikator. It
    // defaults to the message reference; the PID travels in `SG1 RFF+Z13`.
    let bgm = msg.bgm().expect("BGM must be set");
    assert_eq!(bgm.document_id.as_deref(), Some("1"));
    assert_eq!(
        msg.detect_pruefidentifikator()
            .expect("PID from RFF+Z13")
            .as_u32(),
        13003
    );
    assert_eq!(
        msg.sender().unwrap().party_id.as_deref(),
        Some("9900111222333")
    );
}

#[cfg(feature = "aperak")]
#[test]
fn aperak_builder_constructs_valid_message() {
    use edi_energy::{Release, builders::AperakBuilder};

    let release = Release::new("2.0a");
    let msg = AperakBuilder::new(release)
        .sender("9900777888999")
        .receiver("9900333444555")
        .acw_ref("REF-BUILD-001")
        .error_code("Z43")
        .error_text("Ungueltige Marktlokation")
        .document_date("202309011000")
        .build()
        .expect("AperakBuilder::build must succeed");

    let ref_acw = msg.ref_acw().expect("RFF+ACW must be set by builder");
    assert_eq!(ref_acw.reference.as_deref(), Some("REF-BUILD-001"));
    assert_eq!(
        msg.sender().unwrap().party_id.as_deref(),
        Some("9900777888999")
    );
}

#[cfg(feature = "contrl")]
#[test]
fn reportable_contrl_codes_match_the_bdew_level() {
    use edi_energy::builders::contrl_syntax_error;
    use edifact::contrl::ReportingLevel;
    let profile: serde_json::Value =
        serde_json::from_str(include_str!("../../profiles/contrl/fv20260101/ahb.json")).unwrap();
    let elements = profile["anwendungsfaelle"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|case| case["elements"].as_array().unwrap());
    for (segment, level) in [
        ("00002", ReportingLevel::Interchange),
        ("00003", ReportingLevel::Message),
        ("00004", ReportingLevel::Segment),
        ("00005", ReportingLevel::DataElement),
    ] {
        let field = elements
            .clone()
            .find(|field| field["nr"] == segment && field["de"] == "0085")
            .unwrap();
        let published: Vec<_> = field["operands"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|operand| operand["code"].as_str())
            .collect();
        for number in 1..100 {
            let code = number.to_string();
            assert_eq!(
                contrl_syntax_error(level, &code).map(|error| error.code()),
                published.contains(&code.as_str()).then_some(code.as_str()),
                "{level:?} DE 0085 {code}"
            );
        }
    }
}

#[cfg(feature = "contrl")]
#[test]
fn the_contrl_reference_must_fit_unh_and_unt() {
    let builder = edi_energy::builders::ContrlBuilder::new(edi_energy::Release::new("2.0b"))
        .sender("9900357000004")
        .receiver("4012345000023")
        .interchange_ref("DAR");
    for reference in ["", "123456789012345"] {
        assert!(builder.clone().message_ref(reference).serialize().is_err());
    }
    assert!(builder.message_ref("12345678901234").serialize().is_ok());
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_builder_accept() {
    use edi_energy::{Release, builders::ContrlBuilder};

    let msg = ContrlBuilder::new(Release::new("1.0a"))
        .interchange_ref("INTER-2024-001")
        .sender("9900111222333")
        .receiver("9900444555666")
        .accept()
        .build()
        .expect("ContrlBuilder::build must succeed");

    let uci = msg.uci().expect("UCI must be present");
    assert_eq!(uci.interchange_ref, "INTER-2024-001");
    // S002 is the acknowledged interchange's sender, which is this CONTRL's
    // recipient (CONTRL MIG 2.0b, UCI Bemerkung, S. 7).
    assert_eq!(uci.sender.as_deref(), Some("9900444555666"));
    assert_eq!(uci.recipient.as_deref(), Some("9900111222333"));
    assert_eq!(
        uci.action_code.as_deref(),
        Some("7"),
        "Empfangsbestätigung = code 7"
    );
}

/// CONTRL MIG 2.0b, `UCI` Bemerkung (S. 7): „In den Datenelementgruppen S002
/// und S003 werden die Marktpartner-IDs aus der Übertragungsdatei übernommen" —
/// copied „in die identischen Datenelemente". A CONTRL for an interchange from
/// A to B therefore carries A in S002 and B in S003, although the CONTRL itself
/// travels from B to A.
#[cfg(feature = "contrl")]
#[test]
fn contrl_uci_echoes_the_acknowledged_interchange_parties() {
    use edi_energy::InterchangeHeader;
    use edi_energy::{Release, builders::ContrlBuilder};

    let a = "9900111222333"; // sent the interchange
    let b = "9900444555666"; // received it, and answers
    let header = InterchangeHeader {
        sender_id: a.into(),
        sender_qualifier: "500".into(),
        receiver_id: b.into(),
        receiver_qualifier: "500".into(),
        transmission_datetime: None,
        control_ref: "REF-A-TO-B".into(),
        syntax_id: "UNOC".into(),
        syntax_version: edi_energy::SyntaxVersion::V3,
        test_indicator: false,
    };
    let msg = ContrlBuilder::new(Release::new("1.0a"))
        .for_interchange(&header)
        .accept()
        .build()
        .expect("build");
    let uci = msg.uci().expect("UCI");
    assert_eq!(uci.interchange_ref, "REF-A-TO-B");
    assert_eq!(
        uci.sender.as_deref(),
        Some(a),
        "S002 = received UNB DE 0004"
    );
    assert_eq!(
        uci.recipient.as_deref(),
        Some(b),
        "S003 = received UNB DE 0010"
    );

    // The received DE 0010 is echoed verbatim even when it is not the MP-ID
    // that answers.
    let msg = ContrlBuilder::new(Release::new("1.0a"))
        .sender(b)
        .receiver(a)
        .interchange_ref("REF-A-TO-B")
        .answering(a, "9900777888999")
        .reject("7")
        .serialize()
        .expect("serialize");
    let wire = String::from_utf8(msg).expect("utf-8");
    let uci = wire
        .split('\'')
        .find(|s| s.starts_with("UCI+"))
        .expect("UCI");
    assert!(
        uci.starts_with("UCI+") && uci.contains("+9900111222333:500+9900777888999:500+4+7"),
        "S002 / S003 echo the received pair verbatim: {uci}"
    );
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_builder_reject() {
    use edi_energy::{Release, builders::ContrlBuilder};

    let msg = ContrlBuilder::new(Release::new("1.0a"))
        .interchange_ref("INTER-2024-002")
        .sender("9900111222333")
        .receiver("9900444555666")
        .reject("12")
        .build()
        .expect("ContrlBuilder::reject build must succeed");

    let uci = msg.uci().expect("UCI must be present");
    assert_eq!(
        uci.action_code.as_deref(),
        Some("4"),
        "Syntaxfehlermeldung = UCI DE 0083 code 4"
    );
    assert_eq!(msg.message_responses().len(), 0);
}

#[cfg(feature = "mscons")]
#[test]
fn mscons_builder_metering_point_sub_builder() {
    use edi_energy::{Pruefidentifikator, Release, builders::MsconsBuilder};

    let msg = MsconsBuilder::new(Release::new("2.4c"))
        .pruefidentifikator(Pruefidentifikator::new(13003).unwrap())
        .sender("9900111222333")
        .receiver("9900444555666")
        .document_date("202309011000")
        .metering_point("DE0001234567890")
        .location_id("12345678989")
        .quantity("220", "1000.500", "KWH")
        .done()
        .build()
        .expect("MsconsBuilder with metering_point must succeed");

    assert_eq!(
        msg.delivery_points().len(),
        1,
        "one delivery point from sub-builder"
    );
    let dp = &msg.delivery_points()[0];
    // `NAD+DP` is bare on every MSCONS column; the point rides `SG6 LOC+172`.
    assert!(dp.nad.party_id.is_none(), "{:?}", dp.nad.party_id);
    assert_eq!(dp.time_series.len(), 1);
    let ts = &dp.time_series[0];
    assert_eq!(ts.loc.qualifier, "172");
    assert_eq!(ts.loc.location_id.as_deref(), Some("12345678989"));
    assert_eq!(ts.items.len(), 1);
    let qty = &ts.items[0].quantities[0];
    assert_eq!(qty.qty.qualifier, "220");
    assert_eq!(qty.qty.value.as_deref(), Some("1000.500"));
    assert_eq!(qty.qty.unit.as_deref(), Some("KWH"));
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_builder_serialize_roundtrip() {
    use edi_energy::{Pruefidentifikator, Release, builders::UtilmdBuilder};

    let bytes = UtilmdBuilder::new(Release::new("5.5.3a"))
        .pruefidentifikator(Pruefidentifikator::new(11001).unwrap())
        .sender("9900987654321")
        .receiver("9900123456789")
        .document_date("202309011000")
        .transaction("VORGANG0001")
        .done()
        .serialize()
        .expect("UtilmdBuilder::serialize must succeed");

    // Must be non-empty and start with EDIFACT segment
    assert!(!bytes.is_empty());
    let text = std::str::from_utf8(&bytes).expect("output must be UTF-8");
    assert!(
        text.contains("UTILMD"),
        "serialized bytes must contain message type"
    );
    assert!(
        text.contains("11001"),
        "serialized bytes must contain Pruefidentifikator"
    );

    // Round-trip: must parse back successfully
    let msg = Platform::with_all_profiles()
        .parse(&bytes)
        .expect("serialized bytes must parse");
    let AnyMessage::Utilmd(u) = msg else {
        panic!("must re-parse as UTILMD")
    };
    // BGM DE 1004 is the Dokumentennummer: the message reference, `1` by
    // default; the Prüfidentifikator travels in `SG6 RFF+Z13`.
    assert_eq!(u.bgm().unwrap().document_id.as_deref(), Some("1"));
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_builder_serialize_roundtrip() {
    use edi_energy::{Release, builders::ContrlBuilder};

    let bytes = ContrlBuilder::new(Release::new("1.0a"))
        .interchange_ref("INTER-SER-001")
        .sender("9900111222333")
        .receiver("9900111222340")
        .accept()
        .serialize()
        .expect("ContrlBuilder::serialize must succeed");

    assert!(!bytes.is_empty());
    let msg = Platform::with_all_profiles()
        .parse(&bytes)
        .expect("serialized CONTRL must parse");
    let AnyMessage::Contrl(c) = msg else {
        panic!("must re-parse as CONTRL")
    };
    assert_eq!(c.uci().unwrap().interchange_ref, "INTER-SER-001");
}

// ── Segment convenience methods ─────────────────────────────────────────────

#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl",
    feature = "invoic",
    feature = "remadv",
    feature = "orders",
    feature = "iftsta",
    feature = "insrpt",
    feature = "reqote",
    feature = "partin",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
#[test]
fn dtm_is_document_date_qualifier_137() {
    use edi_energy::messages::segments::Dtm;
    let dtm = Dtm {
        qualifier: "137".into(),
        value: Some("20230701".into()),
        format: Some("102".into()),
    };
    assert!(dtm.is_document_date());
    assert!(!dtm.is_period_start());
    assert!(!dtm.is_period_end());
    assert_eq!(dtm.value_str(), Some("20230701"));
}

#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl",
    feature = "invoic",
    feature = "remadv",
    feature = "orders",
    feature = "iftsta",
    feature = "insrpt",
    feature = "reqote",
    feature = "partin",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
#[test]
fn dtm_period_qualifiers() {
    use edi_energy::messages::segments::Dtm;
    let start = Dtm {
        qualifier: "163".into(),
        value: Some("202307010000".into()),
        format: Some("203".into()),
    };
    let end = Dtm {
        qualifier: "164".into(),
        value: Some("202307312300".into()),
        format: Some("203".into()),
    };
    assert!(start.is_period_start());
    assert!(!start.is_period_end());
    assert!(end.is_period_end());
    assert!(!end.is_period_start());
}

#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl",
    feature = "invoic",
    feature = "remadv",
    feature = "orders",
    feature = "iftsta",
    feature = "insrpt",
    feature = "reqote",
    feature = "partin",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
#[test]
fn qty_value_f64_reads_the_interchanges_decimal_mark() {
    use edi_energy::messages::segments::Qty;
    let q_dot = Qty {
        qualifier: "220".into(),
        value: Some("1234.56".into()),
        unit: Some("KWH".into()),
    };
    let q_comma = Qty {
        qualifier: "220".into(),
        value: Some("1234,56".into()),
        unit: Some("KWH".into()),
    };
    let q_none = Qty {
        qualifier: "220".into(),
        value: None,
        unit: None,
    };
    assert!((q_dot.value_f64('.').unwrap() - 1234.56_f64).abs() < 1e-6);
    assert!((q_comma.value_f64(',').unwrap() - 1234.56_f64).abs() < 1e-6);
    // The other mark is no number of the interchange (Allgemeine Festlegungen
    // V6.1d Kap. 2.18).
    assert_eq!(q_comma.value_f64('.'), None);
    assert_eq!(q_dot.value_f64(','), None);
    assert_eq!(q_none.value_f64('.'), None);
    let overflow = "9".repeat(400);
    for value in ["NaN", "inf", "1e2", "+2", "2.", ".5", &overflow] {
        let q = Qty {
            value: Some(value.to_owned()),
            ..q_dot.clone()
        };
        assert_eq!(q.value_f64('.'), None, "{value}");
    }
}

#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl",
    feature = "invoic",
    feature = "remadv",
    feature = "orders",
    feature = "iftsta",
    feature = "insrpt",
    feature = "reqote",
    feature = "partin",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
#[test]
fn qty_is_metered() {
    use edi_energy::messages::segments::Qty;
    let metered = Qty {
        qualifier: "220".into(),
        value: None,
        unit: None,
    };
    let not_metered = Qty {
        qualifier: "211".into(),
        value: None,
        unit: None,
    };
    assert!(metered.is_metered());
    assert!(!not_metered.is_metered());
}

#[cfg(feature = "utilmd")]
// ── INVOIC typed fields ───────────────────────────────────────────────────────
#[cfg(feature = "invoic")]
const INVOIC_TYPED: &[u8] = b"\
UNH+INV001+INVOIC:D:07A:UN:2.8e'\
BGM+380+00031001+9'\
DTM+137:202401010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+INV001'";

#[cfg(feature = "invoic")]
#[test]
fn invoic_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(INVOIC_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Invoic(m) = msg else {
        panic!("expected INVOIC")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "380");
    assert_eq!(bgm.document_id.as_deref(), Some("00031001"));
    assert_eq!(m.dtm().len(), 1);
    assert_eq!(
        m.sender().unwrap().party_id.as_deref(),
        Some("4012345000023")
    );
    assert_eq!(
        m.receiver().unwrap().party_id.as_deref(),
        Some("9900357000004")
    );
}

#[cfg(feature = "invoic")]
#[test]
fn invoic_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(INVOIC_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Invoic(m) = msg else {
        panic!("expected INVOIC")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Invoic(m2) = msg2 else {
        panic!("re-parse must be INVOIC")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
    assert_eq!(m.receiver(), m2.receiver(), "receiver should round-trip");
}

// ── REMADV typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "remadv")]
const REMADV_TYPED: &[u8] = b"\
UNH+REM001+REMADV:D:07A:UN:2.9e'\
BGM+481+00033001+9'\
DTM+137:202402010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+REM001'";

#[cfg(feature = "remadv")]
#[test]
fn remadv_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(REMADV_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Remadv(m) = msg else {
        panic!("expected REMADV")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "481");
    assert_eq!(bgm.document_id.as_deref(), Some("00033001"));
    assert_eq!(m.dtm().len(), 1);
    assert_eq!(
        m.sender().unwrap().party_id.as_deref(),
        Some("4012345000023")
    );
}

#[cfg(feature = "remadv")]
#[test]
fn remadv_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(REMADV_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Remadv(m) = msg else {
        panic!("expected REMADV")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Remadv(m2) = msg2 else {
        panic!("re-parse must be REMADV")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── ORDERS typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "orders")]
const ORDERS_TYPED: &[u8] = b"\
UNH+ORD001+ORDERS:D:07A:UN:1.4b'\
BGM+105+00036001+9'\
DTM+137:202403010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+ORD001'";

#[cfg(feature = "orders")]
#[test]
fn orders_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(ORDERS_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Orders(m) = msg else {
        panic!("expected ORDERS")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "105");
    assert_eq!(bgm.document_id.as_deref(), Some("00036001"));
    assert_eq!(m.dtm().len(), 1);
    assert_eq!(
        m.sender().unwrap().party_id.as_deref(),
        Some("4012345000023")
    );
}

#[cfg(feature = "orders")]
#[test]
fn orders_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(ORDERS_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Orders(m) = msg else {
        panic!("expected ORDERS")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Orders(m2) = msg2 else {
        panic!("re-parse must be ORDERS")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── IFTSTA typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "iftsta")]
const IFTSTA_TYPED: &[u8] = b"\
UNH+IFT001+IFTSTA:D:95B:UN:2.0g'\
BGM+77+00044001+9'\
DTM+137:202404010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+IFT001'";

#[cfg(feature = "iftsta")]
#[test]
fn iftsta_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(IFTSTA_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Iftsta(m) = msg else {
        panic!("expected IFTSTA")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "77");
    assert_eq!(bgm.document_id.as_deref(), Some("00044001"));
    assert_eq!(m.dtm().len(), 1);
    assert_eq!(
        m.sender().unwrap().party_id.as_deref(),
        Some("4012345000023")
    );
}

#[cfg(feature = "iftsta")]
#[test]
fn an_unlisted_iftsta_reason_is_owned_by_one_status_report() {
    for (segments, expected) in [
        ("STS+Z15+Z13+Z74'", Some("Z74")),
        ("STS+Z15+Z13+Z75'", Some("Z75")),
        ("STS+Z15+Z13+Z74:E_0286'", None),
        ("STS+Z15+Z14+Z74'", None),
        ("STS+Z19+Z13+Z74'", None),
        ("STS+Z15+Z13+Z74'STS+Z15+Z13+Z75'", None),
    ] {
        let unt_count = 6 + segments.bytes().filter(|c| *c == b'\'').count();
        let original = std::str::from_utf8(IFTSTA_TYPED).unwrap();
        let wire = original.replace("UNT+6", &format!("{segments}UNT+{unt_count}"));
        let edi_energy::AnyMessage::Iftsta(message) = edi_energy::parse(wire.as_bytes()).unwrap()
        else {
            panic!("expected IFTSTA");
        };
        assert_eq!(message.unlisted_status_reason("Z15", "Z13"), expected);
    }
}

#[cfg(feature = "iftsta")]
#[test]
fn iftsta_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(IFTSTA_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Iftsta(m) = msg else {
        panic!("expected IFTSTA")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Iftsta(m2) = msg2 else {
        panic!("re-parse must be IFTSTA")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── INSRPT typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "insrpt")]
const INSRPT_TYPED: &[u8] = b"\
UNH+INS001+INSRPT:D:96A:UN:1.1a'\
BGM+17+00023001+9'\
DTM+137:202405010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+INS001'";

#[cfg(feature = "insrpt")]
#[test]
fn insrpt_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(INSRPT_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Insrpt(m) = msg else {
        panic!("expected INSRPT")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "17");
    assert_eq!(bgm.document_id.as_deref(), Some("00023001"));
    assert_eq!(m.dtm().len(), 1);
}

#[cfg(feature = "insrpt")]
#[test]
fn insrpt_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(INSRPT_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Insrpt(m) = msg else {
        panic!("expected INSRPT")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Insrpt(m2) = msg2 else {
        panic!("re-parse must be INSRPT")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── REQOTE typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "reqote")]
const REQOTE_TYPED: &[u8] = b"\
UNH+REQ001+REQOTE:D:07A:UN:1.3c'\
BGM+68+00035004+9'\
DTM+137:202406010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+REQ001'";

#[cfg(feature = "reqote")]
#[test]
fn reqote_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(REQOTE_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Reqote(m) = msg else {
        panic!("expected REQOTE")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "68");
    assert_eq!(bgm.document_id.as_deref(), Some("00035004"));
    assert_eq!(m.dtm().len(), 1);
}

#[cfg(feature = "reqote")]
#[test]
fn reqote_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(REQOTE_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Reqote(m) = msg else {
        panic!("expected REQOTE")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Reqote(m2) = msg2 else {
        panic!("re-parse must be REQOTE")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── PARTIN typed fields ───────────────────────────────────────────────────────

#[cfg(feature = "partin")]
const PARTIN_TYPED: &[u8] = b"\
UNH+PAR001+PARTIN:D:96A:UN:1.0f'\
BGM+35+00037007+9'\
DTM+137:202407010000?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
UNT+6+PAR001'";

#[cfg(feature = "partin")]
#[test]
fn partin_typed_fields() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(PARTIN_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Partin(m) = msg else {
        panic!("expected PARTIN")
    };
    let bgm = m.bgm().expect("BGM must be present");
    assert_eq!(bgm.document_code, "35");
    assert_eq!(bgm.document_id.as_deref(), Some("00037007"));
    assert_eq!(m.dtm().len(), 1);
}

#[cfg(feature = "partin")]
#[test]
fn partin_round_trip_serialize() {
    let msg = edi_energy::Platform::with_all_profiles()
        .parse(PARTIN_TYPED)
        .unwrap();
    let edi_energy::AnyMessage::Partin(m) = msg else {
        panic!("expected PARTIN")
    };
    let bytes = m.serialize().expect("serialize must succeed");
    let msg2 = edi_energy::Platform::with_all_profiles()
        .parse(&bytes)
        .unwrap();
    let edi_energy::AnyMessage::Partin(m2) = msg2 else {
        panic!("re-parse must be PARTIN")
    };
    assert_eq!(m.bgm(), m2.bgm(), "BGM should round-trip");
    assert_eq!(m.sender(), m2.sender(), "sender should round-trip");
}

// ── ORDRSP SG2 AJT — the published Antwortcode ────────────────────────────────

/// An ESA order answer (ORDRSP AHB 1.1b Kap. 4.15). `SG2 AJT` is **Muss** on
/// 19011–19014 and those four use cases publish no free-text segment at all, so
/// this segment is the entire statement of what the answer means.
#[cfg(feature = "ordrsp")]
const ORDRSP_ESA_ANSWER: &[u8] = b"\
UNH+MSG001+ORDRSP:D:10A:UN:1.4c'\
BGM+Z57+MSBRSP0000001'\
DTM+137:202603021000+00:303'\
IMD++Z01'\
RFF+ON:ESABE0000000001'\
RFF+Z13:19011'\
AJT+A11+E_0256'\
NAD+MS+9900357000004::293'\
NAD+MR+9900555000005::293'\
UNT+10+MSG001'";

/// The `AJT` was written by the builders and read by nobody: the segment had no
/// accessor anywhere in the platform, so every consumer had to scrape raw
/// segments or — as the ESA side did — fall back to a free text that on a
/// conformant 19011 is `SG27 FTX+Z27`, the MSB's IP address.
#[cfg(feature = "ordrsp")]
#[test]
fn ordrsp_ajt_carries_the_antwortcode_and_its_ebd() {
    let msg = Platform::with_all_profiles()
        .parse(ORDRSP_ESA_ANSWER)
        .unwrap();
    let AnyMessage::Ordrsp(o) = msg else {
        panic!("expected ORDRSP")
    };
    let ajt = o.ajt().expect("SG2 AJT is Muss on 19011");
    // DE 4465 — Code des Prüfschritts; DE 1082 — the EBD that publishes it.
    assert_eq!(ajt.antwortcode, "A11");
    assert_eq!(ajt.ebd.as_deref(), Some("E_0256"));
}

/// DE 1082 is `C` in the directory and a handful of AHBs leave it out, so a
/// bare `AJT` still parses — with the code and no tree, which is a fact the
/// caller can act on rather than a parse failure.
#[cfg(feature = "ordrsp")]
#[test]
fn ordrsp_ajt_without_an_ebd_still_parses() {
    let wire: Vec<u8> = String::from_utf8(ORDRSP_ESA_ANSWER.to_vec())
        .unwrap()
        .replace("AJT+A11+E_0256'", "AJT+A11'")
        .into_bytes();
    let msg = Platform::with_all_profiles().parse(&wire).unwrap();
    let AnyMessage::Ordrsp(o) = msg else {
        panic!("expected ORDRSP")
    };
    let ajt = o.ajt().expect("the code is still there");
    assert_eq!(ajt.antwortcode, "A11");
    assert_eq!(ajt.ebd, None);
}
