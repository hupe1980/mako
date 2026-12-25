//! The Lieferant withdraws its own unanswered Anfrage (UTILMD 55022) and
//! records the receiver's answer (55023 / 55024) on the Anfrage it addresses.
//!
//! GPKE Teil 4 Kap. 5 (BK6-22-024 Anlage 1d) admits the Stornierung only while
//! „auslösende Meldung wurde noch nicht beantwortet", so the request is
//! refused once the Anfrage has its answer. The 55022 names the Anfrage's
//! `SG4 IDE+24` in `SG6 RFF+ACW`, and its `BGM` DE 1001 is the category of the
//! Anfrage — „Code ist gemäß der Kategorie der zu stornierenden Meldung zu
//! wählen" (UTILMD AHB Strom 2.2 Kap. 9.6, Bedingung `[500]`). A 55023 ends
//! the Anfrage; a 55024 leaves it open for the answer it still awaits.

use crate::lf_anmeldung::{
    ABMELDUNG_PID, KUENDIGUNG_PID, LfAnmeldungEvent as Event, LfAnmeldungState as State,
};
use crate::stornierung::{ABLEHNUNG_CODELISTE, BESTAETIGUNG_CODELISTE};
use mako_engine::{
    error::WorkflowError,
    outbox::PendingOutbox,
    payload::UtilmdPayload,
    types::{MessageRef, Pruefidentifikator},
    workflow::WorkflowOutput,
};

/// „Anfrage nach Stornierung".
pub const ANFRAGE_PID: u32 = 55_022;
/// „Bestätigung Anfrage Stornierung".
pub const BESTAETIGUNG_PID: u32 = 55_023;
/// „Ablehnung Anfrage Stornierung".
pub const ABLEHNUNG_PID: u32 = 55_024;
/// The answers routed to the Lieferant's own Anfrage.
pub const ANTWORT_PIDS_LF: &[u32] = &[BESTAETIGUNG_PID, ABLEHNUNG_PID];

/// `BGM` DE 1001 of a Stornierung of the Anfrage `pid`: `E02` Abmeldungen,
/// `E35` Kündigung, `E01` Anmeldungen.
#[must_use]
pub fn kategorie(pid: u32) -> &'static str {
    match pid {
        ABMELDUNG_PID => "E02",
        KUENDIGUNG_PID => "E35",
        _ => "E01",
    }
}

/// Address of the answer to a 55022: the Lieferant that sent it, its
/// receiver, the `BGM` category both documents share and the 55022's
/// `SG4 IDE+24`, which the answer names in `SG6 RFF+TN`.
#[must_use]
pub fn antwort_key(lf: &str, empfaenger: &str, kategorie: &str, vorgangsnummer: &str) -> String {
    format!(
        "gpke-lf-stornierung:{}",
        serde_json::json!([lf, empfaenger, kategorie, vorgangsnummer])
    )
}

/// The Codeliste a Stornierungsantwort answers from.
#[must_use]
pub fn codeliste(pid: u32) -> Option<&'static str> {
    match pid {
        BESTAETIGUNG_PID => Some(BESTAETIGUNG_CODELISTE),
        ABLEHNUNG_PID => Some(ABLEHNUNG_CODELISTE),
        _ => None,
    }
}

/// A 55022 the Lieferant sent, and the answer to it once received.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stornierung {
    /// `BGM` DE 1004 of the 55022.
    pub dokument: String,
    /// `SG4 IDE+24` of the 55022, which the answer names in `SG6 RFF+TN`.
    pub vorgangsnummer: String,
    /// The answer, kept so a redelivered one is recognised. A later
    /// Stornierung replaces this one; the event log keeps both.
    pub antwort: Option<StornoAntwort>,
}

/// The receiver's decision on a 55022.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StornoAntwort {
    /// 55023 or 55024.
    pub pid: Pruefidentifikator,
    /// `SG6 RFF+TN` — the 55022's Vorgangsnummer.
    pub referenz: String,
    /// `SG4 STS+E01` DE 9013.
    pub code: String,
    /// `SG4 FTX+ACB`, Muss beside `E14`.
    pub bemerkung: Option<String>,
}

pub(crate) fn anfragen(
    state: &State,
    dokument: String,
    vorgangsnummer: String,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let State::Pending(data) = state else {
        return Err(WorkflowError::rejected(
            "only an unanswered Anfrage is storniert (GPKE Teil 4 Kap. 5)",
        ));
    };
    if dokument.trim().is_empty() || vorgangsnummer.trim().is_empty() {
        return Err(WorkflowError::rejected(
            "the Stornierung requires a BGM number and an SG4 IDE+24",
        ));
    }
    if data
        .stornierung
        .as_ref()
        .is_some_and(|s| s.antwort.is_none())
    {
        return Err(WorkflowError::rejected(
            "the Anfrage already awaits the answer to a Stornierung",
        ));
    }
    let outbox = PendingOutbox::typed(
        data.receiver.as_str(),
        &UtilmdPayload {
            pid: ANFRAGE_PID,
            sender: data.sender.as_str().into(),
            receiver: Some(data.receiver.as_str().into()),
            document_number: Some(dokument.clone()),
            vorgangsnummer: Some(vorgangsnummer.clone()),
            cancelled_transaction: Some(data.vorgangsnummer.clone()),
            transaktionsgrund: Some("E05".into()),
            document_code: Some(kategorie(data.pruefidentifikator.as_u32()).into()),
            ..Default::default()
        },
    );
    Ok(WorkflowOutput::with_outbox(
        vec![Event::StornierungAngefragt {
            dokument,
            vorgangsnummer,
        }],
        vec![outbox],
    ))
}

pub(crate) fn beantworten(
    state: &State,
    antwort: StornoAntwort,
    response_ref: MessageRef,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let offen = state
        .stornierung()
        .filter(|s| s.vorgangsnummer == antwort.referenz)
        .ok_or_else(|| {
            WorkflowError::rejected("the answer names no Stornierung this Anfrage sent")
        })?;
    if let Some(recorded) = &offen.antwort {
        return if recorded == &antwort {
            Ok(WorkflowOutput::events(vec![]))
        } else {
            Err(WorkflowError::rejected(
                "the Stornierung has a different recorded answer",
            ))
        };
    }
    match (antwort.pid.as_u32(), antwort.code.as_str()) {
        (BESTAETIGUNG_PID, "E15") if matches!(state, State::Pending(_)) => {}
        (ABLEHNUNG_PID, "Z14" | "ZE1") => {}
        (ABLEHNUNG_PID, "E14")
            if antwort
                .bemerkung
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()) => {}
        _ => {
            return Err(WorkflowError::rejected(
                "the answer's code is not one its column admits for this Anfrage",
            ));
        }
    }
    let mut outbox = Vec::new();
    if let (BESTAETIGUNG_PID, State::Pending(data)) = (antwort.pid.as_u32(), state) {
        let mut completed = serde_json::json!({
            "pid": BESTAETIGUNG_PID,
            "malo_id": data.location_id.as_str(),
            "process_date": data.process_date,
            "accepted": true,
            "outcome": "cancelled",
            "antwortcode": antwort.code,
            "codeliste": BESTAETIGUNG_CODELISTE,
        });
        if kategorie(data.pruefidentifikator.as_u32()) == "E01" {
            completed["new_supplier"] = data.sender.as_str().into();
        }
        outbox.push(PendingOutbox::new("ProcessCompleted", "", completed));
    }
    Ok(WorkflowOutput::with_outbox(
        vec![Event::StornierungBeantwortet {
            antwort,
            response_ref,
        }],
        outbox,
    ))
}
