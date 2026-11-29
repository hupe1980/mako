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
    ConditionKind, EvalError, Expr, ExprError, Paket, Parteirollen, Scope, Status, Truth,
    Voraussetzung,
};
use super::formatbedingung;
use super::model::{Anwendungsfall, Element, ElementRule, SegmentNode};
use super::structure::{InstanceId, Kind, NodeId, Resolution, Structure};

/// Rule id prefix of a Formatbedingung finding (`FMT-<pid>-<nr>-<tag>-<de>-<n>`).
///
/// A Formatbedingung finding is a `Warning`, never an `Error`: a receiver
/// decides whether it refuses the message. A sender does not send one — see
/// [`bars_sending`]. See [`super::formatbedingung`].
pub const FMT_PREFIX: &str = "FMT-";

/// Sending requires an applied AHB column and a message free of errors and format findings.
///
/// The Prüfschablone fixes „welche Formatdefinitionen für die Inhalte einzelner
/// Datenelemente gelten" (APERAK AHB 1.1 Kap. 2.1.2, S. 10), and a receiver
/// answers a violation with „Z35 Format nicht eingehalten" (Kap. 2.1.2.1,
/// S. 12). A validator that only warns leaves the receiver to decide; a sender
/// has no such choice to leave.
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
/// A Bedingung on the Marktrolle of the sender or receiver stays undecided;
/// [`validate_with_rollen`] decides it where the caller knows the role. A
/// number is read under `.`, the default service string advice's decimal mark.
#[must_use]
pub fn validate(
    profile: &Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
) -> Vec<ValidationIssue> {
    validate_with_rollen(profile, segments, pid, &Parteirollen::unbekannt(), '.')
}

/// [`validate`], with the Marktrollen of sender and receiver as far as the
/// caller knows them — what a Bedingung like „Wenn MP-ID in SG2 NAD+MS mit
/// Rolle MSB nicht vorhanden" is decided from — and with the decimal mark the
/// interchange's `UNA` declares, under which every numeric Formatbedingung
/// reads its value (Allgemeine Festlegungen 6.1d Kap. 2.18).
#[must_use]
pub fn validate_with_rollen(
    profile: &Profile,
    segments: &[Segment<'_>],
    pid: Option<u32>,
    rollen: &Parteirollen,
    decimal_mark: char,
) -> Vec<ValidationIssue> {
    let structure = &profile.structure;
    let res = structure.resolve(segments);
    let mut issues = Vec::new();
    let selected = select_anwendungsfall(profile, segments, pid);
    let af = match &selected {
        Selected::Some(af) => Some(*af),
        _ => None,
    };
    mig_checks(structure, &res, segments, af, &mut issues);
    match selected {
        Selected::Some(af) => {
            ahb_checks(profile, af, &res, segments, rollen, decimal_mark, &mut issues);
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
        Selected::None => match best_fit(profile, &res, segments, rollen, decimal_mark) {
            Some(af) => ahb_checks(profile, af, &res, segments, rollen, decimal_mark, &mut issues),
            None => issues.push(
                ValidationIssue::new(
                    ValidationSeverity::Warning,
                    "no Anwendungsfall could be selected: the message carries no Prüfidentifikator and its BGM matches no column — AHB rules were not applied",
                )
                .with_rule_id(AHB_SKIP_NO_PID),
            ),
        },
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
/// one with the fewest findings; the first on a tie.
fn best_fit<'p>(
    profile: &'p Profile,
    res: &Resolution,
    segments: &[Segment<'_>],
    rollen: &Parteirollen,
    decimal_mark: char,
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
            ahb_checks(profile, af, res, segments, rollen, decimal_mark, &mut found);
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
        element_checks(layout, seg, i, af, issues);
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
        Voraussetzung::Rolle { .. } => {}
    }
    v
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
            check_leaf(el, seg, ei, 0, nr, tag, index, true, listed(el), issues);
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
        && let Some(problem) = format_problem(format, value)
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
fn format_problem(format: &str, value: &str) -> Option<String> {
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
    if kind == "n"
        && !value
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | ',' | 'E' | 'e'))
    {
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

struct Ctx<'a, 'd> {
    structure: &'a Structure,
    res: &'a Resolution,
    segments: &'a [Segment<'d>],
    article_format: Option<super::article::PricatLineFormat>,
    conditions: &'a std::collections::BTreeMap<String, String>,
    /// The Paketvoraussetzung of every Paket the AHB's Paketübersicht lists,
    /// parsed once; `Err` for one the extraction cut in half.
    packages: std::collections::BTreeMap<&'a str, Result<Option<Expr>, ExprError>>,
    /// The Pakete currently being expanded, innermost last — a
    /// Paketvoraussetzung that leads back to its own Paket is refused instead
    /// of expanded forever.
    expanding: std::cell::RefCell<Vec<String>>,
    /// The Marktrollen of sender and receiver, as far as the caller knows.
    rollen: &'a Parteirollen,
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
        rollen: &'a Parteirollen,
        decimal_mark: char,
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
            structure,
            res,
            segments,
            article_format: super::article::PricatLineFormat::select(ahb, pid, segments),
            conditions: &ahb.conditions,
            packages,
            expanding: std::cell::RefCell::new(Vec::new()),
            rollen,
            decimal_mark,
        }
    }

    /// Evaluate `expr` for a row evaluated inside `instance`.
    fn eval(&self, expr: &Expr, instance: InstanceId) -> Result<Truth, EvalError> {
        expr.eval(&mut |id| self.truth(id, instance))
    }

    /// The truth of a status expression, or `Unknown` when it does not
    /// evaluate — an expression the Allgemeine Festlegungen do not admit is
    /// never a ground for rejection.
    fn truth_of(&self, status: &Status, instance: InstanceId) -> Truth {
        match status.expr.as_ref().map(|e| self.eval(e, instance)) {
            None => Truth::True,
            Some(Ok(t)) => t,
            Some(Err(_)) => Truth::Unknown,
        }
    }

    /// Whether the Paketvoraussetzung of `id` holds — the Paket is to be used
    /// at all (Kap. 6.9.1).
    fn paket_applies(&self, id: &str, instance: InstanceId) -> Truth {
        match self.paket_truth(id, instance) {
            Ok(t) => t,
            Err(_) => Truth::Unknown,
        }
    }

    /// Expand a Paket citation into its Paketvoraussetzung and evaluate that.
    fn paket_truth(&self, cited: &str, instance: InstanceId) -> Result<Truth, EvalError> {
        let Some(paket) = Paket::parse(cited) else {
            return Ok(Truth::Unknown);
        };
        let Some(entry) = self.packages.get(paket.id.as_str()) else {
            return Ok(Truth::Unknown);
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
        let out = self.eval(expr, instance);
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
    fn pro_segment_truth(&self, id: &str, instance: InstanceId) -> Truth {
        let Some(text) = self.conditions.get(id) else {
            return Truth::Neutral;
        };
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
        if found { Truth::True } else { Truth::Unknown }
    }

    fn assigned_msb_differs(
        &self,
        instance: InstanceId,
        path: &[super::conditions::SegmentPattern; 4],
    ) -> Truth {
        let [party, sequence, characteristic, value] = path;
        let Some(mp_id) = self
            .segments
            .iter()
            .find(|s| party.matches(s))
            .and_then(|s| s.component_str(1, 0))
            .filter(|id| !id.is_empty())
        else {
            return Truth::Unknown;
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
        within: std::ops::Range<usize>,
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
                        && contains_path(candidate.first..candidate.last)
                })
            }
            _ => contains_path(within),
        }
    }

    /// The value of Bedingung `id` for a row evaluated inside `instance`.
    ///
    /// Every segment pattern of a Voraussetzung is first anchored in the MIG
    /// ([`super::conditions::SegmentPattern::anchored`]).
    fn truth(&self, id: &str, instance: InstanceId) -> Result<Truth, EvalError> {
        match ConditionKind::of(id) {
            ConditionKind::Voraussetzung => {}
            ConditionKind::Paket => return self.paket_truth(id, instance),
            // A Wiederholbarkeit is normally not a Voraussetzung — it says how
            // often a place repeats, not whether it applies. The exception is
            // the „für jede X" family, where the count is *per occurrence of
            // another segment*: zero of those and the place is owed zero
            // times, so a `Muss [2284]` on a Vorgang with no `LOC+Z17` is
            // satisfied by absence. Treating it as unconditional rejected
            // every GPKE answer mako sends.
            ConditionKind::Wiederholbarkeit => return Ok(self.pro_segment_truth(id, instance)),
            _ => return Ok(Truth::Neutral),
        }
        let Some(text) = self.conditions.get(id) else {
            return Ok(Truth::Unknown);
        };
        // A numbered Bedingung that states a constraint rather than a
        // precondition („Innerhalb eines SG4 IDE müssen alle DE1131 … den
        // identischen Wert enthalten") does not gate the place.
        if !super::conditions::is_precondition(text) {
            return Ok(Truth::Neutral);
        }
        let Some(v) = Voraussetzung::parse(text).map(|v| anchored(v, &self.structure.layouts))
        else {
            return Ok(Truth::Unknown);
        };
        let range = |scope: &Scope| -> std::ops::Range<usize> {
            match scope {
                Scope::Message => 0..self.segments.len(),
                Scope::Group(g) => match self.res.enclosing(self.structure, instance, g) {
                    Some(i) => self.res.instances[i].first..self.res.instances[i].last,
                    None => 0..self.segments.len(),
                },
            }
        };
        Ok(match v {
            Voraussetzung::AssignedMsbDiffers { path } => {
                self.assigned_msb_differs(instance, &path)
            }
            Voraussetzung::Present {
                scope,
                patterns,
                alternatives,
                negate,
            } => {
                let found = self.contains_patterns(
                    instance,
                    &scope,
                    &patterns,
                    alternatives,
                    range(&scope),
                );
                Truth::from(found != negate)
            }
            Voraussetzung::ElementShape {
                scope,
                pattern,
                de,
                shape,
                negate,
            } => Truth::from(self.carries_shape(range(&scope), &pattern, &de, &shape) != negate),
            Voraussetzung::Count {
                scope,
                pattern,
                more_than,
            } => {
                let n = self.segments[range(&scope)]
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
                let within = range(&scope);
                // A role-qualified group leader selects the party before its country is tested.
                // PARTIN AHB 1.0f, ch. 3, pp. 4–5 (packages 2P and 3P).
                if let Scope::Group(group) = &scope
                    && let Some(id) = self.res.enclosing(self.structure, instance, group)
                    && let Some(leader) = self.segments.get(self.res.instances[id].first)
                    && leader.tag == pattern.tag
                    && !pattern.matches(leader)
                {
                    Truth::False
                } else {
                    Truth::from(
                        self.carries_value(within, &pattern, &de, &values, suffix) != negate,
                    )
                }
            }
            Voraussetzung::Rolle {
                partei,
                rollen,
                negate,
            } => match self.rollen.von(partei) {
                Some(rolle) => Truth::from(rollen.contains(&rolle) != negate),
                None => Truth::Unknown,
            },
        })
    }

    fn requirement(&self, statuses: &[String], instance: InstanceId) -> Requirement {
        let mut required = false;
        let mut permitted = false;
        let mut decided = false;
        for text in statuses {
            let Some(status) = Status::parse(text) else {
                // An unreadable status: never a ground for rejection.
                permitted = true;
                continue;
            };
            if !status.kind.is_receiver_checkable() {
                permitted = true;
                continue;
            }
            match self.truth_of(&status, instance) {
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

#[expect(
    clippy::too_many_lines,
    reason = "one linear procedure; splitting it would scatter its steps across helpers used once"
)]
fn ahb_checks(
    profile: &Profile,
    af: &Anwendungsfall,
    res: &Resolution,
    segments: &[Segment<'_>],
    rollen: &Parteirollen,
    decimal_mark: char,
    issues: &mut Vec<ValidationIssue>,
) {
    let structure = &profile.structure;
    let ctx = Ctx::new(
        structure,
        res,
        segments,
        &profile.ahb,
        af.pid,
        rollen,
        decimal_mark,
    );
    let pid = column_key(profile, af);
    let tag_issue = |issue: ValidationIssue| issue.with_context_entry("pid", pid.clone());

    let mut repetitions = std::collections::HashMap::new();
    for (inst_id, inst) in res.instances.iter().enumerate() {
        let ordinal = repetitions.entry(inst.node).or_insert(0usize);
        let repetition = *ordinal;
        *ordinal += 1;
        let at_parent = |issue: ValidationIssue| {
            if repetition == 0 {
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
                        Some(statuses) => match ctx.requirement(statuses, inst_id) {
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
                        },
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
                    match ctx.requirement(statuses, inst_id) {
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
            &ctx, af, &pid, layout, seg, i, a.instance, &positions, issues,
        );
    }

    paket_checks(&ctx, af, &pid, issues);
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
        for rule in af.element_rules(&layout.nr) {
            let Some((ei, ci, el)) = layout.locate(&rule.de, rule.occurrence) else {
                continue;
            };
            for op in &rule.operands {
                let (Some(code), Some(status)) = (&op.code, Status::parse(&op.operand)) else {
                    continue;
                };
                let Some(expr) = &status.expr else { continue };
                let truth = ctx.truth_of(&status, instance);
                let count = here
                    .iter()
                    .filter(|&&i| ctx.segments[i].component_str(ei, ci) == Some(code.as_str()))
                    .count();
                for paket in expr.pakete() {
                    if ctx.paket_applies(&paket.id, instance) != Truth::True {
                        continue;
                    }
                    let at = |issue: ValidationIssue| {
                        issue
                            .with_context_entry("pid", pid.to_owned())
                            .with_context_entry("nr", layout.nr.clone())
                            .with_context_entry("de", el.id.clone())
                            .with_segment(layout.tag.clone())
                            .with_element_index(ei)
                            .with_component_index(ci)
                    };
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
                    if count < paket.min
                        && status.kind.is_receiver_checkable()
                        && matches!(truth, Truth::True | Truth::Neutral)
                    {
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
}

/// The group instance a Paketmerkmal counts over: the one holding every
/// repetition of the place.
///
/// A place that repeats itself is counted inside its own group instance (the
/// `SG10 COM` of Kap. 6.9.3). A place the MIG allows once per group instance
/// repeats with the group, so it is counted one level further out — as far
/// out as the first level that repeats at all.
fn paket_scope(ctx: &Ctx<'_, '_>, assigned: super::structure::Assigned) -> InstanceId {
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
        ruled.insert((ei, ci));
        let value = seg.component_str(ei, ci).unwrap_or("");
        let (required, mut admitted, mut coded) =
            match (tag.as_str(), rule.de.as_str(), ctx.article_format) {
                ("LIN", "7140", Some(_)) => (true, Vec::new(), false),
                ("LIN", "7143", Some(format)) => (true, vec![format.qualifier().into()], true),
                _ => operands(ctx, rule, instance),
            };
        // An operand on the element rather than on its codes (`X` beside
        // `UNH` DE 0065) admits what the MIG's code list admits.
        if !coded && el.is_closed_code_list() {
            coded = true;
            admitted = el.codes.iter().map(|c| c.code.clone()).collect();
        }
        let at = |issue: ValidationIssue| {
            issue
                .with_context_entry("pid", pid.to_owned())
                .with_context_entry("nr", nr.to_owned())
                // The MIG's name for the segment — the obligatory Ortsangabe of
                // an AHB-Fehler (APERAK AHB 1.1 Kap. 2.1.2.1).
                .with_context_entry("segment_name", layout.name.clone())
                .with_context_entry("de", el.id.clone())
                .with_segment(tag.clone())
                .with_segment_position(index + 1)
                .with_element_index(ei)
                .with_component_index(ci)
        };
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
        let ordinal = positions.current(tag, &rule.de);
        for (cond, why) in format_violations(ctx, rule, instance, value, ordinal, seg) {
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
    // A data element the column does not list is not to be used.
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
) -> (bool, Vec<String>, bool) {
    let mut required = false;
    let mut admitted: Vec<String> = Vec::new();
    let mut coded = false;
    for op in &rule.operands {
        let Some(status) = Status::parse(&op.operand) else {
            // Unreadable: admit, never require.
            if let Some(c) = &op.code {
                coded = true;
                admitted.push(c.clone());
            }
            continue;
        };
        let truth = ctx.truth_of(&status, instance);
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
        match &op.code {
            Some(c) => {
                coded = true;
                if this_admitted {
                    admitted.push(c.clone());
                }
                if this_required {
                    required = true;
                }
            }
            None => {
                if this_required {
                    required = true;
                }
            }
        }
    }
    (required, admitted, coded)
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
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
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
        if !status.kind.is_receiver_checkable() || ctx.truth_of(&status, instance) == Truth::False {
            continue;
        }
        // A coded operand speaks for its own code: `X [950]` beside `Z16` is
        // about a `Z16` place and not about the one carrying `Z17`.
        if op.code.as_deref().is_some_and(|c| c != value) {
            continue;
        }
        if let Some(format) = ctx.article_format
            && seg.tag == "LIN"
            && rule.de == "7140"
            && expr.cited().contains(&"941")
        {
            out.extend(format.violation(value));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-segment-group profile: `SG10 CCI`/`CAV`, whose `CAV` DE 7111
    /// takes the codes `ZA1`, `ZA2` and `ZA3` under the Pakete `packages`
    /// defines.
    fn profile(packages: &str, operands: &str) -> Profile {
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

    fn message(edi: &str) -> Vec<edifact::OwnedSegment> {
        edifact::from_bytes(edi.as_bytes())
            .map(|s| s.map(edifact::Segment::into_owned))
            .collect::<Result<Vec<_>, _>>()
            .expect("the test message parses")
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
        assert!(cav_findings(&p, ONE_CAV).is_empty());
    }

    #[test]
    fn representations() {
        assert_eq!(format_problem("an..35", "9900357000004"), None);
        assert!(format_problem("an..3", "ABCD").is_some());
        assert_eq!(format_problem("n11", "51238696781"), None);
        assert!(format_problem("n11", "5123869678").is_some());
        assert!(format_problem("n..6", "12a").is_some());
        assert_eq!(format_problem("a1", "C"), None);
        assert!(format_problem("a1", "1").is_some());
    }
}
