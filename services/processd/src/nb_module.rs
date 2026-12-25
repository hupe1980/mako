//! NB process decision module — the Netzbetreiber's own GPKE / GeLi Gas
//! answer obligations.
//!
//! # What the NB owes an answer to
//!
//! | Inbound PID | Process | Answers | EBD | Frist |
//! |---|---|---|---|---|
//! | **55001** | Anmeldung verb. MaLo (Lieferbeginn) | 55002 / 55003 | `E_0622` | 11:00 Uhr des 1. WT nach dem ÜT |
//! | **55077** | Anmeldung erz. MaLo (Lieferbeginn) | 55078 / 55080 | `E_0622` | 11:00 Uhr des 1. WT nach dem ÜT |
//! | **55004** | Abmeldung (Lieferende von LF an NB) | 55005 / 55006 | `E_0607` | 06:00 Uhr des 1. WT nach dem ÜT |
//! | **44001** | Anmeldung NN (Gas Lieferbeginn) | 44002 / 44003 | — | Ablauf des 4. Werktags |
//! | **44004** | Abmeldung NN (Gas Lieferende) | 44005 / 44006 | — | Ablauf des 3. Werktags |
//!
//! Every Frist comes from [`mako_fristen::antwort`], which reads the same tables
//! `makod` registers the process deadline from.
//!
//! ## What is deliberately *not* here
//!
//! **55016 „Kündigung" is not an NB process** and is answered by no role here.
//! The Anwendungsübersicht der Prüfidentifikatoren 4.0 (lfd. Nr. 20030) has it
//! going **LFN → LFA**, answered 55017/55018 by the *Altlieferant* under EBD
//! `E_0614`. Evaluating it here would make an `nb-only` binary answer a
//! supplier-role message — the misconfiguration the role features fail closed
//! — with grid-topology checks the LFA has no basis for. The answer belongs to
//! the supplier role and is decided there.
//!
//! # Decision pipeline
//!
//! ```text
//! Anmeldung (55001 / 55077 / 44001)          Abmeldung (55004 / 44004)
//!   → GET /api/v1/versorgung/{malo}            → GET /api/v1/versorgung/{malo}
//!   → GET /api/v1/malos/{malo}/grid
//!   → GET /api/v1/partners/{lf}
//!   → mako_pruefung::evaluate                   → mako_pruefung::evaluate_abmeldung
//!       Accept   → bestaetigen [auto_accept]       Accept   → bestaetigen [auto_accept]
//!                  else approval_queue                        else approval_queue
//!       Reject   → ablehnen (ERC)                  Reject   → ablehnen (ERC)
//!       Escalate → approval_queue                  Escalate → approval_queue
//! ```
//!
//! The two decision trees have **separate ERC code spaces** — `A02` is
//! „Marktlokation nimmt nicht an der Marktkommunikation teil" in `E_0622` and
//! „Vorlauffrist nicht eingehalten" in `E_0607` — which is why they are
//! separate functions in `mako-pruefung` rather than one with a flag.
//!
//! # Regulatory basis
//!
//! - GPKE: BK6-24-174 Teil 2 (SD Lieferbeginn, SD Lieferende von LF an NB)
//! - GeLi Gas: BK7-24-01-009 Kap. 3.2.2 / 3.2.3
//! - EBD 4.3 Kap. 6.6.1 (`E_0622`), 6.3.1 (`E_0607`)
//! - Gleichbehandlung: `initiator_is_affiliate` recorded on every decision

use mako_markt::makod_client::{ForwardCommand, MakodClient};
use mako_pruefung::nb::types::{
    ErzeugungsAnmeldung, Geschaeftsvorfall, Marktlokationsart, Veraeusserungsform,
};
use mako_pruefung::{AnmeldungAnfrage, Messtyp, NbEntscheidung};
use rust_decimal::Decimal;
use time::OffsetDateTime;
use tracing::{info, warn};
use uuid::Uuid;

use mako_markt::domain::Sparte;
use secrecy::SecretString;

use crate::pg::abmeldeanfrage::{AbmeldeanfrageRecord, PgAbmeldeanfrageRepository, Waiting};
use crate::pg::anmeldung::{AnmeldungDecision, AnmeldungDecisionRecord, PgAnmeldungRepository};
use crate::pg::approval::{ApprovalQueueEntry, PgApprovalQueue};

// ── Configuration ─────────────────────────────────────────────────────────────

/// Runtime configuration for the NB module.
#[derive(Debug, Clone)]
pub struct NbModuleConfig {
    pub marktd_url: String,
    pub marktd_api_key: SecretString,
    /// `[identity]` — the NB module answers only what names one of `nb`.
    pub identitaet: crate::config::Identitaet,
    /// The affiliated Lieferanten's MP-IDs (`[identity] verbundene_lieferanten`).
    pub verbundene_lieferanten: std::collections::HashSet<String>,
    pub tenant: String,
    pub auto_accept: bool,
    /// Gas Bearbeitungsfrist (WT) added to the 6-week retroactive Anmeldung
    /// window. Defaults to [`mako_pruefung::nb::anmeldung::GAS_BEARBEITUNGSFRIST_WT_DEFAULT`]
    /// (3 WT); operators whose AWH reading differs may override it.
    pub gas_bearbeitungsfrist_wt: u32,
}

impl NbModuleConfig {
    /// Build the pure-library [`mako_pruefung::NetzCheckConfig`] from this config.
    #[must_use]
    pub fn netz_check_config(&self) -> mako_pruefung::NetzCheckConfig {
        mako_pruefung::NetzCheckConfig {
            gas_bearbeitungsfrist_wt: self.gas_bearbeitungsfrist_wt,
            ..mako_pruefung::NetzCheckConfig::default()
        }
    }
}

// ── PID sets ──────────────────────────────────────────────────────────────────

/// Inbound **Anmeldung** PIDs the NB answers.
///
/// 55001 verbrauchende MaLo, 55077 erzeugende MaLo (both LFN → NB, GPKE Teil 2
/// SD Lieferbeginn), 44001 Anmeldung NN (GeLi Gas 3.0 Kap. 3.2.3).
///
/// 55016 is **not** here: it is the Kündigung, LFN → LFA, and belongs to the
/// supplier role (see the module docs).
pub const ANMELDUNG_PIDS: &[u32] = &[55_001, 55_077, 44_001];

/// `SG4 STS+7` DE 9013 element 2 — Transaktionsgrund `E03` „Wechsel".
///
/// The payload reaches this module as JSON from `makod`, which has already read
/// the segment; the code itself is the same in both Sparten.
const WECHSEL: &str = "E03";

/// Inbound **Abmeldung** PIDs the NB answers.
///
/// 55004 „Abmeldung" (LF → NB, GPKE Teil 2 SD Lieferende von LF an NB) and
/// 44004 „Abmeldung NN" (GeLi Gas 3.0 Kap. 3.2.2). Neither was routed anywhere
/// before, so every Lieferende a supplier initiated ran out its Frist unseen.
pub const ABMELDUNG_PIDS: &[u32] = &[55_004, 44_004];

/// Every inbound PID this module answers.
#[must_use]
pub fn answered_pids() -> Vec<u32> {
    let mut v: Vec<u32> = ANMELDUNG_PIDS
        .iter()
        .chain(ABMELDUNG_PIDS)
        .copied()
        .collect();
    v.sort_unstable();
    v
}

/// The Sparte an NB PID belongs to — Strom in the 55xxx band, Gas in 44xxx.
const fn sparte_of(pid: u32) -> Sparte {
    if pid >= 44_000 && pid < 45_000 {
        Sparte::Gas
    } else {
        Sparte::Strom
    }
}

/// makod registers the Gas network operator's commands under the GNB sub-qualifier.
const fn nb_marktrolle(sparte: Sparte) -> &'static str {
    match sparte {
        Sparte::Gas => "GNB",
        Sparte::Strom => "NB",
    }
}

// ── NB module payload ─────────────────────────────────────────────────────────

/// Fields extracted from a `de.mako.engine.process.initiated` CloudEvent payload
/// for a Lieferbeginn PID.
#[derive(Debug, Clone)]
pub struct AnmeldungPayload {
    pub pid: u32,
    pub process_id: Uuid,
    pub malo_id: String,
    pub new_supplier_gln: String,
    pub grid_operator_gln: String,
    pub bilanzierungsgebiet: Option<String>,
    pub process_date: time::Date,
    /// SG4 STS Transaktionsgrund (DE9013) — e.g. `E01` Ein-/Auszug,
    /// `E03` Lieferantenwechsel. Drives the date-plausibility rules.
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` DE 9013 **element 3** — the Transaktionsgrundergänzung.
    ///
    /// Two disjoint code spaces in one element, and the Prüfidentifikator
    /// decides which: the *object* (`ZW4` verbrauchende, `ZW3` erzeugende,
    /// `ZW5` Tranche, `ZAP` ruhende Marktlokation), which picks the `E_0622`
    /// code space, or the *Geschäftsvorfall* (`ZW0`/`ZW1`/`ZW2`) on 55077,
    /// which `E_0622` Prüfschritte 300/310 branch on.
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// `SG10 CCI+Z22` DE 7037 — the angemeldete Veräußerungsform of an
    /// erzeugende Marktlokation (`Z90`/`Z91`/`Z92`/`Z94`).
    pub veraeusserungsform: Option<String>,
    /// `SG8` Produkt-Code `9991000002090` — the Tranchengröße the LFN
    /// registers, as a percentage.
    ///
    /// Muss on a Geschäftsvorfall 3, and the share `E_0623` Prüfschritt 520
    /// measures the freed Tranchen against. `None` where the message carried
    /// the Aufteilungsfaktor or the Technische-Ressourcen form instead — those
    /// are not shares, and the arithmetic escalates rather than inventing one —
    /// or a percentage outside GPKE Teil 1 Kap. 3.2.1.5's „> 0 % und < 100 %".
    pub tranchengroesse_prozent: Option<Decimal>,
    /// Bilanzierungsmethode from UTILMD TM+EM (`SLP` | `RLM` | `IMS`).
    pub bilanzierungsmethode: Option<String>,
    /// `SG4 IDE+24` DE 7402 — the LFN's Vorgangsnummer for this Anmeldung.
    ///
    /// Echoed in `SG6 RFF+TN` on the 55036 / 44036 Information über
    /// existierende Zuordnung, where the AHB marks it Muss. Without it the LFN
    /// receives a Meldung it cannot tie to the Anmeldung it just sent.
    pub vorgangsnummer: Option<String>,
    /// `SG12 NAD+Z09` — the Letztverbraucher the LFN named.
    ///
    /// Copied verbatim onto the Anfrage zur Beendigung der Zuordnung, where
    /// UTILMD AHB Strom Bedingung `[279]` marks it Muss for a verbrauchende
    /// oder ruhende Marktlokation. It is what `E_0624` Prüfschritt 30 tells an
    /// Einzug from a Wechsel by.
    pub kunde_name: Option<String>,
    /// `NAD` DE 3045 — `Z01` Personenname, `Z02` Firmenbezeichnung.
    pub kunde_namensformat: Option<String>,
    /// The Bilanzkreis the Anmeldung registers into — the Produktpaket's
    /// `CAV+ZV4` (Strom) or `SG10 CCI+Z19` (Gas). `E_0622` Prüfschritt 60
    /// checks it against the Zuordnungsermächtigungen on file.
    pub bilanzkreis: Option<String>,
}

impl AnmeldungPayload {
    /// Whether the event names a Prüfidentifikator this module answers.
    ///
    /// Separate from [`Self::parse`] so a parse failure on a PID we own can be
    /// told apart from an event addressed to another module — without the
    /// split, both look like `None` and the first is dropped without a trace.
    pub fn is_anmeldung_pid(event: &serde_json::Value) -> bool {
        event
            .get("makopid")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| event["data"].get("pid").and_then(serde_json::Value::as_u64))
            .is_some_and(|pid| u32::try_from(pid).is_ok_and(|pid| ANMELDUNG_PIDS.contains(&pid)))
    }

    /// Parse from the `data` field of a `de.mako.engine.process.initiated` CloudEvent.
    pub fn parse(event: &serde_json::Value) -> Option<Self> {
        let data = &event["data"];
        let pid = mako_service::webhook::event_pid(event).ok()??;

        if !ANMELDUNG_PIDS.contains(&pid) {
            return None;
        }

        let subject = event["subject"].as_str()?;
        let process_id: Uuid = subject.parse().ok()?;

        let malo_id = data.get("malo_id")?.as_str()?.to_owned();
        let new_supplier_gln = data.get("new_supplier")?.as_str()?.to_owned();
        let grid_operator_gln = data.get("grid_operator")?.as_str()?.to_owned();
        let bilanzierungsgebiet = data
            .get("bilanzierungsgebiet")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let transaktionsgrund = data
            .get("transaktionsgrund")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let transaktionsgrund_ergaenzung = data
            .get("transaktionsgrund_ergaenzung")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let veraeusserungsform = data
            .get("veraeusserungsform")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let tranchengroesse_prozent = data
            .get("tranchengroesse_prozent")
            .and_then(serde_json::Value::as_str)
            .and_then(edi_energy::utilmd_codes::prozent_hundertstel)
            .map(|share| Decimal::new(i64::from(share), 2));
        let bilanzierungsmethode = data
            .get("bilanzierungsmethode")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let vorgangsnummer = data
            .get("vorgangsnummer")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let kunde_name = data
            .get("kunde_name")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let kunde_namensformat = data
            .get("kunde_namensformat")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let bilanzkreis = data
            .get("bilanzkreis")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);

        let date_str = data.get("process_date")?.as_str()?;
        // Includes the `CCYYMMDDHHMM±ZZ` shape an EDIFACT `SG4 DTM` arrives in,
        // read as the German day it begins in the PID's Sparte.
        let process_date = parse_civil_date(date_str, sparte_of(pid))?;

        Some(Self {
            pid,
            process_id,
            malo_id,
            new_supplier_gln,
            grid_operator_gln,
            bilanzierungsgebiet,
            process_date,
            transaktionsgrund,
            transaktionsgrund_ergaenzung,
            veraeusserungsform,
            tranchengroesse_prozent,
            bilanzierungsmethode,
            vorgangsnummer,
            kunde_name,
            kunde_namensformat,
            bilanzkreis,
        })
    }

    /// Derive `AnmeldungAnfrage` for passing to `mako-pruefung`.
    pub fn into_anfrage(self) -> AnmeldungAnfrage {
        let sparte = sparte_of(self.pid);
        let marktlokationsart =
            marktlokationsart_of(self.pid, self.transaktionsgrund_ergaenzung.as_deref());
        let erzeugung = (marktlokationsart == Marktlokationsart::Erzeugend)
            .then(|| {
                erzeugung_of(
                    self.transaktionsgrund_ergaenzung.as_deref(),
                    self.veraeusserungsform.as_deref(),
                    self.tranchengroesse_prozent,
                )
            })
            .flatten();
        // Messtyp from the UTILMD TM+EM marker carried in the payload
        // (Z01=SLP, Z02=RLM, Z04=IMS → adapter emits "SLP"/"RLM"/"IMS").
        let messtyp = Messtyp::from_bilanzierungsmethode(self.bilanzierungsmethode.as_deref());
        AnmeldungAnfrage {
            pid: self.pid,
            process_id: self.process_id,
            malo_id: self.malo_id,
            new_supplier_gln: self.new_supplier_gln,
            grid_operator_gln: self.grid_operator_gln,
            bilanzierungsgebiet: self.bilanzierungsgebiet,
            process_date: self.process_date,
            sparte,
            messtyp,
            transaktionsgrund: self.transaktionsgrund,
            marktlokationsart,
            erzeugung,
            // Filled in by `evaluate_and_decide` once it has read the
            // Versorgungsstatus — SD Lieferbeginn Nr. 1 Prüfschritt 4 asks
            // whether the Marktlokation is assigned, which the message does not
            // say. `NichtErforderlich` is the only value a caller that cannot
            // see the projection may use.
            abmeldeanfrage: mako_pruefung::Abmeldeanfrage::NichtErforderlich,
            // `E_0622` Prüfschritte 18–28 ask about records no store holds —
            // the ruhende Marktlokation's kind, the Kundenanlage, its
            // Netzlokationen and iMS — so a ruhende Marktlokation escalates at
            // the first of them.
            ruhend: mako_pruefung::RuhendeAnmeldung::default(),
            bilanzkreis: self.bilanzkreis,
            // Filled in by `evaluate_and_decide` from marktd: the store, not the
            // message, says which Bilanzkreise a BKV authorised.
            zuordnungsermaechtigungen: None,
        }
    }
}

/// Which `E_0622` / `E_0607` branch an inbound message belongs to.
///
/// PID 55077 **is** the Anwendungsfall „Anmeldung erzeugende Marktlokation", so
/// it decides the branch on its own — and it has to, because on that PID the
/// `SG4 STS+7` DE 9013 element 3 carries the *Geschäftsvorfall* (`ZW0`…`ZW2`)
/// rather than an object code. Everywhere else the element names the object,
/// and `ZW4` (verbrauchende Marktlokation) is the default the AHB marks Muss on
/// every GPKE core process.
fn marktlokationsart_of(pid: u32, ergaenzung: Option<&str>) -> Marktlokationsart {
    use edi_energy::utilmd_codes::ergaenzung as code;
    if pid == 55_077 {
        return Marktlokationsart::Erzeugend;
    }
    match ergaenzung {
        Some(code::ERZEUGENDE_MALO | code::TRANCHE) => Marktlokationsart::Erzeugend,
        Some(code::RUHENDE_MALO) => Marktlokationsart::Ruhend,
        _ => Marktlokationsart::Verbrauchend,
    }
}

/// Build the erzeugende-Marktlokation facts from what the message carries.
///
/// Returns `None` when the Veräußerungsform or the Geschäftsvorfall is absent or
/// unknown — `evaluate` then escalates, which is the § 20 EnWG-safe answer.
///
/// **`bestehende_veraeusserungsform`, `ausfallverguetung` and
/// `direktvermarktungspflichtig` are deliberately empty here.** All three are
/// the NB's own EEG-/KWKG-Register rather than wire facts;
/// `evaluate_and_decide` fills them from `einsd` before the tree runs, and a
/// deployment without that reader escalates instead of assuming.
fn erzeugung_of(
    ergaenzung: Option<&str>,
    veraeusserungsform: Option<&str>,
    tranchengroesse_prozent: Option<Decimal>,
) -> Option<ErzeugungsAnmeldung> {
    let angemeldete = Veraeusserungsform::from_wire_code(veraeusserungsform?)?;
    // `SG4 STS+7` DE 9013 element 3 names the Geschäftsvorfall outright on
    // 55077/55601 — the AHB marks `ZW0`/`ZW1`/`ZW2` there and no object code.
    // `ZW3`/`ZW5` are the *object* space of the same element and appear on other
    // Prüfidentifikatoren, so reading one as a Geschäftsvorfall would answer a
    // question the message did not ask. Anything else escalates: `E_0622`
    // Prüfschritt 300/310 sends the three to different subtrees.
    let geschaeftsvorfall = geschaeftsvorfall_of(ergaenzung?)?;
    Some(ErzeugungsAnmeldung {
        geschaeftsvorfall,
        angemeldete_veraeusserungsform: angemeldete,
        bestehende_veraeusserungsform: None,
        // A „Nicht-EEG-/-KWKG"-Marktlokation carries no Klassentyp `Z22`
        // („Gesetzliche Kategorie") at all, so it never reaches this branch: it
        // takes the `None` path above and escalates. `Z92` is not it — that is
        // sonstige Direktvermarktung, still an EEG plant.
        nicht_eeg_kwkg: false,
        ausfallverguetung: false,
        // `SG8` Produkt-Code 9991000002090, off the wire. The assignment list
        // it is measured against is filled in by the caller from `marktd`.
        gewuenschter_prozentsatz: (geschaeftsvorfall == Geschaeftsvorfall::Drei)
            .then_some(tranchengroesse_prozent)
            .flatten(),
        tranchen_prozent: std::collections::BTreeMap::new(),
        // `E_0623` Prüfschritt 540 — filled from `einsd`, see above.
        direktvermarktungspflichtig: None,
    })
}

/// `SG4 STS+7` DE 9013 element 3 → the Geschäftsvorfall it names.
///
/// The element carries two disjoint code spaces and the AHB decides which one a
/// Prüfidentifikator uses; on 55077/55078 and 55601/55603 it is this one. An
/// object code (`ZW3`, `ZW5`, …) reaching here means the message is not one of
/// those, and `None` escalates rather than picking a subtree.
fn geschaeftsvorfall_of(ergaenzung: &str) -> Option<Geschaeftsvorfall> {
    use edi_energy::utilmd_codes::ergaenzung as code;
    match ergaenzung {
        code::GESCHAEFTSVORFALL_1 => Some(Geschaeftsvorfall::Eins),
        code::GESCHAEFTSVORFALL_2 => Some(Geschaeftsvorfall::Zwei),
        code::GESCHAEFTSVORFALL_3 => Some(Geschaeftsvorfall::Drei),
        _ => None,
    }
}

// ── evaluate_and_decide ───────────────────────────────────────────────────────

/// Decide one `de.mako.engine.process.initiated` event addressed to the NB.
///
/// Routes to the Anmeldung pipeline (55001 / 55077 / 44001) or the Abmeldung
/// pipeline (55004 / 44004). Returns `true` when this module handled the event
/// — including when it escalated — and `false` when the PID belongs to another
/// role or another module.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn evaluate_and_decide(
    event: &serde_json::Value,
    config: &NbModuleConfig,
    reader: &mako_markt::marktd_client::MarktdClient,
    einsd: Option<&crate::einsd_client::EinsdClient>,
    makod: &MakodClient,
    repo: &PgAnmeldungRepository,
    queue: &PgApprovalQueue,
    pending: &PgAbmeldeanfrageRepository,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(payload) = AbmeldungPayload::parse(event) {
        return decide_abmeldung(payload, event, config, reader, makod, repo, queue).await;
    }

    // ── 1. Parse payload ──────────────────────────────────────────────────
    //
    // `None` means one of two things: the event is not an Anmeldung (fine —
    // fall through to the LF module), or it is one on a PID we own and a field
    // the decision needs is missing. The second is an upstream defect and must
    // be visible, so the two are told apart rather than both falling through.
    let Some(payload) = AnmeldungPayload::parse(event) else {
        if AnmeldungPayload::is_anmeldung_pid(event) {
            warn!(
                pid = ?event.get("makopid"),
                subject = ?event.get("subject"),
                malo_id = ?event["data"].get("malo_id"),
                process_date = ?event["data"].get("process_date"),
                "processd NB: Anmeldung on a handled PID could not be parsed — \
                 a field the E_0622 walk needs is missing or malformed, so the \
                 Anmeldung is NOT being evaluated"
            );
        }
        return Ok(false);
    };

    // ── 2. Misdirection check ─────────────────────────────────────────────
    // Fast pre-check: an Anmeldung addressed to another Netzbetreiber — or to
    // this operator's MP-ID of another role — is not this module's to answer.
    if !config.identitaet.nb_adressiert(&payload.grid_operator_gln) {
        return Ok(false);
    }

    let initiator_is_affiliate = config
        .verbundene_lieferanten
        .contains(&payload.new_supplier_gln);
    let pid = payload.pid;
    let process_id = payload.process_id;
    let malo_id = payload.malo_id.clone();
    let lf_mp_id = payload.new_supplier_gln.clone();
    let received_at = crate::obs::project::occurrence_time(event)?;
    let mut payload_meta = AnmeldungMeta {
        tranche_review: None,
        stammdaten_malo: malo_id.clone(),
        date: payload.process_date,
        pid,
        process_id,
        malo_id: malo_id.clone(),
        lf_mp_id: lf_mp_id.clone(),
        received_at,
        // Set once the walk has run: the tree it stopped in.
        baum: None,
    };

    info!(
        %process_id, pid, %malo_id, lf_mp_id = %lf_mp_id,
        "processd NB: evaluating Anmeldung"
    );

    // ── 3. Fetch marktd data ──────────────────────────────────────────────
    let existing_tranche =
        pid == 55_077 && payload.transaktionsgrund_ergaenzung.as_deref() == Some("ZW1");
    let mut versorgung = if existing_tranche {
        reader
            .get_versorgung_for_tranche(&malo_id, payload.process_date)
            .await?
    } else {
        reader.get_versorgung(&malo_id).await?
    };
    if existing_tranche && let Some(supply) = &mut versorgung {
        supply
            .zuordnungen
            .retain(|assignment| assignment.tranche_id.as_deref() == Some(&malo_id));
    }
    let parent_id = versorgung
        .as_ref()
        .map_or_else(|| malo_id.clone(), |v| v.malo_id.to_string());
    payload_meta.stammdaten_malo.clone_from(&parent_id);
    let malo = reader.get_malo(&parent_id).await?;
    let grid = reader.get_malo_grid(&parent_id).await?;

    let partner_known = reader.partner_known(&lf_mp_id).await.inspect_err(
        |e| warn!(%e, lf_mp_id = %lf_mp_id, "processd NB: marktd partner check failed"),
    )?;

    // ── Selbstzahler (GPKE Teil 1, Vorbemerkung) ──────────────────────────
    // The Festlegung takes the LF's Lieferantenwechsel-Meldungen out of the role
    // a Selbstzahler otherwise steps into — see [`NetznutzerTyp`] — so the NB
    // cannot assume the incumbent behaves like an LF there. Only a Wechsel
    // (`E03`) is affected, so the lookup runs for nothing else. The incumbent is
    // whoever holds the Netznutzungsvertrag the day before the Zuordnungsbeginn.
    let incumbent_is_selbstzahler = if payload.transaktionsgrund.as_deref() == Some(WECHSEL) {
        let am = payload
            .process_date
            .previous_day()
            .unwrap_or(payload.process_date);
        reader
            .get_nb_contract_for_malo(&parent_id, am)
            .await
            .inspect_err(|e| warn!(%e, %malo_id, "processd NB: marktd NNV fetch failed"))?
            .is_some_and(|c| c.is_selbstzahler())
    } else {
        false
    };

    // ── Meldepflichten (GPKE Teil 2 Kap. 2.1.2 Nr. 2 / 10) ───────────────────
    //
    // Built before `payload` is consumed: the Information über existierende
    // Zuordnung must reference the LFN's own Vorgangsnummer, and the
    // Beendigung der Zuordnung names the Zuordnungsende, which is the
    // Zuordnungsbeginn of this Anmeldung. Both are dispatched from the
    // Prozessschritt they belong to — Nr. 2 „parallel zu Nr. 3", Nr. 10 after
    // the Bestätigung — never here.
    let kunde = Kunde {
        name: payload.kunde_name.clone(),
        namensformat: payload.kunde_namensformat.clone(),
    };
    let meldung = MeldepflichtContext {
        parent_malo: existing_tranche.then(|| parent_id.clone()),
        sparte: sparte_of(pid),
        lfn_mp_id: lf_mp_id.clone(),
        zuordnungsbeginn: payload.process_date,
        vorgangsnummer: payload.vorgangsnummer.clone(),
        tranche: matches!(
            payload.transaktionsgrund_ergaenzung.as_deref(),
            Some("ZW5" | "ZW1")
        ),
        altlieferant: versorgung.as_ref().and_then(|v| {
            v.single_assignment_on(payload.process_date)
                .map(|z| z.lf_mp_id.clone())
        }),
    };

    let mut anfrage = payload.into_anfrage();
    // `E_0622` Prüfschritt 60 / 260 — „die notwendige Zuordnungsermächtigung
    // (Bilanzkreis/Bilanzierungsverfahren) ist vorhanden". The BKV gives it
    // by UTILMD 55071 and withdraws it by 55072, and marktd keeps both, so the
    // walk reads what holds now. A read that fails is no answer: propagate so
    // the fan-out redelivers. MaBiS is Strom only; `G_0011` is not given it.
    if anfrage.sparte == Sparte::Strom {
        anfrage.zuordnungsermaechtigungen = Some(
            reader
                .zuordnungsermaechtigungen(&lf_mp_id)
                .await
                .inspect_err(|e| {
                    warn!(%e, lf_mp_id = %lf_mp_id, "processd NB: marktd Zuordnungsermächtigung read failed");
                })?,
        );
    }
    // `E_0622` Prüfschritt 400 / 600 („Verändert sich die Veräußerungsform?")
    // needs the form in force at the Zuordnungsbeginn. That is the NB's own
    // EEG-/KWKG-Register, not the message — and `Z90` covers two regimes with
    // different Fristen, so the Ausfallvergütung flag comes from there too.
    //
    // The same read answers `E_0623` Prüfschritt 540: the
    // Direktvermarktungspflicht follows from the Anlagen's installed capacity
    // (§ 21 Abs. 1 Satz 1 Nr. 1 EEG), which only the register holds. It stays
    // `None` when the register cannot answer it, and `tranchen_lage` then builds
    // no `TranchenLage` at all rather than choosing between `A55` and `A56`.
    if let (Some(erz), Some(einsd)) = (anfrage.erzeugung.as_mut(), einsd) {
        match einsd.veraeusserungsform(&parent_id).await {
            Ok(Some(auskunft)) => {
                erz.bestehende_veraeusserungsform = Some(auskunft.veraeusserungsform);
                erz.ausfallverguetung = auskunft.ausfallverguetung;
                erz.direktvermarktungspflichtig = auskunft.direktvermarktungspflichtig;
            }
            // Not in the register. That is not evidence of a
            // „Nicht-EEG-/-KWKG"-Marktlokation, so the engine escalates.
            Ok(None) => {}
            // A transport failure is not an answer: propagate so the fan-out
            // redelivers rather than deciding on a missing fact.
            Err(e) => {
                warn!(%e, %malo_id, "processd NB: einsd Veräußerungsform lookup failed");
                return Err(Box::new(e));
            }
        }
    }
    // ── SD Lieferbeginn Nr. 1 Prüfschritt 4 ───────────────────────────────
    //
    // „Ist die Marktlokation bzw. Tranche zum Zuordnungsbeginn einem LF
    // zugeordnet, fährt der NB mit Prozessschritt 2 fort, ansonsten mit
    // Prozessschritt 5." This is the branch that makes the NB's answer
    // two-phase, and the fact it turns on — who holds the Marktlokation — lives
    // in `marktd`, not in the message.
    //
    if let Some(vs) = &versorgung {
        set_inquiry_from_assignments(&mut anfrage, vs);
    }
    let anfrage = anfrage;
    // The audit log's `decided_at` is the wall clock; the decision itself is
    // judged on the receipt instant (see `decide_anmeldung`).
    let now = OffsetDateTime::now_utc();

    // ── 4. Evaluate ───────────────────────────────────────────────────────
    // Build a grid record for `mako-pruefung` from the best available source:
    //  1. `malo_grid` side table (NB-role PUT provisioning) — most authoritative
    //  2. `malo.bilanzierungsgebiet` (B1 typed extraction) — fallback when the
    //     malo_grid record is absent; raises STP from ~60% to ~80% for SLP MaLos
    let vs_ref = versorgung.as_ref();
    let grid_nc: Option<mako_pruefung::MaloGridRecord> = if grid.is_some() {
        grid.as_ref().map(Into::into)
    } else if let Some(ref m) = malo {
        if m.bilanzierungsgebiet.is_some() || m.netzebene.is_some() {
            Some(mako_pruefung::MaloGridRecord {
                malo_id: malo_id.clone(),
                nb_mp_id: anfrage.grid_operator_gln.clone(),
                bilanzierungsgebiet: m.bilanzierungsgebiet.clone(),
                netzgebiet: None,
            })
        } else {
            None
        }
    } else {
        None
    };
    let grid_ref = grid_nc.as_ref();

    let (result, baum) = decide_anmeldung_im_baum(
        &anfrage,
        vs_ref,
        grid_ref,
        partner_known,
        received_at,
        &config.netz_check_config(),
    );
    let result = if result.is_accept()
        && anfrage.erzeugung.as_ref().is_some_and(|generation| {
            generation.geschaeftsvorfall == Geschaeftsvorfall::Drei
                && generation
                    .gewuenschter_prozentsatz
                    .and_then(|p| {
                        vs_ref?.assigned_new_tranche(process_id, &lf_mp_id, anfrage.process_date, p)
                    })
                    .is_none()
        }) {
        NbEntscheidung::Escalate {
            reason: "tranche_allocation_missing: Assign the new Tranche ID to this application before confirming.".into()
        }
    } else {
        result
    };
    if let NbEntscheidung::Escalate { reason } = &result
        && matches!(
            reason.split_once(':').map(|(code, _)| code),
            Some("tranche_notice_roster" | "tranche_inquiry_ambiguous")
        )
        && let Some(supply) = vs_ref
    {
        payload_meta.tranche_review = Some(crate::freigabe::TrancheReview {
            application_reference: meldung.vorgangsnummer.clone(),
            effective_date: anfrage.process_date.to_string(),
            assignments: supply
                .aktive_am(anfrage.process_date)
                .map(|a| crate::freigabe::TrancheShare {
                    supplier_id: a.lf_mp_id.clone(),
                    tranche_id: a.tranche_id.clone(),
                    percentage: a.prozent.normalize().to_string(),
                })
                .collect(),
        });
    }
    payload_meta.baum = Some(baum);

    info!(
        %process_id, pid, %malo_id,
        grid_source = if grid.is_some() { "malo_grid" } else if grid_nc.is_some() { "malo_typed" } else { "none" },
        outcome = ?result,
        "processd NB: `mako-pruefung` result"
    );

    // ── 5. Persist decision ───────────────────────────────────────────────
    let (decision, antwortcode, antwortcode_ebd, detail) = classify(&result);

    let rec = AnmeldungDecisionRecord {
        id: Uuid::new_v4(),
        process_id,
        pid: pid as i32,
        malo_id: malo_id.clone(),
        lf_mp_id: lf_mp_id.clone(),
        decision,
        antwortcode: antwortcode.clone(),
        antwortcode_ebd,
        pruefschritt: pruefschritt(&result),
        detail: detail.clone(),
        initiator_is_affiliate,
        decided_at: now,
        tenant: config.tenant.clone(),
    };

    // `insert` is ON CONFLICT DO NOTHING on (process_id, tenant), so a
    // redelivered event does not double-count. Report the counter from the rows
    // actually written rather than from every delivery attempt.
    if repo.insert(&rec).await? {
        crate::metrics::record_decision(decision.as_str(), pid);
    }

    // ── 6. Dispatch command to makod ──────────────────────────────────────
    match &result {
        NbEntscheidung::Accept(_) => {
            // Two Anmeldungen leave the automatic path for operator review: a
            // Wechsel on a Selbstzahler MaLo (GPKE Teil 1, Vorbemerkung), and one
            // whose LF MP-ID is an affiliated Lieferant's
            // (`initiator_is_affiliate`, `[identity] verbundene_lieferanten`), where § 20 Abs. 1 Satz 1 EnWG forbids
            // the affiliate a faster path than any other LF.
            if incumbent_is_selbstzahler {
                warn!(
                    %process_id, pid, %malo_id, lf_mp_id = %lf_mp_id,
                    "processd NB: Lieferantenwechsel on a Selbstzahler MaLo —                      held for operator review (GPKE Teil 1, Vorbemerkung)"
                );
                enqueue_held_accept(
                    queue,
                    config,
                    &payload_meta,
                    "Lieferantenwechsel (E03) on a MaLo whose Netznutzer is the                      Letztverbraucher itself (Selbstzahler). GPKE Teil 1, Vorbemerkung,                      takes the LF's Lieferantenwechsel-Meldungen out of the role the                      Selbstzahler otherwise steps into, so the automatic path does not                      apply — the operator decides",
                    None,
                    answer_command(reader, &payload_meta, &result, None, None).await?,
                )
                .await?;
            } else if initiator_is_affiliate {
                warn!(
                    %process_id, pid, %malo_id, lf_mp_id = %lf_mp_id,
                    "processd NB: §20 EnWG — affiliate Anmeldung detected; \
                     auto_accept overridden to false — operator must review"
                );
                enqueue_held_accept(
                    queue,
                    config,
                    &payload_meta,
                    &format!(
                        "§20 EnWG affiliate Anmeldung (LF {lf_mp_id} is affiliated with this operator) — \
                         `mako-pruefung` says Accept, but an affiliate may not take the \
                         automatic path a third party does not get"
                    ),
                    None,
                    answer_command(reader, &payload_meta, &result, None, None).await?,
                )
                .await?;
            } else if config.auto_accept {
                dispatch(makod, reader, &payload_meta, &result, None, None).await?;
                info!(%process_id, pid, %malo_id, antwortcode = result.antwortcode(),
                      "processd NB: dispatched bestaetigen");
            } else {
                info!(%process_id, pid, %malo_id, "processd NB: Accept held for operator confirmation (auto_accept = false)");
                enqueue_held_accept(
                    queue,
                    config,
                    &payload_meta,
                    "`mako-pruefung` says Accept; auto_accept is off, so the \
                     Bestätigung is dispatched on operator approval",
                    None,
                    answer_command(reader, &payload_meta, &result, None, None).await?,
                )
                .await?;
            }
        }
        NbEntscheidung::Reject(reason) => {
            dispatch(makod, reader, &payload_meta, &result, None, None).await?;
            info!(%process_id, pid, %malo_id, antwortcode = %reason.antwort.antwortcode,
                  "processd NB: dispatched ablehnen");
        }
        NbEntscheidung::Escalate { reason } => {
            warn!(%process_id, pid, %malo_id, %reason, "processd NB: Escalate — operator action required");
            enqueue_for_operator(queue, config, &payload_meta, reason).await?;
        }
        // ── SD Lieferbeginn Nr. 3 ─────────────────────────────────────────
        //
        // Not an answer to the LFN yet. The Marktlokation is assigned, so the
        // NB owes the incumbent an Anfrage zur Beendigung der Zuordnung
        // („parallel zu Nr. 2") and may only decide once the LFA has answered
        // or its 09:00 window has lapsed.
        NbEntscheidung::AnfrageErforderlich {
            lfa_mp_ids,
            zuordnungsende,
        } => {
            // The Anfrage is a Sparte's own message: the 55010 in Strom, the
            // GNB's Abmeldungsanfrage 44010 in Gas (GeLi Gas 3.0 Kap. 3.2.3,
            // S. 9) — never one in the other's place.
            let command = abmeldeanfrage_command(anfrage.sparte);
            let waiting = AbmeldeanfrageRecord {
                anmeldung_process_id: process_id,
                malo_id: malo_id.clone(),
                lfn_mp_id: lf_mp_id.clone(),
                lfa_mp_ids: lfa_mp_ids.clone(),
                pid: pid as i32,
                anfrage: serde_json::to_value(&anfrage)?,
                // Frozen here. Phase two runs hours later and states the
                // Altlieferant and the Zuordnungsende as they were when the
                // Anmeldung was decided, not as the projection holds them once
                // the switch has been booked.
                meldung: serde_json::to_value(&meldung)?,
                // Nothing has answered yet; phase two merges one entry per LFA.
                antworten: serde_json::json!({}),
                received_at,
                tenant: config.tenant.clone(),
            };
            // Written **before** the Anfrage goes out. The LFA can answer
            // within milliseconds in a loopback deployment, and an answer that
            // finds no waiting row cannot resume the Anmeldung — which would
            // leave it unanswered past its own 11:00 Frist.
            //
            // Only a row whose Anfrage actually reached `makod` ends the
            // handling. One that never did has no 55010, so no 09:00 window and
            // no lapse: returning here would leave the Anmeldung waiting on an
            // answer nobody was ever asked for.
            match pending.record(&waiting).await? {
                Waiting::AlreadySent => {
                    info!(
                        %process_id, pid, %malo_id,
                        "processd NB: Anfrage zur Beendigung der Zuordnung already sent — \
                         redelivered Anmeldung ignored"
                    );
                    return Ok(true);
                }
                Waiting::Unsent => warn!(
                    %process_id, pid, %malo_id,
                    "processd NB: a waiting Anmeldung never got its Anfrage out — re-sending"
                ),
                Waiting::Recorded => {}
            }
            for lfa in lfa_mp_ids {
                let child = dispatch_abmeldeanfrage(
                    makod,
                    command,
                    &malo_id,
                    process_id,
                    lfa,
                    &meldung,
                    *zuordnungsende,
                    received_at,
                    &anfrage,
                    &kunde,
                )
                .await?;
                if anfrage.sparte == Sparte::Strom {
                    pending
                        .record_inquiry(
                            process_id,
                            child,
                            &config.tenant,
                            lfa,
                            &anfrage.grid_operator_gln,
                        )
                        .await?;
                }
            }
            // Every Anfrage is out; the LFA's 09:00 window is running and its
            // lapse will resolve the row. Stamped only now, so a dispatch that
            // failed above leaves the redelivery something to retry.
            pending
                .mark_anfrage_sent(process_id, &config.tenant)
                .await?;
            // Prozessschritt 2, „parallel zu Nr. 3" and on the same condition:
            // an LFA holds the Marktlokation and Prüfschritt 4 of Nr. 1 has
            // routed here. Its 07:00 window is the earliest of the whole
            // Lieferbeginn — four hours before the answer to the same message —
            // so the LFN learns who the LFA is with a Werktag left to act on it.
            meldung.informieren(makod, &malo_id, process_id).await;
            info!(
                %process_id, pid, %malo_id, lfa = ?lfa_mp_ids,
                "processd NB: Anfrage zur Beendigung der Zuordnung sent — the Anmeldung \
                 waits for the LFA (09:00 Uhr des 1. WT; silence counts as Zustimmung)"
            );
        }
    }

    Ok(true)
}

/// The Letztverbraucher the LFN named, as the NB passes it to the LFA.
///
/// A pair rather than a bare string, because DE 3036 without DE 3045 cannot be
/// read back: `Z01` splits the five components into Nachname, Vorname, …, and
/// `Z02` is one Firmenbezeichnung.
#[derive(Debug, Clone, Default)]
pub struct Kunde {
    /// `SG12 NAD+Z09` DE 3036.
    pub name: Option<String>,
    /// `NAD` DE 3045.
    pub namensformat: Option<String>,
}

/// The LFA's own answer, as the NB must restate it on its Ablehnung.
///
/// GPKE Teil 2 Kap. 2.1.2 Nr. 6: „Der NB gibt zusätzlich den Grund der Ablehnung des
/// LFA an, sofern dieser in Prozessschritt 4 die Anfrage abgelehnt hat." It rides
/// `SG4 STS+Z35` „Status der Antwort des dritten Marktbeteiligten", which UTILMD
/// AHB Strom marks **Muss** whenever the NB's own code is `A50` or `A57`.
#[derive(Debug, Clone)]
pub struct DritterMarktbeteiligter {
    /// The LFA's `E_0624` Ablehnungscode.
    pub antwortcode: String,
    /// DE 9012 — the MaLo-ID the restated answer is about. `None` on a
    /// verbrauchende Marktlokation, whose AHB column is empty because there is
    /// exactly one LFA and the Vorgang already names it.
    pub referenz_lokation: Option<String>,
    /// `ZW3` Erzeugende Marktlokation or `ZW5` Tranche, beside the reference.
    pub objekt: Option<String>,
    /// The LFA that refused — `SG12 NAD+VY` on a Gas 44003 beside `Z35`.
    pub lfa_mp_id: String,
}

// ── Anfrage zur Beendigung der Zuordnung (SD Lieferbeginn Nr. 3) ─────────────

/// Send the LFA the Anfrage zur Beendigung der Zuordnung (55010).
///
/// „Der NB teilt dem LFA … mit, dass eine Anmeldung vorliegt, verbunden mit der
/// Anfrage, ob der LFA die Zuordnung zur Marktlokation bzw. Tranche zum
/// Zuordnungsbeginn des LFN beendet." Sent „parallel zu Nr. 2", the Information
/// über existierende Zuordnung, and on the same condition.
///
/// Failure **is** propagated, unlike a Meldepflicht: without the Anfrage the
/// Anmeldung has no path to an answer at all, so failing the event and letting
/// the fan-out redeliver is the only outcome that still meets the 11:00 Frist.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
async fn dispatch_abmeldeanfrage(
    makod: &MakodClient,
    command: &'static str,
    malo_id: &str,
    process_id: Uuid,
    lfa_mp_id: &str,
    meldung: &MeldepflichtContext,
    zuordnungsende: time::Date,
    eingang: OffsetDateTime,
    anfrage: &AnmeldungAnfrage,
    kunde: &Kunde,
) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
    let mut payload = serde_json::json!({
        // The ÜT the LFA's 09:00 window and the Meldepflichten of Nr. 2 / 10
        // count from (GPKE Teil 2 Kap. 2.1.2, S. 20–23; in Gas the 44036's
        // Ablauf des 4. WT, AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 2): the
        // Anmeldung's arrival, which the CloudEvent `time` carries.
        "anmeldung_eingang":    eingang
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|e| format!("anmeldung_eingang: {e}"))?,
        "malo_id":              malo_id,
        "lfa_mp_id":            lfa_mp_id,
        // „zum Zuordnungsbeginn des LFN" — the date the NB asks the LFA to end
        // its assignment on.
        "process_date":         zuordnungsende.to_string(),
        "anmeldung_process_id": process_id,
        // `SG12 NAD+VY` — the Neulieferant (UTILMD AHB Strom / Gas Bedingung
        // [567]).
        "lfn_mp_id":            meldung.lfn_mp_id,
        "anmeldung_vorgangsnummer": meldung.vorgangsnummer,
    });
    let obj = payload.as_object_mut().expect("json! built an object");
    obj.insert(
        "transaktionsgrund".into(),
        anfrage.transaktionsgrund.clone().into(),
    );
    if anfrage.sparte == Sparte::Strom {
        let object = match anfrage.marktlokationsart {
            Marktlokationsart::Ruhend => "ZAP",
            Marktlokationsart::Verbrauchend => "ZW4",
            Marktlokationsart::Erzeugend if meldung.tranche => "ZW5",
            Marktlokationsart::Erzeugend => "ZW3",
        };
        obj.insert("transaktionsgrund_ergaenzung".into(), object.into());
    }
    // `SG12 NAD+Z09` „Kunde des LF" — Muss on a verbrauchende oder ruhende
    // Marktlokation (Bedingung [279]), „der Kundenname aus der Anmeldung
    // Lieferant neu" ([572]). Copied verbatim: it is the LFN's own claim about
    // who the customer is, and the LFA compares it against its own contract
    // holder at `E_0624` Prüfschritt 30. Absent when the inbound Anmeldung
    // carried none, which is itself a defect in the LFN's message rather than
    // something to invent a value for.
    if let Some(name) = kunde.name.as_deref().filter(|n| !n.is_empty()) {
        obj.insert("kunde_name".into(), name.into());
        if let Some(format) = kunde.namensformat.as_deref().filter(|f| !f.is_empty()) {
            obj.insert("kunde_namensformat".into(), format.into());
        }
    }

    let cmd = ForwardCommand {
        marktrolle: Some(nb_marktrolle(anfrage.sparte).to_owned()),
        command: command.to_owned(),
        malo_id: Some(malo_id.to_owned()),
        melo_id: None,
        payload,
    };
    let accepted = makod
        .post_command(
            &format!("processd-nb-abmeldeanfrage-{process_id}-{lfa_mp_id}"),
            &cmd,
        )
        .await
        .inspect_err(
            |e| warn!(%e, %process_id, %malo_id, "processd NB: Abmeldeanfrage dispatch failed"),
        )?;
    Ok(accepted.process_id)
}

/// The command that sends the Anfrage zur Beendigung der Zuordnung in `sparte`.
///
/// Strom: the 55010 (GPKE Teil 2 Kap. 2.1.2 Nr. 3, S. 20). Gas: the GNB's
/// Abmeldungsanfrage 44010 (GeLi Gas 3.0 Kap. 3.2.3, S. 9; AWH GeLi Gas V1.2
/// Kap. 2.5.2 Nr. 3, S. 41).
const fn abmeldeanfrage_command(sparte: Sparte) -> &'static str {
    match sparte {
        Sparte::Gas => mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_ANFRAGEN,
        _ => mako_markt::commands::GPKE_BEENDIGUNG_ZUORDNUNG_ANFRAGEN,
    }
}

// ── Phase two: the LFA answered ──────────────────────────────────────────────

/// Resume an Anmeldung decision on the LFA's answer to the 55010.
///
/// Consumes `de.mako.engine.abmeldeanfrage.beantwortet`, which `makod` emits both when
/// the LFA answers (55011 / 55012) and when its 09:00 window lapses — „Verstreicht
/// die Frist, ohne dass eine Antwort beim NB eingeht, gilt dies als Bestätigung
/// nach Fall a)". The two are the same input to `E_0623`, and only the clock
/// tells them apart.
///
/// Returns `true` when this module handled the event.
///
/// # Errors
///
/// The `E_0623` Prüfschritte 500–540 facts, assembled from the waiting row.
///
/// `None` for anything but a Geschäftsvorfall 3 — the other branches decide on
/// the one LFA's answer and the tree ignores this argument there.
///
/// The **shares** come from `AnmeldungAnfrage::tranchen_prozent`, frozen at
/// phase one out of `marktd`'s assignment list: the Zuordnung the Anfrage went
/// out against is the one the answers are about, not whatever the projection
/// holds hours later. The **answers** come from `waiting.antworten`, one entry
/// per LFA that replied; an LFA with no entry answered with silence.
fn tranchen_lage(
    waiting: &AbmeldeanfrageRecord,
    anfrage: &AnmeldungAnfrage,
) -> Option<mako_pruefung::TranchenLage> {
    let erz = anfrage.erzeugung.as_ref()?;
    if erz.geschaeftsvorfall != mako_pruefung::nb::types::Geschaeftsvorfall::Drei {
        return None;
    }
    // Prüfschritt 520 compares what came free against the share the LFN
    // registered, and 540 reads the Direktvermarktungspflicht out of the NB's
    // EEG-Register. Neither has a safe default: assuming 100 % refuses every
    // partial Tranchen-Anmeldung with `A54`, and assuming „nicht
    // direktvermarktungspflichtig" makes `A55` unreachable. Without both the
    // arithmetic is not runnable, and `evaluate_lieferbeginn` escalates on a
    // missing `TranchenLage` — which is the § 20 EnWG-safe answer.
    let gewuenschter_prozentsatz = erz.gewuenschter_prozentsatz?;
    let direktvermarktungspflichtig = erz.direktvermarktungspflichtig?;
    let mut seen = std::collections::BTreeSet::new();
    let mut tranchen = Vec::with_capacity(waiting.lfa_mp_ids.len());
    for lfa in &waiting.lfa_mp_ids {
        // One stored answer identifies one LF. It cannot release two independently assigned Tranchen.
        if !seen.insert(lfa) {
            return None;
        }
        tranchen.push(mako_pruefung::TranchenAntwort {
            lf_mp_id: lfa.clone(),
            prozent: *erz.tranchen_prozent.get(lfa)?,
            antwort: waiting
                .antworten
                .get(lfa)
                .and_then(|v| lfa_antwort(v, anfrage.sparte)),
        });
    }
    Some(mako_pruefung::TranchenLage {
        tranchen,
        gewuenschter_prozentsatz,
        direktvermarktungspflichtig,
    })
}

/// One recorded answer, back as the tree's own type.
///
/// A recorded entry with no `antwortcode` is a lapsed Frist, which is silence —
/// the same `None` an LFA that never replied gets.
fn lfa_antwort(v: &serde_json::Value, sparte: Sparte) -> Option<mako_pruefung::LfaAntwort> {
    let code = v.get("antwortcode")?.as_str()?.to_owned();
    if v.get("zustimmung")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        Some(mako_pruefung::LfaAntwort::Zustimmung {
            code,
            zuordnungsende: v
                .get("zuordnungsende")
                .and_then(|d| d.as_str())
                .and_then(|d| parse_civil_date(d, sparte)),
        })
    } else {
        Some(mako_pruefung::LfaAntwort::Widerspruch {
            code,
            grund: v
                .get("grund")
                .and_then(|g| g.as_str())
                .map(ToOwned::to_owned),
        })
    }
}

/// Propagates store and transport failures so the fan-out redelivers.
pub async fn resume_after_lfa_antwort(
    event: &serde_json::Value,
    config: &NbModuleConfig,
    reader: &mako_markt::marktd_client::MarktdClient,
    makod: &MakodClient,
    repo: &PgAnmeldungRepository,
    queue: &PgApprovalQueue,
    pending: &PgAbmeldeanfrageRepository,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let data = &event["data"];
    let Some(anmeldung_process_id) = data
        .get("anmeldung_process_id")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<Uuid>().ok())
    else {
        return Ok(false);
    };

    let occurrence = crate::obs::project::occurrence_time(event)?;
    let antwort_tag = data
        .get("antwort_eingang_tag")
        .and_then(serde_json::Value::as_str)
        .map(|s| time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")))
        .transpose()?;
    let zustimmung = data
        .get("zustimmung")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let fristablauf = data
        .get("fristablauf")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let antwortcode = data
        .get("antwortcode")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let grund = data
        .get("grund")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    // Which LFA answered. A Geschäftsvorfall 3 asked several, so the answer has
    // to say whose it is before it can be counted.
    let lfa_mp_id = data
        .get("lfa_mp_id")
        .or_else(|| data.get("absender_mp_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();

    // `record_antwort` is one statement with `WHERE resolved_at IS NULL`: the
    // LFA's answer and the 09:00 lapse race by design, and the loser must find
    // nothing. It resolves the row only once **every** LFA has answered (or the
    // Frist lapsed and the rest are silence), so a tranchierte Marktlokation is
    // not decided on the first share to reply.
    let antwort_json = serde_json::json!({
        "event_id": event["id"], "event_source": event["source"], "occurrence": occurrence.unix_timestamp_nanos().to_string(),
        "antwort_eingang_tag": antwort_tag.map(|tag| tag.to_string()),
        "lfa_mp_id":  lfa_mp_id,
        "zustimmung": zustimmung,
        "antwortcode": antwortcode,
        "grund":       grund,
        "zuordnungsende": data.get("zuordnungsende").and_then(|v| v.as_str()),
    });
    let Some(waiting) = pending
        .record_antwort(
            anmeldung_process_id,
            &config.tenant,
            &lfa_mp_id,
            &antwort_json,
            fristablauf,
        )
        .await?
    else {
        info!(
            %anmeldung_process_id, %lfa_mp_id,
            "processd NB: Abmeldeanfrage not resolved — already answered, or LFA answers \
             are still outstanding"
        );
        return Ok(true);
    };

    let mut anfrage: AnmeldungAnfrage = serde_json::from_value(waiting.anfrage.clone())?;
    // The Meldepflicht facts as of the Anmeldung. Phase one wrote them because
    // the Zuordnung it is about to end is the one that was in force then.
    let meldung: MeldepflichtContext = serde_json::from_value(waiting.meldung.clone())?;

    // **Fall b** — the LFA released the Marktlokation earlier than asked and
    // „teilt sein Lieferendedatum in der Antwort mit" (`A34`). That date is what
    // the Beendigung der Zuordnung has to name, so it is kept beside the answer
    // rather than only inside it. Only the verbrauchende branch admits it.
    let gemeldet = data.get("zuordnungsende").and_then(|v| v.as_str());
    let lfa_zuordnungsende = gemeldet.and_then(|date| parse_civil_date(date, anfrage.sparte));
    let ende = if zustimmung
        && !fristablauf
        && anfrage.marktlokationsart.ist_verbrauchend_oder_ruhend()
        && (anfrage.sparte == Sparte::Gas || antwortcode.as_deref() == Some("A34"))
    {
        match lfa_zuordnungsende {
            Some(day) if anfrage.sparte == Sparte::Gas => antwort_tag.and_then(|tag| {
                meldung.gas_zuordnungsende(
                    day,
                    tag,
                    anfrage.transaktionsgrund.as_deref(),
                    anfrage.messtyp,
                )
            }),
            Some(day) => {
                meldung.zuordnungsende(Some(day), mako_fristen::berlin_date(waiting.received_at))
            }
            None => None,
        }
    } else {
        Some(meldung.zuordnungsbeginn)
    };
    // Silence carries no code, which is exactly what `E_0623` Prüfschritt 30
    // „nein" reads: the tree goes straight to 60 and confirms.
    anfrage.abmeldeanfrage = mako_pruefung::Abmeldeanfrage::Gestellt {
        antwort: antwortcode.map(|code| {
            if zustimmung {
                mako_pruefung::LfaAntwort::Zustimmung {
                    code,
                    // **Fall b** — the LFA released the Marktlokation earlier
                    // than asked, and `A34` „teilt sein Lieferendedatum in der
                    // Antwort mit".
                    zuordnungsende: lfa_zuordnungsende,
                }
            } else {
                mako_pruefung::LfaAntwort::Widerspruch { code, grund }
            }
        }),
    };

    // ── E_0623 Prüfschritte 500–540 ───────────────────────────────────────
    //
    // A Geschäftsvorfall 3 does not decide on one LFA's answer but on the
    // arithmetic over every Tranche's: which shares came free, and whether
    // enough of them did. `waiting.antworten` now holds one entry per LFA that
    // replied; an LFA missing from it answered with silence, which GPKE
    // Teil 2 Kap. 2.1.2 makes a Zustimmung.
    let lage = tranchen_lage(&waiting, &anfrage);
    let result = match mako_pruefung::evaluate_lieferbeginn(&anfrage, lage.as_ref()) {
        NbEntscheidung::Accept(_) if ende.is_none() => NbEntscheidung::Escalate {
            reason: "supplier_end_unresolved: Check the incumbent’s end date, reply receipt, transaction reason and metering evidence before confirming this application.".into(),
        },
        verdict => verdict,
    };
    let pid = waiting.pid as u32;
    let malo_id = waiting.malo_id.clone();

    // `SG4 STS+Z35` — the LFA's own code, which the NB restates when its ground
    // is that refusal (`A50` / `A57`). Built only for a Widerspruch: a
    // Zustimmung is not a ground and the AHB marks the segment Muss on those two
    // codes alone.
    let dritter = match (&anfrage.abmeldeanfrage, result.antwortcode()) {
        (
            mako_pruefung::Abmeldeanfrage::Gestellt {
                antwort: Some(mako_pruefung::LfaAntwort::Widerspruch { code, .. }),
            },
            Some(own),
        ) if mako_pruefung::CODES_REQUIRING_DRITTER.contains(&own)
            || (anfrage.sparte == Sparte::Gas && own == "Z35") =>
        {
            // The erzeugende form names which object the restated answer is
            // about — Geschäftsvorfall 3 has several LFA, so „the LFA said no"
            // is not enough on its own.
            let erzeugend = anfrage.marktlokationsart == Marktlokationsart::Erzeugend;
            Some(DritterMarktbeteiligter {
                antwortcode: code.clone(),
                referenz_lokation: erzeugend.then(|| malo_id.clone()),
                objekt: erzeugend.then(|| {
                    match anfrage.erzeugung.as_ref().map(|e| e.geschaeftsvorfall) {
                        Some(mako_pruefung::nb::types::Geschaeftsvorfall::Eins) | None => "ZW3",
                        // Geschäftsvorfall 2 and 3 both address a Tranche.
                        Some(_) => "ZW5",
                    }
                    .to_owned()
                }),
                lfa_mp_id: lfa_mp_id.clone(),
            })
        }
        _ => None,
    };
    info!(
        %anmeldung_process_id, pid, %malo_id, fristablauf, zustimmung, outcome = ?result,
        "processd NB: E_0623 resolved after the LFA's answer"
    );

    let now = OffsetDateTime::now_utc();
    let (decision, code, ebd, detail) = classify(&result);
    let rec = AnmeldungDecisionRecord {
        id: Uuid::new_v4(),
        process_id: anmeldung_process_id,
        pid: waiting.pid,
        malo_id: malo_id.clone(),
        lf_mp_id: waiting.lfn_mp_id.clone(),
        decision,
        antwortcode: code,
        antwortcode_ebd: ebd,
        pruefschritt: pruefschritt(&result),
        detail,
        // Phase one already wrote the § 20 parity row for this process, and
        // `insert` is ON CONFLICT DO NOTHING on `(process_id, tenant)` — so
        // this is the *first* recorded decision, because phase one produced
        // none. The affiliate flag is recomputed rather than carried.
        initiator_is_affiliate: config.verbundene_lieferanten.contains(&waiting.lfn_mp_id),
        decided_at: now,
        tenant: config.tenant.clone(),
    };
    if repo.insert(&rec).await? {
        crate::metrics::record_decision(decision.as_str(), pid);
    }

    let meta = AnmeldungMeta {
        tranche_review: None,
        stammdaten_malo: meldung.parent_malo.as_ref().unwrap_or(&malo_id).clone(),
        date: anfrage.process_date,
        pid,
        process_id: anmeldung_process_id,
        malo_id: malo_id.clone(),
        lf_mp_id: waiting.lfn_mp_id.clone(),
        // The Anmeldung's own 11:00 window, which runs from *its* arrival — not
        // from the LFA's answer, which lands two hours before it closes.
        received_at: waiting.received_at,
        // The Vorprüfung is behind it; this phase walks `E_0623` / `E_3007`.
        baum: Some(mako_pruefung::nb::baum::lieferbeginn(anfrage.sparte)),
    };

    match &result {
        // Keep the incumbent and its end date with the approved answer. The
        // handoff acknowledges makod's command, while the transport owns the ÜZ.
        NbEntscheidung::Accept(_) => {
            let zuordnungsende = ende.expect("an unresolved end reaches operator review");
            let beendigung =
                if let Some((command, payload)) = meldung.beendigung(&malo_id, zuordnungsende) {
                    let duty = match pid {
                        55_001 => mako_fristen::meldung::meldepflicht(55_001, 55_037),
                        55_077 => mako_fristen::meldung::meldepflicht(55_077, 55_037),
                        _ => None,
                    }
                    .ok_or("missing incumbent notice deadline for this Anmeldung")?;
                    let deadline = duty.due_at(
                        meta.received_at,
                        meldung.zuordnungsbeginn,
                        mako_fristen::HolidayCalendar::BdewMaKo,
                    );
                    Some((command, payload, deadline))
                } else {
                    None
                };
            // The Zuordnungsende the LFA actually answered with, when it falls
            // *before* the Zuordnungsbeginn this answer confirms. Those days are
            // supplied by nobody, and `marktd` is the only place that holds both
            // ends of the interval — so the date travels with the Bestätigung.
            let fall_b = (zuordnungsende < meldung.zuordnungsbeginn).then_some(zuordnungsende);
            if rec.initiator_is_affiliate {
                warn!(%anmeldung_process_id, pid, %malo_id,
                      "processd NB: § 20 EnWG — affiliate Anmeldung held for operator review");
                enqueue_held_accept(
                    queue,
                    config,
                    &meta,
                    "§ 20 EnWG affiliate Anmeldung — the LFA released the Marktlokation, but \
                     an affiliate may not take the automatic path a third party does not get",
                    beendigung,
                    answer_command(reader, &meta, &result, dritter.as_ref(), fall_b).await?,
                )
                .await?;
            } else if config.auto_accept {
                if let Some((_, mut notice, _)) = beendigung {
                    let confirmation =
                        answer_command(reader, &meta, &result, dritter.as_ref(), fall_b).await?;
                    let mut answer = confirmation.payload;
                    answer["malo_id"] = serde_json::json!(malo_id);
                    notice["anmeldung_process_id"] = serde_json::json!(anmeldung_process_id);
                    pending
                        .schedule_notice(anmeldung_process_id, &config.tenant, &answer, &notice)
                        .await?;
                } else {
                    dispatch(makod, reader, &meta, &result, dritter.as_ref(), fall_b).await?;
                }
            } else {
                enqueue_held_accept(
                    queue,
                    config,
                    &meta,
                    "the LFA released the Marktlokation and E_0623 confirms; auto_accept is \
                     off, so the Bestätigung is dispatched on operator approval",
                    beendigung,
                    answer_command(reader, &meta, &result, dritter.as_ref(), fall_b).await?,
                )
                .await?;
            }
        }
        NbEntscheidung::Reject(reason) => {
            // `A50` / `A57` / `Z35` — the outcome that did not exist before the
            // NB sent an Anfrage at all.
            warn!(%anmeldung_process_id, pid, %malo_id, antwortcode = %reason.antwort.antwortcode,
                  "processd NB: the LFA refused, so the Anmeldung is refused");
            dispatch(
                makod,
                reader,
                &meta,
                &result,
                dritter.as_ref(),
                // An Ablehnung leaves the Altlieferant where it was, so no
                // interval opens and there is nothing for the projection.
                None,
            )
            .await?;
        }
        NbEntscheidung::Escalate { reason } => {
            enqueue_for_operator(queue, config, &meta, reason).await?;
        }
        NbEntscheidung::AnfrageErforderlich { .. } => {
            // Unreachable: the leg is `Gestellt` by construction above.
            warn!(%anmeldung_process_id, "processd NB: a second Abmeldeanfrage was demanded");
            enqueue_for_operator(
                queue,
                config,
                &meta,
                "E_0623 demanded a second Anfrage zur Beendigung der Zuordnung after the LFA \
                 had already answered — the Anmeldung needs an operator",
            )
            .await?;
        }
    }
    pending
        .acknowledge_resolution(anmeldung_process_id, &config.tenant)
        .await?;
    Ok(true)
}

/// Resume automatic incumbent notices with their original recipient, boundary and command key.
#[must_use = "check the result of the delivery sweep"]
pub async fn recover_automatic_notices(
    pending: &PgAbmeldeanfrageRepository,
    tenant: &str,
    makod: &MakodClient,
) -> Result<(), sqlx::Error> {
    for _ in 0..32 {
        let Some((parent, confirmation, notice)) = pending.claim_notice(tenant).await? else {
            break;
        };
        let command = |name: &str, payload| ForwardCommand {
            command: name.to_owned(),
            marktrolle: Some(nb_marktrolle(Sparte::Strom).into()),
            malo_id: None,
            melo_id: None,
            payload,
        };
        if let Some(body) = confirmation {
            let answer = command(mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN, body);
            match makod
                .resume_command(&format!("processd-nb-accept-{parent}"), &answer, None)
                .await
            {
                Ok(ack) if ack.process_id == parent => {
                    pending.acknowledge_confirmation(parent, tenant).await?
                }
                result => {
                    warn!(%parent, ?result, "processd NB: automatic confirmation lacks its acknowledgement");
                    continue;
                }
            }
        }
        let notice = command(mako_markt::commands::GPKE_ZUORDNUNG_BEENDEN, notice);
        match makod
            .resume_command(&format!("processd-nb-beenden-{parent}"), &notice, None)
            .await
        {
            Ok(_) => pending.acknowledge_notice(parent, tenant).await?,
            Err(mako_markt::error::MdmError::ConfirmationReceiptPending) => {}
            Err(error) => {
                warn!(%parent, %error, "processd NB: automatic incumbent notice awaits retry")
            }
        }
    }
    Ok(())
}

// ── Meldepflichten around the Lieferbeginn ────────────────────────────────────

/// What the NB needs to discharge the two Meldepflichten a Lieferbeginn carries.
///
/// A **Meldepflicht** is a message the Festlegung obliges the NB to send with no
/// answer expected back, so nothing times out when one is missed — it surfaces
/// later as a supplier holding a stale view of who serves the Marktlokation.
/// Both are conditional on the same fact, and it is one only `marktd` holds:
/// GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 1 Prüfschritt 4 routes to
/// Prozessschritt 2 „Ist die Marktlokation bzw. Tranche zum Zuordnungsbeginn
/// einem LF zugeordnet" and straight to Nr. 5 otherwise.
///
/// | Nr. | PID (Strom / Gas) | To | Spätester ÜZ | Sent when |
/// |---|---|---|---|---|
/// | 2 | 55036 / 44036 | LFN | 07:00 Uhr des 1. WT / Ablauf des 4. WT | with the Anfrage of Nr. 3 („parallel zu Nr. 2") |
/// | 10 / 6 | 55037 / 44037 | LFA | 12:00 Uhr des 1. WT / am selben Tag wie die Antwort | with the Bestätigung, auto-dispatched or operator-released |
///
/// Both ride the Prozessschritt they belong to. Nr. 2 shares its condition with
/// Nr. 3, so an Anmeldung the Vorprüfung refuses never names the LFA to the
/// party it refuses; Nr. 10 is „unverzüglich nach dem ÜZ von Nr. 5", so it can
/// only be sent where the Bestätigung is — which is phase two, because an
/// assigned Marktlokation never reaches a Zustimmung in phase one.
///
/// Nr. 2 is owed „auch dann …, sofern LFA und LFN identisch sind", so the two
/// MP-IDs being equal is not a reason to skip it.
///
/// **The third, 55038 / 44038 „Aufhebung einer zukünftigen Zuordnung", is not
/// derived here.** It addresses an **LFZ** whose future Zuordnung this Anmeldung
/// displaces — an announced assignment held by another supplier, which
/// `marktd`'s projection carries beside this one
/// (`VersorgungsStatusRecord::andere_anmeldung_in_bearbeitung`). It is not
/// derived from the *Anmeldung* decision because that decision refuses such an
/// Anmeldung with `A06`: an LFZ is displaced by a Zuordnung the NB has already
/// confirmed, not by one it is ruling on. The command
/// (`gpke.zuordnung.aufheben`) renders it.
#[derive(serde::Serialize, serde::Deserialize)]
struct MeldepflichtContext {
    /// Parent Marktlokation of an existing Tranche at the requested start.
    #[serde(default)]
    parent_malo: Option<String>,
    sparte: Sparte,
    /// The LFN — the party that sent the Anmeldung, and the recipient of Nr. 2.
    lfn_mp_id: String,
    /// The Zuordnungsbeginn of this Anmeldung, which is also the Zuordnungsende
    /// the LFA is told about in Nr. 10.
    zuordnungsbeginn: time::Date,
    /// `SG6 RFF+TN` on Nr. 2 — the LFN's own `SG4 IDE+24`.
    vorgangsnummer: Option<String>,
    /// `SG5 LOC+Z21` instead of `LOC+Z16` (Strom only; Gas names a Meldepunkt).
    tranche: bool,
    /// The incumbent supplier at the Zuordnungsbeginn, from `marktd`. `None`
    /// means the Marktlokation is unassigned and neither Meldung is owed.
    altlieferant: Option<String>,
}

impl MeldepflichtContext {
    const fn information_command(&self) -> &'static str {
        match self.sparte {
            Sparte::Gas => mako_markt::commands::GELI_ZUORDNUNG_INFORMIEREN,
            _ => mako_markt::commands::GPKE_ZUORDNUNG_INFORMIEREN,
        }
    }

    /// `SG4 STS+7` DE 9013 `Z26` — the only Grund either AHB admits on the
    /// Information über existierende Zuordnung.
    const INFO_GRUND: &'static str = "Z26";
    /// `SG4 STS+7` DE 9013 `ZC8` — Beendigung der Zuordnung. The Strom AHB also
    /// admits `ZD9` (Rückzuordnungsmeldung) and `ZG6` (EEG 2014 § 38); neither
    /// arises from a Lieferbeginn.
    const BEENDIGUNG_GRUND: &'static str = "ZC8";

    /// Prozessschritt 2 — tell the LFN who the LFA is.
    async fn informieren(&self, makod: &MakodClient, malo_id: &str, process_id: Uuid) {
        let Some(altlieferant) = self.altlieferant.as_deref() else {
            return;
        };
        let command = self.information_command();
        let mut payload = serde_json::json!({
            "malo_id":                 malo_id,
            "empfaenger_mp_id":        self.lfn_mp_id,
            "transaktionsgrund":       Self::INFO_GRUND,
            // „Hierbei teilt der NB dem LFN insbesondere die Identität des LFA
            // … mit" — the whole point of the message, in `SG12 NAD+VY`.
            "beteiligte_marktpartner": [altlieferant],
        });
        if self.sparte != Sparte::Gas && self.tranche {
            payload["tranche"] = serde_json::json!(true);
        }
        if let Some(vorgang) = self.vorgangsnummer.as_deref() {
            payload["referenz_vorgangsnummer"] = serde_json::json!(vorgang);
        }
        if let Err(e) = self
            .send(makod, command, malo_id, process_id, "informieren", payload)
            .await
        {
            warn!(%e, %process_id, %malo_id, command, "processd NB: Information dispatch failed");
        }
    }

    /// The Zuordnungsende the LFA is told about in Nr. 10.
    ///
    /// „Das Zuordnungsende … ist … der Zuordnungsbeginn der Anmeldung" — except
    /// in **Fall b**, where the LFA answered `A34` and „teilt sein
    /// Lieferendedatum in der Antwort mit". That date governs when it lies
    /// *before* the Zuordnungsbeginn and „mindestens 1 WT nach dem ÜT der
    /// Anmeldung"; a date failing either test leaves the Zuordnungsbeginn
    /// standing (GPKE Teil 2 Kap. 2.1.2 Nr. 10).
    ///
    /// `uet` is the Übertragungstag of the Anmeldung — the day the 1-Werktag
    /// floor counts from. Fall b belongs to the verbrauchende branch of
    /// `E_0623`; an erzeugende Marktlokation settles its Zuordnungsende through
    /// Geschäftsvorfall 2/3 arithmetic instead, so a stated date is ignored
    /// there rather than applied to a case the Festlegung does not describe.
    fn zuordnungsende(
        &self,
        lfa_gemeldet: Option<time::Date>,
        uet: time::Date,
    ) -> Option<time::Date> {
        mako_fristen::vorlauf::strom_lfa_zuordnungsende(self.zuordnungsbeginn, lfa_gemeldet, uet)
    }

    /// AWH GeLi Gas 1.2 chapter 2.5.2 steps 4–6, pp. 41–45. DTM+93 is
    /// the exclusive 06:00 boundary; the Abmeldedatum is the previous Gastag.
    fn gas_zuordnungsende(
        &self,
        boundary: time::Date,
        antwort_eingang: time::Date,
        grund: Option<&str>,
        messtyp: Messtyp,
    ) -> Option<time::Date> {
        mako_fristen::vorlauf::gas_lfa_zuordnungsende(
            self.zuordnungsbeginn,
            boundary,
            antwort_eingang,
            grund,
            messtyp.registrierende_messung(),
        )
    }

    /// Strom Prozessschritt 10 — the command and body that tell the
    /// LFA its Zuordnung ends, or `None` where nothing is owed.
    ///
    /// Separated from the sending because the Bestätigung it follows may be
    /// dispatched automatically or held for an operator, and the Meldung has to
    /// go out either way. The operator path stores this pair on the queue entry
    /// and dispatches it after the answer.
    fn beendigung(
        &self,
        malo_id: &str,
        zuordnungsende: time::Date,
    ) -> Option<(&'static str, serde_json::Value)> {
        if self.sparte == Sparte::Gas {
            return None; // The 44002 command commits the Gas notice on the same stream.
        }
        let altlieferant = self.altlieferant.as_deref()?;
        let command = mako_markt::commands::GPKE_ZUORDNUNG_BEENDEN;
        let mut payload = serde_json::json!({
            "malo_id":           malo_id,
            "empfaenger_mp_id":  altlieferant,
            "transaktionsgrund": Self::BEENDIGUNG_GRUND,
            // `SG4 DTM+93` Ende zum — the Zuordnungsbeginn der Anmeldung, or
            // the LFA's own earlier Lieferendedatum in Fall b.
            "process_date":      zuordnungsende.to_string(),
        });
        if self.tranche {
            payload["tranche"] = serde_json::json!(true);
        }
        Some((command, payload))
    }

    /// Post one Meldung to `makod`.
    ///
    /// # Redelivery
    ///
    /// The event fan-out is at-least-once and AS4 ReceptionAwareness redelivers,
    /// so this runs more than once for one market process. The
    /// `Idempotency-Key` is keyed on the **process id**, which is stable across
    /// redeliveries, so `makod` replays the original `202` instead of sending a
    /// second Meldung. A redelivery whose payload differs — the Versorgungsstatus
    /// has moved on, so `beteiligte_marktpartner` names the LFN as its own
    /// Altlieferant — is refused as a key conflict rather than sent, which is
    /// the outcome that matters: the second message is the wrong one.
    async fn send(
        &self,
        makod: &MakodClient,
        command: &str,
        malo_id: &str,
        process_id: Uuid,
        step: &'static str,
        mut payload: serde_json::Value,
    ) -> Result<(), mako_markt::error::MdmError> {
        payload["anmeldung_process_id"] = serde_json::json!(process_id);
        let cmd = ForwardCommand {
            marktrolle: Some(nb_marktrolle(self.sparte).to_owned()),
            command: command.to_owned(),
            malo_id: Some(malo_id.to_owned()),
            melo_id: None,
            payload,
        };
        makod
            .post_command(&format!("processd-nb-{step}-{process_id}"), &cmd)
            .await?;
        info!(%process_id, %malo_id, command, "processd NB: Meldepflicht dispatched");
        Ok(())
    }
}

/// The trigger PID, process and MaLo an escalated Anmeldung is queued under.
struct AnmeldungMeta {
    tranche_review: Option<crate::freigabe::TrancheReview>,
    stammdaten_malo: String,
    date: time::Date,
    pid: u32,
    process_id: Uuid,
    malo_id: String,
    /// The Lieferant whose Anmeldung or Abmeldung is answered.
    lf_mp_id: String,
    received_at: OffsetDateTime,
    /// The Entscheidungsbaum the walk decided in — recorded on the queue entry
    /// as the tree an operator's Antwortcode must come from.
    baum: Option<&'static str>,
}

/// Put a decision the NB may not dispatch automatically in front of an operator,
/// with the answer deadline attached.
///
/// Escalations, and Accepts held back by `auto_accept = false` or by the § 20
/// EnWG affiliate rule, all take this path. `anmeldung_decisions` is the audit
/// log and carries no Frist: only a queue entry expires, surfaces in
/// `mako_process_approval_queue_overdue`, and gives the operator something to act on.
async fn enqueue_for_operator(
    queue: &PgApprovalQueue,
    config: &NbModuleConfig,
    meta: &AnmeldungMeta,
    reason: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    enqueue_for_operator_with_followup(queue, config, meta, reason, None).await
}

/// Queue an Accept held back from the automatic path, frozen with the answer
/// that path would have sent — so the operator approves the Bestätigung they
/// are shown, and the approval has the Antwortcode `makod` requires.
async fn enqueue_held_accept(
    queue: &PgApprovalQueue,
    config: &NbModuleConfig,
    meta: &AnmeldungMeta,
    reason: &str,
    followup: Option<(&'static str, serde_json::Value, OffsetDateTime)>,
    answer: ForwardCommand,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    enqueue_entry(queue, config, meta, reason, followup, Some(answer.payload)).await
}

/// Queue a decision that carries a **Meldepflicht** the operator's approval
/// must discharge with it.
///
/// The Meldungen around a Lieferbeginn are owed „unverzüglich nach dem ÜZ" of
/// the answer they follow. When that answer waits for an operator, so does the
/// Meldung — and it has to state what was true when the decision was taken, so
/// the body is frozen here rather than rebuilt at approval time.
async fn enqueue_for_operator_with_followup(
    queue: &PgApprovalQueue,
    config: &NbModuleConfig,
    meta: &AnmeldungMeta,
    reason: &str,
    followup: Option<(&'static str, serde_json::Value, OffsetDateTime)>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    enqueue_entry(queue, config, meta, reason, followup, None).await
}

/// Write the queue entry; `answer` is the frozen approval body, if any.
async fn enqueue_entry(
    queue: &PgApprovalQueue,
    config: &NbModuleConfig,
    meta: &AnmeldungMeta,
    reason: &str,
    followup: Option<(&'static str, serde_json::Value, OffsetDateTime)>,
    answer: Option<serde_json::Value>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let entry = queue_entry(config, meta, reason, followup, answer);
    queue.enqueue(&entry).await?;
    info!(
        process_id = %meta.process_id,
        pid = meta.pid,
        malo_id = %meta.malo_id,
        expires_at = %entry.expires_at,
        "processd NB: queued for operator decision"
    );
    Ok(())
}

/// The queue entry [`enqueue_entry`] writes.
fn queue_entry(
    config: &NbModuleConfig,
    meta: &AnmeldungMeta,
    reason: &str,
    followup: Option<(&'static str, serde_json::Value, OffsetDateTime)>,
    answer: Option<serde_json::Value>,
) -> ApprovalQueueEntry {
    let window = mako_fristen::antwort::operator_window(meta.pid, meta.received_at);
    let (accept, reject) = answer_commands(meta.pid);
    let mut entry = ApprovalQueueEntry::pending(
        meta.process_id,
        meta.pid as i32,
        Some(meta.malo_id.clone()),
        format!(
            "{reason} (Antwortfrist {}: {})",
            window.deadline, window.source
        ),
        window.expires_at,
        config.tenant.clone(),
        "nb-module",
    )
    .with_commands(accept, reject, Some(nb_marktrolle(sparte_of(meta.pid))));
    entry.tranche_review.clone_from(&meta.tranche_review);
    if entry.tranche_review.is_some() {
        entry.approve_command = None;
    }
    if let Some(baum) = meta.baum {
        entry = entry.with_ebd(baum);
    }
    if let Some((command, mut payload, deadline)) = followup {
        payload["anmeldung_process_id"] = serde_json::json!(meta.process_id);
        entry = entry.with_followup(command, payload, deadline);
    }
    if let Some(answer) = answer {
        entry = entry.with_answer_payload(answer);
    }
    entry
}

/// The `makod` command pair that answers an inbound NB PID.
///
/// Anmeldung and Abmeldung take **different commands**, and both resolve from
/// the PID alone: an Abmeldung answered with `gpke.lieferbeginn.bestaetigen`
/// would drive the wrong response PID onto the wire.
pub(crate) fn answer_commands(pid: u32) -> (&'static str, &'static str) {
    match pid {
        44_001 => (
            mako_markt::commands::GELI_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GELI_LIEFERBEGINN_ABLEHNEN,
        ),
        44_004 => (
            mako_markt::commands::GELI_LIEFERENDE_BESTAETIGEN,
            mako_markt::commands::GELI_LIEFERENDE_ABLEHNEN,
        ),
        55_004 => (
            mako_markt::commands::GPKE_LIEFERENDE_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERENDE_ABLEHNEN,
        ),
        // 55001 / 55077 — makod derives 55002/55003 and 55078/55080 from the
        // inbound PID the process was spawned with, so one command pair covers
        // both Anmeldung variants.
        _ => (
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        ),
    }
}

// ── Abmeldung ─────────────────────────────────────────────────────────────────

/// Fields extracted from a `de.mako.engine.process.initiated` for an Abmeldung PID.
#[derive(Debug, Clone)]
pub struct AbmeldungPayload {
    pub pid: u32,
    pub process_id: Uuid,
    pub malo_id: String,
    /// The supplier ending the assignment. `makod`'s adapter surfaces it as
    /// `current_supplier` where it can tell, else as `new_supplier` (the UTILMD
    /// NAD sender is the same party in both directions of this process).
    pub lf_mp_id: String,
    pub grid_operator_gln: String,
    pub abmeldedatum: time::Date,
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` DE 9013 element 3 — decides the `E_0607` branch.
    pub transaktionsgrund_ergaenzung: Option<String>,
    pub bilanzierungsmethode: Option<String>,
}

impl AbmeldungPayload {
    /// Parse an Abmeldung event, or `None` when the PID is not one.
    #[must_use]
    pub fn parse(event: &serde_json::Value) -> Option<Self> {
        let data = &event["data"];
        let pid = mako_service::webhook::event_pid(event).ok()??;
        if !ABMELDUNG_PIDS.contains(&pid) {
            return None;
        }
        let process_id: Uuid = event["subject"].as_str()?.parse().ok()?;
        let malo_id = data.get("malo_id")?.as_str()?.to_owned();
        let lf_mp_id = data
            .get("current_supplier")
            .or_else(|| data.get("new_supplier"))
            .or_else(|| data.get("sender"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let grid_operator_gln = data
            .get("grid_operator")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let abmeldedatum = parse_civil_date(data.get("process_date")?.as_str()?, sparte_of(pid))?;
        Some(Self {
            pid,
            process_id,
            malo_id,
            lf_mp_id,
            grid_operator_gln,
            abmeldedatum,
            transaktionsgrund: data
                .get("transaktionsgrund")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            transaktionsgrund_ergaenzung: data
                .get("transaktionsgrund_ergaenzung")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            bilanzierungsmethode: data
                .get("bilanzierungsmethode")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        })
    }

    /// Derive the `mako-pruefung` input.
    #[must_use]
    pub fn into_anfrage(self) -> mako_pruefung::AbmeldungAnfrage {
        mako_pruefung::AbmeldungAnfrage {
            pid: self.pid,
            process_id: self.process_id,
            malo_id: self.malo_id,
            lf_mp_id: self.lf_mp_id,
            grid_operator_gln: self.grid_operator_gln,
            abmeldedatum: self.abmeldedatum,
            sparte: sparte_of(self.pid),
            messtyp: Messtyp::from_bilanzierungsmethode(self.bilanzierungsmethode.as_deref()),
            transaktionsgrund: self.transaktionsgrund,
            marktlokationsart: marktlokationsart_of(
                self.pid,
                self.transaktionsgrund_ergaenzung.as_deref(),
            ),
            erzeugung: None,
        }
    }
}

/// Every date shape a process payload carries, a `303` stamp read as the
/// German day it begins in `sparte` — see [`crate::wire_date`].
fn parse_civil_date(raw: &str, sparte: Sparte) -> Option<time::Date> {
    crate::wire_date::parse(raw, tagesgrenze(sparte))
}

/// The Sparte whose day boundary a process date of `sparte` is written on.
const fn tagesgrenze(sparte: Sparte) -> mako_fristen::Sparte {
    match sparte {
        Sparte::Strom => mako_fristen::Sparte::Strom,
        Sparte::Gas => mako_fristen::Sparte::Gas,
    }
}

/// A date as the `makod` command payloads carry it, `YYYYMMDD`.
fn civil_date(d: time::Date) -> String {
    d.format(time::macros::format_description!("[year][month][day]"))
        .unwrap_or_else(|_| d.to_string())
}

/// The NB's decision on an inbound Abmeldung (55004 / 44004), EBD `E_0607`.
async fn decide_abmeldung(
    payload: AbmeldungPayload,
    event: &serde_json::Value,
    config: &NbModuleConfig,
    reader: &mako_markt::marktd_client::MarktdClient,
    makod: &MakodClient,
    repo: &PgAnmeldungRepository,
    queue: &PgApprovalQueue,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    // Not addressed to this NB — another operator's message on a shared bus.
    if !config.identitaet.nb_adressiert(&payload.grid_operator_gln) {
        return Ok(false);
    }

    let pid = payload.pid;
    let process_id = payload.process_id;
    let malo_id = payload.malo_id.clone();
    let lf_mp_id = payload.lf_mp_id.clone();
    let initiator_is_affiliate = config.verbundene_lieferanten.contains(&lf_mp_id);
    let received_at = crate::obs::project::occurrence_time(event)?;

    info!(%process_id, pid, %malo_id, %lf_mp_id, "processd NB: evaluating Abmeldung");

    // A transport failure is not evidence of absence: propagate so the fan-out
    // redelivers rather than deciding on a missing projection.
    let versorgung = reader
        .get_versorgung(&malo_id)
        .await
        .inspect_err(|e| warn!(%e, %malo_id, "processd NB: marktd versorgung fetch failed"))?;

    let anfrage = payload.into_anfrage();
    let baum = mako_pruefung::nb::baum::abmeldung(anfrage.sparte);
    let now = OffsetDateTime::now_utc();
    // Judged on the receipt instant, as the Anmeldung is (`decide_anmeldung`):
    // the Frist runs from the ÜT, the „Tag des Empfangs der Übertragungsdatei"
    // (GPKE Teil 1 Kap. 7, S. 27).
    let result = mako_pruefung::evaluate_abmeldung(
        &anfrage,
        versorgung.as_ref(),
        received_at,
        &config.netz_check_config(),
    );

    info!(%process_id, pid, %malo_id, outcome = ?result, "processd NB: E_0607 result");

    let (decision, antwortcode, antwortcode_ebd, detail) = classify(&result);
    let rec = AnmeldungDecisionRecord {
        id: Uuid::new_v4(),
        process_id,
        pid: pid as i32,
        malo_id: malo_id.clone(),
        lf_mp_id: lf_mp_id.clone(),
        decision,
        antwortcode,
        antwortcode_ebd,
        pruefschritt: pruefschritt(&result),
        detail,
        initiator_is_affiliate,
        decided_at: now,
        tenant: config.tenant.clone(),
    };
    if repo.insert(&rec).await? {
        crate::metrics::record_decision(decision.as_str(), pid);
    }

    let meta = AnmeldungMeta {
        tranche_review: None,
        stammdaten_malo: malo_id.clone(),
        date: anfrage.abmeldedatum,
        pid,
        process_id,
        malo_id: malo_id.clone(),
        lf_mp_id: lf_mp_id.clone(),
        received_at,
        baum: Some(baum),
    };

    match &result {
        NbEntscheidung::Accept(_) => {
            // The § 20 Abs. 1 Satz 1 duty applies to the Abmeldung too: an affiliate must
            // not get an automatic path a third party does not get.
            if initiator_is_affiliate {
                warn!(%process_id, pid, %malo_id, %lf_mp_id,
                      "processd NB: § 20 EnWG — affiliate Abmeldung held for operator review");
                enqueue_held_accept(
                    queue,
                    config,
                    &meta,
                    &format!(
                        "§ 20 EnWG affiliate Abmeldung (LF {lf_mp_id} is affiliated with this operator) — \
                         E_0607 says Accept, but an affiliate may not take the automatic path"
                    ),
                    None,
                    answer_command(reader, &meta, &result, None, None).await?,
                )
                .await?;
            } else if config.auto_accept {
                dispatch(makod, reader, &meta, &result, None, None).await?;
                info!(%process_id, pid, %malo_id, antwortcode = result.antwortcode(),
                      "processd NB: dispatched Bestätigung Abmeldung");
            } else {
                enqueue_held_accept(
                    queue,
                    config,
                    &meta,
                    "E_0607 says Accept; auto_accept is off, so the Bestätigung is \
                     dispatched on operator approval",
                    None,
                    answer_command(reader, &meta, &result, None, None).await?,
                )
                .await?;
            }
        }
        NbEntscheidung::Reject(reason) => {
            dispatch(makod, reader, &meta, &result, None, None).await?;
            info!(%process_id, pid, %malo_id, antwortcode = %reason.antwort.antwortcode,
                  "processd NB: dispatched Ablehnung Abmeldung");
        }
        NbEntscheidung::Escalate { reason } => {
            warn!(%process_id, pid, %malo_id, %reason, "processd NB: Abmeldung escalated");
            enqueue_for_operator(queue, config, &meta, reason).await?;
        }
        // `E_0607` / `E_3019` has no Abmeldeanfrage leg: the Abmeldung *is* the
        // supplier releasing the Marktlokation, so there is nobody to ask.
        NbEntscheidung::AnfrageErforderlich { .. } => {
            warn!(%process_id, pid, %malo_id, "processd NB: E_0607 cannot demand an Abmeldeanfrage");
            enqueue_for_operator(
                queue,
                config,
                &meta,
                "the Abmeldung tree answered AnfrageErforderlich, which E_0607 / E_3019 does \
                 not publish — the Abmeldung is itself the release of the Marktlokation",
            )
            .await?;
        }
    }

    Ok(true)
}

/// Decide an Anmeldung as of its receipt.
///
/// The Vorlauffrist is counted from the ÜT, the „Tag des Empfangs der
/// Übertragungsdatei" — GPKE Teil 1 (BK6-24-174 Anlage 1a) Kap. 7
/// „Fristenberechnung" (S. 27) — not the day processd happens to evaluate it.
/// An Anmeldung received at 23:40 and evaluated after midnight has lost a
/// Werktag of Vorlauf if the evaluation instant is used, and is refused `A07`
/// although it was on time. The function takes no other instant, so it cannot
/// be judged on the wall clock.
///
/// `E_0622` / `E_3005` is the **Vorprüfung**: every code it publishes is an
/// Ablehnung, and surviving it means only that the Anmeldung is not
/// *directly* refusable. What the NB answers comes from `E_0623` / `E_3007`,
/// which reads the LFA's answer to the Anfrage zur Beendigung der Zuordnung.
/// Answering out of `E_0622` alone can only ever say `A51`.
#[cfg(test)]
fn decide_anmeldung(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&mako_markt::repository::VersorgungsStatusRecord>,
    grid: Option<&mako_pruefung::MaloGridRecord>,
    partner_known: bool,
    received_at: OffsetDateTime,
    config: &mako_pruefung::NetzCheckConfig,
) -> NbEntscheidung {
    decide_anmeldung_im_baum(
        anfrage,
        versorgung,
        grid,
        partner_known,
        received_at,
        config,
    )
    .0
}

/// [`decide_anmeldung`], together with the Entscheidungsbaum the walk stopped
/// in: the Vorprüfung (`E_0622` / `E_3005`) when it refused or escalated, the
/// Lieferbeginn tree (`E_0623` / `E_3007`) otherwise. That is the tree an
/// operator answering the queued decision draws a code from.
fn decide_anmeldung_im_baum(
    anfrage: &AnmeldungAnfrage,
    versorgung: Option<&mako_markt::repository::VersorgungsStatusRecord>,
    grid: Option<&mako_pruefung::MaloGridRecord>,
    partner_known: bool,
    received_at: OffsetDateTime,
    config: &mako_pruefung::NetzCheckConfig,
) -> (NbEntscheidung, &'static str) {
    if anfrage
        .erzeugung
        .as_ref()
        .is_some_and(|e| e.geschaeftsvorfall == Geschaeftsvorfall::Zwei)
        && let Some(reason) = tranche_review(anfrage)
    {
        return (
            NbEntscheidung::Escalate {
                reason: reason.to_owned(),
            },
            mako_pruefung::nb::baum::vorpruefung(anfrage.sparte),
        );
    }
    let vorpruefung = mako_pruefung::evaluate(
        anfrage,
        versorgung,
        grid,
        partner_known,
        received_at,
        config,
    );
    if vorpruefung.is_accept() {
        let baum = mako_pruefung::nb::baum::lieferbeginn(anfrage.sparte);
        if let Some(reason) = tranche_review(anfrage) {
            return (
                NbEntscheidung::Escalate {
                    reason: reason.to_owned(),
                },
                baum,
            );
        }
        (mako_pruefung::evaluate_lieferbeginn(anfrage, None), baum)
    } else {
        (
            vorpruefung,
            mako_pruefung::nb::baum::vorpruefung(anfrage.sparte),
        )
    }
}

/// Freeze the dated shares before an LFA can answer. For Geschäftsvorfall 3
/// all assigned shares bound the shares in Direktvermarktung from above
/// (GPKE Teil 2 chapter 2.1.2 step 1, check 4, pp. 19–20).
fn set_inquiry_from_assignments(
    anfrage: &mut AnmeldungAnfrage,
    vs: &mako_markt::repository::VersorgungsStatusRecord,
) {
    use mako_pruefung::Abmeldeanfrage;
    use mako_pruefung::nb::types::Geschaeftsvorfall;
    let active = || vs.aktive_am(anfrage.process_date);
    let within_capacity = anfrage.erzeugung.as_mut().is_some_and(|erz| {
        erz.tranchen_prozent = active().map(|z| (z.lf_mp_id.clone(), z.prozent)).collect();
        if erz.geschaeftsvorfall == Geschaeftsvorfall::Zwei {
            erz.gewuenschter_prozentsatz = vs
                .named_tranche_on(&anfrage.malo_id, anfrage.process_date)
                .map(|z| z.prozent);
        }
        if erz.geschaeftsvorfall != Geschaeftsvorfall::Drei {
            return false;
        }
        let valid = |share: &Decimal| *share > Decimal::ZERO && *share <= Decimal::ONE_HUNDRED;
        erz.gewuenschter_prozentsatz
            .filter(valid)
            .and_then(|requested| {
                active().try_fold(requested, |total, z| {
                    if valid(&z.prozent) {
                        total.checked_add(z.prozent)
                    } else {
                        None
                    }
                })
            })
            .is_some_and(|total| total <= Decimal::ONE_HUNDRED)
    });
    let lfa_mp_ids: Vec<_> = active().map(|z| z.lf_mp_id.clone()).collect();
    anfrage.abmeldeanfrage = if within_capacity || lfa_mp_ids.is_empty() {
        Abmeldeanfrage::NichtErforderlich
    } else {
        Abmeldeanfrage::Erforderlich { lfa_mp_ids }
    };
}

/// The operator resolves a missing share or an inquiry whose answer cannot identify one Tranche.
fn tranche_review(anfrage: &AnmeldungAnfrage) -> Option<&'static str> {
    use mako_pruefung::nb::types::Geschaeftsvorfall;
    if let mako_pruefung::Abmeldeanfrage::Erforderlich { lfa_mp_ids } = &anfrage.abmeldeanfrage
        && lfa_mp_ids.len() != 1
        && anfrage
            .erzeugung
            .as_ref()
            .is_none_or(|e| e.geschaeftsvorfall == Geschaeftsvorfall::Eins)
    {
        return Some(
            "supplier_assignment_ambiguous: Identify the incumbent on the requested assignment date before sending the inquiry.",
        );
    }
    let erz = anfrage.erzeugung.as_ref()?;
    match erz.geschaeftsvorfall {
        Geschaeftsvorfall::Zwei if erz.gewuenschter_prozentsatz.is_none() => Some(
            "tranche_assignment_unresolved: Resolve the existing Tranche and its share at the requested Zuordnungsbeginn.",
        ),
        Geschaeftsvorfall::Drei
            if erz
                .gewuenschter_prozentsatz
                .is_none_or(|p| p <= Decimal::ZERO || p > Decimal::ONE_HUNDRED) =>
        {
            Some(
                "tranche_percentage_unresolved: Resolve the Tranchengröße of the Anmeldung before contacting the incumbent suppliers.",
            )
        }
        Geschaeftsvorfall::Drei => {
            let mako_pruefung::Abmeldeanfrage::Erforderlich { lfa_mp_ids } =
                &anfrage.abmeldeanfrage
            else {
                return None;
            };
            let mut seen = std::collections::BTreeSet::new();
            if lfa_mp_ids.iter().any(|lf| !seen.insert(lf)) {
                return Some(
                    "tranche_inquiry_ambiguous: Identify each Tranche held by the same supplier before issuing its Anfrage.",
                );
            }
            // GPKE Teil 2 chapter 2.1.2 step 2, p. 20 requires one Information with every LFA and share.
            (!lfa_mp_ids.is_empty()).then_some("tranche_notice_roster: Review all incumbent suppliers and their shares together before sending the Information.")
        }
        Geschaeftsvorfall::Eins | Geschaeftsvorfall::Zwei => None,
    }
}

/// Map a `mako-pruefung` verdict onto the audit-log columns.
///
/// The Antwortcode is recorded on an **Accept** too: `SG4 STS+E01` is Muss on
/// every Antwortnachricht, so a Bestätigung states `A51` / `A58` / `E15` and the
/// Gleichbehandlung log has to be able to show which one went out.
fn classify(
    result: &NbEntscheidung,
) -> (
    AnmeldungDecision,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    match result {
        NbEntscheidung::Accept(a) => (
            AnmeldungDecision::Accept,
            Some(a.antwortcode.clone()),
            Some(a.tree.clone()),
            Some(a.bedeutung.clone()),
        ),
        NbEntscheidung::Reject(r) => (
            AnmeldungDecision::Reject,
            Some(r.antwort.antwortcode.clone()),
            Some(r.antwort.tree.clone()),
            Some(r.detail.clone()),
        ),
        // An owed Abmeldeanfrage is not a decision yet, and it is not an
        // operator case either — but the audit log has one column for „no
        // answer went out", and this is one. The detail says which.
        NbEntscheidung::AnfrageErforderlich { lfa_mp_ids, .. } => (
            AnmeldungDecision::Escalate,
            None,
            None,
            Some(format!(
                "waiting on the Anfrage zur Beendigung der Zuordnung to {lfa_mp_ids:?} \
                 (GPKE Teil 2 Kap. 2.1.2 Nr. 3); {frist}; silence counts as Zustimmung",
                frist = mako_fristen::antwort::antwort_obligation(55_010).map_or_else(
                    || "no answer Frist is catalogued for 55010".to_owned(),
                    |o| format!("the {} answers {}", o.answered_by, o.frist.beschreibung()),
                ),
            )),
        ),
        NbEntscheidung::Escalate { reason } => (
            AnmeldungDecision::Escalate,
            None,
            None,
            Some(reason.clone()),
        ),
    }
}

/// The Prüfschritt a refusal stopped at, for the decision log.
fn pruefschritt(result: &NbEntscheidung) -> Option<i32> {
    match result {
        NbEntscheidung::Reject(r) => Some(i32::from(r.pruefschritt)),
        _ => None,
    }
}

/// Post the answer command for `pid` to `makod`, carrying the resolved
/// Antwortcode.
///
/// **The code is the payload.** The AHB marks `SG4 STS+E01` Muss on every
/// Antwortnachricht and restricts the code to the named EBD's cluster, so an
/// answer dispatched as a bare `accepted: bool` renders a UTILMD with no
/// Ablehnungsgrund at all — well-formed EDIFACT that says nothing. `makod`
/// re-resolves `antwort_code` against `antwort_codeliste` and derives the response PID
/// from the published Cluster, so the two cannot disagree.
///
/// The Gas Codelisten are not named in `STS` DE 1131, so a Gas answer sends
/// `zustimmung` alongside the code instead of an EBD id.
async fn dispatch(
    makod: &MakodClient,
    marktd: &mako_markt::marktd_client::MarktdClient,
    meta: &AnmeldungMeta,
    result: &NbEntscheidung,
    dritter: Option<&DritterMarktbeteiligter>,
    lfa_lieferende: Option<time::Date>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let AnmeldungMeta {
        pid, process_id, ..
    } = *meta;
    let cmd = answer_command(marktd, meta, result, dritter, lfa_lieferende).await?;
    let verb = if cmd.command == answer_commands(pid).0 {
        "accept"
    } else {
        "reject"
    };
    makod
        .post_command(&format!("processd-nb-{verb}-{process_id}"), &cmd)
        .await
        .inspect_err(|e| warn!(%e, %process_id, "processd NB: dispatch failed"))?;
    Ok(())
}

/// The facts a Gas Ablehnung Anmeldung 44003 states beside `code` (UTILMD AHB
/// Gas 1.2 Kap. 5.6, S. 45–47, 65): the nachfolgende Netzbetreiber beside
/// `A04`, the LFA and its own code beside `Z35`, and beside `ZC5` the
/// Lieferbeginn of the Anmeldung in Bearbeitung with the day Anmeldungen are
/// taken again.
///
/// That day is the one after the Antwortfrist of the Anmeldung in Bearbeitung
/// ends — „ab
/// welchem Zeitpunkt der NB nach den vorgegebenen Fristläufen des Use-Cases
/// „Lieferbeginn" spätestens wieder Anmeldungen für diese MaLo entgegennimmt"
/// (AWH GeLi Gas 1.2 Kap. 2.2.1 Nr. 1.3, S. 26). Where its receipt is not on
/// record the Frist counts from the receipt of the refused Anmeldung, which
/// arrived no earlier, so the day stated is never too early.
///
/// A fact the records do not hold is an error: the refusal is not dispatched
/// short of it.
fn gas_ablehnungsangaben(
    code: &str,
    meta: &AnmeldungMeta,
    nachfolgender_nb: Option<&str>,
    versorgung: Option<&mako_markt::repository::VersorgungsStatusRecord>,
    dritter: Option<&DritterMarktbeteiligter>,
) -> Result<mako_geli_gas::lieferbeginn::AnmeldungAblehnung, String> {
    use mako_engine::types::MarktpartnerCode;
    use mako_geli_gas::lieferbeginn::AnmeldungAblehnung;
    let malo_id = &meta.malo_id;
    Ok(match code {
        "A04" => AnmeldungAblehnung {
            beteiligter: Some(MarktpartnerCode::new(nachfolgender_nb.ok_or_else(|| {
                format!("A04 names the nachfolgende Netzbetreiber, and MaLo {malo_id} has no grid record")
            })?)),
            ..AnmeldungAblehnung::default()
        },
        "Z35" => {
            let d = dritter.ok_or_else(|| {
                format!("Z35 restates the LFA's refusal, and none is on record for MaLo {malo_id}")
            })?;
            AnmeldungAblehnung {
                lfa_antwortcode: Some(d.antwortcode.clone()),
                beteiligter: Some(MarktpartnerCode::new(d.lfa_mp_id.as_str())),
                ..AnmeldungAblehnung::default()
            }
        }
        "ZC5" => {
            let andere = versorgung
                .and_then(|vs| vs.andere_anmeldung_in_bearbeitung(&meta.lf_mp_id))
                .ok_or_else(|| {
                    format!("ZC5 names the Anmeldung in Bearbeitung, and MaLo {malo_id} has none")
                })?;
            let lieferbeginn = andere.zuordnungsbeginn.ok_or_else(|| {
                format!("the Anmeldung in Bearbeitung for MaLo {malo_id} names no Lieferbeginn")
            })?;
            let frist = mako_fristen::antwort::antwort_deadline(
                44_001,
                andere.received_at.unwrap_or(meta.received_at),
            )
            .ok_or("the Anmeldung 44001 has an Antwortfrist")?;
            AnmeldungAblehnung {
                lieferbeginn_in_bearbeitung: Some(lieferbeginn),
                naechste_bearbeitung: Some(
                    mako_fristen::berlin_date(frist)
                        .next_day()
                        .ok_or("the Antwortfrist ends on a representable day")?,
                ),
                ..AnmeldungAblehnung::default()
            }
        }
        _ => AnmeldungAblehnung::default(),
    })
}

/// The `makod` command a decided answer is dispatched as — the automatic
/// path's, and the one a held Accept is frozen with on the approval queue.
async fn answer_command(
    marktd: &mako_markt::marktd_client::MarktdClient,
    meta: &AnmeldungMeta,
    result: &NbEntscheidung,
    dritter: Option<&DritterMarktbeteiligter>,
    lfa_lieferende: Option<time::Date>,
) -> Result<ForwardCommand, Box<dyn std::error::Error + Send + Sync>> {
    let AnmeldungMeta {
        pid,
        process_id,
        ref malo_id,
        ..
    } = *meta;
    let (accept_cmd, reject_cmd) = answer_commands(pid);
    let (antwort, accept, detail) = match result {
        NbEntscheidung::Accept(a) => (a, true, None),
        NbEntscheidung::Reject(r) => (&r.antwort, false, Some(r.detail.as_str())),
        NbEntscheidung::Escalate { .. } | NbEntscheidung::AnfrageErforderlich { .. } => {
            return Err("an escalated decision has no market answer to dispatch".into());
        }
    };

    let mut payload = serde_json::json!({
        "process_id":   process_id,
        "antwort_code": antwort.antwortcode,
        // The tree the code was resolved against — always present, and what
        // `makod` re-validates on. The Gas Codelisten carry no DE 1131, so
        // `antwort_codeliste` is absent there while `antwort_tree` is not.
        "antwort_tree": antwort.tree,
        "zustimmung":   accept,
    });
    if let Some(ebd) = &antwort.ebd {
        payload["antwort_codeliste"] = serde_json::json!(ebd);
    }
    if let Some(detail) = detail {
        // `FTX+ACB` — required alongside the catch-all codes, useful on all of
        // them.
        payload["bemerkung"] = serde_json::json!(detail);
    }
    // `SG4 STS+Z35` — Muss alongside `A50` / `A57` (UTILMD AHB Strom Bedingungen
    // `[356]` / `[84]`). `makod` refuses to render the Ablehnung without it, so
    // omitting it here is a dispatch failure and not a silently thinner message.
    if pid == 44_001 && !accept {
        let code = antwort.antwortcode.as_str();
        let nachfolger = match code {
            "A04" => marktd.get_malo_grid(malo_id).await?.map(|g| g.nb_mp_id),
            _ => None,
        };
        let versorgung = match code {
            "ZC5" => marktd.get_versorgung(malo_id).await?,
            _ => None,
        };
        let angaben = gas_ablehnungsangaben(
            code,
            meta,
            nachfolger.as_deref(),
            versorgung.as_ref(),
            dritter,
        )?;
        if let serde_json::Value::Object(angaben) = serde_json::to_value(angaben)? {
            for (key, value) in angaben {
                payload[key] = value;
            }
        }
    } else if let Some(d) = dritter {
        payload["dritter_antwortcode"] = serde_json::json!(d.antwortcode);
        if let Some(referenz) = &d.referenz_lokation {
            payload["dritter_referenz_lokation"] = serde_json::json!(referenz);
            payload["dritter_objekt"] = serde_json::json!(d.objekt);
        }
    }
    // **Fall b** — the LFA released the Marktlokation before the Zuordnungsbeginn
    // this answer confirms. Not a segment of the 55002: it rides the completion
    // payload so `marktd` can see the days between the two dates, which no
    // supplier covers and § 38 Abs. 1 EnWG attaches to. `YYYYMMDD`, the format
    // every date on this payload uses.
    if accept && let Some(ende) = lfa_lieferende {
        payload["lfa_lieferende"] = serde_json::json!(civil_date(ende));
    }

    if accept && matches!(pid, 55_001 | 55_077) {
        use mako_markt::commands::AntwortMesslokation;
        let parent = &meta.stammdaten_malo;
        let sd = marktd
            .get_utilmd_stammdaten(parent, meta.date)
            .await?
            .filter(|sd| sd.malo_id == *parent && sd.stichtag == meta.date)
            .ok_or_else(|| format!("missing Stammdaten for {parent} on {}", meta.date))?;
        let melos: Vec<_> = sd
            .messlokationen
            .iter()
            .map(AntwortMesslokation::from_dated_assignment)
            .collect::<Result<_, _>>()?;
        if let Some(first) = melos.first() {
            if melos.iter().any(|m| m.msb != first.msb) {
                return Err(format!(
                    "the Messlokationen of {parent} have different MSBs on {}",
                    meta.date
                )
                .into());
            }
            payload["malo_msb"] = serde_json::json!(first.msb);
            payload["messlokationen"] = serde_json::json!(melos);
        }
    }

    Ok(ForwardCommand {
        marktrolle: Some(nb_marktrolle(sparte_of(pid)).to_owned()),
        command: if accept { accept_cmd } else { reject_cmd }.to_owned(),
        malo_id: Some(malo_id.to_owned()),
        melo_id: None,
        payload,
    })
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Payload parsing: "not mine" vs "mine but unusable" ───────────────────

    fn initiated(pid: u64, process_date: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "de.mako.engine.process.initiated",
            "makopid": pid,
            "subject": "f0d3004b-34bf-4a95-a981-80891bb9bbdf",
            "data": {
                "pid": pid,
                "malo_id": "51238696781",
                "new_supplier": "4012345000023",
                "grid_operator": "9900357000004",
                "process_date": process_date,
            }
        })
    }

    /// A complete Anmeldung parses.
    #[test]
    fn a_complete_anmeldung_parses() {
        assert!(AnmeldungPayload::parse(&initiated(55_001, "20261001")).is_some());
    }

    /// The Anmeldung's Bilanzkreis reaches the walk; the Zuordnungsermächtigungen
    /// do not come from the message — `evaluate_and_decide` reads them from
    /// marktd, and until it has, `E_0622` Prüfschritt 60 has nothing to pass on.
    #[test]
    fn the_bilanzkreis_reaches_the_walk_and_the_ermaechtigungen_do_not() {
        let mut event = initiated(55_001, "20261001");
        event["data"]["bilanzkreis"] = serde_json::json!("11XBK-LF-------9");
        let anfrage = AnmeldungPayload::parse(&event)
            .expect("parses")
            .into_anfrage();
        assert_eq!(anfrage.bilanzkreis.as_deref(), Some("11XBK-LF-------9"));
        assert!(anfrage.zuordnungsermaechtigungen.is_none());
    }

    /// An Anmeldung whose Lieferbeginn is missing does not parse — and must
    /// still be recognisable as *ours*, so the drop is logged rather than
    /// mistaken for an event addressed elsewhere.
    #[test]
    fn an_anmeldung_missing_its_lieferbeginn_is_still_recognised_as_ours() {
        let event = initiated(55_001, "");
        assert!(
            AnmeldungPayload::parse(&event).is_none(),
            "an unparseable Lieferbeginn cannot yield a decision payload"
        );
        assert!(
            AnmeldungPayload::is_anmeldung_pid(&event),
            "…but the PID is one this module answers, so the drop must be logged"
        );
    }

    /// An event for another module is not ours, and stays silent.
    #[test]
    fn another_modules_pid_is_not_ours() {
        assert!(!AnmeldungPayload::is_anmeldung_pid(&initiated(
            55_007, "20261001"
        )));
    }

    // ── The two-phase Anmeldung (SD Lieferbeginn Nr. 1 Prüfschritt 4) ────────

    use mako_pruefung::nb::types::Marktlokationsart;
    use mako_pruefung::{Abmeldeanfrage, LfaAntwort};

    fn anmeldung(art: Marktlokationsart) -> AnmeldungAnfrage {
        AnmeldungAnfrage {
            pid: 55_001,
            process_id: Uuid::nil(),
            malo_id: "51238696781".to_owned(),
            new_supplier_gln: "9900555000005".to_owned(),
            grid_operator_gln: "9900357000004".to_owned(),
            bilanzierungsgebiet: None,
            process_date: time::Date::from_calendar_date(2026, time::Month::November, 1)
                .expect("valid date"),
            sparte: Sparte::Strom,
            messtyp: mako_pruefung::Messtyp::Slp,
            transaktionsgrund: Some("E03".to_owned()),
            marktlokationsart: art,
            erzeugung: None,
            abmeldeanfrage: Abmeldeanfrage::NichtErforderlich,
            ruhend: mako_pruefung::RuhendeAnmeldung::default(),
            bilanzkreis: Some("11XBK-LF-------9".to_owned()),
            zuordnungsermaechtigungen: Some(vec![mako_pruefung::ZuordnungsermaechtigungRecord {
                bkv_mp_id: "9900000000019".to_owned(),
                lf_mp_id: "9900555000005".to_owned(),
                bilanzkreis: "11XBK-LF-------9".to_owned(),
                bilanzierungsgebiet: "11YB-TENNET----U".to_owned(),
                zeitreihentyp: "SLS".to_owned(),
                valid_from: time::Date::from_calendar_date(2020, time::Month::January, 1)
                    .expect("valid date"),
                valid_to: None,
                deaktivierung_nachrichtendatum: None,
            }]),
        }
    }

    // ── The Vorlauf is judged on the receipt day (GPKE Teil 1 Kap. 7) ───────

    /// A Marktlokation unsupplied since its last Lieferende — in operation, so
    /// `E_0622` Prüfschritt 50 (Neuanlage?) answers „nein".
    fn unbeliefert() -> mako_markt::repository::VersorgungsStatusRecord {
        mako_markt::repository::VersorgungsStatusRecord {
            unmeasured_applications: vec![],
            malo_id: "51238696781".parse().expect("valid MaLo"),
            lieferstatus: mako_markt::repository::LieferStatus::Unbeliefert,
            zuordnungen: Vec::new(),
            lieferende: Some(
                time::Date::from_calendar_date(2026, time::Month::June, 30).expect("valid date"),
            ),
            msb_mp_id: None,
            nb_mp_id: "9900357000004".to_owned(),
            eog_seit: None,
            last_process_id: None,
            updated_at: OffsetDateTime::now_utc(),
            tenant: "9900357000004".to_owned(),
            version: 1,
        }
    }

    /// A 55001 received Wednesday 23:40 Europe/Berlin for a Zuordnungsbeginn on
    /// Friday has Thursday as a full Werktag between ÜT and Zuordnungsbeginn,
    /// and is on time. processd evaluating it at 00:30 on Thursday must still
    /// judge it on Wednesday: counted from Thursday there is no Werktag left,
    /// and the Anmeldung would be refused `A07` for a Vorlauf it kept.
    #[test]
    fn the_vorlauf_is_judged_on_the_receipt_day_not_the_evaluation_day() {
        use time::macros::datetime;
        let mut a = anmeldung(Marktlokationsart::Verbrauchend);
        a.process_date =
            time::Date::from_calendar_date(2026, time::Month::July, 10).expect("valid date");
        let grid = mako_pruefung::MaloGridRecord {
            malo_id: a.malo_id.clone(),
            nb_mp_id: a.grid_operator_gln.clone(),
            bilanzierungsgebiet: Some("11YB-TENNET----U".to_owned()),
            netzgebiet: None,
        };
        let vs = unbeliefert();
        let cfg = mako_pruefung::NetzCheckConfig::default();
        // Wed 2026-07-08 23:40 CEST.
        let received_at = datetime!(2026-07-08 21:40 UTC);
        let out = decide_anmeldung(&a, Some(&vs), Some(&grid), true, received_at, &cfg);
        assert!(out.is_accept(), "on time at receipt: {out:?}");

        // The same Anmeldung judged at the evaluation instant, Thu 00:30 CEST,
        // is the refusal the receipt anchor prevents.
        let evaluated_at = datetime!(2026-07-08 22:30 UTC);
        let late = decide_anmeldung(&a, Some(&vs), Some(&grid), true, evaluated_at, &cfg);
        assert!(
            !late.is_accept(),
            "the scenario must turn on the anchor, or it proves nothing: {late:?}"
        );
    }

    /// The branch the whole two-phase design turns on. An **unassigned**
    /// Marktlokation is confirmed in one pass — Prüfschritt 4 sends the NB
    /// straight to Prozessschritt 5.
    #[test]
    fn an_unassigned_marktlokation_still_answers_in_one_pass() {
        let a = anmeldung(Marktlokationsart::Verbrauchend);
        let out = mako_pruefung::evaluate_lieferbeginn(&a, None);
        assert!(out.is_accept(), "{out:?}");
        assert!(!out.needs_abmeldeanfrage());
    }

    /// An **assigned** one cannot be: the NB owes the incumbent an Anfrage
    /// first, and answering the LFN before it is the defect this closes.
    #[test]
    fn an_assigned_marktlokation_waits_for_the_lfa() {
        let mut a = anmeldung(Marktlokationsart::Verbrauchend);
        a.abmeldeanfrage = Abmeldeanfrage::Erforderlich {
            lfa_mp_ids: vec!["9900111000002".to_owned()],
        };
        let out = mako_pruefung::evaluate_lieferbeginn(&a, None);
        assert!(out.needs_abmeldeanfrage(), "{out:?}");
        // …and the audit log records *why* nothing went out, without claiming
        // an operator has to act.
        let (decision, code, ebd, detail) = classify(&out);
        assert_eq!(decision, AnmeldungDecision::Escalate);
        assert!(code.is_none(), "no answer reached the wire");
        assert!(ebd.is_none(), "no tree published a code either");
        assert!(
            detail.as_deref().is_some_and(|d| d.contains("09:00")),
            "{detail:?}"
        );
    }

    /// Phase two, silence: „Verstreicht die Frist … gilt dies als Bestätigung
    /// nach Fall a)". The window closing **confirms** the Anmeldung.
    #[test]
    fn a_lapsed_lfa_window_confirms_the_anmeldung() {
        let mut a = anmeldung(Marktlokationsart::Verbrauchend);
        a.abmeldeanfrage = Abmeldeanfrage::Gestellt { antwort: None };
        let out = mako_pruefung::evaluate_lieferbeginn(&a, None);
        assert_eq!(out.antwortcode(), Some("A51"));
        assert_eq!(
            pruefschritt(&out),
            None,
            "an acceptance stops at no Prüfschritt"
        );
    }

    /// Phase two, refusal: the outcome the NB could not reach at all before it
    /// sent an Anfrage.
    #[test]
    fn a_refusing_lfa_refuses_the_anmeldung() {
        let mut a = anmeldung(Marktlokationsart::Verbrauchend);
        a.abmeldeanfrage = Abmeldeanfrage::Gestellt {
            antwort: Some(LfaAntwort::Widerspruch {
                code: "A35".to_owned(),
                grund: Some("Vertragsbindung".to_owned()),
            }),
        };
        let out = mako_pruefung::evaluate_lieferbeginn(&a, None);
        assert_eq!(out.antwortcode(), Some("A50"));
        assert!(out.is_reject());
        // …and the answer is dispatchable, unlike an escalation.
        let (decision, code, ebd, _) = classify(&out);
        assert_eq!(decision, AnmeldungDecision::Reject);
        assert_eq!(code.as_deref(), Some("A50"));
        // `A50` is published by `E_0623` and by nothing else. The audit row has
        // to carry the tree or the code cannot be read back: `A02` alone means
        // three unrelated things across `E_0607`, `E_0622` and `E_0609`.
        assert_eq!(ebd.as_deref(), Some("E_0623"));
        // The refusal keeps where in the tree it stopped.
        assert!(
            pruefschritt(&out).is_some_and(|p| p > 0),
            "a Reject names its Prüfschritt"
        );
    }

    /// Every decision that publishes a code names the tree it came from:
    /// `A02` with no tree is not a finding an auditor holding the published
    /// EBDs can locate.
    #[test]
    fn a_published_code_always_names_its_tree() {
        // `E_0623` Zustimmung (silence from the LFA), `E_0623` Ablehnung, and
        // the `E_0607` Abmeldung tree — three different trees, one shape.
        let mut zustimmung = anmeldung(Marktlokationsart::Verbrauchend);
        zustimmung.abmeldeanfrage = Abmeldeanfrage::Gestellt { antwort: None };
        let ablehnung = {
            let mut a = anmeldung(Marktlokationsart::Verbrauchend);
            a.abmeldeanfrage = Abmeldeanfrage::Gestellt {
                antwort: Some(LfaAntwort::Widerspruch {
                    code: "A35".to_owned(),
                    grund: None,
                }),
            };
            a
        };
        for anfrage in [zustimmung, ablehnung] {
            let out = mako_pruefung::evaluate_lieferbeginn(&anfrage, None);
            let (_, code, ebd, _) = classify(&out);
            assert!(code.is_some(), "{out:?}");
            assert_eq!(
                ebd.as_deref(),
                Some("E_0623"),
                "a published code must carry its tree: {out:?}"
            );
        }
    }

    /// `SG12 NAD+Z09` is Muss on the 55010 for a verbrauchende Marktlokation
    /// (Bedingung `[279]`), and the only source for it is the LFN's own
    /// Anmeldung (`[572]`) — so it has to survive the CloudEvent hop.
    #[test]
    fn the_anmeldung_payload_carries_the_kundenname() {
        let event = serde_json::json!({
            "makopid": 55001,
            "subject": "550e8400-e29b-41d4-a716-446655440000",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900555000005",
                "grid_operator": "9900000000001",
                "process_date": "20261001",
                "kunde_name": "Mustermann",
                "kunde_namensformat": "Z01"
            }
        });
        let payload = AnmeldungPayload::parse(&event).expect("should parse");
        assert_eq!(payload.kunde_name.as_deref(), Some("Mustermann"));
        assert_eq!(payload.kunde_namensformat.as_deref(), Some("Z01"));
    }

    /// A Gas Anmeldung on an assigned Marktlokation sends the GNB's
    /// Abmeldungsanfrage 44010 (GeLi Gas 3.0 Kap. 3.2.3, S. 9) — never the
    /// Strom 55010, and never the operator queue in its place.
    #[test]
    fn a_gas_anmeldung_sends_the_44010_and_never_a_55010() {
        assert_eq!(
            super::abmeldeanfrage_command(Sparte::Strom),
            mako_markt::commands::GPKE_BEENDIGUNG_ZUORDNUNG_ANFRAGEN
        );
        assert_eq!(
            super::abmeldeanfrage_command(Sparte::Gas),
            mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_ANFRAGEN
        );
        assert!(
            mako_markt::commands::DISPATCHED_BY_SERVICES
                .contains(&mako_markt::commands::GELI_BEENDIGUNG_ZUORDNUNG_ANFRAGEN),
            "geli.beendigung-zuordnung.anfragen must be in the command catalogue"
        );
    }

    /// The command the NB sends is registered and permitted to the NB role —
    /// a literal here is how a dead command reaches the dispatcher.
    #[test]
    fn the_abmeldeanfrage_command_is_catalogued() {
        assert!(
            mako_markt::commands::DISPATCHED_BY_SERVICES
                .contains(&mako_markt::commands::GPKE_BEENDIGUNG_ZUORDNUNG_ANFRAGEN),
            "gpke.beendigung-zuordnung.anfragen must be in the command catalogue"
        );
    }

    // ── Meldepflichten ────────────────────────────────────────────────────────

    fn date(y: i32, m: time::Month, d: u8) -> time::Date {
        time::Date::from_calendar_date(y, m, d).expect("valid date")
    }

    fn meldung(sparte: Sparte, altlieferant: Option<&str>) -> MeldepflichtContext {
        MeldepflichtContext {
            parent_malo: None,
            sparte,
            lfn_mp_id: "9900555000005".to_owned(),
            zuordnungsbeginn: time::Date::from_calendar_date(2026, time::Month::October, 1)
                .expect("valid date"),
            vorgangsnummer: Some("VG-4711".to_owned()),
            tranche: false,
            altlieferant: altlieferant.map(ToOwned::to_owned),
        }
    }

    /// A Gas Meldung must assert `GNB`. `makod` checks the asserted Marktrolle
    /// against the deployment's licensed roles, so asserting `NB` on a Gas
    /// command is refused in a Gas-only deployment — and accepted in a
    /// dual-Sparte one, where it would then be sent by the wrong party.
    #[test]
    fn each_sparte_asserts_its_own_marktrolle_and_commands() {
        let strom = meldung(Sparte::Strom, Some("9900111000002"));
        assert_eq!(nb_marktrolle(strom.sparte), "NB");
        assert_eq!(
            strom.information_command(),
            mako_markt::commands::GPKE_ZUORDNUNG_INFORMIEREN
        );

        let gas = meldung(Sparte::Gas, Some("9870111000002"));
        assert_eq!(nb_marktrolle(gas.sparte), "GNB");
        assert_eq!(
            gas.information_command(),
            mako_markt::commands::GELI_ZUORDNUNG_INFORMIEREN
        );
    }

    /// GPKE Teil 2 Kap. 2.1.2 Nr. 1 Prüfschritt 4: an unassigned Marktlokation
    /// goes straight to Prozessschritt 5. Neither Meldung is owed, and sending
    /// one would name an Altlieferant that does not exist.
    #[test]
    fn an_unassigned_marktlokation_owes_no_meldung() {
        let m = meldung(Sparte::Strom, None);
        assert!(m.altlieferant.is_none());
    }

    /// Both notices concern the assignment, including an incumbent that is also the applicant.
    #[test]
    fn the_same_supplier_receives_the_notice_for_its_ending_assignment() {
        let m = MeldepflichtContext {
            altlieferant: Some("9900555000005".to_owned()),
            ..meldung(Sparte::Strom, None)
        };
        assert_eq!(m.altlieferant.as_deref(), Some(m.lfn_mp_id.as_str()));
        let (_, body) = m.beendigung("51238696012", m.zuordnungsbeginn).unwrap();
        assert_eq!(body["empfaenger_mp_id"], m.lfn_mp_id);
    }

    #[test]
    fn gas_fall_b_counts_from_the_reply_to_the_last_assigned_gastag() {
        use time::macros::date;
        let m = meldung(Sparte::Gas, Some("9870111000002"));
        let receipt = date!(2026 - 09 - 07);
        for (boundary, expected) in [
            (date!(2026 - 09 - 16), m.zuordnungsbeginn),
            (date!(2026 - 09 - 17), date!(2026 - 09 - 17)),
        ] {
            assert_eq!(
                m.gas_zuordnungsende(boundary, receipt, Some("E03"), Messtyp::Slp),
                Some(expected)
            );
        }
        assert_eq!(
            m.gas_zuordnungsende(m.zuordnungsbeginn, receipt, None, Messtyp::Slp),
            Some(m.zuordnungsbeginn)
        );
        assert_eq!(
            m.gas_zuordnungsende(
                m.zuordnungsbeginn.next_day().unwrap(),
                receipt,
                Some("E03"),
                Messtyp::Slp
            ),
            None
        );
        // Six weeks from the final assigned Gastag, irrespective of dispatch time.
        let six_weeks = receipt - time::Duration::weeks(6);
        let boundary = six_weeks.next_day().unwrap();
        assert_eq!(
            m.gas_zuordnungsende(boundary, receipt, Some("E01"), Messtyp::Slp),
            None
        );
        assert_eq!(
            m.gas_zuordnungsende(six_weeks, receipt, Some("E01"), Messtyp::Slp),
            Some(m.zuordnungsbeginn)
        );
        assert_eq!(
            m.gas_zuordnungsende(boundary, receipt, Some("E01"), Messtyp::Rlm),
            Some(m.zuordnungsbeginn)
        );
        assert_eq!(
            m.gas_zuordnungsende(boundary, receipt, None, Messtyp::Slp),
            None
        );
        assert_eq!(
            m.gas_zuordnungsende(boundary, receipt, Some("E01"), Messtyp::Unbekannt),
            None
        );
        assert_eq!(
            m.gas_zuordnungsende(m.zuordnungsbeginn, receipt, Some("E03"), Messtyp::Unbekannt),
            Some(m.zuordnungsbeginn)
        );
    }

    /// An unassigned Marktlokation has nothing to end either.
    #[test]
    fn an_unassigned_marktlokation_owes_no_beendigung() {
        let m = meldung(Sparte::Strom, None);
        assert!(m.beendigung("51238696012", m.zuordnungsbeginn).is_none());
    }

    /// The Zuordnungsende the LFA is told about is the Zuordnungsbeginn of the
    /// Anmeldung, and `SG4 DTM+93` takes a civil date.
    #[test]
    fn the_beendigung_names_the_anmeldung_s_zuordnungsbeginn() {
        let m = meldung(Sparte::Strom, Some("9900111000002"));
        let (command, payload) = m
            .beendigung("51238696012", m.zuordnungsbeginn)
            .expect("an LFA holds the MaLo");
        assert_eq!(command, mako_markt::commands::GPKE_ZUORDNUNG_BEENDEN);
        assert_eq!(payload["process_date"], "2026-10-01");
        assert_eq!(payload["empfaenger_mp_id"], "9900111000002");
        assert_eq!(payload["transaktionsgrund"], "ZC8");
    }

    /// **Fall b** — the LFA answered `A34` with an earlier Lieferendedatum, and
    /// that is the Zuordnungsende the Beendigung has to name. Telling it the
    /// Zuordnungsbeginn instead would claim its supply ran days longer than it
    /// did, and the LFA bills from this date.
    #[test]
    fn fall_b_names_the_lfas_own_lieferendedatum() {
        let m = meldung(Sparte::Strom, Some("9900111000002"));
        // Anmeldung received Monday 2026-09-07; the LFA releases 2026-09-21,
        // before the 2026-10-01 Zuordnungsbeginn and well past the 1-WT floor.
        let uet = date(2026, time::Month::September, 7);
        let gemeldet = date(2026, time::Month::September, 21);
        assert_eq!(m.zuordnungsende(Some(gemeldet), uet), Some(gemeldet));
        let (_, payload) = m
            .beendigung(
                "51238696012",
                m.zuordnungsende(Some(gemeldet), uet).unwrap(),
            )
            .expect("an LFA holds the MaLo");
        assert_eq!(payload["process_date"], "2026-09-21");
    }

    /// A date that is not *earlier* than the Zuordnungsbeginn is not Fall b, and
    /// one inside the „mindestens 1 WT nach dem ÜT" floor is not admissible.
    /// Both leave the Zuordnungsbeginn standing rather than being refused —
    /// Nr. 10 states the fallback, so there is nothing to escalate.
    #[test]
    fn an_inadmissible_fall_b_date_leaves_the_zuordnungsbeginn_standing() {
        let m = meldung(Sparte::Strom, Some("9900111000002"));
        let uet = date(2026, time::Month::September, 7);
        for stated in [
            // On the Zuordnungsbeginn — not earlier.
            date(2026, time::Month::October, 1),
            // After it.
            date(2026, time::Month::November, 1),
            // The ÜT itself: inside the 1-Werktag floor.
            uet,
        ] {
            assert_eq!(
                m.zuordnungsende(Some(stated), uet),
                Some(m.zuordnungsbeginn),
                "{stated}"
            );
        }
        // And silence keeps it too.
        assert_eq!(m.zuordnungsende(None, uet), Some(m.zuordnungsbeginn));
        assert_eq!(m.zuordnungsende(Some(uet), time::Date::MAX), None);
    }

    /// Phase two runs hours after phase one, so the facts the Meldung states
    /// travel through the database with the waiting Anmeldung. A context that
    /// does not survive the round trip silently drops the Meldung.
    #[test]
    fn the_meldepflicht_context_survives_the_wait_for_the_lfa() {
        let m = meldung(Sparte::Gas, Some("9870111000002"));
        let stored = serde_json::to_value(&m).expect("serialisable");
        let back: MeldepflichtContext = serde_json::from_value(stored).expect("round-trips");
        assert_eq!(nb_marktrolle(back.sparte), "GNB");
        assert_eq!(back.altlieferant.as_deref(), Some("9870111000002"));
        assert!(
            back.beendigung("9870123456789", back.zuordnungsbeginn)
                .is_none()
        );
    }

    /// `SG6 RFF+TN` is Muss on 55036 / 44036 and comes from the LFN's own
    /// `SG4 IDE+24`, which the CloudEvent has to carry for that to be possible.
    #[test]
    fn the_anmeldung_payload_carries_the_vorgangsnummer() {
        let event = serde_json::json!({
            "makopid": 55001,
            "subject": "550e8400-e29b-41d4-a716-446655440000",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900555000005",
                "grid_operator": "9900000000001",
                "process_date": "20261001",
                "vorgangsnummer": "VG-4711"
            }
        });
        let payload = AnmeldungPayload::parse(&event).expect("should parse");
        assert_eq!(payload.vorgangsnummer.as_deref(), Some("VG-4711"));
    }

    // ── AnmeldungPayload parsing ───────────────────────────────────────────────

    #[test]
    fn parse_strom_lieferbeginn_event() {
        let event = serde_json::json!({
            "makopid": 55001,
            "subject": "550e8400-e29b-41d4-a716-446655440000",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "bilanzierungsgebiet": "11YF-VATTENFALLT",
                "process_date": "20261001",
                "transaktionsgrund": "E01",
                "bilanzierungsmethode": "RLM"
            }
        });
        let payload = AnmeldungPayload::parse(&event).expect("should parse");
        assert_eq!(payload.pid, 55001);
        assert_eq!(payload.malo_id, "51238696012");
        assert_eq!(payload.new_supplier_gln, "9900357000004");
        assert_eq!(payload.grid_operator_gln, "9900000000001");
        assert_eq!(
            payload.bilanzierungsgebiet.as_deref(),
            Some("11YF-VATTENFALLT")
        );
        assert_eq!(payload.transaktionsgrund.as_deref(), Some("E01"));
        // No Transaktionsgrundergänzung → the default verbrauchende branch.
        assert!(payload.transaktionsgrund_ergaenzung.is_none());
        // Messtyp derives from the TM+EM marker in the payload.
        let anfrage = payload.into_anfrage();
        assert_eq!(anfrage.messtyp, mako_pruefung::Messtyp::Rlm);
        assert_eq!(anfrage.transaktionsgrund.as_deref(), Some("E01"));
        assert_eq!(anfrage.marktlokationsart, Marktlokationsart::Verbrauchend);
    }

    #[test]
    fn parse_erzeugende_malo_takes_the_erzeugende_branch() {
        // `STS+7++E01:ZW3` — the Ergänzung is element 3 of DE 9013, a different
        // composite from the Anmeldegrund, and the adapter now surfaces it raw.
        let event = serde_json::json!({
            "makopid": 55001,
            "subject": "550e8400-e29b-41d4-a716-446655440000",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "process_date": "20261001",
                "transaktionsgrund": "E01",
                "transaktionsgrund_ergaenzung": "ZW3"
            }
        });
        let anfrage = AnmeldungPayload::parse(&event)
            .expect("should parse")
            .into_anfrage();
        assert_eq!(anfrage.marktlokationsart, Marktlokationsart::Erzeugend);
        // No `CCI+Z22` on the message → the Veräußerungsform is unknown and
        // `evaluate` escalates rather than picking one of six Vorlauffristen.
        assert!(anfrage.erzeugung.is_none());
    }

    /// With the Veräußerungsform on the wire the engine has what `E_0622`
    /// Prüfschritte 400–440 ask for.
    #[test]
    fn a_veraeusserungsform_reaches_the_engine() {
        let event = serde_json::json!({
            "makopid": 55_077,
            "subject": "550e8400-e29b-41d4-a716-446655440021",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "process_date": "20261101",
                "transaktionsgrund": "E03",
                // 55077 carries the Geschäftsvorfall here, not an object code.
                "transaktionsgrund_ergaenzung": "ZW0",
                "veraeusserungsform": "Z91"
            }
        });
        let anfrage = AnmeldungPayload::parse(&event)
            .expect("parses")
            .into_anfrage();
        let erz = anfrage.erzeugung.expect("Veräußerungsform present");
        assert_eq!(
            erz.angemeldete_veraeusserungsform,
            mako_pruefung::nb::types::Veraeusserungsform::Marktpraemie
        );
        assert_eq!(erz.geschaeftsvorfall, Geschaeftsvorfall::Eins);
        // The *bestehende* form is the NB's own register, not a wire fact.
        assert!(erz.bestehende_veraeusserungsform.is_none());
    }

    #[test]
    fn parse_gas_lieferbeginn_event() {
        let event = serde_json::json!({
            "makopid": 44001,
            "subject": "550e8400-e29b-41d4-a716-446655440001",
            "data": {
                "malo_id": "51238696781",
                "new_supplier": "9800357000004",
                "grid_operator": "9800000000001",
                "process_date": "2026-10-01"
            }
        });
        let payload = AnmeldungPayload::parse(&event).expect("should parse gas event");
        assert_eq!(payload.pid, 44001);
        let anfrage = payload.into_anfrage();
        assert!(matches!(anfrage.sparte, mako_markt::domain::Sparte::Gas));
    }

    #[test]
    fn parse_ignores_unknown_pids() {
        let event = serde_json::json!({
            "makopid": 55008, // E_0624 — LF PID, not NB
            "subject": "550e8400-e29b-41d4-a716-446655440002",
            "data": { "malo_id": "51238696012", "new_supplier": "99x", "grid_operator": "99y", "process_date": "20261001" }
        });
        assert!(AnmeldungPayload::parse(&event).is_none());
    }

    // ── Command name mapping ───────────────────────────────────────────────────
    //
    // Anmeldung and Abmeldung answer through *different* commands. Answering an
    // Abmeldung with `gpke.lieferbeginn.bestaetigen` puts the wrong response PID
    // on the wire, and both names are plausible enough to survive review.

    #[test]
    fn anmeldung_and_abmeldung_take_different_commands() {
        assert_eq!(
            answer_commands(55_001),
            (
                "gpke.lieferbeginn.bestaetigen",
                "gpke.lieferbeginn.ablehnen"
            )
        );
        assert_eq!(
            answer_commands(55_077),
            (
                "gpke.lieferbeginn.bestaetigen",
                "gpke.lieferbeginn.ablehnen"
            ),
            "makod derives 55078/55080 from the inbound PID it spawned with"
        );
        assert_eq!(
            answer_commands(55_004),
            ("gpke.lieferende.bestaetigen", "gpke.lieferende.ablehnen")
        );
        assert_eq!(
            answer_commands(44_001),
            (
                "geli.lieferbeginn.bestaetigen",
                "geli.lieferbeginn.ablehnen"
            )
        );
        assert_eq!(
            answer_commands(44_004),
            ("geli.lieferende.bestaetigen", "geli.lieferende.ablehnen")
        );
    }

    /// Every posted name must be in the shared list `makod`'s registry test
    /// cross-checks — an unregistered name comes back as HTTP 422.
    #[test]
    fn every_answer_command_is_registered() {
        for pid in answered_pids() {
            let (accept, reject) = answer_commands(pid);
            for name in [accept, reject] {
                assert!(
                    mako_markt::commands::DISPATCHED_BY_SERVICES.contains(&name),
                    "{name:?} (PID {pid}) missing from DISPATCHED_BY_SERVICES"
                );
            }
        }
    }

    /// 55016 „Kündigung" is LFN → LFA: parsing it here would make an `nb-only`
    /// binary answer a supplier obligation.
    #[test]
    fn the_kuendigung_is_not_an_nb_anmeldung() {
        assert!(!ANMELDUNG_PIDS.contains(&55_016));
        let event = serde_json::json!({
            "makopid": 55_016,
            "subject": "550e8400-e29b-41d4-a716-446655440009",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "process_date": "20261001"
            }
        });
        assert!(AnmeldungPayload::parse(&event).is_none());
        assert!(AbmeldungPayload::parse(&event).is_none());
    }

    // ── Abmeldung ─────────────────────────────────────────────────────────────

    #[test]
    fn parse_strom_abmeldung_event() {
        let event = serde_json::json!({
            "makopid": 55_004,
            "subject": "550e8400-e29b-41d4-a716-446655440010",
            "data": {
                "malo_id": "51238696012",
                "current_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "process_date": "20261101",
                "transaktionsgrund": "E01"
            }
        });
        let p = AbmeldungPayload::parse(&event).expect("parses");
        assert_eq!(p.pid, 55_004);
        assert_eq!(p.lf_mp_id, "9900357000004");
        let a = p.into_anfrage();
        assert!(matches!(a.sparte, Sparte::Strom));
        assert_eq!(a.messtyp, Messtyp::Unbekannt);
    }

    #[test]
    fn a_metering_class_requires_a_recognized_marker() {
        assert_eq!(Messtyp::from_bilanzierungsmethode(None), Messtyp::Unbekannt);
        assert_eq!(
            Messtyp::from_bilanzierungsmethode(Some("unexpected")),
            Messtyp::Unbekannt
        );
        assert_eq!(
            Messtyp::from_bilanzierungsmethode(Some("SLP")),
            Messtyp::Slp
        );
        assert_eq!(
            Messtyp::from_bilanzierungsmethode(Some("IMS")),
            Messtyp::Imsys
        );
        assert_eq!(
            Messtyp::from_bilanzierungsmethode(Some("RLM")),
            Messtyp::Rlm
        );
    }

    #[test]
    fn parse_gas_abmeldung_event() {
        let event = serde_json::json!({
            "makopid": 44_004,
            "subject": "550e8400-e29b-41d4-a716-446655440011",
            "data": {
                "malo_id": "51238696012",
                "current_supplier": "9800357000004",
                "grid_operator": "9800000000001",
                "process_date": "2026-11-01",
                "bilanzierungsmethode": "RLM"
            }
        });
        let a = AbmeldungPayload::parse(&event)
            .expect("parses")
            .into_anfrage();
        assert!(matches!(a.sparte, Sparte::Gas));
        assert_eq!(a.messtyp, Messtyp::Rlm);
    }

    /// An Anmeldung PID must not parse as an Abmeldung and vice versa —
    /// the two pipelines dispatch different market messages.
    #[test]
    fn the_two_payloads_do_not_overlap() {
        for pid in answered_pids() {
            let event = serde_json::json!({
                "makopid": pid,
                "subject": "550e8400-e29b-41d4-a716-446655440012",
                "data": {
                    "malo_id": "51238696012",
                    "new_supplier": "9900357000004",
                    "grid_operator": "9900000000001",
                    "process_date": "20261101"
                }
            });
            let anmeldung = AnmeldungPayload::parse(&event).is_some();
            let abmeldung = AbmeldungPayload::parse(&event).is_some();
            assert!(
                anmeldung ^ abmeldung,
                "PID {pid} parses as {} — exactly one pipeline must claim it",
                if anmeldung { "both" } else { "neither" }
            );
        }
    }

    /// PID 55077 *is* the „Anmeldung erz. MaLo" use case, so the § 10c EEG
    /// Monatserster rule must apply even when the adapter omitted the ZW3 flag.
    #[test]
    fn pid_55077_is_always_an_erzeugende_marktlokation() {
        let event = serde_json::json!({
            "makopid": 55_077,
            "subject": "550e8400-e29b-41d4-a716-446655440013",
            "data": {
                "malo_id": "51238696012",
                "new_supplier": "9900357000004",
                "grid_operator": "9900000000001",
                "process_date": "20261101"
            }
        });
        let a = AnmeldungPayload::parse(&event)
            .expect("parses")
            .into_anfrage();
        assert_eq!(a.marktlokationsart, Marktlokationsart::Erzeugend);
    }

    // ── Misdirection check ─────────────────────────────────────────────────────

    /// The Selbstzahler hold keys on the Wechsel Transaktionsgrund and on
    /// nothing else.
    ///
    /// GPKE Teil 1, Vorbemerkung, carves out only „die Meldungen des Lieferanten
    /// im Rahmen des Lieferantenwechsels". An Einzug (`E01`) or an Einzug in
    /// Neuanlage (`E02`) on a Selbstzahler MaLo stays on the automated path: the
    /// Letztverbraucher is a full LF there. Widening the hold to every
    /// Transaktionsgrund would take an industrial customer's whole MaLo
    /// portfolio off automation.
    #[test]
    fn only_the_wechsel_grund_triggers_the_selbstzahler_hold() {
        assert_eq!(super::WECHSEL, "E03");
        // The other Anmeldung Transaktionsgründe stay on the automated path:
        // E01 Ein-/Auszug, E02 Einzug in Neuanlage, E06 Ersatzbelieferung.
        for other in ["E01", "E02", "E06"] {
            assert_ne!(other, super::WECHSEL);
        }
    }

    /// The incumbent is read at the day *before* the requested Zuordnungsbeginn:
    /// on the Zuordnungsbeginn itself the new contract may already be in force,
    /// and the question is who the Wechsel displaces.
    #[test]
    fn the_incumbent_is_read_the_day_before_the_zuordnungsbeginn() {
        let beginn = time::macros::date!(2026 - 07 - 01);
        assert_eq!(
            beginn.previous_day().unwrap(),
            time::macros::date!(2026 - 06 - 30)
        );
    }

    #[test]
    fn an_affiliated_lieferant_is_named_by_its_own_mp_id_not_the_nb_s() {
        // Each Marktrolle has its own MP-ID (Identifikatoren AWH V1.2 Kap. 2.1),
        // so the affiliate's MP-ID is never one of the NB's: comparing against
        // the NB's own code would never recognise one.
        let cfg = nb_config();
        assert!(
            cfg.identitaet
                .nb
                .iter()
                .all(|nb| !cfg.verbundene_lieferanten.contains(nb))
        );
        assert!(cfg.verbundene_lieferanten.contains("9900357000011"));
        assert!(!cfg.verbundene_lieferanten.contains("9900000000002"));
    }

    // ── Geschäftsvorfall 3: unread facts escalate, they do not default ───────

    fn waiting_record(lfa: &[&str]) -> AbmeldeanfrageRecord {
        AbmeldeanfrageRecord {
            anmeldung_process_id: Uuid::nil(),
            malo_id: "51238696781".to_owned(),
            lfn_mp_id: "9900555000005".to_owned(),
            lfa_mp_ids: lfa.iter().map(|s| (*s).to_owned()).collect(),
            pid: 55_077,
            anfrage: serde_json::json!({}),
            meldung: serde_json::json!({}),
            antworten: serde_json::json!({}),
            received_at: OffsetDateTime::now_utc(),
            tenant: "t".to_owned(),
        }
    }

    fn gv3(
        prozentsatz: Option<rust_decimal::Decimal>,
        dv_pflicht: Option<bool>,
    ) -> AnmeldungAnfrage {
        let mut a = anmeldung(Marktlokationsart::Erzeugend);
        a.erzeugung = Some(mako_pruefung::nb::types::ErzeugungsAnmeldung {
            geschaeftsvorfall: mako_pruefung::nb::types::Geschaeftsvorfall::Drei,
            angemeldete_veraeusserungsform:
                mako_pruefung::nb::types::Veraeusserungsform::Marktpraemie,
            bestehende_veraeusserungsform: None,
            nicht_eeg_kwkg: false,
            ausfallverguetung: false,
            gewuenschter_prozentsatz: prozentsatz,
            tranchen_prozent: [("9900111000006".to_owned(), rust_decimal::Decimal::from(40))]
                .into_iter()
                .collect(),
            direktvermarktungspflichtig: dv_pflicht,
        });
        a
    }

    /// Missing share evidence keeps the Anmeldung out of the automatic decision path.
    #[test]
    fn a_missing_tranchengroesse_escalates_rather_than_claiming_the_whole_malo() {
        let a = gv3(None, Some(false));
        let lage = tranchen_lage(&waiting_record(&["9900111000006"]), &a);
        assert!(lage.is_none(), "an unread Tranchengröße is not 100 %");
        assert!(mako_pruefung::evaluate_lieferbeginn(&a, lage.as_ref()).is_escalate());
    }

    #[test]
    fn a_supplier_answer_requires_one_known_share() {
        let lf = "9900111000006";
        let mut a = gv3(Some(Decimal::from(40)), Some(false));
        assert!(tranchen_lage(&waiting_record(&[lf]), &a).is_some());
        assert!(tranchen_lage(&waiting_record(&[lf, lf]), &a).is_none());
        assert!(tranchen_lage(&waiting_record(&["9900000000001"]), &a).is_none());
        a.abmeldeanfrage = mako_pruefung::Abmeldeanfrage::Erforderlich {
            lfa_mp_ids: vec![lf.into(), lf.into()],
        };
        assert!(tranche_review(&a).is_some());
        a.abmeldeanfrage = mako_pruefung::Abmeldeanfrage::Erforderlich {
            lfa_mp_ids: vec![lf.into(), "9900000000001".into()],
        };
        assert!(
            tranche_review(&a)
                .unwrap()
                .starts_with("tranche_notice_roster:")
        );
        a.abmeldeanfrage = mako_pruefung::Abmeldeanfrage::Erforderlich {
            lfa_mp_ids: vec![lf.into()],
        };
        assert!(
            tranche_review(&a)
                .unwrap()
                .starts_with("tranche_notice_roster:")
        );
        assert!(tranche_review(&gv3(None, Some(false))).is_some());
    }

    #[test]
    fn a_single_supplier_inquiry_requires_one_dated_assignment() {
        let mut request = anmeldung(Marktlokationsart::Verbrauchend);
        let mut supply = unbeliefert();
        for lf in ["9900111000006", "9900000000001"] {
            supply
                .zuordnungen
                .push(mako_markt::repository::LfZuordnung::ganz(
                    lf,
                    mako_markt::repository::ZuordnungsStatus::Aktiv,
                ));
            set_inquiry_from_assignments(&mut request, &supply);
            assert_eq!(
                tranche_review(&request).is_some(),
                supply.zuordnungen.len() > 1
            );
        }
    }

    #[test]
    fn gv3_counts_each_dated_share_before_requesting_release() {
        use mako_markt::repository::{LfZuordnung, ZuordnungsStatus};
        let mut vs = unbeliefert();
        let mut a = gv3(Some(Decimal::from(40)), None);
        let mut held = LfZuordnung::ganz("9900111000006", ZuordnungsStatus::Aktiv);
        held.prozent = Decimal::from(30);
        vs.zuordnungen = vec![held.clone(), held.clone()];
        held.status = ZuordnungsStatus::Angekuendigt;
        vs.zuordnungen.push(held);
        set_inquiry_from_assignments(&mut a, &vs);
        assert!(tranche_review(&a).is_none());
        assert_eq!(
            mako_pruefung::evaluate_lieferbeginn(&a, None).antwortcode(),
            Some("A56")
        );
        vs.zuordnungen[0].prozent += Decimal::new(1, 3);
        set_inquiry_from_assignments(&mut a, &vs);
        assert!(
            tranche_review(&a)
                .unwrap()
                .starts_with("tranche_inquiry_ambiguous:")
        );
        vs.zuordnungen.remove(1);
        vs.zuordnungen[0].prozent = Decimal::ZERO;
        set_inquiry_from_assignments(&mut a, &vs);
        assert!(
            tranche_review(&a)
                .unwrap()
                .starts_with("tranche_notice_roster:")
        );
    }

    /// Prüfschritt 540 reads the NB's EEG-Register. Defaulting it to „nein"
    /// settles the step for every Anmeldung and makes `A55` — the trigger for
    /// „Herstellung einer 100 % LF-Zuordnung" — unreachable.
    #[test]
    fn an_unread_direktvermarktungspflicht_escalates_rather_than_answering_a56() {
        let mut a = gv3(Some(rust_decimal::Decimal::from(40)), None);
        a.abmeldeanfrage = mako_pruefung::Abmeldeanfrage::Gestellt { antwort: None };
        let lage = tranchen_lage(&waiting_record(&["9900111000006"]), &a);
        assert!(lage.is_none(), "an unread §21b answer is not „nein\"");
        assert!(mako_pruefung::evaluate_lieferbeginn(&a, lage.as_ref()).is_escalate());
    }

    /// With both facts read, the arithmetic runs.
    #[test]
    fn both_facts_read_builds_the_tranchen_lage() {
        let a = gv3(Some(rust_decimal::Decimal::from(40)), Some(true));
        let lage = tranchen_lage(&waiting_record(&["9900111000006"]), &a)
            .expect("complete facts build a TranchenLage");
        assert_eq!(
            lage.gewuenschter_prozentsatz,
            rust_decimal::Decimal::from(40)
        );
        assert!(lage.direktvermarktungspflichtig);
        assert_eq!(lage.tranchen.len(), 1);
    }

    // ── SG4 STS+7 DE 9013 element 3 ──────────────────────────────────────────

    /// The element names the Geschäftsvorfall outright on 55077: UTILMD MIG
    /// Strom S2.2 defines `ZW0`/`ZW1`/`ZW2` as Geschäftsvorfall 1/2/3, and the
    /// AHB marks exactly those three on the Anmeldung erzeugende Marktlokation.
    #[test]
    fn the_geschaeftsvorfall_is_read_off_the_wire() {
        use mako_pruefung::nb::types::Geschaeftsvorfall as G;
        for (code, expected) in [("ZW0", G::Eins), ("ZW1", G::Zwei), ("ZW2", G::Drei)] {
            let erz = erzeugung_of(Some(code), Some("Z91"), None)
                .unwrap_or_else(|| panic!("{code} names a Geschäftsvorfall"));
            assert_eq!(erz.geschaeftsvorfall, expected, "{code}");
        }
    }

    /// The same element carries a second, disjoint code space — which *object*
    /// the Vorgang is about. Reading one of those as a Geschäftsvorfall would
    /// answer a question the message did not ask, so it escalates instead.
    #[test]
    fn an_object_code_is_not_a_geschaeftsvorfall() {
        for code in ["ZW3", "ZW4", "ZW5", "ZAP", "ZZB"] {
            assert!(
                erzeugung_of(Some(code), Some("Z91"), None).is_none(),
                "{code} is an object code, not a Geschäftsvorfall"
            );
        }
        assert!(erzeugung_of(None, Some("Z91"), None).is_none());
    }

    /// Geschäftsvorfall 3 reaches the Tranchen-Prüfschritte rather than being
    /// turned away upstream — `E_0623` 500–540 decide it once the Tranchengröße
    /// and the assignment list are read.
    #[test]
    fn geschaeftsvorfall_3_reaches_the_tranchen_pruefschritte() {
        let erz = erzeugung_of(
            Some("ZW2"),
            Some("Z91"),
            Some(rust_decimal::Decimal::from(40)),
        )
        .expect("a Geschäftsvorfall 3");
        assert_eq!(
            erz.geschaeftsvorfall,
            mako_pruefung::nb::types::Geschaeftsvorfall::Drei
        );
        assert_eq!(
            erz.gewuenschter_prozentsatz,
            Some(rust_decimal::Decimal::from(40))
        );
        assert!(erz.direktvermarktungspflichtig.is_none());
    }

    /// 55077 is the Anwendungsfall itself, so the object code never appears on
    /// it and the PID has to decide the Marktlokationsart.
    #[test]
    fn pid_55077_is_erzeugend_whatever_the_ergaenzung_says() {
        for code in [Some("ZW0"), Some("ZW2"), None] {
            assert_eq!(
                marktlokationsart_of(55_077, code),
                Marktlokationsart::Erzeugend,
                "{code:?}"
            );
        }
        assert_eq!(
            marktlokationsart_of(55_001, Some("ZW4")),
            Marktlokationsart::Verbrauchend
        );
        assert_eq!(
            marktlokationsart_of(55_001, Some("ZAP")),
            Marktlokationsart::Ruhend
        );
    }

    /// The Tranchengröße is `SG8` Produkt-Code `9991000002090`, and GPKE Teil 1
    /// Kap. 3.2.1.5 fixes its range: „immer größer 0% und kleiner als 100%".
    /// Both bounds are exclusive — 100 % of a Marktlokation is not a Tranche —
    /// so a value outside them escalates rather than being measured against.
    #[test]
    fn only_a_share_in_range_reaches_the_tranchen_arithmetic() {
        let payload = |wert: serde_json::Value| {
            serde_json::json!({
                "makopid": 55_077,
                "subject": "550e8400-e29b-41d4-a716-446655440031",
                "data": {
                    "malo_id": "51238696012",
                    "new_supplier": "9900357000004",
                    "grid_operator": "9900000000001",
                    "process_date": "20261101",
                    "transaktionsgrund": "E03",
                    "transaktionsgrund_ergaenzung": "ZW2",
                    "veraeusserungsform": "Z91",
                    "tranchengroesse_prozent": wert
                }
            })
        };
        let share = |wert: serde_json::Value| {
            AnmeldungPayload::parse(&payload(wert))
                .expect("parses")
                .into_anfrage()
                .erzeugung
                .expect("Geschäftsvorfall 3")
                .gewuenschter_prozentsatz
        };
        assert_eq!(
            share(serde_json::json!("40")),
            Some(rust_decimal::Decimal::from(40))
        );
        assert_eq!(
            share(serde_json::json!("17,25")),
            Some(Decimal::new(1725, 2))
        );
        assert_eq!(share(serde_json::json!("17.250")), None);
        assert_eq!(
            share(serde_json::json!("99.99")),
            Some(rust_decimal::Decimal::new(9999, 2))
        );
        // 100 % is the whole Marktlokation — Geschäftsvorfall 1, not a Tranche.
        for outside in ["0", "-10", "100", "100.01", "nonsense", ""] {
            assert_eq!(
                share(serde_json::json!(outside)),
                None,
                "{outside} is not a Tranchengröße"
            );
        }
        assert_eq!(share(serde_json::Value::Null), None);
    }

    // ── The tree a queued decision is answered from ──────────────────────────

    fn nb_config() -> NbModuleConfig {
        NbModuleConfig {
            marktd_url: "http://marktd.invalid".into(),
            marktd_api_key: SecretString::from("k"),
            identitaet: crate::config::Identitaet {
                nb: vec!["9900357000004".into(), "9800357000004".into()],
                ..Default::default()
            },
            verbundene_lieferanten: std::iter::once("9900357000011".to_owned()).collect(),
            tenant: "t".into(),
            auto_accept: false,
            gas_bearbeitungsfrist_wt: 3,
        }
    }

    fn gas_meta() -> AnmeldungMeta {
        AnmeldungMeta {
            tranche_review: None,
            stammdaten_malo: "51238696012".into(),
            date: time::macros::date!(2026 - 11 - 01),
            pid: 44_001,
            process_id: Uuid::new_v4(),
            malo_id: "51238696012".into(),
            lf_mp_id: "9800555000005".into(),
            // A Wednesday.
            received_at: time::macros::datetime!(2026-09-30 10:00 UTC),
            baum: None,
        }
    }

    /// A Gas 44003 states what its code asks for (UTILMD AHB Gas 1.2 Kap. 5.6,
    /// S. 45–47, 65), and each set of facts is one the workflow admits: a
    /// refusal short of them is stopped at makod's pre-send gate.
    #[test]
    fn a_gas_ablehnung_states_the_facts_of_its_code() {
        use mako_markt::repository::{LfZuordnung, ZuordnungsStatus};
        let meta = gas_meta();
        let dritter = DritterMarktbeteiligter {
            antwortcode: "Z12".into(),
            referenz_lokation: None,
            objekt: None,
            lfa_mp_id: "9800777000003".into(),
        };
        let mut vs = unbeliefert();
        vs.zuordnungen = vec![LfZuordnung {
            zuordnungsbeginn: Some(time::macros::date!(2026 - 11 - 15)),
            // A Monday: the 4. Werktag after it is Friday 02.10.
            received_at: Some(time::macros::datetime!(2026-09-28 10:00 UTC)),
            ..LfZuordnung::ganz("9800666000004", ZuordnungsStatus::Angekuendigt)
        }];

        let a04 = gas_ablehnungsangaben("A04", &meta, Some("9800888000002"), None, None).unwrap();
        assert_eq!(
            a04.beteiligter.as_ref().map(|m| m.as_str()),
            Some("9800888000002")
        );
        let z35 = gas_ablehnungsangaben("Z35", &meta, None, None, Some(&dritter)).unwrap();
        assert_eq!(z35.lfa_antwortcode.as_deref(), Some("Z12"));
        assert_eq!(
            z35.beteiligter.as_ref().map(|m| m.as_str()),
            Some("9800777000003")
        );
        let zc5 = gas_ablehnungsangaben("ZC5", &meta, None, Some(&vs), None).unwrap();
        assert_eq!(
            zc5.lieferbeginn_in_bearbeitung,
            Some(time::macros::date!(2026 - 11 - 15))
        );
        assert_eq!(
            zc5.naechste_bearbeitung,
            Some(time::macros::date!(2026 - 10 - 03)),
            "the day after the 4. Werktag the Anmeldung in Bearbeitung is answered by"
        );
        for (code, angaben) in [("A04", &a04), ("Z35", &z35), ("ZC5", &zc5)] {
            angaben.pruefe(44_003, code).unwrap();
        }
        let e17 = gas_ablehnungsangaben("E17", &meta, None, None, None).unwrap();
        e17.pruefe(44_003, "E17").unwrap();

        // Without the receipt of the Anmeldung in Bearbeitung the Frist counts
        // from the refused one's, which arrived no earlier.
        vs.zuordnungen[0].received_at = None;
        let zc5 = gas_ablehnungsangaben("ZC5", &meta, None, Some(&vs), None).unwrap();
        assert_eq!(
            zc5.naechste_bearbeitung,
            Some(time::macros::date!(2026 - 10 - 07))
        );

        // A fact the records do not hold refuses the dispatch.
        gas_ablehnungsangaben("A04", &meta, None, None, None).unwrap_err();
        gas_ablehnungsangaben("Z35", &meta, None, None, None).unwrap_err();
        gas_ablehnungsangaben("ZC5", &meta, None, Some(&unbeliefert()), None).unwrap_err();
    }

    #[test]
    fn a_held_gas_application_dispatches_as_the_network_operator() {
        let meta = AnmeldungMeta {
            tranche_review: None,
            stammdaten_malo: "51238696012".into(),
            date: time::macros::date!(2026 - 10 - 01),
            pid: 44_001,
            process_id: Uuid::new_v4(),
            malo_id: "51238696012".into(),
            lf_mp_id: "9900555000005".into(),
            received_at: time::macros::datetime!(2026-09-30 10:00 UTC),
            baum: None,
        };
        let entry = queue_entry(&nb_config(), &meta, "operator review", None, None);
        assert_eq!(entry.marktrolle.as_deref(), Some("GNB"));
    }

    /// An escalation in the Vorprüfung is queued under `E_0622`, and an Accept
    /// held after it under `E_0623` — the tree each walk stopped in, read from
    /// the walk and not from a PID table.
    #[test]
    fn an_enqueued_nb_entry_carries_the_ebd_its_walk_decided_with() {
        let a = anmeldung(Marktlokationsart::Verbrauchend);
        let cfg = mako_pruefung::NetzCheckConfig::default();
        let received_at = time::macros::datetime!(2026-07-08 08:00 UTC);

        // No grid record: the Vorprüfung escalates before any Prüfschritt.
        let (escalated, baum) = decide_anmeldung_im_baum(&a, None, None, true, received_at, &cfg);
        assert!(escalated.is_escalate(), "{escalated:?}");
        assert_eq!(baum, mako_pruefung::codes::EBD_ANMELDUNG_DIREKT_ABLEHNBAR);

        let meta = AnmeldungMeta {
            tranche_review: None,
            stammdaten_malo: "51238696012".into(),
            date: time::macros::date!(2026 - 10 - 01),
            pid: 55_001,
            process_id: Uuid::nil(),
            malo_id: a.malo_id.clone(),
            lf_mp_id: "9900555000005".into(),
            received_at,
            baum: Some(baum),
        };
        let entry = queue_entry(&nb_config(), &meta, "escalated", None, None);
        assert_eq!(entry.ablehnung_ebd.as_deref(), Some("E_0622"));
        assert!(entry.answer_payload.is_none());

        // Through the Vorprüfung, the answer comes out of `E_0623`.
        let mut a = a;
        a.process_date =
            time::Date::from_calendar_date(2026, time::Month::July, 31).expect("valid date");
        let grid = mako_pruefung::MaloGridRecord {
            malo_id: a.malo_id.clone(),
            nb_mp_id: a.grid_operator_gln.clone(),
            bilanzierungsgebiet: Some("11YB-TENNET----U".to_owned()),
            netzgebiet: None,
        };
        let (accepted, baum) = decide_anmeldung_im_baum(
            &a,
            Some(&unbeliefert()),
            Some(&grid),
            true,
            received_at,
            &cfg,
        );
        assert!(accepted.is_accept(), "{accepted:?}");
        assert_eq!(baum, mako_pruefung::codes::EBD_LIEFERBEGINN);
    }
}
