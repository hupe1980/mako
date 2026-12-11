//! [`PartinBuilder`] — fluent type-safe builder for PARTIN messages.

use std::marker::PhantomData;

use edifact::{MessageBuilder, MessageIdentifier, OwnedSegment};

use crate::AgencyCode;
use crate::{Error, Release};

use super::{Set, Unset};

#[derive(Debug, Clone)]
struct PartinBuilderInner {
    release: Release,
    sender_id: Option<String>,
    receiver_id: Option<String>,
    sender_agency: Option<AgencyCode>,
    receiver_agency: Option<AgencyCode>,
    message_ref: String,
    document_code: Option<String>,
    document_id: Option<String>,
    document_date: Option<String>,
}

/// Fluent builder for `PARTIN` (Party Information) messages.
///
/// Wire type string: `PARTIN:D:20B:UN:{release}`.
///
/// # Type-state
///
/// [`build`](PartinBuilder::build) is only available once both
/// [`sender`](PartinBuilder::sender) and [`receiver`](PartinBuilder::receiver)
/// have been called.
///
/// # Example
///
/// ```rust,no_run
/// use edi_energy::Release;
/// use edi_energy::builders::PartinBuilder;
///
/// let msg = PartinBuilder::new(Release::new("1.0f"))
///     .sender("4012345000023")
///     .receiver("9900357000004")
///     .build()?;
///
/// assert_eq!(msg.sender().unwrap().party_id.as_deref(), Some("4012345000023"));
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
#[must_use = "Builder must be consumed via .build() or .serialize()"]
pub struct PartinBuilder<S = Unset, R = Unset> {
    _ph: PhantomData<fn() -> (S, R)>,
    inner: PartinBuilderInner,
}

impl PartinBuilder<Unset, Unset> {
    /// Create a builder targeting the given EDI@Energy release.
    pub fn new(release: Release) -> Self {
        Self {
            _ph: PhantomData,
            inner: PartinBuilderInner {
                release,
                sender_id: None,
                receiver_id: None,
                sender_agency: None,
                receiver_agency: None,
                message_ref: "1".to_owned(),
                document_code: None,
                document_id: None,
                document_date: None,
            },
        }
    }
}

impl<S, R> PartinBuilder<S, R> {
    fn transition<S2, R2>(self) -> PartinBuilder<S2, R2> {
        PartinBuilder {
            _ph: PhantomData,
            inner: self.inner,
        }
    }

    /// Set the message sender's market-participant identifier.
    pub fn sender(mut self, id: impl Into<String>) -> PartinBuilder<Set, R> {
        self.inner.sender_id = Some(id.into());
        self.transition()
    }

    /// Set the message recipient's market-participant identifier.
    pub fn receiver(mut self, id: impl Into<String>) -> PartinBuilder<S, Set> {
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

    /// Override the BGM document type code (DE 1001).  Defaults to `"35"`.
    pub fn document_code(mut self, code: impl Into<String>) -> Self {
        self.inner.document_code = Some(code.into());
        self
    }

    /// Set the BGM document identifier.
    pub fn document_id(mut self, id: impl Into<String>) -> Self {
        self.inner.document_id = Some(id.into());
        self
    }

    /// Override the message reference number. Defaults to `"1"`.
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

    fn segments(&self) -> Result<Vec<OwnedSegment>, Error> {
        let input = &self.inner;
        let header = MessageIdentifier::new(&input.message_ref, "PARTIN", "D", "20B", "UN")
            .with_association_code(input.release.as_str());
        let mut message = MessageBuilder::new(header).map_err(Error::write)?;
        message
            .write_simple(
                "BGM",
                &[
                    input.document_code.as_deref().unwrap_or("35"),
                    input.document_id.as_deref().unwrap_or(""),
                ],
            )
            .map_err(Error::write)?;
        let date = input
            .document_date
            .as_deref()
            .map_or_else(super::now_ccyymmddhhmm, str::to_owned);
        let instant = super::ccyymmddhhmm_utc("137", &date)?;
        message
            .write_composites("DTM", &[["137", &instant, "303"]])
            .map_err(Error::write)?;
        for (qualifier, id, agency) in [
            ("MS", &input.sender_id, input.sender_agency),
            ("MR", &input.receiver_id, input.receiver_agency),
        ] {
            if let Some(id) = id {
                let party = [id.as_str(), "", super::agency_for(agency, id)?];
                message
                    .write_composites("NAD", &[&[qualifier][..], &party])
                    .map_err(Error::write)?;
            }
        }
        message.finish().map_err(Error::write)
    }

    /// Build and serialize the message to EDIFACT bytes.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if serialization fails.
    pub fn serialize(self) -> Result<Vec<u8>, Error> {
        edifact::segments_to_bytes(&self.segments()?).map_err(Error::write)
    }
}

impl PartinBuilder<Set, Set> {
    /// Build a typed PARTIN message with synthetic segments.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid document date or party identifier.
    pub fn build(self) -> Result<crate::messages::partin::PartinMessage, Error> {
        Ok(crate::messages::partin::PartinMessage::from_parts(
            self.segments()?,
            self.inner.message_ref,
            self.inner.release.as_str(),
            None,
        ))
    }
}
