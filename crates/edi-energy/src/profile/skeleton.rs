//! A minimal message that satisfies a Prüfschablone.
//!
//! [`Profile::skeleton`] walks the Nachrichtenstruktur and emits every place
//! the Anwendungsfall marks `Muss` without a Voraussetzung, filling each
//! data element the column lists with its first admitted code or a synthetic
//! value of the right shape. The result validates against the same profile —
//! which is what makes it a witness of the extraction and the validator, a
//! starting point for a real message, and the output of the `07_resolve --skeleton` example.

use std::collections::{HashMap, HashSet};

use edifact::{Element as WireElement, OwnedSegment, Segment};

use super::Profile;
use super::conditions::{Expr, Status, Truth};
use super::formatbedingung;
use super::model::{Anwendungsfall, Element, ElementRule, SegmentNode};
use super::structure::{Kind, NodeId};

/// The identities a skeleton is addressed with.
#[derive(Debug, Clone)]
pub struct SkeletonParties {
    /// `NAD+MS` / `UNB` sender MP-ID.
    pub sender: String,
    /// `NAD+MR` / `UNB` receiver MP-ID.
    pub receiver: String,
}

/// A data element [`Profile::completion`] filled with a value the profile
/// does not fix: a synthetic value, or one code chosen among several.
///
/// A skeleton may say anything of the right shape. A message a sender means
/// to transmit may not — a Rechnungsnummer or a Firmenname the generator made
/// up is a false statement to the counterparty, and so is `ABR` picked for a
/// Rechnungstyp the business case never stated. The completion reports each
/// so the sender can refuse instead of sending it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unstated {
    /// The MIG place.
    pub nr: String,
    /// Its tag.
    pub tag: String,
    /// The data element.
    pub de: String,
}

/// What [`Profile::completion`] made of a seed.
#[derive(Debug, Clone)]
pub struct Completion {
    /// The completed message, `UNH` … `UNT`.
    pub segments: Vec<OwnedSegment>,
    /// The data elements filled with something the profile does not fix, in
    /// message order, each once.
    pub unstated: Vec<Unstated>,
}

impl Default for SkeletonParties {
    fn default() -> Self {
        Self {
            // The GS1 agency is admitted on both Gas and Strom columns.
            sender: "4078901000029".into(),
            receiver: "4012345000023".into(),
        }
    }
}

impl Profile {
    /// The minimal message of Anwendungsfall `pid` (or, for a message type
    /// published without Prüfidentifikatoren, of the `index`-th column):
    /// `UNH` … `UNT`, envelope excluded.
    #[must_use]
    pub fn skeleton(&self, af: &Anwendungsfall, parties: &SkeletonParties) -> Vec<OwnedSegment> {
        // A `Muss [n]` whose Voraussetzung the skeleton itself satisfies (a
        // `LOC+Z16` once `STS+7++xxx+ZW4` is there) only shows once the
        // message exists, so generation runs to a fixpoint over what the
        // validator reports: places and data elements it finds missing are
        // forced in; of the places it finds not permitted, one per round is
        // dropped — the last, so of two places that exclude each other
        // (`Marktlokation` / `Messlokation`) the first in MIG order stays.
        self.generate(None, af, parties).segments
    }

    /// `seed`, completed to the column of `af`: every segment of `seed` that
    /// fits a place of the Nachrichtenstruktur is kept where it sits, with its
    /// values, and the places and data elements the column requires and
    /// `seed` lacks are filled the way [`Profile::skeleton`] fills them.
    ///
    /// Completion only adds. What `seed` states stays — a place or value the
    /// column does not permit is the sender's to have chosen, and validation
    /// keeps reporting it — and a segment of `seed` that fits no place is the
    /// one thing left out, since nothing says where it belongs.
    ///
    /// This is the sender-side counterpart of validation: a builder states
    /// what the business case knows, and `complete` states the rest of the
    /// Prüfschablone.
    #[must_use]
    pub fn complete(
        &self,
        seed: &[OwnedSegment],
        af: &Anwendungsfall,
        parties: &SkeletonParties,
    ) -> Vec<OwnedSegment> {
        self.generate(Some(seed), af, parties).segments
    }

    /// [`Profile::complete`], with the data elements it had to fill with
    /// something the profile does not fix.
    ///
    /// A code the column — or, where the column is silent, the MIG — admits
    /// alone is the profile's statement and is not reported (`CUX+2:EUR:4`,
    /// `DTM` DE 2379 `303`). A synthetic value, or one code taken among
    /// several, is a statement nobody made, and is reported as [`Unstated`].
    /// A sender completes with this and refuses while `unstated` is not empty.
    #[must_use]
    pub fn completion(
        &self,
        seed: &[OwnedSegment],
        af: &Anwendungsfall,
        parties: &SkeletonParties,
    ) -> Completion {
        self.generate(Some(seed), af, parties)
    }

    fn generate(
        &self,
        seed: Option<&[OwnedSegment]>,
        af: &Anwendungsfall,
        parties: &SkeletonParties,
    ) -> Completion {
        let resolution = seed.map(|segments| self.structure.resolve(segments));
        let seed = seed
            .zip(resolution.as_ref())
            .map(|(segments, res)| Seed { segments, res });
        let mut fix = Fixpoint::default();
        let mut out = Vec::new();
        let mut unstated = Vec::new();
        for _ in 0..24 {
            out.clear();
            let mut generator = Generator {
                profile: self,
                af,
                parties,
                positions: formatbedingung::MessagePositions::new(&self.ahb),
                fix: &fix,
                repetitions: HashMap::new(),
                seed,
                out: &mut out,
                unstated: std::cell::RefCell::new(Vec::new()),
            };
            generator.walk(&self.structure.root, seed.map(|_| 0), 0, 0);
            unstated = generator.unstated.into_inner();
            let count = out.len();
            if let Some(unt) = out.iter_mut().find(|s| s.tag == "UNT")
                && let Some(e) = unt.elements.get_mut(0)
            {
                *e = WireElement::of(&[count.to_string()]).into_owned();
            }
            let pid = af.pid.and_then(|p| crate::Pruefidentifikator::new(p).ok());
            let issues = self.validate(&out, pid);
            if !fix.learn(&issues) {
                break;
            }
        }
        let mut reported = HashSet::new();
        unstated.retain(|u: &Unstated| reported.insert((u.nr.clone(), u.de.clone())));
        Completion {
            segments: out,
            unstated,
        }
    }

    /// [`Profile::skeleton`] as a complete interchange — `UNB` … `UNZ` with
    /// `parties` in the envelope — ready for [`crate::parse`].
    ///
    /// # Errors
    ///
    /// When the segments cannot be written (a separator-hostile value the
    /// writer cannot escape).
    pub fn skeleton_interchange(
        &self,
        af: &Anwendungsfall,
        parties: &SkeletonParties,
    ) -> Result<Vec<u8>, crate::Error> {
        let message =
            edifact::segments_to_bytes(&self.skeleton(af, parties)).map_err(crate::Error::Parse)?;
        crate::builders::InterchangeBuilder::new(&parties.sender, &parties.receiver, "1")
            .transmission("261001", "0700")
            .message(message)
            .build()
    }
}

/// What earlier rounds of generation learnt from the validator.
#[derive(Default)]
struct Fixpoint {
    /// Places to emit, keyed by segment number and parent occurrence.
    segments: HashSet<(String, usize)>,
    /// Places to omit in a specific parent occurrence.
    dropped: HashSet<(String, usize)>,
    /// Data elements (`Nr`, DE) to fill.
    elements: HashSet<(String, String)>,
    /// Data elements (`Nr`, DE) to leave empty.
    dropped_elements: HashSet<(String, String)>,
    /// How many admitted codes to skip for a data element (`Nr`, DE) whose
    /// earlier choices the validator refused.
    skipped_codes: HashMap<(String, String), usize>,
    /// Places whose drop was already taken back once.
    ///
    /// Dropping is a guess at which side of a mutual exclusion to keep, and
    /// the guess can be wrong: UTILMD 55641 offers the `PIA+5` product data
    /// with its three `SG10`s **or** the `CCI+11` details, and dropping from
    /// the end takes out the `CCI+11` last — at which point the four places
    /// dropped before it become `Muss` again. Without a way back they stay
    /// out and the skeleton is missing four places its own column demands.
    /// One reversal each is enough to settle it, and bounding it at one is
    /// what stops the two sides trading places for ever.
    undropped: HashSet<(String, usize)>,
}

impl Fixpoint {
    /// Take in a round's findings; `false` once nothing new was learnt.
    fn learn(&mut self, issues: &[edifact::ValidationIssue]) -> bool {
        let mut changed = false;
        let mut drop_segment = None;
        // Fill a missing segment in an existing group before creating a sibling
        // group. A list-head STS and an IDE+24 member can each exclude the other.
        let mut missing_groups = Vec::new();
        for issue in issues {
            let Some(rule) = issue
                .rule_id()
                .filter(|r| r.starts_with("AHB-") || r.starts_with("MIG-"))
            else {
                continue;
            };
            let Some(nr) = issue.context_get("nr") else {
                continue;
            };
            let de = issue.context_get("de");
            let repetition = issue
                .context_get("parent_repetition")
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            let place = (nr.to_owned(), repetition);
            if rule.ends_with("-MISSING")
                || (rule.starts_with("MIG-") && rule.ends_with("-REQUIRED"))
            {
                match de {
                    Some(de) => changed |= self.elements.insert((nr.to_owned(), de.to_owned())),
                    None if issue.segment_tag().is_none() && !self.dropped.contains(&place) => {
                        missing_groups.push(place);
                    }
                    None if !self.dropped.contains(&place) => {
                        changed |= self.segments.insert(place);
                    }
                    // Dropped, and the column asks for it again: the exclusion
                    // resolved the other way, so take the drop back — once.
                    None if self.undropped.insert(place.clone()) => {
                        self.dropped.remove(&place);
                        self.segments.insert(place);
                        changed = true;
                    }
                    None => {}
                }
            } else if rule.starts_with("MIG-") {
                // The MIG's other findings say nothing about what to emit.
            } else if rule.ends_with("-NOT-PERMITTED") {
                match de {
                    Some(de) => {
                        changed |= self.dropped_elements.insert((nr.to_owned(), de.to_owned()));
                    }
                    None => drop_segment = Some(place),
                }
            } else if rule.ends_with("-CODE")
                && let Some(de) = de
            {
                *self
                    .skipped_codes
                    .entry((nr.to_owned(), de.to_owned()))
                    .or_default() += 1;
                changed = true;
            }
        }
        if let Some(nr) = drop_segment {
            self.segments.remove(&nr);
            changed |= self.dropped.insert(nr);
        }
        if !changed {
            for group in missing_groups {
                changed |= self.segments.insert(group);
            }
        }
        changed
    }
}

/// How many occurrences a MIG maximum leaves; `0` is „no maximum“.
fn room_for(max: u32) -> usize {
    if max == 0 { usize::MAX } else { max as usize }
}

/// A Qualifier/Code a Paketmerkmal asks for, and where it goes.
struct Pin {
    de: String,
    occurrence: u8,
    code: String,
}

/// The caller's segments, resolved against the structure.
#[derive(Clone, Copy)]
struct Seed<'a> {
    segments: &'a [OwnedSegment],
    res: &'a super::structure::Resolution,
}

struct Generator<'a> {
    positions: formatbedingung::MessagePositions,
    profile: &'a Profile,
    af: &'a Anwendungsfall,
    parties: &'a SkeletonParties,
    /// What the previous rounds learnt from the validator.
    fix: &'a Fixpoint,
    repetitions: HashMap<NodeId, usize>,
    /// The message being completed, if any.
    seed: Option<Seed<'a>>,
    out: &'a mut Vec<OwnedSegment>,
    /// What this round filled without the profile fixing it.
    unstated: std::cell::RefCell<Vec<Unstated>>,
}

impl Generator<'_> {
    /// The `303` sample: 01.10.2026 as the UTC instant its day begins —
    /// 00:00 MESZ (`202609302200+00`) in Strom, the Gastag's 06:00 MESZ
    /// (`202610010400+00`) in Gas. A UTILMD Gas release (`G…`) is Gas; every
    /// other profile is Strom or Sparte-neutral, where the Strom day start is
    /// one.
    fn tagesbeginn_303(&self) -> &'static str {
        if self.profile.release().as_str().starts_with('G') {
            "202610010400+00"
        } else {
            "202609302200+00"
        }
    }

    /// Emit the children of a group instance, in MIG order: the seed's
    /// segments where it has them (`instance` is the seed's instance of the
    /// group), the column's required ones where it has none.
    ///
    /// `round` selects, for a place whose Paketmerkmale ask for more
    /// Qualifier/Codes than one occurrence of it holds, which of them this
    /// repetition of the enclosing group carries.
    fn walk(
        &mut self,
        children: &[NodeId],
        instance: Option<usize>,
        round: usize,
        parent_repetition: usize,
    ) {
        let s = &self.profile.structure;
        for &child in children {
            let node = &s.nodes[child];
            match &node.kind {
                Kind::Segment { nr, .. } => {
                    let layout = s.layout(child).expect("segment node has a layout");
                    let seeded = self.seed_segments(instance, child);
                    if seeded.is_empty() {
                        let place = (nr.clone(), parent_repetition);
                        if !self.fix.dropped.contains(&place)
                            && (self.fix.segments.contains(&place)
                                || self.required(self.af.segment_status(nr)))
                        {
                            // A Paketmerkmal `n..m` with `n ≥ 1` asks for its
                            // Qualifier/Code, so the place is repeated once
                            // per such code — within the MIG's maximum.
                            let pins = self.paket_pins(layout);
                            let room = room_for(node.max);
                            if pins.is_empty() {
                                self.emit(layout, None, None);
                            } else {
                                let from = round.saturating_mul(room).min(pins.len());
                                for pin in pins[from..].iter().take(room) {
                                    self.emit(layout, Some(pin), None);
                                }
                            }
                        }
                    } else {
                        for i in seeded {
                            self.emit(layout, None, Some(i));
                        }
                    }
                }
                Kind::Group { group } => {
                    let Some(trigger) = s.trigger(child) else {
                        continue;
                    };
                    let Some(trigger_nr) = s.nr(trigger) else {
                        continue;
                    };
                    let seeded = self.seed_instances(instance, child);
                    let statuses = self
                        .af
                        .group_status(group, trigger_nr)
                        .or_else(|| self.af.segment_status(trigger_nr));
                    let occurrences = statuses
                        .and_then(|s| self.profile.ahb.group_cardinality(s))
                        .unwrap_or(1);
                    if seeded.is_empty() {
                        let place = (trigger_nr.to_owned(), parent_repetition);
                        if !self.fix.dropped.contains(&place)
                            && (self.fix.segments.contains(&place) || self.required(statuses))
                        {
                            let rounds = self
                                .paket_rounds(child)
                                .max(occurrences)
                                .min(room_for(node.max));
                            if rounds > 1 {
                                for r in 0..rounds {
                                    self.walk_group(child, None, r);
                                }
                            } else {
                                // A group that repeats no further passes the
                                // round of the group above it down.
                                self.walk_group(child, None, round);
                            }
                        }
                    } else {
                        let provided = seeded.len();
                        for inst in seeded {
                            self.walk_group(child, Some(inst), 0);
                        }
                        for r in provided..occurrences {
                            self.walk_group(child, None, r);
                        }
                    }
                }
            }
        }
    }

    fn walk_group(&mut self, node: NodeId, instance: Option<usize>, round: usize) {
        let next = self.repetitions.entry(node).or_default();
        let repetition = *next;
        *next += 1;
        self.walk(
            &self.profile.structure.nodes[node].children,
            instance,
            round,
            repetition,
        );
    }

    fn emit(&mut self, layout: &SegmentNode, pin: Option<&Pin>, seed_index: Option<usize>) {
        self.positions.advance(&layout.tag);
        let seg = match seed_index {
            Some(i) => self.seeded_segment(i, layout),
            None => self.segment(layout, pin),
        };
        self.out.push(seg);
    }

    /// The seed's segments assigned to `node` directly under `instance`.
    fn seed_segments(&self, instance: Option<usize>, node: NodeId) -> Vec<usize> {
        let (Some(seed), Some(instance)) = (self.seed, instance) else {
            return Vec::new();
        };
        seed.res.instances[instance]
            .segments
            .iter()
            .copied()
            .filter(|&i| seed.res.assigned[i].is_some_and(|a| a.node == node))
            .collect()
    }

    /// The seed's instances of group `node` nested in `instance`.
    fn seed_instances(&self, instance: Option<usize>, node: NodeId) -> Vec<usize> {
        let (Some(seed), Some(instance)) = (self.seed, instance) else {
            return Vec::new();
        };
        seed.res.instances[instance]
            .children
            .iter()
            .copied()
            .filter(|&c| seed.res.instances[c].node == Some(node))
            .collect()
    }

    /// The seed's segment `index`, with the data elements the validator found
    /// missing filled in; what the seed states is kept.
    fn seeded_segment(&self, index: usize, layout: &SegmentNode) -> OwnedSegment {
        let seed = self.seed.expect("a seeded segment has a seed");
        let src = &seed.segments[index];
        if !self.fix.elements.iter().any(|(nr, _)| *nr == layout.nr) {
            return src.clone();
        }
        let mut values: Vec<Vec<String>> = src
            .elements
            .iter()
            .map(|e| e.components().map(ToString::to_string).collect())
            .collect();
        let rules: Vec<&ElementRule> = self.af.element_rules(&layout.nr).collect();
        for (ei, el) in layout.elements.iter().enumerate() {
            let comps: Vec<&Element> = if el.components.is_empty() {
                vec![el]
            } else {
                el.components.iter().collect()
            };
            for (ci, comp) in comps.iter().enumerate() {
                let key = (layout.nr.clone(), comp.id.clone());
                let present = values
                    .get(ei)
                    .and_then(|c| c.get(ci))
                    .is_some_and(|v| !v.is_empty());
                if self.fix.elements.contains(&key) && !present {
                    let occurrence = occurrence_of(layout, comp.id.as_str(), ei, ci);
                    let rule = rules
                        .iter()
                        .find(|r| r.de == comp.id && r.occurrence == occurrence)
                        .copied();
                    while values.len() <= ei {
                        values.push(Vec::new());
                    }
                    while values[ei].len() <= ci {
                        values[ei].push(String::new());
                    }
                    let skip = self.fix.skipped_codes.get(&key).copied().unwrap_or(0);
                    let current = values[ei].clone();
                    values[ei][ci] = self.forced(layout, comp, rule, skip, &values, &current);
                }
            }
        }
        for comps in &mut values {
            while comps.last().is_some_and(String::is_empty) {
                comps.pop();
            }
        }
        while values.last().is_some_and(Vec::is_empty) {
            values.pop();
        }
        let elements: Vec<WireElement<'static>> = values
            .iter()
            .map(|comps| {
                if comps.is_empty() {
                    WireElement::of::<&str>(&[]).into_owned()
                } else {
                    WireElement::of(comps).into_owned()
                }
            })
            .collect();
        Segment::new(layout.tag.clone(), elements)
    }

    /// Note that `el` of `layout` was filled with something the profile does
    /// not fix.
    fn unstated(&self, layout: &SegmentNode, el: &Element) {
        self.unstated.borrow_mut().push(Unstated {
            nr: layout.nr.clone(),
            tag: layout.tag.clone(),
            de: el.id.clone(),
        });
    }

    /// `codes[skip]`, noting a choice the profile did not make: more than one
    /// candidate, or a first one the validator already refused.
    fn choose(
        &self,
        layout: &SegmentNode,
        el: &Element,
        codes: &[String],
        skip: usize,
    ) -> Option<String> {
        if codes.len() > 1 || (skip > 0 && !codes.is_empty()) {
            self.unstated(layout, el);
        }
        nth_code(codes, skip)
    }

    /// `Muss` without a Voraussetzung — the receiver-independent part of the
    /// column.
    fn required(&self, statuses: Option<&[String]>) -> bool {
        let Some(statuses) = statuses else {
            return false;
        };
        statuses.iter().any(|t| {
            Status::parse(t).is_some_and(|st| {
                st.kind.is_receiver_checkable()
                    && unconditioned(&self.profile.ahb, st.expr.as_ref())
            })
        })
    }

    /// How many instances of `group` its places need to carry every
    /// Qualifier/Code their Paketmerkmale ask for — the codes a nested place
    /// cannot fit in its own repetitions are carried by repeating the group
    /// around it.
    fn paket_rounds(&self, group: NodeId) -> usize {
        let s = &self.profile.structure;
        s.nodes[group]
            .children
            .iter()
            .map(|&child| {
                let room = room_for(s.nodes[child].max);
                match s.layout(child) {
                    Some(layout) => self.paket_pins(layout).len().div_ceil(room),
                    None => self.paket_rounds(child).div_ceil(room),
                }
            })
            .max()
            .unwrap_or(1)
            .max(1)
    }

    /// The Qualifier/Codes of `layout` a Paket asks for, in AHB order.
    ///
    /// Allgemeine Festlegungen 6.1d Kap. 6.9.2: a code marked `X [kPn..m]`
    /// with `n ≥ 1` „muss im Paket k … angegeben werden“. Only a Paket the
    /// skeleton knows applies — one whose Paketvoraussetzung is empty
    /// (Kap. 6.9.1) — is filled in.
    fn paket_pins(&self, layout: &SegmentNode) -> Vec<Pin> {
        let mut pins = Vec::new();
        for rule in self.af.element_rules(&layout.nr) {
            for op in &rule.operands {
                let (Some(code), Some(status)) = (&op.code, Status::parse(&op.operand)) else {
                    continue;
                };
                let Some(expr) = &status.expr else { continue };
                if !status.kind.is_receiver_checkable()
                    || !unconditioned(&self.profile.ahb, Some(expr))
                    || !expr.pakete().iter().any(|p| p.min >= 1)
                {
                    continue;
                }
                pins.push(Pin {
                    de: rule.de.clone(),
                    occurrence: rule.occurrence,
                    code: code.clone(),
                });
            }
        }
        pins
    }

    /// Whether the segment as generated so far carries `code` at the element
    /// `de` names, at `occurrence`.
    fn carries(
        layout: &SegmentNode,
        chosen: &[Vec<String>],
        de: &str,
        occurrence: u8,
        code: &str,
    ) -> bool {
        for (ei, el) in layout.elements.iter().enumerate() {
            let comps: Vec<&Element> = if el.components.is_empty() {
                vec![el]
            } else {
                el.components.iter().collect()
            };
            for (ci, comp) in comps.iter().enumerate() {
                if comp.id == de && occurrence_of(layout, comp.id.as_str(), ei, ci) == occurrence {
                    return chosen
                        .get(ei)
                        .and_then(|v| v.get(ci))
                        .is_some_and(|v| v == code);
                }
            }
        }
        false
    }

    /// Values a chosen code's own operand demands of a **sibling element of the
    /// same segment** — „Wenn in diesem STS DE1131 = `E_0528`".
    ///
    /// A code permitted only under such a condition contradicts itself when the
    /// element it names is absent: the skeleton would state `STS+…+Z43` while
    /// the AHB admits `Z43` only beside `DE1131 = E_0528`, and validation
    /// rightly refuses it. The generator omits conditional coded elements by
    /// design — they are not the receiver-independent part of the column — so
    /// the demand has to pull the ones a chosen code needs back in.
    ///
    /// The first same-segment demand of the operand is taken. The expressions
    /// are disjunctions over which EBD the Vorgang carries („`[119] ⊻ ([120] ∧
    /// …)`"), so satisfying one disjunct is enough, and any of them yields a
    /// message the column admits.
    fn sibling_demands(
        &self,
        layout: &SegmentNode,
        chosen: &[Vec<String>],
    ) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for rule in self.af.element_rules(&layout.nr) {
            for op in &rule.operands {
                let (Some(code), Some(status)) = (&op.code, Status::parse(&op.operand)) else {
                    continue;
                };
                // The code has to stand at *its own* element: a three-letter
                // code is not rare enough for „somewhere in this segment".
                if !status.kind.is_receiver_checkable()
                    || !Self::carries(layout, chosen, &rule.de, rule.occurrence, code)
                {
                    continue;
                }
                let Some(expr) = &status.expr else { continue };
                for id in expr.cited() {
                    let Some(text) = self.profile.ahb.conditions.get(id) else {
                        continue;
                    };
                    let Some(super::conditions::Voraussetzung::ElementValue {
                        pattern,
                        de,
                        values,
                        negate: false,
                        ..
                    }) = super::conditions::Voraussetzung::parse(text)
                    else {
                        continue;
                    };
                    if pattern.tag != layout.tag
                        || de == rule.de
                        || !pattern
                            .anchored(&self.profile.structure.layouts)
                            .matches_components(|ei, ci| {
                                chosen.get(ei)?.get(ci).map(String::as_str)
                            })
                    {
                        continue;
                    }
                    let Some(value) = values.first() else {
                        continue;
                    };
                    if !out.iter().any(|(d, _)| *d == de) {
                        out.push((de, value.clone()));
                    }
                    break;
                }
            }
        }
        out
    }

    fn segment(&self, layout: &SegmentNode, pin: Option<&Pin>) -> OwnedSegment {
        let rules: Vec<&ElementRule> = self.af.element_rules(&layout.nr).collect();
        // The code chosen for each element, needed by dependent elements
        // (`DTM` DE 2380 follows DE 2379; `LOC` DE 3225 follows DE 3227).
        let mut chosen: Vec<Vec<String>> = Vec::new();
        for (ei, el) in layout.elements.iter().enumerate() {
            let comps: Vec<&Element> = if el.components.is_empty() {
                vec![el]
            } else {
                el.components.iter().collect()
            };
            let composite_used =
                el.components.is_empty() || matches!(el.status.as_str(), "M" | "R");
            let mut values: Vec<String> = Vec::new();
            for (ci, comp) in comps.iter().enumerate() {
                let occurrence = occurrence_of(layout, comp.id.as_str(), ei, ci);
                let rule = rules
                    .iter()
                    .find(|r| r.de == comp.id && r.occurrence == occurrence)
                    .copied();
                let key = (layout.nr.clone(), comp.id.clone());
                let skip = self.fix.skipped_codes.get(&key).copied().unwrap_or(0);
                let value = if pin.is_some_and(|p| p.de == comp.id && p.occurrence == occurrence) {
                    pin.map(|p| p.code.clone())
                } else if self.fix.dropped_elements.contains(&key) {
                    None
                } else if self.fix.elements.contains(&key)
                    // The fixpoint is keyed by place and data element, and a
                    // composite may repeat one: `NAD` C059 carries DE 3042
                    // four times. Forcing the key would fill all four, three
                    // of which the column does not list — the next round
                    // reports them not permitted, the round after drops the
                    // element again, and the one the column *does* ask for is
                    // never emitted. Only an occurrence the column lists is
                    // forced; where it lists none, the MIG is what asked and
                    // every occurrence stands.
                    && (rule.is_some() || !rules.iter().any(|r| r.de == comp.id))
                {
                    Some(self.forced(layout, comp, rule, skip, &chosen, &values))
                } else {
                    self.value(layout, comp, rule, composite_used, skip, &chosen, &values)
                };
                values.push(value.unwrap_or_default());
            }
            // A composite the column brings into use carries what the MIG
            // requires of it (`PIA` C212: DE 7143 beside the DE 1131 code).
            if !composite_used && values.iter().any(|v| !v.is_empty()) {
                for (ci, comp) in comps.iter().enumerate() {
                    let key = (layout.nr.clone(), comp.id.clone());
                    if values[ci].is_empty()
                        && matches!(comp.status.as_str(), "M" | "R")
                        && !self.fix.dropped_elements.contains(&key)
                    {
                        let occurrence = occurrence_of(layout, comp.id.as_str(), ei, ci);
                        let rule = rules
                            .iter()
                            .find(|r| r.de == comp.id && r.occurrence == occurrence)
                            .copied();
                        let current = values.clone();
                        let skip = self.fix.skipped_codes.get(&key).copied().unwrap_or(0);
                        values[ci] = self.forced(layout, comp, rule, skip, &chosen, &current);
                    }
                }
            }
            while values.last().is_some_and(String::is_empty) {
                values.pop();
            }
            chosen.push(values);
        }
        if layout.tag == "COM"
            && let Some(contact) = chosen.first_mut()
            && let Some(id) = contact
                .get(1)
                .and_then(|c| formatbedingung::contact_rule(c))
            && let Some(sample) = formatbedingung::example(id)
        {
            sample.clone_into(&mut contact[0]);
        }
        self.fill_required_siblings(layout, &mut chosen);
        while chosen.last().is_some_and(Vec::is_empty) {
            chosen.pop();
        }
        let elements: Vec<WireElement<'static>> = chosen
            .iter()
            .map(|comps| {
                if comps.is_empty() {
                    WireElement::of::<&str>(&[]).into_owned()
                } else {
                    WireElement::of(comps).into_owned()
                }
            })
            .collect();
        Segment::new(layout.tag.clone(), elements)
    }

    fn fill_required_siblings(&self, layout: &SegmentNode, chosen: &mut [Vec<String>]) {
        // A code the column admits only beside a sibling value („`Z43` needs
        // `DE1131 = E_0528`") needs that sibling stated, or the segment
        // contradicts the column it was generated from.
        for (de, value) in self.sibling_demands(layout, chosen) {
            for (ei, el) in layout.elements.iter().enumerate() {
                let comps: Vec<&Element> = if el.components.is_empty() {
                    vec![el]
                } else {
                    el.components.iter().collect()
                };
                let Some(ci) = comps.iter().position(|c| c.id == de) else {
                    continue;
                };
                if self
                    .fix
                    .dropped_elements
                    .contains(&(layout.nr.clone(), de.clone()))
                {
                    continue;
                }
                let Some(slot) = chosen.get_mut(ei) else {
                    continue;
                };
                while slot.len() <= ci {
                    slot.push(String::new());
                }
                if slot[ci].is_empty() {
                    slot[ci].clone_from(&value);
                }
                break;
            }
        }
    }

    /// Wire values fixed by the message context.
    fn derived(
        &self,
        layout: &SegmentNode,
        el: &Element,
        rule: Option<&ElementRule>,
        chosen: &[Vec<String>],
        current: &[String],
    ) -> Option<String> {
        // [132] fixes the start to the midnight after the actual header date.
        if self.profile.ahb.message_type == "UTILMD"
            && layout.tag == "DTM"
            && el.id == "2380"
            && current.first().is_some_and(|q| q == "Z25")
            && self
                .af
                .segment_status(&layout.nr)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .chain(
                    rule.into_iter()
                        .flat_map(|r| r.operands.iter().map(|o| o.operand.as_str())),
                )
                .filter_map(|s| Status::parse(s)?.expr)
                .any(|expr| expr.cited().contains(&"132"))
        {
            let header = super::unique(
                self.out
                    .iter()
                    .take_while(|s| s.tag != "IDE")
                    .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137")),
            )?;
            if header.component_str(0, 2)? != "303" {
                return None;
            }
            return super::formatbedingung::following_midnight(header.component_str(0, 1)?);
        }
        if layout.tag == "RFF"
            && el.id == "1156"
            && let Some((_, family)) = super::conditions::period_number(
                &self.profile.ahb.message_type,
                rule?,
                current.first()?,
            )
        {
            // Period IDs restart at each IDE and each RFF reference family.
            let issued = self
                .out
                .iter()
                .rev()
                .take_while(|s| s.tag != "IDE")
                .filter(|s| {
                    s.tag == "RFF" && s.component_str(0, 0).is_some_and(|q| family.contains(&q))
                })
                .count();
            return Some((issued + 1).to_string());
        }
        // [662] binds each SG8's series description to one of this IDE's two Z15 points.
        if self.af.pid == Some(55235)
            && layout.tag == "RFF"
            && el.id == "1154"
            && current.first().is_some_and(|q| q == "AVE")
        {
            let tx = self.out.rsplit(|s| s.tag == "IDE").next()?;
            let issued = tx
                .iter()
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AVE"))
                .count();
            return tx
                .iter()
                .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("Z15"))
                .nth(issued)?
                .component_str(1, 0)
                .map(str::to_owned);
        }
        if layout.tag == "LIN"
            && el.id == "7143"
            && let Some(format) =
                super::article::PricatLineFormat::select(&self.profile.ahb, self.af.pid, self.out)
        {
            return Some(format.qualifier().into());
        }
        if el.id == "3055"
            && layout.tag == "NAD"
            && matches!(chosen.first()?.first()?.as_str(), "MS" | "MR")
        {
            // Without a valid MP-ID the mandatory agency stays missing.
            return Some(
                current
                    .first()
                    .and_then(|id| crate::AgencyCode::for_mp_id(id))
                    .map_or_else(String::new, |a| a.as_str().to_owned()),
            );
        }
        let position = self.positions.current(&layout.tag, &el.id)?;
        rule?
            .operands
            .iter()
            .any(|op| {
                op.code.is_none()
                    && Status::parse(&op.operand).is_some_and(|status| {
                        status.kind.is_receiver_checkable()
                            && matches!(status.expr, Some(Expr::Cond(id)) if id == "911")
                    })
            })
            .then(|| position.to_string())
    }

    /// The value of a data element the validator found missing: the column's
    /// first code, else the MIG's, else a synthetic value.
    fn forced(
        &self,
        layout: &SegmentNode,
        el: &Element,
        rule: Option<&ElementRule>,
        skip: usize,
        chosen: &[Vec<String>],
        current: &[String],
    ) -> String {
        if let Some(value) = self.derived(layout, el, rule, chosen, current) {
            return value;
        }
        let coded: Vec<String> = rule
            .map(|r| r.operands.iter().filter_map(|o| o.code.clone()).collect())
            .unwrap_or_default();
        self.choose(layout, el, &coded, skip)
            .or_else(|| {
                el.is_code_list()
                    .then(|| self.choose(layout, el, &mig_codes(el), skip))
                    .flatten()
            })
            .unwrap_or_else(|| self.synthetic(layout, el, chosen, current))
    }

    /// The value of one data element: the column's first admitted code, or
    /// a synthetic value when the element is used but not coded, or nothing.
    // The arguments are the segment's context; a struct for them would be
    // built and taken apart at the one call site.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
    )]
    fn value(
        &self,
        layout: &SegmentNode,
        el: &Element,
        rule: Option<&ElementRule>,
        composite_used: bool,
        skip: usize,
        chosen: &[Vec<String>],
        current: &[String],
    ) -> Option<String> {
        let mig_required = composite_used && matches!(el.status.as_str(), "M" | "R");
        let used = |op: &str| {
            Status::parse(op).is_some_and(|st| {
                unconditioned(&self.profile.ahb, st.expr.as_ref())
                    && st.kind.is_receiver_checkable()
            })
        };
        if let Some(value) = self.derived(layout, el, rule, chosen, current)
            && (mig_required || rule.is_some_and(|r| r.operands.iter().any(|o| used(&o.operand))))
        {
            return Some(value);
        }
        let Some(rule) = rule else {
            // Not in the column: only what the MIG itself requires, so a
            // contradiction between MIG and AHB shows up in validation.
            if !mig_required {
                return None;
            }
            if el.is_code_list() {
                return self.choose(layout, el, &mig_codes(el), skip);
            }
            return Some(self.synthetic(layout, el, chosen, current));
        };
        // Codes whose operand applies without a Voraussetzung come first;
        // the rest follow for when the validator refuses those.
        let mut coded: Vec<String> = rule
            .operands
            .iter()
            .filter(|o| o.code.is_some() && used(&o.operand))
            .filter_map(|o| o.code.clone())
            .collect();
        let unconditional = coded.len();
        for o in &rule.operands {
            if let Some(c) = &o.code
                && !coded.contains(c)
            {
                coded.push(c.clone());
            }
        }
        // DE 2379 follows the value DE 2380 already holds: where the column
        // admits two formats (`102` or `303`), the Formatbedingungen on 2380
        // (`[931]` ZZZ = +00) can have fitted the value to the other one.
        if el.id == "2379"
            && let Some(passend) = current.get(1).and_then(|v| format_of_value(v))
            && let Some(i) = coded.iter().position(|c| c == passend)
        {
            let c = coded.remove(i);
            coded.insert(0, c);
            return Some(coded[0].clone());
        }
        if !coded.is_empty() {
            return if unconditional > 0 || mig_required {
                // The one code the column admits without a Voraussetzung is
                // the column's own choice; the rest wait on one.
                if unconditional == 1 && skip == 0 {
                    nth_code(&coded, 0)
                } else {
                    self.choose(layout, el, &coded, skip)
                }
            } else {
                None
            };
        }
        let value_used = rule
            .operands
            .iter()
            .any(|o| o.code.is_none() && used(&o.operand));
        if value_used || mig_required {
            // `X` on a coded element: the MIG's list applies.
            if el.is_code_list() {
                return self.choose(layout, el, &mig_codes(el), skip);
            }
            Some(fit_format(
                rule,
                self.synthetic(layout, el, chosen, current),
            ))
        } else {
            None
        }
    }

    /// A value of the right shape for `el`, given what the segment carries so
    /// far.
    // One table of data elements; splitting it would hide what it covers.
    #[expect(
        clippy::too_many_lines,
        reason = "One table of data elements; splitting it would hide what it covers"
    )]
    fn synthetic(
        &self,
        layout: &SegmentNode,
        el: &Element,
        chosen: &[Vec<String>],
        current: &[String],
    ) -> String {
        self.unstated(layout, el);
        let qualifier = chosen
            .first()
            .and_then(|c| c.first())
            .map_or("", String::as_str);
        let first_in_element = current.first().map_or("", String::as_str);
        let pid = self
            .af
            .pid
            .map_or_else(|| "00000".into(), |p| p.to_string());
        let s = match el.id.as_str() {
            "0074" => "0".into(),
            "1004" => format!("DOK{pid}"),
            "1154" | "1156" => {
                if qualifier == "Z13" {
                    pid
                } else if qualifier == "AUU" || first_in_element == "AUU" {
                    // „Version der Summenzeitreihe" (IFTSTA AHB 2.1, SG4
                    // RFF+AUU): the series' Versionsangabe, a `304`
                    // `CCYYMMDDHHMMSSZZZ` (MSCONS AHB 3.2 Kap. 8.3.3, S. 96).
                    let tag = self.tagesbeginn_303();
                    format!("{}00{}", &tag[..12], &tag[12..])
                } else {
                    format!("REF{pid}")
                }
            }
            "7402" => "VORGANG0001".into(),
            "3039" => match qualifier {
                "MS" => self.parties.sender.clone(),
                "MR" => self.parties.receiver.clone(),
                _ => "9900357000004".into(),
            },
            // UTILMD AHB Strom 2.2 ch. 9.1.4 pp. 309–310: CCI+Z67 carries the issued Paket-ID.
            "7037" if layout.tag == "CCI" && qualifier == "Z67" => {
                rubo4e::identifiers::PaketId::from_base("P900000001")
                    .expect("valid synthetic Paket-ID base")
                    .to_string()
            }
            "0004" => self.parties.sender.clone(),
            "0010" => self.parties.receiver.clone(),
            "3055" => {
                let id = current.first().map_or("", String::as_str);
                crate::AgencyCode::for_mp_id(id).map_or_else(String::new, |a| a.as_str().to_owned())
            }
            "3225" => match qualifier {
                "Z17" | "172" | "Z04" => "DE00056266802AO6G56M11SN51G21M24S".into(),
                // PRICAT MIG 2.1, Segmentlayout p. 15: EIC of the Regelzone.
                "231" => "10YDE-VE-------2".into(),
                // UTILMD Strom AHB 2.2 ch. 13.16 p. 933 [594]: NGZ and NZR are different Zählpunkte.
                "Z15"
                    if self.out.last().is_some_and(|s| {
                        s.tag == "LOC" && s.component_str(0, 0) == Some("Z15")
                    }) =>
                {
                    "DE00056266802AO6G56M11SN51G21M24S".into()
                }
                "237" | "Z15" => "11XBK-STD------Y".into(),
                "Z18" => "E0001234567890".into(),
                "Z19" => "C1234567890123".into(),
                "Z20" => "D0001234567890".into(),
                _ => "51238696781".into(),
            },
            "2380" => {
                // The format code sits after this component; the layout lists it.
                let format = layout
                    .leaves()
                    .find(|(_, _, e)| e.id == "2379")
                    .and_then(|(_, _, e)| {
                        self.first_code(&layout.nr, "2379")
                            .or_else(|| e.codes.first().map(|c| c.code.clone()))
                    })
                    .unwrap_or_else(|| "303".into());
                match format.as_str() {
                    // A process date is the UTC instant its German day
                    // begins (Allgemeine Festlegungen V6.1d Kap. 3.1), and
                    // that instant is a valid Zeitpunkt as well.
                    "303" => self.tagesbeginn_303().into(),
                    // `CCYYMMDDHHMMSSZZZ` — the same instant with its seconds.
                    "304" => {
                        let tag = self.tagesbeginn_303();
                        format!("{}00{}", &tag[..12], &tag[12..])
                    }
                    "610" => "202610".into(),
                    // `CCYY` — a year, not a month.
                    "602" | "802" => "2026".into(),
                    // `MMWWMMWW` — a week of a month to a week of a month,
                    // as the MIG's own `DTM+752:05010504:104'`.
                    "104" => "10011004".into(),
                    // `MMDD`.
                    "106" => "1001".into(),
                    "203" => "202610010000".into(),
                    "204" => "20261001000000".into(),
                    "401" => "0000".into(),
                    "501" | "502" => "00000000".into(),
                    _ => "20261001".into(),
                }
            }
            "0017" => "260901".into(),
            "0019" => "0000".into(),
            "0062" | "0020" | "1050" | "1082" | "1490" | "1222" | "7110" | "1229" | "1225" => {
                "1".into()
            }
            "7140" if layout.tag == "LIN" => {
                super::article::PricatLineFormat::select(&self.profile.ahb, self.af.pid, self.out)
                    .map_or("9991000002082", |format| format.example())
                    .into()
            }
            "7140" => match first_in_element {
                _ if layout.tag == "PIA" && self.profile.mig.message_type == "MSCONS" => {
                    "1-1:1.8.0".into()
                }
                _ => "9991000002082".into(),
            },
            "6060" | "6314" => "100".into(),
            "6411" => "KWH".into(),
            "5004" | "5025" | "5118" => "10.00".into(),
            "5482" | "5284" => "19.00".into(),
            "3036" | "3412" => "Mustermann".into(),
            "3042" => "Musterstr. 1".into(),
            "3164" => "Berlin".into(),
            "3251" => "10115".into(),
            "3207" => "DE".into(),
            "3148" => "0301234567".into(),
            "4440" | "4441" => "Text".into(),
            "1131" => "E_0001".into(),
            "6063" => "220".into(),
            "1001" => "E01".into(),
            "1373" => "11".into(),
            _ => match el.format.as_deref() {
                Some(f) if f.starts_with('n') => "1".into(),
                Some(f) if f.starts_with('a') && !f.starts_with("an") => "A".into(),
                _ => "X".into(),
            },
        };
        // A numeric representation takes digits whatever the element is for.
        let s = match el.format.as_deref() {
            Some(f) if f.starts_with('n') && !s.chars().all(|c| c.is_ascii_digit()) => {
                let digits: String = s.chars().filter(char::is_ascii_digit).collect();
                if digits.is_empty() {
                    "1".into()
                } else {
                    digits
                }
            }
            _ => s,
        };
        fit(&s, el.format.as_deref())
    }

    fn first_code(&self, nr: &str, de: &str) -> Option<String> {
        self.af
            .element_rules(nr)
            .find(|r| r.de == de)
            .and_then(|r| r.operands.iter().find_map(|o| o.code.clone()))
    }
}

/// The `skip`-th candidate, wrapping around.
/// Replace a synthetic value the column's Formatbedingungen refuse.
///
/// [`Generator::synthetic`] is keyed on the data element, which is as far as
/// the MIG goes: DE 3225 is „Identifikator" in every `LOC`, and only the AHB
/// column says that *this* one wants a Zählpunktbezeichnung where the next
/// wants a Marktlokations-ID. So where the column states a format, it decides —
/// and where no candidate satisfies it, the synthetic value stands and
/// validation reports the gap rather than the generator hiding it.
fn fit_format(rule: &ElementRule, value: String) -> String {
    let statuses: Vec<Status> = rule
        .operands
        .iter()
        .filter(|o| o.code.is_none())
        .filter_map(|o| Status::parse(&o.operand))
        .filter(|s| s.kind.is_receiver_checkable())
        .collect();
    let exprs: Vec<&super::conditions::Expr> =
        statuses.iter().filter_map(|s| s.expr.as_ref()).collect();
    if exprs.is_empty() {
        return value;
    }
    // A skeleton is written under the default service string advice, whose
    // decimal mark is `.`.
    let accepted = |v: &str| {
        exprs
            .iter()
            .all(|e| formatbedingung::truth(e, v, '.') != Truth::False)
    };
    if accepted(&value) {
        return value;
    }
    exprs
        .iter()
        .flat_map(|e| e.cited())
        .filter_map(formatbedingung::example)
        .find(|c| accepted(c))
        .map_or(value, ToOwned::to_owned)
}

/// The DE 2379 code whose shape `value` has — the inverse of the placeholders
/// [`Generator::synthetic`] writes for DE 2380.
fn format_of_value(value: &str) -> Option<&'static str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let zoned = |n: usize| value.len() == n + 3 && digits(&value[..n]) && &value[n..] == "+00";
    if zoned(12) {
        Some("303")
    } else if zoned(14) {
        Some("304")
    } else if !digits(value) {
        None
    } else {
        match value.len() {
            8 => Some("102"),
            12 => Some("203"),
            14 => Some("204"),
            6 => Some("610"),
            _ => None,
        }
    }
}

fn nth_code(codes: &[String], skip: usize) -> Option<String> {
    (!codes.is_empty()).then(|| codes[skip % codes.len()].clone())
}

/// The MIG's code list of `el`.
fn mig_codes(el: &Element) -> Vec<String> {
    el.codes.iter().map(|c| c.code.clone()).collect()
}

/// Which occurrence of `de` inside `layout` sits at `(ei, ci)`.
fn occurrence_of(layout: &SegmentNode, de: &str, ei: usize, ci: usize) -> u8 {
    let mut n = 0u8;
    for (i, el) in layout.elements.iter().enumerate() {
        if el.components.is_empty() {
            if el.id == de {
                if i == ei {
                    return n;
                }
                n += 1;
            }
        } else {
            for (j, comp) in el.components.iter().enumerate() {
                if comp.id == de {
                    if i == ei && j == ci {
                        return n;
                    }
                    n += 1;
                }
            }
        }
    }
    0
}

/// Whether a status expression holds whatever the message says — the
/// receiver-independent part of the column, which is what a skeleton fills.
///
/// A status with no expression is unconditioned; one that comes out
/// `Truth::Unknown`, or that does not evaluate at all, waits on a message the
/// skeleton is only about to build.
fn unconditioned(ahb: &super::model::AhbProfile, expr: Option<&super::conditions::Expr>) -> bool {
    let Some(expr) = expr else { return true };
    expr.eval(&mut |id| Ok(neutral_or_unknown(ahb, id)))
        .is_ok_and(|t| t != Truth::Unknown)
}

/// Bedingungen without a message: a Voraussetzung („Wenn …") is undecidable,
/// everything else — Hinweise, formats, repetition rules, constraints — is
/// neutral. A Paket stands for its Paketvoraussetzung, so an empty one — the
/// Standardpaket — is no condition at all (Allgemeine Festlegungen 6.1d
/// Kap. 6.9.1).
fn neutral_or_unknown(ahb: &super::model::AhbProfile, id: &str) -> Truth {
    match super::conditions::ConditionKind::of(id) {
        super::conditions::ConditionKind::Paket => {
            match super::conditions::Paket::parse(id).and_then(|p| ahb.packages.get(&p.id)) {
                Some(text) if text.trim().is_empty() => Truth::Neutral,
                _ => Truth::Unknown,
            }
        }
        super::conditions::ConditionKind::Voraussetzung => match ahb.conditions.get(id) {
            Some(text) if !super::conditions::is_precondition(text) => Truth::Neutral,
            _ => Truth::Unknown,
        },
        _ => Truth::Neutral,
    }
}

/// Trim or pad a synthetic value to a fixed representation.
fn fit(value: &str, format: Option<&str>) -> String {
    let Some(f) = format else {
        return value.to_owned();
    };
    let (variable, len) = match f
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .strip_prefix("..")
    {
        Some(l) => (true, l.parse::<usize>().ok()),
        None => (
            false,
            f.trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .parse::<usize>()
                .ok(),
        ),
    };
    let Some(len) = len else {
        return value.to_owned();
    };
    let n = value.chars().count();
    if n > len {
        return value.chars().take(len).collect();
    }
    if !variable && n < len {
        let pad = if f.starts_with('n') { '0' } else { 'X' };
        let mut s = value.to_owned();
        while s.chars().count() < len {
            s.push(pad);
        }
        return s;
    }
    value.to_owned()
}
