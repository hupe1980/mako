//! Integration tests for Layer 5 semantic rules.
//!
//! Each test exercises a specific semantic rule ID and checks that valid
//! messages produce clean reports and invalid messages produce the expected
//! rule ID in their findings.

// Helper functions and the top-level import are only called from feature-gated
// test fns; they carry individual #[allow(dead_code)] / #[allow(unused_imports)]
// annotations below.

// Only used inside feature-gated test fns.
#[allow(unused_imports, reason = "Only used inside feature-gated test fns")]
use edi_energy::{EdiEnergyMessage, Platform};

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Assert that `report` contains at least one *error* finding whose `rule_id`
/// starts with `prefix` and that the report is NOT valid.
#[allow(dead_code, reason = "only called from feature-gated test fns")]
#[track_caller]
fn assert_has_rule(report: &edi_energy::EdiEnergyReport, prefix: &str) {
    let filtered = report.filter_by_rule_prefix(prefix);
    assert!(
        filtered.has_errors(),
        "expected at least one error finding with rule_id starting with '{prefix}', \
         but errors were: {:#?}",
        report.errors()
    );
    assert!(
        !report.is_valid(),
        "report should not be valid when rule '{prefix}' fires"
    );
}

/// Assert that `report` is valid (no error-severity findings).
#[allow(dead_code, reason = "only called from feature-gated test fns")]
#[track_caller]
fn assert_valid(report: &edi_energy::EdiEnergyReport) {
    assert!(
        report.is_valid(),
        "expected valid report, but got findings: {:#?}",
        report.errors()
    );
}

// ── UTILMD: SEM-UTILMD-LOKATIONS-ID ──────────────────────────────────────────
//
// The Lokations-ID lives in `SG5 LOC` DE 3225, keyed by the DE 3227
// Lokationstyp. `IDE+24` DE 7402 is the sender's own Vorgangsnummer (`an..35`,
// free-form) and is deliberately *not* checked against a location scheme.

/// A minimal UTILMD interchange with a valid 11-char Marktlokations-ID.
#[cfg(feature = "utilmd")]
const UTILMD_VALID_MALO: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+UTILMD:D:11A:UN:S2.1'\
BGM+E01+DOK55001'\
DTM+137:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
IDE+24+VORGANG0001'\
DTM+92:202610010000?+00:303'\
STS+7++E01+ZW4'\
LOC+Z16+51238696781'\
RFF+Z13:55001'\
SEQ+Z79+1'\
PIA+5+9991000002082:Z11'\
CCI+Z66'\
CAV+ZV4:::11XBK-EEG------Q'\
SEQ+ZH0+1'\
CCI+Z65+++Z01'\
SEQ+Z01'\
CCI+++Z15'\
SEQ+Z75'\
CCI+Z61++ZF9'\
CAV+ZU5'\
NAD+Z09+++Mustermann:::::Z01'\
NAD+Z04+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
UNT+24+1'\
UNZ+1+1'";

/// A UTILMD interchange where the `LOC+Z16` ID is too short (7 chars).
#[cfg(feature = "utilmd")]
const UTILMD_BAD_MALO_SHORT: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+UTILMD:D:11A:UN:S2.1'\
BGM+E01+DOK55001'\
DTM+137:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
IDE+24+VORGANG0001'\
DTM+92:202610010000?+00:303'\
STS+7++E01+ZW4'\
LOC+Z16+5123869678'\
RFF+Z13:55001'\
SEQ+Z79+1'\
PIA+5+9991000002082:Z11'\
CCI+Z66'\
CAV+ZV4:::11XBK-EEG------Q'\
SEQ+ZH0+1'\
CCI+Z65+++Z01'\
SEQ+Z01'\
CCI+++Z15'\
SEQ+Z75'\
CCI+Z61++ZF9'\
CAV+ZU5'\
NAD+Z09+++Mustermann:::::Z01'\
NAD+Z04+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
UNT+24+1'\
UNZ+1+1'";

/// A UTILMD interchange where the `LOC+Z16` ID contains a lowercase letter.
#[cfg(feature = "utilmd")]
const UTILMD_BAD_MALO_LOWERCASE: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+UTILMD:D:11A:UN:S2.1'\
BGM+E01+DOK55001'\
DTM+137:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
IDE+24+VORGANG0001'\
DTM+92:202610010000?+00:303'\
STS+7++E01+ZW4'\
LOC+Z16+5123869678a'\
RFF+Z13:55001'\
SEQ+Z79+1'\
PIA+5+9991000002082:Z11'\
CCI+Z66'\
CAV+ZV4:::11XBK-EEG------Q'\
SEQ+ZH0+1'\
CCI+Z65+++Z01'\
SEQ+Z01'\
CCI+++Z15'\
SEQ+Z75'\
CCI+Z61++ZF9'\
CAV+ZU5'\
NAD+Z09+++Mustermann:::::Z01'\
NAD+Z04+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
UNT+24+1'\
UNZ+1+1'";

/// A UTILMD interchange whose Vorgangsnummer looks nothing like a location ID.
///
/// It must still validate: `IDE` DE 7402 is `an..35` free-form, and the rule
/// this file exercises only reads `SG5 LOC`.
#[cfg(feature = "utilmd")]
const UTILMD_FREEFORM_VORGANGSNUMMER: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+UTILMD:D:11A:UN:S2.1'\
BGM+E01+DOK55001'\
DTM+137:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
IDE+24+VG-2026-000017'\
DTM+92:202610010000?+00:303'\
STS+7++E01+ZW4'\
LOC+Z16+51238696781'\
RFF+Z13:55001'\
SEQ+Z79+1'\
PIA+5+9991000002082:Z11'\
CCI+Z66'\
CAV+ZV4:::11XBK-EEG------Q'\
SEQ+ZH0+1'\
CCI+Z65+++Z01'\
SEQ+Z01'\
CCI+++Z15'\
SEQ+Z75'\
CCI+Z61++ZF9'\
CAV+ZU5'\
NAD+Z09+++Mustermann:::::Z01'\
NAD+Z04+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
UNT+24+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_valid_malo_id_passes() {
    let msg = Platform::with_all_profiles()
        .parse(UTILMD_VALID_MALO)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_short_malo_id_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(UTILMD_BAD_MALO_SHORT)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "SEM-UTILMD-LOKATIONS-ID");
}

#[cfg(feature = "utilmd")]
#[test]
fn utilmd_lowercase_malo_id_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(UTILMD_BAD_MALO_LOWERCASE)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "SEM-UTILMD-LOKATIONS-ID");
}

/// A free-form Vorgangsnummer is not a malformed Marktlokations-ID.
///
/// Reading the ID out of `IDE` DE 7402 rejects every conformant message of
/// this shape.
#[cfg(feature = "utilmd")]
#[test]
fn a_freeform_vorgangsnummer_is_not_a_location_id() {
    let msg = Platform::with_all_profiles()
        .parse(UTILMD_FREEFORM_VORGANGSNUMMER)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

// ── MSCONS: SEM-MSCONS-LOCATION-FORMAT ───────────────────────────────────────

/// Minimal MSCONS interchange with a valid 11-character Marktlokations-ID.
#[cfg(feature = "mscons")]
const MSCONS_VALID_MALO: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+51238696781'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100'\
DTM+163:202610010000?+00:303'\
DTM+164:202612310000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

/// MSCONS interchange with a Meldepunkt matching neither location-ID scheme.
#[cfg(feature = "mscons")]
const MSCONS_BAD_LOCATION_ID: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+BADID000'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100'\
DTM+163:202610010000?+00:303'\
DTM+164:202612310000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
#[test]
fn mscons_valid_malo_id_passes() {
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_VALID_MALO)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "mscons")]
#[test]
fn mscons_bad_location_id_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_BAD_LOCATION_ID)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "SEM-MSCONS-LOCATION-FORMAT");
}

/// MSCONS carrying a 33-character **Messlokations-ID** in `LOC+172`.
///
/// `LOC+172` is the Meldepunkt: per the MSCONS AHB (SG6 LOC, "ID der
/// Messlokation oder ID der Marktlokation") it may carry a MaLo (11 digits) *or*
/// a MeLo (33 chars). This value is the MSCONS MIG 2.5's own worked example for
/// the segment, so it must validate.
#[cfg(feature = "mscons")]
const MSCONS_MELO_33: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+DE00014559929E00856996N5139699L01'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100'\
DTM+163:202610010000?+00:303'\
DTM+164:202612310000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
#[test]
fn mscons_33char_melo_in_loc172_is_accepted() {
    let msg = Platform::with_all_profiles().parse(MSCONS_MELO_33).unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

// ── MSCONS: SEM-MSCONS-PERIOD-ORDER ──────────────────────────────────────────

/// MSCONS with correct period order (start before end).
#[cfg(feature = "mscons")]
const MSCONS_VALID_PERIOD: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+51238696781'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100'\
DTM+163:202610010000?+00:303'\
DTM+164:202612310000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

/// MSCONS where start date is after end date.
#[cfg(feature = "mscons")]
const MSCONS_BAD_PERIOD_ORDER: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+51238696781'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100'\
DTM+163:202612310000?+00:303'\
DTM+164:202610010000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
#[test]
fn mscons_valid_period_order_passes() {
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_VALID_PERIOD)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "mscons")]
#[test]
fn mscons_inverted_period_order_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_BAD_PERIOD_ORDER)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "SEM-MSCONS-PERIOD-ORDER");
}

/// `MSCONS_VALID_PERIOD` with its `SG10` periods replaced by `periods`, each a
/// `(DTM+163, DTM+164)` value pair under its own `LIN`.
#[cfg(feature = "mscons")]
fn mscons_with_periods(periods: &[(&str, &str)]) -> edi_energy::EdiEnergyReport {
    let base = std::str::from_utf8(MSCONS_VALID_PERIOD).unwrap();
    let head = &base[..base.find("LIN+1'").unwrap()];
    let mut body = String::new();
    for (i, (start, end)) in periods.iter().enumerate() {
        body.push_str(&format!(
            "LIN+{}'PIA+5+1-1?:1.8.0:SRW'QTY+79:100'DTM+163:{start}:303'DTM+164:{end}:303'",
            i + 1
        ));
    }
    let message = format!("{}{body}", &head[head.find("UNH+").unwrap()..]);
    let count = message.matches('\'').count() - message.matches("?'").count() + 1;
    let wire = format!(
        "{}{message}UNT+{count}+1'UNZ+1+1'",
        &head[..head.find("UNH+").unwrap()]
    );
    Platform::with_all_profiles()
        .parse(wire.as_bytes())
        .unwrap()
        .validate()
        .unwrap()
}

/// The period is compared as the instants its `303` values name: 23:00 UTC is
/// after 00:00 `+02` (22:00 UTC), whatever the strings say.
#[cfg(feature = "mscons")]
#[test]
fn a_period_is_ordered_by_instant_not_by_string() {
    let inverted = mscons_with_periods(&[("202609302300?+00", "202610010000?+02")]);
    assert!(
        inverted
            .filter_by_rule_prefix("SEM-MSCONS-PERIOD-ORDER")
            .has_errors(),
        "{:#?}",
        inverted.errors()
    );
    let ordered = mscons_with_periods(&[("202610010000?+02", "202609302230?+00")]);
    assert!(
        !ordered
            .filter_by_rule_prefix("SEM-MSCONS-PERIOD-ORDER")
            .has_errors(),
        "{:#?}",
        ordered.errors()
    );
}

/// Each `DTM+163` is held to the `DTM+164` of its own period: an inverted first
/// period is found although the last start precedes the last end.
#[cfg(feature = "mscons")]
#[test]
fn every_period_of_an_mscons_is_checked() {
    let report = mscons_with_periods(&[
        ("202612310000?+00", "202610010000?+00"),
        ("202610010000?+00", "202612310000?+00"),
    ]);
    assert_has_rule(&report, "SEM-MSCONS-PERIOD-ORDER");
}

// ── SEM-DTM-VALUE ────────────────────────────────────────────────────────────
//
// A DTM value must have the layout its DE 2379 code names, for every code —
// `104` is `MMWWMMWW` (UTILMD MIG: `DTM+752:05010504:104'`), not `MMDD`.

#[cfg(feature = "utilmd")]
const VERPFLICHTUNGSANFRAGE: &str =
    include_str!("../fixtures/utilmd/valid/beispiel_55168_verpflichtungsanfrage.edi");

#[cfg(feature = "utilmd")]
fn dtm_value_report(wire: &str) -> edi_energy::EdiEnergyReport {
    Platform::with_all_profiles()
        .parse(wire.as_bytes())
        .unwrap()
        .validate()
        .unwrap()
}

#[cfg(feature = "utilmd")]
#[test]
fn a_104_value_in_its_layout_passes() {
    let report = dtm_value_report(VERPFLICHTUNGSANFRAGE);
    assert!(
        !report.filter_by_rule_prefix("SEM-DTM-VALUE").has_errors(),
        "{:#?}",
        report.errors()
    );
}

#[cfg(feature = "utilmd")]
#[test]
fn a_104_value_of_four_digits_is_refused() {
    let wire = VERPFLICHTUNGSANFRAGE.replacen("DTM+752:10011004:104'", "DTM+752:1001:104'", 1);
    assert_ne!(wire, VERPFLICHTUNGSANFRAGE);
    assert_has_rule(&dtm_value_report(&wire), "SEM-DTM-VALUE");
}

#[cfg(feature = "utilmd")]
#[test]
fn a_303_value_without_its_zone_is_refused() {
    let wire =
        VERPFLICHTUNGSANFRAGE.replacen("DTM+137:202610010000?+00:303'", "DTM+137:20261001:303'", 1);
    assert_ne!(wire, VERPFLICHTUNGSANFRAGE);
    assert_has_rule(&dtm_value_report(&wire), "SEM-DTM-VALUE");
}

// ── MSCONS: SEM-MSCONS-UNIT-UNKNOWN ──────────────────────────────────────────

/// MSCONS with an unknown unit code in QTY.
#[cfg(feature = "mscons")]
const MSCONS_BAD_UNIT: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+BK+DOK13003+9'\
DTM+137:202610010000?+00:303'\
RFF+Z13:13003'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
UNS+D'\
NAD+DP'\
LOC+172+51238696781'\
DTM+492:202610:610'\
DTM+293:20261001000000?+00:304'\
LIN+1'\
PIA+5+1-1?:1.8.0:SRW'\
QTY+79:100:BADUNIT'\
DTM+163:202610010000?+00:303'\
DTM+164:202612310000?+00:303'\
UNT+17+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
#[test]
fn mscons_unit_the_column_does_not_list_is_refused() {
    // 13003 states no DE 6411 for its `QTY+79`: the unit is not to be sent.
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_BAD_UNIT)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "AHB-13003-00028-QTY-6411-NOT-PERMITTED");
}

// ── PID coverage fixtures ─────────────────────────────────────────────────────
//
// These fixture bytes exist so that each AHB Prüfidentifikator has at least one
// test referencing it. Each constant embeds the zero-padded 8-digit PID in the
// BGM qualifier.
//
// UTILMD PIDs: 11004, 11011, 11014, 11016, 11043, 55001, 55002, 55553, 55555
// MSCONS PIDs: 13002, 13003, 13005, 13013

#[cfg(feature = "utilmd")]
const UTILMD_PID_11004: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01:::+00011004::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_11011: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01:::+00011011::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_11014: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01:::+00011014::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_11016: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01:::+00011016::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_11043: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E01:::+00011043::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_55001: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E03:::+00055001::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_55002: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E03:::+00055002::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_55553: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E03:::+00055553::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "utilmd")]
const UTILMD_PID_55555: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+UTILMD:D:11A:UN:5.5.3a'\
BGM+E03:::+00055555::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001:::'\
NAD+MS+4012345000023::293'\
IDE+24+51238696781::'\
UNT+7+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
const MSCONS_PID_13002: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+7:::+00013002::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001'\
NAD+MS+4012345000023::293'\
UNS+D'\
LOC+172+51238696781'\
QTY+220:100:KWH'\
UNT+9+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
const MSCONS_PID_13003: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+7:::+00013003::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001'\
NAD+MS+4012345000023::293'\
UNS+D'\
LOC+172+51238696781'\
QTY+220:100:KWH'\
UNT+9+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
const MSCONS_PID_13005: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+7:::+00013005::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001'\
NAD+MS+4012345000023::293'\
UNS+D'\
LOC+172+51238696781'\
QTY+220:100:KWH'\
UNT+9+1'\
UNZ+1+1'";

#[cfg(feature = "mscons")]
const MSCONS_PID_13013: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+MSCONS:D:04B:UN:2.4c'\
BGM+7:::+00013013::+9'\
DTM+137:202301010000?+00:303'\
RFF+ACE:REF001'\
NAD+MS+4012345000023::293'\
UNS+D'\
LOC+172+51238696781'\
QTY+220:100:KWH'\
UNT+9+1'\
UNZ+1+1'";

/// Smoke-test: every UTILMD PID fixture must parse without returning an error.
#[cfg(feature = "utilmd")]
#[test]
fn utilmd_pid_fixtures_parse() {
    for (pid, bytes) in [
        (11004, UTILMD_PID_11004 as &[u8]),
        (11011, UTILMD_PID_11011),
        (11014, UTILMD_PID_11014),
        (11016, UTILMD_PID_11016),
        (11043, UTILMD_PID_11043),
        (55001, UTILMD_PID_55001),
        (55002, UTILMD_PID_55002),
        (55553, UTILMD_PID_55553),
        (55555, UTILMD_PID_55555),
    ] {
        Platform::with_all_profiles()
            .parse(bytes)
            .unwrap_or_else(|e| panic!("UTILMD PID {pid} fixture failed to parse: {e}"));
    }
}

/// Smoke-test: every MSCONS PID fixture must parse without returning an error.
#[cfg(feature = "mscons")]
#[test]
fn mscons_pid_fixtures_parse() {
    for (pid, bytes) in [
        (13002, MSCONS_PID_13002 as &[u8]),
        (13003, MSCONS_PID_13003),
        (13005, MSCONS_PID_13005),
        (13013, MSCONS_PID_13013),
    ] {
        Platform::with_all_profiles()
            .parse(bytes)
            .unwrap_or_else(|e| panic!("MSCONS PID {pid} fixture failed to parse: {e}"));
    }
}

// ── APERAK (MIG 2.1i / AHB fv20251001) ──────────────────────────────────────

/// A Fehlermeldung (BGM 313) as its column demands it: `SG2 RFF+ACE`, `SG4 ERC`,
/// `SG5 RFF+ACW` and `RFF+AGO`.
#[cfg(feature = "aperak")]
const APERAK_VALID_WITH_REF: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+APERAK:D:07B:UN:2.2'\
BGM+313+DOK29001'\
DTM+137:202610010000?+00:303'\
RFF+ACE:00055001'\
DTM+171:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
ERC+Z10'\
RFF+ACW:VORGANG0001'\
RFF+AGO:VORGANG0001'\
UNT+11+1'\
UNZ+1+1'";

/// The Fehlermeldung without its `SG5 RFF+ACW`.
#[cfg(feature = "aperak")]
const APERAK_MISSING_REF: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+APERAK:D:07B:UN:2.2'\
BGM+313+DOK29001'\
DTM+137:202610010000?+00:303'\
RFF+ACE:00055001'\
DTM+171:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
ERC+Z10'\
RFF+AGO:VORGANG0001'\
UNT+10+1'\
UNZ+1+1'";

/// `RFF+ACE` where the `SG5 RFF+ACW` belongs: the group is still missing.
#[cfg(feature = "aperak")]
const APERAK_WRONG_RFF_QUALIFIER: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+APERAK:D:07B:UN:2.2'\
BGM+313+DOK29001'\
DTM+137:202610010000?+00:303'\
RFF+ACE:00055001'\
DTM+171:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::9'\
ERC+Z10'\
RFF+ACE:VORGANG0001'\
RFF+AGO:VORGANG0001'\
UNT+11+1'\
UNZ+1+1'";

#[cfg(feature = "aperak")]
#[test]
fn aperak_valid_with_acw_ref_passes() {
    let msg = Platform::with_all_profiles()
        .parse(APERAK_VALID_WITH_REF)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "aperak")]
#[test]
fn aperak_missing_ref_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(APERAK_MISSING_REF)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "AHB-29001-SG5-00012-MISSING");
}

#[cfg(feature = "aperak")]
#[test]
fn aperak_wrong_rff_qualifier_triggers_sem_rule() {
    let msg = Platform::with_all_profiles()
        .parse(APERAK_WRONG_RFF_QUALIFIER)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "AHB-29001-SG5-00012-MISSING");
}

/// Smoke-test: APERAK PID fixtures must parse.
#[cfg(feature = "aperak")]
#[test]
fn aperak_pid_fixtures_parse() {
    {
        let (pid, bytes) = (29001_u32, APERAK_VALID_WITH_REF as &[u8]);
        Platform::with_all_profiles()
            .parse(bytes)
            .unwrap_or_else(|e| panic!("APERAK PID {pid} fixture failed to parse: {e}"));
    }
}

// ── CONTRL (MIG 2.0b / AHB fv20251001) ──────────────────────────────────────

/// CONTRL Syntaxfehlermeldung: UCI DE 0083 `4` with the error (DE 0085) and its segment.
#[cfg(feature = "contrl")]
const CONTRL_VALID_CODE_4: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+CONTRL:D:3:UN:2.0b'\
UCI+1+4012345000023:14+9900357000004:14+4+12+UNB'\
UNT+3+1'\
UNZ+1+1'";

/// CONTRL Empfangsbestätigung: UCI DE 0083 `7`.
#[cfg(feature = "contrl")]
const CONTRL_VALID_CODE_7: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+CONTRL:D:3:UN:2.0b'\
UCI+1+4012345000023:14+9900357000004:14+7'\
UNT+3+1'\
UNZ+1+1'";

/// CONTRL missing the mandatory UCI segment (invalid — triggers MIG-00002-UCI-REQUIRED).
#[cfg(feature = "contrl")]
/// A CONTRL with a body but no `UCI`.
///
/// The body must not be empty: ISO 9735-1 §7.3 requires content between `UNH`
/// and `UNT`, and an empty message is rejected at parse — before `MIG-00002-UCI-REQUIRED`
/// could ever be reached. A `UCM` keeps the message well-formed while leaving
/// the `UCI` absent, which is what this fixture is for.
const CONTRL_MISSING_UCI: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+190101:0000+1'\
UNH+1+CONTRL:D:3:UN:2.0b'\
UCM+1+UTILMD:D:11A:UN:S2.2+4+12+UNH'\
UNT+3+1'\
UNZ+1+1'";

#[cfg(feature = "contrl")]
#[test]
fn contrl_valid_code_4_passes() {
    let msg = Platform::with_all_profiles()
        .parse(CONTRL_VALID_CODE_4)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_valid_code_7_passes() {
    let msg = Platform::with_all_profiles()
        .parse(CONTRL_VALID_CODE_7)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_valid(&report);
}

#[cfg(feature = "contrl")]
#[test]
fn contrl_missing_uci_triggers_mig_rule() {
    let msg = Platform::with_all_profiles()
        .parse(CONTRL_MISSING_UCI)
        .unwrap();
    let report = msg.validate().unwrap();
    assert_has_rule(&report, "MIG-00002-UCI-REQUIRED");
}

/// CONTRL has no Pruefidentifikatoren — detect_pruefidentifikator() must fail.
#[cfg(feature = "contrl")]
#[test]
fn contrl_no_pruefidentifikator() {
    use edi_energy::Error;
    let msg = Platform::with_all_profiles()
        .parse(CONTRL_VALID_CODE_4)
        .unwrap();
    let contrl = match msg {
        edi_energy::AnyMessage::Contrl(c) => c,
        _ => panic!("expected CONTRL"),
    };
    assert!(
        matches!(
            contrl.detect_pruefidentifikator(),
            Err(Error::MissingPruefidentifikator)
        ),
        "CONTRL should always return MissingPruefidentifikator"
    );
}

// ── validate_with_context ─────────────────────────────────────────────

/// `validate_with_context` must accept a message whose declared release is
/// within the normative acceptance window for the context's date.
#[cfg(feature = "mscons")]
#[test]
fn validate_with_context_accepts_valid_release() {
    use edi_energy::ProcessContext;
    use time::macros::date;

    // MSCONS 2.4c applies from 2026-04-01 (AHB 3.1g, published 01.10.2025) to
    // 2026-09-30. On 2026-06-15 (mid-cycle) it must be accepted.
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_VALID_MALO)
        .unwrap();
    let ctx = ProcessContext::for_date(date!(2026 - 06 - 15));
    let report = msg
        .validate_with_context(&ctx)
        .expect("validate_with_context must succeed for an in-window release");
    // The validation result itself is correct — the test message is semantically valid.
    assert!(
        report.is_valid(),
        "MSCONS_VALID_MELO should produce no errors: {report:#?}"
    );
}

/// `validate_with_context` must reject a message whose declared release is
/// outside the acceptable window for the context date.
#[cfg(feature = "mscons")]
#[test]
fn validate_with_context_rejects_expired_release() {
    use edi_energy::{Error, ProcessContext};
    use time::macros::date;

    // MSCONS 2.4c valid_until = 2026-09-30; grace ends 2026-10-07.
    // On 2026-10-08, the release "2.4c" must be rejected.
    let msg = Platform::with_all_profiles()
        .parse(MSCONS_VALID_MALO)
        .unwrap();
    let ctx = ProcessContext::for_date(date!(2026 - 10 - 08));
    let err = msg
        .validate_with_context(&ctx)
        .expect_err("validate_with_context must fail for an expired release");

    assert!(
        matches!(err, Error::ProfileNotFound { .. }),
        "expected ProfileNotFound for expired release, got {err:?}"
    );
}

// ── A free-text DE repeated inside one composite ──────────────────────────────

/// 55616 with the Marktlokationsanschrift's C059 as `street`.
#[cfg(feature = "utilmd")]
fn utilmd_55616_with_street(street: &str) -> edi_energy::EdiEnergyReport {
    let wire = format!(
        "UNA:+.? 'UNB+UNOC:3+9990000000012:14+9990000000029:14+261014:0925+RTK001INT001++++++1'\
UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E03+RTK001DOC001'DTM+137:202610130900?+00:303'\
NAD+MS+9990000000012::9'NAD+MR+9990000000029::9'IDE+24+RTK001V0001'STS+7++ZX6+ZW4'\
LOC+Z16+10000000009'RFF+Z13:55616'RFF+Z49::1'DTM+Z25:202609302200?+00:303'SEQ+Z01+1'\
CCI+++ZB3'CAV+Z91:9990000000036::Z39:Z19'CCI+++E03'CAV+E06'CCI+++Z83'CAV+Z53'\
SEQ+ZH6+1'CCI+Z63'CAV+ZH7'CCI+Z69'CAV+Z64'\
NAD+DP++++{street}+Musterstadt++12345+DE'RFF+Z46:1'UNT+26+1'UNZ+1+RTK001INT001'"
    );
    Platform::with_all_profiles()
        .parse(wire.as_bytes())
        .unwrap()
        .validate_on_date(time::macros::date!(2026 - 10 - 14))
        .unwrap()
}

#[cfg(feature = "utilmd")]
#[test]
fn every_position_of_the_street_composite_is_admitted_by_its_one_ahb_row() {
    // UTILMD AHB Strom 2.2 lists C059 DE 3042 once; the MIG S2.2 gives four
    // positions and puts the Hausnummer in the third
    // (`Eichelbergstr.::36:Musterortsteil`).
    for street in [
        "Musterweg::12",
        "Musterweg:12",
        "Musterweg:::12",
        "Musterweg:Zusatz:12",
    ] {
        let report = utilmd_55616_with_street(street);
        let refused: Vec<_> = report
            .issues_with_rule_prefix("AHB-55616-00485-NAD-3042")
            .collect();
        assert!(refused.is_empty(), "{street}: {refused:#?}");
    }
}

#[cfg(feature = "utilmd")]
#[test]
fn the_street_rows_operands_stay_on_its_first_position() {
    // `M [212]`: without DE 3124 the first DE 3042 is required, and a value in
    // a later position does not stand in for it.
    let report = utilmd_55616_with_street(":Zusatz:12");
    assert_has_rule(&report, "AHB-55616-00485-NAD-3042-MISSING");
}
