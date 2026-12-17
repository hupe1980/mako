//! The plane: event in, journaled agent run out.
//!
//! `agentplane` owns the session loop, the registry, durable execution, the
//! model providers and the MCP client. What agentd owns is the part agentplane
//! deliberately does not do: routing a CloudEvent type to the specialists that
//! subscribe to it.
//!
//! ## What runs where
//!
//! * **Routing** — [`Router`] matches an event type against each specialist's
//!   trigger patterns. agentplane has no notion of an event bus; this is mako's
//!   bridge from a `de.*` CloudEvent to `runtime.run(capability, payload)`.
//! * **The turn** — the runtime's tool-calling loop, driven entirely by the
//!   manifest: prompt, model pair, tool grants, ceilings and result schema.
//! * **Durability** — every model and tool call is a journaled effect, so a
//!   crash resumes from the last completed one. There is no dead-letter queue:
//!   a failed run has somewhere to go, which is back into itself.
//!
//! ## Fan-out
//!
//! When several specialists match one event they are independent opinions — a
//! billing event runs an anomaly check *and* a regulatory guard — so each gets
//! its own run and its own journal rather than sharing one. There is no
//! first-wins mode: abandoning an in-flight branch leaves a started effect with
//! no terminal record, which for a mutating tool call is an unrecoverable
//! unknown outcome.

use std::sync::Arc;

use agentplane::case::{CaseStore, EventStore, TaskStore, TimerStore};
use agentplane::core::{CaseId, PolicyEngine, TenantId};
use agentplane::journal::JournalStore;
use agentplane::keyring::KeyRing;
use agentplane::memory::MemoryStore;
use agentplane::runtime::{Admission, Agent, RunStatus, Runtime};
use serde_json::Value;
use tracing::{info, warn};

use crate::plane::{find_manifest, manifests};

/// Which compiled specialists a deployment activates.
///
/// Built from `[bundled_agents]`. Kept separate from the config type so the
/// router can be tested without constructing a whole `AgentdConfig`.
#[derive(Debug, Clone, Default)]
pub struct Activation {
    all: bool,
    names: Vec<String>,
}

impl Activation {
    /// Activate every specialist compiled into this binary.
    #[must_use]
    pub fn all() -> Self {
        Self {
            all: true,
            names: Vec::new(),
        }
    }

    /// Activate only the named specialists.
    #[must_use]
    pub fn named(names: Vec<String>) -> Self {
        Self { all: false, names }
    }

    /// Read the operator's choice from config.
    #[must_use]
    pub fn from_config(cfg: &crate::config::BundledAgentsConfig) -> Self {
        if cfg.enable_all {
            Self::all()
        } else {
            Self::named(cfg.enable.clone())
        }
    }

    /// Whether this specialist runs in this deployment.
    #[must_use]
    pub fn includes(&self, name: &str) -> bool {
        self.all || self.names.iter().any(|n| n == name)
    }

    /// Names enabled by the operator that match no compiled specialist.
    ///
    /// Returned rather than ignored: a typo, or a name from another role's
    /// build, would otherwise present as a specialist that simply never fires.
    fn unknown_names(&self) -> Vec<&str> {
        self.names
            .iter()
            .map(String::as_str)
            .filter(|n| !crate::builtin::all().any(|d| d.name == *n))
            .collect()
    }
}

/// One specialist's routing entry.
#[derive(Debug, Clone)]
pub struct Route {
    /// Specialist name, matching its manifest's `metadata.name`.
    pub name: &'static str,
    /// Capability the manifest provides — what `Runtime::start` is given.
    pub capability: String,
    /// CloudEvent type globs this specialist subscribes to.
    pub triggers: &'static [&'static str],
    /// How this specialist executes, read once from its manifest.
    pub execution: RouteExecution,
}

/// Execution shape exposed by the activated-agent inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteExecution {
    ToolCalling,
    Planned,
    Coded,
}

impl RouteExecution {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolCalling => "tool-calling",
            Self::Planned => "planned",
            Self::Coded => "coded",
        }
    }
}

/// Event type → specialists.
///
/// Built from the compiled trigger table and the embedded manifests, so a
/// specialist that subscribes to an event it has no manifest for is a startup
/// failure rather than an event that silently routes nowhere.
#[derive(Debug, Clone)]
pub struct Router {
    routes: Vec<Route>,
}

impl Router {
    /// Build the routing table, pairing each activated specialist with its
    /// manifest.
    ///
    /// `activated` decides which compiled specialists this deployment runs. A
    /// specialist that is compiled in but not activated is absent from the table
    /// and receives no events.
    ///
    /// # Errors
    ///
    /// Returns an error naming every specialist whose manifest is missing or
    /// unparseable, that declares no capability, or that is named in `enable`
    /// but compiled into no build — the last is usually a name belonging to
    /// another Marktrolle's role-scoped binary.
    pub fn build(activated: &Activation) -> Result<Self, String> {
        let mut routes = Vec::new();
        let mut problems = Vec::new();

        for name in activated.unknown_names() {
            problems.push(format!(
                "{name}: enabled in [bundled_agents] but not compiled into this binary"
            ));
        }

        for def in crate::builtin::all().filter(|d| activated.includes(d.name)) {
            let Some(embedded) = find_manifest(def.name) else {
                problems.push(format!("{}: no manifest", def.name));
                continue;
            };
            let m = embedded;
            match m.spec.capabilities.provides.first() {
                Some(cap) => routes.push(Route {
                    name: def.name,
                    capability: cap.to_string(),
                    triggers: def.trigger_patterns,
                    execution: match m.spec.execution.as_ref().map(|e| e.kind) {
                        Some(agentplane::manifest::ExecutionKind::Planned) => {
                            RouteExecution::Planned
                        }
                        Some(_) => RouteExecution::ToolCalling,
                        None => RouteExecution::Coded,
                    },
                }),
                None => problems.push(format!("{}: manifest provides no capability", def.name)),
            }
        }

        if problems.is_empty() {
            Ok(Self { routes })
        } else {
            Err(problems.join("; "))
        }
    }

    /// Specialists subscribing to `event_type`.
    #[must_use]
    pub fn matching(&self, event_type: &str) -> Vec<&Route> {
        self.routes
            .iter()
            .filter(|r| {
                r.triggers
                    .iter()
                    .any(|p| mako_events::matches(p, event_type))
            })
            .collect()
    }

    /// Every route, for health and inventory endpoints.
    #[must_use]
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// Whether any activated specialist subscribes to this event type.
    ///
    /// This is the **only** admission filter on `POST /webhook`. A second
    /// event-type list — one that must agree with the manifests and that nothing
    /// checks — is a subscription table with a second opinion, and an event it
    /// omits is answered `204 No Content` with nothing in any log distinguishing
    /// that from "no specialist subscribes".
    #[must_use]
    pub fn accepts(&self, event_type: &str) -> bool {
        self.routes.iter().any(|r| {
            r.triggers
                .iter()
                .any(|p| mako_events::matches(p, event_type))
        })
    }
}

/// The identity a redelivery of one CloudEvent keeps.
///
/// `POST /webhook` is at-least-once: an emitter retries until it sees a 2xx, so
/// the same message arrives more than once and must not start a second fan-out.
/// What makes two deliveries *the same message* is the CloudEvents pair
/// `(source, id)` — the standard's own uniqueness rule, and the one mako's
/// emitters hold stable across attempts (`mako_service`'s sender puts the
/// CloudEvent id in `webhook-id` for exactly this reason).
///
/// Borrowed rather than owned because every use is one dispatch's worth: this
/// exists to stop three `&str` parameters being transposed at a call site, not
/// to be stored.
#[derive(Debug, Clone, Copy)]
pub struct Envelope<'a> {
    /// CloudEvents `id`. Never empty — the door refuses an event without one,
    /// because an unset id arrives as `""` and `""` is a perfectly good
    /// admission key: the first message claims it and every later message is
    /// answered with the first one's run.
    pub id: &'a str,
    /// CloudEvents `source`. The producer half of the identity: an id is unique
    /// only within one emitter, so a bare id lets two services swallow each
    /// other's messages as apparent retries.
    pub source: &'a str,
    /// CloudEvents `type`, which the router matches against.
    pub event_type: &'a str,
}

impl Envelope<'_> {
    /// The admission key for **one specialist's** run of this event.
    ///
    /// Per specialist, not per event: one event fans out to several independent
    /// runs, so an event-wide key would admit the first specialist and answer
    /// every other one with its run.
    ///
    /// The `(source, id)` half is spelled the way agentplane spells it
    /// (`InboundEvent::dedup_key` — U+001F-joined), so the identity the buffer
    /// would use and the identity admission uses are the same string. They are
    /// deliberately not the same *table*: an event nobody subscribes to is
    /// dead-lettered by the sweep, and using the buffer as an idempotency
    /// ledger would spend that signal to buy deduplication.
    #[must_use]
    pub fn admission_key(&self, agent: &str) -> String {
        format!("{}\u{1f}{}\u{1f}{agent}", self.source, self.id)
    }
}

/// Why a `planned` specialist was not started.
///
/// One sentence, used by both doors. A planned agent compiles its plan — and
/// therefore its authorization graph — from trusted input alone, so a payload
/// with nothing this plane could re-validate leaves it nothing honest to plan
/// from; running it anyway would build a plan out of the prompt.
const NO_TRUSTED_INPUT: &str = "The event carried no identifier this plane could re-validate, so a planned specialist \
     had no trusted input to compile a plan from.";

/// A policy refusal leaves the target intact. Store errors are private.
#[derive(Debug)]
pub enum EraseError {
    /// Case erasure was asked for and no `[keyring]` is configured.
    NoKeyRing,
    CaseNotFound,
    Held,
    CaseOpen,
    RunActive,
    /// The key service or the memory store failed.
    Store(anyhow::Error),
}

impl std::fmt::Display for EraseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKeyRing => f.write_str("case erasure requires a configured key ring"),
            Self::CaseNotFound => f.write_str("case not found"),
            Self::Held => f.write_str("the erasure target is under a hold"),
            Self::CaseOpen => f.write_str("close the case before erasure"),
            Self::RunActive => f.write_str("conclude the case's runs before erasure"),
            Self::Store(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for EraseError {}

/// Whether this dispatch admitted a run or found an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Admitted {
    /// This call is the one that started the run.
    Fresh,
    /// The key already admitted a run that has rested. Its answer, again.
    Replayed,
    /// The key already admitted a run that is still executing.
    InFlight,
}

/// What one specialist concluded.
///
/// Every field is read off the run's own outcome. There is deliberately no
/// per-turn count and no handoff target: the runtime drives the turn loop and
/// no specialist delegates, so either field would be structurally empty — and a
/// zero that reads as "this agent called no tools" is worse than no field.
///
/// **This is not the shape an ERP subscriber receives.** `de.mako.agent.decision.made`
/// is delivered by the journal-backed outbox from the run's own sealed record —
/// see [`crate::plane::sweep::spawn_delivery`]. This is the operator's
/// "what just happened" view of a run that has concluded.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentDecision {
    pub agent_name: String,
    /// The run id — the journal key, and what `GET /api/v1/oversight/runs/{id}`
    /// takes. An operator can look up every effect behind this decision.
    pub run_id: String,
    pub event_id: String,
    pub event_type: String,
    /// `completed` · `failed` · `suspended` · `exhausted` · `quarantined` ·
    /// `replanning` · `cancelled` · `abandoned` · `withheld` · `running` ·
    /// `not-admitted`
    pub outcome: String,
    pub summary: String,
    /// Whether this dispatch admitted the run or met one already admitted.
    ///
    /// Absent when nothing was admitted at all — a refused envelope, a dispatch
    /// that timed out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admitted: Option<Admitted>,
    /// What a suspended run is waiting for — an approval, a message, an instant.
    ///
    /// "Suspended" tells an operator a run is stuck; it does not tell them
    /// whether to approve something, chase a counterparty, or wait. Present
    /// only when the run is suspended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// Model tokens this run consumed, as the journal metered them.
    pub tokens: u64,
}

/// What `POST /webhook` durably admitted for one specialist.
///
/// An open worklist row as the Desk files it under its Anker.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Hinweis {
    pub task: String,
    pub run: String,
    /// The row's kind — the triage rule that opened it.
    pub art: String,
    /// The skill whose run opened it, and its title for an operator.
    pub skill: Option<String>,
    pub titel: Option<String>,
    /// The row's own summary; a model-written one opens with the disclosure.
    pub text: String,
    /// `urgent`, `high`, `normal` or `low`.
    pub prioritaet: String,
    /// When the row's obligation lapses, RFC 3339.
    pub faellig: Option<String>,
    /// What the row is about: the run's case's business keys.
    pub anker: Vec<Anker>,
}

/// One business key of a case: `malo`, `melo` or `process`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Anker {
    pub art: String,
    pub wert: String,
}

/// A run's answer, sentence by sentence, as the Desk renders it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Answer {
    pub run: String,
    /// `running`, or the run's outcome (`succeeded`, `failed`, …).
    pub status: String,
    /// The disclosure every model-written text carries, shown first.
    pub disclosure: &'static str,
    pub saetze: Vec<AnswerSentence>,
    /// A decision the assistant proposes for a held Freigabe — prefilled in
    /// the Desk's form, never sent by agentd or by the Desk on its own.
    pub vorschlag: Option<Vorschlag>,
    /// The gate's verdict on `vorschlag` ([`super::pruefung`]); `None` where
    /// there is no proposal, or the answer was read by its run rather than by
    /// the entry it proposes for.
    pub pruefvermerk: Option<super::pruefung::Pruefvermerk>,
    /// The setup interview's answers a sentence was read into, each
    /// identifier kept only where the sentence contains it
    /// ([`super::einrichtung::belegte_angaben`]) — for the person to confirm,
    /// never used unconfirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub angaben: Option<Value>,
    /// Every service read the run made, in the order it made them — so a
    /// reader watching a running answer sees what is being read, and a
    /// finished one shows what was.
    pub schritte: Vec<Schritt>,
    /// The reader's own standing verdict on this run — `Some(true)` for
    /// „hilfreich" — or `None` when they gave none.
    pub hilfreich: Option<bool>,
}

/// A proposed decision: what to do, the code a refusal would carry, the
/// finding it rests on, and the one sentence why — checked like any sentence
/// of the answer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Vorschlag {
    /// For a Freigabe `freigeben` or `ablehnen`; for a Disput `beilegen` or
    /// `aufrechterhalten`.
    pub aktion: String,
    /// The Antwortcode a refusal carries; `None` for an approval and a Disput.
    pub antwortcode: Option<String>,
    /// For a Disput: the checker finding the proposal rests on, by its `art`
    /// as invoicd names it (`TariffDeviation`, …).
    pub befund: Option<String>,
    /// For a Buchung `neu_buchen`: the date to book on, ISO.
    pub buchungsdatum: Option<String>,
    /// For a Buchung `verwerfen`: the reason the booking is dropped.
    pub grund: Option<String>,
    pub begruendung: String,
    /// The call the Begründung rests on, `server/tool`.
    pub quelle: Option<String>,
    /// Every figure of the Begründung occurs in that call's output — and a
    /// Disput's finding is one that output names.
    pub belegt: bool,
}

/// One tool call of a run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Schritt {
    /// `server/tool`.
    pub quelle: String,
    /// The call has settled — answered, failed or reconciled.
    pub fertig: bool,
}

impl Answer {
    fn new(run: &str, status: &str, saetze: Vec<AnswerSentence>) -> Self {
        Self {
            run: run.to_owned(),
            status: status.to_owned(),
            disclosure: super::MACHINE_GENERATED.trim_end(),
            saetze,
            vorschlag: None,
            pruefvermerk: None,
            angaben: None,
            schritte: Vec::new(),
            hilfreich: None,
        }
    }
}

/// The metric a person's „hilfreich / nicht hilfreich" is recorded under.
pub const HILFREICH: &str = "hilfreich";

/// The metric what became of a proposed decision is recorded under.
pub const VORSCHLAG: &str = "vorschlag";

/// The window a skill's record covers.
pub const BILANZ_TAGE: u32 = 30;

/// What a skill's runs admitted in the last [`BILANZ_TAGE`] days came to —
/// agentplane's track record, never a count of mako's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Bilanz {
    /// The window, in days.
    pub tage: u32,
    /// Runs admitted.
    pub laeufe: u64,
    /// Runs still working.
    pub offen: u64,
    /// Concluded runs by outcome.
    pub abgeschlossen: std::collections::BTreeMap<String, u64>,
    /// „Hilfreich?" verdicts: `ja`, `nein`.
    pub hilfreich: Urteile,
    /// What became of the proposals, by `sent` / `edited` / `dismissed`.
    pub vorschlag: std::collections::BTreeMap<String, u64>,
}

/// Yes/no verdicts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Urteile {
    pub ja: u64,
    pub nein: u64,
}

impl From<&agentplane::core::Track> for Bilanz {
    fn from(t: &agentplane::core::Track) -> Self {
        let metric = |m: &str| t.metrics.get(m);
        Self {
            tage: BILANZ_TAGE,
            laeufe: t.admitted,
            offen: t.open(),
            abgeschlossen: t.outcomes.clone(),
            hilfreich: metric(HILFREICH).map_or_else(Urteile::default, |m| Urteile {
                ja: m.passed,
                nein: m.failed,
            }),
            vorschlag: metric(VORSCHLAG)
                .map(|m| m.labels.clone())
                .unwrap_or_default(),
        }
    }
}

/// What a person says about a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Urteil {
    /// Whether the answer helped, and why not in their words.
    Hilfreich {
        hilfreich: bool,
        begruendung: Option<String>,
    },
    /// What became of the run's proposal: `sent` as proposed, `edited` before
    /// sending, or `dismissed`. For a Freigabe proposal this is only the
    /// client's report: the recorded fate is read off processd's decided entry
    /// ([`schicksal`]), and the report is kept as the verdict's rationale.
    Vorschlag(VorschlagSchicksal),
}

/// The fate of a Freigabe proposal, read off processd's decided entry
/// (`get_queue_entry`): `aktion` is what the run proposed, `geprueft_sha256`
/// the body its Prüfvermerk was taken for (`rehearse_decision`'s
/// `body_sha256`), and the entry's `status` and `gesendet_sha256` what went
/// out. Sent exactly when the decision took the proposed action and dispatched
/// that body; edited when it took the action with another body; dismissed when
/// it took the other action or the entry expired undecided.
///
/// # Errors
///
/// The entry is still pending, or carries a status no decision has.
pub fn schicksal(
    aktion: &str,
    geprueft_sha256: Option<&str>,
    eintrag: &Value,
) -> Result<VorschlagSchicksal, String> {
    let entschieden = match eintrag["status"].as_str() {
        Some("Approved") => "freigeben",
        Some("Rejected") => "ablehnen",
        Some("Expired") => return Ok(VorschlagSchicksal::Dismissed),
        Some("Pending") => return Err("the Freigabe is not decided yet".to_owned()),
        other => {
            return Err(format!(
                "processd answered the Freigabe with status {other:?}"
            ));
        }
    };
    if entschieden != aktion {
        return Ok(VorschlagSchicksal::Dismissed);
    }
    let gesendet = eintrag["gesendet_sha256"].as_str();
    Ok(match (geprueft_sha256, gesendet) {
        (Some(geprueft), Some(gesendet)) if geprueft == gesendet => VorschlagSchicksal::Sent,
        _ => VorschlagSchicksal::Edited,
    })
}

/// What became of a proposed decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VorschlagSchicksal {
    Sent,
    Edited,
    Dismissed,
}

impl VorschlagSchicksal {
    /// The metric label it is recorded under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Edited => "edited",
            Self::Dismissed => "dismissed",
        }
    }
}

/// Why a verdict was not recorded.
#[derive(Debug)]
pub enum BewertungError {
    /// No such run, or one that has not concluded.
    NichtBewertbar(String),
    /// A rationale over the limit, or an actor name that cannot be one.
    Ungueltig(String),
    /// The journal could not be read or written.
    Journal(String),
}

/// Why a stop was not recorded.
#[derive(Debug)]
pub enum StoppError {
    /// No such run.
    Unbekannt,
    /// The run has concluded, with this outcome; its answer stands.
    Abgeschlossen(String),
    /// The journal could not be read or written.
    Journal(String),
}

/// One sentence of an answer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AnswerSentence {
    pub text: String,
    /// The call it cites, `server/tool`.
    pub quelle: Option<String>,
    /// Every figure in it occurs in the cited call's output — not that its
    /// reasoning is right.
    pub belegt: bool,
}

/// Deliberately not an [`AgentDecision`]: this door returns **before the work
/// happens**, so it has no outcome to report and must not carry a field shaped
/// like one. A `summary` here would be a sentence about a run that has not
/// concluded, and the first consumer to read it as a conclusion would be right
/// to.
///
/// What it does carry is the thing a caller needs and could not get from a bare
/// `202`: the run id, which is the journal key and what
/// `GET /api/v1/oversight/runs/{id}` takes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Accepted {
    pub agent_name: String,
    /// The run holding this event's admission key. Empty only when nothing was
    /// admitted — see `refused`.
    pub run_id: String,
    /// Whether this delivery is the one that started the run.
    ///
    /// `false` means the key was already held, so this is a redelivery answered
    /// with the original run rather than a second fan-out. Recorded rather than
    /// inferred: "the same event twice in the log" and "a retry answered with
    /// the original" look identical without it, and only the first is a fault.
    pub fresh: bool,
    /// Why nothing was admitted, when nothing was.
    ///
    /// A refusal spends no admission key, so a corrected redelivery is admitted
    /// rather than answered with this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Whether resending the identical message could succeed.
    ///
    /// Only meaningful beside `refused`, and it decides the status code the
    /// webhook answers — which decides whether mako's emitter retries or
    /// dead-letters, because `post_ce_with_retry` treats **429 and 5xx as
    /// transient and every other 4xx as permanent**. Getting it backwards is
    /// costly in both directions: a permanent failure answered `429` is retried
    /// until the emitter gives up and then dead-lettered anyway, five attempts
    /// later; a transient one answered `422` is dead-lettered at once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retryable: bool,
}

/// What the door should tell an at-least-once emitter.
///
/// Derived from a whole fan-out rather than one specialist, because that is the
/// unit the emitter retries: one message, however many independent opinions it
/// started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reception {
    /// At least one specialist was admitted. The message is accounted for, and
    /// a retry would be answered with the runs already holding its keys.
    Admitted,
    /// Nothing was admitted and resending could work — a quota ceiling reached,
    /// a store that was briefly unreachable. Back-pressure, not a fault.
    Retry,
    /// Nothing was admitted and resending the identical bytes cannot help.
    ///
    /// A payload no subscribing specialist can act on. Answering this
    /// permanently is what puts it in the emitter's dead-letter list *now*,
    /// where an operator sees it, rather than after a retry schedule that was
    /// never going to change the outcome.
    Unprocessable,
}

/// Everything the plane persists to.
///
/// One backend supplies all five: the journal is the run's record, and the case
/// layer is where a matter, its obligations, its buffered events and its human
/// tasks live. Bundling them is not a convenience — a plane whose journal and
/// case store were different backends could resume a run whose case it cannot
/// read, and the failure would appear as an approval that never opens.
pub struct Stores {
    pub journal: Arc<dyn JournalStore>,
    pub cases: Arc<dyn CaseStore>,
    pub tasks: Arc<dyn TaskStore>,
    pub timers: Arc<dyn TimerStore>,
    pub events: Arc<dyn EventStore>,
    /// Where an outbox registration and its cursor live.
    pub push: Arc<dyn agentplane::push::PushStore>,
    /// Where a tenant's concurrency and spend are accounted.
    ///
    /// In the store, not in this process. Several agentd instances on one
    /// Postgres is a supported topology, and an in-process counter does not
    /// merely stop working there — it fails *open*, doubling the limit on
    /// scale-out, which is exactly when it was needed.
    pub quotas: Arc<dyn agentplane::quota::QuotaStore>,
    /// Where `memory_formation` writes and `Recall` reads.
    ///
    /// Not optional: specialists declare `memory_formation`, and a
    /// memory-forming agent on a plane without a memory store is a **build
    /// refusal**, so a suite that activates only `gabi-gas-agent` (no memory
    /// block) assembles while `enable_all` — the documented default — cannot
    /// boot. The all-specialist smoke test holds every seam a manifest
    /// declares to be wired.
    pub memory: Arc<dyn agentplane::memory::MemoryStore>,
}

impl std::fmt::Debug for Stores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stores").finish_non_exhaustive()
    }
}

impl Stores {
    /// The embedded backend: one redb file holds all five tables.
    ///
    /// The tenant is part of every key rather than a predicate somebody
    /// remembers to add, so it is bound to the *store* and not only to the
    /// runtime. agentplane refuses to build when the two disagree — a plane
    /// whose runs land in another tenant's keyspace while every erasure and
    /// policy request names this one is the failure that does not surface at
    /// runtime.
    #[must_use]
    pub fn redb(store: agentplane::store::RedbStore, tenant: &TenantId) -> Self {
        Self::from_arc(Arc::new(store.for_tenant(tenant.clone())))
    }

    /// The shared backend: several agentd instances on one database.
    ///
    /// The topology an embedded store cannot serve — fencing and exactly-once
    /// are arbitrated by Postgres rather than by hoping the writers agree.
    #[must_use]
    pub fn postgres(store: agentplane::store::PostgresStore, tenant: &TenantId) -> Self {
        Self::from_arc(Arc::new(store.for_tenant(tenant.clone())))
    }

    /// Refuse a journal this build cannot read, before anything appends to it.
    ///
    /// Before its format freeze agentplane changes durable formats between
    /// minors without a migration — id spellings, chain digests, effect keys,
    /// store schemas — and each such cut is answered by recreating the store.
    /// The redb backend refuses an older file at open on its own, as a
    /// table-type mismatch; the Postgres backend opens an older schema in
    /// place, adding what is missing, so the first new run would seal into a
    /// log whose earlier entries hash under other rules. One probe covers both: the newest run must list and verify end
    /// to end under this build. An empty journal passes.
    ///
    /// # Errors
    ///
    /// When the newest run cannot be listed, read or verified — named with the
    /// two causes it can have, an earlier build or an altered record, and the
    /// remedy for the first.
    pub async fn refuse_an_unreadable_journal(&self) -> Result<(), String> {
        let explain = |what: &str, e: &dyn std::fmt::Display| {
            format!(
                "the agent journal's newest run {what} under this agentplane build: {e}. \
                 Either an earlier agentplane build wrote it — its record and schema \
                 formats are not this build's, and a journal is recreated rather than \
                 migrated across such a cut — or a record was altered after it was \
                 written, which an audit of the store must settle before anything \
                 appends to it. agentd holds no state a recreate loses beyond the \
                 runs themselves: see the upgrade runbook on the agentd service page"
            )
        };
        let newest = self
            .journal
            .recent_runs(None, 1)
            .await
            .map_err(|e| explain("cannot be listed", &e))?;
        if let Some((run, _)) = newest.first() {
            self.journal
                .verify(*run)
                .await
                .map_err(|e| explain(&format!("{run} does not verify"), &e))?;
        }
        Ok(())
    }

    /// One backend, eight seams.
    fn from_arc<S>(store: Arc<S>) -> Self
    where
        S: JournalStore
            + CaseStore
            + TaskStore
            + TimerStore
            + EventStore
            + agentplane::push::PushStore
            + agentplane::memory::MemoryStore
            + agentplane::quota::QuotaStore
            + 'static,
    {
        Self {
            journal: Arc::clone(&store) as Arc<dyn JournalStore>,
            cases: Arc::clone(&store) as Arc<dyn CaseStore>,
            tasks: Arc::clone(&store) as Arc<dyn TaskStore>,
            timers: Arc::clone(&store) as Arc<dyn TimerStore>,
            events: Arc::clone(&store) as Arc<dyn EventStore>,
            push: Arc::clone(&store) as Arc<dyn agentplane::push::PushStore>,
            quotas: Arc::clone(&store) as Arc<dyn agentplane::quota::QuotaStore>,
            memory: store as Arc<dyn agentplane::memory::MemoryStore>,
        }
    }
}

/// What a deployment decides about its plane, beyond the stores.
///
/// A struct rather than eight positional arguments: every field here is
/// something an operator configured, and a call site that transposes two
/// `Arc<dyn …>` parameters compiles.
pub struct PlaneConfig<'a> {
    /// Identifies this *process* for lease fencing — not the agent.
    pub owner: &'a str,
    /// Scopes the data keys, so one operator's erasure cannot reach another's.
    ///
    /// The same value the stores were built with — agentplane refuses the build
    /// if they disagree.
    pub tenant: &'a TenantId,
    /// Which compiled specialists this deployment runs.
    pub activated: &'a Activation,
    /// Model drivers, under the names the manifests use.
    pub providers: Vec<(String, Arc<dyn agentplane::model::ModelProvider>)>,
    /// One transport per MCP server named in the grants.
    pub tool_servers: Vec<(String, Arc<dyn agentplane::tools::ToolClient>)>,
    /// The authorization engine. Not optional: agentplane ships no `AllowAll`,
    /// and its operator surface refuses to open on an ungoverned plane.
    pub policy: Arc<dyn PolicyEngine>,
    /// Envelope encryption for everything written down, when configured.
    pub keyring: Option<Arc<dyn KeyRing>>,
    /// Where a completed run's decision is delivered, durably.
    ///
    /// `None` leaves runs unwatched — the decision is still in the journal, but
    /// nothing announces it. Configuring `audit_webhook_url` is what turns this
    /// on.
    pub outbox: Option<Arc<agentplane::push::Outbox>>,
    /// The workload identity this plane's outward claims are signed with.
    ///
    /// The *store* is given the same signer for records; this one covers what
    /// the plane asserts to a tool server or a peer. They are separate settings
    /// upstream because a plane can legitimately have one without the other, and
    /// mako gives it both from one key so an auditor reading a record and a
    /// server reading a provenance block see one identity.
    ///
    /// `None` leaves both unsigned, which is a startup warning rather than a
    /// refusal — see [`keys`](super::keys) for the same shape.
    pub signer: Option<Arc<dyn agentplane::core::Signer>>,
    /// What one tenant may have running, and spend, at once.
    ///
    /// Every field absent means unbounded, which is the default. What is never
    /// unbounded is a single run: its manifest's `budgets` block is mandatory
    /// and refuses to parse without a ceiling.
    pub quota: agentplane::quota::TenantQuota,
}

/// The runtime and its routing table.
pub struct Plane {
    runtime: Arc<Runtime>,
    router: Router,
    tenant: TenantId,
    keyring: Option<Arc<dyn KeyRing>>,
    memory: Arc<dyn MemoryStore>,
    /// processd and makod, which a proposal is rehearsed against.
    pruefer: super::pruefung::Pruefer,
}

impl std::fmt::Debug for Plane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plane")
            .field("routes", &self.router.routes.len())
            .finish_non_exhaustive()
    }
}

impl Plane {
    /// Assemble the runtime from the embedded manifests.
    ///
    /// Every activated manifest is registered as an agent, so a run addressed to
    /// a capability finds the declaration that governs it.
    ///
    /// `tenant` scopes the **data keys**, so one operator's cryptographic
    /// erasure cannot reach another's bytes. `tool_servers` supplies one
    /// transport per MCP server named in the grants; the catalogue is derived
    /// from the declarations themselves, so a grant, its ceiling and its
    /// protected fields are stated once.
    ///
    /// The case layer is wired unconditionally, and it is not optional in
    /// practice: asking a human needs a case to hold the task, a calendar to
    /// resolve the deadline and a timer to expire it. A plane without them
    /// assembles cleanly and then fails every `requires_approval` call at
    /// dispatch — which is the one path a test suite is least likely to reach.
    ///
    /// # Errors
    ///
    /// Returns an error when the routing table cannot be built, a manifest fails
    /// to parse, or the runtime refuses to build — all are deployment errors,
    /// surfaced at startup. In particular a declarative agent whose tool servers
    /// are unreachable is refused here rather than failing identically on every
    /// run.
    pub fn new(stores: Stores, cfg: PlaneConfig<'_>) -> Result<Self, String> {
        let router = Router::build(cfg.activated)?;
        let tenant = cfg.tenant.clone();
        let keyring = cfg.keyring.clone();
        let memory = Arc::clone(&stores.memory);

        let mut builder = Runtime::builder(stores.journal)
            .owner(cfg.owner.to_owned())
            // The erasure unit is the case, and the key that opens it is scoped
            // by tenant. A plane that left this at the default would write one
            // operator's runs into another's keyspace.
            .tenant(cfg.tenant.clone())
            // The matter a run belongs to, the humans it may have to ask, the
            // instants it waits for, and the messages that wake it.
            .cases(stores.cases)
            .tasks(stores.tasks)
            .timers(stores.timers)
            .events(stores.events)
            // Where memory-forming specialists write and recall.
            // A manifest declaring `memory_formation` on a plane without this
            // is refused at build — the refusal that found the seam missing.
            .memory(stores.memory)
            // Werktage, resolved through mako's own BDEW holiday table — so an
            // agent's approval window and the regulatory window it guards
            // cannot disagree about when Karfreitag is.
            .calendar(Arc::new(super::calendar::MakoCalendar))
            // No `AllowAll` exists, and none is wanted: this is what every
            // effect is checked against.
            .policy(cfg.policy);
        for (name, driver) in cfg.providers {
            builder = builder.provider(name, driver);
        }
        // A stop needs no guard here: agentplane asks before every live
        // dispatch, so a stopped run makes no further model turn or tool call.
        let pruefer = super::pruefung::Pruefer::aus(&cfg.tool_servers);
        for (name, client) in cfg.tool_servers {
            builder = builder.tool_server(name, client);
        }
        // Registrations are made at **admission**, so no run exists unwatched,
        // and delivery reads the run's own journal records past a cursor that
        // advances only on 2xx — persist-before-dispatch, as everywhere else in
        // mako, in a system whose whole argument is that the journal is the plan
        // of record.
        if let Some(outbox) = cfg.outbox {
            builder = builder.outbox(outbox);
        }
        if let Some(keys) = cfg.keyring {
            // Seals the journal, case state, events and task proposals — done at
            // `build`, so registration order cannot lose the guarantee.
            builder = builder.keyring(keys);
        }
        // The identity on this plane's outward claims. The *store* was given the
        // same signer for records; this covers what the plane asserts to a tool
        // server. Both from one key, so an auditor reading a record and a server
        // reading a provenance block see one workload rather than two.
        if let Some(signer) = cfg.signer {
            builder = builder.signing_as(signer);
        }
        // Per-tenant ceilings, accounted in the store. Wired unconditionally: an
        // unlimited quota is the shape agentplane already defaults to, and
        // passing the seam anyway means turning a ceiling on later is a config
        // edit rather than a code change — and, more to the point, that the
        // ceiling is *durable* the day it is set rather than an in-process
        // counter somebody has to notice is per-instance.
        builder = builder.quota(stores.quotas, cfg.quota);
        // Only *compiled and activated* specialists are registered. An agent the
        // operator did not enable is not merely unrouted — it has no declaration
        // in the runtime, so a run cannot address its capability by any other
        // path. The compiled-in filter matters in a role-scoped build: the
        // `manifests![]` embedding is not role-gated, so without it an
        // `enable_all` deployment of a `role-lf` binary would register the NB
        // and MSB specialists as addressable capabilities — unrouted, but
        // declared, with their grants counted as required wiring (§§ 6a, 7a EnWG).
        for (name, declaration) in manifests().iter().filter(|(name, _)| {
            crate::builtin::find(name).is_some() && cfg.activated.includes(name)
        }) {
            let name = name.as_str();
            let m = Arc::new(declaration.clone());
            // A specialist whose work is computation carries a coded skill
            // instead of an `execution` block. The manifest still governs it —
            // same grants, same ceilings, same digest — but the conduct is Rust,
            // so the thresholds are testable and no model is asked to subtract.
            let agent = if crate::skills::CODED.contains(&name) {
                crate::skills::register(name, Agent::new(&m)).map_err(|_| {
                    format!(
                        "{name} is in `skills::CODED` and `skills::register` has no skill for it"
                    )
                })?
            } else {
                Agent::new(&m)
            };
            builder = builder.agent(agent);
        }

        // `try_build`, not `build`: `build` panics on a wiring fault, and a
        // declarative agent whose tool servers are unreachable is exactly that.
        // A daemon should refuse to start with a diagnostic, not abort.
        let runtime = builder
            .try_build()
            .map_err(|e| format!("assemble the agent runtime: {e}"))?;

        Ok(Self {
            runtime,
            router,
            tenant,
            keyring,
            memory,
            pruefer,
        })
    }

    /// Routing table, for health and inventory endpoints.
    #[must_use]
    pub fn router(&self) -> &Router {
        &self.router
    }

    /// The runtime itself — for the operator surface and the sweeper.
    ///
    /// Handed out rather than wrapped: the worklist, run views and event
    /// delivery are agentplane's own HTTP surface, and re-implementing them
    /// here would be a second copy of an authorization rule.
    #[must_use]
    pub fn runtime(&self) -> Arc<Runtime> {
        Arc::clone(&self.runtime)
    }

    /// Record the erasure decision against the tenant's hold before destroying a key.
    #[must_use = "a held or unfinished case cannot be erased"]
    pub async fn erase_case(&self, case: CaseId, reason: &str) -> Result<(), EraseError> {
        use agentplane::blob::EraseError as Failure;
        let keyring = self.keyring.as_deref().ok_or(EraseError::NoKeyRing)?;
        let cases = self
            .runtime
            .cases()
            .ok_or_else(|| EraseError::Store(anyhow::anyhow!("case store unavailable")))?;
        agentplane::blob::erase_case(
            self.runtime.blobs().map(AsRef::as_ref),
            cases.as_ref(),
            Some(self.runtime.journal().as_ref()),
            Some(keyring),
            None,
            &self.tenant,
            case,
            time::OffsetDateTime::now_utc(),
            reason,
        )
        .await
        .map(|_| ())
        .map_err(|error| match error {
            Failure::UnderLegalHold { .. } => EraseError::Held,
            Failure::CaseStillOpen { .. } => EraseError::CaseOpen,
            Failure::RunNotConcluded { .. } => EraseError::RunActive,
            Failure::Store(agentplane::core::StoreError::NotFound(_)) => EraseError::CaseNotFound,
            other => EraseError::Store(other.into()),
        })
    }

    /// Forget one exact subject within the plane's tenant.
    #[must_use = "a memory hold can block erasure"]
    pub async fn forget_memory(&self, subject: &str) -> Result<usize, EraseError> {
        self.memory
            .forget_subject(subject)
            .await
            .map_err(|error| match error {
                agentplane::core::StoreError::UnderLegalHold { .. } => EraseError::Held,
                other => EraseError::Store(other.into()),
            })
    }

    // Inbound-message delivery — waking a run suspended on `await_event` — is
    // deliberately *not* wrapped here. It is `POST /api/v1/oversight/events` on
    // agentplane's own surface, authenticated and authorized like every other
    // operation there. A second door into the same store would be a second
    // place to get the authorization wrong, and delivering every webhook event
    // blindly would buffer messages nobody waits for until the sweeper
    // dead-letters them, turning a healthy signal into noise.

    /// Admit every specialist subscribing to this event, and let them proceed.
    ///
    /// **The door a webhook wants**, and the difference from
    /// [`dispatch`](Self::dispatch) is a durability property rather than a
    /// convenience. Admission — the policy gate, the quota reservation, the
    /// lease, the case binding and the claim on the admission key, all inside
    /// the transaction that appends the run's first record — completes before
    /// this returns. So a `202` means *this message will be acted on*, not
    /// *this message was received*.
    ///
    /// That distinction is the whole point: `marktd`'s fan-out advances its
    /// outbox cursor on the `2xx`, so an acknowledgement that returns before
    /// anything durable is written turns a deploy, a SIGTERM or a crash into an
    /// event nothing has any record of.
    ///
    /// What continues in the background is the *work*, and that is durable by a
    /// different mechanism: the run holds a lease, and a lease that lapses
    /// without release is taken over and resumed by the sweeper's recovery pass.
    ///
    /// Returns one entry per subscribing specialist, in routing order; an empty
    /// result means nothing subscribed.
    ///
    /// # Errors
    ///
    /// The store refusing an admission — a quota ceiling reached, a halted
    /// tenant, an unreachable database — is reported per specialist in
    /// [`Accepted::refused`] rather than as a failure of the whole call, because
    /// one specialist's refusal must not discard the ones that were admitted.
    pub async fn accept(&self, event: Envelope<'_>, payload: Value) -> Vec<Accepted> {
        self.accept_for(event, payload, None).await
    }

    /// [`Self::accept`] for a person: each run journals `starter` as the one
    /// who asked for it (`RunAdmitted.admitted_by`), which is who may follow
    /// its steps and stop it ([`Self::starter`]) — and who agentplane's
    /// four-eyes rule bars from deciding a task the run opens.
    pub async fn accept_by(
        &self,
        event: Envelope<'_>,
        payload: Value,
        starter: &str,
    ) -> Vec<Accepted> {
        self.accept_for(event, payload, Some(starter)).await
    }

    async fn accept_for(
        &self,
        event: Envelope<'_>,
        payload: Value,
        starter: Option<&str>,
    ) -> Vec<Accepted> {
        let matched = self.router.matching(event.event_type);
        if matched.is_empty() {
            info!(
                event_type = event.event_type,
                "no specialist subscribes to this event"
            );
            return Vec::new();
        }

        let mut accepted = Vec::with_capacity(matched.len());
        for route in matched {
            accepted.push(
                self.accept_one(route, event, payload.clone(), starter)
                    .await,
            );
        }
        accepted
    }

    /// The open worklist rows a person in `roles` may answer, each filed under
    /// the matter its run's case is about — the Desk's Hinweise.
    ///
    /// The Anker is the case's correlation key (`malo`, `melo`, `process`),
    /// never parsed out of the summary; the skill is the one the run's
    /// admission names; the text is the row's own summary, which already opens
    /// with the disclosure where a model wrote it.
    ///
    /// # Errors
    ///
    /// The task, case or journal store failing.
    pub async fn hinweise(&self, roles: &[String]) -> Result<Vec<Hinweis>, String> {
        use agentplane::journal::RecordKind;
        let Some(tasks) = self.runtime.tasks() else {
            return Ok(Vec::new());
        };
        let queued = tasks.queue(roles, 200).await.map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(queued.len());
        for task in queued {
            let mut anker = Vec::new();
            if let (Some(case), Some(cases)) = (task.case, self.runtime.cases())
                && let Some(c) = cases.case(case).await.map_err(|e| e.to_string())?
            {
                anker = c
                    .correlation
                    .iter()
                    .filter(|k| matches!(k.namespace.as_str(), "malo" | "melo" | "process"))
                    .map(|k| Anker {
                        art: k.namespace.clone(),
                        wert: k.value.clone(),
                    })
                    .collect();
            }
            let skill = self
                .runtime
                .journal()
                .read(task.run, 0)
                .await
                .map_err(|e| e.to_string())?
                .iter()
                .find_map(|r| match r.kind() {
                    RecordKind::RunAdmitted { governed_by, .. } => {
                        governed_by.as_ref().map(|g| g.name.clone())
                    }
                    _ => None,
                });
            let titel = skill
                .as_deref()
                .and_then(super::find_manifest)
                .and_then(|m| m.metadata.annotations.get("mako.de/titel").cloned());
            out.push(Hinweis {
                task: task.id.to_string(),
                run: task.run.to_string(),
                art: task.kind.clone(),
                skill,
                titel,
                text: task.justification.summary.peek().clone(),
                prioritaet: serde_json::to_value(task.priority)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                faellig: task
                    .due_at
                    .and_then(|t| serde_json::to_value(t).ok())
                    .and_then(|v| v.as_str().map(str::to_owned)),
                anker,
            });
        }
        Ok(out)
    }

    /// A run's answer as the Desk shows it: each sentence with the tool call
    /// it cites and whether that call's output carries its figures — and, for
    /// a sentence naming a § or a chapter, whether a quote of that address
    /// does ([`super::beleg::belegt_im_lauf`]).
    ///
    /// The answer is not stored — a declarative run's output is reconstructed
    /// by replay — so a concluded run is replayed strictly, which performs no
    /// effect, and each tool call's output is read from its `EffectDone`
    /// record. A run still working answers `running` with no sentence; one
    /// that ended otherwise answers its outcome. `None` for a run nobody has
    /// heard of.
    ///
    /// # Errors
    ///
    /// The journal or the replay failing.
    pub async fn answer(&self, run: &str, reader: &str) -> Result<Option<Answer>, String> {
        use agentplane::journal::RecordKind;
        use std::collections::BTreeMap;

        let Ok(id) = agentplane::core::RunId::parse(run) else {
            return Ok(None);
        };
        let records = self
            .runtime
            .journal()
            .read(id, 0)
            .await
            .map_err(|e| e.to_string())?;
        if records.is_empty() {
            return Ok(None);
        }
        let calls = agentplane::journal::calls(&records);
        let schritte: Vec<Schritt> = calls
            .iter()
            .filter_map(|c| {
                let t = c.tool()?;
                Some(Schritt {
                    quelle: format!("{}/{}", t.server, t.tool),
                    fertig: c.outcome().is_some(),
                })
            })
            .collect();
        let outcome = records.iter().find_map(|r| match r.kind() {
            RecordKind::RunConcluded { outcome, .. } => Some(outcome.clone()),
            _ => None,
        });
        let Some(outcome) = outcome else {
            let mut running = Answer::new(run, "running", Vec::new());
            running.schritte = schritte;
            return Ok(Some(running));
        };
        let mut answer = if outcome == "succeeded" {
            // The last output of each tool, `server/tool` — the read a
            // sentence cites.
            let outputs: BTreeMap<String, &Value> = calls
                .iter()
                .filter_map(|c| Some((c.tool()?, c.output()?)))
                .map(|(t, o)| (format!("{}/{}", t.server, t.tool), o))
                .collect();
            // Every quote the run took, not only the last: a sentence naming
            // a rule is held to the quote of its own address.
            let zitate: Vec<&Value> = calls
                .iter()
                .filter_map(|c| Some((c.tool()?, c.output()?)))
                .filter(|(t, _)| format!("{}/{}", t.server, t.tool) == super::beleg::ZITAT_QUELLE)
                .map(|(_, o)| o)
                .collect();
            let output = self
                .runtime
                .output(id)
                .await
                .map_err(|e| e.to_string())?
                .map(|t| t.peek().clone())
                .unwrap_or_default();
            let saetze = output["saetze"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| {
                    let satz = super::beleg::Satz {
                        text: s["text"].as_str().unwrap_or_default().to_owned(),
                        cites: s["quelle"].as_str().map(str::to_owned),
                    };
                    let step = satz.cites.as_ref().and_then(|q| outputs.get(q).copied());
                    let belegt = super::beleg::belegt_im_lauf(&satz, step, &zitate);
                    AnswerSentence {
                        text: satz.text,
                        quelle: satz.cites,
                        belegt,
                    }
                })
                .collect();
            let mut done = Answer::new(run, "succeeded", saetze);
            done.vorschlag = vorschlag(&output["vorschlag"], &outputs);
            if output["angaben"].is_object() {
                let satz = records
                    .iter()
                    .find_map(|r| match r.kind() {
                        RecordKind::RunAdmitted { input, .. } => {
                            input[super::einrichtung::SATZ].as_str().map(str::to_owned)
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                done.angaben = Some(super::einrichtung::belegte_angaben(
                    &output["angaben"],
                    &satz,
                ));
            }
            done
        } else {
            Answer::new(run, &outcome, Vec::new())
        };
        answer.schritte = schritte;
        answer.hilfreich = self.hilfreich(id, reader).await?;
        Ok(Some(answer))
    }

    /// `reader`'s standing „hilfreich" verdict on `run`, if they gave one.
    async fn hilfreich(
        &self,
        run: agentplane::core::RunId,
        reader: &str,
    ) -> Result<Option<bool>, String> {
        let verdicts = self
            .runtime
            .assessments(run)
            .await
            .map_err(|e| e.to_string())?;
        Ok(verdicts
            .current()
            .into_iter()
            .filter(|a| a.name() == HILFREICH && a.by().actor() == reader)
            .find_map(|a| match a.value() {
                agentplane::core::Score::Pass(p) => Some(*p),
                _ => None,
            }))
    }

    /// Record `by`'s verdict on a concluded run — the answer the Desk showed,
    /// or the Hinweis a skill left. Written by the runtime as a sealed run of
    /// its own, so the judged run stays untouched and a later verdict by the
    /// same person replaces the earlier one in [`Answer::hilfreich`].
    pub async fn bewerten(
        &self,
        run: &str,
        by: &str,
        urteil: Urteil,
    ) -> Result<(), BewertungError> {
        use agentplane::core::{Assessment, Operator, RuntimeError, Score};

        let id = agentplane::core::RunId::parse(run)
            .map_err(|_| BewertungError::NichtBewertbar(format!("{run} is not a run id")))?;
        let (metric, score, begruendung) = match urteil {
            Urteil::Hilfreich {
                hilfreich,
                begruendung,
            } => (HILFREICH, Score::Pass(hilfreich), begruendung),
            // A Freigabe proposal's fate is processd's to tell; the
            // client's report is kept as feedback beside it.
            Urteil::Vorschlag(gemeldet) => match self.schicksal_der_freigabe(id, by).await? {
                Some(schicksal) => (
                    VORSCHLAG,
                    Score::Label(schicksal.label().to_owned()),
                    Some(format!("reported by the client: {}", gemeldet.label())),
                ),
                None => (VORSCHLAG, Score::Label(gemeldet.label().to_owned()), None),
            },
        };
        let by =
            Operator::authenticated(by).map_err(|e| BewertungError::Ungueltig(e.to_string()))?;
        let verdict = Assessment::new(
            id,
            metric,
            score,
            by,
            time::OffsetDateTime::now_utc(),
            begruendung,
        )
        .map_err(|e| BewertungError::Ungueltig(e.to_string()))?;
        match self.runtime.assess(verdict).await {
            Ok(_) => Ok(()),
            Err(RuntimeError::NotAssessable { why, .. }) => {
                Err(BewertungError::NichtBewertbar(why))
            }
            Err(e) => Err(BewertungError::Journal(e.to_string())),
        }
    }

    /// The fate of `run`'s proposal when the run proposed for a processd
    /// Freigabe: read off processd's decided entry ([`schicksal`]), never off
    /// what a client reports. `None` for a run that proposes for no Freigabe —
    /// a Disput or a Buchung has no processd entry to read.
    ///
    /// # Errors
    ///
    /// The journal failing, processd not configured or not answering, or the
    /// entry not decided yet — each a refusal, never a fallback to the
    /// client's report.
    async fn schicksal_der_freigabe(
        &self,
        run: agentplane::core::RunId,
        reader: &str,
    ) -> Result<Option<VorschlagSchicksal>, BewertungError> {
        let records = self
            .runtime
            .journal()
            .read(run, 0)
            .await
            .map_err(|e| BewertungError::Journal(e.to_string()))?;
        let Some(eintrag) = records.iter().find_map(|r| {
            r.admitted_input().and_then(|i| {
                i.peek()[super::vorschlag::Art::Freigabe.key()]
                    .as_str()
                    .map(str::to_owned)
            })
        }) else {
            return Ok(None);
        };
        let aktion = self
            .answer(&run.to_string(), reader)
            .await
            .map_err(BewertungError::Journal)?
            .and_then(|a| a.vorschlag)
            .map(|v| v.aktion)
            .ok_or_else(|| {
                BewertungError::NichtBewertbar(format!("run {run} proposed no decision"))
            })?;
        let geprueft = self
            .pruefvermerk_gespeichert(run)
            .await
            .map_err(BewertungError::Journal)?
            .and_then(|v| v.body_sha256);
        let processd = self.pruefer.processd.as_ref().ok_or_else(|| {
            BewertungError::NichtBewertbar(
                "processd is not configured, so the Freigabe's outcome cannot be read".to_owned(),
            )
        })?;
        let decided = processd
            .call(
                &agentplane::tools::ToolId::new("processd", "get_queue_entry"),
                &serde_json::json!({ "id": eintrag }),
                None,
            )
            .await
            .map_err(|e| {
                BewertungError::NichtBewertbar(format!(
                    "processd did not answer for Freigabe {eintrag}: {e}"
                ))
            })?;
        schicksal(&aktion, geprueft.as_deref(), &decided)
            .map(Some)
            .map_err(BewertungError::NichtBewertbar)
    }

    /// What `name`'s runs admitted in the [`BILANZ_TAGE`] days before `bis`
    /// came to, from agentplane's track record; `None` for a skill not
    /// activated here, or a journal that could not be read.
    pub async fn bilanz(&self, name: &str, bis: time::OffsetDateTime) -> Option<Bilanz> {
        let route = self.router.routes.iter().find(|r| r.name == name)?;
        let seit = bis - time::Duration::days(i64::from(BILANZ_TAGE));
        match self
            .runtime
            .track_record(&route.capability, seit..bis)
            .await
        {
            Ok(record) => Some(Bilanz::from(&record.total())),
            Err(e) => {
                tracing::warn!(skill = name, error = %e, "agentd: track record unreadable");
                None
            }
        }
    }

    /// [`Self::accept`] for one specialist named by a person, bypassing
    /// routing; `None` when no activated specialist has that name.
    pub async fn accept_named(
        &self,
        name: &str,
        event: Envelope<'_>,
        payload: Value,
    ) -> Option<Accepted> {
        let route = self.router.routes.iter().find(|r| r.name == name)?;
        Some(self.accept_one(route, event, payload, None).await)
    }

    /// [`Self::accept_named`] for a person, journaled as the run's starter —
    /// see [`Self::accept_by`].
    pub async fn accept_named_by(
        &self,
        name: &str,
        event: Envelope<'_>,
        payload: Value,
        starter: &str,
    ) -> Option<Accepted> {
        let route = self.router.routes.iter().find(|r| r.name == name)?;
        Some(self.accept_one(route, event, payload, Some(starter)).await)
    }

    /// Who asked for `run`: `None` for a run nobody has heard of, `Some(None)`
    /// for one admitted without a person — an event's, or a proposal tick's —
    /// and `Some(Some(sub))` for one a person started through
    /// [`Self::accept_by`]. Read from the run's `RunAdmitted` record.
    ///
    /// # Errors
    ///
    /// The journal failing.
    pub async fn starter(&self, run: &str) -> Result<Option<Option<String>>, String> {
        let Ok(id) = agentplane::core::RunId::parse(run) else {
            return Ok(None);
        };
        let records = self
            .runtime
            .journal()
            .read(id, 0)
            .await
            .map_err(|e| e.to_string())?;
        if records.is_empty() {
            return Ok(None);
        }
        Ok(Some(records.iter().find_map(|r| match r.kind() {
            agentplane::journal::RecordKind::RunAdmitted { admitted_by, .. } => admitted_by.clone(),
            _ => None,
        })))
    }

    /// Ask `run` to stop, as the person `by`, with `reason` on the record.
    ///
    /// agentplane's `request_cancel`: the request is durable at once, and the
    /// run's owner acts on it before the run's next effect — it journals
    /// `RunCancelled` with `by` and concludes `cancelled`. `Ok(false)` when a
    /// stop already stands, so the name on the record is the first asker's.
    ///
    /// # Errors
    ///
    /// [`StoppError::Abgeschlossen`] for a run that has already concluded,
    /// [`StoppError::Unbekannt`] for one nobody has heard of.
    pub async fn stoppen(&self, run: &str, by: &str, reason: &str) -> Result<bool, StoppError> {
        use agentplane::core::{Operator, RuntimeError, StoreError};
        let id = agentplane::core::RunId::parse(run).map_err(|_| StoppError::Unbekannt)?;
        let by = Operator::authenticated(by).map_err(|e| StoppError::Journal(e.to_string()))?;
        match self.runtime.request_cancel(id, &by, reason).await {
            Ok(fresh) => Ok(fresh),
            Err(RuntimeError::Store(StoreError::NotFound(_))) => Err(StoppError::Unbekannt),
            Err(RuntimeError::AlreadyConcluded { outcome, .. }) => {
                Err(StoppError::Abgeschlossen(outcome))
            }
            Err(RuntimeError::CannotUnwind { .. }) => {
                Err(StoppError::Abgeschlossen("quarantined".to_owned()))
            }
            Err(e) => Err(StoppError::Journal(e.to_string())),
        }
    }

    /// Admit the desk assistant's proposal for one open entry of `art` — once.
    ///
    /// The event id is the entry's ([`super::vorschlag::ereignis`]), so the
    /// admission key makes a second tick, a restart or a second instance meet
    /// the original run. The payload names no MaLo, so the run's case is
    /// correlated on that id alone and [`vorschlag_of`](Self::vorschlag_of)
    /// finds it again. `None` when the desk assistant is not activated.
    pub async fn vorschlag_zulassen(
        &self,
        art: super::vorschlag::Art,
        entry: &str,
    ) -> Option<Accepted> {
        let id = super::vorschlag::ereignis(art, entry);
        let source = mako_service::source("agentd", self.tenant.as_str());
        let envelope = Envelope {
            id: &id,
            source: &source,
            event_type: "manual",
        };
        let mut input = serde_json::Map::new();
        input.insert("frage".to_owned(), super::vorschlag::FRAGE.into());
        input.insert(art.key().to_owned(), entry.into());
        self.accept_named(super::vorschlag::SKILL, envelope, Value::Object(input))
            .await
    }

    /// Admit the one follow-up proposal run for an entry whose proposal the
    /// gate refused: the desk assistant asked again with the refusal —
    /// stage, code, rule, segment and the service's sentence — as fields of
    /// its input. The verdict is computed after a run concluded, so the repair
    /// is a second run on the same case (correlated on the entry's event id),
    /// never a turn inside the first. Keyed on the entry, so it is admitted
    /// once: a refused follow-up meets this same run and starts none.
    /// `None` when the desk assistant is not activated.
    pub async fn vorschlag_nachbessern(
        &self,
        art: super::vorschlag::Art,
        entry: &str,
        ablehnung: &super::pruefung::Pruefstufe,
    ) -> Option<Accepted> {
        let route = self
            .router
            .routes
            .iter()
            .find(|r| r.name == super::vorschlag::SKILL)?;
        let fall = super::vorschlag::ereignis(art, entry);
        let id = super::vorschlag::nachbesserung(art, entry);
        let source = mako_service::source("agentd", self.tenant.as_str());
        let envelope = Envelope {
            id: &id,
            source: &source,
            event_type: "manual",
        };
        let mut input = serde_json::Map::new();
        input.insert("frage".to_owned(), super::vorschlag::FRAGE.into());
        input.insert(art.key().to_owned(), entry.into());
        // The whole input is admitted untrusted (`label::admit`), the
        // service's sentence with it: it is data about the refusal.
        input.insert(
            "ablehnung".to_owned(),
            serde_json::json!({
                "stufe": ablehnung.stufe,
                "code": ablehnung.code,
                "regel": ablehnung.regel,
                "segment": ablehnung.segment,
                "text": ablehnung.text,
            }),
        );
        let payload = Value::Object(input);
        let correlation = super::label::correlation(&fall, &payload);
        let labelled = super::label::admit("manual", payload);
        Some(
            self.accept_prepared(route, envelope, correlation, labelled, None)
                .await,
        )
    }

    /// The waiting proposal of one entry of `art`, read from its run's
    /// journal: `None` when no proposal run was admitted for it. A proposal
    /// naming another kind's action is dropped — a Disput is never offered
    /// „freigeben". Never starts a run.
    ///
    /// # Errors
    ///
    /// The case store or the journal failing.
    pub async fn vorschlag_of(
        &self,
        art: super::vorschlag::Art,
        entry: &str,
        reader: &str,
    ) -> Result<Option<Answer>, String> {
        let Some(cases) = self.runtime.cases() else {
            return Ok(None);
        };
        let key =
            agentplane::core::CorrelationKey::new("event", super::vorschlag::ereignis(art, entry));
        let Some(case) = cases.correlate(&[key]).await.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(case) = cases.case(case).await.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(run) = case.runs.last() else {
            return Ok(None);
        };
        let mut answer = self.answer(&run.to_string(), reader).await?;
        if let Some(a) = answer.as_mut() {
            a.vorschlag = a
                .vorschlag
                .take()
                .filter(|v| super::vorschlag::Art::von_aktion(&v.aktion) == Some(art));
            if let Some(v) = a.vorschlag.as_ref() {
                a.pruefvermerk = Some(self.pruefvermerk_sichern(*run, art, entry, v).await?);
            }
        }
        Ok(answer)
    }

    /// The Prüfvermerk of `entry`'s proposal: the one stored on its run, or —
    /// when none is — the gate's verdict, stored now. Stored once per run, so
    /// every reader sees the verdict the first one did. A tick calls this for
    /// every open entry, so no proposal reaches the Desk unchecked.
    ///
    /// # Errors
    ///
    /// The journal failing.
    pub async fn pruefvermerk_sichern(
        &self,
        run: agentplane::core::RunId,
        art: super::vorschlag::Art,
        entry: &str,
        vorschlag: &Vorschlag,
    ) -> Result<super::pruefung::Pruefvermerk, String> {
        use super::pruefung::{METRIK, PRUEFER};
        use agentplane::core::{Assessment, Operator, Score};

        if let Some(stored) = self.pruefvermerk_gespeichert(run).await? {
            return Ok(stored);
        }
        let vermerk = super::pruefung::pruefen(
            &self.pruefer,
            art,
            entry,
            &vorschlag.aktion,
            vorschlag.antwortcode.as_deref(),
        )
        .await;
        let by = Operator::connected(PRUEFER).map_err(|e| e.to_string())?;
        // The rationale holds the stages; a service sentence long enough to
        // overflow it is cut, never the verdict.
        let mut rationale = serde_json::to_string(&vermerk).map_err(|e| e.to_string())?;
        if rationale.len() > Assessment::MAX_RATIONALE {
            let mut kurz = vermerk.clone();
            for s in &mut kurz.stufen {
                s.text = s.text.take().map(|t| t.chars().take(400).collect());
            }
            rationale = serde_json::to_string(&kurz).map_err(|e| e.to_string())?;
        }
        let verdict = Assessment::new(
            run,
            METRIK,
            Score::Label(vermerk.urteil.label().to_owned()),
            by,
            time::OffsetDateTime::now_utc(),
            Some(rationale),
        )
        .map_err(|e| e.to_string())?;
        if let Err(e) = self.runtime.assess(verdict).await {
            // Not stored is not passed: the reader still gets the verdict, and
            // the next tick stores it.
            tracing::warn!(%run, error = %e, "agentd: the Prüfvermerk was not stored");
        }
        Ok(vermerk)
    }

    /// The Prüfvermerk stored on `run`, if one is.
    async fn pruefvermerk_gespeichert(
        &self,
        run: agentplane::core::RunId,
    ) -> Result<Option<super::pruefung::Pruefvermerk>, String> {
        use super::pruefung::{METRIK, PRUEFER, PruefUrteil, Pruefvermerk};
        let verdicts = self
            .runtime
            .assessments(run)
            .await
            .map_err(|e| e.to_string())?;
        Ok(verdicts
            .current()
            .into_iter()
            .filter(|a| a.name() == METRIK && a.by().actor() == PRUEFER)
            .find_map(|a| {
                let agentplane::core::Score::Label(label) = a.value() else {
                    return None;
                };
                let urteil = PruefUrteil::from_label(label)?;
                // A rationale sealed to a key ring this plane does not hold
                // still leaves the verdict.
                Some(
                    a.rationale()
                        .and_then(|r| serde_json::from_str::<Pruefvermerk>(r).ok())
                        .filter(|v| v.urteil == urteil)
                        .unwrap_or(Pruefvermerk {
                            urteil,
                            stufen: Vec::new(),
                            grund: None,
                            body_sha256: None,
                            geprueft_um: String::new(),
                        }),
                )
            }))
    }

    /// What to tell the emitter about a whole fan-out.
    ///
    /// Any retryable refusal keeps the whole message retryable. Runs already
    /// admitted hold their `(source, id, specialist)` keys, so a redelivery
    /// returns those same runs while giving the refused specialist another
    /// admission attempt. A permanent refusal does not poison successful work.
    ///
    /// An empty fan-out — nothing subscribes — is
    /// [`Admitted`](Reception::Admitted), because a message nobody wants must
    /// not be retried forever; the door answers it `204` before reaching here.
    #[must_use]
    pub fn reception(accepted: &[Accepted]) -> Reception {
        if accepted.iter().any(|a| a.retryable) {
            return Reception::Retry;
        }
        if accepted.iter().any(|a| a.refused.is_none()) || accepted.is_empty() {
            return Reception::Admitted;
        }
        Reception::Unprocessable
    }

    async fn accept_one(
        &self,
        route: &Route,
        event: Envelope<'_>,
        payload: Value,
        starter: Option<&str>,
    ) -> Accepted {
        let refused = |why: String, retryable: bool| Accepted {
            agent_name: route.name.to_owned(),
            run_id: String::new(),
            fresh: false,
            refused: Some(why),
            retryable,
        };

        let (correlation, input) = match Self::prepare(route, event, payload) {
            Ok(prepared) => prepared,
            // Permanent by construction: the payload carried no identifier this
            // plane could re-validate, and it will carry none on the next
            // delivery of the same bytes either.
            Err(why) => return refused(why.to_owned(), false),
        };
        self.accept_prepared(route, event, correlation, input, starter)
            .await
    }

    /// Admit one prepared run, keyed on `event`'s admission key.
    async fn accept_prepared(
        &self,
        route: &Route,
        event: Envelope<'_>,
        correlation: super::label::Correlation,
        input: agentplane::core::Tainted<Value>,
        starter: Option<&str>,
    ) -> Accepted {
        let refused = |why: String, retryable: bool| Accepted {
            agent_name: route.name.to_owned(),
            run_id: String::new(),
            fresh: false,
            refused: Some(why),
            retryable,
        };

        let mut terms = agentplane::runtime::RunTerms::default()
            .correlated(correlation.kind, &correlation.keys);
        if let Some(starter) = starter {
            terms = terms.admitted_by(starter);
        }
        match self
            .runtime
            .start(route.capability.as_str(), input)
            .terms(terms)
            .once(event.admission_key(route.name))
            .spawn()
            .await
        {
            Ok(spawned) => {
                if spawned.fresh {
                    info!(
                        agent = route.name,
                        event_id = event.id,
                        run_id = %spawned.run,
                        "admitted"
                    );
                } else {
                    info!(
                        agent = route.name,
                        event_id = event.id,
                        run_id = %spawned.run,
                        "this event was already admitted — answering with the original run"
                    );
                }
                Accepted {
                    agent_name: route.name.to_owned(),
                    run_id: spawned.run.to_string(),
                    fresh: spawned.fresh,
                    refused: None,
                    retryable: false,
                }
            }
            Err(e) => {
                // **Unknown means retryable**, and the asymmetry is deliberate.
                // `RuntimeError` is `#[non_exhaustive]`, so a variant added
                // upstream lands here; treating it as permanent would
                // dead-letter a market message on a failure mode nobody has
                // classified yet, while treating it as transient costs the
                // emitter's retry schedule and then dead-letters it anyway.
                // Losing a message is not recoverable; spending five attempts is.
                let retryable = !matches!(
                    e,
                    agentplane::core::RuntimeError::PolicyDenied(_)
                        | agentplane::core::RuntimeError::NoProvider { .. }
                        | agentplane::core::RuntimeError::PlanContract(_)
                        | agentplane::core::RuntimeError::UnknownTenant(_)
                );
                // `warn` rather than `error`: the commonest refusal here is a
                // quota ceiling, which is back-pressure and not a fault.
                warn!(
                    agent = route.name,
                    event_id = event.id,
                    retryable,
                    error = %e,
                    "admission refused"
                );
                refused(e.to_string(), retryable)
            }
        }
    }

    /// Run every specialist subscribing to this event, and **wait** for them.
    ///
    /// For a caller that needs the outcome in hand — the specialist suites.
    /// Both HTTP doors take [`accept`](Self::accept) instead: holding a request
    /// open for the length of a model call times the caller out.
    ///
    /// Each match is its own run on its own journal — independent opinions, not
    /// one run's internal concurrency. Returns one decision per specialist, in
    /// routing order; an empty result means nothing subscribed.
    ///
    /// Admission is keyed, so a redelivery of the same `(source, id)` is
    /// answered with the runs it already started rather than starting more.
    pub async fn dispatch(&self, event: Envelope<'_>, payload: Value) -> Vec<AgentDecision> {
        let matched = self.router.matching(event.event_type);
        if matched.is_empty() {
            info!(
                event_type = event.event_type,
                "no specialist subscribes to this event"
            );
            return Vec::new();
        }

        let mut decisions = Vec::with_capacity(matched.len());
        for route in matched {
            decisions.push(self.run_one(route, event, payload.clone()).await);
        }
        decisions
    }

    /// Run one named specialist directly, bypassing routing.
    ///
    /// Returns `None` when no specialist by that name exists.
    pub async fn dispatch_one(
        &self,
        name: &str,
        event: Envelope<'_>,
        payload: Value,
    ) -> Option<AgentDecision> {
        let route = self.router.routes.iter().find(|r| r.name == name)?;
        Some(self.run_one(route, event, payload).await)
    }

    /// A decision recording that the plane declined to start a run.
    ///
    /// Not a failure of the agent — the agent never ran. It is on the record
    /// because a specialist that silently receives nothing is indistinguishable
    /// from one that ran and found nothing.
    ///
    /// It spends no admission key either, which is the point of admitting late:
    /// a refusal here leaves the key unclaimed, so a corrected redelivery is
    /// admitted rather than answered with the refusal.
    fn did_not_run(route: &Route, event: Envelope<'_>, why: &str) -> AgentDecision {
        AgentDecision {
            agent_name: route.name.to_owned(),
            run_id: String::new(),
            event_id: event.id.to_owned(),
            event_type: event.event_type.to_owned(),
            outcome: "not-admitted".to_owned(),
            summary: why.to_owned(),
            admitted: None,
            waiting_for: None,
            tokens: 0,
        }
    }

    /// The business keys and the labelled input one specialist is admitted with.
    ///
    /// Shared by both doors so the trust boundary is drawn in one place: the
    /// blocking [`dispatch`](Self::dispatch) and the admit-and-continue
    /// [`accept`](Self::accept) both doors use. Two copies
    /// of this would be two opinions about what a `planned` specialist may see.
    ///
    /// `Err` is the sentence explaining why nothing ran. A sentence rather than
    /// a decision, because the two doors report a refusal in different shapes —
    /// an [`AgentDecision`] with `outcome: not-admitted`, or an [`Accepted`]
    /// with `refused` — and the *reason* is the only part they share.
    fn prepare(
        route: &Route,
        event: Envelope<'_>,
        payload: Value,
    ) -> Result<(super::label::Correlation, agentplane::core::Tainted<Value>), &'static str> {
        // Read the business keys before the payload is consumed by labelling:
        // which case this run joins is a question of fact about the message,
        // decided the same way for every specialist that receives it.
        let correlation = super::label::correlation(event.id, &payload);

        // Admission is where mako's trust boundary is drawn, and the label is
        // part of the value rather than part of the method name: every door
        // takes a `Tainted<Value>`. Almost nothing in a CloudEvent payload
        // is trusted — a MaLo came out of a counterparty's UTILMD, a `reference`
        // is text they wrote — so `plane::label` carries the real labels in.
        let input = match route.execution == RouteExecution::Planned {
            // A `planned` agent refuses untrusted input — the plan it compiles
            // is the authorization graph. It gets the re-validated identifiers
            // and reaches the rest through its granted tools.
            true => match super::label::routing_envelope(&payload) {
                Some(envelope) => envelope,
                None => {
                    warn!(
                        agent = route.name,
                        event_type = event.event_type,
                        "no re-validated identifier in the payload — a planned specialist \
                         has nothing to plan from"
                    );
                    return Err(NO_TRUSTED_INPUT);
                }
            },
            false => super::label::admit(event.event_type, payload),
        };
        Ok((correlation, input))
    }

    async fn run_one(&self, route: &Route, event: Envelope<'_>, payload: Value) -> AgentDecision {
        let (event_id, event_type) = (event.id, event.event_type);
        let (correlation, input) = match Self::prepare(route, event, payload) {
            Ok(prepared) => prepared,
            Err(why) => return Self::did_not_run(route, event, why),
        };

        // Correlated **and keyed**, neither alone.
        //
        // Correlated: a run outside a case cannot register an obligation or open
        // a task, so `requires_approval` would fail at dispatch instead of
        // asking a human. The keys are the re-validated identifiers, which makes
        // the case the erasure unit for one Marktlokation.
        //
        // Keyed: correlation decides *which case*, the key decides *whether at
        // all*. Correlation alone would join a redelivery to the right case and
        // start a second run inside it — and since the one dispatching grant
        // suspends on a four-eyes decision, that second run puts a second
        // identical Freigabe in front of a reviewer. The store claims the key
        // inside the transaction that appends the run's first record, so this
        // holds across instances and across a restart.
        let admitted = self
            .runtime
            .start(route.capability.as_str(), input)
            .terms(
                agentplane::runtime::RunTerms::default()
                    .correlated(correlation.kind, &correlation.keys),
            )
            .once(event.admission_key(route.name))
            .run()
            .await;

        // The answer when there is one; the *reason* when there is not. A failed
        // run with an empty summary reads as "the agent said nothing", when the
        // truth is "the runtime refused, and said why" — and the why is the only
        // actionable part.
        let told = |o: &agentplane::runtime::RunOutcome| {
            o.output
                .as_ref()
                .map(|t| t.peek().to_string())
                .or_else(|| o.reason().map(|r| r.into_owned()))
                .unwrap_or_default()
        };

        let (run_id, status, summary, tokens, admission) = match admitted {
            Ok(Admission::Fresh(o)) => (
                o.run_id.to_string(),
                o.status.clone(),
                told(&o),
                o.spend().tokens,
                Admitted::Fresh,
            ),
            // A duplicate is answered, not refused: a caller that retried wants
            // the original run. `Replayed` carries no output — a step's result
            // is reconstructed by replay rather than stored — so the summary is
            // the conclusion's reason, and its absence means the original run
            // succeeded and its answer is under `/oversight/runs/{id}`.
            Ok(Admission::Replayed(o)) => {
                info!(
                    agent = route.name,
                    event_id,
                    run_id = %o.run_id,
                    "this event was already admitted — answering with the original run"
                );
                let summary = o.reason().map_or_else(
                    || {
                        format!(
                            "This event was already admitted for {}. The original run's answer \
                             stands; read it at /api/v1/oversight/runs/{}.",
                            route.name, o.run_id
                        )
                    },
                    std::borrow::Cow::into_owned,
                );
                (
                    o.run_id.to_string(),
                    o.status.clone(),
                    summary,
                    o.spend().tokens,
                    Admitted::Replayed,
                )
            }
            // Still executing. The honest answer is *accepted, already in
            // progress*, naming the run — never a failure, because a
            // retry-provoking answer here is how a redelivery storm starts.
            Ok(Admission::InFlight(run)) => {
                info!(
                    agent = route.name,
                    event_id,
                    run_id = %run,
                    "this event is already being handled"
                );
                return AgentDecision {
                    agent_name: route.name.to_owned(),
                    run_id: run.to_string(),
                    event_id: event_id.to_owned(),
                    event_type: event_type.to_owned(),
                    outcome: "running".to_owned(),
                    summary: format!(
                        "This event was already admitted for {} and that run has not \
                         concluded yet; follow it at /api/v1/oversight/runs/{run}.",
                        route.name
                    ),
                    admitted: Some(Admitted::InFlight),
                    waiting_for: None,
                    tokens: 0,
                };
            }
            Err(e) => {
                warn!(agent = route.name, error = %e, "agent run failed to start");
                return AgentDecision {
                    agent_name: route.name.to_owned(),
                    run_id: String::new(),
                    event_id: event_id.to_owned(),
                    event_type: event_type.to_owned(),
                    outcome: "failed".to_owned(),
                    summary: e.to_string(),
                    // A refused admission spends no key — the key and the
                    // records commit together or not at all — so a corrected
                    // redelivery is admitted rather than answered with this.
                    admitted: None,
                    waiting_for: None,
                    tokens: 0,
                };
            }
        };

        // A suspended run is not a failure: it is waiting for a human decision
        // or an inbound event, and it costs a database row until then.
        let outcome_label = match &status {
            RunStatus::Succeeded => "completed",
            RunStatus::Failed(_) => "failed",
            RunStatus::Suspended(_) => "suspended",
            RunStatus::Exhausted(_) => "exhausted",
            RunStatus::Quarantined(_) => "quarantined",
            // A replan is in-flight, not an outcome; a cancellation was asked
            // for by an operator. Neither is a fault, and neither is success.
            RunStatus::Replanning(_) => "replanning",
            RunStatus::Cancelled { .. } => "cancelled",
            // Abandoned is not cancelled: a cancellation unwinds and puts the
            // world back, this closes a run whose outcome nobody could
            // establish and leaves whatever it did standing. Distinct label,
            // because the two need opposite follow-up.
            RunStatus::Abandoned { .. } => "abandoned",
            // A pause, not a fault: the authority the run acts for was
            // withdrawn by a `subject:` halt, its completed work stands, and
            // lifting the halt resumes it.
            RunStatus::Withheld { .. } => "withheld",
            // Runs the plane opens over its own state — a sweep, a break-glass
            // crossing, a lifted halt or hold, an observed session. None is an
            // admitted agent run, so none reaches here from a dispatch; the
            // arm spells them as the journal does rather than inventing a word.
            status @ (RunStatus::Swept
            | RunStatus::BrokeGlass { .. }
            | RunStatus::HaltLifted { .. }
            | RunStatus::HoldReleased { .. }
            | RunStatus::Assessed { .. }
            | RunStatus::Observed) => status.as_str(),
        };

        // Why it is waiting, not merely that it is. A run suspended on an
        // approval needs a reviewer; one waiting for an APERAK needs patience
        // or a counterparty chased. Both read as "suspended" without this.
        let waiting_for = match &status {
            RunStatus::Suspended(reason) => Some(reason.to_string()),
            RunStatus::Withheld { subject, .. } => Some(format!(
                "the withdrawn authority '{subject}' to be restored"
            )),
            _ => None,
        };

        // A replayed conclusion is old news: warning on it would page somebody
        // about a run they already looked at.
        if !matches!(status, RunStatus::Succeeded) && admission == Admitted::Fresh {
            warn!(
                agent = route.name,
                run_id,
                outcome = outcome_label,
                waiting_for = waiting_for.as_deref().unwrap_or(""),
                "agent run did not complete"
            );
        }

        AgentDecision {
            agent_name: route.name.to_owned(),
            run_id,
            event_id: event_id.to_owned(),
            event_type: event_type.to_owned(),
            outcome: outcome_label.to_owned(),
            summary,
            admitted: Some(admission),
            waiting_for,
            tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fate is the decision processd recorded, against the body
    /// the proposal was checked for.
    #[test]
    fn a_proposals_fate_is_read_off_the_decided_entry() {
        let entry = |status: &str, sha: Option<&str>| serde_json::json!({ "status": status, "gesendet_sha256": sha });
        let s = |aktion, geprueft, e: &Value| schicksal(aktion, geprueft, e);
        assert_eq!(
            s("ablehnen", Some("h"), &entry("Rejected", Some("h"))),
            Ok(VorschlagSchicksal::Sent)
        );
        assert_eq!(
            s("ablehnen", Some("h"), &entry("Rejected", Some("other"))),
            Ok(VorschlagSchicksal::Edited)
        );
        assert_eq!(
            s("ablehnen", None, &entry("Rejected", Some("h"))),
            Ok(VorschlagSchicksal::Edited),
            "a body nobody checked is not the proposal sent"
        );
        assert_eq!(
            s("freigeben", Some("h"), &entry("Rejected", Some("h"))),
            Ok(VorschlagSchicksal::Dismissed),
            "the other action is the proposal dismissed"
        );
        assert_eq!(
            s("freigeben", Some("h"), &entry("Expired", None)),
            Ok(VorschlagSchicksal::Dismissed)
        );
        assert!(s("freigeben", Some("h"), &entry("Pending", None)).is_err());
    }

    fn refused(name: &str, retryable: bool) -> Accepted {
        Accepted {
            agent_name: name.to_owned(),
            run_id: String::new(),
            fresh: false,
            refused: Some("nope".to_owned()),
            retryable,
        }
    }

    fn admitted(name: &str) -> Accepted {
        Accepted {
            agent_name: name.to_owned(),
            run_id: "run_1".to_owned(),
            fresh: true,
            refused: None,
            retryable: false,
        }
    }

    /// **Partial success with a transient refusal is retried.**
    ///
    /// The admitted specialist's key makes redelivery idempotent, while the
    /// refused specialist needs the redelivery to get another admission attempt.
    #[test]
    fn a_fan_out_with_a_retryable_refusal_asks_for_a_resend() {
        assert_eq!(
            Plane::reception(&[refused("a", true), admitted("b")]),
            Reception::Retry
        );
    }

    /// A permanent refusal cannot become admissible when the same bytes are
    /// delivered again, so it does not hold back specialists that did start.
    #[test]
    fn a_fan_out_with_only_permanent_refusals_and_an_admission_is_accepted() {
        assert_eq!(
            Plane::reception(&[refused("a", false), admitted("b")]),
            Reception::Admitted
        );
    }

    /// Nothing subscribing is not a retry.
    ///
    /// The door answers `204` before reaching here, but a classifier that
    /// called an empty fan-out retryable would resend every unsubscribed event
    /// until the emitter gave up — a dead-letter list filled with messages
    /// nothing was ever going to want.
    #[test]
    fn an_empty_fan_out_is_not_retryable() {
        assert_eq!(Plane::reception(&[]), Reception::Admitted);
    }

    /// All refused, something transient: resend.
    #[test]
    fn a_transient_refusal_asks_for_a_resend() {
        assert_eq!(
            Plane::reception(&[refused("a", true), refused("b", true)]),
            Reception::Retry
        );
    }

    /// All refused, nothing transient: dead-letter now.
    ///
    /// mako's emitter treats every 4xx except 429 as permanent, so this is what
    /// puts the message in front of an operator today instead of after five
    /// attempts that could not have changed the answer.
    #[test]
    fn an_entirely_permanent_refusal_is_unprocessable() {
        assert_eq!(
            Plane::reception(&[refused("a", false), refused("b", false)]),
            Reception::Unprocessable
        );
    }

    /// **One transient refusal makes the message worth resending.**
    ///
    /// The safe direction: a resend re-attempts the specialist that hit a quota
    /// ceiling, and costs the permanently-refusing one a second identical
    /// refusal. Requiring *all* refusals to be transient would dead-letter a
    /// message that one specialist was merely too busy to take.
    #[test]
    fn a_mix_of_refusals_follows_the_retryable_one() {
        assert_eq!(
            Plane::reception(&[refused("a", false), refused("b", true)]),
            Reception::Retry
        );
    }

    /// Every specialist that subscribes to an event has a manifest to run.
    ///
    /// The failure this prevents is silent: an event arrives, matches a trigger,
    /// and routes to a capability no agent provides. Building the table at
    /// startup turns that into a refusal to boot.
    #[test]
    fn the_routing_table_pairs_every_specialist_with_its_manifest() {
        let router =
            Router::build(&Activation::all()).expect("every specialist has a parseable manifest");
        assert_eq!(
            router.routes().len(),
            crate::builtin::all().count(),
            "one route per compiled specialist"
        );
        assert!(
            router.routes().iter().all(|r| !r.capability.is_empty()),
            "a route with no capability would run nothing"
        );
    }

    #[test]
    fn coded_specialists_are_reported_as_coded() {
        let router = Router::build(&Activation::all()).expect("routes");
        for name in crate::skills::CODED {
            let route = router
                .routes()
                .iter()
                .find(|route| route.name == *name)
                .expect("coded route");
            assert_eq!(route.execution, RouteExecution::Coded, "{name}");
        }
    }

    fn erasure_plane(local: Stores, tenant: &TenantId, keyring: Arc<dyn KeyRing>) -> Plane {
        let policy =
            crate::plane::policy::engine(crate::plane::policy::DEFAULT_POLICY).expect("policy");
        Plane::new(
            local,
            PlaneConfig {
                owner: "erasure-test",
                tenant,
                activated: &Activation::named(vec![
                    crate::skills::GabiAllocationTriage::NAME.to_owned(),
                ]),
                providers: Vec::new(),
                tool_servers: Vec::new(),
                policy,
                keyring: Some(keyring),
                outbox: None,
                signer: None,
                quota: agentplane::quota::TenantQuota::default(),
            },
        )
        .expect("plane")
    }

    async fn open_matter(cases: &dyn CaseStore, name: &str) -> CaseId {
        cases
            .correlate_or_open(
                "matter",
                &[agentplane::core::CorrelationKey::new("doc", name)],
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap()
            .case_id()
    }

    /// umbrella-handoff/SR-217. A case must belong to this tenant and be safe to erase.
    #[tokio::test]
    async fn erasing_a_case_destroys_its_wrapping_key() {
        let tenant = TenantId::new("9900357000004").expect("tenant");
        let store = agentplane::store::RedbStore::open_in_memory().unwrap();
        let other = TenantId::new("other-operator").unwrap();
        let local = Stores::redb(store.clone(), &tenant);
        let remote = Stores::redb(store, &other);
        let cases = Arc::clone(&local.cases);
        let case = open_matter(cases.as_ref(), "local").await;
        let foreign = open_matter(remote.cases.as_ref(), "local").await;
        remote.cases.close(foreign).await.unwrap();
        let keyring = Arc::new(agentplane::testkit::MemoryKeyRing::new());
        let scope = agentplane::keyring::scope(&tenant, &case.to_string());
        let (_, wrapped) = keyring.data_key(&scope).await.unwrap();
        let other_scope = agentplane::keyring::scope(&other, &case.to_string());
        let (_, other_wrapped) = keyring.data_key(&other_scope).await.unwrap();
        let plane = erasure_plane(local, &tenant, keyring.clone());
        assert!(matches!(
            plane.erase_case(foreign, "wrong tenant").await,
            Err(EraseError::CaseNotFound)
        ));
        assert!(matches!(
            plane.erase_case(case, "open").await,
            Err(EraseError::CaseOpen)
        ));
        let hold = agentplane::core::LegalHold {
            placed_at: time::OffsetDateTime::now_utc(),
            reason: "preservation order".into(),
            by: agentplane::core::Operator::asserted("compliance").unwrap(),
        };
        assert!(cases.place_hold(case, &hold).await.unwrap());
        cases.close(case).await.unwrap();
        assert!(matches!(
            plane.erase_case(case, "held").await,
            Err(EraseError::Held)
        ));
        assert!(cases.erasure(case).await.unwrap().is_none());
        keyring
            .open(&wrapped)
            .await
            .expect("a refused key stays usable");
        assert!(cases.release_hold(case).await.unwrap());
        plane.erase_case(case, "approved").await.unwrap();
        plane.erase_case(case, "retry").await.unwrap();
        let decision = cases.erasure(case).await.unwrap().unwrap();
        assert!(decision.complete);
        assert_eq!(decision.reason, "approved");

        keyring
            .open(&other_wrapped)
            .await
            .expect("the other tenant keeps its case key");
        assert!(
            keyring.open(&wrapped).await.is_err(),
            "the case key still opens after erasure"
        );
    }

    #[tokio::test]
    async fn erasure_requires_a_recorded_conclusion_for_every_run() {
        let tenant = TenantId::new("local").unwrap();
        let local = Stores::redb(
            agentplane::store::RedbStore::open_in_memory().unwrap(),
            &tenant,
        );
        let cases = Arc::clone(&local.cases);
        let case = open_matter(cases.as_ref(), "unresolved").await;
        cases
            .attach_run(case, agentplane::core::RunId::generate())
            .await
            .unwrap();
        cases.close(case).await.unwrap();
        let keyring = Arc::new(agentplane::testkit::MemoryKeyRing::new());
        let scope = agentplane::keyring::scope(&tenant, &case.to_string());
        let (_, wrapped) = keyring.data_key(&scope).await.unwrap();
        let plane = erasure_plane(local, &tenant, keyring.clone());
        assert!(matches!(
            plane.erase_case(case, "request").await,
            Err(EraseError::RunActive)
        ));
        assert!(cases.erasure(case).await.unwrap().is_none());
        keyring.open(&wrapped).await.unwrap();
    }

    #[tokio::test]
    async fn erasure_honors_memory_holds_and_tenant_boundaries() {
        let tenant = TenantId::new("9900357000004").expect("tenant");
        let store = agentplane::store::RedbStore::open_in_memory().unwrap();
        let other = TenantId::new("other-operator").unwrap();
        let local = Stores::redb(store.clone(), &tenant);
        let remote = Stores::redb(store, &other);
        let item = agentplane::memory::MemoryItem {
            id: "shared-id".into(),
            subject: "shared-subject".into(),
            purpose: "support".into(),
            content: serde_json::json!({"note": "sample"}),
            provenance: vec![],
            sensitivity: agentplane::core::Sensitivity::Internal,
            trust: agentplane::core::Trust::Trusted,
            written_by: "operator".into(),
            version: 0,
            created_at: time::OffsetDateTime::now_utc(),
            expires_at: None,
            access_retention_seconds: None,
            superseded_at: None,
            derived_from: vec![],
        };
        for memory in [&local.memory, &remote.memory] {
            memory.remember(&item).await.unwrap();
        }
        let local_memory = Arc::clone(&local.memory);
        let plane = erasure_plane(
            local,
            &tenant,
            Arc::new(agentplane::testkit::MemoryKeyRing::new()),
        );
        local_memory.set_legal_hold(&item.id, true).await.unwrap();
        assert!(matches!(
            plane.forget_memory(&item.subject).await,
            Err(EraseError::Held)
        ));
        assert!(
            local_memory
                .current(&item.id, None)
                .await
                .unwrap()
                .is_some()
        );
        local_memory.set_legal_hold(&item.id, false).await.unwrap();
        let forgotten = plane.forget_memory(&item.subject).await.unwrap();
        assert_eq!(forgotten, 1);
        assert!(
            local_memory
                .current(&item.id, None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            remote
                .memory
                .current(&item.id, None)
                .await
                .unwrap()
                .unwrap()
                .content,
            item.content
        );
    }

    /// Fan-out is by subscription, and several specialists may share an event.
    #[test]
    fn one_event_can_match_several_specialists() {
        let router = Router::build(&Activation::all()).expect("routes");
        let matched = router.matching("de.mako.engine.process.failed");
        assert!(
            !matched.is_empty(),
            "a process failure must reach at least one specialist"
        );
    }

    /// The webhook's admission filter is the routing table itself.
    ///
    /// Without this, an event a specialist subscribes to can be dropped at the
    /// door by a filter nobody reconciled with the manifests.
    #[test]
    fn the_admission_filter_accepts_exactly_what_a_specialist_subscribes_to() {
        let router = Router::build(&Activation::all()).expect("routes");

        // Every pattern any specialist declared is admitted. Concrete types are
        // used where the pattern is one; a glob is exercised through a member.
        for def in crate::builtin::all() {
            for pattern in def.trigger_patterns {
                let sample = mako_events::all()
                    .iter()
                    .find(|ev| mako_events::matches(pattern, ev))
                    .copied()
                    // A pattern with no emitter yet (UNEMITTED_PATTERNS) still
                    // has to be admitted, or wiring the emitter would not be
                    // enough to wake the specialist.
                    .unwrap_or(pattern);
                assert!(
                    router.accepts(sample),
                    "{}: subscribes to `{pattern}` but the webhook would drop `{sample}`",
                    def.name
                );
            }
        }

        assert!(
            !router.accepts("de.nobody.listens.here"),
            "an event nothing subscribes to is not admitted"
        );
    }

    /// Deactivating a specialist closes the door its subscriptions opened.
    #[test]
    fn an_unactivated_specialists_events_are_not_admitted() {
        let only = Activation::named(vec!["mako-agent".to_owned()]);
        let router = Router::build(&only).expect("routes");
        assert!(router.accepts(mako_events::mako::PROCESS_FAILED));
        assert!(
            !router.accepts(mako_events::obs::DEADLINE_APPROACHING),
            "deadline-alert-agent is not activated, so its events are not admitted"
        );
    }

    /// An event nothing subscribes to routes nowhere rather than to everything.
    #[test]
    fn an_unsubscribed_event_matches_nothing() {
        let router = Router::build(&Activation::all()).expect("routes");
        assert!(router.matching("de.nobody.listens.here").is_empty());
    }

    /// A specialist the operator did not enable receives nothing.
    ///
    /// The failure this prevents is the one the cutover introduced: routing
    /// built straight from the compiled table, so `[bundled_agents] enable`
    /// silently ran all 28 specialists in a deployment that asked for one.
    #[test]
    fn an_unactivated_specialist_is_absent_from_the_routing_table() {
        let only = Activation::named(vec!["mako-agent".to_owned()]);
        let router = Router::build(&only).expect("routes");

        assert_eq!(router.routes().len(), 1, "exactly the enabled specialist");
        assert_eq!(router.routes()[0].name, "mako-agent");

        // `processd-agent` also subscribes to this event, and must not appear.
        let matched = router.matching("de.mako.engine.process.failed");
        assert!(
            matched.iter().all(|r| r.name == "mako-agent"),
            "an unenabled specialist matched anyway: {:?}",
            matched.iter().map(|r| r.name).collect::<Vec<_>>()
        );
    }

    /// A name that matches no compiled specialist refuses to boot.
    ///
    /// In a role-scoped build this is the common operator error — enabling an
    /// agent that exists only in another Marktrolle's binary. Failing at
    /// startup names it; ignoring it presents as an agent that never fires.
    #[test]
    fn enabling_an_unknown_specialist_is_a_startup_failure() {
        let err = Router::build(&Activation::named(vec!["no-such-agent".to_owned()]))
            .expect_err("an unknown name must not boot");
        assert!(err.contains("no-such-agent"), "the error names it: {err}");
    }

    /// Enabling nothing routes nothing, rather than defaulting to everything.
    #[test]
    fn activating_no_specialist_routes_no_events() {
        let router = Router::build(&Activation::named(Vec::new())).expect("routes");
        assert!(router.routes().is_empty());
        assert!(router.matching("de.mako.engine.process.failed").is_empty());
    }
}

/// The model's proposal, if it made a well-formed one: an action the Desk
/// offers for one kind of decision, the code it would state, the finding it
/// rests on, and a Begründung checked against the call it cites. Anything
/// else is dropped rather than shown — a proposal the Desk cannot prefill is
/// no proposal.
fn vorschlag(
    raw: &Value,
    outputs: &std::collections::BTreeMap<String, &Value>,
) -> Option<Vorschlag> {
    let aktion = raw["aktion"].as_str()?;
    let art = super::vorschlag::Art::von_aktion(aktion)?;
    // Whether the action needs a code is the entry's to say — an escalation
    // is approved with one, a held answer without — and processd checks the
    // code against its tree when the person sends.
    let antwortcode = raw["antwortcode"].as_str().map(str::to_owned);
    let befund = raw["befund"]
        .as_str()
        .filter(|b| !b.is_empty())
        .map(str::to_owned);
    let text = |field: &str| {
        raw[field]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    let buchungsdatum = text("buchungsdatum");
    let grund = text("grund");
    let satz = super::beleg::Satz {
        text: raw["begruendung"].as_str()?.to_owned(),
        cites: raw["quelle"].as_str().map(str::to_owned),
    };
    let step = satz.cites.as_ref().and_then(|q| outputs.get(q).copied());
    // A Disput's proposal is belegt only on a finding the cited read names: a
    // ground the checker never raised is the model's, not the invoice's.
    let befund_belegt = match art {
        super::vorschlag::Art::Freigabe => true,
        super::vorschlag::Art::Disput => befund
            .as_deref()
            .is_some_and(|b| step.is_some_and(|o| nennt(o, b))),
        // A rebooking's date is one the cited read names — the service's first
        // open day — and a discard carries its reason.
        super::vorschlag::Art::Buchung => match aktion {
            "neu_buchen" => buchungsdatum
                .as_deref()
                .is_some_and(|d| step.is_some_and(|o| nennt(o, d))),
            _ => grund.is_some(),
        },
    };
    let belegt = super::beleg::belegt(&satz, step) && befund_belegt;
    Some(Vorschlag {
        aktion: aktion.to_owned(),
        antwortcode,
        befund,
        buchungsdatum,
        grund,
        begruendung: satz.text,
        quelle: satz.cites,
        belegt,
    })
}

/// Whether `wert` is one of the strings a tool output carries, verbatim.
fn nennt(output: &Value, wert: &str) -> bool {
    match output {
        Value::String(s) => s == wert,
        Value::Array(items) => items.iter().any(|i| nennt(i, wert)),
        Value::Object(map) => map.values().any(|i| nennt(i, wert)),
        _ => false,
    }
}

#[cfg(test)]
mod vorschlag_tests {
    use super::vorschlag;
    use serde_json::json;

    /// Only a proposal the Desk can prefill survives: one of its two actions,
    /// with or without a code — which one the entry needs is processd's to
    /// say — and anything else is dropped.
    #[test]
    fn a_proposal_the_desk_cannot_prefill_is_dropped() {
        let none = std::collections::BTreeMap::new();
        let v = |raw| vorschlag(&raw, &none);
        assert!(
            v(json!({"aktion": "ablehnen", "antwortcode": "A02", "begruendung": "x", "quelle": null}))
                .is_some()
        );
        assert!(
            v(json!({"aktion": "freigeben", "antwortcode": "A51", "begruendung": "x", "quelle": null}))
                .is_some()
        );
        assert!(
            v(json!({"aktion": "freigeben", "antwortcode": null, "begruendung": "x", "quelle": null}))
                .is_some()
        );
        assert!(
            v(json!({"aktion": "senden", "antwortcode": null, "begruendung": "x", "quelle": null}))
                .is_none()
        );
        assert!(v(json!({"aktion": "freigeben", "antwortcode": null})).is_none());
        assert!(v(json!(null)).is_none());
        assert!(
            v(json!({"aktion": "beilegen", "befund": "TariffDeviation", "begruendung": "x", "quelle": null}))
                .is_some()
        );
    }

    /// A Disput's proposal rests on a finding the cited read names. One
    /// naming a finding the checker never raised, or none, is shown as
    /// „nicht belegt" — the ground would be the model's, not the invoice's.
    #[test]
    fn a_dispute_proposal_is_belegt_only_on_a_finding_the_read_names() {
        let check = json!({
            "id": "r1",
            "outcome": "Dispute",
            "findings": [{ "kind": "TariffDeviation", "is_dispute": true, "message": "Preis weicht ab" }],
        });
        let outputs =
            std::collections::BTreeMap::from([("invoicd/get_check_result".to_owned(), &check)]);
        let v = |befund: Option<&str>| {
            vorschlag(
                &json!({
                    "aktion": "aufrechterhalten",
                    "antwortcode": null,
                    "befund": befund,
                    "begruendung": "Der Preis weicht vom Preisblatt ab.",
                    "quelle": "invoicd/get_check_result",
                }),
                &outputs,
            )
            .expect("well-formed")
        };
        let gestuetzt = v(Some("TariffDeviation"));
        assert!(gestuetzt.belegt);
        assert_eq!(gestuetzt.befund.as_deref(), Some("TariffDeviation"));
        assert!(
            !v(Some("ArithmeticError")).belegt,
            "a finding the read does not name"
        );
        assert!(!v(None).belegt, "no finding at all");
    }

    /// A rebooking is belegt only on the date the cited read names; a discard
    /// only with its reason.
    #[test]
    fn a_booking_proposal_rests_on_the_date_or_the_reason() {
        let parked = json!({
            "key": "rechnung:1",
            "buchungsdatum": "2026-01-20",
            "vorschlag_datum": "2026-02-01",
        });
        let outputs = std::collections::BTreeMap::from([(
            "accountingd/get_parked_booking".to_owned(),
            &parked,
        )]);
        let v = |aktion: &str, datum: Option<&str>, grund: Option<&str>| {
            vorschlag(
                &json!({
                    "aktion": aktion,
                    "antwortcode": null,
                    "befund": null,
                    "buchungsdatum": datum,
                    "grund": grund,
                    "begruendung": "Der Januar ist festgeschrieben.",
                    "quelle": "accountingd/get_parked_booking",
                }),
                &outputs,
            )
            .expect("well-formed")
        };
        let neu = v("neu_buchen", Some("2026-02-01"), None);
        assert!(neu.belegt);
        assert_eq!(neu.buchungsdatum.as_deref(), Some("2026-02-01"));
        assert!(
            !v("neu_buchen", Some("2026-03-01"), None).belegt,
            "a date the read does not name"
        );
        assert!(
            !v("verwerfen", None, None).belegt,
            "a discard without its reason"
        );
        assert!(v("verwerfen", None, Some("RE-1 ist gebucht")).belegt);
    }
}
