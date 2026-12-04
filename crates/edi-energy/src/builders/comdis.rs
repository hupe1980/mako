//! [`ComdisBuilder`] — fluent type-safe builder for COMDIS messages.

use std::marker::PhantomData;

use edifact::Writer;

use crate::AgencyCode;
use crate::{Error, Release};

use super::{Set, Unset, bytes_to_segments};

#[derive(Debug, Clone)]
struct ComdisBuilderInner {
    release: Release,
    sender_id: Option<String>,
    receiver_id: Option<String>,
    sender_agency: Option<AgencyCode>,
    receiver_agency: Option<AgencyCode>,
    message_ref: String,
    document_code: String,
    document_id: Option<String>,
    document_date: Option<String>,
    pruefidentifikator: Option<u32>,
    rejected_docs: Vec<(String, String, String)>,
}

/// Fluent builder for `COMDIS` (Commercial Dispute) messages.
///
/// # Type-state
///
/// [`build`](ComdisBuilder::build) is only available once both
/// [`sender`](ComdisBuilder::sender) and [`receiver`](ComdisBuilder::receiver)
/// have been called.
///
/// # Example
///
/// ```rust,no_run
/// use edi_energy::Release;
/// use edi_energy::builders::ComdisBuilder;
///
/// let msg = ComdisBuilder::new(Release::new("1.0g"))
///     .sender("4012345000023")
///     .receiver("9900357000004")
///     .pruefidentifikator(29001)
///     .document_id("ABL00021000")
///     .reject_document("380", "INVOICE-001", "A99")
///     .build()?;
///
/// assert_eq!(msg.sender().unwrap().party_id.as_deref(), Some("4012345000023"));
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
#[must_use = "Builder must be consumed via .build() or .serialize()"]
pub struct ComdisBuilder<S = Unset, R = Unset> {
    _ph: PhantomData<fn() -> (S, R)>,
    inner: ComdisBuilderInner,
}

impl ComdisBuilder<Unset, Unset> {
    /// Create a builder targeting the given EDI@Energy release.
    pub fn new(release: Release) -> Self {
        Self {
            _ph: PhantomData,
            inner: ComdisBuilderInner {
                release,
                sender_id: None,
                receiver_id: None,
                sender_agency: None,
                receiver_agency: None,
                message_ref: "1".to_owned(),
                document_code: "456".to_owned(),
                document_id: None,
                document_date: None,
                pruefidentifikator: None,
                rejected_docs: Vec::new(),
            },
        }
    }
}

impl<S, R> ComdisBuilder<S, R> {
    fn transition<S2, R2>(self) -> ComdisBuilder<S2, R2> {
        ComdisBuilder {
            _ph: PhantomData,
            inner: self.inner,
        }
    }

    /// Set the message sender's market-participant identifier.
    pub fn sender(mut self, id: impl Into<String>) -> ComdisBuilder<Set, R> {
        self.inner.sender_id = Some(id.into());
        self.transition()
    }

    /// Set the message recipient's market-participant identifier.
    pub fn receiver(mut self, id: impl Into<String>) -> ComdisBuilder<S, Set> {
        self.inner.receiver_id = Some(id.into());
        self.transition()
    }

    /// Override the agency code for the sender's party identifier.
    ///
    /// Leave unset and the agency is derived from the MP-ID itself —
    /// [`AgencyCode::for_mp_id`]: `99…` → BDEW `293`, `98…` → DVGW `332`, any
    /// other 13-digit code → GS1 `9`. Override only for a party whose
    /// registered code list differs from what its number implies.
    pub fn sender_agency(mut self, agency: crate::AgencyCode) -> Self {
        self.inner.sender_agency = Some(agency);
        self
    }

    /// Override the agency code for the receiver's party identifier.
    ///
    /// Derived from the MP-ID when unset — see
    /// [`sender_agency`](Self::sender_agency).
    pub fn receiver_agency(mut self, agency: crate::AgencyCode) -> Self {
        self.inner.receiver_agency = Some(agency);
        self
    }

    /// Set the BGM document identifier.
    pub fn document_id(mut self, id: impl Into<String>) -> Self {
        self.inner.document_id = Some(id.into());
        self
    }

    /// Override the BGM document type code.  Defaults to `"456"`.
    pub fn document_code(mut self, code: impl Into<String>) -> Self {
        self.inner.document_code = code.into();
        self
    }

    /// Override the message reference number.  Defaults to `"1"`.
    pub fn message_ref(mut self, reference: impl Into<String>) -> Self {
        self.inner.message_ref = reference.into();
        self
    }

    /// Set the document date for DTM+137 — the UTC instant `CCYYMMDDHHMM`
    /// (format 303, optionally `+00`); a bare `CCYYMMDD` is refused with
    /// [`Error::DtmNotAnInstant`](crate::Error::DtmNotAnInstant).
    pub fn document_date(mut self, date: impl Into<String>) -> Self {
        self.inner.document_date = Some(date.into());
        self
    }

    /// Set the Prüfidentifikator (emitted as `RFF+Z13:{pid}`).
    ///
    /// Use `29001` for Ablehnung REMADV and `29002` for Ablehnung IFTSTA.
    pub fn pruefidentifikator(mut self, pid: u32) -> Self {
        self.inner.pruefidentifikator = Some(pid);
        self
    }

    /// Add a rejected document (DOC + AJT segments in the SG2 body).
    ///
    /// - `doc_type`: document type code (DE 1001), e.g. `"380"` (Rechnung).
    /// - `doc_ref`: reference number of the rejected document.
    /// - `ajt_reason`: AJT reason code (DE 4465), e.g. `"A99"`.
    pub fn reject_document(
        mut self,
        doc_type: impl Into<String>,
        doc_ref: impl Into<String>,
        ajt_reason: impl Into<String>,
    ) -> Self {
        self.inner
            .rejected_docs
            .push((doc_type.into(), doc_ref.into(), ajt_reason.into()));
        self
    }

    fn to_bytes(&self, notice: Option<&InvoiceCorrectness<'_>>) -> Result<Vec<u8>, Error> {
        let dtm_val = self
            .inner
            .document_date
            .as_deref()
            .map_or_else(super::now_ccyymmddhhmm, str::to_owned);

        let mut buf = Vec::new();
        let mut w = Writer::new(&mut buf);

        // `BGM` DE 1004 is the Dokumentennummer — the message reference unless
        // one is given.
        let doc_id = self
            .inner
            .document_id
            .as_deref()
            .unwrap_or(&self.inner.message_ref);
        emit_comp!(
            w,
            "UNH",
            [&self.inner.message_ref],
            ["COMDIS", "D", "17A", "UN", self.inner.release.as_str()]
        );
        emit_seg!(w, "BGM", &self.inner.document_code, doc_id);
        if let Some(pid) = self.inner.pruefidentifikator {
            emit_comp!(w, "RFF", ["Z13", &pid.to_string()]);
        }
        // `DTM+137` Dokumentendatum. Every EDI@Energy AHB gives DE 2379 as
        // `303` (`CCYYMMDDHHMMZZZ`) with condition `[931]` fixing the zone to
        // `+00`; `[494]` requires the stamp to be the creation moment or
        // earlier. There is no Anwendungsfall in any AHB that takes `102`.
        emit_comp!(
            w,
            "DTM",
            ["137", &super::ccyymmddhhmm_utc("137", &dtm_val)?, "303"]
        );
        if notice.is_some() {
            emit_comp!(w, "CUX", ["2", "EUR", "4"]);
        }
        if let Some(id) = &self.inner.sender_id {
            emit_comp!(
                w,
                "NAD",
                ["MS"],
                [id, "", super::agency_for(self.inner.sender_agency, id)?]
            );
        }
        if let Some(n) = notice {
            emit_comp!(w, "CTA", ["IC"], ["", n.contact]);
            emit_comp!(
                w,
                "COM",
                [n.contact_comm, super::contact_channel(n.contact_comm)?]
            );
        }
        if let Some(id) = &self.inner.receiver_id {
            emit_comp!(
                w,
                "NAD",
                ["MR"],
                [id, "", super::agency_for(self.inner.receiver_agency, id)?]
            );
        }
        if let Some(n) = notice {
            emit_seg!(w, "DOC", "380", n.invoice_ref);
            emit_comp!(w, "MOA", ["9", n.amount_due]);
            emit_seg!(w, "AJT", "A99", n.ebd);
            emit_comp!(w, "FTX", ["ACB"], [""], [""], [n.reason]);
        }
        for (doc_type, doc_ref, ajt_reason) in &self.inner.rejected_docs {
            emit_seg!(w, "DOC", doc_type, doc_ref);
            emit_seg!(w, "AJT", ajt_reason);
        }
        w.finish_unt(&self.inner.message_ref)
            .map_err(Error::write)?;
        Ok(buf)
    }
    /// Build and serialize the message to EDIFACT bytes.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if serialization fails.
    pub fn serialize(self) -> Result<Vec<u8>, Error> {
        self.to_bytes(None)
    }
}

/// Original invoice and MSB explanation for COMDIS 29001 (COMDIS AHB 1.0h Kap. 4).
pub struct InvoiceCorrectness<'a> {
    /// BGM DE1004 of the original INVOIC.
    pub invoice_ref: &'a str,
    /// Original payable EUR amount, with at most two decimal places.
    pub amount_due: &'a str,
    /// EBD that assigns A99 to this invoice.
    pub ebd: &'a str,
    /// Explanation addressing the payer's objections.
    pub reason: &'a str,
    /// Responsible contact at the issuer.
    pub contact: &'a str,
    /// Contact's email address or international telephone number.
    pub contact_comm: &'a str,
}

/// A serialized COMDIS 29001 whose role-specific AHB column and UNOC encoding passed.
#[derive(Clone, Debug)]
pub struct ValidatedInvoiceCorrectness {
    sender: String,
    receiver: String,
    invoice_ref: String,
    amount_due: String,
    tree: String,
    document_id: String,
    wire: String,
}

impl ValidatedInvoiceCorrectness {
    /// Whether the validated notice answers these original invoice terms.
    #[must_use]
    pub fn answers(
        &self,
        sender: &str,
        receiver: &str,
        invoice_ref: &str,
        amount_due: &str,
        tree: &str,
    ) -> bool {
        self.sender == sender
            && self.receiver == receiver
            && self.invoice_ref == invoice_ref
            && self.amount_due == amount_due
            && self.tree == tree
    }

    /// The notice's BGM document ID and the validated UNH through UNT.
    #[must_use]
    pub fn into_document(self) -> (String, String) {
        (self.document_id, self.wire)
    }
}

impl ComdisBuilder<Set, Set> {
    /// Serialize the MSB's reasoned correctness notice for one original invoice.
    ///
    /// # Errors
    /// Returns an error on missing or conflicting data, or on EDIFACT serialization failure.
    #[must_use = "a failed COMDIS cannot be sent"]
    pub fn invoice_correctness(
        mut self,
        notice: &InvoiceCorrectness<'_>,
        profile: &crate::Profile,
        payer_role: &str,
    ) -> Result<ValidatedInvoiceCorrectness, Error> {
        if notice.reason.trim().is_empty()
            || notice.contact.trim().is_empty()
            || notice.invoice_ref.trim().is_empty()
            || profile.message_type() != crate::MessageType::Comdis
            || profile.release() != &self.inner.release
            || !matches!(
                (payer_role, notice.ebd),
                ("NB", "E_0567" | "E_0274") | ("ESA", "E_0265") | ("LF", "E_0271")
            )
            || !self.inner.rejected_docs.is_empty()
            || self.inner.pruefidentifikator.is_some_and(|p| p != 29001)
        {
            return Err(Error::Serialize(
                "COMDIS 29001 requires one invoice, a reason and a contact".into(),
            ));
        }
        self.inner.pruefidentifikator = Some(29001);
        let wire = String::from_utf8(self.to_bytes(Some(notice))?)
            .map_err(|e| Error::Serialize(e.to_string()))?;
        let roles =
            crate::profile::PartnerContext::from_roles(Some("MSB".into()), Some(payer_role.into()));
        let segments = edifact::from_bytes(wire.as_bytes()).collect::<Result<Vec<_>, _>>()?;
        let failures: Vec<_> = profile
            .validate_with_partners(
                &segments,
                crate::Pruefidentifikator::new(29001).ok(),
                &roles,
                '.',
            )
            .into_iter()
            .filter(crate::profile::validate::bars_sending)
            .map(|i| i.message)
            .collect();
        if !failures.is_empty() {
            return Err(Error::Serialize(failures.join(", ")));
        }
        drop(segments);
        edifact::Charset::UnoC
            .encode(&wire)
            .map_err(|e| Error::Serialize(e.to_string()))?;
        Ok(ValidatedInvoiceCorrectness {
            sender: self.inner.sender_id.unwrap_or_default(),
            receiver: self.inner.receiver_id.unwrap_or_default(),
            invoice_ref: notice.invoice_ref.into(),
            amount_due: notice.amount_due.into(),
            tree: notice.ebd.into(),
            document_id: self.inner.document_id.unwrap_or(self.inner.message_ref),
            wire,
        })
    }

    /// Build and return a fully-parsed [`crate::messages::comdis::ComdisMessage`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if EDIFACT serialization or parsing fails.
    pub fn build(self) -> Result<crate::messages::comdis::ComdisMessage, Error> {
        let pid = self.inner.pruefidentifikator;
        let message_ref = self.inner.message_ref.clone();
        let assoc_code = self.inner.release.as_str().to_owned();
        let segments = bytes_to_segments(&self.to_bytes(None)?)?;
        Ok(crate::messages::comdis::ComdisMessage::from_parts(
            segments,
            message_ref.as_str(),
            assoc_code.as_str(),
            pid,
        ))
    }
}
