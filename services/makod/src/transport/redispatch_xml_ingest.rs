//! Redispatch 2.0 XML ingest — the AS4 XML leg of the transport boundary.
//!
//! Mirrors the EDIFACT pipeline (`edi-energy` → `PidRouter` → dispatcher):
//! `redispatch-xml` parses and validates the nine BDEW document types, the
//! canonical [`document_kind`] mapping picks the workflow, and the same
//! `spawn_or_resume` machinery executes the command — with the regulatory
//! deadlines registered atomically at spawn:
//!
//! | Document | Command | Deadlines at spawn |
//! |---|---|---|
//! | `ActivationDocument` (ACO) | `ReceiveAco` | response window (Betreiberfrist) + [`ACK_FRIST`] |
//! | `Stammdaten` | `Receive` | [`ACK_FRIST`] + forward window (Betreiberfrist) |
//! | 6 ack-forward documents | `Receive` | [`ACK_FRIST`] |
//! | `AcknowledgementDocument` | `ReceiveAck` via correlation | — |
//!
//! # Where the numbers come from
//!
//! Every acknowledgement window is [`ACK_FRIST`] — **3 minutes**, „unverzüglich,
//! jedoch spätestens 3 Minuten nach Erhalt der Übertragungsdatei"
//! (`AcknowledgementDocument` FB 1.0g). The constant is read from
//! `mako-redispatch` rather than restated here, so the two cannot drift apart.
//! A 6- or 24-hour window would fire hundreds of times later than the
//! obligation it watches.
//!
//! The Statusanfrage label armed here, `statusanfrage::ACK_WINDOW_LABEL`, is the
//! acknowledgement too. The 24-hour figure often quoted for it was the window
//! for *answering* a Statusanfrage, which has no published source under the
//! current regime (BK6-23-241 repealed BK6-20-059 Tz. 1, BK6-20-060 and
//! BK6-20-061; the replacing Prozessbeschreibungen of Tz. 7 are not published),
//! so nothing is armed for it.
//!
//! The two windows that are *not* Fristen — the ACO response window and the
//! Stammdaten forward window — are [`Betreiberfristen`]: operator-configured,
//! defaulted to the repealed BK6-20-05x figures, which the market ran on until
//! 30.06.2026. They are read from `historisch()` so the code says which they
//! are; a deployment with its own Prozessbeschreibung replaces them.
//!
//! The ACO's `Abwicklung` defaults to **Aufforderungsfall/Sollwert** — the
//! strict case (response window enforced); defaulting to the lenient case
//! would silently disable a hard real-time deadline.

use mako_engine::error::EngineError;
use mako_redispatch::aktivierung::{
    ACK_WINDOW_LABEL as AKT_ACK_WINDOW, ACTIVATION_RESPONSE_WINDOW_LABEL, Abrufart, Abwicklung,
    AktivierungCommand, AktivierungWorkflow,
};
use mako_redispatch::eiv::abruf::ANTWORTFENSTER_LABEL as EIV_ANTWORTFENSTER;
use mako_redispatch::fristen::{ACK_FRIST, Betreiberfristen};
use mako_redispatch::stammdaten::{
    ACK_WINDOW_LABEL as SD_ACK_WINDOW, FORWARD_WINDOW_LABEL as SD_FORWARD_WINDOW,
    StammdatenWorkflow,
};
use mako_redispatch::{RedispatchDocumentKind, ack_forward, eiv};
use redispatch_xml::Document;
use redispatch_xml::documents::DocumentType;
use time::{Duration, OffsetDateTime};

use crate::ingest_dispatcher::{EdifactIngestDispatcher, Inbound, IngestOutcome};

/// Canonical `DocumentType → RedispatchDocumentKind` mapping.
///
/// Lives here — at the transport boundary — because makod is the only crate
/// that depends on both halves; the engine stays format-agnostic (like
/// mako-gpke/mako-wim/mako-mabis vs. `edi-energy`). Exhaustive by
/// construction: a tenth document type in `redispatch-xml` fails compilation
/// here instead of silently never routing.
#[must_use]
pub fn document_kind(dt: DocumentType) -> RedispatchDocumentKind {
    match dt {
        DocumentType::Activation => RedispatchDocumentKind::Activation,
        DocumentType::PlannedResourceSchedule => RedispatchDocumentKind::PlannedResourceSchedule,
        DocumentType::Acknowledgement => RedispatchDocumentKind::Acknowledgement,
        DocumentType::Stammdaten => RedispatchDocumentKind::Stammdaten,
        DocumentType::StatusRequest => RedispatchDocumentKind::StatusRequest,
        DocumentType::Unavailability => RedispatchDocumentKind::Unavailability,
        DocumentType::Kaskade => RedispatchDocumentKind::Kaskade,
        DocumentType::NetworkConstraint => RedispatchDocumentKind::NetworkConstraint,
        DocumentType::Kostenblatt => RedispatchDocumentKind::Kostenblatt,
    }
}

/// The windows that are the operator's own rather than a Frist.
///
/// `historisch()` is the BK6-20-05x default; the decisions that set those
/// figures are repealed (BK6-23-241 Tz. 1/3/4) and their replacements are not
/// published, so these are configuration wearing a documented default — not a
/// regulatory obligation, and deliberately not spelled as bare literals next to
/// the sourced [`ACK_FRIST`].
const BETREIBERFRISTEN: Betreiberfristen = Betreiberfristen::historisch();

/// When the `AcknowledgementDocument` for a transfer file received at `now` is
/// due.
///
/// One helper for all eight document types because it is one obligation: the
/// receiver of the Übertragungsdatei answers its *syntax* within [`ACK_FRIST`],
/// whatever business document it carried.
fn ack_deadline(now: OffsetDateTime) -> OffsetDateTime {
    now + ACK_FRIST
}

/// How long a VNB has to forward received `Stammdaten` upstream.
///
/// A Betreiberfrist counted in Werktage; taken here as calendar days, which is
/// the earliest it can fall due and therefore never later than the obligation.
fn stammdaten_forward_window() -> Duration {
    Duration::days(i64::from(
        BETREIBERFRISTEN.stammdaten_weiterleitung_werktage,
    ))
}

/// Sniff: does this AS4 payload look like an XML document (vs EDIFACT)?
#[must_use]
pub fn looks_like_xml(payload: &[u8]) -> bool {
    payload
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'<')
}

/// Parse, validate, and dispatch one Redispatch XML document.
///
/// # Errors
///
/// Engine errors bubble up; parse/validation failures are returned as
/// `IngestOutcome::Skipped` with the reason so the AS4 handler can
/// dead-letter them (the document was received — it must not vanish).
pub async fn dispatch_redispatch_xml(
    dispatcher: &EdifactIngestDispatcher,
    payload: &[u8],
    received_at: OffsetDateTime,
    receipt_key: Option<&str>,
) -> Result<IngestOutcome, EngineError> {
    let doc = match redispatch_xml::parse_and_validate(payload) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "redispatch-xml ingest: parse/validation failed");
            return Ok(IngestOutcome::Skipped {
                workflow_name: "redispatch-xml",
                reason: "xml_parse_or_validation_failed",
            });
        }
    };
    let kind = document_kind(doc.document_type());
    let now = received_at;
    let mut inbound = Inbound::without_aperak(now);
    inbound.receipt_key = receipt_key;
    let _guard = if let Some(key) = receipt_key {
        match dispatcher.claim_receipt(key).await? {
            Ok(guard) => Some(guard),
            Err(duplicate) => return Ok(duplicate),
        }
    } else {
        None
    };

    // The receiver's role decides which side of the deployment answers: a
    // document addressed to the Einsatzverantwortlichen (`A27`) never reaches
    // a Netzbetreiber workflow, whatever its type.
    if eiv::an_eiv_adressiert(doc.receiver_role()) {
        return dispatch_an_eiv(dispatcher, &doc, inbound).await;
    }

    match (&doc, kind) {
        (Document::Activation(d), _) => {
            let mrid = d.document_identification.v.as_str().to_owned();
            let ts = d.time_series.first();
            // Ordered MW: the maximum quarter-hour quantity of the first
            // time series — the activation's peak instruction.
            let ordered_mw = ts
                .and_then(|ts| {
                    ts.period
                        .intervals
                        .iter()
                        .map(|i| i.qty.v.value())
                        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                })
                .unwrap_or(0.0);
            let resource_id = ts
                .map(|ts| ts.resource_object.v.clone())
                .unwrap_or_default();
            let cmd = AktivierungCommand::ReceiveAco {
                mrid: mrid.clone(),
                // Strict default — see module docs.
                abwicklung: Abwicklung::Aufforderungsfall {
                    abrufart: Abrufart::Sollwert,
                },
                ordered_mw,
                resource_id,
                period: d.activation_time_interval.v.to_string(),
                sender: d.sender_identification.v.as_str().to_owned(),
                receiver: d.receiver_identification.v.as_str().to_owned(),
                received_at: now
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
            };
            dispatcher
                .spawn_or_resume_redispatch::<AktivierungWorkflow>(
                    inbound,
                    &mrid,
                    mako_redispatch::aktivierung::WORKFLOW_NAME,
                    cmd,
                    &[
                        (
                            ACTIVATION_RESPONSE_WINDOW_LABEL,
                            now + BETREIBERFRISTEN.aktivierung_antwort,
                        ),
                        (AKT_ACK_WINDOW, ack_deadline(now)),
                    ],
                )
                .await
        }

        (Document::Acknowledgement(d), _) => {
            let Some(recv_id) = d
                .receiving_document_identification
                .as_ref()
                .map(|a| a.v.as_str().to_owned())
            else {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: mako_redispatch::aktivierung::WORKFLOW_NAME,
                    reason: "ack_without_receiving_document_identification",
                });
            };
            let cmd = AktivierungCommand::ReceiveAck {
                ack_mrid: d.document_identification.v.as_str().to_owned(),
                acknowledged_mrid: recv_id.clone(),
                reason_code: String::new(),
            };
            // Correlation delivery: the process is registered under the MRID
            // of the document being acknowledged.
            dispatcher
                .resume_redispatch::<AktivierungWorkflow>(
                    inbound,
                    &recv_id,
                    mako_redispatch::aktivierung::WORKFLOW_NAME,
                    cmd,
                )
                .await
        }

        (Document::Stammdaten(d), _) => {
            let mrid = d.document_identification.as_str().to_owned();
            let cmd = mako_redispatch::stammdaten::StammdatenCommand::Receive {
                mrid: mrid.clone(),
                sender: d.sender.code.as_str().to_owned(),
                receiver: d.empfaenger.code.as_str().to_owned(),
                doc_type: format!("{:?}", d.document_type),
                anlagen_count: u32::try_from(d.sr_objekte.len()).unwrap_or(u32::MAX),
                received_at: now
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
            };
            dispatcher
                .spawn_or_resume_redispatch::<StammdatenWorkflow>(
                    inbound,
                    &mrid,
                    mako_redispatch::stammdaten::WORKFLOW_NAME,
                    cmd,
                    &[
                        (SD_ACK_WINDOW, ack_deadline(now)),
                        // Werktage as calendar days — a next-day floor. The
                        // Werktage calendar refinement lives with the scheduler.
                        (SD_FORWARD_WINDOW, now + stammdaten_forward_window()),
                    ],
                )
                .await
        }

        // The six ack-forward documents share one command shape.
        (doc, kind) => {
            // One window for all six: every one of these labels is an
            // `AcknowledgementDocument` window, and that Frist is the same
            // 3 minutes whatever document the transfer file carried.
            let (workflow_name, ack_label) = match kind {
                RedispatchDocumentKind::Unavailability => (
                    ack_forward::verfuegbarkeit::WORKFLOW_NAME,
                    ack_forward::verfuegbarkeit::ACK_WINDOW_LABEL,
                ),
                RedispatchDocumentKind::NetworkConstraint => (
                    ack_forward::netzengpass::WORKFLOW_NAME,
                    ack_forward::netzengpass::ACK_WINDOW_LABEL,
                ),
                RedispatchDocumentKind::Kaskade => (
                    ack_forward::kaskade::WORKFLOW_NAME,
                    ack_forward::kaskade::ACK_WINDOW_LABEL,
                ),
                RedispatchDocumentKind::PlannedResourceSchedule => (
                    ack_forward::planungsdaten::WORKFLOW_NAME,
                    ack_forward::planungsdaten::ACK_WINDOW_LABEL,
                ),
                RedispatchDocumentKind::StatusRequest => (
                    ack_forward::statusanfrage::WORKFLOW_NAME,
                    ack_forward::statusanfrage::ACK_WINDOW_LABEL,
                ),
                RedispatchDocumentKind::Kostenblatt => (
                    ack_forward::kostenblatt::WORKFLOW_NAME,
                    ack_forward::kostenblatt::ACK_WINDOW_LABEL,
                ),
                _ => {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: "redispatch-xml",
                        reason: "unroutable_document_kind",
                    });
                }
            };
            let mrid = doc.mrid().to_owned();
            let cmd = ack_forward::AckForwardCommand::Receive {
                mrid: mrid.clone(),
                doc_type: format!("{kind:?}"),
                sender: doc.sender_id().to_owned(),
                receiver: doc.receiver_id().to_owned(),
                received_at: now
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
            };
            dispatch_ack_forward(
                dispatcher,
                inbound,
                kind,
                &mrid,
                workflow_name,
                cmd,
                ack_label,
            )
            .await
        }
    }
}

/// A document addressed to the Einsatzverantwortlichen.
///
/// The activation (`A96`) opens an [`eiv::AbrufWorkflow`] process held for a
/// person's decision, with the operator's answer window armed in the spawn. An `AcknowledgementDocument`
/// answers one of the EIV's own sendings and is delivered by correlation.
/// Anything else addressed to the EIV has no workflow and is skipped, which
/// dead-letters it — it is not handed to the Netzbetreiber side.
async fn dispatch_an_eiv(
    dispatcher: &EdifactIngestDispatcher,
    doc: &Document,
    inbound: Inbound<'_>,
) -> Result<IngestOutcome, EngineError> {
    let now = inbound.received_at;
    let Some(antwortfenster) = dispatcher.eiv_antwortfenster() else {
        return Ok(IngestOutcome::Skipped {
            workflow_name: eiv::abruf::WORKFLOW_NAME,
            reason: "addressed_to_the_eiv_which_this_deployment_is_not",
        });
    };
    let received_at = now
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    match doc {
        Document::Activation(d) if doc.type_code() == Some(eiv::abruf::ABRUF_DOKUMENTTYP) => {
            let mrid = d.document_identification.v.as_str().to_owned();
            let eingang = eiv::AbrufEingang {
                mrid: mrid.clone(),
                sender: d.sender_identification.v.as_str().to_owned(),
                empfaenger: d.receiver_identification.v.as_str().to_owned(),
                ressourcen: d
                    .time_series
                    .iter()
                    .map(|ts| ts.resource_object.v.clone())
                    .collect(),
                zeitraum: d.activation_time_interval.v.to_string(),
                eingegangen_at: received_at,
            };
            dispatcher
                .spawn_or_resume_redispatch::<eiv::AbrufWorkflow>(
                    inbound,
                    &mrid,
                    eiv::abruf::WORKFLOW_NAME,
                    eiv::AbrufCommand::Empfangen(eingang),
                    &[(EIV_ANTWORTFENSTER, now + antwortfenster)],
                )
                .await
        }
        Document::Acknowledgement(d) => {
            let Some(quittierte_mrid) = d
                .receiving_document_identification
                .as_ref()
                .map(|a| a.v.as_str().to_owned())
            else {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: eiv::abruf::WORKFLOW_NAME,
                    reason: "ack_without_receiving_document_identification",
                });
            };
            let quittung = eiv_quittung(d);
            dispatch_eiv_quittung(dispatcher, inbound, quittung, &quittierte_mrid).await
        }
        _ => Ok(IngestOutcome::Skipped {
            workflow_name: eiv::abruf::WORKFLOW_NAME,
            reason: "no_eiv_workflow_for_this_document",
        }),
    }
}

/// An `AcknowledgementDocument` as the EIV workflows read it: accepted when
/// it carries `A01` and no `A02` (`AcknowledgementDocument` FB 1.0g S. 14).
struct EivQuittung {
    ack_mrid: String,
    angenommen: bool,
    gruende: Vec<eiv::Quittungsgrund>,
}

fn eiv_quittung(d: &redispatch_xml::AcknowledgementDocument) -> EivQuittung {
    use redispatch_xml::documents::acknowledgement::AckReasonCode;
    let codes: Vec<AckReasonCode> = d.reasons.iter().map(|r| r.code.v).collect();
    EivQuittung {
        ack_mrid: d.document_identification.v.as_str().to_owned(),
        angenommen: codes.contains(&AckReasonCode::FullyAccepted)
            && !codes.contains(&AckReasonCode::FullyRejected),
        gruende: d
            .reasons
            .iter()
            .chain(
                d.time_series_rejections
                    .iter()
                    .flat_map(|t| t.reasons.iter()),
            )
            .map(|r| eiv::Quittungsgrund {
                code: r.code.v.code().to_owned(),
                text: r.text.clone(),
            })
            .collect(),
    }
}

/// Deliver an acknowledgement to the EIV process that sent the document it
/// answers: the first of the EIV workflows holding that document's mRID.
async fn dispatch_eiv_quittung(
    dispatcher: &EdifactIngestDispatcher,
    inbound: Inbound<'_>,
    q: EivQuittung,
    quittierte_mrid: &str,
) -> Result<IngestOutcome, EngineError> {
    let sendung = || eiv::SendungCommand::QuittungEmpfangen {
        ack_mrid: q.ack_mrid.clone(),
        quittierte_mrid: quittierte_mrid.to_owned(),
        angenommen: q.angenommen,
        gruende: q.gruende.clone(),
    };
    let attempts = [
        dispatcher
            .resume_redispatch::<eiv::PlanungsdatenSendungWorkflow>(
                inbound,
                quittierte_mrid,
                eiv::planungsdaten::WORKFLOW_NAME,
                sendung(),
            )
            .await?,
        dispatcher
            .resume_redispatch::<eiv::NichtbeanspruchbarkeitSendungWorkflow>(
                inbound,
                quittierte_mrid,
                eiv::nichtbeanspruchbarkeit::WORKFLOW_NAME,
                sendung(),
            )
            .await?,
        dispatcher
            .resume_redispatch::<eiv::StammdatenSendungWorkflow>(
                inbound,
                quittierte_mrid,
                eiv::stammdaten::WORKFLOW_NAME,
                sendung(),
            )
            .await?,
        dispatcher
            .resume_redispatch::<eiv::KostenblattSendungWorkflow>(
                inbound,
                quittierte_mrid,
                eiv::kostenblatt::WORKFLOW_NAME,
                sendung(),
            )
            .await?,
        dispatcher
            .resume_redispatch::<eiv::AbrufWorkflow>(
                inbound,
                quittierte_mrid,
                eiv::abruf::WORKFLOW_NAME,
                eiv::AbrufCommand::QuittungEmpfangen {
                    ack_mrid: q.ack_mrid.clone(),
                    quittierte_mrid: quittierte_mrid.to_owned(),
                    angenommen: q.angenommen,
                    gruende: q.gruende.clone(),
                },
            )
            .await?,
    ];
    Ok(attempts
        .into_iter()
        .find(|o| matches!(o, IngestOutcome::Dispatched { .. }))
        .unwrap_or(IngestOutcome::Skipped {
            workflow_name: eiv::abruf::WORKFLOW_NAME,
            reason: "process_not_found",
        }))
}

/// Monomorphised dispatch for the six macro-generated ack-forward workflows.
async fn dispatch_ack_forward(
    dispatcher: &EdifactIngestDispatcher,
    inbound: Inbound<'_>,
    kind: RedispatchDocumentKind,
    key: &str,
    workflow_name: &'static str,
    cmd: ack_forward::AckForwardCommand,
    ack_label: &'static str,
) -> Result<IngestOutcome, EngineError> {
    let due = ack_deadline(inbound.received_at);
    let deadlines = [(ack_label, due)];
    match kind {
        RedispatchDocumentKind::Unavailability => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::VerfuegbarkeitWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        RedispatchDocumentKind::NetworkConstraint => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::NetzengpassWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        RedispatchDocumentKind::Kaskade => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::KaskadeWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        RedispatchDocumentKind::PlannedResourceSchedule => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::PlanungsdatenWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        RedispatchDocumentKind::StatusRequest => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::StatusanfrageWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        RedispatchDocumentKind::Kostenblatt => {
            dispatcher
                .spawn_or_resume_redispatch::<ack_forward::KostenblattWorkflow>(
                    inbound,
                    key,
                    workflow_name,
                    cmd,
                    &deadlines,
                )
                .await
        }
        _ => Ok(IngestOutcome::Skipped {
            workflow_name: "redispatch-xml",
            reason: "unroutable_document_kind",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every acknowledgement window is the sourced 3-minute Frist.
    ///
    /// This module armed `now + 6 hours` for five ack windows and `now + 24
    /// hours` for the Statusanfrage's, against a Frist of „unverzüglich, jedoch
    /// spätestens 3 Minuten" (`AcknowledgementDocument` FB 1.0g). A window 120×
    /// too long is not a lenient deadline, it is no deadline: the process it
    /// watches has been settled for hours by the time it fires, so a late
    /// `AcknowledgementDocument` was never once detected as late.
    #[test]
    fn every_acknowledgement_window_is_the_sourced_frist() {
        let now = OffsetDateTime::now_utc();
        assert_eq!(
            ack_deadline(now) - now,
            ACK_FRIST,
            "the window must be the ACK_FRIST constant, not a literal"
        );
        assert!(
            ack_deadline(now) - now <= Duration::minutes(3),
            "a window longer than 3 minutes cannot detect a late ack"
        );
    }

    /// No deadline in this module is a bare hour or minute literal.
    ///
    /// The value guard above only sees the helper. This one sees the call
    /// sites: a second window given a literal six-hour duration next to it
    /// would pass every other test in the crate, which is exactly how the
    /// 6-hour and 24-hour windows survived. The only durations this module may
    /// build itself are the Werktage of a [`Betreiberfristen`] field.
    #[test]
    fn no_deadline_in_this_module_is_a_bare_literal() {
        const SRC: &str = include_str!("redispatch_xml_ingest.rs");
        // Only the production half: the tests below name durations in order to
        // compare against them, which is the opposite of the mistake.
        let production = SRC.split("#[cfg(test)]").next().unwrap_or(SRC);
        // Assembled rather than written out, so the needle is not itself a hit.
        for unit in ["hours", "minutes", "seconds"] {
            let forbidden = &format!("Duration::{unit}(");
            assert!(
                !production.contains(forbidden),
                "{forbidden}…) restates a Frist mako-redispatch owns — arm ACK_FRIST or a Betreiberfristen field"
            );
        }
    }

    #[test]
    fn the_stammdaten_forward_window_is_the_operator_frist() {
        // Not a Frist: BK6-23-241 Tz. 4 repealed BK6-20-060 and `BilAReM`
        // Kap. 6.2.1.1 states the obligation without a countable window. The
        // number therefore has to come from the configurable Betreiberfrist,
        // so a deployment with its own Prozessbeschreibung changes one place.
        assert_eq!(
            stammdaten_forward_window(),
            Duration::days(i64::from(
                Betreiberfristen::historisch().stammdaten_weiterleitung_werktage
            ))
        );
    }

    #[test]
    fn xml_sniff_distinguishes_xml_from_edifact() {
        assert!(looks_like_xml(
            b"<?xml version=\"1.0\"?><ActivationDocument/>"
        ));
        assert!(looks_like_xml(b"  \n<Stammdaten/>"));
        assert!(!looks_like_xml(b"UNB+UNOC:3+9900123..."));
        assert!(!looks_like_xml(b""));
    }
}
