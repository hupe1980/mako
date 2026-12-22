//! EDIFACT construction and validation, through the platform's own engine.
//!
//! Building and validating are deliberately **separate** steps: a test must be
//! able to construct a knowingly-invalid message and assert that the rule it
//! expects is the rule that rejects it.
//!
//! ## The format version is an argument, never a default
//!
//! A message valid under FV2025-10-01 can be invalid under FV2026-10-01, and
//! the release code on the wire has to match the profile it is validated
//! against. Both `build_*` and [`validate_edifact`] therefore take the date the
//! message would really be sent, and the builders resolve the release from it.
//! Defaulting either to "today" would make a suite's meaning change on a
//! Formatumstellung it never mentions.

use std::sync::OnceLock;

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyModule;

use edi_energy::builders::{
    AperakBuilder, ContrlBuilder, InterchangeBuilder, MsconsBuilder, RemadvBuilder, UtilmdBuilder,
};
use edi_energy::utilmd_codes::{AntwortStatus, Transaktionsgrund};
use edi_energy::{EdiEnergyMessage, Lokationstyp, MessageType, Platform, Pruefidentifikator};

use crate::fristen::{fmt_date, parse_date};
use crate::pids::resolve_release;

/// The profile registry is a few megabytes of static rule packs and wiring up
/// its directory validators is not free, so it is built once per process.
fn platform() -> &'static Platform {
    static PLATFORM: OnceLock<Platform> = OnceLock::new();
    PLATFORM.get_or_init(|| {
        let p = Platform::with_all_profiles();
        p.warm_up();
        p
    })
}

// ── Findings ──────────────────────────────────────────────────────────────────

/// One validation finding.
#[pyclass(get_all, frozen, skip_from_py_object)]
#[derive(Clone)]
pub struct Finding {
    /// `"critical"`, `"error"`, `"warning"` or `"info"`.
    pub severity: String,
    /// The rule that fired, e.g. `"SEM-MSCONS-LOCATION-FORMAT"`.
    pub rule_id: Option<String>,
    /// Which validation layer produced it: `"parse"`, `"directory"`, `"mig"`,
    /// `"ahb"`, `"semantic"` or `"custom"`.
    ///
    /// This is the distinction between a **syntax** failure a counterparty
    /// answers with a CONTRL and an **application** failure it answers with an
    /// APERAK, so a simulator reads it rather than guessing from the text.
    pub rule_origin: Option<String>,
    /// Stable library error code, where the rule carries one.
    pub error_code: Option<String>,
    /// Segment tag, e.g. `"LOC"`.
    pub segment: Option<String>,
    /// Business name of the affected segment from the MIG.
    pub segment_name: Option<String>,
    /// Segment group the issue sits in, e.g. `"SG4"`.
    pub segment_group: Option<String>,
    /// One-based segment position from UNH.
    pub segment_position: Option<u32>,
    /// That segment as it stands on the wire, `"LOC+Z16+51238696012"`.
    pub segment_text: Option<String>,
    /// Zero-based occurrence of the enclosing group when repeated.
    pub parent_repetition: Option<usize>,
    /// Unresolved AHB prerequisites grouped by cause.
    pub condition_causes: std::collections::BTreeMap<String, Vec<String>>,
    /// 0-based data-element index inside the segment, when known.
    pub element: Option<u16>,
    /// 0-based component index inside the element, when known.
    pub component: Option<u16>,
    /// Remediation hint, where the rule offers one.
    pub suggestion: Option<String>,
    /// What the rule found, as the validator words it.
    pub message: String,
}

#[pymethods]
impl Finding {
    /// `"SG4/LOC[2].0"` — the position the finding points at, or `None`.
    ///
    /// Segment group, segment tag, 0-based element index and 0-based component
    /// index, each present only when the rule reported it. Stable enough to
    /// assert on: it is assembled from the report's own fields rather than
    /// parsed out of the message text.
    #[getter]
    fn position(&self) -> Option<String> {
        let seg = self.segment.as_deref()?;
        let mut out = match &self.segment_group {
            Some(g) => format!("{g}/{seg}"),
            None => seg.to_owned(),
        };
        if let Some(e) = self.element {
            out.push_str(&format!("[{e}]"));
            if let Some(c) = self.component {
                out.push_str(&format!(".{c}"));
            }
        }
        Some(out)
    }

    /// `True` for a finding that makes the message invalid.
    #[getter]
    fn is_error(&self) -> bool {
        matches!(self.severity.as_str(), "error" | "critical")
    }

    fn __repr__(&self) -> String {
        format!(
            "Finding({} {}: {})",
            self.severity,
            self.rule_id.as_deref().unwrap_or("-"),
            self.message
        )
    }
}

// ── Vorgänge ──────────────────────────────────────────────────────────────────

/// One SG4 Vorgang as it stands **on the wire**, read back off a parsed message.
///
/// The counterpart to [`UtilmdTransaction`], which describes a Vorgang being
/// built. Reading one back is what lets a test assert on the content of an
/// answer — that the Vorgangsnummer was echoed, that the Marktlokation
/// travelled, which Antwortcode the counterparty stated — without matching
/// against raw bytes, where `LOC+Z16` and `LOC+Z17` differ by one character and
/// a substring check passes on the wrong one.
#[pyclass(get_all, frozen, skip_from_py_object)]
#[derive(Clone)]
pub struct Vorgang {
    /// `IDE+24` DE 7402 — the sender's own reference for this Vorgang.
    pub vorgangsnummer: Option<String>,
    /// `(DE 3227 qualifier, id)` for every `SG5 LOC`, in wire order.
    pub locations: Vec<(String, String)>,
    /// `(DE 2005 qualifier, DE 2380 value)` for every `SG4 DTM`, **as written**.
    ///
    /// The value is not the `YYYYMMDD` a builder takes: UTILMD SG4 dates are
    /// DE 2379 format `303`, so the wire carries the UTC instant at which the
    /// German day begins — `"202604302200+00"` for a Strom 1 May 2026,
    /// `"202605010400+00"` for a Gas one (Allgemeine Festlegungen V6.1d
    /// Kap. 3.1). Ask `iso_date()` for the calendar day; this stays raw
    /// because a zone-less `303` is malformed and a normalised view would hide
    /// that.
    pub dates: Vec<(String, String)>,
    /// `(DE 1153 qualifier, DE 1154 value)` for every `SG6 RFF`.
    pub references: Vec<(String, String)>,
    /// `SG4 STS+7` DE 9013 element 2 — the Transaktionsgrund.
    pub transaktionsgrund: Option<String>,
    /// The Transaktionsgrundergänzung on SG4 STS+7.
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// `SG4 STS+E01` DE 9013 — the Antwortcode, on an Antwortnachricht.
    pub antwort_code: Option<String>,
    /// `SG4 STS+E01` DE 1131 — the Codeliste the code is drawn from. This is
    /// the EBD number only for the GPKE and GeLi Gas trees; every WiM answer
    /// names an `S_xxxx` / `G_xxxx` list instead.
    pub antwort_codeliste: Option<String>,
    /// `"STROM"` or `"GAS"`, read off the release — it decides where the day
    /// a `303` process date names begins.
    pub sparte: String,
}

#[pymethods]
impl Vorgang {
    /// The id of the first `SG5 LOC` of that Lokationstyp, or `None`.
    ///
    /// Takes the same names as the builder — `"malo"`, `"melo"`, `"nelo"`, … —
    /// or a raw DE 3227 code. A Vorgang names several Lokationen and they are
    /// not interchangeable, so asking by type is the only safe read.
    fn location(&self, lokationstyp: &str) -> PyResult<Option<String>> {
        let want = lokationstyp_from_str(lokationstyp)?.qualifier_code();
        Ok(self
            .locations
            .iter()
            .find(|(q, _)| q == want)
            .map(|(_, id)| id.clone()))
    }

    /// The raw DE 2380 value of the first `SG4 DTM` with that qualifier.
    ///
    /// Format `303`, so `"202604302200+00"` rather than `"20260501"` for a
    /// Strom 1 May. Use this to assert what is really on the wire, and
    /// `iso_date()` to assert which day the Vorgang names.
    fn date(&self, qualifier: &str) -> Option<String> {
        self.dates
            .iter()
            .find(|(q, _)| q == qualifier)
            .map(|(_, v)| v.clone())
    }

    /// The German calendar day that `SG4 DTM` names, as `YYYY-MM-DD`.
    ///
    /// A `303` value is the UTC instant at which that day begins in the
    /// Vorgang's Sparte, so `"202604302200+00"` is a Strom 1 May — its first
    /// eight digits are the day before. `None` when the segment is absent, its
    /// value is not a date, or the instant begins no German day in the Sparte
    /// — an unparseable date reads as absent rather than as a plausible-looking
    /// wrong day. An eight-digit value is the date itself.
    fn iso_date(&self, qualifier: &str) -> Option<String> {
        let raw = self.date(qualifier)?;
        let stamp = raw.strip_suffix("+00").unwrap_or(&raw);
        if !stamp.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let day = match stamp.len() {
            8 => parse_ccyymmdd(stamp)?,
            12 => {
                let t = time::Time::from_hms(
                    stamp[8..10].parse().ok()?,
                    stamp[10..12].parse().ok()?,
                    0,
                )
                .ok()?;
                let instant = parse_ccyymmdd(&stamp[..8])?.with_time(t).assume_utc();
                mako_fristen::tag_des_beginns(instant, sparte_named(&self.sparte)).ok()?
            }
            _ => return None,
        };
        fmt_date(day).ok()
    }

    /// The value of the first `SG6 RFF` with that DE 1153 qualifier.
    fn reference(&self, qualifier: &str) -> Option<String> {
        self.references
            .iter()
            .find(|(q, _)| q == qualifier)
            .map(|(_, v)| v.clone())
    }

    fn __repr__(&self) -> String {
        format!(
            "Vorgang({} locations={} antwort={})",
            self.vorgangsnummer.as_deref().unwrap_or("-"),
            self.locations.len(),
            self.antwort_code.as_deref().unwrap_or("-")
        )
    }
}

fn vorgaenge_of(msg: &edi_energy::AnyMessage) -> Vec<Vorgang> {
    let edi_energy::AnyMessage::Utilmd(m) = msg else {
        return Vec::new();
    };
    let sparte = if m.assoc_code().starts_with('G') {
        "GAS"
    } else {
        "STROM"
    };
    m.transactions()
        .iter()
        .map(|tx| Vorgang {
            vorgangsnummer: tx.vorgangsnummer().map(ToOwned::to_owned),
            locations: tx
                .locations
                .iter()
                .filter_map(|l| {
                    l.location_id
                        .as_ref()
                        .map(|id| (l.qualifier.clone(), id.clone()))
                })
                .collect(),
            dates: tx
                .dtm
                .iter()
                .filter_map(|d| d.value.as_ref().map(|v| (d.qualifier.clone(), v.clone())))
                .collect(),
            references: tx
                .references
                .iter()
                .filter_map(|r| {
                    r.reference
                        .as_ref()
                        .map(|v| (r.qualifier.clone(), v.clone()))
                })
                .collect(),
            transaktionsgrund_ergaenzung: tx.transaktionsgrund().and_then(|g| g.ergaenzung),
            transaktionsgrund: tx.transaktionsgrund().map(|g| g.grund),
            antwort_code: tx.antwort().map(|a| a.code.clone()),
            antwort_codeliste: tx.antwort().and_then(|a| a.codeliste.clone()),
            sparte: sparte.to_owned(),
        })
        .collect()
}

/// `CCYYMMDD` as a date.
fn parse_ccyymmdd(d: &str) -> Option<time::Date> {
    time::Date::from_calendar_date(
        d.get(0..4)?.parse().ok()?,
        time::Month::try_from(d.get(4..6)?.parse::<u8>().ok()?).ok()?,
        d.get(6..8)?.parse().ok()?,
    )
    .ok()
}

fn sparte_named(sparte: &str) -> mako_fristen::Sparte {
    if sparte.eq_ignore_ascii_case("GAS") {
        mako_fristen::Sparte::Gas
    } else {
        mako_fristen::Sparte::Strom
    }
}

/// `CCYYMMDDHHMM` of a UTC instant.
fn ccyymmddhhmm(instant: time::OffsetDateTime) -> String {
    let u = instant.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}{:02}{:02}{:02}{:02}",
        u.year(),
        u.month() as u8,
        u.day(),
        u.hour(),
        u.minute()
    )
}

/// The `303` value for a process date given as `YYYYMMDD` / `YYYY-MM-DD`: the
/// UTC instant at which that German day begins in `sparte` — 00:00 Berlin in
/// Strom, the Gastag's 06:00 in Gas (Allgemeine Festlegungen V6.1d Kap. 3.1).
/// Any other value is handed through for the builder to judge, so a test can
/// still write a deliberately malformed one.
fn prozess_303(value: &str, sparte: mako_fristen::Sparte) -> String {
    let digits = value.replace('-', "");
    match parse_ccyymmdd(&digits).filter(|_| digits.len() == 8) {
        Some(day) => ccyymmddhhmm(mako_fristen::tagesbeginn_utc(day, sparte)),
        None => value.to_owned(),
    }
}

/// [`prozess_303`] for an `SG4 DTM` — only where the qualifier's format is
/// `303`; a `102` place (`154`) takes the date as written.
fn sg4_value(qualifier: &str, value: &str, sparte: mako_fristen::Sparte) -> String {
    if edi_energy::utilmd_codes::dtm::sg4_format(qualifier) == "303" {
        prozess_303(value, sparte)
    } else {
        value.to_owned()
    }
}

// ── Per-message report ────────────────────────────────────────────────────────

/// The validation outcome for one message inside an interchange.
#[pyclass(get_all, frozen, skip_from_py_object)]
#[derive(Clone)]
pub struct MessageReport {
    /// 0-based position in the interchange.
    pub index: usize,
    /// UNH message reference.
    pub message_ref: String,
    /// UTILMD Nachrichtenfunktion from BGM DE 1001.
    pub document_code: Option<String>,
    /// The Prüfidentifikator (`RFF+Z13`), when the message carries one.
    pub pruefidentifikator: Option<u32>,
    /// UNH message type, e.g. `"UTILMD"`, when the UNH could be read.
    pub message_type: Option<String>,
    /// Wire release read off the UNH, e.g. `"S2.1"`.
    pub release: Option<String>,
    /// `True` when this message carries no error-severity finding.
    pub is_valid: bool,
    /// Whether the applicable rules ran and the sender checks passed.
    pub is_sendable: bool,
    /// Whether the selected profile applied an AHB column to this message.
    pub rules_applied: bool,
    /// The SG4 Vorgänge this message carries, in wire order. Empty for every
    /// message type that has none.
    pub vorgaenge: Vec<Vorgang>,
    /// Every finding the validator raised for this message, any severity.
    pub findings: Vec<Finding>,
}

#[pymethods]
impl MessageReport {
    /// Findings whose `rule_id` starts with `prefix`.
    fn by_rule(&self, prefix: &str) -> Vec<Finding> {
        self.findings
            .iter()
            .filter(|f| f.rule_id.as_deref().is_some_and(|r| r.starts_with(prefix)))
            .cloned()
            .collect()
    }

    /// Only the findings that make the message invalid.
    #[getter]
    fn errors(&self) -> Vec<Finding> {
        self.findings
            .iter()
            .filter(|f| f.is_error())
            .cloned()
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "MessageReport(#{} {:?} pid={:?} valid={} rules_applied={} findings={})",
            self.index,
            self.message_type.as_deref().unwrap_or("?"),
            self.pruefidentifikator,
            self.is_valid,
            self.rules_applied,
            self.findings.len()
        )
    }
}

// ── Interchange envelope ──────────────────────────────────────────────────────

/// The UNB/UNZ envelope, as the receiving platform reads it.
///
/// Worth asserting on: the MP-IDs in the envelope must match the NAD segments
/// inside (BDEW "Identifikatoren" Kap. 2.13), the qualifier is derived from the ID
/// rather than chosen, and `test_indicator` decides whether a real counterparty
/// would process the interchange at all.
#[pyclass(get_all, frozen, skip_from_py_object)]
#[derive(Clone)]
pub struct Envelope {
    /// UNB DE0004, the sender's MP-ID.
    pub sender_id: String,
    /// UNB DE0007 for the sender — `"500"` BDEW, `"502"` DVGW, `"14"` GLN.
    pub sender_qualifier: String,
    /// UNB DE0010, the receiver's MP-ID.
    pub receiver_id: String,
    /// UNB DE0007 for the receiver, as for the sender.
    pub receiver_qualifier: String,
    /// UNB DE0020 Datenaustauschreferenz, mirrored in UNZ DE0036.
    pub control_ref: String,
    /// UNB transmission date, ISO 8601, when the header carries a parseable one.
    pub transmission_date: Option<String>,
    /// UNB DE0035 — `True` marks the interchange as a test transmission.
    pub test_indicator: bool,
    /// Messages actually present.
    pub message_count: usize,
    /// Messages the UNZ trailer declares.
    pub declared_message_count: usize,
    /// `True` when the count matches the trailer and UNB/UNZ references agree.
    pub is_structurally_valid: bool,
}

#[pymethods]
impl Envelope {
    fn __repr__(&self) -> String {
        format!(
            "Envelope({}:{} -> {}:{}, ref={}, messages={})",
            self.sender_id,
            self.sender_qualifier,
            self.receiver_id,
            self.receiver_qualifier,
            self.control_ref,
            self.message_count
        )
    }
}

// ── Interchange report ────────────────────────────────────────────────────────

/// The outcome of parsing and validating one interchange.
///
/// The convenience accessors (`pruefidentifikator`, `message_type`, `release`,
/// `findings`, `rules_applied`) speak for the single message an interchange
/// usually carries and raise on a multi-message one, where a single answer
/// would have to be wrong for all but one of them. Use `messages` there.
#[pyclass(get_all, frozen)]
pub struct ValidationReport {
    /// `True` when every message is valid **and** the envelope is structurally
    /// sound. A message-level pass over a broken envelope is not a pass.
    pub is_valid: bool,
    /// Whether the applicable rules ran and the sender checks passed.
    pub is_sendable: bool,
    /// `None` for a bare message (`UNH`…`UNT`) validated without an envelope.
    pub envelope: Option<Envelope>,
    /// One report per message, in interchange order.
    pub messages: Vec<MessageReport>,
}

impl ValidationReport {
    fn only(&self) -> PyResult<&MessageReport> {
        match self.messages.as_slice() {
            [one] => Ok(one),
            other => Err(PyValueError::new_err(format!(
                "this interchange carries {} messages — use report.messages[i], \
                 because one answer would be wrong for all but one of them",
                other.len()
            ))),
        }
    }
}

#[pymethods]
impl ValidationReport {
    #[getter]
    fn pruefidentifikator(&self) -> PyResult<Option<u32>> {
        Ok(self.only()?.pruefidentifikator)
    }

    #[getter]
    fn message_type(&self) -> PyResult<Option<String>> {
        Ok(self.only()?.message_type.clone())
    }

    #[getter]
    fn release(&self) -> PyResult<Option<String>> {
        Ok(self.only()?.release.clone())
    }

    #[getter]
    fn rules_applied(&self) -> PyResult<bool> {
        Ok(self.only()?.rules_applied)
    }

    /// Every finding across every message in the interchange.
    #[getter]
    fn findings(&self) -> Vec<Finding> {
        self.messages
            .iter()
            .flat_map(|m| m.findings.clone())
            .collect()
    }

    /// Every error-severity finding across the interchange.
    #[getter]
    fn errors(&self) -> Vec<Finding> {
        self.findings()
            .into_iter()
            .filter(Finding::is_error)
            .collect()
    }

    /// Findings whose `rule_id` starts with `prefix`, across every message.
    fn by_rule(&self, prefix: &str) -> Vec<Finding> {
        self.findings()
            .into_iter()
            .filter(|f| f.rule_id.as_deref().is_some_and(|r| r.starts_with(prefix)))
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "ValidationReport(is_valid={}, messages={}, findings={})",
            self.is_valid,
            self.messages.len(),
            self.findings().len()
        )
    }
}

fn finding_of(
    s: edi_energy::ValidationIssueSummary,
    segment_name: Option<&str>,
    segments: &[::edifact::OwnedSegment],
) -> Finding {
    let segment_text = s
        .segment_position
        .and_then(|p| segments.get((p as usize).checked_sub(1)?))
        .filter(|segment| s.segment_tag.as_deref() == Some(segment.tag.as_ref()))
        .and_then(|segment| ::edifact::segments_to_bytes(std::slice::from_ref(segment)).ok())
        .map(|wire| {
            String::from_utf8_lossy(&wire)
                .trim_end_matches('\'')
                .to_owned()
        });
    Finding {
        severity: s.severity.to_owned(),
        rule_id: s.rule_id,
        rule_origin: s.rule_origin.map(|o| o.as_str().to_owned()),
        error_code: s.error_code,
        segment: s.segment_tag,
        segment_name: segment_name.map(str::to_owned),
        segment_group: s.segment_group,
        parent_repetition: s.parent_repetition,
        segment_position: s.segment_position,
        segment_text,
        condition_causes: s.condition_causes,
        element: s.element_index,
        component: s.component_index,
        suggestion: s.suggestion,
        message: s.message,
    }
}

/// The message may be sound; this build carries no edition to judge it by.
///
/// `message_type`, `release` and `on` are attributes, so a caller sorting files does
/// not take the sentence apart.
fn edition_missing(
    error: &edi_energy::Error,
    msg: &edi_energy::AnyMessage,
    on: time::Date,
) -> PyErr {
    let raised = pyo3::exceptions::PyLookupError::new_err(error.to_string());
    let release = msg.detect_release().ok().map(|r| r.as_str().to_owned());
    let kind = msg.try_message_type().map(|t| t.as_str().to_owned());
    let attached = Python::attach(|py| {
        let value = raised.value(py);
        value.setattr("message_type", kind)?;
        value.setattr("release", release)?;
        value.setattr("on", fmt_date(on)?)
    });
    attached.map_or_else(|e| e, |()| raised)
}

fn report_for(
    index: usize,
    msg: &edi_energy::AnyMessage,
    on: time::Date,
) -> PyResult<MessageReport> {
    let report = msg.validate_on_date(on).map_err(|e| match e {
        edi_energy::Error::ProfileNotYetActive { .. }
        | edi_energy::Error::ProfileNotFound { .. } => edition_missing(&e, msg, on),
        _ => PyValueError::new_err(format!("validation failed: {e}")),
    })?;
    let pid = report.pruefidentifikator();
    let mt = msg.try_message_type();
    Ok(MessageReport {
        index,
        message_ref: msg.message_ref().to_owned(),
        document_code: match msg {
            edi_energy::AnyMessage::Utilmd(m) => m.bgm().map(|b| b.document_code.clone()),
            _ => None,
        },
        pruefidentifikator: pid,
        message_type: mt.map(|t| t.as_str().to_owned()),
        release: msg.detect_release().ok().map(|r| r.as_str().to_owned()),
        is_valid: report.is_valid(),
        is_sendable: report.is_sendable(),
        rules_applied: report.ahb_rules_applied(),
        vorgaenge: vorgaenge_of(msg),
        findings: report
            .iter_issues()
            .map(|i| {
                finding_of(
                    edi_energy::ValidationIssueSummary::from_issue_with_pid(i, pid),
                    i.context_get("segment_name"),
                    msg.segments(),
                )
            })
            .collect(),
    })
}

/// How many messages `raw` holds: its `UNH` segments, read by the `edifact`
/// tokenizer.
///
/// The tokenizer takes the service characters from the blob's `UNA` (or the
/// ISO 9735 defaults), so a released terminator and a custom one are both read
/// as the sender wrote them. A byte scan that assumes `'` and `?` finds one
/// message in a blob whose `UNA` declares another terminator. Counting stops at
/// the first syntax error — the parse that follows reports it.
fn count_messages(raw: &[u8]) -> usize {
    ::edifact::from_bytes(raw)
        .map_while(Result::ok)
        .filter(|s| s.tag == "UNH")
        .count()
}

/// Parse and fully validate an EDIFACT interchange (MIG + AHB + semantic rules).
///
/// `on` overrides the UNB preparation date for profile selection. A bare message
/// needs an explicit date. Missing date evidence raises `LookupError`, and so
/// does a message whose edition this build does not carry; the exception then
/// has the attributes `message_type`, `release` and `on`.
///
/// Accepts either a full interchange (`UNB`…`UNZ`, `UNA` optional) or a bare message
/// (`UNH`…`UNT`) — the builders return the latter, and being able to validate
/// one without wrapping it keeps the build/validate round-trip short.
///
/// Invalid syntax, envelope or repertoire raises `ValueError` before a report
/// is available. The report lists MIG, AHB and semantic findings.
#[pyfunction(signature = (raw, on=None))]
pub fn validate_edifact(raw: &[u8], on: Option<&str>) -> PyResult<ValidationReport> {
    let date = on.map(parse_date).transpose()?;
    let p = platform();

    // UNA may introduce either a bare message or an interchange.
    if ::edifact::from_bytes(raw)
        .next()
        .is_some_and(|seg| seg.is_ok_and(|s| s.tag == "UNB"))
    {
        let parsed = p
            .parse_interchange_full(raw)
            .map_err(|e| PyValueError::new_err(format!("EDIFACT parse failed: {e}")))?;
        let header = &parsed.header;
        let date = date.or_else(|| header.transmission_date()).ok_or_else(|| {
            pyo3::exceptions::PyLookupError::new_err("profile date unavailable; supply on")
        })?;
        let envelope = Envelope {
            sender_id: header.sender_id.to_string(),
            sender_qualifier: header.sender_qualifier.to_string(),
            receiver_id: header.receiver_id.to_string(),
            receiver_qualifier: header.receiver_qualifier.to_string(),
            control_ref: header.control_ref.to_string(),
            transmission_date: header.transmission_date().map(fmt_date).transpose()?,
            test_indicator: header.test_indicator,
            message_count: parsed.message_count(),
            declared_message_count: parsed.declared_message_count,
            is_structurally_valid: parsed.is_structurally_valid(),
        };
        let messages = parsed
            .messages
            .iter()
            .enumerate()
            .map(|(i, env)| report_for(i, &env.message, date))
            .collect::<PyResult<Vec<_>>>()?;
        let is_valid = envelope.is_structurally_valid && messages.iter().all(|m| m.is_valid);
        return Ok(ValidationReport {
            is_valid,
            is_sendable: envelope.is_structurally_valid
                && !messages.is_empty()
                && messages.iter().all(|m| m.is_sendable),
            envelope: Some(envelope),
            messages,
        });
    }

    // A bare blob carrying several UNH…UNT windows would be silently reduced to
    // its first message, leaving the rest unvalidated. Refuse instead: several
    // messages travel in an interchange, which has an envelope.
    //
    // Counted as segments — the string `UNH+` inside an `FTX` free text is
    // data, not a message boundary, and refusing on it would reject a
    // perfectly good single message.
    let unh_count = count_messages(raw);
    if unh_count > 1 {
        return Err(PyValueError::new_err(format!(
            "{unh_count} messages without a UNB envelope — wrap them with \
             build_interchange(). Validating a bare blob would check only the \
             first of them"
        )));
    }

    let msg = p
        .parse(raw)
        .map_err(|e| PyValueError::new_err(format!("EDIFACT parse failed: {e}")))?;
    let date = date.ok_or_else(|| {
        pyo3::exceptions::PyLookupError::new_err("bare message has no UNB date; supply on")
    })?;
    let message = report_for(0, &msg, date)?;
    Ok(ValidationReport {
        is_valid: message.is_valid,
        is_sendable: message.is_sendable,
        envelope: None,
        messages: vec![message],
    })
}

// ── Builders ──────────────────────────────────────────────────────────────────
//
// The Rust builders are typestate-driven (`Set`/`Unset` phantom types), which
// does not translate to Python. Python collects the parameters and hands them
// over in one call; the typestate is satisfied internally.

/// One SG4 Vorgang of a UTILMD message.
///
/// `IDE+24` carries the **Vorgangsnummer**; the Marktlokation or Messlokation
/// goes into `SG5 LOC+Z16` / `LOC+Z17` via [`locations`](Self::locations).
#[pyclass(get_all, set_all, from_py_object)]
#[derive(Clone, Default)]
pub struct UtilmdTransaction {
    /// `IDE+24` DE 7402 — the sender's own reference for this Vorgang.
    pub vorgangsnummer: String,
    /// SG4 `STS+7` DE 9013 element 2 — Transaktionsgrund, e.g. `"E01"`.
    pub transaktionsgrund: Option<String>,
    /// SG4 `STS+7` DE 9013 element 3 — Transaktionsgrundergänzung.
    ///
    /// Defaults to `"ZW4"` (verbrauchende Marktlokation) when a Grund is set,
    /// because the AHB marks the Ergänzung Muss wherever the Grund is.
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// SG4 `STS+E01` DE 9013 — the EBD Antwortcode on a Bestätigung/Ablehnung.
    pub antwort_code: Option<String>,
    /// SG4 `STS+E01` DE 1131 — the EBD the Antwortcode comes from, e.g. `"E_0624"`.
    pub antwort_ebd: Option<String>,
    /// `(qualifier, YYYYMMDD)` SG4 DTM pairs — `("92", …)` Beginn zum,
    /// `("93", …)` Ende zum, `("154", …)` ÜT der Lieferanmeldung.
    pub dates: Vec<(String, String)>,
    /// `(qualifier, value)` SG6 RFF pairs, e.g. `("Z13", "55001")`.
    pub references: Vec<(String, String)>,
    /// `(Lokationstyp, id)` SG5 LOC pairs — `("malo", …)`, `("melo", …)`.
    pub locations: Vec<(String, String)>,
    /// `(party qualifier, id)` NAD pairs, e.g. `("UD", "…")` for the customer.
    pub customers: Vec<(String, String)>,
    /// `(text function, text)` FTX pairs — `("ACB", …)` is the Bemerkung.
    pub free_texts: Vec<(String, String)>,
    /// `SG4 STS+Z35` — the **third** party's answer code, restating what the
    /// Altlieferant said.
    ///
    /// Muss on an Ablehnung whose Antwortcode is `A50` or `A57` (UTILMD AHB
    /// Strom Bedingungen `[356]` / `[84]`): those two say the LFA refused to
    /// release the Marktlokation, and the NB has to state *that* refusal's
    /// ground beside its own. The code comes from `E_0624` — resolve it with
    /// `antwort_code("E_0624", …)` rather than writing it out.
    ///
    /// This is the verbrauchende form, which is what a 55003 carries: a
    /// verbrauchende Marktlokation has one Altlieferant and the Vorgang already
    /// names it, so the segment's Lokations-Referenz columns stay empty.
    pub antwort_dritter: Option<String>,
    /// The Bilanzkreis this Vorgang assigns, as the `SG8 SEQ+Z79` Produktpaket.
    ///
    /// Renders the whole group the AHB prescribes — `SEQ+Z79+1`,
    /// `PIA+5+9991000002082:Z11`, `CCI+Z66`, `CAV+ZV4:::<EIC>` — because the
    /// Produkt-Code and the CAV qualifier are fixed by the document and a test
    /// supplying them by hand would be transcribing four constants it cannot
    /// check. The Bilanzkreis itself is an EIC **Party** code: draw one with
    /// `bilanzkreise()` rather than inventing it.
    pub bilanzkreis: Option<String>,
}

#[pymethods]
impl UtilmdTransaction {
    #[new]
    #[pyo3(signature = (
        vorgangsnummer, transaktionsgrund=None, transaktionsgrund_ergaenzung=None,
        antwort_code=None, antwort_ebd=None, dates=None,
        references=None, locations=None, customers=None, free_texts=None,
        antwort_dritter=None, bilanzkreis=None
    ))]
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
    )]
    fn new(
        vorgangsnummer: String,
        transaktionsgrund: Option<String>,
        transaktionsgrund_ergaenzung: Option<String>,
        antwort_code: Option<String>,
        antwort_ebd: Option<String>,
        dates: Option<Vec<(String, String)>>,
        references: Option<Vec<(String, String)>>,
        locations: Option<Vec<(String, String)>>,
        customers: Option<Vec<(String, String)>>,
        free_texts: Option<Vec<(String, String)>>,
        antwort_dritter: Option<String>,
        bilanzkreis: Option<String>,
    ) -> Self {
        Self {
            vorgangsnummer,
            transaktionsgrund,
            transaktionsgrund_ergaenzung,
            antwort_code,
            antwort_ebd,
            dates: dates.unwrap_or_default(),
            references: references.unwrap_or_default(),
            locations: locations.unwrap_or_default(),
            customers: customers.unwrap_or_default(),
            free_texts: free_texts.unwrap_or_default(),
            antwort_dritter,
            bilanzkreis,
        }
    }

    fn __repr__(&self) -> String {
        format!("UtilmdTransaction({})", self.vorgangsnummer)
    }
}

/// Resolve a `SG5 LOC` DE 3227 qualifier from a Python-friendly name.
///
/// A raw wire code (`"Z16"`) is accepted too, so a test can pin an exact
/// qualifier without going through the alias table.
fn lokationstyp_from_str(s: &str) -> PyResult<Lokationstyp> {
    if let Some(t) = Lokationstyp::from_qualifier_code(s) {
        return Ok(t);
    }
    Ok(match s.to_ascii_lowercase().as_str() {
        "malo" | "marktlokation" => Lokationstyp::Marktlokation,
        "melo" | "messlokation" => Lokationstyp::Messlokation,
        "nelo" | "netzlokation" => Lokationstyp::Netzlokation,
        "tranche" => Lokationstyp::Tranche,
        "tr" | "technische_ressource" => Lokationstyp::TechnischeRessource,
        "sr" | "steuerbare_ressource" => Lokationstyp::SteuerbareRessource,
        "ruhende_malo" | "ruhende_marktlokation" => Lokationstyp::RuhendeMarktlokation,
        "mabis" | "mabis_zaehlpunkt" => Lokationstyp::MabisZaehlpunkt,
        other => {
            return Err(PyValueError::new_err(format!(
                "unknown Lokationstyp {other:?} — expected a LOC DE 3227 code \
                 (Z15…Z22) or one of malo, melo, nelo, tranche, tr, sr, \
                 ruhende_malo, mabis"
            )));
        }
    })
}

/// The `DTM+137` document date to write, as the `303` instant `CCYYMMDDHHMM`.
///
/// A date — `document_date` as `YYYYMMDD` or the send date `on` — becomes the
/// instant that German day begins (00:00 Europe/Berlin); an instant is written
/// as given. Defaults to the send date `on` rather than to the builders' "today". A
/// document date read from the clock makes every rendered message differ
/// between runs, which defeats golden-file comparison and turns a reproducible
/// failure into an intermittent one. `on` is the date the message would really
/// be sent, so it is also the date the document carries.
fn document_date_for(document_date: Option<&str>, on: Option<&str>) -> PyResult<Option<String>> {
    if let Some(d) = document_date {
        return Ok(Some(prozess_303(d, mako_fristen::Sparte::Strom)));
    }
    match on {
        Some(date) => Ok(Some(ccyymmddhhmm(mako_fristen::berlin_midnight(
            parse_date(date)?,
        )))),
        None => Ok(None),
    }
}

/// Refuse free text the interchange charset cannot carry.
///
/// A BDEW interchange declares `UNB+UNOC:3`, which is **ISO 8859-1**. German
/// prose copied out of a BDEW document routinely is not: the em-dash, the
/// typographic quotes and the ellipsis all sit outside Latin-1, and the
/// `bedeutung` strings in this workspace's own Antwortcode catalogue carry
/// hundreds of them.
///
/// Serialising one fails deep inside the encoder with a message that names
/// neither the character nor the constraint, so the check happens here where
/// the field is still known. Substituting a lookalike would be worse: the wire
/// would carry text the author did not write.
fn ensure_latin1(field: &str, text: &str) -> PyResult<()> {
    if let Some((index, ch)) = text.char_indices().find(|(_, c)| (*c as u32) > 0xFF) {
        return Err(PyValueError::new_err(format!(
            "{field} contains {ch:?} (U+{:04X}) at character {index}, which the              interchange charset cannot carry: a BDEW interchange declares              UNB+UNOC:3, i.e. ISO 8859-1. German prose taken from a BDEW document              often needs rewriting for the wire — the em-dash, the typographic              quotes and the ellipsis are all outside it.",
            ch as u32
        )));
    }
    Ok(())
}

fn pid(value: u32) -> PyResult<Pruefidentifikator> {
    Pruefidentifikator::new(value).map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Build a UTILMD message and return the rendered EDIFACT bytes.
///
/// Pass `on` (the date the message would be sent) and the release is resolved
/// from the active profile, `sparte` selecting the Strom or Gas track; pass
/// `release` to pin a wire code explicitly, which is what a
/// cross-format-version test wants.
///
/// The result is a **message** (`UNH`…`UNT`), not an interchange, and it is not
/// auto-validated.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, on=None, release=None, sparte=None,
    message_ref="1", document_date=None, document_code="E01", references=None,
    transactions=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_utilmd(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    on: Option<&str>,
    release: Option<&str>,
    sparte: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
    document_code: &str,
    references: Option<Vec<(String, String)>>,
    transactions: Option<Vec<UtilmdTransaction>>,
) -> PyResult<Vec<u8>> {
    // 55xxx is Strom and 44xxx is Gas, so the caller need not repeat it.
    let sparte = sparte.or(match pruefidentifikator {
        44000..=44999 => Some("GAS"),
        55000..=55999 => Some("STROM"),
        _ => None,
    });
    let rel = resolve_release(MessageType::Utilmd, release, on, sparte)?;
    let mut b = UtilmdBuilder::new(rel.clone())
        .pruefidentifikator(pid(pruefidentifikator)?)
        .sender(sender)
        .receiver(receiver)
        .message_ref(message_ref)
        .document_code(document_code);
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    for (q, r) in references.unwrap_or_default() {
        b = b.rff(q, r);
    }

    // A Gas UTILMD names the Marktlokation as the Meldepunkt (`LOC+172`);
    // `Z16` is a Strom qualifier no Gas column lists.
    let gas = rel.as_str().starts_with('G');
    for tx in transactions.unwrap_or_default() {
        let mut t = b.transaction(&tx.vorgangsnummer);
        let sparte = if gas {
            mako_fristen::Sparte::Gas
        } else {
            mako_fristen::Sparte::Strom
        };
        for (q, d) in &tx.dates {
            t = t.date(q.as_str(), sg4_value(q, d, sparte));
        }
        if let Some(grund) = &tx.transaktionsgrund {
            let erg = tx
                .transaktionsgrund_ergaenzung
                .as_deref()
                .unwrap_or(edi_energy::utilmd_codes::ergaenzung::VERBRAUCHENDE_MALO);
            t = t.transaktionsgrund(Transaktionsgrund::new(grund.as_str(), erg));
        }
        if let Some(code) = &tx.antwort_code {
            t = t.antwort(antwort_status(
                code,
                tx.antwort_ebd.as_deref(),
                &rel,
                pruefidentifikator,
            ));
        }
        for (q, r) in &tx.references {
            t = t.reference(q.as_str(), r.as_str());
        }
        for (q, id) in &tx.locations {
            let typ = match lokationstyp_from_str(q)? {
                Lokationstyp::Marktlokation if gas => Lokationstyp::Meldepunkt,
                other => other,
            };
            t = t.location(typ, id.as_str());
        }
        for (q, id) in &tx.customers {
            t = t.customer(q.as_str(), id.as_str());
        }
        for (f, text) in &tx.free_texts {
            ensure_latin1(&format!("free_texts[{f}]"), text)?;
            t = t.free_text(f.as_str(), text.as_str());
        }
        if let Some(code) = &tx.antwort_dritter {
            t = t.antwort_dritter(
                edi_energy::utilmd_codes::DritterAntwortStatus::verbrauchend(code.as_str()),
            );
        }
        if let Some(bk) = &tx.bilanzkreis {
            t = if gas {
                t.merkmal(
                    edi_energy::utilmd_codes::produkt::CCI_BILANZKREIS_GAS,
                    bk.as_str(),
                )
            } else {
                let bk = edi_energy::utilmd_codes::BilanzkreisId::new(bk).map_err(|error| {
                    PyValueError::new_err(format!("invalid bilanzkreis: {error}"))
                })?;
                t.produktpaket(edi_energy::utilmd_codes::Produktpaket::bilanzkreis(&bk))
            };
        }
        b = t.done();
    }

    let bytes = b
        .build()
        .map_err(|e| PyValueError::new_err(format!("UTILMD build failed: {e}")))?
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("UTILMD serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Utilmd, &rel, pruefidentifikator)
}

/// `STS+E01` with the Codeliste where the column lists DE 1131 — the Strom
/// columns name the EBD on the wire, the Gas columns do not.
fn antwort_status(
    code: &str,
    codeliste: Option<&str>,
    release: &edi_energy::Release,
    pruefidentifikator: u32,
) -> AntwortStatus {
    match codeliste {
        Some(codeliste)
            if column_lists_de(
                MessageType::Utilmd,
                release,
                pruefidentifikator,
                "STS",
                "1131",
            ) =>
        {
            AntwortStatus::from_codeliste(code, codeliste)
        }
        _ => AntwortStatus::bare(code),
    }
}

/// Whether the MSCONS column of `pruefidentifikator` makes the `SG10 DTM`
/// „Beginn Messperiode" Muss without a Voraussetzung — a Lastgang, whose
/// every `QTY` needs the period it belongs to.
fn column_requires_messperiode(release: &edi_energy::Release, pruefidentifikator: u32) -> bool {
    let Some(profile) = edi_energy::ReleaseRegistry::global()
        .profiles_for(MessageType::Mscons)
        .find(|p| p.release() == release)
    else {
        return false;
    };
    let Some(af) = profile.anwendungsfall(pruefidentifikator) else {
        return false;
    };
    profile
        .structure
        .layouts
        .iter()
        .filter(|l| l.tag == "DTM" && l.name.starts_with("Beginn Messperiode"))
        .any(|l| {
            af.segment_status(&l.nr)
                .is_some_and(|statuses| statuses.iter().any(|st| st.trim() == "Muss"))
        })
}

/// The `BGM` DE 1001 document-name code the column of `pruefidentifikator`
/// admits first, if the column lists one — the builders' default, since the
/// code names the kind of document and the AHB fixes it per Anwendungsfall.
fn column_bgm_code(
    mt: MessageType,
    release: &edi_energy::Release,
    pruefidentifikator: u32,
) -> Option<String> {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| p.release() == release)?;
    let af = profile.anwendungsfall(pruefidentifikator)?;
    let bgm = profile.structure.layouts.iter().find(|l| l.tag == "BGM")?;
    af.element_rules(&bgm.nr)
        .find(|r| r.de == "1001")
        .and_then(|r| r.operands.iter().find_map(|o| o.code.clone()))
}

/// Whether the column of `pruefidentifikator` lists data element `de` at any
/// `tag` place — a `QTY` unit, say, goes out only where the column asks for it.
fn column_lists_de(
    mt: MessageType,
    release: &edi_energy::Release,
    pruefidentifikator: u32,
    tag: &str,
    de: &str,
) -> bool {
    let Some(profile) = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| p.release() == release)
    else {
        return true;
    };
    let Some(af) = profile.anwendungsfall(pruefidentifikator) else {
        return true;
    };
    profile
        .structure
        .layouts
        .iter()
        .filter(|l| l.tag == tag)
        .any(|l| af.element_rules(&l.nr).any(|r| r.de == de))
}

/// Complete a built message to the Prüfschablone of its Anwendungsfall.
///
/// A builder states what the business case knows; the column asks for more
/// (a 55001 carries the Kunde, the Stammdaten and the Transaktionsgrund). The
/// profile fills every place and data element the column requires and the
/// message lacks, and leaves out what it does not permit — so what a test
/// feeds a simulator is what a conformant counterparty would send. A
/// Prüfidentifikator without a column in `release` passes through unchanged.
fn complete_to_column(
    bytes: Vec<u8>,
    mt: MessageType,
    release: &edi_energy::Release,
    pruefidentifikator: impl Into<Option<u32>>,
) -> PyResult<Vec<u8>> {
    let Some(profile) = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| p.release() == release)
    else {
        return Ok(bytes);
    };
    let segments: Vec<::edifact::OwnedSegment> = ::edifact::from_bytes(&bytes)
        .map(|s| s.map(::edifact::Segment::into_owned))
        .collect::<Result<_, _>>()
        .map_err(|e| PyRuntimeError::new_err(format!("{} re-parse failed: {e}", mt.as_str())))?;
    let Some(af) = profile.identified_column(&segments, pruefidentifikator.into()) else {
        return Ok(bytes);
    };
    let party = |role: &str| {
        segments
            .iter()
            .find(|s| s.tag == "NAD" && s.element_str(0) == Some(role))
            .and_then(|s| s.component_str(1, 0))
            .map(str::to_owned)
    };
    let defaults = edi_energy::profile::SkeletonParties::default();
    let parties = edi_energy::profile::SkeletonParties {
        sender: party("MS").unwrap_or(defaults.sender),
        receiver: party("MR").unwrap_or(defaults.receiver),
    };
    let done = profile.complete(&segments, af, &parties);
    ::edifact::segments_to_bytes(&done)
        .map_err(|e| PyRuntimeError::new_err(format!("{} serialize failed: {e}", mt.as_str())))
}

/// One interval quantity: `(qualifier, value, unit, start, end)`, where the
/// bounds are EDIFACT DE 2379 format `303` (`CCYYMMDDHHMMZZZ`).
///
/// Named rather than written inline because the bounds are what separates an
/// interval reading from a bare `QTY`, and a five-tuple in a signature says
/// nothing about which two elements those are.
type IntervalQuantity = (String, String, String, String, String);

/// Build an MSCONS message and return the rendered EDIFACT bytes.
///
/// `quantities` are `(qualifier, value, unit)` triples, e.g.
/// `("220", "1234.567", "KWH")` — a summed or point-in-time figure.
///
/// `intervals` are `(qualifier, value, unit, start, end)` quintuples, where
/// `start` and `end` are EDIFACT format `303` (`CCYYMMDDHHMMZZZ`). **Interval
/// data must use these**: a bare `QTY` carries no time reference, so the
/// receiver cannot place the value on the settlement grid — and the AHB does
/// not catch it, so a Lastgang built from `quantities` validates while being
/// unusable. `Zaehlerstandsgang.as_mscons()` renders them for a whole day.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, metering_point, quantities=None, *,
    intervals=None, on=None, release=None, message_ref="1", document_date=None,
    obis=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_mscons(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    metering_point: &str,
    quantities: Option<Vec<(String, String, String)>>,
    intervals: Option<Vec<IntervalQuantity>>,
    on: Option<&str>,
    release: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
    obis: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Mscons, release, on, None)?;
    let mut b = MsconsBuilder::new(rel.clone())
        .pruefidentifikator(pid(pruefidentifikator)?)
        .sender(sender)
        .receiver(receiver)
        .message_ref(message_ref);
    if let Some(c) = column_bgm_code(MessageType::Mscons, &rel, pruefidentifikator) {
        b = b.document_code(c);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }

    let mut mp = b.metering_point(metering_point);
    if let Some(code) = obis {
        let parsed = rubo4e::identifiers::ObisCode::new(code)
            .map_err(|e| PyValueError::new_err(format!("invalid OBIS code {code:?}: {e}")))?;
        mp = mp.obis(parsed);
    }
    let quantities = quantities.unwrap_or_default();
    let intervals = intervals.unwrap_or_default();
    if !quantities.is_empty() && column_requires_messperiode(&rel, pruefidentifikator) {
        return Err(PyValueError::new_err(format!(
            "{pruefidentifikator} is a Lastgang: its column makes the SG10 Messperiode \
             (DTM+163/164) Muss on every QTY, so a bare quantity cannot be placed on the \
             settlement grid — pass intervals= with the bounds of each value"
        )));
    }
    if quantities.is_empty() && intervals.is_empty() {
        return Err(PyValueError::new_err(
            "an MSCONS carries at least one quantity — pass quantities= for a \
             summed or point-in-time figure, or intervals= for a Lastgang",
        ));
    }
    // `QTY` DE 6411 goes out where the column lists it; a Lastgang column
    // (13025) states the unit through its OBIS-Kennzahl and lists none.
    let lists_unit = column_lists_de(MessageType::Mscons, &rel, pruefidentifikator, "QTY", "6411");
    let unit = |u: &str| {
        if lists_unit {
            u.to_owned()
        } else {
            String::new()
        }
    };
    for (q, v, u) in &quantities {
        mp = mp.quantity(q.as_str(), v.as_str(), unit(u));
    }
    for (q, v, u, start, end) in &intervals {
        mp = mp.quantity_for_period(
            q.as_str(),
            v.as_str(),
            unit(u),
            start.as_str(),
            end.as_str(),
        );
    }

    let bytes = mp
        .done()
        .build()
        .map_err(|e| PyValueError::new_err(format!("MSCONS build failed: {e}")))?
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("MSCONS serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Mscons, &rel, pruefidentifikator)
}

/// Build an APERAK — the **application-level** acknowledgement.
///
/// An APERAK reports whether a message could be *processed*: an AHB or semantic
/// violation, a business rejection, or a positive Anerkennungsmeldung. A syntax
/// failure is a CONTRL instead ([`build_contrl`]); answering an AHB violation
/// with a CONTRL, or a broken envelope with an APERAK, is the mistake this pair
/// of functions exists to keep apart.
///
/// `error_code` is the APERAK ERC. Supplying one selects BGM+313
/// (Verarbeitbarkeitsfehlermeldung) per BDEW APERAK AHB 1.1 Kap. 2.1.1; without it
/// the message is a positive acknowledgement.
#[pyfunction]
#[pyo3(signature = (
    sender, receiver, *, on=None, release=None, document_id=None,
    acw_ref=None, error_code=None, error_text=None, message_ref="1",
    document_date=None, document_code=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_aperak(
    sender: &str,
    receiver: &str,
    on: Option<&str>,
    release: Option<&str>,
    document_id: Option<&str>,
    acw_ref: Option<&str>,
    error_code: Option<&str>,
    error_text: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
    document_code: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Aperak, release, on, None)?;
    let mut b = AperakBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .message_ref(message_ref);
    if let Some(number) = document_id {
        b = b.document_id(number);
    }
    if let Some(r) = acw_ref {
        b = b.acw_ref(r);
    }
    if let Some(c) = error_code {
        b = b.error_code(c);
    }
    if let Some(t) = error_text {
        ensure_latin1("error_text", t)?;
        b = b.error_text(t);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    match document_code {
        Some(c) => b = b.document_code(c),
        // Mirrors the platform's own renderer: BGM+313 is mandatory for an
        // APERAK carrying an error code.
        None if error_code.is_some() => b = b.document_code("313"),
        None => b = b.document_code("312"),
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("APERAK serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Aperak, &rel, None)
}

/// Build a CONTRL — the **syntax-level** acknowledgement for an interchange.
///
/// `interchange_ref` is the UNB Datenaustauschreferenz of the interchange being
/// acknowledged; `accept=False` rejects it. Use this for a malformed envelope or
/// an unparseable segment, and [`build_aperak`] for anything the AHB decides.
#[pyfunction]
#[pyo3(signature = (
    sender, receiver, interchange_ref, *, on=None, release=None, accept=true,
    message_ref="1", action_code=None, syntax_error=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_contrl(
    sender: &str,
    receiver: &str,
    interchange_ref: &str,
    on: Option<&str>,
    release: Option<&str>,
    accept: bool,
    message_ref: &str,
    action_code: Option<&str>,
    syntax_error: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Contrl, release, on, None)?;
    let mut b = ContrlBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .interchange_ref(interchange_ref)
        .message_ref(message_ref);
    b = if accept {
        b.accept()
    } else {
        b.reject(syntax_error.unwrap_or("12"))
    };
    if let Some(code) = action_code {
        b = b.action_code(code);
    }
    b.serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("CONTRL serialize failed: {e}")))
}

/// Build the APERAK that acknowledges `received`, with the fields mirrored.
///
/// Parses `received`, takes the first message's receipt context and lets the
/// platform's own builder mirror the parties, carry the acknowledged UNH
/// reference into `RFF+ACW` and adopt the transmission date. Those three fields
/// are what correlate an acknowledgement with what it acknowledges; deriving
/// them here is the only way a simulated counterparty cannot get them wrong.
///
/// Supplying `error_code` makes it a Verarbeitbarkeitsfehlermeldung (BGM+313).
///
/// `message_index` selects which message of the interchange is acknowledged —
/// `RFF+ACW` carries that message's UNH reference, so an interchange with
/// several messages needs several APERAKs, one per message.
#[pyfunction]
#[pyo3(signature = (
    received, *, on=None, release=None, error_code=None, error_text=None,
    document_id=None, message_ref="1", message_index=0, findings=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_aperak_for(
    received: &[u8],
    on: Option<&str>,
    release: Option<&str>,
    error_code: Option<&str>,
    error_text: Option<&str>,
    document_id: Option<&str>,
    message_ref: &str,
    message_index: usize,
    findings: Option<Vec<(String, String, String)>>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Aperak, release, on, None)?;
    let parsed = platform()
        .parse_interchange_full(received)
        .map_err(|e| PyValueError::new_err(format!("EDIFACT parse failed: {e}")))?;
    let envelope = parsed.messages.get(message_index).ok_or_else(|| {
        PyValueError::new_err(format!(
            "the interchange carries {} message(s), so there is no \
             message_index={message_index} to acknowledge",
            parsed.messages.len()
        ))
    })?;
    let mut b = AperakBuilder::new(rel.clone())
        .for_receipt(&envelope.receipt_context())
        .message_ref(message_ref);
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    if let Some(c) = error_code {
        b = b.error_code(c).document_code("313");
    } else {
        b = b.document_code("312");
    }
    if let Some(t) = error_text {
        ensure_latin1("error_text", t)?;
        b = b.error_text(t);
    }
    if let Some(findings) = findings {
        if error_code.is_some() || error_text.is_some() || findings.is_empty() {
            return Err(PyValueError::new_err(
                "supply either a nonempty findings list or a single error",
            ));
        }
        for (index, (code, reason, location)) in findings.into_iter().enumerate() {
            ensure_latin1("reason", &reason)?;
            ensure_latin1("location", &location)?;
            if index == 0 {
                b = b
                    .document_code("313")
                    .error_code(code)
                    .error_text(reason)
                    .ortsangabe(location);
            } else {
                b = b.further_error(code, Some(reason), Some(location));
            }
        }
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("APERAK serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Aperak, &rel, None)
}

/// Build the UTILMD **business answer** to a received UTILMD request.
///
/// This is what a counterparty sends after acknowledging: a Bestätigung or an
/// Ablehnung under the answer Prüfidentifikator the AHB assigns. Everything
/// that correlates the answer with the request is mirrored from the request
/// itself — the parties are swapped and the SG4 `IDE+24` Vorgangsnummer is
/// echoed, together with the `RFF` references the requester matches on.
///
/// `answer_pid` is not derived here: which of the pair applies is the
/// counterparty's *decision*, and a simulator that always confirmed would never
/// exercise a rejection. Resolve it with `bestaetigung_pid` / `ablehnung_pid`.
///
/// `antwort_code` and `antwort_ebd` render the `SG4 STS+E01` the AHB marks Muss
/// on every Antwortnachricht — `("A36", "E_0624")` for a Zustimmung to a
/// Beendigung der Zuordnung. A simulator that omits them produces an answer no
/// conformant counterparty accepts, which is the opposite of a useful test.
///
/// `process_dates`, `references` and `free_texts` are appended to the echoed
/// ones — that is where the answer's own content goes, e.g. `("93", "20261101")`
/// for a confirmed Zuordnungsende. An Antwortcode routinely makes one of them
/// conditional-Muss: `A06` („Andere Anmeldung in Bearbeitung") obliges a
/// `DTM+Z07`, and several codes oblige an `FTX+ACB` Erläuterung.
///
/// `message_index` selects which message of the interchange is being answered.
/// An interchange routinely carries several, and each is a separate Vorgang with
/// its own Prüfidentifikator — answering only the first and calling it the
/// answer to the interchange leaves the rest unanswered without saying so.
#[pyfunction]
#[pyo3(signature = (
    received, answer_pid, *, on=None, release=None, message_ref="1",
    document_date=None, document_code=None, antwort_code=None, antwort_ebd=None,
    process_dates=None, references=None, free_texts=None, message_index=0
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_answer(
    received: &[u8],
    answer_pid: u32,
    on: Option<&str>,
    release: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
    document_code: Option<&str>,
    antwort_code: Option<&str>,
    antwort_ebd: Option<&str>,
    process_dates: Option<Vec<(String, String)>>,
    references: Option<Vec<(String, String)>>,
    free_texts: Option<Vec<(String, String)>>,
    message_index: usize,
) -> PyResult<Vec<u8>> {
    let sparte = match answer_pid {
        44000..=44999 => Some("GAS"),
        55000..=55999 => Some("STROM"),
        _ => None,
    };
    let rel = resolve_release(MessageType::Utilmd, release, on, sparte)?;
    let parsed = platform()
        .parse_interchange_full(received)
        .map_err(|e| PyValueError::new_err(format!("EDIFACT parse failed: {e}")))?;
    let envelope = parsed.messages.get(message_index).ok_or_else(|| {
        PyValueError::new_err(format!(
            "the interchange carries {} message(s), so there is no message_index={} \
             to answer",
            parsed.messages.len(),
            message_index
        ))
    })?;
    let edi_energy::AnyMessage::Utilmd(request) = &envelope.message else {
        return Err(PyValueError::new_err(
            "build_answer answers a UTILMD request; acknowledge other message \
             types with build_aperak_for",
        ));
    };

    let answer_sparte = if rel.as_str().starts_with('G') {
        mako_fristen::Sparte::Gas
    } else {
        mako_fristen::Sparte::Strom
    };
    let mut b = UtilmdBuilder::new(rel.clone())
        .pruefidentifikator(pid(answer_pid)?)
        // Mirrored: the request's receiver is the one answering.
        .sender(envelope.header.receiver_id.to_string())
        .receiver(envelope.header.sender_id.to_string())
        .message_ref(message_ref)
        // `BGM` DE 1001 is the Nachrichtenfunktion of the *process*, not of the
        // direction: the UTILMD AHB gives an Anwendungsfall one code across all
        // three of its PIDs, so a 55005 Bestätigung Abmeldung is `E02` just like
        // the 55004 it answers, and a 55017 is `E35` like its 55016. Echoing the
        // request is therefore right by construction, where any fixed code is
        // right for one Anwendungsfall and rejected by the AHB for the rest.
        .document_code(
            document_code
                .or_else(|| request.bgm().map(|b| b.document_code.as_str()))
                .unwrap_or("E01"),
        );
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }

    for tx in request.transactions() {
        let Some(vorgangsnummer) = tx.vorgangsnummer() else {
            continue;
        };
        // The answer echoes the request's Vorgangsnummer — that is what
        // correlates it on the counterparty's side.
        let mut a = b.transaction(vorgangsnummer);
        // The Lokation travels with the answer where its column lists a
        // `SG5 LOC` (a Bestätigung does; an Ablehnung Anmeldung names the
        // Vorgang alone): it lives in `SG5 LOC`, not in `IDE`, so it is echoed
        // explicitly rather than riding the Vorgang.
        let column_has_loc = column_lists_de(MessageType::Utilmd, &rel, answer_pid, "LOC", "3227");
        for loc in tx.locations.iter().filter(|_| column_has_loc) {
            if let (Some(lokationstyp), Some(id)) = (
                Lokationstyp::from_qualifier_code(&loc.qualifier),
                loc.location_id.as_deref(),
            ) {
                a = a.location(lokationstyp, id);
            }
        }
        for (q, d) in process_dates.iter().flatten() {
            a = a.date(q.as_str(), sg4_value(q, d, answer_sparte));
        }
        if let Some(code) = antwort_code {
            a = a.antwort(antwort_status(code, antwort_ebd, &rel, answer_pid));
        }
        // The answer carries its own `RFF+Z13`; the request's is not echoed.
        for rff in tx.references.iter().filter(|r| r.qualifier != "Z13") {
            if let Some(reference) = rff.reference.as_deref() {
                a = a.reference(rff.qualifier.as_str(), reference);
            }
        }
        for (q, r) in references.iter().flatten() {
            a = a.reference(q.as_str(), r.as_str());
        }
        for (f, text) in free_texts.iter().flatten() {
            ensure_latin1(&format!("free_texts[{f}]"), text)?;
            a = a.free_text(f.as_str(), text.as_str());
        }
        b = a.done();
    }

    let bytes = b
        .build()
        .map_err(|e| PyValueError::new_err(format!("UTILMD answer build failed: {e}")))?
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("UTILMD answer serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Utilmd, &rel, answer_pid)
}

/// Build the CONTRL that acknowledges the interchange `received`.
///
/// Mirrors the UNB parties and echoes the Datenaustauschreferenz. A CONTRL
/// acknowledges the **envelope**, so this needs only the header — but the
/// header still has to parse: for bytes that are not EDIFACT at all, no
/// correlated CONTRL exists and [`build_contrl`] with a caller-supplied
/// reference is the honest fallback.
#[pyfunction]
#[pyo3(signature = (received, *, on=None, release=None, accept=true, message_ref="1"))]
pub fn build_contrl_for(
    received: &[u8],
    on: Option<&str>,
    release: Option<&str>,
    accept: bool,
    message_ref: &str,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Contrl, release, on, None)?;
    let parsed = platform()
        .parse_interchange_full(received)
        .map_err(|e| PyValueError::new_err(format!("EDIFACT parse failed: {e}")))?;
    let b = ContrlBuilder::new(rel.clone())
        .for_interchange(&parsed.header)
        .message_ref(message_ref);
    let b = if accept { b.accept() } else { b.reject("12") };
    b.serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("CONTRL serialize failed: {e}")))
}

/// One refused Rechnungsposition of a REMADV.
#[pyclass(get_all, set_all, from_py_object)]
#[derive(Clone, Default)]
pub struct Positionsfehler {
    /// `SG10 DLI` DE 1082 — the position number this refers to, taken from the
    /// answered invoice's own `SG26`.
    pub positionsnummer: u16,
    /// `SG12 AJT` — `(Antwortcode, EBD)` pairs this position is refused with.
    /// Resolve them with `antwort_code(ebd, code)` rather than writing them out.
    pub gruende: Vec<(String, String)>,
    /// `SG12 FTX+ABO` — the Erläuterung a catch-all code requires.
    pub erlaeuterung: Option<String>,
}

#[pymethods]
impl Positionsfehler {
    #[new]
    #[pyo3(signature = (positionsnummer, gruende, erlaeuterung=None))]
    fn new(
        positionsnummer: u16,
        gruende: Vec<(String, String)>,
        erlaeuterung: Option<String>,
    ) -> Self {
        Self {
            positionsnummer,
            gruende,
            erlaeuterung,
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "Positionsfehler(#{} {:?})",
            self.positionsnummer,
            self.gruende
                .iter()
                .map(|(c, _)| c.as_str())
                .collect::<Vec<_>>()
        )
    }
}

/// Build a REMADV — the **answer to an invoice**.
///
/// A Zahlungsavis confirms an INVOIC and states what will be transferred; a
/// Rückmeldung refuses it and says why. The reason rides `AJT`: DE 4465 the
/// Antwortcode, DE 1082 the EBD it is drawn from — the REMADV twin of UTILMD's
/// `STS+E01`, and required for the same reason, since a rejection without its
/// code gives the sender nothing to correct.
///
/// `rechnungsbezug` is Muss on every use case: it names the invoice being
/// answered (its `BGM` DE 1004) and the two amounts. `ueberweisungsbetrag` is
/// `"0"` on a refusal — refusing an invoice transfers nothing.
///
/// `kopf_gruende` are the Kopfebene `SG7 AJT`; `positionsfehler` are the
/// per-position `SG10`/`SG12`, which the AHB makes Muss on 33004.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, rechnungsnummer, faelliger_betrag,
    ueberweisungsbetrag, rechnungsdatum, dokumentenart="380", on=None,
    release=None, kopf_gruende=None, positionsfehler=None, waehrung=None,
    message_ref="1", document_id=None, document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_remadv(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    rechnungsnummer: &str,
    faelliger_betrag: &str,
    ueberweisungsbetrag: &str,
    rechnungsdatum: &str,
    dokumentenart: &str,
    on: Option<&str>,
    release: Option<&str>,
    kopf_gruende: Option<Vec<(String, String)>>,
    positionsfehler: Option<Vec<Positionsfehler>>,
    waehrung: Option<&str>,
    message_ref: &str,
    document_id: Option<&str>,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    use edi_energy::builders::{Abweichungsgrund, Rechnungsbezug};

    let rel = resolve_release(MessageType::Remadv, release, on, None)?;
    let mut b = RemadvBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .pruefidentifikator(pruefidentifikator.to_string())
        .message_ref(message_ref)
        .rechnungsbezug(Rechnungsbezug {
            dokumentenart: dokumentenart.to_owned(),
            rechnungsnummer: rechnungsnummer.to_owned(),
            faelliger_betrag: faelliger_betrag.to_owned(),
            ueberweisungsbetrag: ueberweisungsbetrag.to_owned(),
            rechnungsdatum: rechnungsdatum.to_owned(),
        });
    // REMADV AHB 1.0a Kap. 3.1.1 fixes BGM DE 1001 per PID: `481` Zahlungsavis
    // on the Bestätigung 33001, `239` Nicht-Zahlungsavis on every Abweisung —
    // the builder's default. A 33001 under `239` is refused by the receiver's
    // own AHB check.
    if pruefidentifikator == 33001 {
        b = b.document_code("481");
    }
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    if let Some(w) = waehrung {
        b = b.waehrung(w);
    }
    for (code, ebd) in kopf_gruende.unwrap_or_default() {
        b = b.abweichungsgrund(Abweichungsgrund::new(code, ebd));
    }
    let positionsfehler = positionsfehler.unwrap_or_default();
    for p in &positionsfehler {
        if let Some(text) = &p.erlaeuterung {
            ensure_latin1(
                &format!("positionsfehler[{}].erlaeuterung", p.positionsnummer),
                text,
            )?;
        }
    }
    let positionen: Vec<_> = positionsfehler
        .into_iter()
        .map(|p| edi_energy::builders::Positionsfehler {
            positionsnummer: p.positionsnummer,
            gruende: p
                .gruende
                .into_iter()
                .map(|(code, ebd)| Abweichungsgrund::new(code, ebd))
                .collect(),
            erlaeuterung: p.erlaeuterung,
        })
        .collect();
    if !positionen.is_empty() {
        b = b.positionsfehler(positionen);
    }

    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("REMADV serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Remadv, &rel, pruefidentifikator)
}

/// Build an ORDRSP — the answer to an ORDERS, in the WiM and ESA processes.
///
/// The third wire an Antwortcode travels on: `SG2 AJT` carries DE 4465 (the
/// Prüfschritt code) and DE 1082 (the Entscheidungsbaum it belongs to), the
/// same pair as REMADV's `AJT` and UTILMD's `SG4 STS+E01`. Without the EBD the
/// receiver cannot resolve the code — the same numeric code lives in several
/// trees, which is the reason the catalogue is keyed on the pair.
///
/// `abonnement` (`IMD+7081` `Z01`/`Z02`/`Z03`) echoes the ORDERS being answered
/// and is what selects the EBD the `AJT` cites, so it is Muss on 19011/19012.
/// `line_item` and `item_description` emit the `LIN`/`IMD` segments the AHB
/// requires on some PIDs; they carry no content the caller chooses.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, antwort_code=None, antwort_ebd=None,
    on=None, release=None, abonnement=None, adjustment_reason=None,
    document_code=None, document_id=None, references=None, line_item=false,
    item_description=false, message_ref="1", document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_ordrsp(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    antwort_code: Option<&str>,
    antwort_ebd: Option<&str>,
    on: Option<&str>,
    release: Option<&str>,
    abonnement: Option<&str>,
    adjustment_reason: Option<&str>,
    document_code: Option<&str>,
    document_id: Option<&str>,
    references: Option<Vec<(String, String)>>,
    line_item: bool,
    item_description: bool,
    message_ref: &str,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Ordrsp, release, on, None)?;
    let mut b = edi_energy::builders::OrdrespBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .pruefidentifikator(pruefidentifikator)
        .message_ref(message_ref);
    match (antwort_code, antwort_ebd) {
        (Some(code), Some(ebd)) => b = b.adjustment(code, ebd),
        (Some(_), None) | (None, Some(_)) => {
            return Err(PyValueError::new_err(
                "an ORDRSP adjustment needs both antwort_code and antwort_ebd:                  DE 1082 names the Entscheidungsbaum the code belongs to, and the                  same numeric code lives in several trees",
            ));
        }
        (None, None) => {}
    }
    if let Some(a) = abonnement {
        b = b.abonnement(a);
    }
    if let Some(r) = adjustment_reason {
        b = b.adjustment_reason(r);
    }
    if let Some(c) = document_code
        .map(str::to_owned)
        .or_else(|| column_bgm_code(MessageType::Ordrsp, &rel, pruefidentifikator))
    {
        b = b.document_code(&c);
    }
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    for (q, v) in references.unwrap_or_default() {
        b = b.reference(q, v);
    }
    if line_item {
        b = b.line_item();
    }
    if item_description {
        b = b.item_description();
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("ORDRSP serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Ordrsp, &rel, pruefidentifikator)
}

/// Build an ORDERS — the WiM / ESA / Sperrung request.
///
/// The message an [`build_ordrsp`] answers, so the pair closes a round trip: a
/// test drives the request and feeds the counterparty's answer back. `location`
/// names the object the order concerns, `abonnement` (`IMD+7081`) the
/// subscription kind an ESA Wertebestellung orders, and `ausfuehrungsdatum` the
/// date a Sperrung or Entsperrung is to be carried out on.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, location=None, abonnement=None,
    ausfuehrungsdatum=None, on=None, release=None, document_code=None,
    document_id=None, references=None, item_description=None, message_ref="1",
    document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_orders(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    location: Option<&str>,
    abonnement: Option<&str>,
    ausfuehrungsdatum: Option<&str>,
    on: Option<&str>,
    release: Option<&str>,
    document_code: Option<&str>,
    document_id: Option<&str>,
    references: Option<Vec<(String, String)>>,
    item_description: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Orders, release, on, None)?;
    let mut b = edi_energy::builders::OrdersBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .pruefidentifikator(pruefidentifikator)
        .message_ref(message_ref);
    if let Some(id) = location {
        b = b.location(id);
    }
    if let Some(a) = abonnement {
        b = b.abonnement(a);
    }
    if let Some(d) = ausfuehrungsdatum {
        // `DTM+203` is a `303` process date; the ORDERS families built here
        // are Strom ones.
        b = b.ausfuehrungsdatum(prozess_303(d, mako_fristen::Sparte::Strom));
    }
    if let Some(c) = document_code
        .map(str::to_owned)
        .or_else(|| column_bgm_code(MessageType::Orders, &rel, pruefidentifikator))
    {
        b = b.document_code(&c);
    }
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    for (q, v) in references.unwrap_or_default() {
        b = b.reference(q, v);
    }
    if let Some(text) = item_description {
        b = b.item_description(text);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("ORDERS serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Orders, &rel, pruefidentifikator)
}

/// Build an IFTSTA — the WiM status message.
///
/// `SG15 STS` carries the status as a `(DE 9015 category, DE 4405 reason)` pair
/// — `("Z21", "105")` is „Bestellung / beendet" — and `SG14 CNI` the
/// Vorgangsnummer, which is Muss on a WiM status. `order_reference` is the
/// Belegnummer of the ORDERS the status refers to (`SG15 RFF+AGI`), which is
/// what correlates it: a LOC-less answer correlates by order reference.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, status=None, vorgangsnummer=None,
    order_reference=None, vertragsende=None, on=None, release=None,
    document_code=None, document_id=None, message_ref="1", document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_iftsta(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    status: Option<(String, String)>,
    vorgangsnummer: Option<&str>,
    order_reference: Option<&str>,
    vertragsende: Option<&str>,
    on: Option<&str>,
    release: Option<&str>,
    document_code: Option<&str>,
    document_id: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Iftsta, release, on, None)?;
    let mut b = edi_energy::builders::IftstaBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .pruefidentifikator(pruefidentifikator)
        .message_ref(message_ref);
    if let Some((category, reason)) = status {
        b = b.status(category, reason);
    }
    if let Some(n) = vorgangsnummer {
        b = b.vorgangsnummer(n);
    }
    if let Some(r) = order_reference {
        b = b.order_reference(r);
    }
    if let Some(d) = vertragsende {
        // `DTM+93` is a `303` process date; 21042 is MSB → ESA, a Strom role.
        b = b.vertragsende(prozess_303(d, mako_fristen::Sparte::Strom));
    }
    if let Some(c) = document_code
        .map(str::to_owned)
        .or_else(|| column_bgm_code(MessageType::Iftsta, &rel, pruefidentifikator))
    {
        b = b.document_code(&c);
    }
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("IFTSTA serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Iftsta, &rel, pruefidentifikator)
}

/// Build the QUOTES offer for an ESA request.
/// `bindungsfrist` is a duration in months (`monat`), weeks (`woche`) or days (`tag`).
/// `product` pairs the line qualifier (`Z67` backend or `Z68` gateway) with the Messprodukt code.
/// `price` supplies the article identifier, amount, PRI price type and unit.
/// `contact` supplies the name and communication channel in CTA and COM.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, location=None, bindungsfrist=None,
    product=None, price=None, obis=None, contact=None, on=None, release=None,
    document_code=None, document_id=None, references=None, currency=None,
    message_ref="1", document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_quotes(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    location: Option<&str>,
    bindungsfrist: Option<(String, String)>,
    product: Option<(String, String)>,
    price: Option<(String, String, String, String)>,
    obis: Option<Vec<String>>,
    contact: Option<(String, String)>,
    on: Option<&str>,
    release: Option<&str>,
    document_code: Option<&str>,
    document_id: Option<&str>,
    references: Option<Vec<(String, String)>>,
    currency: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    use edi_energy::builders::DauerEinheit;

    let rel = resolve_release(MessageType::Quotes, release, on, None)?;
    let mut b = edi_energy::builders::QuotesBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .pruefidentifikator(pruefidentifikator)
        .message_ref(message_ref);
    if let Some(id) = location {
        b = b.location(id);
    }
    if let Some((count, unit)) = bindungsfrist {
        let einheit = match unit.to_ascii_lowercase().as_str() {
            "monat" => DauerEinheit::Monat,
            "woche" => DauerEinheit::Woche,
            "tag" => DauerEinheit::Tag,
            other => {
                return Err(PyValueError::new_err(format!(
                    "bindungsfrist unit must be \"monat\", \"woche\" or \"tag\", \
                     got {other:?} — the AHB expects a duration, and a date there \
                     is read as no Bindungsfrist at all"
                )));
            }
        };
        b = b.bindungsfrist(count, einheit);
    }
    if let Some((line, product)) = product {
        b = b.product(line, product);
    }
    if let Some((article, value, kind, unit)) = price {
        b = b.artikel_id(article).preis(value, kind, unit);
    }
    for register in obis.unwrap_or_default() {
        b = b.obis_kennzahl(register);
    }
    if let Some((name, comm)) = contact {
        b = b.contact(name, comm);
    }
    if let Some(c) = document_code
        .map(str::to_owned)
        .or_else(|| column_bgm_code(MessageType::Quotes, &rel, pruefidentifikator))
    {
        b = b.document_code(&c);
    }
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    if let Some(c) = currency {
        b = b.currency(c);
    }
    for (q, v) in references.unwrap_or_default() {
        b = b.reference(q, v);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("QUOTES serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Quotes, &rel, pruefidentifikator)
}

/// A UTILTS Vorgang — the MSB's Antwort auf Berechnungsformel (25010): one
/// `antworten` entry `(code, zeitraum_id)` per Zeitraum of the formula, out of
/// `E_0218`; `referenz` is the 25001's Vorgangsnummer (`RFF+TN`), and
/// `freitext` the `FTX+ACB` an `A99` needs.
#[pyfunction]
#[pyo3(signature = (
    pruefidentifikator, sender, receiver, *, vorgangsnummer, referenz=None,
    antworten=None, freitext=None, on=None, release=None, document_id=None,
    message_ref="1", document_date=None
))]
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub fn build_utilts(
    pruefidentifikator: u32,
    sender: &str,
    receiver: &str,
    vorgangsnummer: &str,
    referenz: Option<&str>,
    antworten: Option<Vec<(String, u32)>>,
    freitext: Option<&str>,
    on: Option<&str>,
    release: Option<&str>,
    document_id: Option<&str>,
    message_ref: &str,
    document_date: Option<&str>,
) -> PyResult<Vec<u8>> {
    let rel = resolve_release(MessageType::Utilts, release, on, None)?;
    let mut vorgang = edi_energy::builders::UtiltsVorgang::new(vorgangsnummer, pruefidentifikator);
    for (code, zeitraum) in antworten.unwrap_or_default() {
        vorgang = vorgang.antwort(code, zeitraum);
    }
    if let Some(text) = freitext {
        vorgang = vorgang.antwort_freitext(text);
    }
    if let Some(r) = referenz {
        vorgang = vorgang.ref_transaction(r);
    }
    let mut b = edi_energy::builders::UtiltsBuilder::new(rel.clone())
        .sender(sender)
        .receiver(receiver)
        .message_ref(message_ref)
        .add_vorgang(vorgang);
    if let Some(id) = document_id {
        b = b.document_id(id);
    }
    if let Some(d) = document_date_for(document_date, on)? {
        b = b.document_date(d);
    }
    let bytes = b
        .serialize()
        .map_err(|e| PyRuntimeError::new_err(format!("UTILTS serialize failed: {e}")))?;
    complete_to_column(bytes, MessageType::Utilts, &rel, pruefidentifikator)
}

/// The smallest message an AHB column admits, for any message type the build
/// carries — `UNH` … `UNT`, wrap it with `build_interchange`.
///
/// Every value the profile does not fix is synthetic, so this is test traffic
/// of the right shape and never a business statement. Without a
/// `pruefidentifikator` the first column is taken, which is how APERAK and
/// CONTRL, published without one, are addressed.
#[pyfunction]
#[pyo3(signature = (message_type, sender, receiver, *, on=None, release=None, pruefidentifikator=None, sparte=None, message_ref="1"))]
#[expect(
    clippy::too_many_arguments,
    reason = "keyword arguments of a Python builder"
)]
pub fn build_skeleton(
    message_type: &str,
    sender: &str,
    receiver: &str,
    on: Option<&str>,
    release: Option<&str>,
    pruefidentifikator: Option<u32>,
    sparte: Option<&str>,
    message_ref: &str,
) -> PyResult<Vec<u8>> {
    let mt = crate::pids::message_type_from_str(message_type)?;
    let release = resolve_release(mt, release, on, sparte)?;
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| *p.release() == release)
        .ok_or_else(|| {
            PyValueError::new_err(format!("no {} profile {}", mt.as_str(), release.as_str()))
        })?;
    let column = match pruefidentifikator {
        Some(pid) => profile.anwendungsfall(pid),
        None => profile.ahb.anwendungsfaelle.first(),
    }
    .ok_or_else(|| {
        PyValueError::new_err(format!(
            "{} {} has no such column",
            mt.as_str(),
            release.as_str()
        ))
    })?;
    let parties = edi_energy::profile::SkeletonParties {
        sender: sender.to_owned(),
        receiver: receiver.to_owned(),
    };
    let mut segments = profile.skeleton(column, &parties);
    for (tag, element) in [("UNH", 0), ("UNT", 1)] {
        for segment in segments.iter_mut().filter(|s| s.tag == tag) {
            if let Some(value) = segment
                .elements
                .get_mut(element)
                .and_then(|e| e.components.get_mut(0))
            {
                value.0 = message_ref.to_owned().into();
            }
        }
    }
    ::edifact::segments_to_bytes(&segments)
        .map_err(|e| PyRuntimeError::new_err(format!("{} serialize failed: {e}", mt.as_str())))
}

/// Wrap one or more messages in a UNB/UNZ interchange envelope.
///
/// A message (`UNH`…`UNT`) is not sendable on its own — the wire unit a market
/// partner receives over AS4 is the interchange. The UNB qualifier after each
/// party ID is derived from the ID itself, so it cannot contradict it.
///
/// The UNB transmission timestamp is a parameter rather than a clock read, so
/// building stays deterministic: pass `on` (the send date, ISO 8601) and it is
/// rendered as `YYMMDD`, or `date`/`time` (`YYMMDD`/`HHMM`) to control both.
/// One of them is required — `000000:0000` parses to no date at all, and a
/// counterparty rejects an interchange it cannot date.
#[pyfunction]
#[pyo3(signature = (sender, receiver, dar, messages, *, on=None, date=None, time="0000"))]
pub fn build_interchange(
    sender: &str,
    receiver: &str,
    dar: &str,
    messages: Vec<Vec<u8>>,
    on: Option<&str>,
    date: Option<&str>,
    time: &str,
) -> PyResult<Vec<u8>> {
    if messages.is_empty() {
        return Err(PyValueError::new_err(
            "an interchange carries at least one message — UNZ+0 is not a thing a \
             counterparty accepts",
        ));
    }
    let date = match (date, on) {
        (Some(d), _) => d.to_owned(),
        (None, Some(iso)) => {
            let d = parse_date(iso)?;
            format!("{:02}{:02}{:02}", d.year() % 100, d.month() as u8, d.day())
        }
        (None, None) => {
            return Err(PyValueError::new_err(
                "pass either on= (the send date) or date= (YYMMDD) — an \
                 interchange with no transmission date is one a counterparty \
                 cannot process",
            ));
        }
    };
    let mut b = InterchangeBuilder::new(sender, receiver, dar).transmission(&date, time);
    for m in messages {
        b = b.message(m);
    }
    b.build()
        .map_err(|e| PyRuntimeError::new_err(format!("interchange build failed: {e}")))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(validate_edifact, m)?)?;
    m.add_function(wrap_pyfunction!(build_utilmd, m)?)?;
    m.add_function(wrap_pyfunction!(build_mscons, m)?)?;
    m.add_function(wrap_pyfunction!(build_aperak, m)?)?;
    m.add_function(wrap_pyfunction!(build_contrl, m)?)?;
    m.add_function(wrap_pyfunction!(build_aperak_for, m)?)?;
    m.add_function(wrap_pyfunction!(build_contrl_for, m)?)?;
    m.add_function(wrap_pyfunction!(build_answer, m)?)?;
    m.add_function(wrap_pyfunction!(build_remadv, m)?)?;
    m.add_function(wrap_pyfunction!(build_ordrsp, m)?)?;
    m.add_function(wrap_pyfunction!(build_orders, m)?)?;
    m.add_function(wrap_pyfunction!(build_iftsta, m)?)?;
    m.add_function(wrap_pyfunction!(build_quotes, m)?)?;
    m.add_function(wrap_pyfunction!(build_utilts, m)?)?;
    m.add_function(wrap_pyfunction!(build_interchange, m)?)?;
    m.add_function(wrap_pyfunction!(build_skeleton, m)?)?;
    m.add_class::<UtilmdTransaction>()?;
    m.add_class::<Vorgang>()?;
    m.add_class::<Positionsfehler>()?;
    m.add_class::<Finding>()?;
    m.add_class::<MessageReport>()?;
    m.add_class::<Envelope>()?;
    m.add_class::<ValidationReport>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unwrap without rendering the error.
    ///
    /// Displaying a `PyErr` acquires the GIL, and plain `cargo test` links this
    /// crate without `pyo3/extension-module` and starts no interpreter — so an
    /// `unwrap()` on `Err` aborts the process instead of failing the test. The
    /// message for any of these paths is asserted from the Python suite, which
    /// has an interpreter by construction.
    #[track_caller]
    fn ok<T>(r: PyResult<T>, what: &str) -> T {
        match r {
            Ok(v) => v,
            Err(_) => panic!("{what} returned Err — run `just test-makotest` for the message"),
        }
    }

    /// Messages are counted under the blob's own `UNA`: with `!` as the
    /// terminator both messages are seen, and a released one is data.
    #[test]
    fn messages_are_counted_under_the_blobs_una() {
        let custom = b"UNA:+.? !UNH+1+UTILMD:D:11A:UN:S2.1!BGM+E01!UNT+3+1!\
                       UNH+2+UTILMD:D:11A:UN:S2.1!BGM+E01!UNT+3+2!";
        assert_eq!(count_messages(custom), 2);
        let released = b"UNH+1+UTILMD:D:11A:UN:S2.1'FTX+ACB+++a?'UNH+2'UNT+3+1'";
        assert_eq!(count_messages(released), 1);
    }

    fn utilmd_55001() -> Vec<u8> {
        utilmd_55001_ref("MSG-1")
    }

    /// [`utilmd_55001`] with `UNH` reference `message_ref`: the messages of one
    /// interchange carry distinct references (ISO 9735).
    fn utilmd_55001_ref(message_ref: &str) -> Vec<u8> {
        let built = build_utilmd(
            55001,
            "4012345000023",
            "9900357000003",
            Some("2025-10-01"),
            None,
            None,
            message_ref,
            Some("20251101"),
            "E01",
            None,
            Some(vec![UtilmdTransaction {
                vorgangsnummer: "VORGANG-0001".into(),
                dates: vec![("92".into(), "20251101".into())],
                locations: vec![("malo".into(), "51238696012".into())],
                references: vec![("Z13".into(), "55001".into())],
                ..Default::default()
            }]),
        );
        ok(built, "build_utilmd")
    }

    /// The release must come from the date, so a build and the validation of
    /// its output cannot disagree about which profile applies.
    #[test]
    fn a_dated_build_validates_on_that_date() {
        let report = ok(
            validate_edifact(&utilmd_55001(), Some("2025-10-01")),
            "validate",
        );
        assert_eq!(report.messages.len(), 1);
        let m = &report.messages[0];
        assert_eq!(m.pruefidentifikator, Some(55001));
        assert_eq!(m.message_type.as_deref(), Some("UTILMD"));
        assert!(m.release.as_deref().is_some_and(|r| r.starts_with('S')));
        assert!(m.rules_applied, "55001 has real AHB rules");
    }

    /// Neither a release nor a date is not a defaultable situation.
    ///
    /// The error *text* is asserted from Python (`test_builders.py`) rather than
    /// here: rendering a `PyErr` needs a live interpreter, which plain
    /// `cargo test` deliberately does not link.
    #[test]
    fn building_without_a_release_or_a_date_is_refused() {
        assert!(
            build_utilmd(
                55001,
                "4012345000023",
                "9900357000003",
                None,
                None,
                None,
                "1",
                None,
                "E01",
                None,
                None,
            )
            .is_err()
        );
    }

    /// The envelope must be reported, and its qualifier derived from the ID —
    /// `4012…` is a GLN (14) and `99…` a BDEW code (500).
    #[test]
    fn the_envelope_is_reported_with_derived_qualifiers() {
        let wire = ok(
            build_interchange(
                "4012345000023",
                "9900357000003",
                "REF001",
                vec![utilmd_55001()],
                Some("2025-11-01"),
                None,
                "0915",
            ),
            "build_interchange",
        );
        let report = ok(validate_edifact(&wire, Some("2025-10-01")), "validate");
        let env = report.envelope.as_ref().expect("an interchange has one");
        assert_eq!(env.sender_qualifier, "14");
        assert_eq!(env.receiver_qualifier, "500");
        assert_eq!(env.control_ref, "REF001");
        assert_eq!(env.message_count, 1);
        assert!(env.is_structurally_valid);
    }

    /// A multi-message interchange must not answer a single-message question.
    #[test]
    fn multi_message_convenience_accessors_refuse_to_guess() {
        let wire = ok(
            build_interchange(
                "4012345000023",
                "9900357000003",
                "REF002",
                vec![utilmd_55001_ref("MSG-1"), utilmd_55001_ref("MSG-2")],
                Some("2025-11-01"),
                None,
                "0915",
            ),
            "build_interchange",
        );
        let report = ok(validate_edifact(&wire, Some("2025-10-01")), "validate");
        assert_eq!(report.messages.len(), 2);
        assert!(report.pruefidentifikator().is_err());
        assert_eq!(
            report.findings().len(),
            report
                .messages
                .iter()
                .map(|m| m.findings.len())
                .sum::<usize>()
        );
    }

    /// Both acknowledgement kinds must build and parse. They are different
    /// messages for different failures and a simulator has to pick correctly.
    #[test]
    fn both_acknowledgements_build_and_parse() {
        let aperak = ok(
            build_aperak(
                "9900357000003",
                "4012345000023",
                Some("2025-10-01"),
                None,
                Some("ACK-1"),
                Some("MSG-1"),
                Some("Z10"),
                Some("Marktlokation unbekannt"),
                "1",
                Some("20251101"),
                None,
            ),
            "build_aperak",
        );
        let text = String::from_utf8(aperak.clone()).unwrap();
        assert!(text.starts_with("UNH+1+APERAK"), "{text}");
        assert!(
            text.contains("BGM+313"),
            "an error APERAK is BGM+313: {text}"
        );
        assert!(text.contains("ERC+Z10"), "{text}");
        assert!(validate_edifact(&aperak, Some("2025-10-01")).is_ok());

        let contrl = ok(
            build_contrl(
                "9900357000003",
                "4012345000023",
                "REF001",
                Some("2026-02-02"),
                None,
                false,
                "1",
                None,
                None,
            ),
            "build_contrl",
        );
        assert!(
            String::from_utf8(contrl)
                .unwrap()
                .starts_with("UNH+1+CONTRL")
        );
    }

    /// The acknowledgement must correlate itself with what it acknowledges.
    #[test]
    fn an_acknowledgement_mirrors_the_message_it_answers() {
        let wire = ok(
            build_interchange(
                "4012345000023",
                "9900357000003",
                "REF009",
                vec![utilmd_55001()],
                Some("2026-02-02"),
                None,
                "0915",
            ),
            "build_interchange",
        );
        let aperak = ok(
            build_aperak_for(
                &wire,
                Some("2026-02-02"),
                None,
                Some("Z10"),
                None,
                None,
                "1",
                0,
                None,
            ),
            "build_aperak_for",
        );
        let text = String::from_utf8(aperak).unwrap();
        // The receiver of the UTILMD answers, so it is now the sender.
        assert!(text.contains("NAD+MS+9900357000003"), "{text}");
        assert!(text.contains("NAD+MR+4012345000023"), "{text}");
        assert!(
            text.contains("RFF+ACW:MSG-1"),
            "the acknowledged UNH ref: {text}"
        );
        assert!(text.contains("BGM+313"), "{text}");

        let contrl = ok(
            build_contrl_for(&wire, Some("2026-02-02"), None, false, "1"),
            "build_contrl_for",
        );
        let text = String::from_utf8(contrl).unwrap();
        assert!(text.contains("REF009"), "echoes the DAR: {text}");
    }

    /// The answer must correlate with the request: mirrored parties, the same
    /// IDE object under the qualifier the request used, and its references.
    #[test]
    fn the_business_answer_mirrors_the_request() {
        let wire = ok(
            build_interchange(
                "4012345000023",
                "9900357000003",
                "REF010",
                vec![utilmd_55001()],
                Some("2025-11-01"),
                None,
                "0915",
            ),
            "build_interchange",
        );
        let answer = ok(
            build_answer(
                &wire,
                55002,
                Some("2025-10-01"),
                None,
                "ANS-1",
                Some("20251102"),
                // Left unset so the answer echoes the request's DE 1001.
                None,
                Some("A10"),
                Some("E_0609"),
                Some(vec![("92".into(), "20261101".into())]),
                None,
                None,
                0,
            ),
            "build_answer",
        );
        let text = String::from_utf8(answer.clone()).unwrap();
        assert!(text.contains("BGM+E01+ANS-1"), "{text}");
        assert!(text.contains("RFF+Z13:55002"), "{text}");
        assert!(
            text.contains("NAD+MS+9900357000003"),
            "mirrored sender: {text}"
        );
        assert!(
            text.contains("IDE+24+VORGANG-0001"),
            "the request's Vorgangsnummer is echoed: {text}"
        );
        assert!(
            !text.contains("RFF+Z13:55001"),
            "the answer carries its own Prüfidentifikator, not the request's: {text}"
        );
        // `92` Beginn zum, not the Messperioden-Qualifier `163`.
        // 01.11.2026 00:00 MEZ is 31.10.2026 23:00 UTC.
        assert!(text.contains("DTM+92:202610312300?+00:303"), "{text}");
        // Every Antwortnachricht carries its EBD Antwortcode — AHB Muss.
        assert!(text.contains("STS+E01++A10:E_0609"), "{text}");

        let report = ok(validate_edifact(&answer, Some("2025-10-01")), "validate");
        assert_eq!(report.messages[0].pruefidentifikator, Some(55002));
    }

    /// An unparseable input is an exception, not a report full of findings —
    /// there is nothing to report findings *about*.
    #[test]
    fn unparseable_input_raises() {
        assert!(validate_edifact(b"this is not EDIFACT", Some("2025-10-01")).is_err());
    }
}
