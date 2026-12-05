use edifact::{OwnedSegment, ProfileRulePack, ValidationIssue};

use crate::{
    MessageType,
    messages::{
        core::MessageCore,
        segments::{Bgm, Dtm, Nad, collect_dtm, find_bgm, find_nad},
    },
};

/// INSRPT — Inspection Report message.
///
/// | Field      | Segment | Meaning                             |
/// |------------|---------|-------------------------------------|
/// | `bgm`      | BGM     | Document type / message reference   |
/// | `dtm`      | DTM     | Date / time segments                |
/// | `sender`   | NAD+MS  | Message sender                      |
/// | `receiver` | NAD+MR  | Message receiver                    |
#[derive(Debug, Clone)]
pub struct InsrptMessage {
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

/// The addressed SG3 inspection transaction and its SG4 predecessor (INSRPT AHB 1.1g, 11.12.2025, pp. 7, 15 and 19).
#[derive(Clone, Copy, Debug)]
pub struct InspectionTransaction<'a> {
    /// SG2 NAD+MS.
    pub sender: &'a str,
    /// SG2 NAD+MR.
    pub receiver: &'a str,
    /// SG3 DOC DE1004.
    pub transaction: &'a str,
    /// SG4 AAV or TN for the applicable column.
    pub original: Option<&'a str>,
    /// SG8 LOC+172 shared by the report's positions.
    pub location: &'a str,
    /// SG8 Z21 identifies the affected Messlokation on 23011/23012 (AHB 1.1g p. 21).
    pub affected_meter: Option<&'a str>,
}

impl InsrptMessage {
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
                MessageType::Insrpt,
            ),
            bgm,
            dtm,
            sender,
            receiver,
        }
    }

    /// One report per message; an AAV or TN must belong to its own DOC before the first position.
    #[must_use]
    pub fn transaction(&self, pid: u32) -> Option<InspectionTransaction<'_>> {
        let (doc_code, qualifier) = match pid {
            23001 => ("21", None),
            23003 | 23004 => ("22", Some("AAV")),
            23008 | 23009 => ("293", Some("TN")),
            23005 | 23011 => ("23", None),
            23012 => ("23", Some("TN")),
            _ => return None,
        };
        let segments = self.segments();
        let start = segments.iter().position(|s| s.tag == "DOC")?;
        let (header, report) = segments.split_at(start);
        let (sender, receiver) = inspection_parties(header)?;
        let doc = report.first()?;
        if doc.component_str(0, 0) != Some(doc_code) {
            return None;
        }
        let transaction = doc.component_str(1, 0).filter(|v| !v.trim().is_empty())?;
        let mut original = None;
        let mut got_pid = false;
        let mut body = report[1..].iter().peekable();
        while let Some(reference) = body.next_if(|s| s.tag == "RFF") {
            let code = reference.component_str(0, 0)?;
            let id = reference
                .component_str(0, 1)
                .filter(|v| !v.trim().is_empty())?;
            match code {
                "Z13" if !got_pid && id.parse::<u32>().ok()? == pid => got_pid = true,
                q if Some(q) == qualifier && original.is_none() => original = Some(id),
                _ => return None,
            }
        }
        if !got_pid || original.is_some() != qualifier.is_some() {
            return None;
        }
        let mut location = None;
        let mut affected_meter = None;
        let mut has_position = false;
        let mut previous = "";
        for s in body {
            let code = s.component_str(0, 0);
            let current = match (s.tag.as_ref(), code) {
                ("LIN", _) => {
                    has_position = true;
                    "LIN"
                }
                ("NAD", Some("DP")) if has_position => "DP",
                ("LOC", Some("172")) if previous == "DP" => {
                    let id = s.component_str(1, 0).filter(|v| !v.trim().is_empty())?;
                    if location.replace(id).is_some_and(|earlier| earlier != id) {
                        return None;
                    }
                    "LOC"
                }
                ("RFF", Some("Z21")) if previous == "LOC" && matches!(pid, 23011 | 23012) => {
                    let id = s.component_str(0, 1).filter(|v| !v.trim().is_empty())?;
                    if affected_meter
                        .replace(id)
                        .is_some_and(|earlier| earlier != id)
                    {
                        return None;
                    }
                    "Z21"
                }
                ("BGM" | "DOC" | "RFF" | "LOC", _) => return None,
                _ => "",
            };
            previous = current;
        }
        Some(InspectionTransaction {
            sender,
            receiver,
            transaction,
            original,
            location: location?,
            affected_meter,
        })
    }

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

fn inspection_parties(header: &[OwnedSegment]) -> Option<(&str, &str)> {
    let mut sender = None;
    let mut receiver = None;
    let mut got_bgm = false;
    for s in header {
        match s.tag.as_ref() {
            "BGM"
                if !got_bgm
                    && s.component_str(0, 0) == Some("4")
                    && s.component_str(1, 0).is_some_and(|v| !v.trim().is_empty()) =>
            {
                got_bgm = true;
            }
            "NAD" if got_bgm => {
                let party = s.component_str(1, 0)?;
                if s.component_str(1, 2)? != crate::AgencyCode::for_mp_id(party)?.as_str() {
                    return None;
                }
                match s.component_str(0, 0)? {
                    "MS" if sender.is_none() => sender = Some(party),
                    "MR" if receiver.is_none() => receiver = Some(party),
                    _ => return None,
                }
            }
            "BGM" | "NAD" | "LOC" | "RFF" | "LIN" => return None,
            _ => {}
        }
    }
    Some((sender?, receiver?))
}

impl_edi_energy_message!(InsrptMessage, sem = insrpt_semantic_pack());

/// `SEM-INSRPT-SG7-PERIOD-ORDER` — Within each `SG7` group, when both
/// `DTM+163` (processing start) and `DTM+164` (processing end) are present,
/// the start must not be after the end.
///
/// Per INSRPT AHB, DTM+164 is mandatory when `STS+Z06+Z10` is present (the
/// "DTM 164 ist Pflicht" condition); this rule validates the ordering constraint.
fn insrpt_semantic_pack() -> ProfileRulePack {
    ProfileRulePack::new("INSRPT-SEM")
        .for_message_type("INSRPT")
        .with_scoped_group_rule_fn(
            "SG7",
            "SEM-INSRPT-SG7-PERIOD-ORDER",
            |_group, segs: &[edifact::Segment<'_>], _ctx, issues: &mut Vec<ValidationIssue>| {
                super::common::check_period_order(segs, "SEM-INSRPT-SG7-PERIOD-ORDER", issues);
            },
        )
}
