//! `mako-geli-gas` — GeLi Gas (Geschäftsprozesse Lieferantenwechsel Gas)
//! process engine for German gas market communication (BDEW MaKo).
//!
//! ## Process family
//!
//! GeLi Gas governs the supplier switching processes for the German gas
//! market, regulated by the BDEW GeLi Gas process documentation and
//! BNetzA rulings:
//!
//! | Process | PID |
//! |---|---|
//! | Lieferbeginn Gas (Anfrage LFN → NB) | 44001 |
//! | Abmeldung NN / Lieferende Gas (Anfrage LFN → NB) | 44004 |
//! | Bestätigung Anmeldung NN | 44002 |
//! | Ablehnung Anmeldung NN | 44003 |
//! | Bestätigung Abmeldung NN | 44005 |
//! | Ablehnung Abmeldung NN | 44006 |
//! | Abmeldung NN vom NB | 44007–44009 |
//! | Abmeldungsanfrage des NB | 44010–44012 |
//! | Anmeldung/Abmeldung EoG | 44013–44015 |
//! | Kündigung beim alten Lieferanten | 44016 |
//! | Bestätigung / Ablehnung Kündigung (LFA → LFN) | 44017–44018 |
//! | Bestandsliste / Änderungsmeldung | 44019–44021 |
//!
//! The LF sends 44022 and receives 44023/44024 on its original request. The
//! addressed GNB or Altlieferant decides 44022 on its copy of that request.
//!
//! ## Architecture
//!
//! Each BDEW process variant is a separate [`mako_engine::workflow::Workflow`]
//! implementation. This crate contains **only pure domain logic** — no I/O,
//! no EDIFACT parsing, no network calls.
//!
//! Parsing and validation of raw EDIFACT bytes must happen at the transport
//! boundary (AS4 reception layer), **before** constructing a domain command.
//! The workflow `handle()` function receives pre-extracted domain values:
//!
//! ```text
//! AS4 transport layer
//!   └── parse raw bytes          (edi-energy)
//!       └── validate             (edi-energy)
//!           └── extract fields   (application code)
//!               └── GasSupplierChangeCommand { pid, malo_id, … }
//!                   └── Process::run(cmd, opts)  ← pure domain logic here
//! ```
//!
//! ## „GeLi Gas 2.0" and „GeLi Gas 3.0" are both current, and both correct
//!
//! The two names belong to different documents and neither supersedes the other:
//!
//! | Name | Document | Stand |
//! |---|---|---|
//! | **GeLi Gas 3.0** | the Anlage to BNetzA **BK7-24-01-009** — the Festlegung itself, superseding BK7-06-067 and BK7-19-001 | Beschluss 12.09.2025, Tenor ab 01.01.2026 |
//! | **GeLi Gas 2.0** | the BDEW/VKU/GEODE/FNB Gas **Anwendungshilfe** (V1.2, 26.03.2026), which still carries the BK7-19-001 title | gültig ab 01.04.2026 |
//!
//! The Anwendungsübersicht Prüfidentifikatoren names „GeLi Gas 2.0" in its
//! Festlegungs-Spalte for every 44xxx row, because it indexes the AWH. So a
//! module citing „GeLi Gas 2.0" for a Prüfidentifikator and „GeLi Gas 3.0" for a
//! Frist is not inconsistent — it is citing the two documents that state each.
//!
//! ## Key differences from the electricity processes
//!
//! Both Sparten switch suppliers at the **Marktlokation** and both are driven
//! by UTILMD — the differences that actually change code are these:
//!
//! | Aspect | GPKE (Strom) | GeLi Gas |
//! |---|---|---|
//! | Festlegung | BK6-24-174 (Teil 1–3), BK6-22-024 Anlage 1d (Teil 4) | **BK7-24-01-009** (GeLi Gas 3.0, Tenor ab 01.01.2026) |
//! | Antwortfrist shape | a wall-clock instant on the 1. WT nach dem ÜT — 07:00 / 09:00 / 11:00 / 12:00 | **Ablauf des 4. / 3. / 2. Werktags** nach Eingang |
//! | Zuordnungszeitpunkt | 00:00 Uhr | **06:00 Uhr** — the Gastag runs 06:00–06:00 |
//! | Vorlauffrist des LF | — | **10 WT** Anmeldung, **7 WT** Abmeldung, bei Lieferantenwechsel |
//! | Entscheidungsbäume | `E_06xx` | **`E_30xx`** |
//! | APERAK | Anerkennungs- *und* Verarbeitbarkeitsfehlermeldung; 45 min für UTILMD/ORDERS | **nur Verarbeitbarkeitsfehlermeldung**; nächster WT 12:00 (Folgeprozess) / 3 WT (Initialprozess) |
//! | CONTRL | nur auf eine syntaktisch defekte APERAK | auf **jede** APERAK |
//! | Grid operator | Netzbetreiber (NB) | Gasnetzbetreiber (GNB) |
//!
//! Every Frist above lives in [`mako_fristen`], never in a literal here: the
//! two families disagree on shape as well as on number, and a helper chosen by
//! Sparte rather than by Prüfidentifikator is how the 10-Werktage Vorlauffrist
//! ended up sized as an answer window across this crate.
//!
//! ## Command construction example
//!
//! ```rust,ignore
//! use edi_energy::{AnyMessage, EdiEnergyMessage, Platform};
//! use mako_geli_gas::lieferbeginn::{GeliGasSupplierChangeWorkflow, GasSupplierChangeCommand};
//!
//! let msg    = Platform::with_all_profiles().parse(&raw_bytes)?;
//! let report = msg.validate()?;
//! let AnyMessage::Utilmd(u) = &msg else { anyhow::bail!("not UTILMD") };
//!
//! let cmd = GasSupplierChangeCommand::ReceiveUtilmd {
//!     pid:               msg.detect_pruefidentifikator()?,
//!     sender:            u.sender().and_then(|n| n.party_id.clone()).unwrap_or_default(),
//!     receiver:          u.receiver().and_then(|n| n.party_id.clone()).unwrap_or_default(),
//!     malo_id:           u.transactions().first()
//!                         .and_then(|t| t.marktlokation()).unwrap_or_default(),
//!     document_date:     u.dtm().iter().find(|d| d.is_document_date())
//!                         .and_then(|d| d.value.clone()).unwrap_or_default(),
//!     message_ref:       msg.message_ref().to_owned(),
//!     validation_passed: report.is_valid(),
//!     validation_errors: report.errors().iter()
//!                         .map(|i| format!("{i}")).collect(),
//!     bilanzierungsmethode: None,
//!     fallgruppe: None,
//! };
//!
//! process.run(cmd, RunOptions::system()).await?;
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
    clippy::manual_let_else,
    reason = "existing code style; rewrite in follow-up"
)]
#![expect(
    clippy::redundant_closure_for_method_calls,
    reason = "a pedantic style lint this crate does not adopt"
)]
#![expect(
    clippy::map_unwrap_or,
    reason = "a pedantic style lint this crate does not adopt"
)]

pub mod antwortfrist;
pub mod datenabruf;
pub mod gas_quality;
pub mod geschaeftsdatenanfrage;
pub mod invoic;
pub mod lf_anmeldung;
pub mod lf_stornierung;
pub mod lieferbeginn;
pub mod mscons;
pub mod partin;
pub mod sperrung_lf;
pub mod sperrung_msb;
pub mod sperrung_nb;
pub mod stammdatenaenderung;
pub mod stornierung;
pub mod withdrawal;
pub mod zuordnungsmeldung;

pub use stammdatenaenderung::{
    ANFRAGE_PIDS as GAS_STAMMDATEN_ANFRAGE_PIDS, AngefragteGruppe, GasAnfrageData,
    GasStammdatenCommand, GasStammdatenData, GasStammdatenEvent, GasStammdatenState,
    GeliGasStammdatenaenderungWorkflow, STAMMDATEN_PAIRS as GAS_STAMMDATEN_PAIRS,
    WORKFLOW_NAME as GAS_STAMMDATEN_WORKFLOW_NAME, antwort_for as gas_stammdaten_antwort_for,
    is_aenderung_pid as gas_is_stammdaten_aenderung_pid,
};

pub use datenabruf::{
    GeliGasDatenabrufCommand, GeliGasDatenabrufEvent, GeliGasDatenabrufState,
    GeliGasDatenabrufWorkflow, ORDERS_ANFRAGE_PIDS as GELI_GAS_DATENABRUF_ORDERS_PIDS,
    ORDRSP_ABLEHNUNG_PIDS as GELI_GAS_DATENABRUF_ORDRSP_PIDS,
    WORKFLOW_NAME as GELI_GAS_DATENABRUF_WORKFLOW_NAME,
};
pub use invoic::{
    GeliGasSperrprozesseInvoic, GeliGasSperrprozesseInvoicWorkflow,
    SETTLEMENT_WINDOW_LABEL as SPERRPROZESSE_INVOIC_SETTLEMENT_LABEL, SPERRPROZESSE_INVOIC_PID,
    SPERRPROZESSE_REMADV_PIDS, WORKFLOW_NAME as GELI_GAS_SPERRPROZESSE_INVOIC_WORKFLOW_NAME,
};
pub use lf_anmeldung::{
    ANFRAGE_PIDS_LF as LF_ANMELDUNG_ANFRAGE_PIDS, ANTWORT_PIDS_LF as LF_ANMELDUNG_ANTWORT_PIDS,
    BESTAETIGUNG_PIDS_LF as LF_ANMELDUNG_BESTAETIGUNG_PIDS,
    GNB_RESPONSE_WINDOW_LABEL as LF_ANMELDUNG_RESPONSE_WINDOW_LABEL, GeliGasLfAnmeldungCommand,
    GeliGasLfAnmeldungData, GeliGasLfAnmeldungEvent, GeliGasLfAnmeldungState,
    GeliGasLfAnmeldungWorkflow, WORKFLOW_NAME as LF_ANMELDUNG_WORKFLOW_NAME,
};
pub use lf_stornierung::ANTWORT_PIDS_LF as STORNIERUNG_ANTWORT_PIDS_LF;
pub use lieferbeginn::{
    ANFRAGE_PIDS as LIEFERBEGINN_ANFRAGE_PIDS, ANTWORT_PIDS as LIEFERBEGINN_ANTWORT_PIDS,
    AbmeldungsanfrageStand, GNB_ANTWORT_PIDS, GasProcessVariant, GasSupplierChangeCommand,
    GasSupplierChangeData, GasSupplierChangeEvent, GasSupplierChangeProjection,
    GasSupplierChangeRecord, GasSupplierChangeRecordData, GasSupplierChangeState,
    GeliGasSupplierChangeWorkflow, GnbAbmeldungsanfrage,
    RESPONSE_WINDOW_LABEL as LIEFERBEGINN_RESPONSE_WINDOW_LABEL, UTILMD_PIDS, WORKFLOW_NAME,
    gnb_anfrage_key, gnb_antwort_accepted, response_pid_for,
};
pub use mscons::{
    GasMsconsDatenCommand, GasMsconsDatenEvent, GasMsconsDatenState, GeliGasMsconsWorkflow,
    MSCONS_PIDS as GELI_GAS_MSCONS_PIDS, WORKFLOW_NAME as GAS_MSCONS_WORKFLOW_NAME,
};
pub use partin::{
    GasKommunikationsdatenCommand, GasKommunikationsdatenData, GasKommunikationsdatenEvent,
    GasKommunikationsdatenState, GeliGasPartinWorkflow, PARTIN_GAS_PIDS as GELI_GAS_PARTIN_PIDS,
    WORKFLOW_NAME as GELI_GAS_PARTIN_WORKFLOW_NAME,
};
pub use sperrung_lf::{
    ANTWORT_WINDOW_LABEL as GELI_GAS_SPERRUNG_LF_ANTWORT_WINDOW_LABEL, GeliGasSperrungLfWorkflow,
    ORDRSP_SPERRUNG_PIDS as GELI_GAS_SPERRUNG_LF_ORDRSP_PIDS,
    ORDRSP_STORNO_PIDS as GELI_GAS_SPERRUNG_LF_ORDRSP_STORNO_PIDS,
    SPERRUNG_ANFRAGE_PIDS as GELI_GAS_SPERRUNG_ANFRAGE_PIDS,
    WORKFLOW_NAME as GELI_GAS_SPERRUNG_LF_WORKFLOW_NAME,
};
pub use sperrung_nb::{
    ANTWORT_WINDOW_LABEL as GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL, GasSperrungNbCommand,
    GasSperrungNbData, GasSperrungNbEvent, GasSperrungNbState, GeliGasSperrungNbWorkflow,
    MSB_ANTWORT_PIDS as GELI_GAS_SPERRUNG_NB_MSB_ANTWORT_PIDS,
    ORDCHG_STORNIERUNG_PIDS as GELI_GAS_SPERRUNG_NB_ORDCHG_PIDS,
    SPERRUNG_PIDS as GELI_GAS_SPERRUNG_NB_PIDS,
    WORKFLOW_NAME as GELI_GAS_SPERRUNG_NB_WORKFLOW_NAME,
};
pub use stornierung::{
    GeliGasStornierungCommand, GeliGasStornierungData, GeliGasStornierungEvent,
    GeliGasStornierungState, GeliGasStornierungWorkflow, STORNIERUNG_PIDS,
    STORNIERUNG_RESPONSE_WINDOW_LABEL, StornoAblehnung, WORKFLOW_NAME as STORNIERUNG_WORKFLOW_NAME,
};

pub use gas_quality::normalize_gasqualitaet;
pub use zuordnungsmeldung::{
    AUFHEBUNG_PID as GAS_AUFHEBUNG_PID, BEENDIGUNG_PID as GAS_BEENDIGUNG_PID,
    GeliGasZuordnungsmeldungWorkflow, INFORMATION_PID as GAS_INFORMATION_PID,
    WORKFLOW_NAME as GAS_ZUORDNUNGSMELDUNG_WORKFLOW_NAME,
    ZUORDNUNGSMELDUNG_PIDS as GAS_ZUORDNUNGSMELDUNG_PIDS,
};

// ── EngineModule ──────────────────────────────────────────────────────────────

/// Engine module for the GeLi Gas process family.
///
/// Registers all GeLi Gas `Prüfidentifikator` values into the
/// [`mako_engine::pid_router::PidRouter`] at engine startup:
///
/// - PIDs 44001–44021 → `"geli-gas-supplier-change"` (`GeliGasSupplierChangeWorkflow`);
///   the six answers only a GNB receives — 44008/44009, 44011/44012,
///   44014/44015 — only when the deployment holds the `Nb` role
/// - PID 31011 → `"geli-gas-sperrprozesse-invoic"`
///   (`GeliGasSperrprozesseInvoicWorkflow`, Rechnung sonstige Leistung AWH, VNB → LFN/LFA)
/// - PID 44022 → `geli-gas-stornierung` on deployments holding `Nb` or `Lf`.
/// - PIDs 44023/44024 → the original supplier request in `geli-gas-lf-anmeldung`
///   on deployments holding `Lf` (UTILMD AHB Gas 1.2 ch. 5.2, pp. 25–28).
pub struct GeliGasModule;

impl GeliGasModule {
    fn register_gda(
        router: &mut mako_engine::pid_router::PidRouter,
        roles: &mako_engine::marktrolle::DeploymentRoles,
    ) {
        use mako_engine::marktrolle::Marktrolle;
        // ORDERS AHB 1.1b ch. 4.1.1.2, pp. 10–11; UTILMD Gas AHB 1.2 ch. 5.13 and 5.14, pp. 216 and 231.
        if roles.contains(Marktrolle::Nb) {
            for &pid in geschaeftsdatenanfrage::ANFRAGE_PIDS {
                router.register(pid, geschaeftsdatenanfrage::WORKFLOW_NAME);
            }
        }
        let msb = [Marktrolle::Msb, Marktrolle::Nmsb, Marktrolle::Amsb]
            .iter()
            .any(|r| roles.contains(*r));
        if msb {
            router.register(44_060, geschaeftsdatenanfrage::WORKFLOW_NAME);
        }
        if roles.contains(Marktrolle::Lf) {
            router.register(44_035, geschaeftsdatenanfrage::WORKFLOW_NAME);
        }
        if msb || roles.contains(Marktrolle::Lf) {
            router.register_with_sparte(
                geschaeftsdatenanfrage::ABLEHNUNG_PID,
                mako_engine::types::Sparte::Gas,
                geschaeftsdatenanfrage::WORKFLOW_NAME,
            );
        }
    }

    fn register_core(router: &mut mako_engine::pid_router::PidRouter) {
        // GeLi Gas Lieferantenwechsel Gas (BDEW GeLi Gas AHB — UTILMD G profiles)
        // PIDs 44001–44021 → supplier-change workflow, but for the six answers
        // only a GNB receives (`GNB_ANTWORT_PIDS`): those are registered by
        // `register_pids_with_roles` when the deployment holds the NB role.
        for &pid in lieferbeginn::UTILMD_PIDS {
            if !lieferbeginn::GNB_ANTWORT_PIDS.contains(&pid) {
                router.register(pid, lieferbeginn::WORKFLOW_NAME);
            }
        }
        // PIDs 44022–44024: role-conditional — NOT registered here.
        // See register_pids_with_roles() for the Nb-role guard.

        // PIDs 44036/44037/44038 (Informationsmeldungen, NB→LFN/LFA/LFZ) —
        // AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 2 / 6 / 7. One-way:
        // „eine Nachricht, für die keine Antwort vorgesehen ist" (UTILMD AHB Gas
        // Kap. 5.8), so nothing but this registration keeps an inbound one out
        // of the dead-letter queue.
        for &pid in zuordnungsmeldung::ZUORDNUNGSMELDUNG_PIDS {
            router.register(pid, zuordnungsmeldung::WORKFLOW_NAME);
        }

        // Gas MSCONS data delivery PIDs (NB/MSB → LF, GeLi Gas Teil 2).
        //
        // Inbound gas metered values, load profiles, and allocation data.
        // Registered unconditionally for LF deployments.
        for &pid in mscons::MSCONS_PIDS {
            router.register(pid, mscons::WORKFLOW_NAME);
        }

        router.register(19102, mscons::WORKFLOW_NAME);
        router.register_with_sparte(
            19102,
            mako_engine::types::Sparte::Gas,
            mscons::WORKFLOW_NAME,
        );

        // Gas Datenabruf — LF/MSB Gas requests Gas-specific metered values.
        //
        // ORDERS 17103 (Anfrage Abrechnungsbrennwert/Zustandszahl) and 17104
        // (MSB Gas Anfrage an NB Strom). Rejections via ORDRSP 19103/19104.
        for &pid in datenabruf::ORDERS_ANFRAGE_PIDS {
            router.register(pid, datenabruf::WORKFLOW_NAME);
        }
        for &pid in datenabruf::ORDRSP_ABLEHNUNG_PIDS {
            router.register(pid, datenabruf::WORKFLOW_NAME);
        }
        // UTILMD 55194 answers the 17104 (NB Strom → MSB Gas) and resumes it.
        router.register(datenabruf::GDA_ANTWORT_PID, datenabruf::WORKFLOW_NAME);

        // PARTIN Gas Kommunikationsdaten (GeLi Gas, BK7-24-01-009).
        //
        // Gas party GLNs (GNB, gMSB, LF Gas, MGV) differ from Strom party GLNs.
        // Registered here so Gas-only deployments receive Gas PARTIN independently.
        // Strom PARTIN (37000–37006) is handled by mako-gpke gpke-partin.
        for &pid in partin::PARTIN_GAS_PIDS {
            router.register(pid, partin::WORKFLOW_NAME);
        }

        // GeLi Gas Stammdatenänderung (44109–44182). Change families (G1–G7):
        // both the Änderung PIDs and their shared Antwort PIDs. Anfrage families
        // (G8–G10) are registered too, or they dead-letter. Excludes
        // 44168–44170 (WiM Gas Verpflichtungsanfrage, `WimModule`) and 44183.
        for &(aenderung_pid, antwort_pid, _) in stammdatenaenderung::STAMMDATEN_PAIRS {
            router.register(aenderung_pid, stammdatenaenderung::WORKFLOW_NAME);
            // Antwort PIDs are shared across directions — re-registering to the
            // same workflow is an idempotent overwrite.
            router.register(antwort_pid, stammdatenaenderung::WORKFLOW_NAME);
        }
        for &pid in stammdatenaenderung::ANFRAGE_PIDS {
            router.register(pid, stammdatenaenderung::WORKFLOW_NAME);
        }

        // Gas Sperrung / Entsperrung (LF-side) — PIDs 17115/17117 outbound (LF → GNB),
        // inbound ORDRSP 19116/19117 (Bestätigung/Ablehnung), Storno ORDRSP 19128/19129
        // and IFTSTA 21039.
        // PIDs 19116/19117 are shared with GPKE Sperrung Strom, so every Sperrung
        // PID is also registered Sparte-qualified (Gas): the Sparte-agnostic
        // table is last-wins, and the recipient MP-ID names the Sparte.
        // Basis: BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.
        // Business answer window: per-PID via `mako_fristen::antwort`. APERAK sending Frist: nächster Werktag 12 Uhr (APERAK AHB 1.1 Kap. 2.3.1).
        let sperrung_pid = |router: &mut mako_engine::pid_router::PidRouter, pid, wf: &str| {
            router.register(pid, wf);
            router.register_with_sparte(pid, mako_engine::types::Sparte::Gas, wf.to_owned());
        };
        for &pid in sperrung_lf::ORDRSP_SPERRUNG_PIDS {
            sperrung_pid(router, pid, sperrung_lf::WORKFLOW_NAME);
        }
        for &pid in sperrung_lf::ORDRSP_STORNO_PIDS {
            sperrung_pid(router, pid, sperrung_lf::WORKFLOW_NAME);
        }
        // IFTSTA 21039 — the NB reports the outcome of the order (AWH
        // Sperrprozesse Gas Kap. 3.2.2 Nr. 5, Kap. 3.3.2 Nr. 4).
        sperrung_pid(
            router,
            sperrung_lf::IFTSTA_SPERRUNG_PID.as_u32(),
            sperrung_lf::WORKFLOW_NAME,
        );

        // Gas Sperrung / Entsperrung (GNB-side / NB-role) — inbound ORDERS 17115/17117
        // from LF, plus ORDCHG 39000 (Stornierung) and ORDRSP 19118/19119 from gMSB.
        // PIDs 17115/17116/17117 are shared with GPKE Sperrung Strom (NB-role) and
        // resolve by the recipient's Sparte (registered Gas-qualified above).
        // Basis: BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.
        // Business answer window: per-PID via `mako_fristen::antwort`. APERAK sending Frist: nächster Werktag 12 Uhr (APERAK AHB 1.1 Kap. 2.3.1).
        // 17116 is the GNB's own outbound Anfrage to the gMSB; the gMSB
        // receives it on `geli-gas-sperrung-msb` (`register_pids_with_roles`).
        for &pid in sperrung_nb::SPERRUNG_PIDS
            .iter()
            .filter(|&&p| p != sperrung_msb::ANFRAGE_PID)
        {
            sperrung_pid(router, pid, sperrung_nb::WORKFLOW_NAME);
        }
        for &pid in sperrung_nb::ORDCHG_STORNIERUNG_PIDS {
            sperrung_pid(router, pid, sperrung_nb::WORKFLOW_NAME);
        }
        for &pid in sperrung_nb::MSB_ANTWORT_PIDS {
            sperrung_pid(router, pid, sperrung_nb::WORKFLOW_NAME);
        }

        // INVOIC 31011 — Rechnung sonstige Leistung / AWH Sperrprozesse Gas (VNB → LFN/LFA).
        // The GNB/VNB bills the LFN/LFA for performing disconnection/reconnection services
        // (Abrechnungswürdige Handlungen from the gas Sperrprozess).
        // Regulatory basis: BK7-24-01-009 (GeLi Gas 3.0, same ruling as Sperrprozesse).
        // This is NOT GaBi Gas (BK7-24-01-008); direction is NB → LF, not NB → BKV.
        router.register(
            invoic::SPERRPROZESSE_INVOIC_PID.as_u32(),
            invoic::WORKFLOW_NAME,
        );
        // PID overview 4.0, p. 30, row 12760: the LF receives the issuer's notice for 31011.
        router.register(
            mako_invoic::COMDIS_ABLEHNUNG_PID.as_u32(),
            invoic::WORKFLOW_NAME,
        );
        router.register_with_sparte(
            mako_invoic::COMDIS_ABLEHNUNG_PID.as_u32(),
            mako_engine::types::Sparte::Gas,
            invoic::WORKFLOW_NAME,
        );
    }
}

impl mako_engine::builder::EngineModule for GeliGasModule {
    fn name(&self) -> &'static str {
        "geli-gas"
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        use mako_engine::driver::WorkflowDriver;
        // Each workflow by type, under its module's own name constant.
        vec![
            WorkflowDriver::of::<lieferbeginn::GeliGasSupplierChangeWorkflow>(
                lieferbeginn::WORKFLOW_NAME,
            ),
            // LFN-side Anmeldung: sends 44001/44004, awaits the GNB's answer
            // within the window the outbound PID publishes (4 WT for a 44001).
            WorkflowDriver::of::<lf_anmeldung::GeliGasLfAnmeldungWorkflow>(
                lf_anmeldung::WORKFLOW_NAME,
            ),
            // Keep an unmatched 44022 available for a documented refusal.
            WorkflowDriver::of::<stornierung::GeliGasStornierungWorkflow>(
                stornierung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<mscons::GeliGasMsconsWorkflow>(mscons::WORKFLOW_NAME),
            WorkflowDriver::of::<datenabruf::GeliGasDatenabrufWorkflow>(datenabruf::WORKFLOW_NAME),
            WorkflowDriver::of::<sperrung_lf::GeliGasSperrungLfWorkflow>(
                sperrung_lf::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<sperrung_nb::GeliGasSperrungNbWorkflow>(
                sperrung_nb::WORKFLOW_NAME,
            ),
            // gMSB side: receives the GNB's Anfrage Sperrung 17116, answers
            // 19118 / 19119 out of `E_1001`.
            WorkflowDriver::of::<sperrung_msb::GeliGasSperrungMsbWorkflow>(
                sperrung_msb::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<stammdatenaenderung::GeliGasStammdatenaenderungWorkflow>(
                stammdatenaenderung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<partin::GeliGasPartinWorkflow>(partin::WORKFLOW_NAME),
            // Geschäftsdatenanfrage Gas: ORDERS 17101 / 17126 → UTILMD 44035 /
            // 44060 or ORDRSP 19101, both sides.
            WorkflowDriver::of::<geschaeftsdatenanfrage::GeliGasGeschaeftsdatenanfrageWorkflow>(
                geschaeftsdatenanfrage::WORKFLOW_NAME,
            ),
            // PID 31011 — Rechnung sonstige Leistung / AWH Sperrprozesse Gas (VNB → LFN/LFA).
            // GeLi Gas (BK7-24-01-009) billing for disconnection services; NOT GaBi Gas.
            WorkflowDriver::of::<invoic::GeliGasSperrprozesseInvoicWorkflow>(invoic::WORKFLOW_NAME),
            WorkflowDriver::of::<zuordnungsmeldung::GeliGasZuordnungsmeldungWorkflow>(
                zuordnungsmeldung::WORKFLOW_NAME,
            ),
        ]
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        Self::register_core(router);
        Self::register_gda(router, &mako_engine::marktrolle::DeploymentRoles::all());
    }

    fn profile_requirements(&self) -> &'static [mako_engine::profile::ProfileRequirement] {
        use mako_engine::profile::ProfileRequirement;
        &[
            ProfileRequirement {
                message_type: "UTILMD",
                label: "UTILMD Gas (GeLi Gas Lieferbeginn)",
            },
            ProfileRequirement {
                message_type: "APERAK",
                label: "APERAK (GeLi Gas)",
            },
            ProfileRequirement {
                message_type: "MSCONS",
                label: "MSCONS Gas Messdaten (13002, 13007–13009)",
            },
            ProfileRequirement {
                message_type: "ORDERS",
                label: "ORDERS Gas Datenabruf (17103, 17104)",
            },
            ProfileRequirement {
                message_type: "ORDERS",
                label: "ORDERS Gas Sperrung / Entsperrung (17115, 17117)",
            },
            ProfileRequirement {
                message_type: "IFTSTA",
                label: "IFTSTA Gas Auftragsstatus Sperren (21039)",
            },
            ProfileRequirement {
                message_type: "PARTIN",
                label: "PARTIN Gas Kommunikationsdaten (37008–37014)",
            },
        ]
    }

    fn register_pids_with_roles(
        &self,
        router: &mut mako_engine::pid_router::PidRouter,
        roles: &mako_engine::marktrolle::DeploymentRoles,
    ) {
        use mako_engine::marktrolle::Marktrolle;

        Self::register_gda(router, roles);
        // The gMSB receives one ORDERS of this module: the GNB's Anfrage
        // Sperrung 17116 (Anwendungsübersicht 4.0 lfd. Nr. 12530, NB an MSB),
        // Sparte-qualified because GPKE carries the same PID for its MSB.
        if roles.is_all()
            || roles.contains(Marktrolle::Msb)
            || roles.contains(Marktrolle::Nmsb)
            || roles.contains(Marktrolle::Amsb)
        {
            for pid in [sperrung_msb::ANFRAGE_PID, sperrung_msb::CANCELLATION_PID] {
                router.register(pid, sperrung_msb::WORKFLOW_NAME);
                router.register_with_sparte(
                    pid,
                    mako_engine::types::Sparte::Gas,
                    sperrung_msb::WORKFLOW_NAME.to_owned(),
                );
            }
        }
        // Everything else is the GNB's and the LF's: a deployment that is only
        // a gMSB registers none of it, so a GeLi Gas message misaddressed to it
        // is refused as an unknown PID — except the NB's Stammdatenänderung
        // 44113, which the gMSB answers 44115 („an MSB mit Prüfidentifikator
        // 44113 … Die berechtigten Marktpartner antworten mit dem
        // Prüfidentifikator 44115", UTILMD AHB Gas 1.2 Kap. 5.10.1, S. 97).
        if !(roles.is_all() || roles.contains(Marktrolle::Nb) || roles.contains(Marktrolle::Lf)) {
            if roles.contains(Marktrolle::Msb) || roles.contains(Marktrolle::Nmsb) {
                for &pid in stammdatenaenderung::MSB_EMPFANGENE_PIDS {
                    router.register(pid, stammdatenaenderung::WORKFLOW_NAME);
                }
            }
            return;
        }

        // Register all unconditional GeLi Gas PIDs first.
        Self::register_core(router);
        let has_nb = roles.contains(Marktrolle::Nb);
        let has_lf = roles.contains(Marktrolle::Lf);

        if has_nb {
            // 44008/44009, 44011/44012, 44014/44015: the LF's answer to an
            // Anfrage this GNB sent (44007, 44010, 44013). Only the GNB
            // receives them; on an LF-only deployment they name no process
            // here, so they stay unrouted rather than reach a responder-side
            // process on the same Marktlokation.
            for &pid in lieferbeginn::GNB_ANTWORT_PIDS {
                router.register(pid, lieferbeginn::WORKFLOW_NAME);
            }
        }
        // The supplier can be the recipient of a cancelled Kündigung.
        if has_nb || has_lf {
            router.register_with_module(
                stornierung::ANFRAGE_PID.as_u32(),
                stornierung::WORKFLOW_NAME,
                "geli-gas",
            );
        }
        if has_lf {
            // LF (or integrated): 44002/44003 and 44005/44006 are the GNB's
            // confirmations/rejections of an outbound 44001/44004 this LF sent.
            // Route them to the LFN-side workflow, overriding the unconditional
            // geli-gas-supplier-change registration.
            for &pid in lf_anmeldung::ANTWORT_PIDS_LF {
                // Use register() (silently replaces) — the GNB-side workflow never
                // receives these PIDs inbound, so this override is safe.
                router.register(pid, lf_anmeldung::WORKFLOW_NAME);
            }
            for &pid in lf_stornierung::ANTWORT_PIDS_LF {
                router.register_with_module(pid, lf_anmeldung::WORKFLOW_NAME, "geli-gas");
            }
        }
    }

    fn configure(&self) -> Result<(), String> {
        // Verify that all static PID slices are non-empty so a codegen regression
        // is caught at startup before any messages are processed.
        const _: () = assert!(
            !lieferbeginn::UTILMD_PIDS.is_empty(),
            "geli-gas: lieferbeginn::UTILMD_PIDS is empty — at least one PID must be registered"
        );
        const _: () = assert!(
            !stornierung::STORNIERUNG_PIDS.is_empty(),
            "geli-gas: stornierung::STORNIERUNG_PIDS is empty — 44022/44023/44024 must be present"
        );
        const _: () = assert!(
            !lf_stornierung::ANTWORT_PIDS_LF.is_empty(),
            "geli-gas: lf_stornierung::ANTWORT_PIDS_LF is empty — 44023/44024 must be present"
        );
        const _: () = assert!(
            !mscons::MSCONS_PIDS.is_empty(),
            "geli-gas: mscons::MSCONS_PIDS is empty — at least one Gas MSCONS PID must be registered"
        );
        const _: () = assert!(
            !datenabruf::ORDERS_ANFRAGE_PIDS.is_empty(),
            "geli-gas: datenabruf::ORDERS_ANFRAGE_PIDS is empty"
        );
        const _: () = assert!(
            !sperrung_lf::SPERRUNG_ANFRAGE_PIDS.is_empty(),
            "geli-gas: sperrung_lf::SPERRUNG_ANFRAGE_PIDS is empty — 17115/17117 must be present"
        );
        const _: () = assert!(
            !partin::PARTIN_GAS_PIDS.is_empty(),
            "geli-gas: partin::PARTIN_GAS_PIDS is empty — 37008–37014 must be present"
        );
        Ok(())
    }
}
