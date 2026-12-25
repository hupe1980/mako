//! EDIFACT wire-format renderer for domain-intent outbox payloads.
//!
//! Converts `OutboxMessage.payload` (domain-intent JSON) → BDEW-conformant
//! EDIFACT wire bytes using the `edi-energy` builder infrastructure.
//!
//! # Design
//!
//! Each domain workflow enqueues a [`PendingOutbox`] with:
//! - `message_type`:  EDIFACT type code (e.g. `"UTILMD"`, `"APERAK"`)
//! - `recipient`:     trading-partner MP-ID
//! - `payload`:       domain-intent JSON (sender/receiver MP-IDs, process dates, …)
//!
//! This module maps those JSON fields to the appropriate `edi-energy` builder
//! and serialises the result to wire bytes. The BDEW release is resolved from
//! the global [`ReleaseRegistry`] by `release_for`: the release of the
//! message's process, or today's for an APERAK, a CONTRL and a message no
//! process owns.
//!
//! ## Renderable message types
//!
//! | Type   | Payload fields consumed                                            |
//! |--------|--------------------------------------------------------------------|
//! | UTILMD | `pid`, `sender`, `receiver`, `malo`, `process_date` (`document_date` and `message_ref` are engine-derived when absent) |
//! | APERAK | [`mako_engine::payload::AperakPayload`] — typed |
//! | CONTRL | `sender`, `receiver`, `interchange_ref`, `accepted`, `message_ref` |
//! | ORDERS | `pid`, `orders_ref` (sender = `tenant_party_id`, receiver = `msg.recipient`); ESA 17007/17008 additionally `korrelation_ref`, `abonnement`, `ausfuehrungsdatum` |
//! | REQOTE | `pid`, `sender`, `receiver`, `message_ref`; ESA 35003 additionally `location`, `messprodukt`, `wunschtermin`, `smgw` |
//! | ORDCHG | `pid`, `sender`, `receiver`, `korrelation_ref` |
//! | ORDRSP | `pid` (ESA 19011–19014), `sender`, `receiver`, `korrelation_ref`, `abonnement`, `antwort_code`, `antwort_codeliste`, `document_id`, `document_date`, `message_ref` |
//! | QUOTES | `pid` (ESA 15003), `sender`, `receiver`, `korrelation_ref`, `bindungsfrist_tage`, `fruehester_start`, `messprodukt`, `artikel_ids`, `preise`, `document_id`, `document_date`, `message_ref` |
//! | INVOIC / COMDIS | `nachricht` (the message, built and validated at the command), `sender`, `receiver` |
//! | REMADV | `sender`, `receiver`, `document_id`, `document_code`, `document_date`, `message_ref` |
//! | IFTSTA | `pid` (WiM 21042), `sender`, `receiver`, `sts_code`, `korrelation_ref`, `beendigung_zum`, `document_id`, `document_date`, `message_ref` |
//! | ALOCAT / NOMINT / NOMRES / SSQNOT | `pid`, `validity_period`, `positions` (DVGW; see `dvgw.rs`) — `document`, `sender`, `receiver`, `clearingnummer`, `original_nomination`, `document_number`, `message_ref` optional |
//!
//! ## What a payload cannot supply is refused
//!
//! A payload short of a field the column makes Muss — meter readings on an
//! MSCONS, the positions of a NOMINT — is a [`RenderError::MissingField`] (or
//! a [`RenderError::BuilderError`] when the built message fails its profile),
//! and the outbox worker dead-letters the entry instead of transmitting a
//! non-conformant message over AS4.
//!
//! [`PendingOutbox`]: mako_engine::outbox::PendingOutbox
//! [`ReleaseRegistry`]: edi_energy::ReleaseRegistry

use edi_energy::{
    MessageType, Pruefidentifikator, Release, ReleaseRegistry, ReleaseTrack, builders,
};
use mako_engine::outbox::OutboxMessage;

use crate::party_registry::MpIdRegistry;

// ── Error type ────────────────────────────────────────────────────────────────

/// Error returned by [`render_to_wire_bytes`].
#[derive(Debug)]
pub enum RenderError {
    /// The payload carries only domain intent without the business data required
    /// to construct a conformant EDIFACT message (e.g. MSCONS without meter
    /// readings). The AS4 sender should fall back to the JSON blob and log a
    /// structured `warn!`.
    InsufficientPayload {
        message_type: Box<str>,
        detail: Box<str>,
    },
    /// The payload JSON is missing a required field.
    MissingField {
        message_type: Box<str>,
        field: Box<str>,
    },
    /// No BDEW profile is registered for this message type on the date
    /// `release_for` renders it under.
    NoActiveProfile { message_type: Box<str> },
    /// The `edi-energy` builder returned a serialization error.
    BuilderError(String),
    /// The message should be silently suppressed — no wire EDIFACT should be sent.
    ///
    /// Used for Gas positive APERAKs: per APERAK AHB 1.1 Kap. 2.3, silence = acceptance
    /// for Gas processes. The domain outbox entry exists for ERP webhook delivery,
    /// but no wire EDIFACT is emitted over AS4.
    Suppressed { reason: Box<str> },
    /// No row of the Anwendungsübersicht der Prüfidentifikatoren lets the
    /// sending role send this PID: the counterparty could not place it.
    SenderRole { pid: u32, rolle: &'static str },
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::InsufficientPayload {
                message_type,
                detail,
            } => write!(
                f,
                "EDIFACT render [{message_type}]: insufficient payload for wire serialization — {detail}"
            ),
            RenderError::MissingField {
                message_type,
                field,
            } => write!(
                f,
                "EDIFACT render [{message_type}]: payload missing required field \"{field}\""
            ),
            RenderError::SenderRole { pid, rolle } => write!(
                f,
                "EDIFACT render: the Anwendungsübersicht der Prüfidentifikatoren lets no {rolle} send PID {pid}"
            ),
            RenderError::NoActiveProfile { message_type } => write!(
                f,
                "EDIFACT render [{message_type}]: no BDEW profile registered for the release it is rendered under"
            ),
            RenderError::BuilderError(e) => write!(f, "EDIFACT render: builder error: {e}"),
            RenderError::Suppressed { reason } => {
                write!(f, "EDIFACT render: suppressed — {reason}")
            }
        }
    }
}

impl std::error::Error for RenderError {}

/// Read an outbox payload as the typed struct its producer wrote.
///
/// A missing field is reported by name ([`RenderError::MissingField`]); any
/// other shape mismatch is [`RenderError::InsufficientPayload`].
pub(crate) fn typed_payload<P: mako_engine::payload::OutboundPayload>(
    p: &serde_json::Value,
) -> Result<P, RenderError> {
    P::from_payload(p).map_err(|e| {
        let text = e.to_string();
        match text
            .strip_prefix("missing field `")
            .and_then(|rest| rest.split_once('`'))
        {
            Some((field, _)) => RenderError::MissingField {
                message_type: P::MESSAGE_TYPE.into(),
                field: field.into(),
            },
            None => RenderError::InsufficientPayload {
                message_type: P::MESSAGE_TYPE.into(),
                detail: text.into(),
            },
        }
    })
}

/// Returns `true` when the render error is due to a missing business-data
/// payload (intent-only) rather than a schema or registry problem.
///
/// The AS4 sender uses this to decide whether to fall back to JSON.
pub fn is_insufficient_payload(err: &RenderError) -> bool {
    matches!(err, RenderError::InsufficientPayload { .. })
}

/// Returns `true` when the message should be suppressed — no wire EDIFACT sent.
///
/// Used for Gas positive APERAKs (silence = acceptance per APERAK AHB 1.1 Kap. 2.3).
/// The AS4 sender acknowledges the outbox entry without transmitting.
/// The ERP webhook sender delivers the domain JSON payload instead.
pub fn is_suppressed(err: &RenderError) -> bool {
    matches!(err, RenderError::Suppressed { .. })
}

// ── Public entry point ────────────────────────────────────────────────────────

/// Render a domain-intent [`OutboxMessage`] to BDEW-conformant EDIFACT wire bytes.
///
/// `registry` provides the operator's own MP-ID(s). The sender is the
/// payload's; for ORDERS the PID's sending Marktrolle stands in; otherwise only
/// a single-party deployment's MP-ID does (`sender_of`).
///
/// # Errors
///
/// - [`RenderError::InsufficientPayload`] — the payload is intent-only
///   (a message type with no renderer); the caller should fall back to JSON.
/// - [`RenderError::MissingField`] — a required JSON field is absent.
/// - [`RenderError::NoActiveProfile`] — no profile active on today's date.
/// - [`RenderError::BuilderError`] — the `edi-energy` builder failed.
/// - [`RenderError::SenderRole`] — the sending party's role may not send the
///   message's PID (Anwendungsübersicht der Prüfidentifikatoren, Tabelle 1).
pub fn render_to_wire_bytes(
    msg: &OutboxMessage,
    registry: &MpIdRegistry,
) -> Result<RenderedInterchange, RenderError> {
    let rendered = render_message(msg, registry)?;
    if let (Some(pid), Some(rolle)) = (
        senderrolle::pid_of(&rendered.bytes),
        registry.ahb_rolle(&rendered.sender_mp_id),
    ) && senderrolle::darf_senden(pid, rolle) == Some(false)
    {
        return Err(RenderError::SenderRole { pid, rolle });
    }
    Ok(rendered)
}

fn render_message(
    msg: &OutboxMessage,
    registry: &MpIdRegistry,
) -> Result<RenderedInterchange, RenderError> {
    let p = &msg.payload;
    match msg.message_type.as_ref() {
        "UTILMD" => render_utilmd(p, msg),
        "UTILTS" => render_utilts(p, msg, registry),
        "APERAK" => render_aperak(p, msg),
        "CONTRL" => render_contrl(p, msg),
        "REQOTE" if p.get("nachricht").is_some() => render_validated_message(p, msg, registry),
        "REQOTE" => render_reqote(p, msg, registry),
        "ORDERS" if p.get("nachricht").is_some() => render_validated_message(p, msg, registry),
        "ORDERS" => render_orders(p, msg, registry),
        "ORDCHG" => render_ordchg(p, msg, registry),
        "ORDRSP" => render_ordrsp(p, msg, registry),
        "QUOTES" if p.get("nachricht").is_some() => render_validated_message(p, msg, registry),
        "QUOTES" => render_quotes(p, msg, registry),
        "INVOIC" | "COMDIS" => render_validated_message(p, msg, registry),
        "REMADV" => render_remadv(p, msg, registry),
        "MSCONS" if p.get("nachricht").is_some() => render_validated_message(p, msg, registry),
        "MSCONS" => render_mscons(p, msg, registry),
        "IFTSTA" if p.get("nachricht").is_some() => render_validated_message(p, msg, registry),
        "IFTSTA" => render_iftsta(p, msg, registry),
        "INSRPT" => render_validated_message(p, msg, registry),
        "ALOCAT" => render_dvgw("ALOCAT", p, msg, registry),
        "NOMINT" => render_dvgw("NOMINT", p, msg, registry),
        "NOMRES" => render_dvgw("NOMRES", p, msg, registry),
        "SSQNOT" => render_dvgw("SSQNOT", p, msg, registry),
        other => Err(intent_only(other)),
    }
}

// ── Übertragungsdatei envelope ────────────────────────────────────────────────

/// A rendered EDIFACT Übertragungsdatei — the full `UNB…UNZ` interchange —
/// with the envelope identities the transport layer needs.
///
/// Allgemeine Festlegungen 6.1d, Kap. 2: every EDIFACT Übertragungsdatei
/// carries the UNB segment at interchange level, and the MP-IDs used in UNB
/// and NAD for sender and receiver must be identical. The envelope is built
/// here, from the *same* sender/receiver values the message body's `NAD+MS` /
/// `NAD+MR` were built from, so the identity equality holds by construction.
#[derive(Debug)]
pub struct RenderedInterchange {
    /// The complete wire bytes: `UNB … UNH … UNT … UNZ`.
    pub bytes: Vec<u8>,
    /// UNB DE0004 — identical to the message's `NAD+MS` MP-ID.
    pub sender_mp_id: Box<str>,
    /// UNB DE0010 — identical to the message's `NAD+MR` MP-ID.
    pub receiver_mp_id: Box<str>,
    /// UNB DE0020 Datenaustauschreferenz — repeated in UNZ DE0036 and used
    /// as the DAR component of the Kap. 2.12 Content-Disposition filename.
    /// Derived from the outbox message id, so retries reuse the same DAR.
    pub dar: Box<str>,
}

/// The UNB DE0020 / UNZ DE0036 Datenaustauschreferenz for an outbox message.
///
/// First 14 uppercase hex chars of the outbox message UUID: unique per
/// message, stable across delivery retries, and within the UNOC character
/// set and the `an..14` length bound of DE0020.
fn dar_for(msg: &OutboxMessage) -> String {
    msg.message_id
        .to_string()
        .replace('-', "")
        .to_uppercase()
        .chars()
        .take(14)
        .collect()
}

/// Whether the column of `pid` in the profile of `release` lists data
/// element `de` of a `tag` place — what decides whether a renderer may fill
/// it (a data element the column does not list is not to be sent). An
/// unknown profile or column answers `true` and leaves the decision to the
/// receiver's validation.
pub(super) fn column_lists(
    mt: MessageType,
    release: &edi_energy::Release,
    pid: u32,
    tag: &str,
    de: &str,
) -> bool {
    column_lists_place(mt, release, pid, tag, None, de)
}

/// How many occurrences of data element `de` the column of `pid` marks at the
/// `tag` place selected by `first_code` — `NAD+Z09` lists one `3036` on a
/// 55001 (the whole name in one component) and several where the AHB asks
/// for Nachname and Vorname apart.
pub(super) fn column_occurrences(
    mt: MessageType,
    release: &edi_energy::Release,
    pid: u32,
    tag: &str,
    first_code: Option<&str>,
    de: &str,
) -> u8 {
    let Some(profile) = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| p.release() == release)
    else {
        return 0;
    };
    let Some(af) = profile.anwendungsfall(pid) else {
        return 0;
    };
    profile
        .structure
        .layouts
        .iter()
        .filter(|l| l.tag == tag)
        .filter(|l| {
            first_code.is_none_or(|code| {
                l.leaves()
                    .next()
                    .is_some_and(|(_, _, e)| e.codes.iter().any(|c| c.code == code))
            })
        })
        .flat_map(|l| af.element_rules(&l.nr).filter(|r| r.de == de))
        .map(|r| r.occurrence + 1)
        .max()
        .unwrap_or(0)
}

/// [`column_lists`] narrowed to the `tag` place whose leading qualifier
/// admits `first_code` (`STS+Z40`, `SEQ+Z75`); `None` means any place.
pub(super) fn column_lists_place(
    mt: MessageType,
    release: &edi_energy::Release,
    pid: u32,
    tag: &str,
    first_code: Option<&str>,
    de: &str,
) -> bool {
    let Ok(code) = edi_energy::Pruefidentifikator::new(pid) else {
        return true;
    };
    let Some(profile) = edi_energy::ReleaseRegistry::global()
        .profiles_for(mt)
        .find(|p| p.release() == release)
    else {
        return true;
    };
    let Some(af) = profile.anwendungsfall(code.as_u32()) else {
        return true;
    };
    profile
        .structure
        .layouts
        .iter()
        .filter(|l| l.tag == tag)
        .filter(|l| {
            first_code.is_none_or(|code| {
                l.leaves()
                    .next()
                    .is_some_and(|(_, _, e)| e.codes.iter().any(|c| c.code == code))
            })
        })
        .any(|l| af.element_rules(&l.nr).any(|r| r.de == de))
}

/// Wrap rendered message bytes in the `UNB…UNZ` interchange envelope.
///
/// The builders emit one message (`UNH…UNT`); the regulated wire format is
/// the Übertragungsdatei, which carries exactly this envelope around it.
/// Written through `edifact::Writer::write_composites`, so component
/// boundaries are structural and the values are escaped for the wire.
fn finish_interchange(
    serialized: Result<Vec<u8>, edi_energy::Error>,
    sender: &str,
    receiver: &str,
    msg: &OutboxMessage,
) -> Result<RenderedInterchange, RenderError> {
    finish_interchange_with_app_ref(serialized, sender, receiver, msg, None)
}

/// [`finish_interchange`] that also sets the UNB **Anwendungsreferenz**
/// (DE 0026), where the AHB fixes one — `TL` on the MSCONS Werte-nach-Typ-2
/// interchange (MSCONS AHB 3.2 Kap. 11.2).
fn finish_interchange_with_app_ref(
    serialized: Result<Vec<u8>, edi_energy::Error>,
    sender: &str,
    receiver: &str,
    msg: &OutboxMessage,
    application_reference: Option<&str>,
) -> Result<RenderedInterchange, RenderError> {
    let message = serialized.map_err(|e| RenderError::BuilderError(e.to_string()))?;
    let dar = dar_for(msg);
    // A retransmission of this DAR carries the original interchange preparation time.
    let prepared = msg.created_at.to_offset(time::UtcOffset::UTC);
    let date = format!(
        "{:02}{:02}{:02}",
        prepared.year() % 100,
        prepared.month() as u8,
        prepared.day()
    );
    let hhmm = format!("{:02}{:02}", prepared.hour(), prepared.minute());

    let mut interchange = edi_energy::builders::InterchangeBuilder::new(sender, receiver, &dar)
        .transmission(&date, &hhmm);
    if let Some(app_ref) = application_reference {
        interchange = interchange.application_reference(app_ref);
    }
    let bytes = interchange
        .message(message)
        .build()
        .map_err(|e| RenderError::BuilderError(e.to_string()))?;

    Ok(RenderedInterchange {
        bytes,
        sender_mp_id: sender.into(),
        receiver_mp_id: receiver.into(),
        dar: dar.into(),
    })
}

// ── Per-message-type renderer submodules ─────────────────────────────────────

mod aperak;
mod contrl;
mod dvgw;

/// The sender of an outbound message: the payload's, or the deployment's only
/// MP-ID.
///
/// A deployment with several `[[party]]` entries has one per Marktrolle
/// (Allgemeine Festlegungen 6.1d Kap. 2.13), so a payload without its sender
/// is refused rather than sent under another role's code.
///
/// # Errors
///
/// [`RenderError::MissingField`] `sender` when the payload names none and the
/// deployment has more than one MP-ID.
pub(super) fn sender_of<'a>(
    explicit: Option<&'a str>,
    registry: &'a MpIdRegistry,
    message_type: &str,
) -> Result<&'a str, RenderError> {
    explicit
        .filter(|s| !s.trim().is_empty())
        .or_else(|| registry.sole_mp_id())
        .ok_or_else(|| RenderError::MissingField {
            message_type: message_type.into(),
            field: "sender".into(),
        })
}

#[cfg(test)]
mod gas_aenderung_antwort_tests;
mod iftsta;
mod invoic;
mod mscons;
mod orders;
mod senderrolle;
mod utilmd;
mod utilts;
#[cfg(test)]
mod wim_answer_columns_tests;
#[cfg(test)]
mod wim_geraetewechsel_antwort_tests;

use aperak::*;
use contrl::*;
use dvgw::*;
use iftsta::*;
use invoic::*;
use mscons::*;
use orders::*;
#[cfg(test)]
pub(crate) use utilmd::utilmd_ahb_findings;
use utilmd::*;
pub(crate) use utilmd::{column_fixed_codeliste, utilmd_gate_check};
use utilts::*;
// ── Helpers ───────────────────────────────────────────────────────────────────

/// The exact interchange, edition date and findings of a pre-send validation.
pub(crate) struct GateCheck {
    pub(crate) bytes: Vec<u8>,
    pub(crate) profile_date: time::Date,
    pub(crate) findings: Vec<edifact::ValidationIssue>,
}

/// Profile date shared by rendering and sender validation, including editions with identical UNH release codes.
pub(crate) fn outbound_profile_date(msg: &OutboxMessage, send_date: time::Date) -> time::Date {
    if matches!(msg.message_type.as_ref(), "APERAK" | "CONTRL") {
        return send_date;
    }
    msg.format_version
        .as_ref()
        .and_then(mako_engine::version::FormatVersion::date)
        .unwrap_or(send_date)
}

/// Resolve the process edition, or the current edition for an interchange acknowledgement.
fn release_for(
    msg: &OutboxMessage,
    message_type: MessageType,
    track: ReleaseTrack,
) -> Result<Release, RenderError> {
    let date = outbound_profile_date(msg, mako_fristen::heute());
    ReleaseRegistry::global()
        .profile_for_date_and_track(message_type, date, track)
        .map(|p| p.release().clone())
        .ok_or_else(|| RenderError::NoActiveProfile {
            message_type: message_type.as_str().into(),
        })
}

/// Return a `RenderError::InsufficientPayload` for a message type with no
/// dedicated renderer.
fn intent_only(message_type: &str) -> RenderError {
    let detail: Box<str> = format!(
        "wire-format rendering for '{message_type}' is not implemented. \
         Add a render_{} function to edifact_renderer.rs.",
        message_type.to_ascii_lowercase()
    )
    .into();
    RenderError::InsufficientPayload {
        message_type: message_type.into(),
        detail,
    }
}

/// Require a string field from the payload, returning a `MissingField` error.
fn require_str<'a>(
    p: &'a serde_json::Value,
    message_type: &'static str,
    field: &'static str,
) -> Result<&'a str, RenderError> {
    p.get(field)
        .and_then(|v| v.as_str())
        .ok_or_else(|| RenderError::MissingField {
            message_type: message_type.into(),
            field: field.into(),
        })
}

/// Require a `u32` field from the payload, returning a `MissingField` error.
///
/// A number that does not fit is refused rather than narrowed: `as u32` wraps,
/// and every `u32` in a payload here is a wire value — a Prüfidentifikator, a
/// count — so a wrapped one is written to the counterparty as a different value
/// than the caller stated.
fn require_u32(
    p: &serde_json::Value,
    message_type: &'static str,
    field: &'static str,
) -> Result<u32, RenderError> {
    p.get(field)
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| RenderError::MissingField {
            message_type: message_type.into(),
            field: field.into(),
        })
}

/// A stated, non-empty text field.
fn text(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// A stated, non-empty text field, or the [`RenderError::MissingField`] naming
/// it.
fn required<'a>(
    v: &'a Option<String>,
    message_type: &'static str,
    field: &'static str,
) -> Result<&'a str, RenderError> {
    text(v).ok_or_else(|| RenderError::MissingField {
        message_type: message_type.into(),
        field: field.into(),
    })
}

/// Check a typed payload's optional `pid` is a five-digit Prüfidentifikator.
///
/// `None` when the payload states none. A number outside
/// [`edi_energy::Pruefidentifikator`]'s `10000..=99999` is refused rather than
/// defaulted, which would put a Prüfidentifikator on the wire that the caller
/// did not state.
fn checked_pid(pid: Option<u32>, message_type: &'static str) -> Result<Option<u32>, RenderError> {
    match pid {
        Some(n) if edi_energy::Pruefidentifikator::new(n).is_err() => {
            Err(RenderError::BuilderError(format!(
                "[{message_type}] {n} is not a Prüfidentifikator (10000..=99999)"
            )))
        }
        other => Ok(other),
    }
}

/// Normalise a date string: accepts both ISO-8601 (`2026-01-01`) and
/// YYYYMMDD (`20260101`). Strips dashes and returns the 8-digit form.
///
/// Only for a DTM whose DE 2379 is a **date** format (`102`). A `303` place
/// takes [`prozessdatum_303`] or [`dokumentdatum_303`].
fn normalise_date(date: &str) -> String {
    date.replace('-', "")
}

/// What a payload date field holds: a German calendar date, or a `303`
/// instant a producer already converted.
enum Datumsangabe {
    Tag(time::Date),
    Zeitpunkt(time::OffsetDateTime),
}

/// Read a payload date: `YYYYMMDD`, `YYYY-MM-DD`, an RFC 3339 value (its date
/// part), or a `CCYYMMDDHHMM` UTC instant with or without `+00`.
fn datumsangabe(value: &str) -> Option<Datumsangabe> {
    let value = value.trim();
    let digits: String = value
        .split('T')
        .next()
        .unwrap_or(value)
        .chars()
        .filter(|c| *c != '-')
        .collect();
    let stamp = digits
        .strip_suffix("?+00")
        .or_else(|| digits.strip_suffix("+00"))
        .unwrap_or(&digits);
    if !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day = |d: &str| {
        time::Date::from_calendar_date(
            d[0..4].parse().ok()?,
            time::Month::try_from(d[4..6].parse::<u8>().ok()?).ok()?,
            d[6..8].parse().ok()?,
        )
        .ok()
    };
    match stamp.len() {
        8 if stamp == digits => day(stamp).map(Datumsangabe::Tag),
        12 => {
            let t =
                time::Time::from_hms(stamp[8..10].parse().ok()?, stamp[10..12].parse().ok()?, 0)
                    .ok()?;
            Some(Datumsangabe::Zeitpunkt(
                day(stamp)?.with_time(t).assume_utc(),
            ))
        }
        _ => None,
    }
}

/// `CCYYMMDDHHMM` of a UTC instant — the `303` value without its `+00`, which
/// the builder appends.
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

/// A **process date** for a `303` DTM — the UTC instant at which the German
/// day begins in `sparte`.
///
/// Allgemeine Festlegungen V6.1d Kap. 3.1 (S. 28–29): every point in time a
/// process names is gesetzliche deutsche Zeit, the message carries it in UTC,
/// and a spartenspezifische prozessuale Zeitangabe in format `303` admits only
/// `2300`/`2200` in Strom (00:00 MEZ/MESZ) and `0500`/`0400` in Gas (06:00).
/// A Strom Lieferbeginn on 01.01.2027 is therefore `202612312300`. A payload
/// date is converted with [`mako_fristen::tagesbeginn_utc`]; a payload
/// instant must already be such a beginning ([`mako_fristen::tag_des_beginns`])
/// and is refused otherwise — never rounded.
fn prozessdatum_303(
    message_type: &str,
    field: &str,
    value: &str,
    sparte: mako_fristen::Sparte,
) -> Result<String, RenderError> {
    let refuse = |why: String| RenderError::InsufficientPayload {
        message_type: message_type.into(),
        detail: format!("{field} {value:?}: {why}").into(),
    };
    match datumsangabe(value) {
        Some(Datumsangabe::Tag(day)) => {
            Ok(ccyymmddhhmm(mako_fristen::tagesbeginn_utc(day, sparte)))
        }
        Some(Datumsangabe::Zeitpunkt(instant)) => mako_fristen::tag_des_beginns(instant, sparte)
            .map(|_| ccyymmddhhmm(instant))
            .map_err(|e| refuse(e.to_string())),
        None => Err(refuse(
            "not a date (YYYYMMDD / YYYY-MM-DD) or a CCYYMMDDHHMM UTC instant".to_owned(),
        )),
    }
}

/// A **document date** (`DTM+137`) for a `303` DTM: an instant goes out as
/// itself; a calendar date becomes the instant that German day begins
/// (00:00 Europe/Berlin) — never UTC midnight, which is that day's 01:00 or
/// 02:00, or the previous day's evening in UTC terms read back.
fn dokumentdatum_303(message_type: &str, value: &str) -> Result<String, RenderError> {
    match datumsangabe(value) {
        Some(Datumsangabe::Tag(day)) => Ok(ccyymmddhhmm(mako_fristen::berlin_midnight(day))),
        Some(Datumsangabe::Zeitpunkt(instant)) => Ok(ccyymmddhhmm(instant)),
        None => Err(RenderError::InsufficientPayload {
            message_type: message_type.into(),
            detail: format!(
                "document_date {value:?}: not a date (YYYYMMDD / YYYY-MM-DD) or a \
                 CCYYMMDDHHMM UTC instant"
            )
            .into(),
        }),
    }
}

/// Truncate a UUID string to a valid EDIFACT UNH message reference (max 14 chars).
///
/// Strips hyphens and takes the first 14 hex characters.
/// Normalise an arbitrary reference string into a wire-safe EDIFACT UNH message
/// reference (DE 0062 is `an..14`): keep only alphanumerics, truncate to 14.
///
/// The function is idempotent, so a caller that registers a process under
/// `msg_ref_from_uuid(raw)` gets the exact reference the renderer later emits on
/// the wire — which the ESA↔MSB order-reference correlation relies on.
pub(crate) fn msg_ref_from_uuid(uuid_str: &str) -> String {
    uuid_str
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(14)
        .collect()
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// Hold a rendered interchange to the pre-send gate's own question: an AHB
/// column applied, and no finding bars sending. An errors-only check passes a
/// Formatbedingung the gate refuses.
#[cfg(test)]
#[track_caller]
pub(crate) fn assert_sendable(wire: &str) {
    let refused = sending_refusals(wire);
    assert!(refused.is_empty(), "the gate refuses: {refused:#?}\n{wire}");
}

/// What the pre-send gate refuses in `wire`, judged on today's date.
#[cfg(test)]
pub(crate) fn sending_refusals(wire: &str) -> Vec<String> {
    let bytes: Vec<u8> = wire.chars().map(|c| c as u8).collect();
    let report = edi_energy::EdiEnergyMessage::validate_on_date(
        &edi_energy::parse(&bytes).expect("the interchange parses back"),
        mako_fristen::heute(),
    )
    .expect("a profile is registered");
    let mut refused: Vec<String> = report
        .sending_refusals()
        .map(|i| format!("{:?}: {}", i.rule_id(), i.message))
        .collect();
    if !report.ahb_rules_applied() {
        refused.push("no AHB column applied".to_owned());
    }
    refused
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PartyConfig;

    /// Rendering and sender validation must select the same profile edition.
    #[test]
    fn only_release_for_picks_a_release() {
        for (file, text) in [
            ("aperak.rs", include_str!("aperak.rs")),
            ("contrl.rs", include_str!("contrl.rs")),
            ("dvgw.rs", include_str!("dvgw.rs")),
            ("iftsta.rs", include_str!("iftsta.rs")),
            ("invoic.rs", include_str!("invoic.rs")),
            ("mscons.rs", include_str!("mscons.rs")),
            ("orders.rs", include_str!("orders.rs")),
            ("utilmd.rs", include_str!("utilmd.rs")),
        ] {
            for forbidden in ["profile_for_date", "active_release", "process_release"] {
                assert!(
                    !text.contains(forbidden),
                    "{file} picks its release with `{forbidden}` — use `release_for`"
                );
            }
            let clocks = text.matches("heute()").count();
            let gate = usize::from(file == "utilmd.rs");
            assert_eq!(
                clocks, gate,
                "{file} reads the clock outside the pre-send gate"
            );
        }
    }
    use crate::party_registry::MpIdRegistry;
    use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
    use mako_engine::outbox::OutboxMessage;

    #[test]
    fn an_invoic_keeps_its_process_ahb_when_the_wire_release_is_reused() {
        let sent = time::macros::date!(2026 - 10 - 01);
        let started = time::macros::date!(2026 - 04 - 01);
        for (kind, expected) in [("INVOIC", started), ("APERAK", sent), ("CONTRL", sent)] {
            let mut msg = fake_msg(kind, "9900000000003", serde_json::json!({}));
            msg.format_version = Some(mako_engine::version::FormatVersion::new("FV2026-04-01"));
            assert_eq!(outbound_profile_date(&msg, sent), expected);
        }
        let profile = |date| {
            ReleaseRegistry::global()
                .profile_for_date_and_track(MessageType::Invoic, date, ReleaseTrack::Short)
                .unwrap()
        };
        assert_eq!(profile(started).release(), profile(sent).release());
        assert_ne!(profile(started).ahb_version(), profile(sent).ahb_version());
    }

    pub(super) fn test_registry(mp_id: &str) -> MpIdRegistry {
        test_registry_as(mp_id, "NB")
    }

    /// A one-party registry whose party sends as `role`.
    pub(super) fn test_registry_as(mp_id: &str, role: &str) -> MpIdRegistry {
        let party = PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: vec![role.to_owned()],
            primary: true,
            agency: None,
            as4: None,
        };
        MpIdRegistry::from_config(&[party]).expect("test registry")
    }

    fn fake_msg(message_type: &str, recipient: &str, payload: serde_json::Value) -> OutboxMessage {
        OutboxMessage::new(
            StreamId::new("process/test"),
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

    /// **A refusal states why, in the counterparty's language.** The
    /// Kopf-`AJT` carries its `SG7 FTX+ABO` explanation (REMADV AHB `[548]`:
    /// „ergibt sich aus dem zugehörigen EBD") — invoicd's German
    /// Ablehnungsgrund — so the issuer reads what to correct, not only a code.
    #[test]
    fn a_refusal_carries_its_german_explanation_beside_the_code() {
        let msg = fake_msg(
            "REMADV",
            "9900357000004",
            serde_json::json!({
                "pid": 33_002,
                "sender": "9905550000005",
                "receiver": "9900357000004",
                "message_ref": "REMADV000002",
                "rechnungsbezug": {
                    "dokumentenart": "380",
                    "rechnungsnummer": "RE-2026-4712",
                    "faelliger_betrag": "16.60",
                    "ueberweisungsbetrag": "0",
                    "rechnungsdatum": "2026-04-01",
                },
                "antwort_codeliste": "E_0406",
                "antwort_code": "A70",
                "ablehnungsgrund": "Position 1 (Arbeitspreis): Einzelpreis 0,31200 EUR/kWh, das Preisblatt nennt 0,29800 EUR/kWh + Toleranz.",
            }),
        );
        let rendered =
            render_to_wire_bytes(&msg, &test_registry("9905550000005")).expect("REMADV renders");
        let wire = String::from_utf8_lossy(&rendered.bytes);
        assert!(
            wire.contains(
                "AJT+A70+E_0406'FTX+ABO+++Position 1 (Arbeitspreis)?: Einzelpreis 0,31200 EUR/kWh"
            ),
            "{wire}"
        );
        // The release character escapes every separator inside the text.
        assert!(wire.contains("0,29800 EUR/kWh ?+ Toleranz."), "{wire}");
    }

    /// **A REMADV names its Prüfidentifikator and the invoice it answers.**
    ///
    /// `RFF+Z13` and the whole `SG5` block (`DOC`, `MOA+9`, `MOA+12`,
    /// `DTM+137`) plus `SG4 CUX` are Muss on every use case REMADV AHB 1.0a
    /// publishes. Without the first, the answer routes to no process on the
    /// other side; without the second, it answers nothing.
    #[test]
    fn a_remadv_carries_its_pid_and_the_invoice_it_answers() {
        let msg = fake_msg(
            "REMADV",
            "9900357000004",
            serde_json::json!({
                "pid": 33_004,
                "sender": "9905550000005",
                "receiver": "9900357000004",
                "message_ref": "REMADV000001",
                "document_code": "239",
                "document_id": "AVIS-2026-7",
                "document_date": "2026-04-02",
                "rechnungsbezug": {
                    "dokumentenart": "380",
                    "rechnungsnummer": "RE-2026-4711",
                    "faelliger_betrag": "16.60",
                    // Condition [926]: an Abweisung transfers nothing.
                    "ueberweisungsbetrag": "0",
                    "rechnungsdatum": "2026-04-01",
                },
                "antwort_code": "A11",
                "antwort_codeliste": "E_0264",
                "antwort_befunde": [
                    {
                        "code": "A11",
                        "ebene": "position",
                        "positionsnummer": 7,
                        "detail": "Preis weicht vom Angebot ab",
                    },
                    {
                        "code": "A20",
                        "ebene": "position",
                        "positionsnummer": 7,
                        "detail": "Rechenfehler",
                    },
                ],
                "ablehnungsgrund": "Preis weicht vom Angebot ab",
            }),
        );
        let rendered =
            render_to_wire_bytes(&msg, &test_registry("9905550000005")).expect("REMADV renders");
        let wire = String::from_utf8_lossy(&rendered.bytes);

        assert!(wire.contains("RFF+Z13:33004"), "{wire}");
        assert!(wire.contains("CUX+2:EUR:11"), "{wire}");
        assert!(wire.contains("DOC+380+RE-2026-4711"), "{wire}");
        assert!(wire.contains("MOA+9:16.60"), "{wire}");
        assert!(wire.contains("MOA+12:0"), "{wire}");
        // `SG10 DLI` names the Positionsnummer and `SG12 AJT` every code that
        // position was refused with — repeated „bis alle Fehler der
        // Positionsebene genannt sind" (condition [525]). One code where the
        // walk found two tells the issuer to correct half of it.
        let (header, _) = wire.split_once("DLI+1+7").expect("position 7");
        assert!(!header.contains("AJT+"), "{wire}");
        assert!(wire.contains("DLI+1+7"), "{wire}");
        // The ESA tree, not the Netznutzungs one — `A11` means nothing in
        // `E_0406`, and DE 1082 is what the counterparty resolves against.
        assert!(wire.contains("AJT+A11+E_0264"), "{wire}");
        assert!(wire.contains("AJT+A20+E_0264"), "{wire}");
        assert!(
            wire.contains("UNS+S"),
            "Trennung Positions-/Summenteil: {wire}"
        );
        assert!(wire.contains("BGM+239+AVIS-2026-7"), "{wire}");
        assert_sendable(&wire);
    }

    /// A Zahlungsavis carries **no** `AJT` — agreement needs no Antwortcode
    /// (REMADV AHB 1.0a Kap. 3.1.1) — and its BGM code is `481`, not `239`.
    #[test]
    fn a_zahlungsavis_states_no_antwortcode() {
        let msg = fake_msg(
            "REMADV",
            "9900357000004",
            serde_json::json!({
                "pid": 33_001,
                "sender": "9905550000005",
                "receiver": "9900357000004",
                "message_ref": "REMADV000002",
                "document_code": "481",
                "rechnungsbezug": {
                    "dokumentenart": "380",
                    "rechnungsnummer": "RE-2026-4711",
                    "faelliger_betrag": "16.60",
                    "ueberweisungsbetrag": "16.60",
                    "rechnungsdatum": "2026-04-01",
                },
            }),
        );
        let rendered =
            render_to_wire_bytes(&msg, &test_registry("9905550000005")).expect("REMADV renders");
        let wire = String::from_utf8_lossy(&rendered.bytes);
        assert!(wire.contains("RFF+Z13:33001"), "{wire}");
        assert!(wire.contains("BGM+481"), "{wire}");
        assert!(
            !wire.contains("AJT+"),
            "a Zahlungsavis carries no AJT: {wire}"
        );
        // …and the Überweisungsbetrag is the fällige Betrag, not zero.
        assert!(wire.contains("MOA+12:16.60"), "{wire}");
        assert_sendable(&wire);
    }

    #[test]
    fn msg_ref_from_uuid_strips_dashes_and_truncates() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let r = msg_ref_from_uuid(uuid);
        assert_eq!(r.len(), 14);
        assert!(!r.contains('-'));
    }

    #[test]
    fn normalise_date_strips_dashes() {
        assert_eq!(normalise_date("2026-01-01"), "20260101");
        assert_eq!(normalise_date("20260101"), "20260101");
    }

    /// The SG4 process date carries the qualifier the MIG defines for it.
    ///
    /// `163`/`164` are absent on purpose: UTILMD uses them for *Beginn* and
    /// *Ende Messperiode* inside SG8/SG9, never for a SG4 process date.
    /// Returning `163` for every PID and `164` for the Anmeldung
    /// *confirmations* puts a qualifier UTILMD does not define at SG4 on a
    /// message that marks the Anmeldung as a delivery *end*.
    #[test]
    fn utilmd_dtm_qualifier_by_pid() {
        use edi_energy::utilmd_codes::dtm;

        // Lieferbeginn — Anmeldung and both its answers: „Beginn zum".
        assert_eq!(utilmd_dtm_qualifier(55001), dtm::BEGINN_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55002), dtm::BEGINN_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55003), dtm::BEGINN_ZUM);
        assert_eq!(utilmd_dtm_qualifier(44001), dtm::BEGINN_ZUM);
        assert_eq!(utilmd_dtm_qualifier(44002), dtm::BEGINN_ZUM);

        // Lieferende, Beendigung der Zuordnung and Kündigung: „Ende zum".
        assert_eq!(utilmd_dtm_qualifier(55004), dtm::ENDE_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55007), dtm::ENDE_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55010), dtm::ENDE_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55016), dtm::ENDE_ZUM);
        assert_eq!(utilmd_dtm_qualifier(44007), dtm::ENDE_ZUM);
        assert_eq!(utilmd_dtm_qualifier(44016), dtm::ENDE_ZUM);

        // Stammdatenänderung: „Änderung zum".
        assert_eq!(utilmd_dtm_qualifier(55109), dtm::AENDERUNG_ZUM);
        assert_eq!(utilmd_dtm_qualifier(55616), dtm::AENDERUNG_ZUM);

        // …but the two GPKE Teil 2 families that share the 556xx block are
        // not Stammdatenänderungen. Neuanlage and Ankündigung Zuordnung LF
        // both mark `SG4 DTM+92` „Datum Vertragsbeginn" Muss (UTILMD AHB
        // Strom 2.2), and `157` is not a qualifier their AHB defines.
        for pid in [55600_u32, 55601, 55602, 55603, 55604, 55605, 55607, 55608] {
            assert_eq!(
                utilmd_dtm_qualifier(pid),
                dtm::BEGINN_ZUM,
                "PID {pid} names a Vertragsbeginn, not a Stammdatenänderung"
            );
        }

        // WiM Messstellenbetrieb: the planned execution date.
        assert_eq!(utilmd_dtm_qualifier(55042), dtm::LEISTUNGSBEGINN_GEPLANT);

        // Nothing may resolve to a Messperioden-Qualifier.
        for pid in [55001_u32, 55007, 55010, 55016, 55042, 44001, 44007, 44016] {
            let q = utilmd_dtm_qualifier(pid);
            assert!(
                q != "163" && q != "164",
                "PID {pid} resolved to the Messperioden-Qualifier {q}"
            );
        }
    }

    /// **The Bilanzkreis is a Produktpaket, not a remark.** UTILMD AHB Strom 2.2
    /// Kap. 5.3 makes `SG8 SEQ+Z79` Muss on 55001, 55077, 55600, 55601, 55014
    /// and 55608 — „ohne die Angabe eines für den LF gültigen Bilanzkreises
    /// `[kann]` der NB den LF der Marktlokation bzw. Tranche nicht zuordnen" —
    /// and Codeliste der Konfigurationen 1.4 Kap. 6.1.1 fixes the Produkt-Code.
    /// `SG4 FTX+ACB` is admitted on the Ablehnung only (Bedingung `[48]`), so a
    /// Bilanzkreis carried there rode a segment the Bestätigung may not have and
    /// left the Muss group empty.
    #[test]
    fn the_bilanzkreis_rides_the_produktpaket_not_the_bemerkung() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55608_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "antwort_code": "A01",
                "antwort_codeliste": "E_0604",
                "bilanzkreis": "11XBK-EEG------Q",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF"))
            .expect("55608 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("SEQ+Z79+1"), "{text}");
        assert!(text.contains("PIA+5+9991000002082:Z11"), "{text}");
        assert!(text.contains("CCI+Z66"), "{text}");
        assert!(text.contains("CAV+ZV4:::11XBK-EEG------Q"), "{text}");
        // `SG8 SEQ+ZH0` is Muss wherever `SEQ+Z79` is, and the 55608 column
        // asks for exactly one `CCI+Z65` `Z02` (`Z02 X [1P1..1]`).
        assert!(text.contains("SEQ+ZH0+1"), "{text}");
        assert!(text.contains("CCI+Z65+++Z02"), "{text}");
        assert!(
            !text.contains("FTX+ACB"),
            "a 55608 Bestätigung carries no FTX+ACB: {text}"
        );
        // …and it names a Vertragsbeginn, not a Stammdatenänderung.
        assert!(text.contains("DTM+92:"), "{text}");
        assert!(!text.contains("DTM+157"), "{text}");
    }

    /// **GeLi Gas states the Bilanzkreis in one segment, not a Produktpaket.**
    /// UTILMD AHB Gas 1.2 marks `SG10 CCI+Z19` DE 7037 Muss on a 44001; there is
    /// no `SG8 SEQ+Z79` anywhere in the Gas AHB, so sending the Strom shape here
    /// puts segments the receiving AHB does not define on the wire and leaves
    /// the Muss segment empty.
    #[test]
    fn the_gas_anmeldung_states_its_bilanzkreis_in_cci_z19() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 44001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
                "bilanzkreis": "9870000000006",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF"))
            .expect("44001 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("CCI+Z19++9870000000006"), "{text}");
        assert!(
            !text.contains("SEQ+Z79"),
            "the Strom Produktpaket has no Gas counterpart: {text}"
        );
    }

    /// **A process date leaves as the UTC instant its German day begins.**
    /// Allgemeine Festlegungen V6.1d Kap. 3.1 admits `2300`/`2200` (00:00
    /// MEZ/MESZ) for a Strom and `0500`/`0400` (the Gastag's 06:00) for a Gas
    /// process date in a `303` DTM. Padding the German date to `0000` states an
    /// instant one or two hours into the Strom day and before the Gastag.
    #[test]
    fn a_process_date_is_the_utc_instant_its_german_day_begins() {
        for (pid, sender, receiver, date, expected) in [
            (
                55001_u32,
                "9900123456789",
                "9900987654321",
                "20270101",
                "DTM+92:202612312300?+00:303'",
            ),
            (
                55001,
                "9900123456789",
                "9900987654321",
                "2027-07-01",
                "DTM+92:202706302200?+00:303'",
            ),
            (
                44001,
                "9870123456789",
                "9870987654325",
                "20271001",
                "DTM+92:202710010400?+00:303'",
            ),
        ] {
            let msg = fake_msg(
                "UTILMD",
                receiver,
                serde_json::json!({
                    "pid": pid,
                    "sender": sender,
                    "receiver": receiver,
                    "malo": "51238696012",
                    "process_date": date,
                    "transaktionsgrund": "E03",
                    "bilanzkreis": "11XBK-STD------Y",
                }),
            );
            let wire = render_to_wire_bytes(&msg, &test_registry_as(sender, "LF"))
                .unwrap_or_else(|e| panic!("{pid} {date}: {e}"));
            let text = String::from_utf8_lossy(&wire.bytes);
            assert!(text.contains(expected), "{pid} {date}: {text}");
        }
    }

    /// A payload that already carries a `303` instant must name a day
    /// beginning in its Sparte; UTC midnight is refused rather than sent.
    #[test]
    fn a_process_instant_that_begins_no_day_is_refused() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "202701010000+00",
                "transaktionsgrund": "E03",
                "bilanzkreis": "11XBK-STD------Y",
            }),
        );
        let err = render_to_wire_bytes(&msg, &test_registry("9900123456789"))
            .expect_err("UTC midnight is not a Strom day start");
        assert!(err.to_string().contains("process_date"), "{err}");
    }

    /// **Three Strom shapes a Gas UTILMD must not carry**, each a segment or a
    /// code the receiving AHB does not define for the Anwendungsfall:
    ///
    /// | Strom | Gas | Fundstelle |
    /// |---|---|---|
    /// | `NAD…::293` BDEW | `::332` DVGW | UTILMD AHB Gas Kap. 5, `SG2 NAD` DE 3055 |
    /// | `LOC+Z16` Marktlokation | `LOC+172` Meldepunkt | `SG5 LOC` DE 3227 — `172` in all 31 Anwendungsfälle |
    /// | `STS+7++E03+ZW4` | `STS+7++E03` | `ZW3`/`ZW4`/`ZW5`/`ZAP` appear nowhere in the Gas AHB |
    ///
    /// A `293` would also contradict the `502` the same interchange declares in
    /// UNB DE 0007 — one message naming two issuing offices for the same party.
    #[test]
    fn a_gas_utilmd_uses_the_gas_code_lists() {
        let msg = fake_msg(
            "UTILMD",
            "9870987654325",
            serde_json::json!({
                "pid": 44001_u32,
                "sender": "9870123456789",
                "receiver": "9870987654325",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9870123456789", "LF"))
            .expect("44001 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("NAD+MS+9870123456789::332"), "{text}");
        assert!(text.contains("NAD+MR+9870987654325::332"), "{text}");
        assert!(!text.contains("::293"), "no BDEW code list on Gas: {text}");
        assert!(text.contains("LOC+172+51238696012"), "{text}");
        assert!(!text.contains("LOC+Z16"), "Gas names a Meldepunkt: {text}");
        assert!(text.contains("STS+7++E03'"), "{text}");
        assert!(
            !text.contains("ZW4"),
            "the Transaktionsgrundergänzung is Strom-only: {text}"
        );
    }

    /// The three Zuordnungs-Meldungen, as the AHB tables define them.
    ///
    /// Every assertion here is a column of UTILMD AHB Strom 2.1/2.2 Kap. 8.11
    /// or Gas 1.1/1.2 Kap. 5.8, and each is a way the message would otherwise
    /// have been wrong: 55036 is an `E01` Anmeldung carrying **no** SG4 date at
    /// all, 55037 an `E02` naming a `DTM+93` Vertragsende, 55038 an `E02`
    /// naming the originally confirmed `DTM+92` Vertragsbeginn — and every Gas
    /// twin is `E44` at a `LOC+172` Meldepunkt.
    #[test]
    fn the_zuordnungsmeldungen_render_as_their_ahb_columns() {
        // Rendered *and* validated: the six PIDs now carry AHB rules, so a
        // message mako emits is checked against the same profile a counterparty
        // would check it against.
        let render = |payload: serde_json::Value, own: &str| {
            let msg = fake_msg("UTILMD", "9900987654321", payload);
            let rendered = render_to_wire_bytes(&msg, &test_registry(own)).expect("renders");
            let wire = String::from_utf8_lossy(&rendered.bytes).into_owned();
            assert_sendable(&wire);
            wire
        };

        // 55036 — Information über existierende Zuordnung (NB → LFN).
        let info = render(
            serde_json::json!({
                "pid": 55_036_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "document_code": "E01",
                "transaktionsgrund": "Z26",
                "lokationstyp": "Z16",
                "referenz_vorgangsnummer": "VG-4711",
                "beteiligte_marktpartner": ["9900555000005", "9900111000002"],
            }),
            "9900123456789",
        );
        assert!(info.contains("BGM+E01+"), "{info}");
        assert!(info.contains("RFF+Z13:55036"), "{info}");
        assert!(
            !info.contains("DTM+92") && !info.contains("DTM+93"),
            "55036 has no SG4 date column at all: {info}"
        );
        assert!(info.contains("STS+7++Z26"), "{info}");
        assert!(info.contains("LOC+Z16+51238696012"), "{info}");
        // `SG6 RFF+TN` — Muss on 55036, and the only thing tying it to the
        // Anmeldung it refers to.
        assert!(info.contains("RFF+TN:VG-4711"), "{info}");
        // Bedingung [518]: *all* Altlieferanten, so SG12 repeats.
        assert_eq!(info.matches("NAD+VY+").count(), 2, "{info}");

        // 55037 — Beendigung der Zuordnung (NB → LFA).
        let beendigung = render(
            serde_json::json!({
                "pid": 55_037_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "document_code": "E02",
                "transaktionsgrund": "ZC8",
                "process_date": "20261101",
                "lokationstyp": "Z16",
            }),
            "9900123456789",
        );
        assert!(beendigung.contains("BGM+E02+"), "{beendigung}");
        assert!(beendigung.contains("RFF+Z13:55037"), "{beendigung}");
        assert!(beendigung.contains("DTM+93:"), "Ende zum: {beendigung}");
        assert!(beendigung.contains("STS+7++ZC8"), "{beendigung}");
        assert!(
            !beendigung.contains("NAD+VY"),
            "55037 names no third party: {beendigung}"
        );
        // Read back as the LFA receives it: the Zuordnungsende is the day the
        // supplier's contract ends on, so it survives the adapter.
        let parsed = edi_energy::parse(beendigung.as_bytes()).expect("parse");
        let fv = crate::orchestrator::ingest_dispatcher::detect_format_version(&parsed);
        let cmd = crate::orchestrator::adapters::gpke_zuordnungsmeldung_registry()
            .dispatch(&parsed, &fv)
            .expect("adapts");
        let mako_gpke::ZuordnungsmeldungCommand::Empfangen { process_date, .. } = cmd else {
            panic!("an inbound 55037 is an Empfangen");
        };
        assert_eq!(process_date.as_deref(), Some("20261101"), "{beendigung}");

        // 55038 — Aufhebung einer zukünftigen Zuordnung (NB → LFZ). `DTM+92`,
        // „ursprünglich vom NB bestätigtes Beginndatum" (Bedingung [507]).
        let aufhebung = render(
            serde_json::json!({
                "pid": 55_038_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "document_code": "E02",
                "transaktionsgrund": "ZG5",
                "process_date": "20261201",
                "lokationstyp": "Z21",
            }),
            "9900123456789",
        );
        assert!(aufhebung.contains("BGM+E02+"), "{aufhebung}");
        assert!(aufhebung.contains("RFF+Z13:55038"), "{aufhebung}");
        assert!(aufhebung.contains("DTM+92:"), "Beginn zum: {aufhebung}");
        assert!(aufhebung.contains("LOC+Z21+"), "Tranche: {aufhebung}");
        // Bedingung [206] keeps `SG12 NAD+VY` off a 55038: the Aufhebung
        // names no Beteiligter.
        assert!(!aufhebung.contains("NAD+VY"), "{aufhebung}");

        // 44036 — the Gas twin: `E44` Informationsmeldung at a Meldepunkt,
        // with the DVGW code list throughout.
        let gas = render(
            serde_json::json!({
                "pid": 44_036_u32,
                "sender": "9870123456789",
                "receiver": "9871234567897",
                "malo": "51238696012",
                "document_code": "E44",
                "transaktionsgrund": "Z26",
                "lokationstyp": "172",
                "referenz_vorgangsnummer": "VG-99",
                "beteiligte_marktpartner": ["9871234567897"],
            }),
            "9870123456789",
        );
        assert!(gas.contains("BGM+E44+"), "{gas}");
        assert!(gas.contains("RFF+Z13:44036"), "{gas}");
        assert!(gas.contains("LOC+172+51238696012"), "{gas}");
        assert!(gas.contains("NAD+VY+9871234567897::332"), "{gas}");
        assert!(!gas.contains("::293"), "{gas}");
        assert!(!gas.contains("ZW4"), "Gas defines no Ergänzung: {gas}");

        // 44037 — the Gas Beendigung additionally carries `DTM+159`
        // Bilanzierungsende, Soll „wenn eine Bilanzierung stattfindet" ([29]).
        let gas_ende = render(
            serde_json::json!({
                "pid": 44_037_u32,
                "sender": "9870123456789",
                "receiver": "9871234567897",
                "malo": "51238696012",
                "document_code": "E44",
                "transaktionsgrund": "ZC8",
                "process_date": "20261101",
                "bilanzierungsende": "20261101",
                "lokationstyp": "172",
            }),
            "9870123456789",
        );
        assert!(gas_ende.contains("DTM+93:"), "{gas_ende}");
        assert!(gas_ende.contains("DTM+159:"), "{gas_ende}");
    }

    /// **The Modell-2 legs render as their AHB columns.**
    ///
    /// UTILMD AHB Strom 2.2 Kap. 11 fixes a different `BGM` DE 1001 and a
    /// different `SG4 DTM` pair per leg, and the Bestätigung carries a second
    /// `SG5 LOC`. Built through `mako_emob` rather than by hand, so the domain
    /// crate and the renderer are checked against each other and not each
    /// against its own idea of the payload.
    #[test]
    fn the_modell_2_legs_render_as_their_ahb_columns() {
        use mako_emob::modellwechsel::{
            ABMELDUNG, ANMELDUNG, EmobAntwort, ModellwechselCommand, ModellwechselEvent,
            ModellwechselState, Modellwechseldaten, ZUORDNUNGSENDE,
        };
        use mako_engine::workflow::Workflow;

        fn daten(pid: u32) -> Box<Modellwechseldaten> {
            Box::new(Modellwechseldaten {
                balancing_area: None,
                ngz: None,
                malo: mako_engine::types::MaLo::new("51238696012"),
                sender: mako_engine::types::MarktpartnerCode::new("9900123456789"),
                receiver: mako_engine::types::MarktpartnerCode::new("9900987654321"),
                process_date: "20270101".to_owned(),
                pruefidentifikator: mako_engine::types::Pruefidentifikator::const_new(pid),
                vorgangsnummer: "LPB-0001".into(),
                document_number: "DOC-0001".into(),
                received_digest: None,
            })
        }

        fn wire_of(outbox: &mako_engine::outbox::PendingOutbox) -> String {
            let msg = fake_msg("UTILMD", "9900987654321", outbox.payload.clone());
            let bytes = render_to_wire_bytes(&msg, &test_registry("9900123456789"))
                .expect("renders")
                .bytes;
            String::from_utf8_lossy(&bytes).into_owned()
        }

        // ── The three requests ────────────────────────────────────────────
        for (leg, bgm, dtm, zweites_dtm) in [
            (ANMELDUNG, "E01", "DTM+92:", "DTM+158:"),
            (ZUORDNUNGSENDE, "E44", "DTM+93:", "DTM+159:"),
            (ABMELDUNG, "E02", "DTM+93:", "DTM+159:"),
        ] {
            let out = send(leg, daten(leg.anfrage_pid));
            let text = wire_of(&out);
            assert!(
                text.contains(&format!("BGM+{bgm}+")),
                "{} wants BGM+{bgm}:\n{text}",
                leg.anfrage_pid
            );
            assert!(
                text.contains(dtm),
                "{} wants {dtm}:\n{text}",
                leg.anfrage_pid
            );
            assert!(
                text.contains(zweites_dtm),
                "{} wants {zweites_dtm} (AHB Bedingung [317]):\n{text}",
                leg.anfrage_pid
            );
        }

        // ── The Bestätigung names the ZP der NGZ beside the MaLo ──────────
        let received = ModellwechselEvent::AnfrageErhalten {
            data: daten(55_238),
            message_ref: mako_engine::types::MessageRef::new("MSG1"),
        };
        let state = <mako_emob::EmobAnmeldungWorkflow as Workflow>::apply(
            ModellwechselState::New,
            &received,
        );
        let answered = <mako_emob::EmobAnmeldungWorkflow as Workflow>::handle(
            &state,
            ModellwechselCommand::SendAntwort {
                antwort: Box::new(
                    EmobAntwort::zustimmung("A02", "E_0510")
                        .mit_zp_ngz("DE0001234567890000000000000000123"),
                ),
            },
        )
        .expect("answered");
        let text = wire_of(&answered.outbox[0]);
        assert!(text.contains("BGM+E01+"), "{text}");
        assert!(text.contains("RFF+Z13:55239"), "{text}");
        assert!(text.contains("LOC+Z16+51238696012"), "{text}");
        assert!(
            text.contains("LOC+Z15+DE0001234567890000000000000000123"),
            "AHB Bedingung [663] — the 55239 names the ZP der NGZ:\n{text}"
        );
        // `A01` refuses in `E_0510` and agrees in `E_0511`, so DE 1131 is the
        // only thing on the wire that says which tree answered.
        assert!(text.contains("STS+E01++A02:E_0510"), "{text}");
        assert!(text.contains("RFF+TN:LPB-0001"), "{text}");
    }

    /// Drive one leg's `Senden` command without naming its workflow type.
    fn send(
        leg: mako_emob::modellwechsel::LegWire,
        data: Box<mako_emob::modellwechsel::Modellwechseldaten>,
    ) -> mako_engine::outbox::PendingOutbox {
        use mako_emob::modellwechsel::ModellwechselCommand;
        use mako_engine::workflow::Workflow;
        let cmd = ModellwechselCommand::Senden { data };
        let out = match leg.anfrage_pid {
            55_238 => <mako_emob::EmobAnmeldungWorkflow as Workflow>::handle(
                &mako_emob::modellwechsel::ModellwechselState::New,
                cmd,
            ),
            55_240 => <mako_emob::EmobZuordnungsendeWorkflow as Workflow>::handle(
                &mako_emob::modellwechsel::ModellwechselState::New,
                cmd,
            ),
            _ => <mako_emob::EmobAbmeldungWorkflow as Workflow>::handle(
                &mako_emob::modellwechsel::ModellwechselState::New,
                cmd,
            ),
        }
        .expect("sent");
        out.outbox.into_iter().next().expect("one message")
    }

    /// **The payload key for DE 1131 has exactly one spelling.**
    ///
    /// `mako-gpke` and `mako-geli-gas` build their answers through
    /// [`mako_gpke::lf_antwort::antwort_outbox`]; `mako-wim` builds its own
    /// JSON. Both must land in `SG4 STS+E01` DE 1131, and the only thing that
    /// makes them do so is agreeing on the field name — the renderer reads one
    /// key and silently omits the Codeliste when it is spelled the other way.
    /// Where one answer PID carries several trees (55239 carries `E_0510`
    /// *and* `E_0513`, 55003 carries `E_0622` and `E_0623`) DE 1131 is the
    /// only thing on the wire that says which one answered.
    #[test]
    fn a_domain_built_answer_carries_its_codeliste_to_the_wire() {
        let outbox = mako_gpke::lf_antwort::antwort_outbox(
            55_009,
            &mako_gpke::lf_antwort::LfAntwort::ablehnung("A35", "E_0624"),
            &mako_engine::types::MaLo::new("51238696012"),
            &mako_engine::types::MarktpartnerCode::new("9900987654321"),
            &mako_engine::types::MarktpartnerCode::new("9900123456789"),
            "20261101",
            Some("NNV1234"),
        );
        let msg = fake_msg("UTILMD", "9900987654321", outbox.payload.clone());
        let wire =
            render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF")).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(
            text.contains("STS+E01++A35:E_0624"),
            "DE 1131 was dropped between the domain crate and the wire:\n{text}"
        );
    }

    /// `SG4 STS+Z35` — the LFA's own Ablehnungsgrund, restated by the NB.
    ///
    /// GPKE Teil 2 Kap. 2.1.2 Nr. 6: „Der NB gibt zusätzlich den Grund der
    /// Ablehnung des LFA an, sofern dieser in Prozessschritt 4 die Anfrage
    /// abgelehnt hat." Without it the LFN learns that its Anmeldung failed and
    /// not why the incumbent would not release the Marktlokation — the one fact
    /// it can act on.
    #[test]
    fn an_a50_ablehnung_restates_the_lfas_own_ground() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55_003_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "antwort_code": "A50",
                "antwort_codeliste": "E_0623",
                "dritter_antwortcode": "A35",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("STS+E01++A50:E_0623"), "{text}");
        // The verbrauchende form: code and Codeliste only — a 55003's AHB
        // column carries neither a Lokations-Referenz nor an object type.
        assert!(text.contains("STS+Z35++A35:E_0624"), "{text}");
    }

    /// The erzeugende form names *which* object the restated answer is about,
    /// because Geschäftsvorfall 3 splits a Marktlokation across Tranchen and
    /// several LFA answer separately.
    #[test]
    fn an_a57_ablehnung_names_the_object_the_lfa_answered_for() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55_080_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "antwort_code": "A57",
                "antwort_codeliste": "E_0623",
                "dritter_antwortcode": "A39",
                "dritter_referenz_lokation": "51238696012",
                "dritter_objekt": "ZW5",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(
            text.contains("STS+Z35+51238696012+A39:E_0624+ZW5"),
            "{text}"
        );
    }

    /// The obligation is enforced, not documented: an `A50` without the third
    /// party's ground is refused at render time rather than sent thinner than
    /// the AHB requires.
    #[test]
    fn an_a50_without_the_third_partys_ground_is_refused() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55_003_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "antwort_code": "A50",
                "antwort_codeliste": "E_0623",
            }),
        );
        let err = render_to_wire_bytes(&msg, &test_registry("9900123456789"))
            .expect_err("A50 requires SG4 STS+Z35");
        assert!(format!("{err}").contains("dritter_antwortcode"), "{err}");
    }

    /// An ordinary Ablehnung is unaffected — the segment is Muss on exactly two
    /// codes, and requiring it elsewhere would refuse every other refusal.
    #[test]
    fn an_ordinary_ablehnung_needs_no_third_party() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55_003_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "antwort_code": "A07",
                "antwort_codeliste": "E_0622",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("renders");
        assert!(!String::from_utf8_lossy(&wire.bytes).contains("STS+Z35"));
    }

    /// **The Stornierung is answered by UTILMD, end to end.** Each NB workflow's
    /// own outbox entry — not a hand-written payload — renders, passes the AHB
    /// profile and carries the answer's Prüfidentifikator: UTILMD AHB Strom 2.2
    /// Kap. 9.6 answers a 55022 with 55023/55024, UTILMD AHB Gas 1.2 Kap. 5.2 a
    /// 44022 with 44023/44024, both „zurück an den Absender" with `BGM`
    /// repeating the Anfrage's category, `STS+7++E05`, `STS+E01` from the
    /// Codeliste of the column (`S_0086`/`S_0087`, `G_0004`/`G_0003`) and
    /// `RFF+TN` naming the Anfrage's Vorgangsnummer.
    #[test]
    fn the_stornierung_answers_render_as_utilmd_with_their_pid() {
        use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
        use mako_engine::workflow::Workflow;

        fn render_validated(entry: &mako_engine::outbox::PendingOutbox, own: &str) -> String {
            let msg = fake_msg(
                entry.message_type.as_ref(),
                entry.recipient.as_ref(),
                entry.payload.clone(),
            );
            let rendered = render_to_wire_bytes(&msg, &test_registry(own)).expect("renders");
            let wire = String::from_utf8_lossy(&rendered.bytes).into_owned();
            assert_sendable(&wire);
            wire
        }

        // ── Strom: 55022 → 55023 / 55024 ──
        use mako_gpke::stornierung::{
            GpkeStornierungCommand as C, GpkeStornierungState as S, GpkeStornierungWorkflow as W,
            StornoAblehnung as A,
        };
        let nb = "9900123456789";
        let lf = "9900987654321";
        let received = W::handle(
            &S::New,
            C::ReceiveUtilmd {
                pid: Pruefidentifikator::new(55_022).unwrap(),
                sender: MarktpartnerCode::new(lf),
                receiver: MarktpartnerCode::new(nb),
                vorgang_id: MaLo::new("STORNO-4711"),
                document_code: "E02".to_owned(),
                document_date: "202611010800+00".to_owned(),
                message_ref: MessageRef::new("UNH55022"),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .unwrap();
        let state = received.events.iter().fold(S::New, W::apply);
        for (ablehnung, pid, sts) in [
            (None, 55_023, "STS+E01++E15:S_0086"),
            (Some(A::Doppelmeldung), 55_024, "STS+E01++Z14:S_0087"),
        ] {
            let out = W::handle(&state, C::SendAntwort { ablehnung }).unwrap();
            let wire = render_validated(&out.outbox[0], nb);
            assert!(wire.contains(&format!("RFF+Z13:{pid}")), "{wire}");
            assert!(wire.contains("UTILMD:D:11A:UN:S2."), "{wire}");
            assert!(wire.contains("BGM+E02+"), "{wire}");
            assert!(wire.contains("STS+7++E05'"), "{wire}");
            assert!(wire.contains(sts), "{wire}");
            assert!(wire.contains("RFF+TN:STORNO-4711"), "{wire}");
            assert!(wire.contains(&format!("NAD+MR+{lf}::293")), "{wire}");
        }

        // An unmatched Gas 44022 admits a documented refusal.
        use mako_geli_gas::stornierung::{
            GeliGasStornierungCommand as GC, GeliGasStornierungState as GS,
            GeliGasStornierungWorkflow as GW, StornoAblehnung as GA,
        };
        let gnb = "9870123456789";
        let lfg = "9870987654325";
        let received = GW::handle(
            &GS::New,
            GC::ReceiveUtilmd {
                pid: Pruefidentifikator::new(44_022).unwrap(),
                sender: MarktpartnerCode::new(lfg),
                receiver: MarktpartnerCode::new(gnb),
                vorgang_id: MaLo::new("STORNO-4712"),
                original_transaction: "ORIGINAL".into(),
                document_code: "E01".to_owned(),
                document_date: "202611010800+00".to_owned(),
                message_ref: MessageRef::new("UNH44022"),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .unwrap();
        let state = received.events.iter().fold(GS::New, GW::apply);
        let out = GW::handle(
            &state,
            GC::SendAntwort {
                ablehnung: Some(GA::Sonstiges {
                    bemerkung: "Vorgang unbekannt".into(),
                }),
            },
        )
        .unwrap();
        let wire = render_validated(&out.outbox[0], gnb);
        assert!(wire.contains("RFF+Z13:44024"), "{wire}");
        assert!(wire.contains("UTILMD:D:11A:UN:G1."), "{wire}");
        assert!(wire.contains("BGM+E01+"), "{wire}");
        assert!(wire.contains("STS+7++E05'"), "{wire}");
        assert!(wire.contains("STS+E01++E14:G_0003"), "{wire}");
        assert!(wire.contains("RFF+TN:STORNO-4712"), "{wire}");
        assert!(wire.contains(&format!("NAD+MR+{lfg}::332")), "{wire}");
    }

    /// Strom keeps its own three, so the Gas fix is not a global one.
    #[test]
    fn a_strom_utilmd_keeps_the_strom_code_lists() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF"))
            .expect("55001 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("NAD+MS+9900123456789::293"), "{text}");
        assert!(text.contains("LOC+Z16+51238696012"), "{text}");
        assert!(text.contains("STS+7++E03+ZW4"), "{text}");
    }

    /// The LF's own Anmeldung needs the same package — that is what tells the NB
    /// which balancing circle to book the Marktlokation into.
    #[test]
    fn only_the_publishing_role_may_send_a_pid() {
        // Anwendungsübersicht 4.0 Tabelle 1: the LF sends 55001 to the NB.
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
                "bilanzkreis": "11XBK-STD------Y",
            }),
        );
        assert!(render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF")).is_ok());
        let refused = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "NB"));
        assert!(
            matches!(
                refused,
                Err(RenderError::SenderRole {
                    pid: 55001,
                    rolle: "NB"
                })
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn the_55001_anmeldung_carries_its_bilanzkreis() {
        let mut msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
                "bilanzkreis": "11XBK-STD------Y",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF"))
            .expect("55001 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("CAV+ZV4:::11XBK-STD------Y"), "{text}");
        msg.payload["bilanzkreis"] = "11YN-0000-0001-Q".into();
        let wire =
            render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF")).expect("Y-EIC");
        assert!(String::from_utf8_lossy(&wire.bytes).contains("CAV+ZV4:::11YN-0000-0001-Q"));
        msg.payload["bilanzkreis"] = "11XBK-STD------Y"[..15].into();
        assert!(matches!(
            render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF")),
            Err(RenderError::MissingField { field, .. }) if field.contains("bilanzkreis")
        ));
    }

    /// The LF's Anmeldung asks for its Paket „in Teilen" with an optional
    /// product: `CCI+Z65+++Z02` and the product's `PIA`/`CAV+ZH9` reach the
    /// wire beside the Bilanzkreis (UTILMD AHB Strom 2.2 Kap. 5.3, Codeliste
    /// der Konfigurationen 1.4 Kap. 6.1.2), and a product the 55001 cannot
    /// order is refused.
    #[test]
    fn the_55001_carries_the_lfs_umsetzungsgrad_and_optional_products() {
        let mut msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55001_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
                "bilanzkreis": "11XBK-STD------Y",
                "produktpaket": {
                    "umsetzung": "in_teilen",
                    "eigenschaften": ["9991000002107"],
                    "prognose_max_kwh": 6000,
                },
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF"))
            .expect("55001 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("CCI+Z65+++Z02"), "{text}");
        assert!(text.contains("PIA+5+9991000002008:Z11"), "{text}");
        assert!(text.contains("CAV+ZH9:::9991000002107"), "{text}");
        assert!(text.contains("PIA+5+9991000003254:Z11"), "{text}");
        assert!(text.contains("CAV+ZV4:::6000"), "{text}");
        assert!(text.contains("CAV+ZV4:::11XBK-STD------Y"), "{text}");

        // Empfänger der Vergütung zur Einspeisung is bestellbar über 55077
        // and 55601 only.
        msg.payload["produktpaket"]["eigenschaften"] = serde_json::json!(["9991000002264"]);
        assert!(render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "LF")).is_err());
    }

    /// A 55007 with `STS+7++Z33` Auszug wegen Stilllegung carries `SG4
    /// DTM+206` Geräteausbaudatum beside `DTM+93`, the German day's beginning
    /// in UTC (UTILMD AHB Strom 2.2 Kap. 8.10, S. 189, Bedingung `[79]`).
    #[test]
    fn a_stilllegung_55007_carries_its_geraeteausbaudatum() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "pid": 55007_u32,
                "sender": "9900123456789",
                "receiver": "9900987654321",
                "malo": "51238696012",
                "process_date": "20261201",
                "transaktionsgrund": "Z33",
                "geraeteausbaudatum": "20261130",
            }),
        );
        let wire =
            render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("55007 renders");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("DTM+93:202611302300?+00:303"), "{text}");
        assert!(text.contains("DTM+206:202611292300?+00:303"), "{text}");
        assert!(text.contains("STS+7++Z33"), "{text}");
    }

    #[test]
    fn render_mscons_without_the_identifying_tuple_is_a_missing_field() {
        // A Summenzeitreihe is keyed by (MaBiS-ZP, Bilanzierungsmonat, Version).
        // Rendering one without them would produce a message the BIKO cannot
        // place on the settlement grid.
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13003_u32,
                "mabis_zp_id": "DE0004030099000000000000000012345",
                "obis_code": "1-1:1.29.0",
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::MissingField { ref field, .. }) if field.contains("balancing_period")),
            "expected a missing balancing_period, got {result:?}"
        );
    }

    #[test]
    fn render_mscons_13015_carries_work_and_up_to_two_maxima() {
        // AHB 3.2: SG9 repeats two to three times — once for the energy from
        // the start of the calendar year to Lieferbeginn, then one or two
        // monthly maxima, each with the month it fell in (DTM+306).
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13015_u32,
                "sender_mp_id": "9900357000004",
                "receiver_mp_id": "9900987654321",
                "malo_id": "51238696781",
                "korrelation_ref": "BESTELLUNG-2026-1",
                "arbeit": {
                    "quantity": "184500.000",
                    "from": "202601010000+00",
                    "to": "202605010000+00",
                },
                "leistungsmaxima": [
                    { "quantity": "412.5", "period": "202602" },
                    { "quantity": "398.0", "period": "202601", "ersatzwert": true, "ersatzwert_verfahren": "Z88" },
                ],
            }),
        );
        let wire =
            render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("13015 must render");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");

        // Work: DE 6063 `220` (Wahrer Wert), bounded by the billing period. The
        // 13015 column lists no DE 6411, so the quantities carry no unit.
        assert!(wire.contains("QTY+220:184500.000'"), "{wire}");
        assert!(wire.contains("DTM+163:202601010000?+00:303"), "{wire}");
        assert!(wire.contains("DTM+164:202605010000?+00:303"), "{wire}");

        // Maxima: power, each with the month it occurred in.
        assert!(wire.contains("QTY+220:412.5'"), "{wire}");
        assert!(wire.contains("DTM+306:202602:610"), "{wire}");
        // A substitute maximum must be declared as one, not reported as measured.
        assert!(wire.contains("QTY+67:398.0'"), "{wire}");
        assert!(wire.contains("DTM+306:202601:610"), "{wire}");

        // Three line items: one work entry plus two maxima.
        assert_eq!(wire.matches("LIN+").count(), 3, "{wire}");
    }

    /// The Datenabruf ORDERS 17103 as the workflow queues it: the GNB's answer
    /// window is computed from the Zeitspanne's end (GeLi Gas 3.0 Kap. 4.2), so
    /// the ORDERS carries the Zeitspanne in `SG29 DTM+163/164`, with the rest of
    /// its Prüfschablone (ORDERS AHB 1.1b Kap. 4.1.3). The Zeitspanne crosses the
    /// end of summer time: its Beginn is 06:00 MESZ (04:00 UTC), its Ende 06:00
    /// MEZ (05:00 UTC).
    #[test]
    fn a_rendered_datenabruf_orders_carries_its_zeitspanne() {
        use mako_engine::workflow::Workflow as _;
        use mako_geli_gas::datenabruf::{GeliGasDatenabrufCommand, GeliGasDatenabrufWorkflow};
        const LF: &str = "9800555000006";
        const GNB: &str = "9800357000005";
        const MELO: &str = "DE00056266802AO6G56M11SN51G21M24S";
        let out = GeliGasDatenabrufWorkflow::handle(
            &mako_geli_gas::datenabruf::GeliGasDatenabrufState::New,
            GeliGasDatenabrufCommand::InitiateAnfrage {
                pid: mako_engine::types::Pruefidentifikator::new(17103).expect("PID"),
                sender: mako_engine::types::MarktpartnerCode::new(LF),
                receiver: mako_engine::types::MarktpartnerCode::new(GNB),
                document_number: "GAS-ORDER-1".into(),
                message_ref: mako_engine::types::MessageRef::new("DATENABRUF-1"),
                messlokation: mako_engine::types::MeLo::new(MELO),
                zeitspanne_von: time::macros::date!(2026 - 09 - 01),
                zeitspanne_bis: time::macros::date!(2026 - 10 - 31),
            },
        )
        .expect("the Anfrage is accepted");
        let msg = fake_msg("ORDERS", GNB, out.outbox[0].payload.clone());
        let wire = render_to_wire_bytes(&msg, &test_registry_as(LF, "LF")).expect("17103 renders");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        assert!(wire.contains("BGM+7+"), "BGM 1001 = 7: {wire}");
        assert!(wire.contains("IMD++Z10'"), "IMD 7081 = Z10: {wire}");
        assert!(wire.contains(&format!("LOC+172+{MELO}'")), "{wire}");
        assert!(wire.contains("LIN+1'"), "{wire}");
        assert!(
            wire.contains("DTM+163:202609010400?+00:303'"),
            "Beginn 01.09.2026 06:00 MESZ: {wire}"
        );
        assert!(
            wire.contains("DTM+164:202611010500?+00:303'"),
            "Ende 01.11.2026 06:00 MEZ: {wire}"
        );
        let errors = |wire: &str| -> Vec<String> {
            edi_energy::EdiEnergyMessage::validate_on_date(
                &edi_energy::parse(wire.as_bytes()).expect("parse"),
                time::macros::date!(2026 - 11 - 09),
            )
            .expect("validate")
            .iter_issues()
            .filter(|e| edi_energy::profile::validate::bars_sending(e))
            .map(|e| format!("{:?}: {}", e.rule_id(), e.message))
            .collect()
        };
        let found = errors(&wire);
        assert!(
            found.is_empty(),
            "ORDERS 17103 must fit its Prüfschablone: {found:#?}\n{wire}"
        );
        // The Prüfschablone holds the SG29: without it the same message fails.
        let ohne_sg29 = wire
            .replace("LIN+1'", "")
            .replace("DTM+163:202609010400?+00:303'", "")
            .replace("DTM+164:202611010500?+00:303'", "")
            .replace("UNT+14+", "UNT+11+");
        assert!(!errors(&ohne_sg29).is_empty(), "{ohne_sg29}");
    }

    /// A Datenabruf payload without its Zeitspanne is not rendered: the GNB
    /// could not compute the window it owes.
    #[test]
    fn a_datenabruf_orders_without_its_zeitspanne_is_refused() {
        let msg = fake_msg(
            "ORDERS",
            "9800357000005",
            serde_json::json!({
                "pid": 17103_u32,
                "sender": "9800555000006",
                "location": "DE00056266802AO6G56M11SN51G21M24S",
                "zeitspanne_von": "2026-09-01",
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9800555000006"));
        assert!(
            matches!(result, Err(RenderError::MissingField { ref field, .. }) if &**field == "zeitspanne_bis"),
            "{result:?}"
        );
    }

    #[test]
    fn render_orders_esa_17007_17008_are_mig_conformant() {
        // ORDERS AHB 1.1b Kap. 4.15. The Bestellung references the QUOTES Angebot
        // in `RFF+AAG` (`ZG-T24`), the Abbestellung the ORDERS in `RFF+ACW`
        // (`ZG-T41`); both carry `BGM+Z57`, `DTM+203` and `IMD++<7081>`, and
        // **neither carries a LOC** — Kap. 4.15 lists no Meldepunkt segment.
        for (pid, qualifier, abo) in [(17007_u32, "AAG", "Z01"), (17008_u32, "ACW", "Z02")] {
            let msg = fake_msg(
                "ORDERS",
                "9900357000004",
                serde_json::json!({
                    "pid": pid,
                    "sender": "9900555000005",
                    // A payload that still names a location must not put one on
                    // the wire for these PIDs.
                    "location": "51238696781",
                    "korrelation_ref": "ESA-REF-1",
                    "abonnement": abo,
                    "ausfuehrungsdatum": "2026-03-01",
                }),
            );
            let wire = render_to_wire_bytes(&msg, &test_registry_as("9900555000005", "ESA"))
                .unwrap_or_else(|e| panic!("{pid} renders: {e:?}"));
            let wire = String::from_utf8(wire.bytes).expect("utf-8");
            assert!(wire.contains("BGM+Z57+"), "BGM 1001 = Z57: {wire}");
            assert!(
                wire.contains(&format!("RFF+{qualifier}:ESA-REF-1")),
                "PID {pid} correlates by RFF+{qualifier}: {wire}"
            );
            assert!(
                wire.contains(&format!("RFF+Z13:{pid}")),
                "Prüfidentifikator: {wire}"
            );
            assert!(wire.contains(&format!("IMD++{abo}")), "IMD 7081: {wire}");
            assert!(
                wire.contains("DTM+203:202602282300?+00:303"),
                "DTM+203 — 01.03.2026 00:00 MEZ: {wire}"
            );
            assert!(
                !wire.contains("LOC+"),
                "ORDERS {pid} carries no LOC (ORDERS AHB 1.1b Kap. 4.15): {wire}"
            );
            assert_sendable(&wire);
        }
    }

    #[test]
    fn render_ordrsp_esa_answers_are_mig_conformant() {
        // ORDRSP AHB 1.1b Kap. 4.15. `SG2 AJT` is Muss on all four and carries the
        // Prüfschritt code with the EBD that publishes it; the correlation
        // qualifier differs per PID (`ON` → the ORDERS, `ACW` → the ORDCHG).
        for (pid, qualifier, ebd, code) in [
            (19011_u32, "ON", "E_0256", "A11"),
            (19012_u32, "ON", "E_0256", "A09"),
            (19013_u32, "ACW", "E_0257", "A04"),
            (19014_u32, "ACW", "E_0257", "A02"),
        ] {
            let msg = fake_msg(
                "ORDRSP",
                "9900555000005",
                serde_json::json!({
                    "pid": pid,
                    "sender": "9900357000004",
                    "receiver": "9900555000005",
                    "korrelation_ref": "ESA-BE-0001",
                    "abonnement": "Z01",
                    "antwort_codeliste": ebd,
                    "antwort_code": code,
                }),
            );
            let wire = render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "MSB"))
                .unwrap_or_else(|e| panic!("{pid} renders: {e:?}"));
            let wire = String::from_utf8(wire.bytes).expect("utf-8");
            assert!(!wire.contains("LOC+"), "ORDRSP carries no LOC: {wire}");
            assert!(wire.contains("BGM+Z57+"), "BGM 1001 = Z57: {wire}");
            assert!(
                wire.contains(&format!("RFF+{qualifier}:ESA-BE-0001")),
                "PID {pid} correlates by RFF+{qualifier}: {wire}"
            );
            // All four name the EBD in DE 1082. Verified against
            // `ORDRSP_AHB_1.1a — konsolidierte Lesefassung, Stand 27.03.2026`,
            // the 19011/19012/19013/19014 table:
            //
            //   SG2 AJT 1082  E_0254 …    X [22]     X [22]
            //                 E_0256 …  X [21] ⊻ [23]  X [21] ⊻ [23]
            //                 E_0257 …                        X          X
            //
            // 19011/19012 carry E_0254/E_0256 under a Bedingung; 19013/19014
            // carry E_0257 unconditionally. All four therefore state the EBD in
            // DE 1082 — a bare `AJT+{code}'` for 19013/19014 means the AHB
            // reader lost that `X` past a mis-measured column boundary and the
            // renderer had no operand to emit.
            assert!(
                wire.contains(&format!("AJT+{code}+{ebd}'")),
                "SG2 AJT states the Prüfschritt code and its EBD: {wire}"
            );
            assert_sendable(&wire);
        }
    }

    /// `SG2 AJT` is Muss and its code must come from the answer's own EBD, so
    /// the renderer refuses rather than synthesising one.
    #[test]
    fn an_esa_ordrsp_without_an_antwortcode_is_refused() {
        let msg = fake_msg(
            "ORDRSP",
            "9900555000005",
            serde_json::json!({
                "pid": 19011_u32,
                "sender": "9900357000004",
                "receiver": "9900555000005",
                "korrelation_ref": "ESA-BE-0001",
            }),
        );
        let err =
            render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "MSB")).unwrap_err();
        assert!(format!("{err:?}").contains("antwort_code"), "{err:?}");
    }

    /// The answers the gabi-gas-mmma and Konfigurationsänderung doors send
    /// carry their `SG2 AJT` (ORDRSP AHB 1.1b Kap. 4); the 19130 with `A06`
    /// names the geplanter Behebungszeitpunkt in `DTM+292` (Kap. 4.7, S. 37,
    /// `[46]`–`[48]`), and the 19123 the Vorgang in `SG1 RFF+TN` beside
    /// `RFF+ACW` (Kap. 4.5, S. 33–35).
    #[test]
    fn the_newer_ordrsp_answers_carry_their_ajt_and_their_references() {
        for pid in [19_110_u32, 19_121, 19_123, 19_124, 19_130] {
            let msg = fake_msg(
                "ORDRSP",
                "9900555000005",
                serde_json::json!({ "pid": pid, "sender": "9900357000004" }),
            );
            let err =
                render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "MSB")).unwrap_err();
            assert!(
                format!("{err:?}").contains("antwort_code"),
                "{pid}: {err:?}"
            );
        }
        let msg = fake_msg(
            "ORDRSP",
            "9900555000005",
            serde_json::json!({
                "pid": 19_130_u32, "sender": "9900357000004",
                "order_reference": "BEST-1",
                "antwort_code": "A06", "antwort_codeliste": "E_0552",
                "behebungszeitpunkt": "202612011000",
            }),
        );
        let wire =
            render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "MSB")).expect("19130");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("DTM+292:202612011000?+00:303"), "{text}");
        assert!(text.contains("AJT+A06+E_0552"), "{text}");
        let msg = fake_msg(
            "ORDRSP",
            "9900555000005",
            serde_json::json!({
                "pid": 19_123_u32, "sender": "9900357000004",
                "order_reference": "REKL-1", "korrelation_ref": "UTILTS-7",
                "referenz_vorgangsnummer": "VG-3",
                "antwort_code": "A02", "antwort_codeliste": "E_0548",
            }),
        );
        let wire =
            // 19123 answers a Reklamation; the NB or LF sends it, never the MSB.
            render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "NB")).expect("19123");
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(text.contains("RFF+ACW:UTILTS-7"), "{text}");
        assert!(text.contains("RFF+TN:VG-3"), "{text}");
        assert!(text.contains("AJT+A02+E_0548"), "{text}");
    }

    #[test]
    fn render_iftsta_21042_beendigung_is_mig_conformant() {
        // UC 4.4 „Beendigung durch MSB": the MSB → ESA IFTSTA 21042 now renders
        // to EDIFACT instead of degrading to a JSON render-intent. It must carry
        // the SG15 RFF+Z13 Prüfidentifikator, the STS Z21/105 „beendet" status,
        // the SG14 CNI Vorgangsnummer and the RFF+AGI back-reference.
        let msg = fake_msg(
            "IFTSTA",
            "9900555000005",
            serde_json::json!({
                "pid": 21042_u32,
                "sender": "4012345000023",
                "receiver": "9900555000005",
                "sts_code": "105",
                "korrelation_ref": "BEST-4711",
                "beendigung_zum": "2026-08-01T00:00:00Z",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("4012345000023", "MSB"))
            .unwrap_or_else(|e| panic!("21042 renders: {e:?}"));
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        assert!(
            wire.contains("RFF+Z13:21042"),
            "PID in SG15 RFF+Z13: {wire}"
        );
        assert!(
            wire.contains("STS+Z21+105"),
            "STS Z21/105 „beendet\": {wire}"
        );
        assert!(wire.contains("CNI+1"), "Vorgangsnummer SG14 CNI: {wire}");
        assert!(
            wire.contains("RFF+AGI:BEST-4711"),
            "order ref SG15 RFF+AGI: {wire}"
        );
        assert!(
            wire.contains("DTM+93:202607312200?+00:303"),
            "Vertragsende SG15 DTM+93 — 01.08.2026 00:00 MESZ: {wire}"
        );
        let key = |wire: &str| {
            crate::ingest_dispatcher::esa_korrelation_key(
                &edi_energy::parse(wire.as_bytes()).unwrap(),
                21042,
            )
        };
        assert_eq!(
            key(&wire),
            crate::orchestrator::market_reference::esa_document_key(
                "9900555000005",
                "4012345000023",
                17007,
                "BEST-4711"
            )
        );
        assert!(key(&wire.replace("CNI+1'", "CNI+1'CNI+2'")).is_empty());
        let reference = "RFF+AGI:BEST-4711'";
        let displaced = wire
            .replace(reference, "")
            .replace("CNI+1'", &format!("{reference}CNI+1'"));
        assert!(key(&displaced).is_empty());
        assert_sendable(&wire);
    }

    #[test]
    fn every_esa_step_round_trips_through_its_published_zuordnungsschluessel() {
        // What the renderer emits must be exactly what the ingest dispatcher
        // looks for — one table, read from both ends. The qualifiers differ per
        // PID and are not interchangeable: `RFF+ON` on a 19011 and `RFF+ACW` on
        // a 19013 point at different messages.
        for (msg_type, pid, payload_extra) in [
            (
                "ORDRSP",
                19011_u32,
                serde_json::json!({"abonnement":"Z01", "antwort_codeliste": "E_0256", "antwort_code": "A11", "receiver": "9900555000005"}),
            ),
            (
                "ORDRSP",
                19013_u32,
                serde_json::json!({"antwort_codeliste": "E_0257", "antwort_code": "A04", "receiver": "9900555000005"}),
            ),
            ("ORDCHG", 39002_u32, serde_json::json!({})),
            (
                "ORDERS",
                17007_u32,
                serde_json::json!({"abonnement": "Z01"}),
            ),
            (
                "ORDERS",
                17008_u32,
                serde_json::json!({"abonnement": "Z02"}),
            ),
        ] {
            let mut payload = serde_json::json!({
                "pid": pid,
                "sender": "9900357000004",
                "korrelation_ref": "ORD-ABC-1",
            });
            if let Some(extra) = payload_extra.as_object() {
                for (k, v) in extra {
                    payload[k] = v.clone();
                }
            }
            let out = fake_msg(msg_type, "9900555000005", payload);
            let wire = render_to_wire_bytes(
                &out,
                &test_registry_as(
                    "9900357000004",
                    if msg_type == "ORDRSP" { "MSB" } else { "ESA" },
                ),
            )
            .unwrap_or_else(|e| panic!("{msg_type} {pid} renders: {e:?}"));
            let parsed = edi_energy::parse(&wire.bytes).expect("parse");
            assert_eq!(
                crate::ingest_dispatcher::esa_korrelation_key(&parsed, pid),
                if matches!(pid, 19011 | 19013) {
                    crate::orchestrator::market_reference::esa_document_key(
                        "9900555000005",
                        "9900357000004",
                        if pid == 19011 { 17007 } else { 39002 },
                        "ORD-ABC-1",
                    )
                } else {
                    crate::orchestrator::market_reference::esa_document_key(
                        "9900357000004",
                        "9900555000005",
                        if pid == 17007 { 15003 } else { 17007 },
                        "ORD-ABC-1",
                    )
                },
                "{msg_type} {pid} must round-trip its Zuordnungsschlüssel"
            );
        }
    }

    #[test]
    fn render_ordchg_39002_is_mig_conformant_and_carries_no_loc() {
        let msg = fake_msg(
            "ORDCHG",
            "9900357000004",
            serde_json::json!({
                "pid": 39002_u32,
                "sender": "9900555000005",
                // `SG1 RFF+ON` — the Bestellung being cancelled, Muss.
                "order_reference": "BESTELLUNG-2026-1",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900555000005", "ESA"))
            .expect("39002 renders");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        // ORDCHG has no LOC in any profile — it must not be emitted.
        assert!(!wire.contains("LOC+"), "ORDCHG carries no LOC: {wire}");
        assert!(
            wire.contains("RFF+"),
            "the mandatory SG1 RFF is present: {wire}"
        );
        assert_sendable(&wire);
    }

    #[test]
    fn render_reqote_35003_is_mig_conformant() {
        let msg = fake_msg(
            "REQOTE",
            "9900357000004",
            serde_json::json!({
                "pid": 35003_u32, "contact": "Service", "contact_comm": "service@example.de",
                "sender": "9900555000005",
                "receiver": "9900357000004",
                "location": "51238696781",
                // MaLo, Wirkarbeit, Lastgang ¼h — Pflicht since 06.08.2024.
                "messprodukt": "9991000003056",
                "wunschtermin": "2026-03-01",
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900555000005", "ESA"))
            .expect("35003 renders");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        assert!(wire.contains("BGM+Z57+"), "BGM 1001 = Z57: {wire}");
        assert!(
            wire.contains("DTM+76:202602282300?+00:303"),
            "Wunschtermin: {wire}"
        );
        assert!(wire.contains("NAD+DP"), "Liefer-/Bezugsort: {wire}");
        assert!(wire.contains("LOC+172+51238696781"), "Meldepunkt: {wire}");
        // `LIN+1+Z67` then `PIA+5+<code>:Z11` — 7143 is C212's *second*
        // component, so the code and its type are adjacent.
        assert!(wire.contains("LIN+1+Z67"), "Backend-Produktzeile: {wire}");
        assert!(
            wire.contains("PIA+5+9991000003056:Z11"),
            "Messprodukt-Code: {wire}"
        );
        assert!(
            !wire.contains("FTX+ACB++"),
            "no empty free text when no note was given: {wire}"
        );
        assert_sendable(&wire);
    }

    /// `PIA+5 DE7140` accepts only Kapitel-4.6 codes (REQOTE AHB 1.2 Kap. 4.3
    /// condition `[41]`), so a Typ-1 Standard-Messprodukt is not orderable here.
    #[test]
    fn a_reqote_35003_without_a_catalogue_messprodukt_is_refused() {
        for produkt in [None, Some("9992000000011")] {
            let mut payload = serde_json::json!({
                "pid": 35003_u32, "contact": "Service", "contact_comm": "service@example.de",
                "sender": "9900555000005",
                "receiver": "9900357000004",
                "location": "51238696781",
                "wunschtermin": "2026-03-01",
            });
            if let Some(p) = produkt {
                payload["messprodukt"] = serde_json::Value::String(p.to_owned());
            }
            let msg = fake_msg("REQOTE", "9900357000004", payload);
            let err =
                render_to_wire_bytes(&msg, &test_registry_as("9900555000005", "ESA")).unwrap_err();
            assert!(format!("{err:?}").contains("messprodukt"), "{err:?}");
        }
    }

    #[test]
    fn esa_quotes_requires_a_priced_offer_with_a_bindungsfrist() {
        let esa = "9900555000005";
        // Angebot: Bindungsfrist as `DTM+273`, no FTX.
        let angebot = fake_msg(
            "QUOTES",
            esa,
            serde_json::json!({
                "pid": 15003_u32, "contact": "Service", "contact_comm": "service@example.de",
                "sender": "9900357000004",
                "receiver": esa,
                "location": "51238696781",
                "korrelation_ref": "ESA-WA-1",
                "bindungsfrist_tage": 14,
                "fruehester_start": "2026-03-01",
                "messprodukt": "9991000003056",
                // Condition [2042]/[2071]: one Artikel-ID per priced position,
                // and one `PRI+CAL` per Artikel-ID. The last two digits of the
                // `an16` ID select the price kind ([83]–[85]: 01 Einrichtung,
                // 02 Betrieb, 03 Transaktion).
                "artikel_ids": ["9991000003056-01", "9991000003056-02"],
                "obis": ["1-1:1.29.0"],
                "preise": [
                    { "betrag": "12.50", "art": "Z01", "einheit": "H87" },
                    { "betrag": "0.35",  "art": "Z03", "einheit": "DAY" }
                ],
            }),
        );
        let wire = render_to_wire_bytes(&angebot, &test_registry_as("9900357000004", "MSB"))
            .expect("angebot renders");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        // `DTM+273` is a duration: DE 2380 a count, DE 2379 the unit
        // (802 Monat / 803 Woche / 804 Tag) — not a `CCYYMMDD` date.
        assert!(wire.contains("DTM+273:14:804"), "{wire}");
        assert!(wire.contains("DTM+469:202602282300?+00:303"), "{wire}");
        assert!(wire.contains("RFF+AAV:ESA-WA-1"), "ZG-T16: {wire}");
        assert!(wire.contains("BGM+Z57+"), "{wire}");
        assert!(wire.contains("NAD+DP"), "{wire}");
        assert!(
            !wire.contains("FTX+"),
            "an Angebot carries no reason: {wire}"
        );
        // Full MIG + AHB conformance: the 15003 Angebot validates clean.
        assert_sendable(&wire);

        let ablehnung = fake_msg(
            "QUOTES",
            esa,
            serde_json::json!({
                "pid": 15003_u32, "contact": "Service", "contact_comm": "service@example.de",
                "sender": "9900357000004",
                "receiver": esa,
                "location": "51238696781",
                "reason": "Messprodukt nicht lieferbar",
            }),
        );
        assert!(
            render_to_wire_bytes(&ablehnung, &test_registry_as("9900357000004", "MSB")).is_err()
        );
    }

    #[test]
    fn quotes_angebot_and_ablehnung_round_trip_through_the_esa_adapter() {
        use mako_wim::esa_wertebestellung::EsaWertebestellungCommand as C;

        let esa = "9900555000005";
        let fv = crate::adapters::known_fvs()
            .into_iter()
            .next()
            .expect("a known format version");
        let registry = crate::adapters::esa_wertebestellung_registry();

        let render = |payload: serde_json::Value| -> Vec<u8> {
            render_to_wire_bytes(
                &fake_msg("QUOTES", esa, payload),
                &test_registry_as("9900357000004", "MSB"),
            )
            .expect("render")
            .bytes
        };

        let backend = serde_json::json!({
            "pid": 15003_u32, "contact": "Service", "contact_comm": "service@example.de", "sender": "9900357000004", "receiver": esa,
            "location": "51238696781", "bindungsfrist_tage": 14, "fruehester_start": "20260901",
            "korrelation_ref": "ESA-WA-1", "document_date": "202603222359",
            "messprodukt": "9991000003056",
            "currency": "EUR",
            "artikel_ids": ["9991000003056-01", "9991000003056-02"],
            "obis": ["1-1:1.29.0"],
            "preise": [{ "betrag": "10", "art": "Z01", "einheit": "H87" }, { "betrag": "0.004500", "art": "Z03", "einheit": "DAY" }],
        });
        let mut gateway = backend.clone();
        gateway["messprodukt"] = serde_json::json!("9991000000432");
        gateway["artikel_ids"] = serde_json::json!(["9991000000432-01", "9991000000432-02"]);
        gateway["obis"] = serde_json::json!([]);
        let gateway = render(gateway);
        let wire = std::str::from_utf8(&gateway).unwrap();
        assert!(wire.contains("LIN+1+Z68'"));
        assert!(!wire.contains(":SRW'"));
        let gateway = edi_energy::parse(&gateway).unwrap();
        let C::ReceiveAngebot {
            messprodukt,
            angebot: prices,
            ..
        } = registry
            .dispatch(&gateway as &dyn std::any::Any, &fv)
            .unwrap()
        else {
            panic!("expected gateway offer")
        };
        assert_eq!(messprodukt, "9991000000432");
        assert_eq!(prices.preise.len(), 2);
        let wrong_line = wire.replace("LIN+1+Z68'", "LIN+1+Z67'");
        let wrong_line = edi_energy::parse(wrong_line.as_bytes()).unwrap();
        assert!(
            registry
                .dispatch(&wrong_line as &dyn std::any::Any, &fv)
                .is_err()
        );
        let angebot = render(backend);
        let wire = std::str::from_utf8(&angebot).unwrap();
        let articles = "PIA+Z02+9991000003056-01:Z09'PIA+Z02+9991000003056-02:Z09'";
        let swapped = wire.replace(
            articles,
            "PIA+Z02+9991000003056-02:Z09'PIA+Z02+9991000003056-01:Z09'",
        );
        assert_ne!(swapped, wire, "two articles in the priced line");
        let msg = edi_energy::parse(swapped.as_bytes()).expect("parse angebot");
        for (original, invalid) in [
            ("9991000003056-01:Z09", "9991000003147-01:Z09"),
            ("9991000003056-01:Z09", "9991000003056-02:Z09"),
            ("PIA+Z02+9991000003056-02", "PIA+5+9991000003056-02"),
            ("PRI+CAL:10", "PRI+AAA:10"),
            ("::Z03:1:DAY", "::Z03:1:H87"),
        ] {
            let invalid_wire = wire.replace(original, invalid);
            assert_ne!(invalid_wire, wire);
            let broken = edi_energy::parse(invalid_wire.as_bytes()).unwrap();
            assert!(
                registry
                    .dispatch(&broken as &dyn std::any::Any, &fv)
                    .is_err()
            );
        }
        for (qualifier, expected) in [("137", "DTM+137"), ("273", "DTM+273"), ("469", "DTM+469")] {
            let broken = std::str::from_utf8(&angebot).unwrap().replacen(
                &format!("DTM+{qualifier}:"),
                "DTM+999:",
                1,
            );
            let broken = edi_energy::parse(broken.as_bytes()).unwrap();
            let Err(error) = registry.dispatch(&broken as &dyn std::any::Any, &fv) else {
                panic!("missing {expected} admitted")
            };
            assert!(error.to_string().contains(expected));
        }
        let cmd = registry
            .dispatch(&msg as &dyn std::any::Any, &fv)
            .expect("dispatch angebot");
        let C::ReceiveAngebot {
            angebot,
            bindungsfrist,
            ..
        } = cmd
        else {
            panic!("a priced 15003 must map to ReceiveAngebot")
        };
        // The duration crosses the Berlin clock change without losing the document time.
        assert_eq!(bindungsfrist, time::macros::datetime!(2026-04-05 23:59 UTC));
        assert_eq!(angebot.waehrung.as_deref(), Some("EUR"));
        assert_eq!(angebot.obis_kennzahlen, ["1-1:1.29.0"]);
        let preis = angebot
            .preis(mako_wim::esa::Preistyp::Betrieb)
            .expect("the Betriebspreis survives the round trip");
        assert_eq!(preis.betrag, "0.004500");
        assert_eq!(preis.einheit, "DAY");
        assert_eq!(preis.artikel_id, "9991000003056-02");

        let payload = serde_json::json!({
            "pid": 21033, "sender": "9900357000004", "receiver": esa,
            "melo": "51238696012", "korrelation_ref":"ESA-WA-1",
            "antwort_code":"A02", "antwort_codeliste":"E_0252",
        });
        let refusal = |payload| {
            render_to_wire_bytes(
                &fake_msg("IFTSTA", esa, payload),
                &test_registry_as("9900357000004", "MSB"),
            )
        };
        let wire = String::from_utf8(refusal(payload.clone()).unwrap().bytes).unwrap();
        for segment in [
            "BGM+Z09+",
            "LOC+172+51238696012",
            "STS+Z20+Z32+A02:E_0252",
            "RFF+Z13:21033",
            "RFF+AAV:ESA-WA-1",
        ] {
            assert!(wire.contains(segment), "{segment}: {wire}");
        }
        assert!(!wire.contains("RFF+AGI") && !wire.contains("FTX+"));
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        assert_sendable(&wire);
        let command = registry.dispatch(&msg as &dyn std::any::Any, &fv).unwrap();
        assert!(
            matches!(command, C::ReceiveAnfrageAblehnung { antwort_code, .. } if antwort_code == "A02")
        );
        for (field, invalid) in [
            ("korrelation_ref", ""),
            ("melo", ""),
            ("antwort_code", "A99"),
            ("antwort_codeliste", "E_0207"),
            ("bemerkung", "free text"),
        ] {
            let mut bad = payload.clone();
            bad[field] = invalid.into();
            assert!(refusal(bad).is_err(), "{field}");
        }
    }

    #[test]
    fn render_mscons_13027_addresses_the_esa_and_carries_the_intervals() {
        // UC 4.2: the MSB delivers "Werte nach Typ 2" to an ESA — a recipient
        // that is neither NB nor LF. The recipient must appear as NAD+MR.
        let esa = "9900555000005";
        let msg = fake_msg(
            "MSCONS",
            esa,
            serde_json::json!({
                "pid": 13027_u32,
                "sender_mp_id": "9900357000004",
                "receiver_mp_id": esa,
                "malo_id": "51238696781",
                "korrelation_ref": "ORDERDOC0001",
                "reads": [
                    { "dtm_from": "202603100000+00", "dtm_to": "202603100015+00",
                      "quantity_kwh": "0.250", "obis_code": "1-0:1.29.0" },
                    { "dtm_from": "202603100015+00", "dtm_to": "202603100030+00",
                      "quantity_kwh": "0.310", "obis_code": "1-0:1.29.0" }
                ]
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry_as("9900357000004", "MSB"))
            .expect("13027 must render");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");

        // The ESA is the recipient (NAD+MR) — the addressing this feature adds.
        assert!(wire.contains(&format!("NAD+MR+{esa}")), "{wire}");
        // PID 13027 travels in RFF+Z13; DE 1004 is a Dokumentennummer.
        assert!(wire.contains("RFF+Z13:13027"), "{wire}");
        // MSCONS AHB 3.2 Kap. 11.2: BGM 1001 = Z83 „Werte nach Typ 2", UNB DE 0026
        // = TL, DTM+137 in format 303, and RFF+AGI naming the ORDERS that
        // ordered the values (hint [574]).
        assert!(wire.contains("BGM+Z83+"), "BGM 1001 = Z83: {wire}");
        assert!(
            !wire.contains("BGM+7+13027"),
            "the PID is not a document code: {wire}"
        );
        assert!(
            wire.contains("+TL'"),
            "UNB application reference TL: {wire}"
        );
        assert!(wire.contains(":303'"), "DTM+137 format 303: {wire}");
        assert!(wire.contains("RFF+AGI:ORDERDOC0001"), "{wire}");
        // Both quarter-hour Wirkarbeit values, under one OBIS line item; the
        // 13027 column lists no DE 6411.
        assert!(wire.contains("QTY+220:0.250'"), "{wire}");
        assert!(wire.contains("QTY+220:0.310'"), "{wire}");
        assert_eq!(wire.matches("LIN+").count(), 1, "one OBIS register: {wire}");

        let key = |wire: &str| {
            crate::ingest_dispatcher::esa_korrelation_key(
                &edi_energy::parse(wire.as_bytes()).unwrap(),
                13027,
            )
        };
        assert_eq!(
            key(&wire),
            crate::orchestrator::market_reference::esa_document_key(
                esa,
                "9900357000004",
                17007,
                "ORDERDOC0001"
            )
        );
        let reference = "RFF+AGI:ORDERDOC0001'";
        let displaced = wire
            .replace(reference, "")
            .replace("QTY+220:", &format!("{reference}QTY+220:"));
        assert!(key(&displaced).is_empty());
    }

    #[test]
    fn render_mscons_13015_refuses_more_than_two_maxima() {
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13015_u32,
                "malo_id": "51238696781",
                "korrelation_ref": "BESTELLUNG-2026-1",
                "arbeit": { "quantity": "1", "from": "202601010000+00", "to": "202602010000+00" },
                "leistungsmaxima": [
                    { "quantity": "1", "period": "202601" },
                    { "quantity": "2", "period": "202602" },
                    { "quantity": "3", "period": "202603" },
                ],
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::InsufficientPayload { .. })),
            "expected a refusal, got {result:?}"
        );
    }

    #[test]
    fn each_mscons_use_case_carries_its_own_bgm_document_code() {
        // BGM DE 1001 names what kind of document the message is, and the
        // receiver routes by it. It is not constant across MSCONS: sending the
        // default `7` would label a Summenzeitreihe a Prozessdatenbericht.
        for (pid, expected) in [
            (13003_u64, "BGM+BK"), // Zeitreihen im Rahmen der Bilanzkreisabrechnung
            (13023, "BGM+Z46"),    // Redispatch
            (13015, "BGM+Z27"),    // Bewegungsdaten im Kalenderjahr vor Lieferbeginn
            (13016, "BGM+Z28"),    // Energiemenge und Leistungsmaximum
            (13019, "BGM+7"),      // Prozessdatenbericht
        ] {
            let payload = if pid == 13003 || pid == 13023 {
                serde_json::json!({
                    "pid": pid,
                    "mabis_zp_id": "DE0004030099000000000000000012345",
                "obis_code": "1-1:1.29.0",
                    "balancing_period": "202606",
                    "version": "20260714050000+00",
                    "intervals": [
                        { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "1" },
                    ],
                })
            } else {
                let mut payload = serde_json::json!({
                    "pid": pid,
                    "malo_id": "51238696781",
                    "korrelation_ref": "BESTELLUNG-2026-1",
                    "arbeit": {
                        "quantity": "1",
                        "from": "202601010000+00",
                        "to": "202602010000+00",
                    },
                });
                if pid == 13019 {
                    payload["messklassifizierung"] = serde_json::json!(["Z36", "Z37"]);
                }
                payload
            };
            let msg = fake_msg("MSCONS", "9900987654321", payload);
            let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789"))
                .unwrap_or_else(|e| panic!("PID {pid} must render: {e:?}"));
            let wire = String::from_utf8(wire.bytes).expect("utf-8");
            assert!(
                wire.contains(expected),
                "PID {pid} must carry {expected}, got: {wire}"
            );
        }
    }

    #[test]
    fn render_mscons_13019_refuses_a_leistungsmaximum() {
        // The AHB marks no Leistungsperiode row for 13019, so a maximum sent
        // under it would carry no period to be attributed to.
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13019_u32,
                "malo_id": "51238696781",
                "korrelation_ref": "BESTELLUNG-2026-1",
                "arbeit": { "quantity": "1", "from": "202601010000+00", "to": "202602010000+00" },
                "messklassifizierung": ["Z36", "Z37"],
                "leistungsmaxima": [{ "quantity": "5", "period": "202601" }],
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::InsufficientPayload { ref detail, .. }) if detail.contains("13016")),
            "expected a refusal pointing at 13016, got {result:?}"
        );
    }

    #[test]
    fn render_mscons_refuses_an_unrecognised_unit() {
        // DE 6411 is a closed code list (MIG 2.5). A typo must not reach the
        // wire as a syntactically valid but uninterpretable unit.
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13015_u32,
                "malo_id": "51238696781",
                "korrelation_ref": "BESTELLUNG-2026-1",
                "arbeit": {
                    "quantity": "1",
                    "from": "202601010000+00",
                    "to": "202602010000+00",
                    "unit": "kWh",
                },
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::InsufficientPayload { .. })),
            "lower-case `kWh` is not the DE 6411 code `KWH`, got {result:?}"
        );
    }

    #[test]
    fn render_mscons_refuses_an_unsupported_pid() {
        // A payload for an unimplemented Anwendungsfall rendered in the
        // Summenzeitreihe shape would be syntactically valid and mean something
        // the sender did not say.
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13021_u32,
                "mabis_zp_id": "DE0004030099000000000000000012345",
                "obis_code": "1-1:1.29.0",
                "balancing_period": "202606",
                "version": "20260714050000+00",
                "intervals": [
                    { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "1" },
                ],
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::InsufficientPayload { ref detail, .. }) if detail.contains("13021")),
            "expected a refusal naming the PID, got {result:?}"
        );
    }

    #[test]
    fn render_mscons_renders_the_redispatch_ausfallarbeit_series() {
        // 13023 shares the summed-series shape, so it renders through the same
        // path as 13003.
        let msg = fake_msg(
            "MSCONS",
            "9900987654321",
            serde_json::json!({
                "pid": 13023_u32,
                "mabis_zp_id": "DE0004030099000000000000000012345",
                "obis_code": "1-1:1.29.0",
                "balancing_period": "202606",
                "version": "20260714050000+00",
                "intervals": [
                    { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "7.5" },
                ],
            }),
        );
        let wire =
            render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("13023 must render");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");
        // DE 6063 `79` = Energiemenge summiert (MSCONS AHB 3.2, SG10 QTY).
        assert!(wire.contains("QTY+79:7.5:KWH"), "{wire}");
        assert!(wire.contains("DTM+293:20260714050000?+00:304"), "{wire}");
    }

    #[test]
    fn render_mscons_emits_the_summenzeitreihe_slots() {
        let msg = fake_msg(
            "MSCONS",
            "9900077000006",
            serde_json::json!({
                "pid": 13003_u32,
                "sender_mp_id": "9900357000004",
                "receiver_mp_id": "9900077000006",
                "mabis_zp_id": "DE0004030099000000000000000012345",
                "obis_code": "1-1:1.29.0",
                "balancing_period": "202606",
                "version": "20260714050000+00",
                "intervals": [
                    { "from": "202606010000+00", "to": "202606010015+00", "quantity_kwh": "12.5" },
                    { "from": "202606010015+00", "to": "202606010030+00", "quantity_kwh": "13.0" },
                ],
            }),
        );
        let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789"))
            .expect("MSCONS 13003 must render");
        let wire = String::from_utf8(wire.bytes).expect("utf-8");

        assert!(wire.contains("DTM+492:202606:610"), "{wire}");
        assert!(wire.contains("DTM+293:20260714050000?+00:304"), "{wire}");
        // The 13003 column lists no DE 6411: the Summenzeitreihe is in kWh
        // by definition, so the unit stays off the wire.
        assert!(wire.contains("QTY+79:12.5'"), "{wire}");
        assert!(wire.contains("QTY+79:13.0'"), "{wire}");
        // Every quantity carries its own slot bounds.
        assert_eq!(wire.matches("DTM+163:").count(), 2, "{wire}");
        assert_eq!(wire.matches("DTM+164:").count(), 2, "{wire}");
    }

    #[test]
    fn render_utilmd_missing_pid_returns_missing_field() {
        let msg = fake_msg(
            "UTILMD",
            "9900987654321",
            serde_json::json!({
                "sender":   "9900123456789",
                "malo":     "DE0001234567890",
                "process_date": "20260101",
            }),
        );
        let result = render_to_wire_bytes(&msg, &test_registry("9900123456789"));
        assert!(
            matches!(result, Err(RenderError::MissingField { field, .. }) if field.as_ref() == "pid")
        );
    }

    fn recorded_contrl(accepted: bool) -> serde_json::Value {
        serde_json::json!({
            "sender": "9900123456789",
            "receiver": "9900987654321",
            "original_receiver": "9900123456789",
            "original_sender_qualifier": "500",
            "original_receiver_qualifier": "500",
            "interchange_ref": "IC-4711",
            "accepted": accepted,
        })
    }

    fn contrl_wire(payload: serde_json::Value) -> Result<String, RenderError> {
        let msg = fake_msg("CONTRL", "9900987654321", payload);
        let wire = render_to_wire_bytes(&msg, &test_registry("9900123456789"))?;
        Ok(String::from_utf8(wire.bytes).expect("ASCII"))
    }

    #[test]
    fn contrl_renders_the_recorded_interchange_verdict() {
        let receipt = contrl_wire(recorded_contrl(true)).unwrap();
        assert!(receipt.contains("UCI+IC-4711+9900987654321:500+9900123456789:500+7'"));
        let mut rejection = recorded_contrl(false);
        rejection["syntax_error"] = serde_json::json!("25");
        assert!(contrl_wire(rejection).unwrap().contains("+4+25'"));
    }

    #[test]
    fn deferred_contrl_preserves_the_explicit_reply_reference() {
        let mut payload = recorded_contrl(true);
        payload["message_ref"] = serde_json::json!("A-123456789012");
        let wire = contrl_wire(payload.clone()).unwrap();
        assert!(wire.contains("UNH+A-123456789012+"), "{wire}");
        assert!(wire.contains("UNT+3+A-123456789012'"), "{wire}");

        for invalid in [
            serde_json::json!(""),
            serde_json::json!("123456789012345"),
            serde_json::json!(12),
            serde_json::Value::Null,
        ] {
            payload["message_ref"] = invalid;
            assert!(contrl_wire(payload.clone()).is_err());
        }
    }

    #[test]
    fn contrl_requires_the_recorded_verdict_and_subject() {
        for field in [
            "accepted",
            "receiver",
            "original_receiver",
            "original_sender_qualifier",
            "original_receiver_qualifier",
        ] {
            let mut receipt = recorded_contrl(true);
            receipt.as_object_mut().unwrap().remove(field);
            assert!(
                matches!(contrl_wire(receipt), Err(RenderError::MissingField { field: name, .. }) if name.starts_with(field))
            );
        }
        let mut receipt = recorded_contrl(true);
        receipt["receiver"] = serde_json::json!("9900123456789");
        assert!(matches!(
            contrl_wire(receipt),
            Err(RenderError::BuilderError(_))
        ));
    }

    fn recorded_fault(reference: &str, location: edifact::ContrlLocation) -> serde_json::Value {
        let identity = edifact::MessageIdentity::new(reference, "UTILMD", "D", "11A", "UN")
            .unwrap()
            .with_association_code("S2.1")
            .unwrap();
        serde_json::json!({ "identity": identity, "location": location })
    }

    #[test]
    fn deferred_contrl_preserves_service_segment_and_component_positions() {
        use edifact::{ContrlLocation as L, contrl::SyntaxError as E};
        let mut payload = recorded_contrl(false);
        payload["messages"] = serde_json::json!([
            recorded_fault(
                "A",
                L::ucm(0, E::from_code("29").unwrap())
                    .unwrap()
                    .with_service_segment("UNT")
                    .unwrap()
            ),
            recorded_fault("B", L::ucs(1, 3, E::from_code("13").unwrap()).unwrap()),
            recorded_fault(
                "C",
                L::ucd(2, 4, 2, E::from_code("21").unwrap())
                    .unwrap()
                    .with_component(2)
                    .unwrap()
            )
        ]);
        let wire = contrl_wire(payload).unwrap();
        assert!(wire.contains("UCM+A+UTILMD:D:11A:UN:S2.1+4+29+UNT'UCM+B+UTILMD:D:11A:UN:S2.1+4'UCS+3+13'UCM+C+UTILMD:D:11A:UN:S2.1+4'UCS+4'UCD+21+2:2'"), "{wire}");
    }

    #[test]
    fn deferred_contrl_preserves_bdew_decimal_faults_only_at_element_level() {
        for code in ["19", "38"] {
            let at = edifact::ContrlLocation::ucd(
                0,
                3,
                2,
                edifact::contrl::SyntaxError::from_code(code).unwrap(),
            )
            .unwrap();
            let mut payload = recorded_contrl(false);
            payload["messages"] = serde_json::json!([recorded_fault("1", at)]);
            assert!(
                contrl_wire(payload.clone())
                    .unwrap()
                    .contains(&format!("UCS+3'UCD+{code}+2'"))
            );
            payload["messages"][0]["location"]["element_position"] = serde_json::Value::Null;
            assert!(contrl_wire(payload).is_err());
        }
    }

    #[test]
    fn contradictory_or_incomplete_contrl_evidence_cannot_be_sent() {
        let report = recorded_fault(
            "1",
            edifact::ContrlLocation::ucs(0, 2, edifact::contrl::SyntaxError::InvalidValue).unwrap(),
        );
        for (accepted, error, reports) in [
            (true, Some("12"), vec![]),
            (false, None, vec![]),
            (false, Some("99"), vec![]),
            (false, Some("12"), vec![&report]),
            (true, None, vec![&report]),
        ] {
            let mut payload = recorded_contrl(accepted);
            payload["syntax_error"] = serde_json::json!(error);
            payload["messages"] = serde_json::json!(reports);
            assert!(contrl_wire(payload).is_err());
        }
        let mut payload = recorded_contrl(false);
        payload["messages"] = serde_json::json!([report]);
        for (field, invalid) in [
            ("message", serde_json::json!(1)),
            ("exact", serde_json::json!(false)),
            ("segment_position", serde_json::json!(0)),
        ] {
            let mut changed = payload.clone();
            changed["messages"][0]["location"][field] = invalid;
            assert!(contrl_wire(changed).is_err(), "{field}");
        }
        payload["messages"][0]["identity"]["message_ref"] = serde_json::json!("");
        assert!(contrl_wire(payload).is_err());
    }
}

#[cfg(test)]
mod envelope_tests {
    use super::tests::{test_registry, test_registry_as};
    use super::*;

    fn outbox_msg(message_type: &str, payload: serde_json::Value) -> OutboxMessage {
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };
        let tenant = TenantId::from_tenant("9900123456789");
        let process = ProcessId::new();
        OutboxMessage::new(
            StreamId::for_process(tenant, &process),
            process,
            tenant,
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            message_type,
            "9900987654321",
            payload,
        )
    }

    /// AF 6.1d, Kap. 2: the Übertragungsdatei carries UNB/UNZ, and the UNB
    /// MP-IDs equal the NAD+MS / NAD+MR MP-IDs. The DAR in UNB DE0020 is
    /// repeated in UNZ DE0036.
    #[test]
    fn envelope_identities_match_nad_and_unz_repeats_dar() {
        let msg = outbox_msg(
            "APERAK",
            serde_json::to_value(mako_engine::payload::AperakPayload::anerkennung(
                "9900123456789",
                "9900987654321",
                "ABC123",
            ))
            .expect("serialise"),
        );
        let rendered =
            render_to_wire_bytes(&msg, &test_registry("9900123456789")).expect("must render");
        let wire = String::from_utf8(rendered.bytes.clone()).expect("utf-8");

        // Envelope present, exactly one message.
        assert!(wire.starts_with("UNB+UNOC:3+"), "{wire}");
        assert!(wire.contains(&format!("UNZ+1+{}'", rendered.dar)), "{wire}");

        // UNB DE0004/DE0010 with BDEW qualifier 500 (99…-prefixed MP-IDs),
        // AF 6.1d UNB segment table.
        assert!(
            wire.contains("UNB+UNOC:3+9900123456789:500+9900987654321:500+"),
            "{wire}"
        );
        // …and identical to the NAD MP-IDs (AF 6.1d: "Die im UNB- und
        // NAD-Segment … verwendeten MP-ID sind identisch").
        assert!(wire.contains("NAD+MS+9900123456789"), "{wire}");
        assert!(wire.contains("NAD+MR+9900987654321"), "{wire}");
        assert_eq!(rendered.sender_mp_id.as_ref(), "9900123456789");
        assert_eq!(rendered.receiver_mp_id.as_ref(), "9900987654321");

        // DAR is stable across retries: derived from the message id.
        let again = render_to_wire_bytes(&msg, &test_registry("9900123456789")).unwrap();
        assert_eq!(rendered.dar, again.dar);

        // And the whole interchange parses back.
        edi_energy::Platform::with_all_profiles()
            .parse(&rendered.bytes)
            .expect("envelope must be parseable");
    }

    // ── ESA outbound leg — the MSB's answers on the wire ──────────────────────

    /// The rendered QUOTES/ORDRSP must parse back, carry the ESA
    /// Prüfidentifikator in RFF+Z13 — otherwise the answer cannot close the
    /// 5-WT / 2-WT windows the inbound leg armed — and echo the correlation
    /// reference under the qualifier its Zuordnungsschlüssel names.
    fn assert_esa_roundtrip(message_type: &str, pid: u32) {
        use edi_energy::EdiEnergyMessage as _;
        let mut payload = serde_json::json!({
            "sender": "9900123456789",
            "receiver": "9900987654321",
            "pid": pid,
            "korrelation_ref": "ANFRAGE-REF-1",
        });
        if message_type == "QUOTES" {
            payload["location"] = "51238696012".into();
            payload["contact"] = "Service".into();
            payload["contact_comm"] = "service@example.de".into();
            payload["bindungsfrist_tage"] = 14.into();
            payload["messprodukt"] = "9991000003056".into();
            payload["fruehester_start"] = "2026-10-12".into();
            payload["artikel_ids"] = serde_json::json!(["9991000003056-02"]);
            payload["obis"] = serde_json::json!(["1-1:1.29.0"]);
            payload["preise"] =
                serde_json::json!([{"betrag": "0.35", "art": "Z03", "einheit": "DAY"}]);
        }
        if message_type == "ORDRSP" {
            payload["abonnement"] = "Z01".into();
            let (ebd, code) = if pid >= 19013 {
                ("E_0257", "A04")
            } else {
                ("E_0256", "A11")
            };
            payload["antwort_codeliste"] = serde_json::Value::String(ebd.to_owned());
            payload["antwort_code"] = serde_json::Value::String(code.to_owned());
        }
        let msg = outbox_msg(message_type, payload);
        let rendered = render_to_wire_bytes(&msg, &test_registry_as("9900123456789", "MSB"))
            .unwrap_or_else(|e| panic!("render {message_type} {pid} must succeed: {e}"));
        let parsed = edi_energy::Platform::with_all_profiles()
            .parse(&rendered.bytes)
            .unwrap_or_else(|e| panic!("{message_type} {pid} must parse back: {e}"));
        let detected = parsed
            .detect_pruefidentifikator()
            .unwrap_or_else(|e| panic!("{message_type} {pid}: PID must be detectable: {e}"));
        assert_eq!(detected.as_u32(), pid, "round-trip PID for {message_type}");
        assert_eq!(
            crate::ingest_dispatcher::esa_korrelation_key(&parsed, pid),
            if pid == 15003 {
                crate::orchestrator::market_reference::esa_request_key(
                    "9900987654321",
                    "9900123456789",
                    "51238696012",
                    "ANFRAGE-REF-1",
                )
            } else {
                crate::orchestrator::market_reference::esa_document_key(
                    "9900987654321",
                    "9900123456789",
                    if pid <= 19012 { 17007 } else { 39002 },
                    "ANFRAGE-REF-1",
                )
            },
            "{message_type} {pid} must round-trip its Zuordnungsschlüssel"
        );
    }

    #[test]
    fn esa_quotes_angebot_15003_roundtrips() {
        assert_esa_roundtrip("QUOTES", 15003);
    }

    #[test]
    fn esa_ordrsp_answers_roundtrip() {
        // 19011/19012 Ab-/Bestellung, 19013/19014 Stornierung.
        for pid in [19011, 19012, 19013, 19014] {
            assert_esa_roundtrip("ORDRSP", pid);
        }
    }
}
