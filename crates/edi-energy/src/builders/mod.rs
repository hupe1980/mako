//! Fluent builder APIs for constructing EDI@Energy messages from scratch.
//!
//! # Overview
//!
//! Builders let you create well-formed EDIFACT messages without writing raw
//! EDIFACT bytes by hand. Each builder is configured with a release and
//! optional metadata, then produces a typed message from owned segments.
//!
//! # Type-state safety
//!
//! All builders enforce that `sender` and `receiver` are set before
//! `build` can be called — at **compile time**. The phantom type parameters
//! `S` (sender state) and `R` (receiver state) track whether each required
//! field has been provided. Calling `build` or `serialize` on a builder
//! where either field is missing produces a **compile error**, not a runtime
//! panic.
//!
//! ```text
//! UtilmdBuilder::new(release)          // Builder<Unset, Unset>
//!     .sender("9900987654321")         // Builder<Set,   Unset>
//!     .receiver("9900123456789")       // Builder<Set,   Set>
//!     .build()                         // ✓  only available here
//! ```
//!
//! The `Set` and `Unset` types are exported so callers can write generic
//! code over builder states when needed.
//!
//! # Example — UTILMD
//!
//! ```rust,no_run
//! # #[cfg(not(feature = "utilmd"))]
//! # fn main() {}
//! # #[cfg(feature = "utilmd")]
//! # fn main() -> Result<(), edi_energy::Error> {
//! use edi_energy::{Release, Pruefidentifikator};
//! use edi_energy::builders::UtilmdBuilder;
//!
//! let msg = UtilmdBuilder::new(Release::new("S2.1"))
//!     .pruefidentifikator(Pruefidentifikator::new(55001).unwrap())
//!     .sender("9900987654321")
//!     .receiver("9900123456789")
//!     .build()?;
//!
//! assert_eq!(msg.sender().unwrap().party_id.as_deref(), Some("9900987654321"));
//! # Ok(())
//! # }
//! ```
//!
//! # Example — MSCONS with metering point
//!
//! ```rust,no_run
//! # #[cfg(not(feature = "mscons"))]
//! # fn main() {}
//! # #[cfg(feature = "mscons")]
//! # fn main() -> Result<(), edi_energy::Error> {
//! use edi_energy::{Release, Pruefidentifikator};
//! use edi_energy::builders::MsconsBuilder;
//!
//! let msg = MsconsBuilder::new(Release::new("2.4c"))
//!     .pruefidentifikator(Pruefidentifikator::new(21001).unwrap())
//!     .sender("9900111222333")
//!     .receiver("9900444555666")
//!     .metering_point("DE0001234567890")
//!         .location_id("12345678088")
//!         .quantity("220", "1000.500", "KWH")
//!     .done()
//!     .build()?;
//!
//! assert_eq!(msg.delivery_points().len(), 1);
//! # Ok(())
//! # }
//! ```

/// Validate one complete UNH…UNT message against the selected AHB column and parties.
///
/// # Errors
/// Returns an error for inconsistent boundaries, release, message type, PID or AHB requirements.
#[must_use = "only a complete validated message may be sent"]
pub fn parse_profile_message(
    wire: &str,
    profile: &crate::Profile,
    pid: u32,
    roles: &crate::profile::PartnerContext,
) -> Result<crate::AnyMessage, crate::Error> {
    use crate::EdiEnergyMessage as _;
    let invalid = || {
        crate::Error::Serialize(format!(
            "expected one complete message matching PID {pid} and its pinned release"
        ))
    };
    let msg = crate::parse(wire.as_bytes())?;
    let segments = edifact::from_bytes(wire.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let mut frames = segments
        .iter()
        .filter(|s| matches!(s.tag.as_ref(), "UNA" | "UNB" | "UNH" | "UNT" | "UNZ"));
    if frames.next().map(|s| s.tag.as_ref()) != Some("UNH")
        || frames.next().map(|s| s.tag.as_ref()) != Some("UNT")
        || frames.next().is_some()
        || segments.first().map(|s| s.tag.as_ref()) != Some("UNH")
        || segments.last().map(|s| s.tag.as_ref()) != Some("UNT")
        || segments[0].component_str(1, 0) != Some(profile.message_type().as_str())
        || msg.detect_pruefidentifikator()?.as_u32() != pid
        || segments[0].component_str(1, 4) != Some(profile.release().as_str())
    {
        return Err(invalid());
    }
    let trailer = segments.last().ok_or_else(invalid)?;
    if trailer
        .component_str(0, 0)
        .and_then(|v| v.parse::<usize>().ok())
        != Some(segments.len())
        || trailer.component_str(1, 0) != segments[0].component_str(0, 0)
    {
        return Err(invalid());
    }
    let failures: Vec<_> = profile
        .validate_with_partners(
            &segments,
            crate::Pruefidentifikator::new(pid).ok(),
            roles,
            '.',
        )
        .into_iter()
        .filter(crate::profile::validate::bars_sending)
        .map(|finding| finding.message)
        .collect();
    if !failures.is_empty() {
        return Err(crate::Error::Serialize(failures.join(", ")));
    }
    Ok(msg)
}

// ── Type-state marker types ───────────────────────────────────────────────────

/// Marker type: this required builder field **has been set**.
///
/// Used as a phantom type parameter on builder structs to track required-field
/// state at compile time. A builder whose type parameters include `Set` for
/// both sender and receiver may call [`build`](UtilmdBuilder::build).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Set;

/// Marker type: this required builder field **has not yet been set**.
///
/// Initial state for sender/receiver phantom type parameters on all builders.
/// A builder in `Unset` state for sender or receiver cannot call `build()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Unset;

// ── Shared helpers (pub(super) for child modules) ─────────────────────────────

#[cfg(text_builder)]
fn message_builder(
    reference: &str,
    message: &str,
    directory: &str,
    release: &crate::Release,
) -> Result<edifact::MessageBuilder, crate::Error> {
    let header = edifact::MessageIdentifier::new(reference, message, "D", directory, "UN")
        .with_association_code(release.as_str());
    edifact::MessageBuilder::new(header).map_err(crate::Error::write)
}

/// The `CCYYMMDDHHMM+00` value DE 2379 format `303` asks for, with the offset
/// the `[931]` condition fixes to UTC.
///
/// `value` is a minute-precise UTC instant, `CCYYMMDDHHMM`, optionally already
/// suffixed `+00`. Anything else — above all a bare `CCYYMMDD` — is
/// [`crate::Error::DtmNotAnInstant`]: a process date is the instant its German day
/// begins (Allgemeine Festlegungen V6.1d Kap. 3.1: `2300`/`2200` UTC in Strom,
/// `0500`/`0400` in Gas), and padding a date to `0000` states UTC midnight,
/// which is neither. The writer escapes the element separator `+` with `?`.
#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "iftsta",
    feature = "insrpt",
    feature = "orders",
    feature = "partin",
    feature = "pricat",
    feature = "reqote",
    feature = "remadv",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
    feature = "utilts",
))]
pub(super) fn ccyymmddhhmm_utc(qualifier: &str, value: &str) -> Result<String, crate::Error> {
    let stamp = value.strip_suffix("+00").unwrap_or(value);
    if stamp.len() == 12 && stamp.bytes().all(|b| b.is_ascii_digit()) {
        Ok(format!("{stamp}+00"))
    } else {
        Err(crate::Error::DtmNotAnInstant {
            qualifier: qualifier.to_owned(),
            value: value.to_owned(),
        })
    }
}

/// The current UTC minute as `CCYYMMDDHHMM`.
///
/// `DTM+137` condition `[494]` requires the document date to be the moment the
/// document was created or earlier, so the default is stamped at render time.
#[cfg(any(
    feature = "utilmd",
    feature = "mscons",
    feature = "aperak",
    feature = "iftsta",
    feature = "insrpt",
    feature = "orders",
    feature = "partin",
    feature = "reqote",
    feature = "remadv",
    feature = "ordchg",
    feature = "ordrsp",
    feature = "quotes",
    feature = "comdis",
))]
pub(super) fn now_ccyymmddhhmm() -> String {
    let now = time::OffsetDateTime::now_utc();
    let (y, m, d) = (now.year(), now.month() as u8, now.day());
    let (hh, mm) = (now.hour(), now.minute());
    format!("{y:04}{m:02}{d:02}{hh:02}{mm:02}")
}

// ── Writer macros ─────────────────────────────────────────────────────────────
//
// One shared pair for every builder.
//
// `emit_seg!` writes simple elements through `MessageBuilder::write_simple`, which
// escapes every separator inside a value: a `:` there is data, never a
// component boundary. `emit_comp!` writes explicit element/component structure
// through `MessageBuilder::write_composites`: each `[...]` group is one element, its
// entries the components, and a separator inside a value is escaped as well.
// Reach for `emit_comp!` whenever an element has components.
//
// ```ignore
// emit_comp!(w, "RFF", ["ACW", runtime_ref]);          // RFF+ACW:<ref>
// emit_comp!(w, "NAD", ["MS"], [id, "", "293"]);       // NAD+MS+<id>::293
// ```

#[cfg(any(
    feature = "aperak",
    feature = "comdis",
    feature = "iftsta",
    feature = "insrpt",
    feature = "mscons",
    feature = "ordchg",
    feature = "orders",
    feature = "ordrsp",
    feature = "pricat",
    feature = "quotes",
    feature = "remadv",
    feature = "reqote",
    feature = "utilmd",
    feature = "utilts",
))]
macro_rules! emit_seg {
    ($writer:expr, $tag:expr, $($elem:expr),+ $(,)?) => {{
        let elements: &[&str] = &[$($elem),+];
        $writer
            .write_simple($tag, elements)
            .map_err($crate::Error::write)?;
    }};
}

#[cfg(text_builder)]
macro_rules! emit_comp {
    ($writer:expr, $tag:expr, $([$($comp:expr),* $(,)?]),+ $(,)?) => {{
        let elements: &[&[&str]] = &[$(&[$($comp),*]),+];
        $writer
            .write_composites($tag, elements)
            .map_err($crate::Error::write)?;
    }};
}

// The macros reach the sibling builder modules through textual scope — they
// are defined above the `mod` declarations, so no re-export is needed.

/// Write `FTX+<4451>+++<C108>`, the text split into the five `an..512`
/// components the MIG gives DE 4440 (IFTSTA MIG 2.1, ORDRSP MIG 1.4c). A longer
/// text is refused: cut, the counterparty reads a reason nobody wrote.
#[cfg(any(feature = "iftsta", feature = "ordrsp"))]
fn write_text(
    writer: &mut edifact::MessageBuilder,
    qualifier: &str,
    text: &str,
) -> Result<(), crate::Error> {
    let chars: Vec<char> = text.chars().collect();
    let chunks: Vec<String> = chars.chunks(512).map(|c| c.iter().collect()).collect();
    if chunks.len() > 5 {
        return Err(crate::Error::Serialize(format!(
            "FTX+{qualifier} carries at most 2560 characters, the text has {}",
            chars.len()
        )));
    }
    let chunks: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let elements: [&[&str]; 4] = [&[qualifier], &[""], &[""], &chunks];
    writer
        .write_composites("FTX", &elements)
        .map_err(crate::Error::write)
}

/// Write one logical FTX value, using the five DE 4440 slots for SM-PKI names.
#[cfg(any(feature = "reqote", feature = "utilmd"))]
#[must_use = "the name may not fit in C108"]
fn write_free_text(
    writer: &mut edifact::MessageBuilder,
    qualifier: &str,
    mut value: &str,
) -> Result<(), crate::Error> {
    use crate::messages::segments::{NAME_COMPONENT_WIDTH, NAME_COMPONENTS};

    if !matches!(qualifier, "Z23" | "Z24") {
        return writer
            .write_simple("FTX", &[qualifier, "", "", value])
            .map_err(crate::Error::write);
    }

    // Allgemeine Festlegungen 6.1d ch. 6.10 pp. 79–81: a receiver concatenates
    // components directly. A boundary space can disappear during decoding.
    let cannot_partition = || {
        crate::Error::Serialize(format!(
            "FTX+{qualifier} requires a nonempty name in at most five 512-character components without boundary spaces"
        ))
    };
    if value.is_empty() || value.starts_with(' ') || value.ends_with(' ') {
        return Err(cannot_partition());
    }
    let mut parts = Vec::with_capacity(NAME_COMPONENTS);
    loop {
        if parts.len() == NAME_COMPONENTS {
            return Err(cannot_partition());
        }
        let Some((limit, _)) = value.char_indices().nth(NAME_COMPONENT_WIDTH) else {
            parts.push(value);
            break;
        };
        let split = value[..limit]
            .char_indices()
            .map(|(offset, c)| offset + c.len_utf8())
            .rfind(|&at| !value[..at].ends_with(' ') && !value[at..].starts_with(' '))
            .ok_or_else(cannot_partition)?;
        let (part, rest) = value.split_at(split);
        parts.push(part);
        value = rest;
    }
    let elements: &[&[&str]] = &[&[qualifier], &[""], &[""], &parts];
    writer
        .write_composites("FTX", elements)
        .map_err(crate::Error::write)
}

/// Resolve the DE 3055 agency for a party NAD.
///
/// The issuing office follows the **MP-ID**, not the message type or a builder
/// default: BDEW (`293`) for a 13-digit `99…` Strom code, DVGW (`332`) for a
/// `98…` Gas code, GS1 (`9`) for any other GLN. An explicit
/// `sender_agency`/`receiver_agency` override still wins, for the rare party
/// whose registered code list differs from what its number implies.
///
/// A fixed `293` here would put a BDEW code list on every Gas message — which
/// UTILMD AHB Gas G1.1/G1.2 does not define on a party NAD — and contradict the
/// DVGW `502` the same interchange declares in UNB DE 0007.
#[cfg(any(
    feature = "aperak",
    feature = "comdis",
    feature = "iftsta",
    feature = "insrpt",
    feature = "mscons",
    feature = "ordchg",
    feature = "orders",
    feature = "ordrsp",
    feature = "partin",
    feature = "pricat",
    feature = "quotes",
    feature = "remadv",
    feature = "reqote",
    feature = "utilmd",
    feature = "utilts",
))]
pub(crate) fn agency_for(
    explicit: Option<crate::AgencyCode>,
    mp_id: &str,
) -> Result<&'static str, crate::Error> {
    explicit
        .or_else(|| crate::AgencyCode::for_mp_id(mp_id))
        .map(crate::AgencyCode::as_str)
        .ok_or_else(|| {
            crate::Error::Serialize(format!(
                "{mp_id:?} is no MP-ID (BDEW-/DVGW-Codenummer or GLN, 13 digits): the NAD \
                 DE 3055 code list (9, 293, 332) has no agency for it"
            ))
        })
}

/// Select the COM qualifier for an email address `[939]` or international phone number `[940]`.
///
/// # Errors
/// Returns a serialization error when neither format admits the value.
#[cfg(any(feature = "reqote", feature = "quotes", feature = "comdis"))]
#[must_use = "an invalid contact cannot be sent"]
pub fn contact_channel(value: &str) -> Result<&'static str, crate::Error> {
    use crate::profile::formatbedingung::{FormatVerdict, evaluate};
    for (rule, channel) in [("939", "EM"), ("940", "TE")] {
        if evaluate(rule, value, '.') == FormatVerdict::Holds {
            return Ok(channel);
        }
    }
    Err(crate::Error::Serialize(
        "contact_comm must be an email address or an international telephone number".into(),
    ))
}

// ── Sub-modules ───────────────────────────────────────────────────────────────

// The UNB/UNZ envelope is message-type agnostic — every message type needs it,
// so it carries no feature gate.
mod interchange;
pub use interchange::{InterchangeBuilder, unb_qualifier};

#[cfg(feature = "utilmd")]
mod utilmd;
#[cfg(feature = "utilmd")]
pub use utilmd::{UtilmdBuilder, UtilmdTransactionBuilder};

#[cfg(feature = "mscons")]
mod mscons;
#[cfg(feature = "mscons")]
pub use mscons::{
    MSCONS_UNITS, MeteringPointBuilder, MsconsBuilder, QTY_ENERGIE_SUMMIERT, QTY_ERSATZWERT,
    QTY_WAHRER_WERT, is_valid_mscons_unit,
};

#[cfg(feature = "aperak")]
mod aperak;
#[cfg(feature = "aperak")]
pub use aperak::{AperakBuilder, CODES_REQUIRING_ORTSANGABE, requires_ortsangabe};

#[cfg(feature = "contrl")]
mod contrl;
#[cfg(feature = "contrl")]
pub use contrl::{ContrlBuilder, contrl_syntax_error};

#[cfg(feature = "iftsta")]
mod iftsta;
#[cfg(feature = "iftsta")]
pub use iftsta::IftstaBuilder;

#[cfg(feature = "insrpt")]
mod insrpt;
#[cfg(feature = "insrpt")]
pub use insrpt::InsrptBuilder;

#[cfg(feature = "orders")]
mod orders;
#[cfg(feature = "orders")]
pub use orders::{OrdersBuilder, OrdersParty, OrdersPosition};

#[cfg(feature = "partin")]
mod partin;
#[cfg(feature = "partin")]
pub use partin::PartinBuilder;

#[cfg(feature = "reqote")]
mod reqote;
#[cfg(feature = "reqote")]
pub use reqote::ReqoteBuilder;

#[cfg(feature = "remadv")]
mod remadv;
#[cfg(feature = "remadv")]
pub use remadv::{Abweichungsgrund, Positionsfehler, Rechnungsbezug, RemadvBuilder};

#[cfg(feature = "ordchg")]
mod ordchg;
#[cfg(feature = "ordchg")]
pub use ordchg::OrdchgBuilder;

#[cfg(feature = "ordrsp")]
mod ordrsp;
#[cfg(feature = "ordrsp")]
pub use ordrsp::OrdrespBuilder;

#[cfg(feature = "quotes")]
mod quotes;
#[cfg(feature = "quotes")]
pub use quotes::{DauerEinheit, QuotationDocument, QuotesBuilder, quotation_backend_values};

#[cfg(feature = "comdis")]
mod comdis;
#[cfg(feature = "comdis")]
pub use comdis::{ComdisBuilder, InvoiceCorrectness, ValidatedInvoiceCorrectness};

#[cfg(feature = "pricat")]
mod pricat;
#[cfg(feature = "pricat")]
pub use pricat::{PricatBuilder, PricatLineItem, PricatPriceEntry, PricatPriceGroup};

#[cfg(feature = "utilts")]
mod utilts;
#[cfg(feature = "utilts")]
pub use utilts::{
    UtiltsBuilder, UtiltsCalcStep, UtiltsDefinitionBlock, UtiltsEnergyAmountRef, UtiltsUsagePeriod,
    UtiltsVorgang,
};
