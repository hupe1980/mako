//! GeLi Gas Lieferantenwechsel — full gas supplier-change workflow.
//!
//! Covers all eight GeLi Gas process variants (PIDs 44001–44021):
//!
//! | Process | Anfrage PID | Antwort OK | Antwort NG | Initiator |
//! |---|---|---|---|---|
//! | Anmeldung NN | 44001 | 44002 | 44003 | LF → NB |
//! | Abmeldung NN | 44004 | 44005 | 44006 | LF → NB |
//! | Abmeldung NN | 44007 | 44008 | 44009 | GNB → LFN |
//! | Abmeldungsanfrage | 44010 | 44011 | 44012 | GNB → LFA |
//! | EoG Anmeldung | 44013 | 44014 | 44015 | GNB → LF |
//! | Kündigung beim alten LF | 44016 | 44017 | 44018 | LFN → LFA |
//! | Bestandsliste | 44019 | — | — | GNB → LF |
//! | Änderungsmeldung Bestandsliste | 44020 | 44021 | — | LF → GNB |
//!
//! # Roles
//!
//! The same workflow code runs in GNB and LFN/LFA deployments. The role is
//! determined at the process-creation point:
//!
//! - **Responder role** (GNB/LFA receives the Anfrage): `ReceiveUtilmd` → `SendAntwort`.
//! - **Initiator role** (GNB sends the Anfrage, awaits response): `InitiateGnbProcess` → `ReceiveGnbAntwort`.
//!
//! # Three clocks, and none of them is ten Werktage
//!
//! | Clock | Window | Fundstelle |
//! |---|---|---|
//! | CONTRL | 6 Stunden | CONTRL AHB 1.0 Kap. 1.2 |
//! | APERAK (Gas) | nächster Werktag 12:00 (Folgeprozess) / **3 Werktage** (Initialprozess) | APERAK AHB 1.1 Kap. 2.3.1 |
//! | Business answer | **4 / 3 / 2 Werktage**, per Prüfidentifikator | GeLi Gas 3.0 Kap. 3.1–3.3 |
//!
//! The familiar **10 Werktage** is none of these: it is the *supplier's*
//! Vorlauffrist („mindestens 10 Werktage vor Aufnahme der Belieferung", GeLi
//! Gas 3.0 Kap. 3.2.3) — how far ahead the LFN must send, not how long the GNB
//! has to answer. Sizing an answer queue with it reports a lapsed Frist as
//! still running for six Werktage. See
//! [`mako_fristen::antwort::TEN_WERKTAGE_IS_THE_SUPPLIERS_VORLAUFFRIST`].
//!
//! # Regulatory basis
//!
//! - **GeLi Gas 3.0** — BK7-24-01-009 (Beschluss 12.09.2025, Tenor ab
//!   01.01.2026), Anlage „Geschäftsprozesse Lieferantenwechsel Gas"
//! - **BDEW/VKU/GEODE/FNB Gas AWH GeLi Gas V1.2** (26.03.2026, gültig ab
//!   01.04.2026) — the Sequenzdiagramme that refine the Festlegung's windows
//! - **UTILMD G AHB 1.1 / 1.2** — EDI@Energy UTILMD Gas profiles
//! - **APERAK AHB 1.1 Kap. 2.3.1** — the Gas APERAK windows above

use std::collections::HashMap;

use mako_engine::lf_vorgang::LfVorgangsdaten;
use mako_engine::payload::{Stammdaten, UtilmdPayload};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    deadline::Deadline,
    envelope::{Antwortcode, EventEnvelope, Richtung, Verlauf},
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use time::OffsetDateTime;

// ── Stable names ──────────────────────────────────────────────────────────────

/// Stable workflow name used as the `WorkflowId.name` and in the `ProcessRegistry`.
pub const WORKFLOW_NAME: &str = "geli-gas-supplier-change";

/// Deadline label for the GNB's business answer window.
///
/// The window itself is per PID and comes from [`crate::antwortfrist`] — Ablauf
/// des 4. Werktags for an Anmeldung (44001), des 3. Werktags for an Abmeldung
/// (44004), des 2. Werktags for the EoG Zuordnung (44013). The label carries no
/// duration, because there is no single one to name.
pub const RESPONSE_WINDOW_LABEL: &str = "geli-gas-antwortfrist";

/// Deadline label for the Informationsmeldung über existierende Zuordnung
/// (44036) the GNB owes the LFN beside its Abmeldungsanfrage 44010 —
/// „Unverzüglich, jedoch spätestens bis zum Ablauf des 4. WT nach Eingang der
/// Anmeldung" (AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 2, S. 40).
///
/// Owed exactly where the Abmeldungsanfrage is: Nr. 3 goes out „Zeitgleich zu
/// Prozessschritt 2" (S. 41), and both follow from the one Prüfung that the
/// Marktlokation is still assigned. So the 44010 process carries the window,
/// and the Meldung's own door discharges it.
pub const MELDEPFLICHT_INFORMATION_LABEL: &str = "geli-gas-abmeldungsanfrage-meldepflicht-44036";

/// Deadline label for the Informationsmeldung zur Beendigung der Zuordnung
/// (44037) the GNB owes the LFA — „Am selben Tag wie in Prozessschritt 5, wenn
/// die Anmeldung bestätigt wurde" (Nr. 6, S. 45). Registered when the
/// Bestätigung 44002 goes out, because that is the day it counts from.
pub const MELDEPFLICHT_BEENDIGUNG_LABEL: &str = "geli-gas-lieferbeginn-meldepflicht-44037";

/// The Abmeldungsanfrage des NB (GNB → LFA), answered 44011 / 44012.
pub const ABMELDUNGSANFRAGE_PID: u32 = 44_010;
/// The Informationsmeldung über existierende Zuordnung (GNB → LFN).
pub const INFORMATION_PID: u32 = 44_036;
/// 44038 to each LFZ on the day of the 44002 (AWH GeLi Gas 1.2, chapter 2.5.2, step 7, p. 45).
pub const AUFHEBUNG_LABEL: &str = "geli-gas-lieferbeginn-meldepflicht-44038";

/// The Informationsmeldung zur Beendigung der Zuordnung (GNB → LFA).
pub const BEENDIGUNG_PID: u32 = 44_037;

/// The deadline label of the Meldepflicht `pid` an Abmeldungsanfrage carries.
#[must_use]
pub fn meldepflicht_label(pid: u32) -> Option<&'static str> {
    match pid {
        INFORMATION_PID => Some(MELDEPFLICHT_INFORMATION_LABEL),
        BEENDIGUNG_PID => Some(MELDEPFLICHT_BEENDIGUNG_LABEL),
        _ => None,
    }
}

/// What a GNB's Abmeldungsanfrage 44010 carries beside the facts every
/// GNB-initiated Anfrage carries.
///
/// UTILMD AHB Gas 1.2 Kap. 5.7 (column 44010): `SG12 NAD+Z09` „Kundenname aus
/// Anmeldung Lieferant neu" (Bedingung `[572]`) and `SG12 NAD+VY` „Neulieferant"
/// (`[567]`). The Anmeldung it serves is what the LFA's answer resumes.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GnbAbmeldungsanfrage {
    /// The GNB's own process answering the Anmeldung 44001 this Anfrage serves.
    pub anmeldung_process_id: String,
    /// Original reference on the LFN application.
    pub anmeldung_vorgangsnummer: String,
    /// The Neulieferant, `SG12 NAD+VY`.
    pub lfn_mp_id: String,
    /// The Letztverbraucher the LFN named, `SG12 NAD+Z09` DE 3036.
    pub kunde_name: Option<String>,
    /// `NAD` DE 3045 — `Z01` Personenname, `Z02` Firmenbezeichnung.
    pub kunde_namensformat: Option<String>,
    /// `SG4 IDE+24` of the outbound Anfrage.
    pub vorgangsnummer: String,
}

/// Where a GNB's Abmeldungsanfrage stands: the LFA's answer and the two
/// Meldepflichten it carries.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AbmeldungsanfrageStand {
    /// The Anmeldung 44001 this Anfrage serves.
    pub anmeldung_process_id: String,
    /// Original reference on the LFN application.
    pub anmeldung_vorgangsnummer: String,
    /// The Neulieferant.
    pub lfn_mp_id: String,
    /// `None` while unanswered; `Some(true)` once the LFA released the
    /// Marktlokation — silence included, „wird die Zuordnung des Altlieferanten
    /// zum Tag vor dem Anmeldedatum beendet" (GeLi Gas 3.0 Kap. 3.2.3, S. 9);
    /// `Some(false)` on a Widerspruch.
    #[serde(default)]
    pub zustimmung: Option<bool>,
    /// Explicit release evidence. A positive decision without a reply is silence.
    pub antwort: Option<GasFreigabe>,
    /// The Meldungen (44036 / 44037) sent.
    #[serde(default)]
    pub gesendet: std::collections::BTreeMap<u32, serde_json::Value>,
}

impl AbmeldungsanfrageStand {
    /// The Information is owed until its own validated send is committed.
    #[must_use]
    pub fn information_offen(&self) -> bool {
        !self.gesendet.contains_key(&INFORMATION_PID)
    }
}

/// The distribution grid operator's Stilllegung order for one addressed supplier.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GasDecommissioning {
    /// Source record authorizing the distribution-grid decommissioning.
    pub distribution_grid_order: String,
    /// SG4 DTM+159 when balancing takes place (UTILMD AHB Gas 1.2 ch. 5.4, p. 37).
    pub balancing_end: Option<String>,
}

/// The facts an Ablehnung Anmeldung 44003 states beside its code (UTILMD AHB
/// Gas 1.2 Kap. 5.6, S. 45–47, 65). processd writes them, makod's command
/// door reads them, and [`Self::pruefe`] is the one rule on which code states
/// which.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AnmeldungAblehnung {
    /// `SG4 STS+Z35` — the code the LFA refused the Abmeldeanfrage 44010
    /// with, Muss beside `Z35` (Bedingung `[84]`; `[368]`: „Es sind alle Codes
    /// aus der Codeliste G_0009 erlaubt").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lfa_antwortcode: Option<String>,
    /// `SG12 NAD+VY` — the Altlieferant beside `Z35` (`[566]`), the
    /// nachfolgende Netzbetreiber beside `A04` (`[643]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beteiligter: Option<MarktpartnerCode>,
    /// `SG4 DTM+Z07` — the Lieferbeginn the Anmeldung in Bearbeitung asks
    /// for, Muss beside `ZC5` (`[36]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lieferbeginn_in_bearbeitung: Option<time::Date>,
    /// `SG4 DTM+Z08` — the day the GNB takes Anmeldungen for the Marktlokation
    /// again, Muss beside `ZC5` (`[36]`): „ab welchem Zeitpunkt der NB nach
    /// den vorgegebenen Fristläufen des Use-Cases „Lieferbeginn" spätestens
    /// wieder Anmeldungen für diese MaLo entgegennimmt" (AWH GeLi Gas 1.2
    /// Kap. 2.2.1 Nr. 1.3, S. 26).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub naechste_bearbeitung: Option<time::Date>,
}

impl AnmeldungAblehnung {
    /// The keys, as commands and the approval queue name them.
    pub const KEYS: [&'static str; 4] = [
        "lfa_antwortcode",
        "beteiligter",
        "lieferbeginn_in_bearbeitung",
        "naechste_bearbeitung",
    ];

    /// The keys a 44003 under `code` states; none on every other code.
    #[must_use]
    pub fn verlangt(code: &str) -> &'static [&'static str] {
        match code {
            "Z35" => &["lfa_antwortcode", "beteiligter"],
            "A04" => &["beteiligter"],
            "ZC5" => &["lieferbeginn_in_bearbeitung", "naechste_bearbeitung"],
            _ => &[],
        }
    }

    /// Refuses a 44003 short of a fact its code states, a fact its code does
    /// not state, any fact on another answer, and an LFA code `G_0009` does
    /// not publish.
    ///
    /// # Errors
    ///
    /// Names the key and the rule.
    pub fn pruefe(&self, wire_pid: u32, code: &str) -> Result<(), String> {
        let verlangt = if wire_pid == 44_003 {
            Self::verlangt(code)
        } else {
            &[]
        };
        let gesetzt = [
            self.lfa_antwortcode.is_some(),
            self.beteiligter.is_some(),
            self.lieferbeginn_in_bearbeitung.is_some(),
            self.naechste_bearbeitung.is_some(),
        ];
        for (key, gesetzt) in Self::KEYS.into_iter().zip(gesetzt) {
            match (verlangt.contains(&key), gesetzt) {
                (true, false) => {
                    return Err(format!(
                        "an Ablehnung Anmeldung 44003 under {code} states \"{key}\" (UTILMD AHB \
                         Gas 1.2 Kap. 5.6)"
                    ));
                }
                (false, true) => {
                    return Err(format!(
                        "\"{key}\" is not a fact of the {wire_pid} under {code} (UTILMD AHB Gas \
                         1.2 Kap. 5.6)"
                    ));
                }
                _ => {}
            }
        }
        if let Some(lfa) = self.lfa_antwortcode.as_deref()
            && !mako_pruefung::codes::codes_im_cluster(
                mako_pruefung::codes::EBD_ABMELDUNGSANFRAGE_GAS,
                mako_pruefung::codes::Cluster::Ablehnung,
            )
            .any(|c| c.code == lfa)
        {
            return Err(format!(
                "\"lfa_antwortcode\" {lfa:?} is no Ablehnung of the Abmeldeanfrage (Codeliste \
                 G_0009)"
            ));
        }
        Ok(())
    }
}

/// `YYYYMMDD`, the form every date on a UTILMD payload has.
fn wire_tag(tag: time::Date) -> String {
    format!(
        "{:04}{:02}{:02}",
        tag.year(),
        u8::from(tag.month()),
        tag.day()
    )
}

/// The day the 44011 was received and its reported exclusive end boundary.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GasFreigabe {
    /// Berlin business day of the authenticated receipt.
    pub eingang: time::Date,
    /// SG4 DTM+93.
    pub ende: Option<String>,
}

/// The incumbent and effective end for the 44037 accompanying a 44002.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BestaetigteBeendigung {
    /// The incumbent that released the linked assignment.
    pub lfa: MarktpartnerCode,
    /// Exclusive Gastag boundary.
    pub ende: time::Date,
    /// End of the confirmation day's dispatch window.
    #[serde(with = "time::serde::rfc3339")]
    pub faellig: OffsetDateTime,
}

// ── PID sets ──────────────────────────────────────────────────────────────────

/// Correlate the reverse market parties and original SG4 reference to one Gas inquiry.
#[must_use]
pub fn abmeldungsantwort_key(malo: &str, gnb: &str, lfa: &str, vorgang: &str) -> String {
    format!("gas-44010:{malo}:{gnb}:{lfa}:{vorgang}")
}

/// All inbound **Anfrage** PIDs that start a new GeLi Gas process stream.
pub const ANFRAGE_PIDS: &[u32] = &[44001, 44004, 44007, 44010, 44013, 44016, 44019, 44020];

/// All **Antwort** PIDs that update an existing GeLi Gas process stream.
pub const ANTWORT_PIDS: &[u32] = &[
    44002, 44003, // Bestätigung/Ablehnung Anmeldung NN
    44005, 44006, // Bestätigung/Ablehnung Abmeldung NN
    44008, 44009, // Bestätigung/Ablehnung Abmeldung NN
    44011, 44012, // Bestätigung/Ablehnung Abmeldungsanfrage
    44014, 44015, // Bestätigung/Ablehnung EoG Anmeldung
    44017, 44018, // Bestätigung/Ablehnung Kündigung
    44021, // Antwort auf Änderungsmeldung
];

/// The GNB's answers to an Anmeldung (44002/44003) and an Abmeldung
/// (44005/44006), each of which queues a `ProcessCompleted` beside its UTILMD
/// — as GPKE's 55002/55005 do — so the GNB's own marktd moves the supplier:
/// the 44002 makes the LFN the supplier of record, the 44003 withdraws the
/// announcement, the 44005 ends the LF's assignment at the Lieferende it asked
/// for. Each carries the Antwortcode and the Entscheidungsbaum it was decided
/// in.
pub const GNB_WECHSEL_ANTWORT_PIDS: &[u32] = &[44_002, 44_003, 44_005, 44_006];

/// The **Antwort** PIDs a GNB *receives*: the LF's Bestätigung or Ablehnung of
/// an Anfrage the GNB sent itself — 44007 → 44008/44009, 44010 → 44011/44012,
/// 44013 → 44014/44015 (UTILMD AHB Gas, LF → NB). Each resumes the GNB's own
/// process through [`GasSupplierChangeCommand::ReceiveGnbAntwort`]; every other
/// answer in [`ANTWORT_PIDS`] travels the other way and is sent from here.
pub const GNB_ANTWORT_PIDS: &[u32] = &[44008, 44009, 44011, 44012, 44014, 44015];

/// Correlation key of a process the GNB opened itself with
/// [`GasSupplierChangeCommand::InitiateGnbProcess`] — 44007, 44010, 44013,
/// 44019 — and under which each of [`GNB_ANTWORT_PIDS`] resumes it.
///
/// A process that answers an inbound Anfrage stays keyed by the bare
/// Marktlokation. The two sides run the one workflow name on the one
/// Marktlokation wherever a deployment is GNB and LF at once: the GNB's 44013
/// reaches its own LF side through the AS4 loopback. Keyed alike, the LF's copy
/// of the 44013 finds the GNB's process waiting for the answer and is refused
/// as an Anfrage, and the LF's answer door finds two processes on its
/// Marktlokation. Keyed apart, each door reaches only its own side.
#[must_use]
pub fn gnb_anfrage_key(malo_id: &str) -> String {
    format!("gnb-anfrage:{malo_id}")
}

/// The incumbent's incoming 44010 can share a MaLo with its own 44001.
#[must_use]
pub fn lfa_anfrage_key(malo: &str) -> String {
    format!("lfa-abmeldungsanfrage:{malo}")
}

/// Whether a [`GNB_ANTWORT_PIDS`] answer is the Bestätigung (`Some(true)`) or
/// the Ablehnung (`Some(false)`) — the Prüfidentifikator alone says which.
/// `None` for any PID a GNB does not receive as an answer.
#[must_use]
pub fn gnb_antwort_accepted(pid: u32) -> Option<bool> {
    match pid {
        44008 | 44011 | 44014 => Some(true),
        44009 | 44012 | 44015 => Some(false),
        _ => None,
    }
}

/// All UTILMD G PIDs handled by this workflow (union of ANFRAGE and ANTWORT).
pub const UTILMD_PIDS: &[u32] = &[
    44001, 44002, 44003, 44004, 44005, 44006, 44007, 44008, 44009, 44010, 44011, 44012, 44013,
    44014, 44015, 44016, 44017, 44018, 44019, 44020, 44021,
];

// ── Process variant ───────────────────────────────────────────────────────────

/// Classification of the GeLi Gas process type, derived from the Anfrage PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GasProcessVariant {
    /// PID 44001 — Anmeldung NN, LF → NB. Response: 44002/44003.
    LieferbeginnGas,
    /// PID 44004 — Abmeldung NN, LF → NB. Response: 44005/44006.
    LieferendeGas,
    /// PID 44007 — Abmeldung NN vom GNB, GNB → LFN. Response: 44008/44009.
    AbmeldungNn,
    /// PID 44010 — Abmeldungsanfrage des GNB, GNB → LFA. Response: 44011/44012.
    Abmeldungsanfrage,
    /// PID 44013 — EoG Anmeldung, GNB → LF. Response: 44014/44015.
    EogAnmeldung,
    /// PID 44016 — Kündigung beim alten Lieferanten, LFN → LFA. Response: 44017/44018.
    KuendigungLfa,
    /// PID 44019 — Bestandsliste zugeordnete Marktlokationen, GNB → LF. No response.
    Bestandsliste,
    /// PID 44020 — Änderungsmeldung zur Bestandsliste, LF → GNB. Response: 44021.
    Aenderungsmeldung,
}

impl GasProcessVariant {
    /// Derive the process variant from the inbound Anfrage PID.
    #[must_use]
    pub fn from_anfrage_pid(pid: u32) -> Option<Self> {
        Some(match pid {
            44001 => Self::LieferbeginnGas,
            44004 => Self::LieferendeGas,
            44007 => Self::AbmeldungNn,
            44010 => Self::Abmeldungsanfrage,
            44013 => Self::EogAnmeldung,
            44016 => Self::KuendigungLfa,
            44019 => Self::Bestandsliste,
            44020 => Self::Aenderungsmeldung,
            _ => return None,
        })
    }

    /// `true` if no Antwort is expected.
    #[must_use]
    pub fn is_one_way(&self) -> bool {
        matches!(self, Self::Bestandsliste)
    }

    /// The Entscheidungsbäume the answer to this Anfrage is drawn from.
    ///
    /// *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 13: the
    /// Lieferbeginn is answered out of `E_3005` „Prüfen, ob Anmeldung direkt
    /// ablehnbar" (13.6.1) or `E_3007` „Lieferbeginn prüfen" (13.6.4); the
    /// Lieferende von LF an NB out of `E_3019` (13.4.1); the Lieferende von NB
    /// an LF out of `E_3002` (13.5.1); the Abmeldungsanfrage out of `E_3020`
    /// (13.6.3); the Beginn der Ersatz-/Grundversorgung out of `E_3008`
    /// (13.7.1); the Kündigung out of `E_3001` (13.3.1). The Bestandsliste and
    /// its Änderungsmeldung have no Entscheidungsbaum there.
    ///
    /// Two trees answer a Lieferbeginn and share codes (`E13`, `E14`, `E17`,
    /// `Z08`, `Z09`), so the code alone does not name the tree — the party that
    /// walked one does.
    #[must_use]
    pub const fn antwort_trees(self) -> &'static [&'static str] {
        match self {
            Self::LieferbeginnGas => &["E_3005", "E_3007"],
            Self::LieferendeGas => &["E_3019"],
            Self::AbmeldungNn => &["E_3002"],
            Self::Abmeldungsanfrage => &["E_3020"],
            Self::EogAnmeldung => &["E_3008"],
            Self::KuendigungLfa => &["E_3001"],
            Self::Bestandsliste | Self::Aenderungsmeldung => &[],
        }
    }

    /// The tree an answer to this Anfrage names: `stated` when it is one of
    /// [`Self::antwort_trees`], else the variant's only tree, else none.
    ///
    /// # Errors
    ///
    /// A `stated` tree this Anfrage is not answered from — its codes mean
    /// something else.
    pub fn antwort_tree(self, stated: Option<&str>) -> Result<Option<&'static str>, String> {
        let trees = self.antwort_trees();
        match stated {
            Some(t) => trees
                .iter()
                .find(|k| **k == t)
                .copied()
                .map(Some)
                .ok_or_else(|| {
                    format!("{t} answers no {self:?}; its answer is drawn from {trees:?}")
                }),
            None => Ok(match trees {
                [only] => Some(*only),
                _ => None,
            }),
        }
    }

    /// `true` if the GNB is the initiator (sends the Anfrage via outbox).
    #[must_use]
    pub fn gnb_is_initiator(&self) -> bool {
        matches!(
            self,
            Self::AbmeldungNn | Self::Abmeldungsanfrage | Self::EogAnmeldung | Self::Bestandsliste
        )
    }
}

// ── Response PID derivation ───────────────────────────────────────────────────

/// Derive the outbound UTILMD G **Antwort** PID from the Anfrage PID.
///
/// | Anfrage | accepted=true | accepted=false |
/// |---------|---------------|----------------|
/// | 44001   | 44002         | 44003          |
/// | 44004   | 44005         | 44006          |
/// | 44007   | 44008         | 44009          |
/// | 44010   | 44011         | 44012          |
/// | 44013   | 44014         | 44015          |
/// | 44016   | 44017         | 44018          |
/// | 44019   | (none)        | (none)         |
/// | 44020   | 44021         | (none)         |
#[must_use]
pub fn response_pid_for(anfrage_pid: u32, accepted: bool) -> Option<Pruefidentifikator> {
    let code: u32 = match anfrage_pid {
        44001 => {
            if accepted {
                44002 // Bestätigung Anmeldung NN (NB an LF)
            } else {
                44003 // Ablehnung Anmeldung NN (NB an LF)
            }
        }
        44004 => {
            if accepted {
                44005 // Bestätigung Abmeldung NN (NB an LF)
            } else {
                44006 // Ablehnung Abmeldung NN (NB an LF)
            }
        }
        44007 => {
            if accepted {
                44008
            } else {
                44009
            }
        }
        44010 => {
            if accepted {
                44011
            } else {
                44012
            }
        }
        44013 => {
            if accepted {
                44014
            } else {
                44015
            }
        }
        44016 => {
            if accepted {
                44017
            } else {
                44018
            }
        }
        44019 => return None,
        44020 if accepted => 44021,
        _ => return None,
    };
    Pruefidentifikator::new(code).ok()
}

// ── Domain data ───────────────────────────────────────────────────────────────

/// Business data recorded at process initiation and carried through every state.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GasSupplierChangeData {
    /// First evidenced delivery of the GNB's 44007.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub decommission_delivered_at: Option<OffsetDateTime>,
    /// The addressed 44022 and its operator decision, if received.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawals: Vec<crate::withdrawal::WithdrawalCase>,
    /// Process variant (derived from the Anfrage PID).
    pub variant: GasProcessVariant,
    /// Marktlokation EIC code.
    pub malo_id: MaLo,
    /// GLN of the message sender.
    pub sender: MarktpartnerCode,
    /// GLN of the message receiver.
    pub receiver: MarktpartnerCode,
    /// EDIFACT document date (DTM+137, `YYYYMMDD`).
    pub document_date: String,
    /// Process-specific date (e.g. Lieferbeginn-Datum, `YYYYMMDD`).
    #[serde(default)]
    pub process_date: String,
    /// BDEW Prüfidentifikator of the initial Anfrage message.
    pub pruefidentifikator: Pruefidentifikator,
    /// EDIFACT message reference of the initial Anfrage.
    pub message_ref: MessageRef,
    /// The inbound Anfrage's `SG4` facts — empty on a process the GNB opened.
    ///
    /// Every Antwort restates the Anfrage's Transaktionsgrund (`SG4 STS+7`)
    /// and references its Vorgangsnummer (`SG6 RFF+TN`); a Bestätigung EoG
    /// 44014 also its Bilanzierungsbeginn (`DTM+158`) — UTILMD AHB Gas 1.2
    /// Kap. 5.9.
    #[serde(default)]
    pub vorgang: LfVorgangsdaten,
    /// A GNB's Abmeldungsanfrage 44010: the Anmeldung it serves, the LFA's
    /// answer and the Meldepflichten it carries. `None` on every other process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abmeldungsanfrage: Option<AbmeldungsanfrageStand>,
    /// Metering method on the incoming application.
    pub bilanzierungsmethode: Option<String>,
    /// The validated 44037 committed alongside the 44002.
    pub beendigung: Option<serde_json::Value>,
    /// Original LFZ assignments still awaiting 44038.
    #[serde(default)]
    pub displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GeLi Gas supplier-change workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum GasSupplierChangeEvent {
    /// The recipient received the 44022.
    WithdrawalReceived {
        /// The addressed withdrawal.
        request: crate::withdrawal::Withdrawal,
        /// Incoming UNH reference.
        message_ref: MessageRef,
    },
    /// The operator decided the 44022.
    WithdrawalDecided {
        /// The operator’s decision.
        decision: crate::withdrawal::Decision,
    },
    /// Process initiated by a valid inbound UTILMD G Anfrage (responder role).
    Initiated {
        /// Classified process variant.
        variant: GasProcessVariant,
        /// GLN of the message sender.
        sender: MarktpartnerCode,
        /// GLN of the message receiver.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        malo_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Process-specific date (`YYYYMMDD`).
        #[serde(default)]
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator of the Anfrage message.
        pruefidentifikator: Pruefidentifikator,
        /// The Anfrage's `SG4` facts the Antwort restates.
        #[serde(default)]
        vorgang: Box<LfVorgangsdaten>,
        /// Metering method on the incoming application.
        bilanzierungsmethode: Option<String>,
    },
    /// AHB profile validation passed.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Local party sent the outbound UTILMD G Antwort.
    AntwortGesendet {
        /// The confirmed assignments displaced by this 44002.
        #[serde(default)]
        displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
        /// The Prüfidentifikator the queued UTILMD G carries — the Antwort PID,
        /// or the Anfrage PID on a one-way process that has none.
        pid: u32,
        /// Derived Antwort PID (None for one-way processes).
        response_pid: Option<Pruefidentifikator>,
        /// `true` = Bestätigung, `false` = Ablehnung.
        accepted: bool,
        /// Rejection reason (only set when `accepted = false`).
        reason: Option<String>,
        /// `SG4 STS+E01` DE 9013 the answer carried. The Gas Codelisten name no
        /// DE 1131, so no list rides with it on the wire.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antwort_code: Option<String>,
        /// The Entscheidungsbaum that defines the code — see
        /// [`GasProcessVariant::antwort_tree`]; `None` where the Anfrage has
        /// two and the answering party named neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antwort_ebd: Option<String>,
    },
    /// GNB initiated a process by sending the Anfrage via outbox.
    GnbProcessInitiated {
        /// Classified process variant.
        variant: GasProcessVariant,
        /// GLN of the GNB (sender).
        sender: MarktpartnerCode,
        /// GLN of the counterparty (LFN, LFA, or LF).
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        malo_id: MaLo,
        /// EDIFACT document date.
        document_date: String,
        /// Process-specific date.
        #[serde(default)]
        process_date: String,
        /// EDIFACT message reference of the outbound Anfrage.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator of the outbound Anfrage.
        pruefidentifikator: Pruefidentifikator,
        /// The operator order and balancing end for a 44007.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decommissioning: Option<GasDecommissioning>,
        /// On an Abmeldungsanfrage 44010: the Anmeldung it serves and the
        /// Neulieferant.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        abmeldungsanfrage: Option<AbmeldungsanfrageStand>,
    },
    /// The addressed LF received the GNB's 44007.
    DecommissionDelivered {
        /// Authenticated delivery time.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// GNB received the Antwort to its initiated Anfrage.
    GnbAntwortErhalten {
        /// Explicit release evidence for the linked 44010.
        freigabe: Option<GasFreigabe>,
        /// Prüfidentifikator of the inbound Antwort message.
        response_pid: Pruefidentifikator,
        /// `true` = Bestätigung, `false` = Ablehnung.
        accepted: bool,
        /// Rejection reason (only when `accepted = false`).
        reason: Option<String>,
        /// `SG4 STS+E01` DE 9013 the answer carried, as received.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antwort_code: Option<String>,
        /// The Entscheidungsbaum the counterpart answered out of — the one tree
        /// of the Anfrage this GNB sent (`E_3002`, `E_3020`, `E_3008`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        antwort_ebd: Option<String>,
    },
    /// Gas supply became active (Lieferbeginn Gas 44001 only).
    Activated,
    /// The counterpart let its answer window lapse, and the Festlegung gives
    /// that silence an outcome: the Anfrage takes effect as asked.
    ///
    /// GeLi Gas 3.0 Kap. 3.3 for the Ersatz-/Grundversorgung (44013): „Meldet
    /// sich der Ersatz- / Grundversorger nicht fristgerecht, ordnet der
    /// Netzbetreiber die Marktlokation zu dem von ihm gemeldeten Termin dem
    /// Ersatz-/ Grundversorger zu." Kap. 3.2.3 for the Abmeldungsanfrage
    /// (44010): „Beantwortet der Altlieferant die Abmeldungsanfrage des
    /// Netzbetreibers nicht fristgerecht, wird die Zuordnung des Altlieferanten
    /// zum Tag vor dem Anmeldedatum beendet."
    SchweigenWirksam {
        /// Unique ID of the lapsed deadline.
        deadline_id: DeadlineId,
        /// Label of the lapsed deadline.
        label: Box<str>,
    },
    /// The GNB committed an addressed information notice to the outbox.
    MeldungGesendet {
        /// 44036, 44037 or 44038.
        pid: u32,
        /// Earlier confirmed Gas Anmeldung for the assignment displaced by a 44038.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        original_application: Option<mako_engine::ids::ProcessId>,
        /// Canonical UTILMD content committed to the outbox.
        payload: serde_json::Value,
    },
    /// **Abmeldungsanfrage.** A Meldepflicht's window closed with its Meldung
    /// owed and unsent.
    MeldepflichtVerstrichen {
        /// The window's label.
        label: Box<str>,
    },
    /// Process rejected.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed that no Festlegung gives an outcome: the process waits
    /// on in [`GasSupplierChangeState::FristAbgelaufen`].
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl EventPayload for GasSupplierChangeEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::WithdrawalReceived { .. } => "GasWithdrawalReceived",
            Self::WithdrawalDecided { .. } => "GasWithdrawalDecided",
            Self::Initiated { .. } => "GasSupplierChangeInitiated",
            Self::ValidationPassed { .. } => "GasSupplierChangeValidationPassed",
            Self::AntwortGesendet { .. } => "GasSupplierChangeAntwortGesendet",
            Self::GnbProcessInitiated { .. } => "GasSupplierChangeGnbProcessInitiated",
            Self::GnbAntwortErhalten { .. } => "GasSupplierChangeGnbAntwortErhalten",
            Self::DecommissionDelivered { .. } => "GasDecommissionDelivered",
            Self::Activated => "GasSupplierChangeActivated",
            Self::SchweigenWirksam { .. } => "GasSupplierChangeSchweigenWirksam",
            Self::MeldungGesendet { .. } => "GasSupplierChangeMeldungGesendet",
            Self::MeldepflichtVerstrichen { .. } => "GasSupplierChangeMeldepflichtVerstrichen",
            Self::Rejected { .. } => "GasSupplierChangeRejected",
            Self::DeadlineExpired { .. } => "GasSupplierChangeDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::WithdrawalReceived { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(44_022),
                message_ref: Some(message_ref.as_str().into()),
            }),
            Self::WithdrawalDecided { decision } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(if *decision == crate::withdrawal::Decision::Confirm {
                    44_023
                } else {
                    44_024
                }),
                message_ref: None,
            }),
            Self::Initiated {
                message_ref,
                pruefidentifikator,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            // `handle` queues the UTILMD G Antwort in the same output.
            Self::AntwortGesendet { pid, .. } | Self::MeldungGesendet { pid, .. } => {
                Some(Verlauf {
                    richtung: Richtung::Ausgang,
                    pid: Some(*pid),
                    message_ref: None,
                })
            }
            Self::GnbProcessInitiated {
                message_ref,
                pruefidentifikator,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::GnbAntwortErhalten { response_pid, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(response_pid.as_u32()),
                message_ref: None,
            }),
            Self::ValidationPassed { .. }
            | Self::Activated
            | Self::DecommissionDelivered { .. }
            | Self::SchweigenWirksam { .. }
            | Self::MeldepflichtVerstrichen { .. }
            | Self::DeadlineExpired { .. } => None,
            // Emitted only beside the APERAK 313 Verarbeitbarkeitsfehlermeldung
            // `handle` queues for it; an APERAK carries no Prüfidentifikator.
            Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
        }
    }

    /// The answer's `STS+E01` code and the tree that defines it. The Gas MIG
    /// names no DE 1131, so the tree is the one the process is answered out of
    /// (see [`GasProcessVariant::antwort_trees`]).
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet {
                antwort_code: Some(code),
                antwort_ebd,
                ..
            }
            | Self::GnbAntwortErhalten {
                antwort_code: Some(code),
                antwort_ebd,
                ..
            } => Some(Antwortcode::new(code.clone(), antwort_ebd.clone())),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of a GeLi Gas supplier-change process stream.
///
/// # Lifecycle (responder role — GNB/LFA receives the Anfrage)
///
/// ```text
/// New → Initiated → ValidationPassed → AntwortGesendet → Active (44001)
///                                                       → Completed (others)
///                                    ↘ Rejected
///     ↘ Rejected (validation failure)
/// ```
///
/// # Lifecycle (initiator role — GNB sends the Anfrage)
///
/// ```text
/// New → GnbPending → Completed | Rejected
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum GasSupplierChangeState {
    /// No events yet; stream exists but process has not started.
    #[default]
    New,
    /// Inbound Anfrage received; AHB validation in progress.
    Initiated(GasSupplierChangeData),
    /// AHB validation passed; outbound Antwort not yet dispatched.
    ValidationPassed(GasSupplierChangeData),
    /// Local party sent the outbound UTILMD G Antwort.
    AntwortGesendet {
        /// Process data.
        data: GasSupplierChangeData,
        /// Derived Antwort PID (None for 44019 Bestandsliste).
        response_pid: Option<Pruefidentifikator>,
    },
    /// GNB sent the Anfrage; awaiting the counterpart's answer inside the
    /// window its Prüfidentifikator publishes.
    GnbPending(GasSupplierChangeData),
    /// Gas supply relationship is active (Lieferbeginn Gas 44001 only).
    Active(GasSupplierChangeData),
    /// An addressed 44022 withdrew the unanswered original.
    Withdrawn(GasSupplierChangeData),
    /// Process completed successfully (all variants except Lieferbeginn Active).
    Completed(GasSupplierChangeData),
    /// Process rejected — validation failure or negative Antwort.
    Rejected {
        /// Original addressed process when a business refusal was sent.
        answered: Option<Box<GasSupplierChangeData>>,
        /// Human-readable rejection reason.
        reason: String,
    },
    /// An answer window lapsed while the process still waited in `offen`, and
    /// no Festlegung gives that lapse an outcome.
    ///
    /// GeLi Gas 3.0 states the GNB's answer windows (Kap. 3.2.2, 3.2.3) but no
    /// consequence of missing them, so a lapse is neither a rejection nor a
    /// confirmation: the Anmeldung is still owed its answer, and the operator
    /// is the one to act. Every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<GasSupplierChangeState>,
    },
}

impl mako_engine::workflow::OccupiesBusinessKey for GasSupplierChangeState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // In flight: validating, answered but not yet concluded, awaiting
            // the counterpart inside its published window, or supply running.
            Self::Initiated(_)
            | Self::ValidationPassed(_)
            | Self::AntwortGesendet { .. }
            | Self::GnbPending(_)
            | Self::Active(_) => true,
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            // `New` never started; `Completed` and `Rejected` are terminal. A
            // Gas Lieferbeginn the GNB rejected must not retire the MaLo — the
            // corrected Anmeldung is a normal GeLi Gas flow.
            Self::New | Self::Withdrawn(_) | Self::Completed(_) | Self::Rejected { .. } => false,
        }
    }
}

impl GasSupplierChangeState {
    /// Stable status label.
    #[must_use]
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Withdrawn(_) => "Withdrawn",
            Self::Initiated(_) => "Initiated",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AntwortGesendet { .. } => "AntwortGesendet",
            Self::GnbPending(_) => "GnbPending",
            Self::Active(_) => "Active",
            Self::Completed(_) => "Completed",
            Self::Rejected { .. } => "Rejected",
            Self::FristAbgelaufen { .. } => "FristAbgelaufen",
        }
    }

    /// The state the process is waiting in — itself, unless a window lapsed.
    #[must_use]
    pub fn offen(&self) -> &Self {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.offen(),
            other => other,
        }
    }

    /// Return process data if the process has been initiated; `None` otherwise.
    #[must_use]
    pub fn data(&self) -> Option<&GasSupplierChangeData> {
        match self {
            Self::Initiated(d)
            | Self::ValidationPassed(d)
            | Self::GnbPending(d)
            | Self::Active(d)
            | Self::Withdrawn(d)
            | Self::Completed(d) => Some(d),
            Self::AntwortGesendet { data, .. } => Some(data),
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::Rejected { answered, .. } => answered.as_deref(),
            Self::New => None,
        }
    }

    fn withdrawal_data_mut(&mut self) -> Option<&mut GasSupplierChangeData> {
        match self {
            Self::ValidationPassed(d)
            | Self::AntwortGesendet { data: d, .. }
            | Self::Active(d)
            | Self::Completed(d)
            | Self::Withdrawn(d) => Some(d),
            Self::Rejected { answered, .. } => answered.as_deref_mut(),
            Self::FristAbgelaufen { offen, .. } => offen.withdrawal_data_mut(),
            Self::New | Self::Initiated(_) | Self::GnbPending(_) => None,
        }
    }

    /// `true` if the process is in a terminal state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Active(_) | Self::Completed(_) | Self::Withdrawn(_) | Self::Rejected { .. }
        )
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GeLi Gas supplier-change workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum GasSupplierChangeCommand {
    /// Bind an incoming 44022 to the original request.
    ReceiveWithdrawal {
        /// The addressed withdrawal.
        request: crate::withdrawal::Withdrawal,
        /// Incoming UNH reference.
        message_ref: MessageRef,
    },
    /// Answer the current withdrawal on its original request.
    DecideWithdrawal {
        /// IDE of the 44022.
        transaction: String,
        /// The operator’s decision.
        decision: crate::withdrawal::Decision,
    },
    /// Send the 44038s held by this confirmed Anmeldung.
    SendAufhebungen,
    /// Inbound UTILMD G Anfrage received (responder role — GNB or LFA).
    ///
    /// Valid Anfrage PIDs: 44001, 44004, 44007, 44010, 44013, 44016, 44019, 44020.
    ReceiveUtilmd {
        /// BDEW Prüfidentifikator (must be in `ANFRAGE_PIDS`).
        pid: Pruefidentifikator,
        /// GLN of the message sender.
        sender: MarktpartnerCode,
        /// GLN of the message receiver.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        malo_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD` from DTM+137).
        document_date: String,
        /// Process-specific date (`YYYYMMDD` from DTM+92 or DTM+163).
        process_date: String,
        /// EDIFACT message reference (UNH 0062).
        message_ref: MessageRef,
        /// `true` if AHB profile validation passed with no errors.
        validation_passed: bool,
        /// Human-readable validation error strings (empty when `validation_passed = true`).
        validation_errors: Vec<String>,
        /// UTC wall-clock time when the inbound UTILMD G was received.
        ///
        /// Used to compute the APERAK Gas *sending* deadline (APERAK AHB 1.1 Kap. 2.3.1)
        /// and the per-PID business answer deadline that are
        /// registered atomically with the `Initiated` event.
        received_at: OffsetDateTime,
        /// Bilanzierungsmethode from UTILMD G `TM+EM` segment.
        /// `"SLP"` | `"RLM"` | `"IMS"` — propagated to `ProcessInitiated` outbox
        /// so `marktd` can update `malo.bilanzierungsmethode`.
        bilanzierungsmethode: Option<String>,
        /// The `SG4` facts an LF-answered Vorgang carries — Transaktionsgrund
        /// and its Ergänzung, Vorgangsnummer, `DTM+154`, `DTM+471`.
        ///
        /// The **same** contract GPKE Strom publishes
        /// ([`mako_engine::lf_vorgang::LfVorgangsdaten`]), because `processd`
        /// answers 44007 / 44010 / 44016 with the same walk it answers
        /// 55007 / 55010 / 55016 with. A Gas-only payload shape left every Gas
        /// walk escalating at Prüfschritt 10 for want of the
        /// Transaktionsgrundergänzung.
        vorgang: Box<LfVorgangsdaten>,
        /// Gas GaBi RLM Fallgruppe from UTILMD G `TM+Z10` segment.
        /// Only set for Gas RLM MaLos. Propagated to `ProcessInitiated` outbox
        /// so `marktd` can update `malo.fallgruppe`.
        fallgruppe: Option<String>,
        /// Gas quality type from UTILMD G `STS` segment.
        ///
        /// Normalized to canonical BO4E / BNetzA MaStR form before storage:
        /// `"H_GAS"` | `"L_GAS"` | `"H2_BLEND"` | `"BIOGAS"` | `"FLUESSIGGAS"`.
        ///
        /// Propagated to `ProcessInitiated` outbox so `marktd` can update
        /// `malo.gasqualitaet` atomically with the supplier-change event.
        ///
        /// `None` when the UTILMD G message does not carry a gas quality qualifier
        /// (e.g. before the DVGW/BNetzA H2-blend AHBs are published).
        /// In that case `marktd` preserves the existing `gasqualitaet` value.
        gasqualitaet: Option<String>,
    },
    /// Send the outbound UTILMD G Antwort (responder role).
    ///
    /// Derives the Antwort PID via `response_pid_for()`. The Antwort UTILMD G
    /// is placed in the outbox atomically with `AntwortGesendet`.
    ///
    /// The answer is owed on the window this Prüfidentifikator publishes —
    /// 4 Werktage for a Lieferbeginn, 3 for an Abmeldung or Kündigung, 2 for
    /// the Ersatz-/Grundversorgung (GeLi Gas 3.0 Kap. 3.1–3.3). Not the
    /// APERAK's clock, and not the LFN's 10-Werktage Vorlauffrist.
    SendAntwort {
        /// Balancing start determined by the GNB for a 44002.
        bilanzierungsbeginn: Option<time::Date>,
        /// Linked release to notify in the same append as the 44002.
        beendigung: Option<BestaetigteBeendigung>,
        /// `true` = Bestätigung (accept), `false` = Ablehnung (reject).
        ///
        /// Derived by the caller from the Antwortcode's published **Cluster**,
        /// not passed alongside it: `mako_pruefung::codes` resolves the code
        /// inside `E_3005`/`E_3007`/`E_3019` and the cluster is what selects the
        /// answer PID, so the two cannot disagree.
        accepted: bool,
        /// `SG4 STS+E01` DE 9013 — the Antwortcode.
        ///
        /// The AHB marks that segment **Muss** on every Antwortnachricht, so an
        /// answer without one renders a well-formed UTILMD that states no Grund
        /// at all. The Gas Codelisten are not named in DE 1131, so no EBD id
        /// rides with it: `E15` / `Z01` / `Z43` / `Z44` on a Bestätigung,
        /// `E13` / `E14` / `E17` / `Z08` / `Z09` / `Z14` / `Z35` / `ZC5` / `A03` /
        /// `A04` / `A16` / `A17` / `ZE2` on an Ablehnung.
        antwort_code: String,
        /// The Entscheidungsbaum the code was resolved in, which must be one
        /// [`GasProcessVariant::antwort_trees`] names for this Anfrage. `None`
        /// leaves it to the variant's only tree; a Lieferbeginn has two.
        antwort_ebd: Option<String>,
        /// `FTX+ACB` Bemerkung — required alongside `E14` „Ablehnung Sonstiges",
        /// and useful on every other Ablehnung.
        bemerkung: Option<String>,
        /// The confirmed future assignments displaced by a 44002.
        displacements: Option<mako_engine::lf_vorgang::DisplacedAssignments>,
        /// Additional protocol messages committed with a positive decision.
        obligations: Vec<PendingOutbox>,
        /// The Marktlokation's Stammdaten a Bestätigung carries whole — the
        /// `SG6`, `SG8` and `SG12` of a 44014 (UTILMD AHB Gas 1.2 Kap. 5.9),
        /// read from marktd and completed with the LF's own facts at the door.
        /// Empty on every other answer.
        stammdaten: Stammdaten,
        /// `SG4 DTM+93` / `DTM+471` — the LFA's own date on a Bestätigung
        /// 44011 or 44017, `YYYYMMDD`; `None` restates the Anfrage's.
        ///
        /// The 44011 marks `DTM+93` „Datum Vertragsende" Muss (UTILMD AHB Gas
        /// 1.2 Kap. 5.7, S. 67) and the 44017 marks it, or beside a
        /// „nächstmöglich" Kündigung `DTM+471`, Muss (Kap. 5.3, S. 30–31). A `Z01`
        /// „Zustimmung mit Terminänderung" or an `E15` names the date the
        /// contract really ends, which is the LFA's answer and not the date it
        /// was asked about. Refused on every other answer.
        termin: Option<String>,
        /// The contract facts a 44018 states beside its code; empty on every
        /// other answer.
        #[cfg_attr(feature = "testing", serde(default))]
        kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben,
        /// The facts a 44003 states beside `Z35`, `A04` or `ZC5`; empty on
        /// every other answer.
        #[cfg_attr(feature = "testing", serde(default))]
        ablehnung: AnmeldungAblehnung,
    },
    /// GNB initiates a GNB-side process (initiator role).
    ///
    /// Valid for: 44007 (Abmeldung NN), 44010 (Abmeldungsanfrage),
    /// 44013 (EoG Anmeldung), 44019 (Bestandsliste).
    InitiateGnbProcess {
        /// Anfrage PID (must be 44007, 44010, 44013, or 44019).
        pid: Pruefidentifikator,
        /// GLN of the GNB (sender).
        sender: MarktpartnerCode,
        /// GLN of the counterparty (LFN, LFA, or LF).
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        malo_id: MaLo,
        /// EDIFACT document date.
        document_date: String,
        /// Process-specific date.
        process_date: String,
        /// EDIFACT message reference of the outbound Anfrage.
        message_ref: MessageRef,
        /// `SG4 STS+7` Transaktionsgrund — Muss on 44013 („genau einmal je
        /// SG4 IDE", UTILMD AHB Gas 1.2 Kap. 5.9, Bedingung `[2061]`).
        transaktionsgrund: Option<String>,
        /// `SG4 DTM+158` Bilanzierungsbeginn — Muss on a 44013 without an
        /// `Ende zum` (Bedingung `[18]`).
        bilanzierungsbeginn: Option<String>,
        /// The Marktlokation's Stammdaten as the GNB holds them, carried
        /// whole: the Messlokationen (`SG5 LOC+172`), the Termine der
        /// Marktlokation (`SG6 RFF+Z18`), the `SG8` groups and the `SG12`
        /// Marktlokationsanschrift a 44013 makes Muss.
        stammdaten: Stammdaten,
        /// A 44007 requires the operator’s distribution-grid decommissioning order.
        decommissioning: Option<GasDecommissioning>,
        /// What only an Abmeldungsanfrage 44010 carries — Muss on 44010 and
        /// refused on every other PID.
        abmeldungsanfrage: Option<Box<GnbAbmeldungsanfrage>>,
    },
    /// Bind the answer window to the first evidenced delivery of the issued 44007.
    RecordDecommissionDelivery {
        /// SG4 IDE of the 44007.
        transaction: MessageRef,
        /// LF named by the receipt.
        recipient: MarktpartnerCode,
        /// Signed AS4 or local recipient commit time.
        at: OffsetDateTime,
    },
    /// GNB received the Antwort to its initiated Anfrage.
    ReceiveGnbAntwort {
        /// Berlin day of the inbound reply's receipt.
        antwort_tag: time::Date,
        /// Prüfidentifikator of the inbound Antwort message.
        response_pid: Pruefidentifikator,
        /// `true` = Bestätigung, `false` = Ablehnung.
        accepted: bool,
        /// Rejection reason (only when `accepted = false`).
        reason: Option<String>,
        /// `SG4 STS+E01` DE 9013, as the message carried it — kept raw, so an
        /// answer with a code its tree does not publish is still recorded.
        antwort_code: Option<String>,
        /// **Fall b** on a 44011 — the earlier Abmeldedatum the LFA confirmed
        /// (`SG4 DTM+93`, AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 4, S. 41), as the
        /// Gastag it ends before (`YYYYMMDD`).
        zuordnungsende: Option<String>,
    },
    /// Queue a notice and close its own dispatch window in one append.
    SendeMeldung(Box<crate::zuordnungsmeldung::ZuordnungsmeldungCommand>),
    /// **Abmeldungsanfrage.** A Meldepflicht window fired.
    MeldepflichtVerstrichen {
        /// The window's label.
        label: Box<str>,
    },
    /// Mark supply as active (Lieferbeginn Gas 44001 only).
    Activate,
    /// A registered deadline fired.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl CommandPayload for GasSupplierChangeCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GeLi Gas supplier-change workflow (PIDs 44001–44021).
pub struct GeliGasSupplierChangeWorkflow;

const GNB_INITIATOR_PIDS: &[u32] = &[44007, 44010, 44013, 44019];

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// [`RESPONSE_WINDOW_LABEL`] is open while an answer is owed — by this GNB
/// (`Initiated`, `ValidationPassed`) or by the counterpart of an Anfrage this
/// GNB sent (`GnbPending`). Once the answer is out the window is closed: an
/// `AntwortGesendet` process waits for the Lieferbeginn, not for an answer. A
/// lapsed window does not lapse twice.
///
/// A 44036 is outstanding on the inquiry. The 44037 is queued in the parent confirmation's append.
fn window_open(label: &str, state: &GasSupplierChangeState) -> bool {
    match label {
        AUFHEBUNG_LABEL => state
            .data()
            .and_then(|d| d.displacements.as_ref())
            .is_some_and(|d| !d.assignments.is_empty()),
        RESPONSE_WINDOW_LABEL if matches!(state, GasSupplierChangeState::GnbPending(d) if d.variant == GasProcessVariant::AbmeldungNn) => {
            state
                .data()
                .is_some_and(|d| d.decommission_delivered_at.is_some())
        }
        RESPONSE_WINDOW_LABEL => matches!(
            state,
            GasSupplierChangeState::Initiated(_)
                | GasSupplierChangeState::ValidationPassed(_)
                | GasSupplierChangeState::GnbPending(_)
        ),
        MELDEPFLICHT_INFORMATION_LABEL => state
            .data()
            .and_then(|d| d.abmeldungsanfrage.as_ref())
            .is_some_and(AbmeldungsanfrageStand::information_offen),
        // The deadline can exist only after the append that also queues its 44037.
        MELDEPFLICHT_BEENDIGUNG_LABEL => {
            matches!(state, GasSupplierChangeState::AntwortGesendet { data, response_pid: Some(pid) } if pid.as_u32() == 44_002 && data.beendigung.is_none())
        }
        _ => false,
    }
}

/// The notification `processd` resumes the Anmeldung decision from — the
/// Gas twin of GPKE's, on the same `LfaAntwortAufAbmeldeanfrage` type, so one
/// consumer reads both Sparten.
///
/// To this GNB's own ERP fan-out, not to the market: the LFA's answer is an
/// input to `E_3007`, and the process that has to act on it is the
/// Anmeldung's.
fn lfa_antwort_notification(
    data: &GasSupplierChangeData,
    stand: &AbmeldungsanfrageStand,
    antwortcode: Option<&str>,
    zustimmung: bool,
    grund: Option<&str>,
    zuordnungsende: Option<&str>,
    fristablauf: bool,
) -> PendingOutbox {
    let mut payload = serde_json::json!({
        "type":                 "LfaAntwortAufAbmeldeanfrage",
        "pid":                  data.pruefidentifikator.as_u32(),
        "malo_id":              data.malo_id.as_str(),
        "grid_operator":        data.sender.as_str(),
        "lfa_mp_id":            data.receiver.as_str(),
        "anmeldung_process_id": stand.anmeldung_process_id,
        "zustimmung":           zustimmung,
        "fristablauf":          fristablauf,
    });
    let obj = payload.as_object_mut().expect("json! built an object");
    if let Some(c) = antwortcode {
        obj.insert("antwortcode".into(), c.into());
    }
    if let Some(g) = grund {
        obj.insert("grund".into(), g.into());
    }
    if let Some(ende) = zuordnungsende {
        obj.insert("zuordnungsende".into(), ende.into());
    }
    PendingOutbox::new("LfaAntwortAufAbmeldeanfrage", data.sender.as_str(), payload)
}

/// The `SG4 STS+7` codes the Abmeldungsanfrage 44010 admits (UTILMD AHB Gas
/// 1.2 Kap. 5.7): the Anmeldung's own Grund, with `E02` „Einzug in
/// Neuanlage" written as `E01` (Bedingung `[644]`).
pub const ABMELDUNGSANFRAGE_TRANSAKTIONSGRUENDE: &[&str] = &["E01", "E03", "ZD2"];

/// The `SG4 STS+7` an Abmeldungsanfrage restates for an Anmeldung that carried
/// `grund`: Bedingung `[644]` — „Wenn in der zugehörigen Anmeldung (44001) in
/// diesem Segmente ‚Einzug in Neuanlage' (SG4 STS+7++E02) enthalten ist, wird in
/// diesem Geschäftsvorfall der Code E01 verwendet".
#[must_use]
pub fn abmeldungsanfrage_transaktionsgrund(grund: &str) -> &str {
    if grund == "E02" { "E01" } else { grund }
}

/// Hold the 44010's own facts to their column, and every other PID to having
/// none.
fn abmeldungsanfrage_pruefen(
    variant: GasProcessVariant,
    abmeldungsanfrage: Option<Box<GnbAbmeldungsanfrage>>,
    process_date: &str,
    transaktionsgrund: Option<&str>,
) -> Result<Option<Box<GnbAbmeldungsanfrage>>, WorkflowError> {
    if variant != GasProcessVariant::Abmeldungsanfrage {
        return match abmeldungsanfrage {
            None => Ok(None),
            Some(_) => Err(WorkflowError::rejected(format!(
                "only an Abmeldungsanfrage 44010 carries the Anmeldung it serves; this is a \
                 {variant:?}"
            ))),
        };
    }
    let Some(a) = abmeldungsanfrage else {
        return Err(WorkflowError::validation(
            "an Abmeldungsanfrage 44010 names the Anmeldung it serves and its Neulieferant \
             (SG12 NAD+VY, UTILMD AHB Gas 1.2 Kap. 5.7 Bedingung [567])"
                .to_owned(),
        ));
    };
    let missing: Vec<&str> = [
        (
            "anmeldung_process_id",
            a.anmeldung_process_id.trim().is_empty(),
        ),
        (
            "anmeldung_vorgangsnummer",
            a.anmeldung_vorgangsnummer.trim().is_empty(),
        ),
        ("lfn_mp_id", a.lfn_mp_id.trim().is_empty()),
        ("vorgangsnummer", a.vorgangsnummer.trim().is_empty()),
        ("process_date", process_date.trim().is_empty()),
    ]
    .into_iter()
    .filter_map(|(field, empty)| empty.then_some(field))
    .collect();
    if !missing.is_empty() {
        return Err(WorkflowError::validation(format!(
            "an Abmeldungsanfrage 44010 carries {} — UTILMD AHB Gas 1.2 Kap. 5.7 makes \
             SG4 IDE+24, SG4 DTM+93 and SG12 NAD+VY Muss",
            missing.join(", ")
        )));
    }
    match transaktionsgrund {
        Some(g) if ABMELDUNGSANFRAGE_TRANSAKTIONSGRUENDE.contains(&g) => {}
        other => {
            return Err(WorkflowError::validation(format!(
                "an Abmeldungsanfrage 44010 carries SG4 STS+7 with one of \
                 {ABMELDUNGSANFRAGE_TRANSAKTIONSGRUENDE:?} (UTILMD AHB Gas 1.2 Kap. 5.7, \
                 Bedingung [644]); got {other:?}"
            )));
        }
    }
    // An LFN that is the LFA is asked all the same — Nr. 3 „gilt auch für den
    // Fall, dass der LFN potenziell personenidentisch mit dem LFA ist" (AWH
    // GeLi Gas V1.2 Kap. 2.5.2, S. 41).
    Ok(Some(a))
}

/// Record `f` on the Abmeldungsanfrage the state's data carries.
fn mit_stand(
    state: GasSupplierChangeState,
    f: impl FnOnce(&mut AbmeldungsanfrageStand),
) -> GasSupplierChangeState {
    let touch = |mut d: GasSupplierChangeData| {
        if let Some(a) = d.abmeldungsanfrage.as_mut() {
            f(a);
        }
        d
    };
    match state {
        GasSupplierChangeState::GnbPending(d) => GasSupplierChangeState::GnbPending(touch(d)),
        GasSupplierChangeState::Completed(d) => GasSupplierChangeState::Completed(touch(d)),
        other => other,
    }
}

/// What a lapsed window comes to: the outcome the Festlegung gives the
/// counterpart's silence, where it gives one.
fn lapse(
    state: &GasSupplierChangeState,
    deadline_id: DeadlineId,
    label: Box<str>,
) -> GasSupplierChangeEvent {
    match state {
        GasSupplierChangeState::GnbPending(data)
            if matches!(
                data.variant,
                GasProcessVariant::EogAnmeldung
                    | GasProcessVariant::Abmeldungsanfrage
                    | GasProcessVariant::AbmeldungNn
            ) =>
        {
            GasSupplierChangeEvent::SchweigenWirksam { deadline_id, label }
        }
        _ => GasSupplierChangeEvent::DeadlineExpired { deadline_id, label },
    }
}

fn notice_message(
    nachricht: crate::zuordnungsmeldung::ZuordnungsmeldungCommand,
) -> Result<PendingOutbox, WorkflowError> {
    use crate::zuordnungsmeldung::{GeliGasZuordnungsmeldungWorkflow, ZuordnungsmeldungState};
    let out = GeliGasZuordnungsmeldungWorkflow::handle(&ZuordnungsmeldungState::New, nachricht)?;
    let [message]: [_; 1] = out
        .outbox
        .try_into()
        .map_err(|_| WorkflowError::rejected("a supplier notice must queue one UTILMD"))?;
    Ok(message)
}

fn sende_meldung(
    state: &GasSupplierChangeState,
    nachricht: crate::zuordnungsmeldung::ZuordnungsmeldungCommand,
) -> Result<WorkflowOutput<GasSupplierChangeEvent>, WorkflowError> {
    use crate::zuordnungsmeldung::ZuordnungsmeldungCommand;
    let ZuordnungsmeldungCommand::Senden {
        meldung,
        location_id,
        sender,
        receiver,
        beteiligte,
        referenz_vorgangsnummer,
        ..
    } = &nachricht
    else {
        return Err(WorkflowError::rejected("an outbound notice is required"));
    };
    let d = state
        .data()
        .ok_or_else(|| WorkflowError::rejected("no GNB process for this notice"))?;
    if meldung.pid() == BEENDIGUNG_PID {
        let message = notice_message(nachricht)?;
        return if d.beendigung.as_ref() == Some(&message.payload) {
            Ok(vec![].into())
        } else {
            Err(WorkflowError::rejected(
                "44037 must match the notice committed with the confirmed application",
            ))
        };
    }
    let pflicht = d
        .abmeldungsanfrage
        .as_ref()
        .ok_or_else(|| WorkflowError::rejected("no GNB Abmeldungsanfrage for this notice"))?;
    let pid = meldung.pid();
    if pid != INFORMATION_PID
        || location_id != &d.malo_id
        || sender != &d.sender
        || receiver.as_str() != pflicht.lfn_mp_id
    {
        return Err(WorkflowError::rejected(
            "notice does not match the originating assignment and parties",
        ));
    }
    if pflicht.anmeldung_vorgangsnummer.trim().is_empty()
        || referenz_vorgangsnummer.as_deref() != Some(pflicht.anmeldung_vorgangsnummer.as_str())
    {
        return Err(WorkflowError::rejected(
            "the Information must reference the originating Anmeldung",
        ));
    }
    if beteiligte.as_slice() != std::slice::from_ref(&d.receiver) {
        return Err(WorkflowError::rejected(
            "the Information must name the incumbent on this inquiry",
        ));
    }
    let message = notice_message(nachricht)?;
    if let Some(committed) = pflicht.gesendet.get(&pid) {
        return if committed == &message.payload {
            Ok(Vec::new().into())
        } else {
            Err(WorkflowError::rejected(
                "a different notice is already queued for this duty",
            ))
        };
    }
    Ok(WorkflowOutput::with_outbox(
        vec![GasSupplierChangeEvent::MeldungGesendet {
            pid,
            original_application: None,
            payload: message.payload.clone(),
        }],
        vec![message],
    ))
}

impl Workflow for GeliGasSupplierChangeWorkflow {
    type State = GasSupplierChangeState;
    type Event = GasSupplierChangeEvent;
    type Command = GasSupplierChangeCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[
        RESPONSE_WINDOW_LABEL,
        MELDEPFLICHT_INFORMATION_LABEL,
        MELDEPFLICHT_BEENDIGUNG_LABEL,
        AUFHEBUNG_LABEL,
    ];
    /// The answer is owed by its Antwortfrist and each Meldepflicht by its
    /// date — every label bounds something owed. The workflow builds the
    /// answer window's lapse notice itself.
    const FRIST_LABELS: &'static [&'static str] = &[
        RESPONSE_WINDOW_LABEL,
        MELDEPFLICHT_INFORMATION_LABEL,
        MELDEPFLICHT_BEENDIGUNG_LABEL,
        AUFHEBUNG_LABEL,
    ];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        let label = deadline.label();
        if !window_open(label, state) {
            return None;
        }
        Some(if label == RESPONSE_WINDOW_LABEL {
            GasSupplierChangeCommand::TimeoutExpired {
                deadline_id: deadline.deadline_id(),
                label: label.into(),
            }
        } else {
            GasSupplierChangeCommand::MeldepflichtVerstrichen {
                label: label.into(),
            }
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            GasSupplierChangeState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            GasSupplierChangeEvent::WithdrawalReceived { request, .. } => {
                let mut state = state;
                if let Some(data) = state.withdrawal_data_mut() {
                    data.withdrawals.push(crate::withdrawal::WithdrawalCase {
                        request: request.clone(),
                        decision: None,
                    });
                }
                state
            }
            GasSupplierChangeEvent::WithdrawalDecided { decision } => {
                let mut state = state;
                if let Some(case) = state
                    .withdrawal_data_mut()
                    .and_then(|d| d.withdrawals.last_mut())
                {
                    case.decision = Some(decision.clone());
                }
                match (state, decision) {
                    (
                        GasSupplierChangeState::ValidationPassed(data),
                        crate::withdrawal::Decision::Confirm,
                    ) => GasSupplierChangeState::Withdrawn(data),
                    (state, _) => state,
                }
            }
            GasSupplierChangeEvent::Initiated {
                variant,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                pruefidentifikator,
                vorgang,
                bilanzierungsmethode,
            } => GasSupplierChangeState::Initiated(GasSupplierChangeData {
                decommission_delivered_at: None,
                withdrawals: vec![],
                displacements: None,
                variant: *variant,
                malo_id: malo_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                message_ref: message_ref.clone(),
                vorgang: (**vorgang).clone(),
                abmeldungsanfrage: None,
                bilanzierungsmethode: bilanzierungsmethode.clone(),
                beendigung: None,
            }),

            GasSupplierChangeEvent::ValidationPassed { .. } => {
                if let GasSupplierChangeState::Initiated(data) = state {
                    if data.variant.is_one_way() {
                        GasSupplierChangeState::Completed(data)
                    } else {
                        GasSupplierChangeState::ValidationPassed(data)
                    }
                } else {
                    state
                }
            }

            GasSupplierChangeEvent::AntwortGesendet {
                displacements,
                response_pid,
                accepted,
                reason,
                ..
            } => match state {
                GasSupplierChangeState::ValidationPassed(mut data) => {
                    if *accepted {
                        data.displacements.clone_from(displacements);
                        GasSupplierChangeState::AntwortGesendet {
                            data,
                            response_pid: *response_pid,
                        }
                    } else {
                        GasSupplierChangeState::Rejected {
                            answered: Some(Box::new(data)),
                            reason: reason
                                .clone()
                                .unwrap_or_else(|| "negative Antwort".to_owned()),
                        }
                    }
                }
                _ => state,
            },

            GasSupplierChangeEvent::GnbProcessInitiated {
                variant,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                pruefidentifikator,
                abmeldungsanfrage,
                ..
            } => {
                let data = GasSupplierChangeData {
                    decommission_delivered_at: None,
                    withdrawals: vec![],
                    displacements: None,
                    variant: *variant,
                    malo_id: malo_id.clone(),
                    sender: sender.clone(),
                    receiver: receiver.clone(),
                    document_date: document_date.clone(),
                    process_date: process_date.clone(),
                    pruefidentifikator: *pruefidentifikator,
                    message_ref: message_ref.clone(),
                    vorgang: LfVorgangsdaten::default(),
                    abmeldungsanfrage: abmeldungsanfrage.clone(),
                    bilanzierungsmethode: None,
                    beendigung: None,
                };
                if variant.is_one_way() {
                    GasSupplierChangeState::Completed(data)
                } else {
                    GasSupplierChangeState::GnbPending(data)
                }
            }

            GasSupplierChangeEvent::DecommissionDelivered { at } => match state {
                GasSupplierChangeState::GnbPending(mut data) => {
                    data.decommission_delivered_at.get_or_insert(*at);
                    GasSupplierChangeState::GnbPending(data)
                }
                other => other,
            },
            GasSupplierChangeEvent::GnbAntwortErhalten {
                accepted,
                reason,
                freigabe,
                ..
            } => match state {
                // The LFA's answer — Zustimmung or Widerspruch — ends the
                // Abmeldungsanfrage as asked and answered; the Anmeldung is
                // decided on it elsewhere, and the Meldepflichten this process
                // carries outlive it.
                GasSupplierChangeState::GnbPending(mut data)
                    if data.abmeldungsanfrage.is_some() =>
                {
                    if let Some(a) = data.abmeldungsanfrage.as_mut() {
                        a.zustimmung = Some(*accepted);
                        a.antwort.clone_from(freigabe);
                    }
                    GasSupplierChangeState::Completed(data)
                }
                GasSupplierChangeState::GnbPending(data) => {
                    if *accepted {
                        GasSupplierChangeState::Completed(data)
                    } else {
                        GasSupplierChangeState::Rejected {
                            answered: None,
                            reason: reason
                                .clone()
                                .unwrap_or_else(|| "negative Antwort".to_owned()),
                        }
                    }
                }
                _ => state,
            },

            GasSupplierChangeEvent::Activated => {
                if let GasSupplierChangeState::AntwortGesendet { data, .. } = state {
                    GasSupplierChangeState::Active(data)
                } else {
                    state
                }
            }

            GasSupplierChangeEvent::SchweigenWirksam { .. } => match state {
                GasSupplierChangeState::GnbPending(mut data) => {
                    if let Some(a) = data.abmeldungsanfrage.as_mut() {
                        a.zustimmung = Some(true);
                    }
                    GasSupplierChangeState::Completed(data)
                }
                other => other,
            },

            GasSupplierChangeEvent::MeldungGesendet {
                pid: BEENDIGUNG_PID,
                payload,
                ..
            } => match state {
                GasSupplierChangeState::AntwortGesendet {
                    mut data,
                    response_pid,
                } => {
                    data.beendigung = Some(payload.clone());
                    GasSupplierChangeState::AntwortGesendet { data, response_pid }
                }
                other => other,
            },
            GasSupplierChangeEvent::MeldungGesendet {
                pid: 44_038,
                payload,
                ..
            } => {
                let sent = |data: &mut GasSupplierChangeData| {
                    if let Some(displaced) = data.displacements.as_mut() {
                        displaced.assignments.retain(|d| {
                            !(payload["receiver"] == d.supplier.as_str()
                                && payload["process_date"] == d.start)
                        });
                    }
                };
                match state {
                    GasSupplierChangeState::AntwortGesendet {
                        mut data,
                        response_pid,
                    } => {
                        sent(&mut data);
                        GasSupplierChangeState::AntwortGesendet { data, response_pid }
                    }
                    GasSupplierChangeState::Active(mut data) => {
                        sent(&mut data);
                        GasSupplierChangeState::Active(data)
                    }
                    other => other,
                }
            }
            GasSupplierChangeEvent::MeldungGesendet { pid, payload, .. } => mit_stand(state, |a| {
                a.gesendet.insert(*pid, payload.clone());
            }),

            GasSupplierChangeEvent::MeldepflichtVerstrichen { .. } => state,

            GasSupplierChangeEvent::Rejected { reason } => GasSupplierChangeState::Rejected {
                answered: None,
                reason: reason.clone(),
            },

            GasSupplierChangeEvent::DeadlineExpired { label, .. } => {
                if state.is_terminal() {
                    state
                } else {
                    GasSupplierChangeState::FristAbgelaufen {
                        label: label.to_string(),
                        offen: Box::new(state),
                    }
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
    )]
    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A lapsed window changes nothing about what the process accepts; only
        // the timeout itself asks about the lapse.
        let lapsed = state;
        let state = state.offen();
        match command {
            GasSupplierChangeCommand::ReceiveWithdrawal {
                request,
                message_ref,
            } => crate::withdrawal::receive(state, request, message_ref),
            GasSupplierChangeCommand::DecideWithdrawal {
                transaction,
                decision,
            } => crate::withdrawal::decide(state, &transaction, decision),
            GasSupplierChangeCommand::SendAntwort { .. }
                if state
                    .data()
                    .and_then(|d| d.withdrawals.last())
                    .is_some_and(|c| c.decision.is_none()) =>
            {
                Err(WorkflowError::rejected(
                    "the original awaits the decision on its addressed withdrawal",
                ))
            }
            GasSupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                validation_passed,
                validation_errors,
                received_at,
                bilanzierungsmethode,
                vorgang,
                fallgruppe,
                gasqualitaet,
            } => {
                if !matches!(state, GasSupplierChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                let variant =
                    GasProcessVariant::from_anfrage_pid(pid.as_u32()).ok_or_else(|| {
                        WorkflowError::rejected(format!(
                            "PID {pid} is not a valid GeLi Gas Anfrage PID \
                             (expected one of: {ANFRAGE_PIDS:?})"
                        ))
                    })?;

                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();
                // Clone before move into Initiated event for ProcessInitiated outbox.
                let malo_id_str = malo_id.as_str().to_owned();
                let process_date_clone = process_date.clone();

                let mut events = vec![GasSupplierChangeEvent::Initiated {
                    variant,
                    sender,
                    receiver,
                    malo_id,
                    document_date,
                    process_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    vorgang: vorgang.clone(),
                    bilanzierungsmethode: bilanzierungsmethode.clone(),
                }];
                if validation_passed {
                    events.push(GasSupplierChangeEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    // No APERAK window: in der Sparte Gas the APERAK is a
                    // Verarbeitbarkeitsfehlermeldung only (APERAK AHB 1.1
                    // Kap. 2.3), so a processable Anmeldung sends none, and a
                    // delivery window for a message that never goes out could
                    // only fire.
                    //
                    // The business answer window, from the one table four
                    // services share. It is **not** 10 Werktage: that is the
                    // LFN's *Vorlauffrist* before Lieferbeginn
                    // (`mako_fristen::antwort::TEN_WERKTAGE_IS_THE_SUPPLIERS_VORLAUFFRIST`),
                    // and using it here sized every Gas answer queue at three
                    // times its real window — an already-lapsed Frist reported
                    // as still running. GeLi Gas 3.0 states 4 / 3 / 2 / 3 WT per
                    // Prozessschritt; a PID the Festlegung does not quantify
                    // gets no deadline rather than an invented one.
                    let process_dl =
                        mako_fristen::antwort::antwort_deadline(pid.as_u32(), received_at)
                            .map(|due| PendingDeadline::new(RESPONSE_WINDOW_LABEL, due));
                    Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        // Notify the GNB ERP via de.mako.engine.process.initiated so it can
                        // decide to Bestätigen or Ablehnen the Anmeldung.
                        // Also carries bilanzierungsmethode + fallgruppe so marktd
                        // can update malo.bilanzierungsmethode / malo.fallgruppe.
                        vec![
                            vorgang
                                .process_initiated(
                                    pid,
                                    &MaLo::new(malo_id_str.clone()),
                                    &sender_mp_id,
                                    &receiver_gln,
                                    &process_date_clone,
                                    // Gas-only facts `marktd` folds into the
                                    // Marktlokation; they never displace a fact
                                    // a tree branches on.
                                    &serde_json::json!({
                                        "new_supplier":         sender_mp_id.as_str(),
                                        "bilanzierungsmethode": bilanzierungsmethode,
                                        "fallgruppe":           fallgruppe,
                                        "gasqualitaet":         gasqualitaet,
                                    }),
                                )
                                .caused_by(1),
                        ],
                        process_dl.into_iter().collect(),
                    ))
                } else {
                    let reason = if validation_errors.is_empty() {
                        "AHB validation failed".to_owned()
                    } else {
                        validation_errors.join("; ")
                    };
                    events.push(GasSupplierChangeEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 (Verarbeitbarkeitsfehlermeldung) — mandatory
                    // per APERAK AHB 1.1 Kap. 2.1.1 when AHB validation fails. The
                    // ingest door opens its delivery window beside it.
                    let outbox = vec![
                        PendingOutbox::aperak_fehler(
                            receiver_gln.as_str(),
                            sender_mp_id.as_str(),
                            message_ref.as_str(),
                            mako_engine::erc::codes::Z29,
                            reason,
                        )
                        .caused_by(0),
                    ];
                    Ok(WorkflowOutput::with_outbox(events, outbox))
                }
            }

            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn,
                beendigung,
                accepted,
                antwort_code,
                antwort_ebd,
                bemerkung,
                obligations,
                displacements,
                stammdaten,
                termin,
                kuendigungsangaben,
                ablehnung,
            } => {
                let data = match state {
                    GasSupplierChangeState::ValidationPassed(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "ValidationPassed",
                            state.status_str(),
                        ));
                    }
                };
                let antwort_ebd = data
                    .variant
                    .antwort_tree(antwort_ebd.as_deref())
                    .map_err(WorkflowError::rejected)?;
                let anfrage_pid = data.pruefidentifikator.as_u32();
                let response_pid = response_pid_for(anfrage_pid, accepted);
                // The answer PID is what goes on the wire; `anfrage_pid` is
                // kept for correlation and audit.
                let wire_pid = response_pid.map_or(anfrage_pid, |p| p.as_u32());
                if termin.is_some() && !matches!(wire_pid, 44_011 | 44_017) {
                    return Err(WorkflowError::rejected(format!(
                        "a Termin of the LFA's own rides the Bestätigung 44011 or 44017 alone, \
                         not the {wire_pid}"
                    )));
                }
                ablehnung
                    .pruefe(wire_pid, &antwort_code)
                    .map_err(WorkflowError::validation)?;
                if wire_pid == 44_018 {
                    kuendigungsangaben
                        .pruefe(anfrage_pid, &antwort_code)
                        .map_err(WorkflowError::validation)?;
                } else if kuendigungsangaben
                    != mako_engine::lf_vorgang::Kuendigungsangaben::default()
                {
                    return Err(WorkflowError::rejected(format!(
                        "the contract facts of an Ablehnung Kündigung ride the 44018 alone, not \
                         the {wire_pid}"
                    )));
                }
                if wire_pid == 44_017 {
                    bestaetigung_kuendigung_vollstaendig(&stammdaten)?;
                }

                // The typed payload the UTILMD renderer reads; the answer
                // flows back the way the request came.
                let v = &data.vorgang;
                let fixed_term = v
                    .gas_anmeldung
                    .as_deref()
                    .and_then(|f| f.fixed_term.clone());
                let mut outbox_payload = UtilmdPayload {
                    pid: wire_pid,
                    bilanzierungsende: match wire_pid {
                        44_002 if bilanzierungsbeginn.is_some() => {
                            fixed_term.as_ref().map(|term| term.end.clone())
                        }
                        44_008 => v.balancing_end.clone(),
                        _ => None,
                    },
                    fixed_term,
                    sender: data.receiver.as_str().to_owned(),
                    receiver: Some(data.sender.as_str().to_owned()),
                    // `A03`/`A04` say no Marktlokation was identified, so the
                    // 44018 names none (`[361]`, UTILMD AHB Gas 1.2 Kap. 5.3,
                    // S. 33) — and neither does a 44003 under `A03`/`A17`
                    // (`[362]`, Kap. 5.6, S. 47).
                    malo: (!matches!(
                        (wire_pid, antwort_code.as_str()),
                        (44_018, "A03" | "A04") | (44_003, "A03" | "A17")
                    ))
                    .then(|| data.malo_id.as_str().to_owned()),
                    dritter_antwortcode: ablehnung.lfa_antwortcode.clone(),
                    beteiligte_marktpartner: ablehnung
                        .beteiligter
                        .iter()
                        .map(|mp| mp.as_str().to_owned())
                        .collect(),
                    lieferbeginn_in_bearbeitung: ablehnung
                        .lieferbeginn_in_bearbeitung
                        .map(wire_tag),
                    naechste_bearbeitung: ablehnung.naechste_bearbeitung.map(wire_tag),
                    document_date: Some(data.document_date.clone()),
                    process_date: Some(termin.unwrap_or_else(|| data.process_date.clone())),
                    // The 44017 restates the date in the qualifier the 44016
                    // used: `DTM+93` „Ende zum" is Muss only „Wenn SG4 DTM+471
                    // … nicht vorhanden" and never beside `Z01` (Bedingungen
                    // `[12]`/`[13]`), and `DTM+471` is Muss „Wenn SG4 DTM+93 …
                    // nicht vorhanden" (`[18]`; UTILMD AHB Gas 1.2 Kap. 5.3,
                    // S. 30–31). `Z01` only answers a „nächstmöglich" Kündigung.
                    dtm_qualifier: (wire_pid == 44_017 && v.naechstmoeglicher_termin.is_some())
                        .then(|| "471".to_owned()),
                    // `SG4 STS+E01` — Muss on every Antwortnachricht; the
                    // renderer writes the one Codeliste the column names.
                    antwort_code: Some(antwort_code.clone()),
                    bemerkung: bemerkung.clone(),
                    // Every Gas Antwort restates the Anfrage's `SG4 STS+7`
                    // Transaktionsgrund and references its `IDE+24` in `SG6
                    // RFF+TN` (UTILMD AHB Gas 1.2, every Antwort column).
                    transaktionsgrund: v.transaktionsgrund.clone(),
                    referenz_vorgangsnummer: v.vorgangsnummer.clone(),
                    // A Bestätigung EoG restates the Bilanzierungsbeginn
                    // (`DTM+158`, Bedingung `[18]`) and carries the
                    // Marktlokation's Stammdaten.
                    bilanzierungsbeginn: if wire_pid == 44_002 {
                        bilanzierungsbeginn.map(|day| day.to_string())
                    } else {
                        v.bilanzierungsbeginn
                            .clone()
                            .filter(|_| accepted && data.variant == GasProcessVariant::EogAnmeldung)
                    },
                    stammdaten,
                    ..UtilmdPayload::default()
                };

                kuendigungsangaben.trage_ein(&mut outbox_payload);
                if beendigung.is_some() && wire_pid != 44_002 {
                    return Err(WorkflowError::rejected(
                        "only a confirmed Gas Anmeldung opens a linked 44037",
                    ));
                }
                let mut all_outbox =
                    vec![PendingOutbox::typed(data.sender.as_str(), &outbox_payload).caused_by(0)];
                if GNB_WECHSEL_ANTWORT_PIDS.contains(&wire_pid) {
                    // The Lieferant that sent the Anfrage is the announced
                    // supplier on an Anmeldung and the leaving one on an
                    // Abmeldung; `accepted`/`outcome` are the verdict.
                    let lieferant = if anfrage_pid == 44_001 {
                        "new_supplier"
                    } else {
                        "old_supplier"
                    };
                    let mut completed = serde_json::json!({
                        "pid":           wire_pid,
                        "malo_id":       data.malo_id.as_str(),
                        "grid_operator": data.receiver.as_str(),
                        "process_date":  data.process_date,
                        "accepted":      accepted,
                        "outcome":       if accepted { "accepted" } else { "rejected" },
                        "antwortcode":   antwort_code,
                        "codeliste":     antwort_ebd,
                    });
                    if let Some(end) = &beendigung
                        && end.ende.to_string().replace('-', "")
                            != data.process_date.replace('-', "")
                    {
                        completed["lfa_lieferende"] =
                            serde_json::json!(end.ende.to_string().replace('-', ""));
                    }
                    if let Some(d) = &displacements {
                        completed["displaced_assignments"] = serde_json::json!(d.assignments);
                    }
                    completed[lieferant] = serde_json::json!(data.sender.as_str());
                    all_outbox
                        .push(PendingOutbox::new("ProcessCompleted", "", completed).caused_by(0));
                }
                if accepted {
                    all_outbox.extend(obligations.into_iter().map(|message| message.caused_by(0)));
                }
                if displacements.is_some() && wire_pid != 44_002 {
                    return Err(WorkflowError::rejected("only a 44002 can displace an LFZ"));
                }
                let due = displacements.as_ref().map(|d| d.due_at);
                let event = GasSupplierChangeEvent::AntwortGesendet {
                    displacements,
                    pid: wire_pid,
                    response_pid,
                    accepted,
                    reason: bemerkung,
                    antwort_code: Some(antwort_code),
                    antwort_ebd: antwort_ebd.map(str::to_owned),
                };
                let mut out = WorkflowOutput::with_outbox(vec![event], all_outbox);
                if let Some(due) = due {
                    out.deadlines
                        .push(PendingDeadline::new(AUFHEBUNG_LABEL, due));
                }
                if let Some(end) = beendigung {
                    let cmd = crate::zuordnungsmeldung::ZuordnungsmeldungCommand::Senden {
                        meldung: crate::zuordnungsmeldung::Zuordnungsmeldung::Beendigung,
                        sender: data.receiver.clone(),
                        receiver: end.lfa,
                        location_id: data.malo_id.clone(),
                        transaktionsgrund: crate::zuordnungsmeldung::grund::BEENDIGUNG_ZUORDNUNG
                            .into(),
                        process_date: Some(end.ende.to_string()),
                        bilanzierungsende: None,
                        beteiligte: vec![],
                        referenz_vorgangsnummer: None,
                    };
                    let message = notice_message(cmd)?;
                    out.events.push(GasSupplierChangeEvent::MeldungGesendet {
                        pid: BEENDIGUNG_PID,
                        original_application: None,
                        payload: message.payload.clone(),
                    });
                    out.outbox.push(message.caused_by(1));
                    out.deadlines.push(PendingDeadline::new(
                        MELDEPFLICHT_BEENDIGUNG_LABEL,
                        end.faellig,
                    ));
                }
                Ok(out)
            }

            GasSupplierChangeCommand::InitiateGnbProcess {
                pid,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                transaktionsgrund,
                bilanzierungsbeginn,
                stammdaten,
                decommissioning,
                abmeldungsanfrage,
            } => {
                if !matches!(state, GasSupplierChangeState::New) {
                    return Err(WorkflowError::invalid_state("New", state.status_str()));
                }
                if !GNB_INITIATOR_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a valid GNB-initiator PID \
                         (expected one of: {GNB_INITIATOR_PIDS:?})"
                    )));
                }
                let variant = GasProcessVariant::from_anfrage_pid(pid.as_u32())
                    .expect("GNB_INITIATOR_PIDS are all valid Anfrage PIDs");
                let nonempty =
                    |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
                if variant == GasProcessVariant::EogAnmeldung {
                    let missing: Vec<&str> = [
                        ("transaktionsgrund", nonempty(&transaktionsgrund)),
                        ("bilanzierungsbeginn", nonempty(&bilanzierungsbeginn)),
                        ("stammdaten", !stammdaten.is_empty()),
                    ]
                    .into_iter()
                    .filter_map(|(field, present)| (!present).then_some(field))
                    .collect();
                    if !missing.is_empty() {
                        return Err(WorkflowError::validation(format!(
                            "an Anmeldung EoG 44013 carries {} — UTILMD AHB Gas 1.2 Kap. 5.9 \
                             makes SG4 STS+7, SG4 DTM+158 and the Marktlokation's Stammdaten \
                             (SG6 Termine, SG8, SG12 Marktlokationsanschrift) Muss",
                            missing.join(", ")
                        )));
                    }
                }

                if (variant == GasProcessVariant::AbmeldungNn) != decommissioning.is_some()
                    || decommissioning.as_ref().is_some_and(|order| {
                        order.distribution_grid_order.trim().is_empty()
                            || transaktionsgrund.as_deref() != Some("Z33")
                    })
                {
                    return Err(WorkflowError::validation(
                        "44007 requires a distribution-grid decommissioning order and Z33",
                    ));
                }

                let abmeldungsanfrage = abmeldungsanfrage_pruefen(
                    variant,
                    abmeldungsanfrage,
                    &process_date,
                    transaktionsgrund.as_deref(),
                )?;

                let mut payload = UtilmdPayload {
                    pid: pid.as_u32(),
                    sender: sender.as_str().to_owned(),
                    receiver: Some(receiver.as_str().to_owned()),
                    malo: Some(malo_id.as_str().to_owned()),
                    document_date: Some(document_date.clone()),
                    process_date: Some(process_date.clone()),
                    message_ref: Some(message_ref.as_str().to_owned()),
                    vorgangsnummer: Some(message_ref.as_str().to_owned()),
                    transaktionsgrund,
                    bilanzierungsende: decommissioning
                        .as_ref()
                        .and_then(|d| d.balancing_end.clone()),
                    bilanzierungsbeginn,
                    stammdaten,
                    ..UtilmdPayload::default()
                };
                if let Some(a) = abmeldungsanfrage.as_deref() {
                    // `SG4 IDE+24`, `SG12 NAD+Z09` „Kundenname aus Anmeldung
                    // Lieferant neu" ([572]) and `SG12 NAD+VY` „Neulieferant"
                    // ([567]) — UTILMD AHB Gas 1.2 Kap. 5.7, column 44010.
                    payload.vorgangsnummer = Some(a.vorgangsnummer.clone());
                    payload.kunde_name = a.kunde_name.clone().filter(|n| !n.trim().is_empty());
                    payload.kunde_namensformat = a
                        .kunde_namensformat
                        .clone()
                        .filter(|f| !f.trim().is_empty());
                    payload.beteiligte_marktpartner = vec![a.lfn_mp_id.clone()];
                }
                let outbox = vec![PendingOutbox::typed(receiver.as_str(), &payload)];

                let event = GasSupplierChangeEvent::GnbProcessInitiated {
                    variant,
                    sender,
                    receiver,
                    malo_id,
                    document_date,
                    process_date,
                    message_ref,
                    pruefidentifikator: pid,
                    decommissioning,
                    abmeldungsanfrage: abmeldungsanfrage.map(|a| AbmeldungsanfrageStand {
                        anmeldung_process_id: a.anmeldung_process_id,
                        anmeldung_vorgangsnummer: a.anmeldung_vorgangsnummer,
                        lfn_mp_id: a.lfn_mp_id,
                        ..AbmeldungsanfrageStand::default()
                    }),
                };
                Ok(WorkflowOutput::with_outbox(vec![event], outbox))
            }

            GasSupplierChangeCommand::RecordDecommissionDelivery {
                transaction,
                recipient,
                at,
            } => {
                let GasSupplierChangeState::GnbPending(data) = state else {
                    if state.is_terminal() {
                        return Ok(vec![].into());
                    }
                    return Err(WorkflowError::invalid_state(
                        "GnbPending",
                        state.status_str(),
                    ));
                };
                if data.variant != GasProcessVariant::AbmeldungNn
                    || data.receiver != recipient
                    || data.message_ref != transaction
                {
                    return Err(WorkflowError::rejected(
                        "the receipt must name the addressed 44007",
                    ));
                }
                if data.decommission_delivered_at.is_some() {
                    return Ok(vec![].into());
                }
                let due = mako_fristen::antwort::antwort_deadline(44_007, at)
                    .ok_or_else(|| WorkflowError::rejected("missing 44007 answer deadline"))?;
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![GasSupplierChangeEvent::DecommissionDelivered { at }],
                    vec![],
                    vec![PendingDeadline::new(RESPONSE_WINDOW_LABEL, due)],
                ))
            }
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag,
                response_pid,
                accepted,
                reason,
                antwort_code,
                zuordnungsende,
            } => {
                let data = match state {
                    GasSupplierChangeState::GnbPending(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "GnbPending",
                            state.status_str(),
                        ));
                    }
                };
                let anfrage_pid = data.pruefidentifikator.as_u32();
                let expected_ok = response_pid_for(anfrage_pid, true);
                let expected_ng = response_pid_for(anfrage_pid, false);
                let valid = expected_ok.map(|p| p == response_pid).unwrap_or(false)
                    || expected_ng.map(|p| p == response_pid).unwrap_or(false);
                if !valid {
                    return Err(WorkflowError::rejected(format!(
                        "response PID {response_pid} does not match anfrage PID {anfrage_pid}"
                    )));
                }
                // The Abmeldungsanfrage's answer resumes the Anmeldung it
                // serves: `processd` decides the 44001 on it (`E_3007`).
                // **Fall b** rides only a Zustimmung.
                let notification = data.abmeldungsanfrage.as_ref().map(|stand| {
                    let mut notification = lfa_antwort_notification(
                        data,
                        stand,
                        antwort_code.as_deref(),
                        accepted,
                        reason.as_deref(),
                        zuordnungsende.as_deref().filter(|_| accepted),
                        false,
                    );
                    notification.payload["antwort_eingang_tag"] = antwort_tag.to_string().into();
                    notification
                });
                let event = GasSupplierChangeEvent::GnbAntwortErhalten {
                    freigabe: (response_pid.as_u32() == 44_011).then_some(GasFreigabe {
                        eingang: antwort_tag,
                        ende: zuordnungsende,
                    }),
                    response_pid,
                    accepted,
                    reason,
                    antwort_ebd: antwort_code
                        .as_ref()
                        .and_then(|_| data.variant.antwort_tree(None).ok().flatten())
                        .map(str::to_owned),
                    antwort_code,
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![event],
                    notification.into_iter().collect(),
                ))
            }

            GasSupplierChangeCommand::SendAufhebungen => {
                let data = state
                    .data()
                    .filter(|d| d.displacements.is_some())
                    .ok_or_else(|| {
                        WorkflowError::rejected("no LFZ assignment on this confirmation")
                    })?;
                let mut out = WorkflowOutput::events(Vec::new());
                for d in &data
                    .displacements
                    .as_ref()
                    .expect("checked above")
                    .assignments
                {
                    if d.tranche || d.location != data.malo_id {
                        return Err(WorkflowError::rejected("invalid Gas LFZ location"));
                    }
                    let message = notice_message(
                        crate::zuordnungsmeldung::ZuordnungsmeldungCommand::Senden {
                            meldung: crate::zuordnungsmeldung::Zuordnungsmeldung::Aufhebung,
                            sender: data.receiver.clone(),
                            receiver: d.supplier.clone(),
                            location_id: data.malo_id.clone(),
                            transaktionsgrund:
                                crate::zuordnungsmeldung::grund::AUFHEBUNG_FRUEHERE_ANMELDUNG.into(),
                            process_date: Some(d.start.clone()),
                            bilanzierungsende: None,
                            beteiligte: vec![data.sender.clone()],
                            referenz_vorgangsnummer: None,
                        },
                    )?;
                    let index = out.events.len();
                    out.events.push(GasSupplierChangeEvent::MeldungGesendet {
                        pid: 44_038,
                        original_application: d.original_application,
                        payload: message.payload.clone(),
                    });
                    out.outbox.push(message.caused_by(index));
                }
                Ok(out)
            }
            GasSupplierChangeCommand::SendeMeldung(nachricht) => sende_meldung(state, *nachricht),

            GasSupplierChangeCommand::MeldepflichtVerstrichen { label } => {
                if label.as_ref() == RESPONSE_WINDOW_LABEL || !window_open(&label, lapsed) {
                    return Ok(vec![].into());
                }
                Ok(vec![GasSupplierChangeEvent::MeldepflichtVerstrichen { label }].into())
            }

            GasSupplierChangeCommand::Activate => match state {
                GasSupplierChangeState::AntwortGesendet { data, .. }
                    if data.variant == GasProcessVariant::LieferbeginnGas =>
                {
                    Ok(WorkflowOutput::events(vec![
                        GasSupplierChangeEvent::Activated,
                    ]))
                }
                GasSupplierChangeState::AntwortGesendet { data, .. } => {
                    Err(WorkflowError::rejected(format!(
                        "Activate is only valid for LieferbeginnGas (44001); \
                         this process is {:?} (PID {})",
                        data.variant, data.pruefidentifikator
                    )))
                }
                _ => Err(WorkflowError::invalid_state(
                    "AntwortGesendet",
                    state.status_str(),
                )),
            },

            GasSupplierChangeCommand::TimeoutExpired { deadline_id, label } => {
                if label.as_ref() != RESPONSE_WINDOW_LABEL || !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                let mut outbox: Vec<PendingOutbox> = vec![];
                if let Some(data) = state.data() {
                    outbox.push(PendingOutbox::new(
                        "AntwortfristAbgelaufen",
                        data.sender.as_str(),
                        serde_json::json!({
                            "pid":            data.pruefidentifikator.as_u32(),
                            "variant":        format!("{:?}", data.variant),
                            "malo_id":        data.malo_id.as_str(),
                            "sender":         data.sender.as_str(),
                            "receiver":       data.receiver.as_str(),
                            "deadline_label": label.as_ref(),
                            "deadline_id":    deadline_id,
                        }),
                    ));
                }
                let event = lapse(state, deadline_id, label);
                // A silent Altlieferant released the Marktlokation: „Beantwortet
                // der Altlieferant die Abmeldungsanfrage des Netzbetreibers
                // nicht fristgerecht, wird die Zuordnung des Altlieferanten zum
                // Tag vor dem Anmeldedatum beendet" (GeLi Gas 3.0 Kap. 3.2.3,
                // S. 9). The Anmeldung is decided on that.
                if let (GasSupplierChangeEvent::SchweigenWirksam { .. }, Some(data)) =
                    (&event, state.data())
                    && let Some(stand) = data.abmeldungsanfrage.as_ref()
                {
                    outbox.push(lfa_antwort_notification(
                        data, stand, None, true, None, None, true,
                    ));
                }
                if outbox.is_empty() {
                    Ok(WorkflowOutput::events(vec![event]))
                } else {
                    Ok(WorkflowOutput::with_outbox(vec![event], outbox))
                }
            }
        }
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// Read-model record for a single GeLi Gas process stream.
#[derive(Debug)]
pub enum GasSupplierChangeRecord {
    /// No `Initiated` event applied yet.
    New {
        /// Total events applied so far.
        event_count: usize,
    },
    /// `Initiated` event applied; process fields now available.
    Active {
        /// Current lifecycle stage.
        status: &'static str,
        /// Process variant.
        variant: GasProcessVariant,
        /// Marktlokation EIC code.
        malo_id: MaLo,
        /// GLN of the sender.
        sender: MarktpartnerCode,
        /// GLN of the receiver.
        receiver: MarktpartnerCode,
        /// BDEW Prüfidentifikator.
        pruefidentifikator: Pruefidentifikator,
        /// Total events applied.
        event_count: usize,
    },
}

impl GasSupplierChangeRecord {
    /// Current lifecycle status label.
    #[must_use]
    pub fn status(&self) -> &'static str {
        match self {
            Self::New { .. } => "New",
            Self::Active { status, .. } => status,
        }
    }

    /// Total events applied.
    #[must_use]
    pub fn event_count(&self) -> usize {
        match self {
            Self::New { event_count } | Self::Active { event_count, .. } => *event_count,
        }
    }

    /// Return domain data if active.
    #[must_use]
    pub fn active_data(&self) -> Option<GasSupplierChangeRecordData<'_>> {
        match self {
            Self::New { .. } => None,
            Self::Active {
                variant,
                malo_id,
                sender,
                receiver,
                pruefidentifikator,
                ..
            } => Some(GasSupplierChangeRecordData {
                variant: *variant,
                malo_id,
                sender,
                receiver,
                pruefidentifikator,
            }),
        }
    }
}

impl Default for GasSupplierChangeRecord {
    fn default() -> Self {
        Self::New { event_count: 0 }
    }
}

/// Borrowed view of `Active` record fields.
#[derive(Debug, Clone, Copy)]
pub struct GasSupplierChangeRecordData<'a> {
    /// Process variant.
    pub variant: GasProcessVariant,
    /// Marktlokation EIC code.
    pub malo_id: &'a MaLo,
    /// GLN of the sender.
    pub sender: &'a MarktpartnerCode,
    /// GLN of the receiver.
    pub receiver: &'a MarktpartnerCode,
    /// BDEW Prüfidentifikator.
    pub pruefidentifikator: &'a Pruefidentifikator,
}

/// In-process read model for all GeLi Gas process streams.
#[derive(Debug, Default)]
pub struct GasSupplierChangeProjection {
    /// Map of stream ID → record.
    pub records: HashMap<String, GasSupplierChangeRecord>,
    /// Highest event sequence number processed.
    pub last_seq: u64,
}

impl Projection for GasSupplierChangeProjection {
    fn name(&self) -> &'static str {
        "GasSupplierChangeProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);
        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        let Ok(event) = envelope.decode::<GasSupplierChangeEvent>() else {
            return;
        };

        match record {
            GasSupplierChangeRecord::New { event_count }
            | GasSupplierChangeRecord::Active { event_count, .. } => *event_count += 1,
        }

        match event {
            GasSupplierChangeEvent::WithdrawalReceived { .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record
                    && *status == "ValidationPassed"
                {
                    *status = "WithdrawalPending";
                }
            }
            GasSupplierChangeEvent::WithdrawalDecided { decision } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record
                    && *status == "WithdrawalPending"
                {
                    *status = if decision == crate::withdrawal::Decision::Confirm {
                        "Withdrawn"
                    } else {
                        "ValidationPassed"
                    };
                }
            }
            GasSupplierChangeEvent::Initiated {
                variant,
                malo_id,
                sender,
                receiver,
                pruefidentifikator,
                ..
            }
            | GasSupplierChangeEvent::GnbProcessInitiated {
                variant,
                malo_id,
                sender,
                receiver,
                pruefidentifikator,
                ..
            } => {
                let count = record.event_count();
                *record = GasSupplierChangeRecord::Active {
                    status: "Initiated",
                    variant,
                    malo_id,
                    sender,
                    receiver,
                    pruefidentifikator,
                    event_count: count,
                };
            }
            GasSupplierChangeEvent::ValidationPassed { .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = "ValidationPassed";
                }
            }
            GasSupplierChangeEvent::AntwortGesendet { accepted, .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = if accepted {
                        "AntwortGesendet"
                    } else {
                        "Rejected"
                    };
                }
            }
            GasSupplierChangeEvent::GnbAntwortErhalten { accepted, .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = if accepted { "Completed" } else { "Rejected" };
                }
            }
            GasSupplierChangeEvent::Activated => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = "Active";
                }
            }
            GasSupplierChangeEvent::SchweigenWirksam { .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = "Completed";
                }
            }
            GasSupplierChangeEvent::Rejected { .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = "Rejected";
                }
            }
            // The Meldepflichten an Abmeldungsanfrage carries do not move its
            // status.
            GasSupplierChangeEvent::MeldungGesendet { .. }
            | GasSupplierChangeEvent::DecommissionDelivered { .. }
            | GasSupplierChangeEvent::MeldepflichtVerstrichen { .. } => {}
            GasSupplierChangeEvent::DeadlineExpired { .. } => {
                if let GasSupplierChangeRecord::Active { status, .. } = record {
                    *status = "FristAbgelaufen";
                }
            }
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

/// A Bestätigung Kündigung 44017 carries `SG8 SEQ+Z01` with `SG9 QTY+Z09`
/// Vorjahresverbrauch, `SG12 NAD+Z09` Kunde des LF and `SG12 NAD+DP`
/// Marktlokationsanschrift, all Muss (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–35).
fn bestaetigung_kuendigung_vollstaendig(stammdaten: &Stammdaten) -> Result<(), WorkflowError> {
    let qualifier = |s: &mako_engine::payload::StammdatenSegment, tag: &str, q: &str| {
        s.tag == tag
            && s.elemente
                .first()
                .and_then(|e| e.first())
                .is_some_and(|v| v == q)
    };
    let missing: Vec<&str> = [
        (
            "SG8 SEQ+Z01 with SG9 QTY+Z09 Vorjahresverbrauch",
            stammdaten
                .bloecke
                .iter()
                .any(|b| b.seq == "Z01" && b.segmente.iter().any(|s| qualifier(s, "QTY", "Z09"))),
        ),
        (
            "SG12 NAD+Z09 Kunde des LF",
            stammdaten.sg12.iter().any(|s| qualifier(s, "NAD", "Z09")),
        ),
        (
            "SG12 NAD+DP Marktlokationsanschrift",
            stammdaten.sg12.iter().any(|s| qualifier(s, "NAD", "DP")),
        ),
    ]
    .into_iter()
    .filter_map(|(what, present)| (!present).then_some(what))
    .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(WorkflowError::validation(format!(
            "a Bestätigung Kündigung 44017 carries {} — UTILMD AHB Gas 1.2 Kap. 5.3 makes them \
             Muss",
            missing.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use mako_engine::ids::DeadlineId;

    use super::*;

    fn pid(n: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(n).expect("test PID")
    }

    #[test]
    fn recorded_application_facts_fold_with_additional_fields() {
        let wire = serde_json::json!({
            "type":"Initiated",
            "data":{
                "variant":"LieferbeginnGas","sender":"9800000000001","receiver":"9800000000002",
                "malo_id":"51238696012","document_date":"20261212","message_ref":"R1",
                "pruefidentifikator":44001, "vorgang":{"extra_field":true}
            }
        });
        let event = serde_json::from_value(wire).unwrap();
        let state = GeliGasSupplierChangeWorkflow::apply(GasSupplierChangeState::New, &event);
        assert!(matches!(state, GasSupplierChangeState::Initiated(_)));
    }

    /// The answers a GNB receives are exactly the answers to the Anfragen it
    /// sends, and the PID's acceptance agrees with `response_pid_for`. A pair
    /// missing here leaves that answer built as an Anfrage, which the workflow
    /// refuses — the GNB's Verlauf never shows it.
    #[test]
    fn gnb_antwort_pids_are_the_answers_to_the_gnb_anfragen() {
        let mut derived: Vec<u32> = GNB_INITIATOR_PIDS
            .iter()
            .flat_map(|&a| [true, false].map(|ok| (response_pid_for(a, ok), ok)))
            .filter_map(|(p, ok)| p.map(|p| (p.as_u32(), ok)))
            .inspect(|&(p, ok)| assert_eq!(gnb_antwort_accepted(p), Some(ok), "{p}"))
            .map(|(p, _)| p)
            .collect();
        derived.sort_unstable();
        assert_eq!(derived, GNB_ANTWORT_PIDS);
        assert_eq!(gnb_antwort_accepted(44002), None, "an answer the GNB sends");
    }

    fn malo() -> MaLo {
        MaLo::new("DE0000000001234567890000000000001")
    }
    fn sender() -> MarktpartnerCode {
        MarktpartnerCode::new("4012345000023")
    }
    fn receiver() -> MarktpartnerCode {
        MarktpartnerCode::new("9900357000004")
    }

    #[test]
    fn verlauf_states_the_messages() {
        let anfrage = GasSupplierChangeEvent::Initiated {
            variant: GasProcessVariant::LieferbeginnGas,
            sender: sender(),
            receiver: receiver(),
            malo_id: malo(),
            document_date: "20250115".to_owned(),
            process_date: "20250301".to_owned(),
            message_ref: MessageRef::new("MSG-GELI-001"),
            pruefidentifikator: pid(44001),
            vorgang: Box::default(),
            bilanzierungsmethode: None,
        };
        assert_eq!(
            anfrage.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(44001),
                message_ref: Some("MSG-GELI-001".to_owned()),
            })
        );
        let antwort = GasSupplierChangeEvent::AntwortGesendet {
            displacements: None,
            pid: 44002,
            response_pid: Some(pid(44002)),
            accepted: true,
            reason: None,
            antwort_code: None,
            antwort_ebd: None,
        };
        assert_eq!(
            antwort.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(44002),
                message_ref: None,
            })
        );
        // A one-way process has no Antwort PID; the UTILMD G it sends carries
        // the Anfrage PID, and that is what the thread states.
        let einweg = GasSupplierChangeEvent::AntwortGesendet {
            displacements: None,
            pid: 44019,
            response_pid: None,
            accepted: true,
            reason: None,
            antwort_code: None,
            antwort_ebd: None,
        };
        assert_eq!(einweg.verlauf().and_then(|v| v.pid), Some(44019));
        // The APERAK 313 queued beside a validation failure.
        let rejected = GasSupplierChangeEvent::Rejected {
            reason: "x".to_owned(),
        };
        assert_eq!(
            rejected.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            })
        );
        let gnb_antwort = GasSupplierChangeEvent::GnbAntwortErhalten {
            freigabe: None,
            response_pid: pid(44015),
            accepted: false,
            reason: None,
            antwort_code: None,
            antwort_ebd: None,
        };
        assert_eq!(
            gnb_antwort.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(44015),
                message_ref: None,
            })
        );
        assert_eq!(GasSupplierChangeEvent::Activated.verlauf(), None);
        let passed = GasSupplierChangeEvent::ValidationPassed {
            message_ref: MessageRef::new("MSG-GELI-001"),
        };
        assert_eq!(passed.verlauf(), None);
    }

    /// A fixed receipt instant, so the published-deadline comparison is exact.
    const RECEIVED_AT: time::OffsetDateTime = time::macros::datetime!(2025-01-15 08:00 UTC);

    fn receive_cmd(p: u32, valid: bool) -> GasSupplierChangeCommand {
        GasSupplierChangeCommand::ReceiveUtilmd {
            pid: pid(p),
            sender: sender(),
            receiver: receiver(),
            malo_id: malo(),
            document_date: "20250115".to_owned(),
            process_date: "20250301".to_owned(),
            message_ref: MessageRef::new("MSG-GELI-001"),
            validation_passed: valid,
            validation_errors: if valid {
                vec![]
            } else {
                vec!["AHB violation".to_owned()]
            },
            received_at: RECEIVED_AT,
            bilanzierungsmethode: None,
            vorgang: Box::default(),
            fallgruppe: None,
            gasqualitaet: None,
        }
    }

    fn gnb_cmd(p: u32) -> GasSupplierChangeCommand {
        GasSupplierChangeCommand::InitiateGnbProcess {
            pid: pid(p),
            sender: sender(),
            receiver: receiver(),
            malo_id: malo(),
            document_date: "20250115".to_owned(),
            process_date: "20250301".to_owned(),
            message_ref: MessageRef::new("MSG-GNB-001"),
            transaktionsgrund: match p {
                44013 => Some("Z36".to_owned()),
                44010 => Some("E03".to_owned()),
                44007 => Some("Z33".to_owned()),
                _ => None,
            },
            bilanzierungsbeginn: (p == 44013).then(|| "20250301".to_owned()),
            stammdaten: if p == 44013 {
                eog_stammdaten()
            } else {
                Stammdaten::default()
            },
            decommissioning: (p == 44007).then(|| GasDecommissioning {
                distribution_grid_order: "ORDER-7".into(),
                balancing_end: None,
            }),
            abmeldungsanfrage: (p == 44010).then(|| Box::new(abmeldungsanfrage(LFN))),
        }
    }

    /// The Neulieferant of the Anmeldung a 44010 serves — not the LFA it is
    /// sent to (`receiver()`).
    const LFN: &str = "9870111000002";

    fn abmeldungsanfrage(lfn: &str) -> GnbAbmeldungsanfrage {
        GnbAbmeldungsanfrage {
            anmeldung_process_id: "11111111-1111-1111-1111-111111111111".to_owned(),
            anmeldung_vorgangsnummer: "ORIGINAL".into(),
            lfn_mp_id: lfn.to_owned(),
            kunde_name: Some("Mustermann".to_owned()),
            kunde_namensformat: Some("Z01".to_owned()),
            vorgangsnummer: "ANF-1".to_owned(),
        }
    }

    /// A 44013's Stammdaten, reduced to one segment per part — the AHB check
    /// of what renders is makod's.
    fn eog_stammdaten() -> Stammdaten {
        use mako_engine::payload::{StammdatenBlock, StammdatenSegment};
        let seg = |tag: &str, el: &[&[&str]]| StammdatenSegment {
            tag: tag.to_owned(),
            elemente: el
                .iter()
                .map(|e| e.iter().map(|c| (*c).to_owned()).collect())
                .collect(),
        };
        Stammdaten {
            sg6: vec![seg("RFF", &[&["Z18", "51238696012"]])],
            bloecke: vec![StammdatenBlock {
                zeitraum_id: None,
                seq: "Z01".to_owned(),
                segmente: vec![seg("CCI", &[&[], &[], &["Z15"]])],
            }],
            sg12: vec![seg("NAD", &[&["DP"], &[], &[], &[], &["Musterstr. 1"]])],
            ..Stammdaten::default()
        }
    }

    fn apply_all(
        state: GasSupplierChangeState,
        events: &[GasSupplierChangeEvent],
    ) -> GasSupplierChangeState {
        events
            .iter()
            .fold(state, GeliGasSupplierChangeWorkflow::apply)
    }

    // ── response_pid_for coverage ─────────────────────────────────────────────

    #[test]
    fn response_pid_table_is_correct() {
        let pairs: &[(u32, u32, u32)] = &[
            (44001, 44002, 44003),
            (44004, 44005, 44006),
            (44007, 44008, 44009),
            (44010, 44011, 44012),
            (44013, 44014, 44015),
            (44016, 44017, 44018),
        ];
        for &(anfrage, ok, ng) in pairs {
            assert_eq!(
                response_pid_for(anfrage, true).map(|p| p.as_u32()),
                Some(ok),
                "anfrage {anfrage} -> ok {ok}"
            );
            assert_eq!(
                response_pid_for(anfrage, false).map(|p| p.as_u32()),
                Some(ng),
                "anfrage {anfrage} -> ng {ng}"
            );
        }
        assert_eq!(response_pid_for(44019, true), None);
        assert_eq!(response_pid_for(44019, false), None);
        assert_eq!(
            response_pid_for(44020, true).map(|p| p.as_u32()),
            Some(44021)
        );
        assert_eq!(response_pid_for(44020, false), None);
    }

    // ── Lieferbeginn Gas (44001) ──────────────────────────────────────────────

    #[test]
    fn lieferbeginn_happy_path_to_active() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        assert_eq!(out.events.len(), 2);
        assert!(matches!(
            out.events[0],
            GasSupplierChangeEvent::Initiated {
                variant: GasProcessVariant::LieferbeginnGas,
                ..
            }
        ));
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::ValidationPassed(_)));

        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(
            !out.outbox.is_empty(),
            "must include the UTILMD answer outbox entry"
        );
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: true, .. }
            if p.as_u32() == 44002
        ));
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            GasSupplierChangeState::AntwortGesendet { .. }
        ));

        let out = GeliGasSupplierChangeWorkflow::handle(&state, GasSupplierChangeCommand::Activate)
            .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Active(d) if d.malo_id == malo()));
    }

    #[test]
    fn lieferbeginn_negative_antwort_rejects() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: false,
                antwort_code: "E17".to_owned(),
                antwort_ebd: None,
                bemerkung: Some("MaLo nicht bekannt".to_owned()),
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: false, .. }
            if p.as_u32() == 44003
        ));
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Rejected { .. }));
    }

    // ── Lieferende Gas (44002) ────────────────────────────────────────────────

    #[test]
    fn abmeldung_positive_antwort_is_pid_44005() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44004, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: true, .. }
            if p.as_u32() == 44005
        ));
    }

    // ── Abmeldung NN (44007) — responder (LFN) ───────────────────────────────

    #[test]
    fn abmeldung_nn_responder_positive_antwort_is_pid_44008() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44007, true)).unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(
            &state,
            GasSupplierChangeState::ValidationPassed(d)
            if d.variant == GasProcessVariant::AbmeldungNn
        ));
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: true, .. }
            if p.as_u32() == 44008
        ));
    }

    // ── Abmeldung NN (44007) — initiator (GNB) ───────────────────────────────

    #[test]
    fn only_delivery_to_the_addressed_lf_opens_the_decommissioning_window() {
        let issued =
            GeliGasSupplierChangeWorkflow::handle(&GasSupplierChangeState::New, gnb_cmd(44007))
                .unwrap();
        assert!(issued.deadlines.is_empty());
        let state = apply_all(GasSupplierChangeState::New, &issued.events);
        let window = deadline(RESPONSE_WINDOW_LABEL);
        assert!(GeliGasSupplierChangeWorkflow::on_deadline(&window, &state).is_none());
        let delivery = |recipient| GasSupplierChangeCommand::RecordDecommissionDelivery {
            transaction: MessageRef::new("MSG-GNB-001"),
            recipient,
            at: RECEIVED_AT,
        };
        assert!(GeliGasSupplierChangeWorkflow::handle(&state, delivery(sender())).is_err());
        let delivered =
            GeliGasSupplierChangeWorkflow::handle(&state, delivery(receiver())).unwrap();
        assert_eq!(delivered.deadlines.len(), 1);
        assert_eq!(
            Some(delivered.deadlines[0].due_at),
            mako_fristen::antwort::antwort_deadline(44007, RECEIVED_AT)
        );
        let state = apply_all(state, &delivered.events);
        assert!(
            GeliGasSupplierChangeWorkflow::handle(&state, delivery(receiver()))
                .unwrap()
                .events
                .is_empty()
        );
        let due = GeliGasSupplierChangeWorkflow::on_deadline(&window, &state).unwrap();
        let lapsed = GeliGasSupplierChangeWorkflow::handle(&state, due).unwrap();
        assert!(matches!(
            lapsed.events.as_slice(),
            [GasSupplierChangeEvent::SchweigenWirksam { .. }]
        ));
    }

    #[test]
    fn abmeldung_nn_gnb_initiator_positive_completes() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44007)).unwrap();
        assert!(!out.outbox.is_empty());
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::GnbPending(_)));

        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(44008),
                accepted: true,
                reason: None,
                antwort_code: None,
                zuordnungsende: None,
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Completed(_)));
    }

    #[test]
    fn abmeldung_nn_gnb_initiator_negative_rejects() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44007)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(44009),
                accepted: false,
                reason: Some("abgelehnt".to_owned()),
                antwort_code: None,
                zuordnungsende: None,
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Rejected { .. }));
    }

    #[test]
    fn gnb_antwort_wrong_pid_is_rejected() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44007)).unwrap();
        let state = apply_all(state, &out.events);
        let err = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(44011),
                accepted: true,
                reason: None,
                antwort_code: None,
                zuordnungsende: None,
            },
        )
        .expect_err("PID mismatch must be rejected");
        assert!(
            err.to_string().contains("44011") || err.to_string().contains("44007"),
            "{err}"
        );
    }

    // ── Abmeldungsanfrage (44010) and EoG Anmeldung (44013) ──────────────────

    #[test]
    fn abmeldungsanfrage_gnb_initiator_completes() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44010)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(44011),
                accepted: true,
                reason: None,
                antwort_code: None,
                zuordnungsende: None,
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Completed(_)));
    }

    #[test]
    fn eog_anmeldung_gnb_initiator_completes() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44013)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(44014),
                accepted: true,
                reason: None,
                antwort_code: None,
                zuordnungsende: None,
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Completed(_)));
    }

    /// The 44013 carries what the AHB makes Muss on it: the Transaktionsgrund,
    /// the Bilanzierungsbeginn and the Marktlokation's Stammdaten reach the
    /// outbox payload under the keys the UTILMD renderer reads.
    #[test]
    fn eog_anmeldung_outbox_carries_its_muss_facts() {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            gnb_cmd(44013),
        )
        .unwrap();
        let [utilmd] = out.outbox.as_slice() else {
            panic!("one UTILMD, got {}", out.outbox.len());
        };
        let p: UtilmdPayload = serde_json::from_value(utilmd.payload.clone()).unwrap();
        assert_eq!(p.pid, 44013);
        assert_eq!(p.transaktionsgrund.as_deref(), Some("Z36"));
        assert_eq!(p.bilanzierungsbeginn.as_deref(), Some("20250301"));
        assert_eq!(p.stammdaten, eog_stammdaten());
    }

    /// A 44013 lacking a Muss fact is refused, naming each one missing.
    #[test]
    fn eog_anmeldung_without_its_muss_facts_is_refused() {
        let GasSupplierChangeCommand::InitiateGnbProcess {
            pid,
            sender,
            receiver,
            malo_id,
            document_date,
            process_date,
            message_ref,
            ..
        } = gnb_cmd(44013)
        else {
            unreachable!()
        };
        let err = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            GasSupplierChangeCommand::InitiateGnbProcess {
                pid,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                transaktionsgrund: None,
                bilanzierungsbeginn: Some(" ".to_owned()),
                stammdaten: Stammdaten::default(),
                decommissioning: None,
                abmeldungsanfrage: None,
            },
        )
        .expect_err("refused");
        let text = err.to_string();
        for field in ["transaktionsgrund", "bilanzierungsbeginn", "stammdaten"] {
            assert!(text.contains(field), "names {field}: {text}");
        }
    }

    // ── Kündigung beim alten LF (44016) ──────────────────────────────────────

    #[test]
    fn kuendigung_lfa_positive_antwort_is_pid_44017() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44016, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: kuendigung_stammdaten(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: true, .. }
            if p.as_u32() == 44017
        ));
    }

    /// What a 44017 restates: the Vorjahresverbrauch, the Kunde des LF and
    /// the Marktlokationsanschrift (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–35).
    fn kuendigung_stammdaten() -> Stammdaten {
        use mako_engine::payload::{StammdatenBlock, StammdatenSegment};
        let seg = |tag: &str, el: &[&[&str]]| StammdatenSegment {
            tag: tag.to_owned(),
            elemente: el
                .iter()
                .map(|e| e.iter().map(|s| (*s).to_owned()).collect())
                .collect(),
        };
        Stammdaten {
            bloecke: vec![StammdatenBlock {
                seq: "Z01".to_owned(),
                zeitraum_id: None,
                segmente: vec![seg("QTY", &[&["Z09", "18000", "KWH"]])],
            }],
            sg12: vec![
                seg(
                    "NAD",
                    &[
                        &["Z09"],
                        &[],
                        &[],
                        &["Erika Mustermann", "", "", "", "", "Z01"],
                    ],
                ),
                seg(
                    "NAD",
                    &[
                        &["DP"],
                        &[],
                        &[],
                        &[],
                        &["Hauptstr. 1"],
                        &["Musterstadt"],
                        &[],
                        &["12345"],
                        &["DE"],
                    ],
                ),
            ],
            ..Stammdaten::default()
        }
    }

    /// The 44017 is refused without any of the three Muss facts.
    #[test]
    fn a_44017_without_its_stammdaten_is_refused() {
        let full = kuendigung_stammdaten();
        let mut ohne_menge = full.clone();
        ohne_menge.bloecke.clear();
        let mut ohne_kunde = full.clone();
        ohne_kunde.sg12.remove(0);
        let mut ohne_anschrift = full;
        ohne_anschrift.sg12.pop();
        for (stammdaten, what) in [
            (ohne_menge, "QTY+Z09"),
            (ohne_kunde, "NAD+Z09"),
            (ohne_anschrift, "NAD+DP"),
        ] {
            let mut cmd = lfa_antwort(true, "E15", None);
            if let GasSupplierChangeCommand::SendAntwort { stammdaten: s, .. } = &mut cmd {
                *s = stammdaten;
            }
            let err = GeliGasSupplierChangeWorkflow::handle(&received(44016, None), cmd)
                .unwrap_err()
                .to_string();
            assert!(err.contains(what), "{what}: {err}");
        }
    }

    fn lfa_antwort(accepted: bool, code: &str, termin: Option<&str>) -> GasSupplierChangeCommand {
        GasSupplierChangeCommand::SendAntwort {
            bilanzierungsbeginn: None,
            beendigung: None,
            accepted,
            antwort_code: code.to_owned(),
            antwort_ebd: None,
            bemerkung: None,
            obligations: vec![],
            displacements: None,
            stammdaten: if accepted {
                kuendigung_stammdaten()
            } else {
                Stammdaten::default()
            },
            termin: termin.map(str::to_owned),
            kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
            ablehnung: AnmeldungAblehnung::default(),
        }
    }

    fn received(p: u32, naechstmoeglich: Option<&str>) -> GasSupplierChangeState {
        let mut cmd = receive_cmd(p, true);
        if let GasSupplierChangeCommand::ReceiveUtilmd { vorgang, .. } = &mut cmd {
            vorgang.naechstmoeglicher_termin = naechstmoeglich.map(str::to_owned);
        }
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, cmd).unwrap();
        apply_all(state, &out.events)
    }

    /// A 44017 restates the date in the qualifier the 44016 used, and a `Z01`
    /// names the LFA's own date: `DTM+471` answers a „nächstmöglich"
    /// Kündigung (UTILMD AHB Gas 1.2 Kap. 5.3, S. 30–31, Bedingungen `[12]`,
    /// `[13]`, `[18]`).
    #[test]
    fn a_44017_restates_the_kuendigung_date_in_its_own_qualifier() {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &received(44016, Some("20250301")),
            lfa_antwort(true, "Z01", Some("20250630")),
        )
        .unwrap();
        let p = &out.outbox[0].payload;
        assert_eq!(p["pid"], 44017);
        assert_eq!(p["dtm_qualifier"], "471");
        assert_eq!(p["process_date"], "20250630");

        let out = GeliGasSupplierChangeWorkflow::handle(
            &received(44016, None),
            lfa_antwort(true, "E15", None),
        )
        .unwrap();
        let p = &out.outbox[0].payload;
        assert!(
            p.get("dtm_qualifier").is_none(),
            "a fixed-date Kündigung keeps DTM+93"
        );
        assert_eq!(p["process_date"], "20250301");
    }

    /// The 44011's Muss `DTM+93` carries the LFA's own Vertragsende when it
    /// states one (UTILMD AHB Gas 1.2 Kap. 5.7, S. 67); no Ablehnung takes one.
    #[test]
    fn the_lfa_states_its_own_date_on_a_bestaetigung_alone() {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &received(44010, None),
            lfa_antwort(true, "E15", Some("20250331")),
        )
        .unwrap();
        let p = &out.outbox[0].payload;
        assert_eq!(p["pid"], 44011);
        assert_eq!(p["process_date"], "20250331");
        assert!(p.get("dtm_qualifier").is_none());

        for (anfrage, code) in [(44016, "Z12"), (44010, "Z12")] {
            let refused = GeliGasSupplierChangeWorkflow::handle(
                &received(anfrage, None),
                lfa_antwort(false, code, Some("20250331")),
            );
            assert!(refused.is_err(), "{anfrage}: an Ablehnung takes no Termin");
        }
    }

    // ── Bestandsliste (44019) — one-way ──────────────────────────────────────

    #[test]
    fn bestandsliste_initiator_completes_immediately() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44019)).unwrap();
        assert!(!out.outbox.is_empty());
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, GasSupplierChangeState::Completed(_)),
            "Bestandsliste (one-way) must complete immediately"
        );
    }

    #[test]
    fn bestandsliste_responder_completes_after_validation() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44019, true)).unwrap();
        assert_eq!(out.events.len(), 2, "Initiated + ValidationPassed");
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, GasSupplierChangeState::Completed(_)),
            "Bestandsliste receipt must auto-complete; got: {state:?}"
        );
    }

    // ── Änderungsmeldung (44020) ──────────────────────────────────────────────

    #[test]
    fn aenderungsmeldung_positive_antwort_is_pid_44021() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44020, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        assert!(matches!(
            &out.events[0],
            GasSupplierChangeEvent::AntwortGesendet { response_pid: Some(p), accepted: true, .. }
            if p.as_u32() == 44021
        ));
    }

    // ── Validation failure across all Anfrage PIDs ────────────────────────────

    #[test]
    fn validation_failure_rejects_for_all_anfrage_pids() {
        for &anfrage_pid in ANFRAGE_PIDS {
            let state = GasSupplierChangeState::default();
            let out =
                GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(anfrage_pid, false))
                    .unwrap_or_else(|e| panic!("PID {anfrage_pid}: {e}"));
            let state = apply_all(state, &out.events);
            assert!(
                matches!(state, GasSupplierChangeState::Rejected { .. }),
                "PID {anfrage_pid}: expected Rejected after validation failure"
            );
        }
    }

    // ── PID guards ────────────────────────────────────────────────────────────

    #[test]
    fn antwort_pids_cannot_start_a_process_via_receive_utilmd() {
        for &antwort_pid in ANTWORT_PIDS {
            let state = GasSupplierChangeState::default();
            GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(antwort_pid, true))
                .expect_err(&format!("Antwort PID {antwort_pid} must be rejected"));
        }
    }

    #[test]
    fn non_gnb_pid_for_initiate_gnb_is_rejected() {
        let state = GasSupplierChangeState::default();
        let err = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44001))
            .expect_err("44001 is not a GNB-initiator PID");
        assert!(err.to_string().contains("44001"), "{err}");
    }

    // ── Activate guard ────────────────────────────────────────────────────────

    #[test]
    fn activate_rejected_for_non_lieferbeginn_variant() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44004, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        let err = GeliGasSupplierChangeWorkflow::handle(&state, GasSupplierChangeCommand::Activate)
            .expect_err("Activate must fail for LieferendeGas (44002)");
        assert!(
            err.to_string().contains("LieferbeginnGas") || err.to_string().contains("44002"),
            "{err}"
        );
    }

    // ── Deadline handling ─────────────────────────────────────────────────────

    /// The business answer window comes from `mako_fristen::antwort`, not from
    /// a literal: GeLi Gas 3.0 states 4 / 3 / 2 Werktage per Prozessschritt,
    /// while the familiar 10 Werktage is the **LFN's Vorlauffrist**.
    #[test]
    fn the_answer_deadline_is_the_published_one_not_ten_werktage() {
        for &anfrage_pid in ANFRAGE_PIDS {
            let out = GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                receive_cmd(anfrage_pid, true),
            )
            .unwrap_or_else(|e| panic!("PID {anfrage_pid}: {e}"));

            let registered = out
                .deadlines
                .iter()
                .find(|d| &*d.label == RESPONSE_WINDOW_LABEL)
                .map(|d| d.due_at);
            let published = mako_fristen::antwort::antwort_deadline(anfrage_pid, RECEIVED_AT);
            assert_eq!(
                registered, published,
                "PID {anfrage_pid}: the registered answer deadline must be the published one"
            );
        }
    }

    /// A PID the Festlegung does not quantify gets **no** answer deadline —
    /// never an invented one. `mako_fristen` returns `None` for „unknown", and
    /// a fabricated window is worse than none: it manufactures a breach.
    #[test]
    fn an_unquantified_pid_registers_no_answer_deadline() {
        let unquantified: Vec<u32> = ANFRAGE_PIDS
            .iter()
            .copied()
            .filter(|p| mako_fristen::antwort::antwortfrist(*p, RECEIVED_AT).is_none())
            .collect();
        assert!(
            !unquantified.is_empty(),
            "44019/44020 have no published Antwortfrist — if that changed, retire this test"
        );
        for pid in unquantified {
            let out = GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                receive_cmd(pid, true),
            )
            .unwrap_or_else(|e| panic!("PID {pid}: {e}"));
            assert!(
                !out.deadlines
                    .iter()
                    .any(|d| &*d.label == RESPONSE_WINDOW_LABEL),
                "PID {pid}: no published window, so no answer deadline"
            );
        }
    }

    fn timeout(label: &str) -> GasSupplierChangeCommand {
        GasSupplierChangeCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: label.into(),
        }
    }

    /// The GNB's own answer window lapsing is a Frist breach, not a rejection:
    /// GeLi Gas 3.0 Kap. 3.2.3 gives the lapse no outcome, so the Anmeldung is
    /// still owed its answer — and can still be given it.
    #[test]
    fn a_lapsed_answer_window_leaves_the_anmeldung_open() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out =
            GeliGasSupplierChangeWorkflow::handle(&state, timeout(RESPONSE_WINDOW_LABEL)).unwrap();
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, GasSupplierChangeState::FristAbgelaufen { .. }),
            "{state:?}"
        );
        assert!(
            mako_engine::workflow::OccupiesBusinessKey::occupies_business_key(&state),
            "a lapsed Anmeldung still holds its MaLo"
        );

        // A second firing of the same window does nothing.
        let again =
            GeliGasSupplierChangeWorkflow::handle(&state, timeout(RESPONSE_WINDOW_LABEL)).unwrap();
        assert!(again.events.is_empty());

        // The late answer still goes out and moves the process on.
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            GasSupplierChangeState::AntwortGesendet { .. }
        ));
    }

    /// Once the GNB has answered, its answer window is closed: the Anmeldung
    /// waits for the Lieferbeginn, and neither the window nor a delivery
    /// window riding on the stream ends it.
    #[test]
    fn an_answered_anmeldung_ignores_every_deadline() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        for label in [
            RESPONSE_WINDOW_LABEL,
            mako_fristen::APERAK_GAS_INITIALPROZESS_LABEL,
            mako_fristen::APERAK_GAS_FOLGEPROZESS_LABEL,
        ] {
            let out = GeliGasSupplierChangeWorkflow::handle(&state, timeout(label)).unwrap();
            assert!(
                out.events.is_empty(),
                "{label} must not act on an answered Anmeldung"
            );
        }
    }

    /// A processable Gas Anmeldung sends no APERAK (APERAK AHB 1.1 Kap. 2.3); a
    /// rejected one enqueues the Verarbeitbarkeitsfehlermeldung, which the
    /// ingest door's delivery window rides. The workflow arms no APERAK window
    /// itself in either case.
    #[test]
    fn only_a_rejection_enqueues_an_aperak() {
        let ok = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            receive_cmd(44001, true),
        )
        .unwrap();
        assert!(
            !ok.deadlines
                .iter()
                .any(|d| mako_fristen::is_delivery_window(&d.label)),
            "{:?}",
            ok.deadlines
        );
        let bad = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            receive_cmd(44001, false),
        )
        .unwrap();
        assert!(
            !bad.deadlines
                .iter()
                .any(|d| mako_fristen::is_delivery_window(&d.label)),
            "{:?}",
            bad.deadlines
        );
        assert!(!ok.outbox.iter().any(|o| &*o.message_type == "APERAK"));
        assert!(bad.outbox.iter().any(|o| &*o.message_type == "APERAK"));
    }

    /// The E/G's silence on a 44013 is the Zuordnung (GeLi Gas 3.0 Kap. 3.3):
    /// the lapse completes the process instead of leaving it open.
    #[test]
    fn the_eg_silence_on_an_eog_zuordnung_completes_it() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, gnb_cmd(44013)).unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::GnbPending(_)));
        let out =
            GeliGasSupplierChangeWorkflow::handle(&state, timeout(RESPONSE_WINDOW_LABEL)).unwrap();
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, GasSupplierChangeState::Completed(_)),
            "{state:?}"
        );
    }

    /// A label the workflow does not own decides nothing.
    #[test]
    fn a_foreign_label_does_nothing() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(&state, timeout("not-ours")).unwrap();
        assert!(out.events.is_empty());
    }

    #[test]
    fn deadline_is_noop_for_active_state() {
        let state = GasSupplierChangeState::default();
        let out = GeliGasSupplierChangeWorkflow::handle(&state, receive_cmd(44001, true)).unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        let out = GeliGasSupplierChangeWorkflow::handle(&state, GasSupplierChangeCommand::Activate)
            .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, GasSupplierChangeState::Active(_)));

        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: RESPONSE_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        assert!(
            out.events.is_empty(),
            "deadline must be no-op for Active state"
        );
    }

    // ── PID set coverage ──────────────────────────────────────────────────────

    #[test]
    fn anfrage_and_antwort_pids_are_subsets_of_utilmd_pids() {
        for &p in ANFRAGE_PIDS {
            assert!(
                UTILMD_PIDS.contains(&p),
                "ANFRAGE_PID {p} missing from UTILMD_PIDS"
            );
        }
        for &p in ANTWORT_PIDS {
            assert!(
                UTILMD_PIDS.contains(&p),
                "ANTWORT_PID {p} missing from UTILMD_PIDS"
            );
        }
    }

    #[test]
    fn utilmd_pids_covers_44001_to_44021() {
        for p in 44001..=44021u32 {
            assert!(UTILMD_PIDS.contains(&p), "PID {p} missing from UTILMD_PIDS");
        }
    }

    // ── The Ablehnung Anmeldung states the facts of its code ─────────────────

    /// The 44003 a GNB sends under `code` with `ablehnung`.
    fn ablehnung_44003(
        code: &str,
        ablehnung: AnmeldungAblehnung,
    ) -> Result<UtilmdPayload, WorkflowError> {
        let state = apply_all(
            GasSupplierChangeState::default(),
            &GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                receive_cmd(44_001, true),
            )
            .unwrap()
            .events,
        );
        let out = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: false,
                antwort_code: code.to_owned(),
                antwort_ebd: Some("E_3005".to_owned()),
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung,
            },
        )?;
        let utilmd = out
            .outbox
            .iter()
            .find(|o| &*o.message_type == "UTILMD")
            .expect("the 44003");
        Ok(serde_json::from_value(utilmd.payload.clone()).expect("a UTILMD payload"))
    }

    /// **A 44003 states what its code asks for and nothing its code does not**
    /// (UTILMD AHB Gas 1.2 Kap. 5.6, S. 45–47, 65): a refusal short of a Muss
    /// segment is stopped at the pre-send gate, so the LFN never learns it was
    /// refused.
    #[test]
    fn an_ablehnung_anmeldung_states_the_facts_of_its_code() {
        let lfa = || Some(MarktpartnerCode::new("9800000000003"));
        let z35 = AnmeldungAblehnung {
            lfa_antwortcode: Some("Z12".to_owned()),
            beteiligter: lfa(),
            ..AnmeldungAblehnung::default()
        };
        let a04 = AnmeldungAblehnung {
            beteiligter: lfa(),
            ..AnmeldungAblehnung::default()
        };
        let zc5 = AnmeldungAblehnung {
            lieferbeginn_in_bearbeitung: Some(time::macros::date!(2025 - 03 - 01)),
            naechste_bearbeitung: Some(time::macros::date!(2025 - 01 - 21)),
            ..AnmeldungAblehnung::default()
        };

        let p = ablehnung_44003("Z35", z35.clone()).unwrap();
        assert_eq!(p.dritter_antwortcode.as_deref(), Some("Z12"));
        assert_eq!(p.beteiligte_marktpartner, ["9800000000003"]);
        let p = ablehnung_44003("A04", a04.clone()).unwrap();
        assert_eq!(p.beteiligte_marktpartner, ["9800000000003"]);
        assert!(p.malo.is_some());
        let p = ablehnung_44003("ZC5", zc5.clone()).unwrap();
        assert_eq!(p.lieferbeginn_in_bearbeitung.as_deref(), Some("20250301"));
        assert_eq!(p.naechste_bearbeitung.as_deref(), Some("20250121"));

        // `[362]`: no Meldepunkt beside „keine Identifizierung" and
        // „Mehrfachidentifizierung".
        for code in ["A03", "A17"] {
            let p = ablehnung_44003(code, AnmeldungAblehnung::default()).unwrap();
            assert_eq!(p.malo, None, "{code}");
        }
        assert!(
            ablehnung_44003("A16", AnmeldungAblehnung::default())
                .unwrap()
                .malo
                .is_some()
        );

        // Short of a fact, with a fact of another code, with a code `G_0009`
        // does not publish: refused.
        for code in ["Z35", "A04", "ZC5"] {
            ablehnung_44003(code, AnmeldungAblehnung::default()).unwrap_err();
        }
        ablehnung_44003("Z35", a04.clone()).unwrap_err();
        ablehnung_44003("A04", z35.clone()).unwrap_err();
        ablehnung_44003("E17", zc5).unwrap_err();
        ablehnung_44003(
            "Z35",
            AnmeldungAblehnung {
                lfa_antwortcode: Some("E15".to_owned()),
                ..z35.clone()
            },
        )
        .unwrap_err();
        // …and on no other answer.
        z35.pruefe(44_006, "Z35").unwrap_err();
        for code in ["Z35", "A04", "ZC5"] {
            assert!(
                AnmeldungAblehnung::verlangt(code)
                    .iter()
                    .all(|k| AnmeldungAblehnung::KEYS.contains(k))
            );
        }
    }

    // ── The answer names its tree ─────────────────────────────────────────────

    /// The answer a party sends out of `anfrage`, with the code and the tree
    /// it says it walked.
    fn gesendet(
        anfrage: u32,
        accepted: bool,
        code: &str,
        tree: Option<&str>,
    ) -> GasSupplierChangeEvent {
        let state = apply_all(
            GasSupplierChangeState::default(),
            &GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                receive_cmd(anfrage, true),
            )
            .unwrap()
            .events,
        );
        GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted,
                antwort_code: code.to_owned(),
                antwort_ebd: tree.map(str::to_owned),
                bemerkung: Some("Erläuterung".to_owned()),
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .unwrap()
        .events
        .remove(0)
    }

    /// **An answer names the tree its code is defined in**, so the Verlauf can
    /// read the wording. The Gas MIG carries no DE 1131, so the tree is the
    /// process's: `E_3005` or `E_3007` for a Lieferbeginn — as the answering
    /// party walked it — and `E_3019` for a Lieferende, the only one.
    #[test]
    fn an_answer_names_the_tree_of_its_process() {
        for (anfrage, accepted, code, stated, tree) in [
            (44001, false, "A16", Some("E_3005"), "E_3005"),
            (44001, true, "E15", Some("E_3007"), "E_3007"),
            (44004, false, "E17", None, "E_3019"),
        ] {
            let antwort = gesendet(anfrage, accepted, code, stated)
                .antwort()
                .expect("the answer states its code");
            assert_eq!(antwort.code, code, "{anfrage}");
            assert_eq!(antwort.codeliste.as_deref(), Some(tree), "{anfrage}");
            assert!(
                mako_pruefung::codes::lies(tree, code).is_some(),
                "{tree} {code} has its wording"
            );
        }
    }

    /// Two trees answer a Lieferbeginn and share `E14`, so an answer that
    /// names neither names none rather than one picked for it — and a tree
    /// another process is answered from is refused.
    #[test]
    fn a_lieferbeginn_answer_names_no_tree_it_was_not_given() {
        let antwort = gesendet(44001, false, "E14", None).antwort().expect("code");
        assert_eq!(antwort.codeliste, None);

        let state = apply_all(
            GasSupplierChangeState::default(),
            &GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                receive_cmd(44001, true),
            )
            .unwrap()
            .events,
        );
        let err = GeliGasSupplierChangeWorkflow::handle(
            &state,
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: false,
                antwort_code: "E17".to_owned(),
                antwort_ebd: Some("E_3019".to_owned()),
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: AnmeldungAblehnung::default(),
            },
        )
        .expect_err("E_3019 answers a Lieferende, not a Lieferbeginn");
        assert!(format!("{err}").contains("E_3019"), "{err}");
    }

    /// **The GNB keeps the code its counterpart answered with**, and names the
    /// one tree the Anfrage it sent is answered from: `E_3002` for the
    /// Abmeldung NN, `E_3020` for the Abmeldungsanfrage, `E_3008` for the
    /// Ersatz-/Grundversorgung.
    #[test]
    fn the_gnb_keeps_the_code_it_receives_and_names_its_tree() {
        for (anfrage, response, accepted, code, tree) in [
            (44007, 44008, true, "E15", "E_3002"),
            (44010, 44012, false, "Z12", "E_3020"),
            (44013, 44015, false, "E14", "E_3008"),
        ] {
            let state = apply_all(
                GasSupplierChangeState::default(),
                &GeliGasSupplierChangeWorkflow::handle(
                    &GasSupplierChangeState::default(),
                    gnb_cmd(anfrage),
                )
                .unwrap()
                .events,
            );
            let out = GeliGasSupplierChangeWorkflow::handle(
                &state,
                GasSupplierChangeCommand::ReceiveGnbAntwort {
                    antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                    response_pid: pid(response),
                    accepted,
                    reason: None,
                    antwort_code: Some(code.to_owned()),
                    zuordnungsende: None,
                },
            )
            .unwrap();
            let antwort = out.events[0].antwort().expect("the answer kept its code");
            assert_eq!(antwort.code, code, "{anfrage}");
            assert_eq!(antwort.codeliste.as_deref(), Some(tree), "{anfrage}");
            assert!(
                mako_pruefung::codes::lies(tree, code).is_some(),
                "{tree} {code} has its wording"
            );
        }
    }

    // ── Abmeldungsanfrage 44010: the Anmeldung it serves ─────────────────────

    fn deadline(label: &str) -> Deadline {
        Deadline::new(
            mako_engine::ids::StreamId::new("test-stream-44010"),
            mako_engine::ids::ProcessId::new(),
            mako_engine::ids::TenantId::from_tenant("9900357000004"),
            mako_engine::version::WorkflowId::new(WORKFLOW_NAME, "FV2026-10-01"),
            label,
            RECEIVED_AT,
        )
    }

    fn anfrage_gesendet() -> GasSupplierChangeState {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            gnb_cmd(44010),
        )
        .expect("the 44010 is accepted");
        apply_all(GasSupplierChangeState::default(), &out.events)
    }

    fn antwort(
        state: &GasSupplierChangeState,
        p: u32,
        code: &str,
        ende: Option<&str>,
    ) -> (
        GasSupplierChangeState,
        WorkflowOutput<GasSupplierChangeEvent>,
    ) {
        let out = GeliGasSupplierChangeWorkflow::handle(
            state,
            GasSupplierChangeCommand::ReceiveGnbAntwort {
                antwort_tag: mako_fristen::berlin_date(RECEIVED_AT),
                response_pid: pid(p),
                accepted: p == 44011,
                reason: (p == 44012).then(|| "Vertrag läuft".to_owned()),
                antwort_code: Some(code.to_owned()),
                zuordnungsende: ende.map(ToOwned::to_owned),
            },
        )
        .expect("the answer is taken");
        (apply_all(state.clone(), &out.events), out)
    }

    fn notification(out: &WorkflowOutput<GasSupplierChangeEvent>) -> serde_json::Value {
        let [n] = out
            .outbox
            .iter()
            .filter(|o| &*o.message_type == "LfaAntwortAufAbmeldeanfrage")
            .collect::<Vec<_>>()[..]
        else {
            panic!("one LfaAntwortAufAbmeldeanfrage, got {:?}", out.outbox);
        };
        n.payload.clone()
    }

    /// The 44010 carries its column: `STS+7`, `DTM+93`, `IDE+24`, the
    /// Kundenname (`NAD+Z09`, [572]) and the Neulieferant (`NAD+VY`, [567]).
    #[test]
    fn an_abmeldungsanfrage_carries_its_column() {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &GasSupplierChangeState::default(),
            gnb_cmd(44010),
        )
        .unwrap();
        let [utilmd] = out.outbox.as_slice() else {
            panic!("one UTILMD, got {}", out.outbox.len());
        };
        assert_eq!(utilmd.recipient.as_ref(), receiver().as_str());
        let p: UtilmdPayload = serde_json::from_value(utilmd.payload.clone()).unwrap();
        assert_eq!(p.pid, 44010);
        assert_eq!(p.transaktionsgrund.as_deref(), Some("E03"));
        assert_eq!(p.process_date.as_deref(), Some("20250301"));
        assert_eq!(p.vorgangsnummer.as_deref(), Some("ANF-1"));
        assert_eq!(p.kunde_name.as_deref(), Some("Mustermann"));
        assert_eq!(p.beteiligte_marktpartner, vec![LFN.to_owned()]);
    }

    /// A 44010 without the Anmeldung it serves, or with a Grund its column does
    /// not admit, is refused; no other PID carries one.
    #[test]
    fn an_abmeldungsanfrage_is_held_to_its_column() {
        let mit = |p: u32, grund: Option<&str>, a: Option<GnbAbmeldungsanfrage>| {
            let GasSupplierChangeCommand::InitiateGnbProcess {
                pid,
                sender,
                receiver,
                malo_id,
                document_date,
                process_date,
                message_ref,
                bilanzierungsbeginn,
                stammdaten,
                ..
            } = gnb_cmd(p)
            else {
                unreachable!()
            };
            GeliGasSupplierChangeWorkflow::handle(
                &GasSupplierChangeState::default(),
                GasSupplierChangeCommand::InitiateGnbProcess {
                    pid,
                    sender,
                    receiver,
                    malo_id,
                    document_date,
                    process_date,
                    message_ref,
                    transaktionsgrund: grund.map(ToOwned::to_owned),
                    bilanzierungsbeginn,
                    stammdaten,
                    decommissioning: None,
                    abmeldungsanfrage: a.map(Box::new),
                },
            )
        };
        assert!(mit(44010, Some("E03"), None).is_err(), "no Anmeldung named");
        assert!(
            mit(44010, Some("E02"), Some(abmeldungsanfrage(LFN))).is_err(),
            "[644]"
        );
        assert!(
            mit(44010, None, Some(abmeldungsanfrage(LFN))).is_err(),
            "STS+7 is Muss"
        );
        assert!(
            mit(44010, Some("E03"), Some(abmeldungsanfrage(""))).is_err(),
            "NAD+VY is Muss"
        );
        assert!(
            mit(44007, None, Some(abmeldungsanfrage(LFN))).is_err(),
            "44007 carries none"
        );
        assert_eq!(abmeldungsanfrage_transaktionsgrund("E02"), "E01");
        assert_eq!(abmeldungsanfrage_transaktionsgrund("E03"), "E03");
    }

    /// **The LFA's answer resumes the Anmeldung.** A 44012 Widerspruch reaches
    /// `processd` with its code and Grund, under the Anmeldung's process id;
    /// a 44011 Fall b with the Abmeldedatum the LFA confirmed.
    #[test]
    fn the_lfa_answer_resumes_the_anmeldung_it_serves() {
        let (state, out) = antwort(&anfrage_gesendet(), 44012, "Z12", None);
        let n = notification(&out);
        assert_eq!(
            n["anmeldung_process_id"],
            "11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(n["lfa_mp_id"], receiver().as_str());
        assert_eq!(n["zustimmung"], false);
        assert_eq!(n["fristablauf"], false);
        assert_eq!(n["antwortcode"], "Z12");
        assert_eq!(n["grund"], "Vertrag läuft");
        let GasSupplierChangeState::Completed(d) = &state else {
            panic!("an answered Abmeldungsanfrage is complete, got {state:?}");
        };
        assert_eq!(
            d.abmeldungsanfrage.as_ref().unwrap().zustimmung,
            Some(false)
        );

        let (_, out) = antwort(&anfrage_gesendet(), 44011, "E15", Some("20250215"));
        let n = notification(&out);
        assert_eq!(n["zustimmung"], true);
        assert_eq!(n["zuordnungsende"], "20250215");
    }

    /// **Silence releases the Marktlokation and resumes the Anmeldung** — GeLi
    /// Gas 3.0 Kap. 3.2.3 (S. 9).
    #[test]
    fn a_silent_lfa_releases_and_resumes_the_anmeldung() {
        let state = anfrage_gesendet();
        let cmd =
            GeliGasSupplierChangeWorkflow::on_deadline(&deadline(RESPONSE_WINDOW_LABEL), &state)
                .expect("the LFA's window is open");
        let out = GeliGasSupplierChangeWorkflow::handle(&state, cmd).unwrap();
        assert!(matches!(
            out.events[..],
            [GasSupplierChangeEvent::SchweigenWirksam { .. }]
        ));
        let n = notification(&out);
        assert_eq!(n["zustimmung"], true);
        assert_eq!(n["fristablauf"], true);
        assert!(n.get("antwortcode").is_none());
        let state = apply_all(state, &out.events);
        assert!(
            GeliGasSupplierChangeWorkflow::on_deadline(&deadline(RESPONSE_WINDOW_LABEL), &state)
                .is_none()
        );
    }

    fn send_notice(information: bool) -> GasSupplierChangeCommand {
        use crate::zuordnungsmeldung::{Zuordnungsmeldung, ZuordnungsmeldungCommand};
        let state = anfrage_gesendet();
        let d = state.data().unwrap().clone();
        let lfn = MarktpartnerCode::new(d.abmeldungsanfrage.as_ref().unwrap().lfn_mp_id.clone());
        GasSupplierChangeCommand::SendeMeldung(Box::new(ZuordnungsmeldungCommand::Senden {
            meldung: if information {
                Zuordnungsmeldung::Information
            } else {
                Zuordnungsmeldung::Beendigung
            },
            sender: d.sender,
            receiver: if information { lfn } else { d.receiver.clone() },
            location_id: d.malo_id,
            bilanzierungsende: None,
            transaktionsgrund: if information { "Z26" } else { "ZC8" }.into(),
            process_date: (!information).then(|| "20261101".to_owned()),
            beteiligte: if information {
                vec![d.receiver]
            } else {
                vec![]
            },
            referenz_vorgangsnummer: information.then(|| "ORIGINAL".into()),
        }))
    }

    /// **44036** is owed from the Anfrage on and fires while unsent, whatever
    /// the LFA answered; its own door discharges it.
    #[test]
    fn the_information_is_owed_from_the_anfrage_until_it_is_sent() {
        let state = anfrage_gesendet();
        let info = deadline(MELDEPFLICHT_INFORMATION_LABEL);
        let cmd = GeliGasSupplierChangeWorkflow::on_deadline(&info, &state)
            .expect("an unsent 44036 is owed");
        let out = GeliGasSupplierChangeWorkflow::handle(&state, cmd).unwrap();
        assert!(matches!(
            out.events[..],
            [GasSupplierChangeEvent::MeldepflichtVerstrichen { .. }]
        ));

        let (answered, _) = antwort(&state, 44012, "Z12", None);
        assert!(GeliGasSupplierChangeWorkflow::on_deadline(&info, &answered).is_some());

        let out = GeliGasSupplierChangeWorkflow::handle(&answered, send_notice(true)).unwrap();
        let sent = apply_all(answered, &out.events);
        assert!(GeliGasSupplierChangeWorkflow::on_deadline(&info, &sent).is_none());
        let again = GeliGasSupplierChangeWorkflow::handle(&sent, send_notice(true)).unwrap();
        assert!(
            again.events.is_empty(),
            "a redelivered door call changes nothing"
        );
    }

    /// Every label the Abmeldungsanfrage registers is one the workflow lists.
    #[test]
    fn the_meldepflicht_labels_are_listed() {
        for pid in [44_036, 44_037] {
            let label = meldepflicht_label(pid).expect("a label");
            assert!(GeliGasSupplierChangeWorkflow::DEADLINE_LABELS.contains(&label));
        }
    }
}
