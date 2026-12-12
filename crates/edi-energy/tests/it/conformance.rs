//! Conformance tests — drive the full validation pipeline against file-based
//! fixtures stored in `tests/fixtures/`.
//!
//! # Layout
//!
//! ```text
//! tests/fixtures/
//!   <message_type>/
//!     valid/
//!       <name>.edi           — must parse + validate without errors
//!     invalid/
//!       <name>.edi           — must parse; validation must produce errors
//!       <name>.expected.json — lists the rule-ID prefixes that must fire
//! ```
//!
//! # Expected JSON schema
//!
//! ```json
//! { "expected_rule_prefixes": ["SEM-UTILMD-LOKATIONS-ID"] }
// Helper functions and imports are gated by the same #[cfg(any(feature = …))]
// blocks as the test fns that call them — no blanket suppression needed.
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
use std::path::{Path, PathBuf};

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
use edi_energy::{EdiEnergyMessage, Platform};

/// Deterministic reference date used by all conformance tests.
///
/// Derived dynamically from the latest `valid_from` across all registered
/// profiles, plus a 365-day margin.  This means the date automatically
/// advances when new profiles (with later `valid_from` dates) are imported,
/// without any manual constant update.
///
/// If no profile has a `valid_from` date, falls back to 2027-01-01.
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
fn conformance_reference_date() -> time::Date {
    use edi_energy::registry::ReleaseRegistry;
    let registry = ReleaseRegistry::global();
    let latest = registry
        .all_profiles()
        .iter()
        .filter_map(|p| p.valid_from())
        .max();
    match latest {
        Some(d) => d.saturating_add(time::Duration::days(365)),
        None => time::Date::from_calendar_date(2027, time::Month::January, 1)
            .expect("hard-coded fallback date is valid"),
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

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
fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Load every `*.edi` file directly under `dir`, returning `(name, bytes)`.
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
fn load_edi_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("cannot read fixture directory")
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("edi"))
        .map(|e| {
            let path = e.path();
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_owned();
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
            (name, bytes)
        })
        .collect();
    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    files
}

/// Parse `<name>.expected.json` next to an invalid `.edi` file.
#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl"
))]
fn load_expected(dir: &Path, name: &str) -> Vec<String> {
    let json_path = dir.join(format!("{name}.expected.json"));
    let raw = std::fs::read_to_string(&json_path)
        .unwrap_or_else(|_| panic!("missing {}", json_path.display()));
    let value: serde_json::Value = serde_json::from_str(&raw)
        .unwrap_or_else(|_| panic!("invalid JSON in {}", json_path.display()));
    value["expected_rule_prefixes"]
        .as_array()
        .unwrap_or_else(|| {
            panic!(
                "expected_rule_prefixes must be an array in {}",
                json_path.display()
            )
        })
        .iter()
        .map(|v| {
            v.as_str()
                .unwrap_or_else(|| {
                    panic!(
                        "expected_rule_prefixes must be strings in {}",
                        json_path.display()
                    )
                })
                .to_owned()
        })
        .collect()
}

// ── Valid fixture runner ──────────────────────────────────────────────────────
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
fn run_valid_fixtures(message_type: &str) {
    let dir = fixtures_dir().join(message_type).join("valid");
    let files = load_edi_files(&dir);
    assert!(
        !files.is_empty(),
        "no valid fixtures found under {}",
        dir.display()
    );
    for (name, bytes) in files {
        let msg = Platform::with_all_profiles()
            .parse(&bytes)
            .unwrap_or_else(|e| {
                panic!("[{message_type}/valid/{name}] parse error: {e}");
            });
        let report = msg
            .validate_on_date(conformance_reference_date())
            .unwrap_or_else(|e| {
                panic!("[{message_type}/valid/{name}] validate() error: {e}");
            });
        assert!(
            report.is_sendable(),
            "[{message_type}/valid/{name}] rules applied: {}, sending refusals: {:#?}",
            report.ahb_rules_applied(),
            report.sending_refusals().collect::<Vec<_>>()
        );
    }
}

// ── Invalid fixture runner ────────────────────────────────────────────────────
#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "contrl"
))]
fn run_invalid_fixtures(message_type: &str) {
    let dir = fixtures_dir().join(message_type).join("invalid");
    let files = load_edi_files(&dir);
    assert!(
        !files.is_empty(),
        "no invalid fixtures found under {}",
        dir.display()
    );
    for (name, bytes) in files {
        let expected_prefixes = load_expected(&dir, &name);
        let msg = Platform::with_all_profiles()
            .parse(&bytes)
            .unwrap_or_else(|e| {
                panic!("[{message_type}/invalid/{name}] parse error: {e}");
            });
        let report = msg
            .validate_on_date(conformance_reference_date())
            .unwrap_or_else(|e| {
                panic!("[{message_type}/invalid/{name}] validate() error: {e}");
            });
        assert!(
            report.has_errors(),
            "[{message_type}/invalid/{name}] expected errors in report, but report is valid"
        );
        for prefix in &expected_prefixes {
            let filtered = report.filter_by_rule_prefix(prefix);
            assert!(
                filtered.has_errors(),
                "[{message_type}/invalid/{name}] expected rule '{prefix}' to fire, \
                 but it was not found in errors: {:#?}",
                report.errors()
            );
        }
    }
}

// ── Test cases ────────────────────────────────────────────────────────────────

#[cfg(feature = "utilmd")]
#[test]
fn conformance_utilmd_valid() {
    run_valid_fixtures("utilmd");
}

#[cfg(feature = "utilmd")]
#[test]
fn the_gas_balancing_code_requires_its_complete_codelist_value() {
    // UTILMD AHB Gas 1.1 ch. 5.1 p. 22 prints the prefix and suffix in the same DE 1131.
    let wire = include_str!("../fixtures/utilmd/valid/pid_44123_gas.edi");
    let truncated = wire.replace("GABi-RLMmT", "RLMmT");
    assert_ne!(wire, truncated);
    let parsed = Platform::with_all_profiles()
        .parse(truncated.as_bytes())
        .unwrap();
    let report = parsed
        .validate_on_date(conformance_reference_date())
        .unwrap();
    assert!(
        report
            .sending_refusals()
            .any(|i| i.rule_id() == Some("AHB-44123-00062-CCI-1131-CODE"))
    );
}

#[cfg(feature = "utilmd")]
#[test]
fn conformance_utilmd_invalid() {
    run_invalid_fixtures("utilmd");
}

#[cfg(feature = "mscons")]
#[test]
fn conformance_mscons_valid() {
    run_valid_fixtures("mscons");
}

#[cfg(feature = "mscons")]
#[test]
fn conformance_mscons_invalid() {
    run_invalid_fixtures("mscons");
}

#[cfg(feature = "aperak")]
#[test]
fn conformance_aperak_valid() {
    run_valid_fixtures("aperak");
}

#[cfg(feature = "aperak")]
#[test]
fn conformance_aperak_invalid() {
    run_invalid_fixtures("aperak");
}

#[cfg(feature = "contrl")]
#[test]
fn conformance_contrl_valid() {
    run_valid_fixtures("contrl");
}

#[cfg(feature = "contrl")]
#[test]
fn conformance_contrl_invalid() {
    run_invalid_fixtures("contrl");
}

#[cfg(feature = "iftsta")]
#[test]
fn conformance_iftsta_valid() {
    run_valid_fixtures("iftsta");
}

#[cfg(feature = "insrpt")]
#[test]
fn conformance_insrpt_valid() {
    run_valid_fixtures("insrpt");
}

#[cfg(feature = "invoic")]
#[test]
fn conformance_invoic_valid() {
    run_valid_fixtures("invoic");
}

#[cfg(feature = "remadv")]
#[test]
fn conformance_remadv_valid() {
    run_valid_fixtures("remadv");
}

#[cfg(feature = "reqote")]
#[test]
fn conformance_reqote_valid() {
    run_valid_fixtures("reqote");
}

#[cfg(feature = "orders")]
#[test]
fn conformance_orders_valid() {
    run_valid_fixtures("orders");
}

#[cfg(feature = "ordchg")]
#[test]
fn conformance_ordchg_valid() {
    run_valid_fixtures("ordchg");
}

#[cfg(feature = "ordrsp")]
#[test]
fn conformance_ordrsp_valid() {
    run_valid_fixtures("ordrsp");
}

#[cfg(feature = "partin")]
#[test]
fn conformance_partin_valid() {
    run_valid_fixtures("partin");
}

#[cfg(feature = "aperak")]
#[test]
fn aperak_selects_its_named_column_independently_of_the_document_number() {
    let unknown_edition = b"UNH+1+APERAK:D:07B:UN:NEXT'BGM+313+29001'UNT+3+1'";
    assert_eq!(
        edi_energy::parse_envelope_only(unknown_edition)
            .unwrap()
            .pruefidentifikator(),
        None
    );
    for (fixture, original) in [
        (
            include_bytes!("../fixtures/aperak/valid/verarbeitbarkeitsfehler.edi").as_slice(),
            "00029001",
        ),
        (
            include_bytes!("../fixtures/aperak/valid/anerkennungsmeldung.edi").as_slice(),
            "00029002",
        ),
    ] {
        for document in ["29001", "29002", "73592", "REF-A"] {
            let start = fixture
                .windows(original.len())
                .position(|bytes| bytes == original.as_bytes())
                .unwrap();
            let mut wire = fixture.to_vec();
            wire.splice(start..start + original.len(), document.bytes());
            let light = edi_energy::parse_envelope_only(&wire).unwrap();
            assert_eq!(light.pruefidentifikator(), None);
            let message = Platform::with_all_profiles().parse(&wire).unwrap();
            let report = message.validate().unwrap();
            assert_eq!(report.pruefidentifikator(), None);
            assert!(message.detect_pruefidentifikator().is_err());
            for expected in [29001, 29002] {
                let checked = edi_energy::validate_and_check_pid(
                    &message,
                    edi_energy::Pruefidentifikator::new(expected).unwrap(),
                )
                .unwrap();
                assert_eq!(checked.issues_for_rule_id("EE-PID-001").count(), 1);
            }
            assert!(
                report.is_sendable(),
                "{document}: {:?}",
                report.sending_refusals().collect::<Vec<_>>()
            );
        }
    }
}

#[cfg(feature = "partin")]
#[test]
fn a_partin_tax_reference_uses_its_own_partys_country() {
    // PARTIN AHB 1.0f, ch. 3, pp. 4–5: 2P admits FC for a German party;
    // a foreign party uses 3P. Contacts in later NAD groups stay German.
    let fixture = include_str!("../fixtures/partin/valid/pid_37001_1_0f.edi");
    for (country, code, admitted) in [
        ("DE", "VA", true),
        ("DE", "FC", true),
        ("AT", "VA", true),
        ("AT", "FC", false),
    ] {
        let wire = fixture
            .replacen("Berlin++10115+DE", &format!("Berlin+++{country}"), 1)
            .replace("RFF+VA:", &format!("RFF+{code}:"));
        let message = Platform::with_all_profiles()
            .parse(wire.as_bytes())
            .unwrap();
        let report = message
            .validate_on_date(conformance_reference_date())
            .unwrap();
        let denied = report
            .errors()
            .iter()
            .any(|issue| issue.rule_id.as_deref() == Some("AHB-37001-00017-RFF-1153-CODE"));
        assert_eq!(!denied, admitted, "{country} {code}: {:?}", report.errors());
    }
}

#[cfg(feature = "pricat")]
#[test]
fn conformance_pricat_valid() {
    run_valid_fixtures("pricat");
}

#[cfg(feature = "quotes")]
#[test]
fn conformance_quotes_valid() {
    run_valid_fixtures("quotes");
}

#[cfg(feature = "comdis")]
#[test]
fn conformance_comdis_valid() {
    run_valid_fixtures("comdis");
}

#[cfg(feature = "utilts")]
#[test]
fn conformance_utilts_valid() {
    run_valid_fixtures("utilts");
}

/// The Meldepunkt's own ID decides which Prüfschablone branch applies, and a
/// rule that says so has to change a verdict.
///
/// QUOTES 15005 lists three `SG27` „Erforderliches Produkt" branches —
/// `[56]` Messlokation, `[57]` Netzlokation, `[58]` Steuerbare Ressource — and
/// names no branch for a Marktlokation. Every one of those Bedingungen is a
/// statement about the *value* in `LOC+172` DE 3225, which is what
/// [`Voraussetzung::ElementShape`] reads. Until it did, all three evaluated to
/// `Unknown`, the `SG27` was never demanded, and a 15005 answering about a
/// Messlokation without its Angebotsposition validated clean.
///
/// So this drives the same message twice and changes one value. The floor in
/// `extraction_fidelity` proves the rule still *parses*; this proves it still
/// *decides*.
#[cfg(feature = "quotes")]
#[test]
fn the_meldepunkt_id_selects_the_sg27_branch() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/quotes/valid/pid_15005_1_3b.edi");
    let melo = std::fs::read_to_string(&path).expect("the 15005 fixture");
    assert!(
        melo.contains("LOC+172+DE00056266802AO6G56M11SN51G21M24S'"),
        "the fixture names a Messlokation by its Zählpunktbezeichnung"
    );
    // The same message about a Marktlokation: `41373559241` is the worked
    // example in the BDEW Anwendungshilfe „Identifikatoren".
    let malo = melo.replace("DE00056266802AO6G56M11SN51G21M24S", "41373559241");

    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Quotes)
        .find(|p| p.release().as_str() == "1.3b")
        .expect("QUOTES 1.3b is shipped");
    let pid = edi_energy::Pruefidentifikator::new(15005).ok();

    let judge = |wire: &str| -> Vec<String> {
        // The Prüfschablone is about `UNH…UNT`; the interchange envelope is
        // the transport's.
        let segs: Vec<edifact::OwnedSegment> = edifact::from_bytes(wire.as_bytes())
            .map(|s| s.map(edifact::Segment::into_owned))
            .collect::<Result<Vec<_>, _>>()
            .expect("the fixture parses")
            .into_iter()
            .filter(|s| !matches!(s.tag.as_ref(), "UNB" | "UNZ"))
            .collect();
        profile
            .validate(&segs, pid)
            .iter()
            .filter_map(|i| i.rule_id().map(str::to_owned))
            .collect()
    };

    // With the Messlokation named, `[56]` holds and its SG27 is Muss — the
    // fixture carries it, so nothing is reported.
    assert!(
        judge(&melo).is_empty(),
        "the Messlokation branch is satisfied: {:?}",
        judge(&melo)
    );

    // With a Marktlokations-ID, none of the three Bedingungen holds, so the
    // SG27 the fixture still carries is not part of this column.
    let with_malo = judge(&malo);
    assert!(
        with_malo
            .iter()
            .any(|r| r.starts_with("AHB-15005-SG27-") && r.ends_with("-NOT-PERMITTED")),
        "a Marktlokations-ID selects no SG27 branch, so the group is not \
         permitted — got {with_malo:?}"
    );

    // Deleting the SG27 with the Messlokation named brings the demand back.
    let without = melo
        .lines()
        .filter(|l| {
            !l.starts_with("LIN+")
                && !l.starts_with("PIA+")
                && !l.starts_with("PRI+")
                && !l.starts_with("RNG+")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let missing = judge(&without);
    assert!(
        missing.iter().any(|r| r == "AHB-15005-SG27-00075-MISSING"),
        "[56] demands the Messlokation SG27 — got {missing:?}"
    );
}

/// The MSB's Antwort auf Berechnungsformel (UTILTS 25010) — one
/// `STS+E01` per Zeitraum out of `E_0218`, the 25001's Vorgangsnummer in
/// `RFF+TN`, and the `FTX+ACB` beside an `A99` (UTILTS AHB [533], [534],
/// [2005]) — validates against its AHB profile.
#[cfg(feature = "utilts")]
#[test]
fn the_antwort_auf_berechnungsformel_validates() {
    use edi_energy::builders::{UtiltsBuilder, UtiltsVorgang};
    let vorgang = UtiltsVorgang::new("ANTWORT0002", 25010)
        .antwort("A99", 1)
        .antwort_freitext("Die Messlokation fehlt im Lokationsbündel.")
        .ref_transaction("VORGANG0001");
    let bytes = UtiltsBuilder::new(edi_energy::Release::new("1.1e"))
        .sender("9900259000002")
        .receiver("9900259000001")
        .document_id("DOK25010")
        .document_date("202610150800")
        .add_vorgang(vorgang)
        .serialize()
        .expect("serialises");
    let msg = Platform::with_all_profiles().parse(&bytes).expect("parses");
    let report = msg
        .validate_on_date(conformance_reference_date())
        .expect("validates");
    assert!(
        report.is_valid(),
        "{}\n{:#?}",
        String::from_utf8_lossy(&bytes),
        report.errors()
    );
}

/// UTILTS AHB 1.1 ch. 5, p. 10 `[2005]` requires a remark for each A99 period in its own SG5.
#[cfg(feature = "utilts")]
#[test]
fn the_formula_remark_is_owed_by_the_period_that_reports_other() {
    use edi_energy::builders::{UtiltsBuilder, UtiltsVorgang};
    for (second_code, valid) in [("A12", true), ("A99", false)] {
        let wire = UtiltsBuilder::new(edi_energy::Release::new("1.1e"))
            .sender("9900259000002")
            .receiver("9900259000001")
            .document_date("202610150800")
            .add_vorgang(
                UtiltsVorgang::new("FIRST", 25010)
                    .antwort("A99", 1)
                    .antwort_freitext("Die Messlokation fehlt.")
                    .ref_transaction("FORMULA1"),
            )
            .add_vorgang(
                UtiltsVorgang::new("SECOND", 25010)
                    .antwort(second_code, 1)
                    .ref_transaction("FORMULA2"),
            )
            .serialize()
            .unwrap();
        let msg = Platform::with_all_profiles().parse(&wire).unwrap();
        let report = msg.validate_on_date(conformance_reference_date()).unwrap();
        assert_eq!(
            report.is_valid(),
            valid,
            "{second_code}: {:?}",
            report.errors()
        );
        assert_eq!(
            report
                .errors()
                .iter()
                .any(|e| e.rule_id() == Some("AHB-25010-00018-FTX-MISSING")),
            !valid
        );
    }
}

/// The NB's Änderung der Lokationsbündelstruktur to the MSB (UTILMD 55173):
/// every object as an `SG5 LOC` of the Verwendungszeitraum, the structure in
/// `SG8 SEQ+Z78 RFF+Z31`, and one `SEQ+Z58` per object with its `RFF+Z33`
/// Objektcode (UTILMD AHB Strom 2.2, Codeliste der Lokationsbündelstrukturen
/// 1.0, 9992 00000 002 6).
#[cfg(feature = "utilmd")]
#[test]
fn an_aenderung_der_lokationsbuendelstruktur_validates() {
    use edi_energy::builders::UtilmdBuilder;
    use edi_energy::utilmd_codes::Transaktionsgrund;
    use edi_energy::{Lokationstyp, Pruefidentifikator, Release};
    const MALO: &str = "51238696012";
    const MELO: &str = "DE0000011000000000000000012345678";
    let bytes = UtilmdBuilder::new(Release::new("S2.2"))
        .pruefidentifikator(Pruefidentifikator::new(55_173).expect("valid PID"))
        .sender("9900259000001")
        .receiver("9900259000002")
        .document_date("202610140800")
        .document_code("E03")
        .message_ref("MSG1")
        .transaction("VG55173")
        .transaktionsgrund(Transaktionsgrund {
            grund: "ZY2".to_owned(),
            ergaenzung: None,
            befristet: None,
        })
        .location_im_zeitraum(Lokationstyp::Marktlokation, MALO, 1)
        .location_im_zeitraum(Lokationstyp::Messlokation, MELO, 1)
        .sg6_segment("RFF", vec![vec!["Z49".into(), String::new(), "1".into()]])
        .sg6_segment(
            "DTM",
            vec![vec!["Z25".into(), "202610142200+00".into(), "303".into()]],
        )
        .stammdaten_im_zeitraum("Z78", 1)
        .rff("Z31", "9992000000026")
        .done()
        .stammdaten_im_zeitraum("Z58", 1)
        .rff("Z18", MALO)
        .rff("Z33", "9992000001016")
        .done()
        .stammdaten_im_zeitraum("Z58", 1)
        .rff("Z19", MELO)
        .rff("Z33", "9992000001032")
        .done()
        .done()
        .serialize()
        .expect("serialises");
    let msg = Platform::with_all_profiles().parse(&bytes).expect("parses");
    let report = msg
        .validate_on_date(conformance_reference_date())
        .expect("validates");
    assert!(
        report.is_valid(),
        "{}\n{:#?}",
        String::from_utf8_lossy(&bytes),
        report
            .errors()
            .iter()
            .map(|f| &f.message)
            .collect::<Vec<_>>()
    );
}

#[cfg(feature = "utilmd")]
#[test]
fn the_obis_obligation_compares_the_assigned_msb_in_the_selected_sequence() {
    let wire = include_str!(
        "../../tests/fixtures/utilmd/valid/beispiel_55043_bestaetigung_anmeldung_msb.edi"
    );
    let check = |wire: &str| {
        let msg = Platform::with_all_profiles()
            .parse(wire.as_bytes())
            .unwrap();
        let report = msg.validate_on_date(conformance_reference_date()).unwrap();
        report
            .iter_issues()
            .any(|i| i.rule_id() == Some("AHB-55043-SG8-00196-MISSING"))
    };
    assert!(!check(wire));
    // The same recipient in the later Z18 sequence cannot satisfy the Z01/Z98 comparison.
    assert!(check(&wire.replacen(
        "CAV+Z91:4012345000023",
        "CAV+Z91:9900357000004",
        1
    )));
}
