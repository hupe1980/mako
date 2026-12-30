//! `mako-mabis` — MaBiS, the German electricity balance-group settlement
//! (BNetzA **BK6-24-174 Anlage 3**).
//!
//! Strom only: gas balances through GaBi Gas, on the Gastag and against a
//! Marktgebiet.
//!
//! # Three shapes MaBiS does not share with the other process families
//!
//! ## There is no Prüfmitteilung deadline
//!
//! A Summenzeitreihe arrives and a Prüfmitteilung goes back, so it is natural
//! to hang a response Frist off the arrival the way GPKE and WiM do. The
//! Festlegung says otherwise twice: Kap. 9.8.2 Nr. 1 leaves the Frist cell
//! **empty** and says the receiving party „kann" answer, and Kap. 13.8.2 — the
//! section a 1-Werktag deadline is usually attributed to — defines no answer at
//! all; its two rows are the **BIKO's own** dispatch dates.
//!
//! What bounds a Prüfmitteilung is the clearing window of Kap. 3.10 Tabelle 2,
//! a date range on the Bilanzierungsmonat rather than a countdown from an
//! arrival. See [`fristen`].
//!
//! ## A settlement is a sequence of versions
//!
//! Kap. 3.8.2: versions ascend „über die gesamte BKA". One MaBiS-Zählpunkt in
//! one Bilanzierungsmonat receives a stream of them, each checked, corrected
//! and superseded until the window closes. The version is the
//! **Erstellungszeitpunkt** — 17 characters in IFTSTA `SG4 RFF+AUU` and MSCONS
//! `SG6 DTM+293` — and it is the key both ends match on.
//!
//! ## 55062 / 55063 / 55064 are generic codes
//!
//! Eleven Summenzeitreihen share them and 55064 answers all of them out of
//! twelve different Entscheidungsbäume; six owe an answer and five do not. The
//! discriminator is `SG10 CCI+++ZB4` / `CAV` DE 7111 plus `SG10 CCI+6`
//! ([`zeitreihen::zeitreihe_aus_cav`], [`zp_lifecycle::ZpSerie::from_wire`]).
//!
//! # Workflows
//!
//! | Workflow | PIDs |
//! |---|---|
//! | `mabis-billing` | MSCONS 13003 · 13020 · 13023; IFTSTA 21000–21005 |
//! | `mabis-profile` | MSCONS 13010–13012; ORDERS 17211 |
//! | `mabis-clearingliste` | UTILMD 55067 · 55069 · 55070 · 55073 |
//! | `mabis-listenabgleich` | UTILMD 55065/55066 · 55195/55196 · 55201/55202 · 55223/55224 |
//! | `mabis-zp-lifecycle` | UTILMD 55062–55064 · 55071/55072 · 55197–55200 · 55203–55214 · 55235–55237 |
//! | `mabis-anforderung` | ORDERS 17201–17208 · 17210; ORDRSP 19204 |
//!
//! # The Kapitel-17 series expire on 30.09.2026
//!
//! BK6-23-241 Tenorziffer 5 repeals MaBiS Anlage 1 Kapitel 17 with the end of
//! **30.09.2026**. Kap. 17.1 and 17.3 continue as the „Anlage zur BilAReM";
//! Kap. **17.2** (Bilanzkreismonitoring, tägliche AAÜZ — PIDs 55197/55198) and
//! Kap. **17.3.2.1** do not. [`zeitreihen::Familie::endet_am`] and
//! [`zp_lifecycle::ZpSerie::endet_am`] carry the date.
//!
//! # Architecture
//!
//! Each BDEW process variant is a separate [`mako_engine::workflow::Workflow`].
//! This crate contains **only pure domain logic** — no I/O, no EDIFACT parsing,
//! no clock.
//!
//! # Example
//!
//! ```sh
//! cargo run --example mabis_bilanzkreisabrechnung -p mako-mabis
//! ```

#![forbid(unsafe_code)]
#![warn(clippy::pedantic, clippy::must_use_candidate)]
#![expect(
    clippy::module_name_repetitions,
    reason = "a pedantic style lint this crate does not adopt"
)]
#![expect(
    clippy::doc_markdown,
    reason = "German MaKo terms and BDEW acronyms produce many false positives"
)]
#![expect(
    clippy::too_many_lines,
    reason = "process handle() functions are necessarily verbose"
)]
#![expect(
    clippy::match_same_arms,
    reason = "sometimes intentional for process-family readability"
)]
#![expect(
    clippy::redundant_closure_for_method_calls,
    reason = "a pedantic style lint this crate does not adopt"
)]

pub mod anforderung;
pub mod bilanzkreisabrechnung;
pub mod clearingliste;
pub mod fristen;
pub mod ids;
pub mod listenabgleich;
pub mod normprofil;
pub mod profile;
pub mod summenzeitreihe;
pub mod zeitreihen;
pub mod zeitreihentyp;
pub mod zp_lifecycle;

pub use anforderung::{
    ANFORDERUNG_PIDS, AbonnementVorgang, AnforderungCommand, AnforderungData, AnforderungEvent,
    AnforderungKind, AnforderungState, MabisAnforderungWorkflow,
    WORKFLOW_NAME as ANFORDERUNG_WORKFLOW_NAME,
};
pub use bilanzkreisabrechnung::{
    AUSFALLARBEIT_PIDS, BillingCommand, BillingData, BillingEvent, BillingState, Datenstatus,
    IFTSTA_ABWEISUNG_PID, IFTSTA_DATENSTATUS_PIDS, IFTSTA_PIDS, IFTSTA_PRUEFMITTEILUNG_PIDS,
    InvalidSzrVersion, MabisBillingWorkflow, Pruefergebnis, RFF_QUALIFIER_VERSION,
    STS_KATEGORIE_DATENSTATUS, SUMMENZEITREIHE_PID, SzrVersion, VersionRecord,
    WORKFLOW_NAME as BILLING_WORKFLOW_NAME, ist_zeitreihen_pid,
};
pub use clearingliste::{
    CLEARINGLISTE_PIDS, ClearinglisteCommand, ClearinglisteData, ClearinglisteEvent,
    ClearinglisteKind, ClearinglisteState, MabisClearinglisteWorkflow,
    WORKFLOW_NAME as CLEARINGLISTE_WORKFLOW_NAME,
};
pub use fristen::{
    Abrechnungslauf, BIKO_DATENSTATUS_WERKTAGE, BIKO_WEITERLEITUNG_WERKTAGE, Bilanzierungsmonat,
    CLEARING_ENDE_LABEL, Fenster, KBKA_CLEARING_ENDE_LABEL, Phase, Stichtag,
};
pub use listenabgleich::{
    LISTEN_FAMILIEN, ListenFamilie, ListenTyp, ListenabgleichCommand, ListenabgleichData,
    ListenabgleichEvent, ListenabgleichState, MabisListenabgleichWorkflow,
    WORKFLOW_NAME as LISTENABGLEICH_WORKFLOW_NAME, all_pids as listenabgleich_pids,
};
pub use zeitreihen::{
    Aggregationsebene, Bezugszeitraum, CCI_BEZEICHNUNG_SUMMENZEITREIHE,
    CCI_KLASSENTYP_VERANTWORTLICHER, Familie, KAPITEL_17_2_ENDE, Kategorie, Messtechnik, Rolle,
    UnbekannteKategorie, Zeitreihe, aggregationsverantwortung, alle as alle_zeitreihen,
    cav_aus_zeitreihe, cci_aus_rolle, rolle_aus_cci, zeitreihe_aus_cav, zeitreihe_aus_pid,
};
pub use zeitreihentyp::{Energierichtung, MaloZeitreihentyp};
// Canonical balance-group topology IDs (defined in `ids`).
pub use anforderung::{ABLEHNUNG_PID, all_pids as anforderung_pids};
pub use ids::{BilanzierungsgebietId, BilanzkreisId, InvalidMabisZaehlpunkt, MabisZaehlpunktId};
pub use normprofil::{Bezugseinheit, Normierung, NormierungError, in_monate, viertelstunden};
pub use profile::{
    Bilanzierungsverfahren, ERSTLIEFERUNG_WERKTAGE, MabisProfilWorkflow, PROFIL_PIDS,
    ProfilCommand, ProfilData, ProfilEvent, ProfilState, Profilart, REKLAMATION_EBD,
    REKLAMATION_PID, ReklamationEingang, WORKFLOW_NAME as PROFIL_WORKFLOW_NAME,
    all_pids as profil_pids, issued_profile_key,
};
pub use summenzeitreihe::{
    MABIS_SLOT, MaloSeriesError, SlotResolutionError, SumInterval, Summenzeitreihe,
    SummenzeitreiheBuilder, SzrKombination, summierbar,
};
pub use zp_lifecycle::{
    MabisZpLifecycleWorkflow, TAEGLICHE_AAUEZ_ENDE, WORKFLOW_NAME as ZP_LIFECYCLE_WORKFLOW_NAME,
    ZP_FAMILIEN, ZpFamilie, ZpLifecycleCommand, ZpLifecycleData, ZpLifecycleEvent,
    ZpLifecycleState, ZpSerie, ZpVorgang, Zuordnungsermaechtigung, ZuordnungsermaechtigungAngaben,
    all_pids as zp_lifecycle_pids, antwort_ist_zustimmung as zp_antwort_ist_zustimmung,
    familie_for, ist_antwort_pid, ist_weiterleitung_pid, serien_fuer_pid, weiterleitungen_an,
    zuordnungsermaechtigung_payload,
};

// ── EngineModule ──────────────────────────────────────────────────────────────

/// The MaBiS Prüfidentifikatoren a Lieferant is party to, each under the
/// workflow the whole family routes it to.
///
/// Read off the *Anwendungsübersicht der Prüfidentifikatoren 4.0* (sheet
/// „Prüf-ID Prozessschritt", columns „Kommunikation von" / „an"): every row
/// with LF on either side, and no other. The LF is prüfende Rolle for the
/// LF-SZR (`E_0007`, `E_0041`), the LF-AASZR (`E_0093`), the
/// Lieferantenclearinglisten (`E_0004`, `E_0014`, `E_0047`, `E_0049`) and the
/// LF-AACL (`E_0096`, `E_0097`) and the Profile (`E_0100`).
///
/// | PID | Lfd. Nr. | Kommunikation |
/// |---|---|---|
/// | 13003 | 7080, 7160 | NB · ÜNB → LF (LF-SZR) |
/// | 13023 | 9580 | NB (ANB) → LF (LF-AASZR) |
/// | 21000 | 7090, 7170, 9590 | LF → NB · ÜNB (Prüfmitteilung, `E_0007` / `E_0041` / `E_0093`) |
/// | 13010–13012 | 7000, 7010, 7015 | NB → LF (normierte Profile) |
/// | 17211 | 7017 | LF → NB (Reklamation, `E_0100`) |
/// | 55073 | 6960 | NB → LF (Profildefinitionen) |
/// | 55065 / 55066 | 7110, 7190 / 7120, 7200 | NB · ÜNB → LF / LF → NB · ÜNB |
/// | 55201 / 55202 | 9610 / 9620 | NB → LF / LF → NB |
/// | 55062 / 55063 | 7060, 7070, 7140, 7150 | NB · ÜNB → LF (MaBiS-ZP der LF-SZR) |
/// | 55199 / 55200 | 9560, 9570 | NB (ANB) → LF (MaBiS-ZP der LF-AASZR) |
/// | 17201, 17202, 17210 | 6980, 7100, 7180, 9600 | LF → NB · ÜNB (Anforderungen) |
///
/// 55235–55237 are not here: the Zuordnung des ZP der NGZ zur NZR runs
/// NB → NB / NB → ÜNB (lfd. Nr. 19120–19190).
pub const LF_PIDS: &[(u32, &str)] = &[
    (
        bilanzkreisabrechnung::SUMMENZEITREIHE_PID,
        bilanzkreisabrechnung::WORKFLOW_NAME,
    ),
    (13_023, bilanzkreisabrechnung::WORKFLOW_NAME),
    (21_000, bilanzkreisabrechnung::WORKFLOW_NAME),
    (13_010, profile::WORKFLOW_NAME),
    (13_011, profile::WORKFLOW_NAME),
    (13_012, profile::WORKFLOW_NAME),
    (profile::REKLAMATION_PID, profile::WORKFLOW_NAME),
    (55_073, clearingliste::WORKFLOW_NAME),
    (55_065, listenabgleich::WORKFLOW_NAME),
    (55_066, listenabgleich::WORKFLOW_NAME),
    (55_201, listenabgleich::WORKFLOW_NAME),
    (55_202, listenabgleich::WORKFLOW_NAME),
    (55_062, zp_lifecycle::WORKFLOW_NAME),
    (55_063, zp_lifecycle::WORKFLOW_NAME),
    (55_199, zp_lifecycle::WORKFLOW_NAME),
    (55_200, zp_lifecycle::WORKFLOW_NAME),
    (17_201, anforderung::WORKFLOW_NAME),
    (17_202, anforderung::WORKFLOW_NAME),
    (17_210, anforderung::WORKFLOW_NAME),
];

/// The MaBiS Prüfidentifikatoren a Bilanzkreisverantwortlicher is party to,
/// each under the workflow the whole family routes it to.
///
/// Read off the *Anwendungsübersicht der Prüfidentifikatoren 4.0* (sheet
/// „Prüf-ID Prozessschritt", columns „Kommunikation von" / „an"): every row
/// with BKV on either side whose Prozessschritt this module can take as the
/// BKV.
///
/// | PID | Lfd. Nr. | Kommunikation |
/// |---|---|---|
/// | 13003 | 7640, 7940, 8350, 8590 | BIKO · ÜNB → BKV (BK-SZR, Abrechnungssummenzeitreihe) |
/// | 13020 | 9760, 9960, 10040, 10050 | BIKO → BKV (Ausfallarbeitsüberführungszeitreihe) |
/// | 21005 | 7650, 7950, 9770, 9970 | BKV → BIKO (Prüfmitteilung) |
/// | 21004 | 7660, 7680, 7960, 7980, 9780, 9800, 9980, 10000 | BIKO → BKV (Abweisung, Datenstatus) |
/// | 55067 | 7600, 7820 | NB · ÜNB → BKV (Bilanzkreiszuordnungsliste) |
/// | 55070 | 8430 | BIKO → BKV (Clearingliste BAS) |
/// | 17203 | 7590, 7610, 7810, 7830 | BKV → NB · ÜNB (Anforderung Bilanzkreiszuordnungsliste) |
/// | 17204 | 8410 | BKV → BIKO (Anforderung Clearingliste BAS) |
/// | 17207 / 19204 | 7840, 7880 / 7850, 7890 | BKV → ÜNB / ÜNB → BKV (Ab-/Bestellung BK-SZR auf Aggregationsebene) |
/// | 55062 / 55063 | 7520, 7570, 7740, 7790 (Prozessschritt 4); 8250, 8310, 8570, 8580 (Prozessschritt 1) | BIKO · ÜNB → BKV (MaBiS-ZP of the BK-SZR, Abrechnungssummenzeitreihe, täglichen BK-SZR) |
/// | 55205 / 55208 / 55211 / 55214 | 9670, 9720, 9870, 9920 | BIKO → BKV (Weiterleitung AAÜZ) |
///
/// The BKV records each of them and answers none: a Prozessschritt-4 code is
/// the forward of a Vorgang the BIKO accepted ([`ZpSerie::weiterleitung_an`]),
/// and the Prozessschritt-1 series owe no Antwort. The 13003 / 13020 that
/// follows reads its Summenzeitreihe off that record.
///
/// Not here, though the BKV is party to it: the Zuordnungsermächtigung
/// 55071 / 55072 (BKV → NB), which a BKV sends and makod has no command for.
pub const BKV_PIDS: &[(u32, &str)] = &[
    (
        bilanzkreisabrechnung::SUMMENZEITREIHE_PID,
        bilanzkreisabrechnung::WORKFLOW_NAME,
    ),
    (13_020, bilanzkreisabrechnung::WORKFLOW_NAME),
    (21_004, bilanzkreisabrechnung::WORKFLOW_NAME),
    (21_005, bilanzkreisabrechnung::WORKFLOW_NAME),
    (55_067, clearingliste::WORKFLOW_NAME),
    (55_070, clearingliste::WORKFLOW_NAME),
    (17_203, anforderung::WORKFLOW_NAME),
    (17_204, anforderung::WORKFLOW_NAME),
    (17_207, anforderung::WORKFLOW_NAME),
    (ABLEHNUNG_PID, anforderung::WORKFLOW_NAME),
    (55_062, zp_lifecycle::WORKFLOW_NAME),
    (55_063, zp_lifecycle::WORKFLOW_NAME),
    (55_205, zp_lifecycle::WORKFLOW_NAME),
    (55_208, zp_lifecycle::WORKFLOW_NAME),
    (55_211, zp_lifecycle::WORKFLOW_NAME),
    (55_214, zp_lifecycle::WORKFLOW_NAME),
];

/// Engine module for the MaBiS process family.
///
/// # PID ownership
///
/// | Workflow | PIDs |
/// |---|---|
/// | `mabis-billing` | MSCONS 13003 · 13020 · 13023; IFTSTA 21000–21005 |
/// | `mabis-profile` | MSCONS 13010–13012; ORDERS 17211 |
/// | `mabis-clearingliste` | UTILMD 55067 · 55069 · 55070 · 55073 |
/// | `mabis-listenabgleich` | UTILMD 55065/55066 · 55195/55196 · 55201/55202 · 55223/55224 |
/// | `mabis-zp-lifecycle` | UTILMD 55062–55064 · 55071/55072 · 55197–55200 · 55203–55214 · 55235–55237 |
/// | `mabis-anforderung` | ORDERS 17201–17208 · 17210; ORDRSP 19204 |
///
/// Each workflow's module docs carry the use case it answers and the Fristen
/// the Festlegung attaches to it.
pub struct MabisModule;

impl mako_engine::builder::EngineModule for MabisModule {
    fn name(&self) -> &'static str {
        "mabis"
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        use mako_engine::driver::WorkflowDriver;
        // Each workflow by type, under its module's own name constant.
        vec![
            WorkflowDriver::of::<bilanzkreisabrechnung::MabisBillingWorkflow>(
                bilanzkreisabrechnung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<profile::MabisProfilWorkflow>(profile::WORKFLOW_NAME),
            WorkflowDriver::of::<clearingliste::MabisClearinglisteWorkflow>(
                clearingliste::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<zp_lifecycle::MabisZpLifecycleWorkflow>(
                zp_lifecycle::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<anforderung::MabisAnforderungWorkflow>(anforderung::WORKFLOW_NAME),
            WorkflowDriver::of::<listenabgleich::MabisListenabgleichWorkflow>(
                listenabgleich::WORKFLOW_NAME,
            ),
        ]
    }

    /// A Netzbetreiber, ÜNB or BIKO registers the whole family; a deployment
    /// that is neither registers [`LF_PIDS`] for a Lieferant and [`BKV_PIDS`]
    /// for a Bilanzkreisverantwortlicher and nothing else, so a MaBiS message
    /// addressed to another role is refused as an unknown PID instead of being
    /// answered as the Netzbetreiber.
    fn register_pids_with_roles(
        &self,
        router: &mut mako_engine::pid_router::PidRouter,
        roles: &mako_engine::marktrolle::DeploymentRoles,
    ) {
        use mako_engine::marktrolle::Marktrolle;
        let ganze_familie = [Marktrolle::Nb, Marktrolle::Uenb, Marktrolle::Biko];
        if ganze_familie.into_iter().any(|r| roles.contains(r)) {
            self.register_pids(router);
            return;
        }
        if roles.contains(Marktrolle::Lf) {
            for &(pid, workflow) in LF_PIDS {
                router.register(pid, workflow);
            }
        }
        if roles.contains(Marktrolle::Bkv) {
            for &(pid, workflow) in BKV_PIDS {
                router.register(pid, workflow);
            }
        }
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        // ── MSCONS Summenzeitreihen ─────────────────────────────────────────
        //
        // 13003 „Summenzeitreihen und Ausfallarbeitssummen" (MSCONS AHB 3.1g Kap. 5)
        // carries every BG-/BK-/LF-SZR, the DZÜ, the NZR and the
        // Abrechnungssummenzeitreihe.
        //
        // 13020 Ausfallarbeitsüberführungszeitreihe and 13023
        // Lieferantenausfallarbeitssummenzeitreihe are **MaBiS**, not
        // Redispatch: the PID overview files both under the MaBiS
        // Prozessbeschreibung and both carry the full Prüfmitteilung/
        // Datenstatus cycle (IFTSTA 21000/21002–21005), and only a MaBiS
        // workflow has the settlement stream they belong to.
        //
        // 13022 stays with `mako-redispatch`: it is the TR-scharfe Einzel-
        // zeitreihe the BTR and the NB reconcile, not a Summenzeitreihe.
        // 13021 (meteorologische Ex-post-Daten) and 13026 (EEG-Überführungs-
        // zeitreihe) are likewise not MaBiS.
        //
        // Confirmed absent: PID 13001 does not exist in any MSCONS AHB version.
        router.register(bilanzkreisabrechnung::SUMMENZEITREIHE_PID, "mabis-billing");
        for &pid in bilanzkreisabrechnung::AUSFALLARBEIT_PIDS {
            router.register(pid, "mabis-billing");
        }

        // ── IFTSTA MaBiS Statusmeldungen 21000–21005 ────────────────────────
        //
        // All six route to `mabis-billing` so they correlate with their
        // settlement stream by conversation ID. Their *direction* is not
        // uniform: 21000/21001/21005 assess the original MSCONS while
        // 21002–21004 carry a BIKO rejection or status assignment.
        for &pid in bilanzkreisabrechnung::IFTSTA_PIDS {
            router.register(pid, "mabis-billing");
        }

        // ── Normierte Profile (Kap. 6.5 / 6.7) ──────────────────────────────
        //
        // MSCONS 13010/13011/13012 deliver the values; ORDERS 17211 is the LF's
        // Reklamation (EBD E_0100) — the correction leg of the delivery, so it
        // routes to the same workflow as the values it reclaims.
        for pid in profile::all_pids() {
            router.register(pid, profile::WORKFLOW_NAME);
        }

        // ── Record-only UTILMD lists ────────────────────────────────────────
        //
        // 55067 Bilanzkreiszuordnungsliste, 55069 Clearingliste DZR,
        // 55070 Clearingliste BAS, 55073 Liste der Profildefinitionen.
        //
        // 55065 is deliberately **not** here: it owes a 55066 Korrekturliste and
        // belongs to `mabis-listenabgleich`.
        for &pid in clearingliste::CLEARINGLISTE_PIDS {
            router.register(pid, clearingliste::WORKFLOW_NAME);
        }

        // ── UTILMD lists with a correction leg ──────────────────────────────
        //
        // 55065/55066, 55195/55196, 55201/55202, 55223/55224.
        for pid in listenabgleich::all_pids() {
            router.register(pid, listenabgleich::WORKFLOW_NAME);
        }

        // ── MaBiS-Zählpunkt lifecycle ───────────────────────────────────────
        //
        // The PID set comes from `zp_lifecycle::ZP_FAMILIEN`, so the router and
        // the state machine cannot disagree about which codes exist. 55062,
        // 55063 and 55064 are **generic**: eleven series share them and 55064 is
        // answered out of twelve different EBDs, so the workflow is keyed on the
        // series and not on the PID.
        for pid in zp_lifecycle::all_pids() {
            router.register(pid, zp_lifecycle::WORKFLOW_NAME);
        }

        // ── MaBiS Anforderungen ─────────────────────────────────────────────
        //
        // ORDERS 17201–17208 and 17210, plus the one Ablehnung the family has,
        // ORDRSP 19204 (only 17207 can be refused). 17210 asks the ANB for the
        // Lieferantenausfallarbeitsclearingliste, which is a MaBiS list, not a
        // Redispatch one.
        for pid in anforderung::all_pids() {
            router.register(pid, anforderung::WORKFLOW_NAME);
        }
    }

    fn profile_requirements(&self) -> &'static [mako_engine::profile::ProfileRequirement] {
        use mako_engine::profile::ProfileRequirement;
        &[
            ProfileRequirement {
                message_type: "MSCONS",
                label: "MSCONS Summenzeitreihen und Profile (MaBiS 13003, 13010–13012, 13020, 13023)",
            },
            ProfileRequirement {
                message_type: "IFTSTA",
                label: "IFTSTA Statusmeldung (MaBiS 21000–21005)",
            },
            ProfileRequirement {
                message_type: "UTILMD",
                label: "UTILMD MaBiS-Listen und ZP-Lifecycle (55062–55073, 55195–55224)",
            },
            ProfileRequirement {
                message_type: "ORDERS",
                label: "ORDERS MaBiS Anforderungen (17201–17208, 17210, 17211)",
            },
            ProfileRequirement {
                message_type: "ORDRSP",
                label: "ORDRSP Ablehnung Ab-/Bestellung der Aggregationsebene (19204)",
            },
        ]
    }

    fn configure(&self) -> Result<(), String> {
        // No two workflows may claim the same PID: the router is last-write-wins,
        // so a collision would silently route a message to whichever module
        // registered second.
        let mut seen: Vec<(u32, &'static str)> = Vec::new();
        let mut push = |pids: Vec<u32>, wf: &'static str| -> Result<(), String> {
            for pid in pids {
                if let Some((_, other)) = seen.iter().find(|(p, _)| *p == pid) {
                    return Err(format!("PID {pid} claimed by both {other} and {wf}"));
                }
                seen.push((pid, wf));
            }
            Ok(())
        };
        let mut billing = vec![bilanzkreisabrechnung::SUMMENZEITREIHE_PID];
        billing.extend_from_slice(bilanzkreisabrechnung::AUSFALLARBEIT_PIDS);
        billing.extend_from_slice(bilanzkreisabrechnung::IFTSTA_PIDS);
        push(billing, "mabis-billing")?;
        push(profile::all_pids(), profile::WORKFLOW_NAME)?;
        push(
            clearingliste::CLEARINGLISTE_PIDS.to_vec(),
            clearingliste::WORKFLOW_NAME,
        )?;
        push(listenabgleich::all_pids(), listenabgleich::WORKFLOW_NAME)?;
        push(zp_lifecycle::all_pids(), zp_lifecycle::WORKFLOW_NAME)?;
        push(anforderung::all_pids(), anforderung::WORKFLOW_NAME)?;
        Ok(())
    }
}

#[cfg(test)]
mod module_tests {
    use super::*;
    use mako_engine::builder::EngineModule;

    fn routes(roles: &mako_engine::marktrolle::DeploymentRoles) -> Vec<(u32, String)> {
        let mut router = mako_engine::pid_router::PidRouter::new();
        MabisModule.register_pids_with_roles(&mut router, roles);
        let mut v: Vec<(u32, String)> = router
            .registered_pids()
            .filter_map(|pid| router.route(pid).map(|wf| (pid, wf.to_owned())))
            .collect();
        v.sort();
        v
    }

    /// A Lieferant registers exactly the MaBiS PIDs it is party to, under the
    /// workflow the Netzbetreiber's registration names — none of the NB's.
    #[test]
    fn a_lieferant_registers_only_its_own_mabis_pids() {
        use mako_engine::marktrolle::DeploymentRoles;
        let lf = routes(&DeploymentRoles::lf());
        let mut expected: Vec<(u32, String)> = LF_PIDS
            .iter()
            .map(|(pid, wf)| (*pid, (*wf).to_owned()))
            .collect();
        expected.sort();
        assert_eq!(lf, expected);

        let nb = routes(&DeploymentRoles::nb());
        for entry in &lf {
            assert!(nb.contains(entry), "{entry:?} routes elsewhere for the NB");
        }
        // NB → NB / NB → ÜNB / ÜNB → NB / BKV ↔ NB / BIKO → NB — never the LF's.
        for pid in [
            55_195, 55_196, 55_223, 55_224, 55_235, 55_236, 55_237, 55_071, 55_072, 55_067, 55_069,
            55_070, 55_197, 55_203, 55_204, 21_002, 21_003, 21_004, 21_005, 13_020, 17_203, 17_207,
            19_204, 55_064,
        ] {
            assert!(
                !lf.iter().any(|(p, _)| *p == pid),
                "{pid} is not addressed to a Lieferant"
            );
            assert!(nb.iter().any(|(p, _)| *p == pid), "{pid} is the NB's");
        }
    }

    /// A Bilanzkreisverantwortlicher registers exactly the MaBiS PIDs it is
    /// party to, under the workflow the Netzbetreiber's registration names —
    /// none of the NB's or the LF's.
    #[test]
    fn a_bkv_registers_only_its_own_mabis_pids() {
        use mako_engine::marktrolle::{DeploymentRoles, Marktrolle};
        let bkv = routes(&DeploymentRoles::from_roles([Marktrolle::Bkv]));
        let mut expected: Vec<(u32, String)> = BKV_PIDS
            .iter()
            .map(|(pid, wf)| (*pid, (*wf).to_owned()))
            .collect();
        expected.sort();
        assert_eq!(bkv, expected);

        let nb = routes(&DeploymentRoles::nb());
        for entry in &bkv {
            assert!(nb.contains(entry), "{entry:?} routes elsewhere for the NB");
        }
        // NB → LF / LF → NB / NB → BIKO / ÜNB → NB — never the BKV's.
        for pid in [
            55_065, 55_066, 55_201, 55_202, 55_069, 55_073, 55_195, 55_223, 55_064, 55_197, 55_199,
            13_010, 13_023, 21_000, 21_001, 21_003, 17_201, 17_202, 17_205, 17_206, 17_208, 17_210,
            17_211,
        ] {
            assert!(
                !bkv.iter().any(|(p, _)| *p == pid),
                "{pid} is not addressed to a BKV"
            );
        }
    }

    /// A deployment with no MaBiS role registers nothing of the family.
    #[test]
    fn a_msb_registers_no_mabis_pid() {
        use mako_engine::marktrolle::DeploymentRoles;
        assert!(routes(&DeploymentRoles::msb()).is_empty());
    }

    #[test]
    fn no_two_workflows_claim_the_same_pid() {
        MabisModule.configure().expect("PID ownership is disjoint");
    }

    #[test]
    fn the_lieferantenclearingliste_is_not_record_only() {
        assert!(!clearingliste::CLEARINGLISTE_PIDS.contains(&55065));
        assert!(listenabgleich::all_pids().contains(&55065));
        assert!(listenabgleich::all_pids().contains(&55066));
    }

    #[test]
    fn the_mabis_ausfallarbeit_series_are_registered_here() {
        // 13020 (AAÜZ) and 13023 (LF-AASZR) are MaBiS Summenzeitreihen with a
        // full Prüfmitteilung/Datenstatus cycle, so they settle here; a
        // Redispatch workflow has no settlement stream for them.
        assert_eq!(bilanzkreisabrechnung::AUSFALLARBEIT_PIDS, &[13_020, 13_023]);
    }

    #[test]
    fn the_redispatch_only_mscons_pids_stay_out() {
        // 13021 meteorologische Daten, 13022 Einzelzeitreihe Ausfallarbeit,
        // 13026 EEG-Überführungszeitreihe are not MaBiS.
        let mut claimed = vec![bilanzkreisabrechnung::SUMMENZEITREIHE_PID];
        claimed.extend_from_slice(bilanzkreisabrechnung::AUSFALLARBEIT_PIDS);
        claimed.extend(profile::all_pids());
        for pid in [13_021, 13_022, 13_026] {
            assert!(!claimed.contains(&pid), "{pid} is not a MaBiS PID");
        }
    }

    #[test]
    fn the_hkn_register_ordrsp_codes_stay_out() {
        // 19301/19302 belong to the Herkunftsnachweisregister exchange, not to
        // MaBiS and not to Redispatch.
        for pid in [19_301_u32, 19_302] {
            assert!(!anforderung::all_pids().contains(&pid));
        }
    }

    #[test]
    fn every_workflow_name_is_prefixed() {
        for name in MabisModule
            .drivers()
            .iter()
            .map(mako_engine::driver::WorkflowDriver::name)
        {
            assert!(name.starts_with("mabis-"), "{name}");
        }
    }
}
