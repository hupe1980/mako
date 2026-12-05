use edifact::OwnedSegment;

use crate::{
    MessageType,
    messages::{
        core::MessageCore,
        segments::{Bgm, Dtm, Nad, collect_dtm, find_bgm, find_nad},
    },
};

/// IFTSTA — International Multimodal Status Report message.
///
/// | Field      | Segment | Meaning                             |
/// |------------|---------|-------------------------------------|
/// | `bgm`      | BGM     | Document type / message reference   |
/// | `dtm`      | DTM     | Date / time segments                |
/// | `sender`   | NAD+MS  | Message sender                      |
/// | `receiver` | NAD+MR  | Message receiver                    |
#[derive(Debug, Clone)]
pub struct IftstaMessage {
    pub(crate) core: MessageCore,
    /// BGM — beginning of message.
    bgm: Option<Bgm>,
    /// DTM — date/time segments.
    dtm: Vec<Dtm>,
    /// NAD+MS — message sender.
    sender: Option<Nad>,
    /// NAD+MR — message receiver.
    receiver: Option<Nad>,
}

/// A single commercial refusal with the original named by its SG15 reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotationRefusal<'a> {
    /// BGM number of the refusal.
    pub document: &'a str,
    /// NAD+MS market party.
    pub sender: &'a str,
    /// NAD+MR market party.
    pub receiver: &'a str,
    /// Original REQOTE (AAV) or QUOTES (AAG) document number.
    pub request: &'a str,
    /// STS DE 9013 decision.
    pub code: &'a str,
    /// STS DE 1131 decision tree.
    pub tree: &'a str,
    /// SG14 LOC+172 Meldepunkt.
    pub location: Option<&'a str>,
    /// SG15 DTM+469 earliest delivery, in format 303.
    pub earliest: Option<time::OffsetDateTime>,
    /// Header DTM+137 creation instant.
    pub created: time::OffsetDateTime,
    /// SG25 FTX+ACB explanation.
    pub text: Option<&'a str>,
}

fn refusal_party(segment: &OwnedSegment) -> Option<&str> {
    let party = segment.component_str(1, 0)?;
    crate::AgencyCode::for_mp_id(party)?;
    matches!(segment.component_str(1, 2), Some("9" | "293")).then_some(party)
}

impl IftstaMessage {
    /// IFTSTA AHB 2.1 ch. 6.8, pp. 36–38. A reference belongs to its own consignment and status.
    #[must_use]
    pub fn quotation_refusal(&self) -> Option<QuotationRefusal<'_>> {
        self.commercial_refusal("21033", "AAV")
    }

    /// IFTSTA 21032 identifies the MSB offer by SG15 RFF+AAG (AHB 2.1, ch. 6.8, p. 38).
    #[must_use]
    pub fn billing_offer_refusal(&self) -> Option<QuotationRefusal<'_>> {
        self.commercial_refusal("21032", "AAG")
            .filter(|r| r.location.is_some() && r.earliest.is_none())
    }

    fn commercial_refusal(
        &self,
        expected_pid: &str,
        qualifier: &str,
    ) -> Option<QuotationRefusal<'_>> {
        let mut document = None;
        let mut created = None;
        let mut sender = None;
        let mut receiver = None;
        let mut cni = false;
        let mut location = None;
        let mut status = None;
        let mut pid = None;
        let mut request = None;
        let mut earliest = None;
        let mut gid = false;
        let mut text = None;
        for s in self.segments() {
            let value = |el, component| {
                s.component_str(el, component)
                    .filter(|v| !v.trim().is_empty())
            };
            match s.tag.as_ref() {
                "BGM" if !cni && value(0, 0) == Some("Z09") && document.is_none() => {
                    document = Some(value(1, 0)?);
                }
                "NAD" if !cni => {
                    let party = refusal_party(s)?;
                    match value(0, 0)? {
                        "MS" if sender.is_none() => sender = Some(party),
                        "MR" if receiver.is_none() => receiver = Some(party),
                        _ => return None,
                    }
                }
                "CNI" if !cni && value(0, 0) == Some("1") => cni = true,
                "LOC"
                    if cni
                        && status.is_none()
                        && location.is_none()
                        && value(0, 0) == Some("172") =>
                {
                    location = Some(value(1, 0)?);
                }
                "STS"
                    if cni
                        && status.is_none()
                        && value(0, 0) == Some("Z20")
                        && value(1, 0) == Some("Z32") =>
                {
                    status = Some((value(2, 0)?, value(2, 1)?));
                }
                "RFF" if status.is_some() && !gid => match value(0, 0)? {
                    "Z13" if pid.is_none() && value(0, 1) == Some(expected_pid) => pid = Some(()),
                    q if q == qualifier && request.is_none() => request = Some(value(0, 1)?),
                    _ => return None,
                },
                "DTM" => {
                    let slot = match (value(0, 0)?, cni) {
                        ("137", false)
                            if document.is_some() && sender.is_none() && receiver.is_none() =>
                        {
                            &mut created
                        }
                        ("469", true) if status.is_some() && !gid => &mut earliest,
                        _ => return None,
                    };
                    if slot.is_some() || value(0, 2) != Some("303") {
                        return None;
                    }
                    *slot = Some(
                        edifact::DtmValue::parse(value(0, 1)?, "303")
                            .ok()?
                            .to_offset_date_time()
                            .ok()?,
                    );
                }
                "GID" if status.is_some() && !gid => {
                    value(0, 0)?;
                    gid = true;
                }
                "FTX" if gid && text.is_none() && value(0, 0) == Some("ACB") => {
                    text = Some(value(3, 0)?);
                }
                "BGM" | "NAD" | "CNI" | "LOC" | "STS" | "RFF" | "GID" | "FTX" => return None,
                _ => {}
            }
        }
        pid?;
        if gid && text.is_none() {
            return None;
        }
        let (code, tree) = status?;
        Some(QuotationRefusal {
            created: created?,
            document: document?,
            sender: sender?,
            receiver: receiver?,
            request: request?,
            code,
            tree,
            location,
            earliest,
            text,
        })
    }

    #[must_use]
    pub(crate) fn from_parts(
        segments: Vec<OwnedSegment>,
        message_ref: impl Into<Box<str>>,
        assoc_code: impl Into<Box<str>>,
        pruefidentifikator: Option<u32>,
    ) -> Self {
        let (bgm, dtm, sender, receiver) = (
            find_bgm(&segments),
            collect_dtm(&segments),
            find_nad(&segments, "MS"),
            find_nad(&segments, "MR"),
        );
        Self {
            core: MessageCore::new(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
                MessageType::Iftsta,
            ),
            bgm,
            dtm,
            sender,
            receiver,
        }
    }

    /// The message reference number from UNH (DE 0062).
    /// The EDI@Energy release / association code from UNH DE 0057.
    #[must_use]
    pub fn assoc_code(&self) -> &str {
        &self.core.assoc_code
    }
    /// Raw parsed segments (authoritative for validation and serialization).
    #[must_use]
    pub fn segments(&self) -> &[OwnedSegment] {
        &self.core.segments
    }

    /// BGM — beginning of message.  Returns `None` when absent or malformed.
    #[must_use]
    pub fn bgm(&self) -> Option<&Bgm> {
        self.bgm.as_ref()
    }

    /// DTM — message-level date/time segments.
    #[must_use]
    pub fn dtm(&self) -> &[Dtm] {
        &self.dtm
    }

    /// SG15 STS C556 DE 9013 for one matching category/status with no Codeliste (IFTSTA AHB 2.1 ch. 6.4, pp. 25–26).
    #[must_use]
    pub fn unlisted_status_reason(&self, category: &str, status: &str) -> Option<&str> {
        let mut reports = self.segments().iter().filter(|s| s.tag == "STS");
        let report = reports.next()?;
        if reports.next().is_some()
            || report.component_str(0, 0) != Some(category)
            || report.component_str(1, 0) != Some(status)
            || report.component_str(2, 1).is_some_and(|s| !s.is_empty())
        {
            return None;
        }
        report
            .component_str(2, 0)
            .filter(|reason| !reason.is_empty())
    }

    /// NAD+MS — message sender.  Returns `None` when absent or malformed.
    #[must_use]
    pub fn sender(&self) -> Option<&Nad> {
        self.sender.as_ref()
    }

    /// NAD+MR — message recipient.  Returns `None` when absent or malformed.
    #[must_use]
    pub fn receiver(&self) -> Option<&Nad> {
        self.receiver.as_ref()
    }
}

impl_edi_energy_message!(IftstaMessage);
