//! `processd` — Process decision engine for German energy market automation.
//!
//! Consumes `de.mako.engine.process.initiated` from `marktd`'s durable fan-out and
//! applies the policy of the role that owes the answer, inside the regulatory
//! Frist. What it cannot decide it puts in front of an operator with that Frist
//! attached.
//!
//! # Role
//!
//! Consumes `de.mako.engine.process.initiated` CloudEvents from `marktd` and applies
//! role-specific policy to make decisions within regulatory deadlines.
//!
//! ## LF module (`role-lf-strom`, `role-lf-gas`)
//!
//! Answers the GPKE processes the NB initiates against the supplier, from
//! `VersorgungsStatus` and without ERP involvement, escalating to
//! `approval_queue` when the data does not decide it:
//! - **Ankündigung NB-seitiges Lieferende** — inbound **55007**, answered
//!   55008/55009 (EBD `E_0609`), due **05:00 Uhr des 1. WT nach dem ÜT**.
//! - **Anfrage zur Beendigung der Zuordnung** — inbound **55010**, answered
//!   55011/55012 (EBD `E_0624`), due **09:00 Uhr des 1. WT nach dem ÜT**.
//!
//! The 45-minute APERAK window on the same message is a separate clock and is
//! `makod`'s to answer.
//!
//! ## NB module (`role-nb-strom`, `role-nb-gas`)
//!
//! - **Anmeldung** — **55001** (verbrauchende MaLo), **55077** (erzeugende
//!   MaLo, whose Vorlauffrist is one of six keyed on the Veräußerungsform,
//!   § 21b Abs. 1 EEG 2023) and **44001** (Gas). `E_0622` / `G_0011`.
//! - **Abmeldung** — **55004** and **44004**, the Lieferende a supplier
//!   initiates. `E_0607` / `G_0007`, whose codes are a *different* space from
//!   the Anmeldung's.
//! - **Neuanlage** — **55600** / **55601**, `E_0608`, with the **60-Werktage
//!   Prüflauf**: an unidentifiable Marktlokation is re-checked daily and may
//!   only be refused once the window has run out.
//! - Evaluation via the `mako-pruefung` pure library.
//! - **EoG gap closure** (§ 36/§ 38 EnWG) and the daily 3-month timer.
//! - The MSB-Wechsel PIDs the NB answers: **55042** (Anmeldung MSB) and
//!   **55051** (Ende MSB).
//! - STP target ≥ 95 %, which needs `malo_grid` coverage in `marktd`.
//!
//! **55016 „Kündigung" is not here**: it is LFN → LFA (Anwendungsübersicht 4.0
//! lfd. Nr. 20030), answered by the Altlieferant under EBD `E_0614`.
//!
//! ## MSB module (`role-msb`)
//!
//! The Messstellenbetreiber's own obligations, deliberately **not** compiled
//! into an NB binary:
//! - **REQOTE → auto QUOTES** from `PreisblattMessung`; anything it cannot
//!   quote automatically becomes an approval-queue entry with its 5-Werktage
//!   Frist, never a bare log line.
//! - The MSB-Wechsel PIDs the MSB answers: **55039** (Kündigung MSB, MSBN →
//!   MSBA — it never reaches the NB) and **55168** (Verpflichtungsanfrage).
//!
//! ## Process read model (every role)
//!
//! Every `de.mako.engine.*` lifecycle event is projected into `process_projections`
//! ([`obs`]): per-PID KPIs, the overdue list against each process's business
//! Antwortfrist, and the § 7a Abs. 5 EnWG Gleichbehandlung evidence. Two sweep
//! workers emit `de.mako.obs.deadline.approaching` and `de.mako.obs.stp.parity.alert`.
//!
//! ## Sperrauftrag queue (`role-nb-strom`, `role-nb-gas`)
//!
//! An inbound ORDERS **17115** Sperrauftrag or **17117** Entsperrauftrag is
//! answered with ORDRSP **19116** or **19117**. Confirmed, it is work for the
//! field team, and its outcome goes back as **IFTSTA 21039** (`sperr`).
//!
//! ## Fristen
//!
//! Every business answer window comes from [`mako_fristen::antwort`], the same
//! table `makod` registers the process deadline from. They are not flat
//! durations: the GPKE ones are wall-clock instants on the first Werktag
//! after the Übertragungstag, and the GeLi Gas ones run to the end of the
//! *n*-th Werktag after receipt.
//!
//! # Regulatory basis
//!
//! - GPKE: BK6-24-174 Teil 2 — per-process Antwortfristen, in
//!   [`mako_gpke::antwortfrist`]
//! - GeLi Gas: BK7-24-01-009 Kap. 2.6 / 3.2.2 / 3.2.3, in
//!   [`mako_geli_gas::antwortfrist`]
//! - WiM Strom Teil 1: per-PID Antwortfristen (3 / 5 / 7 / 1 WT)
//! - EBD 4.3: `E_0607`, `E_0608`, `E_0609`, `E_0614`, `E_0622`, `E_0623`,
//!   `E_0624`, and the Gas `G_0007` / `G_0011` / `G_0012`
//! - § 7 EnWG: the role features are separate binaries; § 20 EnWG:
//!   `initiator_is_affiliate` recorded for every decision
#![forbid(unsafe_code)]
#![expect(
    missing_docs,
    reason = "publish = false: a daemon's library exists for its binary and its tests, not as an API"
)]
#![expect(
    clippy::doc_markdown,
    reason = "a pedantic style lint this crate does not adopt"
)]

pub mod briefing;
pub mod config;
mod daemon;
/// A decision on a Freigabe rehearsed: the route's checks, nothing sent.
pub mod entscheidungsprobe;
/// The typed decision view over an approval-queue entry.
pub mod freigabe;
pub use daemon::Processd;
pub mod handler;
/// `Idempotency-Key` on the decision routes.
mod idempotency;
pub mod klaerfall;
pub mod mcp_server;
pub mod metrics;
/// The process read model — every `de.mako.engine.*` event projected per process.
pub mod obs;
pub mod openapi;
pub mod pg;
pub mod server;
/// Isolated comparison review for a single Strom NB cohort.
pub mod shadow;
/// One parser for every date shape a process payload carries.
pub mod wire_date;

#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod einsd_client;

#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod nb_module;

/// The Sperr-/Entsperrauftrag execution queue — an NB obligation.
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod sperr;

#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
pub mod feld;

#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
pub(crate) const MAKOD_UPSTREAM: &str = "makod";

/// Delivers the commands an order queue owes makod — the IFTSTA 21039 of a
/// Sperrauftrag, the outcome of a Feldauftrag — and stamps the order in the
/// transaction that marks its command delivered.
#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
#[must_use]
pub fn makod_worker(
    pool: sqlx::PgPool,
    makod_url: impl Into<String>,
    makod_api_key: secrecy::SecretString,
) -> mako_service::outbox::OutboxWorker {
    mako_service::outbox::OutboxWorker::commands(
        pool,
        MAKOD_UPSTREAM,
        makod_url,
        Some(makod_api_key),
    )
    .on_delivered(std::sync::Arc::new(|conn, delivered| {
        Box::pin(async move {
            #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
            sperr::pg::record_iftsta_delivered(&mut *conn, delivered).await?;
            feld::pg::meldung_zugestellt(conn, delivered).await
        })
    }))
}

#[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
pub mod lf_module;

// The MSB-Wechsel machinery is shared: the NB answers 55042/55051 and the MSB
// answers 55039/55168, so the module compiles for either role.
#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
pub mod esa_module;
pub mod msb_module;

#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod eog_module;

#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod neuanlage_module;

/// Every command a module stores on a queue entry is one makod rehearses
/// before a decision is marked (`entscheidungsprobe::makod_prueft`) — an
/// answer outside `FREIGABE_ANTWORTEN` would make every approval of it an
/// unchecked one, refused.
#[cfg(all(test, feature = "integrated"))]
mod freigabe_antworten_tests {
    use mako_markt::commands::{self as c, FREIGABE_ANTWORTEN};

    #[test]
    fn every_command_a_freigabe_stores_is_a_freigabe_answer() {
        let mut stored: Vec<&str> = Vec::new();
        for pid in [44_001, 44_004, 55_004, 55_001, 55_077] {
            let (a, r) = crate::nb_module::answer_commands(pid);
            stored.extend([a, r]);
        }
        for p in crate::lf_module::lf_antwort_processes() {
            stored.extend([p.bestaetigen, p.ablehnen]);
        }
        stored.extend([
            c::WIM_GERAETEWECHSEL_BESTAETIGEN,
            c::WIM_GERAETEWECHSEL_ABLEHNEN,
            c::WIM_PREISANFRAGE_ANGEBOT_SENDEN,
            c::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
            c::WIM_WERTEBESTELLUNG_ANFRAGE_ABLEHNEN,
        ]);
        for pid in [17_007, 17_008, 39_002, 35_003] {
            if let Some((cmd, _)) = crate::esa_module::answer_command(pid) {
                stored.push(cmd);
            }
        }
        for cmd in stored {
            assert!(FREIGABE_ANTWORTEN.contains(&cmd), "{cmd}");
        }
    }
}
