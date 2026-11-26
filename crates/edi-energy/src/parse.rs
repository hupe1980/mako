/// Entry points for parsing EDIFACT/EDI@Energy messages.
///
/// # Quick start
///
/// ```no_run
/// use edi_energy::{Platform, EdiEnergyMessage};
///
/// let input = std::fs::read("message.edi").unwrap();
/// let msg = Platform::with_all_profiles().parse(&input).unwrap();
/// if let Some(mt) = msg.try_message_type() { println!("type: {}", mt.as_str()); }
/// let report = msg.validate().unwrap();
/// println!("valid: {}", report.is_valid());
/// ```
use std::io::{BufRead as _, BufReader, Read};

use edifact::{MessageWindows, OwnedSegment, ReaderConfig, from_bufread_with_config};

use crate::{AnyMessage, Error, MessageType};

// ── Security helpers ─────────────────────────────────────────────────────────

/// Sanitize an untrusted release code before including it in any log output.
///
/// Valid BDEW release codes are ≤ 16 ASCII alphanumeric characters plus `.`.
/// Anything outside that set could contain log-injection sequences, ANSI escape
/// codes, or GDPR-sensitive data that must not appear in operator logs.
#[cfg(feature = "tracing")]
fn sanitize_release_code(s: &str) -> std::borrow::Cow<'_, str> {
    const MAX_LEN: usize = 16;
    if s.len() <= MAX_LEN && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(format!("<invalid-code:{} bytes>", s.len()))
    }
}

// ── Character repertoire ─────────────────────────────────────────────────────

/// Decode an interchange from the character repertoire its own `UNB` declares.
///
/// **BDEW `MaKo` interchanges are `UNOC:3`, which is ISO 8859-1 — not UTF-8.** In
/// `UNOC` the `ü` of "Prüfidentifikator" is the single byte `0xFC`, so a
/// conformant German interchange handed straight to a UTF-8 parser is rejected
/// as invalid text. Party names, addresses and `FTX` free text carry umlauts
/// routinely, so this is the common case rather than an edge one.
///
/// [`edifact::decode_interchange`] reads the repertoire out of `UNB` S001
/// DE 0001 and transcodes. It returns [`Cow::Borrowed`] when the payload is
/// already ASCII or `UNOY` (UTF-8), so the zero-copy path is untouched for the
/// interchanges this does not affect — which is most of them.
///
/// `UNOX` and `KECA` are refused by `edifact` rather than mis-decoded; that
/// surfaces here as an ordinary parse error.
///
/// [`Cow::Borrowed`]: std::borrow::Cow::Borrowed
fn decode_repertoire(input: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, Error> {
    edifact::decode_interchange(input).map_err(Error::Parse)
}

// ── PID source lookup ─────────────────────────────────────────────────────────

/// Determine where the Prüfidentifikator lives for the given message type and
/// release by consulting the given profile registry.
///
/// Falls back to [`crate::registry::PidSource::BgmDe1004`] when no profile is
/// registered (feature disabled, unknown release, etc.).  This is safe because
/// the `dispatch_message` path for unknown types ultimately produces
/// [`AnyMessage::Unknown`] regardless.
fn resolve_pid_source(
    msg_type_code: &str,
    assoc_code: &str,
    registry: &crate::registry::ReleaseRegistry,
) -> crate::registry::PidSource {
    MessageType::from_unh_code(msg_type_code)
        .and_then(|mt| {
            let rel = crate::release::Release::new(assoc_code);
            registry.profile(mt, &rel).ok()
        })
        .map(super::registry::Profile::pid_source)
        .unwrap_or_default()
}

/// Same as `resolve_pid_source` but accessible from `light_message.rs`.
pub(crate) fn resolve_pid_source_pub(
    msg_type_code: &str,
    assoc_code: &str,
    registry: &crate::registry::ReleaseRegistry,
) -> crate::registry::PidSource {
    resolve_pid_source(msg_type_code, assoc_code, registry)
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Default per-segment byte limit for [`ParseConfig`].
///
/// 64 KiB matches the built-in limit of `edifact::from_bytes` and guards
/// against maliciously crafted oversized segments.
pub const DEFAULT_MAX_SEGMENT_BYTES: usize = 64 * 1024;

/// Configuration for the EDIFACT byte-slice parser.
///
/// Use [`ParseConfig::default()`] for standard EDI@Energy messages.  The
/// default applies a 64 KiB per-segment limit to protect against `DoS` attacks.
/// To disable the limit entirely (trusted, size-bounded sources only), set
/// `max_segment_bytes` to [`usize::MAX`].
#[derive(Debug, Clone, Copy)]
pub struct ParseConfig {
    /// Maximum number of bytes allowed per EDIFACT segment.
    ///
    /// Defaults to [`DEFAULT_MAX_SEGMENT_BYTES`] (64 KiB).  Set to
    /// [`usize::MAX`] to disable the limit for trusted, bounded inputs.
    pub max_segment_bytes: usize,
    /// Maximum number of segments in the whole interchange.
    ///
    /// `None` by default: no BDEW document caps a segment count, and a single
    /// monthly quarter-hour MSCONS already carries about 9 000 segments (MSCONS
    /// MIG 2.5 lets SG10 repeat 9 999 times per position). Memory is bounded by
    /// [`Self::max_input_bytes`] instead.
    pub max_segments: Option<usize>,
    /// Maximum total input bytes to consume before returning an error —
    /// every byte counts, envelope and whitespace included.
    ///
    /// Defaults to 10 MiB. This is the parser's memory bound: the heap a parse
    /// takes grows with the input bytes, whatever the segment count.
    pub max_input_bytes: Option<usize>,
    /// Maximum number of messages (UNH…UNT pairs) allowed per interchange.
    ///
    /// Defaults to `Some(1000)`.  Set to `None` to disable the limit for
    /// trusted, size-bounded sources only.  A crafted interchange with many
    /// lightweight messages inside the per-message limits can otherwise consume
    /// unbounded memory.
    pub max_messages_per_interchange: Option<usize>,
    /// Stop parsing after this many UNH/UNT message pairs have been read.
    ///
    /// Maps directly to [`edifact::ReaderConfig::max_messages`] (0.11.0+).
    /// Useful for sampling large interchanges — e.g., `max_messages: Some(1)`
    /// extracts only the first message without reading the rest of the file.
    ///
    /// `None` (the default) means no limit.
    pub max_messages: Option<usize>,
    /// Maximum number of bytes within one message, `UNH` to the `UNT`
    /// terminator inclusive; the envelope does not count.
    ///
    /// `None` by default: [`Self::max_input_bytes`] already bounds the whole
    /// interchange. Set, it maps to [`edifact::ReaderConfig::max_message_bytes`]
    /// and a longer message is refused as `E036`
    /// ([`edifact::EdifactError::LimitExceeded`]).
    pub max_message_bytes: Option<u64>,
    /// Reference date used for profile validity lookups during `validate()`.
    ///
    /// When `None` (the default), nothing is disambiguated by date: for a wire
    /// code shared by two Formatversionen the last registered profile wins.
    /// A Formatversion changes at German midnight, so „which day is it" decides
    /// which one applies and this crate will not guess — set it, from
    /// `mako_fristen::heute()` in a service or a fixed date in a test.
    ///
    /// # Example
    /// ```rust
    /// use edi_energy::ParseConfig;
    /// let cfg = ParseConfig::default()
    ///     .with_reference_date(
    ///         time::Date::from_calendar_date(2026, time::Month::January, 1).unwrap()
    ///     );
    /// ```
    pub reference_date: Option<time::Date>,
}

pub(crate) const DEFAULT_MAX_INPUT_BYTES: usize = 10 * 1024 * 1024;

impl Default for ParseConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: DEFAULT_MAX_SEGMENT_BYTES,
            max_segments: None,
            max_input_bytes: Some(DEFAULT_MAX_INPUT_BYTES),
            max_messages_per_interchange: Some(1_000),
            max_message_bytes: None,
            max_messages: None,
            reference_date: None,
        }
    }
}

impl ParseConfig {
    /// Set the reference date used for profile validity lookups during `validate()`.
    ///
    /// See [`ParseConfig::reference_date`] for details.
    #[must_use]
    pub fn with_reference_date(mut self, date: time::Date) -> Self {
        self.reference_date = Some(date);
        self
    }

    pub(crate) fn to_reader_config(self) -> ReaderConfig {
        let mut cfg = ReaderConfig::default().max_segment_bytes(self.max_segment_bytes);
        if let Some(n) = self.max_segments {
            cfg = cfg.max_segments(n);
        }
        if let Some(n) = self.max_input_bytes {
            cfg = cfg.max_input_bytes(n as u64);
        }
        if let Some(n) = self.max_messages {
            cfg = cfg.max_messages(n);
        }
        cfg.max_message_bytes = self.max_message_bytes;
        cfg
    }
}

/// Parse only the UNH/BGM envelope fields from a byte slice, **without**
/// constructing typed message structs.
///
/// Returns a `LightMessage` that exposes message type, release, message
/// reference, and Prüfidentifikator at minimal cost.  Typed field extraction
/// (the `Vec<Dtm>`, `Vec<Nad>`, etc. on concrete message structs) is deferred
/// to `LightMessage::into_message`.
///
/// Use this for routing/forwarding paths that must inspect envelope fields
/// before deciding whether to run full validation or typed access.
///
/// The default [`ParseConfig`] is applied.  For custom limits use
/// [`Parser::parse_envelope_only`].
///
/// # Errors
///
/// Returns `Err` on EDIFACT syntax errors or a missing UNH segment.
pub fn parse_envelope_only(input: &[u8]) -> Result<crate::light_message::LightMessage, Error> {
    let cfg = ParseConfig::default().to_reader_config();
    let input = decode_repertoire(input)?;
    let segments: Vec<OwnedSegment> = edifact::from_reader_with_config(input.as_ref(), cfg)
        .collect::<Result<_, _>>()
        .map_err(Error::Parse)?;
    crate::light_message::LightMessage::from_segments(
        segments,
        crate::registry::ReleaseRegistry::global(),
    )
}

/// Parse a single EDIFACT message from a byte slice using the global registry.
///
/// Applies the default [`ParseConfig`] limits.  For custom limits or a custom
/// registry, use [`Parser`] directly.
///
/// # Errors
///
/// Returns `Err` on EDIFACT syntax errors, unknown message type, or profile
/// lookup failure.
pub fn parse(input: &[u8]) -> Result<AnyMessage, Error> {
    parse_with_registry(
        input,
        ParseConfig::default(),
        crate::registry::ReleaseRegistry::global(),
    )
}

/// Parse a single message using an explicit registry.
///
/// Used by [`Platform::parse`] to avoid the global-registry singleton.
/// Enforce BDEW Allgemeine Festlegungen Kap. 2.13 on one message.
///
/// > "Die im UNB- und NAD-Segment für den Absender / Empfänger verwendeten
/// > MP-ID sind identisch."
///
/// Checked at parse time because the envelope and the message disagreeing is an
/// interchange-level defect, and because it is an authorisation boundary: the
/// transport authenticates the *envelope* sender while business logic reads
/// `NAD`, so a tolerated mismatch lets an authenticated partner attribute a
/// message to a different market participant.
///
/// A party absent from either side is not a mismatch — some profiles omit one,
/// and whether that is legal is an AHB question.
pub(crate) fn check_interchange_party_identity(
    unb_sender: &str,
    unb_receiver: &str,
    message: &AnyMessage,
    message_index: usize,
) -> Result<(), Error> {
    for (unb_id, nad_id, qualifier, nad_qualifier) in [
        (unb_sender, message.nad_sender(), "DE0004", "MS"),
        (unb_receiver, message.nad_receiver(), "DE0010", "MR"),
    ] {
        let Some(nad_id) = nad_id else { continue };
        if unb_id.is_empty() || nad_id.is_empty() || unb_id == nad_id {
            continue;
        }
        return Err(Error::InterchangePartyMismatch {
            qualifier,
            nad_qualifier,
            unb_id: unb_id.to_owned(),
            nad_id: nad_id.to_owned(),
            message_index,
        });
    }
    Ok(())
}

/// A buffered `reader` and the decimal mark its `UNA` declares.
///
/// The `UNA` is ASCII and leads the input, so the first buffer holds it. An
/// input whose first read is shorter than a `UNA` reads as `.`, and a `,`
/// value then fails closed under it.
fn peek_decimal_mark<R: Read>(reader: R) -> (char, BufReader<R>) {
    let mut buffered = BufReader::new(reader);
    let mark = buffered
        .fill_buf()
        .map_or('.', crate::decimal::una_decimal_mark);
    (mark, buffered)
}

pub(crate) fn parse_with_registry(
    input: &[u8],
    config: ParseConfig,
    registry: &crate::registry::ReleaseRegistry,
) -> Result<AnyMessage, Error> {
    let cfg = config.to_reader_config();
    let decimal_mark = crate::decimal::una_decimal_mark(input);
    let input = decode_repertoire(input)?;
    let segments: Vec<OwnedSegment> = edifact::from_reader_with_config(input.as_ref(), cfg)
        .collect::<Result<_, _>>()
        .map_err(Error::Parse)?;
    // Kap. 2.13 — read the envelope parties before `dispatch_message` consumes the
    // segments; an interchange-less message simply has no UNB and is skipped.
    let (unb_sender, unb_receiver) = segments
        .iter()
        .find(|s| s.tag == "UNB")
        .map(|unb| {
            (
                unb.component_str(1, 0).unwrap_or("").to_owned(),
                unb.component_str(2, 0).unwrap_or("").to_owned(),
            )
        })
        .unwrap_or_default();

    let message = dispatch_message_in(segments, registry, config.reference_date, decimal_mark)?;
    check_interchange_party_identity(&unb_sender, &unb_receiver, &message, 0)?;
    Ok(message)
}

/// Parse all messages from an interchange using the global registry.
///
/// Parse all EDIFACT messages from an interchange reader using the global registry.
///
/// Applies the default [`ParseConfig`] limits.  For custom limits, use
/// [`Parser::parse_interchange`].
///
/// # Errors
///
/// Each item in the iterator is a `Result`; parse errors or unknown message
/// types are surfaced per-message rather than aborting the whole interchange.
pub fn parse_interchange(reader: impl Read) -> impl Iterator<Item = Result<AnyMessage, Error>> {
    parse_interchange_with_registry(reader, ParseConfig::default())
}

/// Parse all messages from an interchange using the global registry.
///
/// Used by the free-function API with the global singleton.  Delegates to
/// `parse_interchange_impl` with the global `Arc`.
pub(crate) fn parse_interchange_with_registry(
    reader: impl Read,
    config: ParseConfig,
) -> impl Iterator<Item = Result<AnyMessage, Error>> {
    parse_interchange_impl(
        reader,
        config,
        std::sync::Arc::clone(crate::registry::ReleaseRegistry::global_arc()),
    )
}

/// Shared implementation for both the `&'static` and `Arc`-owned registry paths.
///
/// Holds the `max_messages_per_interchange` / `map` logic once, for both
/// `parse_interchange_with_registry` and `parse_interchange_with_arc_registry`.
pub(crate) fn parse_interchange_impl(
    reader: impl Read,
    config: ParseConfig,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
) -> impl Iterator<Item = Result<AnyMessage, Error>> {
    let limit = config.max_messages_per_interchange;
    let reference_date = config.reference_date;
    let cfg = config.to_reader_config();

    // Streaming counterpart of `decode_repertoire`: buffer only far enough to
    // find the `UNB`, then stream the rest through the decoder for the
    // repertoire it declares. Constant memory is preserved — the whole point of
    // this path — so a `UNOC` interchange never has to be read into memory to
    // be transcoded.
    //
    // A decode failure yields one `Err` and no messages, rather than an empty
    // stream that reads as "the interchange was fine and contained nothing".
    let (decimal_mark, reader) = peek_decimal_mark(reader);
    let (decoded, fatal) = match edifact::decode_reader(reader) {
        Ok(d) => (Some(d), None),
        Err(e) => (None, Some(Error::Parse(e))),
    };

    fatal
        .map(Err)
        .into_iter()
        .chain(decoded.into_iter().flat_map(move |d| {
            let registry = std::sync::Arc::clone(&registry);
            MessageWindows::new(from_bufread_with_config(BufReader::new(d), cfg))
                .enumerate()
                .map(move |(index, window)| {
                    if let Some(lim) = limit
                        && index >= lim
                    {
                        return Err(Error::TooManyMessages { limit: lim });
                    }
                    let window = window.map_err(Error::Parse)?;
                    dispatch_message_in(window.segments, &registry, reference_date, decimal_mark)
                })
        }))
}

/// Parse all messages from an interchange using an `Arc`-owned registry.
///
/// Used by [`Platform::parse_interchange`] to avoid the `'static` bound on
/// the free-function variant.  Delegates to `parse_interchange_impl`.
pub(crate) fn parse_interchange_with_arc_registry(
    reader: impl Read,
    config: ParseConfig,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
) -> impl Iterator<Item = Result<AnyMessage, Error>> {
    parse_interchange_impl(reader, config, registry)
}

/// Shared implementation for the buffered (header-first, lazy-messages) path.
///
/// Used by [`Parser::parse_interchange_buffered`] with the global Arc and by
/// [`Platform`](crate::Platform) with its own isolated registry.  Holds the full
/// segment Vec in memory for the lifetime of the returned [`InterchangeIter`].
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(skip(reader, config, registry))
)]
pub(crate) fn parse_interchange_buffered_impl(
    reader: impl Read,
    config: ParseConfig,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
) -> Result<(crate::interchange::InterchangeHeader, InterchangeIter), Error> {
    let cfg = config.to_reader_config();
    let (decimal_mark, reader) = peek_decimal_mark(reader);
    let decoded = edifact::decode_reader(reader).map_err(Error::Parse)?;
    let segments: Vec<OwnedSegment> = from_bufread_with_config(BufReader::new(decoded), cfg)
        .collect::<Result<_, _>>()
        .map_err(Error::Parse)?;

    // Parse UNB header eagerly so callers can route before deserialising messages.
    let header = parse_interchange_header_from_segments(&segments)?;

    let unz_ref = segments
        .iter()
        .rfind(|s| s.tag == "UNZ")
        .and_then(|unz| unz.element_str(1))
        .map(str::to_owned);
    let declared_count = segments
        .iter()
        .rfind(|s| s.tag == "UNZ")
        .and_then(|unz| unz.element_str(0))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let msg_iter = MessageWindows::new(segments.into_iter().map(
        Ok::<_, edifact::EdifactError>
            as fn(OwnedSegment) -> Result<OwnedSegment, edifact::EdifactError>,
    ));

    let iter = InterchangeIter {
        inner: msg_iter,
        header: header.clone(),
        registry,
        limit: config.max_messages_per_interchange,
        index: 0,
        actual_count: 0,
        declared_count,
        unz_ref,
        unz_checked: false,
        done: false,
        reference_date: config.reference_date,
        decimal_mark,
    };

    Ok((header, iter))
}

// ── Parser struct ────────────────────────────────────────────────────────────

/// A configured parser for EDI@Energy messages and interchanges.
///
/// The primary API for parsing with custom [`ParseConfig`] — segment limits, a
/// reference date, or the interchange paths. Construct with [`Parser::new`]
/// (default config) or [`Parser::with_config`].
///
/// # Example
///
/// ```no_run
/// use edi_energy::{Parser, ParseConfig};
///
/// let config = ParseConfig { max_segments: Some(5_000), ..ParseConfig::default() };
/// let parser = Parser::with_config(config);
///
/// // Single message from bytes
/// let msg = parser.parse(b"UNH+1+UTILMD:D:11A:UN:S2.1'...")?;
///
/// // Single message from a reader
/// let reader = std::fs::File::open("message.edi")?;
/// let msg = parser.parse_reader(reader)?;
///
/// // Interchange — lazy iterator
/// let reader = std::fs::File::open("interchange.edi")?;
/// for result in parser.parse_interchange(reader) {
///     let _msg: edi_energy::AnyMessage = result?;
/// }
///
/// // Interchange — envelope first, messages lazily
/// let reader = std::fs::File::open("interchange.edi")?;
/// let (header, iter) = parser.parse_interchange_buffered(reader)?;
/// println!("sender: {}", header.sender_id);
/// for result in iter { let env = result?; }
///
/// // Interchange — fully materialise into ParsedInterchange
/// let reader = std::fs::File::open("interchange.edi")?;
/// let ic = parser.parse_interchange_full(reader)?;
/// assert!(ic.is_structurally_valid());
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
pub struct Parser {
    config: ParseConfig,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    /// Create a `Parser` with the default [`ParseConfig`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: ParseConfig::default(),
        }
    }

    /// Create a `Parser` with the given [`ParseConfig`].
    #[must_use]
    pub fn with_config(config: ParseConfig) -> Self {
        Self { config }
    }

    /// Parse a single EDI@Energy message from an in-memory byte slice.
    ///
    /// # Errors
    ///
    /// Returns `Err` on EDIFACT syntax errors or unknown message type.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(skip(self, input), fields(bytes = input.len()))
    )]
    pub fn parse(&self, input: &[u8]) -> Result<AnyMessage, Error> {
        parse_with_registry(
            input,
            self.config,
            crate::registry::ReleaseRegistry::global(),
        )
    }

    /// Parse a single EDI@Energy message from a [`Read`] source.
    ///
    /// Reads the entire source into a segment list, then dispatches to the
    /// appropriate typed message variant.  For `&[u8]` inputs, prefer
    /// [`Parser::parse`] to avoid the buffered read.
    ///
    /// # Errors
    ///
    /// Returns `Err` on I/O errors, EDIFACT syntax errors, or unknown message type.
    pub fn parse_reader(&self, reader: impl Read) -> Result<AnyMessage, Error> {
        let cfg = self.config.to_reader_config();
        let (decimal_mark, reader) = peek_decimal_mark(reader);
        // Transcode from the declared repertoire, as the byte-slice paths do:
        // reading a `UNOC:3` interchange as UTF-8 rejects any message with an
        // umlaut in a party name, which is most of them.
        let decoded = edifact::decode_reader(reader).map_err(Error::Parse)?;
        let segments: Vec<OwnedSegment> = from_bufread_with_config(BufReader::new(decoded), cfg)
            .collect::<Result<_, _>>()
            .map_err(Error::Parse)?;
        dispatch_message_in(
            segments,
            crate::registry::ReleaseRegistry::global(),
            self.config.reference_date,
            decimal_mark,
        )
    }

    /// Parse only the UNH/BGM envelope fields from a byte slice, without
    /// constructing typed message structs.
    ///
    /// Returns a `LightMessage` that exposes message type, release, message
    /// reference, and Prüfidentifikator at minimal cost (~zero allocation beyond
    /// the raw segment buffer).  Useful for routing and forwarding paths that
    /// must inspect envelope fields before deciding whether to run full validation.
    ///
    /// Call `LightMessage::into_message` when full typed access is needed.
    ///
    /// # Errors
    ///
    /// Returns `Err` on EDIFACT syntax errors or a missing UNH segment.
    pub fn parse_envelope_only(
        &self,
        input: &[u8],
    ) -> Result<crate::light_message::LightMessage, Error> {
        let cfg = self.config.to_reader_config();
        let input = decode_repertoire(input)?;
        let segments: Vec<OwnedSegment> = edifact::from_reader_with_config(input.as_ref(), cfg)
            .collect::<Result<_, _>>()
            .map_err(Error::Parse)?;
        crate::light_message::LightMessage::from_segments(
            segments,
            crate::registry::ReleaseRegistry::global(),
        )
    }

    /// Parse all messages from an EDIFACT interchange (lazy iterator).
    ///
    /// Returns a lazy iterator yielding one `Result<AnyMessage, Error>` per
    /// UNH…UNT message window.  The UNB/UNZ envelope is consumed but not
    /// preserved; use [`Parser::parse_interchange_buffered`] or
    /// [`Parser::parse_interchange_full`] when the envelope is needed.
    ///
    /// The `max_messages_per_interchange` from the parser's [`ParseConfig`]
    /// (default: 1 000) is enforced.  Override via [`Parser::with_config`].
    ///
    /// # Errors
    ///
    /// Each iterator item is `Result<AnyMessage, Error>`.
    /// - [`Error::Parse`] — I/O or EDIFACT syntax error.
    /// - [`Error::TooManyMessages`] — interchange exceeds the configured
    ///   message limit (`ParseConfig::max_messages_per_interchange`).
    pub fn parse_interchange(
        &self,
        reader: impl Read,
    ) -> impl Iterator<Item = Result<AnyMessage, Error>> {
        parse_interchange_with_registry(reader, self.config)
    }

    /// Parse an EDIFACT interchange, returning the `InterchangeHeader` eagerly
    /// and messages lazily via [`InterchangeIter`].
    ///
    /// **Segment tokenization is eager** — the entire input is tokenized into a
    /// `Vec<OwnedSegment>` before this method returns.  **Message deserialization
    /// is lazy** — typed struct construction is deferred to each `next()` call.
    ///
    /// This is the recommended path for AS4 adapters that must inspect the
    /// UNB sender/receiver GLN and decide whether to process a message before
    /// paying the deserialization cost.
    ///
    /// The `max_messages_per_interchange` from the parser's [`ParseConfig`]
    /// (default: 1 000) is enforced during iteration.
    ///
    /// # Errors
    ///
    /// Returns `Err` eagerly on I/O errors, syntax errors, or a missing UNB.
    /// Per-message errors and [`Error::TooManyMessages`] are returned as
    /// `Err` iterator items from the returned [`InterchangeIter`].
    pub fn parse_interchange_buffered(
        &self,
        reader: impl Read,
    ) -> Result<(crate::interchange::InterchangeHeader, InterchangeIter), Error> {
        parse_interchange_buffered_impl(
            reader,
            self.config,
            std::sync::Arc::clone(crate::registry::ReleaseRegistry::global_arc()),
        )
    }

    /// Read only the interchange header — the `UNB` envelope.
    ///
    /// Independent of whether the messages inside parse. The envelope carries
    /// the facts a receiver has to act on before it looks at any message: who
    /// sent it, its control reference, and `DE 0035` — the test indicator a
    /// production endpoint must refuse (Allgemeine Festlegungen Kap. 3). Deciding
    /// those from a full parse makes them conditional on every message being
    /// well formed, so one malformed message inside a test interchange would
    /// let the whole thing through.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the bytes are not decodable EDIFACT at all, or carry
    /// no `UNB`.
    pub fn parse_interchange_header(
        &self,
        reader: impl Read,
    ) -> Result<crate::interchange::InterchangeHeader, Error> {
        let reader_cfg = self.config.to_reader_config();
        let decoded = edifact::decode_reader(BufReader::new(reader)).map_err(Error::Parse)?;
        let segments: Vec<OwnedSegment> =
            from_bufread_with_config(BufReader::new(decoded), reader_cfg)
                .collect::<Result<_, _>>()
                .map_err(Error::Parse)?;
        parse_interchange_header_from_segments(&segments)
    }

    /// Fully parse an EDIFACT interchange into a `ParsedInterchange`, materialising
    /// all messages eagerly.
    ///
    /// Use this when you need all messages and the UNB/UNZ envelope together.  For
    /// large interchanges prefer [`Parser::parse_interchange_buffered`] to keep memory
    /// usage proportional to the number of messages you actually need.
    ///
    /// Validates the UNZ control reference and message count before returning.
    ///
    /// # Errors
    ///
    /// Returns `Err` on I/O errors, syntax errors, envelope structural errors
    /// (missing UNB/UNZ, mismatched control reference or count), or individual
    /// message parse errors.
    pub fn parse_interchange_full(
        &self,
        reader: impl Read,
    ) -> Result<crate::interchange::ParsedInterchange, Error> {
        let reader_cfg = self.config.to_reader_config();
        let (decimal_mark, reader) = peek_decimal_mark(reader);
        let decoded = edifact::decode_reader(reader).map_err(Error::Parse)?;
        let segments: Vec<OwnedSegment> =
            from_bufread_with_config(BufReader::new(decoded), reader_cfg)
                .collect::<Result<_, _>>()
                .map_err(Error::Parse)?;
        parse_interchange_full_from_segments(segments, &self.config, decimal_mark)
    }
}

/// Lazy iterator over [`MessageEnvelope`][crate::interchange::MessageEnvelope]s
/// from a parsed EDIFACT interchange.
///
/// Returned by [`Parser::parse_interchange_buffered`].
///
/// After all messages are yielded, the iterator emits one final `Err` item if
/// the UNZ control reference or message count is mismatched; after that it
/// returns `None` permanently.
pub struct InterchangeIter {
    #[expect(
        clippy::type_complexity,
        reason = "the type is spelled once, where it is used"
    )]
    inner: MessageWindows<
        'static,
        std::iter::Map<
            std::vec::IntoIter<OwnedSegment>,
            fn(OwnedSegment) -> Result<OwnedSegment, edifact::EdifactError>,
        >,
    >,
    header: crate::interchange::InterchangeHeader,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
    limit: Option<usize>,
    index: usize,
    actual_count: usize,
    declared_count: usize,
    unz_ref: Option<String>,
    unz_checked: bool,
    done: bool,
    reference_date: Option<time::Date>,
    decimal_mark: char,
}

impl Iterator for InterchangeIter {
    type Item = Result<crate::interchange::MessageEnvelope, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }

        // Try to advance the message window iterator.
        if let Some(window_result) = self.inner.next() {
            let index = self.index;
            self.index += 1;
            self.actual_count += 1;

            // Check per-interchange message limit.
            if let Some(lim) = self.limit
                && index >= lim
            {
                self.done = true;
                return Some(Err(Error::TooManyMessages { limit: lim }));
            }

            let result = (|| {
                let window = window_result.map_err(Error::Parse)?;
                let message = dispatch_message_in(
                    window.segments,
                    &self.registry,
                    self.reference_date,
                    self.decimal_mark,
                )?;
                // Kap. 2.13 is an authorisation boundary, so it holds on every path
                // that yields a message.
                check_interchange_party_identity(
                    self.header.sender_id.as_ref(),
                    self.header.receiver_id.as_ref(),
                    &message,
                    index,
                )?;
                Ok(crate::interchange::MessageEnvelope {
                    message,
                    header: self.header.clone(),
                    message_index: index,
                })
            })();
            Some(result)
        } else {
            // All message windows exhausted — check UNZ.
            if self.unz_checked {
                self.done = true;
                return None;
            }
            self.unz_checked = true;
            // Validate UNZ control reference.
            if let Some(ref uref) = self.unz_ref
                && !uref.is_empty()
                && uref.as_str() != self.header.control_ref.as_ref()
            {
                self.done = true;
                return Some(Err(Error::InterchangeRefMismatch {
                    unb_ref: self.header.control_ref.to_string(),
                    unz_ref: uref.clone(),
                }));
            }
            // Validate UNZ message count.
            if self.declared_count != 0 && self.declared_count != self.actual_count {
                self.done = true;
                return Some(Err(Error::InterchangeCountMismatch {
                    declared: self.declared_count,
                    actual: self.actual_count,
                }));
            }
            self.done = true;
            None
        }
    }
}

/// Extract the [`InterchangeHeader`][crate::interchange::InterchangeHeader] from
/// the UNB segment in a segment list.
fn parse_interchange_header_from_segments(
    segments: &[OwnedSegment],
) -> Result<crate::interchange::InterchangeHeader, Error> {
    use crate::interchange::InterchangeHeader;
    let unb = segments
        .iter()
        .find(|s| s.tag == "UNB")
        .ok_or(Error::MissingSegment("UNB"))?;

    let syntax_id = unb.component_str(0, 0).unwrap_or("UNOC").to_owned();
    let syntax_version: u8 = unb
        .component_str(0, 1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let sender_id = unb.component_str(1, 0).unwrap_or("").to_owned();
    let sender_qualifier = unb.component_str(1, 1).unwrap_or("").to_owned();
    let receiver_id = unb.component_str(2, 0).unwrap_or("").to_owned();
    let receiver_qualifier = unb.component_str(2, 1).unwrap_or("").to_owned();
    let transmission_datetime = parse_unb_datetime(
        unb.component_str(3, 0).unwrap_or(""),
        unb.component_str(3, 1).unwrap_or(""),
    );
    let control_ref = unb.element_str(4).unwrap_or("").to_owned();
    let test_indicator = unb.element_str(10).is_some_and(|v| v.trim() == "1");

    Ok(InterchangeHeader {
        sender_id: sender_id.into_boxed_str(),
        sender_qualifier: sender_qualifier.into_boxed_str(),
        receiver_id: receiver_id.into_boxed_str(),
        receiver_qualifier: receiver_qualifier.into_boxed_str(),
        transmission_datetime,
        control_ref: control_ref.into_boxed_str(),
        syntax_id: syntax_id.into_boxed_str(),
        syntax_version,
        test_indicator,
    })
}

/// Core implementation: parse UNB+UNZ envelope and all messages from a flat segment list.
fn parse_interchange_full_from_segments(
    segments: Vec<OwnedSegment>,
    config: &ParseConfig,
    decimal_mark: char,
) -> Result<crate::interchange::ParsedInterchange, Error> {
    Ok(with_decimal_mark(
        parse_interchange_full_from_segments_with_registry(
            segments,
            config,
            std::sync::Arc::clone(crate::registry::ReleaseRegistry::global_arc()),
        )?,
        decimal_mark,
    ))
}

/// `interchange` with the decimal mark its `UNA` declares recorded on every
/// message.
fn with_decimal_mark(
    mut interchange: crate::interchange::ParsedInterchange,
    decimal_mark: char,
) -> crate::interchange::ParsedInterchange {
    for envelope in &mut interchange.messages {
        envelope.message.set_decimal_mark(decimal_mark);
    }
    interchange
}

/// Arc-registry variant used by [`Platform::parse_interchange_full`].
pub(crate) fn parse_interchange_full_with_arc_registry(
    data: &[u8],
    config: ParseConfig,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
) -> Result<crate::interchange::ParsedInterchange, Error> {
    let cfg = config.to_reader_config();
    let decimal_mark = crate::decimal::una_decimal_mark(data);
    let data = decode_repertoire(data)?;
    let segments: Vec<OwnedSegment> = edifact::from_reader_with_config(data.as_ref(), cfg)
        .collect::<Result<_, _>>()
        .map_err(Error::Parse)?;
    Ok(with_decimal_mark(
        parse_interchange_full_from_segments_with_registry(segments, &config, registry)?,
        decimal_mark,
    ))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn parse_interchange_full_from_segments_with_registry(
    segments: Vec<OwnedSegment>,
    config: &ParseConfig,
    registry: std::sync::Arc<crate::registry::ReleaseRegistry>,
) -> Result<crate::interchange::ParsedInterchange, Error> {
    use crate::interchange::{InterchangeHeader, MessageEnvelope, ParsedInterchange};

    // ── Parse UNB ──────────────────────────────────────────────────────────────
    let unb = segments
        .iter()
        .find(|s| s.tag == "UNB")
        .ok_or(Error::MissingSegment("UNB"))?;

    // S001: syntax identifier composite — components: [syntax_id, syntax_version]
    let syntax_id = unb.component_str(0, 0).unwrap_or("UNOC").to_owned();
    let syntax_version: u8 = unb
        .component_str(0, 1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);

    // S002 sender — [0004 identification, 0007 qualifier, 0008 reverse routing].
    // The qualifier is the *second* component (ISO 9735-1 S002); the third is
    // the reverse-routing address, which BDEW interchanges omit.
    let sender_id = unb.component_str(1, 0).unwrap_or("").to_owned();
    let sender_qualifier = unb.component_str(1, 1).unwrap_or("").to_owned();

    // S003 receiver — [0010 identification, 0007 qualifier, 0014 routing].
    let receiver_id = unb.component_str(2, 0).unwrap_or("").to_owned();
    let receiver_qualifier = unb.component_str(2, 1).unwrap_or("").to_owned();

    // S004: date+time of preparation — components: [date (YYMMDD), time (HHMM)]
    let transmission_datetime = parse_unb_datetime(
        unb.component_str(3, 0).unwrap_or(""),
        unb.component_str(3, 1).unwrap_or(""),
    );

    // DE 0020: interchange control reference
    let control_ref = unb.element_str(4).unwrap_or("").to_owned();

    #[cfg(feature = "tracing")]
    let _span = tracing::debug_span!(
        "parse_interchange",
        sender = %sender_id,
        receiver = %receiver_id,
        control_ref = %control_ref,
        segment_count = segments.len(),
    )
    .entered();

    // DE 0035: test indicator.  "1" = test message; absent or any other value = production.
    // Per Allgemeine Festlegungen V6.1d Kap. 3: test messages must not be processed as production.
    let test_indicator = unb.element_str(10).is_some_and(|v| v.trim() == "1");

    let header = InterchangeHeader {
        sender_id: sender_id.into_boxed_str(),
        sender_qualifier: sender_qualifier.into_boxed_str(),
        receiver_id: receiver_id.into_boxed_str(),
        receiver_qualifier: receiver_qualifier.into_boxed_str(),
        transmission_datetime,
        control_ref: control_ref.into_boxed_str(),
        syntax_id: syntax_id.into_boxed_str(),
        syntax_version,
        test_indicator,
    };

    // ── Parse UNZ ─────────────────────────────────────────────────────────────
    let unz_seg = segments.iter().rfind(|s| s.tag == "UNZ");
    let (trailer_ref, declared_message_count) = match unz_seg {
        Some(unz_seg) => {
            let count: usize = unz_seg
                .element_str(0)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let tref = unz_seg.element_str(1).unwrap_or("").to_owned();
            (tref.into_boxed_str(), count)
        }
        None => ("".into(), 0),
    };

    // ── Dispatch all messages using MessageWindows ────────────────────────
    let msg_iter =
        edifact::MessageWindows::new(segments.into_iter().map(Ok::<_, edifact::EdifactError>));

    let mut messages: Vec<MessageEnvelope> = Vec::new();
    for (index, window_result) in msg_iter.enumerate() {
        // enforce max_messages_per_interchange before parsing the next message.
        if let Some(limit) = config.max_messages_per_interchange
            && index >= limit
        {
            return Err(Error::TooManyMessages { limit });
        }
        let window = window_result.map_err(Error::Parse)?;
        let message = dispatch_message_on_date(window.segments, &registry, config.reference_date)?;
        messages.push(MessageEnvelope {
            message,
            header: header.clone(),
            message_index: index,
        });
    }

    // Kap. 2.13 — every message's NAD parties must match the envelope.
    for (index, envelope) in messages.iter().enumerate() {
        check_interchange_party_identity(
            header.sender_id.as_ref(),
            header.receiver_id.as_ref(),
            &envelope.message,
            index,
        )?;
    }

    // validate UNZ control reference matches UNB control reference.
    if !trailer_ref.is_empty() && trailer_ref.as_ref() != header.control_ref.as_ref() {
        return Err(Error::InterchangeRefMismatch {
            unb_ref: header.control_ref.to_string(),
            unz_ref: trailer_ref.to_string(),
        });
    }

    // validate UNZ message count matches actual message count.
    if declared_message_count != 0 && declared_message_count != messages.len() {
        return Err(Error::InterchangeCountMismatch {
            declared: declared_message_count,
            actual: messages.len(),
        });
    }

    Ok(ParsedInterchange {
        header,
        messages,
        trailer_ref,
        declared_message_count,
    })
}

/// Parse a UNB S004 date+time into an `OffsetDateTime`.
///
/// EDIFACT date format: `YYMMDD` or `YYYYMMDD`; time format: `HHMM` or `HHMMSS`.
///
/// Digits are verified before anything is sliced: these strings come from the
/// wire, and a byte-index split like `&date[0..2]` panics inside a multi-byte
/// character — `"aé345"` is six bytes and takes the `YYMMDD` branch.
pub(crate) fn parse_unb_datetime(date: &str, time: &str) -> Option<time::OffsetDateTime> {
    use time::{Date, Month, PrimitiveDateTime, Time, UtcOffset};

    fn digits(s: &str, len: usize) -> Option<&str> {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit())).then_some(s)
    }

    let (year, month_n, day) = match date.len() {
        // YYMMDD — YY is 20YY, which BDEW interchanges have used since 2000.
        6 => {
            let d = digits(date, 6)?;
            (
                2000 + d[0..2].parse::<i32>().ok()?,
                d[2..4].parse::<u8>().ok()?,
                d[4..6].parse::<u8>().ok()?,
            )
        }
        8 => {
            let d = digits(date, 8)?;
            (
                d[0..4].parse::<i32>().ok()?,
                d[4..6].parse::<u8>().ok()?,
                d[6..8].parse::<u8>().ok()?,
            )
        }
        _ => return None,
    };

    let d = Date::from_calendar_date(year, Month::try_from(month_n).ok()?, day).ok()?;

    let (hh, mi, ss) = match time.len() {
        4 => {
            let t = digits(time, 4)?;
            (
                t[0..2].parse::<u8>().ok()?,
                t[2..4].parse::<u8>().ok()?,
                0u8,
            )
        }
        6 => {
            let t = digits(time, 6)?;
            (
                t[0..2].parse::<u8>().ok()?,
                t[2..4].parse::<u8>().ok()?,
                t[4..6].parse::<u8>().ok()?,
            )
        }
        _ => return None,
    };

    let t = Time::from_hms(hh, mi, ss).ok()?;
    Some(PrimitiveDateTime::new(d, t).assume_offset(UtcOffset::UTC))
}

// ── Dispatch ─────────────────────────────────────────────────────────────────

/// Inspect the UNH segment and dispatch to the correct [`AnyMessage`] variant,
/// using the provided registry to look up PID source strategies.
pub(crate) fn dispatch_message(
    segments: Vec<OwnedSegment>,
    registry: &crate::registry::ReleaseRegistry,
) -> Result<AnyMessage, Error> {
    dispatch_message_on_date(segments, registry, None)
}

/// `dispatch_message_on_date`, recording the interchange's decimal mark
/// ([`crate::una_decimal_mark`]) on the message.
pub(crate) fn dispatch_message_in(
    segments: Vec<OwnedSegment>,
    registry: &crate::registry::ReleaseRegistry,
    reference_date: Option<time::Date>,
    decimal_mark: char,
) -> Result<AnyMessage, Error> {
    let mut message = dispatch_message_on_date(segments, registry, reference_date)?;
    message.set_decimal_mark(decimal_mark);
    Ok(message)
}

/// `dispatch_message`, recording the date `validate()` will resolve profiles at.
pub(crate) fn dispatch_message_on_date(
    segments: Vec<OwnedSegment>,
    registry: &crate::registry::ReleaseRegistry,
    reference_date: Option<time::Date>,
) -> Result<AnyMessage, Error> {
    // Locate the UNH segment (always the second segment after UNB).
    // Extract all needed strings before releasing the borrow so `segments` can
    // be moved into the concrete message constructor below.
    let (message_ref, msg_type_code, assoc_code) = {
        let unh = segments
            .iter()
            .find(|s| s.tag == "UNH")
            .ok_or(Error::MissingSegment("UNH"))?;

        let message_ref = unh.element_str(0).unwrap_or_default().to_owned();
        // S009 composite — element 1:
        //   component 0: DE 0065 — message type (e.g. "UTILMD")
        //   component 4: DE 0057 — association assigned code (e.g. "5.5.3a")
        let msg_type_code = unh
            .component_str(1, 0)
            .ok_or(Error::MalformedSegment("UNH"))?
            .to_owned();
        let assoc_code = unh.component_str(1, 4).unwrap_or_default().to_owned();
        (message_ref, msg_type_code, assoc_code)
    };

    // Shared with the envelope-only routing path and the typed-message path, so
    // all three resolve the same code. See `pid_scan` for why both locations
    // are read.
    let pruefidentifikator: Option<u32> = crate::pid_scan::detect(
        &segments,
        resolve_pid_source(&msg_type_code, &assoc_code, registry),
    );

    // Warn when the association code is not one of the recognised EDI@Energy release
    // patterns.  An `Opaque` release will cause `validate()` to return
    // `ProfileNotFound`; surfacing the warning here makes it easier to diagnose.
    if matches!(
        crate::release::Release::new(&assoc_code).kind(),
        crate::release::ReleaseKind::Opaque(_)
    ) {
        // Sanitize the release code before including it in any log output.
        // Valid BDEW codes are ≤ 16 ASCII alphanumeric chars plus '.'; anything
        // else may contain log-injection sequences or GDPR-sensitive data.
        // Only under `tracing`. The condition is observable without it — the
        // release parses as `ReleaseKind::Opaque` and `validate()` returns
        // `ProfileNotFound` — and a library writing to stderr cannot be
        // filtered, rate-limited or routed.
        #[cfg(feature = "tracing")]
        {
            let safe_code = sanitize_release_code(&assoc_code);
            tracing::warn!(
                release = %safe_code,
                "unrecognised EDI@Energy release code — validate() will return ProfileNotFound"
            );
        }
    } else {
        #[cfg(feature = "tracing")]
        tracing::debug!(
            message_type = %msg_type_code,
            release = %assoc_code,
            segment_count = segments.len(),
            "parsed EDIFACT message"
        );
    }

    let mut message = dispatch_by_type(
        &msg_type_code,
        segments,
        message_ref,
        assoc_code,
        pruefidentifikator,
    )?;
    if let Some(date) = reference_date {
        message.set_reference_date(date);
    }
    Ok(message)
}

/// Dispatch to a concrete `AnyMessage` variant based on the decoded type code.
#[allow(
    unused_variables,
    reason = "params unused when all features are disabled"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
)]
fn dispatch_by_type(
    msg_type_code: &str,
    segments: Vec<OwnedSegment>,
    message_ref: String,
    assoc_code: String,
    pruefidentifikator: Option<u32>,
) -> Result<AnyMessage, Error> {
    match msg_type_code {
        #[cfg(feature = "utilmd")]
        "UTILMD" => Ok(AnyMessage::Utilmd(
            crate::messages::utilmd::UtilmdMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "mscons")]
        "MSCONS" => Ok(AnyMessage::Mscons(
            crate::messages::mscons::MsconsMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "aperak")]
        "APERAK" => Ok(AnyMessage::Aperak(
            crate::messages::aperak::AperakMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "contrl")]
        "CONTRL" => Ok(AnyMessage::Contrl(
            crate::messages::contrl::ContrlMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "invoic")]
        "INVOIC" => Ok(AnyMessage::Invoic(
            crate::messages::invoic::InvoicMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "remadv")]
        "REMADV" => Ok(AnyMessage::Remadv(
            crate::messages::remadv::RemadvMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "orders")]
        "ORDERS" => Ok(AnyMessage::Orders(
            crate::messages::orders::OrdersMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "iftsta")]
        "IFTSTA" => Ok(AnyMessage::Iftsta(
            crate::messages::iftsta::IftstaMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "insrpt")]
        "INSRPT" => Ok(AnyMessage::Insrpt(
            crate::messages::insrpt::InsrptMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "reqote")]
        "REQOTE" => Ok(AnyMessage::Reqote(
            crate::messages::reqote::ReqoteMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "partin")]
        "PARTIN" => Ok(AnyMessage::Partin(
            crate::messages::partin::PartinMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "ordchg")]
        "ORDCHG" => Ok(AnyMessage::Ordchg(
            crate::messages::ordchg::OrdchgMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "ordrsp")]
        "ORDRSP" => Ok(AnyMessage::Ordrsp(
            crate::messages::ordrsp::OrdrespMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "quotes")]
        "QUOTES" => Ok(AnyMessage::Quotes(
            crate::messages::quotes::QuotesMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "comdis")]
        "COMDIS" => Ok(AnyMessage::Comdis(
            crate::messages::comdis::ComdisMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "pricat")]
        "PRICAT" => Ok(AnyMessage::Pricat(
            crate::messages::pricat::PricatMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        #[cfg(feature = "utilts")]
        "UTILTS" => Ok(AnyMessage::Utilts(
            crate::messages::utilts::UtiltsMessage::from_parts(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
            ),
        )),
        other => {
            // Check if this is a known EDI@Energy message type whose Cargo feature
            // is not compiled in.  Return FeatureNotEnabled to give the caller
            // actionable guidance instead of silently producing Unknown.
            if let Some(mt) =
                MessageType::from_unh_code(other).filter(|mt| !mt.is_feature_enabled())
            {
                return Err(Error::FeatureNotEnabled {
                    message_type: other.to_owned(),
                    feature: mt.feature_name().to_owned(),
                });
            }
            // Truly unknown type (not in EDI@Energy): return Unknown for pass-through.
            Ok(AnyMessage::Unknown {
                message_type_code: other.into(),
                release: crate::Release::new(&assoc_code),
                message_ref: message_ref.into(),
                segments,
            })
        }
    }
}

#[cfg(test)]
mod unb_datetime_tests {
    use super::parse_unb_datetime;
    use time::macros::datetime;

    #[test]
    fn parses_both_edifact_widths() {
        assert_eq!(
            parse_unb_datetime("260101", "0900"),
            Some(datetime!(2026-01-01 09:00 UTC))
        );
        assert_eq!(
            parse_unb_datetime("20260101", "090059"),
            Some(datetime!(2026-01-01 09:00:59 UTC))
        );
    }

    /// A hostile `UNB` must be rejected, not panic the parser.
    #[test]
    fn non_ascii_and_malformed_values_are_rejected() {
        // Six *bytes*, but a character boundary sits inside `[0..2]`.
        assert_eq!(parse_unb_datetime("aé345", "0900"), None);
        assert_eq!(parse_unb_datetime("260101", "ü900"), None);
        assert_eq!(parse_unb_datetime("261301", "0900"), None, "month 13");
        assert_eq!(parse_unb_datetime("260101", "2500"), None, "hour 25");
        assert_eq!(parse_unb_datetime("", ""), None);
    }
}
