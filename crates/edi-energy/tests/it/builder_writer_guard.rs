//! Guards for the builder writer output.
//!
//! Simple elements retain separators as data. Composite elements retain their
//! component boundaries. The wire checks cover escaping, trailers and DE 2379.

use std::fmt::Write as _;
use std::path::Path;

/// A constructed message has no source offsets. Parsing the rendered wire supplies them.
#[cfg(all(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "iftsta",
    feature = "insrpt",
    feature = "orders",
    feature = "reqote",
    feature = "remadv",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "pricat",
    feature = "utilts",
))]
#[test]
fn every_direct_builder_preserves_its_reference_and_wire() {
    use edi_energy::{EdiEnergyMessage, Release, builders::*};

    macro_rules! check {
        ($builder:ident, $release:literal) => {{
            let builder = $builder::new(Release::new($release))
                .sender("4012345000023")
                .receiver("9900357000004")
                .message_ref("R'1")
                .document_date("202612110900");
            let wire = builder.clone().serialize().unwrap();
            let built = builder.build().unwrap();
            assert_eq!(built.serialize().unwrap(), wire, stringify!($builder));
            assert!(
                built
                    .segments()
                    .iter()
                    .all(|s| s.span == edifact::Span::default())
            );
            let parsed = edi_energy::parse(&wire).unwrap();
            assert_eq!(parsed.message_ref(), "R'1");
            let segments = parsed.segments();
            let trailer = segments.last().unwrap();
            assert_eq!(trailer.tag, "UNT");
            assert_eq!(trailer.element_str(1), Some("R'1"));
            assert_eq!(
                trailer.element_str(0).unwrap().parse::<usize>().unwrap(),
                segments.len()
            );
            assert!(trailer.span.end > 0);
        }};
    }
    check!(UtilmdBuilder, "S2.2");
    check!(MsconsBuilder, "2.5");
    check!(AperakBuilder, "2.2");
    check!(IftstaBuilder, "2.1");
    check!(InsrptBuilder, "1.1a");
    check!(OrdersBuilder, "1.4c");
    check!(ReqoteBuilder, "1.3c");
    check!(RemadvBuilder, "2.9e");
    check!(OrdchgBuilder, "1.2");
    check!(OrdrespBuilder, "1.4c");
    check!(QuotesBuilder, "1.3c");
    check!(ComdisBuilder, "1.0g");
    check!(PricatBuilder, "2.1");
    check!(UtiltsBuilder, "1.1e");
}

/// The property the discipline exists for: an APERAK error text containing
/// the component separator and the release character arrives intact, escaped
/// on the wire rather than split into components.
#[cfg(feature = "aperak")]
#[test]
fn separator_hostile_free_text_round_trips() {
    use edi_energy::Release;
    use edi_energy::builders::AperakBuilder;

    let hostile = "Fehler: DE 0062? fehlt + Wert ungültig";
    let msg = AperakBuilder::new(Release::new("2.4a"))
        .sender("9900987654321")
        .receiver("9900123456789")
        .error_text(hostile)
        .build()
        .expect("build APERAK");

    let ftx = msg
        .segments()
        .iter()
        .find(|s| s.tag == "FTX")
        .expect("FTX segment present");
    let text = ftx.component_str(3, 0).unwrap_or("");
    assert_eq!(
        text, hostile,
        "the free text must survive the writer/parser round-trip unchanged"
    );
}

/// `UNT` DE 0074 must equal the number of segments in the message, counting
/// `UNH` and `UNT` themselves and **excluding** the interchange envelope.
///
/// The writer derives the count from its own bookkeeping. A writer that records
/// only some emit paths, or that counts over its whole lifetime rather than the
/// current message, produces an interchange that fails its own `UNT` check at
/// the counterparty — the class of defect a syntactically valid message hides,
/// because every segment is well-formed and only the tally is wrong.
#[cfg(feature = "aperak")]
#[test]
fn unt_segment_count_matches_the_message() {
    use edi_energy::Release;
    use edi_energy::builders::AperakBuilder;

    let msg = AperakBuilder::new(Release::new("2.4a"))
        .sender("9900987654321")
        .receiver("9900123456789")
        .error_text("Prüfidentifikator ungültig")
        .build()
        .expect("build APERAK");

    let segments = msg.segments();
    let unh = segments
        .iter()
        .position(|s| s.tag == "UNH")
        .expect("UNH present");
    let unt_idx = segments
        .iter()
        .position(|s| s.tag == "UNT")
        .expect("UNT present");
    let expected = unt_idx - unh + 1;

    let declared: usize = segments[unt_idx]
        .element_str(0)
        .expect("UNT DE 0074 present")
        .parse()
        .expect("DE 0074 is numeric");

    let tags: Vec<&str> = segments.iter().map(|s| s.tag.as_ref()).collect();
    assert_eq!(
        declared, expected,
        "UNT declared {declared} segments, message has {expected} (tags: {tags:?})"
    );
}

// ── DE 2379 discipline ───────────────────────────────────────────────────────

/// The Dokumentendatum is `303` in every AHB, so no builder may emit it as `102`.
///
/// `DTM+137` carries DE 2379 = `303` (`CCYYMMDDHHMMZZZ`) with `[931]` fixing
/// the zone to `+00`, in every Anwendungsfall of all 31 AHB documents across
/// both format-version generations. `102` appears in none of them.
#[test]
fn the_dokumentendatum_is_never_emitted_as_102() {
    let builders = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/builders");
    let mut offenders = String::new();
    for entry in std::fs::read_dir(&builders).expect("read builders dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read builder source");
        for line in src.lines() {
            let line = line.trim();
            if line.starts_with("//") {
                continue;
            }
            if line.contains("\"137\"") && line.contains("\"102\"") {
                let _ = writeln!(offenders, "{}: {line}", path.display());
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "DTM+137 is DE 2379 `303` in every EDI@Energy AHB:\n{offenders}"
    );
}

/// A value emitted in format `303` must carry the `[931]` zone.
///
/// `CCYYMMDDHHMMZZZ` without the `ZZZ` is not a `303` value — mako's own
/// `parse_dtm_datetime` rejects it, and so does a conformant counterparty. Every
/// emit site therefore goes through `ccyymmddhhmm_utc`, which appends `+00` to a
/// zone-less `CCYYMMDDHHMM` stamp and refuses anything else — a bare `CCYYMMDD`
/// above all, which padding would turn into UTC midnight (see
/// `roundtrip::utilmd_transaction_tests::a_bare_date_in_a_303_dtm_is_refused`).
#[test]
fn every_303_value_is_zone_normalised() {
    let builders = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/builders");
    let mut offenders = String::new();
    for entry in std::fs::read_dir(&builders).expect("read builders dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs")
            || path.file_name().and_then(|n| n.to_str()) == Some("mod.rs")
        {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read builder source");
        for line in src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || !trimmed.contains("\"303\"") {
                continue;
            }
            if trimmed.contains("emit_comp!") && !trimmed.contains("ccyymmddhhmm_utc") {
                let _ = writeln!(offenders, "{}: {trimmed}", path.display());
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "a DE 2379 `303` value needs its `[931]` zone — route it through \
         `ccyymmddhhmm_utc`:\n{offenders}"
    );
}

#[cfg(any(feature = "reqote", feature = "utilmd"))]
mod certificate_names {
    #[cfg(feature = "reqote")]
    use edi_energy::builders::ReqoteBuilder;
    #[cfg(feature = "utilmd")]
    use edi_energy::builders::UtilmdBuilder;
    use edi_energy::{EdiEnergyMessage, Error, Release};

    type Sender = fn(&str, &str, bool) -> Result<Vec<edifact::OwnedSegment>, Box<Error>>;

    const SENDERS: &[Sender] = &[
        #[cfg(feature = "reqote")]
        reqote,
        #[cfg(feature = "utilmd")]
        utilmd,
    ];

    #[cfg(feature = "reqote")]
    fn reqote(
        issuer: &str,
        subject: &str,
        build: bool,
    ) -> Result<Vec<edifact::OwnedSegment>, Box<Error>> {
        let builder = ReqoteBuilder::new(Release::new("1.3c"))
            .sender("9900987654321")
            .receiver("9900123456789")
            .product("Z68", "9991000000432")
            .smgw_delivery("endpoint-v4", "endpoint-v6", issuer, subject);
        if build {
            return Ok(builder.build()?.segments().to_vec());
        }
        Ok(edi_energy::parse(&builder.serialize()?)?
            .segments()
            .to_vec())
    }

    #[cfg(feature = "utilmd")]
    fn utilmd(
        issuer: &str,
        subject: &str,
        build: bool,
    ) -> Result<Vec<edifact::OwnedSegment>, Box<Error>> {
        let builder = UtilmdBuilder::new(Release::new("S2.2"))
            .sender("9900987654321")
            .receiver("9900123456789")
            .transaction("VORGANG-1")
            .free_text("Z24", issuer)
            .free_text("Z23", subject)
            .done();
        if build {
            return Ok(builder.build()?.segments().to_vec());
        }
        Ok(edi_energy::parse(&builder.serialize()?)?
            .segments()
            .to_vec())
    }

    #[test]
    fn decoded_issuer_and_subject_survive_continuation() {
        for (send, build) in SENDERS
            .iter()
            .copied()
            .flat_map(|send| [(send, true), (send, false)])
        {
            for (name, components) in [
                ("Stadtwerk Musterstadt".into(), 1),
                ("CN=Stadtwerk".into(), 1),
                ("ä".repeat(512), 1),
                ("A".repeat(513), 2),
                ("?+:'".repeat(128), 1),
                (format!("{}e\u{301}🦀", "A".repeat(510)), 2),
                (format!("{}  ,=\\CN", "A".repeat(512)), 2),
                (format!("{} {}", "A".repeat(512), "B".repeat(2046)), 5),
                (format!("{}?+:'", "ä".repeat(509)), 2),
                (format!("{} Stadtwerk", "ä".repeat(511)), 2),
                (format!("{} Stadtwerk", "ä".repeat(512)), 2),
                ("ä".repeat(2560), 5),
            ] {
                for (issuer, subject) in [(name.as_str(), "CN=EMT"), ("CN=CA", name.as_str())] {
                    let segments = send(issuer, subject, build).unwrap();
                    for (qualifier, expected) in [("Z24", issuer), ("Z23", subject)] {
                        let ftx = segments
                            .iter()
                            .find(|s| s.tag == "FTX" && s.element_str(0) == Some(qualifier))
                            .unwrap();
                        let parts: Vec<_> = ftx.get_element(3).unwrap().components().collect();
                        assert_eq!(parts.concat(), expected);
                        assert_eq!(
                            edi_energy::messages::segments::certificate_name(ftx).as_deref(),
                            Some(expected)
                        );
                        assert_eq!(parts.len(), if expected == name { components } else { 1 });
                        assert!(parts.iter().all(|p| !p.is_empty()
                            && p.chars().count() <= 512
                            && !p.starts_with(' ')
                            && !p.ends_with(' ')));
                    }
                }
            }
        }
    }

    #[test]
    fn serialization_accepts_exactly_the_names_with_a_legal_partition() {
        // Work backwards from the end, allowing every legal cut. The sender
        // works forwards and chooses one cut at each boundary.
        fn fits(name: &str) -> bool {
            let chars: Vec<_> = name.chars().collect();
            let n = chars.len();
            let mut admitted = vec![false; n + 1];
            admitted[n] = true;
            for _ in 0..5 {
                let mut next = admitted.clone();
                for start in 0..n {
                    next[start] = chars[start] != ' '
                        && (start + 1..=n.min(start + 512))
                            .any(|end| chars[end - 1] != ' ' && admitted[end]);
                }
                admitted = next;
            }
            n > 0 && admitted[0]
        }
        for prefix in [510, 511, 512, 513] {
            for blanks in [1, 2, 510, 511] {
                let name = format!(
                    "{}{space}{}",
                    "A".repeat(prefix),
                    "B".repeat(2045),
                    space = " ".repeat(blanks)
                );
                assert_eq!(
                    SENDERS[0](&name, "CN=EMT", false).is_ok(),
                    fits(&name),
                    "{prefix}+{blanks}"
                );
            }
        }
    }

    #[cfg(feature = "utilmd")]
    #[test]
    fn ordinary_free_text_keeps_its_single_escaped_value() {
        let note = "A?:+".repeat(130);
        let msg = UtilmdBuilder::new(Release::new("S2.2"))
            .sender("9900987654321")
            .receiver("9900123456789")
            .transaction("FIRST")
            .free_text("ACB", &note)
            .done()
            .build()
            .unwrap();
        let seg = msg.segments().iter().find(|s| s.tag == "FTX").unwrap();
        assert_eq!(
            seg.get_element(3).unwrap().components().collect::<Vec<_>>(),
            [note.as_str()]
        );
        assert!(edi_energy::messages::segments::certificate_name(seg).is_none());
    }

    #[cfg(feature = "reqote")]
    #[test]
    fn each_z17_endpoint_is_required_before_emission() {
        for (ipv4, ipv6) in [("", "v6"), ("v4", ""), (" ", "v6"), ("v4", " ")] {
            let order = ReqoteBuilder::new(Release::new("1.3c"))
                .sender("9900987654321")
                .receiver("9900123456789")
                .product("Z68", "9991000000432")
                .smgw_delivery(ipv4, ipv6, "CA", "EMT");
            assert!(
                matches!(order.clone().serialize(), Err(Error::Serialize(msg)) if msg.contains("FTX+Z17"))
            );
            assert!(matches!(order.build(), Err(Error::Serialize(msg)) if msg.contains("FTX+Z17")));
        }
    }

    #[cfg(feature = "reqote")]
    #[test]
    fn an_explicit_delivery_target_requires_one_z68_line() {
        let target = ReqoteBuilder::new(Release::new("1.3c"))
            .sender("9900987654321")
            .receiver("9900123456789")
            .smgw_delivery("v4", "v6", "CA", "EMT");
        for request in [
            target.clone(),
            target.clone().product("Z67", "9991000003056"),
            target
                .product("Z68", "9991000000432")
                .product("Z68", "9991000003121"),
        ] {
            assert!(matches!(
                request.clone().serialize(),
                Err(Error::Serialize(_))
            ));
            assert!(matches!(request.build(), Err(Error::Serialize(_))));
        }
    }

    #[cfg(feature = "utilmd")]
    #[test]
    fn a_later_invalid_transaction_fails_the_entire_utilmd() {
        let msg = UtilmdBuilder::new(Release::new("S2.2"))
            .sender("9900987654321")
            .receiver("9900123456789")
            .transaction("FIRST")
            .free_text("Z24", "CA")
            .done()
            .transaction("SECOND")
            .free_text("Z23", "A".repeat(2561))
            .done();
        assert!(matches!(msg.clone().serialize(), Err(Error::Serialize(_))));
        assert!(matches!(msg.build(), Err(Error::Serialize(_))));
    }

    #[test]
    fn unrepresentable_names_fail_before_a_message_is_returned() {
        for (send, build) in SENDERS
            .iter()
            .copied()
            .flat_map(|send| [(send, true), (send, false)])
        {
            for name in [
                String::new(),
                " leading".into(),
                "trailing ".into(),
                "A".repeat(2561),
                format!("A{}B", " ".repeat(511)),
                format!("{} {}", "A".repeat(512), "B".repeat(2047)),
            ] {
                for (issuer, subject, qualifier) in [
                    (name.as_str(), "CN=EMT", "Z24"),
                    ("CN=CA", name.as_str(), "Z23"),
                ] {
                    let error = send(issuer, subject, build).unwrap_err();
                    let Error::Serialize(reason) = *error else {
                        panic!("expected FTX+{qualifier} refusal");
                    };
                    assert!(reason.contains(qualifier));
                }
            }
        }
    }
}
