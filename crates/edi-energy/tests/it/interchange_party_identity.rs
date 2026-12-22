//! (Feature-gated on `reqote`: the fixtures below are REQOTE interchanges, and
//! `just test-features` builds permutations where that message type is off. The
//! Kap. 2.13 rule itself is message-type agnostic — see
//! `parse::check_interchange_party_identity`.)
#![cfg(feature = "reqote")]

//! UNB and NAD must name the same parties — BDEW Allgemeine Festlegungen Kap. 2.13.
//!
//! > "Die im UNB- und NAD-Segment für den Absender / Empfänger verwendeten
//! > MP-ID sind identisch."
//! >
//! > — Allgemeine Festlegungen V6.1d Kap. 2.13
//!
//! The rule applies to every EDI@Energy message, and the reason it is enforced
//! at parse time is an authorisation one: AS4 authenticates the *envelope*
//! sender, while mako's business layer (consent gates, partner lookup, role
//! resolution) reads `NAD+MS`. If the two may disagree, an authenticated
//! partner can attribute a message to a different market participant.

const SENDER: &str = "9900555000005";
const RECEIVER: &str = "9900357000004";
const IMPOSTOR: &str = "9900111000002";

fn interchange(unb_sender: &str, nad_sender: &str) -> Vec<u8> {
    format!(
        "UNB+UNOC:3+{unb_sender}:500+{RECEIVER}:500+260804:1045+REF1'\
UNH+MSG1+REQOTE:D:10A:UN:1.3c'BGM+311+35003'DTM+137:202608041045?+00:303'\
RFF+Z13:35003'NAD+MS+{nad_sender}::293'NAD+MR+{RECEIVER}::293'\
UNT+7+MSG1'UNZ+1+REF1'"
    )
    .into_bytes()
}

#[test]
fn a_consistent_interchange_parses() {
    let wire = interchange(SENDER, SENDER);
    edi_energy::parse(&wire).expect("UNB and NAD agree — must parse");
}

/// The defect this check exists to close.
#[test]
fn a_sender_claiming_another_party_in_nad_is_rejected() {
    // The envelope — and therefore the AS4-authenticated identity — is SENDER,
    // but the message body claims to come from IMPOSTOR.
    let wire = interchange(SENDER, IMPOSTOR);
    let err = edi_energy::parse(&wire).expect_err("a party mismatch must not parse");

    match err {
        edi_energy::Error::InterchangePartyMismatch {
            qualifier,
            nad_qualifier,
            ref unb_id,
            ref nad_id,
            message_index,
        } => {
            assert_eq!(qualifier, "DE0004");
            assert_eq!(nad_qualifier, "MS");
            assert_eq!(unb_id, SENDER);
            assert_eq!(nad_id, IMPOSTOR);
            assert_eq!(message_index, 0);
        }
        other => panic!("expected InterchangePartyMismatch, got {other}"),
    }

    // The message must name the rule, so an operator reading a rejected
    // interchange knows why.
    let rendered = edi_energy::parse(&wire).unwrap_err().to_string();
    assert!(rendered.contains("Kap. 2.13"), "{rendered}");
}

/// A mismatched receiver is the same defect in the other direction.
#[test]
fn a_receiver_mismatch_is_rejected_too() {
    let wire = format!(
        "UNB+UNOC:3+{SENDER}:500+{RECEIVER}:500+260804:1045+REF1'\
UNH+MSG1+REQOTE:D:10A:UN:1.3c'BGM+311+35003'DTM+137:202608041045?+00:303'\
RFF+Z13:35003'NAD+MS+{SENDER}::293'NAD+MR+{IMPOSTOR}::293'\
UNT+7+MSG1'UNZ+1+REF1'"
    )
    .into_bytes();
    let err = edi_energy::parse(&wire).expect_err("a receiver mismatch must not parse");
    assert!(
        matches!(
            err,
            edi_energy::Error::InterchangePartyMismatch {
                nad_qualifier: "MR",
                ..
            }
        ),
        "expected an MR mismatch, got {err}"
    );
}

/// An absent NAD is not a mismatch — some profiles omit a party, and whether
/// that is legal is an AHB question, not an envelope one.
#[test]
fn a_message_without_a_sender_nad_is_not_a_mismatch() {
    let wire = format!(
        "UNB+UNOC:3+{SENDER}:500+{RECEIVER}:500+260804:1045+REF1'\
UNH+MSG1+REQOTE:D:10A:UN:1.3c'BGM+311+35003'DTM+137:202608041045?+00:303'\
RFF+Z13:35003'NAD+MR+{RECEIVER}::293'\
UNT+6+MSG1'UNZ+1+REF1'"
    )
    .into_bytes();
    edi_energy::parse(&wire).expect("a missing NAD+MS is an AHB concern, not an envelope one");
}

/// The UNB qualifier must survive parsing.
///
/// S002 is `[0004 identification, 0007 qualifier, 0008 reverse routing]`, so the
/// qualifier is the **second** component; the third is the reverse-routing
/// address, which BDEW interchanges omit — reading it yields an empty string for
/// every real message.
///
/// The qualifier is not decoration: it says which authority issued the MP-ID,
/// and `500` (BDEW) against a GS1 GLN is a Syntaxfehler the counterparty
/// rejects with a CONTRL.
#[test]
fn the_unb_qualifier_is_read_from_the_right_component() {
    let wire = interchange(SENDER, SENDER);
    let parsed = edi_energy::Platform::with_all_profiles()
        .parse_interchange_full(&wire)
        .expect("a consistent interchange parses");
    assert_eq!(parsed.header.sender_qualifier.as_ref(), "500");
    assert_eq!(parsed.header.receiver_qualifier.as_ref(), "500");
    assert_eq!(parsed.header.sender_id.as_ref(), SENDER);
}

/// A GLN sender carries qualifier `14`, and the parser must not normalise it
/// to the BDEW code — the two identify different issuing authorities.
#[test]
fn a_gln_sender_keeps_its_own_qualifier() {
    let wire = format!(
        "UNB+UNOC:3+4012345000023:14+{RECEIVER}:500+260804:1045+REF1'\
UNH+MSG1+REQOTE:D:10A:UN:1.3c'BGM+311+35003'DTM+137:202608041045?+00:303'\
RFF+Z13:35003'NAD+MS+4012345000023::9'NAD+MR+{RECEIVER}::293'\
UNT+7+MSG1'UNZ+1+REF1'"
    )
    .into_bytes();
    let parsed = edi_energy::Platform::with_all_profiles()
        .parse_interchange_full(&wire)
        .expect("parses");
    assert_eq!(parsed.header.sender_qualifier.as_ref(), "14");
    assert_eq!(parsed.header.receiver_qualifier.as_ref(), "500");
}

/// The rule has to hold on **every** path that yields a message.
///
/// `parse` and `parse_interchange_full` enforced it; the buffered iterator did
/// not, even though it holds the `UNB` header the check needs. An AS4 adapter
/// that reached for `parse_interchange_buffered` — the path recommended for
/// exactly that job, because it exposes the envelope before deserialization —
/// got no Kap. 2.13 enforcement at all. An authorisation boundary that depends on
/// which overload the caller picked is not a boundary.
#[test]
fn the_buffered_iterator_enforces_the_rule_too() {
    let wire = interchange(SENDER, IMPOSTOR);
    let parser = edi_energy::Parser::new();

    let (header, iter) = parser
        .parse_interchange_buffered(std::io::Cursor::new(wire))
        .expect("the envelope itself is well-formed");
    assert_eq!(header.sender_id.as_ref(), SENDER);

    let results: Vec<_> = iter.collect();
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Err(edi_energy::Error::InterchangePartyMismatch { .. }))),
        "the buffered path must reject the impostor as the other paths do: {results:?}"
    );
}

/// …and it must not reject a consistent interchange.
#[test]
fn the_buffered_iterator_accepts_a_consistent_interchange() {
    let wire = interchange(SENDER, SENDER);
    let (_header, iter) = edi_energy::Parser::new()
        .parse_interchange_buffered(std::io::Cursor::new(wire))
        .expect("well-formed envelope");
    let results: Vec<_> = iter.collect();
    assert!(
        results.iter().all(std::result::Result::is_ok),
        "a consistent interchange must pass: {results:?}"
    );
    assert_eq!(results.len(), 1);
}

// ── The envelope is decided before the messages ───────────────────────────────

/// The `UNB` test indicator is readable when the interchange as a whole is not.
///
/// Allgemeine Festlegungen V6.1d Kap. 3 forbids processing a test interchange on a
/// production endpoint, and that decision belongs to the envelope. Taking it
/// from a full parse makes it conditional on the whole interchange being
/// acceptable — so an interchange that is both flagged **and** defective, the
/// one least worth trusting, would be the one the guard does not see.
///
/// The Kap. 2.13 party mismatch is the defect used here because it is one of the
/// several a full parse refuses *after* the segments decode cleanly. Bytes that
/// do not decode into segments at all carry no readable `UNB` either, and there
/// is nothing to decide from.
#[test]
fn the_test_indicator_survives_an_interchange_a_full_parse_refuses() {
    // DE 0035 is element 10 of UNB; this fixture ends its UNB at element 4, so
    // six separators carry the flag into position. `NAD+MS` names a third party.
    let flagged_and_defective = format!(
        "UNB+UNOC:3+{SENDER}:500+{RECEIVER}:500+260804:1045+REF1++++++1'\
UNH+MSG1+REQOTE:D:10A:UN:1.3c'BGM+311+35003'DTM+137:202608041045?+00:303'\
RFF+Z13:35003'NAD+MS+{IMPOSTOR}::293'NAD+MR+{RECEIVER}::293'\
UNT+7+MSG1'UNZ+1+REF1'"
    )
    .into_bytes();

    let platform = edi_energy::Platform::with_all_profiles();

    // The premise: a full parse refuses this interchange.
    assert!(
        platform
            .parse_interchange_full(&flagged_and_defective)
            .is_err(),
        "the fixture must be one a full parse refuses, or the test proves nothing"
    );

    let header = platform
        .parse_interchange_header(&flagged_and_defective)
        .expect("the UNB is intact and must still be readable");
    assert!(
        header.test_indicator,
        "DE 0035 = 1 must be visible without the interchange parsing as a whole"
    );
    assert_eq!(&*header.sender_id, SENDER);
    assert_eq!(&*header.control_ref, "REF1");
}

/// The same envelope without the flag reads as production, so the test above is
/// about DE 0035 and not about the rewritten `UNB`.
#[test]
fn an_unflagged_envelope_reads_as_production() {
    let wire = interchange(SENDER, SENDER);
    let header = edi_energy::Platform::with_all_profiles()
        .parse_interchange_header(&wire)
        .expect("a well-formed interchange has a readable header");
    assert!(!header.test_indicator);
}

#[test]
fn syntax_versions_preserve_the_wire_code_and_year() {
    use edi_energy::SyntaxVersion;
    let platform = edi_energy::Platform::with_all_profiles();
    for (code, date, expected) in [
        ("3", "260101", SyntaxVersion::V3),
        ("4", "20260101", SyntaxVersion::V4),
        ("X", "20260101", SyntaxVersion::X),
    ] {
        let wire = format!("UNB+UNOC:{code}+{SENDER}:500+{RECEIVER}:500+{date}:0900+REF1'");
        let header = platform.parse_interchange_header(wire.as_bytes()).unwrap();
        assert_eq!(header.syntax_version, expected);
        assert_eq!(header.transmission_date().unwrap().year(), 2026);
        #[cfg(feature = "serde")]
        assert_eq!(serde_json::to_value(header).unwrap()["syntaxVersion"], code);
    }
}

#[test]
fn invalid_trailers_fail_before_any_member_is_available() {
    let wire = String::from_utf8(interchange(SENDER, SENDER)).unwrap();
    let parser = edi_energy::Parser::new();
    for (from, to) in [
        ("UNZ+1+REF1'", ""),
        ("UNZ+1", "UNZ+0"),
        ("UNZ+1", "UNZ+X"),
        ("UNZ+1+REF1", "UNZ+1+OTHER"),
        ("UNZ+1+REF1", "UNZ+1"),
        ("UNT+7", "UNT+6"),
        ("UNT+7+MSG1", "UNT+7+OTHER"),
    ] {
        let broken = wire.replace(from, to);
        assert!(
            parser.parse_interchange_full(broken.as_bytes()).is_err(),
            "{broken}"
        );
        assert!(
            parser
                .parse_interchange_buffered(broken.as_bytes())
                .is_err(),
            "{broken}"
        );
    }
}
