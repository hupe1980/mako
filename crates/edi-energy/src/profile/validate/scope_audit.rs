//! Per-column scope measurements over the published profile skeletons.
use super::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Row(InstanceId, NodeId),
    Element(usize, usize, usize),
}

#[derive(Default)]
pub(super) struct Audit {
    place: Cell<Option<Place>>,
    cross_owner: RefCell<BTreeSet<Place>>,
    fallback: RefCell<BTreeSet<Place>>,
}

impl Audit {
    pub(super) fn row(&self, parent: InstanceId, node: NodeId) {
        self.place.set(Some(Place::Row(parent, node)));
    }
    pub(super) fn element(&self, index: usize, element: usize, component: usize) {
        self.place
            .set(Some(Place::Element(index, element, component)));
    }
    pub(super) fn crosses_owner(&self) {
        self.cross_owner
            .borrow_mut()
            .insert(self.place.get().unwrap());
    }
    pub(super) fn falls_back(&self) {
        self.fallback.borrow_mut().insert(self.place.get().unwrap());
    }
}

// Each step must lie within the occurrence that owns the previous matched segment.
pub(super) fn nested_path(
    ctx: &Ctx<'_, '_>,
    within: std::ops::Range<usize>,
    path: &[super::super::conditions::SegmentPattern],
) -> bool {
    let Some((head, tail)) = path.split_first() else {
        return true;
    };
    let end = within.end;
    within.into_iter().any(|index| {
        head.matches(&ctx.segments[index])
            && ctx.res.assigned[index].is_some_and(|assigned| {
                let last = ctx.res.instances[assigned.instance].last;
                nested_path(ctx, index + 1..end.min(last), tail)
            })
    })
}

#[test]
fn sibling_characteristic_and_missing_named_scope_are_distinct() {
    use super::super::conditions::SegmentPattern;
    let profile = super::tests::profile("{}", r#"[{"operand":"X"}]"#);
    let facts = PartnerContext::default();
    let path: Vec<_> = ["CCI+++ZB4", "CAV+ZA1"]
        .into_iter()
        .map(|p| SegmentPattern::parse(p).unwrap())
        .collect();
    for (wire, crossed) in [
        ("CCI+++ZB4'CAV+ZA2'CCI+++ZB5'CAV+ZA1'", 1),
        ("CCI+++ZB4'CAV+ZA1'CCI+++ZB5'CAV+ZA2'", 0),
    ] {
        let segments = super::tests::message(&format!(
            "UNH+1+UTILMD:D:11A:UN:S2.2'BGM+E01'{wire}UNT+7+1'"
        ));
        let res = profile.resolve(&segments);
        let mut ctx = Ctx::new(
            &profile.structure,
            &res,
            &segments,
            &profile.ahb,
            Some(11111),
            Inputs {
                partners: &facts,
                lists: super::super::CodeListRegistry::published(),
                decimal_mark: '.',
            },
        );
        let audit = ctx.scope_audit.insert(Audit::default());
        audit.row(0, 0);
        assert!(ctx.contains_patterns(0, &Scope::Message, &path, false));
        let audit = ctx.scope_audit.as_ref().unwrap();
        assert_eq!(audit.cross_owner.borrow().len(), crossed);
        assert!(audit.fallback.borrow().is_empty());
        ctx.scope_range(0, &Scope::Group("SG10".into()));
        assert_eq!(audit.fallback.borrow().len(), 1);
    }
}

#[test]
fn scope_exposure_per_shipped_column() {
    let mut budget = BTreeMap::new();
    let mut included = BTreeSet::new();
    let facts = PartnerContext::default();
    for profile in crate::ReleaseRegistry::global().all_profiles() {
        included.insert(format!(
            "{}\t{}",
            profile.ahb.message_type, profile.ahb.release
        ));
        for af in profile.anwendungsfaelle() {
            let segments = profile.skeleton(af, &crate::profile::SkeletonParties::default());
            let res = profile.resolve(&segments);
            let mut ctx = Ctx::new(
                &profile.structure,
                &res,
                &segments,
                &profile.ahb,
                af.pid,
                Inputs {
                    partners: &facts,
                    lists: super::super::CodeListRegistry::published(),
                    decimal_mark: '.',
                },
            );
            ctx.scope_audit = Some(Audit::default());
            check_column(&ctx, profile, af, &mut Vec::new());
            let audit = ctx.scope_audit.unwrap();
            let counts = (
                audit.cross_owner.into_inner().len(),
                audit.fallback.into_inner().len(),
            );
            if counts != (0, 0) {
                budget.insert(
                    format!(
                        "{}\t{}\t{}",
                        profile.ahb.message_type,
                        profile.ahb.release,
                        column_key(profile, af)
                    ),
                    counts,
                );
            }
        }
    }
    let rows = budget
        .into_iter()
        .map(|(key, (crossed, fallback))| format!("{key}\t{crossed}\t{fallback}"))
        .collect::<Vec<_>>();
    let expected = include_str!("../../../tests/fixtures/scope-exposure.tsv")
        .lines()
        .filter(|line| {
            let mut fields = line.split('\t');
            let edition = format!("{}\t{}", fields.next().unwrap(), fields.next().unwrap());
            included.contains(&edition)
        })
        .collect::<Vec<_>>();
    assert_eq!(rows, expected);
}
