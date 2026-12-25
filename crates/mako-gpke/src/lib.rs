//! `mako-gpke` — GPKE (Geschäftsprozesse Kundenlieferantenwechsel und
//! Netznutzungsabrechnung) process engine for German electricity market
//! communication (BDEW MaKo).
//!
//! ## Process family
//!
//! GPKE governs the standard market processes for supplier switching,
//! grid connection management, and billing reconciliation in the German
//! electricity market:
//!
//! ### UTILMD-based supplier-switching and feed-in processes (LFW24, S2.1/S2.2)
//!
//! #### Inbound ANFRAGE — routed to `gpke-supplier-change`
//!
//! | PID   | Process name (AHB)                                        |
//! |-------|-----------------------------------------------------------|
//! | 55001 | Anmeldung verb. MaLo — Lieferbeginn (LFN → NB)            |
//! | 55004 | Abmeldung — Lieferende (LFN → NB)                         |
//! | 55077 | Anmeldung erz. MaLo (LFN → NB, BK6-24-174)                |
//!
//! That is the whole of `UTILMD_ANFRAGE_PIDS`. Two neighbours route elsewhere:
//! 55016 (Kündigung Lieferbeginn, LFN → LFA) to `gpke-kuendigung`, because no
//! NB is party to it; 55557 (Änderung MSB-Abrechnungsdaten der MaLo, GPKE
//! Teil 4) to `gpke-stammdatenaenderung`, which answers it with 55559.
//!
//! #### Outbound ANTWORT — derived, NOT routed (NB / LFA role)
//!
//! Each ANFRAGE has exactly one Bestätigung/Ablehnung pair. The pairs are *not*
//! `+1/+2`: 55077 rejects with 55080 because 55079 is unassigned.
//!
//! | PID   | Process name (AHB)                              | Derived from   |
//! |-------|-------------------------------------------------|----------------|
//! | 55002 | Bestätigung Anmeldung verb. MaLo (NB → LFN)     | 55001 accepted |
//! | 55003 | Ablehnung Anmeldung verb. MaLo (NB → LFN)       | 55001 rejected |
//! | 55005 | Bestätigung Abmeldung (NB → LFN)                | 55004 accepted |
//! | 55006 | Ablehnung Abmeldung (NB → LFN)                  | 55004 rejected |
//! | 55017 | Bestätigung Kündigung Lieferbeginn (LFA → LFN)  | 55016 accepted — derived by `GpkeKuendigungWorkflow` |
//! | 55018 | Ablehnung Kündigung Lieferbeginn (LFA → LFN)    | 55016 rejected — derived by `GpkeKuendigungWorkflow` |
//! | 55078 | Bestätigung Anmeldung erz. MaLo (NB → LFN)      | 55077 accepted |
//! | 55080 | Ablehnung Anmeldung erz. MaLo (NB → LFN)        | 55077 rejected |
//!
//! #### Inbound ANTWORT — routed to `gpke-lf-anmeldung` (LF role)
//!
//! When `makod` acts as **Lieferant**, it sends the outbound ANFRAGE and
//! subsequently receives the NB/LFA response via AS4. These are the same eight
//! PIDs derived above, registered to route back to [`GpkeLfAnmeldungWorkflow`]
//! (see `ANTWORT_PIDS_LF`).
//!
//! #### Sperrung / Entsperrung — routed to `gpke-sperrung`
//!
//! | PID   | Process name (AWH)              | Direction |
//! |-------|---------------------------------|-----------|
//! | 17115 | Sperrauftrag                    | LF → NB   |
//! | 17116 | Anfrage Sperrung (NB asks MSB)  | NB → MSB  |
//! | 17117 | Entsperrauftrag                 | LF → NB   |
//!
//! #### Stornierung — routed to `gpke-stornierung`
//!
//! UTILMD AHB Strom 2.2 Kap. 9.6: the Anfrage goes from a party of the
//! Ursprungsnachricht to its receiver, both answers „zurück an den Absender" as
//! UTILMD. The receiver's side is `gpke-stornierung`; the LF that sent the
//! 55022 receives the 55023 / 55024 on its own Anfrage in `gpke-lf-anmeldung`
//! ([`lf_stornierung`]).
//!
//! | PID   | Process name (AHB)                       |
//! |-------|------------------------------------------|
//! | 55022 | Anfrage nach Stornierung (LF → NB)       |
//! | 55023 | Bestätigung Anfrage Stornierung (NB → LF) |
//! | 55024 | Ablehnung Anfrage Stornierung (NB → LF)   |
//!
//! ### Neuanlage — routed to `gpke-neuanlage`
//!
//! | PID   | Process name (AHB)                               |
//! |-------|--------------------------------------------------|
//! | 55600 | Anmeldung neue verb. MaLo (LF → NB)             |
//! | 55601 | Anmeldung neue erz. MaLo (LF → NB)              |
//!
//! The Lieferant sends them from [`GpkeLfAnmeldungWorkflow`], and the NB's
//! answers 55602–55605 route back there (`NEUANLAGE_ANTWORT_PIDS_LF`).
//!
//! ### Lieferende von NB an LF — `gpke-lf-abmeldung` and `gpke-nb-lieferende`
//!
//! | PID   | Process name (AHB)                                   | Routed to |
//! |-------|------------------------------------------------------|-----------|
//! | 55007 | Ankündigung NB-seitiges Lieferende (NB → LFN)        | `gpke-lf-abmeldung` (LF) |
//! | 55008 | Bestätigung (LF → NB)                                | `gpke-nb-lieferende` (NB) |
//! | 55009 | Ablehnung (LF → NB)                                  | `gpke-nb-lieferende` (NB) |
//!
//! ### Ankündigung Zuordnung LF — routed to `gpke-ankuendigung-zuordnung-lf`
//!
//! | PID   | Process name (AHB)                               |
//! |-------|--------------------------------------------------|
//! | 55607 | Ankündigung Zuordnung LF (NB → LFN)              |
//!
//! The LF sends 55608 (Bestätigung) or 55609 (Ablehnung). On the NB side,
//! `gpke-generation-assignment` receives the answer for the original 55607.
//!
//! The LF answers 55008 / 55009 from `GpkeLfAbmeldungWorkflow`; the NB sends the
//! 55007 from `GpkeNbLieferendeWorkflow`, which those answers resume.
//!
//! ### Ersatz-/Grundversorgung — routed to `gpke-eog`
//!
//! | PID   | Process name (AHB)              | Direction |
//! |-------|---------------------------------|-----------|
//! | 55013 | Anmeldung / Zuordnung EOG       | NB → LF   |
//! | 55014 | Bestätigung EOG Anmeldung       | LF → NB   |
//! | 55015 | Ablehnung EOG Anmeldung         | LF → NB   |
//!
//! [`GpkeEogWorkflow`] covers both roles: the NB initiates the Zuordnung
//! (statutory fallback supply, §36/§38 EnWG) and the Grundversorger
//! responds. See [`eog`] for the full model.
//!
//! ### Beendigung der Zuordnung — routed to `gpke-beendigung-zuordnung`
//!
//! | PID   | Process name (AHB)                          | Direction |
//! |-------|---------------------------------------------|-----------|
//! | 55010 | Anfrage zur Beendigung der Zuordnung        | NB → LFA  |
//!
//! PID 55010 is the NB Abmeldeanfrage toward the LFA (BGM+E02 Abmeldungen,
//! UTILMD AHB Strom 2.1). The responses PIDs 55011 (Bestätigung) and 55012
//! (Ablehnung) are derived by [`GpkeBeendigungZuordnungWorkflow`]. See
//! [`beendigung_zuordnung`] for the full model.
//!
//! The 3 answerable inbound ANFRAGE PIDs (`UTILMD_ANFRAGE_PIDS`) share
//! [`GpkeSupplierChangeWorkflow`] (workflow name:
//! `"gpke-supplier-change"`). The `pruefidentifikator` stored in
//! [`wechselprozesse::InitiatedData`] lets read-models distinguish variants.
//! The derived ANTWORT PIDs (55002/55003, 55005/55006, 55078/55080) are recorded
//! in the `AntwortGesendet` event but are not routed as inbound messages — except
//! in an LF-role deployment, where all eight of `ANTWORT_PIDS_LF` route back to
//! [`GpkeLfAnmeldungWorkflow`].
//!
//! ### INVOIC-based billing processes (GPKE Netznutzungsabrechnung / MMM Strom)
//!
//! | PID   | Process name                             |
//! |-------|------------------------------------------|
//! | 31001 | Abschlagsrechnung (Netznutzung)              |
//! | 31002 | NN-Rechnung (Netznutzungsabrechnung)          |
//! | 31005 | MMM-Rechnung (Mehr-/Mindermengensaldo)        |
//! | 31006 | MMM-Rechnung (selbst ausgestellt)            |
//!
//! All 4 PIDs use [`GpkeAbrechnungWorkflow`] (workflow name:
//! `"gpke-abrechnung"`) — the shared INVOIC state machine from `mako-invoic`,
//! which this crate parameterises with the GPKE family. The
//! `pruefidentifikator` stored in `mako_invoic::InvoicData` lets read-models
//! distinguish variants.
//! PID 31003 (WiM-Rechnung) belongs to `mako-wim`. PID 31004 (Stornorechnung)
//! is the Sparte-neutral universal Storno (INVOIC AHB Kap. 3.1.2) — checked
//! generically by `invoicd`, not registered as a GPKE billing PID here.
//! PIDs 31007/31008 (Aggreg. MMM-Rechnung NB → MGV, Gas-only) belong to
//! `mako-gabi-gas` `gabi-gas-invoic` — MGV is a Gas-only market role.
//! PID 31009 (MSB-Rechnung, multi-domain: GPKE Teil 3 / WiM Strom Teil 1) is
//! registered by `mako-wim` (`wim-invoic`) to avoid double-registration;
//! see `crates/mako-wim/src/invoic.rs`.
//!
//! ## Architecture
//!
//! Each BDEW process **group** maps to a single parameterised workflow.
//! The PID value, stored in domain state, distinguishes process variants
//! within a group without requiring duplicate workflow implementations.
//!
//! This crate contains **only pure domain logic** — no I/O, no EDIFACT
//! parsing, no network calls. Parsing and validation of raw EDIFACT bytes
//! happen at the transport boundary (AS4 reception layer), **before**
//! constructing a domain command.
//!
//! ## Command construction example (UTILMD)
//!
//! ```rust,ignore
//! use edi_energy::{AnyMessage, EdiEnergyMessage, Platform};
//! use mako_gpke::wechselprozesse::{GpkeSupplierChangeWorkflow, SupplierChangeCommand};
//!
//! let msg    = Platform::with_all_profiles().parse(&raw_bytes)?;
//! let report = msg.validate()?;
//! let AnyMessage::Utilmd(u) = &msg else { anyhow::bail!("not UTILMD") };
//!
//! let cmd = SupplierChangeCommand::ReceiveUtilmd {
//!     pid:               msg.detect_pruefidentifikator()?,
//!     sender:            u.sender().and_then(|n| n.party_id.clone()).unwrap_or_default(),
//!     receiver:          u.receiver().and_then(|n| n.party_id.clone()).unwrap_or_default(),
//!     location_id:       u.transactions().first()
//!                         .and_then(|t| t.marktlokation()).unwrap_or_default(),
//!     document_date:     u.dtm().iter().find(|d| d.is_document_date())
//!                         .and_then(|d| d.value.clone()).unwrap_or_default(),
//!     message_ref:       msg.message_ref().to_owned(),
//!     validation_passed: report.is_valid(),
//!     validation_errors: report.errors().iter()
//!                         .map(|i| format!("{i}")).collect(),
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

pub mod abrechnung;
pub mod abrechnungsdaten;
pub mod allokationsliste;
pub mod anfrage_bestellung;
pub mod ankuendigung_zuordnung_lf;
pub mod antwortfrist;
pub mod beendigung_zuordnung;
pub mod berechnungsformel;
pub mod datenabruf;
pub mod datenabruf_msb;
pub mod eog;
pub mod generation_assignment;
pub mod geschaeftsdatenanfrage;
pub mod konfiguration;
pub mod konfiguration_aenderung;
pub mod kuendigung;
pub mod lf_abmeldung;
pub mod lf_anmeldung;
pub mod lf_antwort;
pub mod lf_stornierung;
pub mod messwerte;
pub mod nb_lieferende;
pub mod neuanlage;
mod outbound;
pub mod partin;
pub mod sperrung;
pub mod sperrung_lf;
pub mod sperrung_msb;
pub mod stammdatenaenderung;
pub mod stornierung;
pub mod utilts;
pub mod wechselprozesse;
pub mod zuordnungsmeldung;

pub use abrechnung::{
    ABRECHNUNG_WINDOW_LABEL, GPKE_COMDIS_ABLEHNUNG_PID, GPKE_INVOIC_PIDS, GPKE_REMADV_PIDS,
    GpkeAbrechnung, GpkeAbrechnungWorkflow, WORKFLOW_NAME as ABRECHNUNG_WORKFLOW_NAME,
};
pub use abrechnungsdaten::{
    ABRECHNUNGSDATEN_PIDS, AbrechnungsdatenCommand, AbrechnungsdatenData, AbrechnungsdatenEvent,
    AbrechnungsdatenState, BEARBEITUNGSSTAND_PID, BEARBEITUNGSSTAND_WINDOW_LABEL,
    GpkeAbrechnungsdatenWorkflow, WORKFLOW_NAME as ABRECHNUNGSDATEN_WORKFLOW_NAME,
};
pub use allokationsliste::{
    AllokationslisteCommand, AllokationslisteEvent, AllokationslisteState, AnforderungData,
    GpkeAllokationslisteWorkflow, MSCONS_RESPONSE_PIDS as ALLOKATIONSLISTE_MSCONS_PIDS,
    ORDERS_ANFRAGE_PIDS as ALLOKATIONSLISTE_ORDERS_PIDS,
    ORDRSP_ABLEHNUNG_PIDS as ALLOKATIONSLISTE_ORDRSP_PIDS,
    WORKFLOW_NAME as ALLOKATIONSLISTE_WORKFLOW_NAME,
};
pub use anfrage_bestellung::{
    ANFRAGE_PID as ANFRAGE_BESTELLUNG_PID, ANFRAGE_WINDOW_LABEL, AnfrageBestellungCommand,
    AnfrageBestellungEvent, AnfrageBestellungState, AnfrageData, GpkeAnfrageBestellungWorkflow,
    WORKFLOW_NAME as ANFRAGE_BESTELLUNG_WORKFLOW_NAME,
};
pub use ankuendigung_zuordnung_lf::{
    ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL, ANKUENDIGUNG_ZUORDNUNG_PIDS,
    AnkuendigungZuordnungLfCommand, AnkuendigungZuordnungLfData, AnkuendigungZuordnungLfEvent,
    AnkuendigungZuordnungLfState, GpkeAnkuendigungZuordnungLfWorkflow,
    WORKFLOW_NAME as ANKUENDIGUNG_ZUORDNUNG_LF_WORKFLOW_NAME,
};
pub use antwortfrist::{
    ANTWORT_OBLIGATIONS, AntwortObligation, FristShape, antwort_deadline, antwort_obligation,
};
pub use beendigung_zuordnung::{
    ANFRAGE_PID as BEENDIGUNG_ZUORDNUNG_ANFRAGE_PID,
    ANTWORT_PIDS as BEENDIGUNG_ZUORDNUNG_ANTWORT_PIDS, BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL,
    BEENDIGUNG_ZUORDNUNG_PIDS, BeendigungZuordnungCommand, BeendigungZuordnungData,
    BeendigungZuordnungEvent, BeendigungZuordnungState, GpkeBeendigungZuordnungWorkflow,
    NB_ANFRAGE_WINDOW_LABEL, WORKFLOW_NAME as BEENDIGUNG_ZUORDNUNG_WORKFLOW_NAME,
};
pub use datenabruf::{
    DatenabrufCommand, DatenabrufEvent, DatenabrufState, GpkeDatenabrufWorkflow,
    ORDERS_ANFRAGE_PIDS as DATENABRUF_ORDERS_PIDS, ORDRSP_ABLEHNUNG_PIDS as DATENABRUF_ORDRSP_PIDS,
    WORKFLOW_NAME as DATENABRUF_WORKFLOW_NAME,
};
pub use datenabruf_msb::{
    DatenabrufMsbCommand, DatenabrufMsbEvent, DatenabrufMsbState, GpkeDatenabrufMsbWorkflow,
    WORKFLOW_NAME as DATENABRUF_MSB_WORKFLOW_NAME, WerteAnfrage,
};
pub use eog::{
    EOG_ANMELDUNG_PID, EOG_ANTWORT_PIDS, EOG_PIDS, EOG_RESPONSE_WINDOW_LABEL, EogCommand, EogData,
    EogEvent, EogState, GpkeEogWorkflow, Versorgungsart, WORKFLOW_NAME as EOG_WORKFLOW_NAME,
    eog_antwort_due_at, eog_response_pid, nb_anfrage_key as eog_nb_anfrage_key,
    nb_vorgang_key as eog_nb_vorgang_key,
};
pub use geschaeftsdatenanfrage::{
    ABLEHNUNG_PID as GDA_ABLEHNUNG_PID, ANFRAGE_PID as GDA_ANFRAGE_PID,
    ANTWORT_PIDS as GDA_ANTWORT_PIDS, ANTWORT_WINDOW_LABEL as GDA_ANTWORT_WINDOW_LABEL, GDA_PIDS,
    GdaAnfrage, GdaCommand, GdaEvent, GdaState, GpkeGeschaeftsdatenanfrageWorkflow,
    WORKFLOW_NAME as GDA_WORKFLOW_NAME,
};
pub use konfiguration::{
    BeauftragungData, GpkeKonfigurationWorkflow, KonfigurationCommand, KonfigurationEvent,
    KonfigurationProjection, KonfigurationRecord, KonfigurationState, ORDERS_PIDS,
    WORKFLOW_NAME as KONFIGURATION_WORKFLOW_NAME,
};
pub use konfiguration_aenderung::{
    GpkeKonfigurationAenderungWorkflow, IFTSTA_PIDS as KONFIGURATION_AENDERUNG_IFTSTA_PIDS,
    KonfigurationAenderungCommand, KonfigurationAenderungEvent, KonfigurationAenderungState,
    ORDERS_ANFRAGE_PIDS as KONFIGURATION_AENDERUNG_ORDERS_PIDS,
    ORDRSP_PIDS as KONFIGURATION_AENDERUNG_ORDRSP_PIDS,
    WORKFLOW_NAME as KONFIGURATION_AENDERUNG_WORKFLOW_NAME,
};
pub use kuendigung::{
    GpkeKuendigungWorkflow, KuendigungCommand, KuendigungData, KuendigungEvent, KuendigungState,
};
pub use lf_abmeldung::{
    GpkeLfAbmeldungWorkflow, LF_ABMELDUNG_ANTWORT_WINDOW_LABEL, LF_ABMELDUNG_PIDS,
    LfAbmeldungCommand, LfAbmeldungData, LfAbmeldungEvent, LfAbmeldungState,
    WORKFLOW_NAME as LF_ABMELDUNG_WORKFLOW_NAME,
};
pub use lf_anmeldung::{
    ANFRAGE_PIDS_LF, ANTWORT_PIDS_LF, GpkeLfAnmeldungWorkflow, LfAnmeldungCommand, LfAnmeldungData,
    LfAnmeldungEvent, LfAnmeldungState, NB_RESPONSE_WINDOW_LABEL, NEUANLAGE_ANTWORT_PIDS_LF,
    NEUANLAGE_PIDS_LF, NeuanlageAnmeldung, WORKFLOW_NAME as LF_ANMELDUNG_WORKFLOW_NAME,
    utilmd_transaction_key,
};
pub use lf_antwort::{
    AntwortForm, AntwortMesslokation, DritterAntwort, LfAntwort, LfVorgangsdaten, ZugeordneterMsb,
    antwort_outbox,
};
pub use messwerte::{
    GpkeMesswerteLieferungWorkflow, MSCONS_PIDS, MesswerteLieferungCommand, MesswerteLieferungData,
    MesswerteLieferungEvent, MesswerteLieferungState, WORKFLOW_NAME as MESSWERTE_WORKFLOW_NAME,
};
pub use nb_lieferende::{
    Ankuendigung as NbLieferendeAnkuendigung, GpkeNbLieferendeWorkflow, NbLieferendeCommand,
    NbLieferendeData, NbLieferendeEvent, NbLieferendeState,
    WORKFLOW_NAME as NB_LIEFERENDE_WORKFLOW_NAME,
};
pub use neuanlage::{
    GpkeNeuanlageWorkflow, NEUANLAGE_ANTWORT_WINDOW_LABEL, NEUANLAGE_PIDS, NeuanlageCommand,
    NeuanlageData, NeuanlageEvent, NeuanlageState, NeuanlageTranche,
    WORKFLOW_NAME as NEUANLAGE_WORKFLOW_NAME,
};
pub use partin::{
    GpkePartinWorkflow, KommunikationsdatenCommand, KommunikationsdatenData,
    KommunikationsdatenEvent, KommunikationsdatenState, PARTIN_STROM_PIDS,
    WORKFLOW_NAME as PARTIN_WORKFLOW_NAME,
};
pub use sperrung::{
    GpkeSperrungWorkflow, MSB_ANTWORT_PIDS, ORDCHG_STORNIERUNG_PIDS, SPERRUNG_PIDS,
    SPERRUNG_WINDOW_LABEL, SperrungCommand, SperrungData, SperrungEvent, SperrungState,
    WORKFLOW_NAME as SPERRUNG_WORKFLOW_NAME,
};
pub use sperrung_lf::{
    ANTWORT_WINDOW_LABEL as SPERRUNG_LF_ANTWORT_WINDOW_LABEL, GpkeSperrungLfWorkflow,
    IFTSTA_SPERRUNG_PID, ORDRSP_SPERRUNG_PIDS, ORDRSP_STORNO_PIDS,
    SPERRUNG_ANFRAGE_PIDS as SPERRUNG_LF_ANFRAGE_PIDS, SperrungAuftragData, SperrungLfCommand,
    SperrungLfEvent, SperrungLfState, WORKFLOW_NAME as SPERRUNG_LF_WORKFLOW_NAME,
};
pub use sperrung_msb::{
    AnfrageSperrung, GpkeSperrungMsbWorkflow, SperrungMsbCommand, SperrungMsbEvent,
    SperrungMsbState, WORKFLOW_NAME as SPERRUNG_MSB_WORKFLOW_NAME,
};
pub use stammdatenaenderung::{
    GpkeStammdatenaenderungWorkflow, Qualitaet,
    RUECKMELDUNG_WINDOW_LABEL as STAMMDATEN_WINDOW_LABEL, STAMMDATEN_PAIRS, StammdatenCommand,
    StammdatenData, StammdatenEvent, StammdatenObjekt, StammdatenState,
    WORKFLOW_NAME as STAMMDATEN_WORKFLOW_NAME, is_aenderung_pid, is_rueckmeldung_pid, objekt_of,
    rueckmeldung_pid_for,
};
pub use stornierung::{
    GpkeStornierungCommand, GpkeStornierungData, GpkeStornierungEvent, GpkeStornierungState,
    GpkeStornierungWorkflow,
    STORNIERUNG_ANTWORT_WINDOW_LABEL as STORNIERUNG_GPKE_ANTWORT_WINDOW_LABEL,
    STORNIERUNG_PIDS as STORNIERUNG_GPKE_PIDS, StornoAblehnung,
    WORKFLOW_NAME as STORNIERUNG_GPKE_WORKFLOW_NAME,
};
pub use utilts::{
    GpkeUtiltsWorkflow, UTILTS_PIDS, UtiltsKonfigCommand, UtiltsKonfigData, UtiltsKonfigEvent,
    UtiltsKonfigState, WORKFLOW_NAME as UTILTS_WORKFLOW_NAME,
};
pub use wechselprozesse::{
    GPKE_PROCESS_RESPONSE_LABEL, GpkeSupplierChangeWorkflow, InitiatedData, InitiatedDetails,
    SupplierChangeCommand, SupplierChangeEvent, SupplierChangeProjection, SupplierChangeRecord,
    SupplierChangeState, UTILMD_ANFRAGE_PIDS, UTILMD_PIDS,
    WORKFLOW_NAME as SUPPLIER_CHANGE_WORKFLOW_NAME,
};
pub use zuordnungsmeldung::{
    AUFHEBUNG_PID, BEENDIGUNG_PID, GpkeZuordnungsmeldungWorkflow, INFORMATION_PID,
    WORKFLOW_NAME as ZUORDNUNGSMELDUNG_WORKFLOW_NAME, ZUORDNUNGSMELDUNG_PIDS, Zuordnungsmeldung,
    ZuordnungsmeldungCommand, ZuordnungsmeldungEvent, ZuordnungsmeldungState,
};

// ── EngineModule ──────────────────────────────────────────────────────────────

/// Engine module for the GPKE process family.
///
/// Registers all GPKE Prüfidentifikator values:
/// - PIDs 55001–55002, 55016 (inbound ANFRAGE, UTILMD) → `"gpke-supplier-change"`
/// - PIDs 55022, 55023, 55024 (Stornierung Anfrage + Antwort, UTILMD) → `"gpke-stornierung"`;
///   for an LF role 55023/55024 → `"gpke-lf-anmeldung"`, the Anfrage its 55022 withdraws
/// - PIDs 55600, 55601 (Neuanlage ANFRAGE, UTILMD) → `"gpke-neuanlage"`
/// - PID 55007 (NB-seitiges Lieferende, UTILMD) → `"gpke-lf-abmeldung"`; its
///   answers 55008/55009 (NB role) → `"gpke-nb-lieferende"`
/// - PID 55607 (Ankündigung Zuordnung LF, UTILMD) → `"gpke-ankuendigung-zuordnung-lf"`
/// - PIDs 17115/17117 (Sperrauftrag/Entsperrauftrag, ORDERS) → `"gpke-sperrung"`;
///   the Anfrage Sperrung 17116 (MSB role) → `"gpke-sperrung-msb"`
/// - **PID 55555** (Anfrage Daten der individuellen Bestellung, UTILMD) → `"gpke-anfrage-bestellung"`
/// - PIDs 31001, 31002, 31005, 31006 (billing, INVOIC) → `"gpke-abrechnung"`
///   _(31003 → `mako-wim`; 31004 = Sparte-neutral universal Storno, checked by `invoicd`)_
/// - PID 17132 (Geschäftsdatenanfrage, ORDERS), its UTILMD answers 55035/55095/55060
///   and the ORDRSP 19101 → `"gpke-geschaeftsdatenanfrage"`
/// - The GPKE Teil 3 ORDERS each role receives — the MSB 17118, 17121, 17123,
///   17128–17131 and the Einrichtung 17134/17135, the NB 17120, 17122, 17123,
///   17133, the LF 17122 — and their ORDRSP/IFTSTA answers →
///   `"gpke-konfiguration-aenderung"`
///
/// **Not routed:** ORDRSP 19001/19002 answer the WiM Geräteübernahme (ORDRSP
/// AHB 1.1b Kap. 4.9), not the NB's Einrichtung 17134, which no ORDRSP answers
/// (GPKE Teil 3 Kap. 1.3.7.2); `mako-wim` routes them.
///
/// **Not registered (outbound-only):**
/// - PIDs 55002/55003, 55005/55006, 55017, 55018 are outbound ANTWORT messages derived by
///   `GpkeSupplierChangeWorkflow::handle`. They are never routed as inbound.
///
/// PID 55007 (NB-seitiges Lieferende) is answered by `GpkeLfAbmeldungWorkflow`;
/// the answers 55008/55009 resume `GpkeNbLieferendeWorkflow`.
/// PIDs 55013–55015 (Ersatz-/Grundversorgung) are handled by `GpkeEogWorkflow`.
/// PIDs 55010–55012 (Anfrage zur Beendigung der Zuordnung — NB Abmeldeanfrage an
/// den LFA) are handled by `GpkeBeendigungZuordnungWorkflow`.
///
/// [`DeploymentRoles`]: mako_engine::marktrolle::DeploymentRoles
/// [`Marktrolle::Nb`]: mako_engine::marktrolle::Marktrolle::Nb
///
/// Use with [`mako_engine::builder::EngineBuilder::register`]:
///
/// ```rust,ignore
/// use mako_gpke::GpkeModule;
/// use mako_engine::builder::EngineBuilder;
/// use mako_engine::marktrolle::DeploymentRoles;
///
/// let ctx = EngineBuilder::new()
///     .with_event_store(store)
///     .with_deployment_roles(DeploymentRoles::nb())
///     .register(Box::new(GpkeModule))
///     .build();
/// ```
pub struct GpkeModule;

/// The GPKE workflows a deployment holding no LF, NB or MSB Strom role is
/// party to: the LF Gas's copy of the Ablehnung der Allokationsliste 19110
/// (ORDRSP AHB 1.1b Kap. 4.2), and the Kommunikationsdaten a BKV receives
/// ([`partin::BKV_EMPFANG_PIDS`]).
pub struct GpkeReplies {
    /// A Lieferant Gas is deployed.
    pub gas_supplier: bool,
    /// A Bilanzkreisverantwortlicher Strom is deployed.
    pub bkv: bool,
}

impl mako_engine::builder::EngineModule for GpkeReplies {
    fn name(&self) -> &'static str {
        "gpke"
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        if self.gas_supplier {
            router.register(19_110, allokationsliste::WORKFLOW_NAME);
        }
        if self.bkv {
            for &pid in partin::BKV_EMPFANG_PIDS {
                router.register(pid, partin::WORKFLOW_NAME);
            }
        }
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        let mut drivers = Vec::new();
        if self.gas_supplier {
            drivers.push(mako_engine::driver::WorkflowDriver::of::<
                allokationsliste::GpkeAllokationslisteWorkflow,
            >(allokationsliste::WORKFLOW_NAME));
        }
        if self.bkv {
            drivers.push(mako_engine::driver::WorkflowDriver::of::<
                partin::GpkePartinWorkflow,
            >(partin::WORKFLOW_NAME));
        }
        drivers
    }
}

impl mako_engine::builder::EngineModule for GpkeModule {
    fn name(&self) -> &'static str {
        "gpke"
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        use mako_engine::driver::WorkflowDriver;
        // Each workflow by type, under its module's own name constant.
        vec![
            WorkflowDriver::of::<wechselprozesse::GpkeSupplierChangeWorkflow>(
                wechselprozesse::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<eog::GpkeEogWorkflow>(eog::WORKFLOW_NAME),
            WorkflowDriver::of::<kuendigung::GpkeKuendigungWorkflow>(kuendigung::WORKFLOW_NAME),
            WorkflowDriver::of::<beendigung_zuordnung::GpkeBeendigungZuordnungWorkflow>(
                beendigung_zuordnung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<stammdatenaenderung::GpkeStammdatenaenderungWorkflow>(
                stammdatenaenderung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<berechnungsformel::GpkeBerechnungsformelWorkflow>(
                berechnungsformel::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<lf_anmeldung::GpkeLfAnmeldungWorkflow>(
                lf_anmeldung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<sperrung::GpkeSperrungWorkflow>(sperrung::WORKFLOW_NAME),
            WorkflowDriver::of::<sperrung_lf::GpkeSperrungLfWorkflow>(sperrung_lf::WORKFLOW_NAME),
            WorkflowDriver::of::<anfrage_bestellung::GpkeAnfrageBestellungWorkflow>(
                anfrage_bestellung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<abrechnung::GpkeAbrechnungWorkflow>(abrechnung::WORKFLOW_NAME),
            WorkflowDriver::of::<konfiguration::GpkeKonfigurationWorkflow>(
                konfiguration::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<neuanlage::GpkeNeuanlageWorkflow>(neuanlage::WORKFLOW_NAME),
            WorkflowDriver::of::<lf_abmeldung::GpkeLfAbmeldungWorkflow>(
                lf_abmeldung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<nb_lieferende::GpkeNbLieferendeWorkflow>(
                nb_lieferende::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<generation_assignment::WorkflowNb>(
                generation_assignment::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<ankuendigung_zuordnung_lf::GpkeAnkuendigungZuordnungLfWorkflow>(
                ankuendigung_zuordnung_lf::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<stornierung::GpkeStornierungWorkflow>(stornierung::WORKFLOW_NAME),
            WorkflowDriver::of::<messwerte::GpkeMesswerteLieferungWorkflow>(
                messwerte::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<partin::GpkePartinWorkflow>(partin::WORKFLOW_NAME),
            WorkflowDriver::of::<utilts::GpkeUtiltsWorkflow>(utilts::WORKFLOW_NAME),
            WorkflowDriver::of::<konfiguration_aenderung::GpkeKonfigurationAenderungWorkflow>(
                konfiguration_aenderung::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<datenabruf::GpkeDatenabrufWorkflow>(datenabruf::WORKFLOW_NAME),
            WorkflowDriver::of::<datenabruf_msb::GpkeDatenabrufMsbWorkflow>(
                datenabruf_msb::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<sperrung_msb::GpkeSperrungMsbWorkflow>(
                sperrung_msb::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<geschaeftsdatenanfrage::GpkeGeschaeftsdatenanfrageWorkflow>(
                geschaeftsdatenanfrage::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<allokationsliste::GpkeAllokationslisteWorkflow>(
                allokationsliste::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<abrechnungsdaten::GpkeAbrechnungsdatenWorkflow>(
                abrechnungsdaten::WORKFLOW_NAME,
            ),
            WorkflowDriver::of::<zuordnungsmeldung::GpkeZuordnungsmeldungWorkflow>(
                zuordnungsmeldung::WORKFLOW_NAME,
            ),
        ]
    }

    fn register_pids_with_roles(
        &self,
        router: &mut mako_engine::pid_router::PidRouter,
        roles: &mako_engine::marktrolle::DeploymentRoles,
    ) {
        use mako_engine::marktrolle::Marktrolle;

        // ── MSB side ─────────────────────────────────────────────────────────
        //
        // The ORDERS a Messstellenbetreiber Strom receives and owes an answer
        // to: the Anfrage Sperrung 17116 (NB an MSB, ORDERS AHB 1.1b Kap. 4.3)
        // and the Anfrage / Anforderung / Reklamation von Werten 17102 / 17004
        // / 17113 (an MSB, Kap. 4.1.2.2 / 4.13 / 4.8). Registered for a MSB
        // role only, each under its own workflow, so a deployment that is NB or
        // LF as well never meets its own outbound copy on one key.
        if roles.contains(Marktrolle::Msb)
            || roles.contains(Marktrolle::Nmsb)
            || roles.contains(Marktrolle::Amsb)
        {
            // The NB answers the MSB's 17132 with 55060 or 19101 (PID overview 4.0, pp. 55–56).
            router.register(55_060, geschaeftsdatenanfrage::WORKFLOW_NAME);
            router.register(
                geschaeftsdatenanfrage::ABLEHNUNG_PID.as_u32(),
                geschaeftsdatenanfrage::WORKFLOW_NAME,
            );
            for pid in [sperrung_msb::ANFRAGE_PID, sperrung_msb::CANCELLATION_PID] {
                router.register(pid, sperrung_msb::WORKFLOW_NAME);
                router.register_with_sparte(
                    pid,
                    mako_engine::types::Sparte::Strom,
                    sperrung_msb::WORKFLOW_NAME.to_owned(),
                );
            }
            for &pid in datenabruf_msb::ORDERS_PIDS {
                router.register(pid, datenabruf_msb::WORKFLOW_NAME);
            }
            // GPKE Teil 3: the ORDERS a MSB receives from the NB or the LF, or
            // as the weiterer MSB from the MSB, and the weiterer MSB's answers
            // to the ORDERS it sent (Anwendungsübersicht 4.0 lfd. Nr.
            // 22540–23160). Both sides run `gpke-konfiguration-aenderung`,
            // keyed apart.
            for &pid in konfiguration_aenderung::ORDERS_EMPFANG_MSB_PIDS {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
            for &pid in konfiguration_aenderung::ORDRSP_EMPFANG_MSB_PIDS {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
            // The MSB also receives 19123 on its definition complaint and 21043 on its configuration order.
            for pid in [19_123, 21_043] {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
            // The Einrichtung der Konfigurationen 17134 (NB an MSB) / 17135
            // (MSB an MSB), ORDERS AHB 1.1b Kap. 4.17 — received on the same
            // workflow's receiving side.
            for &pid in konfiguration_aenderung::ORDERS_EINRICHTUNG_PIDS {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
        }

        // ORDERS/ORDRSP AHB 1.1b ch. 4.8 and MSCONS AHB 3.2 ch. 6.1/7.1.
        if roles.contains(Marktrolle::Msb)
            || roles.contains(Marktrolle::Nmsb)
            || roles.contains(Marktrolle::Amsb)
        {
            router.register(19114, datenabruf::WORKFLOW_NAME);
            for pid in [13017, 13018, 13019] {
                router.register(pid, messwerte::WORKFLOW_NAME);
            }
        }
        if roles.contains(Marktrolle::Uenb) {
            router.register(19114, datenabruf::WORKFLOW_NAME);
            router.register(13025, messwerte::WORKFLOW_NAME);
        }

        // Everything below is the LF's and the NB's. A deployment that is only
        // a MSB registers none of it, so a GPKE message misaddressed to it is
        // refused as an unknown PID instead of being answered in a role it does
        // not hold.
        if !(roles.contains(Marktrolle::Nb) || roles.contains(Marktrolle::Lf)) {
            return;
        }

        // UTILMD inbound ANFRAGE PIDs — routed to gpke-supplier-change.
        // Only inbound request PIDs are registered. The outbound ANTWORT PIDs
        // (55002/55003, 55005/55006, 55017, 55018) are derived internally and never routed as inbound.
        for &pid in UTILMD_PIDS {
            router.register(pid, "gpke-supplier-change");
        }

        // PIDs 55600/55601 (Neuanlage neue Marktlokation) — BK6-24-174 Anlage 1b.
        for &pid in NEUANLAGE_PIDS {
            router.register(pid, "gpke-neuanlage");
        }

        // PID 55007 (NB-seitiges Lieferende, NB→LF) — GPKE Teil 2 Kap. 2.5.
        // LF-role makod receives PID 55007 and responds with 55008/55009.
        for &pid in LF_ABMELDUNG_PIDS {
            router.register(pid, "gpke-lf-abmeldung");
        }
        // PIDs 55008/55009 — the LF's answer to the NB's own 55007 (GPKE Teil 2
        // Kap. 2.5.2.2 Nr. 2). Only the NB sends a 55007, so only the NB takes
        // the answer back.
        if roles.contains(Marktrolle::Nb) {
            for pid in [
                mako_fristen::antwort::GENERATION_ASSIGNMENT_CONFIRMATION_PID,
                mako_fristen::antwort::GENERATION_ASSIGNMENT_REFUSAL_PID,
            ] {
                router.register(pid, generation_assignment::WORKFLOW_NAME);
            }
            for &pid in nb_lieferende::ANTWORT_PIDS {
                router.register(pid, nb_lieferende::WORKFLOW_NAME);
            }
        }

        // PIDs 55036/55037/55038 (Zuordnungs-Meldungen, NB→LFN/LFA/LFZ) — GPKE
        // Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 2 / 10 / 13. One-way: the NB sends
        // them by command, and a supplier-role deployment records the inbound
        // ones. Registering them is what stops an inbound Meldung from being
        // dead-lettered as `MessageStatus::UnknownPid` — there is no
        // Antwortnachricht for the counterparty to miss instead.
        for &pid in zuordnungsmeldung::ZUORDNUNGSMELDUNG_PIDS {
            router.register(pid, zuordnungsmeldung::WORKFLOW_NAME);
        }

        // PID 55010 (Anfrage zur Beendigung der Zuordnung, NB→LFA) — GPKE Teil 2.
        // LFA-role makod receives 55010 and responds with 55011/55012.
        for &pid in beendigung_zuordnung::BEENDIGUNG_ZUORDNUNG_PIDS {
            router.register(pid, beendigung_zuordnung::WORKFLOW_NAME);
        }

        // PID 55016 (Kündigung, LFN→LFA) — GPKE Teil 2 Kap. 1.2, EBD `E_0614`.
        // Its own workflow rather than a `gpke-supplier-change` variant: both
        // are keyed by Marktlokation, and an integrated NB+LF deployment runs
        // the NB's Anmeldung on the same MaLo.
        for &pid in kuendigung::KUENDIGUNG_PIDS {
            router.register(pid, kuendigung::WORKFLOW_NAME);
        }

        // PIDs 55013–55015 (Ersatz-/Grundversorgung, §36/§38 EnWG) — gpke-eog.
        // 55013 spawns the LF/GV responder role; 55014/55015 resume the
        // NB initiator role (correlated by MaLo).
        for &pid in EOG_PIDS {
            router.register(pid, eog::WORKFLOW_NAME);
        }

        // GPKE Teil 4 Stammdatenänderung (55615–55694, 55109/55110). Both the
        // Änderung PIDs (inbound change → apply + Rückmeldung) and the
        // Rückmeldung PIDs (resume a change we initiated) route here.
        // 55557/55559 (MSB-Abrechnungsdaten der MaLo) belong here too — they
        // are „Stammdatenänderung vom MSB (verantwortlich) ausgehend"
        // Prozessschritte 1/2. The NB sends 21047 from the addressed clearing transaction.
        for &(aenderung_pid, rueckmeldung_pid, _) in stammdatenaenderung::STAMMDATEN_PAIRS {
            router.register(aenderung_pid, stammdatenaenderung::WORKFLOW_NAME);
            if stammdatenaenderung::is_rueckmeldung_pid(rueckmeldung_pid) {
                router.register(rueckmeldung_pid, stammdatenaenderung::WORKFLOW_NAME);
            }
        }

        // PIDs 55156/55220/55673 (Rückmeldung/Bestellung Abrechnungsdaten, LF → NB)
        // — GPKE Teil 2 Kap. 3.1. The NB answers with IFTSTA 21047 by the 2. WT
        // nach dem ÜT.
        for &pid in ABRECHNUNGSDATEN_PIDS {
            router.register(pid, abrechnungsdaten::WORKFLOW_NAME);
        }

        // PID 55607 (Ankündigung Zuordnung LF, NB→LF) — GPKE Teil 2 Kap. 2.4.2,
        // Herstellung einer 100% LF-Zuordnung zu einer erzeugenden Marktlokation.
        // LF-role makod receives PID 55607 and responds with 55608/55609.
        for &pid in ANKUENDIGUNG_ZUORDNUNG_PIDS {
            router.register(pid, ankuendigung_zuordnung_lf::WORKFLOW_NAME);
        }

        // ORDERS PIDs 17115/17116/17117 (Sperrung/Entsperrung) — NB-role workflow.
        // Per BDEW PID overview: "AWH Sperrprozesse" applies to both Strom and Gas.
        // Direction: LF → NB (17115 Sperrauftrag, 17117 Entsperrauftrag);
        //            NB → MSB (17116 Anfrage Sperrung).
        //
        // Every Sperrung PID is also registered Sparte-qualified: GeLi Gas
        // carries the same ORDERS/ORDRSP/ORDCHG PIDs, and the Sparte-agnostic
        // table is last-wins, so a Strom+Gas deployment would hand every
        // Sperrung of both Sparten to whichever module registered second. The
        // recipient MP-ID (UNB DE 0010) names the Sparte (Allgemeine Festlegungen Kap. 2.13).
        let sperrung_pid = |router: &mut mako_engine::pid_router::PidRouter, pid, wf: &str| {
            router.register(pid, wf);
            router.register_with_sparte(pid, mako_engine::types::Sparte::Strom, wf.to_owned());
        };
        for &pid in SPERRUNG_PIDS {
            sperrung_pid(router, pid, sperrung::WORKFLOW_NAME);
        }

        // ORDCHG 39000 cancels the supplier’s original order at the NB.
        for &pid in ORDCHG_STORNIERUNG_PIDS {
            sperrung_pid(router, pid, sperrung::WORKFLOW_NAME);
        }

        // ORDRSP 19118/19119 (MSB → NB: MSB's response to Anfrage Sperrung 17116).
        // Only relevant when running in NB role (NB sends Anfrage to MSB and waits).
        for &pid in MSB_ANTWORT_PIDS {
            sperrung_pid(router, pid, sperrung::WORKFLOW_NAME);
        }

        // ORDRSP 19116/19117/19128/19129 (NB → LF: NB's response to Sperrauftrag/Stornierung).
        // Registered for the LF-role `gpke-sperrung-lf` workflow so LF receives NB's answer.
        for &pid in ORDRSP_SPERRUNG_PIDS {
            sperrung_pid(router, pid, sperrung_lf::WORKFLOW_NAME);
        }
        for &pid in ORDRSP_STORNO_PIDS {
            sperrung_pid(router, pid, sperrung_lf::WORKFLOW_NAME);
        }

        // IFTSTA 21039 (Auftragsstatus Sperren, NB → LF).
        // LF receives the execution status from NB after the Sperrung is carried out.
        sperrung_pid(
            router,
            IFTSTA_SPERRUNG_PID.as_u32(),
            sperrung_lf::WORKFLOW_NAME,
        );

        // INVOIC-based: all 6 billing PIDs use `GpkeAbrechnungWorkflow`.
        for &pid in GPKE_INVOIC_PIDS {
            router.register(pid, "gpke-abrechnung");
        }

        // REMADV 33001–33004 — inbound payment advice from payer to invoicer.
        //
        // After the NB/MSB sends an INVOIC (billing invoice), the payer (LF/NB)
        // sends back a REMADV to confirm or dispute the payment. These PIDs must
        // be routed to `gpke-abrechnung` so the `ReceiveRemadv` command can
        // correlate the REMADV with the correct INVOIC process stream.
        //
        // Without this registration, all inbound REMADV messages are silently
        // dead-lettered by the AS4 ingest layer (MessageStatus::UnknownPid),
        // breaking the billing cycle entirely.
        //
        // Source: REMADV AHB 1.0, GPKE Teil 2/Teil 3, BK6-24-174.
        for &pid in GPKE_REMADV_PIDS {
            router.register(pid, "gpke-abrechnung");
        }

        // An addressed invoice selects its payer workflow (COMDIS AHB 1.0h ch. 9, p. 6).
        router.register(GPKE_COMDIS_ABLEHNUNG_PID.as_u32(), "gpke-abrechnung");
        router.register_with_sparte(
            GPKE_COMDIS_ABLEHNUNG_PID.as_u32(),
            mako_engine::types::Sparte::Strom,
            "gpke-abrechnung",
        );

        // LF-side Anmeldung: inbound NB/LFA response PIDs (55002/55003, 55005/55006, 55017, 55018, 55078, 55080).
        // Registered so the AS4 inbound layer can route them by conversation ID
        // to the correct GpkeLfAnmeldungWorkflow instance (makod acting as LF).
        // 55078 = Bestätigung Anmeldung erz. MaLo (NB → LFN)
        // 55080 = Ablehnung Anmeldung erz. MaLo  (NB → LFN); PID 55079 unassigned
        for &pid in ANTWORT_PIDS_LF {
            router.register(pid, lf_anmeldung::WORKFLOW_NAME);
        }
        // The NB's answers to the LF's Anmeldung neue Marktlokation (55602–
        // 55605, NB → LF; UTILMD AHB Strom 2.2 Kap. 8.4, 8.5). The NB sends
        // them and never receives them, so they route to the LF's process.
        for &pid in NEUANLAGE_ANTWORT_PIDS_LF {
            router.register(pid, lf_anmeldung::WORKFLOW_NAME);
        }

        // MSCONS data delivery PIDs (NB/MSB → LF, GPKE Teil 2/4, WiM Strom Teil 2).
        //
        // These are inbound MSCONS messages containing metered energy data that the
        // NB or MSB sends to the LF. Essential for LF billing reconciliation.
        // Registered unconditionally (both LF and NB deployments receive MSCONS).
        for &pid in messwerte::MSCONS_PIDS {
            router.register(pid, messwerte::WORKFLOW_NAME);
        }

        // PARTIN Kommunikationsdaten Strom (GPKE Teil 4).
        //
        // PIDs 37000–37006 exchange Strom market participant communication data
        // (AS4 endpoints, GLNs, contact details) between LF, NB, MSB, and ÜNB.
        // Gas PARTIN (PIDs 37008–37014) is handled by mako-geli-gas (geli-gas-partin).
        for &pid in partin::PARTIN_STROM_PIDS {
            router.register(pid, partin::WORKFLOW_NAME);
        }

        // UTILTS Konfigurationsdaten (GPKE Teil 3, WiM Strom/Gas Teil 2).
        //
        // UTILTS messages convey metering configuration definitions
        // (Zählzeit-, Schaltzeit-, Leistungskurvendefinitionen) from NB/MSB to LF.
        for &pid in utilts::UTILTS_PIDS {
            router.register(pid, utilts::WORKFLOW_NAME);
        }
        // The MSB's Antwort auf Berechnungsformel resumes the NB's own 25001
        // by the Vorgangsnummer it names in RFF+TN (WiM Strom Teil 2 Kap. 2.3).
        router.register(
            berechnungsformel::ANTWORT_PID,
            berechnungsformel::WORKFLOW_NAME,
        );

        // GPKE Stornierung PIDs 55022/55023/55024 (Anfrage + Antwort).
        // The receiver of a 55022 answers it with 55023/55024.
        for &pid in stornierung::STORNIERUNG_PIDS {
            router.register(pid, stornierung::WORKFLOW_NAME);
        }

        // The Lieferant that sent a 55022 on its own Anfrage receives the
        // 55023 / 55024 „zurück an den Absender" (UTILMD AHB Strom 2.2
        // Kap. 9.6) on that Anfrage's process.
        if roles.contains(Marktrolle::Lf) {
            for &pid in lf_stornierung::ANTWORT_PIDS_LF {
                router.register(pid, lf_anmeldung::WORKFLOW_NAME);
            }
        }

        // PID 55555 — Anfrage Daten der individuellen Bestellung (GPKE Teil 4).
        // LFN queries NB for data about a specific order. NB must respond
        // inside the window `mako_fristen::antwort` resolves (BK6-24-174).
        router.register(
            anfrage_bestellung::ANFRAGE_PID.as_u32(),
            anfrage_bestellung::WORKFLOW_NAME,
        );

        // GPKE Teil 3 Konfigurationsänderung — both sides on
        // `gpke-konfiguration-aenderung`, keyed apart. The NB receives
        // 17120/17122/17123/17133, the LF 17122 (Anwendungsübersicht 4.0 lfd.
        // Nr. 22180–22430, 21320); each sends the others and receives the
        // ORDRSP 19120–19133 and IFTSTA 21043/21044 that answer them.
        if roles.contains(Marktrolle::Nb) {
            for &pid in konfiguration_aenderung::ORDERS_EMPFANG_NB_PIDS {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
        }
        if roles.contains(Marktrolle::Lf) {
            for &pid in konfiguration_aenderung::ORDERS_EMPFANG_LF_PIDS {
                router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
            }
        }
        for &pid in konfiguration_aenderung::ORDRSP_PIDS {
            router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
        }
        for &pid in konfiguration_aenderung::IFTSTA_PIDS {
            router.register(pid, konfiguration_aenderung::WORKFLOW_NAME);
        }

        // GPKE Datenabruf — the requesting side. Its ORDERS 17004/17102/17113
        // go out to the MSB; only the ORDRSP Ablehnungen 19007/19102/19114 come
        // back (the values arrive on MSCONS). The MSB that receives the ORDERS
        // runs `gpke-datenabruf-msb`, registered above.
        for &pid in datenabruf::ORDRSP_ABLEHNUNG_PIDS {
            router.register(pid, datenabruf::WORKFLOW_NAME);
        }
        router.register_with_sparte(
            19102,
            mako_engine::types::Sparte::Strom,
            datenabruf::WORKFLOW_NAME,
        );

        // ORDERS AHB 1.1b ch. 4.1.1.1, pp. 8–9; UTILMD AHB Strom 2.2 ch. 9.5, p. 599.
        if roles.contains(Marktrolle::Nb) {
            router.register(
                geschaeftsdatenanfrage::ANFRAGE_PID.as_u32(),
                geschaeftsdatenanfrage::WORKFLOW_NAME,
            );
        }
        if roles.contains(Marktrolle::Lf) {
            for pid in [
                55_035,
                55_095,
                geschaeftsdatenanfrage::ABLEHNUNG_PID.as_u32(),
            ] {
                router.register(pid, geschaeftsdatenanfrage::WORKFLOW_NAME);
            }
        }

        // GPKE Allokationsliste — LF requests allocation lists (MMM Strom/Gas).
        //
        // The LF requests 17110 from the GNB. The NB requests 17114 from the ÜNB.
        // Positive response comes via MSCONS (13013/13014) — MMM Strom/Gas PIDs,
        // NOT GeLi Gas. Routed here per the BDEW/VKU/bne/GEODE AWH „Prozesse
        // Mehr-/Mindermengen Strom Gas" V2.1 (18.03.2025); the MMM processes
        // sit in an Anwendungshilfe, not in a BNetzA Festlegung. An inbound
        // 17110 reaches the GNB, whose receiver is `mako-gabi-gas`
        // `gabi-gas-mmma`; it is not registered here.
        for &pid in allokationsliste::ORDERS_ANFRAGE_PIDS
            .iter()
            .filter(|&&p| p != allokationsliste::ORDERS_ANFRAGE_GAS_PID)
        {
            router.register(pid, allokationsliste::WORKFLOW_NAME);
        }
        for &pid in allokationsliste::ORDRSP_ABLEHNUNG_PIDS {
            router.register(pid, allokationsliste::WORKFLOW_NAME);
        }
        for &pid in allokationsliste::MSCONS_RESPONSE_PIDS {
            router.register(pid, allokationsliste::WORKFLOW_NAME);
        }

        // IFTSTA Konfigurationsbestellungsantworten (21043, 21044) are registered above
        // under gpke-konfiguration-aenderung.
        // PID 21042 (WiM / Umsetzungsstatus, "Bestellung (WiM)", MSB → ESA;
        // IFTSTA AHB 2.0g Kap. 6.10) is a WiM Strom Teil 2 message routed by
        // mako-wim (esa-wertebestellung), not GPKE.
    }

    fn profile_requirements(&self) -> &'static [mako_engine::profile::ProfileRequirement] {
        use mako_engine::profile::ProfileRequirement;
        &[
            ProfileRequirement {
                message_type: "UTILMD",
                label: "UTILMD Strom (GPKE Lieferantenwechsel)",
            },
            ProfileRequirement {
                message_type: "INVOIC",
                label: "INVOIC Abrechnung (GPKE)",
            },
            ProfileRequirement {
                message_type: "REMADV",
                label: "REMADV Zahlungsavis (GPKE 33001–33004)",
            },
            ProfileRequirement {
                message_type: "COMDIS",
                label: "COMDIS Ablehnung REMADV (GPKE 29001)",
            },
            ProfileRequirement {
                message_type: "IFTSTA",
                label: "IFTSTA Auftragsstatus Sperren (21039)",
            },
            ProfileRequirement {
                message_type: "ORDRSP",
                label: "ORDRSP Sperrung (19116/19117/19118/19119/19128/19129)",
            },
            ProfileRequirement {
                message_type: "ORDCHG",
                label: "ORDCHG Stornierung Sperrauftrag (39000/39001)",
            },
            ProfileRequirement {
                message_type: "MSCONS",
                label: "MSCONS Messdatenlieferung NB/MSB → LF (13015–13027)",
            },
            ProfileRequirement {
                message_type: "PARTIN",
                label: "PARTIN Kommunikationsdaten Strom (37000–37006)",
            },
            ProfileRequirement {
                message_type: "UTILTS",
                label: "UTILTS Konfigurationsdaten GPKE Teil 3 (25001, 25004–25009) + Antwort auf Berechnungsformel (25010)",
            },
            ProfileRequirement {
                message_type: "ORDERS",
                label: "ORDERS Konfigurationsänderung/Datenabruf/Allokationsliste (17102–17133)",
            },
            ProfileRequirement {
                message_type: "IFTSTA",
                label: "IFTSTA Konfiguration (21043, 21044)",
            },
        ]
    }

    fn configure(&self) -> Result<(), String> {
        // Verify that all static PID slices are non-empty.  An empty slice
        // would mean the module registers no routes, which is always a bug
        // (e.g. an accidental empty const, a codegen regression, or a stale
        // feature flag).  Discovered at startup rather than on first inbound
        // message.
        let named: &[(&str, &[u32])] = &[
            ("UTILMD_PIDS", UTILMD_PIDS),
            ("SPERRUNG_PIDS", SPERRUNG_PIDS),
            ("ORDCHG_STORNIERUNG_PIDS", ORDCHG_STORNIERUNG_PIDS),
            ("ORDRSP_SPERRUNG_PIDS", ORDRSP_SPERRUNG_PIDS),
            ("ORDRSP_STORNO_PIDS", ORDRSP_STORNO_PIDS),
            ("MSB_ANTWORT_PIDS", MSB_ANTWORT_PIDS),
            ("GPKE_INVOIC_PIDS", GPKE_INVOIC_PIDS),
            ("GPKE_REMADV_PIDS", GPKE_REMADV_PIDS),
            ("ANTWORT_PIDS_LF", ANTWORT_PIDS_LF),
            ("NEUANLAGE_ANTWORT_PIDS_LF", NEUANLAGE_ANTWORT_PIDS_LF),
            ("NEUANLAGE_PIDS", NEUANLAGE_PIDS),
            ("LF_ABMELDUNG_PIDS", LF_ABMELDUNG_PIDS),
            ("BEENDIGUNG_ZUORDNUNG_PIDS", BEENDIGUNG_ZUORDNUNG_PIDS),
            (
                "stornierung::STORNIERUNG_PIDS",
                stornierung::STORNIERUNG_PIDS,
            ),
            ("messwerte::MSCONS_PIDS", messwerte::MSCONS_PIDS),
            ("partin::PARTIN_STROM_PIDS", partin::PARTIN_STROM_PIDS),
            ("utilts::UTILTS_PIDS", utilts::UTILTS_PIDS),
            (
                "konfiguration_aenderung::ORDERS_ANFRAGE_PIDS",
                konfiguration_aenderung::ORDERS_ANFRAGE_PIDS,
            ),
            (
                "konfiguration_aenderung::ORDRSP_PIDS",
                konfiguration_aenderung::ORDRSP_PIDS,
            ),
            (
                "datenabruf::ORDERS_ANFRAGE_PIDS",
                datenabruf::ORDERS_ANFRAGE_PIDS,
            ),
            (
                "datenabruf::ORDRSP_ABLEHNUNG_PIDS",
                datenabruf::ORDRSP_ABLEHNUNG_PIDS,
            ),
            (
                "allokationsliste::ORDERS_ANFRAGE_PIDS",
                allokationsliste::ORDERS_ANFRAGE_PIDS,
            ),
            (
                "allokationsliste::ORDRSP_ABLEHNUNG_PIDS",
                allokationsliste::ORDRSP_ABLEHNUNG_PIDS,
            ),
            (
                "allokationsliste::MSCONS_RESPONSE_PIDS",
                allokationsliste::MSCONS_RESPONSE_PIDS,
            ),
            (
                "konfiguration_aenderung::IFTSTA_PIDS",
                konfiguration_aenderung::IFTSTA_PIDS,
            ),
        ];
        for (name, pids) in named {
            if pids.is_empty() {
                return Err(format!(
                    "gpke: PID slice '{name}' is empty — \
                     at least one PID must be registered for each workflow group",
                ));
            }
        }
        // ANFRAGE_PID is a scalar constant (55555); verify it's in the valid
        // Prüfidentifikator range as a sanity check.
        if anfrage_bestellung::ANFRAGE_PID.as_u32() < 10_000
            || anfrage_bestellung::ANFRAGE_PID.as_u32() > 99_999
        {
            return Err(format!(
                "gpke: anfrage_bestellung::ANFRAGE_PID {} is outside the valid \
                 Prüfidentifikator range 10000–99999",
                anfrage_bestellung::ANFRAGE_PID.as_u32(),
            ));
        }
        Ok(())
    }
}
