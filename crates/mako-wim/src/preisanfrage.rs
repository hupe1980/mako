//! Commercial REQOTE requests, their QUOTES offers and IFTSTA refusals.
//!
//! | Request | Offer | Requester | Service |
//! |---------|-------|-----------|---------|
//! | 35001 | 15001 | MSBN | Geräteübernahme |
//! | 35002 | 15002 | LF | Rechnungsabwicklung |
//! | 35004 | 15004 | NB or LF | Konfiguration |
//! | 35005 | 15005 | NB or LF | Änderung der Technik |
//!
//! A solicited offer identifies the request by its BGM number in SG1 RFF+AAV.
//! The MSB can refuse 35002, 35004 and 35005 with 21033 and the requester's EBD.
//! REQOTE AHB 1.2 ch. 4.1–4.5, pp. 5–29; QUOTES AHB 1.1a ch. 4.1–4.5,
//! pp. 5–35; IFTSTA AHB 2.1 ch. 6.8, pp. 36–38.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID sets ──────────────────────────────────────────────────────────────────

/// Latest voluntary offer after a new LF assignment (WiM Teil 1, chapter 3.6.3.4.2, p. 71).
pub const BILLING_OFFER_DEADLINE: &str = "wim-elected-billing-offer";

/// The assignment receipt and recorded eligibility decision that identify an elected offer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BillingOfferElection {
    /// Receiving process of the NB's 17134.
    pub assignment_id: mako_engine::ids::ProcessId,
    /// NB's order document number.
    pub assignment_reference: String,
    /// Originating NB.
    pub grid_operator: MarktpartnerCode,
    /// Addressed MSB.
    pub msb: MarktpartnerCode,
    /// Assigned LF named for this MaLo.
    pub supplier: MarktpartnerCode,
    /// Assigned Marktlokation.
    pub location: mako_engine::types::MaLo,
    /// Immutable receipt of the assignment.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: time::OffsetDateTime,
    /// Operator evidence for the new LF, equipment and contractual eligibility.
    pub eligibility_reference: String,
}

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "wim-preisanfrage";

/// Requests handled by the commercial quotation workflow.
pub const REQOTE_PIDS: &[u32] = &[35001, 35002, 35004, 35005];

/// Offers answering the commercial requests.
pub const QUOTES_PIDS: &[u32] = &[15001, 15002, 15004, 15005];

/// The answer window for a REQOTE Preisanfrage PID, in Werktage.
///
/// A view on [`mako_fristen::antwort::WIM`], which is the same table `makod`
/// registers the process deadline from and `processd` sizes its operator queue
/// by — two literals for one Frist is how the two come to disagree about
/// whether an obligation was met.
///
/// **There is no single Preisanfrage window.** The four REQOTE PIDs open four
/// different Use-Cases, each with its own source:
///
/// | PID | Use-Case | Frist | Fundstelle |
/// |---|---|---|---|
/// | 35001 | Anforderung Geräteübernahmeangebot | **4 WT** | Kap. 3.2.2 Nr. 2 |
/// | 35002 | Anfrage Rechnungsabwicklung über den LF | **5 WT** | Kap. 3.6.3.6.2 Nr. 2 |
/// | 35005 | Anfrage Angebot Änderung Technik | **5 WT** | AWH Änderung der Technik V1.1 Kap. 2.1.2 Nr. 2 |
/// | 35004 | Anfrage einer Konfiguration (GPKE Teil 3) | *unquantified* | — |
///
/// A flat window gives the Geräteübernahmeangebot a Werktag it does not have,
/// and borrowing the Beauftragung's 10 WT for 35005 lets a late Angebot run
/// five Werktage unflagged.
///
/// `None` means the window is **unknown**, never unbounded: for 35004 because
/// GPKE Teil 3 states it elsewhere, and for **35003** because that is the ESA
/// „Anfrage von Werten", which `crate::wertebestellung` owns and which must
/// never be answered with a PreisblattMessung quote.
#[must_use]
pub fn antwort_frist_werktage(request_pid: u32) -> Option<u32> {
    use mako_fristen::antwort::FristShape;
    if !REQOTE_PIDS.contains(&request_pid) {
        return None;
    }
    match mako_fristen::antwort::antwort_obligation(request_pid)?.frist {
        FristShape::EndOfWerktag(n) => Some(n),
        _ => None,
    }
}

/// Deadline label for the response window — the per-PID window of
/// [`antwort_frist_werktage`].
pub const PREISANFRAGE_DEADLINE_LABEL: &str = "wim-preisanfrage-antwort";

// ── Response PID derivation ───────────────────────────────────────────────────

/// Derive the outbound QUOTES response PID for a given REQOTE anfrage PID.
///
/// | REQOTE | QUOTES response |
/// |--------|-----------------|
/// | 35001  | 15001           |
/// | 35002  | 15002           |
/// | 35004  | 15004           |
/// | 35005  | 15005           |
#[must_use]
pub fn quotes_response_pid(reqote_pid: u32) -> Option<Pruefidentifikator> {
    let code: u32 = match reqote_pid {
        35001 => 15001,
        35002 => 15002,
        35004 => 15004,
        35005 => 15005,
        _ => return None,
    };
    Pruefidentifikator::new(code).ok()
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Original request PID and addressee of a commercial IFTSTA 21033 by EBD tree.
///
/// IFTSTA AHB 2.1, ch. 6.8, pp. 36–38, SG15 STS and RFF+AAV.
#[must_use]
pub fn refused_request(tree: &str) -> Option<(u32, mako_engine::marktrolle::Marktrolle)> {
    use mako_engine::marktrolle::Marktrolle::{Lf, Nb};
    use mako_pruefung::msb::{LF_PRICE_REQUEST_REFUSALS, NB_PRICE_REQUEST_REFUSALS};

    [
        (Lf, LF_PRICE_REQUEST_REFUSALS),
        (Nb, NB_PRICE_REQUEST_REFUSALS),
    ]
    .into_iter()
    .find_map(|(role, requests)| {
        requests
            .iter()
            .find(|(_, ebd)| *ebd == tree)
            .map(|(pid, _)| (*pid, role))
    })
}

/// The MSB's dated refusal of a price request.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PriceRequestRefusal {
    /// SG15 RFF+AAV original request.
    pub original: MessageRef,
    /// Issuing MSB.
    pub sender: MarktpartnerCode,
    /// Addressed requester.
    pub receiver: MarktpartnerCode,
    /// Optional SG14 LOC+172.
    pub location: Option<String>,
    /// German business date of DTM+137.
    pub date: time::Date,
    /// BGM DE1004 of the IFTSTA.
    pub document: MessageRef,
    /// SG15 STS DE1131 and DE9013 identify the refusal.
    pub tree: String,
    /// Refusal code in the named tree.
    pub code: String,
    /// SG25 FTX+ACB explanation.
    pub text: Option<String>,
    /// SG15 DTM+469 offered earliest start.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub earliest: Option<time::OffsetDateTime>,
    /// Received business content fingerprint, independent of UNH.
    pub digest: Option<String>,
}

impl From<edi_energy::messages::iftsta::QuotationRefusal<'_>> for PriceRequestRefusal {
    fn from(report: edi_energy::messages::iftsta::QuotationRefusal<'_>) -> Self {
        Self {
            original: MessageRef::new(report.request),
            sender: MarktpartnerCode::new(report.sender),
            receiver: MarktpartnerCode::new(report.receiver),
            location: report.location.map(str::to_owned),
            date: mako_fristen::berlin_date(report.created),
            document: MessageRef::new(report.document),
            tree: report.tree.into(),
            code: report.code.into(),
            text: report.text.map(str::to_owned),
            earliest: report.earliest,
            digest: None,
        }
    }
}

/// A complete 21033 and the decision read from those same bytes.
#[derive(Clone)]
pub struct ReviewedPriceRefusal {
    report: PriceRequestRefusal,
    wire: String,
}

impl ReviewedPriceRefusal {
    /// Verify the selected decision against its pinned IFTSTA column.
    ///
    /// # Errors
    /// Returns an error when the supplied document cannot represent one addressed 21033.
    #[must_use = "only checked refusals can be issued"]
    pub fn parse(
        wire: String,
        profile: &edi_energy::Profile,
        role: mako_engine::marktrolle::Marktrolle,
    ) -> Result<Self, WorkflowError> {
        let roles = edi_energy::profile::PartnerContext::from_roles(
            Some("MSB".into()),
            Some(role.as_code().into()),
        );
        let msg = edi_energy::builders::parse_profile_message(
            &wire,
            profile,
            mako_fristen::antwort::PRICE_REQUEST_REFUSAL_PID,
            &roles,
        )
        .map_err(|e| WorkflowError::rejected(e.to_string()))?;
        let edi_energy::AnyMessage::Iftsta(message) = msg else {
            return Err(WorkflowError::rejected(
                "the approved refusal must be IFTSTA",
            ));
        };
        let report = message.quotation_refusal().ok_or_else(|| {
            WorkflowError::rejected("expected one addressed IFTSTA request refusal")
        })?;
        Ok(Self {
            report: report.into(),
            wire,
        })
    }
}

impl PriceRequestRefusal {
    fn check(&self, data: &PreisanfrageData, issuance: time::Date) -> Result<(), WorkflowError> {
        let pid = data.pruefidentifikator.as_u32();
        if self.original != data.original.document
            || self.sender != data.receiver
            || self.receiver != data.sender
            || self
                .location
                .as_deref()
                .map_or(pid != 35005, |loc| loc != data.original.location)
        {
            return Err(WorkflowError::rejected(
                "the IFTSTA does not address the original request",
            ));
        }
        if refused_request(&self.tree).is_none_or(|(request, recipient)| {
            request != pid || data.requester_role != Some(recipient)
        }) {
            return Err(WorkflowError::rejected(
                "the refusal decision tree must match the requester's role",
            ));
        }
        let code = mako_pruefung::codes::lookup(&self.tree, &self.code);
        if code.is_none_or(|c| {
            c.ist_zustimmung() != Some(false) || c.braucht_bemerkung && self.text.is_none()
        }) || self.code == "A99"
            && self.date.max(issuance) >= mako_pruefung::codes::PRICE_REQUEST_A99_END
            || pid == 35002 && self.code == "A07" && self.earliest.is_none()
        {
            return Err(WorkflowError::rejected(
                "the refusal requires a valid code and the accompanying information",
            ));
        }
        Ok(())
    }
}

/// Events emitted by the WiM Preisanfrage workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum PreisanfrageEvent {
    /// An eligible MSB elects to offer billing to the newly assigned LF.
    BillingOfferElected(BillingOfferElection),
    /// The addressed 15002 is in the outbox.
    BillingOfferSent {
        /// BGM document number.
        document_id: String,
    },

    /// This party sent the REQOTE Anfrage (requester perspective).
    AnfrageGesendet {
        /// Authenticated requester role.
        role: mako_engine::marktrolle::Marktrolle,
        /// The request as issued.
        original: PriceRequestReference,
        /// MP-ID of this party, the requester.
        sender: MarktpartnerCode,
        /// MP-ID of the MSB asked for the Angebot.
        receiver: MarktpartnerCode,
        /// EDIFACT message reference of the outbound REQOTE.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (35001/35002/35004/35005).
        pruefidentifikator: Pruefidentifikator,
    },
    /// A REQOTE Anfrage arrived (responding MSB perspective).
    AnfrageErhalten {
        /// Role established from the original message or verified party.
        requester_role: Option<mako_engine::marktrolle::Marktrolle>,
        /// The addressed request as received.
        original: PriceRequestReference,
        /// Fingerprint of the received business document.
        digest: String,
        /// MP-ID of the requester.
        sender: MarktpartnerCode,
        /// MP-ID of the MSB receiving the Anfrage.
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (35001/35002/35004/35005).
        pruefidentifikator: Pruefidentifikator,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Outbound QUOTES response dispatched to the counterparty.
    AngebotGesendet {
        /// The offered configuration includes SG27 LIN Z67.
        #[serde(default)]
        backend_values: bool,
        /// QUOTES response PID (15001/15002/15004/15005).
        response_pid: Option<Pruefidentifikator>,
        /// EDIFACT message reference of the QUOTES response.
        message_ref: MessageRef,
    },
    /// QUOTES response received (requester perspective).
    AngebotErhalten {
        /// The offered configuration includes SG27 LIN Z67.
        #[serde(default)]
        backend_values: bool,
        /// Fingerprint of the received business document.
        digest: String,
        /// QUOTES Prüfidentifikator (15001/15002/15004/15005).
        response_pid: Pruefidentifikator,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// An addressed IFTSTA 21033 refuses the original REQOTE.
    RequestRefused(PriceRequestRefusal),
    /// A complete IFTSTA 21033 refuses the received REQOTE.
    RequestRefusalSent(PriceRequestRefusal),
    /// Process completed.
    Abgeschlossen,
    /// Process rejected.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A registered deadline expired.
    DeadlineExpired {
        /// Deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl EventPayload for PreisanfrageEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::BillingOfferElected(_) => "BillingOfferElected",
            Self::BillingOfferSent { .. } => "BillingOfferSent",
            Self::AnfrageGesendet { .. } => "PreisanfrageAnfrageGesendet",
            Self::AnfrageErhalten { .. } => "PreisanfrageAnfrageErhalten",
            Self::ValidationPassed { .. } => "PreisanfrageValidationPassed",
            Self::AngebotGesendet { .. } => "PreisanfrageAngebotGesendet",
            Self::AngebotErhalten { .. } => "PreisanfrageAngebotErhalten",
            Self::RequestRefused(_) => "PriceRequestRefused",
            Self::RequestRefusalSent(_) => "PriceRequestRefusalSent",
            Self::Abgeschlossen => "PreisanfrageAbgeschlossen",
            Self::Rejected { .. } => "PreisanfrageRejected",
            Self::DeadlineExpired { .. } => "PreisanfrageDeadlineExpired",
        }
    }

    fn antwort(&self) -> Option<mako_engine::envelope::Antwortcode> {
        match self {
            Self::RequestRefused(refusal) | Self::RequestRefusalSent(refusal) => {
                Some(mako_engine::envelope::Antwortcode::new(
                    refusal.code.clone(),
                    Some(refusal.tree.clone()),
                ))
            }
            _ => None,
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            // Only `SendReqote` emits it: the REQOTE leaves this party.
            Self::AnfrageGesendet {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            // Only `ReceiveReqote` emits it: the REQOTE arrived.
            Self::AnfrageErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AngebotGesendet {
                response_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: response_pid.map(Pruefidentifikator::as_u32),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AngebotErhalten {
                response_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(response_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::RequestRefusalSent(refusal) => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(21033),
                message_ref: Some(refusal.document.as_str().into()),
            }),
            Self::RequestRefused(refusal) => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(21033),
                message_ref: Some(refusal.document.as_str().into()),
            }),
            Self::BillingOfferSent { document_id } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(15002),
                message_ref: Some(document_id.clone()),
            }),
            Self::BillingOfferElected(_)
            | Self::ValidationPassed { .. }
            | Self::Abgeschlossen
            | Self::Rejected { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// The original BGM and addressed SG11 location of a commercial REQOTE.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PriceRequestReference {
    /// BGM DE 1004.
    pub document: MessageRef,
    /// SG11 LOC+172 under NAD+DP.
    pub location: String,
}

/// Business data captured from the REQOTE, on either side.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PreisanfrageData {
    /// Requester role established by the original instruction or dated market-party facts.
    pub requester_role: Option<mako_engine::marktrolle::Marktrolle>,
    /// Document and location of the original request.
    pub original: PriceRequestReference,
    /// Fingerprint of the received REQOTE, excluding transport references.
    pub request_digest: Option<String>,
    /// Fingerprint of the received QUOTES.
    pub offer_digest: Option<String>,
    /// Whether the accepted 15004 offers backend Typ-2 readings.
    #[serde(default)]
    pub backend_values: bool,
    /// MP-ID of the requester (the REQOTE's sender).
    pub sender: MarktpartnerCode,
    /// MP-ID of the MSB asked for the Angebot (the REQOTE's receiver).
    pub receiver: MarktpartnerCode,
    /// BDEW Prüfidentifikator (35001/35002/35004/35005).
    pub pruefidentifikator: Pruefidentifikator,
}

/// State of a WiM Preisanfrage process.
///
/// # Lifecycle
///
/// ```text
/// responder: New → Eingegangen → ValidationPassed → AngebotAusgetauscht → Abgeschlossen
///                              ↘ Rejected (failed validation)
/// requester: New → Angefragt ─────────────────────→ AngebotAusgetauscht → Abgeschlossen
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum PreisanfrageState {
    /// Elected offer awaiting dispatch.
    BillingOfferElected(BillingOfferElection),
    /// Issued offer and its originating decision.
    BillingOfferSent {
        /// Original assignment.
        election: BillingOfferElection,
        /// Issued document.
        document_id: String,
    },

    /// No events yet.
    #[default]
    New,
    /// This party sent the REQOTE and awaits the QUOTES.
    Angefragt(PreisanfrageData),
    /// REQOTE received; awaiting response.
    Eingegangen(PreisanfrageData),
    /// Validation passed; response not yet sent.
    ValidationPassed(PreisanfrageData),
    /// QUOTES response sent (responder) or received (requester).
    AngebotAusgetauscht {
        /// Data from the anfrage.
        data: PreisanfrageData,
        /// QUOTES response PID.
        response_pid: Option<Pruefidentifikator>,
    },
    /// The MSB refused the request by IFTSTA 21033.
    RequestRefused {
        /// Original addressed request.
        data: PreisanfrageData,
        /// The MSB's refusal and published reason.
        refusal: Box<PriceRequestRefusal>,
    },
    /// Process completed.
    Abgeschlossen(PreisanfrageData),
    /// Process rejected.
    Rejected {
        /// Identifies an exact redelivery after the AHB rejection.
        data: PreisanfrageData,
        /// Reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Teil 1 gives the MSB its answer window on the Preisanfrage and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<PreisanfrageState>,
    },
}

impl PreisanfrageState {
    /// The addressed price request and accepted offer details.
    #[must_use]
    pub fn request_data(&self) -> Option<&PreisanfrageData> {
        match self.offen() {
            Self::Angefragt(d)
            | Self::Eingegangen(d)
            | Self::ValidationPassed(d)
            | Self::Abgeschlossen(d)
            | Self::Rejected { data: d, .. }
            | Self::RequestRefused { data: d, .. }
            | Self::AngebotAusgetauscht { data: d, .. } => Some(d),
            _ => None,
        }
    }

    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::BillingOfferElected(_) => "BillingOfferElected",
            Self::BillingOfferSent { .. } => "BillingOfferSent",
            Self::New => "New",
            Self::Angefragt(_) => "Angefragt",
            Self::Eingegangen(_) => "Eingegangen",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AngebotAusgetauscht { .. } => "AngebotAusgetauscht",
            Self::Abgeschlossen(_) => "Abgeschlossen",
            Self::RequestRefused { .. } => "RequestRefused",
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
}

/// Whether the exchange still awaits a market response.
impl mako_engine::workflow::OccupiesBusinessKey for PreisanfrageState {
    fn occupies_business_key(&self) -> bool {
        matches!(
            self.offen(),
            Self::Angefragt(_) | Self::Eingegangen(_) | Self::ValidationPassed(_)
        )
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Required technical contact and transfer date of a 35001 (REQOTE AHB 1.2, Kap. 4.1.2, pp. 5–7).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TakeoverRequest {
    /// Originating gMSB commitment, when the equipment takeover starts that duty.
    pub commissioning_process_id: Option<mako_engine::ids::ProcessId>,
    /// Berlin day of the desired transfer.
    pub transfer_date: time::Date,
    /// Name of the technical contact.
    pub contact: String,
    /// Published email address or international telephone number.
    pub contact_address: String,
    /// Sector of the addressed installation.
    pub sector: mako_engine::types::Sparte,
}

/// Commands for the WiM Preisanfrage workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum PreisanfrageCommand {
    /// Elect an offer on verified assignment and eligibility evidence.
    ElectBillingOffer(BillingOfferElection),
    /// Issue the validated offer for this election.
    #[cfg_attr(feature = "testing", serde(skip))]
    IssueBillingOffer(edi_energy::builders::QuotationDocument),

    /// Send a REQOTE Anfrage — this party is the requester.
    ///
    /// Enqueues the REQOTE to `receiver`; the QUOTES that answers it resumes
    /// the process through [`PreisanfrageCommand::ReceiveAngebot`].
    #[cfg_attr(feature = "testing", serde(skip))]
    SendReqote {
        /// Role of the party issuing the original request.
        role: mako_engine::marktrolle::Marktrolle,
        /// ERP-supplied complete request for a commercial quotation.
        prepared: Option<edi_energy::builders::QuotationDocument>,
        /// Required exactly on 35001.
        takeover: Option<TakeoverRequest>,
        /// BDEW Prüfidentifikator (35001/35002/35004/35005).
        pid: Pruefidentifikator,
        /// MP-ID of this party.
        sender: MarktpartnerCode,
        /// MP-ID of the MSB asked for the Angebot.
        receiver: MarktpartnerCode,
        /// SG11 delivery location in the original Anfrage (`LOC+172`).
        location: String,
        /// EDIFACT message reference of the outbound REQOTE.
        message_ref: MessageRef,
    },
    /// Inbound REQOTE received.
    ReceiveReqote {
        /// Requester role when established at receipt.
        requester_role: Option<mako_engine::marktrolle::Marktrolle>,
        /// Timestamp of the inbound receipt.
        received_at: time::OffsetDateTime,
        /// The original business document.
        original: PriceRequestReference,
        /// Digest of the business content.
        digest: String,
        /// BDEW Prüfidentifikator (35001/35002/35004/35005).
        pid: Pruefidentifikator,
        /// MP-ID of the requester.
        sender: MarktpartnerCode,
        /// MP-ID of the MSB receiving the Anfrage.
        receiver: MarktpartnerCode,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if validation passed.
        validation_passed: bool,
        /// Validation errors.
        validation_errors: Vec<String>,
    },
    /// Send the QUOTES Angebot answering the REQOTE — this party is the MSB.
    ///
    /// Enqueues the QUOTES to the REQOTE's sender under the PID that answers
    /// the REQOTE's (QUOTES AHB 1.1a: 35001 → 15001 „MSBA an MSBN", …).
    #[cfg_attr(feature = "testing", serde(skip))]
    SendAngebot(edi_energy::builders::QuotationDocument),
    /// Inbound QUOTES received (requester side, answering this party's REQOTE).
    ReceiveAngebot {
        /// The offered configuration includes SG27 LIN Z67.
        backend_values: bool,
        /// The offered location.
        location: String,
        /// Digest of the business content.
        digest: String,
        /// QUOTES Prüfidentifikator (15001/15002/15004/15005).
        pid: Pruefidentifikator,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Receive the MSB's refusal of the issued price request.
    ReceiveRefusal(PriceRequestRefusal),
    /// Issue the reviewed IFTSTA to the original requester.
    #[cfg_attr(feature = "testing", serde(skip))]
    SendRefusal {
        /// Approved complete refusal and its exact wire.
        reviewed: ReviewedPriceRefusal,
        /// German market date of this issuance.
        issued: time::Date,
    },
    /// Mark the exchange as complete.
    Abschliessen,
    /// Deadline expired.
    TimeoutExpired {
        /// Deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for PreisanfrageCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// WiM Preisanfrage workflow (REQOTE/QUOTES, PIDs 35001/35002/35004/35005 / 15001/15002/15004/15005).
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<WimPreisanfrageWorkflow>(
///     tenant_id,
///     WorkflowId::new("wim-preisanfrage", "FV2025-10-01"),
/// );
/// ```
pub struct WimPreisanfrageWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the QUOTES is still owed — by this party
/// (`Eingegangen`, `ValidationPassed`) or to it (`Angefragt`).
fn window_open(label: &str, state: &PreisanfrageState) -> bool {
    (label == BILLING_OFFER_DEADLINE && matches!(state, PreisanfrageState::BillingOfferElected(_)))
        || label == PREISANFRAGE_DEADLINE_LABEL
            && matches!(
                state,
                PreisanfrageState::Angefragt(_)
                    | PreisanfrageState::Eingegangen(_)
                    | PreisanfrageState::ValidationPassed(_)
            )
}

impl Workflow for WimPreisanfrageWorkflow {
    type State = PreisanfrageState;
    type Event = PreisanfrageEvent;
    type Command = PreisanfrageCommand;

    const DEADLINE_LABELS: &'static [&'static str] =
        &[PREISANFRAGE_DEADLINE_LABEL, BILLING_OFFER_DEADLINE];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| PreisanfrageCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            PreisanfrageState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            PreisanfrageEvent::BillingOfferElected(election) => {
                PreisanfrageState::BillingOfferElected(election.clone())
            }
            PreisanfrageEvent::BillingOfferSent { document_id } => match state {
                PreisanfrageState::BillingOfferElected(election) => {
                    PreisanfrageState::BillingOfferSent {
                        election,
                        document_id: document_id.clone(),
                    }
                }
                other => other,
            },

            PreisanfrageEvent::AnfrageGesendet {
                role,
                original,
                sender,
                receiver,
                pruefidentifikator,
                ..
            } => PreisanfrageState::Angefragt(PreisanfrageData {
                requester_role: Some(*role),
                original: original.clone(),
                request_digest: None,
                offer_digest: None,
                backend_values: false,
                sender: sender.clone(),
                receiver: receiver.clone(),
                pruefidentifikator: *pruefidentifikator,
            }),
            PreisanfrageEvent::AnfrageErhalten {
                requester_role,
                original,
                digest,
                sender,
                receiver,
                pruefidentifikator,
                ..
            } => PreisanfrageState::Eingegangen(PreisanfrageData {
                requester_role: *requester_role,
                original: original.clone(),
                request_digest: Some(digest.clone()),
                offer_digest: None,
                backend_values: false,
                sender: sender.clone(),
                receiver: receiver.clone(),
                pruefidentifikator: *pruefidentifikator,
            }),
            PreisanfrageEvent::ValidationPassed { .. } => match state {
                PreisanfrageState::Eingegangen(data) => PreisanfrageState::ValidationPassed(data),
                other => other,
            },
            PreisanfrageEvent::AngebotGesendet {
                response_pid,
                backend_values,
                ..
            } => match state {
                PreisanfrageState::ValidationPassed(data) => {
                    PreisanfrageState::AngebotAusgetauscht {
                        response_pid: *response_pid,
                        data: PreisanfrageData {
                            backend_values: *backend_values,
                            ..data
                        },
                    }
                }
                other => other,
            },
            PreisanfrageEvent::AngebotErhalten {
                response_pid,
                backend_values,
                digest,
                ..
            } => match state {
                PreisanfrageState::Angefragt(data) => PreisanfrageState::AngebotAusgetauscht {
                    response_pid: Some(*response_pid),
                    data: PreisanfrageData {
                        offer_digest: Some(digest.clone()),
                        backend_values: *backend_values,
                        ..data
                    },
                },
                other => other,
            },
            PreisanfrageEvent::RequestRefusalSent(refusal) => match state {
                PreisanfrageState::ValidationPassed(data) => PreisanfrageState::RequestRefused {
                    data,
                    refusal: Box::new(refusal.clone()),
                },
                other => other,
            },
            PreisanfrageEvent::RequestRefused(refusal) => match state {
                PreisanfrageState::Angefragt(data) => PreisanfrageState::RequestRefused {
                    data,
                    refusal: Box::new(refusal.clone()),
                },
                other => other,
            },
            PreisanfrageEvent::Abgeschlossen => match state {
                PreisanfrageState::AngebotAusgetauscht { data, .. } => {
                    PreisanfrageState::Abgeschlossen(data)
                }
                other => other,
            },
            PreisanfrageEvent::Rejected { reason } => match state {
                PreisanfrageState::Eingegangen(data) => PreisanfrageState::Rejected {
                    data,
                    reason: reason.clone(),
                },
                other => other,
            },
            PreisanfrageEvent::DeadlineExpired { label, .. } => match state {
                PreisanfrageState::BillingOfferElected(_)
                | PreisanfrageState::Angefragt(_)
                | PreisanfrageState::Eingegangen(_)
                | PreisanfrageState::ValidationPassed(_) => PreisanfrageState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                },
                other => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A lapsed window changes nothing about what the process accepts; only
        // the timeout itself asks about the lapse.
        let lapsed = state;
        let state = state.offen();
        match command {
            PreisanfrageCommand::ElectBillingOffer(election) => {
                if matches!(state, PreisanfrageState::BillingOfferElected(old) | PreisanfrageState::BillingOfferSent { election: old, .. } if old == &election)
                {
                    return Ok(Vec::new().into());
                }
                if !matches!(state, PreisanfrageState::New)
                    || election.eligibility_reference.trim().is_empty()
                {
                    return Err(WorkflowError::rejected(
                        "a new election requires identified eligibility evidence",
                    ));
                }
                let row = mako_fristen::vorlauf::vorlauf("wim.angebot-rechnungsabwicklung")
                    .expect("catalogued MSB offer");
                let mako_fristen::vorlauf::VorlaufShape::LatestWerktageAfter(days) = row.shape
                else {
                    return Err(WorkflowError::rejected("invalid billing offer window"));
                };
                let due = mako_fristen::checked_add_werktage(
                    mako_fristen::berlin_date(election.received_at),
                    days,
                    mako_fristen::HolidayCalendar::BdewMaKo,
                )
                .map(mako_fristen::end_of_day_berlin)
                .ok_or_else(|| {
                    WorkflowError::rejected("billing offer deadline outside calendar")
                })?;
                Ok(WorkflowOutput::with_outbox_and_deadline(
                    vec![PreisanfrageEvent::BillingOfferElected(election)],
                    vec![],
                    mako_engine::workflow::PendingDeadline::new(BILLING_OFFER_DEADLINE, due),
                ))
            }
            PreisanfrageCommand::IssueBillingOffer(offer) => {
                let PreisanfrageState::BillingOfferElected(election) = state else {
                    return Err(WorkflowError::invalid_state(
                        "BillingOfferElected",
                        state.label(),
                    ));
                };
                if offer.pid() != 15002
                    || offer.request().is_some()
                    || !offer.addresses(
                        election.msb.as_str(),
                        election.supplier.as_str(),
                        election.location.as_str(),
                    )
                {
                    return Err(WorkflowError::rejected(
                        "offer does not address the elected assignment",
                    ));
                }
                let document_id = offer.document_id().to_owned();
                let payload = mako_engine::payload::CompleteOfferPayload(
                    mako_engine::payload::InvoicPayload {
                        sender: election.msb.as_str().into(),
                        receiver: election.supplier.as_str().into(),
                        nachricht: offer.into_wire(),
                    },
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![PreisanfrageEvent::BillingOfferSent { document_id }],
                    vec![PendingOutbox::typed(election.supplier.as_str(), &payload).caused_by(0)],
                ))
            }

            PreisanfrageCommand::SendReqote {
                role,
                prepared,
                takeover,
                pid,
                sender,
                receiver,
                location,
                message_ref,
            } => {
                if !matches!(state, PreisanfrageState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !REQOTE_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected REQOTE PID (35001/35002/35004/35005), got {pid}",
                    )));
                }
                let original = PriceRequestReference {
                    document: message_ref.clone(),
                    location: location.clone(),
                };
                let outbox = match (pid.as_u32(), takeover, prepared) {
                    (35002 | 35004 | 35005, None, Some(request)) => {
                        if request.pid() != pid.as_u32()
                            || request.document_id() != message_ref.as_str()
                            || !request.addresses(sender.as_str(), receiver.as_str(), &location)
                        {
                            return Err(WorkflowError::rejected(
                                "the supplied REQOTE does not address this request",
                            ));
                        }
                        PendingOutbox::typed(
                            receiver.as_str(),
                            &mako_engine::payload::PriceRequestPayload(
                                mako_engine::payload::InvoicPayload {
                                    sender: sender.as_str().into(),
                                    receiver: receiver.as_str().into(),
                                    nachricht: request.into_wire(),
                                },
                            ),
                        )
                    }
                    (35001, Some(takeover), None) => {
                        let payload = mako_engine::payload::ReqotePayload {
                            commissioning_process_id: takeover.commissioning_process_id,
                            document_id: Some(message_ref.as_str().to_owned()),
                            wunschtermin: Some(takeover.transfer_date.to_string()),
                            contact: Some(takeover.contact),
                            contact_comm: Some(takeover.contact_address),
                            sparte: Some(takeover.sector),
                            pid: Some(pid.as_u32()),
                            sender: Some(sender.as_str().to_owned()),
                            receiver: Some(receiver.as_str().to_owned()),
                            location: Some(location.clone()),
                            message_ref: Some(message_ref.as_str().to_owned()),
                            ..Default::default()
                        };
                        PendingOutbox::typed(receiver.as_str(), &payload)
                    }
                    (35001, _, _) => {
                        return Err(WorkflowError::rejected(
                            "35001 needs the takeover date and technical contact",
                        ));
                    }
                    _ => {
                        return Err(WorkflowError::rejected(
                            "a complete commercial REQOTE in nachricht is required",
                        ));
                    }
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![PreisanfrageEvent::AnfrageGesendet {
                        role,
                        original,
                        sender,
                        receiver: receiver.clone(),
                        message_ref,
                        pruefidentifikator: pid,
                    }],
                    vec![outbox.caused_by(0)],
                ))
            }

            PreisanfrageCommand::ReceiveReqote {
                requester_role,
                received_at,
                original,
                digest,
                pid,
                sender,
                receiver,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if let Some(data) = state.request_data()
                    && data.request_digest.as_deref() == Some(&digest)
                {
                    return Ok(Vec::new().into());
                }
                if !matches!(state, PreisanfrageState::New) || !REQOTE_PIDS.contains(&pid.as_u32())
                {
                    return Err(WorkflowError::rejected("conflicting or unsupported REQOTE"));
                }
                let mut notice = PendingOutbox::new("ProcessInitiated", receiver.as_str(), serde_json::json!({
                    "pid":pid.as_u32(),"request_document":original.document.as_str(),"location_id":original.location,
                    "own_mp_id":receiver.as_str(),"partner_mp_id":sender.as_str(),
                })).caused_by(0);
                if let Some(
                    role @ (mako_engine::marktrolle::Marktrolle::Lf
                    | mako_engine::marktrolle::Marktrolle::Nb),
                ) = requester_role
                {
                    notice.payload["requester_role"] = role.as_code().into();
                }
                notice.occurred_at = Some(received_at);
                let mut events = vec![PreisanfrageEvent::AnfrageErhalten {
                    requester_role,
                    original,
                    digest,
                    sender,
                    receiver,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                }];
                if validation_passed {
                    events.push(PreisanfrageEvent::ValidationPassed { message_ref });
                    Ok(WorkflowOutput::with_outbox(events, vec![notice]))
                } else {
                    events.push(PreisanfrageEvent::Rejected {
                        reason: validation_errors.join("; "),
                    });
                    Ok(events.into())
                }
            }

            PreisanfrageCommand::SendAngebot(offer) => {
                let PreisanfrageState::ValidationPassed(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.label(),
                    ));
                };
                let response_pid = quotes_response_pid(data.pruefidentifikator.as_u32())
                    .ok_or_else(|| WorkflowError::rejected("no QUOTES for request"))?;
                if offer.pid() != response_pid.as_u32()
                    || offer.request() != Some(data.original.document.as_str())
                    || !offer.addresses(
                        data.receiver.as_str(),
                        data.sender.as_str(),
                        &data.original.location,
                    )
                {
                    return Err(WorkflowError::rejected(
                        "offer does not answer the addressed request",
                    ));
                }
                let message_ref = MessageRef::new(offer.document_id());
                let backend_values = offer.backend_values();
                let payload = mako_engine::payload::CompleteOfferPayload(
                    mako_engine::payload::InvoicPayload {
                        sender: data.receiver.as_str().into(),
                        receiver: data.sender.as_str().into(),
                        nachricht: offer.into_wire(),
                    },
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![PreisanfrageEvent::AngebotGesendet {
                        backend_values,
                        response_pid: Some(response_pid),
                        message_ref,
                    }],
                    vec![PendingOutbox::typed(data.sender.as_str(), &payload).caused_by(0)],
                ))
            }

            PreisanfrageCommand::ReceiveAngebot {
                backend_values,
                pid,
                message_ref,
                digest,
                location,
            } => {
                if let Some(data) = state.request_data()
                    && data.offer_digest.as_deref() == Some(&digest)
                {
                    return Ok(Vec::new().into());
                }
                let PreisanfrageState::Angefragt(data) = state else {
                    return Err(WorkflowError::invalid_state("Angefragt", state.label()));
                };
                if quotes_response_pid(data.pruefidentifikator.as_u32()) != Some(pid)
                    || data.original.location != location
                {
                    return Err(WorkflowError::rejected(format!(
                        "QUOTES {pid} does not answer REQOTE {}",
                        data.pruefidentifikator
                    )));
                }
                Ok(vec![PreisanfrageEvent::AngebotErhalten {
                    backend_values,
                    response_pid: pid,
                    message_ref,
                    digest,
                }]
                .into())
            }

            PreisanfrageCommand::ReceiveRefusal(refusal) => {
                if matches!(state, PreisanfrageState::RequestRefused {refusal: prior,..} if refusal.digest.is_some() && prior.digest == refusal.digest)
                {
                    return Ok(Vec::new().into());
                }
                let PreisanfrageState::Angefragt(data) = state else {
                    return Err(WorkflowError::invalid_state("Angefragt", state.label()));
                };
                refusal.check(data, refusal.date)?;
                Ok(vec![PreisanfrageEvent::RequestRefused(refusal)].into())
            }
            PreisanfrageCommand::SendRefusal { reviewed, issued } => {
                let ReviewedPriceRefusal {
                    report: refusal,
                    wire,
                } = reviewed;
                let PreisanfrageState::ValidationPassed(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.label(),
                    ));
                };
                refusal.check(data, issued)?;
                let payload = mako_engine::payload::ReviewedIftstaPayload(
                    mako_engine::payload::InvoicPayload {
                        sender: data.receiver.as_str().into(),
                        receiver: data.sender.as_str().into(),
                        nachricht: wire,
                    },
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![PreisanfrageEvent::RequestRefusalSent(refusal)],
                    vec![PendingOutbox::typed(data.sender.as_str(), &payload).caused_by(0)],
                ))
            }
            PreisanfrageCommand::Abschliessen => {
                if !matches!(state, PreisanfrageState::AngebotAusgetauscht { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AngebotAusgetauscht",
                        state.label(),
                    ));
                }
                Ok(vec![PreisanfrageEvent::Abgeschlossen].into())
            }

            PreisanfrageCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(vec![].into());
                }
                Ok(vec![PreisanfrageEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use mako_engine::{ids::DeadlineId, workflow::Workflow};

    use super::*;

    fn pid(code: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(code).unwrap()
    }
    fn mcod(s: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(s)
    }
    fn mref(s: &str) -> MessageRef {
        MessageRef::new(s)
    }

    #[test]
    fn commercial_refusal_tree_identifies_the_request_and_recipient() {
        use mako_engine::marktrolle::Marktrolle::{Lf, Nb};
        for (tree, request, recipient) in [
            ("E_0207", 35002, Lf),
            ("E_0524", 35004, Nb),
            ("E_0531", 35004, Lf),
            ("E_0278", 35005, Nb),
            ("E_0281", 35005, Lf),
        ] {
            assert_eq!(refused_request(tree), Some((request, recipient)));
        }
        // The ESA workflow owns the sixth tree on the same IFTSTA column.
        assert_eq!(refused_request("E_0252"), None);
    }

    fn apply_all(init: PreisanfrageState, events: &[PreisanfrageEvent]) -> PreisanfrageState {
        events.iter().fold(init, WimPreisanfrageWorkflow::apply)
    }

    const MELO: &str = "DE00056266802AO6G56M11SN51G21M24S";

    fn original(reference: &str) -> PriceRequestReference {
        PriceRequestReference {
            document: mref(reference),
            location: MELO.into(),
        }
    }

    fn equipment_offer(reference: &str) -> edi_energy::builders::QuotationDocument {
        let profile = edi_energy::ReleaseRegistry::global()
            .profile_for_date_and_track(
                edi_energy::MessageType::Quotes,
                time::macros::date!(2026 - 10 - 01),
                edi_energy::ReleaseTrack::Short,
            )
            .unwrap();
        let body = include_str!("../tests/fixtures/equipment-offer.edi")
            .trim()
            .replace("REF15001", reference);
        edi_energy::builders::QuotationDocument::parse(
            &body,
            profile,
            15001,
            ("9900357000004", "4012345000023"),
            MELO,
            Some(reference),
            Some("MSB"),
        )
        .unwrap()
    }

    #[test]
    fn reqote_happy_path_35001() {
        let out = WimPreisanfrageWorkflow::handle(
            &PreisanfrageState::New,
            PreisanfrageCommand::ReceiveReqote {
                requester_role: None,
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                original: original("REQOTE-001"),
                digest: "request-content".into(),
                pid: pid(35001),
                sender: mcod("4012345000023"),
                receiver: mcod("9900357000004"),
                message_ref: mref("REQOTE-001"),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .unwrap();
        assert_eq!(out.events.len(), 2);
        let state = apply_all(PreisanfrageState::New, &out.events);
        assert!(matches!(state, PreisanfrageState::ValidationPassed(_)));

        let offer = equipment_offer("REQOTE-001");
        let body = offer.clone().into_wire();
        let out = WimPreisanfrageWorkflow::handle(&state, PreisanfrageCommand::SendAngebot(offer))
            .unwrap();
        assert!(
            matches!(&out.events[0],PreisanfrageEvent::AngebotGesendet{response_pid:Some(pid),..} if pid.as_u32()==15001)
        );
        let queued = &out.outbox[0];
        assert_eq!(&*queued.message_type, "QUOTES");
        assert_eq!(&*queued.recipient, "4012345000023");
        assert_eq!(queued.payload["nachricht"], body);
    }

    #[test]
    fn the_offer_must_name_the_original_request() {
        let state = PreisanfrageState::ValidationPassed(PreisanfrageData {
            requester_role: None,
            original: original("ANOTHER"),
            request_digest: None,
            offer_digest: None,
            backend_values: false,
            sender: mcod("4012345000023"),
            receiver: mcod("9900357000004"),
            pruefidentifikator: pid(35001),
        });
        assert!(
            WimPreisanfrageWorkflow::handle(
                &state,
                PreisanfrageCommand::SendAngebot(equipment_offer("REQOTE-001"))
            )
            .is_err()
        );
    }

    #[test]
    fn configuration_refusal_uses_both_the_document_and_issuance_date() {
        let wire = "UNH+1+IFTSTA:D:18A:UN:2.1'BGM+Z09+REFUSAL'DTM+137:202703312159?+00:303'NAD+MR+9900357000004::293'NAD+MS+4012345000023::9'CNI+1'LOC+172+51238696012'STS+Z20+Z32+A99:E_0524'RFF+Z13:21033'RFF+AAV:REQUEST'GID+1'FTX+ACB+++Grund'UNT+13+1'";
        let before = time::macros::date!(2027 - 03 - 31);
        let boundary = time::macros::date!(2027 - 04 - 01);
        let profile = edi_energy::ReleaseRegistry::global()
            .profile_for_date_and_track(
                edi_energy::MessageType::Iftsta,
                before,
                edi_energy::ReleaseTrack::Short,
            )
            .unwrap();
        let data = PreisanfrageData {
            requester_role: Some(mako_engine::marktrolle::Marktrolle::Nb),
            original: PriceRequestReference {
                document: mref("REQUEST"),
                location: "51238696012".into(),
            },
            request_digest: Some("request".into()),
            offer_digest: None,
            backend_values: false,
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            pruefidentifikator: pid(35004),
        };
        let state = PreisanfrageState::ValidationPassed(data);
        let send = |wire: &str, issued| {
            let reviewed = ReviewedPriceRefusal::parse(
                wire.to_owned(),
                profile,
                mako_engine::marktrolle::Marktrolle::Nb,
            )
            .unwrap();
            WimPreisanfrageWorkflow::handle(
                &state,
                PreisanfrageCommand::SendRefusal { reviewed, issued },
            )
        };
        let allowed = send(wire, before).unwrap();
        assert_eq!(allowed.outbox[0].payload["nachricht"], wire);
        assert!(send(wire, boundary).is_err());
        assert!(send(&wire.replace("202703312159", "202703312200"), before).is_err());
    }

    #[test]
    fn rejected_request_redelivery_keeps_one_verdict_and_no_offer_obligation() {
        let request = PreisanfrageCommand::ReceiveReqote {
            requester_role: None,
            received_at: time::OffsetDateTime::UNIX_EPOCH,
            original: original("REQUEST"),
            digest: "invalid-original".into(),
            pid: pid(35001),
            sender: mcod("4012345000023"),
            receiver: mcod("9900357000004"),
            message_ref: mref("UNH1"),
            validation_passed: false,
            validation_errors: vec!["missing required contact".into()],
        };
        let rejected =
            WimPreisanfrageWorkflow::handle(&PreisanfrageState::New, request.clone()).unwrap();
        assert!(rejected.outbox.is_empty());
        let state = apply_all(PreisanfrageState::New, &rejected.events);
        let retry = WimPreisanfrageWorkflow::handle(&state, request).unwrap();
        assert!(retry.events.is_empty() && retry.outbox.is_empty());
    }

    #[test]
    fn reqote_wrong_pid_rejected() {
        let result = WimPreisanfrageWorkflow::handle(
            &PreisanfrageState::New,
            PreisanfrageCommand::ReceiveReqote {
                requester_role: None,
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                original: original("REQOTE-001"),
                digest: "request-content".into(),
                pid: pid(55001),
                sender: mcod("4012345000023"),
                receiver: mcod("9900357000004"),
                message_ref: mref("X"),
                validation_passed: true,
                validation_errors: vec![],
            },
        );
        assert!(result.is_err());
    }

    fn send_reqote(p: u32) -> PreisanfrageCommand {
        PreisanfrageCommand::SendReqote {
            role: mako_engine::marktrolle::Marktrolle::Msb,
            prepared: None,
            takeover: (p == 35001).then(|| TakeoverRequest {
                commissioning_process_id: None,
                transfer_date: time::macros::date!(2027 - 04 - 15),
                contact: "Service".into(),
                contact_address: "msb@example.org".into(),
                sector: mako_engine::types::Sparte::Strom,
            }),
            pid: pid(p),
            sender: mcod("9900357000004"),
            receiver: mcod("9900000000002"),
            location: "51238696012".to_owned(),
            message_ref: mref("REQOTE-OUT-1"),
        }
    }

    fn angefragt(p: u32) -> PreisanfrageState {
        let out = WimPreisanfrageWorkflow::handle(&PreisanfrageState::New, send_reqote(p))
            .expect("the requester sends its REQOTE");
        apply_all(PreisanfrageState::New, &out.events)
    }

    /// The requester (MSBN for 35001, REQOTE AHB 1.2 Kap. 4.1.2 „MSBN an
    /// MSBA") sends the REQOTE — and the REQOTE leaves this party.
    #[test]
    fn the_requester_sends_its_reqote() {
        let out = WimPreisanfrageWorkflow::handle(&PreisanfrageState::New, send_reqote(35001))
            .expect("accepted");
        assert_eq!(out.outbox.len(), 1);
        assert_eq!(&*out.outbox[0].message_type, "REQOTE");
        assert_eq!(&*out.outbox[0].recipient, "9900000000002");
        assert_eq!(out.outbox[0].payload["pid"], 35001);
        use mako_engine::payload::OutboundPayload as _;
        let typed = mako_engine::payload::ReqotePayload::from_payload(&out.outbox[0].payload)
            .expect("a REQOTE payload");
        assert_eq!(typed.receiver.as_deref(), Some("9900000000002"));
        assert!(matches!(
            out.events[0],
            PreisanfrageEvent::AnfrageGesendet { .. }
        ));
    }

    /// The QUOTES 15001 („MSBA an MSBN", QUOTES AHB 1.1a) answers the
    /// requester's REQOTE, so the requester records it.
    #[test]
    fn the_requester_records_the_quotes_answering_its_reqote() {
        let state = angefragt(35001);
        let out = WimPreisanfrageWorkflow::handle(
            &state,
            PreisanfrageCommand::ReceiveAngebot {
                backend_values: false,
                location: "51238696012".into(),
                digest: "offer-content".into(),
                pid: pid(15001),
                message_ref: mref("QUOTES-IN-1"),
            },
        )
        .expect("the requester records the Angebot");
        assert!(out.outbox.is_empty());
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            PreisanfrageState::AngebotAusgetauscht {
                response_pid: Some(p),
                ..
            } if p.as_u32() == 15001
        ));
    }

    #[test]
    fn a_quotes_for_another_anfrage_is_refused() {
        assert!(
            WimPreisanfrageWorkflow::handle(
                &angefragt(35001),
                PreisanfrageCommand::ReceiveAngebot {
                    backend_values: false,
                    location: "51238696012".into(),
                    digest: "offer-content".into(),
                    pid: pid(15005),
                    message_ref: mref("Q"),
                },
            )
            .is_err()
        );
    }

    /// A responder that received a REQOTE owes the QUOTES; it cannot record
    /// one, and the requester cannot answer its own Anfrage.
    #[test]
    fn the_two_sides_do_not_cross() {
        let responder = apply_all(
            PreisanfrageState::New,
            &WimPreisanfrageWorkflow::handle(
                &PreisanfrageState::New,
                PreisanfrageCommand::ReceiveReqote {
                    requester_role: None,
                    received_at: time::OffsetDateTime::UNIX_EPOCH,
                    original: original("REQOTE-001"),
                    digest: "request-content".into(),
                    pid: pid(35001),
                    sender: mcod("4012345000023"),
                    receiver: mcod("9900357000004"),
                    message_ref: mref("R"),
                    validation_passed: true,
                    validation_errors: vec![],
                },
            )
            .unwrap()
            .events,
        );
        assert!(
            WimPreisanfrageWorkflow::handle(
                &responder,
                PreisanfrageCommand::ReceiveAngebot {
                    backend_values: false,
                    location: "51238696012".into(),
                    digest: "offer-content".into(),
                    pid: pid(15001),
                    message_ref: mref("Q"),
                },
            )
            .is_err()
        );
        assert!(
            WimPreisanfrageWorkflow::handle(
                &angefragt(35001),
                PreisanfrageCommand::SendAngebot(equipment_offer("REQOTE-001")),
            )
            .is_err()
        );
    }

    #[test]
    fn timeout_in_abgeschlossen_is_noop() {
        let data = PreisanfrageData {
            requester_role: None,
            original: original("REQOTE-001"),
            request_digest: None,
            offer_digest: None,
            backend_values: false,
            sender: mcod("4012345000023"),
            receiver: mcod("9900357000004"),
            pruefidentifikator: pid(35001),
        };
        let state = PreisanfrageState::Abgeschlossen(data);
        let dl_id = DeadlineId::new();
        let out = WimPreisanfrageWorkflow::handle(
            &state,
            PreisanfrageCommand::TimeoutExpired {
                deadline_id: dl_id,
                label: PREISANFRAGE_DEADLINE_LABEL.into(),
            },
        )
        .unwrap();
        assert!(out.events.is_empty());
    }
}

#[cfg(test)]
mod verlauf_tests {
    use super::*;
    use mako_engine::types::{MessageRef, Pruefidentifikator};

    fn pid(p: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(p).expect("valid PID")
    }

    fn stated(richtung: Richtung, pid: Option<u32>, message_ref: Option<&str>) -> Verlauf {
        Verlauf {
            richtung,
            pid,
            message_ref: message_ref.map(str::to_owned),
        }
    }

    #[test]
    fn verlauf_states_the_messages_and_only_the_messages() {
        let anfrage = PreisanfrageEvent::AnfrageErhalten {
            requester_role: None,
            original: PriceRequestReference {
                document: MessageRef::new("REQUEST"),
                location: "LOC".into(),
            },
            digest: "request".into(),
            sender: MarktpartnerCode::new("9900000000001"),
            receiver: MarktpartnerCode::new("9900000000002"),
            message_ref: MessageRef::new("REQ-1"),
            pruefidentifikator: pid(35_001),
        };
        assert_eq!(
            anfrage.verlauf(),
            Some(stated(Richtung::Eingang, Some(35_001), Some("REQ-1")))
        );
        let angebot = PreisanfrageEvent::AngebotGesendet {
            backend_values: false,
            response_pid: None,
            message_ref: MessageRef::new("QUO-1"),
        };
        assert_eq!(
            angebot.verlauf(),
            Some(stated(Richtung::Ausgang, None, Some("QUO-1")))
        );
        let gesendet = PreisanfrageEvent::AnfrageGesendet {
            role: mako_engine::marktrolle::Marktrolle::Nb,
            original: PriceRequestReference {
                document: MessageRef::new("REQUEST"),
                location: "LOC".into(),
            },
            sender: MarktpartnerCode::new("9900000000002"),
            receiver: MarktpartnerCode::new("9900000000001"),
            message_ref: MessageRef::new("REQ-2"),
            pruefidentifikator: pid(35_005),
        };
        assert_eq!(
            gesendet.verlauf(),
            Some(stated(Richtung::Ausgang, Some(35_005), Some("REQ-2")))
        );
        let erhalten = PreisanfrageEvent::AngebotErhalten {
            backend_values: false,
            digest: "offer".into(),
            response_pid: pid(15_005),
            message_ref: MessageRef::new("QUO-2"),
        };
        assert_eq!(
            erhalten.verlauf(),
            Some(stated(Richtung::Eingang, Some(15_005), Some("QUO-2")))
        );
        assert_eq!(PreisanfrageEvent::Abgeschlossen.verlauf(), None);
    }
}
