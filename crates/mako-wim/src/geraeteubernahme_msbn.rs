//! WiM Gerätewechselabsicht and Geräteübernahme — the MSBN's side.
//!
//! The MSBN announces the Gerätewechsel with ORDERS 17009 „Anzeige
//! Gerätewechselabsicht" (ORDERS AHB 1.1b Kap. 4.10, S. 78–80) and orders the
//! offered devices with ORDERS 17001 „Bestellung Geräteübernahmeangebot" (Kap.
//! 4.9.2, S. 74–77); the MSBA answers 19015 / 19016 resp. 19001 / 19002
//! (ORDRSP AHB 1.1b Kap. 4.10, 4.9.2). The MSBA's side is
//! [`crate::geraeteubernahme`].
//!
//! | PID | Message | Direction |
//! |---|---|---|
//! | 17009 | Anzeige Gerätewechselabsicht | MSBN → MSBA |
//! | 19015 / 19016 | Bestätigung / Ablehnung Gerätewechselabsicht | MSBA → MSBN |
//! | 17001 | Bestellung Geräteübernahmeangebot | MSBN → MSBA |
//! | 19001 / 19002 | Bestätigung / Ablehnung der Bestellung | MSBA → MSBN |
//!
//! # Key
//!
//! The ORDRSP carries no Messlokation; it names the ORDERS by its `BGM` DE
//! 1004 in `SG1 RFF+ON` (Hinweise `[518]`, `[535]`). The process runs under
//! that Dokumentennummer.
//!
//! # Outcome
//!
//! A 19016 ends the process Abgelehnt with its code and, beside `Z07`, the
//! Eigentümer the 19016 names in `SG3 NAD+VY` (ORDRSP AHB 1.1b Kap. 4.10, S.
//! 47, `[42]`). A 19015 ends it Bestaetigt; its code says who removes the
//! devices — `ZB5` the MSBN, to the Lieferadresse in `SG3 NAD+Z22` (`[41]`).
//!
//! # After the Ausbau
//!
//! On a confirmed 17009 the MSBN owes the MSBA two messages anchored on the
//! Geräteausbau (WiM Teil 1 Kap. 3.1.2 Nr. 5–6, S. 47–48; AWH WiM Gas 2.0
//! Kap. 4.1.2 Nr. 5–6, S. 50): the IFTSTA 21036 „Zeitpunkt des Geräteausbaus"
//! by the end of the 3. WT after it, and the Zählerstand — MSCONS 13017 in
//! Strom, 13002 in Gas — by the row of its Sparte. Recording the Ausbau
//! ([`MsbnCommand::ErfasseAusbau`]) arms both as Fristen; sending the 21036
//! ([`MsbnCommand::MeldeAusbau`]) and recording the Zählerstand's dispatch
//! ([`MsbnCommand::ZaehlerstandGemeldet`]) discharge them. The Übernahme
//! (Nr. 3, IFTSTA 21010) is „unverzüglich" and has no Werktage window.

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::payload::OrdersPayload;
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    payload::IftstaPayload,
    types::{MarktpartnerCode, MeLo, Pruefidentifikator, Sparte},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use time::OffsetDateTime;

use crate::geraetewechsel::RemovalNotice;

/// The 21036 the MSBN owes by the end of the 3. WT after the Ausbau
/// (`wim.meter-removal-notice`).
pub const AUSBAU_MELDUNG_LABEL: &str = "wim-geraetewechsel.ausbau-meldung";
/// The Zählerstand the MSBN owes by its Sparte's row
/// (`wim.meter-removal-reading-strom` / `-gas`).
pub const ZAEHLERSTAND_LABEL: &str = "wim-geraetewechsel.zaehlerstand";
/// IFTSTA 21036 „Zeitpunkt des Geräteausbaus" (IFTSTA AHB 2.1 Kap. 6.5).
pub const AUSBAU_PID: u32 = 21_036;

/// Where the announced Gerätewechsel happens: `LOC+172` and the Sparte of the
/// 17009.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Wechselort {
    /// The Messlokation.
    pub melo: MeLo,
    /// The Sparte whose rows apply.
    pub sparte: Sparte,
}

/// The Ausbau the MSBN recorded, and what it owes the MSBA from it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ausbau {
    /// The instant the old devices were removed.
    #[serde(with = "time::serde::rfc3339")]
    pub removed_at: OffsetDateTime,
    /// Last Berlin day for the 21036.
    pub meldung_bis: time::Date,
    /// The Zählerstand's MSCONS PID (13017 Strom, 13002 Gas).
    pub zaehlerstand_pid: u32,
    /// Last Berlin day for the Zählerstand.
    pub zaehlerstand_bis: time::Date,
    /// `BGM` DE 1004 of the 21036 once sent.
    #[serde(default)]
    pub meldung: Option<String>,
    /// `BGM` DE 1004 of the Zählerstand MSCONS once sent.
    #[serde(default)]
    pub zaehlerstand: Option<String>,
    /// Labels of the windows that lapsed before their message went out.
    #[serde(default)]
    pub versaeumt: Vec<String>,
}

/// Workflow name for the MSBN's side.
pub const WORKFLOW_NAME: &str = "wim-geraeteubernahme-msbn";

/// ORDERS 17009 „Anzeige Gerätewechselabsicht".
pub const ABSICHT_PID: u32 = 17_009;
/// ORDERS 17001 „Bestellung Geräteübernahmeangebot".
pub const BESTELLUNG_PID: u32 = 17_001;

/// The ORDRSP the MSBN receives: 19001/19002 answer 17001, 19015/19016
/// answer 17009.
pub const ANTWORT_PIDS: &[u32] = &[19_001, 19_002, 19_015, 19_016];

/// The ORDERS a received ORDRSP answers, and whether it agrees.
#[must_use]
pub const fn beantwortet(ordrsp: u32) -> Option<(u32, bool)> {
    match ordrsp {
        19_001 => Some((BESTELLUNG_PID, true)),
        19_002 => Some((BESTELLUNG_PID, false)),
        19_015 => Some((ABSICHT_PID, true)),
        19_016 => Some((ABSICHT_PID, false)),
        _ => None,
    }
}

/// The ORDERS as the MSBN sent it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MsbnAuftrag {
    /// 17009 or 17001.
    pub pid: Pruefidentifikator,
    /// The MSBN — `NAD+MS`.
    pub msbn: MarktpartnerCode,
    /// The MSBA — `NAD+MR`.
    pub msba: MarktpartnerCode,
    /// `BGM` DE 1004 — the key the answer echoes.
    pub dokumentennummer: String,
}

/// The MSBA's answer as received.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MsbaAntwort {
    /// Original ORDERS identified by SG1 RFF+ON and the reversed NAD parties.
    pub original: MsbnAuftrag,
    /// 19001, 19002, 19015 or 19016.
    pub pid: Pruefidentifikator,
    /// `SG2 AJT` DE 4465.
    pub antwortcode: Option<String>,
    /// `SG2 AJT` DE 1082.
    pub codeliste: Option<String>,
    /// `SG3 NAD+VY` — the Eigentümer named beside `Z07`.
    pub eigentuemer: Option<MarktpartnerCode>,
    /// BGM DE 1004 of the ORDRSP.
    pub document_number: String,
    /// Business content of the ORDRSP, independent of delivery identifiers.
    pub content_digest: String,
}

/// Events of the MSBN's side.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum MsbnEvent {
    /// Another delivery of the settled answer needs its own acknowledgement.
    AnswerRedelivered,
    /// The MSBN sent its ORDERS.
    AuftragGesendet {
        /// The ORDERS.
        auftrag: MsbnAuftrag,
        /// The Messlokation and Sparte of a 17009.
        #[serde(default)]
        wechsel: Option<Wechselort>,
    },
    /// The MSBA's ORDRSP arrived.
    AntwortErhalten {
        /// The answer.
        antwort: MsbaAntwort,
    },
    /// The MSBN recorded the Ausbau of the old devices.
    AusbauErfasst {
        /// The Ausbau and the two days it fixes.
        ausbau: Ausbau,
    },
    /// The 21036 went out.
    AusbauGemeldet {
        /// `BGM` DE 1004 of the 21036.
        dokumentennummer: String,
    },
    /// The Zählerstand MSCONS went out.
    ZaehlerstandGemeldet {
        /// `BGM` DE 1004 of the MSCONS.
        dokumentennummer: String,
    },
    /// A window lapsed before its message went out.
    FristVersaeumt {
        /// The deadline that fired.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl EventPayload for MsbnEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnswerRedelivered => "GeraeteubernahmeMsbnAnswerRedelivered",
            Self::AuftragGesendet { .. } => "GeraeteubernahmeMsbnAuftragGesendet",
            Self::AntwortErhalten { .. } => "GeraeteubernahmeMsbnAntwortErhalten",
            Self::AusbauErfasst { .. } => "GeraeteubernahmeMsbnAusbauErfasst",
            Self::AusbauGemeldet { .. } => "GeraeteubernahmeMsbnAusbauGemeldet",
            Self::ZaehlerstandGemeldet { .. } => "GeraeteubernahmeMsbnZaehlerstandGemeldet",
            Self::FristVersaeumt { .. } => "GeraeteubernahmeMsbnFristVersaeumt",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        Some(match self {
            Self::AnswerRedelivered
            | Self::AusbauErfasst { .. }
            | Self::ZaehlerstandGemeldet { .. }
            | Self::FristVersaeumt { .. } => return None,
            Self::AusbauGemeldet { dokumentennummer } => Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(AUSBAU_PID),
                message_ref: Some(dokumentennummer.clone()),
            },
            Self::AuftragGesendet { auftrag, .. } => Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(auftrag.pid.as_u32()),
                message_ref: Some(auftrag.dokumentennummer.clone()),
            },
            Self::AntwortErhalten { antwort } => Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(antwort.pid.as_u32()),
                message_ref: Some(antwort.document_number.clone()),
            },
        })
    }

    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortErhalten { antwort } => {
                antwort.antwortcode.as_ref().map(|code| Antwortcode {
                    code: code.clone(),
                    codeliste: antwort.codeliste.clone(),
                })
            }
            _ => None,
        }
    }
}

/// State of the MSBN's side.
///
/// ```text
/// New → Gesendet → Bestaetigt   (19015 / 19001)
///               ↘ Abgelehnt    (19016 / 19002)
/// ```
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum MsbnState {
    /// Nothing sent yet.
    #[default]
    New,
    /// The ORDERS is out; the MSBA's answer is awaited.
    Gesendet {
        /// The ORDERS.
        auftrag: MsbnAuftrag,
        /// The Messlokation and Sparte of a 17009.
        #[serde(default)]
        wechsel: Option<Wechselort>,
    },
    /// The MSBA agreed.
    Bestaetigt {
        /// The ORDERS.
        auftrag: MsbnAuftrag,
        /// The answer.
        antwort: MsbaAntwort,
        /// The Messlokation and Sparte of a 17009.
        #[serde(default)]
        wechsel: Option<Wechselort>,
        /// The recorded Ausbau and what it owes, after a confirmed 17009.
        #[serde(default)]
        ausbau: Option<Ausbau>,
    },
    /// The MSBA refused.
    Abgelehnt {
        /// The ORDERS.
        auftrag: MsbnAuftrag,
        /// The answer.
        antwort: MsbaAntwort,
    },
}

impl MsbnState {
    /// Stable label of the variant.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Gesendet { .. } => "Gesendet",
            Self::Bestaetigt { .. } => "Bestaetigt",
            Self::Abgelehnt { .. } => "Abgelehnt",
        }
    }

    /// Whether the process has ended.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Bestaetigt { .. } | Self::Abgelehnt { .. })
    }
}

impl mako_engine::workflow::OccupiesBusinessKey for MsbnState {
    /// Retain the addressed document after settlement so a late reply cannot reach a new order.
    fn occupies_business_key(&self) -> bool {
        !matches!(self, Self::New)
    }
}

/// Commands of the MSBN's side.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum MsbnCommand {
    /// Send the ORDERS 17009 or 17001; `payload` carries the column's fields
    /// (`location`, `ausfuehrungsdatum`, `sparte`, `umfang`, `geraete` resp.
    /// `angebotsnummer`, `ansprechpartner`, `positionen`).
    SendAuftrag {
        /// The ORDERS.
        auftrag: MsbnAuftrag,
        /// The column's fields.
        payload: serde_json::Value,
    },
    /// The MSBA's ORDRSP arrived.
    ReceiveAntwort {
        /// The answer.
        antwort: MsbaAntwort,
    },
    /// Record the Ausbau of the old devices on a confirmed 17009; arms the
    /// 21036 and the Zählerstand windows.
    ErfasseAusbau {
        /// The instant the devices were removed.
        removed_at: OffsetDateTime,
    },
    /// Send the IFTSTA 21036 „Zeitpunkt des Geräteausbaus" to the MSBA.
    MeldeAusbau {
        /// `BGM` DE 1004 of the 21036.
        dokumentennummer: String,
    },
    /// Record that the Zählerstand MSCONS went out to the MSBA.
    ZaehlerstandGemeldet {
        /// `BGM` DE 1004 of the MSCONS.
        dokumentennummer: String,
    },
    /// A registered window fired.
    TimeoutExpired {
        /// The deadline.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl CommandPayload for MsbnCommand {}

/// The MSBN's side of the Gerätewechselabsicht and the Geräteübernahme.
pub struct WimGeraeteubernahmeMsbnWorkflow;

/// Whether the window `label` names is still open in `state`.
fn window_open(label: &str, state: &MsbnState) -> bool {
    let MsbnState::Bestaetigt {
        ausbau: Some(ausbau),
        ..
    } = state
    else {
        return false;
    };
    let unsent = match label {
        AUSBAU_MELDUNG_LABEL => ausbau.meldung.is_none(),
        ZAEHLERSTAND_LABEL => ausbau.zaehlerstand.is_none(),
        _ => false,
    };
    unsent && !ausbau.versaeumt.iter().any(|l| l == label)
}

impl Workflow for WimGeraeteubernahmeMsbnWorkflow {
    type State = MsbnState;
    type Event = MsbnEvent;
    type Command = MsbnCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[AUSBAU_MELDUNG_LABEL, ZAEHLERSTAND_LABEL];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    /// | Label | Open while | Frist | Lapse |
    /// |---|---|---|---|
    /// | [`AUSBAU_MELDUNG_LABEL`] | Ausbau recorded, 21036 not sent | Ablauf des 3. WT nach dem Geräteausbau | recorded in [`Ausbau::versaeumt`] |
    /// | [`ZAEHLERSTAND_LABEL`] | Ausbau recorded, Zählerstand not sent | Strom: 3. WT vor Ablauf des 28. Tages; Gas: 7. WT nach dem Geräteausbau | recorded in [`Ausbau::versaeumt`] |
    ///
    /// No Festlegung gives either lapse an outcome, so the lapse is a Frist
    /// breach for the operator, and a late message still discharges nothing
    /// it has not already missed.
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| MsbnCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            MsbnEvent::AnswerRedelivered => state,
            MsbnEvent::AuftragGesendet { auftrag, wechsel } => MsbnState::Gesendet {
                auftrag: auftrag.clone(),
                wechsel: wechsel.clone(),
            },
            MsbnEvent::AntwortErhalten { antwort } => match state {
                MsbnState::Gesendet { auftrag, wechsel } => {
                    if beantwortet(antwort.pid.as_u32()).is_some_and(|(_, ja)| ja) {
                        MsbnState::Bestaetigt {
                            auftrag,
                            antwort: antwort.clone(),
                            wechsel,
                            ausbau: None,
                        }
                    } else {
                        MsbnState::Abgelehnt {
                            auftrag,
                            antwort: antwort.clone(),
                        }
                    }
                }
                other => other,
            },
            MsbnEvent::AusbauErfasst { ausbau: neu } => match state {
                MsbnState::Bestaetigt {
                    auftrag,
                    antwort,
                    wechsel,
                    ..
                } => MsbnState::Bestaetigt {
                    auftrag,
                    antwort,
                    wechsel,
                    ausbau: Some(neu.clone()),
                },
                other => other,
            },
            MsbnEvent::AusbauGemeldet { dokumentennummer }
            | MsbnEvent::ZaehlerstandGemeldet { dokumentennummer } => match state {
                MsbnState::Bestaetigt {
                    auftrag,
                    antwort,
                    wechsel,
                    ausbau: Some(mut ausbau),
                } => {
                    if matches!(event, MsbnEvent::AusbauGemeldet { .. }) {
                        ausbau.meldung = Some(dokumentennummer.clone());
                    } else {
                        ausbau.zaehlerstand = Some(dokumentennummer.clone());
                    }
                    MsbnState::Bestaetigt {
                        auftrag,
                        antwort,
                        wechsel,
                        ausbau: Some(ausbau),
                    }
                }
                other => other,
            },
            MsbnEvent::FristVersaeumt { label, .. } => match state {
                MsbnState::Bestaetigt {
                    auftrag,
                    antwort,
                    wechsel,
                    ausbau: Some(mut ausbau),
                } => {
                    ausbau.versaeumt.push(label.to_string());
                    MsbnState::Bestaetigt {
                        auftrag,
                        antwort,
                        wechsel,
                        ausbau: Some(ausbau),
                    }
                }
                other => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            MsbnCommand::SendAuftrag { auftrag, payload } => {
                if !matches!(state, MsbnState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let pid = auftrag.pid.as_u32();
                if pid != ABSICHT_PID && pid != BESTELLUNG_PID {
                    return Err(WorkflowError::rejected(format!(
                        "the MSBN sends 17009 or 17001 here, not {pid}"
                    )));
                }
                // The column's fields arrive from the caller; a key the ORDERS
                // does not declare is refused here, at the command.
                let mut body: OrdersPayload = serde_json::from_value(payload)
                    .map_err(|e| WorkflowError::rejected(format!("ORDERS {pid}: {e}")))?;
                body.pid = Some(pid);
                body.sender = Some(auftrag.msbn.as_str().to_owned());
                body.document_id = Some(auftrag.dokumentennummer.clone());
                body.message_ref = None;
                let wechsel = if pid == ABSICHT_PID {
                    body.location
                        .as_deref()
                        .filter(|l| !l.trim().is_empty())
                        .zip(body.sparte)
                        .map(|(melo, sparte)| Wechselort {
                            melo: MeLo::new(melo),
                            sparte,
                        })
                } else {
                    None
                };
                let outbox = vec![PendingOutbox::typed(auftrag.msba.as_str(), &body).caused_by(0)];
                Ok(WorkflowOutput::with_outbox(
                    vec![MsbnEvent::AuftragGesendet { auftrag, wechsel }],
                    outbox,
                ))
            }
            MsbnCommand::ReceiveAntwort { antwort } => {
                if let MsbnState::Bestaetigt {
                    antwort: settled, ..
                }
                | MsbnState::Abgelehnt {
                    antwort: settled, ..
                } = state
                {
                    if settled == &antwort {
                        return Ok(vec![MsbnEvent::AnswerRedelivered].into());
                    }
                    return Err(WorkflowError::rejected(
                        "the settled order already has a different answer",
                    ));
                }
                let MsbnState::Gesendet { auftrag, .. } = state else {
                    return Err(WorkflowError::invalid_state("Gesendet", state.label()));
                };
                let Some((orders, _)) = beantwortet(antwort.pid.as_u32()) else {
                    return Err(WorkflowError::rejected(format!(
                        "{} is no answer to a Gerätewechselabsicht or Bestellung",
                        antwort.pid
                    )));
                };
                if orders != auftrag.pid.as_u32() {
                    return Err(WorkflowError::rejected(format!(
                        "{} answers ORDERS {orders}, but this process sent {}",
                        antwort.pid, auftrag.pid
                    )));
                }
                if &antwort.original != auftrag {
                    return Err(WorkflowError::rejected(
                        "the answer does not address the ORDERS sent by this process",
                    ));
                }
                Ok(vec![MsbnEvent::AntwortErhalten { antwort }].into())
            }
            MsbnCommand::ErfasseAusbau { removed_at } => {
                let MsbnState::Bestaetigt {
                    auftrag,
                    wechsel,
                    ausbau,
                    ..
                } = state
                else {
                    return Err(WorkflowError::invalid_state("Bestaetigt", state.label()));
                };
                if auftrag.pid.as_u32() != ABSICHT_PID {
                    return Err(WorkflowError::rejected(
                        "an Ausbau follows a confirmed Gerätewechselabsicht (17009), \
                         not a Bestellung",
                    ));
                }
                if let Some(recorded) = ausbau {
                    if recorded.removed_at == removed_at {
                        return Ok(Vec::new().into());
                    }
                    return Err(WorkflowError::rejected(
                        "the Ausbau is already recorded with another instant",
                    ));
                }
                let Some(wechsel) = wechsel else {
                    return Err(WorkflowError::rejected(
                        "the 17009 named no Messlokation and Sparte, so no row applies",
                    ));
                };
                let notice =
                    RemovalNotice::from_receipt(removed_at, removed_at, Some(wechsel.sparte))
                        .and_then(|n| n.reading.clone().map(|r| (n, r)))
                        .ok_or_else(|| {
                            WorkflowError::rejected("the Ausbau instant has no Berlin date")
                        })?;
                let (notice, reading) = notice;
                let ausbau = Ausbau {
                    removed_at,
                    meldung_bis: notice.due_on,
                    zaehlerstand_pid: reading.pid,
                    zaehlerstand_bis: reading.due_on,
                    meldung: None,
                    zaehlerstand: None,
                    versaeumt: Vec::new(),
                };
                let deadlines = vec![
                    PendingDeadline::new(
                        AUSBAU_MELDUNG_LABEL,
                        mako_fristen::end_of_day_berlin(ausbau.meldung_bis),
                    ),
                    PendingDeadline::new(
                        ZAEHLERSTAND_LABEL,
                        mako_fristen::end_of_day_berlin(ausbau.zaehlerstand_bis),
                    ),
                ];
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![MsbnEvent::AusbauErfasst { ausbau }],
                    Vec::new(),
                    deadlines,
                ))
            }
            MsbnCommand::MeldeAusbau { dokumentennummer } => {
                let (auftrag, wechsel, ausbau) = recorded_ausbau(state)?;
                if let Some(sent) = &ausbau.meldung {
                    if sent == &dokumentennummer {
                        return Ok(Vec::new().into());
                    }
                    return Err(WorkflowError::rejected("the 21036 has already gone out"));
                }
                if dokumentennummer.trim().is_empty() || dokumentennummer.chars().count() > 35 {
                    return Err(WorkflowError::rejected(
                        "BGM document ID must be 1–35 characters",
                    ));
                }
                let payload = IftstaPayload {
                    pid: AUSBAU_PID,
                    sender: Some(auftrag.msbn.as_str().to_owned()),
                    receiver: Some(auftrag.msba.as_str().to_owned()),
                    document_id: Some(dokumentennummer.clone()),
                    melo: Some(wechsel.melo.as_str().to_owned()),
                    sparte: Some(wechsel.sparte),
                    ausbauzeitpunkt: Some(ausbau.removed_at),
                    ..Default::default()
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![MsbnEvent::AusbauGemeldet { dokumentennummer }],
                    vec![PendingOutbox::typed(auftrag.msba.as_str(), &payload).caused_by(0)],
                ))
            }
            MsbnCommand::ZaehlerstandGemeldet { dokumentennummer } => {
                let (_, _, ausbau) = recorded_ausbau(state)?;
                if let Some(sent) = &ausbau.zaehlerstand {
                    if sent == &dokumentennummer {
                        return Ok(Vec::new().into());
                    }
                    return Err(WorkflowError::rejected(
                        "the Zählerstand is already recorded as sent",
                    ));
                }
                if dokumentennummer.trim().is_empty() {
                    return Err(WorkflowError::rejected(
                        "name the MSCONS by its BGM document number",
                    ));
                }
                Ok(vec![MsbnEvent::ZaehlerstandGemeldet { dokumentennummer }].into())
            }
            MsbnCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, state) {
                    return Ok(Vec::new().into());
                }
                Ok(vec![MsbnEvent::FristVersaeumt { deadline_id, label }].into())
            }
        }
    }
}

/// The confirmed 17009, its Wechselort and the recorded Ausbau.
fn recorded_ausbau(
    state: &MsbnState,
) -> Result<(&MsbnAuftrag, &Wechselort, &Ausbau), WorkflowError> {
    match state {
        MsbnState::Bestaetigt {
            auftrag,
            wechsel: Some(wechsel),
            ausbau: Some(ausbau),
            ..
        } => Ok((auftrag, wechsel, ausbau)),
        _ => Err(WorkflowError::rejected(
            "record the Ausbau of a confirmed Gerätewechselabsicht first",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesendet(pid: u32) -> MsbnState {
        let out = WimGeraeteubernahmeMsbnWorkflow::handle(
            &MsbnState::New,
            MsbnCommand::SendAuftrag {
                auftrag: MsbnAuftrag {
                    pid: Pruefidentifikator::new(pid).expect("pid"),
                    msbn: MarktpartnerCode::new("9900357000004"),
                    msba: MarktpartnerCode::new("9900555000005"),
                    dokumentennummer: "GWA-1".to_owned(),
                },
                payload: serde_json::json!({ "umfang": "Z58" }),
            },
        )
        .expect("sent");
        assert_eq!(out.outbox[0].payload["document_id"], "GWA-1");
        assert_eq!(out.outbox[0].payload["umfang"], "Z58");
        // The entry reads back as the ORDERS' typed payload.
        use mako_engine::payload::OutboundPayload as _;
        let typed = OrdersPayload::from_payload(&out.outbox[0].payload).expect("an ORDERS payload");
        assert!(typed.message_ref.is_none());
        out.events
            .iter()
            .fold(MsbnState::New, WimGeraeteubernahmeMsbnWorkflow::apply)
    }

    /// A column field the ORDERS does not declare is refused at the command —
    /// it would otherwise reach no segment.
    #[test]
    fn an_undeclared_column_field_is_refused_at_the_command() {
        let err = WimGeraeteubernahmeMsbnWorkflow::handle(
            &MsbnState::New,
            MsbnCommand::SendAuftrag {
                auftrag: MsbnAuftrag {
                    pid: Pruefidentifikator::new(ABSICHT_PID).expect("pid"),
                    msbn: MarktpartnerCode::new("9900357000004"),
                    msba: MarktpartnerCode::new("9900555000005"),
                    dokumentennummer: "GWA-1".to_owned(),
                },
                payload: serde_json::json!({ "umfang": "Z58", "termin": "20260401" }),
            },
        )
        .expect_err("termin is no ORDERS field");
        assert!(err.to_string().contains("termin"), "{err}");
    }

    fn antwort(pid: u32, code: &str, eigentuemer: Option<&str>) -> MsbnCommand {
        MsbnCommand::ReceiveAntwort {
            antwort: MsbaAntwort {
                pid: Pruefidentifikator::new(pid).expect("pid"),
                original: MsbnAuftrag {
                    pid: Pruefidentifikator::new(beantwortet(pid).unwrap().0).unwrap(),
                    msbn: MarktpartnerCode::new("9900357000004"),
                    msba: MarktpartnerCode::new("9900555000005"),
                    dokumentennummer: "GWA-1".to_owned(),
                },
                antwortcode: Some(code.to_owned()),
                codeliste: Some("S_0066".to_owned()),
                eigentuemer: eigentuemer.map(MarktpartnerCode::new),
                document_number: "ANSWER-1".to_owned(),
                content_digest: "answer-content".into(),
            },
        }
    }

    /// A 19016 `Z07` ends the Gerätewechselabsicht Abgelehnt naming the
    /// Eigentümer; a 19001 does not answer a 17009.
    #[test]
    fn a_19016_ends_the_absicht_abgelehnt_naming_the_eigentuemer() {
        let state = gesendet(ABSICHT_PID);
        assert!(
            WimGeraeteubernahmeMsbnWorkflow::handle(&state, antwort(19_001, "Z13", None)).is_err()
        );
        let out = WimGeraeteubernahmeMsbnWorkflow::handle(
            &state,
            antwort(19_016, "Z07", Some("9900777000002")),
        )
        .expect("received");
        assert_eq!(
            out.events[0].antwort().map(|a| a.code),
            Some("Z07".to_owned())
        );
        let ende = out
            .events
            .iter()
            .fold(state, WimGeraeteubernahmeMsbnWorkflow::apply);
        assert!(
            matches!(&ende, MsbnState::Abgelehnt { antwort, .. }
                if antwort.eigentuemer.as_ref().map(MarktpartnerCode::as_str) == Some("9900777000002")),
            "{ende:?}"
        );
    }

    #[test]
    fn receiving_an_answer_requires_the_complete_sent_order() {
        let state = gesendet(BESTELLUNG_PID);
        let MsbnCommand::ReceiveAntwort { antwort: matching } = antwort(19_001, "Z13", None) else {
            unreachable!()
        };
        let original = &matching.original;
        for different in [
            MsbnAuftrag {
                msbn: original.msba.clone(),
                ..original.clone()
            },
            MsbnAuftrag {
                msba: original.msbn.clone(),
                ..original.clone()
            },
            MsbnAuftrag {
                dokumentennummer: "another-order".into(),
                ..original.clone()
            },
            MsbnAuftrag {
                pid: Pruefidentifikator::new(ABSICHT_PID).unwrap(),
                ..original.clone()
            },
        ] {
            let mismatch = MsbaAntwort {
                original: different,
                ..matching.clone()
            };
            assert!(
                WimGeraeteubernahmeMsbnWorkflow::handle(
                    &state,
                    MsbnCommand::ReceiveAntwort { antwort: mismatch }
                )
                .is_err()
            );
        }
    }

    /// A 19001 confirms the Bestellung.
    #[test]
    fn a_19001_confirms_the_bestellung() {
        let state = gesendet(BESTELLUNG_PID);
        let out = WimGeraeteubernahmeMsbnWorkflow::handle(&state, antwort(19_001, "Z13", None))
            .expect("received");
        let ende = out
            .events
            .iter()
            .fold(state, WimGeraeteubernahmeMsbnWorkflow::apply);
        assert!(matches!(ende, MsbnState::Bestaetigt { .. }));
    }

    fn bestaetigte_absicht(sparte: &str) -> MsbnState {
        let out = WimGeraeteubernahmeMsbnWorkflow::handle(
            &MsbnState::New,
            MsbnCommand::SendAuftrag {
                auftrag: MsbnAuftrag {
                    pid: Pruefidentifikator::new(ABSICHT_PID).expect("pid"),
                    msbn: MarktpartnerCode::new("9900357000004"),
                    msba: MarktpartnerCode::new("9900555000005"),
                    dokumentennummer: "GWA-1".to_owned(),
                },
                payload: serde_json::json!({
                    "umfang": "Z58",
                    "location": "DE0001000001234567890000000000001",
                    "sparte": sparte,
                }),
            },
        )
        .expect("sent");
        let state = out
            .events
            .iter()
            .fold(MsbnState::New, WimGeraeteubernahmeMsbnWorkflow::apply);
        let out = WimGeraeteubernahmeMsbnWorkflow::handle(&state, antwort(19_015, "ZB5", None))
            .expect("confirmed");
        out.events
            .iter()
            .fold(state, WimGeraeteubernahmeMsbnWorkflow::apply)
    }

    fn deadline(label: &str, due: OffsetDateTime) -> Deadline {
        let tenant = mako_engine::ids::TenantId::from_tenant("t");
        let process = mako_engine::ids::ProcessId::new();
        Deadline::new(
            mako_engine::ids::StreamId::for_process(tenant, &process),
            process,
            tenant,
            mako_engine::version::WorkflowId::new(WORKFLOW_NAME, "FV2026-04-01"),
            label,
            due,
        )
    }

    /// Recording the Ausbau arms the 21036 window at the end of the 3. WT
    /// after it and the Zählerstand window of the 17009's Sparte (WiM Teil 1
    /// Kap. 3.1.2 Nr. 5–6; AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 5–6). An unsent
    /// 21036 fires; a sent one does not.
    #[test]
    fn an_unsent_21036_fires_after_the_third_werktag() {
        // Friday 2026-11-06, 10:00 Berlin: the 3. WT after is Wednesday 11-11.
        let removed_at = time::macros::datetime!(2026-11-06 09:00 UTC);
        for (sparte, pid, bis) in [
            ("strom", 13_017, time::macros::date!(2026 - 12 - 01)),
            ("gas", 13_002, time::macros::date!(2026 - 11 - 17)),
        ] {
            let state = bestaetigte_absicht(sparte);
            let out = WimGeraeteubernahmeMsbnWorkflow::handle(
                &state,
                MsbnCommand::ErfasseAusbau { removed_at },
            )
            .expect("recorded");
            let labels: Vec<_> = out.deadlines.iter().map(|d| d.label.as_str()).collect();
            assert_eq!(
                labels,
                [AUSBAU_MELDUNG_LABEL, ZAEHLERSTAND_LABEL],
                "{sparte}"
            );
            let MsbnEvent::AusbauErfasst { ausbau } = &out.events[0] else {
                panic!("{:?}", out.events)
            };
            assert_eq!(ausbau.meldung_bis, time::macros::date!(2026 - 11 - 11));
            assert_eq!(
                (ausbau.zaehlerstand_pid, ausbau.zaehlerstand_bis),
                (pid, bis),
                "{sparte}"
            );
            assert_eq!(
                out.deadlines[0].due_at,
                mako_fristen::end_of_day_berlin(time::macros::date!(2026 - 11 - 11))
            );
            let state = out
                .events
                .iter()
                .fold(state, WimGeraeteubernahmeMsbnWorkflow::apply);
            let fired = deadline(AUSBAU_MELDUNG_LABEL, out.deadlines[0].due_at);
            let cmd = WimGeraeteubernahmeMsbnWorkflow::on_deadline(&fired, &state)
                .expect("an unsent 21036 is a lapse");
            let lapsed = WimGeraeteubernahmeMsbnWorkflow::handle(&state, cmd).expect("lapse");
            assert!(
                matches!(&lapsed.events[0], MsbnEvent::FristVersaeumt { label, .. } if &**label == AUSBAU_MELDUNG_LABEL)
            );

            let sent = WimGeraeteubernahmeMsbnWorkflow::handle(
                &state,
                MsbnCommand::MeldeAusbau {
                    dokumentennummer: "AUSBAU-1".into(),
                },
            )
            .expect("21036 sent");
            let payload = &sent.outbox[0].payload;
            assert_eq!(payload["pid"], AUSBAU_PID);
            assert_eq!(payload["melo"], "DE0001000001234567890000000000001");
            let state = sent
                .events
                .iter()
                .fold(state, WimGeraeteubernahmeMsbnWorkflow::apply);
            assert!(WimGeraeteubernahmeMsbnWorkflow::on_deadline(&fired, &state).is_none());
            let reading = deadline(ZAEHLERSTAND_LABEL, out.deadlines[1].due_at);
            assert!(WimGeraeteubernahmeMsbnWorkflow::on_deadline(&reading, &state).is_some());
        }
    }

    /// The Ausbau belongs to a confirmed Gerätewechselabsicht only.
    #[test]
    fn an_ausbau_needs_a_confirmed_absicht() {
        let at = time::macros::datetime!(2026-11-06 09:00 UTC);
        let open = gesendet(ABSICHT_PID);
        assert!(
            WimGeraeteubernahmeMsbnWorkflow::handle(
                &open,
                MsbnCommand::ErfasseAusbau { removed_at: at }
            )
            .is_err()
        );
        let bestellung = gesendet(BESTELLUNG_PID);
        let out =
            WimGeraeteubernahmeMsbnWorkflow::handle(&bestellung, antwort(19_001, "Z13", None))
                .unwrap();
        let bestellung = out
            .events
            .iter()
            .fold(bestellung, WimGeraeteubernahmeMsbnWorkflow::apply);
        assert!(
            WimGeraeteubernahmeMsbnWorkflow::handle(
                &bestellung,
                MsbnCommand::ErfasseAusbau { removed_at: at }
            )
            .is_err()
        );
    }
}
