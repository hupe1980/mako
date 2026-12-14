//! The three UTILMD legs that move a Marktlokation into and out of Modell 2.
//!
//! # One shape, three legs
//!
//! Every leg is a request and exactly one answer, and the answer PID is fixed
//! rather than chosen from a Bestätigungs-/Ablehnungs-pair — the agreement
//! lives in `SG4 STS+E01` DE 9013 with the tree named in DE 1131. So one state
//! machine serves all three, and the three `Workflow` impls differ only in the
//! leg they pass to it and the deadline label they answer to:
//!
//! | Workflow | Request | Answer | Tree | Frist | Answered by |
//! |---|---|---|---|---|---|
//! | [`EmobAnmeldungWorkflow`] | 55238 | 55239 | `E_0513` → `E_0510` | 7 WT | NB (VNB) |
//! | [`EmobZuordnungsendeWorkflow`] | 55240 | 55241 | `E_0511` | 3 WT | **LF** |
//! | [`EmobAbmeldungWorkflow`] | 55242 | 55243 | `E_0512` | 3 WT | NB (VNB) |
//!
//! Three workflow names rather than one, because all three run on the **same
//! Marktlokation** and `makod` resolves a process by (business key, workflow
//! name): folding them together would make an Abmeldung resume the Anmeldung's
//! stream, and the 55240 leg — which runs *inside* the Anmeldung's window —
//! would collide with the Anmeldung outright.
//!
//! # The Anmeldung's answer is not this workflow's decision
//!
//! `E_0510` Prüfschritt 1 asks „Ging innerhalb der Antwortfrist eine Ablehnung
//! des Lieferanten ein?" — a fact that lives on the *other* process, the
//! [`EmobZuordnungsendeWorkflow`] the VNB opened against the LF. This crate is
//! transport-layer and does not depend on `mako-pruefung`; the decision is made
//! there (`mako_pruefung::emob`) and arrives here as a resolved
//! [`EmobAntwort`] on [`ModellwechselCommand::SendAntwort`], the same way GPKE
//! resolves its `LfAntwort`.
//!
//! # Fristen
//!
//! The answer windows are [`mako_fristen::antwort`]'s, keyed by trigger PID, so
//! `makod` and `processd` cannot disagree with them. Each leg registers
//! its own window at spawn under the label its `*_WINDOW_LABEL` constant names
//! — a `Deadline` whose label no `on_deadline` arm matches fires into `None`
//! and is lost silently.
//!
//! Unlike the GPKE Beendigung der Zuordnung, **silence is not consent here**.
//! Neither Anlage 6 nor the AWH gives an unanswered Modell-2 leg a default
//! outcome, so an expired window escalates rather than confirming: confirming
//! would move a Marktlokation between Bilanzierungsgebiete on no one's say-so.
//!
//! # Sources
//!
//! - BDEW AWH „Zum Modell 2 …" V1.3 (01.04.2025) Kap. 2.1.2 / 2.2.2
//! - BDEW *Entscheidungsbaum-Diagramme und Codelisten* 4.3 (23.06.2026) Kap. 17
//! - UTILMD AHB Strom 2.2 Kap. 11 — the `BGM`/`DTM`/`LOC`/`RFF` columns below
//! - EDI@Energy Anwendungsübersicht der Prüfidentifikatoren 4.0, Lfd. Nr.
//!   19000 / 19010 / 19020 / 19030 / 19050 / 19060

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    payload::UtilmdPayload,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};
use serde::{Deserialize, Serialize};

// ── Deadline labels ───────────────────────────────────────────────────────────

/// The VNB's 7-Werktage window to answer a 55238 (AWH Kap. 2.1.2 Nr. 4).
pub const ANMELDUNG_WINDOW_LABEL: &str = "emob-anmeldung-antwort";

/// The LF's 3-Werktage window to answer a 55240 (AWH Kap. 2.1.2 Nr. 3).
pub const ZUORDNUNGSENDE_WINDOW_LABEL: &str = "emob-zuordnungsende-antwort";

/// The VNB's 3-Werktage window to answer a 55242 (AWH Kap. 2.2.2 Nr. 2).
pub const ABMELDUNG_WINDOW_LABEL: &str = "emob-abmeldung-antwort";

// ── The answer ────────────────────────────────────────────────────────────────

/// A resolved Modell-2 answer, ready for `SG4 STS+E01`.
///
/// `mako_pruefung::emob` produces it; this crate only carries it to the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmobAntwort {
    /// First receipt of the market reply, used to assess the LF's answer window.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub received_at: Option<time::OffsetDateTime>,
    /// SG8 blocks from the VNB's metering records on a 55239 confirmation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metering_blocks: Vec<mako_engine::payload::StammdatenBlock>,
    /// Digest of the received business message, excluding its transport references.
    pub received_digest: Option<String>,
    /// `SG4 STS+E01` DE 9013 — the Antwortcode (`A01`, `A02`, `A99`).
    pub antwort_code: String,
    /// `SG4 STS+E01` DE 1131 — the tree that produced it.
    ///
    /// Never inferred from the code: `A01` is an Ablehnung in `E_0510` and a
    /// Zustimmung in `E_0511` and `E_0512`, so the pair `(tree, code)` is the
    /// smallest thing that means anything.
    pub codeliste: String,
    /// `true` when the code sits in the Zustimmungs-Cluster **of its own
    /// tree**.
    pub zustimmung: bool,
    /// `SG4 FTX+ACB` — Muss alongside `A99`, whose EBD says „Das identifizierte
    /// Problem ist in der Antwort zu beschreiben".
    pub bemerkung: Option<String>,
    /// `SG5 LOC+Z15` — the Zählpunktbezeichnung of the ZP der NGZ.
    ///
    /// AHB Bedingung `[663]` makes the 55239 carry „die ID der Marktlokation
    /// und die ZPB des ZP der NGZ", so a Bestätigung without it leaves the LPB
    /// unable to receive the Netzgangzeitreihe it just won the right to.
    pub zp_ngz: Option<String>,
}

impl EmobAntwort {
    /// A Zustimmung from a named tree.
    #[must_use]
    pub fn zustimmung(code: impl Into<String>, tree: impl Into<String>) -> Self {
        Self {
            received_at: None,
            metering_blocks: Vec::new(),
            received_digest: None,
            antwort_code: code.into(),
            codeliste: tree.into(),
            zustimmung: true,
            bemerkung: None,
            zp_ngz: None,
        }
    }

    /// An Ablehnung from a named tree.
    #[must_use]
    pub fn ablehnung(code: impl Into<String>, tree: impl Into<String>) -> Self {
        Self {
            received_at: None,
            metering_blocks: Vec::new(),
            received_digest: None,
            antwort_code: code.into(),
            codeliste: tree.into(),
            zustimmung: false,
            bemerkung: None,
            zp_ngz: None,
        }
    }

    /// Attach the `FTX+ACB` Erläuterung.
    #[must_use]
    pub fn mit_bemerkung(mut self, text: impl Into<String>) -> Self {
        self.bemerkung = Some(text.into());
        self
    }

    /// Attach the Zählpunktbezeichnung of the ZP der NGZ.
    #[must_use]
    pub fn mit_zp_ngz(mut self, zp: impl Into<String>) -> Self {
        self.zp_ngz = Some(zp.into());
        self
    }

    /// `true` when `A99` was answered without the text its EBD requires.
    #[must_use]
    pub fn fehlende_bemerkung(&self) -> bool {
        self.antwort_code == "A99" && self.bemerkung.as_ref().is_none_or(|t| t.trim().is_empty())
    }
}

// ── Per-leg wire facts ────────────────────────────────────────────────────────

/// The wire columns one leg's AHB fixes, read from UTILMD AHB Strom 2.2 Kap. 11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegWire {
    /// The request's Prüfidentifikator.
    pub anfrage_pid: u32,
    /// The answer's Prüfidentifikator.
    pub antwort_pid: u32,
    /// `BGM` DE 1001 — `E01` Anmeldungen, `E44` Beendigung der Zuordnung,
    /// `E02` Abmeldungen. Both messages of a leg carry the same code.
    pub bgm: &'static str,
    /// `SG4 DTM` DE 2005 for the process date — `92` on the Anmeldung, `93` on
    /// the two that end something.
    pub dtm: &'static str,
    /// The second `SG4 DTM` — `158` Bilanzierungsbeginn beside `92`, `159`
    /// Bilanzierungsende beside `93`. AHB Bedingung `[317]` makes it carry the
    /// same value as the first, which is why
    /// [`crate::uebergabestelle::Modellwechsel`] holds one date.
    pub dtm_bilanzierung: &'static str,
    /// The renderer payload key that emits [`Self::dtm_bilanzierung`].
    ///
    /// Two named keys rather than a qualifier the caller supplies: a payload
    /// that could say `"bilanzierung_qualifier": "92"` is a payload that can
    /// state a Vertragsbeginn where the AHB wants a Bilanzierungsbeginn.
    pub bilanzierung_key: &'static str,
    /// The deadline label this leg's answer window is registered under.
    pub window_label: &'static str,
}

/// `SG4 DTM` DE 2005 — Datum Vertragsbeginn.
const DTM_VERTRAGSBEGINN: &str = "92";
/// `SG4 DTM` DE 2005 — Datum Vertragsende.
const DTM_VERTRAGSENDE: &str = "93";
/// `SG4 DTM` DE 2005 — Bilanzierungsbeginn.
const DTM_BILANZIERUNGSBEGINN: &str = "158";
/// `SG4 DTM` DE 2005 — Bilanzierungsende.
const DTM_BILANZIERUNGSENDE: &str = "159";

/// 55238 → 55239, „Anmeldung in Modell 2".
pub const ANMELDUNG: LegWire = LegWire {
    anfrage_pid: 55_238,
    antwort_pid: 55_239,
    bgm: "E01",
    dtm: DTM_VERTRAGSBEGINN,
    dtm_bilanzierung: DTM_BILANZIERUNGSBEGINN,
    bilanzierung_key: "bilanzierungsbeginn",
    window_label: ANMELDUNG_WINDOW_LABEL,
};

/// 55240 → 55241, „Beendigung der Zuordnung zur Marktlokation".
pub const ZUORDNUNGSENDE: LegWire = LegWire {
    anfrage_pid: 55_240,
    antwort_pid: 55_241,
    bgm: "E44",
    dtm: DTM_VERTRAGSENDE,
    dtm_bilanzierung: DTM_BILANZIERUNGSENDE,
    bilanzierung_key: "bilanzierungsende",
    window_label: ZUORDNUNGSENDE_WINDOW_LABEL,
};

/// 55242 → 55243, „Abmeldung aus dem Modell 2".
pub const ABMELDUNG: LegWire = LegWire {
    anfrage_pid: 55_242,
    antwort_pid: 55_243,
    bgm: "E02",
    dtm: DTM_VERTRAGSENDE,
    dtm_bilanzierung: DTM_BILANZIERUNGSENDE,
    bilanzierung_key: "bilanzierungsende",
    window_label: ABMELDUNG_WINDOW_LABEL,
};

// ── Domain data ───────────────────────────────────────────────────────────────

/// What one leg of a Modellwechsel is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modellwechseldaten {
    /// LPB balancing area on a sent registration (UTILMD AHB Strom 2.2, p. 807).
    pub balancing_area: Option<mako_mabis::BilanzierungsgebietId>,
    /// NGZ metering point on deregistration (UTILMD AHB Strom 2.2, p. 815).
    pub ngz: Option<mako_mabis::MabisZaehlpunktId>,
    /// The physical Marktlokation, `SG5 LOC+Z16`.
    pub malo: MaLo,
    /// Who sent the request.
    pub sender: MarktpartnerCode,
    /// Who owes the answer.
    pub receiver: MarktpartnerCode,
    /// The Modellwechseltermin, `YYYYMMDD`. Always a Monatserster.
    pub process_date: String,
    /// The request's Prüfidentifikator.
    pub pruefidentifikator: Pruefidentifikator,
    /// The request's `SG4 IDE+24` DE 7402.
    ///
    /// Kept because the answer must echo it in `SG4 RFF+TN`; it is never
    /// reused as the answer's own `IDE+24`, which has to stay globally unique.
    pub vorgangsnummer: String,
    /// Original BGM DE 1004.
    pub document_number: String,
    /// Received message content excluding delivery references.
    pub received_digest: Option<String>,
}

impl Modellwechseldaten {
    fn notification(&self, direction: Richtung, answer: Option<&EmobAntwort>) -> PendingOutbox {
        let (own, partner, context) = match direction {
            Richtung::Eingang => (&self.receiver, &self.sender, "owed"),
            Richtung::Ausgang => (&self.sender, &self.receiver, "expected"),
        };
        let mut data = serde_json::json!({
            "pid": self.pruefidentifikator.as_u32(), "sparte": "STROM", "malo_id": self.malo,
            "own_mp_id": own, "partner_mp_id": partner, "answer_context": context,
            "document_number": self.document_number, "vorgangsnummer": self.vorgangsnummer,
        });
        let kind = if let Some(answer) = answer {
            data["outcome"] = if answer.zustimmung {
                "accepted"
            } else {
                "rejected"
            }
            .into();
            "ProcessCompleted"
        } else {
            "ProcessInitiated"
        };
        PendingOutbox::new(kind, "", data).caused_by(0)
    }
}

/// State of one leg.
///
/// ```text
/// New ─┬─ Gesendet ──── AntwortErhalten                (we asked)
///      └─ Erhalten ──── Beantwortet                    (we were asked)
///                    ↘ FristAbgelaufen (window lapsed, no default outcome)
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum ModellwechselState {
    /// No events yet.
    #[default]
    New,
    /// We sent the request; the counterparty's window is running.
    Gesendet(Box<Modellwechseldaten>),
    /// We received the request; our own window is running.
    Erhalten(Box<Modellwechseldaten>),
    /// Terminal — the answer is out.
    Beantwortet {
        /// What the leg was about.
        data: Box<Modellwechseldaten>,
        /// What we answered.
        antwort: Box<EmobAntwort>,
    },
    /// Terminal — the answer came back.
    AntwortErhalten {
        /// What the leg was about.
        data: Box<Modellwechseldaten>,
        /// What came back.
        antwort: Box<EmobAntwort>,
    },
    /// The window lapsed with the answer still outstanding in `offen`.
    ///
    /// Not a Zustimmung: neither Anlage 6 nor the AWH gives an unanswered
    /// Modell-2 leg a default outcome, so the leg waits — visible to the
    /// operator — and a late answer still closes it.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the leg was waiting in.
        offen: Box<ModellwechselState>,
    },
    /// Terminal — refused before it began.
    Rejected {
        /// The refused original remains addressable on redelivery.
        data: Box<Modellwechseldaten>,
        /// Why.
        grund: String,
    },
}

impl ModellwechselState {
    /// Stable label for the current variant.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Gesendet(_) => "Gesendet",
            Self::Erhalten(_) => "Erhalten",
            Self::Beantwortet { .. } => "Beantwortet",
            Self::AntwortErhalten { .. } => "AntwortErhalten",
            Self::FristAbgelaufen { .. } => "FristAbgelaufen",
            Self::Rejected { .. } => "Rejected",
        }
    }

    /// `true` when nothing more will happen on this process.
    #[must_use]
    pub const fn ist_terminal(&self) -> bool {
        matches!(
            self,
            Self::Beantwortet { .. } | Self::AntwortErhalten { .. } | Self::Rejected { .. }
        )
    }

    /// The leg's data, once it has any.
    #[must_use]
    pub fn daten(&self) -> Option<&Modellwechseldaten> {
        match self {
            Self::Gesendet(d) | Self::Erhalten(d) => Some(d),
            Self::Beantwortet { data, .. }
            | Self::AntwortErhalten { data, .. }
            | Self::Rejected { data, .. } => Some(data),
            Self::FristAbgelaufen { offen, .. } => offen.daten(),
            Self::New => None,
        }
    }

    /// The state the leg is waiting in — itself, unless a window lapsed.
    #[must_use]
    pub fn offen(&self) -> &Self {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.offen(),
            other => other,
        }
    }
}

/// What happened on one leg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ModellwechselEvent {
    /// We put the request on the wire.
    AnfrageGesendet {
        /// What it was about.
        data: Box<Modellwechseldaten>,
    },
    /// The request arrived.
    AnfrageErhalten {
        /// What it is about.
        data: Box<Modellwechseldaten>,
        /// The inbound EDIFACT reference.
        message_ref: MessageRef,
    },
    /// We put the answer on the wire.
    AntwortGesendet {
        /// PID of the answer.
        pid: Pruefidentifikator,
        /// What we answered.
        antwort: Box<EmobAntwort>,
    },
    /// The answer arrived.
    AntwortErhalten {
        /// PID of the answer.
        pid: Pruefidentifikator,
        /// UNH of the first answer.
        message_ref: MessageRef,
        /// What came back.
        antwort: Box<EmobAntwort>,
    },
    /// A further delivery of the identical business message.
    Redelivered {
        /// PID of the received message.
        pid: Pruefidentifikator,
        /// UNH of this delivery.
        message_ref: MessageRef,
    },
    /// The answer window lapsed.
    FristAbgelaufen {
        /// The deadline's label.
        label: String,
    },
    /// The leg was refused before it began.
    Abgewiesen {
        /// Why.
        grund: String,
    },
}

impl EventPayload for ModellwechselEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnfrageGesendet { .. } => "EmobAnfrageGesendet",
            Self::AnfrageErhalten { .. } => "EmobAnfrageErhalten",
            Self::AntwortGesendet { .. } => "EmobAntwortGesendet",
            Self::AntwortErhalten { .. } => "EmobAntwortErhalten",
            Self::FristAbgelaufen { .. } => "EmobFristAbgelaufen",
            Self::Abgewiesen { .. } => "EmobAbgewiesen",
            Self::Redelivered { .. } => "EmobRedelivered",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnfrageGesendet { data } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(data.pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            Self::AnfrageErhalten { data, message_ref } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(data.pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AntwortGesendet { pid, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pid.as_u32()),
                message_ref: None,
            }),
            Self::AntwortErhalten {
                pid, message_ref, ..
            }
            | Self::Redelivered { pid, message_ref } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::FristAbgelaufen { .. } | Self::Abgewiesen { .. } => None,
        }
    }

    /// Both answer variants carry `SG4 STS+E01`: the code and the tree that
    /// produced it.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet { antwort, .. } | Self::AntwortErhalten { antwort, .. } => {
                Some(Antwortcode::new(
                    antwort.antwort_code.clone(),
                    Some(antwort.codeliste.clone()),
                ))
            }
            _ => None,
        }
    }
}

/// Commands for one leg.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum ModellwechselCommand {
    /// Render and queue the request.
    Senden {
        /// What it is about.
        data: Box<Modellwechseldaten>,
    },
    /// The request arrived from the AS4 layer.
    ReceiveAnfrage {
        /// What it is about.
        data: Box<Modellwechseldaten>,
        /// The inbound EDIFACT reference.
        message_ref: MessageRef,
        /// `false` when the AHB layer rejected it.
        validation_passed: bool,
        /// What the AHB layer said.
        validation_errors: Vec<String>,
    },
    /// Render and queue the answer.
    SendAntwort {
        /// The resolved answer, from `mako_pruefung::emob`.
        antwort: Box<EmobAntwort>,
    },
    /// The answer arrived.
    ReceiveAntwort {
        /// UNH of this delivery.
        message_ref: MessageRef,
        /// What came back.
        antwort: Box<EmobAntwort>,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// Which one.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl CommandPayload for ModellwechselCommand {}

// ── Shared behaviour ──────────────────────────────────────────────────────────

fn apply(state: ModellwechselState, event: &ModellwechselEvent) -> ModellwechselState {
    // A lapsed window leaves the process waiting where it was; the next
    // event moves it on from there.
    let state = match (state, event) {
        (state, ModellwechselEvent::Redelivered { .. }) => state,
        (ModellwechselState::FristAbgelaufen { offen, .. }, _) => *offen,
        (other, _) => other,
    };
    match event {
        ModellwechselEvent::Redelivered { .. } => state,
        ModellwechselEvent::AnfrageGesendet { data } => ModellwechselState::Gesendet(data.clone()),
        ModellwechselEvent::AnfrageErhalten { data, .. } => {
            ModellwechselState::Erhalten(data.clone())
        }
        ModellwechselEvent::AntwortGesendet { antwort, .. } => match state {
            ModellwechselState::Erhalten(data) => ModellwechselState::Beantwortet {
                data,
                antwort: antwort.clone(),
            },
            other => other,
        },
        ModellwechselEvent::AntwortErhalten { antwort, .. } => match state {
            ModellwechselState::Gesendet(data) => ModellwechselState::AntwortErhalten {
                data,
                antwort: antwort.clone(),
            },
            other => other,
        },
        ModellwechselEvent::FristAbgelaufen { label } => match state {
            ModellwechselState::Gesendet(_) | ModellwechselState::Erhalten(_) => {
                ModellwechselState::FristAbgelaufen {
                    label: label.clone(),
                    offen: Box::new(state),
                }
            }
            other => other,
        },
        ModellwechselEvent::Abgewiesen { grund } => match state {
            ModellwechselState::Erhalten(data) => ModellwechselState::Rejected {
                data,
                grund: grund.clone(),
            },
            other => other,
        },
    }
}

/// The UTILMD columns both a request and an answer on `leg` carry.
///
/// AHB Bedingung [317]: the Bilanzierungs-date carries the same value as the
/// Vertrags-date. One date in the domain, two segments on the wire.
fn leg_payload(leg: LegWire, data: &Modellwechseldaten, pid: u32) -> UtilmdPayload {
    let mut payload = UtilmdPayload {
        pid,
        malo: Some(data.malo.as_str().to_owned()),
        process_date: Some(data.process_date.clone()),
        document_code: Some(leg.bgm.to_owned()),
        transaktionsgrund: Some("E03".into()),
        dtm_qualifier: Some(leg.dtm.to_owned()),
        ..Default::default()
    };
    if leg.bilanzierung_key == "bilanzierungsbeginn" {
        payload.bilanzierungsbeginn = Some(data.process_date.clone());
    } else {
        payload.bilanzierungsende = Some(data.process_date.clone());
    }
    payload
}

/// The `PendingOutbox` for a request on `leg`.
fn anfrage_outbox(leg: LegWire, data: &Modellwechseldaten) -> PendingOutbox {
    let payload = UtilmdPayload {
        sender: data.sender.as_str().to_owned(),
        receiver: Some(data.receiver.as_str().to_owned()),
        mabis_zaehlpunkt: data.ngz.as_ref().map(ToString::to_string),
        stammdaten: mako_engine::payload::Stammdaten {
            bloecke: data
                .balancing_area
                .as_ref()
                .map(|area| {
                    use mako_engine::payload::{StammdatenBlock, StammdatenSegment};
                    StammdatenBlock {
                        seq: "Z01".into(),
                        zeitraum_id: None,
                        segmente: vec![
                            StammdatenSegment {
                                tag: "RFF".into(),
                                elemente: vec![vec!["Z18".into(), data.malo.as_str().into()]],
                            },
                            StammdatenSegment {
                                tag: "CCI".into(),
                                elemente: vec![vec!["Z20".into()], vec![], vec![area.to_string()]],
                            },
                        ],
                    }
                })
                .into_iter()
                .collect(),
            ..Default::default()
        },
        document_number: Some(data.document_number.clone()),
        vorgangsnummer: Some(data.vorgangsnummer.clone()),
        ..leg_payload(leg, data, leg.anfrage_pid)
    };
    PendingOutbox::typed(data.receiver.as_str(), &payload)
}

/// The `PendingOutbox` for an answer on `leg`.
///
/// The parties swap: the request's receiver is the answer's sender.
fn antwort_outbox(leg: LegWire, data: &Modellwechseldaten, antwort: &EmobAntwort) -> PendingOutbox {
    let mut payload = UtilmdPayload {
        sender: data.receiver.as_str().to_owned(),
        receiver: Some(data.sender.as_str().to_owned()),
        antwort_code: Some(antwort.antwort_code.clone()),
        // DE 1131. The one payload key for it — see the renderer's field table.
        antwort_codeliste: Some(antwort.codeliste.clone()),
        bemerkung: antwort.bemerkung.clone(),
        mabis_zaehlpunkt: antwort.zp_ngz.clone().or_else(|| {
            if antwort.zustimmung {
                data.ngz.as_ref().map(ToString::to_string)
            } else {
                None
            }
        }),
        stammdaten: mako_engine::payload::Stammdaten {
            bloecke: antwort.metering_blocks.clone(),
            ..Default::default()
        },
        referenz_vorgangsnummer: Some(data.vorgangsnummer.clone()),
        ..leg_payload(leg, data, leg.antwort_pid)
    };
    if !antwort.zustimmung {
        // Only a confirmation restates the effective date and locations (AHB Strom 2.2 ch. 11, [56]).
        payload.malo = None;
        payload.mabis_zaehlpunkt = None;
        payload.process_date = None;
        payload.bilanzierungsbeginn = None;
        payload.bilanzierungsende = None;
    }
    PendingOutbox::typed(data.sender.as_str(), &payload)
}

fn receive_request(
    state: &ModellwechselState,
    leg: LegWire,
    data: Box<Modellwechseldaten>,
    message_ref: MessageRef,
    validation_passed: bool,
    validation_errors: &[String],
) -> Result<WorkflowOutput<ModellwechselEvent>, WorkflowError> {
    match state {
        ModellwechselState::New => {}
        ModellwechselState::Erhalten(first)
        | ModellwechselState::Beantwortet { data: first, .. }
        | ModellwechselState::Rejected { data: first, .. }
            if **first == *data =>
        {
            return Ok(vec![ModellwechselEvent::Redelivered {
                pid: data.pruefidentifikator,
                message_ref,
            }]
            .into());
        }
        ModellwechselState::Erhalten(_)
        | ModellwechselState::Beantwortet { .. }
        | ModellwechselState::Rejected { .. } => {
            return Err(WorkflowError::rejected(format!(
                "different content for the same {} request",
                leg.anfrage_pid
            )));
        }
        other => return Err(WorkflowError::invalid_state("New", other.label())),
    }
    if data.pruefidentifikator.as_u32() != leg.anfrage_pid {
        return Err(WorkflowError::rejected(format!(
            "expected the {} Anfrage, got {}",
            leg.anfrage_pid, data.pruefidentifikator
        )));
    }
    if validation_passed {
        let notice = data.notification(Richtung::Eingang, None);
        Ok(WorkflowOutput::with_outbox(
            vec![ModellwechselEvent::AnfrageErhalten { data, message_ref }],
            vec![notice],
        ))
    } else {
        let grund = validation_errors.join("; ");
        Ok(vec![
            ModellwechselEvent::AnfrageErhalten { data, message_ref },
            ModellwechselEvent::Abgewiesen { grund },
        ]
        .into())
    }
}

fn handle(
    state: &ModellwechselState,
    command: ModellwechselCommand,
    leg: LegWire,
) -> Result<WorkflowOutput<ModellwechselEvent>, WorkflowError> {
    // A lapsed window changes nothing about what the process accepts; only
    // the timeout itself asks about the lapse.
    let lapsed = state;
    let state = state.offen();
    match command {
        ModellwechselCommand::Senden { data } => {
            if !matches!(state, ModellwechselState::New) {
                return Err(WorkflowError::invalid_state("New", state.label()));
            }
            let outbox = vec![
                anfrage_outbox(leg, &data).caused_by(0),
                data.notification(Richtung::Ausgang, None),
            ];
            Ok(WorkflowOutput::with_outbox(
                vec![ModellwechselEvent::AnfrageGesendet { data }],
                outbox,
            ))
        }

        ModellwechselCommand::ReceiveAnfrage {
            data,
            message_ref,
            validation_passed,
            validation_errors,
        } => receive_request(
            state,
            leg,
            data,
            message_ref,
            validation_passed,
            &validation_errors,
        ),

        ModellwechselCommand::SendAntwort { antwort } => {
            let ModellwechselState::Erhalten(data) = state else {
                return Err(WorkflowError::invalid_state("Erhalten", state.label()));
            };
            // „Das identifizierte Problem ist in der Antwort zu
            // beschreiben/benennen" — an `A99` with no `FTX+ACB` is an
            // incomplete answer the receiving AHB layer rejects, and the
            // counterparty learns only that it failed.
            if antwort.fehlende_bemerkung() {
                return Err(WorkflowError::rejected(
                    "A99 must carry the FTX+ACB Erläuterung its EBD requires".to_owned(),
                ));
            }
            let outbox = vec![
                antwort_outbox(leg, data, &antwort).caused_by(0),
                data.notification(Richtung::Eingang, Some(&antwort)),
            ];
            Ok(WorkflowOutput::with_outbox(
                vec![ModellwechselEvent::AntwortGesendet {
                    pid: Pruefidentifikator::const_new(leg.antwort_pid),
                    antwort,
                }],
                outbox,
            ))
        }

        ModellwechselCommand::ReceiveAntwort {
            message_ref,
            antwort,
        } => match state {
            ModellwechselState::Gesendet(data) => {
                let notice = data.notification(Richtung::Ausgang, Some(&antwort));
                Ok(WorkflowOutput::with_outbox(
                    vec![ModellwechselEvent::AntwortErhalten {
                        pid: Pruefidentifikator::const_new(leg.antwort_pid),
                        antwort,
                        message_ref,
                    }],
                    vec![notice],
                ))
            }
            // A duplicate answer is not an error; the first one settled it.
            ModellwechselState::AntwortErhalten { antwort: first, .. }
                if first == &antwort
                    || first
                        .received_digest
                        .as_ref()
                        .is_some_and(|digest| Some(digest) == antwort.received_digest.as_ref()) =>
            {
                Ok(vec![ModellwechselEvent::Redelivered {
                    pid: Pruefidentifikator::const_new(leg.antwort_pid),
                    message_ref,
                }]
                .into())
            }
            ModellwechselState::AntwortErhalten { .. } => Err(WorkflowError::rejected(
                "conflicting answer to the same Modell-2 request".to_owned(),
            )),
            other => Err(WorkflowError::invalid_state("Gesendet", other.label())),
        },

        ModellwechselCommand::TimeoutExpired { label, .. } => {
            if !window_open(&label, lapsed, leg) {
                return Ok(vec![].into());
            }
            Ok(vec![ModellwechselEvent::FristAbgelaufen {
                label: label.to_string(),
            }]
            .into())
        }
    }
}

// ── One workflow per leg ──────────────────────────────────────────────────────

/// The shared body of every leg's `on_deadline`, given the label and the
/// leg: fire only while the leg's own window is open.
///
/// The label is tested against **this** leg's window: an `on_deadline` that
/// does not read the label consumes every deadline on the stream, the APERAK
/// 45-minute and CONTRL 6-hour delivery windows included, and a late
/// acknowledgement then fails the business process.
fn timeout_command(
    label: &str,
    deadline: &Deadline,
    state: &ModellwechselState,
    leg: LegWire,
) -> Option<ModellwechselCommand> {
    window_open(label, state, leg).then(|| ModellwechselCommand::TimeoutExpired {
        deadline_id: deadline.deadline_id(),
        label: label.into(),
    })
}

/// The one guard a fired deadline passes: `leg`'s own window is open while its
/// answer is outstanding (`Gesendet`, `Erhalten`). A lapsed window does not
/// lapse twice.
fn window_open(label: &str, state: &ModellwechselState, leg: LegWire) -> bool {
    label == leg.window_label
        && matches!(
            state,
            ModellwechselState::Gesendet(_) | ModellwechselState::Erhalten(_)
        )
}

/// **55238 → 55239** — the LPB asks the VNB to balance a Marktlokation in its
/// Bilanzierungsgebiet.
///
/// The VNB answers within **7 Werktage**, and not before the LF's own window on
/// the [`EmobZuordnungsendeWorkflow`] leg has run: `E_0510` Prüfschritt 1 reads
/// that leg's outcome, which cannot be known before the 6th Werktag. Three is
/// arithmetically impossible, and is the Abmeldung's window (AWH Kap. 2.2.2
/// Nr. 2), not this one's.
pub struct EmobAnmeldungWorkflow;

/// **55240 → 55241** — the VNB tells the Marktlokation's LF that its Zuordnung
/// ends, and the LF answers with `E_0511`.
///
/// The leg `E_0514` stands for: the AWH numbers it Kap. 2.1.2 Nr. 2 and gives
/// the VNB „unverzüglich, jedoch spätestens bis zum Ablauf des 3. WT nach
/// Eingang der Anmeldung" to open it, and the LF 3 Werktage to answer (Nr. 3).
/// The LF is not being asked to consent — the Anmeldung is the LPB's right —
/// which is why `A01` here is the **Zustimmung** while the same code in
/// `E_0510` refuses.
pub struct EmobZuordnungsendeWorkflow;

/// **55242 → 55243** — the LPB takes a Marktlokation back out of Modell 2,
/// answered with `E_0512` within 3 Werktage (AWH Kap. 2.2.2 Nr. 2).
pub struct EmobAbmeldungWorkflow;

impl EmobAnmeldungWorkflow {
    /// The workflow name `makod` routes 55238 and 55239 to.
    pub const WORKFLOW_NAME: &'static str = "emob-anmeldung";

    /// The AHB columns this leg's two messages carry.
    #[must_use]
    pub const fn wire() -> LegWire {
        ANMELDUNG
    }
}

impl EmobZuordnungsendeWorkflow {
    /// The workflow name `makod` routes 55240 and 55241 to.
    pub const WORKFLOW_NAME: &'static str = "emob-zuordnungsende";

    /// The AHB columns this leg's two messages carry.
    #[must_use]
    pub const fn wire() -> LegWire {
        ZUORDNUNGSENDE
    }
}

impl EmobAbmeldungWorkflow {
    /// The workflow name `makod` routes 55242 and 55243 to.
    pub const WORKFLOW_NAME: &'static str = "emob-abmeldung";

    /// The AHB columns this leg's two messages carry.
    #[must_use]
    pub const fn wire() -> LegWire {
        ABMELDUNG
    }
}

impl Workflow for EmobAnmeldungWorkflow {
    type State = ModellwechselState;
    type Event = ModellwechselEvent;
    type Command = ModellwechselCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANMELDUNG.window_label];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        timeout_command(deadline.label(), deadline, state, ANMELDUNG)
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        apply(state, event)
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        handle(state, command, ANMELDUNG)
    }
}

impl Workflow for EmobZuordnungsendeWorkflow {
    type State = ModellwechselState;
    type Event = ModellwechselEvent;
    type Command = ModellwechselCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ZUORDNUNGSENDE.window_label];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        timeout_command(deadline.label(), deadline, state, ZUORDNUNGSENDE)
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        apply(state, event)
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        handle(state, command, ZUORDNUNGSENDE)
    }
}

impl Workflow for EmobAbmeldungWorkflow {
    type State = ModellwechselState;
    type Event = ModellwechselEvent;
    type Command = ModellwechselCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ABMELDUNG.window_label];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        timeout_command(deadline.label(), deadline, state, ABMELDUNG)
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        apply(state, event)
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        handle(state, command, ABMELDUNG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daten(pid: u32) -> Modellwechseldaten {
        Modellwechseldaten {
            balancing_area: None,
            ngz: None,
            malo: MaLo::new("51238696012"),
            sender: MarktpartnerCode::new("9900123456789"),
            receiver: MarktpartnerCode::new("9900987654321"),
            process_date: "20270101".to_owned(),
            pruefidentifikator: Pruefidentifikator::const_new(pid),
            vorgangsnummer: "LPB-0001".to_owned(),
            document_number: "DOC-0001".into(),
            received_digest: None,
        }
    }

    fn erhalten(leg: LegWire) -> ModellwechselState {
        let out = handle(
            &ModellwechselState::New,
            ModellwechselCommand::ReceiveAnfrage {
                data: Box::new(daten(leg.anfrage_pid)),
                message_ref: MessageRef::new("MSG1"),
                validation_passed: true,
                validation_errors: Vec::new(),
            },
            leg,
        )
        .expect("accepted");
        out.events.iter().fold(ModellwechselState::New, apply)
    }

    #[test]
    fn an_answer_states_its_code_and_tree_and_a_request_states_none() {
        assert_eq!(
            ModellwechselEvent::AntwortErhalten {
                pid: Pruefidentifikator::const_new(55239),
                message_ref: MessageRef::new("ANSWER"),
                antwort: Box::new(EmobAntwort::ablehnung("A01", "E_0510")),
            }
            .antwort(),
            Some(Antwortcode::new("A01", Some("E_0510")))
        );
        assert_eq!(
            ModellwechselEvent::AnfrageGesendet {
                data: Box::new(daten(55242)),
            }
            .antwort(),
            None
        );
    }

    #[test]
    fn verlauf_states_the_messages_and_nothing_else() {
        assert_eq!(
            ModellwechselEvent::AnfrageErhalten {
                data: Box::new(daten(55238)),
                message_ref: MessageRef::new("MSG1"),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55238),
                message_ref: Some("MSG1".to_owned()),
            })
        );
        assert_eq!(
            ModellwechselEvent::AnfrageGesendet {
                data: Box::new(daten(55242)),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55242),
                message_ref: None,
            })
        );
        assert_eq!(
            ModellwechselEvent::AntwortGesendet {
                pid: Pruefidentifikator::const_new(55241),
                antwort: Box::new(EmobAntwort::zustimmung("A01", "E_0511")),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55241),
                message_ref: None,
            })
        );
        assert_eq!(
            ModellwechselEvent::FristAbgelaufen {
                label: ANMELDUNG_WINDOW_LABEL.to_owned(),
            }
            .verlauf(),
            None
        );
    }

    #[test]
    fn redelivery_preserves_the_open_or_lapsed_answer_window() {
        let open = erhalten(ANMELDUNG);
        let lapsed = ModellwechselState::FristAbgelaufen {
            label: ANMELDUNG.window_label.into(),
            offen: Box::new(open.clone()),
        };
        for state in [open, lapsed] {
            let out = handle(
                &state,
                ModellwechselCommand::ReceiveAnfrage {
                    data: Box::new(daten(ANMELDUNG.anfrage_pid)),
                    message_ref: MessageRef::new("MSG2"),
                    validation_passed: true,
                    validation_errors: Vec::new(),
                },
                ANMELDUNG,
            )
            .unwrap();
            assert!(
                matches!(&out.events[..], [ModellwechselEvent::Redelivered { pid, message_ref }]
                if pid.as_u32() == 55238 && message_ref.as_str() == "MSG2")
            );
            assert!(out.outbox.is_empty());
            assert_eq!(apply(state.clone(), &out.events[0]), state);
        }
    }

    #[test]
    fn a_differing_anfrage_on_an_open_leg_is_refused() {
        let state = erhalten(ANMELDUNG);
        let mut other = daten(ANMELDUNG.anfrage_pid);
        other.process_date = "20270201".to_owned();
        let err = handle(
            &state,
            ModellwechselCommand::ReceiveAnfrage {
                data: Box::new(other),
                message_ref: MessageRef::new("MSG2"),
                validation_passed: true,
                validation_errors: Vec::new(),
            },
            ANMELDUNG,
        )
        .expect_err("different content must not be folded into the first");
        assert!(err.to_string().contains("different content"), "{err}");
    }

    #[test]
    fn the_three_legs_carry_their_ahb_columns() {
        assert_eq!(
            (
                ANMELDUNG.bgm,
                ANMELDUNG.dtm,
                ANMELDUNG.dtm_bilanzierung,
                ANMELDUNG.bilanzierung_key
            ),
            ("E01", "92", "158", "bilanzierungsbeginn")
        );
        assert_eq!(
            (
                ZUORDNUNGSENDE.bgm,
                ZUORDNUNGSENDE.dtm,
                ZUORDNUNGSENDE.dtm_bilanzierung,
                ZUORDNUNGSENDE.bilanzierung_key
            ),
            ("E44", "93", "159", "bilanzierungsende")
        );
        assert_eq!(
            (
                ABMELDUNG.bgm,
                ABMELDUNG.dtm,
                ABMELDUNG.dtm_bilanzierung,
                ABMELDUNG.bilanzierung_key
            ),
            ("E02", "93", "159", "bilanzierungsende")
        );
    }

    #[test]
    fn every_leg_has_its_own_workflow_name_and_label() {
        let names = [
            EmobAnmeldungWorkflow::WORKFLOW_NAME,
            EmobZuordnungsendeWorkflow::WORKFLOW_NAME,
            EmobAbmeldungWorkflow::WORKFLOW_NAME,
        ];
        let labels = [
            ANMELDUNG.window_label,
            ZUORDNUNGSENDE.window_label,
            ABMELDUNG.window_label,
        ];
        for set in [names, labels] {
            let mut sorted = set.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), 3, "{set:?} collide");
        }
    }

    /// The request goes out with the AHB's own `BGM`/`DTM` columns.
    #[test]
    fn a_sent_anmeldung_states_its_bgm_and_both_dates() {
        let out = handle(
            &ModellwechselState::New,
            ModellwechselCommand::Senden {
                data: Box::new(daten(55_238)),
            },
            ANMELDUNG,
        )
        .expect("sent");
        let p = &out.outbox[0].payload;
        assert_eq!(p["pid"], 55_238);
        assert_eq!(p["document_code"], "E01");
        assert_eq!(p["dtm_qualifier"], "92");
        // AHB Bedingung [317] — one date, two segments.
        assert_eq!(p["bilanzierungsbeginn"], p["process_date"]);
        assert!(p.get("bilanzierungsende").is_none());
    }

    /// The answer swaps the parties and echoes `SG4 RFF+TN`.
    #[test]
    fn the_answer_travels_back_and_names_its_tree() {
        let state = erhalten(ANMELDUNG);
        let out = handle(
            &state,
            ModellwechselCommand::SendAntwort {
                antwort: Box::new(
                    EmobAntwort::zustimmung("A02", "E_0510")
                        .mit_zp_ngz("DE0001234567890000000000000000123"),
                ),
            },
            ANMELDUNG,
        )
        .expect("answered");
        let p = &out.outbox[0].payload;
        assert_eq!(p["pid"], 55_239);
        assert_eq!(p["sender"], "9900987654321", "the answerer sends");
        assert_eq!(p["receiver"], "9900123456789", "the asker receives");
        assert_eq!(p["antwort_code"], "A02");
        assert_eq!(p["antwort_codeliste"], "E_0510");
        assert_eq!(p["referenz_vorgangsnummer"], "LPB-0001");
        assert_eq!(
            p["mabis_zaehlpunkt"], "DE0001234567890000000000000000123",
            "AHB Bedingung [663] — the Bestätigung names the ZP der NGZ"
        );
        assert!(
            p.get("vorgangsnummer").is_none(),
            "IDE+24 stays a fresh number; the request's rides RFF+TN"
        );
    }

    /// `A01` means opposite things in `E_0510` and `E_0511`, so the pair
    /// travels together and the code never rides alone.
    #[test]
    fn the_tree_rides_with_every_code() {
        for (leg, antwort) in [
            (ANMELDUNG, EmobAntwort::ablehnung("A01", "E_0510")),
            (ZUORDNUNGSENDE, EmobAntwort::zustimmung("A01", "E_0511")),
            (ABMELDUNG, EmobAntwort::zustimmung("A01", "E_0512")),
        ] {
            let out = handle(
                &erhalten(leg),
                ModellwechselCommand::SendAntwort {
                    antwort: Box::new(antwort.clone()),
                },
                leg,
            )
            .expect("answered");
            let p = &out.outbox[0].payload;
            assert_eq!(p["antwort_code"], "A01");
            assert_eq!(p["antwort_codeliste"], antwort.codeliste);
        }
    }

    #[test]
    fn an_a99_without_its_erlaeuterung_is_refused() {
        let state = erhalten(ABMELDUNG);
        assert!(
            handle(
                &state,
                ModellwechselCommand::SendAntwort {
                    antwort: Box::new(EmobAntwort::ablehnung("A99", "E_0512")),
                },
                ABMELDUNG,
            )
            .is_err()
        );
        assert!(
            handle(
                &state,
                ModellwechselCommand::SendAntwort {
                    antwort: Box::new(
                        EmobAntwort::ablehnung("A99", "E_0512").mit_bemerkung("BG nicht gültig")
                    ),
                },
                ABMELDUNG,
            )
            .is_ok()
        );
    }

    /// A leg answered on the wrong PID is not this leg.
    #[test]
    fn a_leg_refuses_another_legs_pid() {
        assert!(
            handle(
                &ModellwechselState::New,
                ModellwechselCommand::ReceiveAnfrage {
                    data: Box::new(daten(55_242)),
                    message_ref: MessageRef::new("MSG1"),
                    validation_passed: true,
                    validation_errors: Vec::new(),
                },
                ANMELDUNG,
            )
            .is_err()
        );
    }

    /// **Silence is not consent.** No published rule gives an unanswered
    /// Modell-2 leg a default outcome, so the lapse is a Frist breach that
    /// leaves the leg open.
    #[test]
    fn an_expired_window_escalates_rather_than_confirming() {
        let state = erhalten(ANMELDUNG);
        let out = handle(
            &state,
            ModellwechselCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANMELDUNG.window_label.into(),
            },
            ANMELDUNG,
        )
        .expect("fires");
        let next = out.events.iter().fold(state, apply);
        assert!(
            matches!(next, ModellwechselState::FristAbgelaufen { .. }),
            "{next:?}"
        );
        assert!(!next.ist_terminal(), "a lapsed leg still awaits its answer");
    }

    /// A deadline that fires after the answer went out changes nothing.
    #[test]
    fn a_late_deadline_on_a_settled_leg_is_a_no_op() {
        let state = erhalten(ABMELDUNG);
        let answered = handle(
            &state,
            ModellwechselCommand::SendAntwort {
                antwort: Box::new(EmobAntwort::zustimmung("A01", "E_0512")),
            },
            ABMELDUNG,
        )
        .expect("answered");
        let settled = answered.events.iter().fold(state, apply);
        assert!(settled.ist_terminal());
        let out = handle(
            &settled,
            ModellwechselCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ABMELDUNG.window_label.into(),
            },
            ABMELDUNG,
        )
        .expect("no-op");
        assert!(out.events.is_empty());
    }

    /// A failed AHB validation records the request *and* the refusal — the
    /// counterparty's Vorgangsnummer has to stay auditable.
    #[test]
    fn a_failed_validation_still_records_what_arrived() {
        let out = handle(
            &ModellwechselState::New,
            ModellwechselCommand::ReceiveAnfrage {
                data: Box::new(daten(55_240)),
                message_ref: MessageRef::new("MSG1"),
                validation_passed: false,
                validation_errors: vec!["SG10 CCI ist nicht erlaubt".to_owned()],
            },
            ZUORDNUNGSENDE,
        )
        .expect("recorded");
        assert_eq!(out.events.len(), 2);
        let state = out.events.iter().fold(ModellwechselState::New, apply);
        assert!(matches!(state, ModellwechselState::Rejected { .. }));
    }

    #[test]
    fn the_requester_takes_the_answer_back() {
        let sent = handle(
            &ModellwechselState::New,
            ModellwechselCommand::Senden {
                data: Box::new(daten(55_238)),
            },
            ANMELDUNG,
        )
        .expect("sent");
        let state = sent.events.iter().fold(ModellwechselState::New, apply);
        let got = handle(
            &state,
            ModellwechselCommand::ReceiveAntwort {
                message_ref: MessageRef::new("ANSWER"),
                antwort: Box::new(EmobAntwort::zustimmung("A02", "E_0510")),
            },
            ANMELDUNG,
        )
        .expect("received");
        let settled = got.events.iter().fold(state, apply);
        assert!(matches!(
            settled,
            ModellwechselState::AntwortErhalten { .. }
        ));
        assert!(settled.ist_terminal());
    }
}
