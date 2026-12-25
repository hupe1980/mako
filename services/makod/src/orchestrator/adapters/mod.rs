//! `MessageAdapter` registries for all domain workflows.
//!
//! This module is the **wiring layer** between raw parsed `AnyMessage` values
//! (produced by `edi-energy`) and typed domain commands (consumed by each
//! workflow). It is the only place in the codebase that knows about both sides.
//!
//! # Design rationale
//!
//! Domain crates (`mako-gpke`, `mako-wim`, …) contain **pure domain logic**
//! and must never import `edi-energy`. The field-extraction code that maps
//! wire-format EDIFACT segments to domain command fields lives here, where
//! both `edi-energy` and the domain crates are visible.
//!
//! # Cross-FV behaviour
//!
//! Each registry registers a single `FnAdapter` that accepts **all known BDEW
//! format versions** (FV ≥ `FV2024-10-01`). The UTILMD S2.x wire format for
//! the fields used by the current workflows has been stable across all current
//! BDEW format versions. When a future release changes field layout, add an
//! internal branch on `fv` inside the adapter closure.
//!
//! # Adding a new format version
//!
//! 1. Add the new `FormatVersion` to `known_fvs()` below.
//! 2. If the wire format changed, branch inside the adapter closure.
//! 3. Rebuild and verify the startup `validate_policy` check passes.

use std::any::Any;

use dvgw_edi::{DvgwDocument, DvgwMessage, DvgwMessageType};
use edi_energy::{AnyMessage, EdiEnergyMessage};
use edifact::OwnedSegment;
use mako_engine::{
    error::EngineError,
    message_adapter::{AdapterRegistry, FnAdapter},
    types::{
        BillingPeriod, DeviceId, MaLo, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator,
    },
    version::FormatVersion,
};
use mako_gabi_gas::AllocationVersion;
use mako_invoic::InvoicCommand;
use rubo4e::current as bo4e;
use rust_decimal::Decimal;

/// The `SG4` facts every LF-answered Vorgang carries beyond its dates.
///
/// One extractor for **both** Festlegungen. `mako_pruefung` branches on all of
/// these, `processd` only ever sees what the `de.mako.engine.process.initiated`
/// notification carries, and the notification contract
/// ([`mako_engine::lf_vorgang::LfVorgangsdaten`]) is Sparte-neutral — so an
/// adapter that drops a field turns every decision into an escalation.
///
/// # Errors
///
/// A `DTM+471` or `DTM+158` that names no German day — see [`prozesstag`].
pub(crate) fn lf_vorgangsdaten(
    u: &edi_energy::messages::utilmd::UtilmdMessage,
) -> Result<mako_engine::lf_vorgang::LfVorgangsdaten, EngineError> {
    use edi_energy::messages::utilmd::UtilmdParty;
    use edi_energy::utilmd_codes::dtm;

    let first = u.transactions().first();
    let grund = first.and_then(|t| t.transaktionsgrund());
    Ok(mako_engine::lf_vorgang::LfVorgangsdaten {
        gas_anmeldung: None,
        balancing_end: prozesstag(sg4_dtm(first, "159"), utilmd_sparte(u))?,
        transaktionsgrund: grund.as_ref().map(|g| g.grund.clone()),
        transaktionsgrund_ergaenzung: grund.and_then(|g| g.ergaenzung),
        vorgangsnummer: first
            .and_then(|t| t.vorgangsnummer())
            .map(ToOwned::to_owned),
        uet_lieferanmeldung: first
            .and_then(|t| t.date(dtm::UET_LIEFERANMELDUNG))
            .map(ToOwned::to_owned),
        // `DTM+471` and `DTM+93` are mutually exclusive on a Kündigung. Its
        // presence *is* the answer to `E_0614` Prüfschritt 60, so it is carried
        // as its own field rather than folded into `process_date`.
        naechstmoeglicher_termin: prozesstag(
            sg4_dtm(first, dtm::ENDE_NAECHSTMOEGLICH),
            utilmd_sparte(u),
        )?,
        // `DTM+158` — a Gas 44013's Bilanzierungsbeginn, which its 44014
        // restates.
        bilanzierungsbeginn: prozesstag(
            sg4_dtm(first, dtm::BILANZIERUNGSBEGINN),
            utilmd_sparte(u),
        )?,
        // `SG12 NAD+Z09` — the Kundenname the LFN put in its Anmeldung, which
        // the NB copies into the 55010. `E_0624` Prüfschritt 50 has no other
        // source for it, and without it the whole Ein-/Auszug arm escalates.
        kunde_name: first.and_then(|t| t.kunde()).and_then(UtilmdParty::name),
        kunde_namensformat: first
            .and_then(|t| t.kunde())
            .and_then(|k| k.nad.name_format.clone()),
        // `SG12 NAD+VY` — the Neulieferant. The 55010 is the only message that
        // names it to the LFA before the switch completes.
        lfn_mp_id: first
            .and_then(|t| t.party(edi_energy::utilmd_codes::nad::ZUGEHOERIGE_PARTEI))
            .and_then(|p| p.nad.party_id.clone()),
        // `DTM+206` — the Geräteausbauzeitpunkt a Stilllegung 55007 names and
        // the LF's 55008 restates (Bedingung `[79]`).
        geraeteausbaudatum: prozesstag(sg4_dtm(first, dtm::GERAETEAUSBAUDATUM), utilmd_sparte(u))?,
    })
}

/// A bounded Strom Zuordnung carries both DTM+93 and an STS+7 end reason.
pub(crate) fn strom_fixed_term(
    u: &edi_energy::messages::utilmd::UtilmdMessage,
    validation_passed: bool,
) -> Result<Option<mako_engine::lf_vorgang::FixedSupplyTerm>, EngineError> {
    let tx = u.transactions().first();
    let end = prozesstag(
        sg4_dtm(tx, edi_energy::utilmd_codes::dtm::ENDE_ZUM),
        mako_fristen::Sparte::Strom,
    )?;
    let reason = tx
        .and_then(|t| t.transaktionsgrund())
        .and_then(|g| g.befristet);
    match (end, reason) {
        (Some(end), Some(reason)) => Ok(Some(mako_engine::lf_vorgang::FixedSupplyTerm {
            end,
            reason,
        })),
        (None, None) => Ok(None),
        _ if !validation_passed => Ok(None),
        _ => Err(EngineError::Deserialization(
            "bounded Strom Zuordnung requires DTM+93 and its STS+7 end reason".into(),
        )),
    }
}

/// The Sparte a UTILMD belongs to, read off its release: every Gas UTILMD
/// release code begins `G`, every Strom one `S`.
pub(crate) fn utilmd_sparte(
    u: &edi_energy::messages::utilmd::UtilmdMessage,
) -> mako_fristen::Sparte {
    if u.assoc_code().starts_with('G') {
        mako_fristen::Sparte::Gas
    } else {
        mako_fristen::Sparte::Strom
    }
}

/// The first `SG4 DTM` of `tx` with DE 2005 `qualifier`.
pub(crate) fn sg4_dtm<'a>(
    tx: Option<&'a edi_energy::messages::utilmd::UtilmdTransaction>,
    qualifier: &str,
) -> Option<&'a edi_energy::messages::segments::Dtm> {
    tx?.dtm.iter().find(|d| d.qualifier == qualifier)
}

/// The German calendar date (`YYYYMMDD`) an inbound process date names.
///
/// A `303` process date is the UTC instant at which the German day begins —
/// 00:00 Europe/Berlin in Strom, the Gastag's 06:00 in Gas (Allgemeine
/// Festlegungen V6.1d Kap. 3.1, which also has the receiver convert UTC back
/// into gesetzliche deutsche Zeit). So `DTM+92:202612312300?+00:303` on a
/// Strom Anmeldung is 01.01.2027; its first eight digits are the day before.
/// [`mako_fristen::tag_des_beginns`] is the inverse, and an instant that begins
/// no day in the Sparte is refused rather than rounded to one. A `DTM` in any
/// other format (`102`, `610`, …) is returned as written.
///
/// # Errors
///
/// [`EngineError::Deserialization`] for a `303` value that is not an instant,
/// or not the beginning of a German day in `sparte`.
pub(crate) fn prozesstag(
    dtm: Option<&edi_energy::messages::segments::Dtm>,
    sparte: mako_fristen::Sparte,
) -> Result<Option<String>, EngineError> {
    let Some(dtm) = dtm else { return Ok(None) };
    let Some(value) = dtm.value.as_deref() else {
        return Ok(None);
    };
    if dtm.format.as_deref() != Some("303") {
        return Ok(Some(value.to_owned()));
    }
    let instant = parse_dtm_datetime(value, Some("303")).ok_or_else(|| {
        EngineError::Deserialization(format!(
            "DTM+{} {value:?} is not a CCYYMMDDHHMMZZZ instant",
            dtm.qualifier
        ))
    })?;
    let tag = mako_fristen::tag_des_beginns(instant, sparte)
        .map_err(|e| EngineError::Deserialization(format!("DTM+{}: {e}", dtm.qualifier)))?;
    Ok(Some(format!(
        "{:04}{:02}{:02}",
        tag.year(),
        tag.month() as u8,
        tag.day()
    )))
}

/// Convert an `edi_energy::Pruefidentifikator` to the domain `Pruefidentifikator`.
///
/// This is the only permitted crossing point between the two crates for PID values.
/// The `edi-energy` type guarantees the code is already in the 10 000–99 999 range,
/// so the conversion must always succeed.
#[inline]
fn convert_pid(p: edi_energy::Pruefidentifikator) -> Result<Pruefidentifikator, EngineError> {
    Pruefidentifikator::new(p.as_u32())
        .map_err(|e| EngineError::Deserialization(format!("PID out of range: {e}")))
}

/// Parse a `DTM` value into a UTC datetime, honouring the segment's own DE 2379.
///
/// The one `DTM` codec of the adapters, on `edifact::DtmValue`: `102` is
/// `CCYYMMDD` (midnight UTC), `303`/`304` the instant `CCYYMMDDHHMM[SS]ZZZ`
/// names with its zone. A `DTM` whose DE 2379 says anything else is not a point
/// in time — `203` carries no zone, `273` is a duration, `802` a month count —
/// so it yields `None` rather than a guess, and so does a value that does not
/// match its format: a `303` without its zone is refused, not read as UTC.
///
/// The format element decides, never the caller's expectation: the AHBs put
/// nearly every date in `303`, and reading one as `CCYYMMDD` yields nothing.
pub(crate) fn parse_dtm_datetime(
    value: &str,
    format: Option<&str>,
) -> Option<time::OffsetDateTime> {
    let dtm = edifact::DtmValue::parse(value, format?).ok()?;
    match dtm.format() {
        edifact::DtmFormat::Ccyymmdd => Some(dtm.to_date().ok()?.midnight().assume_utc()),
        f if f.is_zoned() => Some(
            dtm.to_offset_date_time()
                .ok()?
                .to_offset(time::UtcOffset::UTC),
        ),
        _ => None,
    }
}
use mako_gabi_gas::{
    AllocationCommand, GaBiGasAllocationWorkflow, GaBiGasInvoicWorkflow,
    GaBiGasMehrMindermengenWorkflow, GaBiGasNominationWorkflow, MehrMindermengenCommand,
    NominationCommand, NomresAcceptance,
};
use mako_geli_gas::{
    GasKommunikationsdatenCommand, GasMsconsDatenCommand, GasSperrungNbCommand,
    GasSupplierChangeCommand, GeliGasMsconsWorkflow, GeliGasPartinWorkflow,
    GeliGasSperrprozesseInvoicWorkflow, GeliGasSperrungLfWorkflow, GeliGasSperrungNbWorkflow,
    GeliGasStornierungCommand, GeliGasStornierungWorkflow, GeliGasSupplierChangeWorkflow,
};
use mako_gpke::{
    AbrechnungsdatenCommand as GpkeAbrechnungsdatenCommand, AllokationslisteCommand,
    AnfrageBestellungCommand, AnfrageSperrung, AnkuendigungZuordnungLfCommand,
    BeendigungZuordnungCommand, DatenabrufCommand, DatenabrufMsbCommand, GdaAnfrage, GdaCommand,
    GpkeAbrechnungWorkflow, GpkeAbrechnungsdatenWorkflow, GpkeAllokationslisteWorkflow,
    GpkeAnfrageBestellungWorkflow, GpkeAnkuendigungZuordnungLfWorkflow,
    GpkeBeendigungZuordnungWorkflow, GpkeDatenabrufMsbWorkflow, GpkeDatenabrufWorkflow,
    GpkeGeschaeftsdatenanfrageWorkflow, GpkeKonfigurationAenderungWorkflow,
    GpkeLfAbmeldungWorkflow, GpkeLfAnmeldungWorkflow, GpkeMesswerteLieferungWorkflow,
    GpkeNeuanlageWorkflow, GpkePartinWorkflow, GpkeSperrungLfWorkflow, GpkeSperrungMsbWorkflow,
    GpkeSperrungWorkflow, GpkeStornierungCommand, GpkeStornierungWorkflow,
    GpkeSupplierChangeWorkflow, GpkeUtiltsWorkflow, KommunikationsdatenCommand,
    KonfigurationAenderungCommand, LfAbmeldungCommand, LfAnmeldungCommand,
    MesswerteLieferungCommand, NeuanlageCommand, SperrungCommand, SperrungMsbCommand,
    SupplierChangeCommand, UtiltsKonfigCommand, WerteAnfrage,
};
use mako_mabis::{
    ClearinglisteCommand, Datenstatus, IFTSTA_ABWEISUNG_PID, IFTSTA_DATENSTATUS_PIDS,
    MabisBillingWorkflow, MabisClearinglisteWorkflow, SzrVersion,
};
use mako_wim::{
    DeviceChangeCommand, GeraeteubernahmeCommand, PreisanfrageCommand, PreislisteCommand,
    TechnikAenderungCommand, WeiterverpflichtungCommand, WimDeviceChangeWorkflow,
    WimGeraeteubernahmeWorkflow, WimInsrptWorkflow, WimInvoicWorkflow, WimPreisanfrageWorkflow,
    WimPreislisteWorkflow, WimTechnikAenderungWorkflow, WimWeiterverpflichtungWorkflow,
    esa_wertebestellung::EsaWertebestellungWorkflow, insrpt::StoerungsmeldungCommand,
    wertebestellung::WimWertebestellungWorkflow,
};

// ── Per-domain registry submodules ───────────────────────────────────────────
//
// One file per market-communication domain. Every registry fn is re-exported
// here so the flat `crate::adapters::*_registry` paths keep working.

pub(crate) mod emob;
mod gabi_gas;
mod geli_gas;
mod gpke;
mod mabis;
mod msb_eingang;
mod sperrung_lf;
mod wim;

pub use emob::*;
pub use gabi_gas::*;
pub use geli_gas::*;
pub use gpke::*;
pub use mabis::*;
pub use msb_eingang::*;
pub use sperrung_lf::*;
pub use wim::*;
// ── Known format versions ─────────────────────────────────────────────────────

// The set of BDEW format versions for which all active domain workflows must
// have registered adapters.
// ── AHB verdict ───────────────────────────────────────────────────────────────

/// Run the message's own release profile over it and report the verdict.
///
/// Returns `(passed, errors)`. Adapters put both on the command so the workflow
/// can answer an AHB violation with the Ablehnung or the negative APERAK its
/// process prescribes, instead of acting on a message that does not conform.
///
/// # Why this is one function
///
/// Thirty-nine call sites across 36 of the 66 adapter registries open with the
/// same nine lines; the other 30 registries — mostly answer-PID adapters, whose
/// messages publish no AHB Anwendungsfall of their own — do not validate at
/// all. Sharing the verdict keeps the two halves from disagreeing about what
/// "passed" means.
///
/// The **metric** is not emitted here. `makod_validation_failed_total` must
/// count messages, not adapter invocations, and only about half of them reach
/// an adapter that asks. It is emitted once per inbound message at the ingest
/// boundary instead — see `edifact_api::record_ahb_conformance`.
///
/// # A note on `Err`
///
/// `validate()` fails when no profile is registered for the message's release —
/// which is the ordinary case for the answer PIDs that close an order we sent,
/// since they carry no AHB Anwendungsfall of their own. That is reported as
/// **not passed** with no errors listed, the conservative reading: nothing was
/// checked, so nothing may be asserted. It is deliberately *not* counted as a
/// validation failure, because a metric that conflates "the message broke a
/// rule" with "there was no rule to break" alerts on normal traffic and is
/// therefore ignored. Some adapters additionally refuse a *vacuous* pass — a
/// profile that exists but carries no imported AHB rules for the PID — at their
/// own call site, because whether an unchecked message may be acted on is a
/// per-process decision.
pub(crate) fn ahb_verdict(msg: &AnyMessage) -> (bool, Vec<String>) {
    let Some(report) = ahb_pruefung(msg) else {
        return (false, Vec::new());
    };
    if report.is_valid() {
        return (true, Vec::new());
    }
    (
        false,
        report.errors().iter().map(|e| format!("{e}")).collect(),
    )
}

/// The whole report of `msg`'s AHB-Prüfung against its own release profile —
/// errors and warnings, among them the `FMT-` Formatbedingung findings, which
/// [`ahb_verdict`] leaves out because they never decide `validation_passed`.
/// `None` when no profile is registered for the message's release.
pub(crate) fn ahb_pruefung(msg: &AnyMessage) -> Option<edi_energy::EdiEnergyReport> {
    // Which Formatversion the message is judged under follows the day it is
    // judged on, and that day is the German one — see `mako_fristen::heute`.
    msg.validate_on_date(msg.reference_date().unwrap_or_else(mako_fristen::heute))
        .ok()
}

/// The findings of `report` that are AHB-Fehler of their class, each with its
/// [`Fehlerklasse`]: every error but an element „not part of the
/// Prüfschablone", which Kap. 2.1.2 (S. 11) has the receiver ignore
/// („Informationen, die gemäß des Prüfidentifikators nicht enthalten sein
/// sollten"), and every Formatbedingung finding, which the validator raises as
/// a warning.
///
/// [`Fehlerklasse`]: crate::ingest_dispatcher::Fehlerklasse
pub(crate) fn ahb_findings(
    report: &edi_energy::EdiEnergyReport,
) -> impl Iterator<
    Item = (
        crate::ingest_dispatcher::Fehlerklasse,
        &edifact::ValidationIssue,
    ),
> {
    use crate::ingest_dispatcher::Fehlerklasse;
    report.iter_issues().filter_map(|e| {
        let rule = e.rule_id()?;
        let klasse = Fehlerklasse::of(rule)?;
        let counted = match klasse {
            Fehlerklasse::Fmt => true,
            Fehlerklasse::Mig | Fehlerklasse::Ahb => {
                e.severity == edifact::ValidationSeverity::Error
                    && !rule.ends_with("-NOT-PERMITTED")
            }
        };
        counted.then_some((klasse, e))
    })
}

/// What the Verarbeitbarkeitsprüfung's AHB step (APERAK AHB 1.1 Kap. 2.1.2)
/// found in a message, as far as an APERAK can say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AhbBefund {
    /// No AHB-Fehler — or no profile to judge the message by, which is not a
    /// rule broken.
    Verarbeitbar,
    /// The AHB-Fehler the APERAK has a code for (Kap. 4.3), every one of them
    /// (Kap. 2.1.1, S. 10: „Es sind alle AHB-Fehler anzugeben"), in the order
    /// found. Never empty.
    Fehler(Vec<AhbFehler>),
    /// Errors the APERAK names no code for here (a MIG or semantic finding):
    /// neither an Anerkennung nor a guessed Fehlermeldung is owed by the door.
    Ungeklaert,
}

/// One coded AHB-Fehler — one `SG4 ERC` group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AhbFehler {
    /// The `ERC` DE 9321: `Z29` for a missing Muss element, `Z39` for a code
    /// outside the permitted ones, `Z35` for a value that breaks its
    /// Formatbedingung.
    pub(crate) code: &'static str,
    /// The rule-id family the finding came from.
    pub(crate) klasse: crate::ingest_dispatcher::Fehlerklasse,
    /// The MIG name of the faulty segment — the obligatory Ortsangabe
    /// (Kap. 2.1.2.1).
    pub(crate) ortsangabe: Option<String>,
    /// The finding, for `FTX+ABO`.
    pub(crate) reason: String,
}

/// The `ERC` code an AHB-Prüfung finding is answered with, where APERAK
/// AHB 1.1 has one for it (Kap. 2.1.2.1, S. 12, names all three; Kap. 4.3
/// defines them):
///
/// * `AHB-…-MISSING` — `Z29` „Erforderliche Angabe für diesen Anwendungsfall
///   fehlt" (S. 41).
/// * `AHB-…-CODE` — `Z39` „Code nicht aus erlaubtem Wertebereich" (S. 46).
/// * `FMT-…` — `Z35` „Format nicht eingehalten": „Der im Geschäftsvorfall
///   angegebene Wert eines Datenelements erfüllt nicht die dafür festgelegte
///   Formatdefinition", the Formatdefinitionen numbered 901 to 999 (S. 45);
///   Kap. 2.1.2 (S. 10) makes them part of the Prüfschablone.
///
/// All three oblige the Ortsangabe of Kap. 2.1.2.1–2.1.2.2 (S. 12): the MIG
/// name of the faulty segment.
pub(crate) fn erc_of(rule: &str) -> Option<&'static str> {
    if rule.starts_with(edi_energy::profile::validate::FMT_PREFIX) {
        Some(mako_engine::erc::codes::Z35)
    } else if !rule.starts_with("AHB-") {
        None
    } else if rule.ends_with("-MISSING") {
        Some(mako_engine::erc::codes::Z29)
    } else if rule.ends_with("-CODE") {
        Some(mako_engine::erc::codes::Z39)
    } else {
        None
    }
}

/// Classify `msg`'s AHB findings into what an APERAK can answer.
///
/// Every coded finding is its own [`AhbFehler`]; a finding with no code beside
/// them is named in the first one's text, so nothing the check found goes
/// unreported. Formatbedingung findings take part only with
/// `formatbedingungen` — the door reports them where it refuses their class,
/// so a counted-only format finding does not change the answer.
pub(crate) fn ahb_befund(msg: &AnyMessage, formatbedingungen: bool) -> AhbBefund {
    use crate::ingest_dispatcher::Fehlerklasse;
    let Some(report) = ahb_pruefung(msg) else {
        return AhbBefund::Verarbeitbar;
    };
    let findings = report.iter_issues().filter(|e| {
        let rule = e.rule_id();
        if rule.is_some_and(|r| r.starts_with(edi_energy::profile::validate::FMT_PREFIX)) {
            return formatbedingungen;
        }
        e.severity == edifact::ValidationSeverity::Error
            && !rule.is_some_and(|r| r.ends_with("-NOT-PERMITTED"))
    });
    let mut fehler: Vec<AhbFehler> = Vec::new();
    let mut uncoded: Vec<String> = Vec::new();
    for e in findings {
        let rule = e.rule_id().unwrap_or_default();
        match (erc_of(rule), Fehlerklasse::of(rule)) {
            (Some(code), Some(klasse)) => fehler.push(AhbFehler {
                code,
                klasse,
                ortsangabe: e
                    .context_get("segment_name")
                    .map(str::to_owned)
                    .or_else(|| e.segment_tag().map(str::to_owned)),
                reason: e.message.clone(),
            }),
            _ => uncoded.push(e.message.clone()),
        }
    }
    let Some(first) = fehler.first_mut() else {
        return if uncoded.is_empty() {
            AhbBefund::Verarbeitbar
        } else {
            AhbBefund::Ungeklaert
        };
    };
    if !uncoded.is_empty() {
        first.reason = format!("{}; ferner: {}", first.reason, uncoded.join("; "));
    }
    AhbBefund::Fehler(fehler)
}

// ── MSCONS interval decoding ──────────────────────────────────────────────────

/// `SG10 DTM` DE 2379 format `303` — `CCYYMMDDHHMMZZZ`.
const DTM_FORMAT_CCYYMMDDHHMMZZZ: &str = "303";

/// Convert a `SG10 DTM` value in format `303` to RFC 3339.
///
/// The interval PIDs all mandate `303` with `[931] Format: ZZZ = +00`, so the
/// offset is on the wire and nothing has to be assumed. A value in any other
/// format is **refused** rather than read as UTC: `102` (`CCYYMMDD`) and `203`
/// (`CCYYMMDDHHMM`) carry no offset, and guessing one is a silent one-hour
/// error for half the year — on a quarter-hour settlement value.
fn dtm303_to_rfc3339(value: &str, format: Option<&str>) -> Option<String> {
    if format != Some(DTM_FORMAT_CCYYMMDDHHMMZZZ) {
        return None;
    }
    // `202606010000+00`, decoded by the one codec: a malformed value — a
    // missing zone, a multi-byte character a UNOC:3 interchange can put here —
    // is a fact about the message and becomes `None`, never a panic. Hour `24`
    // is the next day's `00`.
    let dtm = edifact::DtmValue::parse(value, DTM_FORMAT_CCYYMMDDHHMMZZZ).ok()?;
    let zone = time::UtcOffset::from_hms(dtm.offset_hours()?, 0, 0).ok()?;
    let at = dtm.to_offset_date_time().ok()?.to_offset(zone);
    let hours = at.offset().whole_hours();
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:00{}{:02}:00",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        if hours < 0 { '-' } else { '+' },
        hours.unsigned_abs(),
    ))
}

/// Decode every `SG9`/`SG10` reading in an MSCONS into [`MeteredInterval`]s.
///
/// # Why this exists
///
/// The readings are the payload. Taking only the `SG5 NAD` party id off an
/// MSCONS leaves a delivery that arrives, is acknowledged, completes its
/// process — and reaches the ERP as `{"pid": 13027}`, while `edmd`'s interval
/// store and its ESA Typ-2 store both wait on a `reads` array nothing produced.
///
/// The OBIS code is inherited from the `SG9 PIA` of the line item the reading
/// sits under and the Messlokation from the `SG6 LOC`, because a reading is
/// only interpretable together with the register and the location it belongs
/// to.
///
/// A reading whose period cannot be established is skipped rather than dated
/// by guesswork; the count is returned so the caller can say how many.
/// The unit an MSCONS column leaves implicit: most Prüfschablonen list no
/// `QTY` DE 6411, and the OBIS-Kennzahl's measurement kind (`C.D.E`, D) says
/// whether the figure is energy (`8`, `9`, `29`, `30` — kWh) or power (`6`,
/// `7` — kW).
fn unit_for_obis(obis: &str) -> Option<String> {
    let after_medium = obis.rsplit(':').next()?;
    let mut parts = after_medium.split('.');
    let _c = parts.next()?;
    let d: u32 = parts.next()?.parse().ok()?;
    match d {
        8 | 9 | 29 | 30 => Some("KWH".to_owned()),
        6 | 7 => Some("KWT".to_owned()),
        _ => None,
    }
}

pub(crate) fn mscons_intervals(
    msg: &edi_energy::messages::mscons::MsconsMessage,
) -> (Vec<mako_engine::types::MeteredInterval>, usize) {
    use mako_engine::types::MeteredInterval;

    let mut out = Vec::new();
    let mut skipped = 0usize;
    for dp in msg.delivery_points() {
        for series in &dp.time_series {
            // `SG6 LOC+172` is the Meldepunkt; only a Messlokation belongs in
            // `melo_id`, and `LOC+172` is polymorphic (it accepts a MaLo too),
            // so the 33-character shape is what distinguishes them.
            let melo_id = series
                .loc
                .location_id
                .as_deref()
                .filter(|id| id.len() == 33)
                .map(str::to_owned);
            for item in &series.items {
                let obis_code = item
                    .pia
                    .as_ref()
                    .and_then(|p| p.item_number.as_deref())
                    .map(str::to_owned);
                for q in &item.quantities {
                    let find = |qualifier: &str| {
                        q.dtm
                            .iter()
                            .find(|d| d.qualifier == qualifier)
                            .and_then(|d| {
                                dtm303_to_rfc3339(d.value.as_deref()?, d.format.as_deref())
                            })
                    };
                    let (Some(dtm_from), Some(dtm_to), Some(quantity)) =
                        (find("163"), find("164"), q.qty.value.clone())
                    else {
                        // A Zählerstand is dated by its `DTM+7` and decoded by
                        // [`mscons_zaehlerstaende`]; it is not an undated
                        // interval.
                        if find("7").is_none() || q.qty.value.is_none() {
                            skipped += 1;
                        }
                        continue;
                    };
                    out.push(MeteredInterval {
                        obis_code: obis_code.clone(),
                        melo_id: melo_id.clone(),
                        dtm_from,
                        dtm_to,
                        quantity,
                        unit: q
                            .qty
                            .unit
                            .clone()
                            .or_else(|| obis_code.as_deref().and_then(unit_for_obis)),
                        qualifier: q.qty.qualifier.clone(),
                        // `SG10 STS+Z33` Plausibilisierungshinweis, DE 9013 in
                        // C556 (MSCONS MIG 2.5, S. 38) — up to four per value.
                        plausibilisierung: q
                            .status
                            .iter()
                            .filter(|s| s.category.as_deref() == Some("Z33"))
                            .filter_map(|s| s.reason_code.clone())
                            .collect(),
                    });
                }
            }
        }
    }
    (out, skipped)
}

/// Decode every `SG10` Zählerstand in an MSCONS — a register value dated by
/// its `DTM+7` Nutzungszeitpunkt rather than a `DTM+163`/`164` span.
///
/// MSCONS MIG 2.5 makes the Nutzungszeitpunkt the instant a Zählerstand is
/// processed at (S. 35) and says of the `DTM+9` Ablesedatum and the `DTM+60`
/// Ausführungs-/Änderungszeitpunkt „Für die weitere prozessuale Verarbeitung
/// des Wertes ist ausschließlich der Nutzungszeitpunkt relevant." (S. 34,
/// S. 36). A value with neither a span nor a Nutzungszeitpunkt is counted as
/// undated rather than filed at a guessed instant.
pub(crate) fn mscons_zaehlerstaende(
    msg: &edi_energy::messages::mscons::MsconsMessage,
) -> (Vec<mako_engine::types::MeteredZaehlerstand>, usize) {
    use mako_engine::types::MeteredZaehlerstand;

    let mut out = Vec::new();
    let mut undated = 0usize;
    for dp in msg.delivery_points() {
        for series in &dp.time_series {
            let melo_id = series
                .loc
                .location_id
                .as_deref()
                .filter(|id| id.len() == 33)
                .map(str::to_owned);
            for item in &series.items {
                let obis_code = item
                    .pia
                    .as_ref()
                    .and_then(|p| p.item_number.as_deref())
                    .map(str::to_owned);
                for q in &item.quantities {
                    let find = |qualifier: &str| {
                        q.dtm
                            .iter()
                            .find(|d| d.qualifier == qualifier)
                            .and_then(|d| {
                                dtm303_to_rfc3339(d.value.as_deref()?, d.format.as_deref())
                            })
                    };
                    // An interval value belongs to `mscons_intervals`.
                    if find("163").is_some() && find("164").is_some() {
                        continue;
                    }
                    let (Some(at), Some(value)) = (find("7"), q.qty.value.clone()) else {
                        undated += 1;
                        continue;
                    };
                    out.push(MeteredZaehlerstand {
                        obis_code: obis_code.clone(),
                        melo_id: melo_id.clone(),
                        at,
                        value,
                        unit: q.qty.unit.clone(),
                        qualifier: q.qty.qualifier.clone(),
                        plausibilisierung: q
                            .status
                            .iter()
                            .filter(|s| s.category.as_deref() == Some("Z33"))
                            .filter_map(|s| s.reason_code.clone())
                            .collect(),
                    });
                }
            }
        }
    }
    (out, undated)
}

// ── IFTSTA extraction helpers ─────────────────────────────────────────────────

/// Extract a [`DeviceChangeCommand::ReceiveInformation`] from an IFTSTA message
/// routed to the WiM device-change workflow (PIDs 21009–21018).
///
/// Called from `wim_registry()` when `msg` is `AnyMessage::Iftsta`.
fn build_wim_iftsta_command(
    msg: &AnyMessage,
    received_at: time::OffsetDateTime,
) -> Result<DeviceChangeCommand, EngineError> {
    let AnyMessage::Iftsta(i) = msg else {
        return Err(EngineError::Deserialization(
            "WiM IFTSTA adapter: expected AnyMessage::Iftsta".into(),
        ));
    };
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|e| {
            EngineError::Deserialization(format!("WiM IFTSTA adapter: PID detection failed: {e}"))
        })
        .and_then(convert_pid)?;
    // The Gesamtvorgang leg is not informational: it is what makes a Zuordnung
    // constitutive (WiM Teil 1 Kap. 2.1.1). 21009/21010 report the outcome and
    // 21011/21012/21013 answer it; the takeover rides `SG15 DTM+293` on 21010
    // and 21012 (IFTSTA AHB 2.1 Kap. 6.2, `[521]`).
    let code = pid.as_u32();
    if mako_wim::geraetewechsel::GESAMTVORGANG_PIDS.contains(&code) {
        let zuordnungsbeginn = iftsta_zuordnungsbeginn(i)?;
        return Ok(match code {
            mako_wim::geraetewechsel::GESAMTVORGANG_ERFOLG_PID
            | mako_wim::geraetewechsel::GESAMTVORGANG_SCHEITERN_PID => {
                DeviceChangeCommand::ReceiveGesamtvorgang {
                    pid,
                    zuordnungsbeginn,
                    // `BGM` DE 1004 and `SG14 CNI` DE 1490 — what the NB's
                    // 21011 / 21012 names in `RFF+ACW` / `RFF+ADY`.
                    referenz: iftsta_referenz(i),
                    message_ref: MessageRef::new(msg.message_ref()),
                    // The ÜT of Nr. 7 — the door's receipt instant, so the
                    // pure workflow never reads a clock.
                    received_at,
                }
            }
            _ => DeviceChangeCommand::ReceiveZuordnungsantwort {
                pid,
                zuordnungsbeginn,
                received_at,
            },
        });
    }

    wim_status_notice(msg, pid, None)
}

pub(crate) fn wim_status_notice(
    msg: &AnyMessage,
    pid: Pruefidentifikator,
    status: Option<mako_wim::geraetewechsel::StatusNotice>,
) -> Result<DeviceChangeCommand, EngineError> {
    let AnyMessage::Iftsta(i) = msg else {
        return Err(EngineError::Deserialization("expected IFTSTA".into()));
    };
    let (validation_passed, validation_errors) = ahb_verdict(msg);
    Ok(DeviceChangeCommand::ReceiveInformation {
        status,
        pid,
        sender: MarktpartnerCode::new(i.sender().and_then(|n| n.party_id.as_deref()).unwrap_or("")),
        receiver: MarktpartnerCode::new(
            i.receiver()
                .and_then(|n| n.party_id.as_deref())
                .unwrap_or(""),
        ),
        message_ref: MessageRef::new(msg.message_ref()),
        validation_passed,
        validation_errors,
    })
}

/// `SG15 DTM+293` — the day the MSBN actually takes over („Zeitpunkt, ab dem
/// der MSBN tatsächlich den Messstellenbetrieb übernimmt", IFTSTA AHB 2.1
/// Kap. 6.2 Bedingung `[521]`), on 21010 and 21012.
///
/// DE 2379 is `303`: the UTC instant the German day begins, 00:00 in Strom and
/// the Gastag's 06:00 in Gas, so its first eight digits are the day before in
/// Strom. The two boundaries never share an instant, so the Sparte whose day
/// it begins decides it; an instant that begins no German day is refused.
fn iftsta_zuordnungsbeginn(
    i: &edi_energy::messages::iftsta::IftstaMessage,
) -> Result<Option<String>, EngineError> {
    let dtm = i.dtm().iter().find(|d| d.qualifier == "293");
    prozesstag(dtm, mako_fristen::Sparte::Strom)
        .or_else(|_| prozesstag(dtm, mako_fristen::Sparte::Gas))
}

/// SG6 RFF+TN identifies exactly one original for a single SG4 IDE+24.
pub(crate) fn original_utilmd_transaction(
    u: &edi_energy::messages::utilmd::UtilmdMessage,
) -> Option<&str> {
    let [tx] = u.transactions() else { return None };
    if tx.ide.qualifier != "24" || tx.vorgangsnummer()?.trim().is_empty() {
        return None;
    }
    if u.segments()
        .iter()
        .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("TN"))
        .count()
        != 1
    {
        return None;
    }
    let mut references = tx
        .references
        .iter()
        .filter(|r| r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER);
    let id = references.next()?.reference.as_deref()?;
    (!id.trim().is_empty() && references.next().is_none()).then_some(id)
}

/// The unique market sender and recipient in the message header.
pub(crate) fn message_parties(msg: &AnyMessage) -> Option<(&str, &str)> {
    Some((message_party(msg, "MS")?, message_party(msg, "MR")?))
}

/// Every SG6 in this delivery names the location on the order (MSCONS AHB 3.2 ch. 11.1 p. 130).
pub(crate) fn only_delivery_location(msg: &AnyMessage, expected: &str) -> bool {
    let mut locations = msg.segments().iter().filter(|s| s.tag == "LOC").peekable();
    !expected.is_empty()
        && locations.peek().is_some()
        && locations.all(|s| {
            s.component_str(0, 0) == Some("172") && s.component_str(1, 0) == Some(expected)
        })
}

/// Unique business document number in BGM DE 1004.
pub(super) fn document_number(msg: &AnyMessage) -> Option<&str> {
    let mut bgms = msg.segments().iter().filter(|s| s.tag == "BGM");
    let number = bgms.next()?.component_str(1, 0)?;
    (!number.trim().is_empty() && bgms.next().is_none()).then_some(number)
}

pub(crate) fn invoice_address(msg: &AnyMessage) -> Option<(&str, &str, &str)> {
    let (issuer, payer) = message_parties(msg)?;
    Some((issuer, payer, document_number(msg)?))
}

/// Every `AJT` of a message in message order: the Code des Prüfschritts and
/// the EBD or Codeliste that publishes it, as they arrived.
///
/// `AJT` is `4465` then `1082` in the UN/EDIFACT directory, so the code is the
/// first data element and the list the second (REMADV MIG 2.9e S. 20 and
/// S. 28, COMDIS MIG 1.0g S. 16). The MIGs' examples read „AJT+A02+E_0406'"
/// (REMADV MIG 2.9e S. 29) and „AJT+Z58+S_0109'" (COMDIS MIG 1.0g S. 17). An
/// `AJT` without a code states no answer and is left out.
fn antwortcodes(msg: &AnyMessage) -> Vec<mako_engine::envelope::Antwortcode> {
    msg.segments()
        .iter()
        .filter(|s| s.tag == "AJT")
        .filter_map(|s| {
            let code = s.component_str(0, 0).filter(|c| !c.trim().is_empty())?;
            let liste = s.component_str(1, 0).filter(|l| !l.trim().is_empty());
            Some(mako_engine::envelope::Antwortcode::new(code, liste))
        })
        .collect()
}

fn invoice_payment_command(raw: &dyn Any, _: &FormatVersion) -> Result<InvoicCommand, EngineError> {
    let msg = raw
        .downcast_ref::<AnyMessage>()
        .filter(|msg| matches!(msg, AnyMessage::Remadv(_)))
        .ok_or_else(|| EngineError::Deserialization("expected REMADV payment advice".into()))?;
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|error| EngineError::Deserialization(error.to_string()))
        .and_then(convert_pid)?;
    let (payer, issuer) = message_parties(msg).ok_or_else(|| {
        EngineError::Deserialization("REMADV requires both addressed parties".into())
    })?;
    let invoice =
        crate::ingest_dispatcher::single_invoice_document(msg.segments()).ok_or_else(|| {
            EngineError::Deserialization("REMADV requires one original invoice in DOC".into())
        })?;
    let number = document_number(msg).ok_or_else(|| {
        EngineError::Deserialization("REMADV requires its own document number in BGM".into())
    })?;
    Ok(InvoicCommand::ReceiveRemadv {
        pid,
        recipient: MarktpartnerCode::new(issuer),
        sender: MarktpartnerCode::new(payer),
        invoice_ref: MessageRef::new(invoice),
        remadv_ref: MessageRef::new(number),
        antworten: antwortcodes(msg),
    })
}

fn invoice_correctness_command(
    raw: &dyn Any,
    _: &FormatVersion,
) -> Result<InvoicCommand, EngineError> {
    let msg = raw
        .downcast_ref::<AnyMessage>()
        .filter(|msg| matches!(msg, AnyMessage::Comdis(_)))
        .ok_or_else(|| {
            EngineError::Deserialization("expected a COMDIS correctness notice".into())
        })?;
    let (issuer, payer) = message_parties(msg).ok_or_else(|| {
        EngineError::Deserialization("COMDIS requires both addressed parties".into())
    })?;
    let invoice =
        crate::ingest_dispatcher::single_invoice_document(msg.segments()).ok_or_else(|| {
            EngineError::Deserialization("COMDIS requires one original invoice in DOC".into())
        })?;
    let number = document_number(msg).ok_or_else(|| {
        EngineError::Deserialization("COMDIS requires its own document number in BGM".into())
    })?;
    Ok(InvoicCommand::ReceiveComdis {
        original: mako_invoic::InvoiceParties {
            sender: MarktpartnerCode::new(issuer),
            recipient: MarktpartnerCode::new(payer),
            invoice_ref: MessageRef::new(invoice),
        },
        comdis_ref: MessageRef::new(number),
        // `SG3` holds one `AJT` per `SG2 DOC` (COMDIS MIG 1.0g S. 16) and the
        // command names one invoice.
        antwort: antwortcodes(msg).into_iter().next(),
    })
}

/// The unique MP-ID at the requested NAD qualifier.
pub(crate) fn message_party<'a>(msg: &'a AnyMessage, qualifier: &str) -> Option<&'a str> {
    let mut segments = msg
        .segments()
        .iter()
        .filter(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(qualifier));
    let id = segments.next()?.component_str(1, 0)?;
    (segments.next().is_none() && edi_energy::AgencyCode::for_mp_id(id).is_some()).then_some(id)
}

/// The report a Gesamtvorgang IFTSTA is: its `BGM` DE 1004 and its `SG14 CNI`
/// DE 1490, both Muss (IFTSTA AHB 2.1 Kap. 6.2).
pub(super) fn iftsta_referenz(
    i: &edi_energy::messages::iftsta::IftstaMessage,
) -> Option<mako_wim::geraetewechsel::IftstaReferenz> {
    let dokumentennummer = wim::single_iftsta_segment(i, "BGM", None)?
        .component_str(1, 0)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let vorgangsnummer = wim::single_iftsta_segment(i, "CNI", None)?
        .component_str(0, 0)
        .filter(|id| !id.is_empty())?
        .to_owned();
    Some(mako_wim::geraetewechsel::IftstaReferenz {
        dokumentennummer,
        vorgangsnummer,
    })
}

/// The Messlokation an inbound WiM IFTSTA addresses — `LOC`, component 1.
///
/// The IFTSTA AHB profile carries exactly one `LOC` for the WiM Use-Cases, and
/// which kind of location it holds depends on the process: a MaLo for the GPKE
/// Sperrung and Lieferantenwechsel legs, a **MeLo** for everything in WiM. The
/// caller knows which it asked for; this only reads the element.
fn iftsta_location(i: &edi_energy::messages::iftsta::IftstaMessage) -> Option<String> {
    i.segments()
        .iter()
        .find(|s| s.tag == "LOC")
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

/// The single iMS SG15 status for this leg (IFTSTA AHB 2.1, Kap. 6.7, pp. 31–34).
pub(crate) fn ersteinbau_status<'a>(
    message: &'a edi_energy::messages::iftsta::IftstaMessage,
    expected: &str,
) -> Option<&'a OwnedSegment> {
    let mut statuses = message.segments().iter().filter(|s| s.tag == "STS");
    let status = statuses.next()?;
    (statuses.next().is_none()
        && status.component_str(0, 0) == Some("Z19")
        && status.component_str(1, 0) == Some(expected))
    .then_some(status)
}

/// Accept-predicate shared by every adapter in this module.
///
/// Returns `true` when `fv` is in the set of format versions derived from the
/// compiled `edi-energy` profile registry.
///
/// Prefer this over lexicographic `>=` comparisons — a new FV is not
/// automatically supported until `edi-energy` has a profile with that
/// `valid_from` date and the adapter closures above have been verified.
fn is_known_fv(fv: &FormatVersion) -> bool {
    known_fvs().iter().any(|k| k.as_str() == fv.as_str())
}

/// Return all BDEW format versions registered in the compiled `edi-energy`
/// profile registry, sorted chronologically.
///
/// Derived, not hand-maintained: adding a BDEW format version only requires
/// shipping a new `edi-energy` profile, which `makod` picks up on the next
/// rebuild.
///
/// If the wire-format *changed* in the new format version, add a branch on
/// `fv` inside the relevant adapter closure above before deploying.
#[must_use]
pub fn known_fvs() -> Vec<FormatVersion> {
    edi_energy::registry::ReleaseRegistry::global()
        .format_versions()
        .into_iter()
        .filter_map(|s| FormatVersion::parse(&s).ok())
        .collect()
}

// ── Adapter coverage ─────────────────────────────────────────────────────────

/// Coverage verdict for one adapter registry.
pub struct RegistryCoverage {
    /// Name of the `*_registry` constructor this verdict describes.
    pub registry: &'static str,
    /// Number of adapters the registry holds.
    pub adapters: usize,
    /// Format versions no adapter in the registry accepts.
    pub uncovered: Vec<FormatVersion>,
}

/// Build one coverage verdict per registry.
///
/// The table is the single enumeration of the module's registries. The
/// `every_registry_is_in_the_coverage_table` test below scans this module's
/// submodules for `pub fn …_registry` and fails when one is missing, so a new
/// registry cannot be added without also being checked at startup — which is
/// exactly how twenty of them silently escaped the previous hand-maintained
/// list in `startup.rs`.
macro_rules! coverage_table {
    ($($name:ident $(( $($arg:expr),* ))? ),+ $(,)?) => {
        /// Report adapter coverage for every registry in this module.
        ///
        /// A registry is covered when some adapter in it accepts every format
        /// version in [`known_fvs`]. Consumed by
        /// `startup::adapter_befunde`, which refuses to boot on a gap.
        #[must_use]
        pub fn coverage() -> Vec<RegistryCoverage> {
            let known = known_fvs();
            vec![$({
                let registry = $name($($($arg),*)?);
                RegistryCoverage {
                    registry: stringify!($name),
                    adapters: registry.len(),
                    uncovered: registry.uncovered_format_versions(&known),
                }
            }),+]
        }
    };
}

coverage_table! {
    emob_abmeldung_antwort_registry,
    emob_abmeldung_registry,
    emob_anmeldung_antwort_registry,
    emob_anmeldung_registry,
    emob_zuordnungsende_antwort_registry,
    emob_zuordnungsende_registry,
    esa_wertebestellung_registry,
    gabi_gas_allocation_registry,
    gabi_gas_mehr_mindermengen_registry,
    gabi_gas_mmma_registry,
    geli_gas_correctness_registry,
    gabi_gas_invoic_registry,
    gabi_gas_nomination_registry,
    geli_gas_datenabruf_ablehnung_registry,
    geli_gas_datenabruf_receive_registry,
    geli_gas_geschaeftsdatenanfrage_registry,
    geli_gas_gnb_antwort_registry(time::OffsetDateTime::UNIX_EPOCH),
    geli_gas_lf_anmeldung_registry,
    geli_gas_mscons_registry,
    geli_gas_partin_registry,
    geli_gas_registry(time::OffsetDateTime::UNIX_EPOCH),
    geli_gas_sperrprozesse_invoic_registry,
    geli_gas_payment_registry,
    geli_gas_sperrung_lf_registry,
    geli_gas_sperrung_msb_registry,
    geli_gas_sperrung_nb_registry,
    geli_gas_sperrung_nb_response_registry,
    geli_gas_sperrung_nb_stornierung_registry,
    geli_gas_stammdaten_registry(time::OffsetDateTime::UNIX_EPOCH),
    geli_gas_stornierung_registry,
    geli_gas_zuordnungsmeldung_registry,
    gpke_abrechnung_comdis_registry,
    gpke_abrechnung_registry,
    gpke_abrechnung_remadv_registry,
    gpke_allokationsliste_mscons_registry,
    gpke_allokationsliste_ordrsp_registry,
    gpke_anfrage_bestellung_registry,
    gpke_ankuendigung_zuordnung_lf_registry,
    gpke_beendigung_zuordnung_antwort_registry(time::OffsetDateTime::UNIX_EPOCH),
    gpke_beendigung_zuordnung_registry,
    gpke_kuendigung_registry,
    gpke_datenabruf_registry,
    gpke_datenabruf_msb_registry,
    gpke_geschaeftsdatenanfrage_registry,
    gpke_eog_registry(time::OffsetDateTime::UNIX_EPOCH),
    gpke_konfiguration_aenderung_registry,
    gpke_konfiguration_auftrag_registry,
    gpke_abrechnungsdaten_registry,
    gpke_lf_abmeldung_registry,
    gpke_lf_anmeldung_registry,
    gpke_lf_neuanlage_antwort_registry,
    gpke_lf_storno_antwort_registry,
    gpke_messwerte_registry,
    gpke_nb_lieferende_antwort_registry(time::OffsetDateTime::UNIX_EPOCH),
    gpke_neuanlage_registry,
    gpke_partin_registry,
    gpke_registry,
    gpke_zuordnungsmeldung_registry,
    gpke_sperrung_lf_registry,
    gpke_sperrung_msb_registry,
    gpke_sperrung_msb_response_registry,
    gpke_sperrung_registry,
    gpke_sperrung_stornierung_registry,
    gpke_stammdaten_registry(time::OffsetDateTime::UNIX_EPOCH),
    gpke_stornierung_registry,
    gpke_utilts_registry,
    gpke_berechnungsformel_registry,
    mabis_anforderung_ablehnung_registry,
    mabis_anforderung_registry,
    mabis_clearingliste_registry,
    mabis_listenabgleich_registry,
    mabis_listenabgleich_korrektur_registry,
    mabis_profil_registry,
    mabis_profil_reklamation_registry,
    mabis_registry,
    mabis_summenzeitreihe_registry(time::OffsetDateTime::UNIX_EPOCH, None),
    mabis_zp_lifecycle_antwort_registry,
    mabis_zp_lifecycle_registry(None),
    wim_geraeteubernahme_registry(time::OffsetDateTime::UNIX_EPOCH, mako_engine::types::Sparte::Strom),
    wim_insrpt_registry(time::OffsetDateTime::UNIX_EPOCH, mako_engine::types::Sparte::Strom, mako_fristen::antwort::Messtechnik::RlmOderImsMsHs),
    wim_invoic_comdis_registry,
    wim_invoic_registry,
    wim_invoic_remadv_registry,
    wim_preisanfrage_registry(time::OffsetDateTime::UNIX_EPOCH),
    wim_preisliste_registry,
    wim_rechnungsabwicklung_registry(time::OffsetDateTime::UNIX_EPOCH),
    wim_registry(time::OffsetDateTime::UNIX_EPOCH),
    wim_technik_aenderung_registry,
    wim_weiterverpflichtung_registry(mako_engine::types::Sparte::Strom),
    wim_ersteinbau_registry("MSB"),
    wim_wertebestellung_registry(time::OffsetDateTime::UNIX_EPOCH),
    wim_geraeteubernahme_msbn_registry,
}

// ── EDIFACT → BO4E anti-corruption layer ─────────────────────────────────────

/// Convert raw INVOIC EDIFACT segments into a [`bo4e::Rechnung`].
///
/// This is the **only** place in the codebase where EDIFACT segment parsing
/// knowledge about the INVOIC message structure is combined with BO4E object
/// construction.  All downstream domain logic and the `invoic-checker` engine
/// work exclusively with the resulting [`bo4e::Rechnung`].
///
/// Read by the places of INVOIC MIG 2.8e: the message splits at `LIN` and
/// `UNS` into Kopf, `SG26` Rechnungspositionen and Summenteil, and each value
/// is taken from the qualifier the MIG gives its place.
///
/// | Place | Qualifier | `Rechnung` field |
/// |---|---|---|
/// | 00004 `BGM` | DE 1004; DE 1001 `457`/`Z25` | `rechnungsnummer`; `ist_storno` |
/// | 00022/00023 `NAD+MS`, `SG3 RFF` | C080, C059, 3164, 3251, 3207; `VA` / `FC` | `rechnungsersteller` — name, `adresse`, `umsatzsteuer_id`, Steuernummer as [`STEUERNUMMER_ATTRIBUT`] |
/// | 00026/00027 `NAD+MR`, `SG3 RFF` | as above | `rechnungsempfaenger` |
/// | 00005 `DTM` | `137` (Rechnungsdatum) | `rechnungsdatum` |
/// | 00007/00008 `DTM` | `155`/`156`, or `Z42`/`Z43` on an Abschlag | `rechnungsperiode` |
/// | 00014 `IMD` | DE 7081 | `netznutzungrechnungstyp` |
/// | 00018 `RFF` | `OI` | `original_rechnungsnummer` |
/// | 00029 `LOC` | `172` | `marktlokation.marktlokations_id` |
/// | 00033 `DTM` | `265`, the day's Beginn (`[UB1]`) | `faelligkeitsdatum`, that day at midnight UTC |
/// | 00034–00044 | `LIN`, `QTY+47`/`+136`/`+Z17`, `DTM+155`/`156`, `MOA+203`, `PRI+CAL`, `TAX` | `rechnungspositionen` — the price times the Korrekturfaktor |
/// | 00052 / 00053 / 00057 `MOA` | `77` / `113` / `9` | `gesamtbrutto` / `vorauszahlungen` / `zu_zahlen` |
/// | 00058/00061/00062 | `TAX`, `MOA+125`, `MOA+161` per rate | `steuerbetraege`; their sums `gesamtnetto` / `gesamtsteuer` |
///
/// BO4E has no field for the `RFF+FC` Steuernummer nor for the `TAX` DE 5305
/// Steuerkategorie, and both are § 14 Abs. 4 UStG facts the recipient's
/// invoice check reads (Nr. 2; Nr. 8 and the Umsatzsteuersatz of
/// `E_0264` Prüfschritt 330). They ride as `ZusatzAttribut`e under
/// [`STEUERNUMMER_ATTRIBUT`] and [`STEUERKATEGORIE_ATTRIBUT`], the names
/// `invoic_checker::ustg` reads.
///
/// A period's `DTM` bounds are instants at 00:00 gesetzlicher Zeit, the Ende
/// exclusive (MIG 2.8e 00007/00008); BO4E's `Zeitraum` is inclusive on both
/// ends, so the Ende is read as the Berlin day before it.
#[must_use]
pub(crate) fn build_rechnung(segs: &[OwnedSegment], mark: char) -> bo4e::Rechnung {
    let uns = segs
        .iter()
        .position(|s| s.tag == "UNS")
        .unwrap_or(segs.len());
    let lin = segs[..uns]
        .iter()
        .position(|s| s.tag == "LIN")
        .unwrap_or(uns);
    let header = &segs[..lin];
    let summary = segs.get(uns + 1..).unwrap_or_default();

    let bgm = segs.iter().find(|s| s.tag == "BGM");
    let rechnungsnummer = bgm
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let storno = bgm
        .and_then(|s| s.component_str(0, 0))
        .is_some_and(|c| matches!(c, "457" | "Z25"));

    let wim_service = header.iter().any(|s| {
        s.tag == "RFF"
            && s.component_str(0, 0) == Some("Z13")
            && s.component_str(0, 1) == Some("31003")
    });
    let (execution, periode) = if wim_service {
        wim_service_dates(header)
    } else {
        (
            Vec::new(),
            zeitraum(header, "155", "156").or_else(|| zeitraum(header, "Z42", "Z43")),
        )
    };
    let mut rechnungspositionen = Vec::new();
    let mut start = None;
    for (i, seg) in segs[lin..uns].iter().enumerate() {
        if seg.tag == "LIN" {
            if let Some(s) = start {
                rechnungspositionen.push(build_position(
                    &segs[lin + s..lin + i],
                    mark,
                    wim_service,
                ));
            }
            start = Some(i);
        }
    }
    if let Some(s) = start {
        rechnungspositionen.push(build_position(&segs[lin + s..uns], mark, wim_service));
    }

    let steuerbetraege = build_steuerbetraege(summary, mark);
    let summe = |f: fn(&bo4e::Steuerbetrag) -> Option<Decimal>| {
        steuerbetraege
            .iter()
            .map(f)
            .collect::<Option<Vec<Decimal>>>()
            .filter(|v| !v.is_empty())
            .map(|v| betrag(v.into_iter().sum()))
    };
    let gesamtnetto = summe(|s| s.basiswert);
    let gesamtsteuer = summe(|s| s.steuerwert);

    // `SG50`: the amounts before the first `SG52 TAX`.
    let sg52 = summary
        .iter()
        .position(|s| s.tag == "TAX")
        .unwrap_or(summary.len());
    let sg50 = &summary[..sg52];
    let vorauszahlungen: Vec<bo4e::Vorauszahlung> = sg50
        .iter()
        .enumerate()
        .filter(|(_, s)| s.tag == "MOA" && s.component_str(0, 0) == Some("113"))
        .map(|(i, s)| {
            // `SG51`: the `RFF+AFL` / `DTM+3` right after its amount.
            let rest = &sg50[i + 1..];
            let next_moa = rest
                .iter()
                .position(|s| s.tag == "MOA")
                .unwrap_or(rest.len());
            let sg51 = &rest[..next_moa];
            bo4e::Vorauszahlung {
                betrag: moa_wert(s, mark).map(betrag),
                referenz: sg51
                    .iter()
                    .find(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AFL"))
                    .and_then(|s| s.component_str(0, 1))
                    .map(str::to_owned),
                datum: dtm_instant(sg51, "3"),
                ..Default::default()
            }
        })
        .collect();

    bo4e::Rechnung {
        zusatz_attribute: (!execution.is_empty()).then_some(execution),
        rechnungsnummer,
        rechnungsdatum: dtm_instant(header, "137"),
        // `[UB1]` states the Fälligkeitsdatum as a day's Beginn; BO4E carries
        // a date-only value as that date at midnight UTC.
        faelligkeitsdatum: dtm_instant(header, "265")
            .map(|t| mako_fristen::berlin_date(t).midnight().assume_utc()),
        rechnungsperiode: periode,
        netznutzungrechnungstyp: imd_rechnungstyp(header).and_then(|c| rechnungstyp_von(&c)),
        ist_storno: storno.then_some(true),
        original_rechnungsnummer: header
            .iter()
            .find(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("OI"))
            .and_then(|s| s.component_str(0, 1))
            .map(str::to_owned),
        rechnungsersteller: partei(header, "MS"),
        rechnungsempfaenger: partei(header, "MR"),
        marktlokation: header
            .iter()
            .find(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"))
            .and_then(|s| s.component_str(1, 0))
            .and_then(|id| id.parse().ok())
            .map(|id| {
                Box::new(bo4e::Marktlokation {
                    marktlokations_id: Some(id),
                    ..Default::default()
                })
            }),
        gesamtnetto,
        gesamtsteuer,
        gesamtbrutto: moa(sg50, "77", mark),
        zu_zahlen: moa(sg50, "9", mark),
        vorauszahlungen: (!vorauszahlungen.is_empty()).then_some(vorauszahlungen),
        steuerbetraege: (!steuerbetraege.is_empty()).then_some(steuerbetraege),
        rechnungspositionen: (!rechnungspositionen.is_empty()).then_some(rechnungspositionen),
        ..Default::default()
    }
}

/// INVOIC AHB 1.0b ch. 3.1.1, pp. 8–9 ties purchase and rental to header dates 00007/00008/00011.
fn wim_service_dates(
    header: &[OwnedSegment],
) -> (Vec<bo4e::ZusatzAttribut>, Option<bo4e::Zeitraum>) {
    let after_bgm = header
        .iter()
        .position(|s| s.tag == "BGM")
        .map_or(&[][..], |i| &header[i + 1..]);
    let dates = &after_bgm[..after_bgm.iter().take_while(|s| s.tag == "DTM").count()];
    let occurrences = |code| {
        dates
            .iter()
            .filter(|s| s.component_str(0, 0) == Some(code))
            .count()
    };
    let starts = occurrences("155");
    let ends = occurrences("156");
    let period = (starts + ends > 0).then(|| {
        // INVOIC MIG 2.8e, 00007–00008, pp. 12–13: each header bound occurs at most once.
        let mut period = zeitraum(dates, "155", "156").unwrap_or_default();
        if starts > 1 {
            period.startdatum = None;
        }
        if ends > 1 {
            period.enddatum = None;
        }
        period
    });
    (wim_execution_times(dates), period)
}

fn wim_execution_times(dates: &[OwnedSegment]) -> Vec<bo4e::ZusatzAttribut> {
    dates
        .iter()
        .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("203"))
        .map(|s| {
            let instant = s
                .component_str(0, 1)
                .filter(|value| value.ends_with("+00") && s.component_str(0, 2) == Some("303"))
                .and_then(|value| parse_dtm_datetime(value, Some("303")))
                .and_then(|at| {
                    at.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                });
            bo4e::ZusatzAttribut {
                name: Some("mako:invoic_execution_time".into()),
                wert: instant.map(serde_json::Value::from),
                ..Default::default()
            }
        })
        .collect()
}

/// The `ZusatzAttribut` name of the `SG3 RFF+FC` Steuernummer on a
/// `Geschaeftspartner` — `invoic_checker::ustg::STEUERNUMMER_ATTRIBUT`.
pub(crate) const STEUERNUMMER_ATTRIBUT: &str = "mako:steuernummer";

/// The `ZusatzAttribut` name of the `TAX` DE 5305 Steuerkategorie on a
/// `Steuerbetrag` — `invoic_checker::ustg::STEUERKATEGORIE_ATTRIBUT`.
pub(crate) const STEUERKATEGORIE_ATTRIBUT: &str = "mako:steuerkategorie";

fn attribut(name: &str, wert: &str) -> bo4e::ZusatzAttribut {
    bo4e::ZusatzAttribut {
        name: Some(name.to_owned()),
        wert: Some(serde_json::Value::from(wert)),
        ..Default::default()
    }
}

/// `SG2 NAD+<qualifier>` and the `SG3 RFF`s right after it, as the party it
/// names (MIG 2.8e 00022/00023, 00026/00027; Allgemeine Festlegungen 6.1d
/// Kap. 2.16/2.17 for C080 and C059).
///
/// - C080: under `Z01` the first DE 3036 is the Familienname and the second
///   the Vorname; otherwise the first two are the Firmenbezeichnung, Teil 1
///   and Teil 2.
/// - C059: `Postfach` in the first DE 3042 makes the second the
///   Postfachnummer; otherwise the first two are the Straßenname, the third
///   the Hausnummer, the fourth the Ortsteil.
fn partei(header: &[OwnedSegment], qualifier: &str) -> Option<Box<bo4e::Geschaeftspartner>> {
    let i = header
        .iter()
        .position(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(qualifier))?;
    let nad = &header[i];
    let wert = |e: usize, c: usize| {
        nad.component_str(e, c)
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned)
    };
    let teile = |e: usize| {
        Some(
            [nad.component_str(e, 0), nad.component_str(e, 1)]
                .into_iter()
                .flatten()
                .collect::<String>(),
        )
        .filter(|v| !v.trim().is_empty())
    };
    let person = nad.component_str(3, 5) == Some("Z01");
    let postfach = nad.component_str(4, 0) == Some("Postfach");
    let landescode = wert(8, 0).and_then(|l| serde_json::from_value(l.into()).ok());
    let sg3 = header[i + 1..].iter().take_while(|s| s.tag == "RFF");
    let rff = |q: &str| {
        sg3.clone()
            .find(|s| s.component_str(0, 0) == Some(q))
            .and_then(|s| s.component_str(0, 1))
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned)
    };
    let steuernummer = rff("FC");
    Some(Box::new(bo4e::Geschaeftspartner {
        organisationsname: if person { None } else { teile(3) },
        nachname: if person { wert(3, 0) } else { None },
        vorname: if person { wert(3, 1) } else { None },
        adresse: Some(bo4e::Adresse {
            strasse: if postfach { None } else { teile(4) },
            hausnummer: if postfach { None } else { wert(4, 2) },
            ortsteil: if postfach { None } else { wert(4, 3) },
            postfach: if postfach { wert(4, 1) } else { None },
            ort: wert(5, 0),
            postleitzahl: wert(7, 0),
            landescode,
            ..Default::default()
        }),
        umsatzsteuer_id: rff("VA"),
        zusatz_attribute: steuernummer.map(|nr| vec![attribut(STEUERNUMMER_ATTRIBUT, &nr)]),
        ..Default::default()
    }))
}

/// `IMD` DE 7081 as the BO4E Rechnungstyp it names (MIG 2.8e 00014).
fn rechnungstyp_von(code: &str) -> Option<bo4e::NetznutzungRechnungstyp> {
    use bo4e::NetznutzungRechnungstyp as T;
    Some(match code {
        "ABR" => T::Abschlussrechnung,
        "ABS" => T::Abschlagsrechnung,
        "JVR" => T::Turnusrechnung,
        "MVR" => T::Monatsrechnung,
        "WIM" => T::Wimrechnung,
        "ZVR" => T::Zwischenrechnung,
        "13I" => T::Integrierte13TeRechnung,
        "13R" => T::Zusaetzliche13TeRechnung,
        "MMM" => T::Mehrmindermengenrechnung,
        _ => return None,
    })
}

/// One `SG52`'s `TAX` with the `MOA+125` / `MOA+161` that follow it.
///
/// EDIFACT states the rate on `TAX` (`TAX+7+VAT+++:::<rate>+<category>`).
/// Where it carries category `AE`, the supply is reverse-charged: the
/// recipient owes the tax.
fn build_steuerbetraege(summary: &[OwnedSegment], mark: char) -> Vec<bo4e::Steuerbetrag> {
    let mut out = Vec::new();
    for (i, seg) in summary.iter().enumerate().filter(|(_, s)| s.tag == "TAX") {
        let rest = &summary[i + 1..];
        let group = &rest[..rest
            .iter()
            .position(|s| s.tag == "TAX")
            .unwrap_or(rest.len())];
        let (steuerart, steuersatz, kategorie) = tax(seg, mark);
        out.push(bo4e::Steuerbetrag {
            steuerart: Some(steuerart),
            steuersatz,
            zusatz_attribute: kategorie,
            basiswert: moa(group, "125", mark).and_then(|b| b.wert),
            steuerwert: moa(group, "161", mark).and_then(|b| b.wert),
            ..Default::default()
        });
    }
    out
}

/// `TAX` C243 DE 5278 (the rate) and DE 5305, the Steuerkategorie — `S`,
/// `O` or `AE` (reverse charge) — as [`STEUERKATEGORIE_ATTRIBUT`].
fn tax(
    seg: &OwnedSegment,
    mark: char,
) -> (
    bo4e::Steuerart,
    Option<Decimal>,
    Option<Vec<bo4e::ZusatzAttribut>>,
) {
    let satz = seg.component_str(4, 3).and_then(|v| decimal(v, mark));
    let kategorie = seg.component_str(5, 0).filter(|k| !k.is_empty());
    let art = if kategorie.is_some_and(|k| k.eq_ignore_ascii_case("AE")) {
        bo4e::Steuerart::Rcv
    } else {
        bo4e::Steuerart::Ust
    };
    (
        art,
        satz,
        kategorie.map(|k| vec![attribut(STEUERKATEGORIE_ATTRIBUT, k)]),
    )
}

/// One `SG26`, `LIN` up to the next `LIN` or `UNS`.
fn build_position(
    group: &[OwnedSegment],
    mark: char,
    wim_service: bool,
) -> bo4e::Rechnungsposition {
    let lin = group.first();
    let menge = |qualifier: &str, einheit: fn(&str) -> Option<bo4e::Mengeneinheit>| {
        group
            .iter()
            .find(|s| s.tag == "QTY" && s.component_str(0, 0) == Some(qualifier))
            .and_then(|s| {
                Some(bo4e::Menge {
                    wert: Some(decimal(s.component_str(0, 1)?, mark)?),
                    einheit: s.component_str(0, 2).and_then(einheit),
                    ..Default::default()
                })
            })
    };
    // INVOIC MIG 2.8e, SG29 00043, p. 50: one CAL supplies both price and time unit.
    let mut prices = group.iter().filter(|s| s.tag == "PRI");
    let pri = match (prices.next(), prices.next()) {
        (Some(price), None) if price.component_str(0, 0) == Some("CAL") => Some(price),
        _ => None,
    };
    // INVOIC MIG 2.8e, SG26 00037, p. 44: an optional -1 reverses the line price.
    let einzelpreis = pri.and_then(|s| {
        use edi_energy::profile::formatbedingung::{FormatVerdict, evaluate};
        let price = decimal(s.component_str(0, 1)?, mark)?;
        let mut factors = group
            .iter()
            .filter(|s| s.tag == "QTY" && s.component_str(0, 0) == Some("Z17"));
        let Some(factor) = factors.next() else {
            return Some(price);
        };
        let value = factor.component_str(0, 1)?;
        (factors.next().is_none() && evaluate("927", value, mark) == FormatVerdict::Holds)
            .then(|| -price)
    });
    let execution = wim_service
        .then(|| {
            // SG27 MOA starts the first nested group after the SG26 dates (INVOIC MIG 2.8e, 00038–00042).
            let direct = &group[..group
                .iter()
                .position(|s| s.tag == "MOA")
                .unwrap_or(group.len())];
            wim_execution_times(direct)
        })
        .filter(|times| !times.is_empty());
    bo4e::Rechnungsposition {
        zusatz_attribute: execution,
        positionsnummer: lin
            .and_then(|s| s.component_str(0, 0))
            .and_then(|s| s.parse::<i64>().ok()),
        artikel_id: lin
            .and_then(|s| s.component_str(2, 0))
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
        lieferungszeitraum: zeitraum(group, "155", "156"),
        positions_menge: menge("47", energie_einheit),
        zeitbezogene_menge: menge("136", zeit_einheit),
        zeiteinheit: pri
            .and_then(|s| s.component_str(0, 5))
            .and_then(zeit_einheit),
        einzelpreis: einzelpreis.map(|wert| bo4e::Preis {
            wert: Some(wert),
            ..Default::default()
        }),
        gesamtpreis: moa(group, "203", mark),
        steuerbetrag: group.iter().find(|s| s.tag == "TAX").map(|s| {
            let (steuerart, steuersatz, kategorie) = tax(s, mark);
            bo4e::Steuerbetrag {
                steuerart: Some(steuerart),
                steuersatz,
                zusatz_attribute: kategorie,
                ..Default::default()
            }
        }),
        ..Default::default()
    }
}

/// `QTY+47` DE 6411 (MIG 2.8e 00035).
fn energie_einheit(code: &str) -> Option<bo4e::Mengeneinheit> {
    use bo4e::Mengeneinheit as M;
    Some(match code {
        "KWH" => M::Kwh,
        "KWT" => M::Kw,
        "KVR" => M::Kvar,
        "K3" => M::Kvarh,
        "H87" => M::Stueck,
        _ => return None,
    })
}

/// `QTY+136` / `PRI` DE 6411 (MIG 2.8e 00036, 00043).
fn zeit_einheit(code: &str) -> Option<bo4e::Mengeneinheit> {
    use bo4e::Mengeneinheit as M;
    Some(match code {
        "DAY" => M::Tag,
        "MON" => M::Monat,
        "ANN" => M::Jahr,
        _ => return None,
    })
}

// ── EDIFACT segment accessor helpers ─────────────────────────────────────────

/// The `DTM` with `qualifier` in `segs` as the instant it names, when its DE
/// 2379 is a zoned one (`303`, `304`); [`parse_dtm_datetime`] decodes it.
fn dtm_instant(segs: &[OwnedSegment], qualifier: &str) -> Option<time::OffsetDateTime> {
    let seg = segs
        .iter()
        .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier))?;
    let format = seg
        .component_str(0, 2)
        .filter(|f| matches!(*f, "303" | "304"))?;
    parse_dtm_datetime(seg.component_str(0, 1)?, Some(format))
}

/// A Beginn/Ende pair of `DTM`s as the inclusive `Zeitraum` BO4E states.
fn zeitraum(segs: &[OwnedSegment], von: &str, bis: &str) -> Option<bo4e::Zeitraum> {
    let start = dtm_instant(segs, von).map(mako_fristen::berlin_date);
    let end =
        dtm_instant(segs, bis).map(|e| mako_fristen::berlin_date(e - time::Duration::NANOSECOND));
    (start.is_some() || end.is_some()).then(|| bo4e::Zeitraum {
        startdatum: start,
        enddatum: end,
        ..Default::default()
    })
}

/// A wire number under the interchange's decimal `mark`
/// ([`edi_energy::wire_decimal`]): the other mark is no number of it.
fn decimal(v: &str, mark: char) -> Option<Decimal> {
    edi_energy::wire_decimal(v, mark)?.parse::<Decimal>().ok()
}

fn betrag(d: Decimal) -> bo4e::Betrag {
    bo4e::Betrag {
        wert: Some(d),
        ..Default::default()
    }
}

fn moa_wert(s: &OwnedSegment, mark: char) -> Option<Decimal> {
    s.component_str(0, 1).and_then(|v| decimal(v, mark))
}

/// The amount of the `MOA` with `qualifier` in `segs`.
fn moa(segs: &[OwnedSegment], qualifier: &str, mark: char) -> Option<bo4e::Betrag> {
    segs.iter()
        .find(|s| s.tag == "MOA" && s.component_str(0, 0) == Some(qualifier))
        .and_then(|s| moa_wert(s, mark))
        .map(betrag)
}

/// The `SG1 RFF+ACE` „Nummer des zugehörigen Dokuments" of an INVOIC.
///
/// **Muss** on the WiM- and MSB-Rechnung (INVOIC AHB 1.0b, segment 00020), and
/// what it points at follows the `IMD+7081` Rechnungstyp:
///
/// | `IMD+7081` | `RFF+ACE` names | Fundstelle |
/// |---|---|---|
/// | `KON` Abrechnung von Konfigurationen (Universalbestellprozess) | the **ORDERS** | `[66] ∧ \[501\]` |
/// | `MSB` Rechnung für Messstellenbetrieb | the **QUOTES** | `[73] ∧ [508]` |
/// | `TEC` Abrechnung von Technik | the **ORDERS** | `[87] ∧ \[501\]` |
///
/// BO4E has no field for it — `Rechnung` models the document, not the order it
/// answers — so it travels as a process fact rather than being smuggled into
/// the BO4E object. `E_0264` Prüfschritt 40 („Basiert die Rechnung auf einer
/// Bestellung?") is what needs it, and without it that Prüfschritt could only
/// ever be assumed true.
fn rff_ace(segs: &[OwnedSegment]) -> Option<String> {
    // `RFF` DE 1153/1154 are components of one `C506`.
    segs.iter()
        .find(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("ACE"))
        .and_then(|s| s.component_str(0, 1))
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// The `IMD+7081` Rechnungstyp of an INVOIC — **Muss** on every PID of the AHB.
///
/// `KON` („Abrechnung von Konfigurationen (Universalbestellprozess)") is the
/// **ESA** Use-Case of WiM Teil 2 Kap. 4.5, stated on the wire: the Kapitel-4.6
/// Messprodukte *are* the Konfigurationen, and the Universalbestellprozess is
/// the REQOTE/QUOTES/ORDERS handshake that ordered them. `MSB` is the
/// Messstellenbetrieb billed toward the NB or the LF, `TEC` the Änderung der
/// Technik.
///
/// **One PID, five Use-Cases.** The recipient's Marktrolle narrows 31009 to at
/// most two (Kap. 2.13 gives every Marktrolle its own MP-ID); this element picks
/// between those. `TEC` is a Leistung of the MSB's Preisblatt B and resolves to
/// `E_0273`/`E_0270`, where `MSB` resolves to `E_0566`/`E_0210` — trees whose
/// codes mean something else. See `mako_pruefung::codes::rechnungspruefung`.
fn imd_rechnungstyp(segs: &[OwnedSegment]) -> Option<String> {
    // `IMD+7077+C272+C273`: DE 7081 is the first component of `C272`, so the
    // wire reads `IMD++KON` — element 0 (7077) empty, the code in element 1.
    // That is the same shape the ORDERS/ORDRSP builders emit.
    segs.iter()
        .find(|s| s.tag == "IMD")
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

// ── Gas quality helpers (PID 13007 Gasbeschaffenheitsdaten) ──────────────────
//
// PID 13007 MSCONS carries Brennwert and Zustandszahl in QTY segments:
//   QTY+Z08:{value} — Abrechnungsbrennwert (kWh/m³)
//   QTY+Z10:{value} — Zustandszahl (dimensionless compressibility factor)
//
// Source: Allgemeine Festlegungen V6.1d Kap. 6 / MSCONS AHB Gas 1.x.

/// Extract Abrechnungsbrennwert from `QTY+Z08` in a Gas MSCONS.
///
/// Scans all delivery-point → time-series → line-item → quantity leaves
/// for the first quantity with qualifier `Z08` and returns its value.
fn extract_qty_z08(m: &edi_energy::messages::mscons::MsconsMessage) -> Option<String> {
    for dp in m.delivery_points() {
        for ts in &dp.time_series {
            for item in &ts.items {
                for qty in &item.quantities {
                    if qty.qty.qualifier == "Z08" {
                        let normalized = qty
                            .qty
                            .value
                            .as_deref()
                            .and_then(|v| edi_energy::wire_decimal(v, m.decimal_mark()))
                            .map(std::borrow::Cow::into_owned)
                            .unwrap_or_default();
                        if !normalized.is_empty() {
                            return Some(normalized);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Extract Zustandszahl from `QTY+Z10` in a Gas MSCONS.
///
/// Scans all delivery-point → time-series → line-item → quantity leaves
/// for the first quantity with qualifier `Z10` and returns its value.
fn extract_qty_z10(m: &edi_energy::messages::mscons::MsconsMessage) -> Option<String> {
    for dp in m.delivery_points() {
        for ts in &dp.time_series {
            for item in &ts.items {
                for qty in &item.quantities {
                    if qty.qty.qualifier == "Z10" {
                        let normalized = qty
                            .qty
                            .value
                            .as_deref()
                            .and_then(|v| edi_energy::wire_decimal(v, m.decimal_mark()))
                            .map(std::borrow::Cow::into_owned)
                            .unwrap_or_default();
                        if !normalized.is_empty() {
                            return Some(normalized);
                        }
                    }
                }
            }
        }
    }
    None
}

// ── UTILMD Typenmerkmale (TM) segment extractors ─────────────────────────────
//
// The BDEW UTILMD S2.x TM segment encodes energy classification metadata:
//   TM+EM+<qualifier>  — Energiemenge / Bilanzierungsmethode
//   TM+Z10+<code>      — Gas GaBi Fallgruppe (RLM only)
//
// These extractors scan the raw UTILMD segment list. They are best-effort:
// if the segment is absent or malformed, they return `None`.

/// Extract `bilanzierungsmethode` from a UTILMD segment list.
///
/// Maps `TM+EM` qualifier to BO4E `Bilanzierungsmethode`:
/// - Z01 → `"SLP"` (Standardlastprofil)
/// - Z02 → `"RLM"` (Registrierende Leistungsmessung)
/// - Z04 → `"IMS"` (Intelligentes Messsystem / iMSys)
pub fn extract_bilanzierungsmethode(segs: &[OwnedSegment]) -> Option<String> {
    segs.iter()
        .find(|s| s.tag == "TM" && s.element_str(0).is_some_and(|q| q == "EM"))
        .and_then(|s| s.element_str(1))
        .and_then(|qualifier| match qualifier {
            "Z01" => Some("SLP".to_owned()),
            "Z02" => Some("RLM".to_owned()),
            "Z04" => Some("IMS".to_owned()),
            _ => None,
        })
}

/// Extract the **Veräußerungsform** of an erzeugende Marktlokation from a
/// UTILMD segment list — `SG10 CCI+Z22++<DE 7037>`.
///
/// UTILMD MIG Strom S2.2 Segmentlayout SG10 (Zähler 0500/0510) names Klassentyp
/// `Z22` „Gesetzliche Kategorie" and the four Merkmale:
///
/// | Code | Veräußerungsform |
/// |---|---|
/// | `Z90` | Einspeisevergütung (§ 21 Abs. 1 Nr. 1) bzw. Ausfallvergütung (Nr. 2) |
/// | `Z91` | Marktprämie — geförderte Direktvermarktung |
/// | `Z92` | sonstige Direktvermarktung, ohne gesetzliche Vergütung |
/// | `Z94` | KWKG-Vergütung |
///
/// Read by DE 7059 **and** DE 7037, like every other SG10 characteristic: the
/// two code spaces overlap, so a bare scan for `Z91` would also hit an
/// unrelated Merkmal in another Klassentyp.
#[must_use]
pub fn extract_veraeusserungsform(segs: &[OwnedSegment]) -> Option<String> {
    cci_merkmal_of_class(segs, "Z22")
        .filter(|m| matches!(*m, "Z90" | "Z91" | "Z92" | "Z94"))
        .map(ToOwned::to_owned)
}

// ── SG10 `CCI`/`CAV` characteristics ─────────────────────────────────────────
//
// Every characteristic in UTILMD SG10 is a `CCI` optionally followed by one or
// more `CAV`. Two data elements identify it, and both matter:
//
// ```text
// CCI + <DE 7059 Klassentyp> + <C502, unused> + <DE 7037 Merkmal>
//       element 0                element 1        element 2
// CAV + <DE 7111 Merkmalswert, Code>
//       element 0, component 0
// ```
//
// The BDEW guide puts the discriminator in *either* element depending on the
// characteristic — `CCI+Z30++Z06` (Lieferrichtung) carries a Klassentyp,
// `CCI+++Z15` (Gruppenzuordnung) marks DE 7059 "Nicht benutzt" — so a reader
// must say which one it means. The two code spaces overlap and mean different
// things:
//
// | Code | DE 7059 (Klassentyp) | DE 7037 (Merkmal) |
// |---|---|---|
// | `Z18` | Regelzone | Kein Haushaltskunde |
// | `Z20` | Bilanzierungsgebiet | — (`LOC+Z20` is a Technische Ressource) |
// | `Z50` | Stromerzeugungsart (TR) | — |
//
// Scanning a segment for a bare code therefore cannot work.
//
// Sources: UTILMD MIG Strom S2.2 (01.04.2026) and UTILMD MIG Gas G1.2
// (01.04.2026), Segmentlayout SG10, segment numbers quoted per extractor.

/// DE 7059 — Klassentyp, element 0 of a `CCI`. `None` when unused or empty.
fn cci_klassentyp(s: &OwnedSegment) -> Option<&str> {
    s.element_str(0).filter(|v| !v.is_empty())
}

/// DE 7037 — Merkmal, element 2 of a `CCI`. `None` when absent or empty.
fn cci_merkmal(s: &OwnedSegment) -> Option<&str> {
    s.element_str(2).filter(|v| !v.is_empty())
}

/// The DE 7037 Merkmal of the first `CCI` whose DE 7059 Klassentyp is `class`.
pub(super) fn cci_merkmal_of_class<'a>(segs: &'a [OwnedSegment], class: &str) -> Option<&'a str> {
    segs.iter()
        .filter(|s| s.tag == "CCI")
        .find(|s| cci_klassentyp(s) == Some(class))
        .and_then(cci_merkmal)
}

/// The DE 7111 codes of the `CAV` segments belonging to the `CCI` at `idx`.
///
/// A characteristic group ends at the next `CCI`, so the walk stops there
/// rather than running into the following characteristic's values.
fn cav_codes_after(segs: &[OwnedSegment], idx: usize) -> impl Iterator<Item = &str> {
    segs[idx + 1..]
        .iter()
        .take_while(|s| s.tag != "CCI")
        .filter(|s| s.tag == "CAV")
        .filter_map(|s| s.element_str(0))
        .filter(|v| !v.is_empty())
}

/// The `CAV` DE 7111 codes under the first `CCI` whose DE 7037 Merkmal is
/// `merkmal` and whose DE 7059 Klassentyp is unused.
pub(super) fn cav_codes_under_merkmal<'a>(
    segs: &'a [OwnedSegment],
    merkmal: &str,
) -> impl Iterator<Item = &'a str> {
    let idx = segs.iter().position(|s| {
        s.tag == "CCI" && cci_klassentyp(s).is_none() && cci_merkmal(s) == Some(merkmal)
    });
    idx.into_iter().flat_map(|i| cav_codes_after(segs, i))
}

/// Extract the EoG **Versorgungsart** from a UTILMD segment list.
///
/// `CCI+Z36++<code>` — DE 7059 `Z36` (Versorgungsart der Marktlokation), DE
/// 7037 `ZC9` (Ersatzversorgung) / `ZD0` (Grundversorgung) / `ZE3`
/// (Ersatzbelieferung) / `ZZD` (Übergangsversorgung).
///
/// Returns the raw AHB code (e.g. `"ZD0"`); the caller maps it to
/// `mako_gpke::Versorgungsart` via `from_code`.
pub fn extract_versorgungsart(segs: &[OwnedSegment]) -> Option<String> {
    cci_merkmal_of_class(segs, "Z36")
        // `ZZD` is deliberately absent: the AHB publishes it as a
        // Transaktionsgrund (`SG4 STS+7` DE 9013), never as a Versorgungsart in
        // `SG10 CCI+Z36` DE 7037.
        .filter(|v| matches!(*v, "ZC9" | "ZD0" | "ZE3"))
        .map(str::to_owned)
}

/// Extract the **Haushaltskunde** flag from a UTILMD segment list.
///
/// `CCI+++Z15` / `CCI+++Z18` — Gruppenzuordnung (nach EnWG), MIG Strom Nr
/// 00138. DE 7059 is "Nicht benutzt" here, so the Klassentyp must be *empty*:
/// that is what separates DE 7037 `Z18` (Kein Haushaltskunde) from DE 7059
/// `Z18` (Regelzone), which carries a completely unrelated EIC.
pub fn extract_haushaltskunde(segs: &[OwnedSegment]) -> Option<bool> {
    segs.iter()
        .filter(|s| s.tag == "CCI" && cci_klassentyp(s).is_none())
        .find_map(|s| match cci_merkmal(s)? {
            "Z15" => Some(true),
            "Z18" => Some(false),
            _ => None,
        })
}

/// Extract the **Netzebene** of the Marktlokation as a BO4E `Netzebene` wire
/// value.
///
/// Two guides, one BO4E enum:
///
/// | Sparte | Characteristic | `CCI` | `CAV` DE 7111 | BO4E |
/// |---|---|---|---|---|
/// | Strom | Spannungsebene der MaLo (Nr 00128/00129) | `CCI+++E03` | `E03`…`E06` | `HSS`/`HSP`/`MSP`/`NSP` |
/// | Strom | Umspannung der MaLo (Nr 00130) | same group | `E07`…`E09` | `HSS_HSP_UMSP`/`HSP_MSP_UMSP`/`MSP_NSP_UMSP` |
/// | Strom | Spannungsebene der MeLo (Nr 00273/00274) | `CCI+++E04` | `E03`…`E06` | as above |
/// | Gas | Druckebene der MaLo (Nr 00054/00055) | `CCI+++Y01` | `Y01`…`Y03` | `HD`/`MD`/`ND` |
///
/// Both Spannungsebene characteristics are read because the Stammdatenänderung
/// patch is one map routed by object type downstream: a `MESSLOKATION` change
/// carries `CCI+++E04` and lands in `melo.netzebene_messung`, a
/// `MARKTLOKATION` change carries `CCI+++E03`. They never co-occur in one
/// Vorgang, so reading both cannot conflate them.
///
/// The Umspannung value **wins** when present: the MIG says it is sent
/// *in addition to* the Spannungsebene for a MaLo connected directly to a
/// transformer, and it is the more specific of the two — which is the point,
/// since it is what the Preisblatt prices ("Diese Präzisierung ist für die
/// Festlegung der Netznutzungsentgelte … erforderlich", MIG Strom Nr 00130).
///
/// `None` when the characteristic is absent, so a Stammdaten patch leaves the
/// stored column untouched rather than nulling it.
pub fn extract_netzebene(segs: &[OwnedSegment]) -> Option<&'static str> {
    let mut spannungsebene = None;
    // `E03` = Spannungsebene der Marktlokation, `E04` = … der Messlokation.
    for code in cav_codes_under_merkmal(segs, "E03").chain(cav_codes_under_merkmal(segs, "E04")) {
        match code {
            // Umspannung — more specific, returns immediately.
            "E07" => return Some("HSS_HSP_UMSP"),
            "E08" => return Some("HSP_MSP_UMSP"),
            "E09" => return Some("MSP_NSP_UMSP"),
            "E03" => spannungsebene = Some("HSS"),
            "E04" => spannungsebene = Some("HSP"),
            "E05" => spannungsebene = Some("MSP"),
            "E06" => spannungsebene = Some("NSP"),
            _ => {}
        }
    }
    spannungsebene.or_else(|| {
        cav_codes_under_merkmal(segs, "Y01").find_map(|code| match code {
            "Y01" => Some("HD"),
            "Y02" => Some("MD"),
            "Y03" => Some("ND"),
            _ => None,
        })
    })
}

/// Extract the **Energierichtung** of the Marktlokation as a BO4E
/// `Energierichtung` wire value.
///
/// `CCI+Z30++Z06` / `CCI+Z30++Z07` — Lieferrichtung, MIG Strom Nr 00116. The
/// MIG spells out which way round it is, and it is the opposite of what reads
/// naturally in English:
///
/// * `Z06` **Erzeugung** — "Marktlokation liefert Energie ins Netz" →
///   Einspeisung → BO4E `EINSP`.
/// * `Z07` **Verbrauch** — "Marktlokation entnimmt Energie aus dem Netz" →
///   Ausspeisung → BO4E `AUSSP`.
///
/// `EINSP` is the *generating* location and `AUSSP` the *consuming* one — the
/// direction is named from the grid's point of view.
///
/// The Gas guide has no Lieferrichtung. The UTILMD element called
/// „Energierichtung" (Nr 00292) is a different concept: `ERZ`
/// Einrichtungszähler / `ZRZ` Zweirichtungszähler, a Zähleinrichtung property.
pub fn extract_energierichtung(segs: &[OwnedSegment]) -> Option<&'static str> {
    match cci_merkmal_of_class(segs, "Z30")? {
        "Z06" => Some("EINSP"),
        "Z07" => Some("AUSSP"),
        _ => None,
    }
}

/// Extract the **Regelzone** EIC from a UTILMD segment list.
///
/// `CCI+Z18++<EIC>` — MIG Strom Nr 00121/00156. The value is DE 7037 itself
/// (`an..17`, wide enough for a 16-character EIC); this characteristic has no
/// `CAV`.
pub fn extract_regelzone(segs: &[OwnedSegment]) -> Option<String> {
    cci_merkmal_of_class(segs, "Z18").map(str::to_owned)
}

/// Extract the §14a EnWG **Status der Fernsteuerbarkeit** of the Marktlokation.
///
/// `CCI+Z24++Z97` (technisch fernsteuerbar → `true`) / `CCI+Z24++Z96`
/// (technisch nicht fernsteuerbar → `false`), MIG Strom Nr 00147. `None` when
/// the characteristic is absent.
///
/// The Klassentyp is load-bearing: `Z96`/`Z97` are also `SEQ` DE 1229 codes for
/// Differenz-Netznutzungsabrechnungsdaten, an unrelated SG8 sequence.
pub fn extract_fernsteuerbarkeit(segs: &[OwnedSegment]) -> Option<bool> {
    match cci_merkmal_of_class(segs, "Z24")? {
        "Z97" => Some(true),
        "Z96" => Some(false),
        _ => None,
    }
}

/// Extract the **Abwicklungsmodell** of the Marktlokation (NZR-EMob).
///
/// `CCI+ZA2++ZE9` (Modell 1 — „Bilanzierung an der Marktlokation") /
/// `CCI+ZA2++ZF0` (Modell 2 — „Bilanzierung im Bilanzierungsgebiet (BG) des
/// LPB"), UTILMD AHB Strom 2.2. Returns the BO4E `Abwicklungsmodell` wire value
/// for `Bilanzierung.abwicklungsmodell`.
///
/// **Not a Modellwechsel PID.** The Modellwechsel itself rides 55238–55243,
/// which carry no `CCI+ZA2` at all; the Abwicklungsmodell is a *Stammdatum*,
/// communicated on the Stammdatenänderung band (55616 / 55622 / 55628 / 55634)
/// and on the WiM Anmeldungen (55042–55044, 55168–55170). Those are the
/// messages that tell a receiving system a Marktlokation is balanced in an
/// LPB's Bilanzierungsgebiet rather than at the MaLo — which is why reading it
/// here, and not in `mako-emob`, is what puts the fact in `marktd`.
///
/// The Klassentyp is load-bearing and the reason this defers to
/// [`mako_emob::wire::abwicklungsmodell_from_cci`] rather than matching DE 7037
/// itself: `ZE9` is „Modell 1" under `ZA2` and „Quartalsweise" under another
/// Klassentyp in the same AHB.
pub fn extract_abwicklungsmodell(segs: &[OwnedSegment]) -> Option<&'static str> {
    let merkmal = cci_merkmal_of_class(segs, mako_emob::wire::KLASSENTYP_ABWICKLUNGSMODELL)?;
    mako_emob::wire::abwicklungsmodell_from_cci(
        mako_emob::wire::KLASSENTYP_ABWICKLUNGSMODELL,
        merkmal,
    )
    .map(mako_emob::uebergabestelle::Abwicklungsmodell::bo4e_wire)
}

/// Extract the §14a EnWG **Steuerkanal** presence (NeLo, Redispatch 2.0).
///
/// `CCI+Z49++ZF3` (Steuerkanal vorhanden → `true`) / `CCI+Z49++ZF2` (Kein
/// Steuerkanal vorhanden → `false`), MIG Strom Nr 00289.
pub fn extract_steuerkanal(segs: &[OwnedSegment]) -> Option<bool> {
    match cci_merkmal_of_class(segs, "Z49")? {
        "ZF3" => Some(true),
        "ZF2" => Some(false),
        _ => None,
    }
}

/// Extract the **zugeordneter Messstellenbetreiber** (serving MSB) of a
/// Messlokation from a UTILMD MeLo Stammdatenänderung.
///
/// Travels in the SG10 `CCI 7037=ZB3` (Zugeordneter Marktpartner) group as a
/// `CAV` whose `7111` qualifier is `Z91` (MSB), per UTILMD AHB Strom 2.2
/// Kap. 9.1.5. The MSB's MP-ID (13-digit BDEW Codenummer) is the 13-digit
/// numeric component of that `CAV` — the other components are Z-coded qualifiers
/// (`Z91`, and the `Z39` grundzuständig / `Z19` vertraglich eigenschaft), so the
/// 13-digit-numeric test identifies the MP-ID unambiguously without depending on
/// the exact C889 component index. Returns the `ZF0` gMSB entry only if no `Z91`
/// serving MSB is present. `None` when absent.
pub fn extract_zugeordneter_msb(segs: &[OwnedSegment]) -> Option<String> {
    let mp_id_of = |s: &OwnedSegment| -> Option<String> {
        (0..5)
            .filter_map(|c| s.component_str(0, c))
            .find(|v| v.len() == 13 && v.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_owned)
    };
    // Prefer the Z91 serving MSB; fall back to the ZF0 gMSB.
    segs.iter()
        .filter(|s| s.tag == "CAV")
        .find(|s| s.component_str(0, 0) == Some("Z91"))
        .and_then(mp_id_of)
        .or_else(|| {
            segs.iter()
                .filter(|s| s.tag == "CAV")
                .find(|s| s.component_str(0, 0) == Some("ZF0"))
                .and_then(mp_id_of)
        })
}

/// Extract the **Fernschaltbarkeit** der Zähleinrichtung.
///
/// `CAV+Z58:::Z06` (vorhanden → `true`) / `CAV+Z58:::Z07` (nicht vorhanden →
/// `false`) — MIG Strom Nr 00293, "Fernschaltung der Zähleinrichtung".
///
/// Both codes live in the **same composite** `C889`: DE 7111 at component 0,
/// DE 7110 at component **3** (DE 1131 and DE 3055 sit unused between them).
/// `element_str(n)` returns component 0 of element `n` — not component `n` —
/// so this reads the composite by component.
pub fn extract_ist_fernschaltbar(segs: &[OwnedSegment]) -> Option<bool> {
    segs.iter()
        .filter(|s| s.tag == "CAV" && s.component_str(0, 0) == Some("Z58"))
        .find_map(|s| match s.component_str(0, 3)? {
            "Z06" => Some(true),
            "Z07" => Some(false),
            _ => None,
        })
}

/// Extract the **Art und Nutzung der Technischen Ressource** — the TR object's
/// own classification, as the BO4E `TechnischeRessourceNutzung` wire code.
///
/// `CCI+Z17` (Stromverbrauchsart) / `CCI+Z50` (Stromerzeugungsart) /
/// `CCI+Z56` (Speicher) — MIG Strom Nr 00240, "Art und Nutzung der Technischen
/// Ressource". The code is the DE 7059 Klassentyp and the segment carries no
/// DE 7037. `None` when absent.
///
/// **Not** the MaLo `CCI+Z69` „Art und Nutzung der technischen Einrichtung"
/// (a MaLo Verbrauchsart, `CAV+7111=Z64` Kraft/Licht) — a different object.
pub fn extract_tr_nutzung(segs: &[OwnedSegment]) -> Option<&'static str> {
    segs.iter()
        .filter(|s| s.tag == "CCI")
        .find_map(|s| match cci_klassentyp(s)? {
            "Z17" => Some("STROMVERBRAUCHSART"),
            "Z50" => Some("STROMERZEUGUNGSART"),
            "Z56" => Some("SPEICHER"),
            _ => None,
        })
}

/// Extract the TR **Verbrauchsart** (BO4E `TechnischeRessourceVerbrauchsart`),
/// present when the Nutzung is Stromverbrauchsart.
///
/// Travels in a SG10 `CAV` (class `7111`): `Z64` (Kraft/Licht), `Z65`
/// (Wärme/Kälte), `ZE5` (E-Mobilität), or `ZA8` (Straßenbeleuchtung), per UTILMD
/// AHB Strom 2.2 Kap. 9. Returns the BO4E wire code. `None` when absent.
pub fn extract_tr_verbrauchsart(segs: &[OwnedSegment]) -> Option<&'static str> {
    segs.iter().filter(|s| s.tag == "CAV").find_map(|s| {
        (0..4)
            .filter_map(|i| s.element_str(i))
            .find_map(|v| match v {
                "Z64" => Some("KRAFT_LICHT"),
                "Z65" => Some("WAERME"),
                "ZE5" => Some("E_MOBILITAET"),
                "ZA8" => Some("STRASSENBELEUCHTUNG"),
                _ => None,
            })
    })
}

/// Extract the SteuerbareRessource **Konfigurationsprodukte** as a BO4E
/// `Vec<Konfigurationsprodukt>` (serialised to a JSONB array).
///
/// Each contracted product is one SG8 `SEQ+Z79` („Bestandteil eines
/// Produktpakets") group; within it, per UTILMD AHB Strom 2.2 Kap. 9 (SR):
/// - `produktcode` — SG8 `PIA+5`, DE7140 (Produkt-Code);
/// - `marktpartner` — the zugeordneter Marktpartner in a SG10 `CAV` whose
///   `7111` qualifier is `Z91` (MSB) or `ZF0` (gMSB), keyed by its 13-digit
///   BDEW Codenummer;
/// - `leistungskurvendefinition` — the Produkteigenschaft value (SG10
///   `CCI+7059=Z66` → `CAV+7111=ZH9`/`ZV4`), best-effort.
///
/// A produktcode-only projection would drop the produktcode↔MSB pairing, so this
/// walks each group and preserves all three BO4E fields. Returns `None` when the
/// message carries no `SEQ+Z79` product group.
pub fn extract_sr_konfigurationsprodukte(segs: &[OwnedSegment]) -> Option<serde_json::Value> {
    let mut produkte = Vec::new();
    let mut i = 0;
    while i < segs.len() {
        if segs[i].tag == "SEQ" && segs[i].element_str(0) == Some("Z79") {
            let start = i + 1;
            let mut end = start;
            while end < segs.len() && segs[end].tag != "SEQ" {
                end += 1;
            }
            if let Some(kp) = konfigurationsprodukt_from_group(&segs[start..end]) {
                produkte.push(kp);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    (!produkte.is_empty()).then(|| serde_json::Value::Array(produkte))
}

/// Build one BO4E `Konfigurationsprodukt` JSON object from a `SEQ+Z79` group.
fn konfigurationsprodukt_from_group(group: &[OwnedSegment]) -> Option<serde_json::Value> {
    // produktcode: SG8 PIA+5 (4347=5, Produktidentifikation), DE7140 in element 1.
    let produktcode = group
        .iter()
        .find(|s| s.tag == "PIA" && s.element_str(0) == Some("5"))
        .and_then(|s| s.component_str(1, 0))
        .map(str::to_owned)?;
    // Leistungskurvendefinition: the Produkteigenschaft value carried in a
    // CAV+ZH9 (Code der Produkteigenschaft) or CAV+ZV4 (Wertedetails).
    let leistungskurvendefinition = group
        .iter()
        .filter(|s| s.tag == "CAV")
        .filter(|s| matches!(s.component_str(0, 0), Some("ZH9") | Some("ZV4")))
        .find_map(|s| {
            (1..6)
                .filter_map(|c| s.component_str(0, c))
                .find(|v| !v.is_empty())
        })
        .map(str::to_owned);

    // Built typed, then serialised — not assembled as a JSON map. Two things
    // follow from that and neither is cosmetic: `_typ` is stamped on the COM
    // *and* on the nested `Marktteilnehmer` by rubo4e rather than written out
    // as a literal here, and `rollencodenummer` goes through
    // `MarktpartnerId`, so a value the Z91/ZF0 resolver produced that is not a
    // well-formed market-partner ID is dropped rather than stored in a BO4E
    // field that promises one.
    let kp = rubo4e::current::Konfigurationsprodukt {
        produktcode: Some(produktcode),
        marktpartner: extract_zugeordneter_msb(group)
            .and_then(|mp| rubo4e::identifiers::MarktpartnerId::new(&mp).ok())
            .map(|rollencodenummer| {
                Box::new(rubo4e::current::Marktteilnehmer {
                    rollencodenummer: Some(rollencodenummer),
                    ..Default::default()
                })
            }),
        leistungskurvendefinition,
        ..Default::default()
    };
    serde_json::to_value(&kp).ok()
}

/// Extract the **Bilanzierungsgebiet** EIC from a UTILMD segment list.
///
/// `CCI+Z20++<EIC>` — MIG Strom Nr 00123, "Bilanzierungsgebiet, in dem die
/// Marktlokation liegt". Like the Regelzone, the value is DE 7037 itself
/// (`an..17`) and the characteristic has no `CAV`.
///
/// `Z20` means two unrelated things one segment apart: `CCI` DE 7059 `Z20` is
/// the Bilanzierungsgebiet, `LOC` DE 3227 `Z20` a Technische Ressource.
/// Matching on the segment tag *and* the class element keeps them apart.
///
/// UTILMD defines no `LOC+237`; its `LOC` DE 3227 qualifiers are `Z15`…`Z22`,
/// all location identifiers.
pub fn extract_bilanzierungsgebiet(segs: &[OwnedSegment]) -> Option<String> {
    cci_merkmal_of_class(segs, "Z20").map(str::to_owned)
}

/// Extract Gas GaBi `Fallgruppe` from a UTILMD segment list.
///
/// The `TM+Z10` segment in Gas UTILMD encodes the GaBi RLM Fallgruppe,
/// which determines whether the Gas MMM uses the `differenzierter` or
/// `pauschalierter` Abwicklungsweg (§ 4 GaBi-Strom / §5 KoV IX).
///
/// Returns the raw DE 7065 value (e.g. `"Z01"`, `"Z02"`) when present.
pub fn extract_fallgruppe(segs: &[OwnedSegment]) -> Option<String> {
    segs.iter()
        .find(|s| s.tag == "TM" && s.element_str(0).is_some_and(|q| q == "Z10"))
        .and_then(|s| s.element_str(1))
        .map(str::to_owned)
}

/// Extract the gas quality of the Marktlokation from a UTILMD G segment list.
///
/// **There is no such element.** UTILMD MIG Gas G1.2 carries the Druckebene
/// (`CCI+++Y01` / `CAV+Y01`…`Y03`) and the Marktgebiet (`CCI+Z21++<EIC>`), but
/// no gas-quality characteristic: the quality is a property of the network
/// area, published by the NB, not a per-Marktlokation attribute the message
/// transports. `marktd.malo.gasqualitaet` is therefore fed by the BO4E
/// `Marktlokation.gasqualitaet` field on the REST path, and by nothing here.
///
/// This is the place to wire an AHB code to when one is published;
/// [`mako_geli_gas::gas_quality::normalize_gasqualitaet`] is the normaliser.
/// BO4E v202607 defines only `H_GAS` and `L_GAS` and the `malo.gasqualitaet`
/// `CHECK` refuses anything else, so no spelling is guessed here.
pub fn extract_gasqualitaet(_segs: &[OwnedSegment]) -> Option<&'static str> {
    None
}

// ── DVGW gas-day conversion helper ───────────────────────────────────────────

/// The gas day a DVGW message reports on, from its `DTM+Z01` Gültigkeitszeitraum.
///
/// `DTM+Z01` is the only field that states it. `DTM+137` is the moment the
/// message was written — reading that as the gas day is off by however long the
/// sender took to transmit, and its format-`203` value parses as neither
/// `YYYYMMDD` nor ISO 8601, so a lenient reader falls through to "today" and
/// books the whole message against the wrong day in silence.
///
/// Returns `None` when the message carries no decodable `DTM+Z01`; the caller
/// refuses the message rather than inventing a day for it.
fn dvgw_gas_day(msg: &DvgwMessage) -> Option<mako_gabi_gas::GasDay> {
    msg.validity_period
        .and_then(|period| mako_gabi_gas::GasDay::from_period(period.start, period.end))
}

#[cfg(test)]
mod fernsteuerbarkeit_tests {
    use super::*;
    use edifact::{Element, Segment};

    fn seg(tag: &str, elements: Vec<Vec<&str>>) -> OwnedSegment {
        Segment::new(
            tag,
            elements
                .into_iter()
                .map(|comps| Element::of(&comps))
                .collect(),
        )
        .into_owned()
    }

    /// `CCI+<7059>++<7037>` — element 1 is C502, which UTILMD never uses.
    fn cci(klassentyp: &str, merkmal: &str) -> OwnedSegment {
        seg("CCI", vec![vec![klassentyp], vec![""], vec![merkmal]])
    }

    /// `CAV+<7111>`.
    fn cav(code: &str) -> OwnedSegment {
        seg("CAV", vec![vec![code]])
    }

    /// **The invoice names the order it answers, and its own Use-Case.**
    ///
    /// `SG1 RFF+ACE` is Muss on the WiM- and MSB-Rechnung (INVOIC AHB 1.0b
    /// segment 00020) and carries the ORDERS Dokumentennummer when the
    /// Rechnungstyp is `KON`; `IMD+7081` = `KON` („Abrechnung von
    /// Konfigurationen (Universalbestellprozess)") is the ESA Use-Case of
    /// WiM Teil 2 Kap. 4.5 stated on the wire.
    ///
    /// BO4E has no field for either, so both would be lost silently — and with
    /// them `E_0264` Prüfschritt 40 („Basiert die Rechnung auf einer
    /// Bestellung?") and the discriminator between the three Use-Cases PID
    /// 31009 carries.
    #[test]
    fn the_invoice_names_its_order_and_its_use_case() {
        // `RFF` DE 1153/1154 are components of one `C506`: `RFF+ACE:ESABE…`.
        let rff = |qual: &str, val: &str| seg("RFF", vec![vec![qual, val]]);
        // `IMD+7077+C272+…` — the code sits in element 1, so `IMD++KON`.
        let imd = |code: &str| seg("IMD", vec![vec![""], vec![code]]);

        let segs = vec![
            rff("Z13", "31009"),
            imd("KON"),
            rff("ACE", "ESABE0000000001"),
        ];
        assert_eq!(rff_ace(&segs).as_deref(), Some("ESABE0000000001"));
        assert_eq!(imd_rechnungstyp(&segs).as_deref(), Some("KON"));

        // `RFF+Z13` is the Prüfidentifikator and must not be mistaken for the
        // order reference — the qualifier is the whole discriminator.
        assert_eq!(rff_ace(&[rff("Z13", "31009")]), None);

        // The Messstellenbetrieb billed toward an NB or an LF is `MSB`, and its
        // `RFF+ACE` names the QUOTES rather than the ORDERS (hint `[508]`).
        let msb = vec![imd("MSB"), rff("ACE", "MSBANG00000001")];
        assert_eq!(imd_rechnungstyp(&msb).as_deref(), Some("MSB"));

        // `TEC` „Abrechnung von Technik" is the fourth and fifth Use-Case of
        // 31009: a Leistung of the MSB's Preisblatt B, ordered through the AWH
        // „Änderung der Technik an Lokationen" round. It is what tells
        // `E_0273`/`E_0270` from `E_0566`/`E_0210`, and the recipient's
        // Marktrolle cannot — see `mako_pruefung::codes::rechnungspruefung`.
        let tec = vec![imd("TEC"), rff("ACE", "TECBST00000001")];
        assert_eq!(imd_rechnungstyp(&tec).as_deref(), Some("TEC"));

        // An invoice that carries neither answers `None` rather than a guess:
        // both are Muss, and their absence is a conformance defect the
        // Prüfschritte turn into a refusal.
        assert_eq!(rff_ace(&[]), None);
        assert_eq!(imd_rechnungstyp(&[]), None);
    }

    #[test]
    fn extracts_the_14a_fernsteuerbarkeit_status() {
        // MIG Strom Nr 00147 — CCI+Z24++Z97 / CCI+Z24++Z96.
        assert_eq!(extract_fernsteuerbarkeit(&[cci("Z24", "Z97")]), Some(true));
        assert_eq!(extract_fernsteuerbarkeit(&[cci("Z24", "Z96")]), Some(false));

        // Absent characteristic → None (COALESCE leaves the column unchanged).
        assert_eq!(extract_fernsteuerbarkeit(&[cci("Z50", "")]), None);
    }

    /// The NZR-EMob Abwicklungsmodell, and why the Klassentyp cannot be dropped.
    #[test]
    fn extracts_the_nzr_emob_abwicklungsmodell() {
        // UTILMD AHB Strom 2.2 — CCI+ZA2++ZE9 / CCI+ZA2++ZF0.
        assert_eq!(
            extract_abwicklungsmodell(&[cci("ZA2", "ZE9")]),
            Some("MODELL_1")
        );
        assert_eq!(
            extract_abwicklungsmodell(&[cci("ZA2", "ZF0")]),
            Some("MODELL_2")
        );

        // `ZE9` under another Klassentyp is „Quartalsweise" in the same AHB, so
        // reading DE 7037 alone would book an unrelated characteristic as
        // „Modell 1" and tell `marktd` the VNB still balances a MaLo it does
        // not.
        assert_eq!(extract_abwicklungsmodell(&[cci("Z17", "ZE9")]), None);

        // Absent characteristic → None. Not `MODELL_1`: a message that says
        // nothing about the Abwicklungsmodell must leave the column alone.
        assert_eq!(extract_abwicklungsmodell(&[cci("Z24", "Z97")]), None);
        assert_eq!(extract_abwicklungsmodell(&[]), None);
    }

    #[test]
    fn extracts_the_14a_steuerkanal() {
        // MIG Strom Nr 00289 — CCI+Z49++ZF3 / CCI+Z49++ZF2.
        assert_eq!(extract_steuerkanal(&[cci("Z49", "ZF3")]), Some(true));
        assert_eq!(extract_steuerkanal(&[cci("Z49", "ZF2")]), Some(false));
        assert_eq!(extract_steuerkanal(&[cci("Z18", "")]), None);
    }

    /// MIG Strom Nr 00116 — and the direction is the grid's, not the customer's.
    #[test]
    fn extracts_the_lieferrichtung_as_bo4e_energierichtung() {
        // Z06 Erzeugung — "liefert Energie ins Netz" → Einspeisung.
        assert_eq!(extract_energierichtung(&[cci("Z30", "Z06")]), Some("EINSP"));
        // Z07 Verbrauch — "entnimmt Energie aus dem Netz" → Ausspeisung.
        assert_eq!(extract_energierichtung(&[cci("Z30", "Z07")]), Some("AUSSP"));
        assert_eq!(extract_energierichtung(&[cci("Z30", "ZZZ")]), None);
    }

    /// DE 7059 `Z50` is Stromerzeugungsart on a Technische Ressource. The old
    /// reader claimed it as "Einspeisung" and mislabelled every TR message.
    #[test]
    fn a_tr_stromerzeugungsart_is_not_an_energierichtung() {
        let tr = [cci("Z50", "")];
        assert_eq!(extract_tr_nutzung(&tr), Some("STROMERZEUGUNGSART"));
        assert_eq!(extract_energierichtung(&tr), None);
    }

    /// MIG Strom Nr 00123 — and `Z20` names a different thing one segment away.
    ///
    /// The EIC here is Amprion's, not the guide's. The MIG's own example for
    /// this segment carries an invalid ENTSO-E check character (its body names
    /// a placeholder VNB, so it is illustrative rather than a registry entry),
    /// and `xtask check-malo-ids` refuses it — correctly. Every real published
    /// Regelzone code validates: `10YDE-EON------1`, `10YDE-RWENET---I`,
    /// `10YDE-VE-------2`, `10YDE-ENBW-----N`.
    #[test]
    fn extracts_the_bilanzierungsgebiet_and_is_not_fooled_by_loc() {
        let bg = [cci("Z20", "10YDE-RWENET---I")];
        assert_eq!(
            extract_bilanzierungsgebiet(&bg).as_deref(),
            Some("10YDE-RWENET---I")
        );

        // `LOC+Z20+<TR-ID>` is a Technische Ressource, not a Bilanzierungsgebiet.
        let tr = [seg("LOC", vec![vec!["Z20"], vec!["D12345678901"]])];
        assert_eq!(extract_bilanzierungsgebiet(&tr), None);

        // UTILMD defines no `LOC+237`.
        let loc237 = [seg("LOC", vec![vec!["237"], vec!["10YDE-RWENET---I"]])];
        assert_eq!(extract_bilanzierungsgebiet(&loc237), None);
    }

    /// DE 7059 `Z18` is Regelzone; DE 7037 `Z18` is "Kein Haushaltskunde".
    /// Naming a Regelzone must not answer the household question.
    #[test]
    fn a_regelzone_is_not_a_haushaltskunde_flag() {
        // MIG Strom Nr 00121 — the EIC rides in DE 7037, and there is no CAV.
        let regelzone = [cci("Z18", "10YDE-EON------1")];
        assert_eq!(
            extract_regelzone(&regelzone).as_deref(),
            Some("10YDE-EON------1")
        );
        assert_eq!(extract_haushaltskunde(&regelzone), None);

        // MIG Strom Nr 00138 — DE 7059 is "Nicht benutzt" for this one.
        assert_eq!(extract_haushaltskunde(&[cci("", "Z15")]), Some(true));
        assert_eq!(extract_haushaltskunde(&[cci("", "Z18")]), Some(false));
    }

    /// MIG Strom Nr 00128–00130 / Gas Nr 00054–00055 → BO4E `Netzebene`.
    #[test]
    fn extracts_the_netzebene_as_a_bo4e_wire_value() {
        let strom = |cav_codes: &[&str]| {
            let mut v = vec![cci("", "E03")];
            v.extend(cav_codes.iter().map(|c| cav(c)));
            v
        };
        assert_eq!(extract_netzebene(&strom(&["E03"])), Some("HSS"));
        assert_eq!(extract_netzebene(&strom(&["E04"])), Some("HSP"));
        assert_eq!(extract_netzebene(&strom(&["E05"])), Some("MSP"));
        assert_eq!(extract_netzebene(&strom(&["E06"])), Some("NSP"));

        // "Zusätzlich zum CAV-Segment Spannungsebene": the Umspannung is the
        // more specific level and the one the Preisblatt prices.
        assert_eq!(
            extract_netzebene(&strom(&["E05", "E09"])),
            Some("MSP_NSP_UMSP")
        );

        // The MeLo characteristic (`E04`) uses the same CAV code space.
        let melo = vec![cci("", "E04"), cav("E04")];
        assert_eq!(extract_netzebene(&melo), Some("HSP"));

        // Gas Druckebene.
        let gas = vec![cci("", "Y01"), cav("Y02")];
        assert_eq!(extract_netzebene(&gas), Some("MD"));

        // A CAV belonging to the *next* characteristic is not borrowed.
        let other = vec![cci("", "E03"), cci("Z30", "Z06"), cav("E05")];
        assert_eq!(extract_netzebene(&other), None);
    }

    /// Every value these readers emit has to be a value BO4E defines, or the
    /// typed column it feeds would reject it on the next read.
    #[test]
    fn emitted_values_are_bo4e_wire_values() {
        use rubo4e::current::{Energierichtung, Netzebene};

        for code in ["Z06", "Z07"] {
            let v = extract_energierichtung(&[cci("Z30", code)]).unwrap();
            assert!(Energierichtung::from_wire(v).is_ok(), "{v}");
        }
        for (merkmal, cav_code) in [
            ("E03", "E03"),
            ("E03", "E04"),
            ("E03", "E05"),
            ("E03", "E06"),
            ("E03", "E07"),
            ("E03", "E08"),
            ("E03", "E09"),
            ("Y01", "Y01"),
            ("Y01", "Y02"),
            ("Y01", "Y03"),
        ] {
            let v = extract_netzebene(&[cci("", merkmal), cav(cav_code)]).unwrap();
            assert!(Netzebene::from_wire(v).is_ok(), "{cav_code} → {v}");
        }
    }

    /// MIG Strom Nr 00293 — `CAV+Z58:::Z06`, one composite, four components.
    #[test]
    fn extracts_the_tr_fernschaltbarkeit() {
        // The real wire shape: DE 7111 at component 0, DE 7110 at component 3.
        let cav_z58 = |value: &str| seg("CAV", vec![vec!["Z58", "", "", value]]);
        assert_eq!(extract_ist_fernschaltbar(&[cav_z58("Z06")]), Some(true));
        assert_eq!(extract_ist_fernschaltbar(&[cav_z58("Z07")]), Some(false));

        // A generic Z06 without the Z58 class marker is not misread.
        assert_eq!(
            extract_ist_fernschaltbar(&[seg("CAV", vec![vec!["ZXX", "", "", "Z06"]])]),
            None
        );

        // Two separate elements is not the shape UTILMD sends.
        assert_eq!(
            extract_ist_fernschaltbar(&[seg("CAV", vec![vec!["Z58"], vec!["Z06"]])]),
            None
        );
    }

    #[test]
    fn extracts_the_tr_nutzung() {
        // SG10 CCI+7059 = Z17/Z50/Z56 → BO4E TechnischeRessourceNutzung.
        assert_eq!(
            extract_tr_nutzung(&[cci("Z17", "")]),
            Some("STROMVERBRAUCHSART")
        );
        assert_eq!(
            extract_tr_nutzung(&[cci("Z50", "")]),
            Some("STROMERZEUGUNGSART")
        );
        assert_eq!(extract_tr_nutzung(&[cci("Z56", "")]), Some("SPEICHER"));
        // The MaLo „technische Einrichtung" Z69 is NOT a TR nutzung code.
        assert_eq!(extract_tr_nutzung(&[cci("Z69", "")]), None);
    }

    #[test]
    fn extracts_the_tr_verbrauchsart() {
        // SG10 CAV+7111 = Z64/Z65/ZE5/ZA8 → BO4E TechnischeRessourceVerbrauchsart.
        assert_eq!(
            extract_tr_verbrauchsart(&[seg("CAV", vec![vec!["Z64"]])]),
            Some("KRAFT_LICHT")
        );
        assert_eq!(
            extract_tr_verbrauchsart(&[seg("CAV", vec![vec!["ZE5"]])]),
            Some("E_MOBILITAET")
        );
        assert_eq!(
            extract_tr_verbrauchsart(&[seg("CAV", vec![vec!["ZA8"]])]),
            Some("STRASSENBELEUCHTUNG")
        );
        assert_eq!(
            extract_tr_verbrauchsart(&[seg("CAV", vec![vec!["ZXX"]])]),
            None
        );
    }

    #[test]
    fn extracts_sr_konfigurationsprodukte_per_product() {
        let segs = vec![
            // Product A — SEQ+Z79 group.
            seg("SEQ", vec![vec!["Z79"]]),
            seg("PIA", vec![vec!["5"], vec!["PRODUKT_A"]]),
            seg("CCI", vec![vec!["Z66"]]),
            seg("CAV", vec![vec!["ZH9", "LK001"]]),
            seg("CAV", vec![vec!["Z91", "9900123456789"]]),
            // Product B — SEQ+Z79 group with a gMSB (ZF0).
            seg("SEQ", vec![vec!["Z79"]]),
            seg("PIA", vec![vec!["5"], vec!["PRODUKT_B"]]),
            seg("CAV", vec![vec!["ZF0", "9988776655443"]]),
            // A non-Z79 SEQ group is not a konfigurationsprodukt.
            seg("SEQ", vec![vec!["Z01"]]),
            seg("PIA", vec![vec!["5"], vec!["IGNORE_ME"]]),
        ];
        let kp = extract_sr_konfigurationsprodukte(&segs).expect("products");
        let arr = kp.as_array().unwrap();
        assert_eq!(arr.len(), 2, "only the two SEQ+Z79 groups are products");
        assert_eq!(arr[0]["produktcode"], "PRODUKT_A");
        assert_eq!(arr[0]["marktpartner"]["rollencodenummer"], "9900123456789");
        assert_eq!(arr[0]["leistungskurvendefinition"], "LK001");
        assert_eq!(arr[1]["produktcode"], "PRODUKT_B");
        assert_eq!(arr[1]["marktpartner"]["rollencodenummer"], "9988776655443");
        // No SEQ+Z79 group → None (COALESCE leaves the column unchanged).
        assert!(extract_sr_konfigurationsprodukte(&[seg("SEQ", vec![vec!["Z01"]])]).is_none());
    }

    #[test]
    fn extracts_the_zugeordneter_msb() {
        // SG10 CAV C889: comp0=Z91 (MSB), comp1=MP-ID (13-digit), comp3=Z39.
        let serving = vec![seg("CAV", vec![vec!["Z91", "9900123456789", "", "Z39"]])];
        assert_eq!(
            extract_zugeordneter_msb(&serving).as_deref(),
            Some("9900123456789")
        );

        // Falls back to the ZF0 gMSB when no Z91 serving MSB is present.
        let gmsb = vec![seg("CAV", vec![vec!["ZF0", "9988776655443"]])];
        assert_eq!(
            extract_zugeordneter_msb(&gmsb).as_deref(),
            Some("9988776655443")
        );

        // Z91 is preferred over ZF0 when both are present.
        let both = vec![
            seg("CAV", vec![vec!["ZF0", "9988776655443"]]),
            seg("CAV", vec![vec!["Z91", "9900123456789", "", "Z19"]]),
        ];
        assert_eq!(
            extract_zugeordneter_msb(&both).as_deref(),
            Some("9900123456789")
        );

        // No MSB CAV → None.
        assert_eq!(
            extract_zugeordneter_msb(&[seg("CAV", vec![vec!["Z28"]])]),
            None
        );
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod rechnung_ustg_tests {
    use super::*;

    fn segments(nachricht: &str) -> Vec<OwnedSegment> {
        edifact::from_bytes(nachricht.as_bytes())
            .map(|s| s.map(edifact::Segment::into_owned))
            .collect::<Result<Vec<_>, _>>()
            .expect("the message parses")
    }

    /// An INVOIC 31009 stating every § 14 Abs. 4 UStG Angabe, the
    /// Steuernummer as `RFF+FC` (MIG 2.8e S. 30: the Rechnungssteller chooses
    /// `FC` or `VA`).
    const INVOIC: &str = "BGM+380+RE-2026-0001'\
        DTM+137:202604010000?+00:303'\
        DTM+155:202602282300?+00:303'\
        DTM+156:202603312200?+00:303'\
        NAD+MS+9900000000003::293++Messstellenbetrieb GmbH:::::Z02+Hauptstraße::1+Köln++50667+DE'\
        RFF+FC:123/456/78901'\
        NAD+MR+9900000000010::293++Energieservice AG:::::Z02+Postfach:4711+Bonn++53111+DE'\
        LIN+1++9990001100002:Z01'\
        QTY+47:31:DAY'\
        MOA+203:13.95'\
        PRI+CAL:0.45'\
        TAX+7+VAT+++:::19+S'\
        UNS+S'\
        MOA+77:16.60'\
        TAX+7+VAT+++:::19+S'\
        MOA+125:13.95'\
        MOA+161:2.65'";

    fn wim_deadline_findings(
        invoice: &bo4e::Rechnung,
        receipt: time::Date,
    ) -> Vec<invoic_checker::Finding> {
        use invoic_checker::{CheckConfig, EmpfaengerSparte, FindingKind, InvoicCheckEngine};
        InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
            31_003,
            "9900000000003",
            invoice,
            None,
            &[],
            receipt,
            &CheckConfig {
                empfaenger_sparte: Some(EmpfaengerSparte::Strom),
                ..Default::default()
            },
        )
        .findings
        .into_iter()
        .filter(|f| {
            matches!(
                f.kind,
                FindingKind::RechnungZuSpaet | FindingKind::DienstleistungsfristUngeklaert
            )
        })
        .collect::<Vec<_>>()
    }

    #[test]
    fn wim_rental_period_requires_unique_header_bounds() {
        use invoic_checker::FindingKind;
        use time::macros::date;

        const START: &str = "DTM+155:202605312200?+00:303'";
        const END: &str = "DTM+156:202606302200?+00:303'";
        const LATER_END: &str = "DTM+156:202607312200?+00:303'";
        const PURCHASE: &str = "DTM+203:202606292200?+00:303'";
        let start = Some(date!(2026 - 06 - 01));
        let end = Some(date!(2026 - 06 - 30));
        let review = FindingKind::DienstleistungsfristUngeklaert;
        for (header, expected_start, expected_end, kind) in [
            (
                format!("{START}{END}"),
                start,
                end,
                FindingKind::RechnungZuSpaet,
            ),
            (format!("{START}{START}{END}"), None, end, review),
            (format!("{START}{END}{LATER_END}"), start, None, review),
            (format!("{START}{LATER_END}{END}"), start, None, review),
            (format!("{END}{END}{PURCHASE}"), None, None, review),
        ] {
            let wire = format!(
                "BGM+380+MIETE-1'{header}IMD++WIM'RFF+Z13:31003'LIN+1++9990001000649:Z01'{START}{END}UNS+S'"
            );
            let invoice = build_rechnung(&segments(&wire), '.');
            let period = invoice.rechnungsperiode.as_ref().unwrap();
            assert_eq!(
                (period.startdatum, period.enddatum),
                (expected_start, expected_end)
            );
            let findings = wim_deadline_findings(&invoice, date!(2026 - 07 - 29));
            let [finding] = &findings[..] else {
                panic!("{findings:?}");
            };
            assert_eq!(finding.kind, kind, "{header}");
            assert!(!finding.is_dispute);
        }
    }

    #[test]
    fn wim_purchase_deadline_requires_one_header_handover() {
        use invoic_checker::FindingKind;
        use time::macros::date;
        const HANDOVER: &str = "DTM+203:202606292200?+00:303'";
        let findings = |header: &str, nested: &str, lines: &str, receipt| {
            let wire =
                format!("BGM+380+KAUF-007'{header}IMD++WIM'RFF+Z13:31003'{nested}{lines}UNS+S'");
            let invoice = build_rechnung(&segments(&wire), '.');
            wim_deadline_findings(&invoice, receipt)
        };
        let last = date!(2026 - 07 - 28);
        let late = date!(2026 - 07 - 29);
        const METER: &str = "LIN+1++9990001000649:Z01'DTM+203:202606300900?+00:303'";
        assert!(findings(HANDOVER, "", METER, last).is_empty());
        let late_findings = findings(HANDOVER, "", METER, late);
        let [finding] = &late_findings[..] else {
            panic!("{late_findings:?}")
        };
        assert_eq!(finding.kind, FindingKind::RechnungZuSpaet);
        assert!(!finding.is_dispute);
        for text in ["Gerätekauf", "30.06.2026", "28.07.2026", "29.07.2026"] {
            assert!(finding.message.contains(text), "{}", finding.message);
        }
        let repeated = HANDOVER.repeat(2);
        let mixed = format!("{HANDOVER}DTM+155:202605312200?+00:303'");
        for (header, nested, lines) in [
            ("", "", METER),
            ("", HANDOVER, METER),
            (&repeated, "", METER),
            (&mixed, "", METER),
            ("DTM+203:20260630:102'", "", METER),
            ("DTM+203:202606292300?+01:303'", "", METER),
            (HANDOVER, "", "LIN+1++9990001000186:Z01'"),
            (HANDOVER, "", "LIN+1++9990001000615:Z01'"),
            (HANDOVER, "", ""),
            (
                HANDOVER,
                "",
                "LIN+1++9990001000649:Z01'LIN+2++9990001000186:Z01'",
            ),
            (
                HANDOVER,
                "",
                "LIN+1++9990001000649:Z01'DTM+203:202607010900?+00:303'",
            ),
        ] {
            let f = findings(header, nested, lines, late);
            assert!(
                matches!(f.as_slice(), [one] if one.kind == FindingKind::DienstleistungsfristUngeklaert && !one.is_dispute),
                "{f:?}"
            );
        }
    }

    /// The adapter writes the Steuernummer and the Steuerkategorie under the
    /// names `invoic_checker::ustg` reads, so the recipient's Prüfschritt 10
    /// finds every Angabe the message states and 330 can read the category.
    #[test]
    fn the_inbound_rechnung_carries_every_pflichtangabe_the_checker_reads() {
        assert_eq!(
            STEUERNUMMER_ATTRIBUT,
            invoic_checker::ustg::STEUERNUMMER_ATTRIBUT
        );
        assert_eq!(
            STEUERKATEGORIE_ATTRIBUT,
            invoic_checker::ustg::STEUERKATEGORIE_ATTRIBUT
        );
        let r = build_rechnung(&segments(INVOIC), '.');
        assert_eq!(
            invoic_checker::ustg::ustg_14_4_maengel(&r),
            Vec::<String>::new(),
            "{r:#?}"
        );
        let ersteller = r.rechnungsersteller.as_deref().expect("NAD+MS");
        assert_eq!(
            ersteller.organisationsname.as_deref(),
            Some("Messstellenbetrieb GmbH")
        );
        let adresse = ersteller.adresse.as_ref().expect("Anschrift");
        assert_eq!(adresse.strasse.as_deref(), Some("Hauptstraße"));
        assert_eq!(adresse.hausnummer.as_deref(), Some("1"));
        let empfaenger = r.rechnungsempfaenger.as_deref().expect("NAD+MR");
        assert_eq!(
            empfaenger.organisationsname.as_deref(),
            Some("Energieservice AG")
        );
        assert_eq!(
            empfaenger
                .adresse
                .as_ref()
                .and_then(|a| a.postfach.as_deref()),
            Some("4711")
        );
        let position = &r.rechnungspositionen.as_deref().expect("SG26")[0];
        let steuer = position.steuerbetrag.as_ref().expect("SG34 TAX");
        assert_eq!(
            invoic_checker::ustg::steuerkategorie(steuer).as_deref(),
            Some("S")
        );
    }

    #[test]
    fn one_calculation_price_per_line() {
        let first = "PRI+CAL:0.45::::DAY'";
        let second = "LIN+2++9990001100002:Z01'PRI+CAL:2::::DAY'UNS+S'";
        for (price_segments, usable) in [
            (first.to_owned(), true),
            (String::new(), false),
            ("PRI+AAA:3'".to_owned(), false),
            (format!("{first}{first}"), false),
            (format!("{first}PRI+CAL:3'"), false),
            (format!("{first}PRI+AAA:3'"), false),
            (format!("PRI+AAA:3'{first}"), false),
        ] {
            let wire = INVOIC
                .replace("PRI+CAL:0.45'", &price_segments)
                .replace("UNS+S'", second);
            let lines = build_rechnung(&segments(&wire), '.')
                .rechnungspositionen
                .unwrap();
            assert_eq!(lines.len(), 2);
            let price =
                |line: &bo4e::Rechnungsposition| line.einzelpreis.as_ref().and_then(|p| p.wert);
            assert_eq!(
                price(&lines[0]),
                usable.then_some(Decimal::new(45, 2)),
                "{price_segments}"
            );
            assert_eq!(
                lines[0].zeiteinheit,
                usable.then(|| zeit_einheit("DAY").unwrap())
            );
            assert_eq!(
                lines[0].gesamtpreis.as_ref().and_then(|p| p.wert),
                Some(Decimal::new(1395, 2))
            );
            assert_eq!(price(&lines[1]), Some(Decimal::from(2)));
            assert_eq!(lines[1].zeiteinheit, zeit_einheit("DAY"));
        }
    }

    #[test]
    fn correction_factor_controls_only_its_lines_unit_price() {
        let price = Decimal::new(45, 2);
        for (factor, expected) in [
            ("", Some(price)),
            ("QTY+Z17:-1'", Some(-price)),
            ("QTY+Z17:-1.00'", Some(-price)),
            ("QTY+Z17'", None),
            ("QTY+Z17:ABC'", None),
            ("QTY+Z17:0'", None),
            ("QTY+Z17:1'", None),
            ("QTY+Z17:-0.99999999999999999999999999999'", None),
            ("QTY+Z17:-1'QTY+Z17:-1'", None),
        ] {
            for mark in ['.', ','] {
                let wire = INVOIC
                    .replace("MOA+203:", &format!("{factor}MOA+203:"))
                    .replace('.', &mark.to_string());
                let invoice = build_rechnung(&segments(&wire), mark);
                let line = &invoice.rechnungspositionen.as_ref().unwrap()[0];
                assert_eq!(
                    line.einzelpreis.as_ref().and_then(|p| p.wert),
                    expected,
                    "{factor:?}, {mark}"
                );
                assert_eq!(
                    line.gesamtpreis.as_ref().and_then(|p| p.wert),
                    Some(Decimal::new(1395, 2))
                );
                assert_eq!(
                    line.positions_menge.as_ref().and_then(|q| q.wert),
                    Some(Decimal::from(31))
                );
            }
        }
    }

    /// Without the `SG3 RFF` the leistende Unternehmer states neither number,
    /// and the check names § 14 Abs. 4 Nr. 2.
    #[test]
    fn an_invoice_without_steuernummer_or_ust_id_lacks_nr_2() {
        let r = build_rechnung(&segments(&INVOIC.replace("RFF+FC:123/456/78901'", "")), '.');
        let m = invoic_checker::ustg::ustg_14_4_maengel(&r);
        assert!(m.iter().any(|m| m.starts_with("Nr. 2")), "{m:?}");
    }

    /// An amount is read under the interchange's decimal mark and no other
    /// (Allgemeine Festlegungen V6.1d Kap. 2.18): under `,` the `.` amounts of
    /// this invoice are no numbers, and under `.` a `,` amount is none either.
    #[test]
    fn an_amount_is_read_under_the_interchanges_decimal_mark_only() {
        let read = build_rechnung(&segments(INVOIC), '.');
        let brutto = read.gesamtbrutto.as_ref().and_then(|b| b.wert);
        assert!(brutto.is_some(), "{read:#?}");

        let wrong_mark = build_rechnung(&segments(INVOIC), ',');
        assert_eq!(wrong_mark.gesamtbrutto, None);

        let text = brutto.expect("read").to_string();
        let comma = text.replace('.', ",");
        let swapped = INVOIC.replacen(&format!("MOA+77:{text}'"), &format!("MOA+77:{comma}'"), 1);
        assert_ne!(swapped, INVOIC, "MOA+77:{text} in the fixture");
        assert_eq!(build_rechnung(&segments(&swapped), '.').gesamtbrutto, None);
        assert_eq!(
            build_rechnung(&segments(&swapped), ',')
                .gesamtbrutto
                .and_then(|b| b.wert),
            brutto
        );
    }
}

#[cfg(test)]
mod coverage_table_tests {
    /// Every `pub fn …_registry` in this module must appear in the coverage
    /// table, so startup validation cannot silently skip one.
    ///
    /// This is the guard for a gap that was live: `startup.rs` carried a
    /// hand-written list of registries to validate, and twenty registries —
    /// among them both Wertebestellung families, the GPKE EoG workflow, the
    /// WiM Technik-Änderung, and every REMADV/COMDIS resume path — had simply
    /// never been added to it.
    #[test]
    fn every_registry_is_in_the_coverage_table() {
        const SOURCES: &[(&str, &str)] = &[
            ("gabi_gas.rs", include_str!("gabi_gas.rs")),
            ("geli_gas.rs", include_str!("geli_gas.rs")),
            ("gpke.rs", include_str!("gpke.rs")),
            ("mabis.rs", include_str!("mabis.rs")),
            ("wim.rs", include_str!("wim.rs")),
        ];
        let table: std::collections::HashSet<&str> =
            super::coverage().iter().map(|c| c.registry).collect();

        let mut missing: Vec<String> = Vec::new();
        for (file, src) in SOURCES {
            for line in src.lines() {
                let Some(rest) = line.strip_prefix("pub fn ") else {
                    continue;
                };
                let Some((name, _)) = rest.split_once('(') else {
                    continue;
                };
                if name.ends_with("_registry") && !table.contains(name) {
                    missing.push(format!("{file}: {name}"));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "these adapter registries are not in the coverage table and are \
             therefore never validated at startup:\n  {}\n\
             Add each name to the `coverage_table!` invocation in adapters/mod.rs.",
            missing.join("\n  ")
        );
    }

    /// Coverage is meaningless without format versions to cover: an empty
    /// `known_fvs()` makes every registry vacuously complete while no message
    /// would parse at all.
    #[test]
    fn the_known_format_versions_are_not_empty() {
        assert!(
            !super::known_fvs().is_empty(),
            "no BDEW format version is registered in the compiled edi-energy \
             profile registry — every adapter would reject every message"
        );
    }
}

#[cfg(test)]
mod mscons_interval_tests {
    use super::*;

    /// A 13016 Energiemenge whose one value the customer read off the meter.
    ///
    /// `SG10 STS+Z33++Z83` is the Plausibilisierungshinweis „Kundenselbstablesung"
    /// (MSCONS MIG 2.5, S. 38: DE 9015 `Z33` in C601, DE 9013 `Z83` in C556 at
    /// the third element position).
    fn energiemenge(sts: &str) -> edi_energy::messages::mscons::MsconsMessage {
        let raw = format!(
            "UNA:+.? 'UNB+UNOC:3+9900357000004:500+9900357000011:500+260702:0800+1'\
             UNH+1+MSCONS:D:04B:UN:2.5'BGM+7+DOK13016+9'\
             DTM+137:202607020800?+00:303'RFF+Z13:13016'\
             NAD+MS+9900357000004::293'NAD+MR+9900357000011::293'UNS+D'NAD+DP'\
             LOC+172+51238696012'LIN+1'PIA+5+1-1?:1.29.0:SRW'\
             QTY+220:1234.5'DTM+163:202605312200?+00:303'DTM+164:202606302200?+00:303'\
             {sts}UNT+16+1'UNZ+1+1'"
        );
        match edi_energy::parse(raw.as_bytes()).expect("the MSCONS parses") {
            AnyMessage::Mscons(m) => m,
            _ => panic!("an MSCONS"),
        }
    }

    #[test]
    fn a_customer_self_read_is_carried_on_the_interval() {
        let (reads, skipped) = mscons_intervals(&energiemenge("STS+Z33++Z83'"));
        assert_eq!(skipped, 0);
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].plausibilisierung, ["Z83"]);
        assert_eq!(reads[0].herkunft(), Some("KUNDENSELBSTABLESUNG"));
    }

    /// A 13017 Zählerstand the customer read: dated by its `DTM+7`
    /// Nutzungszeitpunkt, not by the `DTM+9` Ablesedatum beside it.
    fn zaehlerstand(dtm: &str) -> edi_energy::messages::mscons::MsconsMessage {
        let raw = format!(
            "UNA:+.? 'UNB+UNOC:3+9900357000004:500+9900357000011:500+260702:0800+1'\
             UNH+1+MSCONS:D:04B:UN:2.5'BGM+7+DOK13017+9'\
             DTM+137:202607020800?+00:303'RFF+Z13:13017'\
             NAD+MS+9900357000004::293'NAD+MR+9900357000011::293'UNS+D'NAD+DP'\
             LOC+172+DE0001234567890123456789012345678'LIN+1'PIA+5+1-1?:1.8.0:SRW'\
             QTY+220:14230.5'{dtm}STS+Z33++Z83'UNT+15+1'UNZ+1+1'"
        );
        match edi_energy::parse(raw.as_bytes()).expect("the MSCONS parses") {
            AnyMessage::Mscons(m) => m,
            _ => panic!("an MSCONS"),
        }
    }

    #[test]
    fn a_zaehlerstand_is_dated_by_its_nutzungszeitpunkt() {
        let msg = zaehlerstand("DTM+9:20260630:102'DTM+7:202606302200?+00:303'");
        let (reads, skipped) = mscons_intervals(&msg);
        assert!(reads.is_empty(), "a Zählerstand is no interval");
        assert_eq!(skipped, 0, "a Zählerstand is not undated");
        let (staende, undated) = mscons_zaehlerstaende(&msg);
        assert_eq!(undated, 0);
        assert_eq!(staende.len(), 1);
        assert_eq!(staende[0].at, "2026-06-30T22:00:00+00:00");
        assert_eq!(staende[0].value, "14230.5");
        assert_eq!(staende[0].obis_code.as_deref(), Some("1-1:1.8.0"));
        assert_eq!(
            staende[0].melo_id.as_deref(),
            Some("DE0001234567890123456789012345678")
        );
        assert_eq!(staende[0].herkunft(), Some("KUNDENSELBSTABLESUNG"));
    }

    /// Without a Nutzungszeitpunkt the value has no instant to be filed at:
    /// the Ablesedatum alone is not one.
    #[test]
    fn a_zaehlerstand_without_a_nutzungszeitpunkt_is_undated() {
        let msg = zaehlerstand("DTM+9:20260630:102'");
        let (staende, undated) = mscons_zaehlerstaende(&msg);
        assert!(staende.is_empty());
        assert_eq!(undated, 1);
        assert_eq!(mscons_intervals(&msg).1, 1);
    }

    /// Another Plausibilisierungshinweis says why a value is plausible, not who
    /// obtained it, and a value without one states no origin at all.
    #[test]
    fn only_z83_names_an_origin() {
        let (reads, _) = mscons_intervals(&energiemenge("STS+Z33++Z84'"));
        assert_eq!(reads[0].plausibilisierung, ["Z84"]);
        assert_eq!(reads[0].herkunft(), None);
        let (reads, _) = mscons_intervals(&energiemenge(""));
        assert!(reads[0].plausibilisierung.is_empty());
        assert_eq!(reads[0].herkunft(), None);
    }
}

#[cfg(test)]
mod invoice_answer_tests {
    use super::*;
    use mako_engine::envelope::Antwortcode;

    fn fv() -> FormatVersion {
        FormatVersion::new("FV2026-04-01")
    }

    /// A Nicht-Zahlungsavis 33002 states its objection in `SG7 AJT` — DE 4465
    /// the code, DE 1082 the EBD (REMADV MIG 2.9e S. 20). The command carries
    /// both as they arrived; a code without its tree names no meaning.
    #[test]
    fn a_nicht_zahlungsavis_hands_its_ajt_to_the_command() {
        let remadv = |ajt: &str| {
            format!(
                "UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+REMADV:D:05A:UN:2.9e'\
BGM+239+NZA-2026-0815'\
DTM+137:202609302200?+00:303'\
RFF+Z13:33002'\
NAD+MS+4012345000023::9'\
NAD+MR+9900357000004::293'\
CUX+2:EUR:11'\
DOC+380+REF001'\
MOA+9:1000'\
DTM+137:202609302200?+00:303'\
{ajt}\
UNS+S'\
MOA+12:0'\
UNT+14+1'\
UNZ+1+1'"
            )
        };
        let read = |wire: String| {
            let msg = edi_energy::parse(wire.as_bytes()).expect("the REMADV parses");
            match invoice_payment_command(&msg as &dyn Any, &fv()).expect("a REMADV command") {
                InvoicCommand::ReceiveRemadv { pid, antworten, .. } => (pid.as_u32(), antworten),
                _ => panic!("expected ReceiveRemadv"),
            }
        };
        assert_eq!(
            read(remadv("AJT+A02+E_0406'")),
            (33002, vec![Antwortcode::new("A02", Some("E_0406"))])
        );
        assert_eq!(
            read(remadv("AJT+A02+E_0406'AJT+A70+E_0406'")).1,
            vec![
                Antwortcode::new("A02", Some("E_0406")),
                Antwortcode::new("A70", Some("E_0406")),
            ],
            "every AJT, in message order"
        );
        assert_eq!(
            read(remadv("AJT+A02'")).1,
            vec![Antwortcode::new("A02", None::<String>)],
            "a code that names no list stays a code without one"
        );
    }

    /// The issuer's COMDIS 29001 states why its invoice stands in `SG3 AJT`
    /// (COMDIS MIG 1.0g S. 16–17).
    #[test]
    fn a_comdis_hands_its_ajt_to_the_command() {
        let wire = "UNB+UNOC:3+4012345000023:14+9900357000004:500+261001:0700+1'\
UNH+1+COMDIS:D:17A:UN:1.0g'\
BGM+739+ABL-2026-0815'\
RFF+Z13:29001'\
DTM+137:202610010000?+00:303'\
NAD+MS+4012345000023::9'\
CTA+IC+:Mustermann'\
COM+info@example.de:EM'\
NAD+MR+9900357000004::293'\
DOC+380+REF001'\
AJT+Z58+S_0109'\
FTX+ACB+++Text'\
UNT+12+1'\
UNZ+1+1'";
        let msg = edi_energy::parse(wire.as_bytes()).expect("the COMDIS parses");
        let InvoicCommand::ReceiveComdis { antwort, .. } =
            invoice_correctness_command(&msg as &dyn Any, &fv()).expect("a COMDIS command")
        else {
            panic!("expected ReceiveComdis");
        };
        assert_eq!(antwort, Some(Antwortcode::new("Z58", Some("S_0109"))));
    }
}

#[cfg(test)]
mod dtm_codec_tests {
    use super::*;

    /// One codec for every `DTM` read: a `303` names its instant with its
    /// zone, and one without the zone is refused rather than read as UTC.
    #[test]
    fn a_303_without_its_zone_is_refused_not_read_as_utc() {
        let at = parse_dtm_datetime("202610010000+02", Some("303")).expect("a 303 instant");
        assert_eq!(at, time::macros::datetime!(2026-09-30 22:00 UTC));
        assert_eq!(parse_dtm_datetime("202610010000", Some("303")), None);
        assert_eq!(dtm303_to_rfc3339("202610010000", Some("303")), None);
        assert_eq!(
            dtm303_to_rfc3339("202610010000+02", Some("303")).as_deref(),
            Some("2026-10-01T00:00:00+02:00")
        );
    }

    /// A format that names no instant yields nothing — `203` has no zone.
    #[test]
    fn a_format_without_an_instant_reads_as_absent() {
        assert_eq!(parse_dtm_datetime("202610010000", Some("203")), None);
        assert_eq!(parse_dtm_datetime("202610", Some("610")), None);
        assert_eq!(
            parse_dtm_datetime("20261001", Some("102")),
            Some(time::macros::datetime!(2026-10-01 00:00 UTC))
        );
        assert_eq!(parse_dtm_datetime("20261001", None), None);
    }
}

/// Digest the message content independently of transport and delivery references.
pub(super) fn message_content_digest(
    release: &str,
    segments: &[edifact::Segment],
) -> Result<String, EngineError> {
    use sha2::{Digest as _, Sha256};
    let mut digest = Sha256::new();
    digest.update(release.as_bytes());
    digest.update([0]);
    let segments = segments
        .iter()
        .filter(|s| !matches!(s.tag.as_ref(), "UNA" | "UNB" | "UNH" | "UNT" | "UNZ"));
    digest.update(
        edifact::segments_to_bytes(segments)
            .map_err(|error| EngineError::Deserialization(error.to_string()))?,
    );
    Ok(hex::encode(digest.finalize()))
}
