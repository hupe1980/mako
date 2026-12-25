//! LF answer automation — the processes a supplier is *asked* about.
//!
//! Nine inbound messages put this deployment in the answering seat. Each one
//! has a published set of Prüfschritte, its own Codeliste, and its own
//! Antwortfrist:
//!
//! | Sparte | Inbound | Process | EBD | Answers | Frist |
//! |---|---|---|---|---|---|
//! | Strom | **55007** | Lieferende von NB an LF | `E_0609` | 55008 / 55009 | 05:00 Uhr des 1. WT nach dem ÜT |
//! | Strom | **55010** | Beendigung der Zuordnung | `E_0624` | 55011 / 55012 | 09:00 Uhr des 1. WT nach dem ÜT |
//! | Strom | **55013** | Anmeldung E/G (§ 36 / § 38 EnWG) | `E_0615` | 55014 / 55015 | 15:00 Uhr **am ÜT** |
//! | Strom | **55016** | Kündigung (LFN → LFA) | `E_0614` | 55017 / 55018 | Ablauf des 1. WT nach dem ÜT |
//! | Strom | **55607** | Ankündigung Zuordnung LF (erz. MaLo / Tranche) | `E_0603`–`E_0606` | 55608 / 55609 | 15:00 on the ÜT for a future start, otherwise on the next WT |
//! | Gas | **44007** | Abmeldung NN vom NB | `E_3002` | 44008 / 44009 | Ablauf des 3. WT |
//! | Gas | **44010** | Abmeldeanfrage des NB | `E_3020` | 44011 / 44012 | Ablauf des 3. WT |
//! | Gas | **44013** | Anmeldung E/G | `E_3008` | 44014 / 44015 | Ablauf des 2. WT |
//! | Gas | **44016** | Kündigung beim alten Lieferanten | `E_3001` | 44017 / 44018 | Ablauf des 3. WT |
//!
//! **The E/G Anmeldung has a second switch.** `E_0615` / `E_3008` is the only
//! Anmeldung a supplier is asked to check, and its Zustimmung accepts a
//! statutory § 36 / § 38 EnWG duty for a customer this supplier has no contract
//! with. The walk always runs and its outcome is always queued with the Frist;
//! only `eog_auto_respond` lets the answer leave unattended.
//!
//! **55607 is the one where silence is not a lapsed Frist.** Prozessschritt 3
//! of GPKE Teil 2 Kap. 2.4 has the NB assign the supplier to the erzeugende
//! Marktlokation „aufgrund fehlender Antwort" anyway, using whichever
//! Bilanzkreis the supplier last communicated. Not answering does not stop it;
//! it only stops the supplier from choosing the Bilanzkreis.
//!
//! ## Two clocks
//!
//! An inbound UTILMD starts two independent timers:
//!
//! | Clock | Window | Owner |
//! |-------|--------|-------|
//! | Technical acknowledgement (APERAK) | **45 min**, Sunday 12:00 Berlin for a Saturday arrival (APERAK AHB 1.1 Kap. 2.4.1) | **`makod`**, automatically |
//! | Business answer | the per-PID Frist above | this module / the operator |
//!
//! The queue is bounded by the **business** window, from [`mako_fristen::antwort`].
//!
//! ## How the decision is made
//!
//! [`mako_pruefung`] walks the Prüfschritte; this module assembles the facts
//! they ask about — supply state from `marktd`, contract state from `vertragd` —
//! and routes the outcome:
//!
//! ```text
//! de.mako.engine.process.initiated (an answerable PID)
//!   → build LfAnfrage from the CloudEvent
//!   → build LfVertragslage from marktd + vertragd
//!   → mako_pruefung::lf::pruefe_*(…)
//!       Antwort   → dispatch the makod command carrying the Antwortcode
//!       Eskalation → approval_queue, expiring an hour before the Frist
//! ```
//!
//! A fact the deployment cannot supply is [`Bekannt::Unbekannt`] and escalates,
//! naming the Prüfschritt — not "assume the ordinary case". A supplier that
//! agrees to every Beendigung der Zuordnung hands over its customers on request.
//!
//! ## Regulatory basis
//!
//! - **BK6-24-174 GPKE Teil 2**, **BK7-24-01-009 GeLi Gas 3.0** — the processes
//! - **EBD 4.3** — the Prüfschritte and Codelisten, in [`mako_pruefung`]
//! - **APERAK AHB 1.1 Kap. 2.4.1** — the separate 45-minute technical window

use crate::config::BilanzkreisEintrag;
use mako_engine::lf_vorgang::{BestaetigtGegenueber, Kuendigungsangaben};
use mako_gpke::LfVorgangsdaten;
use mako_markt::domain::Sparte;
use mako_markt::makod_client::{ForwardCommand, MakodClient};
use mako_markt::repository::{LieferStatus, VersorgungsStatusRecord};
use mako_pruefung::{
    Bekannt, LfAnfrage, LfAntwort, LfEntscheidung, LfVertragslage, Lokationsart, Terminart,
    Vollmacht,
};
use secrecy::SecretString;
use time::Date;
use tracing::{info, warn};
use uuid::Uuid;

use crate::pg::approval::{ApprovalQueueEntry, PgApprovalQueue};

// ── Configuration ─────────────────────────────────────────────────────────────

/// Runtime configuration for the LF module.
#[derive(Debug, Clone)]
pub struct LfModuleConfig {
    pub marktd_url: String,
    pub marktd_api_key: SecretString,
    /// Base URL of `vertragd`, when this deployment runs the retail layer.
    ///
    /// Without it the contract-side Prüfschritte — Vertragsbindung, customer
    /// identity, Kündbarkeit — cannot be answered, and every decision that
    /// reaches one of them escalates. That is the honest outcome: those
    /// questions are about a contract, and a deployment with no contract
    /// database does not know the answer.
    pub vertragd_url: Option<String>,
    pub vertragd_api_key: Option<SecretString>,
    /// `[identity]` — „we supply" means an assignment under one of `lf`.
    pub identitaet: crate::config::Identitaet,
    pub tenant: String,
    /// When `true`, dispatch the resolved answer automatically.
    pub auto_respond: bool,
    /// This supplier's Bilanzkreise, by Regelzone and regime.
    ///
    /// Empty means every 55607 escalates. That is not a gap: the NB assigns the
    /// supplier regardless of the answer, so the only thing an invented
    /// Bilanzkreis would buy is generation booked into the wrong balancing
    /// circle rather than into the one the NB already had on file.
    pub bilanzkreise: Vec<BilanzkreisEintrag>,
    /// The Netzgebiete this supplier is Grund-/Ersatzversorger in, by the
    /// **Netzbetreiber's MP-ID**.
    ///
    /// `E_0615` Prüfschritt 20 is „Befindet sich die Marktlokation im
    /// Grundversorgungsgebiet des Empfängers …?" — a fact about the deployment,
    /// not about the message, and one no BDEW process transports. Empty means
    /// unknown, so every 55013 / 44013 escalates with its Frist attached rather
    /// than refusing a statutory supply duty on an absent record.
    pub grundversorgungs_netzgebiete: Vec<String>,
    /// Whether a resolved `E_0615` / `E_3008` answer may go out unattended.
    ///
    /// Off by default even when [`Self::auto_respond`] is on: a Zustimmung here
    /// accepts a § 36 / § 38 EnWG supply duty for a customer this supplier has
    /// no contract with, and an Ablehnung declines one. The walk still runs and
    /// its outcome is queued with the Antwortfrist.
    pub eog_auto_respond: bool,
    /// `SG10 CCI+Z36` — which fallback supply an automatic Zustimmung states.
    ///
    /// `ZC9` § 38 Ersatzversorgung, `ZD0` § 36 Grundversorgung, `ZE3`
    /// vertragliche Ersatzbelieferung — the three DE 7037 codes the UTILMD AHB
    /// publishes for this element. (The § 38a Übergangsversorgung is one of
    /// them, marked by the Transaktionsgrund `ZZD`; it is not a fourth
    /// Versorgungsart.) The AHB marks the element Muss on a 55014 and it is a
    /// legal classification, not a tree outcome — `E_0615` never produces one.
    /// Without it an automatic Zustimmung is queued instead of dispatched.
    /// Strom only: the Gas 44014 carries no `CCI+Z36`.
    pub eog_versorgungsart: Option<String>,
    /// `SG6 DTM+Z20` „Abrechnungsintervall des LF" on a Gas 44014, in Monaten
    /// — see [`crate::config::LfConfig::eog_abrechnungsintervall_monate`].
    /// `None` queues every Gas Zustimmung instead of dispatching it.
    pub eog_abrechnungsintervall_monate: Option<u8>,
}

/// What an `E_0615` / `E_3008` Zustimmung states beside its Antwortcode: facts
/// of the supplier's own that no Entscheidungsbaum produces and no Marktlokation
/// record holds.
///
/// | Sparte | Fact | Segment | Source |
/// |---|---|---|---|
/// | Strom 55014 | Versorgungsart | `SG10 CCI+Z36` | `[lf] eog_versorgungsart` |
/// | Strom 55014 | Bilanzkreis | `SG8 SEQ+Z79` | `[[lf.bilanzkreise]]` `standard` |
/// | Strom 55014 | Grundlage nach EnFG | `SG8 SEQ+Z75 CCI+Z61` (+ `CAV` beside `ZF9`) | the operator, at release |
/// | Gas 44014 | Bilanzkreis | `SG10 CCI+Z19` | `[[lf.bilanzkreise]]` `standard` |
/// | Gas 44014 | Abrechnungsintervall des LF | `SG6 DTM+Z20` | `[lf] eog_abrechnungsintervall_monate` |
///
/// The Gas rows are Muss on a 44014 (UTILMD AHB Gas 1.2 Kap. 5.9, S. 78 and
/// S. 80), whose column lists no `CCI+Z36`. The Grundlage nach EnFG is Muss on
/// a 55014 (UTILMD AHB Strom 2.2 Kap. 8.6, S. 138) and is a fact about the
/// Kunde — whether he meets the prerequisites of an EnFG privilege — which no
/// Festlegung fixes for the supplier and which an E/G, who holds no contract
/// with him, cannot state once for all; so it has no config default and every
/// Strom Zustimmung waits for the operator to state it. The Bilanzkreis is the one
/// `standard` entry for the Marktlokation's Bilanzierungsgebiet, else the
/// fallback row's ([`bilanzkreis_fuer`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EogFakten {
    /// The Gas 44014 rather than the Strom 55014.
    pub gas: bool,
    /// `SG10 CCI+Z36` (Strom).
    pub versorgungsart: Option<String>,
    /// The Bilanzkreis.
    pub bilanzkreis: Option<String>,
    /// `SG6 DTM+Z20` in Monaten (Gas).
    pub abrechnungsintervall_monate: Option<u8>,
}

impl EogFakten {
    /// The facts `config` states for an answer to `process`, on a Marktlokation
    /// in `bilanzierungsgebiet`.
    #[must_use]
    pub fn fuer(
        config: &LfModuleConfig,
        process: &LfAntwortProcess,
        bilanzierungsgebiet: Option<&str>,
    ) -> Self {
        let gas = ist_gas(process.trigger_pid);
        Self {
            gas,
            versorgungsart: config.eog_versorgungsart.clone().filter(|_| !gas),
            bilanzkreis: bilanzkreis_fuer(
                &config.bilanzkreise,
                if gas { Sparte::Gas } else { Sparte::Strom },
                mako_pruefung::Bilanzkreisart::Standard,
                bilanzierungsgebiet,
            ),
            abrechnungsintervall_monate: config.eog_abrechnungsintervall_monate.filter(|_| gas),
        }
    }

    /// The first fact a Zustimmung cannot go out without, named for the
    /// operator, or `None` when all are present.
    #[must_use]
    pub fn fehlt(&self) -> Option<&'static str> {
        match (self.gas, &self.versorgungsart, &self.bilanzkreis) {
            (false, None, _) => Some("[lf] eog_versorgungsart (SG10 CCI+Z36: ZC9/ZD0/ZE3)"),
            (false, _, None) => {
                Some("ein eindeutiger Bilanzkreis aus [[lf.bilanzkreise]] (SG8 SEQ+Z79)")
            }
            (false, _, Some(_)) => Some(
                "die Grundlage nach EnFG zum Kunden (SG8 SEQ+Z75 CCI+Z61, beside ZF9 the \
                 Grund der Privilegierung) — stated on the Freigabe",
            ),
            (true, _, None) => Some(
                "ein eindeutiger standard-Bilanzkreis aus [[lf.bilanzkreise]] für das \
                 Bilanzierungsgebiet der Marktlokation (SG10 CCI+Z19)",
            ),
            (true, _, Some(_)) if self.abrechnungsintervall_monate.is_none() => {
                Some("[lf] eog_abrechnungsintervall_monate (SG6 DTM+Z20)")
            }
            _ => None,
        }
    }

    /// Write the facts into a command body.
    fn schreibe(&self, payload: &mut serde_json::Value) {
        if let Some(art) = &self.versorgungsart {
            payload["versorgungsart"] = serde_json::Value::String(art.clone());
        }
        if let Some(bk) = &self.bilanzkreis {
            payload["bilanzkreis"] = serde_json::Value::String(bk.clone());
        }
        if let Some(monate) = self.abrechnungsintervall_monate {
            payload["abrechnungsintervall_monate"] = serde_json::json!(monate);
        }
    }
}

/// Pick the Bilanzkreis a 55607 Zustimmung names, or `None` to let an operator
/// decide.
///
/// Two coordinates narrow the candidates: the [`Bilanzkreisart`] the
/// Anwendungsfall prescribes, and the **Bilanzierungsgebiet** of the
/// Marktlokation being assigned — the key MaBiS grants the
/// Zuordnungsermächtigung on. A row without a `bilanzierungsgebiet` is the
/// fallback, used only when no row names the MaLo's own.
///
/// `None` — and so an escalation — in four cases, all of them a real absence of
/// an answer rather than a gap:
///
/// - the Anwendungsfall does not fix the regime (`E_0603` covers EEG *and*
///   KWKG plants);
/// - the Bilanzierungsgebiet is unknown and there is no fallback row;
/// - the matching row lists no BK for that regime;
/// - the row lists **several**, which is the case the Festlegung leaves to the
///   supplier. Picking the first would be inventing a decision, and a BK the
///   BKV has not authorised for this (ZRT, BG, LF) comes back as a rejected
///   Zuordnung.
///
/// [`Bilanzkreisart`]: mako_pruefung::Bilanzkreisart
#[must_use]
pub fn resolve_bilanzkreis(
    eintraege: &[BilanzkreisEintrag],
    fall: Option<mako_pruefung::ZuordnungsFall>,
    bilanzierungsgebiet: Option<&str>,
) -> Option<String> {
    use mako_pruefung::{Bilanzkreisart, ZuordnungsFall};

    // The 55607 is a Strom process (GPKE Teil 2): it reads the Strom rows.
    const STROM: Sparte = Sparte::Strom;
    let fall = fall?;
    if let Some(art) = fall.bilanzkreisart() {
        return bilanzkreis_fuer(eintraege, STROM, art, bilanzierungsgebiet);
    }
    // Fall 1 (`E_0603`) is the one the Anwendungsfall does not decide: its
    // Sequenzdiagramm covers „EEG-Marktlokation ohne DV-Pflicht **bzw.**
    // KWKG-Marktlokation ohne DV-Pflicht", and the two take different
    // balancing circles.
    //
    // A deployment that declared a BK for exactly **one** of the two regimes in
    // this Bilanzierungsgebiet has stated which kind of generation it books
    // there, and that is an answer rather than a guess. Declaring both leaves
    // the regime genuinely open, and the decision goes to an operator — the
    // `Veräußerungsform` that would settle it (`Z90` EEG-Einspeisevergütung vs
    // `Z94` KWKG-Vergütung) lives in the EEG-/KWKG-Register, not in `marktd`.
    debug_assert_eq!(fall, ZuordnungsFall::EegOhneDvPflicht);
    match (
        bilanzkreis_fuer(eintraege, STROM, Bilanzkreisart::Eeg, bilanzierungsgebiet),
        bilanzkreis_fuer(eintraege, STROM, Bilanzkreisart::Kwkg, bilanzierungsgebiet),
    ) {
        (Some(eeg), None) => Some(eeg),
        (None, Some(kwkg)) => Some(kwkg),
        _ => None,
    }
}

/// The one Bilanzkreis of a given [`Bilanzkreisart`] this deployment has
/// declared for a Bilanzierungsgebiet of `sparte`, or `None`.
///
/// Only the rows of `sparte` are read — the fallback row included — so a
/// deployment supplying Strom and Gas never answers one Sparte with the
/// other's Bilanzkreis.
///
/// [`Bilanzkreisart`]: mako_pruefung::Bilanzkreisart
///
/// The same lookup [`resolve_bilanzkreis`] performs, addressed by the regime
/// directly: an ordinary Anmeldung (55001) needs a Bilanzkreis too — UTILMD AHB
/// Strom 2.2 Kap. 5.3 makes the Produktpaket Muss there as well — and it has no
/// `ZuordnungsFall` to derive one from.
#[must_use]
pub fn bilanzkreis_fuer(
    eintraege: &[BilanzkreisEintrag],
    sparte: Sparte,
    art: mako_pruefung::Bilanzkreisart,
    bilanzierungsgebiet: Option<&str>,
) -> Option<String> {
    let mut rows = eintraege.iter().filter(|e| e.sparte == sparte);
    let row = bilanzierungsgebiet
        .and_then(|bg| {
            rows.clone()
                .find(|e| e.bilanzierungsgebiet.as_deref() == Some(bg))
        })
        .or_else(|| rows.find(|e| e.bilanzierungsgebiet.is_none()))?;
    match row.candidates(art) {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// The Bilanzkreis an Anmeldung (55001 / 44001) carries: the one the caller
/// names, else the single `standard` entry this deployment declared for
/// `sparte`'s fallback row, else `None` — which the handler refuses as
/// `MISSING_BILANZKREIS`.
///
/// `vertragd` sends the contract's own Bilanzkreis when it has one, and its
/// contract test runs its bodies through this rule.
#[must_use]
pub fn anmeldung_bilanzkreis(
    requested: Option<&str>,
    eintraege: &[BilanzkreisEintrag],
    sparte: Sparte,
) -> Option<String> {
    requested
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            bilanzkreis_fuer(
                eintraege,
                sparte,
                mako_pruefung::Bilanzkreisart::Standard,
                None,
            )
        })
}

// ── Process descriptors ───────────────────────────────────────────────────────

/// One inbound process this module answers on the supplier's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LfAntwortProcess {
    /// The inbound PID that triggers it.
    pub trigger_pid: u32,
    /// Human-readable process name, for logs and queue reasons.
    pub name: &'static str,
    /// The EBD whose Codeliste the answer is drawn from.
    pub ebd: &'static str,
    /// `makod` command for a Zustimmung.
    pub bestaetigen: &'static str,
    /// `makod` command for an Ablehnung.
    pub ablehnen: &'static str,
    /// Which walk decides it.
    pub walk: Walk,
}

/// Which published tree governs a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Walk {
    /// Lieferende von NB an LF — `E_0609` (Strom) / `E_3002` (Gas).
    Abmeldung,
    /// Beendigung der Zuordnung — `E_0624` (Strom) / `E_3020` (Gas).
    BeendigungZuordnung,
    /// Kündigung — `E_0614` (Strom) / `E_3001` (Gas).
    Kuendigung,
    /// Ankündigung Zuordnung LF — `E_0603`–`E_0606` (Strom only).
    ///
    /// GeLi Gas has no counterpart: assigning a supplier to an erzeugende
    /// Marktlokation is a Strom Bilanzkreis mechanic.
    ZuordnungLf,
    /// Anmeldung Ersatz-/Grundversorgung — `E_0615` (Strom) / `E_3008` (Gas).
    AnmeldungEog,
}

/// Sparte, derived from the PID range.
const fn ist_gas(pid: u32) -> bool {
    pid >= 44_000 && pid < 45_000
}

/// **55007** Ankündigung der Beendigung der Zuordnung (Lieferende von NB an LF).
pub const NB_LIEFERENDE: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 55_007,
    name: "Lieferende von NB an LF",
    ebd: mako_pruefung::codes::EBD_ABMELDUNG,
    bestaetigen: mako_markt::commands::GPKE_NB_LIEFERENDE_BESTAETIGEN,
    ablehnen: mako_markt::commands::GPKE_NB_LIEFERENDE_ABLEHNEN,
    walk: Walk::Abmeldung,
};

/// **55010** Anfrage zur Beendigung der Zuordnung.
///
/// Despite the name this is Prozessschritt 3 of the *Lieferbeginn*: a new
/// supplier registered and the NB asks the incumbent to release the MaLo.
pub const BEENDIGUNG_ZUORDNUNG: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 55_010,
    name: "Beendigung der Zuordnung",
    ebd: mako_pruefung::codes::EBD_BEENDIGUNG_ZUORDNUNG,
    bestaetigen: mako_markt::commands::GPKE_BEENDIGUNG_ZUORDNUNG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GPKE_BEENDIGUNG_ZUORDNUNG_ABLEHNEN,
    walk: Walk::BeendigungZuordnung,
};

/// **55016** Kündigung, sent LFN → LFA without the NB in between.
pub const KUENDIGUNG: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 55_016,
    name: "Kündigung",
    ebd: mako_pruefung::codes::EBD_KUENDIGUNG,
    bestaetigen: mako_markt::commands::GPKE_KUENDIGUNG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GPKE_KUENDIGUNG_ABLEHNEN,
    walk: Walk::Kuendigung,
};

/// **55607** Ankündigung der Zuordnung des LF zur Marktlokation bzw. Tranche.
pub const ZUORDNUNG_LF: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 55_607,
    name: "Ankündigung Zuordnung LF",
    // The Anwendungsfall's own EBD replaces this once the inbound message names
    // one in `SG4 STS+E01` DE 1131; all four publish the same two codes.
    ebd: mako_pruefung::codes::EBD_ZUORDNUNG_LF[0],
    bestaetigen: mako_markt::commands::GPKE_ZUORDNUNG_LF_BESTAETIGEN,
    ablehnen: mako_markt::commands::GPKE_ZUORDNUNG_LF_ABLEHNEN,
    walk: Walk::ZuordnungLf,
};

/// **44007** Abmeldung NN vom NB.
pub const NB_LIEFERENDE_GAS: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 44_007,
    name: "Abmeldung NN vom NB (Gas)",
    ebd: mako_pruefung::codes::EBD_ABMELDUNG_GAS,
    bestaetigen: mako_markt::commands::GELI_NB_LIEFERENDE_BESTAETIGEN,
    ablehnen: mako_markt::commands::GELI_NB_LIEFERENDE_ABLEHNEN,
    walk: Walk::Abmeldung,
};

/// **44010** Abmeldungsanfrage des NB.
pub const BEENDIGUNG_ZUORDNUNG_GAS: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 44_010,
    name: "Abmeldeanfrage des NB (Gas)",
    ebd: mako_pruefung::codes::EBD_ABMELDUNGSANFRAGE_GAS,
    bestaetigen: mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_ABLEHNEN,
    walk: Walk::BeendigungZuordnung,
};

/// **55013** Zuordnung Ersatz-/Grundversorgung (§ 36 / § 38 EnWG).
///
/// The one **Anmeldung** a supplier is asked to check. A supplier *sends* the
/// ordinary 55001 and the NB checks it (`E_0622`); the one it checks itself is
/// the one the NB assigns to it under the statutory supply duty.
pub const ANMELDUNG_EOG: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 55_013,
    name: "Anmeldung Ersatz-/Grundversorgung",
    ebd: mako_pruefung::codes::EBD_ANMELDUNG_EOG,
    bestaetigen: mako_markt::commands::GPKE_EOG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GPKE_EOG_ABLEHNEN,
    walk: Walk::AnmeldungEog,
};

/// **44013** Zuordnung Ersatz-/Grundversorgung Gas.
pub const ANMELDUNG_EOG_GAS: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 44_013,
    name: "Anmeldung Ersatz-/Grundversorgung (Gas)",
    ebd: mako_pruefung::codes::EBD_ANMELDUNG_EOG_GAS,
    bestaetigen: mako_markt::commands::GELI_EOG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GELI_EOG_ABLEHNEN,
    walk: Walk::AnmeldungEog,
};

/// **44016** Kündigung beim alten Lieferanten.
pub const KUENDIGUNG_GAS: LfAntwortProcess = LfAntwortProcess {
    trigger_pid: 44_016,
    name: "Kündigung beim alten Lieferanten (Gas)",
    ebd: mako_pruefung::codes::EBD_KUENDIGUNG_GAS,
    bestaetigen: mako_markt::commands::GELI_KUENDIGUNG_BESTAETIGEN,
    ablehnen: mako_markt::commands::GELI_KUENDIGUNG_ABLEHNEN,
    walk: Walk::Kuendigung,
};

/// The GPKE processes, compiled in only for `role-lf-strom`.
#[cfg(feature = "role-lf-strom")]
const STROM_PROCESSES: &[LfAntwortProcess] = &[
    NB_LIEFERENDE,
    BEENDIGUNG_ZUORDNUNG,
    KUENDIGUNG,
    ZUORDNUNG_LF,
    ANMELDUNG_EOG,
];
#[cfg(not(feature = "role-lf-strom"))]
const STROM_PROCESSES: &[LfAntwortProcess] = &[];

/// The GeLi Gas processes, compiled in only for `role-lf-gas`.
#[cfg(feature = "role-lf-gas")]
const GAS_PROCESSES: &[LfAntwortProcess] = &[
    NB_LIEFERENDE_GAS,
    BEENDIGUNG_ZUORDNUNG_GAS,
    KUENDIGUNG_GAS,
    ANMELDUNG_EOG_GAS,
];
#[cfg(not(feature = "role-lf-gas"))]
const GAS_PROCESSES: &[LfAntwortProcess] = &[];

/// Every process *this build* answers.
///
/// Sparte-scoped: a `role-lf-strom` deployment must not answer a GeLi Gas
/// Abmeldung, because it holds no Gas Lieferverhältnis to answer from. The
/// gate is on the routing table rather than the walks, which are shared.
pub fn lf_antwort_processes() -> impl Iterator<Item = &'static LfAntwortProcess> {
    STROM_PROCESSES.iter().chain(GAS_PROCESSES)
}

// ── CloudEvent → LfAnfrage ────────────────────────────────────────────────────

/// A parsed inbound event, ready for a walk.
#[derive(Debug, Clone)]
pub struct LfAnfragePayload {
    /// Which process this event belongs to.
    pub process: LfAntwortProcess,
    /// The request, in the shape [`mako_pruefung`] takes.
    pub anfrage: LfAnfrage,
    /// The business answer deadline and the operator window derived from it.
    pub window: mako_fristen::antwort::OperatorWindow,
    /// Which of the four 55607 Anwendungsfälle this is.
    ///
    /// The inbound 55607 does not carry an EBD — the Anwendungsübersicht leaves
    /// DE 1131 to the answers — but it *does* carry the Fall, in `SG4 STS+7`
    /// DE 9013 element 3 as `ZW8`/`ZW9`/`ZX0`/`ZX1`, which UTILMD AHB Strom 2.2
    /// Bedingungen `[161]`–`[164]` map onto `E_0603`–`E_0606`. That code space is
    /// disjoint from the `ZW3`/`ZW4`/`ZW5`/`ZAP` Lokationsart the other
    /// LF-answered Vorgänge use in the same element, so it is read through its
    /// own parser.
    pub zuordnungsfall: Option<mako_pruefung::ZuordnungsFall>,
    /// `SG12 NAD+Z09` „Kunde des LF" — the customer the request names.
    ///
    /// Forwarded to `vertragd`, which compares it against the contract holder
    /// and answers `E_0624` Prüfschritt 50. It is not on [`LfAnfrage`] because
    /// the walk never sees a name: the comparison is a contract fact, and
    /// `mako_pruefung` takes the verdict, not the inputs.
    pub kunde_name: Option<String>,
    /// What the deployment can say about its own statutory supply duty, for the
    /// one process that asks — `E_0615` / `E_3008`.
    ///
    /// Filled from `[lf] grundversorgungs_netzgebiete` and the supply state; a
    /// deployment that declares no Netzgebiet leaves every field `None`, and
    /// the walk escalates at Prüfschritt 20 rather than refusing or accepting a
    /// statutory duty on a guess.
    pub eog_zustaendigkeit: mako_pruefung::EogZustaendigkeit,
}

impl LfAnfragePayload {
    /// The Entscheidungsbaum [`entscheide`] answers this request from.
    ///
    /// For a 55607 it is the Anwendungsfall's own tree (`E_0603`–`E_0606`,
    /// what `mako_pruefung::pruefe_zuordnung` resolves its code in); without
    /// a Fall the walk escalates and there is no tree to name. Every other
    /// process answers from the tree its descriptor names.
    #[must_use]
    pub fn entscheidungsbaum(&self) -> Option<&'static str> {
        match self.process.walk {
            Walk::ZuordnungLf => self.zuordnungsfall.map(mako_pruefung::ZuordnungsFall::ebd),
            _ => Some(self.process.ebd),
        }
    }

    /// Parse a `de.mako.engine.process.initiated`, or `None` when the PID is not ours.
    #[must_use]
    pub fn parse(event: &serde_json::Value) -> Option<Self> {
        let data = &event["data"];
        let pid = event
            .get("makopid")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| data.get("pid").and_then(serde_json::Value::as_u64))?;
        let process = *lf_antwort_processes().find(|p| u64::from(p.trigger_pid) == pid)?;

        let process_id: Uuid = event["subject"].as_str()?.parse().ok()?;
        let malo_id = data.get("malo_id")?.as_str()?.to_owned();

        let str_field = |key: &str| {
            data.get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };

        // The Sparte-neutral `SG4` contract both workflow crates publish. Read
        // through the shared type rather than key by key, so a producer that
        // renames a field breaks the build instead of silently escalating every
        // decision. A key that is absent, `null` or empty is all the same
        // thing: the message did not carry it.
        let vorgang = LfVorgangsdaten {
            gas_anmeldung: None,
            transaktionsgrund: str_field("transaktionsgrund"),
            transaktionsgrund_ergaenzung: str_field("transaktionsgrund_ergaenzung"),
            vorgangsnummer: str_field("vorgangsnummer"),
            uet_lieferanmeldung: str_field("uet_lieferanmeldung"),
            naechstmoeglicher_termin: str_field("naechstmoeglicher_termin"),
            bilanzierungsbeginn: str_field("bilanzierungsbeginn"),
            balancing_end: str_field("balancing_end"),
            // `SG12 NAD+Z09` / `NAD+VY` — the customer the request names and
            // the Neulieferant behind it. `E_0624` Prüfschritt 50 compares the
            // first against the contract holder.
            kunde_name: str_field("kunde_name"),
            kunde_namensformat: str_field("kunde_namensformat"),
            lfn_mp_id: str_field("lfn_mp_id"),
            geraeteausbaudatum: str_field("geraeteausbaudatum"),
        };

        // `STS+7` DE 9013 element 3 — the Transaktionsgrundergänzung, which is
        // the first thing every tree branches on. There is no safe default:
        // the two branches answer from different code ranges, so reading a
        // missing Ergänzung as „verbrauchende Marktlokation" sends `A10` where
        // the counterparty expects `A29`. It stays `None` and the walk
        // escalates at Prüfschritt 10.
        let lokationsart = vorgang
            .transaktionsgrund_ergaenzung
            .as_deref()
            .and_then(Lokationsart::from_ergaenzung);

        let event_time = crate::obs::project::occurrence_time(event).ok()?;

        // `SG4 DTM+93` „Ende zum" and `SG4 DTM+471` „Ende zum nächstmöglichen
        // Termin" are mutually exclusive on a 55016 / 44016, and `E_0614`
        // Prüfschritt 60 branches on which one arrived: only a Kündigung to a
        // fixed date may be refused for Vertragsbindung.
        //
        // The branch is decided by the *presence* of `DTM+471`, so it must be
        // read from the parsed value, not from key presence: `serde_json`
        // renders an absent `Option` as an explicit `null`, and
        // `Value::Null.is_some()` is `true`. Read that way every Kündigung looks
        // „zum nächstmöglichen Termin", which puts `A05`/`A06` out of reach and
        // releases customers still inside a Laufzeitvertrag.
        let terminart = if vorgang.naechstmoeglicher_termin.is_some() {
            Terminart::Naechstmoeglich
        } else {
            Terminart::Fix
        };

        let anfrage = LfAnfrage {
            pid: process.trigger_pid,
            process_id,
            malo_id,
            vorgangsnummer: vorgang.vorgangsnummer.clone(),
            absender_mp_id: str_field("grid_operator")
                .or_else(|| str_field("sender"))
                .unwrap_or_default(),
            empfaenger_mp_id: str_field("receiver").unwrap_or_default(),
            lokationsart,
            transaktionsgrund: vorgang.transaktionsgrund.clone(),
            termin: str_field("lieferende")
                .or_else(|| str_field("termin"))
                .or(vorgang.naechstmoeglicher_termin.clone())
                .or_else(|| str_field("process_date"))
                .as_deref()
                .and_then(|d| parse_date(d, process.trigger_pid)),
            terminart,
            // `DTM+154` is format `102`, a bare `CCYYMMDD`.
            uet_lieferanmeldung: vorgang
                .uet_lieferanmeldung
                .as_deref()
                .and_then(crate::wire_date::kalendertag),
            eingang: event_time,
        };

        let window = if process.trigger_pid == 55_607 {
            let (deadline, _) = mako_fristen::meldung::generation_assignment_window(
                event_time,
                anfrage.termin?,
                mako_fristen::HolidayCalendar::BdewMaKo,
            );
            mako_fristen::antwort::OperatorWindow {
                deadline,
                expires_at: deadline - mako_fristen::antwort::OPERATOR_HEADROOM,
                is_regulatory: true,
                source: "GPKE Teil 2 chapters 2.4.2.2–5, step 2, pp. 42–52",
            }
        } else {
            mako_fristen::antwort::operator_window(process.trigger_pid, event_time)
        };
        let zuordnungsfall = vorgang
            .transaktionsgrund_ergaenzung
            .as_deref()
            .and_then(mako_pruefung::ZuordnungsFall::from_ergaenzung)
            .or_else(|| {
                // A deployment that enriches the event with the resolved
                // Anwendungsfall, or an operator replaying one, may name it
                // directly.
                str_field("anwendungsfall")
                    .or_else(|| str_field("antwort_codeliste"))
                    .as_deref()
                    .and_then(mako_pruefung::ZuordnungsFall::from_ebd)
            });
        Some(Self {
            process,
            anfrage,
            window,
            kunde_name: vorgang.kunde_name.clone(),
            zuordnungsfall,
            eog_zustaendigkeit: mako_pruefung::EogZustaendigkeit::default(),
        })
    }
}

/// Every date shape a process payload carries, a `303` stamp read as the
/// German day it begins in the trigger PID's Sparte — see [`crate::wire_date`].
fn parse_date(s: &str, pid: u32) -> Option<Date> {
    let sparte = if ist_gas(pid) {
        mako_fristen::Sparte::Gas
    } else {
        mako_fristen::Sparte::Strom
    };
    crate::wire_date::parse(s, sparte)
}

// ── Fact gathering ────────────────────────────────────────────────────────────

/// Build the supply half of [`LfVertragslage`] from `marktd`.
///
/// Everything the contract database owns stays [`Bekannt::Unbekannt`] here and
/// is filled in by [`apply_vertrag`].
#[must_use]
pub fn lage_from_versorgung(
    anfrage: &LfAnfrage,
    versorgung: Option<&VersorgungsStatusRecord>,
    identitaet: &crate::config::Identitaet,
) -> LfVertragslage {
    let termin = anfrage.termin;
    let Some(vs) = versorgung else {
        return LfVertragslage {
            vorlauffrist_eingehalten: abmeldung_vorlauffrist(anfrage, termin),
            ..LfVertragslage::default()
        };
    };

    // „Beliefert" for these trees means *we* hold the assignment — under one of
    // the Lieferant's own MP-IDs, in any of the three states that are a supply.
    let ours = vs
        .aktive_am(mako_fristen::berlin_date(anfrage.eingang))
        .any(|z| identitaet.is_lf(&z.lf_mp_id));
    let beliefert = ours
        && matches!(
            vs.lieferstatus,
            LieferStatus::Beliefert
                | LieferStatus::Grundversorgung
                | LieferStatus::Ersatzversorgung
        );

    // „Besteht zum Folgetag des genannten Termins eine Zuordnung?" — the
    // question E_0624 Prüfschritt 20 asks. A confirmed Lieferende on or before
    // the requested date answers it; otherwise the supply continues.
    let zuordnung_am_folgetag = match (beliefert, vs.lieferende, termin) {
        (false, _, _) => Bekannt::Nein,
        (true, Some(ende), Some(t)) if ende <= t => Bekannt::Nein,
        (true, _, _) => Bekannt::Ja,
    };

    // `E_0609` / `E_3002` Prüfschritt 40 — the one question in the LF's trees
    // that is arithmetic rather than a contract fact. Left unevaluated it
    // escalates every single Abmeldung, so the deployment answers it from the
    // dates the message itself carries.
    let vorlauffrist_eingehalten = abmeldung_vorlauffrist(anfrage, termin);

    LfVertragslage {
        beliefert,
        vorlauffrist_eingehalten,
        zuordnung_am_folgetag,
        // `lieferende` is set once the termination is agreed with the NB.
        bestaetigtes_zuordnungsende: vs.lieferende,
        // `E_0615` Prüfschritt 40 („Doppelmeldung") compares the *Beginn* of a
        // fallback supply this deployment already confirmed. `eog_seit` is that
        // date where the supply is one; an ordinary Lieferbeginn is not a
        // Geschäftsvorfall a 55013 could duplicate.
        bestaetigter_zuordnungsbeginn: vs.eog_seit.filter(|_| ours),
        in_ersatzversorgung_am_folgetag: Bekannt::from_option(Some(matches!(
            vs.lieferstatus,
            LieferStatus::Ersatzversorgung
        ))),
        ist_grundversorger: matches!(
            vs.lieferstatus,
            LieferStatus::Grundversorgung | LieferStatus::Ersatzversorgung
        ) && ours,
        ..LfVertragslage::default()
    }
}

/// `E_0609` Prüfschritt 40 / `E_3002` `E17` — was the Abmeldung announced far
/// enough ahead?
///
/// Only the two Abmeldung trees ask it, and only from the two dates the message
/// already carries: the Übertragungstag and the Zuordnungsende. Everything else
/// — which of GPKE Teil 2's four windows applies — follows from the
/// Transaktionsgrund and from whether the object is an EEG-Marktlokation.
///
/// A verbrauchende or ruhende Marktlokation can never be one, so the ordinary
/// Stilllegung decides here instead of escalating. An erzeugende Marktlokation
/// or a Tranche might be, and `marktd` does not record it, so those keep
/// escalating until a deployment can say — which is the honest answer, not a
/// gap: the EEG window is a month and the general one is a day, and guessing
/// the looser of the two accepts announcements the supplier could have refused.
fn abmeldung_vorlauffrist(anfrage: &LfAnfrage, termin: Option<Date>) -> Bekannt {
    use mako_fristen::abmeldung::AbmeldungVorlauf;

    if !matches!(anfrage.pid, 55_007 | 44_007) {
        return Bekannt::Unbekannt;
    }
    let (Some(grund), Some(zuordnungsende)) = (anfrage.transaktionsgrund.as_deref(), termin) else {
        return Bekannt::Unbekannt;
    };
    let eeg = match anfrage.lokationsart {
        Some(Lokationsart::VerbrauchendeMalo | Lokationsart::RuhendeMalo) => Some(false),
        _ => None,
    };
    let window = AbmeldungVorlauf::fuer(grund, eeg);
    use mako_fristen::{abmeldung::AbmeldungCheck, vorlauf::VorlaufVerdict};
    match window.check(
        mako_fristen::berlin_date(anfrage.eingang),
        zuordnungsende,
        mako_fristen::HolidayCalendar::BdewMaKo,
    ) {
        // E_0609 evaluates ZQ7 at its own Prüfschritt 120.
        AbmeldungCheck::DelegatedToStep120 => Bekannt::Ja,
        AbmeldungCheck::Unknown { .. }
        | AbmeldungCheck::Evaluated(VorlaufVerdict::Unavailable(_)) => Bekannt::Unbekannt,
        AbmeldungCheck::Evaluated(verdict) => Bekannt::from_option(Some(verdict.is_ok())),
    }
}

/// The day a `vertragd` contract date ends on the wire.
///
/// `vertragd` states the **last day** the contract holds, `2026-12-31`. A
/// market message states the instant it ends, 01.01.2027 0 Uhr, and names the
/// day that instant begins: „Es ist ein Monatserster 0 Uhr (gem. deutscher
/// Zeit) anzugeben" (UTILMD AHB Strom 2.2 Kap. 8.1, S. 60, `[87]`). Passed on
/// as it stands, a contract date frees the Marktlokation a day too early.
fn vertragsgrenze(datum: &serde_json::Value) -> Option<Date> {
    crate::wire_date::kalendertag(datum.as_str()?)?.next_day()
}

/// Fold the contract facts from `vertragd` into the supply-derived Lage.
///
/// `vertrag` is the `GET /api/v1/vertraege/by-malo/{malo_id}` body.
///
/// # Three dates, three different questions
///
/// `vertragd` carries them separately and the trees ask about them separately;
/// collapsing any two answers the wrong code. Each is a last day of supply and
/// crosses into the Lage through `vertragsgrenze`:
///
/// | `vertragd` column | Meaning | Read into |
/// |---|---|---|
/// | `kuendigung_zum` | somebody **has** terminated, to this date | [`LfVertragslage::vertragsende`] |
/// | `vertragsende` | the agreed end of the Laufzeit — nobody terminated anything | the Vertragsbindung, together with the above |
/// | `naechstmoeglicher_kuendigungstermin` | the next date notice could take effect | [`LfVertragslage::naechstmoeglicher_kuendigungstermin`] |
///
/// `E_0614` Prüfschritte 40/50/80 read the first one only — `A03` is „bereits
/// **gekündigt**", `A05` „bereits in der Zukunft **beendetem** Vertrag" — and a
/// fixed-term contract that merely expires has been cancelled by nobody.
#[must_use]
pub fn apply_vertrag(
    mut lage: LfVertragslage,
    vertrag: &serde_json::Value,
    termin: Option<Date>,
) -> LfVertragslage {
    let v = &vertrag["vertrag"];
    let date_of = |key: &str| vertragsgrenze(&v[key]);

    // A contract row came back at all — `E_0614` Prüfschritt 500. `None` from
    // the caller leaves this `Unbekannt`, which is what a deployment without
    // `vertragd` reports, and the walk escalates instead of answering `A18`.
    lage.vertrag_vorhanden = if v.is_object() {
        Bekannt::Ja
    } else {
        Bekannt::Unbekannt
    };

    // A *recorded termination*, and only that.
    lage.vertragsende = date_of("kuendigung_zum");
    // The agreed end of the Laufzeit. Not a termination — but it does end the
    // Vertragsverhältnis, so it counts for the Vertragsbindung question.
    let laufzeitende = date_of("vertragsende");

    // „Bleibt das Vertragsverhältnis zum Tag nach dem Enddatum bestehen?"
    // (`E_0624` Prüfschritte 90 / 220, Gas `E_3020`). The contract survives the
    // requested date when neither a termination nor the agreed Laufzeit has cut
    // it by then. Without a requested date the question is unanswerable.
    //
    // `auto_renewal` is deliberately not consulted: a tacit extension only
    // takes effect if nobody terminates, and this Anfrage may be exactly that.
    let wirksames_ende = match (lage.vertragsende, laufzeitende) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    lage.vertragsbindung_am_folgetag = match (termin, wirksames_ende) {
        (None, _) => Bekannt::Unbekannt,
        (Some(_), None) => Bekannt::Ja,
        (Some(t), Some(ende)) => Bekannt::from_option(Some(ende > t)),
    };

    // The next admissible termination date, which `vertragd` computes from the
    // Vertragsart, the Kündigungsfrist and § 41b EnWG. `E_0614` Prüfschritt 70
    // („kündbar zum übermittelten Termin?") is decided from it alone, and
    // `A06`/`A15` carry it in `SG4 DTM+157`.
    lage.naechstmoeglicher_kuendigungstermin =
        vertragsgrenze(&vertrag["naechstmoeglicher_kuendigungstermin"]);

    lage.kunde_identisch = Bekannt::from_option(
        vertrag
            .get("kunde_identisch_mit_anfrage")
            .and_then(serde_json::Value::as_bool),
    );
    lage.kunde_nicht_ausgezogen = Bekannt::from_option(
        vertrag
            .get("kunde_nicht_ausgezogen")
            .and_then(serde_json::Value::as_bool),
    );
    lage.vollmacht = Vollmacht::NichtAngefordert;
    lage
}

/// The contract facts an Ablehnung Kündigung can state, from the same
/// `vertragd` body as [`apply_vertrag`].
///
/// A termination on file whose Bestätigung has not gone out is not a
/// „bestätigtes Kündigungsdatum" and stays unstated. The Kündigungsgrund says
/// whom it was confirmed to: `LIEFERANTENWECHSEL` is the one a new supplier
/// declared, every other is between the LFA and its customer.
#[must_use]
pub fn kuendigungsangaben(vertrag: &serde_json::Value) -> Kuendigungsangaben {
    let v = &vertrag["vertrag"];
    let bestaetigtes_ende = vertragsgrenze(&v["kuendigung_zum"])
        .filter(|_| v["kuendigungsbestaetigung_am"].is_string());
    Kuendigungsangaben {
        bestaetigtes_ende,
        bestaetigt_gegenueber: bestaetigtes_ende.map(|_| {
            if v["kuendigung_grund"] == "LIEFERANTENWECHSEL" {
                BestaetigtGegenueber::Lieferant
            } else {
                BestaetigtGegenueber::Kunde
            }
        }),
        abweichender_termin: vertragsgrenze(&vertrag["naechstmoeglicher_kuendigungstermin"]),
        kuendigungsfrist: vertrag["kuendigungsfrist"]["zzrb"]
            .as_str()
            .and_then(|z| z.to_owned().try_into().ok()),
    }
}

/// `E_0615` / `E_3008` — what this deployment can say about its own statutory
/// supply duty for the Marktlokation the NB just assigned it.
///
/// `netzebene` is the Marktlokation's BO4E `Netzebene` from `marktd`.
#[must_use]
pub fn eog_zustaendigkeit(
    config: &LfModuleConfig,
    versorgung: Option<&VersorgungsStatusRecord>,
    anfrage: &LfAnfrage,
    netzebene: Option<&str>,
) -> mako_pruefung::EogZustaendigkeit {
    // Prüfschritt 20 — Zuständigkeit. A declared list makes both answers
    // possible; an empty one makes neither, because „we hold no Netzgebiet on
    // file" is not „this one is not ours".
    let zustaendig = if config.grundversorgungs_netzgebiete.is_empty() {
        None
    } else {
        versorgung.map(|vs| {
            config
                .grundversorgungs_netzgebiete
                .iter()
                .any(|nb| nb == &vs.nb_mp_id)
        })
    };

    // Prüfschritt 30 — „Wurden die Fristen zur Anmeldung eingehalten?" GPKE
    // Teil 2 Kap. 2.3.2.2 Nr. 1 (S. 35 f.): a Zuordnungsbeginn in the future
    // takes the window 00:00–13:00 Uhr of the letzter WT before it; one that is
    // not takes „unverzüglich", measured from when the Zuordnungsgrund arose,
    // which nothing here records — that case stays unknown and escalates.
    let frist_eingehalten = anfrage.termin.and_then(|zuordnungsbeginn| {
        mako_fristen::vorlauf::eog_ankuendigung_fristgerecht(
            anfrage.eingang,
            zuordnungsbeginn,
            mako_fristen::HolidayCalendar::BdewMaKo,
        )
    });

    mako_pruefung::EogZustaendigkeit {
        zustaendig,
        frist_eingehalten,
        gesetzliche_pflicht: gesetzliche_pflicht(config, versorgung, anfrage, netzebene),
    }
}

/// `E_0615` Prüfschritt 50 — „Besteht eine gesetzliche Pflicht zur Grund- oder
/// Ersatzversorgung, oder eine vertragliche Pflicht zur Ersatzbelieferung bzw.
/// Übergangsversorgung?" (EBD 4.3 Kap. 6.7.1, S. 89).
///
/// - **nein** — a Marktlokation another supplier holds at the Zuordnungsbeginn
///   is no Grund-/Ersatzversorgungsfall, and `marktd`'s supply state says so.
/// - **ja** — the gesetzliche Ersatzversorgung of § 38 Abs. 1 Satz 1 EnWG:
///   „Sofern Letztverbraucher über das Energieversorgungsnetz der allgemeinen
///   Versorgung in Niederspannung oder Niederdruck Energie beziehen, ohne dass
///   dieser Bezug einer Lieferung oder einem bestimmten Liefervertrag
///   zugeordnet werden kann, gilt die Energie als von dem Unternehmen
///   geliefert, das nach § 36 Abs. 1 berechtigt und verpflichtet ist." So:
///   this supplier is the Grundversorger of the Netzgebiet (Prüfschritt 20),
///   the Marktlokation is in Niederspannung or Niederdruck, and no other
///   supplier holds it at the Zuordnungsbeginn.
/// - **unknown** — everything else, including the two contractual grounds the
///   UTILMD AHB Strom 2.2 makes bilateral: `E06` Ersatzbelieferung (`[580]`)
///   and `ZZD` Übergangsversorgung (`[681]`).
fn gesetzliche_pflicht(
    config: &LfModuleConfig,
    versorgung: Option<&VersorgungsStatusRecord>,
    anfrage: &LfAnfrage,
    netzebene: Option<&str>,
) -> Option<bool> {
    let vs = versorgung?;
    let fremd = |z: &&mako_markt::repository::LfZuordnung| !config.identitaet.is_lf(&z.lf_mp_id);
    if matches!(vs.lieferstatus, LieferStatus::Beliefert)
        && vs
            .aktive_am(
                anfrage
                    .termin
                    .unwrap_or_else(|| mako_fristen::berlin_date(anfrage.eingang)),
            )
            .any(|z| fremd(&z))
    {
        return Some(false);
    }
    if anfrage.grund_ist("E06") || anfrage.grund_ist("ZZD") {
        return None;
    }
    let grundversorger = config
        .grundversorgungs_netzgebiete
        .iter()
        .any(|nb| nb == &vs.nb_mp_id);
    let niederspannung = matches!(netzebene, Some("NSP" | "ND"));
    let zuordnungsbeginn = anfrage.termin?;
    // A supplier holds it at the Zuordnungsbeginn unless its assignment ends
    // before; one with no stated start is read as holding it.
    let gehalten = vs.zuordnungen.iter().filter(fremd).any(|z| {
        z.zuordnungsbeginn.is_none_or(|b| b <= zuordnungsbeginn)
            && z.zuordnungsende.is_none_or(|e| e >= zuordnungsbeginn)
    });
    (grundversorger && niederspannung && !gehalten).then_some(true)
}

// ── Dispatch ──────────────────────────────────────────────────────────────────

/// Handle one `de.mako.engine.process.initiated` for a PID this module answers.
///
/// Returns `true` when the event was handled — including when it escalated —
/// and `false` when the PID belongs to another module.
///
/// # Errors
///
/// Propagates `marktd` and `makod` transport failures so the fan-out redelivers
/// rather than silently dropping an obligation.
pub async fn process_lf_antwort(
    event: &serde_json::Value,
    config: &LfModuleConfig,
    reader: &mako_markt::marktd_client::MarktdClient,
    makod: &MakodClient,
    queue: &PgApprovalQueue,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let Some(mut payload) = LfAnfragePayload::parse(event) else {
        return Ok(false);
    };

    info!(
        process_id = %payload.anfrage.process_id,
        malo_id = %payload.anfrage.malo_id,
        pid = payload.process.trigger_pid,
        process = payload.process.name,
        ebd = payload.process.ebd,
        "processd LF: evaluating"
    );

    let versorgung = reader
        .get_versorgung(&payload.anfrage.malo_id)
        .await
        .inspect_err(
            |e| warn!(%e, malo_id = %payload.anfrage.malo_id, "processd LF: marktd fetch failed"),
        )?;

    // The Zuordnungsermächtigung is granted per Bilanzierungsgebiet (MaBiS
    // Kap. 10.2.1), which is a Marktlokations-Stammdatum rather than a supply
    // state — so it is fetched only for the two processes that need it. The
    // E/G Zustimmung names a Bilanzkreis by the same key, and its Prüfschritt
    // 50 reads the Netzebene. A lookup failure leaves both unknown, and the
    // decision escalates rather than naming a BK authorised for a different
    // Bilanzierungsgebiet.
    let malo = if matches!(payload.process.walk, Walk::ZuordnungLf | Walk::AnmeldungEog) {
        reader
            .get_malo(&payload.anfrage.malo_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let bilanzierungsgebiet = malo.as_ref().and_then(|m| m.bilanzierungsgebiet.clone());

    payload.eog_zustaendigkeit = eog_zustaendigkeit(
        config,
        versorgung.as_ref(),
        &payload.anfrage,
        malo.as_ref().and_then(|m| m.netzebene.as_deref()),
    );
    let anfrage = &payload.anfrage;
    let mut angaben = Kuendigungsangaben::default();
    let mut lage = lage_from_versorgung(anfrage, versorgung.as_ref(), &config.identitaet);

    // The contract half. A deployment without `vertragd` leaves these facts
    // unknown, and the walk escalates when it reaches one — rather than
    // assuming the supplier has no contract, which would agree to everything.
    if let Some(vertrag) = fetch_vertrag(
        config,
        &anfrage.malo_id,
        mako_fristen::berlin_date(anfrage.eingang),
        payload.kunde_name.as_deref(),
    )
    .await
    {
        lage = apply_vertrag(lage, &vertrag, anfrage.termin);
        angaben = kuendigungsangaben(&vertrag);
    }

    let entscheidung = entscheide(
        &payload,
        &lage,
        &mako_pruefung::ZuordnungsLage {
            bilanzkreis: resolve_bilanzkreis(
                &config.bilanzkreise,
                payload.zuordnungsfall,
                bilanzierungsgebiet.as_deref(),
            ),
            fehler: None,
        },
    );

    info!(
        process_id = %anfrage.process_id,
        malo_id = %anfrage.malo_id,
        process = payload.process.name,
        outcome = ?entscheidung,
        "processd LF: decision"
    );

    // A resolved `E_0615` / `E_3008` answer needs its own opt-in: it accepts or
    // declines a § 36 / § 38 EnWG supply duty for a customer this supplier has
    // no contract with.
    //
    // A **Zustimmung** additionally needs the facts [`EogFakten`] names, which
    // the walk does not produce. Dispatching without them produces an
    // AHB-invalid 55014 / 44014, so the answer is queued instead, with the
    // missing fact named.
    let eog_fakten = (payload.process.walk == Walk::AnmeldungEog)
        .then(|| EogFakten::fuer(config, &payload.process, bilanzierungsgebiet.as_deref()));
    let eog_missing: Option<&str> = eog_fakten
        .as_ref()
        .filter(|_| entscheidung.ist_zustimmung())
        .and_then(EogFakten::fehlt);

    // The Zustimmung's facts, for an operator's decision to send: an escalated
    // E/G Anmeldung is approved with the operator's code alone, and a held
    // Ablehnung is overridden by the Bestätigung, so whichever slot of the
    // entry sends the Bestätigung starts from them. The facts that resolved
    // are frozen even when one did not — the operator states only the missing
    // one on the decision, and cannot replace one that resolved.
    let eog_vorbelegt = eog_fakten
        .as_ref()
        .map(|f| {
            let mut body = serde_json::json!({});
            f.schreibe(&mut body);
            body
        })
        .filter(|body| body.as_object().is_some_and(|m| !m.is_empty()));

    // A Strom 55017 of a verbrauchende Marktlokation (Bedingung `[480]`,
    // UTILMD AHB Strom 2.2 Kap. 8.1, S. 63) and every Gas 44017 (UTILMD AHB
    // Gas 1.2 Kap. 5.3, S. 33–34) state the LFA's Vorjahresverbrauch in `SG8
    // SEQ+Z01 SG9 QTY+Z09`: a billing figure no walk produces and no setting
    // holds. The Bestätigung waits for the operator with the figure owed — a
    // `null` under [`crate::pg::approval::VORJAHRESVERBRAUCH`] in the slot
    // that sends it.
    let owes_vorjahresverbrauch =
        schuldet_vorjahresverbrauch(payload.process.trigger_pid, anfrage.lokationsart);
    // An Ablehnung Kündigung states contract facts beside some codes. One
    // `vertragd` does not hold is the operator's to state on the release.
    let angaben_fehlen = match &entscheidung {
        LfEntscheidung::Antwort(a) if payload.process.walk == Walk::Kuendigung && !a.zustimmung => {
            angaben.fehlt(payload.process.trigger_pid, &a.code)
        }
        _ => Vec::new(),
    };
    let missing = eog_missing
        .map(ToOwned::to_owned)
        .or_else(|| {
            (owes_vorjahresverbrauch && entscheidung.ist_zustimmung())
                .then(|| "der Vorjahresverbrauch in kWh (SG9 QTY+Z09)".to_owned())
        })
        .or_else(|| {
            (!angaben_fehlen.is_empty()).then(|| {
                angaben_fehlen
                    .iter()
                    .map(|feld| crate::freigabe::vertragsangabe(feld))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        });
    let owed = || serde_json::json!({ crate::pg::approval::VORJAHRESVERBRAUCH: null });
    let vorbelegt = eog_vorbelegt.or_else(|| owes_vorjahresverbrauch.then(owed));

    let may_dispatch = config.auto_respond
        && missing.is_none()
        && (payload.process.walk != Walk::AnmeldungEog || config.eog_auto_respond);

    // `held` is a decided answer an operator has to release: approving sends
    // it as decided, rejecting sends the other cluster's command with the
    // operator's Antwortcode. Without one, both need the operator's code.
    let enqueue = async |reason: String,
                         held: Option<(&'static str, serde_json::Value)>|
           -> Result<(), sqlx::Error> {
        let entry = ApprovalQueueEntry::pending(
            anfrage.process_id,
            i32::try_from(payload.process.trigger_pid).unwrap_or(0),
            Some(anfrage.malo_id.clone()),
            format!(
                "{reason} (Antwortfrist {}: {})",
                payload.window.deadline, payload.window.source
            ),
            payload.window.expires_at,
            config.tenant.clone(),
            "lf-module",
        );
        let entry = match payload.entscheidungsbaum() {
            Some(baum) => entry.with_ebd(baum),
            None => entry,
        };
        let entry = match held {
            Some((command, body)) => {
                let other = if command == payload.process.bestaetigen {
                    payload.process.ablehnen
                } else {
                    payload.process.bestaetigen
                };
                let entry = entry
                    .with_commands(command, other, Some("LF"))
                    .with_answer_payload(body);
                match vorbelegt.clone() {
                    Some(fakten) if other == payload.process.bestaetigen => {
                        entry.with_reject_payload(fakten)
                    }
                    _ => entry,
                }
            }
            None => {
                let entry = entry.with_commands(
                    payload.process.bestaetigen,
                    payload.process.ablehnen,
                    Some("LF"),
                );
                match vorbelegt.clone() {
                    Some(fakten) => entry.with_answer_payload(fakten),
                    None => entry,
                }
            }
        };
        queue
            .enqueue(&entry)
            .await
            .inspect_err(|e| warn!(%e, "processd LF: failed to enqueue approval entry"))
    };

    match &entscheidung {
        LfEntscheidung::Antwort(antwort) => {
            if may_dispatch {
                dispatch_antwort(
                    makod,
                    payload.process,
                    anfrage,
                    antwort,
                    eog_fakten.as_ref(),
                    &angaben,
                )
                .await?;
            } else {
                // A Zustimmung that is not dispatchable for want of the EoG
                // facts is not frozen: what it lacks is what the operator
                // has to supply. One that owes only its Vorjahresverbrauch is
                // decided, and frozen with the figure marked owed.
                let held = eog_missing.is_none().then(|| {
                    let (command, mut body) = answer_payload(
                        payload.process,
                        anfrage,
                        antwort,
                        eog_fakten.as_ref(),
                        &angaben,
                    );
                    if owes_vorjahresverbrauch && antwort.zustimmung {
                        body[crate::pg::approval::VORJAHRESVERBRAUCH] = serde_json::Value::Null;
                    }
                    (command, body)
                });
                // auto_respond off means "an operator decides", not "nobody
                // answers": without a queue row the process goes unanswered and
                // unseen.
                enqueue(
                    format!(
                        "{} — {} für MaLo {} ist entschieden: {} {} ({})",
                        match (config.auto_respond, missing) {
                            (_, Some(fehlt)) => format!(
                                "{} nicht versandfähig, es fehlt {fehlt} — \
                                     bei der Freigabe angeben",
                                if antwort.zustimmung {
                                    "Zustimmung"
                                } else {
                                    "Ablehnung"
                                },
                            ),
                            (true, None) => "eog_auto_respond disabled".to_owned(),
                            (false, None) => "auto_respond disabled".to_owned(),
                        },
                        payload.process.name,
                        anfrage.malo_id,
                        if antwort.zustimmung {
                            "Zustimmung"
                        } else {
                            "Ablehnung"
                        },
                        antwort.code,
                        antwort.bedeutung,
                    ),
                    held,
                )
                .await?;
            }
        }
        LfEntscheidung::Eskalation {
            grund,
            pruefschritt,
        } => {
            warn!(
                process_id = %anfrage.process_id,
                malo_id = %anfrage.malo_id,
                ebd = payload.process.ebd,
                pruefschritt,
                %grund,
                "processd LF: escalated — creating approval_queue entry"
            );
            enqueue(
                format!(
                    "{} Prüfschritt {pruefschritt}: {grund}",
                    payload.process.ebd
                ),
                None,
            )
            .await?;
        }
    }

    Ok(true)
}

/// Run the walk this process is governed by.
#[must_use]
pub fn entscheide(
    payload: &LfAnfragePayload,
    lage: &LfVertragslage,
    zuordnung: &mako_pruefung::ZuordnungsLage,
) -> LfEntscheidung {
    let process = payload.process;
    let anfrage = &payload.anfrage;
    let gas = ist_gas(process.trigger_pid);
    match (process.walk, gas) {
        (Walk::Abmeldung, false) => mako_pruefung::pruefe_abmeldung(anfrage, lage),
        (Walk::Abmeldung, true) => mako_pruefung::pruefe_abmeldung_gas(anfrage, lage),
        (Walk::BeendigungZuordnung, false) => {
            mako_pruefung::pruefe_beendigung_zuordnung(anfrage, lage)
        }
        (Walk::BeendigungZuordnung, true) => {
            mako_pruefung::pruefe_abmeldungsanfrage_gas(anfrage, lage)
        }
        (Walk::Kuendigung, false) => mako_pruefung::pruefe_kuendigung(anfrage, lage),
        (Walk::Kuendigung, true) => mako_pruefung::pruefe_kuendigung_gas(anfrage, lage),
        // Strom only, and the one walk whose Anwendungsfall the message does
        // not state. Without it there is no EBD to put in DE 1131, so the
        // answer would name no tree at all.
        (Walk::ZuordnungLf, _) => {
            mako_pruefung::pruefe_zuordnung(anfrage, payload.zuordnungsfall, zuordnung)
        }
        (Walk::AnmeldungEog, false) => {
            mako_pruefung::pruefe_anmeldung_eog(anfrage, lage, &payload.eog_zustaendigkeit)
        }
        (Walk::AnmeldungEog, true) => {
            mako_pruefung::pruefe_anmeldung_eog_gas(anfrage, lage, &payload.eog_zustaendigkeit)
        }
    }
}

/// Send the resolved answer to `makod`.
///
/// The command is chosen by the Antwortcode's published Cluster, so a
/// Zustimmungscode can never be dispatched down the Ablehnung path.
async fn dispatch_antwort(
    makod: &MakodClient,
    process: LfAntwortProcess,
    anfrage: &LfAnfrage,
    antwort: &LfAntwort,
    eog_fakten: Option<&EogFakten>,
    angaben: &Kuendigungsangaben,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (command, payload) = answer_payload(process, anfrage, antwort, eog_fakten, angaben);
    let cmd = ForwardCommand {
        marktrolle: None,
        command: command.to_owned(),
        malo_id: Some(anfrage.malo_id.clone()),
        melo_id: None,
        payload,
    };
    makod
        .post_command(
            &format!("processd-lf-{}-{}", antwort.code, anfrage.process_id),
            &cmd,
        )
        .await
        .inspect_err(|e| warn!(%e, command, "processd LF: answer dispatch failed"))?;
    info!(
        process_id = %anfrage.process_id,
        command,
        antwort_code = %antwort.code,
        "processd LF: dispatched answer"
    );
    Ok(())
}

/// The command and body a resolved answer is sent as — by the automatic path,
/// and frozen on the approval queue when an operator has to release it.
///
/// `eog_fakten` are written on a Zustimmung only: the 55015 / 44015 Ablehnung
/// carries none of them. Of `angaben` an Ablehnung Kündigung takes what its
/// code states, and no other answer takes any.
#[must_use]
pub fn answer_payload(
    process: LfAntwortProcess,
    anfrage: &LfAnfrage,
    antwort: &LfAntwort,
    eog_fakten: Option<&EogFakten>,
    angaben: &Kuendigungsangaben,
) -> (&'static str, serde_json::Value) {
    let command = if antwort.zustimmung {
        process.bestaetigen
    } else {
        process.ablehnen
    };
    let mut payload = serde_json::json!({
        "process_id":   anfrage.process_id,
        "malo_id":      anfrage.malo_id,
        "antwort_code": antwort.code,
        "zustimmung":   antwort.zustimmung,
    });
    if let Some(ebd) = &antwort.ebd {
        payload["antwort_codeliste"] = serde_json::Value::String(ebd.clone());
    }
    if let Some(bemerkung) = &antwort.bemerkung {
        payload["bemerkung"] = serde_json::Value::String(bemerkung.clone());
    }
    // Its own key, not `bemerkung`: the Bilanzkreis a 55608 Zustimmung names
    // rides the Produktpaket (`SG8 SEQ+Z79` / `SG10 CAV+ZV4`), while the UTILMD
    // AHB admits `SG4 FTX+ACB` on the 55609 Ablehnung only.
    if let Some(bilanzkreis) = &antwort.bilanzkreis {
        payload["bilanzkreis"] = serde_json::Value::String(bilanzkreis.clone());
    }
    // An Ablehnung Kündigung names its dates by what they are, never as the one
    // `termin` of a Bestätigung.
    let ablehnung_kuendigung = process.walk == Walk::Kuendigung && !antwort.zustimmung;
    if ablehnung_kuendigung
        && let Ok(serde_json::Value::Object(felder)) =
            serde_json::to_value(angaben.clone().fuer(process.trigger_pid, &antwort.code))
        && let Some(body) = payload.as_object_mut()
    {
        body.extend(felder);
    }
    // Of the Gas answers, only the Bestätigung 44011 and 44017 states a date
    // of the LFA's own (UTILMD AHB Gas 1.2 Kap. 5.7 and 5.3); the other Gas
    // doors refuse the key.
    let traegt_termin = !command.starts_with("geli.") && !ablehnung_kuendigung
        || matches!(
            command,
            mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_BESTAETIGEN
                | mako_markt::commands::GELI_KUENDIGUNG_BESTAETIGEN
        );
    if let Some(termin) = antwort.termin.filter(|_| traegt_termin) {
        payload["termin"] = serde_json::Value::String(
            termin
                .format(time::macros::format_description!("[year][month][day]"))
                .unwrap_or_default(),
        );
    }
    if let Some(fakten) = eog_fakten.filter(|_| antwort.zustimmung) {
        fakten.schreibe(&mut payload);
    }
    (command, payload)
}

/// Fetch the contract for a MaLo as of the Nachrichteneingang, or `None` when
/// `vertragd` is not configured or has no contract on file.
///
/// A transport failure is deliberately *not* an error: the walk then reaches an
/// unknown fact and escalates, which is the right outcome for "we could not
/// find out". Returning `Err` would instead make the fan-out retry an event
/// whose answer window may be minutes wide.
async fn fetch_vertrag(
    config: &LfModuleConfig,
    malo_id: &str,
    eingang: Date,
    kunde_name: Option<&str>,
) -> Option<serde_json::Value> {
    use secrecy::ExposeSecret;

    let base = config.vertragd_url.as_ref()?;
    // `E_0614` Prüfschritt 70 measures the Kündigungsfrist „unter
    // Berücksichtigung des **Eingangsdatums der Kündigung**", not from the day
    // the answer happens to be computed. Across a month boundary the two differ
    // by a whole notice period, and the answer would state a date the LFN did
    // not ask about.
    //
    // `kunde` is the `SG12 NAD+Z09` „Kunde des LF" of the request. `E_0624`
    // Prüfschritt 50 compares it against the contract holder, and only
    // `vertragd` knows the latter — so the comparison happens there and comes
    // back as `kunde_identisch_mit_anfrage`.
    let url = format!(
        "{}/api/v1/vertraege/by-malo/{malo_id}",
        base.trim_end_matches('/')
    );
    let mut query: Vec<(&str, String)> = vec![("stichtag", eingang.to_string())];
    if let Some(kunde) = kunde_name {
        query.push(("kunde", kunde.to_owned()));
    }
    let mut req = reqwest::Client::new().get(&url).query(&query);
    if let Some(key) = &config.vertragd_api_key {
        req = req.bearer_auth(key.expose_secret());
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => resp.json().await.ok(),
        Ok(resp) => {
            if resp.status() != reqwest::StatusCode::NOT_FOUND {
                warn!(
                    status = %resp.status(), malo_id,
                    "processd LF: vertragd lookup failed — contract facts stay unknown \
                     and the decision escalates"
                );
            }
            None
        }
        Err(e) => {
            warn!(%e, malo_id, "processd LF: vertragd unreachable — the decision escalates");
            None
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// Whether the Bestätigung of `trigger_pid` states the LFA's Vorjahresverbrauch:
/// a Strom 55017 at a verbrauchende Marktlokation (`[480]`, UTILMD AHB Strom
/// 2.2 Kap. 8.1, S. 63) and every Gas 44017 (UTILMD AHB Gas 1.2 Kap. 5.3,
/// S. 33–34).
fn schuldet_vorjahresverbrauch(trigger_pid: u32, lokationsart: Option<Lokationsart>) -> bool {
    (trigger_pid == KUENDIGUNG.trigger_pid && lokationsart == Some(Lokationsart::VerbrauchendeMalo))
        || trigger_pid == KUENDIGUNG_GAS.trigger_pid
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_markt::domain::MaloId;
    use time::macros::{date, datetime};

    /// Two Bilanzierungsgebiete (`Y`-type EICs): the one a table row names,
    /// and one it does not.
    const BG_EON: &str = "11YN-BG-EON----A";
    const BG_OTHER: &str = "11YN-BG-OTHER--3";

    const OWN: &str = "9900357000028";

    /// This deployment as a Lieferant: [`OWN`] in Strom.
    fn eigen() -> crate::config::Identitaet {
        crate::config::Identitaet {
            lf: vec![OWN.to_owned()],
            ..Default::default()
        }
    }

    fn make_vs(status: LieferStatus, lf_mp_id: Option<&str>) -> VersorgungsStatusRecord {
        VersorgungsStatusRecord {
            unmeasured_applications: vec![],
            malo_id: "51238696012".parse::<MaloId>().expect("valid MaLo"),
            lieferstatus: status,
            zuordnungen: lf_mp_id
                .map(|lf| {
                    vec![mako_markt::repository::LfZuordnung::ganz(
                        lf,
                        mako_markt::repository::ZuordnungsStatus::Aktiv,
                    )]
                })
                .unwrap_or_default(),
            lieferende: None,
            msb_mp_id: None,
            nb_mp_id: "9900000000001".to_owned(),
            eog_seit: None,
            last_process_id: None,
            updated_at: time::OffsetDateTime::now_utc(),
            tenant: "9900000000002".to_owned(),
            version: 1,
        }
    }

    /// The 55010 request the `E_0624` tests share — a Wechsel to 2026-09-01
    /// on a verbrauchende Marktlokation.
    fn beendigung_anfrage() -> LfAnfrage {
        LfAnfragePayload::parse(&event(
            55_010,
            serde_json::json!({
                "transaktionsgrund": "E03",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260901",
            }),
        ))
        .expect("parses")
        .anfrage
    }

    fn event(pid: u32, extra: serde_json::Value) -> serde_json::Value {
        let mut data = serde_json::json!({ "malo_id": "51238696012" });
        // `SG4 DTM+154` is Muss on a 55010 and `E_0624` Prüfschritt 5 measures
        // its first Frist from it, so every 55010 fixture carries one — the ÜT
        // of the event day, which is inside the window.
        if pid == 55_607 {
            data["process_date"] = serde_json::json!("20260821");
        }
        if pid == 55_010
            && let Some(d) = data.as_object_mut()
        {
            d.insert("uet_lieferanmeldung".to_owned(), "20260820".into());
        }
        if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                d.insert(k.clone(), v.clone());
            }
        }
        serde_json::json!({
            "makopid": pid,
            "subject": Uuid::nil().to_string(),
            "time": "2026-08-20T09:00:00Z",
            "data": data,
        })
    }

    /// Every answerable PID must parse.
    #[test]
    fn every_answerable_pid_is_routed() {
        for p in lf_antwort_processes() {
            let parsed = LfAnfragePayload::parse(&event(p.trigger_pid, serde_json::json!({})));
            assert!(
                parsed.is_some(),
                "PID {} ({}) is not routed",
                p.trigger_pid,
                p.name
            );
        }
    }

    /// A PID belonging to another module is not ours.
    #[test]
    fn a_foreign_pid_is_declined() {
        assert!(LfAnfragePayload::parse(&event(55_001, serde_json::json!({}))).is_none());
        // 55008 is the *answer* to 55007, never an inbound trigger.
        assert!(LfAnfragePayload::parse(&event(55_008, serde_json::json!({}))).is_none());
    }

    /// The Transaktionsgrundergänzung selects the branch, and therefore the
    /// code range.
    #[test]
    fn the_ergaenzung_selects_the_lokationsart() {
        let p = LfAnfragePayload::parse(&event(
            55_007,
            serde_json::json!({ "transaktionsgrund_ergaenzung": "ZW5" }),
        ))
        .expect("parses");
        assert_eq!(p.anfrage.lokationsart, Some(Lokationsart::Tranche));
    }

    /// A message without the Ergänzung has no branch, and the two branches
    /// answer from different code ranges. It stays unknown and the walk
    /// escalates rather than picking one.
    #[test]
    fn a_missing_ergaenzung_is_not_a_verbrauchende_malo() {
        let p = LfAnfragePayload::parse(&event(55_007, serde_json::json!({}))).expect("parses");
        assert_eq!(p.anfrage.lokationsart, None);
        let d = entscheide(&p, &LfVertragslage::default(), &Default::default());
        assert!(d.ist_eskalation(), "{d:?}");
    }

    /// The Zuordnungsermächtigung is granted per Bilanzierungsgebiet, so the row
    /// naming the Marktlokation's own BG wins over the fallback row.
    #[test]
    fn the_bilanzkreis_is_picked_per_bilanzierungsgebiet_and_regime() {
        let table = vec![
            BilanzkreisEintrag {
                sparte: Sparte::Strom,
                bilanzierungsgebiet: None,
                eeg: vec!["BK-FALLBACK-EEG".into()],
                kwkg: vec!["BK-FALLBACK-KWKG".into()],
                standard: vec!["BK-FALLBACK-STD".into()],
            },
            BilanzkreisEintrag {
                sparte: Sparte::Strom,
                bilanzierungsgebiet: Some(BG_EON.into()),
                eeg: vec!["BK-EON-EEG".into()],
                kwkg: vec![],
                standard: vec!["BK-EON-STD".into()],
            },
        ];
        let eeg = Some(mako_pruefung::ZuordnungsFall::EegMitDvPflicht);
        let ordinary = Some(mako_pruefung::ZuordnungsFall::KwkgNichtTranchiert);

        assert_eq!(
            resolve_bilanzkreis(&table, eeg, Some(BG_EON)).as_deref(),
            Some("BK-EON-EEG")
        );
        assert_eq!(
            resolve_bilanzkreis(&table, ordinary, Some(BG_EON)).as_deref(),
            Some("BK-EON-STD")
        );
        // A Bilanzierungsgebiet with no row of its own falls back, as does an
        // unknown one.
        assert_eq!(
            resolve_bilanzkreis(&table, eeg, Some(BG_OTHER)).as_deref(),
            Some("BK-FALLBACK-EEG")
        );
        assert_eq!(
            resolve_bilanzkreis(&table, eeg, None).as_deref(),
            Some("BK-FALLBACK-EEG")
        );
    }

    /// **Fall 1 covers two regimes, so the deployment has to have picked one.**
    /// `E_0603`'s Sequenzdiagramm is „EEG-Marktlokation ohne DV-Pflicht **bzw.**
    /// KWKG-Marktlokation ohne DV-Pflicht", and the Anwendungsfall alone does
    /// not say which. A row declaring a BK for exactly one of the two has
    /// stated it; a row declaring both leaves it genuinely open, and the
    /// Veräußerungsform that would settle it lives in the EEG-/KWKG-Register.
    #[test]
    fn fall_one_resolves_only_when_the_deployment_declared_one_regime() {
        let eeg_only = vec![BilanzkreisEintrag {
            bilanzierungsgebiet: None,
            eeg: vec!["BK-EEG".into()],
            ..BilanzkreisEintrag::leer(Sparte::Strom)
        }];
        assert_eq!(
            resolve_bilanzkreis(
                &eeg_only,
                Some(mako_pruefung::ZuordnungsFall::EegOhneDvPflicht),
                None
            )
            .as_deref(),
            Some("BK-EEG")
        );

        let kwkg_only = vec![BilanzkreisEintrag {
            bilanzierungsgebiet: None,
            kwkg: vec!["BK-KWKG".into()],
            ..BilanzkreisEintrag::leer(Sparte::Strom)
        }];
        assert_eq!(
            resolve_bilanzkreis(
                &kwkg_only,
                Some(mako_pruefung::ZuordnungsFall::EegOhneDvPflicht),
                None
            )
            .as_deref(),
            Some("BK-KWKG"),
            "the kwkg column must be reachable — it was dead before"
        );

        let both = vec![BilanzkreisEintrag {
            bilanzierungsgebiet: None,
            eeg: vec!["BK-EEG".into()],
            kwkg: vec!["BK-KWKG".into()],
            ..BilanzkreisEintrag::leer(Sparte::Strom)
        }];
        assert_eq!(
            resolve_bilanzkreis(
                &both,
                Some(mako_pruefung::ZuordnungsFall::EegOhneDvPflicht),
                None
            ),
            None,
            "two regimes on file is exactly the case E_0603 cannot decide"
        );
    }

    /// **Several authorised BKs is a choice, not a default.** MaBiS Kap. 10.2.1
    /// lets the BKV authorise more than one BK for the same (ZRT, BG, LF); the
    /// supplier picks. Picking the first in code would invent that decision.
    #[test]
    fn several_authorised_bilanzkreise_are_an_operator_choice() {
        let table = vec![BilanzkreisEintrag {
            bilanzierungsgebiet: None,
            eeg: vec!["BK-EEG-A".into(), "BK-EEG-B".into()],
            ..BilanzkreisEintrag::leer(Sparte::Strom)
        }];
        assert_eq!(
            resolve_bilanzkreis(
                &table,
                Some(mako_pruefung::ZuordnungsFall::EegMitDvPflicht),
                None
            ),
            None
        );
    }

    /// The other three ways the Bilanzkreis stays unknown. Reaching for a
    /// plausible neighbour books generation into a balancing circle that will
    /// not settle it, or into one the BKV never authorised.
    #[test]
    fn an_unresolvable_bilanzkreis_is_none_rather_than_a_neighbour() {
        let table = vec![BilanzkreisEintrag {
            bilanzierungsgebiet: Some(BG_EON.into()),
            eeg: vec!["BK-EON-EEG".into()],
            ..BilanzkreisEintrag::leer(Sparte::Strom)
        }];

        // The matching row lists no BK for this regime, and there is no fallback.
        assert_eq!(
            resolve_bilanzkreis(
                &table,
                Some(mako_pruefung::ZuordnungsFall::KwkgNichtTranchiert),
                Some(BG_EON)
            ),
            None
        );
        // No Anwendungsfall at all.
        assert_eq!(resolve_bilanzkreis(&table, None, Some(BG_EON)), None);
    }

    #[test]
    fn generation_assignment_operator_window_uses_the_original_receipt_and_start() {
        for (start, due) in [
            ("20260821", time::macros::datetime!(2026-08-20 13:00 UTC)),
            ("20260820", time::macros::datetime!(2026-08-21 13:00 UTC)),
        ] {
            let p =
                LfAnfragePayload::parse(&event(55_607, serde_json::json!({"process_date":start})))
                    .unwrap();
            assert_eq!(p.window.deadline, due);
            assert_eq!(
                p.window.expires_at,
                due - mako_fristen::antwort::OPERATOR_HEADROOM
            );
        }
        assert!(
            LfAnfragePayload::parse(&event(55_607, serde_json::json!({"process_date":null})))
                .is_none()
        );
    }

    /// 55607 is answered by the LFN, and it is the one process where missing
    /// the Frist does not simply lapse: the NB assigns the supplier anyway.
    /// Without the Anwendungsfall there is no EBD for DE 1131, so it escalates
    /// — with the 15:00-Uhr window attached, which is the point of routing it
    /// here at all.
    #[test]
    fn an_ankuendigung_zuordnung_without_its_anwendungsfall_escalates() {
        let p = LfAnfragePayload::parse(&event(
            55_607,
            serde_json::json!({ "transaktionsgrund_ergaenzung": "ZW3" }),
        ))
        .expect("parses");
        assert_eq!(p.process.trigger_pid, 55_607);
        assert!(p.window.is_regulatory, "55607 has a published window");

        let d = entscheide(
            &p,
            &LfVertragslage::default(),
            &mako_pruefung::ZuordnungsLage {
                bilanzkreis: Some("11XBK-EEG------Q".to_owned()),
                fehler: None,
            },
        );
        assert!(d.ist_eskalation(), "{d:?}");
    }

    /// Named the Anwendungsfall and the Bilanzkreis, it answers `A01` from that
    /// Fall's own EBD, and the Bilanzkreis rides the answer.
    #[test]
    fn a_named_anwendungsfall_answers_a01_with_its_bilanzkreis() {
        let p = LfAnfragePayload::parse(&event(
            55_607,
            serde_json::json!({
                "transaktionsgrund_ergaenzung": "ZW3",
                "anwendungsfall": "E_0604",
            }),
        ))
        .expect("parses");
        let d = entscheide(
            &p,
            &LfVertragslage::default(),
            &mako_pruefung::ZuordnungsLage {
                bilanzkreis: Some("11XBK-EEG------Q".to_owned()),
                fehler: None,
            },
        );
        let a = d.as_antwort().expect("answer");
        assert_eq!(a.code, "A01");
        assert!(a.zustimmung);
        assert_eq!(a.ebd.as_deref(), Some("E_0604"));
        assert_eq!(
            a.bilanzkreis.as_deref(),
            Some("11XBK-EEG------Q"),
            "the Bilanzkreis has its own slot; FTX+ACB is 55609-only"
        );
        assert!(a.bemerkung.is_none());
    }

    /// The producer and the consumer must agree, and only a round trip
    /// through the real builder proves it. Building the event by hand in the
    /// test is what let the two drift: `serde_json` writes an absent `Option`
    /// as `null`, and `Value::Null.is_some()` is `true`.
    ///
    /// A Kündigung to a **fixed** date (`SG4 DTM+93`) must arrive as
    /// [`Terminart::Fix`], because that is the only branch `E_0614`
    /// Prüfschritt 60 lets the LFA refuse for Vertragsbindung.
    #[test]
    fn a_fixed_date_survives_the_round_trip_from_the_producer() {
        let vorgang = LfVorgangsdaten {
            transaktionsgrund: Some("E03".to_owned()),
            transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
            vorgangsnummer: Some("NNV1234".to_owned()),
            uet_lieferanmeldung: None,
            naechstmoeglicher_termin: None,
            ..LfVorgangsdaten::default()
        };
        let payload = vorgang
            .process_initiated(
                mako_engine::types::Pruefidentifikator::new(55_016).expect("valid PID"),
                &mako_engine::types::MaLo::new("51238696012"),
                &mako_engine::types::MarktpartnerCode::new("9900357000004"),
                &mako_engine::types::MarktpartnerCode::new(OWN),
                "20260901",
                &serde_json::Value::Null,
            )
            .payload
            .clone();

        let p = LfAnfragePayload::parse(&event(55_016, payload)).expect("parses");
        assert_eq!(p.anfrage.terminart, Terminart::Fix);
        assert_eq!(p.anfrage.vorgangsnummer.as_deref(), Some("NNV1234"));
        assert_eq!(p.anfrage.transaktionsgrund.as_deref(), Some("E03"));
        assert_eq!(
            p.anfrage.lokationsart,
            Some(Lokationsart::VerbrauchendeMalo)
        );
    }

    /// And the Gas twin, built by the *other* workflow crate, must parse the
    /// same way — one contract, two Festlegungen. A Gas payload missing the
    /// Ergänzung escalates every 44016 at Prüfschritt 10.
    #[test]
    fn the_gas_producer_publishes_the_same_contract() {
        let vorgang = LfVorgangsdaten {
            transaktionsgrund: Some("E03".to_owned()),
            transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
            vorgangsnummer: Some("GASV1".to_owned()),
            uet_lieferanmeldung: None,
            naechstmoeglicher_termin: Some("20261231".to_owned()),
            ..LfVorgangsdaten::default()
        };
        let payload = vorgang
            .process_initiated(
                mako_engine::types::Pruefidentifikator::new(44_016).expect("valid PID"),
                &mako_engine::types::MaLo::new("51238696012"),
                &mako_engine::types::MarktpartnerCode::new("9900357000004"),
                &mako_engine::types::MarktpartnerCode::new(OWN),
                "20261231",
                &serde_json::json!({ "bilanzierungsmethode": "SLP" }),
            )
            .payload
            .clone();

        let p = LfAnfragePayload::parse(&event(44_016, payload)).expect("parses");
        assert_eq!(p.anfrage.terminart, Terminart::Naechstmoeglich);
        assert_eq!(
            p.anfrage.lokationsart,
            Some(Lokationsart::VerbrauchendeMalo)
        );
        assert_eq!(p.anfrage.vorgangsnummer.as_deref(), Some("GASV1"));
    }

    /// `SG4 DTM+471` is the ordinary LFW24 Kündigung, and `E_0614` confirms it
    /// even inside a Vertragsbindung — the LFA answers with the date it
    /// determined.
    #[test]
    fn a_kuendigung_zum_naechstmoeglichen_termin_is_confirmed() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let payload = LfAnfragePayload::parse(&event(
            55_016,
            serde_json::json!({
                "transaktionsgrund_ergaenzung": "ZW4",
                "naechstmoeglicher_termin": "20260901",
            }),
        ))
        .expect("parses");
        assert_eq!(payload.anfrage.terminart, Terminart::Naechstmoeglich);

        let lage = apply_vertrag(
            lage_from_versorgung(&payload.anfrage, Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": serde_json::Value::Null },
                "naechstmoeglicher_kuendigungstermin": "2026-12-31",
            }),
            payload.anfrage.termin,
        );

        let d = entscheide(&payload, &lage, &Default::default());
        let a = d.as_antwort().expect("answer");
        assert_eq!(a.code, "A09");
        assert!(a.zustimmung, "refusing this blocks every LFW24 switch");
        assert_eq!(a.termin, Some(date!(2027 - 01 - 01)));
    }

    /// The ordinary Stilllegung decides its own Vorlauffrist instead of
    /// escalating: both dates are in the message.
    #[test]
    fn a_verbrauchende_abmeldung_evaluates_its_own_vorlauffrist() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let payload = LfAnfragePayload::parse(&event(
            55_007,
            serde_json::json!({
                "transaktionsgrund": "Z33",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20261201",
            }),
        ))
        .expect("parses");
        let lage = lage_from_versorgung(&payload.anfrage, Some(&vs), &eigen());
        assert_eq!(lage.vorlauffrist_eingehalten, Bekannt::Ja);

        assert_eq!(
            abmeldung_vorlauffrist(&payload.anfrage, Some(Date::MIN)),
            Bekannt::Unbekannt,
            "an unrepresentable cutoff leaves the decision with the operator"
        );

        // Announced the day before the Zuordnungsende: far too late.
        let late = LfAnfragePayload::parse(&event(
            55_007,
            serde_json::json!({
                "transaktionsgrund": "Z33",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260821",
            }),
        ))
        .expect("parses");
        let lage = lage_from_versorgung(&late.anfrage, Some(&vs), &eigen());
        assert_eq!(lage.vorlauffrist_eingehalten, Bekannt::Nein);
        assert_eq!(
            entscheide(&late, &lage, &Default::default())
                .as_antwort()
                .expect("answer")
                .code,
            "A03"
        );
    }

    /// An erzeugende Marktlokation might be an EEG one, whose window is a month
    /// rather than a day. `marktd` does not record it, so the check stays
    /// unknown instead of applying the looser window.
    #[test]
    fn an_erzeugende_abmeldung_keeps_escalating_its_vorlauffrist() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let payload = LfAnfragePayload::parse(&event(
            55_007,
            serde_json::json!({
                "transaktionsgrund": "Z33",
                "transaktionsgrund_ergaenzung": "ZW3",
                "lieferende": "20261201",
            }),
        ))
        .expect("parses");
        let lage = lage_from_versorgung(&payload.anfrage, Some(&vs), &eigen());
        assert_eq!(lage.vorlauffrist_eingehalten, Bekannt::Unbekannt);
    }

    /// A supplier that does not hold the MaLo cannot state a contract position
    /// on it: the walk escalates rather than agreeing.
    #[test]
    fn a_malo_we_do_not_supply_escalates() {
        let vs = make_vs(LieferStatus::Beliefert, Some("9900999000001"));
        let lage = lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen());
        assert!(!lage.beliefert);
        assert_eq!(lage.zuordnung_am_folgetag, Bekannt::Nein);
    }

    /// An unknown MaLo leaves every fact unknown — and `Default` must not be a
    /// set of convenient `false`s.
    #[test]
    fn an_unknown_malo_leaves_the_facts_unknown() {
        let lage = lage_from_versorgung(&beendigung_anfrage(), None, &eigen());
        assert_eq!(lage.vertragsbindung_am_folgetag, Bekannt::Unbekannt);
        assert_eq!(lage.kunde_identisch, Bekannt::Unbekannt);
        assert_eq!(lage.zuordnung_am_folgetag, Bekannt::Unbekannt);
    }

    /// Without contract facts a Beendigung der Zuordnung escalates. Agreeing
    /// would release a customer the supplier may still hold under contract.
    #[test]
    fn without_contract_facts_a_beendigung_escalates_rather_than_agreeing() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let lage = lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen());
        let payload = LfAnfragePayload::parse(&event(
            55_010,
            serde_json::json!({
                "transaktionsgrund": "E03",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260901",
            }),
        ))
        .expect("parses");

        let d = entscheide(&payload, &lage, &Default::default());
        assert!(
            d.ist_eskalation(),
            "a supplier with no contract data must not agree to release a customer: {d:?}"
        );
    }

    /// With the contract on file and a Vertragsbindung, the answer is `A35`.
    #[test]
    fn a_running_contract_answers_a35() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({ "vertrag": { "vertragsende": "2027-12-31" } }),
            termin,
        );
        let payload = LfAnfragePayload::parse(&event(
            55_010,
            serde_json::json!({
                "transaktionsgrund": "E03",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260901",
            }),
        ))
        .expect("parses");

        let d = entscheide(&payload, &lage, &Default::default());
        let a = d.as_antwort().expect("answer");
        assert_eq!(a.code, "A35");
        assert!(!a.zustimmung);
        assert_eq!(a.ebd.as_deref(), Some("E_0624"));
    }

    /// A contract ending before the requested date releases the MaLo — `A36`.
    #[test]
    fn a_contract_ending_first_answers_a36() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({ "vertrag": { "vertragsende": "2026-08-31" } }),
            termin,
        );
        let payload = LfAnfragePayload::parse(&event(
            55_010,
            serde_json::json!({
                "transaktionsgrund": "E03",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260901",
            }),
        ))
        .expect("parses");

        let d = entscheide(&payload, &lage, &Default::default());
        assert_eq!(d.as_antwort().expect("answer").code, "A36");
        assert!(d.ist_zustimmung());
    }

    /// A Kündigung to a date before the next admissible one is a
    /// Vertragsbindung even when the contract has no stored end date.
    #[test]
    fn notice_before_the_next_admissible_date_is_a_vertragsbindung() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": serde_json::Value::Null },
                "naechstmoeglicher_kuendigungstermin": "2026-12-31",
            }),
            termin,
        );
        assert_eq!(lage.vertragsbindung_am_folgetag, Bekannt::Ja);
        // …and the date lands in its own field. Writing it into `vertragsende`
        // made `E_0614` answer `A05` („bereits in der Zukunft beendet") for
        // every contract that was merely still running.
        assert_eq!(lage.vertragsende, None);
        assert_eq!(
            lage.naechstmoeglicher_kuendigungstermin,
            Some(date!(2027 - 01 - 01))
        );
    }

    /// **Three dates, three questions.** `vertragd` distinguishes a recorded
    /// termination (`kuendigung_zum`) from the agreed end of the Laufzeit
    /// (`vertragsende`), and `E_0614` reads only the first: `A03` is „bereits
    /// **gekündigt**", `A05` „bereits in der Zukunft **beendet**". A fixed-term
    /// contract that merely expires has been cancelled by nobody.
    #[test]
    fn the_laufzeitende_is_not_a_recorded_termination() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": {
                    // The Laufzeit ends as the requested day begins …
                    "vertragsende": "2026-08-31",
                    // … but nobody has terminated anything.
                    "kuendigung_zum": serde_json::Value::Null,
                },
                "naechstmoeglicher_kuendigungstermin": "2026-08-31",
            }),
            termin,
        );
        assert_eq!(lage.vertragsende, None, "no termination is on file");
        assert_eq!(
            lage.vertragsbindung_am_folgetag,
            Bekannt::Nein,
            "the Vertragsverhältnis does not survive its own Laufzeitende"
        );
        assert_eq!(lage.vertrag_vorhanden, Bekannt::Ja);

        // A real termination *does* land in `vertragsende`.
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": "2027-12-31", "kuendigung_zum": "2026-08-31" },
            }),
            termin,
        );
        assert_eq!(lage.vertragsende, Some(date!(2026 - 09 - 01)));
    }

    /// Without `vertragd` no contract row comes back, and „no record" is not
    /// „no contract": `E_0614` Prüfschritt 500 escalates instead of answering
    /// `A18`.
    #[test]
    fn a_missing_contract_row_leaves_the_existence_unknown() {
        let lage = lage_from_versorgung(&beendigung_anfrage(), None, &eigen());
        assert_eq!(lage.vertrag_vorhanden, Bekannt::Unbekannt);
    }

    /// `E_0624` Prüfschritt 50 („Ist der Kunde aus der Anfrage identisch mit
    /// dem Kunden beim LFA?") gates `A32`/`A33`/`A34`, and the name it compares
    /// is on the wire: `SG12 NAD+Z09`, Muss on a 55010 under Bedingung `[279]`
    /// and „Kundenname aus Anmeldung Lieferant neu" under `[572]`.
    #[test]
    fn the_requesting_customer_reaches_the_decision() {
        let payload = LfAnfragePayload::parse(&event(
            55_010,
            serde_json::json!({
                "transaktionsgrund": "E01",
                "transaktionsgrund_ergaenzung": "ZW4",
                "lieferende": "20260901",
                "kunde_name": "Mustermann Erika",
                "kunde_namensformat": "Z01",
                "lfn_mp_id": "9900357000004",
            }),
        ))
        .expect("parses");
        assert_eq!(payload.kunde_name.as_deref(), Some("Mustermann Erika"));

        // `vertragd` answered „same customer" → this is not an Einzug: `A32`.
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let lage = apply_vertrag(
            lage_from_versorgung(&payload.anfrage, Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": serde_json::Value::Null },
                "naechstmoeglicher_kuendigungstermin": "2026-09-01",
                "kunde_identisch_mit_anfrage": true,
            }),
            payload.anfrage.termin,
        );
        assert_eq!(lage.kunde_identisch, Bekannt::Ja);
        assert_eq!(
            entscheide(&payload, &lage, &Default::default())
                .as_antwort()
                .expect("answer")
                .code,
            "A32"
        );
    }

    /// A running contract whose notice period is met by the requested date is
    /// confirmed, not refused for Vertragsbindung — the § 20a EnWG case.
    #[test]
    fn a_terminable_fixed_date_kuendigung_is_confirmed() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": serde_json::Value::Null },
                "naechstmoeglicher_kuendigungstermin": "2026-08-31",
            }),
            termin,
        );
        let payload = LfAnfragePayload::parse(&event(
            55_016,
            serde_json::json!({
                "transaktionsgrund": "E03",
                "transaktionsgrund_ergaenzung": "ZW4",
                "termin": "20260901",
            }),
        ))
        .expect("parses");
        let d = entscheide(&payload, &lage, &Default::default());
        assert_eq!(d.as_antwort().expect("answer").code, "A09");
        assert!(d.ist_zustimmung());
    }

    /// The 55607 Anwendungsfall is a **wire fact**: `SG4 STS+7` DE 9013
    /// element 3 carries `ZW8`…`ZX1`, which the AHB maps onto `E_0603`–`E_0606`.
    /// It is a different code space from the `ZW3`/`ZW4`/`ZW5`/`ZAP`
    /// Lokationsart the other LF-answered Vorgänge put in the same element.
    #[test]
    fn the_55607_anwendungsfall_comes_off_the_wire() {
        for (code, ebd) in [
            ("ZW8", "E_0603"),
            ("ZW9", "E_0604"),
            ("ZX0", "E_0605"),
            ("ZX1", "E_0606"),
        ] {
            let p = LfAnfragePayload::parse(&event(
                55_607,
                serde_json::json!({ "transaktionsgrund_ergaenzung": code }),
            ))
            .expect("parses");
            let d = entscheide(
                &p,
                &LfVertragslage::default(),
                &mako_pruefung::ZuordnungsLage {
                    bilanzkreis: Some("11XBK-EEG------Q".to_owned()),
                    fehler: None,
                },
            );
            let a = d.as_antwort().unwrap_or_else(|| panic!("{code}: {d:?}"));
            assert_eq!(a.ebd.as_deref(), Some(ebd));
            assert_eq!(a.bilanzkreis.as_deref(), Some("11XBK-EEG------Q"));
        }
    }

    /// The E/G Anmeldung (55013 / 44013) is routed: without a descriptor an
    /// inbound statutory assignment produces no answer *and* no queue entry,
    /// and its 15:00-Uhr-am-ÜT Frist lapses unseen.
    #[test]
    fn the_eog_anmeldung_is_routed_and_escalates_without_a_declared_netzgebiet() {
        for pid in [55_013_u32, 44_013] {
            let p = LfAnfragePayload::parse(&event(
                pid,
                serde_json::json!({ "transaktionsgrund_ergaenzung": "ZW4" }),
            ));
            let Some(p) = p else {
                // Only the Sparte this build carries is routed.
                continue;
            };
            assert!(p.window.deadline > p.anfrage.eingang, "the Frist is live");
            let d = entscheide(&p, &LfVertragslage::default(), &Default::default());
            assert!(
                d.ist_eskalation(),
                "PID {pid} must escalate without a declared Grundversorgungsgebiet: {d:?}"
            );
        }
    }

    fn eog_cfg() -> LfModuleConfig {
        LfModuleConfig {
            marktd_url: String::new(),
            marktd_api_key: SecretString::from(String::new()),
            vertragd_url: None,
            vertragd_api_key: None,
            identitaet: eigen(),
            tenant: "t".to_owned(),
            auto_respond: false,
            bilanzkreise: Vec::new(),
            grundversorgungs_netzgebiete: vec!["9900000000001".to_owned()],
            eog_auto_respond: false,
            eog_versorgungsart: None,
            eog_abrechnungsintervall_monate: None,
        }
    }

    /// A 55013 received Thu 20.08.2026 11:00 Uhr for a Zuordnungsbeginn
    /// Fri 21.08.2026 — inside GPKE Teil 2 Kap. 2.3.2.2 Nr. 1 Frist I.
    fn eog_payload(extra: serde_json::Value) -> Option<LfAnfragePayload> {
        let mut data = serde_json::json!({
            "transaktionsgrund_ergaenzung": "ZW4",
            "transaktionsgrund": "Z36",
            "process_date": "2026-08-21",
        });
        if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                d.insert(k.clone(), v.clone());
            }
        }
        LfAnfragePayload::parse(&event(55_013, data))
    }

    /// A declared Netzgebiet resolves Prüfschritt 20.
    #[test]
    fn a_declared_netzgebiet_resolves_the_eog_zustaendigkeit() {
        let Some(p) = eog_payload(serde_json::json!({})) else {
            return;
        };
        let cfg = eog_cfg();
        let vs = make_vs(LieferStatus::Unbeliefert, None);
        let z = eog_zustaendigkeit(&cfg, Some(&vs), &p.anfrage, Some("NSP"));
        assert_eq!(z.zustaendig, Some(true), "the MaLo's NB is our Netzgebiet");

        let mut other = make_vs(LieferStatus::Unbeliefert, None);
        other.nb_mp_id = "9911111111111".to_owned();
        assert_eq!(
            eog_zustaendigkeit(&cfg, Some(&other), &p.anfrage, Some("NSP")).zustaendig,
            Some(false)
        );

        // Undeclared: neither answer is available.
        let empty = LfModuleConfig {
            grundversorgungs_netzgebiete: Vec::new(),
            ..cfg
        };
        assert_eq!(
            eog_zustaendigkeit(&empty, Some(&vs), &p.anfrage, Some("NSP")).zustaendig,
            None
        );
    }

    /// A 55013 the records settle is decided, not escalated: inside its Frist
    /// (Prüfschritt 30) for an unsupplied Marktlokation in Niederspannung in
    /// this Grundversorger's Netzgebiet, the § 38 Abs. 1 EnWG Ersatzversorgung
    /// holds (Prüfschritt 50) and `E_0615` agrees with `A09` (EBD 4.3 Kap.
    /// 6.7.1, S. 89).
    #[test]
    fn a_decidable_55013_is_decided() {
        let Some(p) = eog_payload(serde_json::json!({})) else {
            return;
        };
        let cfg = eog_cfg();
        let vs = make_vs(LieferStatus::Unbeliefert, None);
        let z = eog_zustaendigkeit(&cfg, Some(&vs), &p.anfrage, Some("NSP"));
        assert_eq!(z.frist_eingehalten, Some(true));
        assert_eq!(z.gesetzliche_pflicht, Some(true));
        let p = LfAnfragePayload {
            eog_zustaendigkeit: z,
            ..p
        };
        let d = entscheide(&p, &LfVertragslage::default(), &Default::default());
        assert_eq!(
            d.as_antwort().map(|a| a.code.as_str()),
            Some("A09"),
            "{d:?}"
        );

        // Outside the window — a Zuordnungsbeginn Mon 24.08. takes the morning
        // of Fri 21.08. — the Frist is not kept, and `E_0615` refuses `A03`.
        let early =
            eog_payload(serde_json::json!({ "process_date": "2026-08-24" })).expect("routed");
        let z = eog_zustaendigkeit(&cfg, Some(&vs), &early.anfrage, Some("NSP"));
        assert_eq!(z.frist_eingehalten, Some(false));
        let early = LfAnfragePayload {
            eog_zustaendigkeit: z,
            ..early
        };
        let d = entscheide(&early, &LfVertragslage::default(), &Default::default());
        assert_eq!(
            d.as_antwort().map(|a| a.code.as_str()),
            Some("A03"),
            "{d:?}"
        );

        // A Zuordnungsbeginn already reached takes Frist II, „unverzüglich",
        // which nothing measures.
        let reached =
            eog_payload(serde_json::json!({ "process_date": "2026-08-20" })).expect("routed");
        let z = eog_zustaendigkeit(&cfg, Some(&vs), &reached.anfrage, Some("NSP"));
        assert_eq!(z.frist_eingehalten, None);

        let missing = eog_payload(serde_json::json!({ "process_date": null })).expect("routed");
        let z = eog_zustaendigkeit(&cfg, Some(&vs), &missing.anfrage, Some("NSP"));
        assert_eq!(z.frist_eingehalten, None);
        let missing = LfAnfragePayload {
            eog_zustaendigkeit: z,
            ..missing
        };
        assert!(
            entscheide(&missing, &LfVertragslage::default(), &Default::default())
                .as_antwort()
                .is_none()
        );

        // Mittelspannung, or a contractual ground: the statute does not settle it.
        assert_eq!(
            eog_zustaendigkeit(&cfg, Some(&vs), &p.anfrage, Some("MSP")).gesetzliche_pflicht,
            None
        );
        let e06 = eog_payload(serde_json::json!({ "transaktionsgrund": "E06" })).expect("routed");
        assert_eq!(
            eog_zustaendigkeit(&cfg, Some(&vs), &e06.anfrage, Some("NSP")).gesetzliche_pflicht,
            None
        );
        // Another supplier holds it: no Grund-/Ersatzversorgungsfall.
        let held = make_vs(LieferStatus::Beliefert, Some("9911111111111"));
        assert_eq!(
            eog_zustaendigkeit(&cfg, Some(&held), &p.anfrage, Some("NSP")).gesetzliche_pflicht,
            Some(false)
        );
    }

    /// The Gas Kündigung answers from its own Codeliste — `Z12`, not `A06` — and
    /// `Z12` must state the **next admissible** Kündigungszeitpunkt, never the
    /// requested one: it exists precisely to say the contract is still bound at
    /// the date the LFN asked for.
    #[test]
    fn the_kuendigung_bestaetigung_owes_the_vorjahresverbrauch_where_the_column_lists_it() {
        assert!(schuldet_vorjahresverbrauch(
            KUENDIGUNG.trigger_pid,
            Some(Lokationsart::VerbrauchendeMalo)
        ));
        assert!(!schuldet_vorjahresverbrauch(KUENDIGUNG.trigger_pid, None));
        assert!(schuldet_vorjahresverbrauch(
            KUENDIGUNG_GAS.trigger_pid,
            None
        ));
        assert!(!schuldet_vorjahresverbrauch(
            55_007,
            Some(Lokationsart::VerbrauchendeMalo)
        ));
    }

    #[test]
    fn the_gas_kuendigung_uses_gas_codes() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let termin = Some(date!(2026 - 09 - 01));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({
                "vertrag": { "vertragsende": "2027-12-31" },
                "naechstmoeglicher_kuendigungstermin": "2027-12-31",
            }),
            termin,
        );
        let payload = LfAnfragePayload::parse(&event(
            44_016,
            serde_json::json!({ "termin": "20260901", "transaktionsgrund_ergaenzung": "ZW4" }),
        ))
        .expect("parses");

        let a = entscheide(&payload, &lage, &Default::default())
            .as_antwort()
            .cloned()
            .expect("answer");
        assert_eq!(a.code, "Z12");
        assert_eq!(a.termin, Some(date!(2028 - 01 - 01)));
        assert!(a.ebd.is_none(), "the Gas MIG names no Codeliste in DE 1131");
    }

    /// An Ablehnung Kündigung sends the contract facts its code states, by the
    /// keys makod reads, and no `termin`, which makod refuses there.
    #[test]
    fn an_ablehnung_kuendigung_states_the_facts_of_its_code() {
        let angaben = kuendigungsangaben(&serde_json::json!({
            "vertrag": {
                "kuendigung_zum": "2026-12-31",
                "kuendigung_grund": "LIEFERANTENWECHSEL",
                "kuendigungsbestaetigung_am": "2026-08-01",
            },
            "naechstmoeglicher_kuendigungstermin": "2027-12-31",
            "kuendigungsfrist": { "zzrb": "01MT" },
        }));
        let ablehnung = |code: &str| LfAntwort {
            zustimmung: false,
            code: code.to_owned(),
            bedeutung: String::new(),
            pruefschritt: 0,
            ebd: None,
            termin: Some(date!(2027 - 12 - 31)),
            bemerkung: None,
            bilanzkreis: None,
        };
        let keys = [
            "bestaetigtes_ende",
            "bestaetigt_gegenueber",
            "abweichender_termin",
            "kuendigungsfrist",
        ];
        for (process, code, stated) in [
            (KUENDIGUNG, "A05", &keys[..]),
            (KUENDIGUNG, "A06", &keys[2..]),
            (KUENDIGUNG, "A08", &[]),
            (KUENDIGUNG_GAS, "Z12", &keys[..]),
            (KUENDIGUNG_GAS, "Z34", &keys[..2]),
        ] {
            let (command, body) = answer_payload(
                process,
                &beendigung_anfrage(),
                &ablehnung(code),
                None,
                &angaben,
            );
            let held: Vec<&str> = keys.into_iter().filter(|k| body.get(k).is_some()).collect();
            assert_eq!(held, stated, "{command} {code}: {body}");
            assert!(body.get("termin").is_none(), "{command} {code}: {body}");
        }
        let (_, body) = answer_payload(
            KUENDIGUNG,
            &beendigung_anfrage(),
            &ablehnung("A05"),
            None,
            &angaben,
        );
        assert_eq!(body["bestaetigtes_ende"], "2027-01-01");
        assert_eq!(body["bestaetigt_gegenueber"], "lieferant");
        assert_eq!(body["abweichender_termin"], "2028-01-01");
        assert_eq!(body["kuendigungsfrist"], "01MT");
    }

    /// A termination on file is no „bestätigtes" one until its Bestätigung is.
    #[test]
    fn an_unconfirmed_termination_is_a_missing_fact() {
        let vertrag = |bestaetigt: Option<&str>| {
            kuendigungsangaben(&serde_json::json!({ "vertrag": {
                "kuendigung_zum": "2026-12-31",
                "kuendigung_grund": "UMZUG",
                "kuendigungsbestaetigung_am": bestaetigt,
            }}))
        };
        assert_eq!(vertrag(None).fehlt(55_016, "A04"), Kuendigungsangaben::ENDE);
        let confirmed = vertrag(Some("2026-08-01"));
        assert!(confirmed.fehlt(55_016, "A04").is_empty());
        assert_eq!(
            confirmed.bestaetigt_gegenueber,
            Some(BestaetigtGegenueber::Kunde)
        );
    }

    /// Without that date there is nothing to put in the Muss segment, and
    /// echoing the requested one would tell the LFN it may terminate to the very
    /// date `Z12` is refusing.
    #[test]
    fn a_gas_vertragsbindung_without_a_next_date_escalates() {
        let vs = make_vs(LieferStatus::Beliefert, Some(OWN));
        let lage = apply_vertrag(
            lage_from_versorgung(&beendigung_anfrage(), Some(&vs), &eigen()),
            &serde_json::json!({ "vertrag": { "vertragsende": "2027-12-31" } }),
            Some(date!(2026 - 09 - 01)),
        );
        let payload = LfAnfragePayload::parse(&event(
            44_016,
            serde_json::json!({ "termin": "20260901", "transaktionsgrund_ergaenzung": "ZW4" }),
        ))
        .expect("parses");
        assert!(entscheide(&payload, &lage, &Default::default()).ist_eskalation());
    }

    /// The queue window is the business Frist, not the 45-minute APERAK clock.
    #[test]
    fn the_queue_window_is_the_business_frist() {
        let p = LfAnfragePayload::parse(&event(55_007, serde_json::json!({}))).expect("parses");
        assert!(p.window.is_regulatory);
        assert!(p.window.expires_at < p.window.deadline);
        assert!(p.window.deadline > datetime!(2026-08-20 09:00 UTC));
    }

    /// Every tree an LF queue entry is recorded under publishes the
    /// Ablehnungscodes an operator refuses with — a descriptor naming a tree
    /// outside the catalogue would leave the decision view with no codes.
    #[test]
    fn every_lf_tree_publishes_its_ablehnungscodes() {
        use mako_pruefung::codes::{Cluster, codes_im_cluster};
        let mut trees: Vec<&str> = lf_antwort_processes()
            .filter(|p| p.walk != Walk::ZuordnungLf)
            .map(|p| p.ebd)
            .collect();
        trees.extend(
            [
                mako_pruefung::ZuordnungsFall::EegOhneDvPflicht,
                mako_pruefung::ZuordnungsFall::EegMitDvPflicht,
                mako_pruefung::ZuordnungsFall::KwkgNichtTranchiert,
                mako_pruefung::ZuordnungsFall::KwkgTranchiert,
            ]
            .map(mako_pruefung::ZuordnungsFall::ebd),
        );
        for tree in trees {
            assert!(
                codes_im_cluster(tree, Cluster::Ablehnung).count() > 0,
                "{tree} publishes no Ablehnungscode"
            );
        }
    }
}
