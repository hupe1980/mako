//! Startup phases, factored out of `async_main`.
//!
//! The phase table below links the functions it names. They are deliberately
//! crate-private — a startup phase is not API — so the links only resolve under
//! `--document-private-items`, which is the readership this module has.
#![allow(
    rustdoc::private_intra_doc_links,
    reason = "the links resolve under --document-private-items, the readership of this module"
)]
//!
//! `main` reads as the boot *order*; the work each step does lives here, so that
//! order stays visible rather than buried under state construction. Each phase
//! is independently callable, which is what lets the startup guards run as
//! ordinary tests.
//!
//! | Function | Phase |
//! |---|---|
//! | [`lock_data_dir`] | Refuse a second writer on the same SlateDB path |
//! | [`build_engine`] | Register the domain modules of `[deployment] rollen`; build the [`EngineContext`] |
//! | [`adapter_befunde`] | Every adapter registry covers every active format version |
//! | [`validate_dispatch_completeness`] | Every routed workflow has an ingest arm |
//! | [`servers`] | Bind and spawn the HTTP, AS4 and API-Webdienste ports |
//! | [`spawn_workers`] | Outbox, ERP webhook, deadlines, projections, retention purge |
//!
//! Everything above `spawn_workers` runs in `--check` mode too, which is why the
//! validations panic or return errors rather than logging: `--check` promises
//! that exit 0 means the configuration will start.
//!
//! ## Shutdown
//!
//! [`spawn_workers`] returns [`WorkerHandles`]. `main` cancels the shared token
//! and then *joins* them before closing the event store — see
//! [`WorkerHandles::join_all`] for why the join, not the cancel, is the
//! load-bearing step.
//!
//! ## Type alias
//!
//! `MakodCtx` names the concrete `EngineContext` type used throughout the
//! production daemon. Tests that need an engine context can build one with
//! `EngineBuilder::with_stores(...)` and store it as `MakodCtx`.
//!
//! [`EngineContext`]: mako_engine::builder::EngineContext

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use edi_energy::Platform;
use mako_engine::{
    builder::{EngineBuilder, EngineContext},
    store_slatedb::{
        SlateDbDeadlineStore, SlateDbInboxStore, SlateDbProcessRegistry, SlateDbSnapshotStore,
        SlateDbStore,
    },
};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::deployment::Rolle;
use crate::{
    adapters, deadline_dispatch, erp_adapter, ingest_dispatcher, malo_cache,
    party_registry::MpIdRegistry,
};

pub(crate) mod servers;

// ── HTTP middleware ───────────────────────────────────────────────────────────

/// Scope the request's W3C `traceparent` header into the engine task-local.
///
/// Every `OutboxMessage` created while handling the request captures it into
/// its persisted `trace_context`, and the delivery workers re-inject it into
/// outbound HTTP — end-to-end tracing across the asynchronous outbox boundary.
///
/// Layered onto all three ports by `servers`, which is why it lives here rather
/// than in the binary: `main.rs` and the lib target compile these files
/// separately, and only one of them can own the symbol the routers reference.
pub(crate) async fn trace_ctx_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let tp = mako_service::webhook::request_traceparent(req.headers()).map(str::to_owned);
    mako_engine::trace_ctx::TRACEPARENT
        .scope(tp, next.run(req))
        .await
}

/// The outbox retry duty: unacknowledged messages are retried for **72 hours**
/// (BDEW AS4 Kommunikationshandbuch, via
/// [`mako_as4::constants::MAX_RETRY_DURATION_SECS`]) before dead-lettering.
/// This window is the budget; the attempt count below is only a runaway belt —
/// the backoff is full-jitter, so a count cannot promise a duration.
pub(crate) const OUTBOX_RETRY_WINDOW: Duration =
    Duration::from_secs(mako_as4::constants::MAX_RETRY_DURATION_SECS);

/// Attempt belt for the outbox worker. At the 300 s backoff cap the expected
/// cadence is ~150 s, so 72 h needs ≈ 1 700 attempts; 10 000 leaves jitter
/// headroom while still bounding a pathological loop long before it matters.
pub(crate) const OUTBOX_MAX_ATTEMPTS: u32 = 10_000;

// ── Type aliases ──────────────────────────────────────────────────────────────

/// Concrete [`EngineContext`] type used by the `makod` production daemon.
///
/// Type alias for the five-parameter generic with the SlateDB-backed store
/// types.  Useful in tests and startup helpers to avoid repeating all five
/// type parameters.
pub(crate) type MakodCtx = EngineContext<
    SlateDbStore,
    SlateDbSnapshotStore,
    SlateDbStore,
    SlateDbDeadlineStore,
    SlateDbProcessRegistry,
>;

// ── lock_data_dir ─────────────────────────────────────────────────────────────

/// Exclusive local writer ownership, held through store and runtime shutdown.
pub struct LockedDataDir {
    path: std::path::PathBuf,
    _file: std::fs::File,
}

impl LockedDataDir {
    /// The resolved directory for this lock.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Open the local engine while holding this guard through its lifetime.
    ///
    /// # Errors
    ///
    /// Returns an error for a redirected database directory or a failed store open.
    #[must_use = "the opened store or its failure must be handled"]
    pub async fn open_store(&self) -> anyhow::Result<SlateDbStore> {
        use anyhow::Context as _;
        // A redirected db/ could put two separately locked roots over the same writer epoch.
        let db = self.path.join("db");
        match std::fs::symlink_metadata(&db) {
            Ok(meta) => anyhow::ensure!(
                meta.is_dir(),
                "{} must be a directory inside the locked data directory",
                db.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("inspect {}", db.display())),
        }
        info!(path = %self.path.display(), "opening persistent local-filesystem SlateDB store");
        Ok(SlateDbStore::open_local(&self.path).await?)
    }
}

/// Own the local writer lock and the resolved path to open under that lock.
///
/// # Errors
///
/// Returns an error if the directory is in use or the lock cannot be acquired.
#[must_use = "the writer needs its lock until all store tasks have stopped"]
pub fn lock_data_dir(data_dir: &std::path::Path) -> anyhow::Result<LockedDataDir> {
    use anyhow::Context as _;

    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("create data directory {}", data_dir.display()))?;
    let path = data_dir
        .canonicalize()
        .with_context(|| format!("resolve data directory {}", data_dir.display()))?;
    let lock_path = path.join(".makod.lock");
    let file = std::fs::File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open writer lock {}", lock_path.display()))?;
    match file.try_lock() {
        Ok(()) => {
            info!(path = %lock_path.display(), "acquired exclusive data-dir lock");
            Ok(LockedDataDir { path, _file: file })
        }
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
            "another makod instance is already using the data directory {}. Stop the local writer before opening its store.",
            path.display()
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("acquire exclusive writer lock {}", lock_path.display()))
        }
    }
}

// ── build_engine ──────────────────────────────────────────────────────────────

/// One engine module and the deployment roles that register it.
pub struct ModuleRow {
    /// The module's [`EngineModule::name`](mako_engine::builder::EngineModule::name).
    pub name: &'static str,
    /// The roles whose declaration registers it. Non-empty.
    pub rollen: &'static [Rolle],
    build: fn() -> Box<dyn mako_engine::builder::EngineModule>,
}

impl ModuleRow {
    /// A fresh instance of the module.
    #[must_use]
    pub fn build(&self) -> Box<dyn mako_engine::builder::EngineModule> {
        let module = (self.build)();
        debug_assert_eq!(module.name(), self.name, "a row names the module it builds");
        module
    }
}

/// Every domain module makod can register, with the roles that register it, in
/// registration order.
///
/// **The single list.** [`production_modules`] and [`modules_for`] read it; the
/// coverage guards in `tests/` call [`production_modules`] instead of restating
/// the stack. A copy falls behind when a module is added, and an omitted module
/// registers workflows whose deadlines nothing dispatches and silently shrinks
/// every figure the guards pin, so the list has to exist once.
///
/// The roles are `[deployment] rollen` tokens ([`Rolle`]); which ones a
/// deployment plays is a runtime declaration, checked against `[[party]]` by
/// [`crate::deployment::pruefe_rollen`]. `tests/it/startup_smoke.rs` pins
/// each role's module set.
pub const MODULE_TABLE: &[ModuleRow] = &[
    // GpkeModule — GPKE 55001–55018/55022–55024/55555/55600–55609 +
    //   INVOIC 31001/31002/31005/31006 + ORDERS Sperrung 17115–17117 +
    //   ORDERS/ORDRSP Konfiguration 17134/17135/19001/19002 + PARTIN
    //   37000–37006. Both sides of GPKE live here; the PidRouter separates
    //   them by Marktrolle. The MSB Strom receives four GPKE ORDERS — the
    //   Anfrage Sperrung 17116 and the Anfrage/Anforderung/Reklamation von
    //   Werten 17102/17004/17113 — and registers only those
    //   (`GpkeModule::register_pids_with_roles`). A deployment with none of
    //   the three Strom roles takes `GpkeReplies`: the LF Gas's 19110 and the
    //   PARTIN a BKV receives.
    ModuleRow {
        name: "gpke",
        rollen: &[
            Rolle::LfStrom,
            Rolle::NbStrom,
            Rolle::MsbStrom,
            Rolle::LfGas,
            Rolle::BkvStrom,
        ],
        build: || Box::new(mako_gpke::GpkeModule),
    },
    // WimModule — Messstellenbetrieb in **beiden Sparten**: 55039/55042/
    //   55051/55168 and the Gas twins 44039/44042/44051/44168/44183, ORDERS
    //   Geräteübernahme 17001–17011, INSRPT 23001–23012, INVOIC
    //   31009/31003/31004, and the ESA-side Wertebestellung of WiM Teil 2
    //   Kap. 4. One crate for both, so every WiM role loads it.
    ModuleRow {
        name: "wim",
        rollen: &[
            Rolle::MsbStrom,
            Rolle::MsbGas,
            Rolle::NbStrom,
            Rolle::NbGas,
            Rolle::EsaStrom,
        ],
        build: || Box::new(mako_wim::WimModule),
    },
    // A Strom MSB needs only the GeLi Gas reply to its request for a Gas
    // Messlokation (ORDERS AHB 1.1b ch. 4.1.1.2, p. 10).
    ModuleRow {
        name: "geli-gas",
        rollen: &[Rolle::LfGas, Rolle::NbGas, Rolle::MsbGas, Rolle::MsbStrom],
        build: || Box::new(mako_geli_gas::GeliGasModule),
    },
    // GaBiGasModule — INVOIC 31007/31008/31010 +
    //   COMDIS 29001 + MSCONS 13013 Allokationsliste. BKV/MGV interactions
    //   are GNB-side (BK7-24-01-008); the Lieferant Gas receives the 13013
    //   (NB an LF) and registers that alone.
    ModuleRow {
        name: "mako-gabi-gas",
        rollen: &[Rolle::LfGas, Rolle::NbGas, Rolle::TkGas],
        build: || Box::new(mako_gabi_gas::GaBiGasModule),
    },
    // MabisModule — Bilanzkreisabrechnung Strom (BK6-24-174): MSCONS
    //   Summenzeitreihen, IFTSTA Datenstatus, the MaBiS-ZP lifecycle. The
    //   Lieferant is party to the LF-SZR, the LF-AASZR, the Lieferanten-
    //   clearinglisten and the normierten Profile; on an LF-only deployment
    //   the module registers those PIDs alone (`mako_mabis::LF_PIDS`). The
    //   Bilanzkreisverantwortlicher is party to the BK-SZR, its Prüfmitteilung
    //   and Datenstatus, the Bilanzkreiszuordnungs- and BAS-Clearingliste and
    //   its Anforderungen; a BKV-only deployment registers those alone
    //   (`mako_mabis::BKV_PIDS`).
    ModuleRow {
        name: "mabis",
        rollen: &[Rolle::NbStrom, Rolle::LfStrom, Rolle::BkvStrom],
        build: || Box::new(mako_mabis::MabisModule),
    },
    // EmobModule — NZR-EMob / Modell 2 (BK6-20-160 Anlage 6, BK6-24-267):
    //   UTILMD 55238–55243, the three legs that move a Marktlokation into
    //   and out of the LPB's Bilanzierungsgebiet.
    //
    //   Registered for **both** Strom roles, because all three parties to the
    //   model answer one of the legs: the VNB answers the Anmeldung and the
    //   Abmeldung, the **LF** answers the Beendigung der Zuordnung (55240),
    //   and the LPB — whose wire role is NB — receives both its own
    //   answers. A `Marktrolle::Lpb` deployment is an NB deployment.
    //
    //   55235–55237 (Zuordnung des ZP der NGZ zur NZR) are deliberately
    //   **not** here: they are MaBiS — UTILMD AHB Strom 2.2 Kap. 13.16,
    //   answered from `E_0102`/`E_0103` — and `MabisModule` registers them
    //   as the `ZpSerie::NetzgangzeitreiheNzr` family of
    //   `mabis-zp-lifecycle`.
    ModuleRow {
        name: "emob",
        rollen: &[Rolle::NbStrom, Rolle::LfStrom],
        build: || Box::new(mako_emob::EmobModule),
    },
    // RedispatchModule — Redispatch 2.0 (§§ 13/13a/14 EnWG); XML routing +
    //   IFTSTA 21037/21038. VNB, ANB and ÜNB share the NB Strom deployment
    //   role; LF, MSB and gas-only deployments have no §13a obligations
    //   (BK6-20-059/060/061).
    ModuleRow {
        name: "redispatch",
        rollen: &[Rolle::NbStrom],
        build: || Box::new(mako_redispatch::RedispatchModule),
    },
    // EivModule — the Einsatzverantwortliche of Redispatch 2.0: sends the
    //   Planungsdaten, Nichtbeanspruchbarkeiten, Stammdaten and Kostenblatt to
    //   the Data Provider and answers an activation after a person's release.
    //   Its own role only: a Netzbetreiber deployment never answers as EIV,
    //   and the XML ingest separates the two sides by `ReceiverRole`.
    ModuleRow {
        name: "redispatch-eiv",
        rollen: &[Rolle::EivStrom],
        build: || Box::new(mako_redispatch::EivModule),
    },
];

/// Every domain module makod can register — the union over all roles, in
/// registration order.
///
/// The coverage guards and the name → driver tables read this: they describe
/// what the binary can run, which is every module whatever a deployment
/// declares. A deployment registers [`modules_for`] its `rollen`.
#[must_use]
pub fn production_modules() -> Vec<Box<dyn mako_engine::builder::EngineModule>> {
    MODULE_TABLE.iter().map(ModuleRow::build).collect()
}

/// The modules a deployment declaring `rollen` registers: every row naming one
/// of them, in registration order.
#[must_use]
pub fn modules_for(rollen: &BTreeSet<Rolle>) -> Vec<Box<dyn mako_engine::builder::EngineModule>> {
    MODULE_TABLE
        .iter()
        .filter(|row| row.rollen.iter().any(|r| rollen.contains(r)))
        .map(|row| {
            if row.name == "gpke"
                && ![Rolle::LfStrom, Rolle::NbStrom, Rolle::MsbStrom]
                    .iter()
                    .any(|r| rollen.contains(r))
            {
                Box::new(mako_gpke::GpkeReplies {
                    gas_supplier: rollen.contains(&Rolle::LfGas),
                    bkv: rollen.contains(&Rolle::BkvStrom),
                }) as Box<dyn mako_engine::builder::EngineModule>
            } else if row.name == "mako-gabi-gas" && !rollen.contains(&Rolle::NbGas) {
                Box::new(mako_gabi_gas::GasParticipantReplies {
                    supplier: rollen.contains(&Rolle::LfGas),
                    transportkunde: rollen.contains(&Rolle::TkGas),
                })
            } else if row.name == "geli-gas"
                && ![Rolle::LfGas, Rolle::NbGas, Rolle::MsbGas]
                    .iter()
                    .any(|r| rollen.contains(r))
            {
                Box::new(mako_geli_gas::geschaeftsdatenanfrage::StromMsbReplies)
                    as Box<dyn mako_engine::builder::EngineModule>
            } else {
                row.build()
            }
        })
        .collect()
}

/// Register the declared roles' domain modules and assemble the
/// [`EngineContext`].
///
/// # Panics
///
/// When `rollen` selects no module — [`crate::deployment::pruefe_rollen`]
/// refuses an empty declaration first, and every role registers at least one
/// module. `EngineBuilder::build` additionally panics when a registered module
/// declares a message type with no active `edi-energy` profile.
pub(crate) fn build_engine(
    store: &SlateDbStore,
    dead_letter_sink: mako_engine::store_slatedb::SlateDbDeadLetterSink,
    deployment_roles: mako_engine::marktrolle::DeploymentRoles,
    rollen: &BTreeSet<Rolle>,
) -> MakodCtx {
    let modules = modules_for(rollen);
    assert!(
        !modules.is_empty(),
        "the declared deployment roles {rollen:?} select no engine module"
    );

    EngineBuilder::with_stores(
        store.clone(),
        store.as_deadline_store(),
        store.as_process_registry(),
    )
    .with_event_store(store.clone())
    // Wire the durable snapshot store so replay cost is bounded to at most
    // 100 tail events per command dispatch instead of O(n) full replay.
    .with_snapshot_store(store.as_snapshot_store())
    // Wire the buffered dead-letter sink so every rejected EDIFACT message is
    // persisted to SlateDB for regulatory audit.
    .with_dead_letter_sink(dead_letter_sink)
    // Validate at startup that each domain module has an active edi-energy
    // profile for its declared message types.  The validator runs inside
    // EngineBuilder::build so a missing profile panics with an actionable message
    // rather than silently dead-lettering at first dispatch.
    .with_profile_validator({
        let today = mako_fristen::heute();
        move |msg_type| {
            // If the type code is unrecognised, treat as missing (fail-safe).
            let Some(mt) = edi_energy::MessageType::from_unh_code(msg_type) else {
                return false;
            };
            edi_energy::registry::ReleaseRegistry::global()
                .profiles_for(mt)
                .any(|p| match (p.valid_from(), p.valid_until()) {
                    (Some(from), Some(until)) => from <= today && today <= until,
                    (Some(from), None) => from <= today,
                    (None, _) => true, // legacy profile — always active
                })
        }
    })
    .register_many(modules)
    .with_deployment_roles(deployment_roles)
    .build()
    .with_business_clock(store.business_clock().clone())
}

// ── adapter_befunde ─────────────────────────────────────────────────

/// Every domain adapter registry's gaps against the active BDEW format
/// versions, as findings.
///
/// Called once during startup, before any worker is spawned and before the
/// `--check` early exit; a finding blocks the boot, because inbound messages
/// would otherwise be silently dead-lettered rather than dispatched.
///
/// The registry list is derived from [`adapters::coverage`], not maintained
/// here: a hand-written table of workflow names drifts, and a registry absent
/// from it is never checked at all.
pub(crate) fn adapter_befunde() -> Vec<mako_service::Befund> {
    use mako_service::findings::{Befund, Bereich};
    let known = adapters::known_fvs();
    if known.is_empty() {
        return vec![
            Befund::blockiert(
                "",
                "the compiled edi-energy profile registry declares no BDEW format version. \
                 Every adapter accepts only known format versions, so nothing would parse. \
                 Check the edi-energy feature set.",
            )
            .bereich(Bereich::Formatabdeckung),
        ];
    }
    let fv_names: Vec<&str> = known.iter().map(|fv| fv.as_str()).collect();

    let report = adapters::coverage();
    let gaps: Vec<Befund> = report
        .iter()
        .filter(|c| !c.uncovered.is_empty())
        .map(|c| {
            let missing: Vec<&str> = c.uncovered.iter().map(|fv| fv.as_str()).collect();
            Befund::blockiert(
                "",
                format!(
                    "{} has no adapter for {missing:?}: register the missing adapters in \
                     orchestrator/adapters/",
                    c.registry
                ),
            )
            .bereich(Bereich::Formatabdeckung)
        })
        .collect();

    if gaps.is_empty() {
        info!(
            registries = report.len(),
            adapters = report.iter().map(|c| c.adapters).sum::<usize>(),
            format_versions = ?fv_names,
            "adapter coverage validated"
        );
    }
    gaps
}

// ── validate_dispatch_completeness ───────────────────────────────────────────

/// Validate that every workflow name reachable via `PidRouter` has a
/// corresponding dispatch arm in [`EdifactIngestDispatcher`].
///
/// A PID → workflow mapping without a `match` arm in the ingest dispatcher
/// dead-letters every inbound message for that PID, so every workflow name in
/// `router` (unambiguous and commodity-qualified entries) must appear in
/// [`EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES`], the list of names with a
/// dispatch arm. A new workflow needs both the arm and the name.
///
/// # Panics
///
/// Panics when any PidRouter-registered workflow name is absent from
/// `EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES`.
pub(crate) fn validate_dispatch_completeness(router: &mako_engine::pid_router::PidRouter) {
    use std::collections::HashSet;
    let known: HashSet<&str> = ingest_dispatcher::EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES
        .iter()
        .copied()
        .collect();

    let mut missing: Vec<&str> = router
        .workflow_names()
        .into_iter()
        .filter(|name| !known.contains(name))
        .collect();
    missing.sort_unstable();

    if !missing.is_empty() {
        panic!(
            "startup failure: the following workflows are registered in the PidRouter \
             but have no dispatch arm in EdifactIngestDispatcher:\n  {}\n\
             Add a dispatch arm in ingest_dispatcher.rs AND add the workflow name to \
             EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES.",
            missing.join("\n  ")
        );
    }
    // Log what this deployment actually registers, not only what the
    // dispatcher could handle. `KNOWN_WORKFLOW_NAMES` is a const array and
    // identical in every deployment, so on its own it reads as "all workflows
    // active" even where the declared roles register a fraction of them.
    info!(
        registered_workflows = router.workflow_names().len(),
        registered_pids = router.registered_pids().count(),
        dispatch_arms = ingest_dispatcher::EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES.len(),
        "dispatch completeness validated"
    );
}

// ── MaBiS-ZP repeal reporting ────────────────────────────────────────────────

/// Report MaBiS-Zählpunkte still activated for a series a Festlegung has ended.
///
/// Runs after each catch-up of the `MabisZpRegister` fold. Today that means one
/// series: BK6-23-241 Tenorziffer 5 repeals MaBiS Kap. 17.2 with the end of
/// 30.09.2026, and the tägliche Ausfallarbeitsüberführungszeitreihe is not
/// republished as the Anlage zur BilAReM.
///
/// It **reports and does not act**. Sending a Deaktivierung would be a market
/// message on a guess: the repealing Beschluss is not in the mirror and no
/// source in hand says the NB owes one. What makod can say without guessing is
/// that the MaBiS-ZP is switched on and its series is gone.
///
/// Logged once per tick rather than deduplicated across ticks: the set is the
/// operator's work queue, it shrinks as they act, and a line that appears once
/// at start-up is the one nobody sees.
fn report_repealed_mabis_zp(register: &mako_mabis::zp_register::ZpRegister) {
    let unlesbar = register.unlesbar();
    if unlesbar > 0 {
        tracing::warn!(
            count = unlesbar,
            "MaBiS-ZP register: events that did not decode — the active set is \
             incomplete and under-reports",
        );
    }
    let heute = mako_fristen::heute();
    let betroffen = register.auf_beendeter_serie(heute);
    if betroffen.is_empty() {
        return;
    }
    tracing::warn!(
        count = betroffen.len(),
        date = %heute,
        "MaBiS-Zählpunkte are still activated for a series that no longer exists — \
         no Summenzeitreihe will be exchanged for them",
    );
    for a in betroffen {
        tracing::warn!(
            mabis_zp_id = %a.mabis_zp_id,
            serie = %a.serie.label(),
            ende = ?a.serie.endet_am(),
            abrechnungszeitraum = %a.billing_period,
            "MaBiS-ZP activated on a repealed series",
        );
    }
}

// ── spawn_workers ─────────────────────────────────────────────────────────────

/// Configuration for all background workers spawned after server bind.
///
/// Build from the parsed [`Cli`] and assembled engine context, then pass to
/// [`spawn_workers`].
///
/// [`Cli`]: crate::main::Cli
pub(crate) struct WorkersConfig {
    /// Assembled engine context (consumed by outbox and deadline workers).
    pub ctx: MakodCtx,
    /// Store shared across projection and ERP workers.
    pub store: SlateDbStore,
    /// Inbox store swept by the daily retention purge task.
    pub inbox_store_for_purge: SlateDbInboxStore,
    /// Shared Platform instance (used by the AS4 loopback path).
    pub platform: Arc<Platform>,
    /// Ingest dispatcher (used by the AS4 loopback path).
    pub ingest_dispatcher: Arc<ingest_dispatcher::EdifactIngestDispatcher>,
    /// Shared HTTP client (OIDC JWKS, MaLo-ID callbacks).
    pub http_client: reqwest::Client,
    /// Client carrying the mTLS identity for the EDI-Energy API-Webdienste.
    ///
    /// Separate from [`Self::http_client`] on purpose. That one fetches JWKS
    /// and posts to the operator's own webhook, where presenting an EMT.API
    /// certificate would be wrong; this one is the identity the BDEW services
    /// authenticate. One shared client cannot be both.
    pub webdienste_client: reqwest::Client,
    /// EMT.API signing key and certificate for content-layer signing, when
    /// the operator configured them.
    pub webdienste_signing: Option<crate::transport::webdienste::ContentSigning>,
    /// MaLo cache (for MaloIdentSender and MCP server).
    pub malo_cache: Arc<malo_cache::SlateDbMaloCache>,
    /// Graceful-shutdown token. Every worker below observes it and returns at
    /// its next message/tick boundary, so `main` can await the returned
    /// [`WorkerHandles`] before closing the event store.
    pub shutdown_token: CancellationToken,
    // ── Outbound AS4 config ──────────────────────────────────────────────
    /// MP-ID registry — maps roles to MP-IDs and provides own-MP-ID detection.
    ///
    /// Built from `[[party]]` entries in `makod.toml`.
    pub mp_id_registry: Arc<MpIdRegistry>,
    /// Engine storage partition and outbound source identity.
    pub tenant_id: mako_engine::ids::TenantId,
    /// Configuration validated by `core::preflight` — the AS4 clients,
    /// MaLo-ID callback endpoints, and the Verzeichnisdienst URL are already
    /// parsed and proven here, so this module never re-parses a flag.
    pub checked: crate::preflight::Preflight,
    // ── ERP webhook config ───────────────────────────────────────────────
    pub erp_webhook_url: Option<String>,
    // ── EDIFACT outbox webhook (dev/no-AS4 mode) ─────────────────────────
    pub edifact_outbox_webhook_url: Option<String>,
    /// marktd client for the `netzzugang_antraege` projection.
    pub marktd_client: Option<Arc<mako_markt::marktd_client::MarktdClient>>,
    /// Shared durable dead-letter sink (backed by the same SlateDB store and
    /// drained by the dead-letter worker spawned in `main`).
    pub dead_letter_sink: mako_engine::store_slatedb::SlateDbDeadLetterSink,
    // ── Scheduler / timing config ────────────────────────────────────────
    pub snapshot_interval: u64,
    pub deadline_poll_interval_secs: u64,
    pub projection_checkpoint_interval: u64,
    /// Health state — worker heartbeats are registered here after spawning.
    pub health_state: crate::health::HealthState,
}

/// Handles for every spawned background worker and HTTP listener.
///
/// Returned so `main` can await them after cancelling the shutdown token.
/// Closing the event store while a worker is still writing to it risks a
/// half-applied outbox acknowledge — the counterparty has the message, the
/// outbox still shows it pending, and the next start delivers it again. An
/// in-flight HTTP request is the same hazard from the ingest side, which is why
/// the listeners are joined here too rather than left to their own drain.
pub(crate) struct WorkerHandles(Vec<tokio::task::JoinHandle<()>>);

impl WorkerHandles {
    /// Track one more task in this drain set.
    pub(crate) fn push(&mut self, handle: tokio::task::JoinHandle<()>) {
        self.0.push(handle);
    }

    /// Wait for every task to return, giving up after `timeout`.
    ///
    /// Returns `true` when all of them stopped on their own. `false` means at
    /// least one was still running — the caller should treat the shutdown as
    /// unclean, because the store is about to be closed underneath it.
    pub(crate) async fn join_all(self, timeout: Duration) -> bool {
        let count = self.0.len();
        if count == 0 {
            return true;
        }
        let joined = tokio::time::timeout(timeout, async {
            for h in self.0 {
                // A worker that panicked already logged; its handle resolving to
                // Err is not a reason to keep the rest of the drain waiting.
                if let Err(e) = h.await {
                    tracing::error!(error = %e, "background worker terminated abnormally");
                }
            }
        })
        .await;
        match joined {
            Ok(()) => {
                info!(workers = count, "all background workers stopped");
                true
            }
            Err(_) => {
                tracing::error!(
                    workers = count,
                    timeout_secs = timeout.as_secs(),
                    "background workers did not stop within the shutdown timeout; \
                     closing the store anyway — in-flight writes may be lost",
                );
                false
            }
        }
    }
}

/// Spawn all background workers and return their handles.
///
/// Workers run as Tokio tasks and stop when `cfg.shutdown_token` is cancelled.
/// Await [`WorkerHandles::join_all`] after cancelling, *before* closing the
/// event store.
///
/// # Errors
///
/// Everything this function needs was already parsed and proven by
/// `core::preflight`; the `Result` is kept for the workers' own setup.
pub(crate) async fn spawn_workers(cfg: WorkersConfig) -> anyhow::Result<WorkerHandles> {
    use crate::as4_sender::BdewAs4Sender;
    use crate::malo_ident_sender::MaloIdentSender;
    use crate::verzeichnisdienst_worker;
    use crate::worker_health::new_heartbeat;
    use anyhow::Context as _;
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    // ── MaLo-ID partner directory (parsed by the preflight) ──────────────
    let maloid_partners = cfg.checked.maloid_partners.clone();
    if !maloid_partners.is_empty() {
        let glns: Vec<&str> = maloid_partners.keys().map(String::as_str).collect();
        info!(partners = ?glns, "MaLo-ID partner directory loaded");
    }

    // ── Optional Verzeichnisdienst lookup ────────────────────────────────
    let verzeichnisdienst_lookup: Option<verzeichnisdienst_worker::VerzeichnisdienstLookup> =
        if let Some(base_url) = cfg.checked.verzeichnisdienst_url.clone() {
            let vz_client = energy_api::directory::DirectoryServiceClient::new(
                base_url.clone(),
                cfg.webdienste_client.clone(),
            );
            let vz_partner_store = cfg.store.as_partner_store();
            let vz_tenant_id = cfg.tenant_id;
            info!(url = %base_url, "Verzeichnisdienst integration enabled");
            let lookup = verzeichnisdienst_worker::VerzeichnisdienstLookup::new(
                vz_client,
                vz_partner_store,
                vz_tenant_id,
                cfg.checked.verzeichnisdienst_signers.clone(),
            );
            let refresh_lookup = lookup.clone();
            handles.push(tokio::spawn(
                verzeichnisdienst_worker::verzeichnisdienst_refresh_task(
                    refresh_lookup,
                    Duration::from_secs(300),
                    cfg.shutdown_token.clone(),
                ),
            ));
            Some(lookup)
        } else {
            None
        };

    let malo_sender = MaloIdentSender::new(
        (*cfg.malo_cache).clone(),
        cfg.webdienste_client.clone(),
        maloid_partners,
        verzeichnisdienst_lookup,
        cfg.store.clone(),
        cfg.webdienste_signing.clone(),
    );

    // ── AS4 clients (built by the preflight) ─────────────────────────────
    if let Some(clients) = &cfg.checked.as4 {
        let directory = clients.partners();
        let partners: Vec<&str> = directory.iter().map(|(id, _)| id).collect();
        let identities = clients.mp_ids();
        info!(identities = ?identities, partners = ?partners, "AS4 clients built");
    }

    // ── §20b Netzzugangsplattform sender (shared by both outbox senders) ──
    let signing_keys = || {
        cfg.checked
            .erp_keys
            .clone()
            .context("missing validated ERP signing keys")
    };
    let erp_webhook = cfg
        .erp_webhook_url
        .map(|url| signing_keys().map(|keys| (url, keys)))
        .transpose()?;
    let netzzugang_sender = Arc::new(crate::netzzugang::NetzzugangSender::new(
        cfg.http_client.clone(),
        erp_webhook.clone(),
        cfg.marktd_client.clone(),
    ));

    // ── Outbox delivery worker ────────────────────────────────────────────
    //
    // BdewAs4Sender when AS4 is configured; the EDIFACT webhook (development)
    // otherwise; MaloIdentSender alone under `allow_no_signing`.
    if let Some(clients) = cfg.checked.as4.clone() {
        let sender = BdewAs4Sender::new(
            clients,
            crate::as4_evidence::As4Evidence::new(cfg.store.clone(), cfg.tenant_id),
            malo_sender,
            Arc::clone(&cfg.mp_id_registry),
            Some(Arc::new(crate::edifact_api::EdifactApiState {
                platform: Arc::clone(&cfg.platform),
                pid_router: cfg.ctx.pid_router().clone(),
                mp_id_registry: Arc::clone(&cfg.mp_id_registry),
                cedar: Arc::new(
                    crate::cedar_authz::CedarAuthorizer::unauthenticated()
                        .expect("CedarAuthorizer::unauthenticated is infallible"),
                ),
                max_body_bytes: 256 * 1024 * 1024, // 256 MiB — generous but finite
                partner_store: Some(Arc::new(cfg.store.as_partner_store())),
                tenant_id: cfg.tenant_id,
                // The durable sink, not a log-only one: a self-addressed
                // message that fails to route is as much a § 147 AO record as
                // one that arrived over the wire, and a combined-role
                // deployment delivers a large share of its traffic this way.
                dl_sink: std::sync::Arc::new(cfg.dead_letter_sink.clone()),
                dispatcher: Some(Arc::clone(&cfg.ingest_dispatcher)),
                // AS4 loopback (self-delivery) does not need a CONTRL ack:
                // we are both sender and receiver in this code path.
                contrl_ack: None,
            })),
            Arc::clone(&cfg.platform),
        )
        .with_netzzugang(Arc::clone(&netzzugang_sender));

        info!(
            own_mp_ids = ?cfg.mp_id_registry.own_mp_ids().collect::<Vec<_>>(),
            "AS4 outbound sender active (BdewAs4Sender)",
        );
        let (outbox_hb, outbox_watch) = new_heartbeat("outbox-worker", 120);
        let worker = cfg
            .ctx
            .run_outbox_worker(
                sender,
                50,
                Duration::from_secs(5),
                OUTBOX_MAX_ATTEMPTS,
                OUTBOX_RETRY_WINDOW,
            )
            .with_heartbeat(outbox_hb.last_tick_raw())
            .with_shutdown(cfg.shutdown_token.clone());
        cfg.health_state.register_worker(outbox_watch);
        handles.push(tokio::spawn(async move { worker.run().await }));
    } else if let Some(ref edifact_webhook_url) = cfg.edifact_outbox_webhook_url {
        use crate::as4_sender::WebhookEdifactSender;
        let sender = WebhookEdifactSender::new(
            edifact_webhook_url.as_str(),
            Arc::clone(&cfg.mp_id_registry),
            cfg.http_client.clone(),
            malo_sender,
            signing_keys()?,
            crate::as4_evidence::As4Evidence::new(cfg.store.clone(), cfg.tenant_id),
        )
        .with_netzzugang(Arc::clone(&netzzugang_sender));
        info!(
            url = %edifact_webhook_url,
            "EDIFACT outbox webhook sender active (WebhookEdifactSender) — \
             outbound EDIFACT will be POSTed as CloudEvents",
        );
        let (outbox_hb, outbox_watch) = new_heartbeat("outbox-worker", 120);
        let worker = cfg
            .ctx
            .run_outbox_worker(
                sender,
                50,
                Duration::from_secs(5),
                OUTBOX_MAX_ATTEMPTS,
                OUTBOX_RETRY_WINDOW,
            )
            .with_heartbeat(outbox_hb.last_tick_raw())
            .with_shutdown(cfg.shutdown_token.clone());
        cfg.health_state.register_worker(outbox_watch);
        handles.push(tokio::spawn(async move { worker.run().await }));
    } else {
        // The preflight already refused this combination unless
        // `--allow-no-as4-signing` was passed, so reaching here is deliberate.
        tracing::warn!(
            "AS4 not configured (no [party.as4] key material). \
             Outbox delivery is running in MaloIdentCallback-only mode — \
             all EDIFACT messages will be logged and rescheduled without transmission. \
             Pass --allow-no-as4-signing to silence this warning.",
        );
        let (outbox_hb, outbox_watch) = new_heartbeat("outbox-worker", 120);
        let worker = cfg
            .ctx
            .run_outbox_worker(
                malo_sender,
                50,
                Duration::from_secs(5),
                OUTBOX_MAX_ATTEMPTS,
                OUTBOX_RETRY_WINDOW,
            )
            .with_heartbeat(outbox_hb.last_tick_raw())
            .with_shutdown(cfg.shutdown_token.clone());
        cfg.health_state.register_worker(outbox_watch);
        handles.push(tokio::spawn(async move { worker.run().await }));
    }

    info!("outbox delivery worker started");

    // ── ERP webhook outbound worker ───────────────────────────────────────
    //
    // Health-tracked like every other worker, and permanently failed
    // deliveries land in the durable dead-letter store — an ERP notification
    // that exhausted its retries must stay queryable, not vanish into a log.
    let erp_dl_sink: std::sync::Arc<dyn mako_engine::dead_letter::DeadLetterSink> =
        std::sync::Arc::new(cfg.dead_letter_sink.clone());
    if let Some((erp_url, keys)) = erp_webhook {
        let adapter = erp_adapter::WebhookErpAdapter::new(erp_url.clone(), keys);
        let (erp_hb, erp_watch) = new_heartbeat("erp-webhook-worker", 120);
        let worker = erp_adapter::OutboxErpWorker::new(
            cfg.store.clone(),
            adapter,
            50,
            Duration::from_secs(5),
        )
        .with_dead_letter_sink(erp_dl_sink)
        .with_heartbeat(erp_hb.last_tick_raw())
        .with_shutdown(cfg.shutdown_token.clone());
        cfg.health_state.register_worker(erp_watch);
        info!(erp_webhook_url = %erp_url, "ERP webhook outbound worker started");
        handles.push(tokio::spawn(async move { worker.run().await }));
    } else {
        // Health-tracked like the webhook variant. The adapter only logs, but
        // the worker still drains the outbox — a stall leaves ERP-targeted
        // entries accumulating, and this was the one worker whose death `GET
        // /health/ready` could not see.
        let adapter = mako_engine::erp::LogErpAdapter;
        let (erp_hb, erp_watch) = new_heartbeat("erp-log-worker", 120);
        let worker = erp_adapter::OutboxErpWorker::new(
            cfg.store.clone(),
            adapter,
            50,
            Duration::from_secs(30),
        )
        .with_dead_letter_sink(erp_dl_sink)
        .with_heartbeat(erp_hb.last_tick_raw())
        .with_shutdown(cfg.shutdown_token.clone());
        cfg.health_state.register_worker(erp_watch);
        tracing::debug!(
            "ERP outbound notifications are logged only \
             (--erp-webhook-url not set; set to enable HTTP delivery)",
        );
        handles.push(tokio::spawn(async move { worker.run().await }));
    }

    // ── Deadline scheduler ────────────────────────────────────────────────
    let event_store_for_scheduler = Arc::clone(cfg.ctx.event_store());
    let (deadline_hb, deadline_watch) = new_heartbeat(
        "deadline-scheduler",
        (cfg.deadline_poll_interval_secs.max(1) * 3) as i64,
    );
    let scheduler = deadline_dispatch::build_scheduler(
        &cfg.ctx,
        event_store_for_scheduler,
        cfg.snapshot_interval,
        Duration::from_secs(cfg.deadline_poll_interval_secs.max(1)),
    )
    .with_heartbeat(deadline_hb.last_tick_raw())
    .with_shutdown(cfg.shutdown_token.clone());
    cfg.health_state.register_worker(deadline_watch);
    handles.push(tokio::spawn(async move { scheduler.run().await }));
    info!(
        poll_interval_secs = cfg.deadline_poll_interval_secs.max(1),
        "deadline scheduler started",
    );

    // ── Projection checkpoint workers ─────────────────────────────────────
    //
    // The prefix is `process/`, never a domain name. Every stream in this
    // platform is `process/{tenant}/{process}` — `StreamId::for_process` builds
    // no other shape — so a prefix like `gpke/` selects nothing and the
    // projection folds zero events while its heartbeat reports it healthy;
    // `tests/it/projection_prefix_guard.rs` refuses it. Since there is no
    // per-domain prefix, each projection sees every workflow's events and
    // filters on `event_type` itself.
    if cfg.projection_checkpoint_interval > 0 {
        let interval = Duration::from_secs(cfg.projection_checkpoint_interval);

        // MaBiS-Zählpunkt register. Its reason to exist is a date: BK6-23-241
        // Tenorziffer 5 repeals MaBiS Kap. 17.2 with the end of 30.09.2026, and
        // a MaBiS-ZP activated for the tägliche AAÜZ before then is not
        // repealed with it — it stops having a process behind it, and the
        // Summenzeitreihe that never arrives is the only symptom. The observer
        // names them; deactivating one is an operator's call, not makod's.
        let (proj1_hb, proj1_watch) = new_heartbeat(
            "projection-worker:mabis-zp-register",
            (cfg.projection_checkpoint_interval * 5).max(300) as i64,
        );
        let worker = crate::projection_worker::ProjectionWorker::new(
            cfg.store.clone(),
            mako_mabis::zp_register::ZpRegister::default(),
            Some("process/"),
            interval,
        )
        .with_heartbeat(proj1_hb.last_tick_raw())
        .with_shutdown(cfg.shutdown_token.clone())
        .with_observer(report_repealed_mabis_zp);
        cfg.health_state.register_worker(proj1_watch);
        handles.push(tokio::spawn(async move { worker.run().await }));

        info!(
            interval_secs = cfg.projection_checkpoint_interval,
            "projection checkpoint workers started",
        );
    } else {
        tracing::warn!(
            "--projection-checkpoint-interval=0: projection checkpoints disabled; \
             every restart will trigger a full event-store replay",
        );
    }

    // ── Retention purge worker ────────────────────────────────────────────
    //
    // Sweeps the two time-bounded key spaces: the AS4 inbox dedup index and the
    // `Idempotency-Key` records behind `POST /api/v1/commands`.
    //
    // An accepted AS4 key is remembered for `as4_ingest::DEDUP_RETENTION`
    // (8 days): asx 0.24 accepts an `eb:Timestamp` up to 7 days old and
    // requires the dedup store to remember accepted keys at least that long.
    // The API-Webdienste request keys share the store and the retention.
    const INBOX_DEDUP_RETENTION: time::Duration = crate::as4_ingest::DEDUP_RETENTION;
    let inbox_store_for_purge = cfg.inbox_store_for_purge;
    let idempotency_store = cfg.store.clone();

    // Heartbeat like every other worker. A stalled purge is not a compliance
    // failure — dedup keeps working, entries simply accumulate — but it leaks
    // storage indefinitely, and this was the only worker whose death was
    // invisible to `GET /health`.
    //
    // The window is generous: the loop ticks daily, so anything under ~2 cycles
    // would flap on a slow purge over a large store.
    let (purge_hb, purge_watch) = new_heartbeat("retention-purge-worker", 26 * 3600);
    cfg.health_state.register_worker(purge_watch);

    let purge_token = cfg.shutdown_token.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(24 * 3600));
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                () = purge_token.cancelled() => {
                    tracing::info!("retention purge worker: shutdown signalled; stopping");
                    return;
                }
            }
            // Tick before the work: the heartbeat proves the loop is alive, and
            // a purge that fails still logs its own error below.
            purge_hb.tick();
            let now = time::OffsetDateTime::now_utc();
            match inbox_store_for_purge
                .purge_expired(now - INBOX_DEDUP_RETENTION)
                .await
            {
                Ok(n) => tracing::info!(removed = n, "inbox purge complete"),
                Err(e) => tracing::error!(error = %e, "inbox purge failed"),
            }
            match crate::commands_api::idempotency::purge_expired(&idempotency_store, now).await {
                Ok(n) => tracing::info!(removed = n, "idempotency record purge complete"),
                Err(e) => tracing::error!(error = %e, "idempotency record purge failed"),
            }
        }
    }));
    info!(
        "retention purge worker started (daily; 8-day AS4 inbox dedup, 24h \
         Idempotency-Key records)"
    );

    Ok(WorkerHandles(handles))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that every domain workflow has an adapter registered for all
    /// active BDEW format versions.
    ///
    /// This test is the primary guard against accidentally shipping a build
    /// where some workflows silently dead-letter cross-FV messages.  Any
    /// breakage here means `adapters.rs` needs a new adapter entry.
    #[test]
    fn all_workflows_have_adapter_coverage() {
        let gaps = adapter_befunde();
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    /// Every name `KNOWN_WORKFLOW_NAMES` certifies must actually have a
    /// dispatch arm.
    ///
    /// [`validate_dispatch_completeness`] compares the live `PidRouter` against
    /// that constant and reports "dispatch completeness validated" when they
    /// agree. That statement is only true if the constant itself is true — and
    /// it is hand-maintained, so it can name a workflow whose arm was never
    /// written. Such a message reaches `dispatch_inner`, falls through the
    /// family match to `unknown_workflow_skip`, and is dropped while the
    /// startup log claims full coverage.
    ///
    /// Read the central and per-family match arms to check the advertised names.
    #[test]
    fn every_certified_workflow_has_a_dispatch_arm() {
        use ingest_dispatcher::EdifactIngestDispatcher;

        const SOURCES: &[(&str, &str)] = &[
            (
                "emob.rs",
                include_str!("../orchestrator/ingest_dispatcher/emob.rs"),
            ),
            (
                "gabi_gas.rs",
                include_str!("../orchestrator/ingest_dispatcher/gabi_gas.rs"),
            ),
            (
                "geli_gas.rs",
                include_str!("../orchestrator/ingest_dispatcher/geli_gas.rs"),
            ),
            (
                "gpke.rs",
                include_str!("../orchestrator/ingest_dispatcher/gpke.rs"),
            ),
            (
                "mabis.rs",
                include_str!("../orchestrator/ingest_dispatcher/mabis.rs"),
            ),
            (
                "redispatch.rs",
                include_str!("../orchestrator/ingest_dispatcher/redispatch.rs"),
            ),
            (
                "wim.rs",
                include_str!("../orchestrator/ingest_dispatcher/wim.rs"),
            ),
        ];

        // A dispatch arm is either a string literal (`"gpke-sperrung" => {`) or
        // a path to a crate constant (`… mako_wim::x::WORKFLOW_NAME => {`). The
        // second form is resolved through this table, keyed by the path as it
        // appears in the source and valued by the constant itself — so a
        // renamed constant changes the value and the assertion below catches it.
        const CONSTANT_ARMS: &[(&str, &str)] = &[
            (
                "mako_redispatch::aktivierung::WORKFLOW_NAME",
                mako_redispatch::aktivierung::WORKFLOW_NAME,
            ),
            (
                "EmobAnmeldungWorkflow::WORKFLOW_NAME",
                mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME,
            ),
            (
                "EmobZuordnungsendeWorkflow::WORKFLOW_NAME",
                mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME,
            ),
            (
                "EmobAbmeldungWorkflow::WORKFLOW_NAME",
                mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME,
            ),
            (
                "mako_gpke::generation_assignment::WORKFLOW_NAME",
                mako_gpke::generation_assignment::WORKFLOW_NAME,
            ),
            (
                "mako_wim::esa_wertebestellung::WORKFLOW_NAME",
                mako_wim::esa_wertebestellung::WORKFLOW_NAME,
            ),
            (
                "mako_wim::ersteinbau::WORKFLOW_NAME",
                mako_wim::ersteinbau::WORKFLOW_NAME,
            ),
            (
                "mako_wim::weiterverpflichtung::WORKFLOW_NAME",
                mako_wim::weiterverpflichtung::WORKFLOW_NAME,
            ),
            (
                "mako_wim::wertebestellung::WORKFLOW_NAME",
                mako_wim::wertebestellung::WORKFLOW_NAME,
            ),
        ];

        let mut arms: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let (_, central) = include_str!("../orchestrator/ingest_dispatcher/mod.rs")
            .split_once("        match workflow_name {")
            .expect("dispatch_inner matches the workflow name");
        let (central_arms, _) = central.split_once("\n        }").expect("end of the match");
        for src in SOURCES.iter().map(|(_, src)| *src).chain([central_arms]) {
            for line in src.lines() {
                let trimmed = line.trim();
                if !trimmed.contains("=>") {
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix('"')
                    && let Some((name, tail)) = rest.split_once('"')
                    && tail.trim_start().starts_with("=>")
                {
                    arms.insert(name);
                }
                for (path, value) in CONSTANT_ARMS {
                    if trimmed.contains(path) {
                        arms.insert(value);
                    }
                }
            }
        }

        let missing: Vec<&str> = EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES
            .iter()
            .copied()
            .filter(|n| !arms.contains(n))
            .collect();
        assert!(
            missing.is_empty(),
            "these workflows are in KNOWN_WORKFLOW_NAMES — so \
             validate_dispatch_completeness certifies them — but no dispatch arm \
             exists in any ingest_dispatcher submodule. Inbound messages routed \
             to them are dropped:\n  {}",
            missing.join("\n  ")
        );

        let stale: Vec<&str> = arms
            .iter()
            .copied()
            .filter(|n| !EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES.contains(n))
            .collect();
        assert!(
            stale.is_empty(),
            "these dispatch arms exist but are absent from KNOWN_WORKFLOW_NAMES, \
             so validate_dispatch_completeness would panic at startup if their \
             PIDs were registered:\n  {stale:?}"
        );
    }

    /// Verify that `KNOWN_WORKFLOW_NAMES` is sorted and deduplicated.
    ///
    /// The list is maintained by hand; this test catches accidental duplicates
    /// or missorting that would make the coverage diff harder to read.
    #[test]
    fn known_workflow_names_sorted_and_unique() {
        use ingest_dispatcher::EdifactIngestDispatcher;
        let names = EdifactIngestDispatcher::KNOWN_WORKFLOW_NAMES;

        // Check sorted order.
        let mut sorted = names.to_vec();
        sorted.sort_unstable();
        assert_eq!(
            names,
            sorted.as_slice(),
            "KNOWN_WORKFLOW_NAMES must be sorted alphabetically; \
             expected {sorted:?}",
        );

        // Check no duplicates.
        sorted.dedup();
        assert_eq!(
            names.len(),
            sorted.len(),
            "KNOWN_WORKFLOW_NAMES contains duplicates: {:?}",
            {
                let mut seen = std::collections::HashSet::new();
                names
                    .iter()
                    .filter(|&&n| !seen.insert(n))
                    .copied()
                    .collect::<Vec<_>>()
            }
        );
    }
}
