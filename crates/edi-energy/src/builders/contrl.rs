//! [`ContrlBuilder`] — fluent type-safe builder for CONTRL messages.

use std::marker::PhantomData;

use edifact::contrl::{
    Contrl, ContrlIdentifier, ContrlLocation, ContrlOptions, ContrlSubject, RejectionScope,
    ReportingLevel, SyntaxError,
};
use edifact::{Charset, InterchangeAddress, MessageIdentity, Party, SyntaxVersion};

use crate::{Error, Release};

use super::{Set, Unset};

/// Resolve a reportable DE 0085 at its BDEW level (CONTRL AHB 1.0, chapter 3, pp. 25–27).
pub fn contrl_syntax_error(level: ReportingLevel, code: &str) -> Option<SyntaxError> {
    let allowed: &[&str] = match level {
        ReportingLevel::Interchange => &[
            "2", "7", "12", "13", "16", "20", "21", "23", "25", "26", "28", "29", "32",
        ],
        ReportingLevel::Message => &["12", "13", "16", "21", "22", "26", "28", "29", "39"],
        ReportingLevel::Segment => &["13", "15", "16", "22", "35", "36"],
        ReportingLevel::DataElement => {
            &["12", "13", "16", "19", "21", "22", "37", "38", "39", "40"]
        }
        _ => &[],
    };
    SyntaxError::from_code(code).filter(|_| allowed.contains(&code))
}

#[derive(Debug, Clone)]
struct ContrlBuilderInner {
    release: Release,
    message_ref: String,
    interchange_ref: String,
    /// This CONTRL's own sender — the party acknowledging.
    sender_id: Option<String>,
    /// This CONTRL's own recipient — the sender of the acknowledged interchange.
    receiver_id: Option<String>,
    /// `UCI` S002 / S003: the acknowledged interchange's `UNB` DE 0004 and DE
    /// 0010, when they are not the swap of this CONTRL's own pair.
    subject: Option<(String, String)>,
    subject_qualifiers: Option<(String, String)>,
    action_code: String,
    /// `UCI` DE 0085, on a Syntaxfehlermeldung.
    syntax_error: Option<String>,
}

/// Fluent builder for `CONTRL` (Syntax and Service Report) messages.
///
/// CONTRL is the UN/EDIFACT acknowledgement message — it reports whether
/// a received interchange was accepted or rejected.
///
/// # `UCI` S002 / S003 echo the acknowledged interchange
///
/// CONTRL MIG 2.0b, `UCI` Bemerkung (S. 7): „In den Datenelementgruppen S002
/// und S003 werden die Marktpartner-IDs aus der Übertragungsdatei übernommen";
/// the interchange is identified „durch das Kopieren der Datenelemente zum
/// Absender der Übertragungsdatei, zum Empfänger der Übertragungsdatei und zur
/// Datenaustauschreferenz in die identischen Datenelemente dieses Segmentes".
/// S002 is therefore the **received** `UNB` DE 0004 and S003 the received DE
/// 0010 — not this CONTRL's own direction. [`sender`](ContrlBuilder::sender)
/// and [`receiver`](ContrlBuilder::receiver) name this CONTRL's own parties,
/// so by default S002 is the receiver and S003 the sender;
/// [`for_interchange`](ContrlBuilder::for_interchange) and
/// [`answering`](ContrlBuilder::answering) copy the received pair verbatim,
/// which matters when the received DE 0010 is not the MP-ID that answers.
///
/// # Type-state
///
/// [`build`](ContrlBuilder::build) is only available once both
/// [`sender`](ContrlBuilder::sender) and [`receiver`](ContrlBuilder::receiver)
/// have been called.
///
/// # Example
///
/// ```rust,no_run
/// use edi_energy::Release;
/// use edi_energy::builders::ContrlBuilder;
///
/// let msg = ContrlBuilder::new(Release::new("1.0a"))
///     .interchange_ref("INTER-2024-001")
///     .sender("9900111222333")
///     .receiver("9900444555666")
///     .accept()
///     .build()?;
///
/// assert_eq!(msg.uci().unwrap().action_code.as_deref(), Some("7"));
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
#[must_use = "Builder must be consumed via .build() or .serialize()"]
pub struct ContrlBuilder<S = Unset, R = Unset> {
    _ph: PhantomData<fn() -> (S, R)>,
    inner: ContrlBuilderInner,
}

impl ContrlBuilder<Unset, Unset> {
    /// Create a builder for the given EDI@Energy CONTRL release.
    pub fn new(release: Release) -> Self {
        Self {
            _ph: PhantomData,
            inner: ContrlBuilderInner {
                release,
                message_ref: "1".to_owned(),
                interchange_ref: String::new(),
                sender_id: None,
                receiver_id: None,
                subject: None,
                subject_qualifiers: None,
                action_code: "7".to_owned(),
                syntax_error: None,
            },
        }
    }
}

impl<S, R> ContrlBuilder<S, R> {
    /// Address this CONTRL as the acknowledgement of a received interchange.
    ///
    /// Mirrors the UNB parties and carries the received Datenaustauschreferenz
    /// into UCI element 0. A CONTRL acknowledges the **interchange**, not a
    /// message inside it, which is why this takes the header rather than a
    /// [`ReceiptContext`](crate::interchange::ReceiptContext): a syntax failure
    /// can prevent any message from being identified at all.
    ///
    /// ```rust,no_run
    /// # #[cfg(all(feature = "contrl", feature = "utilmd"))]
    /// # fn main() -> Result<(), edi_energy::Error> {
    /// use edi_energy::{Platform, Release};
    /// use edi_energy::builders::ContrlBuilder;
    ///
    /// # let wire: &[u8] = b"";
    /// let received = Platform::with_all_profiles().parse_interchange_full(wire)?;
    /// let ack = ContrlBuilder::new(Release::new("2.0c"))
    ///     .for_interchange(&received.header)
    ///     .accept()
    ///     .serialize()?;
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "contrl", feature = "utilmd")))]
    /// # fn main() {}
    /// ```
    pub fn for_interchange(
        mut self,
        header: &crate::interchange::InterchangeHeader,
    ) -> ContrlBuilder<Set, Set> {
        self.inner.subject_qualifiers = Some((
            header.sender_qualifier.to_string(),
            header.receiver_qualifier.to_string(),
        ));
        self.inner.sender_id = Some(header.receiver_id.to_string());
        self.inner.receiver_id = Some(header.sender_id.to_string());
        self.inner.subject = Some((header.sender_id.to_string(), header.receiver_id.to_string()));
        self.inner.interchange_ref = header.control_ref.to_string();
        self.transition()
    }

    /// Echo the acknowledged interchange's `UNB` DE 0004 (`sender`) and DE 0010
    /// (`receiver`) in `UCI` S002 / S003, verbatim.
    ///
    /// Needed only when they are not the swap of this CONTRL's own parties —
    /// an interchange addressed to an MP-ID other than the one answering.
    pub fn answering(mut self, sender: impl Into<String>, receiver: impl Into<String>) -> Self {
        self.inner.subject_qualifiers = None;
        self.inner.subject = Some((sender.into(), receiver.into()));
        self
    }

    /// Echo the acknowledged UNB's two DE 0007 qualifiers in UCI S002 and S003.
    pub fn subject_qualifiers(
        mut self,
        sender: impl Into<String>,
        receiver: impl Into<String>,
    ) -> Self {
        self.inner.subject_qualifiers = Some((sender.into(), receiver.into()));
        self
    }

    fn transition<S2, R2>(self) -> ContrlBuilder<S2, R2> {
        ContrlBuilder {
            _ph: PhantomData,
            inner: self.inner,
        }
    }

    /// Set this CONTRL's sender — the party acknowledging, which is the
    /// recipient of the acknowledged interchange (`UCI` S003 by default).
    pub fn sender(mut self, id: impl Into<String>) -> ContrlBuilder<Set, R> {
        self.inner.sender_id = Some(id.into());
        self.transition()
    }

    /// Set this CONTRL's recipient — the sender of the acknowledged interchange
    /// (`UCI` S002 by default).
    pub fn receiver(mut self, id: impl Into<String>) -> ContrlBuilder<S, Set> {
        self.inner.receiver_id = Some(id.into());
        self.transition()
    }

    /// Set the interchange control reference being acknowledged (UCI element 0).
    pub fn interchange_ref(mut self, reference: impl Into<String>) -> Self {
        self.inner.interchange_ref = reference.into();
        self
    }

    /// Override the message reference number.  Defaults to `"1"`.
    pub fn message_ref(mut self, reference: impl Into<String>) -> Self {
        self.inner.message_ref = reference.into();
        self
    }

    /// Empfangsbestätigung: `UCI` DE 0083 = `7` — „Übertragung bestätigt"
    /// (CONTRL AHB 1.0 Kap. 2: „Empfangsbestätigung (UCI DE0083 = 7)").
    pub fn accept(mut self) -> Self {
        "7".clone_into(&mut self.inner.action_code);
        self.inner.syntax_error = None;
        self
    }

    /// Syntaxfehlermeldung: `UCI` DE 0083 = `4` — „Diese Ebene und alle
    /// tieferen Ebenen zurückgewiesen" (CONTRL AHB 1.0 Kap. 2), with the DE
    /// 0085 Syntaxfehler code the AHB admits at interchange level (`2`, `7`,
    /// `12`, `13`, `16`, `20`, `21`, `23`, `25`, `26`, `28`, `29`, `32`).
    pub fn reject(mut self, syntax_error: impl Into<String>) -> Self {
        "4".clone_into(&mut self.inner.action_code);
        self.inner.syntax_error = Some(syntax_error.into());
        self
    }

    /// Set an explicit `UCI` action code (DE 0083).
    ///
    /// Prefer [`accept`][Self::accept] / [`reject`][Self::reject]: the AHB
    /// admits exactly `7` and `4` here.
    pub fn action_code(mut self, code: impl Into<String>) -> Self {
        self.inner.action_code = code.into();
        self
    }
}

impl ContrlBuilder<Set, Set> {
    fn subject(&self) -> Result<ContrlSubject, Error> {
        let (sender, receiver) = match &self.inner.subject {
            Some((s, r)) => (s.as_str(), r.as_str()),
            None => (
                self.inner.receiver_id.as_deref().unwrap_or(""),
                self.inner.sender_id.as_deref().unwrap_or(""),
            ),
        };

        let derive = super::interchange::unb_qualifier_or_refuse;
        let (sender_qualifier, receiver_qualifier) = match &self.inner.subject_qualifiers {
            Some((s, r))
                if [s, r]
                    .into_iter()
                    .all(|q| matches!(q.as_str(), "14" | "500" | "502")) =>
            {
                (s.as_str(), r.as_str())
            }
            Some(_) => {
                return Err(Error::Serialize(
                    "UCI requires an original UNB qualifier of 14, 500 or 502 for each party"
                        .into(),
                ));
            }
            None => (derive(sender)?, derive(receiver)?),
        };
        let address = InterchangeAddress::new(
            Charset::UnoC,
            SyntaxVersion::V3,
            Party::new(sender).with_qualifier(sender_qualifier),
            Party::new(receiver).with_qualifier(receiver_qualifier),
            &self.inner.interchange_ref,
        )
        .map_err(Error::write)?;
        Ok(ContrlSubject::new(address))
    }

    fn report(
        &self,
        subject: &ContrlSubject,
        locations: &[ContrlLocation],
    ) -> Result<Contrl, Error> {
        let identifier = ContrlIdentifier::syntax_3()
            .with_association(self.inner.release.as_str())
            .map_err(Error::write)?;
        let options = ContrlOptions::new()
            .identifier(identifier)
            .rejection(RejectionScope::Interchange);
        Contrl::from_locations(subject, locations, &options)
            .map_err(Error::write)?
            .with_message_reference(&self.inner.message_ref)
            .map_err(Error::write)
    }

    fn interchange_report(&self) -> Result<Contrl, Error> {
        let subject = self.subject()?;
        match (
            self.inner.action_code.as_str(),
            self.inner.syntax_error.as_deref(),
        ) {
            ("7", None) => self.report(&subject, &[]),
            ("4", Some(code)) => {
                let error = contrl_syntax_error(ReportingLevel::Interchange, code)
                    .ok_or_else(|| Error::Serialize(format!("invalid UCI DE 0085: {code}")))?;
                self.report(
                    &subject,
                    &[ContrlLocation::uci(error).map_err(Error::write)?],
                )
            }
            _ => Err(Error::Serialize(
                "UCI requires acceptance or a classified rejection".into(),
            )),
        }
    }

    /// Reject the whole interchange and identify each faulty message in report order.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty report or a location outside its message.
    pub fn serialize_message_rejection(
        self,
        reports: Vec<(MessageIdentity, ContrlLocation)>,
    ) -> Result<Vec<u8>, Error> {
        if reports.is_empty() {
            return Err(Error::Serialize(
                "a message rejection requires a fault".into(),
            ));
        }
        let mut subject = self.subject()?;
        let mut locations = Vec::with_capacity(reports.len());
        for (index, (identity, location)) in reports.into_iter().enumerate() {
            if !location.is_exact()
                || location.message() != Some(index)
                || location.group().is_some()
            {
                return Err(Error::Serialize(
                    "fault does not identify its reported message".into(),
                ));
            }
            if contrl_syntax_error(location.level(), location.error().code()).is_none()
                || (location.level() == ReportingLevel::Message
                    && (location.service_segment().is_none()
                        || location.element_position().is_some()))
            {
                return Err(Error::Serialize(
                    "fault cannot be reported at this BDEW level".into(),
                ));
            }
            subject = subject.with_message(identity).map_err(Error::write)?;
            locations.push(location);
        }
        self.report(&subject, &locations)?
            .to_bytes()
            .map_err(Error::write)
    }

    /// Build and serialize the message to EDIFACT bytes.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if serialization fails.
    pub fn serialize(self) -> Result<Vec<u8>, Error> {
        self.interchange_report()?.to_bytes().map_err(Error::write)
    }

    /// Build a typed [`crate::messages::contrl::ContrlMessage`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if EDIFACT serialization or parsing fails.
    pub fn build(self) -> Result<crate::messages::contrl::ContrlMessage, Error> {
        let message_ref = self.inner.message_ref.clone();
        let assoc_code = self.inner.release.as_str().to_owned();
        let segments = self.interchange_report()?.segments();
        Ok(crate::messages::contrl::ContrlMessage::from_parts(
            segments,
            message_ref.as_str(),
            assoc_code.as_str(),
            None, // CONTRL has no BGM → no Pruefidentifikator
        ))
    }
}
