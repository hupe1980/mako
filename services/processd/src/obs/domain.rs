//! The read-model `processd` projects `de.mako.engine.*` events into, and the reports it
//! answers from.
//!
//! ## Two clocks, never one number
//!
//! Every MaKo process carries **two independent deadlines**, and conflating them
//! is the defect this module is shaped to prevent:
//!
//! | Clock | What it is | Where it comes from |
//! |---|---|---|
//! | **APERAK Frist** | the *technical* acknowledgement — 45 min Strom (Sonntag 12:00 for a Saturday arrival), next Werktag 12:00 Gas Folgeprozess, 3 Werktage Gas Initialprozess | `mako_fristen`; a missed one reaches no workflow and is makod's delivery-window alert, never this read model |
//! | **Antwortfrist** | the *business* answer — 11:00 of the 1. Werktag for a GPKE Anmeldung, 4 Werktage for a Gas Anmeldung, 3/5/7/1 WT for WiM Strom | `mako_fristen::antwort`, stored as [`ProcessProjection::deadline_at`]; a lapse the workflow observed arrives as `de.mako.engine.antwortfrist.abgelaufen` |
//!
//! They differ by orders of magnitude and they fail for different reasons: a
//! missed APERAK is a transport or validation fault, a missed Antwortfrist is a
//! business one. A KPI that reports the second under the first's name tells an
//! operator to look in the wrong place, and tells a regulator something untrue.
//! [`KpiReport`] therefore carries both, named for the clock each measures.

use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// Lifecycle state of a MaKo process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    /// `de.mako.engine.process.initiated` received — process started.
    Initiated,
    /// A technical acknowledgement arrived, or a business answer left further work pending.
    Running,
    /// `de.mako.engine.antwortfrist.abgelaufen` received — the GPKE / GeLi Gas
    /// workflow saw its business Antwortfrist lapse unanswered.
    AntwortfristAbgelaufen,
    /// `de.mako.engine.process.completed` received with a positive verdict — the
    /// process did what it set out to do.
    Completed,
    /// The counterparty refused: `de.mako.engine.aperak.rejected` (an ERC code), or a
    /// `de.mako.engine.process.completed` whose verdict is negative — an Ablehnung
    /// such as a 55003/55080 answering an Anmeldung.
    Rejected,
    /// The counterparty confirmed withdrawal of the original request.
    Cancelled,
    /// The process failed permanently.
    Failed,
}

impl ProcessState {
    /// The state a CloudEvent moves the process into, from its type and, for a
    /// `de.mako.engine.process.completed`, the verdict in its `data`.
    ///
    /// `de.mako.engine.process.completed` is one type for a Bestätigung and an
    /// Ablehnung (BK6-24-174 GPKE Teil 2: 55002/55078 confirm an Anmeldung,
    /// 55003/55080 refuse it): it says the process ended, and `data.accepted` /
    /// `data.outcome` say how. Keyed on the type alone, every refused Anmeldung
    /// reads as a supply that started. A completion that states no verdict is
    /// one that has no refusal to report — a Stammdatenänderung, a delivered
    /// Messwert — and is `Completed`.
    #[must_use]
    pub fn from_event(ce_type: &str, data: &serde_json::Value) -> Option<Self> {
        match ce_type {
            mako_events::mako::PROCESS_INITIATED => Some(Self::Initiated),
            mako_events::mako::PROCESS_DELIVERED
            | mako_events::mako::APERAK_ACCEPTED
            | mako_events::mako::PROCESS_ANSWERED => Some(Self::Running),
            mako_events::mako::APERAK_REJECTED => Some(Self::Rejected),
            mako_events::mako::ANTWORTFRIST_ABGELAUFEN => Some(Self::AntwortfristAbgelaufen),
            mako_events::mako::PROCESS_COMPLETED if data["outcome"] == "cancelled" => {
                Some(Self::Cancelled)
            }
            mako_events::mako::PROCESS_COMPLETED => Some(if verdict_is_negative(data) {
                Self::Rejected
            } else {
                Self::Completed
            }),
            mako_events::mako::PROCESS_FAILED => Some(Self::Failed),
            _ => None,
        }
    }

    /// The wire spelling, and the SQL literal.
    ///
    /// One function so a query, a filter and a JSON body cannot spell a state
    /// three ways. Casing drift is silent: a filter on a literal nothing stores
    /// counts zero, and zero rejections reads as perfect parity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Initiated => "initiated",
            Self::Running => "running",
            Self::AntwortfristAbgelaufen => "antwortfrist_abgelaufen",
            Self::Completed => "completed",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the wire spelling. `None` for anything else — a caller filtering on
    /// an unknown state must get no rows rather than every row.
    #[must_use]
    pub fn from_str_exact(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|st| st.as_str() == s)
    }

    /// Every state, for exhaustive guards.
    pub const ALL: [Self; 7] = [
        Self::Initiated,
        Self::Running,
        Self::AntwortfristAbgelaufen,
        Self::Completed,
        Self::Rejected,
        Self::Failed,
        Self::Cancelled,
    ];

    /// `true` for terminal states that will receive no further events.
    ///
    /// `AntwortfristAbgelaufen` is deliberately **not** terminal: a counterparty that
    /// let the Antwortfrist lapse can still answer late, and the process
    /// completes normally afterwards.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Rejected | Self::Failed | Self::Cancelled
        )
    }

    /// `true` when the process ended without doing what it set out to do.
    ///
    /// The STP denominator distinguishes this from [`Self::Completed`]; the
    /// numerator is completions alone.
    #[must_use]
    pub fn is_unsuccessful_ending(self) -> bool {
        matches!(self, Self::Rejected | Self::Failed | Self::Cancelled)
    }
}

/// Whether a completion's `data` states a negative verdict: `accepted: false`,
/// or `outcome: "rejected"`. Either one refusing is a refusal — a payload whose
/// two keys disagree must not be read as a confirmation.
fn verdict_is_negative(data: &serde_json::Value) -> bool {
    data.get("accepted").and_then(serde_json::Value::as_bool) == Some(false)
        || data.get("outcome").and_then(serde_json::Value::as_str) == Some("rejected")
}

/// Deadline risk classification for a live process.
///
/// Computed from `deadline_at` relative to `now()`. A process with no published
/// Antwortfrist has no `deadline_at` and is [`DeadlineRisk::Unknown`] — never
/// green, because "we have not read that Festlegung" and "there is time" are
/// different statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineRisk {
    /// The process has no dated business answer to assess.
    Unknown,
    /// More than [`AMBER_HOURS`] before the deadline.
    Green,
    /// Less than [`AMBER_HOURS`] before the deadline.
    Amber,
    /// The deadline has passed and the process is still open.
    Red,
}

/// How close to its Antwortfrist a process must be to read Amber.
///
/// A day of warning is the operating convention the deadline sweep window shares; it
/// is not a regulatory figure and nothing cites it as one.
pub const AMBER_HOURS: i64 = 24;

impl DeadlineRisk {
    /// Classify risk given the deadline and current UTC time.
    #[must_use]
    pub fn classify(deadline: OffsetDateTime, now: OffsetDateTime) -> Self {
        if now > deadline {
            Self::Red
        } else if (deadline - now).whole_hours() < AMBER_HOURS {
            Self::Amber
        } else {
            Self::Green
        }
    }

    /// Classify an optional deadline: absent means [`Self::Unknown`].
    #[must_use]
    pub fn classify_opt(deadline: Option<OffsetDateTime>, now: OffsetDateTime) -> Self {
        deadline.map_or(Self::Unknown, |d| Self::classify(d, now))
    }

    /// The wire spelling, and the SQL literal.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Red => "red",
        }
    }

    /// Parse the wire spelling, defaulting to [`Self::Unknown`].
    #[must_use]
    pub fn from_str_or_unknown(s: &str) -> Self {
        match s {
            "green" => Self::Green,
            "amber" => Self::Amber,
            "red" => Self::Red,
            _ => Self::Unknown,
        }
    }
}

/// The business answer on a recipient-specific IFTSTA 21029 leg.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
pub enum AnswerContext {
    /// The local party owes the decision.
    Owed,
    /// The addressed counterparty owes the decision.
    Expected,
    /// The addressed LF or NB receives a notice.
    Informational,
    /// The projection lacks consistent evidence of the addressed leg.
    Unresolved,
}

/// Per-process read-model projection.
///
/// One row per live or recently completed process, updated on every
/// `de.mako.engine.*` event `processd` receives.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessProjection {
    /// UUID — `subject` field of the originating CloudEvent.
    pub process_id: Uuid,
    /// BDEW Prüfidentifikator.
    pub pid: u32,
    /// Process family (e.g. `"gpke"`, `"geli-gas"`, `"wim"`).
    pub family: String,
    /// Workflow name from the `makoworkflow` CE extension
    /// (e.g. `"gpke-lf-anmeldung"`, `"wim-geraetewechsel"`).
    pub workflow_name: String,
    /// Current lifecycle state.
    pub state: ProcessState,
    /// 11-digit MaLo-ID, if present in the event payload.
    pub malo_id: Option<String>,
    /// MP-ID of the counterparty (NB/GNB/MSB).
    pub partner_mp_id: Option<String>,
    /// The operator's own Marktrolle in this process, from `marktrole` — which
    /// marktd derives from the workflow name (e.g. `"LF"`, `"NB"`) — not the
    /// counterparty's.
    pub mdm_role: Option<String>,
    /// Answer responsibility, unresolved when evidence is insufficient.
    pub answer_context: AnswerContext,
    /// Original addressed market transaction, when supplied by the initiating event.
    pub market_reference: Option<mako_service::market_reference::MarketReference>,
    /// The most human actor any of the process's events named
    /// (`makoakteur`); `None` until an event names one.
    pub eingriff: Option<mako_engine::envelope::Eingriffsklasse>,
    /// The **business Antwortfrist**, from `mako_fristen::antwort`.
    ///
    /// Absent on informational copies and when the Frist or its receipt anchor
    /// cannot be established. Only a dated process enters a breach sweep.
    ///
    /// RFC 3339 on the wire, so the REST and MCP surfaces state one deadline the
    /// same way. `time`'s derived `serde` format is not ISO 8601
    /// (`1970-01-01 00:00:00.0 +00:00:00`) and most parsers reject it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub deadline_at: Option<OffsetDateTime>,
    /// Citation for `deadline_at`, carried so an alert and a BNetzA answer can
    /// both name the Festlegung rather than asserting a number.
    pub deadline_source: Option<String>,
    /// Risk classification at the time of the last update.
    pub deadline_risk: DeadlineRisk,
    /// UTC timestamp of the first event seen for this process.
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// UTC timestamp of the most recently received event.
    #[serde(with = "time::serde::rfc3339")]
    pub last_event_at: OffsetDateTime,
    /// BDEW ERC error code when `state == Rejected` (e.g. `"E01"`, `"Z29"`).
    pub erc_code: Option<String>,
    /// Occurrence time of the recorded business answer.
    #[serde(with = "time::serde::rfc3339::option")]
    pub answered_at: Option<OffsetDateTime>,
    /// The Antwortcode the counterparty's business answer carried — `SG4
    /// STS+E01` DE 9013 on a UTILMD, `SG2 AJT` DE 4465 on an ORDRSP — as makod states it
    /// on `data.antwortcode`. Not the APERAK's `erc_code`: an APERAK refuses
    /// the message, this answers the business request.
    pub antwort_code: Option<String>,
    /// The tree or Codeliste the answer named for its code (`data.codeliste`,
    /// DE 1131 / DE 1082) — an `E_` tree or an `S_`/`G_` Codeliste. A code is
    /// worded only within it.
    pub antwort_codeliste: Option<String>,
    /// § 7a Abs. 5 EnWG parity flag: `true` when the initiating Lieferant is
    /// part of the same vertically integrated undertaking as this operator.
    ///
    /// Set on `de.mako.engine.process.initiated` for Lieferbeginn PIDs by comparing
    /// `data.new_supplier` against `[identity] verbundene_lieferanten`. It is the grouping
    /// key of the Gleichbehandlungsbericht evidence — see
    /// [`ParityGroup`].
    pub initiator_is_affiliate: bool,
    /// Tenant identifier — data-isolation key written to every database row.
    /// Typically the operator’s BDEW- or DVGW-Codenummer, but any stable unique string is valid.
    pub tenant: String,
}

/// Query filters for process projections.
#[derive(Debug, Clone)]
pub struct ObsQuery {
    pub state: Option<ProcessState>,
    pub pid: Option<u32>,
    pub family: Option<String>,
    pub document: Option<String>,
    pub transaction: Option<String>,
    pub answer_context: Option<AnswerContext>,
    pub partner_mp_id: Option<String>,
    pub mdm_role: Option<String>,
    /// Include only processes started on or after this time.
    pub since: Option<OffsetDateTime>,
    /// Tenant data-isolation key required for the projection query.
    pub tenant: Option<String>,
    /// Maximum number of results.
    pub limit: u32,
}

impl ObsQuery {
    /// A transaction number is scoped to its original document.
    pub fn validate(&self) -> Result<(), super::error::ObsError> {
        if let Some(pid) = self.pid {
            database_pid(pid)?;
        }
        let invalid = |s: &str| s.trim().is_empty() || s.chars().count() > 35;
        if self.document.as_deref().is_some_and(invalid)
            || self.transaction.as_deref().is_some_and(invalid)
            || (self.transaction.is_some() && self.document.is_none())
        {
            return Err(super::error::ObsError::InvalidReferenceFilter);
        }
        Ok(())
    }
}

pub(super) fn database_pid(pid: u32) -> Result<i32, super::error::ObsError> {
    i32::try_from(pid).map_err(|_| super::error::ObsError::InvalidPid)
}

impl Default for ObsQuery {
    fn default() -> Self {
        Self {
            state: None,
            pid: None,
            family: None,
            document: None,
            transaction: None,
            answer_context: None,
            partner_mp_id: None,
            mdm_role: None,
            since: None,
            tenant: None,
            limit: 100,
        }
    }
}

/// Process KPIs for one PID in one calendar period.
///
/// The two clocks of the module note are two separate fields. Nothing here
/// carries a regulatory target: the BNetzA publishes no numeric threshold for
/// any of these figures, so a target belongs to the operator's own escalation
/// policy and is configured, never asserted here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KpiReport {
    pub pid: u32,
    pub period_from: Date,
    pub period_to: Date,
    /// Processes whose `started_at` falls in the period.
    pub total_initiated: u64,
    pub total_completed: u64,
    pub total_rejected: u64,
    pub total_failed: u64,
    pub total_cancelled: u64,
    /// Processes currently in [`ProcessState::AntwortfristAbgelaufen`] — the
    /// lapse the workflow itself reported.
    pub total_antwortfrist_abgelaufen: u64,
    /// Processes that passed their **business Antwortfrist** without closing,
    /// or closed after it. Counted only where a Frist is published.
    pub total_frist_breached: u64,
    /// Processes in the period that carry a published Antwortfrist at all.
    ///
    /// The denominator of [`Self::frist_compliance_rate`]. Reported separately
    /// because a low count is the interesting number: it means most of the
    /// bucket is unmeasurable, not that most of it is compliant.
    pub total_with_frist: u64,
    /// `1 - total_frist_breached / total_with_frist`, or `None` when nothing in
    /// the bucket carries a published Frist.
    pub frist_compliance_rate: Option<f64>,
    /// Mean cycle time in hours (started → terminal), or `None` when nothing in
    /// the bucket has closed.
    pub avg_cycle_time_hours: Option<f64>,
    /// 95th-percentile cycle time in hours, or `None` when nothing has closed.
    pub p95_cycle_time_hours: Option<f64>,
    /// How the processes that **ended** in the period were handled — bucketed
    /// by the ending, not by `started_at` like the figures above.
    pub eingriff: EingriffReport,
}

/// Below this many ended processes a share is not served: four processes
/// make 25 % steps, and a share reads as a rate where it is an anecdote.
pub const MIN_FUER_ANTEIL: u64 = 20;

/// The definition every surface serving [`EingriffReport`] names beside it.
pub const EINGRIFF_DEFINITION: &str = "Gezählt werden Prozesse, die im Zeitraum geendet haben (completed, rejected, failed; nach dem Tag des Endes in Europe/Berlin), je einmal nach dem menschlichsten Akteur unter ihren Ereignissen: Person vor Freigabe nach Änderung vor Freigabe unverändert vor System. „Ohne Eingriff“: kein Ereignis hat eine Person verursacht. „Freigabe unverändert“: eine Person hat einen Vorschlag freigegeben, und Befehl und Inhalt (RFC 8785) glichen dem gespeicherten Vorschlag. Offene Prozesse zählen nicht. Anteile erst ab 20 beendeten Prozessen.";

/// Ended processes by their most human actor: the share that ran
/// without a person, per PID.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EingriffReport {
    /// Processes that ended in the period and name an actor — the denominator.
    pub beendet: u64,
    /// No event was caused by a person.
    pub ohne_eingriff: u64,
    /// A person approved a proposal unchanged.
    pub freigabe_unveraendert: u64,
    /// A person approved a proposal after changing it.
    pub freigabe_geaendert: u64,
    /// A person acted directly.
    pub person: u64,
    /// The four shares, served only from [`MIN_FUER_ANTEIL`] ended processes.
    pub anteile: Option<EingriffAnteile>,
    /// [`EINGRIFF_DEFINITION`].
    pub definition: String,
}

/// The four classes as shares of [`EingriffReport::beendet`], each in `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EingriffAnteile {
    pub ohne_eingriff: f64,
    pub freigabe_unveraendert: f64,
    pub freigabe_geaendert: f64,
    pub person: f64,
}

impl EingriffReport {
    /// The report over the four counts; shares only from [`MIN_FUER_ANTEIL`].
    #[must_use]
    pub fn from_counts(
        ohne_eingriff: u64,
        freigabe_unveraendert: u64,
        freigabe_geaendert: u64,
        person: u64,
    ) -> Self {
        let beendet = ohne_eingriff + freigabe_unveraendert + freigabe_geaendert + person;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a count of processes stays far below 2^52"
        )]
        let share = |n: u64| n as f64 / beendet as f64;
        Self {
            beendet,
            ohne_eingriff,
            freigabe_unveraendert,
            freigabe_geaendert,
            person,
            anteile: (beendet >= MIN_FUER_ANTEIL).then(|| EingriffAnteile {
                ohne_eingriff: share(ohne_eingriff),
                freigabe_unveraendert: share(freigabe_unveraendert),
                freigabe_geaendert: share(freigabe_geaendert),
                person: share(person),
            }),
            definition: EINGRIFF_DEFINITION.to_owned(),
        }
    }

    /// The count of one class.
    #[must_use]
    pub fn count(&self, klasse: mako_engine::envelope::Eingriffsklasse) -> u64 {
        use mako_engine::envelope::Eingriffsklasse;
        match klasse {
            Eingriffsklasse::System => self.ohne_eingriff,
            Eingriffsklasse::Freigabe => self.freigabe_unveraendert,
            Eingriffsklasse::FreigabeGeaendert => self.freigabe_geaendert,
            Eingriffsklasse::Person => self.person,
        }
    }
}

// ── § 7a Abs. 5 EnWG parity ──────────────────────────────────────────────────

/// One side of a parity comparison: the affiliate group or the third-party one.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[schemars(extend("additionalProperties" = false))]
pub struct ParityGroup {
    pub total: i64,
    pub completed: i64,
    pub rejected: i64,
    /// Processes that breached their published Antwortfrist.
    pub frist_breached: i64,
}

impl ParityGroup {
    /// Completion rate in \[0, 1\], or `None` for an empty group.
    ///
    /// `None` rather than `0.0`: an empty group has no rate, and a zero here
    /// reads as "we completed none of them".
    #[must_use]
    pub fn completion_rate(&self) -> Option<f64> {
        (self.total > 0).then(|| self.completed as f64 / self.total as f64)
    }

    /// Share of the group answered inside its published Antwortfrist, in
    /// \[0, 1\], or `None` for an empty group.
    ///
    /// The completion rate cannot carry the § 7a Abs. 5 question on its own: a
    /// rejection can be entirely legitimate, so two groups can complete at the
    /// same rate while one of them is routinely answered late. Missing a
    /// statutory window is discrimination the Gleichbehandlungsbericht is
    /// actually asked about, and it is the one axis of it mako can measure
    /// exactly, because the window comes from `mako-fristen` rather than from a
    /// judgement.
    #[must_use]
    pub fn frist_compliance_rate(&self) -> Option<f64> {
        (self.total > 0).then(|| 1.0 - (self.frist_breached as f64 / self.total as f64))
    }
}

/// The smallest group size at which a parity gap is worth stating.
///
/// Below it the comparison is noise: one affiliate process that happened to be
/// rejected reads as a 100-percentage-point gap. Not a regulatory figure.
pub const PARITY_MIN_SAMPLE: i64 = 10;

/// A parity comparison between affiliate- and third-party-initiated processes.
///
/// **Sign convention, stated once and used everywhere.** `gap_pp` is
/// `affiliate − third_party`, in percentage points. A **positive** gap means the
/// affiliate fared better, which is the discrimination concern § 6a / § 7a EnWG
/// exists to catch. `processd` reports the gap on three surfaces — the projection,
/// the CloudEvent and the MCP tool — and each reads it from here, because a
/// sign computed per surface is a sign that can disagree about which side was
/// favoured.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParityComparison {
    pub affiliate: ParityGroup,
    pub third_party: ParityGroup,
    /// `affiliate_rate − third_party_rate`, in percentage points, rounded to
    /// one decimal. `None` when either group is below [`PARITY_MIN_SAMPLE`] or
    /// empty — an unstatable gap, not a zero one.
    pub gap_pp: Option<f64>,
    /// The same comparison on [`ParityGroup::frist_compliance_rate`], under the
    /// same sign convention and the same minimum sample.
    ///
    /// Reported beside `gap_pp` rather than folded into it: they answer
    /// different questions and can point opposite ways — a group whose
    /// processes are all completed but half of them late is discriminated
    /// against in a way a completion rate cannot show.
    pub frist_gap_pp: Option<f64>,
}

impl ParityComparison {
    /// Compare two groups under the sign convention above.
    #[must_use]
    pub fn new(affiliate: ParityGroup, third_party: ParityGroup) -> Self {
        let statable =
            affiliate.total >= PARITY_MIN_SAMPLE && third_party.total >= PARITY_MIN_SAMPLE;
        let gap = |rate: fn(&ParityGroup) -> Option<f64>| -> Option<f64> {
            if !statable {
                return None;
            }
            let a = rate(&affiliate)?;
            let t = rate(&third_party)?;
            Some(((a - t) * 1000.0).round() / 10.0)
        };
        let gap_pp = gap(ParityGroup::completion_rate);
        let frist_gap_pp = gap(ParityGroup::frist_compliance_rate);
        Self {
            affiliate,
            third_party,
            gap_pp,
            frist_gap_pp,
        }
    }

    /// Which side the gap favours, when there is one.
    #[must_use]
    pub fn favours(&self) -> Option<&'static str> {
        match self.gap_pp? {
            g if g > 0.0 => Some("affiliate"),
            g if g < 0.0 => Some("third_party"),
            _ => Some("neither"),
        }
    }

    /// Whether **either** gap exceeds an **operator-configured** escalation
    /// threshold.
    ///
    /// `None` only when both are unstatable — a statable Frist gap is worth
    /// escalating on its own, and requiring both to be present would let the
    /// group with too few completions hide a Fristen disparity.
    ///
    /// The threshold is the operator's own number: no BNetzA publication sets
    /// one for either figure.
    #[must_use]
    pub fn exceeds(&self, threshold_pp: f64) -> Option<bool> {
        let over = |g: Option<f64>| g.map(|g| g.abs() >= threshold_pp);
        match (over(self.gap_pp), over(self.frist_gap_pp)) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(false) || b.unwrap_or(false)),
        }
    }
}

impl ProcessProjection {
    /// The BDEW's wording of [`Self::antwort_code`], read in the list the
    /// answer named ([`mako_pruefung::codes::lies`]).
    ///
    /// `None` when the answer named no list or the list does not publish the
    /// code: a code means something only within its tree — `A02` is four
    /// unrelated refusals across `E_0607`, `E_0622`, `E_0249` and `E_0250` —
    /// so a missing list is never answered from another one.
    #[must_use]
    pub fn bedeutung(&self) -> Option<&'static str> {
        mako_pruefung::codes::lies(
            self.antwort_codeliste.as_deref()?,
            self.antwort_code.as_deref()?,
        )
        .map(|c| c.bedeutung)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One type carries both answers, so the verdict decides the state: an
    /// Ablehnung (55003/55080) is a refusal, a Bestätigung (55002/55078) a
    /// completion, and a completion stating no verdict has none to report.
    #[test]
    fn a_completion_is_read_by_its_verdict() {
        let completed = mako_events::mako::PROCESS_COMPLETED;
        let read = |data| ProcessState::from_event(completed, &data);
        assert_eq!(
            read(serde_json::json!({ "accepted": false, "outcome": "rejected" })),
            Some(ProcessState::Rejected)
        );
        assert_eq!(
            read(serde_json::json!({ "outcome": "rejected" })),
            Some(ProcessState::Rejected)
        );
        assert_eq!(
            read(serde_json::json!({ "accepted": false })),
            Some(ProcessState::Rejected)
        );
        assert_eq!(
            read(serde_json::json!({ "pid": 44023, "outcome": "cancelled", "accepted": true })),
            Some(ProcessState::Cancelled)
        );
        // Two keys that disagree are not a confirmation.
        assert_eq!(
            read(serde_json::json!({ "accepted": true, "outcome": "rejected" })),
            Some(ProcessState::Rejected)
        );
        assert_eq!(
            read(serde_json::json!({ "accepted": true, "outcome": "accepted" })),
            Some(ProcessState::Completed)
        );
        assert_eq!(read(serde_json::json!({})), Some(ProcessState::Completed));
        assert_eq!(
            ProcessState::from_event(
                mako_events::mako::APERAK_ACCEPTED,
                &serde_json::json!({ "accepted": false })
            ),
            Some(ProcessState::Running),
            "only a completion carries the business verdict"
        );
    }

    fn answered(code: Option<&str>, codeliste: Option<&str>) -> ProcessProjection {
        ProcessProjection {
            process_id: Uuid::nil(),
            pid: 55_003,
            family: "gpke".into(),
            workflow_name: "gpke-lf-anmeldung".into(),
            state: ProcessState::Completed,
            malo_id: None,
            partner_mp_id: None,
            mdm_role: None,
            answer_context: AnswerContext::Unresolved,
            market_reference: None,
            eingriff: None,
            deadline_at: None,
            deadline_source: None,
            deadline_risk: DeadlineRisk::Unknown,
            started_at: OffsetDateTime::UNIX_EPOCH,
            last_event_at: OffsetDateTime::UNIX_EPOCH,
            erc_code: None,
            answered_at: None,
            antwort_code: code.map(str::to_owned),
            antwort_codeliste: codeliste.map(str::to_owned),
            initiator_is_affiliate: false,
            tenant: "t".into(),
        }
    }

    /// The counterparty's code is worded within the list its answer named,
    /// and nowhere else.
    #[test]
    fn an_answer_code_is_worded_only_within_the_list_it_named() {
        let anmeldung = answered(Some("A02"), Some("E_0622")).bedeutung();
        assert_eq!(
            anmeldung,
            mako_pruefung::codes::lookup("E_0622", "A02").map(|c| c.bedeutung)
        );
        assert!(anmeldung.is_some(), "E_0622 publishes A02");
        let abmeldung = answered(Some("A02"), Some("E_0607")).bedeutung();
        assert!(abmeldung.is_some(), "E_0607 publishes A02");
        assert_ne!(anmeldung, abmeldung, "one code, two trees, two meanings");

        assert_eq!(
            answered(Some("A02"), None).bedeutung(),
            None,
            "no list, no wording"
        );
        assert_eq!(answered(None, Some("E_0622")).bedeutung(), None);
        assert_eq!(
            answered(Some("Z99"), Some("E_0622")).bedeutung(),
            None,
            "unpublished code"
        );
        assert_eq!(
            answered(Some("A02"), Some("E_9999")).bedeutung(),
            None,
            "unknown list"
        );
    }

    #[test]
    fn state_wire_spellings_round_trip() {
        for s in ProcessState::ALL {
            assert_eq!(ProcessState::from_str_exact(s.as_str()), Some(s));
        }
        assert_eq!(ProcessState::from_str_exact("withdrawn"), None);
        assert_eq!(ProcessState::from_str_exact(""), None);
    }

    /// A missed APERAK is not the end of a process.
    #[test]
    fn a_lapsed_antwortfrist_is_not_terminal() {
        assert!(!ProcessState::AntwortfristAbgelaufen.is_terminal());
        assert!(ProcessState::Failed.is_terminal());
        assert!(ProcessState::Cancelled.is_terminal());
    }

    /// No deadline is not the same as plenty of time.
    #[test]
    fn an_absent_deadline_is_unknown_risk_not_green() {
        let now = OffsetDateTime::UNIX_EPOCH;
        assert_eq!(
            DeadlineRisk::classify_opt(None, now),
            DeadlineRisk::Unknown,
            "a PID with no published Frist must not read as healthy"
        );
    }

    /// The sign convention, pinned. Two surfaces disagreed about it.
    #[test]
    fn a_favoured_affiliate_is_a_positive_gap() {
        let c = ParityComparison::new(
            ParityGroup {
                total: 50,
                completed: 50,
                ..ParityGroup::default()
            },
            ParityGroup {
                total: 50,
                completed: 40,
                ..ParityGroup::default()
            },
        );
        assert_eq!(c.gap_pp, Some(20.0));
        assert_eq!(c.favours(), Some("affiliate"));
        assert_eq!(c.exceeds(5.0), Some(true));
    }

    #[test]
    fn a_favoured_third_party_is_a_negative_gap() {
        let c = ParityComparison::new(
            ParityGroup {
                total: 100,
                completed: 70,
                ..ParityGroup::default()
            },
            ParityGroup {
                total: 100,
                completed: 90,
                ..ParityGroup::default()
            },
        );
        assert_eq!(c.gap_pp, Some(-20.0));
        assert_eq!(c.favours(), Some("third_party"));
    }

    /// A group too small to compare yields no gap — not a gap of zero, and not
    /// a gap of a hundred points off one process.
    #[test]
    fn a_group_below_the_minimum_sample_states_no_gap() {
        let tiny = ParityGroup {
            total: 1,
            completed: 0,
            ..ParityGroup::default()
        };
        let big = ParityGroup {
            total: 100,
            completed: 96,
            ..ParityGroup::default()
        };
        let c = ParityComparison::new(tiny, big);
        assert_eq!(c.gap_pp, None);
        assert_eq!(c.favours(), None);
        assert_eq!(c.exceeds(5.0), None);
    }

    /// An empty group has no completion rate.
    #[test]
    fn an_empty_group_has_no_rate() {
        assert_eq!(ParityGroup::default().completion_rate(), None);
    }
}
