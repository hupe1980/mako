//! The MIG and AHB checks over a resolved message.
//!
//! **MIG** (rule ids `MIG-…`): every segment sits at a place of the
//! Nachrichtenstruktur, in order; mandatory places are filled and none is
//! repeated beyond its maximum; each data element keeps its BDEW status
//! (`M`/`R` present, `N` absent), its representation (`an..35`, `n11`) and,
//! where the MIG lists codes, one of them.
//!
//! **AHB** (rule ids `AHB-<pid>-…`): the Prüfschablone of the message's
//! Anwendungsfall — a segment or group with no status in that column is not
//! to be used; one marked `Muss` (unconditionally, or under a Voraussetzung
//! the message satisfies) must be present; a data element takes only the
//! codes the column marks. Allgemeine Festlegungen 6.1d Kap. 6 gives the
//! reading; [`super::conditions`] the Bedingungen.

use std::collections::HashSet;

use edifact::{Segment, ValidationIssue, ValidationSeverity};

use super::Profile;
use super::conditions::{
    ConditionKind, EvalError, Expr, ExprError, Paket, PartnerContext, Scope, Status, Truth,
    Voraussetzung,
};
use super::configuration::ValueDetail;
use super::formatbedingung;
use super::model::{Anwendungsfall, Element, ElementRule, SegmentNode};
use super::structure::{InstanceId, Kind, NodeId, Resolution, Structure};

/// Rule id prefix of a Formatbedingung finding (`FMT-<pid>-<nr>-<tag>-<de>-<n>`).
///
/// A format finding is reported separately from structural errors. It bars
/// transmission and identifies a format violation for the receiving Prüfschablone.
pub const FMT_PREFIX: &str = "FMT-";

/// Sending requires an applied AHB column and a message free of errors and format findings.
///
/// The Prüfschablone fixes „welche Formatdefinitionen für die Inhalte einzelner
/// Datenelemente gelten" (APERAK AHB 1.1 Kap. 2.1.2, S. 10), and a receiver
/// answers a violation with „Z35 Format nicht eingehalten" (Kap. 2.1.2.1,
/// S. 12).
#[must_use]
pub fn bars_sending(issue: &ValidationIssue) -> bool {
    matches!(
        issue.severity,
        ValidationSeverity::Error | ValidationSeverity::Critical
    ) || issue.rule_id.as_deref().is_some_and(|r| {
        r.starts_with(FMT_PREFIX) || matches!(r, AHB_SKIP_NO_PID | AHB_UNKNOWN_PID)
    })
}

/// Rule id of the advisory raised when no Anwendungsfall can be selected.
pub const AHB_SKIP_NO_PID: &str = "AHB-SKIP-NO-PID";
/// Rule id of the warning raised for a Prüfidentifikator the profile does not
/// carry.
pub const AHB_UNKNOWN_PID: &str = "AHB-UNKNOWN-PID";

/// Run every MIG and AHB check. `segments` is the message from `UNH` to `UNT`.
///
/// Use [`validate_with_partners`] to supply party roles and sectors. A
/// number is read under `.`, the default service string advice's decimal mark.
#[must_use]
pub fn validate(
    profile: &Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
) -> Vec<ValidationIssue> {
    validate_with_partners(profile, segments, pid, &PartnerContext::default(), '.')
}

/// Validate with party facts and the decimal mark declared in UNA.
#[must_use]
pub fn validate_with_partners(
    profile: &Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
    partners: &PartnerContext,
    decimal_mark: char,
) -> Vec<ValidationIssue> {
    validate_using(
        profile,
        segments,
        pid,
        Inputs {
            partners,
            lists: super::CodeListRegistry::published(),
            decimal_mark,
        },
    )
}

#[derive(Clone, Copy)]
pub(crate) struct Inputs<'a> {
    pub(crate) partners: &'a PartnerContext,
    pub(crate) lists: &'a super::CodeListRegistry,
    pub(crate) decimal_mark: char,
}

pub(crate) fn validate_using(
    profile: &Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
    inputs: Inputs<'_>,
) -> Vec<ValidationIssue> {
    let structure = &profile.structure;
    let res = structure.resolve(segments);
    let mut issues = Vec::new();
    let selected = select_anwendungsfall(profile, segments, pid);
    let af = match &selected {
        Selected::Some(af) => Some(*af),
        _ => None,
    };
    mig_checks(
        structure,
        &res,
        segments,
        af,
        inputs.decimal_mark,
        &mut issues,
    );
    let mig_count = issues.len();
    match selected {
        Selected::Some(af) => {
            ahb_checks(profile, af, &res, segments, inputs, &mut issues);
        }
        Selected::UnknownPid(p) => issues.push(
            ValidationIssue::new(
                ValidationSeverity::Warning,
                format!(
                    "Prüfidentifikator {p} is not an Anwendungsfall of {} {} — AHB rules were not applied",
                    profile.mig.message_type, profile.mig.release
                ),
            )
            .with_rule_id(AHB_UNKNOWN_PID)
            .with_context_entry("pid", p.to_string()),
        ),
        Selected::None => match best_fit(profile, &res, segments, inputs) {
            Some(af) => ahb_checks(profile, af, &res, segments, inputs, &mut issues),
            None => issues.push(
                ValidationIssue::new(
                    ValidationSeverity::Warning,
                    "no Anwendungsfall could be selected: the message carries no Prüfidentifikator and its BGM matches no column — AHB rules were not applied",
                )
                .with_rule_id(AHB_SKIP_NO_PID),
            ),
        },
    }
    let (mig, ahb) = issues.split_at_mut(mig_count);
    for (findings, pack) in [
        (mig, crate::report::MIG_PACK),
        (ahb, crate::report::AHB_PACK),
    ] {
        let pack = std::sync::Arc::<str>::from(pack);
        for issue in findings {
            issue.pack = Some(pack.clone());
            issue.layer = Some(edifact::ValidationLayer::Profile);
        }
    }
    issues
}

enum Selected<'p> {
    Some(&'p Anwendungsfall),
    UnknownPid(u32),
    None,
}

/// The column to check against: by Prüfidentifikator, or — for message types
/// published without one (APERAK, CONTRL) — by the `BGM` DE 1001 the columns
/// admit.
/// How a column is named in rule ids: its Prüfidentifikator, or `col<n>`
/// for a message type published without.
fn column_key(profile: &Profile, af: &Anwendungsfall) -> String {
    af.pid.map_or_else(
        || {
            let index = profile
                .ahb
                .anwendungsfaelle
                .iter()
                .position(|a| std::ptr::eq(a, af))
                .unwrap_or(0);
            format!("col{}", index + 1)
        },
        |p| p.to_string(),
    )
}

/// The effective column of a profile. A numeric document reference does not select a named BGM column.
pub(crate) fn column_pid(
    profile: &Profile,
    segments: &[Segment<'_>],
    detected: Option<u32>,
) -> Option<u32> {
    if profile.pid_exempt() {
        return None;
    }
    if profile.mig.pid_source.as_deref() == Some("bgm_de1004") {
        return match by_bgm(profile, segments) {
            Selected::Some(column) => column.pid,
            _ => None,
        };
    }
    detected
}

fn select_anwendungsfall<'p>(
    profile: &'p Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
) -> Selected<'p> {
    if let Some(p) = column_pid(profile, segments, pid) {
        return match profile.anwendungsfall(p) {
            Some(af) => Selected::Some(af),
            None => Selected::UnknownPid(p),
        };
    }
    by_bgm(profile, segments)
}

impl Profile {
    /// The published AHB column identified by a PID or the document code in BGM DE 1001.
    #[must_use]
    pub fn identified_column(
        &self,
        segments: &[Segment<'_>],
        pid: Option<u32>,
    ) -> Option<&Anwendungsfall> {
        match select_anwendungsfall(self, segments, pid) {
            Selected::Some(column) => Some(column),
            _ => None,
        }
    }
}

fn by_bgm<'p>(profile: &'p Profile, segments: &[Segment<'_>]) -> Selected<'p> {
    let bgm_code = segments
        .iter()
        .find(|s| s.tag == "BGM")
        .and_then(|s| s.component_str(0, 0))
        .unwrap_or("");
    let bgm_nr = profile
        .structure
        .layouts
        .iter()
        .find(|l| l.tag == "BGM")
        .map(|l| l.nr.clone())
        .unwrap_or_default();
    let candidates: Vec<&Anwendungsfall> = profile
        .ahb
        .anwendungsfaelle
        .iter()
        .filter(|af| {
            af.element_rules(&bgm_nr)
                .filter(|e| e.de == "1001")
                .any(|e| {
                    e.operands
                        .iter()
                        .any(|o| o.code.as_deref() == Some(bgm_code))
                })
        })
        .collect();
    match candidates.as_slice() {
        [one] => Selected::Some(one),
        [] if profile.ahb.anwendungsfaelle.len() == 1 => {
            Selected::Some(&profile.ahb.anwendungsfaelle[0])
        }
        _ => Selected::None,
    }
}

/// For a message type whose columns carry neither a Prüfidentifikator nor
/// a `BGM` (CONTRL: Empfangsbestätigung, Syntaxfehler in der Übertragung,
/// Syntaxfehler in der Nachricht), the column the message fits best — the
/// first column with the fewest AHB errors. Informational findings do not break a tie.
fn best_fit<'p>(
    profile: &'p Profile,
    res: &Resolution,
    segments: &[Segment<'_>],
    inputs: Inputs<'_>,
) -> Option<&'p Anwendungsfall> {
    if !profile.mig.pid_exempt && profile.ahb.anwendungsfaelle.iter().any(|a| a.pid.is_some()) {
        return None;
    }
    profile
        .ahb
        .anwendungsfaelle
        .iter()
        .map(|af| {
            let mut found = Vec::new();
            ahb_checks(profile, af, res, segments, inputs, &mut found);
            (
                found
                    .iter()
                    .filter(|i| i.severity == ValidationSeverity::Error)
                    .count(),
                af,
            )
        })
        .min_by_key(|(n, _)| *n)
        .map(|(_, af)| af)
}

// ── MIG ───────────────────────────────────────────────────────────────────────

/// The MIG's own checks. Its `R` (BDEW-erforderlich) is the union over all
/// Anwendungsfälle: once a column is selected, an `R` place or data element
/// the column does not list is not to be used and is not demanded here;
/// `M` (UN/EDIFACT-mandatory) stands regardless.
// The walk over instances and their children is one pass; splitting it would
// duplicate the per-node bookkeeping.
#[expect(
    clippy::too_many_lines,
    reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
)]
fn mig_checks(
    structure: &Structure,
    res: &Resolution,
    segments: &[Segment<'_>],
    af: Option<&Anwendungsfall>,
    decimal_mark: char,
    issues: &mut Vec<ValidationIssue>,
) {
    for &i in &res.unresolved {
        let seg = &segments[i];
        let expected: Vec<String> = candidates_for(structure, &seg.tag);
        let hint = if expected.is_empty() {
            format!("the MIG defines no place for a {} segment", seg.tag)
        } else {
            format!("the MIG's {} places are {}", seg.tag, expected.join(", "))
        };
        issues.push(
            ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "segment {} (message segment {i}) fits no place of the Nachrichtenstruktur from here on — out of order, in a wrong group, or with qualifiers no place admits; {hint}",
                    seg.tag
                ),
            )
            .with_rule_id("MIG-STRUCTURE")
            .with_segment(seg.tag.to_string())
            .with_segment_position(i + 1)
            .with_span(seg.span),
        );
    }

    for (inst_id, inst) in res.instances.iter().enumerate() {
        let children: &[NodeId] = match inst.node {
            Some(n) => &structure.nodes[n].children,
            None => &structure.root,
        };
        for &child in children {
            let node = &structure.nodes[child];
            match &node.kind {
                Kind::Segment { nr, tag, .. } => {
                    let count = res.count(inst_id, child);
                    let required = node.status == "M"
                        || (node.status == "R"
                            && af.is_none_or(|a| a.segment_status(nr).is_some()));
                    if required && count == 0 {
                        issues.push(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment {tag} „{}“ (Nr {nr}) is mandatory in the MIG{} but missing",
                                    node.name,
                                    in_group(structure, inst.node)
                                ),
                            )
                            .with_rule_id(format!("MIG-{nr}-{tag}-REQUIRED"))
                            .with_segment(tag.clone())
                            .with_context_entry("nr", nr.clone()),
                        );
                    }
                    if node.max > 0 && count > node.max as usize {
                        issues.push(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment {tag} „{}“ (Nr {nr}) occurs {count} times{}; the MIG allows {}",
                                    node.name,
                                    in_group(structure, inst.node),
                                    node.max
                                ),
                            )
                            .with_rule_id(format!("MIG-{nr}-{tag}-MAX"))
                            .with_segment(tag.clone()),
                        );
                    }
                }
                Kind::Group { group } => {
                    let count = res.group_count(inst_id, child);
                    let trigger = structure.trigger(child);
                    let trigger_nr = trigger.and_then(|t| structure.nr(t)).unwrap_or("?");
                    let required = node.status == "M"
                        || (node.status == "R"
                            && af.is_none_or(|a| {
                                a.group_status(group, trigger_nr)
                                    .or_else(|| a.segment_status(trigger_nr))
                                    .is_some()
                            }));
                    if required && count == 0 {
                        issues.push(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment group {group} „{}“ (Nr {trigger_nr}) is mandatory in the MIG{} but missing",
                                    node.name,
                                    in_group(structure, inst.node)
                                ),
                            )
                            .with_rule_id(format!("MIG-{group}-{trigger_nr}-REQUIRED"))
                            .with_segment_group(group.clone())
                            .with_context_entry("nr", trigger_nr.to_owned()),
                        );
                    }
                    if node.max > 0 && count > node.max as usize {
                        issues.push(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment group {group} „{}“ (Nr {trigger_nr}) occurs {count} times{}; the MIG allows {}",
                                    node.name,
                                    in_group(structure, inst.node),
                                    node.max
                                ),
                            )
                            .with_rule_id(format!("MIG-{group}-{trigger_nr}-MAX"))
                            .with_segment_group(group.clone()),
                        );
                    }
                }
            }
        }
    }

    for (i, seg) in segments.iter().enumerate() {
        let Some(a) = res.assigned[i] else { continue };
        let Some(layout) = structure.layout(a.node) else {
            continue;
        };
        element_checks(layout, seg, i, af, decimal_mark, issues);
    }
}

/// `v` with every segment pattern it names anchored in `layouts`.
fn anchored(mut v: Voraussetzung, layouts: &[super::model::SegmentNode]) -> Voraussetzung {
    match &mut v {
        Voraussetzung::AssignedMsbDiffers { path } => {
            for p in path.iter_mut() {
                *p = p.anchored(layouts);
            }
        }
        Voraussetzung::Present { patterns, .. } => {
            for pattern in patterns {
                *pattern = pattern.anchored(layouts);
            }
        }
        Voraussetzung::ElementValue { pattern, .. }
        | Voraussetzung::ElementShape { pattern, .. }
        | Voraussetzung::Count { pattern, .. } => {
            *pattern = pattern.anchored(layouts);
        }
        Voraussetzung::Partner { .. }
        | Voraussetzung::Z32ArticleShape { .. }
        | Voraussetzung::InCodeList(_)
        | Voraussetzung::MatchingBundleObject { .. }
        | Voraussetzung::SingleMeteringStep
        | Voraussetzung::FormulaOperators(_)
        | Voraussetzung::PriceRange(_)
        | Voraussetzung::PeriodStart(_)
        | Voraussetzung::PeriodArticlePair { .. }
        | Voraussetzung::ProductValueRequired => {}
    }
    v
}

/// The DE 2379 code a Voraussetzung asks of the DTM it stands on — „Wenn im
/// selben Segment im DE2379 der Code 303 vorhanden ist" (UTILMD), „Wenn im
/// DE2379 dieses Segments der Code 303 vorhanden" (UTILTS), „Wenn DE2379 = 303"
/// (INSRPT). The clause names no segment, so it is read against that DTM.
fn own_date_format(text: &str) -> Option<&str> {
    let text = text.trim_end_matches('.');
    let code = text
        .strip_prefix("Wenn im selben Segment im DE2379 der Code ")
        .and_then(|t| t.strip_suffix(" vorhanden ist"))
        .or_else(|| {
            text.strip_prefix("Wenn im DE2379 dieses Segments der Code ")
                .and_then(|t| t.strip_suffix(" vorhanden"))
        })
        .or_else(|| text.strip_prefix("Wenn DE2379 = "))?;
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric())).then_some(code)
}

fn in_group(structure: &Structure, node: Option<NodeId>) -> String {
    match node {
        Some(n) => format!(" in {}", structure.group(n).unwrap_or("?")),
        None => String::new(),
    }
}

fn candidates_for(structure: &Structure, tag: &str) -> Vec<String> {
    structure
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            Kind::Segment {
                nr,
                tag: t,
                discriminators,
                ..
            } if t == tag => {
                let codes: Vec<&str> = discriminators
                    .first()
                    .map(|d| d.codes.iter().map(String::as_str).collect())
                    .unwrap_or_default();
                Some(if codes.is_empty() {
                    format!("{nr} „{}“", n.name)
                } else {
                    format!("{nr} „{}“ ({}+{})", n.name, tag, codes.join("/"))
                })
            }
            _ => None,
        })
        .take(12)
        .collect()
}

/// Data-element checks of one segment against its layout.
#[expect(
    clippy::too_many_lines,
    reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
)]
fn element_checks(
    layout: &SegmentNode,
    seg: &Segment<'_>,
    index: usize,
    af: Option<&Anwendungsfall>,
    decimal_mark: char,
    issues: &mut Vec<ValidationIssue>,
) {
    let nr = &layout.nr;
    let tag = &layout.tag;
    // Whether the column lists a data element (a composite: any component).
    let listed = |el: &Element| {
        af.is_none_or(|a| {
            a.element_rules(nr)
                .any(|r| r.de == el.id || el.components.iter().any(|c| c.id == r.de))
        })
    };
    let mut checked_positions = 0usize;
    for (ei, el) in layout.elements.iter().enumerate() {
        checked_positions = ei + 1;
        if el.components.is_empty() {
            check_leaf(
                el,
                seg,
                ei,
                0,
                nr,
                tag,
                index,
                true,
                listed(el),
                decimal_mark,
                issues,
            );
        } else {
            // A composite's own status: R/M means at least its first
            // component is filled.
            let present = (0..el.components.len())
                .any(|ci| seg.component_str(ei, ci).is_some_and(|v| !v.is_empty()));
            let required = el.status == "M" || (el.status == "R" && listed(el));
            if required && !present {
                issues.push(
                    ValidationIssue::new(
                        ValidationSeverity::Error,
                        format!(
                            "{tag} (Nr {nr}): composite {} „{}“ is mandatory in the MIG but empty",
                            el.id, el.name
                        ),
                    )
                    .with_rule_id(format!("MIG-{nr}-{tag}-{}-REQUIRED", el.id))
                    .with_segment(tag.clone())
                    .with_segment_position(index + 1)
                    .with_element_index(ei),
                );
            }
            if el.status == "N" && present {
                issues.push(
                    ValidationIssue::new(
                        ValidationSeverity::Error,
                        format!(
                            "{tag} (Nr {nr}): composite {} „{}“ is not used in the MIG but filled",
                            el.id, el.name
                        ),
                    )
                    .with_rule_id(format!("MIG-{nr}-{tag}-{}-NOTUSED", el.id))
                    .with_segment(tag.clone())
                    .with_segment_position(index + 1)
                    .with_element_index(ei),
                );
            }
            // A component's `M` binds only once its composite is used: an
            // absent `D` composite leaves its mandatory components empty.
            for (ci, comp) in el.components.iter().enumerate() {
                check_leaf(
                    comp,
                    seg,
                    ei,
                    ci,
                    nr,
                    tag,
                    index,
                    present,
                    listed(comp),
                    decimal_mark,
                    issues,
                );
            }
            // Components beyond the layout.
            if let Some(element) = seg.get_element(ei)
                && element.components().count() > el.components.len()
                && element
                    .components()
                    .skip(el.components.len())
                    .any(|c| !c.is_empty())
            {
                issues.push(
                    ValidationIssue::new(
                        ValidationSeverity::Error,
                        format!(
                            "{tag} (Nr {nr}): composite {} carries more components than the MIG defines ({})",
                            el.id,
                            el.components.len()
                        ),
                    )
                    .with_rule_id(format!("MIG-{nr}-{tag}-{}-EXTRA", el.id))
                    .with_segment(tag.clone())
                    .with_segment_position(index + 1)
                    .with_element_index(ei),
                );
            }
        }
    }
    if seg.elements.len() > checked_positions
        && seg.elements[checked_positions..]
            .iter()
            .any(|e| e.components().any(|c| !c.is_empty()))
    {
        issues.push(
            ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "{tag} (Nr {nr}): {} elements on the wire, the MIG defines {}",
                    seg.elements.len(),
                    layout.elements.len()
                ),
            )
            .with_rule_id(format!("MIG-{nr}-{tag}-EXTRA"))
            .with_segment(tag.clone())
            .with_segment_position(index + 1),
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
fn check_leaf(
    el: &Element,
    seg: &Segment<'_>,
    ei: usize,
    ci: usize,
    nr: &str,
    tag: &str,
    index: usize,
    composite_used: bool,
    listed: bool,
    decimal_mark: char,
    issues: &mut Vec<ValidationIssue>,
) {
    let value = seg.component_str(ei, ci).unwrap_or("");
    let at = |issue: ValidationIssue| {
        issue
            .with_context_entry("nr", nr.to_owned())
            .with_context_entry("de", el.id.clone())
            .with_segment(tag.to_owned())
            .with_segment_position(index + 1)
            .with_element_index(ei)
            .with_component_index(ci)
    };
    if value.is_empty() {
        if composite_used && (el.status == "M" || (el.status == "R" && listed)) {
            issues.push(at(ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "{tag} (Nr {nr}): DE {} „{}“ is mandatory in the MIG but empty",
                    el.id, el.name
                ),
            )
            .with_rule_id(format!("MIG-{nr}-{tag}-{}-REQUIRED", el.id))));
        }
        return;
    }
    if el.status == "N" {
        issues.push(at(ValidationIssue::new(
            ValidationSeverity::Error,
            format!(
                "{tag} (Nr {nr}): DE {} „{}“ is not used in the MIG but carries {value:?}",
                el.id, el.name
            ),
        )
        .with_rule_id(format!("MIG-{nr}-{tag}-{}-NOTUSED", el.id))));
        return;
    }
    if let Some(format) = &el.format
        && let Some(problem) = format_problem(format, value, decimal_mark)
    {
        issues.push(at(ValidationIssue::new(
            ValidationSeverity::Error,
            format!(
                "{tag} (Nr {nr}): DE {} „{}“ is {format} in the MIG; {value:?} {problem}",
                el.id, el.name
            ),
        )
        .with_rule_id(format!("MIG-{nr}-{tag}-{}-FORMAT", el.id))));
    }
    if el.is_closed_code_list() && !el.codes.iter().any(|c| c.code == value) {
        let admitted: Vec<&str> = el.codes.iter().map(|c| c.code.as_str()).collect();
        issues.push(at(ValidationIssue::new(
            ValidationSeverity::Error,
            format!(
                "{tag} (Nr {nr}): DE {} „{}“ is {value:?}; the MIG admits {}",
                el.id,
                el.name,
                admitted.join(", ")
            ),
        )
        .with_rule_id(format!("MIG-{nr}-{tag}-{}-CODE", el.id))));
    }
}

/// Check `value` against a representation such as `an..35`, `n11`, `a1`.
fn format_problem(format: &str, value: &str, decimal_mark: char) -> Option<String> {
    let (kind, rest) = if let Some(r) = format.strip_prefix("an") {
        ("an", r)
    } else if let Some(r) = format.strip_prefix('a') {
        ("a", r)
    } else if let Some(r) = format.strip_prefix('n') {
        ("n", r)
    } else {
        return None;
    };
    let (variable, len) = match rest.strip_prefix("..") {
        Some(l) => (true, l),
        None => (false, rest),
    };
    let len: usize = len.parse().ok()?;
    let count = if kind == "n" {
        value.chars().filter(char::is_ascii_digit).count()
    } else {
        value.chars().count()
    };
    if kind == "n" && !crate::decimal::is_wire_decimal(value, decimal_mark) {
        return Some("is not numeric".into());
    }
    if kind == "a" && value.chars().any(|c| c.is_ascii_digit()) {
        return Some("contains digits".into());
    }
    if count > len {
        return Some(format!("is {count} characters long"));
    }
    if !variable && count != len {
        return Some(format!("is {count} characters long, not {len}"));
    }
    None
}

// ── AHB ───────────────────────────────────────────────────────────────────────

/// What a column says about a place, once its conditions are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requirement {
    /// `Muss` — unconditionally or under a Voraussetzung the message meets.
    Required,
    /// May be present.
    Optional,
    /// Every status is a `Muss` whose Voraussetzung the message does not meet.
    Forbidden,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum UnknownKind {
    Unreadable,
    MissingContext,
    MissingCodeList,
    MissingCodeListRow,
    Undetermined,
}

impl UnknownKind {
    fn code(self) -> &'static str {
        match self {
            Self::Unreadable => "unreadable",
            Self::MissingContext => "missing_context",
            Self::MissingCodeList => "missing_code_list",
            Self::MissingCodeListRow => "missing_code_list_row",
            Self::Undetermined => "undetermined",
        }
    }

    fn record(self, condition: &str, causes: &mut Vec<(Self, String)>) -> Truth {
        causes.push((self, condition.to_owned()));
        Truth::Unknown
    }
}

type Causes = Vec<(UnknownKind, String)>;

fn record_eval_error(error: &EvalError, causes: &mut Causes) -> Truth {
    let source = match error {
        EvalError::PaketExpression(id, _) | EvalError::PaketCycle(id) => id.as_str(),
        EvalError::ChoiceOverNeutral => "",
    };
    UnknownKind::Unreadable.record(source, causes)
}

/// The unresolved prerequisites of an AHB finding, grouped by the reason they could not decide the place.
#[must_use]
pub fn condition_causes(
    issue: &ValidationIssue,
) -> std::collections::BTreeMap<String, Vec<String>> {
    [
        UnknownKind::Unreadable,
        UnknownKind::MissingContext,
        UnknownKind::MissingCodeList,
        UnknownKind::MissingCodeListRow,
        UnknownKind::Undetermined,
    ]
    .into_iter()
    .filter_map(|kind| {
        let ids = issue.context_get(kind.code())?;
        Some((
            kind.code().to_owned(),
            ids.split(',')
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect(),
        ))
    })
    .collect()
}

fn condition_advisory(
    mut causes: Causes,
    rule: impl FnOnce() -> String,
) -> Option<ValidationIssue> {
    if causes.is_empty() {
        return None;
    }
    causes.sort_unstable();
    causes.dedup();
    let mut issue = ValidationIssue::new(ValidationSeverity::Info, "")
        .with_rule_id(format!("{}-CONDITION-UNKNOWN", rule()));
    let mut explanations = Vec::new();
    for group in causes.chunk_by(|a, b| a.0 == b.0) {
        let kind = group[0].0;
        let label = match kind {
            UnknownKind::Unreadable => "AHB condition could not be read",
            UnknownKind::MissingContext => "required party evidence unavailable",
            UnknownKind::MissingCodeList => "required code-list edition unavailable",
            UnknownKind::MissingCodeListRow => {
                "no reviewed row for this code in the applicable list"
            }
            UnknownKind::Undetermined => "message does not determine the condition",
        };
        let ids: Vec<_> = group
            .iter()
            .map(|(_, id)| id.as_str())
            .filter(|id| !id.is_empty())
            .collect();
        issue = issue.with_context_entry(kind.code(), ids.join(","));
        explanations.push(if ids.is_empty() {
            label.to_owned()
        } else {
            format!("{label} [{}]", ids.join("], ["))
        });
    }
    issue.message = explanations.join("; ");
    Some(issue)
}

struct Ctx<'a, 'd> {
    #[cfg(test)]
    scope_audit: Option<scope_audit::Audit>,
    structure: &'a Structure,
    res: &'a Resolution,
    segments: &'a [Segment<'d>],
    ahb: &'a super::model::AhbProfile,
    lists: &'a super::CodeListRegistry,
    pid: Option<u32>,
    configuration_list: Option<(super::configuration::ConfigurationList, u32)>,
    article_format: Option<super::article::PricatLineFormat>,
    conditions: &'a std::collections::BTreeMap<String, String>,
    /// The Paketvoraussetzung of every Paket the AHB's Paketübersicht lists,
    /// parsed once; `Err` for one the extraction cut in half.
    packages: std::collections::BTreeMap<&'a str, Result<Option<Expr>, ExprError>>,
    /// The Pakete currently being expanded, innermost last — a
    /// Paketvoraussetzung that leads back to its own Paket is refused instead
    /// of expanded forever.
    expanding: std::cell::RefCell<Vec<String>>,
    /// The caller’s sender and recipient facts.
    partners: &'a PartnerContext,
    /// The decimal mark the interchange's `UNA` declares.
    decimal_mark: char,
}

impl<'a, 'd> Ctx<'a, 'd> {
    fn new(
        structure: &'a Structure,
        res: &'a Resolution,
        segments: &'a [Segment<'d>],
        ahb: &'a super::model::AhbProfile,
        pid: Option<u32>,
        inputs: Inputs<'a>,
    ) -> Self {
        // Allgemeine Festlegungen 6.1d Kap. 6.9.1: „Ein Paket ohne
        // Paketvoraussetzung ist immer zu nutzen, soweit das Segment, dem das
        // Paket zugeordnet ist, im einzelnen Anwendungsfall genutzt wird“ —
        // an empty entry is no gate, not an undecidable one.
        let packages = ahb
            .packages
            .iter()
            .map(|(id, text)| {
                let parsed = if text.trim().is_empty() {
                    Ok(None)
                } else {
                    Expr::parse(text).map(Some)
                };
                (id.as_str(), parsed)
            })
            .collect();
        Self {
            #[cfg(test)]
            scope_audit: None,
            structure,
            res,
            segments,
            ahb,
            lists: inputs.lists,
            pid,
            configuration_list: super::configuration::ConfigurationList::for_profile(ahb).zip(pid),
            article_format: super::article::PricatLineFormat::select(ahb, pid, segments),
            conditions: &ahb.conditions,
            packages,
            expanding: std::cell::RefCell::new(Vec::new()),
            partners: inputs.partners,
            decimal_mark: inputs.decimal_mark,
        }
    }

    fn metering_article_issue(
        &self,
        value: &str,
        causes: &mut Causes,
        rule: impl FnOnce() -> String,
    ) -> Option<ValidationIssue> {
        match self
            .article_format?
            .metering_membership(value, self.lists, self.partners)
        {
            Ok(Some(reason)) => Some(
                ValidationIssue::new(
                    ValidationSeverity::Error,
                    format!("PRICAT [45]: article {value:?} {reason}"),
                )
                .with_context_entry("condition", "45")
                .with_rule_id(rule()),
            ),
            Err(kind) => {
                causes.push((kind, "45".into()));
                None
            }
            Ok(None) => None,
        }
    }

    fn code_list_membership(
        &self,
        instance: InstanceId,
        column: super::CodeListColumn,
    ) -> Result<bool, UnknownKind> {
        let edition = column
            .edition(self.ahb)
            .ok_or(UnknownKind::MissingCodeList)?;
        if !self.lists.contains(edition) {
            return Err(UnknownKind::MissingCodeList);
        }
        let owner = &self.res.instances[instance];
        let index = owner.first;
        let seg = self
            .segments
            .get(index)
            .filter(|seg| seg.tag == "NAD")
            .ok_or(UnknownKind::Undetermined)?;
        let assigned = self.res.assigned[index]
            .filter(|a| a.instance == instance)
            .ok_or(UnknownKind::Undetermined)?;
        let layout = self
            .structure
            .layout(assigned.node)
            .ok_or(UnknownKind::Undetermined)?;
        let (ei, ci, _) = layout.locate("3207", 0).ok_or(UnknownKind::Undetermined)?;
        let element = seg.elements.get(ei).ok_or(UnknownKind::Undetermined)?;
        if !element.repeats.is_empty()
            || element
                .components
                .iter()
                .skip(1)
                .any(|(s, _)| !s.is_empty())
        {
            return Err(UnknownKind::Undetermined);
        }
        let code = seg
            .component_str(ei, ci)
            .filter(|v| !v.is_empty())
            .ok_or(UnknownKind::Undetermined)?;
        column.contains(code).ok_or(UnknownKind::MissingCodeListRow)
    }

    fn product_value_detail(&self, instance: InstanceId) -> Result<ValueDetail, UnknownKind> {
        use crate::utilmd_codes::produkt;
        let (list, pid) = self
            .configuration_list
            .ok_or(UnknownKind::MissingCodeList)?;
        if !self.lists.contains(list.edition()) {
            return Err(UnknownKind::MissingCodeList);
        }
        let group = self
            .res
            .enclosing(self.structure, instance, "SG8")
            .ok_or(UnknownKind::Undetermined)?;
        let sg8 = &self.res.instances[group];
        let parts = &self.segments[sg8.first..sg8.last];
        if !parts
            .first()
            .is_some_and(|s| s.is("SEQ", produkt::SEQ_PRODUKTPAKET))
        {
            return Err(UnknownKind::Undetermined);
        }
        let mut products = parts
            .iter()
            .filter(|s| s.is("PIA", produkt::PIA_ERFORDERLICHES_PRODUKT));
        let product = products.next().ok_or(UnknownKind::Undetermined)?;
        if products.next().is_some()
            || product
                .elements
                .iter()
                .skip(2)
                .any(|e| e.get_component(0).is_some_and(|id| !id.is_empty()))
            || product
                .elements
                .get(1)
                .is_some_and(|e| !e.repeats.is_empty())
            || product.component_str(1, 1) != Some(produkt::PIA_TYP_PRODUKT)
        {
            return Err(UnknownKind::Undetermined);
        }
        let code = product
            .component_str(1, 0)
            .filter(|s| !s.is_empty())
            .ok_or(UnknownKind::Undetermined)?;
        let property = if code == produkt::TRANCHENGROESSE {
            let group = self
                .res
                .enclosing(self.structure, instance, "SG10")
                .ok_or(UnknownKind::Undetermined)?;
            let sg10 = &self.res.instances[group];
            let mut properties = self.segments[sg10.first..sg10.last]
                .iter()
                .filter(|s| s.is("CAV", produkt::CAV_EIGENSCHAFT));
            let cav = properties.next().ok_or(UnknownKind::Undetermined)?;
            if properties.next().is_some()
                || !cav.elements[0].repeats.is_empty()
                || cav.component_str(0, 4).is_some_and(|id| !id.is_empty())
            {
                return Err(UnknownKind::Undetermined);
            }
            let property = cav
                .component_str(0, 3)
                .filter(|s| !s.is_empty())
                .ok_or(UnknownKind::Undetermined)?;
            Some(property)
        } else {
            None
        };
        list.value_detail(code, property, pid)
            .ok_or(UnknownKind::MissingCodeListRow)
    }

    /// Evaluate `expr` for a row evaluated inside `instance`.
    fn eval(
        &self,
        expr: &Expr,
        instance: InstanceId,
        causes: &mut Causes,
    ) -> Result<Truth, EvalError> {
        expr.eval_recording(causes, &mut |id, causes| self.truth(id, instance, causes))
    }

    fn related_value_findings(
        &self,
        af: &Anwendungsfall,
        layout: &SegmentNode,
        element: &ElementRule,
        instance: InstanceId,
        index: usize,
    ) -> Vec<(String, String)> {
        let segment = &self.segments[index];
        match segment.tag.as_ref() {
            "DTM" | "RFF" => self.period_findings(af, layout, element, instance, segment),
            "RNG" => self
                .price_range_finding(element, instance, index)
                .into_iter()
                .collect(),
            "CAV" => self
                .formula_finding(af, element, instance, segment)
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The truth of a status expression, or `Unknown` when it does not
    /// evaluate — an expression the Allgemeine Festlegungen do not admit is
    /// never a ground for rejection.
    fn truth_of(
        &self,
        status: &Status,
        instance: InstanceId,
        segment: Option<&Segment<'_>>,
        causes: &mut Causes,
    ) -> Truth {
        let start = causes.len();
        let result = status.expr.as_ref().map(|expr| {
            expr.eval_recording(causes, &mut |id, causes| {
                // PARTIN AHB 1.1 ch. 5.1 p. 16 [6], [8]. Looking across
                // repetitions lets both arms of the exclusive choice match.
                if let Some(seg) = segment
                    && seg.tag == "COM"
                    && let Some(text) = self.conditions.get(id)
                    && text.contains("demselben COM")
                    && let Some(Voraussetzung::ElementValue {
                        pattern,
                        de,
                        values,
                        negate,
                        suffix: false,
                        ..
                    }) = Voraussetzung::parse(text)
                    && pattern.tag == "COM"
                    && de == "3155"
                {
                    let matches = seg
                        .component_str(0, 1)
                        .is_some_and(|channel| values.iter().any(|v| v == channel));
                    return Ok(Truth::from(matches != negate));
                }
                if let Some(seg) = segment
                    && seg.tag == "DTM"
                    && let Some(format) = self.conditions.get(id).and_then(|t| own_date_format(t))
                {
                    return Ok(Truth::from(seg.component_str(0, 2) == Some(format)));
                }
                self.truth(id, instance, causes)
            })
        });
        match result {
            None => Truth::True,
            Some(Ok(t)) => t,
            Some(Err(error)) => {
                causes.truncate(start);
                record_eval_error(&error, causes)
            }
        }
    }

    /// Whether the Paketvoraussetzung of `id` holds — the Paket is to be used
    /// at all (Kap. 6.9.1).
    fn paket_applies(&self, id: &str, instance: InstanceId, causes: &mut Causes) -> Truth {
        self.paket_truth(id, instance, causes)
            .unwrap_or_else(|error| {
                causes.clear();
                record_eval_error(&error, causes)
            })
    }

    /// Expand a Paket citation into its Paketvoraussetzung and evaluate that.
    fn paket_truth(
        &self,
        cited: &str,
        instance: InstanceId,
        causes: &mut Causes,
    ) -> Result<Truth, EvalError> {
        let Some(paket) = Paket::parse(cited) else {
            return Ok(UnknownKind::Unreadable.record(cited, causes));
        };
        let Some(entry) = self.packages.get(paket.id.as_str()) else {
            return Ok(UnknownKind::Unreadable.record(cited, causes));
        };
        let expr = match entry {
            Ok(None) => return Ok(Truth::True),
            Ok(Some(e)) => e,
            Err(e) => return Err(EvalError::PaketExpression(paket.id, e.clone())),
        };
        if self.expanding.borrow().contains(&paket.id) {
            return Err(EvalError::PaketCycle(paket.id));
        }
        self.expanding.borrow_mut().push(paket.id);
        let out = self.eval(expr, instance, causes);
        self.expanding.borrow_mut().pop();
        out
    }

    /// Whether some segment matching `pattern` in `range` carries a `de` holding one of
    /// `values` — or, with `suffix`, ending in one of them.
    fn carries_value(
        &self,
        range: std::ops::Range<usize>,
        pattern: &super::conditions::SegmentPattern,
        de: &str,
        values: &[String],
        suffix: bool,
    ) -> bool {
        range.into_iter().any(|i| {
            let seg = &self.segments[i];
            if !pattern.matches(seg) {
                return false;
            }
            let Some(a) = self.res.assigned[i] else {
                return false;
            };
            let Some(layout) = self.structure.layout(a.node) else {
                return false;
            };
            layout.locate(de, 0).is_some_and(|(ei, ci, _)| {
                seg.component_str(ei, ci).is_some_and(|v| {
                    values.iter().any(|want| {
                        if suffix {
                            v.len() >= 2 && v.ends_with(want.as_str())
                        } else {
                            v == want
                        }
                    })
                })
            })
        })
    }

    /// Whether some segment in `range` matching `pattern` carries a `de` whose
    /// value has `shape`.
    ///
    /// The whole segment pattern is matched, qualifier included, because the
    /// Bedingung names one: „in LOC+172 DE3225" is the Meldepunkt and not the
    /// `LOC+Z16` two places away.
    fn carries_shape(
        &self,
        range: std::ops::Range<usize>,
        pattern: &super::conditions::SegmentPattern,
        de: &str,
        shape: &super::conditions::ValueShape,
    ) -> bool {
        range.into_iter().any(|i| {
            let seg = &self.segments[i];
            if !pattern.matches(seg) {
                return false;
            }
            let Some(a) = self.res.assigned[i] else {
                return false;
            };
            let Some(layout) = self.structure.layout(a.node) else {
                return false;
            };
            layout.locate(de, 0).is_some_and(|(ei, ci, _)| {
                seg.component_str(ei, ci).is_some_and(|v| shape.holds(v))
            })
        })
    }

    /// The value of a „für jede …" Wiederholbarkeit `id` inside `instance`:
    /// whether the segment it is owed per occurs (its pattern anchored in the
    /// MIG).
    fn pro_segment_truth(&self, id: &str, instance: InstanceId, causes: &mut Causes) -> Truth {
        let Some(text) = self.conditions.get(id) else {
            return Truth::Neutral;
        };
        // UTILTS AHB 1.1 ch. 5, p. 10: only an A99 period in this
        // transaction owes its FTX+ACB. Another SG5 cannot owe it here.
        if self.ahb.message_type == "UTILTS"
            && id == "2005"
            && text.contains("wenn im selben SG5 STS+E01 im DE9013 der Code A99")
        {
            let Some(group) = self.res.enclosing(self.structure, instance, "SG5") else {
                return UnknownKind::Undetermined.record(id, causes);
            };
            let tx = &self.res.instances[group];
            return Truth::from(self.segments[tx.first..tx.last].iter().any(|s| {
                s.tag == "STS"
                    && s.component_str(0, 0) == Some("E01")
                    && s.component_str(2, 0) == Some("A99")
            }));
        }
        let Some(per) = super::conditions::ProSegment::parse(text) else {
            return Truth::Neutral;
        };
        let range = match self.res.enclosing(self.structure, instance, "SG4") {
            Some(i) => self.res.instances[i].first..self.res.instances[i].last,
            None => 0..self.segments.len(),
        };
        let pattern = per.pattern.anchored(&self.structure.layouts);
        let found = self.segments[range].iter().any(|s| pattern.matches(s));
        // Present → the place is owed and `Muss` binds. Absent →
        // `Unknown`, which permits without requiring: a
        // Wiederholbarkeit says *how often*, never *whether it is
        // allowed*, and the AHB's own 55002 Beispiel carries the
        // `SEQ+ZF3` block with no `LOC+Z17` above it.
        if found {
            Truth::True
        } else {
            UnknownKind::Undetermined.record(id, causes)
        }
    }

    fn matching_bundle_object(
        &self,
        instance: InstanceId,
        codes: &[&str],
        same_period: bool,
        same_position: bool,
    ) -> Option<bool> {
        let own = self.res.enclosing(self.structure, instance, "SG8")?;
        let owner = &self.res.instances[own];
        let object_key = |row: &super::structure::Instance| {
            let mut refs = row
                .segments
                .iter()
                .map(|&i| &self.segments[i])
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("Z33"));
            let rff = refs.next()?;
            if refs.next().is_some() {
                return None;
            }
            let object = rff.component_str(0, 1).filter(|v| !v.is_empty())?;
            let seq = &self.segments[row.first];
            let period = if same_period {
                Some(seq.component_str(1, 0).filter(|v| !v.is_empty())?)
            } else {
                None
            };
            let position = if same_position {
                Some(rff.component_str(0, 2).filter(|v| !v.is_empty())?)
            } else {
                None
            };
            Some((object, period, position))
        };
        let qualifier = self.segments[owner.first].component_str(0, 0)?;
        if !codes.contains(&qualifier) {
            return Some(false);
        }
        let key = object_key(owner)?;
        let mut known = Some(false);
        for &sibling in &self.res.instances[owner.parent?].children {
            let row = &self.res.instances[sibling];
            if sibling == own
                || row.node != owner.node
                || self.segments[row.first].component_str(0, 0) != Some(qualifier)
            {
                continue;
            }
            match object_key(row) {
                Some(other) if other == key => return Some(true),
                None => known = None,
                _ => {}
            }
        }
        known
    }

    fn period_article_pair(
        &self,
        instance: InstanceId,
        first: &str,
        counterparts: &[&str],
    ) -> Option<bool> {
        let own = self.res.enclosing(self.structure, instance, "SG8")?;
        let own = &self.res.instances[own];
        let period = self.segments[own.first]
            .component_str(1, 0)
            .filter(|v| !v.is_empty())?;
        let mut saw_first = false;
        let mut saw_counterpart = false;
        for &sibling in &self.res.instances[own.parent?].children {
            let row = &self.res.instances[sibling];
            let seq = &self.segments[row.first];
            if row.node.and_then(|node| self.structure.group(node)) != Some("SG8")
                || seq.tag != "SEQ"
                || seq.component_str(0, 0) != Some("Z45")
                || seq.component_str(1, 0) != Some(period)
            {
                continue;
            }
            let mut has_first = false;
            let mut has_counterpart = false;
            for &index in &row.segments {
                let pia = &self.segments[index];
                if pia.tag == "PIA"
                    && pia.component_str(0, 0) == Some("Z02")
                    && let Some(code) = pia.component_str(1, 0)
                {
                    has_first |= code == first;
                    has_counterpart |= counterparts.contains(&code);
                }
            }
            if (saw_first && has_counterpart) || (saw_counterpart && has_first) {
                return Some(true);
            }
            saw_first |= has_first;
            saw_counterpart |= has_counterpart;
        }
        Some(false)
    }

    fn assigned_msb_differs(
        &self,
        instance: InstanceId,
        path: &[super::conditions::SegmentPattern; 4],
        id: &str,
        causes: &mut Causes,
    ) -> Truth {
        let [party, sequence, characteristic, value] = path;
        let Some(mp_id) = self
            .segments
            .iter()
            .find(|s| party.matches(s))
            .and_then(|s| s.component_str(1, 0))
            .filter(|id| !id.is_empty())
        else {
            return UnknownKind::Undetermined.record(id, causes);
        };
        // UTILMD MIG Strom S2.2, Segmentlayout 00120, p. 155: CAV DE1131 carries the MP-ID.
        let mut in_sequence = false;
        let mut in_characteristic = false;
        let span = self
            .res
            .enclosing(self.structure, instance, "SG4")
            .map_or(0..self.segments.len(), |i| {
                self.res.instances[i].first..self.res.instances[i].last
            });
        let assigned = self.segments[span].iter().any(|s| {
            match s.tag.as_ref() {
                "IDE" | "SEQ" => {
                    in_sequence = sequence.matches(s);
                    in_characteristic = false;
                }
                "CCI" => in_characteristic = in_sequence && characteristic.matches(s),
                "CAV" if in_characteristic && value.matches(s) => {
                    return s.component_str(0, 1) == Some(mp_id);
                }
                _ => {}
            }
            false
        });
        Truth::from(!assigned)
    }

    fn contains_patterns(
        &self,
        instance: InstanceId,
        scope: &Scope,
        patterns: &[super::conditions::SegmentPattern],
        alternatives: bool,
    ) -> bool {
        let contains_path = |within: std::ops::Range<usize>| {
            let segments = &self.segments[within];
            if alternatives {
                patterns
                    .iter()
                    .any(|p| segments.iter().any(|s| p.matches(s)))
            } else {
                // A path is satisfied when each pattern is found after the
                // one before it: `SEQ+Z01`, then below it `CCI+++ZA6`,
                // then `CAV+E02`.
                let mut at = 0;
                patterns
                    .iter()
                    .all(|p| match segments[at..].iter().position(|s| p.matches(s)) {
                        Some(i) => {
                            at += i + 1;
                            true
                        }
                        None => false,
                    })
            }
        };
        let matches_within = |range: std::ops::Range<usize>| {
            #[cfg(test)]
            if let Some(audit) = &self.scope_audit
                && !alternatives
                && patterns.len() > 1
                && contains_path(range.clone())
                && !scope_audit::nested_path(self, range.clone(), patterns)
            {
                audit.crosses_owner();
            }
            contains_path(range)
        };
        // A path in a named group must fit inside one occurrence, including
        // when the parent evaluates whether another occurrence is owed.
        match scope {
            Scope::Group(group)
                if patterns.len() > 1
                    && !alternatives
                    && self
                        .res
                        .enclosing(self.structure, instance, group)
                        .is_none() =>
            {
                self.res.instances.iter().any(|candidate| {
                    candidate.node.and_then(|n| self.structure.group(n)) == Some(group.as_str())
                        && matches_within(candidate.first..candidate.last)
                })
            }
            _ => matches_within(self.scope_range(instance, scope)),
        }
    }

    /// Where a „mehr als n-mal vorhanden" counts.
    ///
    /// Counting the segment that heads the scope group counts that group's
    /// **occurrences**, which live side by side in its parent: „Wenn SG8
    /// SEQ+ZH0 … mehr als einmal vorhanden" (Bedingung [66]) asked inside one
    /// `SEQ+ZH0` group would only ever see that one, and refuse the `CAV+Z75`
    /// Priorisierung a second Produktpaket requires.
    fn count_range(
        &self,
        instance: InstanceId,
        scope: &Scope,
        pattern: &super::conditions::SegmentPattern,
    ) -> std::ops::Range<usize> {
        if let Scope::Group(g) = scope
            && let Some(i) = self.res.enclosing(self.structure, instance, g)
            && self
                .segments
                .get(self.res.instances[i].first)
                .is_some_and(|s| pattern.matches(s))
            && let Some(parent) = self.res.instances[i].parent
        {
            let p = &self.res.instances[parent];
            return p.first..p.last;
        }
        self.scope_range(instance, scope)
    }

    fn scope_range(&self, instance: InstanceId, scope: &Scope) -> std::ops::Range<usize> {
        match scope {
            Scope::Message => 0..self.segments.len(),
            Scope::Group(g) => {
                if let Some(i) = self.res.enclosing(self.structure, instance, g) {
                    self.res.instances[i].first..self.res.instances[i].last
                } else {
                    #[cfg(test)]
                    if let Some(audit) = &self.scope_audit {
                        audit.falls_back();
                    }
                    0..self.segments.len()
                }
            }
        }
    }

    /// The value of Bedingung `id` for a row evaluated inside `instance`.
    ///
    /// Every segment pattern of a Voraussetzung is first anchored in the MIG
    /// ([`super::conditions::SegmentPattern::anchored`]).
    fn truth(
        &self,
        id: &str,
        instance: InstanceId,
        causes: &mut Causes,
    ) -> Result<Truth, EvalError> {
        match ConditionKind::of(id) {
            ConditionKind::Voraussetzung => Ok(self.prerequisite_truth(id, instance, causes)),
            ConditionKind::Paket => self.paket_truth(id, instance, causes),
            // A Wiederholbarkeit is normally not a Voraussetzung — it says how
            // often a place repeats, not whether it applies. The exception is
            // the „für jede X" family, where the count is *per occurrence of
            // another segment*: zero of those and the place is owed zero
            // times, so a `Muss [2284]` on a Vorgang with no `LOC+Z17` is
            // satisfied by absence. Treating it as unconditional rejected
            // every GPKE answer mako sends.
            ConditionKind::Wiederholbarkeit => Ok(self.pro_segment_truth(id, instance, causes)),
            _ => Ok(Truth::Neutral),
        }
    }

    /// One Vorgang owns these LOC alternatives and the period’s transaction reason (UTILMD AHB Strom 2.2 pp. 207–208, 895).
    fn presence_scope(&self, text: &str, scope: Scope) -> Scope {
        if self.ahb.message_type == "UTILMD"
            && matches!(
                text,
                "Wenn SG5 LOC+Z16 (Marktlokation) nicht vorhanden"
                    | "Wenn SG5 LOC+Z21 (Tranche) nicht vorhanden"
                    | "Wenn STS+7++ZX3 (Transaktionsgrund: Abrechnungsdaten BK-Abrechnung verbrauchender MaLo) vorhanden"
                    | "Wenn STS+7++ZAN (Transaktionsgrund: Korrektur Abrechnungsdaten BK-Abrechnung verbrauchender MaLo) vorhanden"
                    | "Wenn STS+7++ZX2 (Transaktionsgrund: Abrechnungsdaten BK-Abrechnung erzeugender MaLo) vorhanden"
                    | "Wenn STS+7++ZA0 (Transaktionsgrund: Korrektur Abrechnungsdaten BK-Abrechnung erzeugender MaLo) vorhanden"
            )
        {
            Scope::Group("SG4".to_owned())
        } else {
            scope
        }
    }

    fn prerequisite_truth(&self, id: &str, instance: InstanceId, causes: &mut Causes) -> Truth {
        let Some(text) = self.conditions.get(id) else {
            return UnknownKind::Unreadable.record(id, causes);
        };
        // A numbered Bedingung that states a constraint rather than a
        // precondition („Innerhalb eines SG4 IDE müssen alle DE1131 … den
        // identischen Wert enthalten") does not gate the place.
        if !super::conditions::is_precondition(text) {
            return Truth::Neutral;
        }
        if self.pid == Some(55239)
            && matches!(self.ahb.release.as_str(), "S2.1" | "S2.2")
            && text
                == "Wenn im STS+E01 im DE9013 (Status der Antwort) ein Antwortcode aus dem Cluster Zustimmung vorhanden ist"
        {
            return self
                .emob_registration_consent(instance)
                .unwrap_or_else(|| UnknownKind::Undetermined.record(id, causes));
        }
        let Some(v) = Voraussetzung::parse(text).map(|v| anchored(v, &self.structure.layouts))
        else {
            return UnknownKind::Unreadable.record(id, causes);
        };
        self.predicate_truth(v, id, text, instance, causes)
    }

    // UTILMD Strom AHB 2.2 pp. 809–810; EBD 4.3 ch. 17.1 pp. 791–792.
    fn emob_registration_consent(&self, instance: InstanceId) -> Option<Truth> {
        let owner = self.res.enclosing(self.structure, instance, "SG4")?;
        let group = &self.res.instances[owner];
        let mut statuses = (group.first..group.last).filter_map(|index| {
            let seg = &self.segments[index];
            (self.res.assigned[index]?.instance == owner
                && seg.tag == "STS"
                && seg.component_str(0, 0) == Some("E01"))
            .then_some(seg)
        });
        let status = statuses.next()?;
        if statuses.next().is_some() {
            return None;
        }
        match (status.component_str(2, 1)?, status.component_str(2, 0)?) {
            ("E_0510", "A02") => Some(Truth::True),
            ("E_0510", "A01" | "A99") | ("E_0513", "A99") => Some(Truth::False),
            _ => None,
        }
    }

    // PARTIN AHB 1.0f ch. 3 pp. 4–5: packages 2P and 3P select a party before testing its country.
    fn group_leader_excludes(
        &self,
        instance: InstanceId,
        scope: &Scope,
        pattern: &super::conditions::SegmentPattern,
    ) -> bool {
        let Scope::Group(group) = scope else {
            return false;
        };
        self.res
            .enclosing(self.structure, instance, group)
            .and_then(|id| self.segments.get(self.res.instances[id].first))
            .is_some_and(|leader| leader.tag == pattern.tag && !pattern.matches(leader))
    }

    fn predicate_truth(
        &self,
        v: Voraussetzung,
        id: &str,
        text: &str,
        instance: InstanceId,
        causes: &mut Causes,
    ) -> Truth {
        match v {
            Voraussetzung::Z32ArticleShape { modern } => {
                super::article::z32_article_shape(self.segments, modern)
                    .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from)
            }
            Voraussetzung::InCodeList(column) => self
                .code_list_membership(instance, column)
                .map_or_else(|kind| kind.record(id, causes), Truth::from),
            Voraussetzung::ProductValueRequired => self.product_value_detail(instance).map_or_else(
                |kind| kind.record(id, causes),
                |detail| Truth::from(matches!(detail, ValueDetail::Required(_))),
            ),
            Voraussetzung::SingleMeteringStep => self
                .single_metering_step(instance)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::FormulaOperators(rule) => self
                .formula_gate(instance, rule)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::PriceRange(rule) => self
                .price_range_gate(instance, rule)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::PeriodStart(rule) => self
                .period_gate(instance, rule)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::MatchingBundleObject {
                codes,
                same_period,
                same_position,
            } => self
                .matching_bundle_object(instance, codes, same_period, same_position)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::PeriodArticlePair {
                first,
                counterparts,
            } => self
                .period_article_pair(instance, first, counterparts)
                .map_or_else(|| UnknownKind::Undetermined.record(id, causes), Truth::from),
            Voraussetzung::AssignedMsbDiffers { path } => {
                self.assigned_msb_differs(instance, &path, id, causes)
            }
            Voraussetzung::Present {
                scope,
                patterns,
                alternatives,
                negate,
            } => {
                let scope = self.presence_scope(text, scope);
                let found = self.contains_patterns(instance, &scope, &patterns, alternatives);
                Truth::from(found != negate)
            }
            Voraussetzung::ElementShape {
                scope,
                pattern,
                de,
                shape,
                negate,
            } => Truth::from(
                self.carries_shape(self.scope_range(instance, &scope), &pattern, &de, &shape)
                    != negate,
            ),
            Voraussetzung::Count {
                scope,
                pattern,
                more_than,
            } => {
                let n = self.segments[self.count_range(instance, &scope, &pattern)]
                    .iter()
                    .filter(|s| pattern.matches(s))
                    .count();
                Truth::from(n > more_than)
            }
            Voraussetzung::ElementValue {
                scope,
                pattern,
                de,
                values,
                negate,
                suffix,
            } => {
                let within = self.scope_range(instance, &scope);
                if self.group_leader_excludes(instance, &scope, &pattern) {
                    Truth::False
                } else {
                    Truth::from(
                        self.carries_value(within, &pattern, &de, &values, suffix) != negate,
                    )
                }
            }
            Voraussetzung::Partner {
                partei,
                rollen: roles,
                sector,
                negate,
            } => match self.partners.party(partei).matches(&roles, sector) {
                Some(matches) => Truth::from(matches != negate),
                None => UnknownKind::MissingContext.record(id, causes),
            },
        }
    }

    fn requirement(
        &self,
        statuses: &[String],
        instance: InstanceId,
        causes: &mut Causes,
    ) -> Requirement {
        let mut required = false;
        let mut permitted = false;
        let mut decided = false;
        for text in statuses {
            let Some(status) = Status::parse(text) else {
                UnknownKind::Unreadable.record("", causes);
                permitted = true;
                continue;
            };
            if !status.kind.is_receiver_checkable() {
                permitted = true;
                continue;
            }
            match self.truth_of(&status, instance, None, causes) {
                Truth::True | Truth::Neutral => {
                    required = true;
                    permitted = true;
                    decided = true;
                }
                Truth::False => decided = true,
                Truth::Unknown => permitted = true,
            }
        }
        if required {
            causes.clear();
            Requirement::Required
        } else if permitted || !decided {
            Requirement::Optional
        } else {
            Requirement::Forbidden
        }
    }
}

impl From<bool> for Truth {
    fn from(b: bool) -> Self {
        if b { Truth::True } else { Truth::False }
    }
}

fn ahb_checks(
    profile: &Profile,
    af: &Anwendungsfall,
    res: &Resolution,
    segments: &[Segment<'_>],
    inputs: Inputs<'_>,
    issues: &mut Vec<ValidationIssue>,
) {
    let structure = &profile.structure;
    let ctx = Ctx::new(structure, res, segments, &profile.ahb, af.pid, inputs);
    check_column(&ctx, profile, af, issues);
}

#[expect(
    clippy::too_many_lines,
    reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
)]
fn check_column(
    ctx: &Ctx<'_, '_>,
    profile: &Profile,
    af: &Anwendungsfall,
    issues: &mut Vec<ValidationIssue>,
) {
    let structure = ctx.structure;
    let res = ctx.res;
    let segments = ctx.segments;
    let pid = column_key(profile, af);
    let tag_issue = |issue: ValidationIssue| issue.with_context_entry("pid", pid.clone());

    let mut repetitions = std::collections::HashMap::new();
    for (inst_id, inst) in res.instances.iter().enumerate() {
        let ordinal = repetitions.entry(inst.node).or_insert(0usize);
        let repetition = *ordinal;
        *ordinal += 1;
        let at_parent = |issue: ValidationIssue| {
            if repetition == 0
                && (inst.node.is_none() || issue.severity != ValidationSeverity::Info)
            {
                issue
            } else {
                issue.with_context_entry("parent_repetition", repetition.to_string())
            }
        };
        let children: &[NodeId] = match inst.node {
            Some(n) => &structure.nodes[n].children,
            None => &structure.root,
        };
        for &child in children {
            let node = &structure.nodes[child];
            #[cfg(test)]
            if let Some(audit) = &ctx.scope_audit {
                audit.row(inst_id, child);
            }
            match &node.kind {
                Kind::Segment { nr, tag, .. } => {
                    let count = res.count(inst_id, child);
                    match af.segment_status(nr) {
                        None => {
                            if count > 0 {
                                issues.push(at_parent(tag_issue(
                                    ValidationIssue::new(
                                        ValidationSeverity::Error,
                                        format!(
                                            "{tag} „{}“ (Nr {nr}) is not part of the Prüfschablone of {pid}{}",
                                            node.name,
                                            in_group(structure, inst.node)
                                        ),
                                    )
                                    .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-NOT-PERMITTED"))
                                    .with_segment(tag.clone())
                                    .with_context_entry("nr", nr.clone()),
                                )));
                            }
                        }
                        Some(statuses) => {
                            let mut causes = Vec::new();
                            let requirement = ctx.requirement(statuses, inst_id, &mut causes);
                            if let Some(issue) =
                                condition_advisory(causes, || format!("AHB-{pid}-{nr}-{tag}"))
                            {
                                issues.push(at_parent(tag_issue(
                                    issue
                                        .with_segment(tag.clone())
                                        .with_context_entry("nr", nr.clone()),
                                )));
                            }
                            match requirement {
                            Requirement::Required if count == 0 => issues.push(at_parent(tag_issue(
                                ValidationIssue::new(
                                    ValidationSeverity::Error,
                                    format!(
                                        "{tag} „{}“ (Nr {nr}) is Muss for {pid}{} but missing — AHB status {}",
                                        node.name,
                                        in_group(structure, inst.node),
                                        statuses.join(" | ")
                                    ),
                                )
                                .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-MISSING"))
                                .with_segment(tag.clone())
                                .with_context_entry("nr", nr.clone())
                                .with_context_entry("segment_name", node.name.clone()),
                            ))),
                            Requirement::Forbidden if count > 0 => issues.push(at_parent(tag_issue(
                                ValidationIssue::new(
                                    ValidationSeverity::Error,
                                    format!(
                                        "{tag} „{}“ (Nr {nr}) is present but its Voraussetzung for {pid} is not met — AHB status {}",
                                        node.name,
                                        statuses.join(" | ")
                                    ),
                                )
                                .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-NOT-PERMITTED"))
                                .with_segment(tag.clone())
                                .with_context_entry("nr", nr.clone()),
                            ))),
                            _ => {}
                        }
                        }
                    }
                }
                Kind::Group { group } => {
                    let count = res.group_count(inst_id, child);
                    let Some(trigger) = structure.trigger(child) else {
                        continue;
                    };
                    let Some(trigger_nr) = structure.nr(trigger) else {
                        continue;
                    };
                    let statuses = af
                        .group_status(group, trigger_nr)
                        .or_else(|| af.segment_status(trigger_nr));
                    let Some(statuses) = statuses else { continue };
                    let mut causes = Vec::new();
                    let requirement = ctx.requirement(statuses, inst_id, &mut causes);
                    if let Some(issue) =
                        condition_advisory(causes, || format!("AHB-{pid}-{group}-{trigger_nr}"))
                    {
                        issues.push(at_parent(tag_issue(
                            issue
                                .with_segment_group(group.clone())
                                .with_context_entry("nr", trigger_nr.to_owned()),
                        )));
                    }
                    match requirement {
                        Requirement::Required if count == 0 => issues.push(at_parent(tag_issue(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment group {group} „{}“ (Nr {trigger_nr}) is Muss for {pid}{} but missing — AHB status {}",
                                    node.name,
                                    in_group(structure, inst.node),
                                    statuses.join(" | ")
                                ),
                            )
                            .with_rule_id(format!("AHB-{pid}-{group}-{trigger_nr}-MISSING"))
                            .with_segment_group(group.clone())
                            .with_context_entry("nr", trigger_nr.to_owned())
                            .with_context_entry("segment_name", node.name.clone()),
                        ))),
                        Requirement::Required if profile.ahb.group_cardinality(statuses).is_some_and(|expected| count != expected) => issues.push(at_parent(tag_issue(
                            ValidationIssue::new(ValidationSeverity::Error, format!("{group} has {count} occurrences in this parent; AHB status {} fixes the count", statuses.join(" | ")))
                                .with_rule_id(format!("AHB-{pid}-{group}-{trigger_nr}-CARDINALITY"))
                                .with_segment_group(group.clone())
                                .with_context_entry("nr", trigger_nr.to_owned())
                        ))),
                        Requirement::Forbidden if count > 0 => issues.push(at_parent(tag_issue(
                            ValidationIssue::new(
                                ValidationSeverity::Error,
                                format!(
                                    "segment group {group} „{}“ (Nr {trigger_nr}) is present but its Voraussetzung for {pid} is not met — AHB status {}",
                                    node.name,
                                    statuses.join(" | ")
                                ),
                            )
                            .with_rule_id(format!("AHB-{pid}-{group}-{trigger_nr}-NOT-PERMITTED"))
                            .with_segment_group(group.clone())
                            .with_context_entry("nr", trigger_nr.to_owned()),
                        ))),
                        _ => {}
                    }
                }
            }
        }
    }

    let mut positions = formatbedingung::MessagePositions::new(&profile.ahb);
    for (i, seg) in segments.iter().enumerate() {
        positions.advance(&seg.tag);
        let Some(a) = res.assigned[i] else { continue };
        let Some(layout) = structure.layout(a.node) else {
            continue;
        };
        if af.segment_status(&layout.nr).is_none() {
            continue;
        }
        element_rules(
            ctx, af, &pid, layout, seg, i, a.instance, &positions, issues,
        );
    }

    paket_checks(ctx, af, &pid, issues);
}

/// The Paketmerkmale of one column: how often each Qualifier/Code of a Paket
/// repeats where the segment is used.
///
/// Allgemeine Festlegungen 6.1d Kap. 6.9.2: `X [kPn..m]` gives „die minimale
/// und maximale Wiederholbarkeit des entsprechenden Qualifier / Codes“ inside
/// Paket `k`, `m` unbounded where the AHB prints `n`, and the count is bounded
/// by „die maximale Wiederholung für das Segment / die Segmentgruppe“ — so the
/// repetitions are counted over whichever of the two carries them
/// ([`paket_scope`]). Kap. 6.9.1 ties the Paket to the place: it applies
/// „soweit das Segment, dem das Paket zugeordnet ist, im einzelnen
/// Anwendungsfall genutzt wird“ and its Paketvoraussetzungen are met, so an
/// unused place carries no minimum.
fn paket_checks(
    ctx: &Ctx<'_, '_>,
    af: &Anwendungsfall,
    pid: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    // Per place and repetition scope, the first segment sitting there — its
    // group instance is what the Bedingungen are read against.
    let mut places: Vec<((InstanceId, NodeId), InstanceId)> = Vec::new();
    for assigned in ctx.res.assigned.iter().flatten() {
        let key = (paket_scope(ctx, *assigned), assigned.node);
        if !places.iter().any(|(k, _)| *k == key) {
            places.push((key, assigned.instance));
        }
    }
    for ((scope, node), instance) in places {
        let Some(layout) = ctx.structure.layout(node) else {
            continue;
        };
        if af.segment_status(&layout.nr).is_none() {
            continue;
        }
        let span = ctx.res.instances[scope].first..ctx.res.instances[scope].last;
        let here: Vec<usize> = span
            .filter(|&i| ctx.res.assigned[i].is_some_and(|a| a.node == node))
            .collect();
        check_package_bounds(ctx, af, pid, layout, &here, instance, scope, issues);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "a package count is bound to the same resolved place and instance as the element rule"
)]
fn check_package_bounds(
    ctx: &Ctx<'_, '_>,
    af: &Anwendungsfall,
    pid: &str,
    layout: &SegmentNode,
    here: &[usize],
    instance: InstanceId,
    scope: InstanceId,
    issues: &mut Vec<ValidationIssue>,
) {
    for rule in af.element_rules(&layout.nr) {
        let Some((ei, ci, el)) = layout.locate(&rule.de, rule.occurrence) else {
            continue;
        };
        let at = |issue| element_location(issue, pid, layout, el, here[0], ei, ci);
        #[cfg(test)]
        if let Some(audit) = &ctx.scope_audit {
            audit.element(here[0], ei, ci);
        }
        for op in &rule.operands {
            let (Some(code), Some(status)) = (&op.code, Status::parse(&op.operand)) else {
                continue;
            };
            let Some(expr) = &status.expr else { continue };
            let mut operand_causes = Vec::new();
            let truth = ctx.truth_of(&status, instance, None, &mut operand_causes);
            let count = here
                .iter()
                .filter(|&&i| ctx.segments[i].component_str(ei, ci) == Some(code.as_str()))
                .count();
            for paket in expr.pakete() {
                let below_min = count < paket.min && status.kind.is_receiver_checkable();
                let above_max = paket.max.is_some_and(|max| count > max);
                if !above_max && !below_min {
                    continue;
                }
                let mut unresolved = Vec::new();
                let mut package_causes = Vec::new();
                let applies = ctx.paket_applies(&paket.id, instance, &mut package_causes);
                if applies != Truth::False && below_min && truth == Truth::Unknown {
                    unresolved.extend_from_slice(&operand_causes);
                }
                if applies == Truth::Unknown && (above_max || (below_min && truth != Truth::False))
                {
                    unresolved.extend(package_causes);
                }
                if let Some(issue) = condition_advisory(unresolved, || {
                    let bound = if below_min { "MIN" } else { "MAX" };
                    format!(
                        "AHB-{pid}-{}-{}-{}-PAKET-{}-{code}-{bound}",
                        layout.nr, layout.tag, el.id, paket.id
                    )
                }) {
                    issues.push(at(issue));
                }
                if applies != Truth::True {
                    continue;
                }
                let where_ = in_group(ctx.structure, ctx.res.instances[scope].node);
                if let Some(max) = paket.max
                    && count > max
                {
                    issues.push(at(ValidationIssue::new(
                            ValidationSeverity::Error,
                            format!(
                                "{} (Nr {}): DE {} „{}“ carries {code:?} {count} times{where_}; Paket {} of {pid} allows {max}",
                                layout.tag, layout.nr, el.id, el.name, paket.id,
                            ),
                        )
                        .with_rule_id(format!(
                            "AHB-{pid}-{}-{}-{}-PAKET-MAX",
                            layout.nr, layout.tag, el.id
                        ))));
                }
                // The minimum binds only where the operand itself does:
                // a Soll- or Kann-Operand is the sender's call (Kap. 6.5),
                // and one whose Voraussetzung fails states nothing.
                if below_min && matches!(truth, Truth::True | Truth::Neutral) {
                    issues.push(at(ValidationIssue::new(
                            ValidationSeverity::Error,
                            format!(
                                "{} (Nr {}): DE {} „{}“ carries {code:?} {count} times{where_}; Paket {} of {pid} asks for {} — AHB operand {}",
                                layout.tag, layout.nr, el.id, el.name, paket.id, paket.min, op.operand,
                            ),
                        )
                        .with_rule_id(format!(
                            "AHB-{pid}-{}-{}-{}-PAKET-MIN",
                            layout.nr, layout.tag, el.id
                        ))));
                }
            }
        }
    }
}

/// The group instance a Paketmerkmal counts over: the one holding every
/// repetition of the place.
///
/// A place that repeats itself is counted inside its own group instance (the
/// `SG10 COM` of Kap. 6.9.3). A place the MIG allows once per group instance
/// repeats with the group, so it is counted one level further out — as far
/// out as the first level that repeats at all.
fn paket_scope(ctx: &Ctx<'_, '_>, assigned: super::structure::Assigned) -> InstanceId {
    // UTILTS AHB 1.1 ch. 3 p. 4 and ch. 5.1 p. 15: each Z37 operand has
    // one operator. The same operator may recur in another operand of the sum.
    if ctx.ahb.message_type == "UTILTS"
        && ctx.structure.tag(assigned.node) == Some("CAV")
        && let Some(group) = ctx.res.enclosing(ctx.structure, assigned.instance, "SG9")
        && ctx.segments[ctx.res.instances[group].first].component_str(2, 0) == Some("Z86")
        && let Some(step) = ctx.res.enclosing(ctx.structure, group, "SG8")
        && ctx.segments[ctx.res.instances[step].first].component_str(0, 0) == Some("Z37")
    {
        return step;
    }
    let mut instance = assigned.instance;
    let mut node = assigned.node;
    loop {
        if ctx.structure.nodes[node].max != 1 {
            return instance;
        }
        let (Some(group), Some(parent)) = (
            ctx.res.instances[instance].node,
            ctx.res.instances[instance].parent,
        ) else {
            return instance;
        };
        node = group;
        instance = parent;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
fn element_rules(
    ctx: &Ctx<'_, '_>,
    af: &Anwendungsfall,
    pid: &str,
    layout: &SegmentNode,
    seg: &Segment<'_>,
    index: usize,
    instance: InstanceId,
    positions: &formatbedingung::MessagePositions,
    issues: &mut Vec<ValidationIssue>,
) {
    let nr = &layout.nr;
    let tag = &layout.tag;
    let mut ruled: HashSet<(usize, usize)> = HashSet::new();
    for rule in af.element_rules(nr) {
        let Some((ei, ci, el)) = layout.locate(&rule.de, rule.occurrence) else {
            continue;
        };
        #[cfg(test)]
        if let Some(audit) = &ctx.scope_audit {
            audit.element(index, ei, ci);
        }
        ruled.insert((ei, ci));
        let value = seg.component_str(ei, ci).unwrap_or("");
        let mut causes = Vec::new();
        let (required, mut admitted, mut coded) =
            match (tag.as_str(), rule.de.as_str(), ctx.article_format) {
                ("LIN", "7140", Some(_)) => (true, Vec::new(), false),
                ("LIN", "7143", Some(format)) => (true, vec![format.qualifier().into()], true),
                _ => operands(
                    ctx,
                    rule,
                    instance,
                    seg,
                    el.uses_decision_code(),
                    value,
                    &mut causes,
                ),
            };
        // An operand on the element rather than on its codes (`X` beside
        // `UNH` DE 0065) admits what the MIG's code list admits.
        if !coded && el.is_closed_code_list() {
            coded = true;
            admitted = el.codes.iter().map(|c| c.code.clone()).collect();
        }
        let at = |issue| element_location(issue, pid, layout, el, index, ei, ci);
        for (id, detail) in ctx.related_value_findings(af, layout, rule, instance, index) {
            issues.push(at(ValidationIssue::new(ValidationSeverity::Error, detail)
                .with_context_entry("condition", id.clone())
                .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-{}-{id}", el.id))));
        }
        if tag == "LIN"
            && el.id == "7140"
            && let Some(issue) = ctx.metering_article_issue(value, &mut causes, || {
                format!("AHB-{pid}-{nr}-LIN-7140-CODE")
            })
        {
            issues.push(at(issue));
        }
        let violations = format_violations(
            ctx,
            rule,
            instance,
            value,
            positions.current(tag, &rule.de),
            seg,
            &mut causes,
        );
        if let Some(issue) =
            condition_advisory(causes, || format!("AHB-{pid}-{nr}-{tag}-{}", el.id))
        {
            issues.push(at(issue));
        }
        if value.is_empty() {
            if required {
                issues.push(at(ValidationIssue::new(
                    ValidationSeverity::Error,
                    format!(
                        "{tag} (Nr {nr}): DE {} „{}“ is required by the Prüfschablone of {pid} but empty{}",
                        el.id,
                        el.name,
                        if coded { format!(" — admitted: {}", admitted.join(", ")) } else { String::new() }
                    ),
                )
                .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-{}-MISSING", el.id))));
            }
            continue;
        }
        for (cond, why) in violations {
            issues.push(at(ValidationIssue::new(
                ValidationSeverity::Warning,
                format!(
                    "{tag} (Nr {nr}): DE {} „{}“ {why} — Formatbedingung [{cond}] of {pid}",
                    el.id, el.name
                ),
            )
            .with_rule_id(format!("{FMT_PREFIX}{pid}-{nr}-{tag}-{}-{cond}", el.id))));
        }
        if coded && !admitted.iter().any(|c| c == value) {
            issues.push(at(ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "{tag} (Nr {nr}): DE {} „{}“ is {value:?}; the Prüfschablone of {pid} admits {}",
                    el.id,
                    el.name,
                    if admitted.is_empty() { "no code here".to_owned() } else { admitted.join(", ") }
                ),
            )
            .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-{}-CODE", el.id))));
        }
    }
    admit_composite_repetitions(af, layout, &mut ruled);
    unlisted_elements(pid, layout, seg, index, &ruled, issues);
}

fn element_location(
    issue: ValidationIssue,
    pid: &str,
    layout: &SegmentNode,
    element: &Element,
    index: usize,
    ei: usize,
    ci: usize,
) -> ValidationIssue {
    // APERAK AHB 1.1 ch. 2.1.2.1 requires the MIG segment name in the Ortsangabe.
    issue
        .with_context_entry("pid", pid.to_owned())
        .with_context_entry("nr", layout.nr.clone())
        .with_context_entry("segment_name", layout.name.clone())
        .with_context_entry("de", element.id.clone())
        .with_segment(layout.tag.clone())
        .with_segment_position(index + 1)
        .with_element_index(ei)
        .with_component_index(ci)
}

fn unlisted_elements(
    pid: &str,
    layout: &SegmentNode,
    seg: &Segment<'_>,
    index: usize,
    ruled: &HashSet<(usize, usize)>,
    issues: &mut Vec<ValidationIssue>,
) {
    let nr = &layout.nr;
    let tag = &layout.tag;
    for (ei, ci, el) in layout.leaves() {
        if ruled.contains(&(ei, ci)) || el.status == "N" {
            continue;
        }
        let value = seg.component_str(ei, ci).unwrap_or("");
        if value.is_empty() {
            continue;
        }
        issues.push(
            ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "{tag} (Nr {nr}): DE {} „{}“ carries {value:?} but is not part of the Prüfschablone of {pid}",
                    el.id, el.name
                ),
            )
            .with_rule_id(format!("AHB-{pid}-{nr}-{tag}-{}-NOT-PERMITTED", el.id))
            .with_context_entry("pid", pid.to_owned())
            .with_context_entry("nr", nr.to_owned())
            .with_context_entry("de", el.id.clone())
            .with_segment(tag.clone())
            .with_segment_position(index + 1)
            .with_element_index(ei)
            .with_component_index(ci),
        );
    }
}

/// An AHB names a free-text DE that repeats inside one composite once — the
/// UTILMD AHB Strom 2.2 lists C059 DE 3042 as one row where the MIG S2.2 gives
/// four, the third the Hausnummer (MIG example `Eichelbergstr.::36:Musterortsteil`).
/// That row admits the composite's further positions, which the MIG marks `D`;
/// its operands stay on the first. A column that enumerates the occurrences, or
/// a coded DE, is held position by position.
fn admit_composite_repetitions(
    af: &Anwendungsfall,
    layout: &SegmentNode,
    ruled: &mut HashSet<(usize, usize)>,
) {
    let column: Vec<&ElementRule> = af.element_rules(&layout.nr).collect();
    for rule in &column {
        let enumerated = column.iter().any(|r| r.de == rule.de && r.occurrence > 0);
        if rule.occurrence != 0 || enumerated || rule.operands.iter().any(|o| o.code.is_some()) {
            continue;
        }
        let Some((ei, ci, _)) = layout.locate(&rule.de, 0) else {
            continue;
        };
        if let Some(composite) = layout.elements.get(ei) {
            for (cj, comp) in composite.components.iter().enumerate().skip(ci + 1) {
                if comp.id == rule.de {
                    ruled.insert((ei, cj));
                }
            }
        }
    }
}

/// Read a data element's operands: whether a value is required, which codes
/// are admitted, and whether the element is coded at all.
fn operands(
    ctx: &Ctx<'_, '_>,
    rule: &ElementRule,
    instance: InstanceId,
    seg: &Segment<'_>,
    decision_code: bool,
    value: &str,
    causes: &mut Causes,
) -> (bool, Vec<String>, bool) {
    let mut required = false;
    let mut admitted: Vec<String> = Vec::new();
    let mut coded = false;
    let mut external_code = false;
    let mut value_decided = false;
    let mut uncoded_decided = false;
    for op in &rule.operands {
        let relevant = value.is_empty() || op.code.as_deref().is_none_or(|c| c == value);
        let start = causes.len();
        let Some(status) = Status::parse(&op.operand) else {
            if relevant {
                UnknownKind::Unreadable.record("", causes);
            }
            if let Some(c) = &op.code {
                coded = true;
                admitted.push(c.clone());
            }
            continue;
        };
        let truth = ctx.truth_of(&status, instance, Some(seg), causes);
        // A Qualifier/Code in a Paket states how often it is to be repeated in
        // its Paketmerkmal (Allgemeine Festlegungen 6.1d Kap. 6.9.2), which
        // `paket_checks` counts; `X [1P0..1]` admits the code without asking
        // for it.
        let by_paket =
            op.code.is_some() && status.expr.as_ref().is_some_and(|e| !e.pakete().is_empty());
        let this_required = !by_paket
            && status.kind.is_receiver_checkable()
            && matches!(truth, Truth::True | Truth::Neutral);
        let this_admitted = !(status.kind.is_receiver_checkable() && truth == Truth::False);
        if !relevant || !status.kind.is_receiver_checkable() || (value.is_empty() && by_paket) {
            causes.truncate(start);
        }
        if this_admitted && (truth != Truth::Unknown || !status.kind.is_receiver_checkable()) {
            value_decided |= op.code.as_deref() == Some(value);
            uncoded_decided |= op.code.is_none();
        }
        required |= this_required;
        if let Some(code) = &op.code {
            coded = true;
            if this_admitted {
                admitted.push(code.clone());
            }
        } else {
            // An unqualified Prüfschritt operand refers to the EBD named by this
            // message (IFTSTA AHB 2.1, Kap. 6.4, p. 26, [103]/[153]).
            external_code |= decision_code && this_required;
        }
    }
    if (value.is_empty() && required)
        || (!value.is_empty() && (value_decided || external_code || (!coded && uncoded_decided)))
    {
        causes.clear();
    }
    (required, admitted, coded && !external_code)
}

/// The Formatbedingungen a place's column attaches to `value`, and how the
/// value fails them.
///
/// This is deliberately *not* the list of `[9xx]` the operand cites — see
/// [`formatbedingung::violations`] for the reading and why it differs from the
/// presence question.
fn format_violations(
    ctx: &Ctx<'_, '_>,
    rule: &ElementRule,
    instance: InstanceId,
    value: &str,
    ordinal: Option<usize>,
    seg: &Segment<'_>,
    causes: &mut Causes,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if value.is_empty() {
        return out;
    }
    for op in &rule.operands {
        let Some(status) = Status::parse(&op.operand) else {
            continue;
        };
        let Some(expr) = &status.expr else {
            continue;
        };
        // A column whose Voraussetzung the message does not meet says nothing
        // about the value, and a `Soll`/`Kann` place is not the receiver's to
        // refuse.
        if !status.kind.is_receiver_checkable()
            || ctx.truth_of(&status, instance, Some(seg), &mut Vec::new()) == Truth::False
        {
            continue;
        }
        // A coded operand speaks for its own code: `X [950]` beside `Z16` is
        // about a `Z16` place and not about the one carrying `Z17`.
        if op.code.as_deref().is_some_and(|c| c != value) {
            continue;
        }
        if ctx.configuration_list.is_some()
            && seg.is("CAV", "ZV4")
            && rule.de == "7110"
            && matches!(expr, Expr::Cond(id) if id == "40")
        {
            match ctx.product_value_detail(instance) {
                Ok(ValueDetail::Required(ids)) => {
                    for id in ids {
                        if let formatbedingung::FormatVerdict::Violated(why) =
                            formatbedingung::evaluate(id, value, ctx.decimal_mark)
                        {
                            out.push(((*id).to_owned(), why));
                        }
                    }
                }
                Ok(ValueDetail::NoValue) => {}
                Err(kind) => causes.push((kind, "40".to_owned())),
            }
        }
        if let Some(format) = ctx.article_format
            && seg.tag == "LIN"
            && rule.de == "7140"
            && expr.cited().contains(&"941")
        {
            match format.violation(value, ctx.lists) {
                Ok(violation) => out.extend(violation),
                Err(condition) => causes.push((UnknownKind::MissingCodeList, condition.to_owned())),
            }
            continue;
        }
        // REQOTE AHB 1.2 ch. 4.3: DE3155 selects which address rule applies
        // to DE3148 in this COM, even when another COM uses a different channel.
        if seg.tag == "COM" && rule.de == "3148" {
            let condition = seg
                .component_str(0, 1)
                .and_then(formatbedingung::contact_rule);
            if let Some(id) = condition
                && expr.cited().contains(&id)
            {
                if let formatbedingung::FormatVerdict::Violated(why) =
                    formatbedingung::evaluate(id, value, ctx.decimal_mark)
                {
                    out.push((id.to_owned(), why));
                }
                continue;
            }
        }
        out.extend(formatbedingung::violations_with(expr, |id| {
            if id == "911"
                && let Some(expected) = ordinal
            {
                formatbedingung::check_position(value, expected)
            } else {
                formatbedingung::evaluate(id, value, ctx.decimal_mark)
            }
        }));
    }
    out.sort();
    out.dedup();
    out
}

mod formula_steps;
mod periods;
mod price_ranges;

#[cfg(test)]
mod scope_audit;

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-segment-group profile: `SG10 CCI`/`CAV`, whose `CAV` DE 7111
    /// takes the codes `ZA1`, `ZA2` and `ZA3` under the Pakete `packages`
    /// defines.
    pub(super) fn profile(packages: &str, operands: &str) -> Profile {
        let mig = r#"{
          "schema_version": 2, "message_type": "UTILMD", "release": "S2.2",
          "valid_from": "2026-10-01", "ahb_version": "2.2", "source": {"file": "x"},
          "structure": [
            {"nr":"00001","tag":"UNH","status":"M","max":1,"elements":[
              {"id":"0062","status":"M","format":"an..14"},
              {"id":"S009","status":"M","components":[{"id":"0065","status":"M","codes":[{"code":"UTILMD"}]}]}]},
            {"nr":"00002","tag":"BGM","status":"M","max":1,"elements":[
              {"id":"C002","status":"M","components":[{"id":"1001","status":"M","codes":[{"code":"E01"},{"code":"E03"}]}]}]},
            {"group":"SG10","status":"R","max":9,"children":[
              {"nr":"00003","tag":"CCI","status":"M","max":1,"elements":[
                {"id":"7059","status":"N"},{"id":"C502","status":"N"},{"id":"C240","status":"R",
                 "components":[{"id":"7037","status":"R","codes":[{"code":"ZB4"}]}]}]},
              {"nr":"00004","tag":"CAV","status":"R","max":3,"elements":[
                {"id":"C889","status":"M","components":[
                  {"id":"7111","status":"R","codes":[{"code":"ZA1"},{"code":"ZA2"},{"code":"ZA3"}]}]}]}]},
            {"nr":"00005","tag":"UNT","status":"M","max":1,"elements":[
              {"id":"0074","status":"M"},{"id":"0062","status":"M"}]}
          ]
        }"#;
        let ahb = format!(
            r#"{{
          "schema_version": 2, "message_type": "UTILMD", "release": "S2.2",
          "ahb_version": "2.2", "source": {{"file": "x"}},
          "conditions": {{"1": "Wenn BGM+E03 (Änderungsmeldung) vorhanden"}},
          "packages": {packages},
          "anwendungsfaelle": [{{
            "pid": 11111, "name": "Muster",
            "rows": [{{"nr":"00001","status":["Muss"]}},{{"nr":"00002","status":["Muss"]}},
                     {{"group":"SG10","before":"00003","status":["Muss"]}},
                     {{"nr":"00003","status":["Muss"]}},{{"nr":"00004","status":["Muss"]}},
                     {{"nr":"00005","status":["Muss"]}}],
            "elements": [{{"nr":"00004","de":"7111","operands": {operands}}}]
          }}]
        }}"#
        );
        Profile::from_json(mig, &ahb).expect("the test profile parses")
    }

    pub(super) fn message(edi: &str) -> Vec<edifact::OwnedSegment> {
        edifact::from_bytes(edi.as_bytes())
            .map(|s| s.map(edifact::Segment::into_owned))
            .collect::<Result<Vec<_>, _>>()
            .expect("the test message parses")
    }

    #[cfg(feature = "utilmd")]
    #[test]
    fn article_pair_joins_two_occurrences_in_the_same_period_and_transaction() {
        let facts = PartnerContext::default();
        for profile in crate::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.anwendungsfall(55218).is_some())
        {
            for (condition, first, second) in [
                ("149", "1-02-0-017", "1-02-0-018"),
                ("169", "1-02-0-002", "1-02-0-004"),
            ] {
                for (separation, period, expected) in [
                    ("", "1", Truth::True),
                    ("", "2", Truth::False),
                    ("IDE+24+NEXT'", "1", Truth::False),
                ] {
                    let wire = format!(
                        "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E03'IDE+24+ONE'SEQ+Z45+1'PIA+Z02+{first}:Z09'{separation}SEQ+Z45+{period}'PIA+Z02+{second}:Z09'UNT+8+1'"
                    );
                    let segments = message(&wire);
                    let res = profile.resolve(&segments);
                    let instance = res.assigned[3].expect("the first SEQ resolves").instance;
                    let ctx = Ctx::new(
                        &profile.structure,
                        &res,
                        &segments,
                        &profile.ahb,
                        Some(55218),
                        Inputs {
                            partners: &facts,
                            lists: super::super::CodeListRegistry::published(),
                            decimal_mark: '.',
                        },
                    );
                    assert_eq!(
                        ctx.prerequisite_truth(condition, instance, &mut Vec::new()),
                        expected,
                        "{condition} {wire}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "utilmd")]
    #[test]
    fn bundle_object_join_uses_exactly_the_keys_in_each_condition() {
        let facts = PartnerContext::default();
        for profile in crate::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.anwendungsfall(55175).is_some())
        {
            for (period, position, code, object, results) in [
                (
                    "1",
                    "1",
                    "Z58",
                    "9992000001024",
                    [true, true, true, true, true],
                ),
                (
                    "2",
                    "1",
                    "Z58",
                    "9992000001024",
                    [false, true, true, false, false],
                ),
                (
                    "1",
                    "2",
                    "Z58",
                    "9992000001024",
                    [true, false, true, false, true],
                ),
                ("1", "1", "ZC9", "9992000001024", [false; 5]),
                ("1", "1", "Z58", "9992000001016", [false; 5]),
            ] {
                let wire = format!(
                    "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E03'IDE+24+ONE'SEQ+Z58+1'RFF+Z33:9992000001024:1'SEQ+{code}+{period}'RFF+Z33:{object}:{position}'UNT+8+1'"
                );
                let segments = message(&wire);
                let res = profile.resolve(&segments);
                let instance = res.assigned[3].unwrap().instance;
                let ctx = Ctx::new(
                    &profile.structure,
                    &res,
                    &segments,
                    &profile.ahb,
                    Some(55175),
                    Inputs {
                        partners: &facts,
                        lists: super::super::CodeListRegistry::published(),
                        decimal_mark: '.',
                    },
                );
                for (id, expected) in ["160", "175", "179", "196", "229"].into_iter().zip(results) {
                    assert_eq!(
                        ctx.prerequisite_truth(id, instance, &mut Vec::new()),
                        Truth::from(expected),
                        "{id} {wire}"
                    );
                }
            }
        }
    }

    const ONE_CAV: &str = "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'CCI+++ZB4'CAV+ZA1'UNT+5+1'";

    /// What the column says about the `CAV` place; the rest of the test
    /// profile is scaffolding for it.
    fn cav_findings(p: &Profile, edi: &str) -> Vec<String> {
        validate(p, &message(edi), Some(11111))
            .iter()
            .filter_map(|i| i.rule_id().map(str::to_owned))
            .filter(|r| r.contains("-00004-CAV-"))
            .collect()
    }

    #[test]
    fn a_paketvoraussetzung_decides_which_codes_a_column_admits() {
        // `2P` asks for an Änderungsmeldung, which `BGM+E01` is not, so its
        // code is not admitted; the Standardpaket `1P` has no Voraussetzung
        // and admits its own.
        let p = profile(
            r#"{"1P": "", "2P": "[1]"}"#,
            r#"[{"code":"ZA1","operand":"X [1P0..1]"},{"code":"ZA2","operand":"X [2P0..1]"}]"#,
        );
        assert!(cav_findings(&p, ONE_CAV).is_empty());
        assert_eq!(
            cav_findings(
                &p,
                "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'CCI+++ZB4'CAV+ZA2'UNT+5+1'"
            ),
            ["AHB-11111-00004-CAV-7111-CODE"]
        );
    }

    #[test]
    fn a_paketmerkmal_counts_the_repetitions_of_its_code() {
        let p = profile(
            r#"{"1P": ""}"#,
            r#"[{"code":"ZA1","operand":"X [1P0..1]"},{"code":"ZA2","operand":"X [1P1..1]"}]"#,
        );
        // `ZA2` is asked for once and missing; `ZA1` is inside its maximum.
        assert_eq!(
            cav_findings(&p, ONE_CAV),
            ["AHB-11111-00004-CAV-7111-PAKET-MIN"]
        );
        // Both there, once each.
        assert!(
            cav_findings(
                &p,
                "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'CCI+++ZB4'CAV+ZA1'CAV+ZA2'UNT+6+1'"
            )
            .is_empty()
        );
        // `ZA1` twice is past its Paketmerkmal.
        assert_eq!(
            cav_findings(
                &p,
                "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'CCI+++ZB4'CAV+ZA1'CAV+ZA1'CAV+ZA2'UNT+7+1'"
            ),
            ["AHB-11111-00004-CAV-7111-PAKET-MAX"]
        );
    }

    /// A finding names its segment by position in the message, `UNH` = 1 —
    /// the CONTRL DE 0096 value — and not as a per-tag occurrence, which
    /// counts something else: the `CAV` below is the 4th segment and the 1st
    /// `CAV`.
    #[test]
    fn a_finding_carries_the_segment_position_from_unh() {
        let p = profile(
            r#"{"1P": ""}"#,
            r#"[{"code":"ZA1","operand":"X [1P0..1]"}]"#,
        );
        let issues = validate(
            &p,
            &message("UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'CCI+++ZB4'CAV+ZA2'UNT+5+1'"),
            Some(11111),
        );
        let cav = issues
            .iter()
            .find(|i| i.rule_id().is_some_and(|r| r.contains("-00004-CAV-")))
            .expect("the CAV code is refused");
        assert_eq!(cav.segment_position, Some(4), "{cav:?}");
        assert_eq!(cav.segment_occurrence, None, "{cav:?}");
    }

    #[test]
    fn a_paketvoraussetzung_that_leads_back_to_its_own_paket_is_refused() {
        let p = profile(
            r#"{"1P": "[2P0..1]", "2P": "[1P0..1]"}"#,
            r#"[{"code":"ZA1","operand":"X [1P1..1]"},{"code":"ZA2","operand":"X [2P0..1]"}]"#,
        );
        // The cycle leaves both Pakete undecided, which never rejects: the
        // code that is there stays admitted and the one that is not is not
        // demanded.
        assert_eq!(
            cav_findings(&p, ONE_CAV),
            ["AHB-11111-00004-CAV-7111-CONDITION-UNKNOWN"]
        );
    }

    #[test]
    fn representations() {
        assert_eq!(format_problem("an..35", "9900357000004", '.'), None);
        assert!(format_problem("an..3", "ABCD", '.').is_some());
        assert_eq!(format_problem("n11", "51238696781", '.'), None);
        assert!(format_problem("n11", "5123869678", '.').is_some());
        assert!(format_problem("n..6", "12a", '.').is_some());
        assert_eq!(format_problem("a1", "C", '.'), None);
        assert!(format_problem("a1", "1", '.').is_some());
    }
}
