//! A candidate release: a Konsultationsfassung loaded beside the binding
//! profiles to ask which messages the next Formatversion would refuse.
//!
//! A candidate is never binding (the binding edition is the source of the
//! Prüfschablone): it is loaded at runtime from a directory the caller names,
//! never embedded by `build.rs`, and never registered into a
//! [`ReleaseRegistry`](crate::ReleaseRegistry), so ingest cannot select it. Its
//! `candidate.json` names it a `Konsultationsfassung`, records the SHA-256 of
//! every consultation PDF it was imported from, and lists the
//! Prüfidentifikatoren `cargo xtask profile-diff` reports changed against the
//! binding Formatversion it is compared with.
//!
//! The comparison is between **verdicts** on one message, never between the
//! two documents: the message is validated by the same profile validator as
//! ingest under its binding profile and under the candidate, and only a
//! refusal the candidate adds is reported.

use std::collections::BTreeMap;
use std::path::Path;

use edifact::{OwnedSegment, ValidationIssue};
use serde::{Deserialize, Serialize};

use crate::profile::PartnerContext;
use crate::profile::validate::bars_sending;
use crate::{Error, Profile, ProfileError};

/// The one status a candidate carries.
pub const KONSULTATIONSFASSUNG: &str = "Konsultationsfassung";

/// One consultation document a candidate was imported from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateSource {
    /// The file name in the document mirror.
    pub file: String,
    /// SHA-256 of the file, lower-case hex.
    pub sha256: String,
}

/// `candidate.json`: what a candidate is and what it changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateManifest {
    /// `UTILMD`, `MSCONS`, … as in `UNH` DE 0065.
    pub message_type: String,
    /// The candidate's directory name, `fv<yyyymmdd>[_gas]`.
    pub fv: String,
    /// Always [`KONSULTATIONSFASSUNG`].
    pub status: String,
    /// The binding Formatversion it is compared with, `fv<yyyymmdd>[_gas]`.
    pub against: String,
    /// The MIG and AHB PDF filenames and their lowercase SHA-256 digests.
    pub sources: Vec<CandidateSource>,
    /// Prüfidentifikatoren whose Prüfschablone differs from `against`.
    pub changed_pids: Vec<u32>,
    /// Prüfidentifikatoren the candidate adds.
    pub added_pids: Vec<u32>,
    /// Prüfidentifikatoren the candidate removes.
    pub removed_pids: Vec<u32>,
}

impl CandidateManifest {
    /// Whether the manifest names a Konsultationsfassung — the only thing a
    /// candidate may be.
    #[must_use]
    pub fn is_candidate(&self) -> bool {
        self.status == KONSULTATIONSFASSUNG
    }

    fn check(&self) -> Result<(), ProfileError> {
        let invalid = |field: &'static str, value: &str, reason: &str| ProfileError::InvalidField {
            field,
            value: value.to_owned(),
            reason: reason.to_owned(),
        };
        if !self.is_candidate() {
            return Err(invalid(
                "status",
                &self.status,
                "a candidate is a Konsultationsfassung and never binding",
            ));
        }
        if self.sources.is_empty() {
            return Err(invalid(
                "sources",
                "",
                "a candidate names its consultation PDFs",
            ));
        }
        for s in &self.sources {
            if s.sha256.len() != 64
                || !s
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(invalid("sources.sha256", &s.sha256, "not a SHA-256"));
            }
        }
        Ok(())
    }
}

/// A loaded candidate: its manifest and its profile.
#[derive(Debug)]
pub struct Candidate {
    manifest: CandidateManifest,
    profile: Profile,
}

impl Candidate {
    /// Load a candidate from `candidate.json`, `mig.json` and `ahb.json`.
    ///
    /// # Errors
    ///
    /// When the documents disagree on the message type or source files and digests,
    /// fail to parse, or describe a status other than Konsultationsfassung.
    pub fn from_json(candidate: &str, mig: &str, ahb: &str) -> Result<Self, ProfileError> {
        let manifest: CandidateManifest =
            serde_json::from_str(candidate).map_err(|e| ProfileError::InvalidField {
                field: "candidate.json",
                value: String::new(),
                reason: e.to_string(),
            })?;
        manifest.check()?;
        let profile = Profile::from_json(mig, ahb)?;
        if profile.message_type().as_str() != manifest.message_type {
            return Err(ProfileError::InvalidField {
                field: "message_type",
                value: manifest.message_type,
                reason: format!("the profile is {}", profile.message_type()),
            });
        }
        let mut declared: Vec<_> = manifest
            .sources
            .iter()
            .map(|source| (source.file.as_str(), Some(source.sha256.as_str())))
            .collect();
        let mut extracted = [&profile.mig.source, &profile.ahb.source]
            .map(|source| (source.file.as_str(), source.sha256.as_deref()));
        declared.sort_unstable();
        extracted.sort_unstable();
        if declared != extracted {
            return Err(ProfileError::InvalidField {
                field: "sources",
                value: manifest.fv,
                reason: "expected the MIG and AHB source filenames and SHA-256 digests".into(),
            });
        }
        Ok(Self { manifest, profile })
    }

    /// Load the candidate in `dir` (`candidate.json`, `mig.json`, `ahb.json`).
    ///
    /// # Errors
    ///
    /// A file that cannot be read, and everything [`Self::from_json`] refuses.
    pub fn load_dir(dir: &Path) -> Result<Self, ProfileError> {
        let read = |name: &'static str| {
            std::fs::read_to_string(dir.join(name)).map_err(|e| ProfileError::InvalidField {
                field: name,
                value: dir.display().to_string(),
                reason: e.to_string(),
            })
        };
        Self::from_json(
            &read("candidate.json")?,
            &read("mig.json")?,
            &read("ahb.json")?,
        )
    }

    /// The manifest.
    #[must_use]
    pub fn manifest(&self) -> &CandidateManifest {
        &self.manifest
    }

    /// The candidate's profile — for comparison only, never for ingest.
    #[must_use]
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// The verdict of `binding` and of the candidate on `message`, compared.
    ///
    /// `binding` is the profile ingest selects for the message (its wire
    /// release on its date). A Prüfidentifikator one of the two profiles lacks
    /// is reported apart; one outside `changed_pids` is not re-validated.
    #[must_use]
    pub fn compare(
        &self,
        binding: &Profile,
        message: &InterchangeMessage,
        partners: &PartnerContext,
    ) -> Comparison {
        let pid = message.pid_for(binding);
        self.profile.compare(
            binding,
            message,
            partners,
            pid,
            binding.mig.pid_exempt || pid.is_some_and(|p| self.manifest.changed_pids.contains(&p)),
        )
    }
}

impl Profile {
    /// Replay one message against two explicitly selected profiles, including unchanged PIDs.
    #[must_use]
    pub fn compare_message(
        &self,
        binding: &Self,
        message: &InterchangeMessage,
        partners: &PartnerContext,
    ) -> Comparison {
        self.compare(binding, message, partners, message.pid_for(binding), true)
    }

    fn compare(
        &self,
        binding: &Self,
        message: &InterchangeMessage,
        partners: &PartnerContext,
        pid: Option<u32>,
        revalidate: bool,
    ) -> Comparison {
        // Read off the two profiles, not the manifest's lists: a column the
        // candidate lacks has no verdict to compare.
        if let Some(p) = pid {
            let (was, is) = (
                binding.anwendungsfall(p).is_some(),
                self.anwendungsfall(p).is_some(),
            );
            if was && !is {
                return Comparison::PidRemoved { pid: p };
            }
            if is && !was {
                return Comparison::PidAdded { pid: p };
            }
        }
        if !revalidate {
            return Comparison::NotRevalidated { pid };
        }
        let typed = pid.and_then(|p| crate::Pruefidentifikator::new(p).ok());
        let verdict = |profile: &Profile| -> Vec<ValidationIssue> {
            profile
                .validate_with_partners(&message.segments, typed, partners, message.decimal_mark)
                .into_iter()
                .filter(bars_sending)
                .collect()
        };
        let mut before = BTreeMap::<_, usize>::new();
        for issue in verdict(binding) {
            *before.entry(key(&issue)).or_default() += 1;
        }
        let refusals: Vec<NewRefusal> = verdict(self)
            .into_iter()
            .filter(|issue| {
                if let Some(count) = before.get_mut(&key(issue))
                    && *count > 0
                {
                    *count -= 1;
                    return false;
                }
                true
            })
            .map(|i| self.refusal(pid, i))
            .collect();
        if refusals.is_empty() {
            Comparison::Unchanged
        } else {
            Comparison::Worse(refusals)
        }
    }

    fn refusal(&self, pid: Option<u32>, issue: ValidationIssue) -> NewRefusal {
        NewRefusal {
            regel: issue
                .rule_id
                .as_deref()
                .and_then(|r| self.rule_text(pid?, r)),
            rule_id: issue.rule_id,
            segment: issue.segment_tag,
            segment_position: issue.segment_position,
            message: issue.message,
        }
    }

    /// The candidate AHB's words for the place a rule id names
    /// (`AHB-<pid>-<nr>-…`): the status as printed and every Bedingung it
    /// cites, with its text.
    fn rule_text(&self, pid: u32, rule_id: &str) -> Option<RuleText> {
        let nr = rule_id
            .strip_prefix(&format!("AHB-{pid}-"))?
            .split('-')
            .next()?;
        let af = self.anwendungsfall(pid)?;
        let status: Vec<String> = af
            .rows
            .iter()
            .filter(|r| r.nr.as_deref() == Some(nr) || r.before.as_deref() == Some(nr))
            .flat_map(|r| r.status.iter().cloned())
            .chain(
                af.elements
                    .iter()
                    .filter(|e| e.nr == nr)
                    .flat_map(|e| e.operands.iter().map(|o| o.operand.clone())),
            )
            .collect();
        let mut bedingungen = BTreeMap::new();
        for expr in &status {
            for id in cited(expr) {
                if let Some(text) = self.ahb.conditions.get(&id) {
                    bedingungen.insert(id, text.clone());
                }
            }
        }
        Some(RuleText {
            status,
            bedingungen,
        })
    }
}

type FindingLocation = (
    Option<String>,
    Option<String>,
    Option<u32>,
    Option<u16>,
    Option<u16>,
);

fn key(issue: &ValidationIssue) -> FindingLocation {
    (
        issue.rule_id.clone(),
        issue.segment_tag.clone(),
        issue.segment_position,
        issue.element_index,
        issue.component_index,
    )
}

/// The `[n]` a status expression cites.
fn cited(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = expr;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find(']') else { break };
        out.push(rest[..close].to_owned());
        rest = &rest[close + 1..];
    }
    out
}

/// What a candidate says about one message, compared with its binding profile.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", content = "details", rename_all = "snake_case")]
pub enum Comparison {
    /// The candidate does not change the message's Prüfidentifikator: not
    /// re-validated.
    NotRevalidated {
        /// The message's Prüfidentifikator, where it carries one.
        pid: Option<u32>,
    },
    /// The candidate removes the Prüfidentifikator.
    PidRemoved {
        /// The removed Prüfidentifikator.
        pid: u32,
    },
    /// The candidate adds the Prüfidentifikator, which the binding release
    /// does not carry.
    PidAdded {
        /// The added Prüfidentifikator.
        pid: u32,
    },
    /// Re-validated, and refused by nothing the binding profile did not
    /// refuse.
    Unchanged,
    /// Refusals the candidate adds.
    Worse(Vec<NewRefusal>),
}

/// One refusal the candidate adds.
#[derive(Debug, Clone, Serialize)]
pub struct NewRefusal {
    /// The rule (`AHB-55001-00047-STS-MISSING`, `MIG-…`).
    pub rule_id: Option<String>,
    /// The segment tag the refusal sits on.
    pub segment: Option<String>,
    /// One-based position of the segment in its message, `UNH` = 1.
    pub segment_position: Option<u32>,
    /// The validator's sentence.
    pub message: String,
    /// The candidate AHB's words for the place, where the rule names one.
    pub regel: Option<RuleText>,
}

/// The candidate AHB's words for one place.
#[derive(Debug, Clone, Serialize)]
pub struct RuleText {
    /// The status and operands as printed (`Muss [10]`, `X [931]`).
    pub status: Vec<String>,
    /// Every Bedingung cited, with its text.
    pub bedingungen: BTreeMap<String, String>,
}

/// One message (`UNH` … `UNT`) out of an interchange.
#[derive(Debug, Clone)]
pub struct InterchangeMessage {
    /// `UNH` DE 0065.
    pub message_type: String,
    /// `UNH` DE 0057, the wire release.
    pub release: String,
    /// `UNH` DE 0062, the message reference.
    pub message_ref: String,
    /// The decimal mark the interchange's `UNA` declares.
    pub decimal_mark: char,
    /// The message's segments, `UNH` … `UNT`.
    pub segments: Vec<OwnedSegment>,
}

impl InterchangeMessage {
    /// The Prüfidentifikator in the location declared by the baseline profile.
    #[must_use]
    pub fn pid_for(&self, binding: &Profile) -> Option<u32> {
        crate::profile::validate::column_pid(
            binding,
            &self.segments,
            crate::pid_scan::detect(&self.segments, binding.pid_source()),
        )
    }
}

/// Read one local archive file within the parser's input budget.
///
/// # Errors
///
/// An unreadable, oversized or incomplete interchange.
#[must_use = "unread interchanges must be accounted for"]
pub fn read_interchange(reader: impl std::io::Read) -> Result<Vec<InterchangeMessage>, Error> {
    use std::io::Read;
    let limit = crate::parse::DEFAULT_MAX_INPUT_BYTES;
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("interchange exceeds the {limit}-byte limit"),
        )
        .into());
    }
    interchange_messages(&bytes)
}

/// Every message of an interchange, for comparison.
///
/// # Errors
///
/// Bytes that are no EDIFACT interchange.
pub fn interchange_messages(bytes: &[u8]) -> Result<Vec<InterchangeMessage>, Error> {
    let decimal_mark = crate::una_decimal_mark(bytes);
    let decoded = edifact::decode_interchange(bytes).map_err(Error::Parse)?;
    let cfg = crate::ParseConfig::default().to_reader_config();
    let segments: Vec<OwnedSegment> = edifact::from_reader_with_config(decoded.as_ref(), cfg)
        .collect::<Result<_, _>>()
        .map_err(Error::Parse)?;
    // A complete prefix of a damaged archive file cannot establish its coverage.
    let envelope = edifact::validate_envelope(&segments).map_err(Error::Parse)?;
    if envelope.messages.is_empty() {
        return Err(Error::MissingSegment("UNH"));
    }
    let mut out = Vec::with_capacity(envelope.messages.len());
    let mut current: Option<Vec<OwnedSegment>> = None;
    for segment in segments {
        match &*segment.tag {
            "UNH" => current = Some(vec![segment]),
            "UNT" => {
                if let Some(mut m) = current.take() {
                    m.push(segment);
                    out.push(message(m, decimal_mark));
                }
            }
            _ => {
                if let Some(m) = current.as_mut() {
                    m.push(segment);
                }
            }
        }
    }
    Ok(out)
}

fn message(segments: Vec<OwnedSegment>, decimal_mark: char) -> InterchangeMessage {
    let unh = &segments[0];
    let part = |e: usize, c: usize| unh.component_str(e, c).unwrap_or_default().to_owned();
    InterchangeMessage {
        message_type: part(1, 0),
        release: part(1, 4),
        message_ref: unh.element_str(0).unwrap_or_default().to_owned(),
        decimal_mark,
        segments,
    }
}
