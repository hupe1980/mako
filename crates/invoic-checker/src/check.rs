//! INVOIC plausibility check engine — operates on BO4E [`Rechnung`].
//!
//! [`InvoicCheckEngine::check`] runs a multi-stage pipeline of automated
//! plausibility checks against a [`rubo4e::current::Rechnung`] and returns a
//! [`CheckReport`] that drives the REMADV / dispute workflow in `invoicd`.
//!
//! # Check stages
//!
//! Eight stages plus one PID-specific one, in this order. The order matters twice: the currency check
//! runs before the arithmetic that would otherwise compare a CHF amount against
//! a EUR one, and the tariff check runs last because it is the only stage that
//! reaches outside the document.
//!
//! | # | Stage | Finding kind | Outcome |
//! |---|---|---|---|
//! | 1 | Storno reference | [`FindingKind::StorniertWithoutReference`] | `Dispute` |
//! | 2 | Period validity | [`FindingKind::PeriodInvalid`] | `Dispute` |
//! | 3 | Zahlungsziel | [`FindingKind::ZahlungszielInvalid`] · [`FindingKind::ZahlungszielUnterschritten`] · [`FindingKind::ZahlungszielUeberschritten`] · [`FindingKind::ZahlungszielExceeded`] | `Dispute` · `Dispute` · `Dispute` · `Warn` |
//! | 3a | WiM 31003 send window | [`FindingKind::RechnungZuSpaet`] · [`FindingKind::DienstleistungsfristUngeklaert`] | `Warn` |
//! | 4 | Currency agreement | [`FindingKind::WaehrungMismatch`] | `Dispute` |
//! | 5 | Position arithmetic | [`FindingKind::ArithmeticError`] | `Dispute` |
//! | 6 | Document total | [`FindingKind::TotalMismatch`] | `Warn` |
//! | 7 | Umsatzsteuer | [`FindingKind::SteuerMissing`] · [`FindingKind::SteuerMismatch`] · [`FindingKind::ReverseChargeStatesTax`] | `Dispute` |
//! | 8 | Tariff / Angebot | [`FindingKind::TariffDeviation`] · [`FindingKind::TariffNotFound`] · [`FindingKind::AngebotDeviation`] · [`FindingKind::AngebotPositionUnknown`] | `Warn` or `Dispute` |
//!
//! Stage 8 is skipped for a Stornorechnung, which carries negated original
//! amounts rather than tariff positions. Stage 3's operator ceiling runs only
//! when the operator sets `CheckConfig::max_zahlungsziel_days`; its published
//! floor and its published Rückerstattung ceiling always run where they apply.
//!
//! # Outcome escalation
//!
//! The overall [`CheckOutcome`] is the highest-severity outcome across all
//! findings.  A single `Dispute`-severity finding escalates the whole invoice
//! to `Dispute`.  Warn-only findings produce `Warn`.  A clean invoice is `Ok`.
//!
//! # Architecture
//!
//! This module has **zero dependency on `edifact`**.  It operates solely on
//! [`rubo4e::current::Rechnung`] — the industry-standard BO4E domain model.
//! EDIFACT → BO4E translation is the responsibility of the `makod` transport
//! adapter (anti-corruption layer).
//!
//! # Example
//!
//! ```rust
//! use invoic_checker::check::{CheckConfig, CheckOutcome, FindingKind, InvoicCheckEngine};
//! use invoic_checker::tariff::InMemoryPreisblattStore;
//! use rubo4e::current::Rechnung;
//!
//! // A default `Rechnung` states no Umsatzsteuer, and §14 Abs. 4 Nr. 8 UStG
//! // makes the rate and the amount mandatory content — so it is disputed
//! // before any tariff question arises. An invoice the recipient cannot deduct
//! // is one the recipient does not pay.
//! let report = InvoicCheckEngine::check(
//!     31001,
//!     "9900357000004",
//!     &Rechnung::default(),
//!     &InMemoryPreisblattStore::new(),
//!     time::macros::date!(2026 - 04 - 01), // Eingangsdatum
//!     &CheckConfig::default(),
//! );
//! assert_eq!(report.outcome, CheckOutcome::Dispute);
//! assert!(report.findings.iter().any(|f| f.kind == FindingKind::SteuerMissing));
//! ```

use rubo4e::convenience::{BetragExt, MengeExt, PreisExt};
use rubo4e::current::{BdewArtikelnummer, Rechnung, Rechnungsposition};

use crate::{
    amount::{EuroAmount, WithinTolerance as _, euro_from_decimal, reduce_product},
    tariff::PreisblattStore,
};

// ── EmpfaengerSparte ──────────────────────────────────────────────────────────

/// The Sparte of the invoice's recipient — INVOIC AHB 1.0b `[492]` „Wenn
/// MP-ID in NAD+MR (Nachrichtenempfänger) aus Sparte Strom" and `[493]` the
/// same for Gas.
///
/// A fact of the one invoice, which only the caller can know: the BO4E
/// `Rechnung` does not carry it. Unknown, the rows the AHB conditions on
/// `[493]` are not applied — see [`CheckConfig::empfaenger_sparte`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EmpfaengerSparte {
    /// `[492]` — the recipient's MP-ID is a Strom one.
    Strom,
    /// `[493]` — the recipient's MP-ID is a Gas one.
    Gas,
}

// ── CheckConfig ───────────────────────────────────────────────────────────────

/// Configuration for [`InvoicCheckEngine::check`].
#[derive(Debug, Clone)]
pub struct CheckConfig {
    /// Tolerance for arithmetic checks (line quantity × unit price vs. line net),
    /// expressed in parts-per-million (ppm). Unsigned — zero means strict equality.
    ///
    /// Default: `10_000` ppm = 1 %. Increase for rough invoice types (e.g. MMM
    /// settlement that uses SLP approximations).
    pub arithmetic_tolerance_ppm: u32,

    /// Tolerance for the cross-check between sum of line nets and total net.
    ///
    /// Default: `10_000` ppm = 1 %.
    pub total_tolerance_ppm: u32,

    /// Tolerance for tariff deviation findings.
    ///
    /// Default: `20_000` ppm = 2 %.
    pub tariff_tolerance_ppm: u32,

    /// When `true`, a missing tariff entry for the sender GLN produces a
    /// `Dispute`-severity finding.  When `false` (default), it produces `Warn`.
    ///
    /// Set to `true` once the tariff store is fully seeded and the LF has
    /// received PRICAT 27003 from all active NB counterparties.
    pub require_tariff: bool,

    /// The longest payment term (Zahlungsziel) the operator accepts, in
    /// calendar days from the invoice date (`rechnungsdatum`) to the due date
    /// (`faelligkeitsdatum`, `SG8 DTM+265`). A longer one is a `Warn`.
    ///
    /// An operator's own reading, not a published rule: the Festlegungen set a
    /// **floor** on the Zahlungsziel — 10 Werktage after receipt, which stage 3
    /// enforces whatever this says — and no ceiling for an invoice the
    /// recipient pays. `None` (the default) checks no ceiling.
    pub max_zahlungsziel_days: Option<u16>,

    /// The Sparte of **this invoice's** recipient, where the caller knows it.
    ///
    /// Not an operator reading: a per-invoice fact the caller sets before each
    /// check. INVOIC AHB 1.0b states the `[24]` floor and the `[25]` ceiling
    /// of 31001–31003 only `[493]`, for a Gas recipient (S. 16), so with
    /// `None` (the default) those rows are not applied; every row that holds
    /// in both Sparten is.
    pub empfaenger_sparte: Option<EmpfaengerSparte>,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            arithmetic_tolerance_ppm: 10_000,
            total_tolerance_ppm: 10_000,
            tariff_tolerance_ppm: 20_000,
            require_tariff: false,
            max_zahlungsziel_days: None,
            empfaenger_sparte: None,
        }
    }
}

// ── CheckOutcome ──────────────────────────────────────────────────────────────

/// Overall outcome of an automated INVOIC check.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum CheckOutcome {
    /// All checks passed.  Safe to auto-dispatch REMADV 33001.
    Ok,
    /// Non-blocking issues found.  Route to operator for review before payment.
    Warn,
    /// Blocking issues found.  Open dispute process; do NOT auto-pay.
    Dispute,
}

// ── FindingKind ───────────────────────────────────────────────────────────────

/// Structured category of a check finding.
///
/// Each variant maps to a specific regulatory dispute reason that can be cited
/// in a REMADV or COMDIS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FindingKind {
    /// DTM+137 is later than the original German receipt date (GS_002 Z43).
    InvoiceDateAfterReceipt,
    /// A billing period is invalid (start ≥ end, or missing a boundary).
    PeriodInvalid,
    /// Line item `quantity × unit_price` does not match `gesamtpreis` (BO4E v202607).
    ArithmeticError,
    /// Sum of line net amounts does not match the message-level `gesamtnetto`.
    TotalMismatch,
    /// INVOIC unit price deviates from the PRICAT-published tariff.
    TariffDeviation,
    /// No PRICAT tariff exists in the store for this sender GLN.
    TariffNotFound,
    /// The cancellation omits its original invoice reference.
    ///
    /// INVOIC AHB 1.0b Kap. 3.1.2 (Stornorechnung 31004, S. 29): `SG1 RFF+OI`,
    /// the Ursprungsrechnungsnummer, is Muss and carries the `BGM` DE1004 of the
    /// invoice being reversed, so the receiver can reconcile the two.
    StorniertWithoutReference,
    /// `faelligkeitsdatum` (DTM+265) lies further out than the operator's
    /// [`CheckConfig::max_zahlungsziel_days`].
    ///
    /// An operator setting, not a published rule — see that field.
    ZahlungszielExceeded,
    /// `faelligkeitsdatum` (DTM+265) lies fewer than
    /// [`mako_fristen::vorlauf::ZAHLUNGSZIEL_MINDEST_WT`] Werktage after the
    /// invoice was received.
    ///
    /// Basis: „Das Zahlungsziel darf 10 WT nach Empfang der Rechnung nicht
    /// unterschreiten" — GPKE Teil 2 Kap. 3.3.2 Nr. 1 (S. 90), stated the same
    /// way for the MSB- and WiM-Rechnungen and in GeLi Gas 3.0 Kap. 4.5; see
    /// the constant for every Fundstelle. `E_0406` Prüfschritt 31 answers it
    /// with `A10` „Das Zahlungsziel ist unterschritten".
    ///
    /// Also raised for INVOIC AHB 1.0b `[24]` „Wert muss mindestens 10 WT nach
    /// Wert aus DTM+137 DE2380 liegen", which counts from the Rechnungsdatum —
    /// see [`InvoicCheckEngine::AHB_MINDESTFRIST_PIDS`] and
    /// [`InvoicCheckEngine::AHB_MINDESTFRIST_GAS_PIDS`].
    ZahlungszielUnterschritten,
    /// `faelligkeitsdatum` (DTM+265) lies more than
    /// [`mako_fristen::vorlauf::RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT`]
    /// Werktage after the Rechnungsdatum, where a ceiling is published.
    ///
    /// Basis: INVOIC AHB 1.0b `SG8 DTM+265` Bedingung `[25]` „Wert darf maximal
    /// 10 WT nach Wert aus DTM+137 DE2380 liegen" (S. 16, S. 39), and `E_0406`
    /// Prüfschritt 34 (EBD 4.3 Kap. 6.10.1, S. 108), which answers it with
    /// `A11` „Das Zahlungsziel ist überschritten." — see
    /// [`InvoicCheckEngine::RUECKERSTATTUNG_HOECHSTFRIST_PIDS`] for where.
    ZahlungszielUeberschritten,
    /// `faelligkeitsdatum` (DTM+265) is in the past or before `rechnungsdatum`.
    ZahlungszielInvalid,
    /// The original receipt exceeds the applicable 31003 transmission deadline.
    RechnungZuSpaet,
    /// The sector, service trigger or representable deadline is missing for 31003.
    DienstleistungsfristUngeklaert,
    /// The invoice states no Umsatzsteuer at all.
    ///
    /// §14 Abs. 4 Nr. 8 UStG requires the rate and the tax amount, or a note
    /// saying why neither is stated. An invoice carrying only a net figure gives
    /// its recipient no Vorsteuerabzug — which is the receiving LF's money.
    SteuerMissing,
    /// `gesamtbrutto` does not equal `gesamtnetto + gesamtsteuer`.
    SteuerMismatch,
    /// The document's monetary fields do not agree on a currency.
    ///
    /// Every amount in this crate is an [`EuroAmount`], because a German MaKo
    /// invoice is denominated in EUR — which means a `Betrag` carrying
    /// `waehrung: CHF` is read *as if it were EUR* and every later comparison
    /// silently comes out right. This is the check that stops that, and it runs
    /// before the arithmetic for exactly that reason.
    WaehrungMismatch,
    /// A reverse-charge invoice (`RCV`) nonetheless states a tax amount.
    ///
    /// Tax shown on a §13b invoice is owed under §14c Abs. 1 UStG and is still
    /// not deductible, because the recipient owes it too.
    ReverseChargeStatesTax,
    /// An INVOIC 31009 position's unit price deviates from the price the MSB
    /// **offered** and the ESA accepted (QUOTES 15003 `SG31 PRI+CAL`).
    ///
    /// Distinct from [`Self::TariffDeviation`], which compares against a
    /// *published* Preisblatt. An ESA has none: there is no price sheet for
    /// Kapitel-4.6 Messprodukte, and §35 MsbG leaves the Entgelt for a
    /// Zusatzleistung to be agreed per request. The Angebot **is** the price
    /// agreement, which is why UC 4.1.1 has the ESA asking for „die
    /// Übermittlung von Werten und die damit verbundenen Kosten" and why the
    /// offer carries a Bindungsfrist at all.
    AngebotDeviation,
    /// An INVOIC 31009 position names an Artikel-ID the accepted Angebot never
    /// priced.
    ///
    /// The offer prices one to three Artikel-IDs per `SG27 LIN` (QUOTES AHB
    /// 1.1a condition `[2042]`); a fourth on the invoice is a charge the ESA
    /// never agreed to.
    AngebotPositionUnknown,
}

// ── Finding ───────────────────────────────────────────────────────────────────

/// A single finding from the check engine.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    /// Category of this finding.
    pub kind: FindingKind,
    /// Whether this finding alone escalates the outcome to `Dispute` (vs. `Warn`).
    pub is_dispute: bool,
    /// Human-readable description.
    pub message: String,
    /// Line item `positionsnummer` this finding applies to.  `None` for
    /// message-level findings (e.g. total mismatch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_number: Option<u32>,
    /// Expected amount (for numeric comparisons).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<EuroAmount>,
    /// Actual amount from the INVOIC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<EuroAmount>,
    /// Deviation as a percentage of expected (positive = overbilling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation_pct: Option<f64>,
}

impl Finding {
    fn dispute(
        kind: FindingKind,
        message: impl Into<String>,
        line_number: Option<u32>,
        expected: Option<EuroAmount>,
        actual: Option<EuroAmount>,
    ) -> Self {
        let deviation_pct = deviation(expected, actual);
        Self {
            kind,
            is_dispute: true,
            message: message.into(),
            line_number,
            expected,
            actual,
            deviation_pct,
        }
    }

    fn warn(
        kind: FindingKind,
        message: impl Into<String>,
        line_number: Option<u32>,
        expected: Option<EuroAmount>,
        actual: Option<EuroAmount>,
    ) -> Self {
        let deviation_pct = deviation(expected, actual);
        Self {
            kind,
            is_dispute: false,
            message: message.into(),
            line_number,
            expected,
            actual,
            deviation_pct,
        }
    }
}

/// The signed deviation of `actual` from `expected`, in percent.
///
/// A diagnostic figure for the finding message, never an input to a comparison —
/// which is why `f64` is admissible here and nowhere else in this crate.
///
/// The difference is taken in `i128`: two independently valid `Amount<5>` values
/// can sit at opposite ends of the `i64` range, and their difference does not
/// fit in one.
fn deviation(expected: Option<EuroAmount>, actual: Option<EuroAmount>) -> Option<f64> {
    match (expected, actual) {
        (Some(exp), Some(act)) if exp.to_raw() != 0 => {
            let diff = i128::from(act.to_raw()) - i128::from(exp.to_raw());
            Some(diff as f64 / i128::from(exp.to_raw()).unsigned_abs() as f64 * 100.0)
        }
        _ => None,
    }
}

// ── CheckReport ───────────────────────────────────────────────────────────────

/// Full report from [`InvoicCheckEngine::check`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CheckReport {
    /// Overall outcome — highest severity across all findings.
    pub outcome: CheckOutcome,
    /// Ordered list of findings (empty when `outcome == Ok`).
    pub findings: Vec<Finding>,
    /// BDEW Prüfidentifikator from the checked INVOIC.
    pub pid: u32,
    /// Total net amount as stated in `Rechnung.gesamtnetto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_invoic: Option<EuroAmount>,
    /// Total net amount as re-computed by summing `Rechnungsposition.gesamtpreis` (BO4E v202607).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_computed: Option<EuroAmount>,
    /// Number of `Rechnungsposition` entries checked.
    pub line_items_checked: usize,
}

impl CheckReport {
    /// Assemble a report from the findings a check pipeline produced.
    ///
    /// The outcome is the **highest severity** across the findings: one dispute
    /// makes the whole report a dispute, any finding at all makes it at least a
    /// warning, none makes it `Ok`. That rule, the invoice's own stated total
    /// and the line count were open-coded once per pipeline — three copies of
    /// the same four lines, in the one place where a divergence would silently
    /// change whether an invoice is auto-paid.
    #[must_use]
    pub fn from_findings(
        pid: u32,
        rechnung: &Rechnung,
        findings: Vec<Finding>,
        computed_total: Option<EuroAmount>,
    ) -> Self {
        let outcome = findings
            .iter()
            .map(|f| {
                if f.is_dispute {
                    CheckOutcome::Dispute
                } else {
                    CheckOutcome::Warn
                }
            })
            .max()
            .unwrap_or(CheckOutcome::Ok);

        Self {
            outcome,
            findings,
            pid,
            total_net_invoic: rechnung
                .gesamtnetto
                .wert_decimal()
                .and_then(euro_from_decimal),
            total_net_computed: computed_total,
            line_items_checked: rechnung.rechnungspositionen.iter().flatten().count(),
        }
    }

    /// `true` when the invoice passed all checks without findings.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.outcome == CheckOutcome::Ok
    }

    /// `true` when at least one finding escalates to `Dispute`.
    #[must_use]
    pub fn has_dispute(&self) -> bool {
        self.outcome == CheckOutcome::Dispute
    }
}

// ── InvoicCheckEngine ─────────────────────────────────────────────────────────

/// Return `true` when `rechnung` is a Stornorechnung (cancellation invoice).
///
/// PID 31004 identifies a Stornorechnung even when the optional BO4E flag is absent.
/// When true, the tariff check (stage 8) must be skipped — cancellations
/// do not carry original tariff positions, they carry negated amounts.
///
/// The presence of `original_rechnungsnummer` is checked separately by
/// `InvoicCheckEngine::check` (finding kind `StorniertWithoutReference`).
///
/// # Example
///
/// ```rust
/// use invoic_checker::check::is_cancellation;
/// use rubo4e::current::Rechnung;
/// let mut r = Rechnung::default();
/// r.ist_storno = Some(true);
/// assert!(is_cancellation(31001, &r));
/// ```
#[must_use]
pub fn is_cancellation(pid: u32, rechnung: &Rechnung) -> bool {
    pid == 31004 || rechnung.ist_storno == Some(true)
}

impl FindingKind {
    /// What the finding is called in German, for a person reading a dispute.
    ///
    /// One table, exhaustive over the variants, so a new kind cannot reach a
    /// screen under its Rust name. The variant name stays the identifier —
    /// what `get_check_result` and a proposal cite.
    #[must_use]
    pub const fn bezeichnung(self) -> &'static str {
        match self {
            Self::PeriodInvalid => "Abrechnungszeitraum ungültig",
            Self::InvoiceDateAfterReceipt => "Rechnungsdatum nach Rechnungseingang",
            Self::ArithmeticError => "Rechenfehler in einer Position",
            Self::TotalMismatch => "Summe der Positionen weicht ab",
            Self::TariffDeviation => "Preis weicht vom Preisblatt ab",
            Self::TariffNotFound => "Kein Preisblatt für den Zeitraum",
            Self::StorniertWithoutReference => "Storno ohne Bezug auf die Ursprungsrechnung",
            Self::ZahlungszielExceeded => "Zahlungsziel zu lang",
            Self::ZahlungszielInvalid => "Zahlungsziel ungültig",
            Self::ZahlungszielUnterschritten => "Zahlungsziel unterschritten",
            Self::ZahlungszielUeberschritten => "Zahlungsziel der Rückerstattung überschritten",
            Self::RechnungZuSpaet => "Rechnung zu spät eingegangen",
            Self::DienstleistungsfristUngeklaert => "Übermittlungsfrist ungeklärt",
            Self::SteuerMissing => "Umsatzsteuer fehlt",
            Self::SteuerMismatch => "Brutto ist nicht Netto plus Steuer",
            Self::WaehrungMismatch => "Währungen passen nicht zusammen",
            Self::ReverseChargeStatesTax => "Steuer trotz Steuerschuldnerschaft des Empfängers",
            Self::AngebotDeviation => "Preis weicht vom Angebot ab",
            Self::AngebotPositionUnknown => "Position nicht im Angebot",
        }
    }

    /// Whether a `Warn` of this kind gets more serious as the invoice gets
    /// larger.
    ///
    /// A recipient escalates warnings above a money threshold because the
    /// amount at stake justifies a human looking at the *arithmetic*. That
    /// reasoning does not reach a finding about a **procedural** window: a late
    /// invoice is no more or less late for being a large one, and the sender —
    /// not the recipient — is who the window binds.
    ///
    /// It matters concretely. Escalating [`Self::RechnungZuSpaet`] would turn a
    /// correct invoice into a refusal, and the REMADV would have to carry a
    /// code; no tree publishes one for lateness, so it would go out as the
    /// Summenebene catch-all `A99` — refusing a document for a reason the
    /// answer cannot state.
    #[must_use]
    pub const fn escalates_with_value(self) -> bool {
        !matches!(
            self,
            Self::RechnungZuSpaet | Self::DienstleistungsfristUngeklaert
        )
    }
}

/// Stateless INVOIC plausibility check engine.
///
/// All logic is in [`InvoicCheckEngine::check`], which is a pure function over
/// a [`rubo4e::current::Rechnung`].  No state is held between calls.
pub struct InvoicCheckEngine;

impl InvoicCheckEngine {
    /// Run all plausibility checks and return a [`CheckReport`].
    ///
    /// # Arguments
    ///
    /// - `pid` — BDEW Prüfidentifikator (31001–31011) from `InvoicData`.
    /// - `sender_mp_id` — verified sender GLN from `InvoicData.sender`
    ///   (identity-checked at transport layer; used for tariff lookups).
    /// - `rechnung` — BO4E invoice object stored in the event.
    /// - `tariff_store` — tariff database seeded from PRICAT 27003.
    /// - `eingangsdatum` — the day the invoice was received, which the
    ///   10-Werktage floor on its Zahlungsziel counts from. An issuer checking
    ///   its own draft passes the earliest day the recipient can have it.
    /// - `config` — tolerance and policy configuration.
    #[must_use]
    pub fn check(
        pid: u32,
        sender_mp_id: &str,
        rechnung: &Rechnung,
        preisblatt_store: &dyn PreisblattStore,
        eingangsdatum: time::Date,
        config: &CheckConfig,
    ) -> CheckReport {
        let mut findings: Vec<Finding> = Vec::new();
        let storno = is_cancellation(pid, rechnung);
        let computed_total =
            Self::document_stages(pid, rechnung, eingangsdatum, config, &mut findings);

        // ── Stage 8: Tariff check (PRICAT vs INVOIC unit price) ───────────────
        // Skipped for Stornorechnungen: they carry negated original amounts,
        // not tariff positions. Skipping prevents false TariffDeviation disputes.
        if !storno {
            Self::check_tariffs(
                rechnung,
                sender_mp_id,
                preisblatt_store,
                config,
                &mut findings,
            );
        }

        CheckReport::from_findings(pid, rechnung, findings, computed_total)
    }

    /// Stages 1–7: what the document states about itself, before any price
    /// basis is consulted.
    ///
    /// Every entry point that checks a whole invoice — [`check`](Self::check),
    /// [`check_msb_rechnung_with_aufabschlaege`](Self::check_msb_rechnung_with_aufabschlaege)
    /// and [`check_esa_rechnung`](Self::check_esa_rechnung) — runs exactly
    /// these, so which door an invoice comes through decides only its price
    /// basis. An entry point restating its own subset is how a stage goes
    /// missing on one door while the others keep it.
    fn document_stages(
        pid: u32,
        rechnung: &Rechnung,
        eingangsdatum: time::Date,
        config: &CheckConfig,
        findings: &mut Vec<Finding>,
    ) -> Option<EuroAmount> {
        // ── Stage 1: Stornierung reference check ──────────────────────────────
        // Source: INVOIC AHB 1.0b Kap. 3.1.2, S. 29 — `SG1 RFF+OI` is Muss on 31004.
        if is_cancellation(pid, rechnung)
            && rechnung
                .original_rechnungsnummer
                .as_deref()
                .is_none_or(|reference| reference.trim().is_empty())
        {
            findings.push(Finding::dispute(
                FindingKind::StorniertWithoutReference,
                "Die Stornorechnung nennt die Nummer der stornierten Rechnung nicht.",
                None,
                None,
                None,
            ));
        }

        // ── Stage 2: Period validity ──────────────────────────────────────────
        Self::check_periods(rechnung, findings);

        // ── Stage 3: Zahlungsziel check ───────────────────────────────────────
        // DTM+265 (faelligkeitsdatum): not before the invoice date, not under
        // the 10-Werktage floor after receipt, not over the 10-Werktage
        // ceiling after the Rechnungsdatum where one is published, and — only
        // where the operator set one — not beyond its own ceiling.
        Self::check_zahlungsziel(pid, rechnung, eingangsdatum, config, findings);

        // ── Stage 3a: the WiM 31003 send window ───────────────────────────────
        Self::check_wim_dienstleistung_frist(
            pid,
            rechnung,
            eingangsdatum,
            config.empfaenger_sparte,
            findings,
        );

        // ── Stage 4: Currency agreement ───────────────────────────────────────
        // Before the arithmetic, which would otherwise read a CHF `Betrag` as
        // if it were EUR and find every later comparison consistent.
        Self::check_waehrung(rechnung, findings);

        // ── Stage 5: Arithmetic (qty × unit_price ≈ gesamtpreis) ──────────────
        Self::check_arithmetic(rechnung, config, findings);

        // ── Stage 6: Total consistency (Σ gesamtpreis ≈ gesamtnetto) ──────────
        let computed_total = Self::check_total(rechnung, config, findings);

        // ── Stage 7: The Umsatzsteuer block ───────────────────────────────────
        Self::check_steuer(rechnung, config, findings);

        computed_total
    }

    // ── Stage implementations ──────────────────────────────────────────────────

    /// Stage 3: Validate `faelligkeitsdatum` (Zahlungsziel / DTM+265).
    ///
    /// Checks:
    /// - If `faelligkeitsdatum < rechnungsdatum`: invalid (past due before issued).
    ///   Produces a `Dispute` finding (`ZahlungszielInvalid`).
    /// - If `faelligkeitsdatum` lies fewer than
    ///   [`mako_fristen::vorlauf::ZAHLUNGSZIEL_MINDEST_WT`] Werktage after
    ///   `eingangsdatum`: the published floor is broken. Produces a `Dispute`
    ///   finding (`ZahlungszielUnterschritten`) — see [`Self::ZAHLUNGSZIEL_MINDEST_PIDS`]
    ///   for where it applies.
    /// - If `faelligkeitsdatum` lies more than
    ///   [`mako_fristen::vorlauf::RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT`]
    ///   Werktage after `rechnungsdatum` where a ceiling is published: produces
    ///   a `Dispute` finding (`ZahlungszielUeberschritten`) — see
    ///   [`Self::RUECKERSTATTUNG_HOECHSTFRIST_PIDS`].
    /// - If `faelligkeitsdatum - rechnungsdatum > max_zahlungsziel_days`, and
    ///   the operator set that ceiling: produces a `Warn` finding
    ///   (`ZahlungszielExceeded`).
    ///
    /// # Compared as calendar dates, not timestamps
    ///
    /// BO4E types both fields `format: date-time`, but a Zahlungsziel is a
    /// term in *days*. Senders pin the timestamp to midnight in their own
    /// offset, so subtracting two `OffsetDateTime`s measures the offsets as well
    /// as the days: an invoice issued `2026-07-01T00:00+02:00` and due
    /// `2026-07-31T00:00Z` is 30 calendar days but 30 days *plus two hours*,
    /// and one issued at `23:00Z` reads as 29. `rechnungsdatum_date()` and
    /// `faelligkeitsdatum_date()` take the date in the offset the payload
    /// carries, which is the comparison the rule is about.
    fn check_zahlungsziel(
        pid: u32,
        rechnung: &Rechnung,
        eingangsdatum: time::Date,
        config: &CheckConfig,
        findings: &mut Vec<Finding>,
    ) {
        let Some(faellig) = rechnung.faelligkeitsdatum_date() else {
            return; // DTM+265 absent — not required on all PID types
        };
        let sparte = config.empfaenger_sparte;
        let rechnungs_datum = rechnung.rechnungsdatum_date();
        Self::check_zahlungsziel_mindestfrist(
            pid,
            rechnung,
            faellig,
            eingangsdatum,
            rechnungs_datum,
            sparte,
            findings,
        );
        let Some(rechnungs_datum) = rechnungs_datum else {
            return; // Cannot compute term without invoice date
        };

        if faellig < rechnungs_datum {
            findings.push(Finding::dispute(
                FindingKind::ZahlungszielInvalid,
                format!(
                    "Das Zahlungsziel {} liegt vor dem Rechnungsdatum {}.",
                    datum(faellig),
                    datum(rechnungs_datum),
                ),
                None,
                None,
                None,
            ));
            return;
        }
        Self::check_zahlungsziel_hoechstfrist(
            pid,
            rechnung,
            faellig,
            rechnungs_datum,
            sparte,
            findings,
        );

        let Some(max) = config.max_zahlungsziel_days.map(i64::from) else {
            return;
        };
        let days = (faellig - rechnungs_datum).whole_days();
        if days > max {
            findings.push(Finding {
                kind: FindingKind::ZahlungszielExceeded,
                is_dispute: false, // Warn, not Dispute — give the NB a chance to correct
                message: format!(
                    "Das Zahlungsziel beträgt {days} Tage (Rechnungsdatum {}, fällig {}), \
                     zulässig sind höchstens {max} Tage.",
                    datum(rechnungs_datum),
                    datum(faellig),
                ),
                line_number: None,
                expected: None,
                actual: None,
                deviation_pct: Some(days as f64 - max as f64),
            });
        }
    }

    /// The Prüfidentifikatoren whose Zahlungsziel may not fall short of
    /// [`mako_fristen::vorlauf::ZAHLUNGSZIEL_MINDEST_WT`] Werktage after receipt.
    ///
    /// | PID | Rechnung | Fundstelle |
    /// |---|---|---|
    /// | 31001, 31002 | Abschlags-, Netznutzungsrechnung | GPKE Teil 2 Kap. 3.3.2 Nr. 1 (S. 90); GeLi Gas 3.0 Kap. 4.5 (S. 14) |
    /// | 31003 | WiM-Rechnung | WiM Teil 1 Kap. 3.7.2 Nr. 1 |
    /// | 31009 | MSB-Rechnung | GPKE Teil 3 Kap. 3.5.2 / 3.5.3 Nr. 1, WiM Teil 1 Kap. 3.6.3.8.2 / 6.2 Nr. 1, WiM Teil 2 Kap. 4.5.2 Nr. 1 |
    ///
    /// The MMM-, Storno-, Kapazitäts- and sonstige Rechnungen are not in it:
    /// none of the process descriptions above states this floor for them. The
    /// MMM-Rechnungen carry the AHB's own floor instead, counted from the
    /// Rechnungsdatum — [`Self::AHB_MINDESTFRIST_PIDS`].
    pub const ZAHLUNGSZIEL_MINDEST_PIDS: [u32; 4] = [31_001, 31_002, 31_003, 31_009];

    /// The Prüfidentifikatoren INVOIC AHB 1.0b holds to `[24]` „Wert muss
    /// mindestens 10 WT nach Wert aus DTM+137 DE2380 liegen" in either Sparte
    /// (S. 39): 31005 (MMM-Rechnung) under `[20]`, a fälliger Betrag ≥ 0, and
    /// 31007 (Aggreg. MMM-Rechnung) unconditionally.
    pub const AHB_MINDESTFRIST_PIDS: [u32; 2] = [31_005, 31_007];

    /// The Prüfidentifikatoren INVOIC AHB 1.0b holds to `[24]` only for a Gas
    /// recipient: 31001–31003 under `[493] ∧ [20]` (S. 16). Applied only when
    /// [`CheckConfig::empfaenger_sparte`] says Gas.
    pub const AHB_MINDESTFRIST_GAS_PIDS: [u32; 3] = [31_001, 31_002, 31_003];

    /// Whether INVOIC AHB 1.0b `[24]` — the floor counted from the
    /// Rechnungsdatum — applies to an invoice of `pid`.
    #[must_use]
    pub fn ahb_mindestfrist_gilt(
        pid: u32,
        sparte: Option<EmpfaengerSparte>,
        nicht_negativ: bool,
    ) -> bool {
        pid == 31_007
            || (nicht_negativ
                && (pid == 31_005
                    || (sparte == Some(EmpfaengerSparte::Gas)
                        && Self::AHB_MINDESTFRIST_GAS_PIDS.contains(&pid))))
    }

    /// The floor half of stage 3 — two published floors, one finding.
    ///
    /// - „Das Zahlungsziel darf 10 WT nach Empfang der Rechnung nicht
    ///   unterschreiten" binds the sender of an invoice the recipient
    ///   **pays**, counted from the **receipt**
    ///   ([`Self::ZAHLUNGSZIEL_MINDEST_PIDS`]). A Rückerstattung — a negative
    ///   fälliger Betrag — is the other direction: `E_0406` reaches
    ///   Prüfschritt 31 („Ist die Frist der Fälligkeit unterschritten?") only
    ///   from Prüfschritt 28 „Ist der fällige Betrag ≥ Null?" answered yes, so
    ///   a refund is not measured against it.
    /// - INVOIC AHB 1.0b `[24]`, counted from the **Rechnungsdatum**
    ///   (`DTM+137`), where [`Self::ahb_mindestfrist_gilt`] says so.
    ///
    /// The receipt floor is checked first when both apply. Ten Werktage is a
    /// date the Zahlungsziel may equal: both rules forbid falling *short* of it.
    fn check_zahlungsziel_mindestfrist(
        pid: u32,
        rechnung: &Rechnung,
        faellig: time::Date,
        eingangsdatum: time::Date,
        rechnungs_datum: Option<time::Date>,
        sparte: Option<EmpfaengerSparte>,
        findings: &mut Vec<Finding>,
    ) {
        let mindest_wt = mako_fristen::vorlauf::ZAHLUNGSZIEL_MINDEST_WT;
        let cal = mako_fristen::HolidayCalendar::BdewMaKo;
        let nicht_negativ = crate::rechnung::faelliger_betrag_nicht_negativ(rechnung);
        if nicht_negativ && Self::ZAHLUNGSZIEL_MINDEST_PIDS.contains(&pid) {
            let Some(frueheste) =
                mako_fristen::checked_add_werktage(eingangsdatum, mindest_wt, cal)
            else {
                let message = format!(
                    "Die Mindestfrist von {mindest_wt} Werktagen ab {} endet nach dem Zahlungsziel {}.",
                    datum(eingangsdatum),
                    datum(faellig),
                );
                findings.push(Finding::dispute(
                    FindingKind::ZahlungszielUnterschritten,
                    message,
                    None,
                    None,
                    None,
                ));
                return;
            };
            if faellig < frueheste {
                findings.push(Finding::dispute(
                    FindingKind::ZahlungszielUnterschritten,
                    format!(
                        "Das Zahlungsziel {} liegt weniger als {mindest_wt} Werktage nach dem \
                         Rechnungseingang am {} — frühestens zulässig ist der {}.",
                        datum(faellig),
                        datum(eingangsdatum),
                        datum(frueheste),
                    ),
                    None,
                    None,
                    None,
                ));
                return;
            }
        }
        let Some(rechnungs_datum) = rechnungs_datum else {
            return;
        };
        if !Self::ahb_mindestfrist_gilt(pid, sparte, nicht_negativ)
            || is_cancellation(pid, rechnung)
        {
            return;
        }
        let Some(frueheste) = mako_fristen::checked_add_werktage(rechnungs_datum, mindest_wt, cal)
        else {
            let message = format!(
                "Die Mindestfrist von {mindest_wt} Werktagen ab {} endet nach dem Zahlungsziel {}.",
                datum(rechnungs_datum),
                datum(faellig),
            );
            findings.push(Finding::dispute(
                FindingKind::ZahlungszielUnterschritten,
                message,
                None,
                None,
                None,
            ));
            return;
        };
        if faellig >= frueheste {
            return;
        }
        findings.push(Finding::dispute(
            FindingKind::ZahlungszielUnterschritten,
            format!(
                "Das Zahlungsziel {} liegt weniger als {mindest_wt} Werktage nach dem \
                 Rechnungsdatum {} — frühestens zulässig ist der {} (INVOIC AHB [24]).",
                datum(faellig),
                datum(rechnungs_datum),
                datum(frueheste),
            ),
            None,
            None,
            None,
        ));
    }

    /// The Prüfidentifikatoren whose Zahlungsziel may not exceed
    /// [`mako_fristen::vorlauf::RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT`]
    /// Werktage after the Rechnungsdatum **when the fälliger Betrag is
    /// negative** — a Rückerstattung.
    ///
    /// | PID | Fundstelle |
    /// |---|---|
    /// | 31001, 31002 | `E_0406` Prüfschritt 34, reached from Prüfschritt 28 „Ist der fällige Betrag ≥ Null?" answered no (EBD 4.3 Kap. 6.10.1, S. 108); INVOIC AHB 1.0b `[493] ∧ [21] ∧ [25]` for a Gas recipient (S. 16) |
    /// | 31005 | INVOIC AHB 1.0b `[21] ∧ [25]` (S. 39) |
    ///
    /// 31003 carries `[25]` for a Gas recipient only (`[493]`, S. 16) and no
    /// tree applies it to a Strom one — see
    /// [`Self::RUECKERSTATTUNG_HOECHSTFRIST_GAS_PIDS`]. A Stornorechnung
    /// (31004) carries no `[25]`.
    pub const RUECKERSTATTUNG_HOECHSTFRIST_PIDS: [u32; 3] = [31_001, 31_002, 31_005];

    /// The Rückerstattung ceiling's Gas-only row: 31003 under
    /// `[493] ∧ [21] ∧ [25]` (INVOIC AHB 1.0b S. 16). Applied only when
    /// [`CheckConfig::empfaenger_sparte`] says Gas.
    pub const RUECKERSTATTUNG_HOECHSTFRIST_GAS_PIDS: [u32; 1] = [31_003];

    /// The Prüfidentifikatoren whose Zahlungsziel carries the ceiling whatever
    /// the sign of the fälliger Betrag: INVOIC AHB 1.0b gives 31006 (MMM
    /// selbst ausgestellte Rechnung) `[UB1] ∧ [25]` and 31008 (Aggreg. MMM
    /// selbst ausgestellte Rechnung) `[UB1] ∧ [25]` with no `[20]`/`[21]`
    /// branch (S. 39).
    pub const ZAHLUNGSZIEL_HOECHSTFRIST_STETS_PIDS: [u32; 2] = [31_006, 31_008];

    /// Whether an invoice of `pid` is held to the published ceiling of
    /// [`mako_fristen::vorlauf::RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT`]
    /// Werktage after its Rechnungsdatum.
    ///
    /// The one predicate behind [`FindingKind::ZahlungszielUeberschritten`],
    /// public so an issuer choosing a Zahlungsziel asks the same question the
    /// recipient's check will: `rueckerstattung` is a negative fälliger Betrag,
    /// `storno` a Stornorechnung (31004 on the wire, no ceiling), `sparte`
    /// the recipient's where known.
    #[must_use]
    pub fn zahlungsziel_hoechstfrist_gilt(
        pid: u32,
        sparte: Option<EmpfaengerSparte>,
        rueckerstattung: bool,
        storno: bool,
    ) -> bool {
        !storno
            && (Self::ZAHLUNGSZIEL_HOECHSTFRIST_STETS_PIDS.contains(&pid)
                || (rueckerstattung
                    && (Self::RUECKERSTATTUNG_HOECHSTFRIST_PIDS.contains(&pid)
                        || (sparte == Some(EmpfaengerSparte::Gas)
                            && Self::RUECKERSTATTUNG_HOECHSTFRIST_GAS_PIDS.contains(&pid)))))
    }

    /// The ceiling half of stage 3.
    ///
    /// Counted from the Rechnungsdatum, not the receipt: `E_0406` Prüfschritt
    /// 34 reads „Zahlungsziel > 10 WT zum Rechnungsdatum" and adds „Nach
    /// NNV/LRV § 8 Abrechnung, Zahlung und Verzug ist bei Rückerstattungen das
    /// Ausstellungsdatum der Rückerstattung entscheidend." The tenth Werktag
    /// after it is admissible; the eleventh is not. A Stornorechnung is not
    /// measured: it is PID 31004 on the wire, which publishes no ceiling.
    fn check_zahlungsziel_hoechstfrist(
        pid: u32,
        rechnung: &Rechnung,
        faellig: time::Date,
        rechnungs_datum: time::Date,
        sparte: Option<EmpfaengerSparte>,
        findings: &mut Vec<Finding>,
    ) {
        if !Self::zahlungsziel_hoechstfrist_gilt(
            pid,
            sparte,
            !crate::rechnung::faelliger_betrag_nicht_negativ(rechnung),
            is_cancellation(pid, rechnung),
        ) {
            return;
        }
        let hoechst_wt = mako_fristen::vorlauf::RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT;
        let Some(spaeteste) = mako_fristen::checked_add_werktage(
            rechnungs_datum,
            hoechst_wt,
            mako_fristen::HolidayCalendar::BdewMaKo,
        ) else {
            // Every representable due date lies before this upper bound.
            return;
        };
        if faellig <= spaeteste {
            return;
        }
        findings.push(Finding::dispute(
            FindingKind::ZahlungszielUeberschritten,
            format!(
                "Das Zahlungsziel {} liegt mehr als {hoechst_wt} Werktage nach dem \
                 Rechnungsdatum {} — spätestens zulässig ist der {}.",
                datum(faellig),
                datum(rechnungs_datum),
                datum(spaeteste),
            ),
            None,
            None,
            None,
        ));
    }

    /// The WiM Prüfidentifikator whose send window Kap. 3.7.2 Nr. 1 states.
    ///
    /// 31009 is **not** this window: it bills the Messstellenbetrieb and its
    /// Fristen are Kap. 6.2 / 3.6.3.8.2, which count *back* from the
    /// Zahlungsziel rather than forward from a period end.
    const WIM_DIENSTLEISTUNG_PID: u32 = 31_003;

    /// BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, ch. 2, pp. 7–8, 11 (columns C and J).
    const EQUIPMENT_ARTICLES: &[(&str, BdewArtikelnummer)] = &[
        ("9990001000649", BdewArtikelnummer::Zaehleinrichtung),
        ("9990001000657", BdewArtikelnummer::WandlerMengenumwerter),
        (
            "9990001000665",
            BdewArtikelnummer::Kommunikationseinrichtung,
        ),
        (
            "9990001000673",
            BdewArtikelnummer::TechnischeSteuereinrichtung,
        ),
        ("9990001000699", BdewArtikelnummer::Befestigungseinrichtung),
        ("9990001000772", BdewArtikelnummer::SmartmeterGateway),
        ("9990001000780", BdewArtikelnummer::Steuerbox),
    ];

    fn only_articles(rechnung: &Rechnung, articles: &[(&str, BdewArtikelnummer)]) -> bool {
        let lines = rechnung.rechnungspositionen.as_deref().unwrap_or_default();
        !lines.is_empty()
            && lines.iter().all(|line| {
                articles.iter().any(|&(code, article)| {
                    match (line.artikel_id.as_deref(), line.artikelnummer) {
                        (Some(id), typed) => {
                            id == code && typed.is_none_or(|value| value == article)
                        }
                        (None, typed) => typed == Some(article),
                    }
                })
            })
    }

    fn execution_dates(
        attributes: Option<&[rubo4e::current::ZusatzAttribut]>,
    ) -> impl Iterator<Item = &rubo4e::current::ZusatzAttribut> {
        attributes
            .unwrap_or_default()
            .iter()
            .filter(|a| a.name.as_deref() == Some("mako:invoic_execution_time"))
    }

    fn execution_day(attr: &rubo4e::current::ZusatzAttribut) -> Option<time::Date> {
        let stamp = attr.wert.as_ref()?.as_str()?;
        time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
            .ok()
            .map(mako_fristen::berlin_date)
    }

    /// BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, ch. 2, pp. 5, 11 (column C).
    fn only_additional_readings(rechnung: &Rechnung) -> bool {
        rechnung.rechnungsperiode.is_none()
            && Self::execution_dates(rechnung.zusatz_attribute.as_deref())
                .next()
                .is_none()
            && Self::only_articles(
                rechnung,
                &[("9990001000186", BdewArtikelnummer::ZusaetzlicheAblesung)],
            )
    }

    const WIM_GAS_2_START: time::Date = time::macros::date!(2026 - 10 - 01);

    /// Header DTM+203 marks a purchase and DTM+155/156 a rental (INVOIC AHB 1.0b ch. 3.1.1, pp. 8–9).
    fn equipment_anchor(
        rechnung: &Rechnung,
        sector: EmpfaengerSparte,
    ) -> Option<(&'static str, time::Date)> {
        let mut execution = Self::execution_dates(rechnung.zusatz_attribute.as_deref());
        if !Self::only_articles(rechnung, Self::EQUIPMENT_ARTICLES) {
            return None;
        }
        match (execution.next(), &rechnung.rechnungsperiode) {
            (Some(attr), None) if execution.next().is_none() => {
                let handover = Self::execution_day(attr)?;
                if sector == EmpfaengerSparte::Gas && handover < Self::WIM_GAS_2_START {
                    return None;
                }
                let consistent = rechnung.rechnungspositionen.iter().flatten().all(|line| {
                    let mut dates = Self::execution_dates(line.zusatz_attribute.as_deref());
                    let same_day = dates
                        .next()
                        .is_none_or(|at| Self::execution_day(at) == Some(handover));
                    same_day
                        && dates.next().is_none()
                        && line.lieferungszeitraum.as_ref().is_none_or(|period| {
                            period.startdatum == Some(handover) && period.enddatum == Some(handover)
                        })
                });
                consistent.then_some(("Gerätekauf, Überlassung", handover))
            }
            (None, Some(_)) if sector == EmpfaengerSparte::Strom => rechnung
                .billing_period()
                .filter(|period| !period.is_empty())
                .map(|period| ("Gerätemiete, Periodenende", *period.end())),
            _ => None,
        }
    }

    /// Check the original receipt under WiM Strom Teil 1 ch. 3.7.2 no. 1 or AWH WiM Gas 2.0 ch. 4.7.2.
    fn check_wim_dienstleistung_frist(
        pid: u32,
        rechnung: &Rechnung,
        eingangsdatum: time::Date,
        sparte: Option<EmpfaengerSparte>,
        findings: &mut Vec<Finding>,
    ) {
        use mako_fristen::vorlauf::{VorlaufVerdict, vorlauf};
        if pid != Self::WIM_DIENSTLEISTUNG_PID {
            return;
        }
        let unknown = FindingKind::DienstleistungsfristUngeklaert;
        let (kind, message) = match sparte {
            None => (
                unknown,
                "Klär die Sparte des Rechnungsempfängers und die abgerechnete Dienstleistung."
                    .into(),
            ),
            Some(EmpfaengerSparte::Gas) if eingangsdatum < Self::WIM_GAS_2_START => (
                unknown,
                "Prüf die WiM-Gas-Frist nach der am ursprünglichen Rechnungseingang geltenden Fassung.".into(),
            ),
            Some(EmpfaengerSparte::Gas) if Self::only_additional_readings(rechnung) => {
                match rechnung.faelligkeitsdatum_date() {
                    Some(due) if eingangsdatum <= due => return,
                    Some(due) => (FindingKind::RechnungZuSpaet, format!(
                        "Die Rechnung für die zusätzliche Ablesung ist am {} eingegangen. Das angegebene Zahlungsziel war der {} (AWH WiM Gas 2.0 Kap. 4.7.2 Nr. 5, S. 70).",
                        datum(eingangsdatum), datum(due),
                    )),
                    None => (unknown, "Für die zusätzliche Ablesung fehlt das Zahlungsziel der Rechnung (DTM+265).".into()),
                }
            }
            Some(sector) => {
                let (source, review) = match sector {
                    EmpfaengerSparte::Strom => (
                        "WiM Teil 1 Kap. 3.7.2 Nr. 1, S. 80–81",
                        "Prüf den Beleg für Geräteüberlassung, Periodenende, Ende der Fortführung oder Versand der Ablesung (WiM Teil 1 Kap. 3.7.2 Nr. 1, S. 80–81).",
                    ),
                    EmpfaengerSparte::Gas => (
                        "AWH WiM Gas 2.0 Kap. 4.7.2 Nr. 3, S. 69",
                        "Prüf je nach Dienstleistung die Geräteüberlassung, das Ende der Fortführung oder bei einer Ablesung das Zahlungsziel (AWH WiM Gas 2.0 Kap. 4.7.2, S. 68–70).",
                    ),
                };
                let Some((service, anchor)) = Self::equipment_anchor(rechnung, sector) else {
                    findings.push(Finding::warn(unknown, review, None, None, None));
                    return;
                };
                let obligation =
                    vorlauf("wim.rechnung-dienstleistungen").expect("catalogued WiM window");
                let verdict = obligation.shape.check(
                    eingangsdatum,
                    anchor,
                    mako_fristen::HolidayCalendar::BdewMaKo,
                );
                match verdict {
                    VorlaufVerdict::Ok => return,
                    VorlaufVerdict::ReportOverdue { latest_uet, .. } => {
                        let message = format!(
                            "Die Rechnung ist am {} eingegangen ({service} am {}). Der späteste Übermittlungstag war der {} \
                             ({source}).",
                            datum(eingangsdatum),
                            datum(anchor),
                            datum(latest_uet),
                        );
                        (FindingKind::RechnungZuSpaet, message)
                    }
                    _ => (
                        unknown,
                        "Der späteste Übermittlungstag ist im Kalender nicht darstellbar.".into(),
                    ),
                }
            }
        };
        findings.push(Finding::warn(kind, message, None, None, None));
    }

    /// Stage 2: Verify that every billing period is orientated forwards.
    ///
    /// **The two periods on a `Rechnung` use different interval conventions, and
    /// the check differs accordingly.** BO4E is not uniform here:
    ///
    /// | Field | Kind | Interval | Invalid when |
    /// |---|---|---|---|
    /// | `rechnungsperiode` | `Zeitraum` **date** pair | `[start, end]` — „Enddatum … ist **inklusiv**" | `start > end` |
    /// | `lieferungszeitraum` `von` / `bis` | **date-time** pair | `[start, end)` | `start >= end` |
    ///
    /// So a Rechnungsperiode with `start == end` is a legitimate **one-day**
    /// period — the most common shape in a daily-granularity payload — while a
    /// Lieferung with `von == bis` is an empty interval.
    fn check_periods(rechnung: &Rechnung, findings: &mut Vec<Finding>) {
        // Message-level period (Rechnungsperiode) — inclusive end.
        if let Some(period) = rechnung.billing_period() {
            let (start, end) = (*period.start(), *period.end());
            if start > end {
                findings.push(Finding::dispute(
                    FindingKind::PeriodInvalid,
                    format!(
                        "Der Abrechnungszeitraum der Rechnung beginnt am {} und endet \
                         davor am {}.",
                        datum(start),
                        datum(end)
                    ),
                    None,
                    None,
                    None,
                ));
            }
        }
        // Line-level periods (Lieferung von/bis) — half-open, so an empty
        // interval is invalid too.
        for pos in rechnung.rechnungspositionen.iter().flatten() {
            if let (Some(start), Some(end)) = (pos.lieferung_von_date(), pos.lieferung_bis_date())
                && start >= end
            {
                let (line_no, malo) = pos_ident(pos);
                findings.push(Finding::dispute(
                    FindingKind::PeriodInvalid,
                    format!(
                        "Position {line_no} ({malo}): der Lieferzeitraum beginnt am {} und \
                         endet nicht danach ({}).",
                        datum(start),
                        datum(end)
                    ),
                    Some(line_no),
                    None,
                    None,
                ));
            }
        }
    }

    /// Stage 5: For each position with quantity + unit_price, verify
    /// `positions_menge × einzelpreis ≈ gesamtpreis` (BO4E v202607).
    ///
    /// Uses one exact product rounded once (`reduce_product`) — no `f64`
    /// intermediate — satisfying the §40 EnWG itemised-billing accuracy requirement.
    /// One currency across every monetary field on the document.
    ///
    /// BO4E does not state this as a sentence of its own; it is the premise of
    /// the two sums it *does* state (`gesamtbrutto` is „Die Summe aus Netto-
    /// und Steuerbetrag", `steuerbetraege` sum to `gesamtsteuer`) — amounts
    /// denominated differently have no sum.
    ///
    /// A **dispute**, not a warning: the checker reads every amount as an
    /// [`EuroAmount`], so a mixed-currency document does not fail any later
    /// comparison. It passes them, wrongly.
    fn check_waehrung(rechnung: &Rechnung, findings: &mut Vec<Finding>) {
        // Every field that names a currency, not only the document-level totals.
        // A position denominated differently from the header is read as EUR by
        // every later stage exactly as a header field would be, and it is the
        // positions that carry the arithmetic.
        let mut fields: Vec<(String, rubo4e::current::Waehrungscode)> = [
            ("gesamtnetto", &rechnung.gesamtnetto),
            ("gesamtsteuer", &rechnung.gesamtsteuer),
            ("gesamtbrutto", &rechnung.gesamtbrutto),
            ("rabattNetto", &rechnung.rabatt_netto),
            ("zuZahlen", &rechnung.zu_zahlen),
        ]
        .into_iter()
        .filter_map(|(f, b)| {
            b.as_ref()
                .and_then(|b| b.waehrung)
                .map(|c| (f.to_owned(), c))
        })
        .collect();
        for pos in rechnung.rechnungspositionen.iter().flatten() {
            let (line_no, _) = pos_ident(pos);
            if let Some(code) = pos.gesamtpreis.as_ref().and_then(|b| b.waehrung) {
                fields.push((format!("Line {line_no} gesamtpreis"), code));
            }
        }
        for (i, b) in rechnung.steuerbetraege.iter().flatten().enumerate() {
            if let Some(code) = b.waehrungscode {
                fields.push((format!("Steuerbetrag {i}"), code));
            }
        }

        let mut first: Option<(String, rubo4e::current::Waehrungscode)> = None;
        for (field, code) in fields {
            match &first {
                None => {}
                Some((first_field, first_code)) if *first_code != code => {
                    findings.push(Finding::dispute(
                        FindingKind::WaehrungMismatch,
                        format!(
                            "{first_field} lautet auf {}, {field} auf {} — Beträge in \
                             verschiedenen Währungen lassen sich nicht summieren.",
                            first_code.as_wire(),
                            code.as_wire()
                        ),
                        None,
                        None,
                        None,
                    ));
                    return;
                }
                Some(_) => {}
            }
            if first.is_none() {
                first = Some((field, code));
            }
        }
    }

    fn check_arithmetic(rechnung: &Rechnung, config: &CheckConfig, findings: &mut Vec<Finding>) {
        for pos in rechnung.rechnungspositionen.iter().flatten() {
            // A charge priced per unit of time is the count at `QTY+47` times
            // the time at `QTY+136` (INVOIC MIG 2.8e 00035/00036, S. 42 f.).
            let quantity = pos.positions_menge.wert_decimal();
            let price = pos.einzelpreis.wert_decimal().and_then(euro_from_decimal);
            let stated_net = pos.gesamtpreis.wert_decimal().and_then(euro_from_decimal);

            if let (Some(quantity), Some(price), Some(stated_net)) = (quantity, price, stated_net) {
                let (line_no, malo) = pos_ident(pos);
                let qty = if let Some(duration) = &pos.zeitbezogene_menge {
                    let Some(product) = duration.wert.and_then(|time| quantity.checked_mul(time))
                    else {
                        findings.push(Finding::dispute(
                            FindingKind::ArithmeticError,
                            format!("Position {line_no} ({malo}): Das Produkt aus Menge und Zeitmenge lässt sich nicht bestimmen."),
                            Some(line_no), None, Some(stated_net),
                        ));
                        continue;
                    };
                    product
                } else {
                    quantity
                };
                let Some(computed) = reduce_product(price, qty) else {
                    findings.push(Finding {
                        kind: FindingKind::ArithmeticError,
                        is_dispute: true,
                        message: format!(
                            "Position {line_no} ({malo}): {} × {} EUR ergibt keinen \
                             darstellbaren Betrag; Menge oder Einzelpreis liegen außerhalb \
                             des zulässigen Bereichs.",
                            de(qty),
                            de(price),
                        ),
                        line_number: Some(line_no),
                        expected: None,
                        actual: Some(stated_net),
                        deviation_pct: None,
                    });
                    continue;
                };
                if !crate::amount::line_amount_matches(
                    stated_net,
                    computed,
                    config.arithmetic_tolerance_ppm,
                ) {
                    findings.push(Finding {
                        kind: FindingKind::ArithmeticError,
                        is_dispute: true,
                        message: format!(
                            "Position {line_no} ({malo}): {} kWh × {} EUR/kWh = {} EUR, \
                             die Rechnung nennt {} EUR.",
                            de(qty),
                            de(price),
                            de(computed),
                            de(stated_net),
                        ),
                        line_number: Some(line_no),
                        expected: Some(computed),
                        actual: Some(stated_net),
                        deviation_pct: deviation(Some(computed), Some(stated_net)),
                    });
                }
            }
        }
    }

    /// Stage 6: Verify Σ `gesamtpreis` ≈ `gesamtnetto`.
    ///
    /// Returns the computed sum (used in the `CheckReport`).
    /// Stage 7: the Umsatzsteuer block.
    ///
    /// §14 Abs. 4 Nr. 8 UStG makes the rate and the tax amount mandatory content
    /// — or, where the supply is not taxed by the issuer, a note saying so. An
    /// invoice without either is one the recipient cannot deduct, so this is a
    /// **dispute**: paying it means paying tax that cannot be recovered.
    ///
    /// The arithmetic is checked too. `gesamtbrutto` is what is actually owed,
    /// and an invoice whose parts do not sum to its whole is the one error
    /// nobody catches by reading it.
    fn check_steuer(rechnung: &Rechnung, config: &CheckConfig, findings: &mut Vec<Finding>) {
        let netto = rechnung
            .gesamtnetto
            .wert_decimal()
            .and_then(euro_from_decimal);
        let steuer = rechnung
            .gesamtsteuer
            .wert_decimal()
            .and_then(euro_from_decimal);
        let brutto = rechnung
            .gesamtbrutto
            .wert_decimal()
            .and_then(euro_from_decimal);
        let breakdown = rechnung.steuerbetraege.as_deref().unwrap_or_default();

        // A reverse charge states no tax by design, so its absence is only a
        // defect when nothing explains it.
        let reverse_charge = breakdown
            .iter()
            .any(|b| b.steuerart == Some(rubo4e::current::Steuerart::Rcv));

        // Stating `0` is not the same as stating nothing — but with no breakdown
        // and no reverse-charge entry it carries no *ground* either, and
        // §14 Abs. 4 Nr. 8 UStG wants the rate and amount **or** the note that
        // the recipient owes the tax. A Kleinunternehmer invoice (§19 UStG) may
        // legitimately show zero and carry its ground in free text, which is why
        // this is a Warning rather than a Dispute: refusing it would reject a
        // lawful invoice, while staying silent — as this did — hides the one
        // remaining shape of "states no Umsatzsteuer" that reached acceptance.
        if steuer == Some(EuroAmount::ZERO) && breakdown.is_empty() {
            findings.push(Finding::warn(
                FindingKind::SteuerMissing,
                "Die Rechnung weist 0,00 EUR Umsatzsteuer aus, ohne Steueraufschlüsselung \
                 und ohne Hinweis auf die Steuerschuldnerschaft des Leistungsempfängers \
                 (§ 14 Abs. 4 Nr. 8 UStG).",
                None,
                None,
                None,
            ));
        }

        if steuer.is_none() && breakdown.is_empty() {
            findings.push(Finding::dispute(
                FindingKind::SteuerMissing,
                "Die Rechnung weist weder Umsatzsteuer noch eine Steueraufschlüsselung \
                 aus; § 14 Abs. 4 Nr. 8 UStG verlangt Steuersatz und Steuerbetrag oder \
                 den Hinweis auf die Steuerschuldnerschaft des Leistungsempfängers.",
                None,
                None,
                None,
            ));
            return;
        }

        if reverse_charge
            && let Some(steuer) = steuer
            && steuer != EuroAmount::ZERO
        {
            findings.push(Finding::dispute(
                FindingKind::ReverseChargeStatesTax,
                format!(
                    "Die Rechnung unterliegt der Steuerschuldnerschaft des \
                     Leistungsempfängers (§ 13b UStG) und weist dennoch {} EUR \
                     Umsatzsteuer aus (§ 14c Abs. 1 UStG).",
                    de(steuer)
                ),
                None,
                Some(EuroAmount::ZERO),
                Some(steuer),
            ));
        }

        if let (Some(netto), Some(steuer), Some(brutto)) = (netto, steuer, brutto)
            && !brutto.within_tolerance_ppm(netto + steuer, config.total_tolerance_ppm)
        {
            findings.push(Finding::dispute(
                FindingKind::SteuerMismatch,
                format!(
                    "Der Bruttobetrag {} EUR ist nicht Nettobetrag plus Steuer ({} EUR).",
                    de(brutto),
                    de(netto + steuer)
                ),
                None,
                Some(netto + steuer),
                Some(brutto),
            ));
        }

        // **The breakdown must add up to the total it breaks down.**
        //
        // BO4E states this rule outright („die Summe dieser Beträge ergibt den
        // Wert für gesamtsteuer") and enforces it nowhere: `rubo4e` ships a
        // validator for it behind a feature mako does not enable, and no
        // reference implementation runs it. This check verified
        // `netto + steuer == brutto` and never looked inside `steuerbetraege`. The two figures are read by different
        // parties for different purposes — the recipient computes its
        // Vorsteuerabzug from the per-rate breakdown (§14 Abs. 4 Nr. 8 UStG,
        // §15 Abs. 1) and pays from the total — so an invoice stating 19 % on
        // 50 EUR and 7 % on 10 EUR while `gesamtsteuer` says 100 EUR is
        // internally consistent to neither of them, and passed.
        //
        // Skipped when the breakdown is absent: its absence is already a
        // `SteuerMissing` finding above, and a reverse-charged invoice states
        // no amounts by design.
        if let Some(steuer) = steuer
            && !breakdown.is_empty()
            && !reverse_charge
        {
            let summed = breakdown
                .iter()
                .filter_map(|b| b.steuerwert.and_then(euro_from_decimal))
                .fold(EuroAmount::ZERO, |acc, v| acc + v);
            if !steuer.within_tolerance_ppm(summed, config.total_tolerance_ppm) {
                findings.push(Finding::dispute(
                    FindingKind::SteuerMismatch,
                    format!(
                        "Die Umsatzsteuer {} EUR stimmt nicht mit der Summe der {} \
                         Steuerbeträge ({} EUR) überein (§ 14 Abs. 4 Nr. 8 UStG).",
                        de(steuer),
                        breakdown.len(),
                        de(summed)
                    ),
                    None,
                    Some(summed),
                    Some(steuer),
                ));
            }
        }

        // **The rate must produce the amount it is stated beside.**
        //
        // §14 Abs. 4 Nr. 8 UStG makes „der anzuwendende Steuersatz sowie der
        // auf das Entgelt entfallende Steuerbetrag" mandatory content, and the
        // recipient's Vorsteuerabzug is the second figure while the tax office
        // reads the first. Checking that the breakdown sums to `gesamtsteuer`
        // does not reach this: an invoice stating 19 % on a base of 10 000 with
        // a Steuerwert of 100 sums to its own total perfectly, so
        // `netto + steuer = brutto` holds, the breakdown agrees with
        // `gesamtsteuer`, and 1 800 EUR of tax is neither charged nor
        // deductible.
        //
        // A **dispute**: paying it books a Vorsteuer the invoice does not
        // support, and the difference is recoverable from nobody.
        for (i, b) in breakdown.iter().enumerate() {
            if b.steuerart == Some(rubo4e::current::Steuerart::Rcv) {
                continue;
            }
            let (Some(basis), Some(satz), Some(stated)) = (
                b.basiswert.and_then(euro_from_decimal),
                b.steuersatz,
                b.steuerwert.and_then(euro_from_decimal),
            ) else {
                continue;
            };
            // The rate arrives off the wire unchecked, so the product is taken
            // in the checked form rather than panicking the request.
            let Some(computed) = satz
                .checked_div(rust_decimal::Decimal::ONE_HUNDRED)
                .and_then(|rate| reduce_product(basis, rate))
            else {
                findings.push(Finding::dispute(
                    FindingKind::SteuerMismatch,
                    format!(
                        "Steuerbetrag {i}: {} % von {} EUR ergibt keinen darstellbaren \
                         Betrag; Steuersatz oder Bemessungsgrundlage liegen außerhalb des \
                         zulässigen Bereichs.",
                        de(satz),
                        de(basis)
                    ),
                    None,
                    None,
                    Some(stated),
                ));
                continue;
            };
            // § 14 UStG amounts are stated in whole cents, so the lawful figure
            // is the rounded one and a deviation below the rounding unit is not
            // a defect. A relative tolerance alone cannot express that: 19 % of
            // one cent is 0,19 cent, which rounds to 0,00 — correct, and 100 %
            // away from the unrounded product. One cent is therefore the floor,
            // and it is negligible against the base a real breakdown carries.
            // Taken in `i128`: both operands are independently valid amounts,
            // so their difference can leave `i64`.
            const ONE_CENT_RAW: i128 = 1_000;
            let within_a_cent =
                (i128::from(stated.to_raw()) - i128::from(computed.to_raw())).abs() <= ONE_CENT_RAW;
            if !within_a_cent && !stated.within_tolerance_ppm(computed, config.total_tolerance_ppm)
            {
                findings.push(Finding::dispute(
                    FindingKind::SteuerMismatch,
                    format!(
                        "Steuerbetrag {i}: {} % von {} EUR sind {} EUR, die Rechnung \
                         nennt {} EUR (§ 14 Abs. 4 Nr. 8 UStG).",
                        de(satz),
                        de(basis),
                        de(computed),
                        de(stated)
                    ),
                    None,
                    Some(computed),
                    Some(stated),
                ));
            }
        }
    }

    fn check_total(
        rechnung: &Rechnung,
        config: &CheckConfig,
        findings: &mut Vec<Finding>,
    ) -> Option<EuroAmount> {
        let line_nets: Vec<EuroAmount> = rechnung
            .rechnungspositionen
            .iter()
            .flatten()
            .filter_map(|pos| pos.gesamtpreis.wert_decimal().and_then(euro_from_decimal))
            .collect();

        if line_nets.is_empty() {
            return None;
        }

        let computed = line_nets
            .iter()
            .copied()
            .fold(EuroAmount::ZERO, |acc, a| acc + a);

        if let Some(stated) = rechnung
            .gesamtnetto
            .wert_decimal()
            .and_then(euro_from_decimal)
            && !stated.within_tolerance_ppm(computed, config.total_tolerance_ppm)
        {
            findings.push(Finding::warn(
                FindingKind::TotalMismatch,
                format!(
                    "Die Positionen ergeben netto {} EUR, die Rechnung nennt netto {} EUR.",
                    de(computed),
                    de(stated),
                ),
                None,
                Some(computed),
                Some(stated),
            ));
        }

        Some(computed)
    }

    /// Stage 8: Compare `einzelpreis` against the tariff store (PRICAT 27003).
    fn check_tariffs(
        rechnung: &Rechnung,
        sender_mp_id: &str,
        preisblatt_store: &dyn PreisblattStore,
        config: &CheckConfig,
        findings: &mut Vec<Finding>,
    ) {
        // Use billing_period() start or fall back to the invoice document date.
        // Both are native time::Date in rubo4e v0.5.
        let billing_date: time::Date = rechnung
            .billing_period()
            .map(|p| *p.start())
            .or_else(|| rechnung.rechnungsdatum_date())
            .unwrap_or_else(mako_fristen::heute);

        if !preisblatt_store.has_preisblatt_for(sender_mp_id) {
            findings.push(Finding {
                kind: FindingKind::TariffNotFound,
                is_dispute: config.require_tariff,
                message: format!(
                    "Für {sender_mp_id} liegt zum {} kein Preisblatt (PRICAT) vor; die \
                     Preise wurden nicht geprüft.",
                    datum(billing_date),
                ),
                line_number: None,
                expected: None,
                actual: None,
                deviation_pct: None,
            });
            return;
        }

        for pos in rechnung.rechnungspositionen.iter().flatten() {
            let Some(invoic_price) = pos.einzelpreis.wert_decimal().and_then(euro_from_decimal)
            else {
                continue;
            };
            let (line_no, malo) = pos_ident(pos);
            // lieferung_von_date() reads lieferungszeitraum.startdatum (v202607).
            let line_date = pos.lieferung_von_date().unwrap_or(billing_date);

            let Some(preisblatt) = preisblatt_store.get(sender_mp_id, line_date) else {
                findings.push(Finding::warn(
                    FindingKind::TariffNotFound,
                    format!(
                        "Position {line_no} ({malo}): für {sender_mp_id} gilt zum {} kein \
                         Preisblatt.",
                        datum(line_date),
                    ),
                    Some(line_no),
                    None,
                    Some(invoic_price),
                ));
                continue;
            };

            // Collect published prices split into flat and ToU sets.
            //
            // - `flat_prices`: prices from `Preisposition.preisstaffeln`
            //   (flat Arbeitspreis, Leistungspreis, Grundpreis)
            // - `tou_prices`: prices from `zeitvariablePreispositionen` extension
            //   (HT/ST/NT band prices per §14a Modul 3, BK8-22/010-A Tenor 3.)
            //
            // ToU-aware matching (L3):
            //   • Position text contains "HT" (Hochlast/Hochtarif) → only `tou_prices`
            //   • Position text contains "NT" (Niedertarif) → only `tou_prices`
            //   • All others → `flat_prices` (primary) then fallback to all prices
            //
            // This prevents a ToU-banded NB INVOIC from accidentally passing
            // plausibility when a flat band price coincidentally equals a ToU rate.
            let tol = config.tariff_tolerance_ppm;

            // **The Staffel that applies to this quantity, not every Staffel.**
            //
            // A Preisposition states its price in tiers — `0 – 1000 → 0.30`,
            // `1001 – 2000 → 0.25`, `2001+ → 0.20`. Collecting every tier's price
            // and asking whether the invoice matches *any* of them ignores the
            // bounds completely: it accepted a 500 kWh position billed at the
            // 2001+ rate, which is the cheapest tier applied to the smallest
            // quantity and exactly the deviation this check exists to catch.
            //
            // `select_for` picks the tier by the position's own quantity and
            // implements BO4E's gap rule with it — the schema states bounds as
            // `0 – 1000, 1001 – 2000` and rules that a value *between* two tiers
            // („1000.6") *„rutscht in die obere Zone"*, which a plain
            // `von <= x <= bis` scan finds no tier for at all.
            //
            // Without a quantity there is no tier to select, so the check falls
            // back to every published price — permissive, but it only widens
            // what is accepted and never invents a deviation.
            use rubo4e::convenience::PreisstaffelSliceExt as _;
            let flat_prices: Vec<EuroAmount> = match pos.positions_menge.wert_decimal() {
                Some(menge) => preisblatt
                    .preispositionen
                    .iter()
                    .flatten()
                    .filter_map(|pp| {
                        pp.preisstaffeln
                            .as_deref()
                            .and_then(|staffeln| staffeln.select_for(menge))
                    })
                    .filter_map(|ps| ps.preis)
                    .filter_map(euro_from_decimal)
                    .collect(),
                None => preisblatt
                    .preispositionen
                    .iter()
                    .flatten()
                    .flat_map(|pp| pp.preisstaffeln.iter().flatten())
                    .filter_map(|ps| ps.preis)
                    .filter_map(euro_from_decimal)
                    .collect(),
            };

            // Extract (zaehlzeitregister, price) pairs from zeitvariablePreispositionen.
            // Band codes are validated on PUT — every entry has a non-empty register.
            use rubo4e::json::Bo4eExtensionData as _;
            let tou_bands: Vec<(String, EuroAmount)> = preisblatt
                .extension_data()
                .get("zeitvariablePreispositionen")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|entry| {
                            let register = entry
                                .get("zaehlzeitregister")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            let price_val = entry
                                .get("preis")
                                .and_then(|p| p.get("wert"))
                                .and_then(|w| w.as_str())
                                .and_then(|s| rust_decimal::Decimal::from_str_exact(s).ok())
                                .and_then(euro_from_decimal)?;
                            Some((register, price_val))
                        })
                        .collect()
                })
                .unwrap_or_default();

            // Determine which band(s) apply to this INVOIC position.
            // 1. Try direct `zaehlzeitregister` match (case-insensitive contains).
            // Match position text against published `zaehlzeitregister` band codes.
            let pos_text = pos.positionstext.as_deref().unwrap_or("").to_lowercase();

            let matching_band_prices: Vec<EuroAmount> = tou_bands
                .iter()
                .filter(|(code, _)| {
                    let code_lc = code.to_lowercase();
                    !code_lc.is_empty() && pos_text.contains(code_lc.as_str())
                })
                .map(|(_, price)| *price)
                .collect();

            let all_tou_prices: Vec<EuroAmount> = tou_bands.iter().map(|(_, p)| *p).collect();

            let published: Vec<EuroAmount> = if !matching_band_prices.is_empty() {
                // Direct zaehlzeitregister match — most precise.
                matching_band_prices
            } else if !flat_prices.is_empty() {
                // No matching band: use flat prices.
                flat_prices.clone()
            } else {
                // No flat prices — fall back to all ToU band prices.
                all_tou_prices
            };

            if published.is_empty() {
                findings.push(Finding::warn(
                    FindingKind::TariffNotFound,
                    format!(
                        "Position {line_no} ({malo}): das Preisblatt von {sender_mp_id} zum \
                         {} enthält keine Preisstaffeln; der Preis wurde nicht geprüft.",
                        datum(line_date),
                    ),
                    Some(line_no),
                    None,
                    Some(invoic_price),
                ));
                continue;
            }

            if !published
                .iter()
                .any(|p| invoic_price.within_tolerance_ppm(*p, tol))
            {
                // Report the closest published rate for diagnostics.
                // The distance is taken in i128: two valid `Amount<5>` values
                // can sit at opposite ends of the i64 range.
                let closest = *published
                    .iter()
                    .min_by_key(|p| {
                        (i128::from(invoic_price.to_raw()) - i128::from(p.to_raw())).unsigned_abs()
                    })
                    .unwrap_or(&EuroAmount::ZERO);
                findings.push(Finding::dispute(
                    FindingKind::TariffDeviation,
                    format!(
                        "Position {line_no} ({malo}): Einzelpreis {} EUR/kWh, das Preisblatt \
                         von {sender_mp_id} zum {} nennt {} EUR/kWh (Toleranz {} %).",
                        de(invoic_price),
                        datum(line_date),
                        de(closest),
                        prozent(tol as f64 / 10_000.0),
                    ),
                    Some(line_no),
                    Some(closest),
                    Some(invoic_price),
                ));
            }
        }
    }

    // ── The ESA's price basis is its own accepted Angebot ────────────────────

    /// Check an INVOIC 31009 against the **Angebot the ESA accepted**.
    ///
    /// # Why an ESA cannot use the Preisblatt path
    ///
    /// [`check_msb_rechnung`](Self::check_msb_rechnung) compares against
    /// `PreisblattMessung` — the price sheet an MSB publishes toward the NB and
    /// the LF. **An ESA has none**: there is no published sheet for the
    /// Kapitel-4.6 Messprodukte, because §35 MsbG leaves the Entgelt for a
    /// Zusatzleistung to be agreed per request.
    ///
    /// Its basis is the offer it accepted. UC 4.1.1 has the ESA asking for „die
    /// Übermittlung von Werten **und die damit verbundenen Kosten**"; QUOTES AHB
    /// 1.1a Kap. 4.3 makes `SG4 CUX` and one `SG31 PRI+CAL` per `SG27 PIA+Z02`
    /// Artikel-ID **Muss**; and the offer carries a Bindungsfrist because it
    /// binds. The invoice names the same Artikel-IDs back (`SG26 LIN` DE 7143
    /// `Z09`, INVOIC AHB 1.0b), so the two join exactly rather than by a
    /// plausibility band.
    ///
    /// # What it reports
    ///
    /// - a position whose `einzelpreis` deviates from the agreed one beyond
    ///   `tariff_tolerance_ppm` → [`FindingKind::AngebotDeviation`], a dispute;
    /// - a position naming an Artikel-ID the offer never priced →
    ///   [`FindingKind::AngebotPositionUnknown`], a dispute — a charge the ESA
    ///   did not agree to;
    /// - a position carrying **no** Artikel-ID → skipped with a warning. DE 7143
    ///   admits `Z01` Artikelnummer as well as `Z09` Artikel-ID, and an
    ///   Artikelnummer names no offer position.
    ///
    /// `agreed` is the accepted offer as `(Artikel-ID, price)` pairs. Empty
    /// means no accepted offer is on record: the checks are **skipped with a
    /// warning**, never disputed, because absence is a gap in mako's own
    /// records rather than a defect in the MSB's invoice.
    #[must_use]
    pub fn check_esa_rechnung(
        sender_mp_id: &str,
        rechnung: &Rechnung,
        agreed: &[(String, EuroAmount)],
        eingangsdatum: time::Date,
        config: &CheckConfig,
    ) -> CheckReport {
        let mut findings = Vec::new();

        // The document stages are the same as everywhere else; only the price
        // basis differs.
        let computed_total =
            Self::document_stages(31009, rechnung, eingangsdatum, config, &mut findings);

        Self::check_against_angebot(rechnung, sender_mp_id, agreed, config, &mut findings);

        CheckReport::from_findings(31009, rechnung, findings, computed_total)
    }

    /// The price comparison of [`check_esa_rechnung`], split out so the
    /// Preisblatt path and the Angebot path cannot drift into one another.
    fn check_against_angebot(
        rechnung: &Rechnung,
        sender_mp_id: &str,
        agreed: &[(String, EuroAmount)],
        config: &CheckConfig,
        findings: &mut Vec<Finding>,
    ) {
        if agreed.is_empty() {
            findings.push(Finding {
                kind: FindingKind::TariffNotFound,
                // Never a dispute: mako not holding the accepted offer says
                // nothing about whether the MSB billed correctly.
                is_dispute: false,
                message: format!(
                    "Von {sender_mp_id} liegt kein angenommenes Angebot (QUOTES 15003) vor; \
                     die Preise wurden nicht geprüft."
                ),
                line_number: None,
                expected: None,
                actual: None,
                deviation_pct: None,
            });
            return;
        }

        let tol = config.tariff_tolerance_ppm;
        for pos in rechnung.rechnungspositionen.iter().flatten() {
            let (line_no, text) = pos_ident(pos);
            let Some(invoiced) = pos.einzelpreis.wert_decimal().and_then(euro_from_decimal) else {
                continue;
            };
            // DE 7143 admits `Z01` Artikelnummer beside `Z09` Artikel-ID, and an
            // Artikelnummer names no offer position — so a position without an
            // Artikel-ID is not comparable rather than wrong.
            let Some(artikel_id) = pos.artikel_id.as_deref().filter(|a| !a.is_empty()) else {
                findings.push(Finding::warn(
                    FindingKind::TariffNotFound,
                    format!(
                        "Position {line_no} ({text}): ohne Artikel-ID lässt sich die Position \
                         keinem Angebot zuordnen; der Preis wurde nicht geprüft."
                    ),
                    Some(line_no),
                    None,
                    Some(invoiced),
                ));
                continue;
            };

            let Some((_, expected)) = agreed.iter().find(|(id, _)| id == artikel_id) else {
                findings.push(Finding::dispute(
                    FindingKind::AngebotPositionUnknown,
                    format!(
                        "Position {line_no} ({text}): die Artikel-ID {artikel_id} ist im \
                         angenommenen Angebot nicht enthalten."
                    ),
                    Some(line_no),
                    None,
                    Some(invoiced),
                ));
                continue;
            };

            if !invoiced.within_tolerance_ppm(*expected, tol) {
                findings.push(Finding::dispute(
                    FindingKind::AngebotDeviation,
                    format!(
                        "Position {line_no} ({text}): Artikel-ID {artikel_id} berechnet mit {} \
                         EUR, das angenommene Angebot von {sender_mp_id} nennt {} EUR \
                         (Toleranz {} %).",
                        de(invoiced),
                        de(expected),
                        prozent(f64::from(tol) / 10_000.0),
                    ),
                    Some(line_no),
                    Some(*expected),
                    Some(invoiced),
                ));
            }
        }
    }

    // ── The MSB price basis is `PreisblattMessung` ──────────────────────────

    /// Check a WiM MSB-Rechnung (PID 31003 / 31009) against `PreisblattMessung`.
    ///
    /// Replaces the standard [`check`](Self::check) call for those PIDs. The
    /// only difference is the price basis: the document stages (1–7, the
    /// 31003 send window among them) run identically, and the tariff comparison reads
    /// `PreisblattMessung.preispositionen` instead of
    /// `PreisblattNetznutzung.preispositionen`.
    ///
    /// `PreisblattMessung` has `preispositionen: Option<Vec<Preisposition>>` — the same type
    /// as `PreisblattNetznutzung` — so the price extraction logic is identical.
    ///
    /// When `preisblatt_messung` is `None`, the tariff comparison emits a
    /// warning (never a hard dispute) to match the standard engine's
    /// missing-tariff behaviour.
    #[must_use]
    pub fn check_msb_rechnung(
        pid: u32,
        sender_mp_id: &str,
        rechnung: &Rechnung,
        preisblatt_messung: Option<&rubo4e::current::PreisblattMessung>,
        eingangsdatum: time::Date,
        config: &CheckConfig,
    ) -> CheckReport {
        Self::check_msb_rechnung_with_aufabschlaege(
            pid,
            sender_mp_id,
            rechnung,
            preisblatt_messung,
            &[],
            eingangsdatum,
            config,
        )
    }

    /// MSB-Rechnung (INVOIC 31003 / 31009) plausibility check with
    /// `AufAbschlag` validation.
    ///
    /// Runs the document stages of [`check`](Self::check) — Storno reference,
    /// period, Zahlungsziel, the 31003 send window, currency, position
    /// arithmetic, document total and Umsatzsteuer — prices against
    /// `PreisblattMessung` instead of `PreisblattNetznutzung`,
    /// and adds one check of its own:
    ///
    /// | # | Check | Source |
    /// |---|---|---|
    /// | — | Discount/surcharge positions are backed by a contracted `AufAbschlag` | WiM PRICAT 27001–27003 |
    ///
    /// `contracted_names` is the list of contracted AufAbschlag names from
    /// `PreisblattMessungRecord.auf_abschlaege` (pre-extracted by the caller).
    /// Pass `&[]` when absent (check 6 is then skipped, not disputed).
    pub fn check_msb_rechnung_with_aufabschlaege(
        pid: u32,
        sender_mp_id: &str,
        rechnung: &Rechnung,
        preisblatt_messung: Option<&rubo4e::current::PreisblattMessung>,
        contracted_names: &[String],
        eingangsdatum: time::Date,
        config: &CheckConfig,
    ) -> CheckReport {
        let mut findings = Vec::new();

        // Stages 1–7, identical to the standard pipeline — the 31003 send
        // window, the Zahlungsziel (`SG8 DTM+265`, Muss on 31003/31009) and the
        // Umsatzsteuer block (`TAX` 00058, Muss; § 14 Abs. 4 Nr. 8 UStG) among
        // them. Messstellenbetrieb is a taxable service at the regular rate, so
        // nothing about an MSB invoice exempts it from any of them.
        let computed_total =
            Self::document_stages(pid, rechnung, eingangsdatum, config, &mut findings);

        // Stage 8, against `PreisblattMessung.preispositionen`.
        let billing_date: time::Date = rechnung
            .billing_period()
            .map(|p| *p.start())
            .or_else(|| rechnung.rechnungsdatum_date())
            .unwrap_or_else(mako_fristen::heute);

        let published_prices: Vec<EuroAmount> = preisblatt_messung
            .and_then(|pm| pm.preispositionen.as_ref())
            .into_iter()
            .flatten()
            .flat_map(|pp| pp.preisstaffeln.iter().flatten())
            .filter_map(|ps| ps.preis)
            .filter_map(euro_from_decimal)
            .collect();

        if preisblatt_messung.is_none() {
            findings.push(Finding {
                kind: FindingKind::TariffNotFound,
                is_dispute: config.require_tariff,
                message: format!(
                    "Für {sender_mp_id} liegt zum {} kein Preisblatt Messung vor; die Preise \
                     wurden nicht geprüft.",
                    datum(billing_date),
                ),
                line_number: None,
                expected: None,
                actual: None,
                deviation_pct: None,
            });
        } else {
            let tol = config.tariff_tolerance_ppm;
            for pos in rechnung.rechnungspositionen.iter().flatten() {
                let Some(invoic_price) = pos.einzelpreis.wert_decimal().and_then(euro_from_decimal)
                else {
                    continue;
                };
                let (line_no, malo) = pos_ident(pos);

                if published_prices.is_empty() {
                    findings.push(Finding::warn(
                        FindingKind::TariffNotFound,
                        format!(
                            "Position {line_no} ({malo}): das Preisblatt Messung von \
                             {sender_mp_id} enthält keine Preisstaffeln; der Preis wurde nicht \
                             geprüft.",
                        ),
                        Some(line_no),
                        None,
                        Some(invoic_price),
                    ));
                    continue;
                }

                if !published_prices
                    .iter()
                    .any(|p| invoic_price.within_tolerance_ppm(*p, tol))
                {
                    let closest = *published_prices
                        .iter()
                        .min_by_key(|p| {
                            (i128::from(invoic_price.to_raw()) - i128::from(p.to_raw()))
                                .unsigned_abs()
                        })
                        .unwrap_or(&EuroAmount::ZERO);
                    findings.push(Finding::dispute(
                        FindingKind::TariffDeviation,
                        format!(
                            "Position {line_no} ({malo}): Einzelpreis {} EUR, das Preisblatt \
                             Messung von {sender_mp_id} zum {} nennt {} EUR (Toleranz {} %).",
                            de(invoic_price),
                            datum(billing_date),
                            de(closest),
                            prozent(tol as f64 / 10_000.0),
                        ),
                        Some(line_no),
                        Some(closest),
                        Some(invoic_price),
                    ));
                }
            }
        }

        // Check 6 — AufAbschlag: verify discount/surcharge positions are
        // contracted. `contracted_names` holds the names of the authorised
        // AufAbschlag entries from the MSB's PRICAT 27001–27003; with none of
        // them, check 6 is skipped.
        //
        // An empty entry is a substring of every description, so leaving one in
        // the set would pass every discount position — the opposite of what this
        // check does. Blank entries are dropped, and a set holding nothing else
        // skips the check as though none had been supplied.
        let name_set: std::collections::HashSet<String> = contracted_names
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !name_set.is_empty() {
            for pos in rechnung.rechnungspositionen.iter().flatten() {
                let net = pos.einzelpreis.wert_decimal().unwrap_or_default();
                if net >= rust_decimal::Decimal::ZERO {
                    continue; // Only check negative (discount) positions
                }
                let (line_no, malo) = pos_ident(pos);
                let description = pos.positionstext.as_deref().unwrap_or("").to_lowercase();

                let is_contracted = name_set
                    .iter()
                    .any(|name: &String| description.contains(name.as_str()));

                if !is_contracted {
                    findings.push(Finding::dispute(
                        FindingKind::TariffNotFound,
                        format!(
                            "Position {line_no} ({malo}): der Abschlag „{}“ ist durch keinen \
                             Auf-/Abschlag im Preisblatt Messung von {sender_mp_id} gedeckt.",
                            pos.positionstext.as_deref().unwrap_or("?"),
                        ),
                        Some(line_no),
                        None,
                        None,
                    ));
                }
            }
        }

        CheckReport::from_findings(pid, rechnung, findings, computed_total)
    }

    /// Arithmetic-only check for Stornorechnungen (cancellation invoices).
    ///
    /// Runs stages 1–6 — Storno reference, period, Zahlungsziel, currency,
    /// position arithmetic and document total. Stages 7 and 8 are skipped: a
    /// Stornierung carries the original invoice's negated amounts rather than
    /// new tariff positions, so there is no Preisblatt to compare against.
    ///
    /// Returns a `CheckReport` with outcome `AcceptedPartial` when all checks
    /// pass (represented as `Ok` in `CheckOutcome` — the `AcceptedPartial` label
    /// is set by `invoicd` when it detects a Storno outcome).
    ///
    /// Call this instead of `check()` when you know the invoice is a Storno
    /// as identified by [`is_cancellation`].
    ///
    /// # Example
    ///
    /// ```rust
    /// use invoic_checker::check::{CheckConfig, CheckOutcome, InvoicCheckEngine, is_cancellation};
    /// use rubo4e::current::Rechnung;
    ///
    /// let mut r = Rechnung::default();
    /// r.ist_storno = Some(true);
    /// r.original_rechnungsnummer = Some("31001-2026-001".to_owned());
    /// assert!(is_cancellation(31001, &r));
    ///
    /// // A Storno still states its own Umsatzsteuer: `TAX` and the header `MOA`
    /// // are Muss for 31004, so a reversal of a 19 % invoice reverses the tax
    /// // with it. Without this block the report disputes with `SteuerMissing`.
    /// r.gesamtsteuer = Some(rubo4e::current::Betrag {
    ///     wert: Some("-19.00".parse().unwrap()),
    ///     ..Default::default()
    /// });
    /// r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
    ///     steuersatz: Some("19".parse().unwrap()),
    ///     steuerwert: Some("-19.00".parse().unwrap()),
    ///     ..Default::default()
    /// }]);
    ///
    /// let eingang = time::macros::date!(2026 - 04 - 01);
    /// let report = InvoicCheckEngine::check_storno(31004, &r, eingang, &CheckConfig::default());
    /// assert_eq!(report.outcome, CheckOutcome::Ok);
    /// ```
    #[must_use]
    pub fn check_storno(
        pid: u32,
        rechnung: &Rechnung,
        eingangsdatum: time::Date,
        config: &CheckConfig,
    ) -> CheckReport {
        let mut findings = Vec::new();

        // Stage 1: Storno reference must be present.
        if rechnung
            .original_rechnungsnummer
            .as_deref()
            .is_none_or(|reference| reference.trim().is_empty())
        {
            findings.push(Finding::dispute(
                FindingKind::StorniertWithoutReference,
                "Die Stornorechnung nennt die Nummer der stornierten Rechnung nicht.",
                None,
                None,
                None,
            ));
        }

        // Stage 2: Period validity (same as full check).
        Self::check_periods(rechnung, &mut findings);

        // Stage 3: Zahlungsziel check.
        Self::check_zahlungsziel(pid, rechnung, eingangsdatum, config, &mut findings);

        // Stages 4-6: currency, arithmetic and total (still apply to Storno amounts).
        Self::check_waehrung(rechnung, &mut findings);
        Self::check_arithmetic(rechnung, config, &mut findings);
        let computed_total = Self::check_total(rechnung, config, &mut findings);

        // Stage 7: the Storno states its own tax. Verified against the imported
        // AHB: for 31004 the header `TAX` (Nr 00058) and `MOA` (00061/00062) are
        // **Muss** in both fv20260401 and fv20261001 — only the *position*-level
        // `TAX` (00044) is absent, which is why stage 8 below stays skipped and
        // this one does not. A Storno stating no Umsatzsteuer at all was
        // accepted, and it reverses an invoice that had to state one.
        //
        // The negated amounts are not an obstacle: `check_steuer` is entirely
        // sign-agnostic — it asserts `netto + steuer == brutto` and that the
        // breakdown sums to `gesamtsteuer`, both of which hold under negation.
        Self::check_steuer(rechnung, config, &mut findings);

        // Stage 8: SKIPPED — position-level `TAX` is not published for 31004.

        CheckReport::from_findings(pid, rechnung, findings, computed_total)
    }

    /// Z43 compares the invoice date with its original receipt (EBD 4.3 ch. 11.2.1.1 p. 700 and ch. 11.3.1.1 p. 707).
    #[must_use]
    pub fn mmm_future_issue_date(rechnung: &Rechnung, received: time::Date) -> Option<Finding> {
        let issued = mako_fristen::checked_in_berlin(rechnung.rechnungsdatum?)?.date();
        (issued > received).then(|| {
            Finding::dispute(
                FindingKind::InvoiceDateAfterReceipt,
                format!(
                    "Das Rechnungsdatum {} liegt nach dem Rechnungseingang am {}.",
                    datum(issued),
                    datum(received)
                ),
                None,
                None,
                None,
            )
        })
    }

    /// MMM settlement price check: validate that the Mehrmengen / Mindermengen
    /// positions of an MMM INVOIC (PIDs 31005, 31006, 31007, 31008) match the
    /// reference prices from the `marktd` MMMA store within tolerance.
    ///
    /// Called by the `invoicd` handler **after** the standard pipeline, when
    /// `mehr_ct_kwh` / `minder_ct_kwh` are available from `marktd`.
    ///
    /// Returns additional `Finding` objects to be merged into an existing
    /// `CheckReport`. Does not modify the existing findings.
    pub fn check_mmm_settlement(
        rechnung: &Rechnung,
        mehr_ct_kwh: rust_decimal::Decimal,
        minder_ct_kwh: rust_decimal::Decimal,
        config: &CheckConfig,
    ) -> Vec<Finding> {
        let tol = config.tariff_tolerance_ppm;

        // Convert reference prices from ct/kWh → EUR/kWh
        let ref_mehr = euro_from_decimal(mehr_ct_kwh / rust_decimal::Decimal::from(100));
        let ref_minder = euro_from_decimal(minder_ct_kwh / rust_decimal::Decimal::from(100));

        let mut findings = Vec::new();

        for pos in rechnung.rechnungspositionen.iter().flatten() {
            let Some(invoic_price) = pos.einzelpreis.wert_decimal().and_then(euro_from_decimal)
            else {
                continue;
            };
            let (line_no, malo) = pos_ident(pos);
            let text = pos.positionstext.as_deref().unwrap_or("").to_lowercase();
            let is_mehr = text.contains("mehrmengen");
            let is_minder = text.contains("mindermengen");
            if !is_mehr && !is_minder {
                continue;
            }
            let Some(ref_p) = (if is_mehr { ref_mehr } else { ref_minder }) else {
                continue;
            };

            if !invoic_price.within_tolerance_ppm(ref_p, tol) {
                let ref_raw = ref_p.to_raw() as f64;
                let pct = if ref_raw != 0.0 {
                    ((invoic_price.to_raw() as f64 - ref_raw) / ref_raw.abs() * 100.0).abs()
                } else {
                    0.0
                };
                let kind_str = if is_mehr {
                    "Mehrmengen"
                } else {
                    "Mindermengen"
                };
                findings.push(Finding {
                    kind: FindingKind::TariffDeviation,
                    is_dispute: config.require_tariff,
                    message: format!(
                        "Position {line_no} ({malo}): {kind_str}preis {} EUR/kWh weicht um {} % \
                         vom Referenzpreis der Mehr-/Mindermengenabrechnung {} EUR/kWh ab \
                         (Toleranz {} %).",
                        de(invoic_price),
                        prozent(pct),
                        de(ref_p),
                        prozent(tol as f64 / 10_000.0),
                    ),
                    line_number: Some(line_no),
                    expected: Some(ref_p),
                    actual: Some(invoic_price),
                    deviation_pct: Some(pct),
                });
            }
        }
        findings
    }
}

// ── Helper ────────────────────────────────────────────────────────────────────

/// A number as German text writes it: decimal comma (`31,20`). A finding's
/// message reaches the Rechnungssteller as the REMADV's Begründung.
fn de(x: impl std::fmt::Display) -> String {
    x.to_string().replace('.', ",")
}

/// A percentage with one decimal, decimal comma (`1,5`).
fn prozent(p: f64) -> String {
    de(format!("{p:.1}"))
}

/// A date as German text writes it: `31.03.2026`.
fn datum(d: time::Date) -> String {
    format!("{:02}.{:02}.{}", d.day(), u8::from(d.month()), d.year())
}

/// Extract a stable (line_number, malo_id) pair for error messages.
fn pos_ident(pos: &Rechnungsposition) -> (u32, &str) {
    let line_no = pos.positionsnummer.unwrap_or(0) as u32;
    // BO4E v202607 has no `lokations_id`; fall back to positionstext.
    let malo = pos.positionstext.as_deref().unwrap_or("-");
    (line_no, malo)
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    /// Every kind has its own German label, never its identifier: a label
    /// that repeated the variant name would put the Rust enum on a screen.
    #[test]
    fn every_finding_kind_has_its_own_german_label() {
        use FindingKind as K;
        let all = [
            K::PeriodInvalid,
            K::ArithmeticError,
            K::TotalMismatch,
            K::TariffDeviation,
            K::TariffNotFound,
            K::StorniertWithoutReference,
            K::ZahlungszielExceeded,
            K::ZahlungszielInvalid,
            K::ZahlungszielUnterschritten,
            K::ZahlungszielUeberschritten,
            K::RechnungZuSpaet,
            K::DienstleistungsfristUngeklaert,
            K::SteuerMissing,
            K::SteuerMismatch,
            K::WaehrungMismatch,
            K::ReverseChargeStatesTax,
            K::AngebotDeviation,
            K::AngebotPositionUnknown,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for k in all {
            let code = serde_json::to_value(k).expect("serializes");
            assert_ne!(code.as_str(), Some(k.bezeichnung()), "{k:?}");
            assert!(seen.insert(k.bezeichnung()), "{k:?} shares its label");
        }
    }

    use rubo4e::current::{
        Betrag, Menge, Mengeneinheit, Preis, Rechnung, Rechnungsposition, Zeitraum,
    };
    use rust_decimal::Decimal;

    use super::*;
    use crate::{amount::EuroAmount, tariff::InMemoryPreisblattStore};
    use rubo4e::current::{PreisblattNetznutzung, Preisposition, Preisstaffel};

    const SENDER: &str = "9900357000004";

    /// A receipt day well before every fixture's Zahlungsziel, so the
    /// 10-Werktage floor stays silent wherever a test is not about it.
    const EINGANG: time::Date = time::macros::date!(2020 - 01 - 01);

    fn betrag(eur: EuroAmount) -> Betrag {
        Betrag {
            wert: Some(Decimal::from_str_exact(&eur.to_string()).expect("valid decimal")),
            ..Default::default()
        }
    }

    /// Parse a `"YYYY-MM-DD"` string to `time::Date` (rubo4e v0.5 field type).
    fn parse_date(s: &str) -> time::Date {
        time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT)
            .expect("valid ISO date")
    }

    /// A market date as the `date-time` BO4E declares for `rechnungsdatum` and
    /// `faelligkeitsdatum`: midnight UTC, which is how a producer pins a value
    /// BDEW transmits as a bare `YYYYMMDD`.
    fn parse_dt(s: &str) -> time::OffsetDateTime {
        parse_date(s).midnight().assume_utc()
    }

    /// Parse a `"YYYY-MM-DD"` string to midnight UTC `OffsetDateTime`.
    fn periode(start: &str, end: &str) -> Zeitraum {
        Zeitraum {
            startdatum: Some(parse_date(start)),
            enddatum: Some(parse_date(end)),
            ..Default::default()
        }
    }

    fn make_pos(
        n: i64,
        malo: &str,
        qty: Option<&str>,
        price: Option<EuroAmount>,
        net: Option<EuroAmount>,
    ) -> Rechnungsposition {
        Rechnungsposition {
            positionsnummer: Some(n),
            // lokations_id removed in v202607; use positionstext for test ident.
            positionstext: Some(malo.to_owned()),
            lieferungszeitraum: Some(periode("2024-12-01", "2024-12-31")),
            positions_menge: qty.map(|q| Menge {
                wert: Some(Decimal::from_str_exact(q).expect("valid decimal literal")),
                einheit: Some(Mengeneinheit::Kwh),
                ..Default::default()
            }),
            einzelpreis: price.map(|pr| Preis {
                wert: Some(Decimal::from_str_exact(&pr.to_string()).expect("valid decimal")),
                ..Default::default()
            }),
            gesamtpreis: net.map(betrag),
            ..Default::default()
        }
    }

    fn make_rechnung(
        positions: Vec<Rechnungsposition>,
        gesamtnetto: Option<EuroAmount>,
    ) -> Rechnung {
        // Every fixture carries a lawful tax block: §14 Abs. 4 Nr. 8 UStG makes
        // it mandatory content, so an invoice without one is not a realistic
        // subject for the other checks — it is already a dispute.
        let netto =
            gesamtnetto.map(|n| Decimal::from_str_exact(&n.to_string()).unwrap_or_default());
        let steuer = netto.map(|n| {
            (n * Decimal::from(19) / Decimal::from(100))
                .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
        });
        Rechnung {
            rechnungsperiode: Some(periode("2024-12-01", "2024-12-31")),
            rechnungsdatum: Some(parse_dt("2025-01-15")),
            gesamtnetto: gesamtnetto.map(betrag),
            gesamtsteuer: steuer.map(|w| Betrag {
                wert: Some(w),
                ..Default::default()
            }),
            gesamtbrutto: netto.zip(steuer).map(|(n, t)| Betrag {
                wert: Some(n + t),
                ..Default::default()
            }),
            steuerbetraege: steuer.map(|w| {
                vec![rubo4e::current::Steuerbetrag {
                    steuerart: Some(rubo4e::current::Steuerart::Ust),
                    steuersatz: Some(Decimal::from(19)),
                    basiswert: netto,
                    steuerwert: Some(w),
                    ..Default::default()
                }]
            }),
            rechnungspositionen: if positions.is_empty() {
                None
            } else {
                Some(positions)
            },
            ..Default::default()
        }
    }

    fn empty_store() -> InMemoryPreisblattStore {
        InMemoryPreisblattStore::new()
    }

    fn seeded_store(price: EuroAmount) -> InMemoryPreisblattStore {
        use rust_decimal::Decimal;
        let mut store = InMemoryPreisblattStore::new();
        let einheitspreis = Decimal::from_str_exact(&price.to_string()).expect("valid decimal");
        let sheet = PreisblattNetznutzung {
            gueltigkeit: None,
            herausgeber: None,
            preispositionen: Some(vec![Preisposition {
                preisstaffeln: Some(vec![Preisstaffel {
                    preis: Some(einheitspreis),
                    ..Default::default()
                }]),
                ..Default::default()
            }]),
            ..Default::default()
        };
        store.insert(SENDER.to_owned(), sheet);
        store
    }

    // ── Period check ──────────────────────────────────────────────────────────

    #[test]
    fn period_start_gte_end_is_dispute() {
        let mut r = make_rechnung(vec![], None);
        r.rechnungsperiode = Some(periode("2024-12-31", "2024-12-01"));
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::PeriodInvalid)
        );
    }

    #[test]
    fn period_valid_no_finding() {
        let r = make_rechnung(vec![], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::PeriodInvalid)
        );
    }

    #[test]
    fn line_period_invalid_is_dispute() {
        let mut pos = make_pos(1, "DE001", None, None, None);
        // Override the lieferungszeitraum to an invalid range (start > end).
        pos.lieferungszeitraum = Some(periode("2024-12-31", "2024-12-01"));
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(report.has_dispute());
        assert_eq!(report.findings[0].line_number, Some(1));
    }

    // ── Arithmetic check ──────────────────────────────────────────────────────

    #[test]
    fn arithmetic_correct_no_finding() {
        // 1000 kWh × 0.03456 EUR/kWh = 34.56000 EUR
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(EuroAmount::from_raw(3_456)),
            Some(EuroAmount::from_raw(3_456_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError)
        );
    }

    #[test]
    fn arithmetic_mismatch_is_dispute() {
        // 1000 × 0.03456 = 34.56, but invoice says 40.00
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(EuroAmount::from_raw(3_456)),
            Some(EuroAmount::from_raw(4_000_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError)
        );
    }

    /// A charge priced per unit of time is quantity × time × price: `1` `H87`
    /// at `QTY+47`, three months at `QTY+136`, 15 EUR per month is 45 EUR
    /// (INVOIC MIG 2.8e 00035/00036, S. 42 f.).
    #[test]
    fn a_time_based_position_multiplies_by_its_time_quantity() {
        let mut pos = make_pos(
            1,
            "DE001",
            Some("1"),
            Some(EuroAmount::from_raw(1_500_000)),
            Some(EuroAmount::from_raw(4_500_000)),
        );
        if let Some(m) = pos.positions_menge.as_mut() {
            m.einheit = Some(Mengeneinheit::Stueck);
        }
        pos.zeitbezogene_menge = Some(Menge {
            wert: Some(Decimal::from(3)),
            einheit: Some(Mengeneinheit::Monat),
            ..Default::default()
        });
        let r = make_rechnung(vec![pos.clone()], None);
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError),
            "{:?}",
            report.findings
        );
        // Three months at 15 EUR stated as 15 EUR is a mismatch.
        pos.gesamtpreis = Some(betrag(EuroAmount::from_raw(1_500_000)));
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError)
        );
    }

    #[test]
    fn a_time_based_position_requires_a_representable_time_quantity() {
        for duration in [None, Some(Decimal::MAX)] {
            let mut pos = make_pos(
                7,
                "DE001",
                Some("2"),
                Some(EuroAmount::from_raw(100_000)),
                Some(EuroAmount::from_raw(200_000)),
            );
            pos.zeitbezogene_menge = Some(Menge {
                wert: duration,
                einheit: Some(Mengeneinheit::Monat),
                ..Default::default()
            });
            let invoice = make_rechnung(vec![pos], None);
            let mut findings = Vec::new();
            InvoicCheckEngine::check_arithmetic(&invoice, &CheckConfig::default(), &mut findings);
            assert!(matches!(
                findings.as_slice(),
                [Finding {
                    kind: FindingKind::ArithmeticError,
                    is_dispute: true,
                    line_number: Some(7),
                    ..
                }]
            ));
        }
    }

    /// A net is stated in cents (`MOA+203` `[930]`, INVOIC AHB 1.0b S. 20), so
    /// a product rounded to the cent is exact however small:
    /// 7.5 kWh × 0.0205 EUR = 0.15375 EUR is stated 0.15 EUR — 2.4 % off,
    /// beyond the relative tolerance, and still the lawful figure.
    #[test]
    fn a_net_rounded_to_the_cent_is_no_arithmetic_error() {
        let pos = make_pos(
            1,
            "DE001",
            Some("7.5"),
            Some(EuroAmount::from_raw(2_050)),
            Some(EuroAmount::from_raw(15_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn arithmetic_within_tolerance_no_finding() {
        // 1% tolerance: 34.56 vs 34.90 → ~0.98% deviation → no finding
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(EuroAmount::from_raw(3_456)),
            Some(EuroAmount::from_raw(3_490_000)),
        );
        let config = CheckConfig {
            arithmetic_tolerance_ppm: 10_000,
            ..Default::default()
        };
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(31001, SENDER, &r, &empty_store(), EINGANG, &config);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError)
        );
    }

    // ── Total check ───────────────────────────────────────────────────────────

    #[test]
    fn total_match_no_finding() {
        let pos = make_pos(
            1,
            "DE001",
            None,
            None,
            Some(EuroAmount::from_raw(3_456_000)),
        );
        let r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(3_456_000)));
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TotalMismatch)
        );
    }

    #[test]
    fn total_mismatch_is_warn() {
        let pos = make_pos(
            1,
            "DE001",
            None,
            None,
            Some(EuroAmount::from_raw(3_456_000)),
        );
        let r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(5_000_000)));
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(!report.has_dispute()); // warn only
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TotalMismatch)
        );
    }

    // ── Umsatzsteuer ──────────────────────────────────────────────────────────

    /// An invoice stating no tax is disputed, not merely flagged.
    ///
    /// §14 Abs. 4 Nr. 8 UStG makes the rate and the amount mandatory content.
    /// Paying an invoice without them means paying tax that cannot be recovered,
    /// which is the receiving LF's money.
    #[test]
    fn an_invoice_without_a_tax_block_is_disputed() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = None;
        r.gesamtbrutto = None;
        r.steuerbetraege = None;

        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMissing)
        );
    }

    /// A reverse charge states no tax, and that is correct rather than missing.
    #[test]
    fn a_reverse_charge_without_a_tax_amount_is_accepted() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::ZERO));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(100_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Rcv),
            steuersatz: Some(Decimal::ZERO),
            steuerwert: Some(Decimal::ZERO),
            ..Default::default()
        }]);

        let report = InvoicCheckEngine::check(
            31005,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMissing),
            "a §13b invoice states no tax by design: {:#?}",
            report.findings
        );
    }

    /// A reverse charge that states tax anyway is disputed.
    ///
    /// That tax is owed under §14c Abs. 1 UStG *and* undeductible, because the
    /// recipient owes it too under §13b — the worst of both.
    #[test]
    fn a_reverse_charge_stating_tax_is_disputed() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(19_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(119_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Rcv),
            steuersatz: Some(Decimal::ZERO),
            steuerwert: Some(Decimal::from(190)),
            ..Default::default()
        }]);

        let report = InvoicCheckEngine::check(
            31005,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ReverseChargeStatesTax)
        );
    }

    /// The gross must equal net plus tax.
    ///
    /// An invoice whose parts do not sum to its whole is the one error nobody
    /// catches by reading it.
    #[test]
    fn a_gross_that_does_not_equal_net_plus_tax_is_disputed() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(999_999)));

        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMismatch)
        );
    }

    /// A Stornorechnung passes the tax stage: every amount is negative, and the
    /// arithmetic holds with the signs.
    ///
    /// Every reversal `netzbilanzd` issues goes through this gate, so a stage
    /// that only reasons about positive amounts would block them all.
    #[test]
    fn a_storno_with_negative_amounts_passes_the_tax_stage() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(-100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(-100_000)));
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = Some("NNE-2026-000001".to_owned());
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(-19_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(-119_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Ust),
            steuersatz: Some(Decimal::from(19)),
            basiswert: Some(Decimal::from(-1)),
            steuerwert: Some(Decimal::from_str_exact("-0.19").expect("decimal")),
            ..Default::default()
        }]);

        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report.findings.iter().any(|f| {
                matches!(
                    f.kind,
                    FindingKind::SteuerMissing
                        | FindingKind::SteuerMismatch
                        | FindingKind::ReverseChargeStatesTax
                )
            }),
            "a reversal is a lawful document: {:#?}",
            report.findings
        );
    }

    // ── Tariff check ──────────────────────────────────────────────────────────

    #[test]
    fn no_tariff_warn_by_default() {
        // A realistic invoice, so the assertion isolates the tariff stage: an
        // empty document fails §14 UStG on its own and would dispute for that.
        let pos = make_pos(
            1,
            "DE001",
            None,
            None,
            Some(EuroAmount::from_raw(3_456_000)),
        );
        let r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(3_456_000)));
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(!report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffNotFound)
        );
    }

    #[test]
    fn no_tariff_dispute_when_required() {
        let config = CheckConfig {
            require_tariff: true,
            ..Default::default()
        };
        let r = make_rechnung(vec![], None);
        let report = InvoicCheckEngine::check(31001, SENDER, &r, &empty_store(), EINGANG, &config);
        assert!(report.has_dispute());
    }

    #[test]
    fn tariff_match_no_finding() {
        let price = EuroAmount::from_raw(3_456);
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(price),
            Some(EuroAmount::from_raw(3_456_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &seeded_store(price),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffDeviation)
        );
    }

    /// A price sheet stated in **tiers**, as BO4E states them: bounds on
    /// `staffelgrenzeVon` / `staffelgrenzeBis`, cheaper as the quantity grows.
    fn tiered_store() -> InMemoryPreisblattStore {
        use rust_decimal::Decimal;
        let mut store = InMemoryPreisblattStore::new();
        let tier = |von: i64, bis: Option<i64>, preis: &str| Preisstaffel {
            staffelgrenze_von: Some(Decimal::from(von)),
            staffelgrenze_bis: bis.map(Decimal::from),
            preis: Some(Decimal::from_str_exact(preis).expect("valid decimal")),
            ..Default::default()
        };
        store.insert(
            SENDER.to_owned(),
            PreisblattNetznutzung {
                gueltigkeit: None,
                herausgeber: None,
                preispositionen: Some(vec![Preisposition {
                    preisstaffeln: Some(vec![
                        tier(0, Some(1000), "0.30"),
                        tier(1001, Some(2000), "0.25"),
                        tier(2001, None, "0.20"),
                    ]),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        );
        store
    }

    /// A 500 kWh position billed at the **2001+** rate is a deviation.
    ///
    /// The tier is selected by the position's **quantity**, not by matching the
    /// billed price against any published tier: accepting whichever tier happens
    /// to match would let the cheapest tier price the smallest quantity and pass
    /// silently. `PreisstaffelSliceExt::select_for` picks the tier the quantity
    /// falls in, so the position is measured against 0.30 and disputed.
    #[test]
    fn a_position_billed_at_the_wrong_staffel_is_a_deviation() {
        let invoic_price = EuroAmount::from_raw(20_000); // 0.20 EUR/kWh — the 2001+ tier
        let pos = make_pos(
            1,
            "DE001",
            Some("500.0"), // …but only 500 kWh, which is the 0 – 1000 tier
            Some(invoic_price),
            Some(EuroAmount::from_raw(10_000_000)), // 500 × 0.20
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &tiered_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffDeviation),
            "500 kWh belongs in the 0 – 1000 tier at 0.30, not the 2001+ tier at 0.20"
        );
    }

    /// The tier the quantity really falls in passes.
    #[test]
    fn a_position_billed_at_its_own_staffel_is_clean() {
        let invoic_price = EuroAmount::from_raw(30_000); // 0.30 EUR/kWh
        let pos = make_pos(
            1,
            "DE001",
            Some("500.0"),
            Some(invoic_price),
            Some(EuroAmount::from_raw(15_000_000)), // 500 × 0.30
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &tiered_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffDeviation)
        );
    }

    /// BO4E's **gap rule**: a quantity between two tiers „rutscht in die obere
    /// Zone", so 1000.6 kWh bills at the `1001 – 2000` rate rather than matching
    /// no tier at all.
    #[test]
    fn a_quantity_in_the_gap_between_two_staffeln_bills_at_the_upper_one() {
        let invoic_price = EuroAmount::from_raw(25_000); // the 1001 – 2000 tier
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.6"),
            Some(invoic_price),
            Some(EuroAmount::from_raw(25_015_000)), // 1000.6 × 0.25
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &tiered_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffDeviation),
            "1000.6 falls between the tiers and rutscht in die obere Zone (1001 – 2000)"
        );
    }

    /// A breakdown that does not add up to `gesamtsteuer` is a dispute.
    ///
    /// The recipient's Vorsteuerabzug comes from the per-rate entries and its
    /// payment from the total; when the two disagree the invoice is usable for
    /// neither. Checked since the rule became explicit in BO4E.
    #[test]
    fn a_tax_breakdown_that_does_not_sum_to_gesamtsteuer_is_a_dispute() {
        use rust_decimal::Decimal;
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000_000)));
        // gesamtsteuer says 19.00; the single entry says 5.00.
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(1_900_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(101_900_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Ust),
            steuersatz: Some(Decimal::from(19)),
            basiswert: Some(Decimal::from(1000)),
            steuerwert: Some(Decimal::from(5)),
            ..Default::default()
        }]);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMismatch),
            "a breakdown summing to 5.00 against a stated 19.00 must be disputed"
        );
    }

    /// **Invariant: the tax equals the rate applied to the base.**
    ///
    /// §14 Abs. 4 Nr. 8 UStG makes both the rate and the amount it produces
    /// mandatory content, and the recipient deducts the amount. The three checks
    /// around this one — presence, `netto + steuer = brutto`, and Σ breakdown =
    /// `gesamtsteuer` — are all satisfied by an invoice stating 19 % on a base of
    /// 10 000 with a Steuerwert of 100: it returns `Ok`, triggers an auto-REMADV
    /// 33001 and an auto-payment, and books 100 EUR of Vorsteuer where 1 900 is
    /// owed.
    #[test]
    fn a_tax_amount_that_is_not_the_rate_times_the_base_is_a_dispute() {
        use rust_decimal::Decimal;
        // netto 10 000, steuer 100, brutto 10 100 — internally consistent.
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(1_000_000_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(10_000_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(1_010_000_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Ust),
            steuersatz: Some(Decimal::from(19)),
            basiswert: Some(Decimal::from(10_000)),
            steuerwert: Some(Decimal::from(100)),
            ..Default::default()
        }]);

        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(
            report.outcome,
            CheckOutcome::Dispute,
            "19 % of 10 000 is 1 900, not 100: {:#?}",
            report.findings
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMismatch && f.is_dispute),
            "{:#?}",
            report.findings
        );
    }

    /// The same entry, stated correctly, is silent — including a rate of zero.
    #[test]
    fn a_tax_amount_that_is_the_rate_times_the_base_is_silent() {
        use rust_decimal::Decimal;
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(1_000_000_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(190_000_000)));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(1_190_000_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Ust),
            steuersatz: Some(Decimal::from(19)),
            basiswert: Some(Decimal::from(10_000)),
            steuerwert: Some(Decimal::from(1_900)),
            ..Default::default()
        }]);
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMismatch),
            "{:#?}",
            report.findings
        );
    }

    /// **Invariant: an oversized quantity is a finding, not a panic.**
    ///
    /// The unit price is range-checked on the way in and the quantity is not, so
    /// an absurd Menge reaches the multiplication unbounded. Aborting the
    /// request that validates it would make a counterparty document a remote
    /// denial of service on a message-processing path. It is a fact about the
    /// document, so it is reported as one.
    #[test]
    fn an_unrepresentable_line_product_is_reported_rather_than_panicking() {
        let pos = make_pos(
            1,
            "DE001",
            // 10^15 kWh at 1.00 EUR/kWh overflows the 5-dp fixed-point range.
            Some("1000000000000000"),
            Some(EuroAmount::from_raw(100_000)),
            Some(EuroAmount::from_raw(100_000)),
        );
        let r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError && f.is_dispute),
            "{:#?}",
            report.findings
        );
    }

    /// **Invariant: a blank contracted name authorises nothing.**
    ///
    /// `""` is a substring of every description, so a single blank entry in the
    /// PRICAT-derived set passed every discount position — the opposite of what
    /// check 6 is for. It is dropped, and the names beside it still decide.
    #[test]
    fn a_blank_contracted_name_does_not_authorise_every_discount() {
        let discount = |text: &str| {
            make_pos(
                1,
                text,
                Some("1.0"),
                Some(EuroAmount::from_raw(-500_000)),
                Some(EuroAmount::from_raw(-500_000)),
            )
        };
        let contracted = ["".to_owned(), "   ".to_owned(), "winterrabatt".to_owned()];
        let disputed = |text: &str| {
            let r = make_rechnung(vec![discount(text)], Some(EuroAmount::from_raw(-500_000)));
            InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
                31_009,
                SENDER,
                &r,
                None,
                &contracted,
                EINGANG,
                &CheckConfig::default(),
            )
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::TariffNotFound && f.is_dispute)
        };

        assert!(
            disputed("Nachlass Sondervereinbarung"),
            "the blank entry must not back a discount nothing else names"
        );
        assert!(
            !disputed("Winterrabatt Netznutzung"),
            "a contracted name still authorises its discount"
        );
    }

    // ── The MSB/WiM path runs the same document checks as every other ────────

    /// A WiM/MSB invoice (PIDs 31003 and 31009) that states **no Umsatzsteuer
    /// at all** is disputed, exactly as a Netznutzungsrechnung is.
    ///
    /// §14 Abs. 4 Nr. 8 UStG makes the rate and the amount mandatory content of
    /// every invoice, and the INVOIC AHB agrees: `TAX` Nr. 00058 and `MOA`
    /// Nr. 00061/00062 are **Muss** on 31003 and 31009 just as on 31001/31002.
    #[test]
    fn an_msb_invoice_without_a_tax_block_is_disputed() {
        let pos = make_pos(
            1,
            "Messstellenbetrieb",
            None,
            None,
            Some(EuroAmount::from_raw(100_000)),
        );
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = None;
        r.gesamtbrutto = None;
        r.steuerbetraege = None;

        let report = InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMissing && f.is_dispute),
            "an MSB invoice stating no Umsatzsteuer gives its recipient no \
             Vorsteuerabzug and must be disputed: {:#?}",
            report.findings
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
    }

    /// **A zero tax with a stated ground is not a missing tax.** A §13b
    /// reverse-charged MSB invoice states 0,00 EUR by design, and naming the
    /// ground is what distinguishes it from an invoice that simply omits the
    /// tax — so wiring the Umsatzsteuer stage into this path must not dispute
    /// it.
    #[test]
    fn a_reverse_charged_msb_invoice_is_not_a_missing_tax_block() {
        let pos = make_pos(
            1,
            "Messstellenbetrieb",
            None,
            None,
            Some(EuroAmount::from_raw(100_000)),
        );
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::ZERO));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(100_000)));
        r.steuerbetraege = Some(vec![rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Rcv),
            steuersatz: Some(Decimal::ZERO),
            steuerwert: Some(Decimal::ZERO),
            ..Default::default()
        }]);

        let report = InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report.findings.iter().any(|f| matches!(
                f.kind,
                FindingKind::SteuerMissing | FindingKind::ReverseChargeStatesTax
            )),
            "a §13b invoice states no tax by design: {:#?}",
            report.findings
        );
    }

    /// A Fälligkeitsdatum before the invoice date is a dispute on the MSB path
    /// too. `SG8 DTM+265` is **Muss** on 31003 and 31009, so the date is there
    /// to be checked.
    #[test]
    fn an_msb_invoice_due_before_it_was_issued_is_disputed() {
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000)));
        r.rechnungsdatum = Some(parse_dt("2026-07-15"));
        r.faelligkeitsdatum = Some(parse_dt("2026-07-01"));

        let report = InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ZahlungszielInvalid && f.is_dispute),
            "a due date before the invoice date must be disputed: {:#?}",
            report.findings
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
    }

    /// An operator's ceiling warns on the MSB path, as it does on the standard
    /// one — a warning, so the MSB can correct it.
    #[test]
    fn an_msb_invoice_beyond_the_operator_ceiling_warns() {
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000)));
        r.rechnungsdatum = Some(parse_dt("2026-07-01"));
        r.faelligkeitsdatum = Some(parse_dt("2026-09-01")); // 62 days

        let config = CheckConfig {
            max_zahlungsziel_days: Some(30),
            ..Default::default()
        };
        let report =
            InvoicCheckEngine::check_msb_rechnung(31_009, SENDER, &r, None, EINGANG, &config);
        let finding = report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::ZahlungszielExceeded)
            .unwrap_or_else(|| panic!("no ZahlungszielExceeded in {:#?}", report.findings));
        assert!(!finding.is_dispute, "ZahlungszielExceeded is a warning");
    }

    // ── WiM 31003 send window (Kap. 3.7.2 Nr. 1) ─────────────────────────────

    /// A Rechnung whose period ends and whose date is `days_after` Werktage on.
    fn wim_dienstleistung(period_end: &str, rechnungsdatum: &str) -> Rechnung {
        let mut r = make_rechnung(
            vec![Rechnungsposition {
                artikelnummer: Some(BdewArtikelnummer::Zaehleinrichtung),
                ..Default::default()
            }],
            Some(EuroAmount::from_raw(100_000_000)),
        );
        r.rechnungsperiode = Some(periode("2026-06-01", period_end));
        r.rechnungsdatum = Some(parse_dt(rechnungsdatum));
        r
    }

    fn late_findings(
        pid: u32,
        r: &Rechnung,
        receipt: time::Date,
        sector: Option<EmpfaengerSparte>,
    ) -> Vec<Finding> {
        let mut f = Vec::new();
        InvoicCheckEngine::check_wim_dienstleistung_frist(pid, r, receipt, sector, &mut f);
        f
    }

    /// The 20th Werktag after a 2026-06-30 period end is 2026-07-28.
    ///
    /// Computed from the BDEW calendar rather than asserted as a guess: the
    /// point of reading `vorlauf` is that the window and the calendar are one
    /// source, so the fixture derives the boundary the same way the check does.
    fn spaetester_uet(period_end: &str) -> time::Date {
        mako_fristen::add_werktage(
            parse_date(period_end),
            20,
            mako_fristen::HolidayCalendar::BdewMaKo,
        )
    }

    /// On the last lawful day there is no finding; one Werktag later there is.
    #[test]
    fn the_send_window_closes_on_the_twentieth_werktag() {
        let end = "2026-06-30";
        let last = spaetester_uet(end);
        let ok = wim_dienstleistung(end, &last.to_string());
        assert!(
            late_findings(31_003, &ok, last, Some(EmpfaengerSparte::Strom)).is_empty(),
            "the 20th Werktag itself is still inside the window"
        );

        let day_after =
            mako_fristen::add_werktage(last, 1, mako_fristen::HolidayCalendar::BdewMaKo);
        let late = wim_dienstleistung(end, &last.to_string());
        let f = late_findings(31_003, &late, day_after, Some(EmpfaengerSparte::Strom));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].kind, FindingKind::RechnungZuSpaet);
        assert!(
            !f[0].is_dispute,
            "lateness binds the sender; no tree refuses it"
        );
        assert!(
            f[0].message.contains("Kap. 3.7.2"),
            "the finding cites its Fundstelle: {}",
            f[0].message
        );
    }

    /// The window is read from `mako_fristen`, not restated here.
    ///
    /// A catalogued row that moves off 20 Werktage fails this test rather than
    /// leaving the check on a stale number — which is why the check looks the
    /// window up.
    #[test]
    fn the_window_comes_from_the_published_catalogue() {
        let row =
            mako_fristen::vorlauf::vorlauf("wim.rechnung-dienstleistungen").expect("catalogued");
        assert_eq!(
            row.shape,
            mako_fristen::vorlauf::VorlaufShape::LatestWerktageAfter(20),
            "WiM Teil 1 Kap. 3.7.2 Nr. 1 states 20 Werktage"
        );
        assert_eq!(row.pid, Some(31_003));
        assert_eq!(row.pid_gas, Some(31_003));
    }

    /// `invoicd` checks an inbound 31003 on the `PreisblattMessung` path,
    /// so the send window has to be measured there — the standard pipeline is
    /// not the door a 31003 comes through.
    #[test]
    fn a_31003_on_the_messung_path_is_measured_for_its_send_window() {
        let late = wim_dienstleistung("2026-06-30", "2027-01-15");
        let report = InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
            31_003,
            "9900000000001",
            &late,
            None,
            &[],
            parse_date("2027-01-15"),
            &mit_sparte(Some(EmpfaengerSparte::Strom)),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::RechnungZuSpaet),
            "a late 31003 passed the Messung path unmeasured: {:#?}",
            report.findings
        );
    }

    /// A Stornorechnung without its reference is disputed whichever door the
    /// invoice comes through — the Messung path runs the same document stages
    /// as the standard one.
    #[test]
    fn the_messung_path_runs_the_storno_reference_stage() {
        let mut r = wim_dienstleistung("2026-06-30", "2026-07-01");
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = None;
        let report = InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
            31_009,
            "9900000000001",
            &r,
            None,
            &[],
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::StorniertWithoutReference),
            "{:#?}",
            report.findings
        );
    }

    /// No other invoice family carries this window.
    ///
    /// 31009 is the one that could plausibly be confused with it, and its
    /// Fristen count *back* from the Zahlungsziel instead.
    #[test]
    fn only_31003_is_measured() {
        let very_late = wim_dienstleistung("2026-06-30", "2027-01-15");
        assert_eq!(
            late_findings(
                31_003,
                &very_late,
                parse_date("2027-01-15"),
                Some(EmpfaengerSparte::Strom)
            )
            .len(),
            1
        );
        for pid in [31_001, 31_002, 31_004, 31_005, 31_009, 31_011] {
            assert!(
                late_findings(pid, &very_late, EINGANG, Some(EmpfaengerSparte::Strom)).is_empty(),
                "PID {pid} does not publish the Kap. 3.7.2 window"
            );
        }
    }

    #[test]
    fn gas_purchase_uses_the_berlin_handover_and_original_receipt() {
        let mut invoice = wim_dienstleistung("2026-10-01", "2026-10-02");
        invoice.rechnungsperiode = None;
        let handover = |at: &str| rubo4e::current::ZusatzAttribut {
            name: Some("mako:invoic_execution_time".into()),
            wert: Some(at.into()),
            ..Default::default()
        };
        let start = handover("2026-09-30T22:00:00Z");
        invoice.zusatz_attribute = Some(vec![start.clone()]);
        let check = |invoice: &Rechnung, receipt| {
            InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
                31_003,
                "9807317000007",
                invoice,
                None,
                &[],
                receipt,
                &mit_sparte(Some(EmpfaengerSparte::Gas)),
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
        };
        let last = parse_date("2026-10-29");
        assert!(check(&invoice, last).is_empty());
        let late = check(&invoice, parse_date("2026-10-30"));
        let [finding] = &late[..] else {
            panic!("{late:?}")
        };
        assert_eq!(finding.kind, FindingKind::RechnungZuSpaet);
        assert!(!finding.is_dispute);
        for text in [
            "01.10.2026",
            "29.10.2026",
            "30.10.2026",
            "Gerätekauf",
            "WiM Gas 2.0 Kap. 4.7.2 Nr. 3",
        ] {
            assert!(finding.message.contains(text), "{}", finding.message);
        }
        let review = |invoice: &Rechnung, receipt| {
            let findings = check(invoice, receipt);
            assert!(
                matches!(findings.as_slice(), [f] if f.kind == FindingKind::DienstleistungsfristUngeklaert && !f.is_dispute),
                "{findings:?}"
            );
        };
        review(&invoice, parse_date("2026-09-30"));
        invoice.zusatz_attribute = Some(vec![handover("2026-09-30T21:59:00Z")]);
        review(&invoice, last);
        invoice.zusatz_attribute = Some(vec![start.clone(), start.clone()]);
        review(&invoice, last);
        invoice.rechnungsperiode = Some(periode("2026-10-01", "2026-10-02"));
        invoice.zusatz_attribute = Some(vec![start]);
        review(&invoice, last);
        invoice.zusatz_attribute = None;
        review(&invoice, last);
    }

    #[test]
    fn gas_reading_deadline_uses_the_stated_due_date_and_preserves_the_payment_floor() {
        use rubo4e::current::BdewArtikelnummer::ZusaetzlicheAblesung;
        let mut invoice = make_rechnung(
            vec![
                Rechnungsposition {
                    artikel_id: Some("9990001000186".into()),
                    ..Default::default()
                },
                Rechnungsposition {
                    artikelnummer: Some(ZusaetzlicheAblesung),
                    ..Default::default()
                },
            ],
            None,
        );
        invoice.rechnungsperiode = None;
        invoice.rechnungsdatum = Some(parse_dt("2026-10-01"));
        invoice.faelligkeitsdatum = Some(parse_dt("2026-10-23"));
        let check = |r: &Rechnung, receipt| {
            InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
                31_003,
                "9807317000007",
                r,
                None,
                &[],
                receipt,
                &CheckConfig {
                    empfaenger_sparte: Some(EmpfaengerSparte::Gas),
                    ..CheckConfig::default()
                },
            )
        };
        let due = parse_date("2026-10-23");
        for receipt in [due.previous_day().unwrap(), due] {
            let findings = check(&invoice, receipt).findings;
            assert!(findings.iter().all(|f| !matches!(
                f.kind,
                FindingKind::RechnungZuSpaet | FindingKind::DienstleistungsfristUngeklaert
            )));
            assert!(
                findings
                    .iter()
                    .any(|f| f.kind == FindingKind::ZahlungszielUnterschritten && f.is_dispute)
            );
        }
        let after = due.next_day().unwrap();
        let findings = check(&invoice, after).findings;
        let late = findings
            .iter()
            .find(|f| f.kind == FindingKind::RechnungZuSpaet)
            .unwrap();
        assert!(!late.is_dispute);
        assert!(late.message.contains(&datum(due)) && late.message.contains(&datum(after)));
        invoice.faelligkeitsdatum = None;
        let review = late_findings(31_003, &invoice, due, Some(EmpfaengerSparte::Gas));
        assert_eq!(review[0].kind, FindingKind::DienstleistungsfristUngeklaert);
        assert!(review[0].message.contains("DTM+265"));
    }

    #[test]
    fn a_gas_reading_deadline_requires_consistent_service_evidence_on_every_line() {
        use rubo4e::current::BdewArtikelnummer::{Abschlag, ZusaetzlicheAblesung};
        let reading = Rechnungsposition {
            artikel_id: Some("9990001000186".into()),
            artikelnummer: Some(ZusaetzlicheAblesung),
            ..Default::default()
        };
        let unidentified = Rechnungsposition {
            positionstext: Some("Zusätzliche Ablesung".into()),
            ..Default::default()
        };
        let general = Rechnungsposition {
            artikel_id: Some("9990001000615".into()),
            ..Default::default()
        };
        for lines in [
            vec![],
            vec![unidentified.clone()],
            vec![reading.clone(), unidentified],
            vec![general.clone(), reading.clone()],
            vec![Rechnungsposition {
                artikelnummer: Some(Abschlag),
                ..reading.clone()
            }],
            vec![Rechnungsposition {
                artikelnummer: Some(ZusaetzlicheAblesung),
                ..general
            }],
        ] {
            let invoice = make_rechnung(lines, None);
            let f = late_findings(
                31_003,
                &invoice,
                parse_date("2026-10-01"),
                Some(EmpfaengerSparte::Gas),
            );
            assert_eq!(f[0].kind, FindingKind::DienstleistungsfristUngeklaert);
        }
        let invoice = make_rechnung(vec![reading], None);
        let f = late_findings(
            31_003,
            &invoice,
            parse_date("2026-09-30"),
            Some(EmpfaengerSparte::Gas),
        );
        assert_eq!(f[0].kind, FindingKind::DienstleistungsfristUngeklaert);
        let f = late_findings(31_003, &invoice, parse_date("2026-10-01"), None);
        assert_eq!(f[0].kind, FindingKind::DienstleistungsfristUngeklaert);
    }

    #[test]
    fn a_missing_or_sector_specific_trigger_needs_review() {
        let mut invoice = wim_dienstleistung("2026-06-30", "2027-01-15");
        for sector in [None, Some(EmpfaengerSparte::Gas)] {
            let findings = late_findings(31_003, &invoice, EINGANG, sector);
            assert_eq!(
                findings[0].kind,
                FindingKind::DienstleistungsfristUngeklaert
            );
            assert!(!findings[0].kind.escalates_with_value());
        }
        invoice.rechnungsperiode = None;
        assert_eq!(
            late_findings(31_003, &invoice, EINGANG, Some(EmpfaengerSparte::Strom))[0].kind,
            FindingKind::DienstleistungsfristUngeklaert
        );
    }

    /// A breakdown that does add up passes — including one split across rates.
    #[test]
    fn a_tax_breakdown_split_across_rates_that_sums_is_clean() {
        use rust_decimal::Decimal;
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::from_raw(2_600_000))); // 26.00
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(102_600_000)));
        let entry = |satz: i64, basis: i64, wert: i64| rubo4e::current::Steuerbetrag {
            steuerart: Some(rubo4e::current::Steuerart::Ust),
            steuersatz: Some(Decimal::from(satz)),
            basiswert: Some(Decimal::from(basis)),
            steuerwert: Some(Decimal::from(wert)),
            ..Default::default()
        };
        r.steuerbetraege = Some(vec![entry(19, 100, 19), entry(7, 100, 7)]);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMismatch),
            "19 + 7 = 26, which is what gesamtsteuer states"
        );
    }

    #[test]
    fn tariff_deviation_is_dispute() {
        let tariff_price = EuroAmount::from_raw(3_456); // 0.03456 EUR/kWh (PRICAT)
        let invoic_price = EuroAmount::from_raw(4_000); // 0.04000 EUR/kWh (INVOIC, +15.7%)
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(invoic_price),
            Some(EuroAmount::from_raw(4_000_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &seeded_store(tariff_price),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffDeviation)
        );
    }

    /// Words only an English sentence carries — a finding's message reaches
    /// the Rechnungssteller as the REMADV's Begründung and must read German.
    const ENGLISCH: &[&str] = &[
        " the ", " is ", " but ", " does ", " not ", " of ", " for ", " no ", "Line ", "skipp",
        "Review", "Source:", "Verify",
    ];

    fn deutsch(findings: &[Finding]) {
        for f in findings {
            let text = format!(" {} ", f.message);
            for w in ENGLISCH {
                assert!(
                    !text.contains(w),
                    "{:?} reads English ({w:?}): {}",
                    f.kind,
                    f.message
                );
            }
        }
    }

    /// A price deviation names, in German, the price stated and the price the
    /// Preisblatt gives — decimal comma, as the counterparty reads it.
    #[test]
    fn a_tariff_deviation_reads_german_with_both_prices() {
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(EuroAmount::from_raw(4_000)),
            Some(EuroAmount::from_raw(4_000_000)),
        );
        let r = make_rechnung(vec![pos], None);
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &seeded_store(EuroAmount::from_raw(3_456)),
            EINGANG,
            &CheckConfig::default(),
        );
        let f = report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::TariffDeviation)
            .expect("a deviation");
        assert!(f.message.contains("0,04000"), "{}", f.message);
        assert!(f.message.contains("0,03456"), "{}", f.message);
        assert!(f.message.starts_with("Position 1"), "{}", f.message);
        deutsch(&report.findings);
    }

    /// Every finding the checker's own paths raise reads German: an arithmetic
    /// error and a total mismatch, a missing tax, an invalid, an overlong and
    /// a too-short Zahlungsziel, an inverted period, a Storno without reference, a missing
    /// Preisblatt and a late WiM invoice.
    #[test]
    fn every_finding_message_reads_german() {
        let mut gesehen = std::collections::BTreeSet::new();
        let mut pruefe = |report: CheckReport| {
            deutsch(&report.findings);
            for f in &report.findings {
                gesehen.insert(format!("{:?}", f.kind));
            }
        };
        let cfg = CheckConfig::default();

        // Arithmetic, total, Preisblatt missing.
        let pos = make_pos(
            1,
            "DE001",
            Some("1000.0"),
            Some(EuroAmount::from_raw(3_456)),
            Some(EuroAmount::from_raw(4_000_000)),
        );
        let r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(9_000_000)));
        pruefe(InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &cfg,
        ));

        // No tax at all; Zahlungsziel before the invoice date; inverted period.
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = None;
        r.steuerbetraege = None;
        r.gesamtbrutto = None;
        r.faelligkeitsdatum = Some(parse_dt("2025-01-01"));
        r.rechnungsperiode = Some(periode("2024-12-31", "2024-12-01"));
        pruefe(InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &cfg,
        ));

        // Overlong and too short a Zahlungsziel; Storno without reference;
        // late WiM invoice.
        let mut r = make_rechnung(vec![], Some(EuroAmount::from_raw(100_000)));
        r.rechnungsdatum = Some(parse_dt("2026-07-01"));
        r.faelligkeitsdatum = Some(parse_dt("2026-09-01"));
        let mit_obergrenze = CheckConfig {
            max_zahlungsziel_days: Some(30),
            ..CheckConfig::default()
        };
        pruefe(InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            EINGANG,
            &mit_obergrenze,
        ));
        r.faelligkeitsdatum = Some(parse_dt("2026-07-02"));
        pruefe(InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            time::macros::date!(2026 - 07 - 01),
            &cfg,
        ));
        let mut r = wim_dienstleistung("2026-06-30", "2026-07-01");
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = None;
        pruefe(InvoicCheckEngine::check_msb_rechnung_with_aufabschlaege(
            31_009,
            SENDER,
            &r,
            None,
            &[],
            EINGANG,
            &cfg,
        ));
        pruefe(InvoicCheckEngine::check(
            31003,
            SENDER,
            &wim_dienstleistung("2026-06-30", "2026-09-30"),
            &empty_store(),
            EINGANG,
            &cfg,
        ));

        for kind in [
            "ArithmeticError",
            "TotalMismatch",
            "TariffNotFound",
            "SteuerMissing",
            "ZahlungszielInvalid",
            "ZahlungszielExceeded",
            "ZahlungszielUnterschritten",
            "PeriodInvalid",
            "StorniertWithoutReference",
        ] {
            assert!(gesehen.contains(kind), "no {kind} raised: {gesehen:?}");
        }
    }

    #[test]
    fn clean_invoice_outcome_is_ok() {
        let price = EuroAmount::from_raw(3_456);
        let net = EuroAmount::from_raw(3_456_000);
        let pos = make_pos(1, "DE001", Some("1000.0"), Some(price), Some(net));
        let r = make_rechnung(vec![pos], Some(net));
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &seeded_store(price),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Ok);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn pid_is_carried_in_report() {
        let r = make_rechnung(vec![], None);
        let report = InvoicCheckEngine::check(
            31005,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.pid, 31005);
    }

    // ── Stornierung tests ─────────────────────────────────────────────────────

    #[test]
    fn stornierung_with_reference_skips_tariff_check() {
        // A valid Storno: ist_storno=true + original_rechnungsnummer present.
        // Tariff stage must be skipped — no TariffNotFound finding expected.
        let price = EuroAmount::from_raw(3_456);
        let net = EuroAmount::from_raw(3_456_000);
        let pos = make_pos(1, "DE001", Some("1000.0"), Some(price), Some(net));
        let mut r = make_rechnung(vec![pos], Some(net));
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = Some("31001-2025-0042".to_owned());

        // Empty tariff store — would produce TariffNotFound if tariff stage ran.
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(
            report.outcome,
            CheckOutcome::Ok,
            "Storno with valid ref + correct arithmetic should be Ok"
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::TariffNotFound),
            "Tariff stage must be skipped for Stornierung"
        );
    }

    #[test]
    fn stornierung_without_reference_is_dispute() {
        for (pid, flag) in [(31001, Some(true)), (31004, None), (31004, Some(false))] {
            let mut invoice = make_rechnung(vec![], None);
            invoice.ist_storno = flag;
            invoice.original_rechnungsnummer = None;
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &invoice,
                &empty_store(),
                EINGANG,
                &CheckConfig::default(),
            );
            assert!(report.has_dispute());
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.kind == FindingKind::StorniertWithoutReference)
            );
        }
    }

    #[test]
    fn is_cancellation_predicate() {
        let mut r = Rechnung::default();
        assert!(
            !is_cancellation(31001, &r),
            "default Rechnung is not a Storno"
        );
        r.ist_storno = Some(true);
        assert!(is_cancellation(31001, &r), "ist_storno=true → is Storno");
        r.ist_storno = Some(false);
        assert!(!is_cancellation(31001, &r), "ist_storno=false → not Storno");
        for flag in [None, Some(false), Some(true)] {
            r.ist_storno = flag;
            assert!(is_cancellation(31004, &r));
        }
    }

    #[test]
    fn check_storno_clean_returns_ok() {
        let price = EuroAmount::from_raw(3_456);
        let net = EuroAmount::from_raw(3_456_000);
        let pos = make_pos(1, "DE001", Some("1000.0"), Some(price), Some(net));
        let mut r = make_rechnung(vec![pos], Some(net));
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = Some("31001-2025-0042".to_owned());

        let report = InvoicCheckEngine::check_storno(31004, &r, EINGANG, &CheckConfig::default());
        assert_eq!(report.outcome, CheckOutcome::Ok);
        assert!(report.findings.is_empty());
    }

    /// A Storno reverses an invoice that had to state Umsatzsteuer, so it states
    /// its own — and 31004 publishes the header `TAX` (Nr 00058) and `MOA`
    /// (00061/00062) as **Muss** in both imported Formatversionen. The Storno
    /// path skipped the Steuer stage entirely, so a reversal with no tax block
    /// at all was accepted.
    #[test]
    fn a_storno_without_a_tax_block_is_disputed() {
        let r = Rechnung {
            ist_storno: Some(true),
            original_rechnungsnummer: Some("31001-2026-001".to_owned()),
            ..Default::default()
        };

        let report = InvoicCheckEngine::check_storno(31_004, &r, EINGANG, &CheckConfig::default());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMissing),
            "a Storno stating no Umsatzsteuer must be disputed, got {:?}",
            report.findings
        );
    }

    /// The negated amounts are not an obstacle: `check_steuer` asserts
    /// `netto + steuer == brutto` and that the breakdown sums to `gesamtsteuer`,
    /// both of which hold under negation. A correctly-reversed Storno passes.
    #[test]
    fn a_storno_that_reverses_its_tax_is_accepted() {
        let r = Rechnung {
            ist_storno: Some(true),
            original_rechnungsnummer: Some("31001-2026-001".to_owned()),
            gesamtnetto: Some(betrag(EuroAmount::from_raw(-100_000))),
            gesamtsteuer: Some(betrag(EuroAmount::from_raw(-19_000))),
            gesamtbrutto: Some(betrag(EuroAmount::from_raw(-119_000))),
            steuerbetraege: Some(vec![rubo4e::current::Steuerbetrag {
                steuersatz: Some(Decimal::from(19)),
                steuerwert: Some(Decimal::from(-190)),
                ..Default::default()
            }]),
            ..Default::default()
        };

        let report = InvoicCheckEngine::check_storno(31_004, &r, EINGANG, &CheckConfig::default());
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::SteuerMissing),
            "a Storno that reverses its tax states one, got {:?}",
            report.findings
        );
    }

    /// Stating `0` is not the same as stating nothing, but with no breakdown and
    /// no reverse-charge entry it names no ground either — and that shape passed
    /// silently on every check path. It warns rather than disputes, because a
    /// §19 UStG Kleinunternehmer invoice may carry its ground in free text.
    #[test]
    fn zero_tax_with_no_stated_ground_is_reported() {
        let pos = make_pos(1, "DE001", None, None, Some(EuroAmount::from_raw(100_000)));
        let mut r = make_rechnung(vec![pos], Some(EuroAmount::from_raw(100_000)));
        r.gesamtsteuer = Some(betrag(EuroAmount::ZERO));
        r.gesamtbrutto = Some(betrag(EuroAmount::from_raw(100_000)));
        r.steuerbetraege = None;

        let mut findings = Vec::new();
        InvoicCheckEngine::check_steuer(&r, &CheckConfig::default(), &mut findings);
        let f = findings
            .iter()
            .find(|f| f.kind == FindingKind::SteuerMissing)
            .expect("zero tax with no ground is reported");
        assert!(
            !f.is_dispute,
            "a lawful §19 UStG invoice must not be refused outright"
        );
    }

    #[test]
    fn check_storno_without_reference_is_dispute() {
        let mut r = make_rechnung(vec![], None);
        r.ist_storno = Some(true);
        r.original_rechnungsnummer = None;

        let report = InvoicCheckEngine::check_storno(31004, &r, EINGANG, &CheckConfig::default());
        assert!(report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::StorniertWithoutReference)
        );
    }

    // ── Zahlungsziel tests ────────────────────────────────────────────────────

    /// Received Wednesday 2026-07-01; the tenth Werktag after it is
    /// Wednesday 2026-07-15 (no holiday in between).
    const EINGANG_MI: time::Date = time::macros::date!(2026 - 07 - 01);

    fn unterschritten(report: &CheckReport) -> Option<&Finding> {
        report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::ZahlungszielUnterschritten)
    }

    fn mit_zahlungsziel(rechnungsdatum: &str, faellig: &str) -> Rechnung {
        let mut r = make_rechnung(vec![], None);
        r.rechnungsdatum = Some(parse_dt(rechnungsdatum));
        r.faelligkeitsdatum = Some(parse_dt(faellig));
        r
    }

    /// GPKE Teil 2 Kap. 3.3.2 Nr. 1: „Das Zahlungsziel darf 10 WT nach Empfang
    /// der Rechnung nicht unterschreiten" — nine Werktage falls short of it.
    #[test]
    fn a_zahlungsziel_nine_werktage_after_receipt_is_disputed() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-14");
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG_MI,
            &CheckConfig::default(),
        );
        let finding = unterschritten(&report)
            .unwrap_or_else(|| panic!("no ZahlungszielUnterschritten in {:#?}", report.findings));
        assert!(finding.is_dispute, "a broken floor is a refusal");
        assert!(
            finding.message.contains("15.07.2026"),
            "{}",
            finding.message
        );
    }

    #[test]
    fn a_payment_floor_beyond_the_calendar_cannot_be_met() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-14");
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            time::Date::MAX,
            &CheckConfig::default(),
        );
        assert!(unterschritten(&report).is_some());
    }

    /// Ten Werktage is the floor itself, which the Zahlungsziel may equal.
    #[test]
    fn a_zahlungsziel_ten_werktage_after_receipt_passes() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-15");
        for pid in InvoicCheckEngine::ZAHLUNGSZIEL_MINDEST_PIDS {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            assert!(
                unterschritten(&report).is_none(),
                "{pid}: {:#?}",
                report.findings
            );
        }
    }

    /// The floor counts from the **receipt**, not from the Rechnungsdatum: an
    /// invoice dated 01.07. and due on its tenth Werktag still falls short when
    /// it arrives two days later.
    #[test]
    fn the_zahlungsziel_floor_counts_from_the_receipt() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-15");
        let report = InvoicCheckEngine::check_msb_rechnung(
            31_009,
            SENDER,
            &r,
            None,
            time::macros::date!(2026 - 07 - 03),
            &CheckConfig::default(),
        );
        assert!(unterschritten(&report).is_some(), "{:#?}", report.findings);
    }

    /// A Rückerstattung is not measured: `E_0406` reaches Prüfschritt 31 only
    /// from „Ist der fällige Betrag ≥ Null?" answered yes.
    #[test]
    fn a_refund_is_not_held_to_the_zahlungsziel_floor() {
        let mut r = mit_zahlungsziel("2026-07-01", "2026-07-02");
        r.zu_zahlen = Some(betrag(EuroAmount::from_raw(-100_000)));
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG_MI,
            &CheckConfig::default(),
        );
        assert!(unterschritten(&report).is_none(), "{:#?}", report.findings);
    }

    fn mit_sparte(sparte: Option<EmpfaengerSparte>) -> CheckConfig {
        CheckConfig {
            empfaenger_sparte: sparte,
            ..CheckConfig::default()
        }
    }

    fn pruefe(pid: u32, r: &Rechnung, eingang: time::Date, config: &CheckConfig) -> CheckReport {
        InvoicCheckEngine::check(pid, SENDER, r, &empty_store(), eingang, config)
    }

    /// INVOIC AHB 1.0b `[24]` „Wert muss mindestens 10 WT nach Wert aus DTM+137
    /// DE2380 liegen" (S. 39): 31005 with a fälliger Betrag ≥ 0 (`[20]`) and
    /// 31007 — in either Sparte. Dated Wednesday 01.07.2026, the tenth Werktag
    /// is 15.07.; the ninth falls short.
    #[test]
    fn the_ahb_floor_holds_an_mmm_rechnung_to_ten_werktage_after_its_date() {
        for pid in InvoicCheckEngine::AHB_MINDESTFRIST_PIDS {
            for sparte in [
                None,
                Some(EmpfaengerSparte::Strom),
                Some(EmpfaengerSparte::Gas),
            ] {
                let cfg = mit_sparte(sparte);
                let r = mit_zahlungsziel("2026-07-01", "2026-07-14");
                let report = pruefe(pid, &r, EINGANG_MI, &cfg);
                let finding = unterschritten(&report).unwrap_or_else(|| {
                    panic!(
                        "{pid} {sparte:?}: no ZahlungszielUnterschritten in {:#?}",
                        report.findings
                    )
                });
                assert!(finding.is_dispute, "{pid}");
                assert!(
                    finding.message.contains("Rechnungsdatum"),
                    "{}",
                    finding.message
                );

                let r = mit_zahlungsziel("2026-07-01", "2026-07-15");
                assert!(
                    unterschritten(&pruefe(pid, &r, EINGANG_MI, &cfg)).is_none(),
                    "{pid} {sparte:?}: ten Werktage is the floor itself"
                );
            }
        }
    }

    /// The AHB floor counts from the Rechnungsdatum (`DTM+137`), not the
    /// receipt: an MMM-Rechnung received a week late is still measured from
    /// the date it bears.
    #[test]
    fn the_ahb_floor_counts_from_the_rechnungsdatum() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-15");
        let report = pruefe(
            31_005,
            &r,
            time::macros::date!(2026 - 07 - 08),
            &CheckConfig::default(),
        );
        assert!(unterschritten(&report).is_none(), "{:#?}", report.findings);
    }

    /// `[20]` gates 31005's floor on a fälliger Betrag ≥ 0; 31007 has no sign
    /// branch.
    #[test]
    fn the_ahb_floor_follows_the_sign_where_the_ahb_branches_on_it() {
        let mut r = mit_zahlungsziel("2026-07-01", "2026-07-02");
        r.zu_zahlen = Some(betrag(EuroAmount::from_raw(-100_000)));
        let cfg = CheckConfig::default();
        assert!(unterschritten(&pruefe(31_005, &r, EINGANG_MI, &cfg)).is_none());
        assert!(unterschritten(&pruefe(31_007, &r, EINGANG_MI, &cfg)).is_some());
    }

    /// 31001–31003 carry `[24]` only for a Gas recipient (`[493]`, S. 16). A
    /// 31003 is not in the receipt-anchored floor's process descriptions for
    /// this case, so it isolates the AHB row: Gas is held to it, Strom and an
    /// unknown Sparte are not.
    #[test]
    fn the_gas_rows_of_the_ahb_floor_apply_only_to_a_known_gas_recipient() {
        // Received before it is dated, so the receipt floor (31003 is on it)
        // is met and only the Rechnungsdatum anchor can fall short.
        let frueh = time::macros::date!(2026 - 06 - 01);
        let r = mit_zahlungsziel("2026-07-01", "2026-07-14");
        for pid in InvoicCheckEngine::AHB_MINDESTFRIST_GAS_PIDS {
            assert!(
                unterschritten(&pruefe(
                    pid,
                    &r,
                    frueh,
                    &mit_sparte(Some(EmpfaengerSparte::Gas))
                ))
                .is_some(),
                "{pid}: Gas"
            );
            for sparte in [None, Some(EmpfaengerSparte::Strom)] {
                assert!(
                    unterschritten(&pruefe(pid, &r, frueh, &mit_sparte(sparte))).is_none(),
                    "{pid}: {sparte:?}"
                );
            }
        }
    }

    /// `[493] ∧ [21] ∧ [25]` (S. 16): a 31003 Rückerstattung to a Gas
    /// recipient is held to the ceiling; to a Strom or unknown one it is not.
    #[test]
    fn a_31003_refund_carries_the_ceiling_for_a_gas_recipient() {
        let r = rueckerstattung("2026-07-01", "2026-07-16");
        assert!(
            ueberschritten(&pruefe(
                31_003,
                &r,
                EINGANG_MI,
                &mit_sparte(Some(EmpfaengerSparte::Gas))
            ))
            .is_some()
        );
        for sparte in [None, Some(EmpfaengerSparte::Strom)] {
            assert!(
                ueberschritten(&pruefe(31_003, &r, EINGANG_MI, &mit_sparte(sparte))).is_none(),
                "{sparte:?}"
            );
        }
    }

    /// No ceiling is published for an invoice the recipient pays, so none is
    /// checked unless the operator sets one.
    #[test]
    fn no_zahlungsziel_ceiling_is_checked_by_default() {
        let r = mit_zahlungsziel("2026-07-01", "2026-09-01");
        let report = InvoicCheckEngine::check(
            31002,
            SENDER,
            &r,
            &empty_store(),
            EINGANG_MI,
            &CheckConfig::default(),
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ZahlungszielExceeded),
            "{:#?}",
            report.findings
        );
    }

    #[test]
    fn an_operator_ceiling_warns_beyond_it() {
        let r = mit_zahlungsziel("2026-07-01", "2026-09-01"); // 62 days
        let config = CheckConfig {
            max_zahlungsziel_days: Some(30),
            ..Default::default()
        };
        let report =
            InvoicCheckEngine::check(31002, SENDER, &r, &empty_store(), EINGANG_MI, &config);
        let finding = report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::ZahlungszielExceeded)
            .unwrap_or_else(|| panic!("no ZahlungszielExceeded in {:#?}", report.findings));
        assert!(
            !finding.is_dispute,
            "ZahlungszielExceeded is Warn, not Dispute"
        );

        let r = mit_zahlungsziel("2026-07-01", "2026-07-31"); // exactly 30 days
        let report =
            InvoicCheckEngine::check(31002, SENDER, &r, &empty_store(), EINGANG_MI, &config);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ZahlungszielExceeded),
            "the ceiling itself is within it"
        );
    }

    #[test]
    fn zahlungsziel_before_invoice_date_is_dispute() {
        let r = mit_zahlungsziel("2026-07-15", "2026-07-01");
        let report = InvoicCheckEngine::check(
            31001,
            SENDER,
            &r,
            &empty_store(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(report.has_dispute());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ZahlungszielInvalid),
            "pay_by before rechnungsdatum must produce ZahlungszielInvalid Dispute"
        );
    }

    fn ueberschritten(report: &CheckReport) -> Option<&Finding> {
        report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::ZahlungszielUeberschritten)
    }

    fn rueckerstattung(rechnungsdatum: &str, faellig: &str) -> Rechnung {
        let mut r = mit_zahlungsziel(rechnungsdatum, faellig);
        r.zu_zahlen = Some(betrag(EuroAmount::from_raw(-100_000)));
        r
    }

    /// `E_0406` Prüfschritt 34: „Zahlungsziel > 10 WT zum Rechnungsdatum".
    /// Dated Wednesday 01.07.2026, the eleventh Werktag is Thursday 16.07.
    #[test]
    fn a_refund_due_eleven_werktage_after_its_date_is_disputed() {
        let r = rueckerstattung("2026-07-01", "2026-07-16");
        for pid in InvoicCheckEngine::RUECKERSTATTUNG_HOECHSTFRIST_PIDS {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            let finding = ueberschritten(&report).unwrap_or_else(|| {
                panic!(
                    "{pid}: no ZahlungszielUeberschritten in {:#?}",
                    report.findings
                )
            });
            assert!(finding.is_dispute, "{pid}: a broken ceiling is a refusal");
            assert!(
                finding.message.contains("15.07.2026"),
                "{pid}: {}",
                finding.message
            );
        }
    }

    /// The tenth Werktag after the Rechnungsdatum is the ceiling itself.
    #[test]
    fn a_refund_due_ten_werktage_after_its_date_passes() {
        let r = rueckerstattung("2026-07-01", "2026-07-15");
        for pid in InvoicCheckEngine::RUECKERSTATTUNG_HOECHSTFRIST_PIDS
            .into_iter()
            .chain(InvoicCheckEngine::ZAHLUNGSZIEL_HOECHSTFRIST_STETS_PIDS)
        {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            assert!(
                ueberschritten(&report).is_none(),
                "{pid}: {:#?}",
                report.findings
            );
        }
    }

    /// The ceiling counts from the Rechnungsdatum, not the receipt: a refund
    /// received a week after it is dated is measured from the date it bears.
    #[test]
    fn the_refund_ceiling_counts_from_the_rechnungsdatum() {
        let r = rueckerstattung("2026-07-01", "2026-07-16");
        let report = InvoicCheckEngine::check(
            31_002,
            SENDER,
            &r,
            &empty_store(),
            time::macros::date!(2026 - 07 - 08),
            &CheckConfig::default(),
        );
        assert!(ueberschritten(&report).is_some(), "{:#?}", report.findings);
    }

    /// An invoice the recipient pays has a floor, not this ceiling — except
    /// where the AHB states `[25]` without a sign branch (31006, 31008).
    #[test]
    fn the_ceiling_follows_the_sign_where_the_ahb_branches_on_it() {
        let r = mit_zahlungsziel("2026-07-01", "2026-07-16");
        for pid in InvoicCheckEngine::RUECKERSTATTUNG_HOECHSTFRIST_PIDS {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            assert!(
                ueberschritten(&report).is_none(),
                "{pid}: {:#?}",
                report.findings
            );
        }
        for pid in InvoicCheckEngine::ZAHLUNGSZIEL_HOECHSTFRIST_STETS_PIDS {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            assert!(
                ueberschritten(&report).is_some(),
                "{pid}: {:#?}",
                report.findings
            );
        }
    }

    /// Neither a Stornorechnung nor a PID without `[25]` is measured.
    #[test]
    fn a_storno_and_an_unlisted_pid_carry_no_refund_ceiling() {
        let mut storno = rueckerstattung("2026-07-01", "2026-08-31");
        storno.ist_storno = Some(true);
        storno.original_rechnungsnummer = Some("R-1".to_owned());
        let report = InvoicCheckEngine::check(
            31_002,
            SENDER,
            &storno,
            &empty_store(),
            EINGANG_MI,
            &CheckConfig::default(),
        );
        assert!(ueberschritten(&report).is_none(), "{:#?}", report.findings);

        let r = rueckerstattung("2026-07-01", "2026-08-31");
        for pid in [31_003, 31_009, 31_011] {
            let report = InvoicCheckEngine::check(
                pid,
                SENDER,
                &r,
                &empty_store(),
                EINGANG_MI,
                &CheckConfig::default(),
            );
            assert!(
                ueberschritten(&report).is_none(),
                "{pid}: {:#?}",
                report.findings
            );
        }
    }

    // ── The ESA's price basis is its accepted Angebot ─────────────────────────

    /// An ESA-flavoured position: the same shape as `make_pos`, plus the
    /// `SG26 LIN` DE 7143 `Z09` Artikel-ID that joins it to the offer.
    fn esa_pos(n: i64, artikel_id: &str, price: EuroAmount) -> Rechnungsposition {
        Rechnungsposition {
            artikel_id: Some(artikel_id.to_owned()),
            ..make_pos(n, "ESA-Messprodukt", Some("1"), Some(price), Some(price))
        }
    }

    /// `EuroAmount` is fixed-point at 5 decimal places, so one cent is 1 000
    /// raw units.
    fn cents(n: i64) -> EuroAmount {
        EuroAmount::from_raw(n * 1_000)
    }

    fn agreed() -> Vec<(String, EuroAmount)> {
        vec![
            // Betriebspreis, per Tag.
            ("9990001100002".to_owned(), cents(1)),
            // Einrichtungspreis, per Stück.
            ("9990001100001".to_owned(), cents(2_500)),
        ]
    }

    /// The offer priced it, the invoice bills it, the two agree.
    #[test]
    fn an_invoice_matching_the_accepted_angebot_passes() {
        let r = make_rechnung(
            vec![
                esa_pos(1, "9990001100002", cents(1)),
                esa_pos(2, "9990001100001", cents(2_500)),
            ],
            Some(cents(2_501)),
        );
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &agreed(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(
            report.outcome,
            CheckOutcome::Ok,
            "clean ESA invoice: {:?}",
            report.findings
        );
        assert_eq!(report.pid, 31009);
    }

    /// A price the ESA never agreed to is a dispute — and this is the check an
    /// ESA had **no** substitute for: `PreisblattMessung` is the MSB's sheet
    /// toward NB and LF, and there is none for Kapitel-4.6 Messprodukte, so the
    /// Preisblatt path skipped price checking entirely.
    #[test]
    fn a_position_billed_above_the_agreed_price_is_disputed() {
        let r = make_rechnung(
            // Agreed 25.00, billed 40.00.
            vec![esa_pos(1, "9990001100001", cents(4_000))],
            Some(cents(4_000)),
        );
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &agreed(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
        let f = report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::AngebotDeviation)
            .expect("the deviation is reported");
        assert_eq!(f.expected, Some(cents(2_500)));
        assert_eq!(f.actual, Some(cents(4_000)));
        assert!(f.is_dispute);
    }

    /// The offer prices one to three Artikel-IDs per position block (QUOTES AHB
    /// 1.1a condition `[2042]`); a fourth on the invoice is a charge nobody
    /// agreed to, which is a different defect from a wrong price.
    #[test]
    fn an_artikel_id_the_angebot_never_priced_is_its_own_finding() {
        let r = make_rechnung(
            vec![esa_pos(1, "9990009900009", cents(500))],
            Some(cents(500)),
        );
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &agreed(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Dispute);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::AngebotPositionUnknown),
            "{:?}",
            report.findings
        );
    }

    /// No accepted offer on record is a gap in **mako's** records, not a defect
    /// in the MSB's invoice — so it warns and skips, never disputes. Disputing
    /// it would send a REMADV 33002 rejecting a correct invoice.
    #[test]
    fn a_missing_angebot_warns_rather_than_disputing() {
        let r = make_rechnung(vec![esa_pos(1, "9990001100002", cents(1))], Some(cents(1)));
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &[],
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Warn);
        let f = report
            .findings
            .iter()
            .find(|f| f.kind == FindingKind::TariffNotFound)
            .expect("the gap is reported");
        assert!(!f.is_dispute);
        assert!(f.message.contains("Angebot"), "{}", f.message);
    }

    /// DE 7143 admits `Z01` Artikelnummer beside `Z09` Artikel-ID, and an
    /// Artikelnummer names no offer position — so such a line is not comparable
    /// rather than wrong.
    #[test]
    fn a_position_without_an_artikel_id_is_skipped_not_disputed() {
        let r = make_rechnung(
            vec![make_pos(
                1,
                "Artikelnummer-Position",
                Some("1"),
                Some(cents(999)),
                Some(cents(999)),
            )],
            Some(cents(999)),
        );
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &agreed(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert_eq!(report.outcome, CheckOutcome::Warn);
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.kind != FindingKind::AngebotDeviation)
        );
    }

    /// The structural checks still run: an ESA invoice is an invoice.
    #[test]
    fn the_esa_path_still_checks_arithmetic_and_totals() {
        let r = make_rechnung(
            // 1 × 0.01 EUR billed as a 5.00 EUR line net.
            vec![Rechnungsposition {
                artikel_id: Some("9990001100002".to_owned()),
                ..make_pos(1, "ESA", Some("1"), Some(cents(1)), Some(cents(500)))
            }],
            Some(cents(500)),
        );
        let report = InvoicCheckEngine::check_esa_rechnung(
            SENDER,
            &r,
            &agreed(),
            EINGANG,
            &CheckConfig::default(),
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::ArithmeticError),
            "{:?}",
            report.findings
        );
    }
}

#[cfg(test)]
mod waehrung_tests {
    use super::{CheckConfig, FindingKind, InvoicCheckEngine};
    use rubo4e::current::{Betrag, Rechnung, Waehrungscode};
    use rust_decimal::dec;

    fn betrag(wert: rust_decimal::Decimal, waehrung: Waehrungscode) -> Option<Betrag> {
        Some(Betrag {
            wert: Some(wert),
            waehrung: Some(waehrung),
            ..Default::default()
        })
    }

    /// The arithmetic below this check reads every amount as EUR, so a
    /// mixed-currency invoice does not fail it — it *passes* it, wrongly.
    #[test]
    fn a_mixed_currency_invoice_is_disputed() {
        let mut findings = Vec::new();
        let r = Rechnung {
            gesamtnetto: betrag(dec!(300.00), Waehrungscode::Eur),
            gesamtsteuer: betrag(dec!(57.00), Waehrungscode::Eur),
            gesamtbrutto: betrag(dec!(357.00), Waehrungscode::Chf),
            ..Default::default()
        };
        InvoicCheckEngine::check_waehrung(&r, &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].kind, FindingKind::WaehrungMismatch);
        assert!(findings[0].is_dispute);
        // …and note the totals themselves reconcile, which is the point.
        assert_eq!(dec!(300.00) + dec!(57.00), dec!(357.00));
    }

    #[test]
    fn one_currency_throughout_is_silent() {
        let mut findings = Vec::new();
        let r = Rechnung {
            gesamtnetto: betrag(dec!(300.00), Waehrungscode::Eur),
            gesamtbrutto: betrag(dec!(357.00), Waehrungscode::Eur),
            ..Default::default()
        };
        InvoicCheckEngine::check_waehrung(&r, &mut findings);
        assert!(findings.is_empty());
    }

    /// **Invariant: the check reaches every field that names a currency.**
    ///
    /// A position or a Steuerbetrag denominated differently from the header is
    /// read as EUR by every later stage exactly as a header field would be — and
    /// it is the positions that carry the arithmetic the recipient pays from.
    #[test]
    fn a_position_or_tax_entry_in_another_currency_is_disputed() {
        use rubo4e::current::{Rechnungsposition, Steuerbetrag};

        let mut findings = Vec::new();
        let r = Rechnung {
            gesamtnetto: betrag(dec!(300.00), Waehrungscode::Eur),
            rechnungspositionen: Some(vec![Rechnungsposition {
                positionsnummer: Some(1),
                gesamtpreis: betrag(dec!(300.00), Waehrungscode::Chf),
                ..Default::default()
            }]),
            ..Default::default()
        };
        InvoicCheckEngine::check_waehrung(&r, &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].kind, FindingKind::WaehrungMismatch);

        let mut findings = Vec::new();
        let r = Rechnung {
            gesamtnetto: betrag(dec!(300.00), Waehrungscode::Eur),
            steuerbetraege: Some(vec![Steuerbetrag {
                waehrungscode: Some(Waehrungscode::Chf),
                ..Default::default()
            }]),
            ..Default::default()
        };
        InvoicCheckEngine::check_waehrung(&r, &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].kind, FindingKind::WaehrungMismatch);
    }

    /// A document that states no currency at all is not this check's business —
    /// BO4E makes the field optional, and there is nothing to disagree about.
    #[test]
    fn an_absent_currency_is_not_a_mismatch() {
        let mut findings = Vec::new();
        let r = Rechnung {
            gesamtnetto: Some(Betrag {
                wert: Some(dec!(300.00)),
                ..Default::default()
            }),
            ..Default::default()
        };
        InvoicCheckEngine::check_waehrung(&r, &mut findings);
        assert!(findings.is_empty());
        let _ = CheckConfig::default();
    }
}
