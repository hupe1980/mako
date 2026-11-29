//! Guards for the builder writer output.
//!
//! Both writer macros escape a value: `emit_seg!` writes through
//! `Writer::write_simple`, where a `:` inside an element is data, and
//! `emit_comp!` through `Writer::write_composites`, where the component
//! boundaries are the structure itself. The tests prove the property that
//! matters on the wire — separator-hostile runtime values survive a
//! round-trip, and `UNT` counts the message — and pin the DE 2379 discipline.

use std::fmt::Write as _;
use std::path::Path;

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
