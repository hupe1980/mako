use crate::calendar::as_timestamp;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

// ── Canonical types re-exported from `metering` ───────────────────────────────
//
// `metering` is the single source of truth for `QualityFlag` and `Sparte`.
// Re-exporting here keeps a service that uses both crates from needing an
// 8-arm identity match between two definitions of the same thing.
pub use metering::{QualityFlag, Sparte};

/// Parse a Sparte off the wire, or `None` when it names no known commodity.
///
/// [`metering::Sparte`] owns the vocabulary and its `FromStr` is the parser;
/// this adds exactly one thing — the umlaut spelling `WÄRME`, which German
/// callers type and which the canonical `WAERME` code does not cover.
///
/// The point of having one of these is that the doors agree. Five of them had
/// their own `match` and three of those ended in a catch-all arm that made an
/// unknown commodity silently `STROM` — so a mislabelled gas batch was stored,
/// scored and billed as electricity, in the electricity unit, with no error
/// anywhere. Returning `None` puts the refusal where the caller can see it.
#[must_use]
pub fn parse_sparte(raw: &str) -> Option<Sparte> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("WÄRME") {
        return Some(Sparte::Waerme);
    }
    trimmed.parse().ok()
}

/// Who obtained a reading, when the delivery says so — a separate axis from
/// [`QualityFlag`], which says how good a value is.
///
/// The one origin MSCONS states is `SG10 STS+Z33` with Statusanlass `Z83`
/// „Kundenselbstablesung" (MSCONS MIG 2.5, S. 38); `makod` carries it as the
/// payload key `herkunft`. A value whose delivery states none has no origin,
/// and the invoice reports the § 40 Abs. 2 Nr. 6 EnWG Ablesungsart as missing
/// rather than guessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AblesungHerkunft {
    /// `Z83` — „Messwert wurde durch den Kunden am Zähler abgelesen."
    Kundenselbstablesung,
}

impl AblesungHerkunft {
    /// Every value, in the spelling the column `CHECK` pins.
    pub const CODES: &'static [&'static str] = &["KUNDENSELBSTABLESUNG"];

    /// The stored and served spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kundenselbstablesung => "KUNDENSELBSTABLESUNG",
        }
    }

    /// The origin a stored or delivered label names, or `None` for a label
    /// this release does not know.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "KUNDENSELBSTABLESUNG" => Some(Self::Kundenselbstablesung),
            _ => None,
        }
    }
}

/// The Sparte a settlement read runs on: the one requested, else the one the
/// MaLo's readings are stored under.
///
/// The Sparte decides the period window — a gas period is a run of 06:00
/// Gastage, a Strom period one of calendar days — so a read that names none
/// and finds none stored has nothing to run on, and a request naming another
/// Sparte than the stored one asks about a commodity the MaLo does not meter.
///
/// # Errors
///
/// An unknown requested Sparte, a request contradicting the stored one, or
/// neither present — each named.
pub fn settlement_sparte(
    requested: Option<&str>,
    stored: Option<Sparte>,
) -> Result<Sparte, String> {
    let requested = match requested {
        None => None,
        Some(raw) => Some(parse_sparte(raw).ok_or_else(|| {
            format!(
                "unknown sparte `{raw}`; expected one of {:?}",
                Sparte::CODES
            )
        })?),
    };
    match (requested, stored) {
        (Some(r), Some(s)) if r != s => Err(format!(
            "sparte {} names another commodity than the {} the MaLo's readings are stored under",
            r.as_str(),
            s.as_str()
        )),
        (Some(r), _) => Ok(r),
        (None, Some(s)) => Ok(s),
        (None, None) => {
            Err("sparte is required: the MaLo has no stored reading to take it from".to_owned())
        }
    }
}

/// The opening and closing Zählerstand of a period (§ 40 Abs. 2 Nr. 6 EnWG),
/// and the origin both state when they state the same one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeriodZaehlerstaende {
    /// The last reading at or before the period start.
    pub anfang: Option<Decimal>,
    /// The last reading at or before the period end.
    pub ende: Option<Decimal>,
    /// The origin both readings state, when it is one.
    pub herkunft: Option<AblesungHerkunft>,
}

/// The Messwesen MSCONS PIDs `edmd` is the process home for.
///
/// **Descriptive, not a filter.** Nothing branches on this set: the ingest
/// handler routes on [`ALL_MSCONS_PIDS`], and there is no subscription-level PID
/// filter anywhere — `marktd` narrows a webhook subscription by `roles`,
/// `event_types` and `sparten` only, so every fan-out edmd is subscribed to
/// arrives whatever its PID.
///
/// It states *ownership*, as against [`REDISPATCH_MSCONS_PIDS`], whose
/// intervals edmd stores for OLAP and audit while another family routes the
/// message.
///
/// ## Messwesen PIDs
///
/// | PID   | Direction   | Anwendungsfall |
/// |-------|-------------|----------------|
/// | 13005 | BIKO → BKV / NB | EEG-Überführungszeitreihe |
/// | 13006 | NB → LF; MSB → NB/LF/ÜNB | **Messwert Storno** — see below |
/// | 13007 | NB → LF/NB (Gas) | Gasbeschaffenheit (Brennwert + Zustandszahl) |
/// | 13013 | NB → LF (Gas) | Marktlokationsscharfe Allokationsliste (MMMA) |
/// | 13015 | NB → LF | Arbeit + Leistungsmaximum im Kalenderjahr vor Lieferbeginn |
/// | 13016 | NB → LF | Energiemenge und Leistungsmaximum (Strom) |
/// | 13017 | NB → LF/RB | Zählerstand (Strom) |
/// | 13018 | NB → NB/ÜNB | Lastgang Messlokation, Netzkoppelpunkt, Netzlokation |
/// | 13019 | NB → LF/RB | Energiemenge (Strom) |
/// | 13025 | NB → LF/RB | Lastgang Marktlokation, Tranche |
/// | 13027 | MSB → NB/LF/ESA | Werte nach Typ 2 (non-authoritative) |
///
/// **This table and [`mscons_pid_description`] render one source** — the BDEW
/// *Anwendungsübersicht der Prüfidentifikatoren* 4.0 — and
/// `pid_table_matches_descriptions` pins them together.
///
/// ## 13006 is a cancellation, not a reading
///
/// "Messwert Storno" withdraws values delivered earlier (GPKE Teil 2
/// Stornierung Lieferschein; WiM Strom Teil 2 Stornierung Werte vom MSB). Its
/// payload references what is being cancelled — it carries no new measurements.
/// The ingest handler records the receipt and refuses to store a `reads` array
/// under it, rather than booking withdrawn values as fresh readings. See
/// [`STORNO_PIDS`].
///
/// Not every PID here lands in `meter_reads`: 13027 is listed because ESA Typ-2
/// values are a Messwesen Anwendungsfall edmd owns, but the ingest handler forks
/// them into a separate, non-billing store — see [`ESA_TYP2_PIDS`], [`Typ2Read`],
/// and the handler fork.
///
/// None of these is MaBiS (13003 is), so none is registered under `mako-mabis`.
/// 13013 is also routed by `mako-gabi-gas` `gabi-gas-mmma` for workflow state;
/// its values are stored here.
///
/// Source: BDEW *Anwendungsübersicht der Prüfidentifikatoren* 4.0; MSCONS AHB.
pub const MSCONS_PIDS: &[u32] = &[
    13005, 13006, 13007, 13013, 13015, 13016, 13017, 13018, 13019, 13025, 13027,
];

/// MSCONS PIDs carrying **"Werte nach Typ 2"** (MSB → NB / LF / ESA).
///
/// These values are **non-authoritative** (Codeliste der Konfigurationen 1.4,
/// Kap. 4.6; WiM Strom Teil 2 Kap. 4): they have *no bearing* on Netznutzungs-,
/// Bilanzkreis- or Mehr-/Mindermengenabrechnung, and only Kapitel-2 (Typ-1)
/// values are relevant on divergence. `edmd` receives them (a Messwesen
/// Anwendungsfall it owns, so they are in [`MSCONS_PIDS`]) but the ingest handler
/// forks on this set and stores them in
/// a **separate** table ([`Typ2Read`] → `esa_typ2_reads`) that no billing query
/// can reach — the separation is a schema decision, not a runtime filter.
pub const ESA_TYP2_PIDS: &[u32] = &[13027];

/// MSCONS PIDs that **withdraw** previously delivered values rather than
/// carrying new ones.
///
/// PID 13006 "Messwert Storno" cancels an earlier delivery — GPKE Teil 2
/// (Stornierung Lieferschein) and WiM Strom Teil 2 (Stornierung Werte vom MSB).
/// Its payload identifies what is being cancelled; treating it as an ordinary
/// value delivery books the withdrawn quantities as if they had been measured,
/// which is the opposite of what the message says.
pub const STORNO_PIDS: &[u32] = &[13006];

/// MSCONS PIDs carrying Ausfallarbeit-related time series.
///
/// **This is a storage set, not a routing set.** `edmd` keeps the raw intervals
/// for OLAP and audit whoever routes the message, and the five PIDs below reach
/// three different process families:
///
/// | PID   | Inhalt | Routed by |
/// |-------|--------|-----------|
/// | 13020 | Ausfallarbeitsüberführungszeitreihe (AAÜZ) | `mako-mabis` `mabis-billing` |
/// | 13021 | meteorologische Daten (Ex-post) | `mako-redispatch` `redispatch-aktivierung` |
/// | 13022 | Einzelzeitreihe Ausfallarbeit (TR-scharf) | `mako-redispatch` `redispatch-aktivierung` |
/// | 13023 | Lieferantenausfallarbeitssummenzeitreihe (LF-AASZR) | `mako-mabis` `mabis-billing` |
/// | 13026 | EEG-Überführungszeitreihe aufgrund Ausfallarbeit | — (family not implemented) |
///
/// The name is historical: all five were once filed under Redispatch, and the
/// BDEW *Anwendungsübersicht Prüfidentifikatoren 4.0* puts only 13021 and 13022
/// under „Kommunikationsprozesse Redispatch". What they still share is the
/// subject — the Ausfallarbeit of a Redispatch-Maßnahme — which is why `edmd`
/// keeps them together.
///
/// The invariant that matters is `mako_redispatch::aktivierung::MSCONS_PIDS` ⊆
/// this set, so a PID the workflow accepts always has its intervals stored.
/// `edmd` does not depend on `mako-redispatch`, so `redispatch_pids_are_accepted`
/// can only check the half that is local — that this set ⊆ `ALL_MSCONS_PIDS`.
///
/// Source: BDEW *Anwendungsübersicht Prüfidentifikatoren 4.0* (01.04.2026);
/// MSCONS AHB 3.1g Kap. 5.
pub const REDISPATCH_MSCONS_PIDS: &[u32] = &[13_020, 13_021, 13_022, 13_023, 13_026];

/// All MSCONS PIDs that `edmd` accepts (Messwesen + Redispatch 2.0).
pub const ALL_MSCONS_PIDS: &[u32] = &[
    // Anything not listed falls through to the ignore branch, so a missing PID
    // means silently discarded readings rather than a visible error.
    13_002, 13_003, 13_005, 13_006, 13_007, 13_008, 13_009, 13_010, 13_011, 13_012, 13_013, 13_014,
    13_015, 13_016, 13_017, 13_018, 13_019, 13_020, 13_021, 13_022, 13_023, 13_025, 13_026, 13_027,
    13_028,
];

/// Human-readable description of each MSCONS PID.
///
/// Used in MCP tools and operator dashboards to explain what data a receipt contains.
pub const fn mscons_pid_description(pid: u32) -> &'static str {
    // Names are the AHB's own "Tabellenspalte" headings. An operator matching a
    // receipt against the AHB needs the same words the AHB uses.
    match pid {
        13002 => "Zählerstand (Gas)",
        13003 => "Summenzeitreihe (MaBiS)",
        13005 => "EEG-Überführungszeitreihe",
        13006 => "Messwert Storno",
        13007 => "Gasbeschaffenheit — Brennwert + Zustandszahl",
        13008 => "Lastgang (Gas)",
        13009 => "Energiemenge (Gas)",
        13010 => "Normiertes Profil",
        13011 => "Profilschar",
        13012 => "TEP vergleichbare Werte Referenzmessung",
        13013 => "Marktlokationsscharfe Allokationsliste Gas (MMMA)",
        13014 => "Marktlokationsscharfe bilanzierte Menge Strom/Gas (MMMA)",
        13015 => "Arbeit + Leistungsmaximum im Kalenderjahr vor Lieferbeginn",
        13016 => "Energiemenge und Leistungsmaximum",
        13017 => "Zählerstand (Strom)",
        13018 => "Lastgang Messlokation, Netzkoppelpunkt, Netzlokation",
        13019 => "Energiemenge (Strom)",
        13020 => "Ausfallarbeitsüberführungszeitreihe (Redispatch 2.0)",
        13021 => "Übermittlung von meteorologischen Daten (Redispatch 2.0)",
        13022 => "Redispatch 2.0 Einzelzeitreihe Ausfallarbeit",
        13023 => "Redispatch 2.0 Ausfallarbeitssummenzeitreihe",
        13025 => "Lastgang Marktlokation, Tranche",
        13026 => "EEG-Überführungszeitreihe aufgrund Ausfallarbeit",
        13027 => "Werte nach Typ 2",
        13028 => "Grundlage POG-Ermittlung",
        _ => "Unbekannter MSCONS PID",
    }
}

/// MSCONS PIDs that carry Gas quality data (Brennwert + Zustandszahl).
///
/// PID 13007 = Gasbeschaffenheitsdaten (NB → LF): contains Abrechnungsbrennwert
/// (`QTY+Z08`, kWh/m³) and Zustandszahl (`QTY+Z10`, dimensionless).
///
/// Source: MSCONS AHB Gas 1.x; Allgemeine Festlegungen V6.1d Kap. 6.
pub const GAS_QUALITY_PIDS: &[u32] = &[13007];

/// Metering / balancing classification of a Marktlokation.
///
/// Re-exported from `metering` (`Slp` / `Rlm` / `IMsys`) — the single source of
/// truth for the Messtyp. Its own codes spell the iMSys `I_MSYS`, a spelling
/// nothing in the market or in this workspace reads, so edmd's DB strings live
/// in the free helpers [`messtyp_as_str`] / [`messtyp_from_str`].
pub use metering::vee::classification::Messtyp;

/// The DB / wire string for a [`Messtyp`] (`SLP` / `RLM` / `IMSYS`).
///
/// edmd's own vocabulary, not the upstream `Serialize` derive's: that renders
/// `IMsys` as `I_MSYS`, a spelling nothing in the market or in this workspace
/// reads. [`messtyp_serde`] pins the wire to these three strings so a value
/// edmd writes is a value edmd — and every consumer of its JSON — can read back.
#[must_use]
pub fn messtyp_as_str(m: Messtyp) -> &'static str {
    match m {
        Messtyp::Slp => "SLP",
        Messtyp::Rlm => "RLM",
        Messtyp::IMsys => "IMSYS",
        // `Messtyp` is `#[non_exhaustive]`. A type this build does not know is
        // written in metering's own spelling, which `messtyp_from_str` and the
        // DB `CHECK` refuse — loudly, rather than as a guessed classification.
        other => other.as_str(),
    }
}

/// Parse a [`Messtyp`] from its DB / wire string.
///
/// `None` for anything that is not one of [`messtyp_as_str`]'s three spellings.
/// Defaulting an unreadable value to `Slp` would make a MaLo's classification a
/// property of how well the string decoded: an iMSys MaLo read back as SLP loses
/// the § 40b Abs. 3 monthly Abrechnungsinformation and fails § 41a billing, with
/// nothing to say so.
#[must_use]
pub fn messtyp_from_str(s: &str) -> Option<Messtyp> {
    match s.to_ascii_uppercase().as_str() {
        "SLP" => Some(Messtyp::Slp),
        "RLM" => Some(Messtyp::Rlm),
        "IMSYS" => Some(Messtyp::IMsys),
        _ => None,
    }
}

/// The wire form of a [`Messtyp`] — `SLP` / `RLM` / `IMSYS`, both directions.
///
/// Pinned here rather than inherited from `metering`'s `SCREAMING_SNAKE_CASE`
/// derive, which spells `IMsys` as `I_MSYS`: edmd's DB column, its REST answers
/// and `billingd`'s reader all speak `IMSYS`, and under the derive the service
/// cannot parse its own JSON — which makes `IMsys` unreachable end to end.
pub mod messtyp_serde {
    use super::{Messtyp, messtyp_as_str, messtyp_from_str};
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    /// Write the Messtyp as edmd's own string.
    ///
    /// # Errors
    ///
    /// Whatever the serializer reports.
    pub fn serialize<S: Serializer>(m: &Messtyp, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(messtyp_as_str(*m))
    }

    /// Read a Messtyp from edmd's own string.
    ///
    /// # Errors
    ///
    /// A string that is none of the three is refused rather than read as `SLP`.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Messtyp, D::Error> {
        let raw = String::deserialize(d)?;
        messtyp_from_str(&raw)
            .ok_or_else(|| D::Error::custom(format!("unknown Messtyp {raw:?} (SLP/RLM/IMSYS)")))
    }
}

/// A delivery receipt: confirms that MSCONS meter data was received for a MaLo.
///
/// Stored by `edmd` when a `de.mako.engine.process.completed` event arrives for an
/// MSCONS PID. The actual kWh values are stored separately as [`MeterRead`]
/// records once the domain crates emit typed meter reads in the payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterDataReceipt {
    /// Process ID in `makod` (UUID v4).
    pub process_id: Uuid,
    /// MSCONS Prüfidentifikator.
    pub pid: u32,
    /// 11-digit MaLo-ID.
    pub malo_id: String,
    /// GLN of the sending NB/MSB.
    pub sender_mp_id: String,
    /// EDIFACT message reference.
    pub message_ref: Option<String>,
    /// UTC timestamp of the `de.mako.engine.process.completed` event.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    /// Data-isolation key — operator's BDEW/DVGW Codenummer or GLN.
    ///
    /// Mandatory; every receipt is scoped to exactly one tenant.
    /// Matches `meter_reads.tenant` and all other `edmd` table tenant columns.
    pub tenant: String,
}

/// How a `MeterRead` entered the system.
///
/// Stored in the `source` column of `meter_reads` for provenance tracking.
/// Every interval must be traceable to its origin for § 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD) compliance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IngestionSource {
    /// Received via EDIFACT MSCONS → makod → marktd → edmd webhook pipeline.
    #[default]
    Mscons,
    /// iMSys / SMGW direct push via `POST /api/v1/meter-reads/rlm/{malo_id}`.
    DirectPush,
    /// Gas direct push via `POST /api/v1/meter-reads/gas/{malo_id}`.
    DirectGas,
    /// Bulk import via ERP REST API.
    ApiImport,
    /// Automatic substitute value generated by `edmd` per § 60 Abs. 1 MsbG.
    AutoSubstitute,
    /// Retroactive correction applied by `POST /api/v1/corrections/{malo_id}`.
    Correction,
    /// Manual entry by an operator.
    Manual,
    /// Estimated value entered by an operator.
    Estimated,
    /// IoT push via `POST /api/v1/meter-reads/iot/{malo_id}` — LoRaWAN network
    /// server, M-Bus/wM-Bus concentrator, or a REST heat meter.
    ///
    /// Distinct from `DirectPush`, which is the iMSys/SMGW path: an IoT reading
    /// arrives outside the MsbG regime (heat and water submetering is governed by
    /// **HeizkostenV**) and carries no Smart-Meter-Gateway provenance.
    IotPush,
}

impl IngestionSource {
    /// Every variant. The ingestion source rides as a `meterstore` **attribute
    /// column** on the reading (`source`), not a column in edmd's own schema —
    /// `meter_reads` is a `meterstore` table, so there is no edmd-side
    /// `meter_reads.source` CHECK to pin this against. `quality_assessments.source`
    /// is a *different*, narrower "ingest family" vocabulary (see the CHECK there).
    pub const ALL: [Self; 9] = [
        Self::Mscons,
        Self::DirectPush,
        Self::DirectGas,
        Self::ApiImport,
        Self::AutoSubstitute,
        Self::Correction,
        Self::Manual,
        Self::Estimated,
        Self::IotPush,
    ];

    /// Whether edmd itself authored the value, rather than receiving it.
    ///
    /// The distinction decides how a write resolves against what is already
    /// stored. A *delivery* — MSCONS, direct push, IoT, a bulk import — is
    /// legitimately shadowed by a newer one, and forcing it to win would let a
    /// replayed original supersede the correction that fixed it. A value edmd
    /// authored is not a delivery: it is edmd asserting a figure about a slot
    /// whose current content it has just read and judged unusable — a § 60
    /// Abs. 1 MsbG Ersatzwert for a `FAULTY` reading, or an operator's explicit
    /// correction — and it has to take effect or be refused, never be silently
    /// outranked. See `store::MeterStoreTimeSeriesRepository::append_superseding`.
    ///
    /// `Manual` and `Estimated` are operator entries, so they are authored too.
    #[must_use]
    pub fn is_edmd_authored(self) -> bool {
        matches!(
            self,
            Self::AutoSubstitute | Self::Correction | Self::Manual | Self::Estimated
        )
    }

    /// Returns the DB string value for this source.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mscons => "MSCONS",
            Self::DirectPush => "DIRECT_PUSH",
            Self::DirectGas => "DIRECT_GAS",
            Self::ApiImport => "API_IMPORT",
            Self::AutoSubstitute => "AUTO_SUBSTITUTE",
            Self::Correction => "CORRECTION",
            Self::Manual => "MANUAL",
            Self::Estimated => "ESTIMATED",
            Self::IotPush => "IOT_PUSH",
        }
    }

    /// Source labels a delivery may supply without claiming protocol or operator authority.
    pub const PUSH_SOURCES: [Self; 4] = [
        Self::DirectPush,
        Self::DirectGas,
        Self::ApiImport,
        Self::IotPush,
    ];

    #[must_use]
    pub fn parse_push_source(s: &str) -> Option<Self> {
        Self::PUSH_SOURCES
            .into_iter()
            .find(|source| source.as_str().eq_ignore_ascii_case(s))
    }

    /// Parse a stored provenance label.
    #[must_use]
    pub fn parse_db_str(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str().eq_ignore_ascii_case(s))
    }

    /// Parse from a DB string value, falling back to `Mscons`.
    ///
    /// For **read-back only**, where the column is CHECK-constrained so an
    /// unknown value means enum and schema have diverged and there is nothing
    /// better to return. External deliveries use [`Self::parse_push_source`].
    #[must_use]
    pub fn from_db_str(s: &str) -> Self {
        Self::parse_db_str(s).unwrap_or(Self::Mscons)
    }
}

/// Read a delivered quality label into a [`QualityFlag`].
///
/// The vocabulary MSCONS `SG10 STS+Z34` decodes to, and the one every ingest
/// door speaks — the MSCONS fork, the SMGW push, the IoT batch. Shared rather
/// than copied: two doors filing the same label under different flags is a
/// difference no read-back can see, and `billable_qualities()` is what decides
/// whether a value settles.
///
/// An absent or unrecognised label is [`QualityFlag::Unknown`], never
/// `Measured`: „nothing was said" is not „it was measured", and the two differ
/// in whether the value may be billed.
#[must_use]
pub fn quality_from_label(label: Option<&str>) -> QualityFlag {
    match label.unwrap_or_default() {
        "MEASURED" => QualityFlag::Measured,
        "ESTIMATED" => QualityFlag::Estimated,
        "SUBSTITUTED" => QualityFlag::Substituted,
        "CALCULATED" => QualityFlag::Calculated,
        "CORRECTED" => QualityFlag::Corrected,
        "PRELIMINARY" => QualityFlag::Preliminary,
        "FAULTY" => QualityFlag::Faulty,
        _ => QualityFlag::Unknown,
    }
}

/// The transport an ESA Typ-2 value arrived on (Codeliste 1.4 Kap. 4.6).
///
/// Stored in `esa_typ2_reads.delivery_path`. Both paths carry the *same*
/// non-authoritative Typ-2 values; only the transport differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Typ2DeliveryPath {
    /// 4.6.1 — "Werte nach Typ 2 aus Backend": EDIFACT MSCONS from the MSB.
    #[default]
    MsconsBackend,
    /// 4.6.2 — "Werte nach Typ 2 aus SMGW": XML over SM-PKI, direct from the iMS.
    SmgwDirect,
}

impl Typ2DeliveryPath {
    /// Every variant — `schema_code_guard` pins the CHECK constraint against it.
    pub const ALL: [Self; 2] = [Self::MsconsBackend, Self::SmgwDirect];

    /// Returns the DB string value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MsconsBackend => "MSCONS_BACKEND",
            Self::SmgwDirect => "SMGW_DIRECT",
        }
    }

    /// Parse from a DB string value.
    #[must_use]
    pub fn from_db_str(s: &str) -> Self {
        match s {
            "SMGW_DIRECT" => Self::SmgwDirect,
            _ => Self::MsconsBackend,
        }
    }
}

/// An ESA-delivered **"Werte nach Typ 2"** interval (MSCONS PID 13027).
///
/// Deliberately *not* a [`MeterRead`], and stored in a *separate* table
/// (`esa_typ2_reads`), because Typ-2 data is non-authoritative: Codeliste 1.4
/// Kap. 4.6 and WiM Strom Teil 2 Kap. 4 give it **no bearing** on Netznutzungs-,
/// Bilanzkreis- or Mehr-/Mindermengenabrechnung. The separation is structural —
/// there is no `source`/`pid` discriminator on the billing store that could
/// leak by omission, and this type carries **none** of `MeterRead`'s billing
/// machinery (no `allocation_version`, no correction/substitution provenance,
/// no billing-period participation): a Typ-2 value is stored as delivered and
/// never reconciled against, corrected, or substituted for a Typ-1 value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Typ2Read {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// 33-character Messlokations-ID, if available.
    pub melo_id: Option<String>,
    /// Interval start (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_from: OffsetDateTime,
    /// Interval end (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_to: OffsetDateTime,
    /// Energy quantity in kWh (or m³ for water/gas volume, per `sparte`).
    pub quantity_kwh: Decimal,
    /// Quality of the reading, as delivered by the MSB.
    pub quality: QualityFlag,
    /// Source PID — 13027 for the MSCONS backend path.
    pub pid: u32,
    /// Energy commodity.
    pub sparte: Sparte,
    /// OBIS-Kennzahl, when the delivery carried one.
    pub obis_code: Option<String>,
    /// Tenant data-isolation key.
    pub tenant: String,
    /// Which transport delivered this value (Codeliste 1.4 Kap. 4.6).
    #[serde(default)]
    pub delivery_path: Typ2DeliveryPath,
    /// MP-ID of the MSB that delivered the values.
    #[serde(default)]
    pub sender_mp_id: Option<String>,
    /// `SG1 RFF+AGI` on the delivering MSCONS 13027 — the Belegnummer of the
    /// ORDERS 17007 that ordered these values.
    ///
    /// MSCONS AHB 3.2 Kap. 11.2 hint `[574]`: „Wert aus BGM DE1004 der ORDERS mit
    /// der die Bestellung der Werte nach Typ 2 erfolgt ist", and the first hop
    /// of the PID overview's `EZ-03` routing. It is the **only** thing on a
    /// value delivery that names the subscription it belongs to — a Meldepunkt
    /// may carry several, since a subscription is the (Meldepunkt,
    /// Messprodukt) pair.
    ///
    /// `None` on a delivery from a counterparty that omitted the Muss, and on
    /// a 4.6.2 value that arrived over SM-PKI rather than as EDIFACT.
    #[serde(default)]
    pub bestellung_ref: Option<String>,
    /// When `edmd` received the value (database clock on write).
    #[serde(
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub received_at: Option<OffsetDateTime>,
}

/// Default allocation version for `serde` deserialization — see `MeterRead.allocation_version`.
fn default_allocation_version() -> String {
    "INITIAL".to_owned()
}

/// One cumulative register reading (**Zählerstand**) at an instant.
///
/// What an intelligentes Messsystem actually measures. § 2 Satz 1 Nr. 27 MsbG
/// defines the Zählerstandsgang verbatim as *"die Messung einer Reihe
/// **viertelstündig ermittelter Zählerstände** von elektrischer Arbeit und
/// **stündlich ermittelter Zählerstände** von Gasmengen"* — two media, two
/// resolutions — and **BK6-24-174** („Datenübermittlung ZSG", Beschluss
/// 24.10.2024, wirksam 06.06.2025) puts the differencing at the
/// Messstellenbetreiber:
///
/// ```text
/// SMGW ──Zählerstandsgang──► MSB ──Lastgang──► NB, Lieferant
///                             └── edmd
/// ```
///
/// So a [`MeterRead`] is *derived* and this is the primary record. Both are
/// kept: § 146 Abs. 4 AO requires the original to stay recoverable, and a stored
/// difference cannot reproduce the register values it came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterReading {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// The instant the register held this value (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub read_at: OffsetDateTime,
    /// The register value, **in the unit the register counts** — kWh for
    /// electricity and heat, m³ for gas and water.
    ///
    /// Deliberately unconverted. § 25 Nr. 4 MessEV converts the *difference*
    /// between two readings, not a register value, and a Zählerstand rewritten
    /// into kWh is no longer the number on the meter an operator reads off it.
    pub zaehlerstand: Decimal,
    /// Quality of this reading.
    pub quality: QualityFlag,
    /// Commodity — decides the register's unit and the expected cadence.
    pub sparte: Sparte,
    /// OBIS register, e.g. `1-0:1.8.0` (a Zählerstand: value group `D = 8`).
    pub obis_code: Option<String>,
    /// 33-character Messlokations-ID — the **meter** the register belongs to.
    ///
    /// Part of a reading's identity, not a label. A Marktlokation may be
    /// measured by several Messlokationen, and two meters carry the same OBIS
    /// register at the same instants: keyed on the Marktlokation alone, the
    /// second meter's Zählerstandsgang reads as a restatement of the first and
    /// silently overwrites it. A Lastgang is the other shape — one channel
    /// however many meters produce it — which is why the interval store is
    /// keyed on the Marktlokation and this is not.
    pub melo_id: Option<String>,
    /// Owning tenant.
    pub tenant: String,
    /// Which door the reading came in by.
    pub source: IngestionSource,
    /// BDEW Codenummer of the reporting MSB / network operator.
    pub sender_mp_id: Option<String>,
    /// Idempotency key of the delivering session, when there was one.
    pub push_session: Option<String>,
    /// Who read the register, when the delivery says so (`STS+Z33` / `Z83`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ablesung_herkunft: Option<AblesungHerkunft>,
}

/// What the Zählerstandsgang → Lastgang conversion did across one span.
///
/// Written to `zsg_conversion_log`. Two different facts share the table because
/// they answer the same question — *what happened between these two readings,
/// and why* — which an auditor asks without knowing the answer:
///
/// - a reconstructed register **wrap**, where the interval exists and the
///   conversion added the register capacity to the difference on the strength of
///   a configured device width;
/// - an **anomaly**, where no honest difference could be taken and the interval
///   is therefore absent. It surfaces downstream as a `GAP` and is filled by
///   the § 60 Abs. 1 MsbG substitute path, which writes its own audit row.
///
/// Together the two logs say "this quarter-hour is an Ersatzwert *because* the
/// register went backwards here", which neither says alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZsgConversionEntry {
    pub tenant: String,
    pub malo_id: String,
    /// Canonical OBIS spelling, empty for an unlabelled register.
    pub obis_code_norm: String,
    #[serde(with = "time::serde::rfc3339")]
    pub span_from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub span_to: OffsetDateTime,
    /// [`ZSG_OUTCOME_ROLLOVER`], or the `AnomalyKind` that refused the
    /// difference.
    pub outcome: &'static str,
    pub previous_value: Decimal,
    pub current_value: Decimal,
    /// Reconstructed consumption across a wrap. `None` for an anomaly.
    pub delta: Option<Decimal>,
    /// The register capacity that explained a wrap. `None` for an anomaly.
    pub register_capacity: Option<Decimal>,
    pub session_id: Option<String>,
}

/// The `zsg_conversion_log.outcome` for a reconstructed register wrap.
pub const ZSG_OUTCOME_ROLLOVER: &str = "ROLLOVER";

/// The whole `zsg_conversion_log.outcome` vocabulary.
///
/// [`ZSG_OUTCOME_ROLLOVER`] plus every [`AnomalyKind`], in the crate's own
/// declaration order. `schema_code_guard` pins the DB `CHECK` against it, so a
/// kind added upstream fails the build rather than an insert at runtime — and
/// the insert is where an audit row would otherwise go missing with a warning.
///
/// [`AnomalyKind`]: metering::series::reading::AnomalyKind
#[must_use]
pub fn zsg_outcomes() -> Vec<&'static str> {
    std::iter::once(ZSG_OUTCOME_ROLLOVER)
        .chain(
            metering::series::reading::AnomalyKind::ALL
                .iter()
                .copied()
                .map(anomaly_outcome),
        )
        .collect()
}

/// The stored `outcome` label for an anomaly kind.
///
/// Spelled out rather than derived from `Debug`, because the column is
/// CHECK-constrained and a rename upstream would turn every audit insert into a
/// silent warning. `AnomalyKind` is `#[non_exhaustive]`, so a kind this does not
/// know falls back to the label that says a difference was refused without
/// claiming to know why.
#[must_use]
pub fn anomaly_outcome(kind: metering::series::reading::AnomalyKind) -> &'static str {
    use metering::series::reading::AnomalyKind as K;
    match kind {
        K::BackwardsWithoutRegisterWidth => "BACKWARDS_WITHOUT_REGISTER_WIDTH",
        K::ImplausibleRollover => "IMPLAUSIBLE_ROLLOVER",
        K::ImplausibleDelta => "IMPLAUSIBLE_DELTA",
        K::ZeroLengthSpan => "ZERO_LENGTH_SPAN",
        K::NonBillableEndpoint => "NON_BILLABLE_ENDPOINT",
        _ => "IMPLAUSIBLE_DELTA",
    }
}

/// A single metered interval read sourced from an MSCONS message.
///
/// Populated when domain crates emit typed read payloads in `ProcessCompleted`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterRead {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// 33-character Messlokations-ID, if available.
    pub melo_id: Option<String>,
    /// Interval start (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_from: OffsetDateTime,
    /// Interval end (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_to: OffsetDateTime,
    /// Energy quantity in kWh.
    pub quantity_kwh: Decimal,
    /// Quality of the reading.
    pub quality: QualityFlag,
    /// Source PID (e.g. 13005).
    pub pid: u32,
    /// Energy commodity.
    pub sparte: Sparte,
    /// OBIS-Kennzahl (e.g. `"1-1:1.29.0"` for active energy, `"7-20:3.0.0"` for Gas volume).
    ///
    /// `None` when the MSCONS source did not include a PIA segment.
    pub obis_code: Option<String>,
    /// Tenant data-isolation key. Matches `meter_reads.tenant`.
    pub tenant: String,

    // ── Provenance tracking (§ 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD)) ───────────────────────────────────────
    /// Origin of this interval — which ingestion path was used.
    ///
    /// Stored in `meter_reads.source`. Default: `Mscons`.
    #[serde(default)]
    pub source: IngestionSource,

    /// Idempotency key from the direct-push caller.
    ///
    /// Present for `DirectPush` and `DirectGas` sources. Used by `edmd` to
    /// deduplicate re-submitted batches. `None` for MSCONS-ingested reads.
    #[serde(default)]
    pub push_session: Option<String>,

    /// Automated quality warnings produced at ingest time (Hampel filter, gap detection).
    ///
    /// Schema: `{ "gaps_detected": N, "zero_run_length": N, "outlier_factor": 0.0 }`.
    /// `None` = no warnings. Triggers `de.mako.messwert.reading.quality.warning` CloudEvent.
    #[serde(default)]
    pub quality_warnings: Option<serde_json::Value>,

    // ── F-12: Extended provenance fields (migrations 0006–0007) ────────────────
    /// MP-ID of the MSB or system that delivered this reading.
    ///
    /// Populated from `meter_data_receipts.sender_mp_id` (MSCONS path) or from the
    /// direct-push API header. Required for § 60 Abs. 1 MsbG per-interval MSB attribution
    /// after an MSB switch (WiM PID 55039).
    #[serde(default)]
    pub sender_mp_id: Option<String>,

    /// Delivery label carried with the reading — provenance, not control flow.
    ///
    /// Ingest paths write `"INITIAL"`; the correction path writes `"CORRECTION"`;
    /// the ESA Typ-2 route carries its own labels (`"ESA-…"`). The column is an
    /// **open** string by design (`store.rs` declares it a nullable attribute
    /// column, not an enum), so it can record whatever a delivery called itself.
    ///
    /// It is deliberately *not* how preliminary is told from final. That
    /// question is answered by transaction time: `netzbilanzd` asks for the
    /// readings as they were known at the Erstaufschlag versus at the Clearing
    /// deadline via `repo.query_as_of` (see `valid_from_tx` below). A label
    /// would have to be maintained in lockstep with the real correction history
    /// and would drift; the `recorded_at` ceiling cannot.
    #[serde(default = "default_allocation_version")]
    pub allocation_version: String,

    /// Transaction time: when this row was written (database clock).
    ///
    /// It becomes the meterstore row's `recorded_at`, which is also the source of
    /// its `version` — so a correction is a new version at a later `recorded_at`,
    /// not an overwrite. "What did we know at time T?" is therefore answered
    /// directly by a transaction-time read (`repo.query_as_of` →
    /// `store.as_known_at(T)`): resolution under a `recorded_at ≤ T` ceiling
    /// returns the version in force then, and excludes intervals first stored
    /// after T. The `meter_read_corrections` table remains the human-readable
    /// audit log (who/when/why), not the reconstruction mechanism.
    #[serde(
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub valid_from_tx: Option<OffsetDateTime>,

    /// The MSCONS correction version this reading was delivered under.
    ///
    /// MSCONS assigns a numeric, monotonically ascending version per network
    /// operator per month, and **that** is what decides which of two deliveries
    /// for one interval wins — not the order they happened to arrive in.
    /// Without it, replaying an original after its correction landed gives the
    /// stale value the higher version and silently supersedes the correction.
    ///
    /// `None` when the delivery carried no version, in which case `store.rs`
    /// falls back to transaction time. `makod` states one for the Lastgang PIDs
    /// whose Versions-Tupel ends in the `DTM+137` Nachrichtendatum (13008,
    /// 13018, 13025 — MSCONS AHB 3.2 Kap. 5.1); a Zählerstand or an
    /// Energiemenge is not versioned, so those resolve by arrival.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mscons_version: Option<u128>,

    /// Who obtained the value, when the delivery states it (`STS+Z33` / `Z83`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ablesung_herkunft: Option<AblesungHerkunft>,
}

/// PostgreSQL and Iceberg identify a reading by its interval at microsecond precision.
pub(crate) fn storage_instant(at: OffsetDateTime) -> OffsetDateTime {
    at - time::Duration::nanoseconds(i64::from(at.nanosecond() % 1_000))
}

#[derive(Debug, thiserror::Error)]
pub enum ReadIntervalError {
    #[error(transparent)]
    OutsideCalendar(#[from] metering::jiff::Error),
    #[error(transparent)]
    InvalidSpan(#[from] metering::series::interval::IntervalError),
}

impl MeterRead {
    /// The read as a typed `metering` interval on its own register.
    ///
    /// The OBIS code is carried when it parses; an unparseable one leaves the
    /// interval unlabelled, the way the projections in [`crate::domain::register`]
    /// treat it.
    ///
    /// # Errors
    ///
    /// Empty or reversed spans and instants outside the metering calendar are refused.
    pub fn interval(&self) -> Result<metering::MeterInterval, ReadIntervalError> {
        let iv = metering::MeterInterval::new(
            as_timestamp(self.dtm_from)?,
            as_timestamp(self.dtm_to)?,
            self.quantity_kwh,
            self.quality,
        )?;
        Ok(
            match self.obis_code.as_deref().and_then(|s| s.parse().ok()) {
                Some(code) => iv.with_obis(code),
                None => iv,
            },
        )
    }
}

/// Query parameters for time-series reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesQuery {
    pub malo_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub to: OffsetDateTime,
    pub sparte: Option<Sparte>,
    /// Tenant data-isolation key. Not optional: `store` scopes every read on it
    /// (`column_eq(TENANT_COL, …)`), and a query that could omit it would fold
    /// two tenants' readings for one MaLo into a single series.
    pub tenant: String,
}

/// Mehr-/Mindermengensaldo for one MaLo and one billing period.
///
/// ## The two halves, and which one edmd owns
///
/// The saldo compares a **measured** quantity against a **bilanzierte** one, and
/// edmd holds only the first. The bilanzierte Menge is what the balancing side
/// allocated to the Bilanzkreis from the load profile — a commercial figure in
/// the supplier's system, not a measurement — so it is an *input* to this report
/// (`bilanziert_kwh`), never something edmd can derive.
///
/// The previous shape had `lf_quantity_kwh` and `nb_quantity_kwh` and filled
/// both from the same measured total, so `delta_kwh` was structurally zero: an
/// imbalance report that could not report an imbalance. Naming the two halves for
/// what they are makes that unrepresentable.
///
/// ## Sign convention
///
/// Both quantities are named from the **network operator's** side, which inverts
/// the intuitive reading (GPKE Teil 1 Kap. 8.4 Nr. 3): a customer consuming
/// *less* than the profile leaves surplus energy the NB absorbed, and that
/// surplus is the **Mehrmenge**, which the NB credits. Consuming more is the
/// **Mindermenge**, which the NB invoices. Only one of the two is ever positive.
/// The arithmetic is [`metering::billing::imbalance::ImbalanceSaldo`]'s, so the
/// convention lives in one place.
///
/// ## Legal basis
///
/// GPKE (BK6-24-174) Teil 1 Kap. 8.4 for Strom; GaBi Gas 2.1 (BK7-24-01-008)
/// Ziff. 3a for Gas. **Not** § 13 StromNZV / § 25 GasNZV — both ceased to be in
/// effect at the end of 31 December 2025, when the Bundesnetzagentur folded
/// their content into the Festlegungen.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImbalanceReport {
    pub malo_id: String,
    /// Start of billing period (inclusive).
    pub period_from: Date,
    /// End of billing period (inclusive).
    pub period_to: Date,
    /// The commodity, which decides whether the period runs on calendar days or
    /// on the 06:00 Gastag.
    pub sparte: Sparte,
    /// Measured energy in the period (kWh) — billable qualities only. edmd's
    /// half of the comparison.
    pub gemessen_kwh: Decimal,
    /// Bilanzierte (profile-allocated) energy in the period (kWh), as supplied
    /// by the caller.
    pub bilanziert_kwh: Decimal,
    /// `max(0, bilanziert − gemessen)` — the NB credits the LF.
    pub mehrmenge_kwh: Decimal,
    /// `max(0, gemessen − bilanziert)` — the NB invoices the LF.
    pub mindermenge_kwh: Decimal,
    /// `gemessen − bilanziert`. Positive is a Mindermenge.
    pub delta_kwh: Decimal,
    /// The delta as a percentage of the bilanzierte quantity. `None` when that
    /// is zero — a ratio against nothing is not zero, it is undefined.
    pub delta_pct: Option<Decimal>,
    /// Worst quality flag across the reads that contributed.
    pub quality: QualityFlag,
    /// How many intervals the measured total is built from, so a caller can see
    /// whether the period is actually covered.
    pub interval_count: usize,
}

/// Aggregated billing period summary for one MaLo.
///
/// Consumed by `invoicd` for INVOIC plausibility checks and by `netzbilanzd`
/// for NNE invoice generation.  Covers both SLP and RLM metering.
///
/// ## Billing inputs
///
/// This struct provides the inputs for all NNE billing positions:
/// - SLP: `arbeitsmenge_kwh` (total energy quantity)
/// - RLM Strom: `spitzenleistung_kw` (peak demand — Leistungspreisanteil = `Leistungspreis × spitzenleistung_kw`)
/// - Gas: `brennwert_kwh_per_m3` × `zustandszahl` → energy content from volume (m³ → kWh)
///
/// Lastgang (15-min intervals) is **NOT** inlined here — fetch separately via
/// `GET /api/v1/timeseries/{malo_id}` to avoid transferring 35 k rows per MaLo
/// in a billing-period summary response.
///
/// Source: GPKE (BK6-24-174) Teil 1; GeLi Gas 3.0 (BK7-24-01-009).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterBillingPeriod {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// Start of billing period (German local date, inclusive).
    pub period_from: Date,
    /// End of billing period (German local date, inclusive).
    pub period_to: Date,
    /// Metering classification: SLP / RLM / iMSys.
    ///
    /// Serialised through edmd's own vocabulary — see [`messtyp_serde`].
    #[serde(with = "messtyp_serde")]
    pub messtyp: Messtyp,
    /// Energy commodity.
    pub sparte: Sparte,
    /// Total energy quantity in kWh (HT + NT combined for dual-tariff meters).
    pub arbeitsmenge_kwh: Decimal,
    /// High-tariff (Hochtarif, HT) quantity — `None` for single-tariff SLP.
    pub arbeitsmenge_ht_kwh: Option<Decimal>,
    /// Low-tariff (Niedertarif, NT) quantity — `None` for single-tariff SLP.
    pub arbeitsmenge_nt_kwh: Option<Decimal>,
    /// Peak demand in kW (Spitzenleistung).
    ///
    /// **RLM Strom only.** The 15-min interval with the highest average kW
    /// reading in the billing period.  Used to compute the Leistungspreisanteil:
    /// `Leistungspreis_EUR_per_kW × spitzenleistung_kw`.
    ///
    /// `None` for SLP, iMSys, and Gas MaLos.
    pub spitzenleistung_kw: Option<Decimal>,
    /// Abrechnungsbrennwert in kWh/m³ (Gas only).
    ///
    /// Supplied by the gas grid operator in PID 13007 or 17103.
    /// Used to convert volume (m³) to energy (kWh):
    /// `kWh = m³ × brennwert_kwh_per_m3 × zustandszahl`.
    ///
    /// `None` for Strom MaLos.
    pub brennwert_kwh_per_m3: Option<Decimal>,
    /// Zustandszahl (Gas only) — dimensionless compressibility factor.
    ///
    /// Accounts for temperature and pressure corrections.  **Not** a tariff
    /// zone — it is a physical gas Beschaffenheit factor.  Typically 0.95–1.05.
    ///
    /// `None` for Strom MaLos.
    pub zustandszahl: Option<Decimal>,
    /// Share of the billing period covered by billable readings, 0–100.
    ///
    /// A sum over the readings that arrived says nothing about the ones that did
    /// not: a month delivered up to the 3rd yields a plausible Arbeitsmenge and
    /// bills as a complete month. § 60 Abs. 1 MsbG answers a gap with an
    /// Ersatzwert and § 40a Abs. 2 EnWG lets a bill rest on a labelled Schätzung,
    /// so a period ready to be invoiced reads 100 — and anything less tells the
    /// biller the substitute values are still outstanding.
    ///
    /// A **duration** ratio (covered seconds over period seconds), so it is
    /// right at every resolution and across both DST transitions.
    pub coverage_pct: Decimal,
    /// Meter start reading (Zählerstand Anfang) — optional.
    pub zaehlerstand_anfang: Option<Decimal>,
    /// Meter end reading (Zählerstand Ende) — optional.
    pub zaehlerstand_ende: Option<Decimal>,
    /// Worst quality flag across all reads contributing to this summary.
    pub quality: QualityFlag,
    /// Who obtained the period's readings — set only when every billable
    /// reading states the same origin, `null` otherwise. The § 40 Abs. 2 Nr. 6
    /// EnWG Ablesungsart is read from it.
    pub ablesung_herkunft: Option<AblesungHerkunft>,
    /// **SLP only** — standardised load profile designation.
    ///
    /// Set by the NB from the UTILMD `LIN+1` / `IMD` segment during supply-start
    /// registration.  Standard values:
    /// - `H0` — household (Haushalt)
    /// - `G0` – `G6` — commercial (Gewerbe, 0 = generic)
    /// - `L0` / `L1` / `L2` — agricultural (Landwirtschaft)
    /// - `P0` — pumping station / agriculture
    ///
    /// `None` for RLM and iMSys MaLos (metered individually).
    pub lastprofil: Option<String>,
    /// BO4E `ProfilTyp` for this MaLo.
    ///
    /// Populated from the UTILMD `TS+Z09`/`TS+Z10` qualifier or from the
    /// `bilanzierungsmethode` field in `marktd`.  Valid values per BO4E schema:
    /// - `"STANDARDLASTPROFIL"` — synthetic SLP  
    /// - `"ANALYTISCHES_VERFAHREN"` — analytically profiled (used for some Gas SLPs)
    ///
    /// `None` when unspecified (backwards-compatible — treat as SLP for existing records).
    pub profil_typ: Option<String>,
}

/// Query parameters for a billing-period summary request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingPeriodQuery {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// Start of requested billing period (inclusive).
    pub period_from: Date,
    /// End of requested billing period (inclusive).
    pub period_to: Date,
    /// Tenant scope — mandatory; mirrors `TimeSeriesQuery`.
    pub tenant: String,
    /// Which commodity, because it decides where the day *starts*.
    ///
    /// A Strom period runs 00:00–00:00 Berlin; a Gas period runs the Gastag,
    /// 06:00–06:00 (GaBi Gas, Art. 3 Nr. 6 VO (EU) 312/2014). Aggregating gas
    /// over calendar days books the 00:00–06:00 draw into the neighbouring
    /// Bilanzierungstag — six hours, every day of the year, not only across a
    /// DST transition.
    pub sparte: Sparte,
}

/// One Gasbeschaffenheit delivery (MSCONS PID 13007, `QTY+Z08` / `QTY+Z10`).
///
/// Brennwert and Zustandszahl are only meaningful together with the period they
/// apply to: the gas grid operator publishes an Abrechnungsbrennwert per supply
/// area per month, and `kWh = m³ × Hs × Z` uses the one in force for the
/// consumption month. Storing the pair without its period — by patching
/// `meter_billing_periods` alone — leaves no record of *which* month's value was
/// applied.
///
/// Source: MSCONS AHB Gas; Allgemeine Festlegungen Kap. 6; § 25 Nr. 4 MessEV /
/// DVGW G 685.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GasQualityRecord {
    /// Tenant data-isolation key.
    pub tenant: String,
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// First day the values apply to (inclusive).
    pub period_from: Date,
    /// Last day the values apply to (inclusive).
    pub period_to: Date,
    /// Abrechnungsbrennwert Hs in kWh/m³ (`QTY+Z08`).
    pub brennwert_kwh_per_m3: Option<Decimal>,
    /// Zustandszahl, dimensionless (`QTY+Z10`).
    pub zustandszahl: Option<Decimal>,
    /// PID the values were delivered under (13007).
    pub source_pid: Option<u32>,
}

// ── Correction domain types ───────────────────────────────────────────────────

/// Source category for a meter read correction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrectionSource {
    /// Correction driven by a new MSCONS message from the NB/MSB.
    MsconsUpdate,
    /// Manual correction entered by an operator.
    Operator,
    /// Automatic correction by a quality/substitution algorithm.
    AutoSubstitute,
    /// Correction from an iMSys direct push (SMGW re-read).
    ImsysDirectPush,
    /// Other / unclassified source.
    Other,
}

/// A retroactive correction to a previously stored meter interval.
///
/// Stored in `meter_read_corrections` without modifying the original row —
/// enabling full § 147 Abs. 1 AO / § 146 Abs. 4 AO (GoBD) audit-trail reconstruction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionRecord {
    /// MaLo for the corrected interval.
    pub malo_id: String,
    /// OBIS register the correction applies to.
    ///
    /// Part of the reading's primary key. A MaLo may carry several registers at
    /// one timestamp (import and export, HT and NT), so a correction that does
    /// not name one cannot identify the reading it means to change.
    #[serde(default)]
    pub obis_code: Option<String>,
    /// Interval start (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_from: OffsetDateTime,
    /// Interval end (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub dtm_to: OffsetDateTime,
    /// Energy value BEFORE the correction (kWh).
    pub original_kwh: Decimal,
    /// Quality flag BEFORE the correction.
    pub original_quality: QualityFlag,
    /// Corrected energy value (kWh).
    pub corrected_kwh: Decimal,
    /// Quality flag for the corrected value.
    pub corrected_quality: QualityFlag,
    /// Mandatory audit trail: why was this corrected?
    pub reason: String,
    /// What triggered this correction (MSCONS, operator, algorithm).
    pub source: CorrectionSource,
    /// Operator name or system ID.
    pub corrected_by: Option<String>,
    /// MSCONS process ID that triggered this correction (if applicable).
    pub process_id: Option<Uuid>,
    /// MSCONS PID (if applicable).
    pub pid: Option<u32>,
}

/// Corrections for one Marktlokation submitted to `POST /api/v1/corrections/{malo_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionRequest {
    /// Each correction identifies the stored interval and its replacement.
    pub corrections: Vec<CorrectionRecord>,
}

/// Response from `POST /api/v1/corrections/{malo_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrectionResponse {
    /// Number of intervals corrected.
    pub corrected_count: usize,
    /// UUIDs of the created correction records.
    pub correction_ids: Vec<Uuid>,
}

#[cfg(test)]
mod mscons_pid_tests {
    use super::{ALL_MSCONS_PIDS, MSCONS_PIDS, mscons_pid_description};

    /// Every PID the platform accepts must have a name taken from the AHB.
    ///
    /// A receipt labelled "Unbekannter MSCONS PID" tells an operator nothing,
    /// and a *wrong* label is worse — it sends them to the wrong AHB section.
    #[test]
    fn every_accepted_pid_is_named() {
        for &pid in ALL_MSCONS_PIDS {
            assert_ne!(
                mscons_pid_description(pid),
                "Unbekannter MSCONS PID",
                "PID {pid} is accepted but has no description"
            );
        }
    }

    /// Names pinned to the AHB 3.2 "Tabellenspalte" headings, so an edit
    /// cannot quietly reword them.
    #[test]
    fn names_match_the_ahb_tabellenspalte() {
        for (pid, expected) in [
            (13003, "Summenzeitreihe (MaBiS)"),
            (13005, "EEG-Überführungszeitreihe"),
            (13006, "Messwert Storno"),
            (
                13015,
                "Arbeit + Leistungsmaximum im Kalenderjahr vor Lieferbeginn",
            ),
            (13016, "Energiemenge und Leistungsmaximum"),
            (
                13018,
                "Lastgang Messlokation, Netzkoppelpunkt, Netzlokation",
            ),
            (13019, "Energiemenge (Strom)"),
            (13025, "Lastgang Marktlokation, Tranche"),
            (13026, "EEG-Überführungszeitreihe aufgrund Ausfallarbeit"),
            (13027, "Werte nach Typ 2"),
        ] {
            assert_eq!(mscons_pid_description(pid), expected, "PID {pid}");
        }
    }

    /// The doc table on `MSCONS_PIDS` and `mscons_pid_description` render one
    /// source, so they must not drift.
    #[test]
    fn pid_table_matches_descriptions() {
        // The table as it appears in the `MSCONS_PIDS` doc comment.
        let table = include_str!("model.rs");
        let table = table
            .split("/// | PID   | Direction   | Anwendungsfall |")
            .nth(1)
            .expect("the PID table is in the MSCONS_PIDS doc comment")
            .split("///\n")
            .next()
            .expect("table block");

        for &pid in MSCONS_PIDS {
            assert_eq!(
                table.matches(&format!("| {pid} |")).count(),
                1,
                "PID {pid} is owned by edmd but not documented exactly once"
            );
        }

        // The Anwendungsfall column is the AHB heading, so the check is on the
        // distinguishing term rather than on string equality.
        for (pid, term) in [
            (13005u32, "EEG-Überführungszeitreihe"),
            (13006, "Messwert Storno"),
            (13007, "Gasbeschaffenheit"),
            (13013, "Allokationsliste"),
            (13015, "Leistungsmaximum im Kalenderjahr"),
            (13016, "Energiemenge und Leistungsmaximum"),
            (13017, "Zählerstand (Strom)"),
            (13018, "Lastgang Messlokation"),
            (13019, "Energiemenge (Strom)"),
            (13025, "Lastgang Marktlokation"),
            (13027, "Werte nach Typ 2"),
        ] {
            assert!(
                table.contains(term),
                "the table must name PID {pid} as {term:?}"
            );
            let described = mscons_pid_description(pid);
            assert!(
                described.contains(term) || term.contains(described),
                "PID {pid}: table says {term:?}, description says {described:?}"
            );
        }
    }

    /// A Storno withdraws values, so it must be received but never treated as a
    /// value delivery.
    #[test]
    fn storno_pids_are_accepted_but_are_not_value_deliveries() {
        for &pid in super::STORNO_PIDS {
            assert!(
                MSCONS_PIDS.contains(&pid),
                "a Storno is a Messwesen Anwendungsfall edmd owns: {pid}"
            );
            assert!(
                ALL_MSCONS_PIDS.contains(&pid),
                "a Storno must be an accepted PID: {pid}"
            );
            assert!(
                !super::ESA_TYP2_PIDS.contains(&pid),
                "a Storno is not a Typ-2 delivery: {pid}"
            );
        }
    }

    /// The Redispatch subset must be a subset of what the platform accepts.
    #[test]
    fn redispatch_pids_are_accepted() {
        for &pid in super::REDISPATCH_MSCONS_PIDS {
            assert!(
                ALL_MSCONS_PIDS.contains(&pid),
                "Redispatch PID {pid} is not in ALL_MSCONS_PIDS, so it would be ignored"
            );
        }
    }
}

#[cfg(test)]
mod settlement_sparte_tests {
    use super::{Sparte, settlement_sparte};

    /// No Sparte is assumed: an absent one is taken from the stored readings,
    /// and with none stored the read is refused rather than run as Strom.
    #[test]
    fn an_absent_sparte_is_the_stored_one_and_never_strom_by_default() {
        assert_eq!(settlement_sparte(None, Some(Sparte::Gas)), Ok(Sparte::Gas));
        assert!(settlement_sparte(None, None).is_err());
        assert_eq!(settlement_sparte(Some("gas"), None), Ok(Sparte::Gas));
        assert!(settlement_sparte(Some("STROM"), Some(Sparte::Gas)).is_err());
        assert!(settlement_sparte(Some("KOHLE"), None).is_err());
    }
}

#[cfg(test)]
mod ablesung_herkunft_tests {
    use super::AblesungHerkunft;

    /// Every code reads back as the origin that writes it, and the served JSON
    /// spells it the same way.
    #[test]
    fn every_origin_round_trips_through_its_code() {
        for code in AblesungHerkunft::CODES {
            let h = AblesungHerkunft::parse(code).expect("a listed code parses");
            assert_eq!(h.as_str(), *code);
            assert_eq!(serde_json::to_value(h).expect("serialises"), *code);
        }
        assert_eq!(
            AblesungHerkunft::parse("Z83"),
            None,
            "the wire code is makod's"
        );
    }
}

#[cfg(test)]
mod messtyp_wire_tests {
    use super::{
        Messtyp, MeterBillingPeriod, QualityFlag, Sparte, messtyp_as_str, messtyp_from_str,
    };

    /// Every Messtyp edmd can hold survives a round trip through its own JSON.
    ///
    /// The classification decides three statutory duties — the § 40b Abs. 3
    /// monthly Abrechnungsinformation, § 41a dynamic billing and § 14a Modul 3 —
    /// so a variant edmd can write and not read back is a variant that does not
    /// exist for any of them.
    #[test]
    fn every_messtyp_survives_the_wire() {
        for m in [Messtyp::Slp, Messtyp::Rlm, Messtyp::IMsys] {
            let json =
                serde_json::to_value(WireField { messtyp: m }).expect("a Messtyp is serialisable");
            let raw = json["messtyp"].as_str().expect("a string on the wire");
            assert_eq!(raw, messtyp_as_str(m));
            assert_eq!(
                messtyp_from_str(raw),
                Some(m),
                "{raw} must read back as the value that wrote it"
            );
            let back: WireField =
                serde_json::from_value(json).expect("edmd reads its own JSON back");
            assert_eq!(back.messtyp, m);
        }
    }

    /// A spelling edmd does not write is refused, not read as `SLP`: an iMSys
    /// MaLo silently reclassified loses every duty that hangs off the Messtyp.
    #[test]
    fn an_unknown_spelling_is_refused() {
        assert_eq!(messtyp_from_str("I_MSYS"), None);
        assert_eq!(messtyp_from_str("Lastgang"), None);
        assert_eq!(messtyp_from_str(""), None);
        assert!(
            serde_json::from_value::<WireField>(serde_json::json!({ "messtyp": "I_MSYS" }))
                .is_err()
        );
    }

    /// The aggregate `billingd` reads carries the pinned form, not the derive's.
    #[test]
    fn the_billing_period_aggregate_states_imsys() {
        let period = MeterBillingPeriod {
            malo_id: "51238696781".to_owned(),
            period_from: time::macros::date!(2026 - 01 - 01),
            period_to: time::macros::date!(2026 - 01 - 31),
            messtyp: Messtyp::IMsys,
            sparte: Sparte::Strom,
            arbeitsmenge_kwh: rust_decimal::Decimal::ZERO,
            coverage_pct: rust_decimal::Decimal::ONE_HUNDRED,
            arbeitsmenge_ht_kwh: None,
            arbeitsmenge_nt_kwh: None,
            spitzenleistung_kw: None,
            brennwert_kwh_per_m3: None,
            zustandszahl: None,
            zaehlerstand_anfang: None,
            zaehlerstand_ende: None,
            quality: QualityFlag::Measured,
            ablesung_herkunft: None,
            lastprofil: None,
            profil_typ: None,
        };
        let json = serde_json::to_value(&period).expect("the aggregate serialises");
        assert_eq!(json["messtyp"], "IMSYS");
    }

    /// A struct with the one field, so the round trip exercises the same
    /// `#[serde(with = …)]` the aggregate carries.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct WireField {
        #[serde(with = "super::messtyp_serde")]
        messtyp: Messtyp,
    }
}
