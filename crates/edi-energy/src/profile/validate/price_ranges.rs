//! PRICAT AHB 2.1 ch. 4.1 pp. 15–16 and ch. 4.2 p. 20.
use super::super::conditions::PriceRange;
use super::{Ctx, ElementRule, InstanceId, formatbedingung};

impl Ctx<'_, '_> {
    fn price_line(&self, id: InstanceId) -> Option<&str> {
        let row = &self.res.instances[id];
        (self.structure.group(row.node?) == Some("SG36")).then_some(())?;
        let lin = &self.segments[row.first];
        (lin.tag == "LIN").then_some(())?;
        lin.component_str(2, 0)
    }

    fn price_lines(&self, line: InstanceId) -> impl Iterator<Item = (InstanceId, &str)> {
        self.res.instances[line]
            .parent
            .into_iter()
            .flat_map(|id| &self.res.instances[id].children)
            .copied()
            .filter_map(|id| Some((id, self.price_line(id)?)))
    }

    pub(super) fn price_range_gate(&self, instance: InstanceId, rule: PriceRange) -> Option<bool> {
        let line = self.res.enclosing(self.structure, instance, "SG36")?;
        let article = self.price_line(line)?;
        let digit = || {
            article
                .as_bytes()
                .last()
                .filter(|b| b.is_ascii_digit())
                .map(|b| b - b'0')
        };
        Some(match rule {
            PriceRange::PositionalArticle => {
                let lengths = [1, 2, 1, 8, 2, 1];
                article.split('-').map(str::len).eq(lengths)
                    && article
                        .split('-')
                        .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
            }
            PriceRange::FirstZone => digit()? == 1,
            PriceRange::LaterZone => digit()? > 1,
            PriceRange::VariablePrice => article.rsplit_once('-')?.1 != "01",
            PriceRange::NextTier => {
                let (prefix, suffix) = article.rsplit_once('-')?;
                let next = suffix.parse::<u16>().ok()?.checked_add(1)?;
                self.price_lines(line).any(|(_, other)| {
                    other
                        .rsplit_once('-')
                        .is_some_and(|(key, n)| key == prefix && n.parse::<u16>() == Ok(next))
                })
            }
            // Each lower bound is present. The implication governs its value.
            PriceRange::TechnologyBoundary | PriceRange::ZoneBoundary => true,
        })
    }

    pub(super) fn price_range_finding(
        &self,
        element: &ElementRule,
        instance: InstanceId,
        index: usize,
    ) -> Option<(String, String)> {
        let seg = &self.segments[index];
        if seg.tag != "RNG" || element.de != "6162" || self.ahb.message_type != "PRICAT" {
            return None;
        }
        let line = self.res.enclosing(self.structure, instance, "SG36")?;
        let article = self.price_line(line)?;
        let (prefix, suffix) = article.rsplit_once('-')?;
        let low = seg.component_str(1, 1)?;
        let (id, rule) = if matches!(
            self.article_format,
            Some(super::super::article::PricatLineFormat::Technology(_))
        ) {
            ("66", PriceRange::TechnologyBoundary)
        } else {
            ("72", PriceRange::ZoneBoundary)
        };
        if !element
            .operands
            .iter()
            .any(|o| o.operand.contains(if id == "66" { "[66]" } else { "[72]" }))
        {
            return None;
        }
        let valid = match (rule, suffix) {
            (PriceRange::TechnologyBoundary, "02") => {
                formatbedingung::same_number(low, "0", self.decimal_mark)?
            }
            (PriceRange::ZoneBoundary, "1" | "0") => true,
            _ => self
                .price_lines(line)
                .filter(|(other, code)| {
                    (rule == PriceRange::TechnologyBoundary || *other != line)
                        && code.rsplit_once('-').is_some_and(|(key, last)| {
                            key == prefix
                                && (rule == PriceRange::TechnologyBoundary || last != suffix)
                        })
                })
                .any(|(id, _)| {
                    let row = &self.res.instances[id];
                    (row.first..row.last).any(|i| {
                        let s = &self.segments[i];
                        i != index
                            && s.tag == "RNG"
                            && s.component_str(1, 2).is_some_and(|high| {
                                formatbedingung::same_number(low, high, self.decimal_mark)
                                    == Some(true)
                            })
                    })
                }),
        };
        (!valid).then(|| {
            (
                id.into(),
                format!(
                    "Article {article} has an unconnected lower price interval boundary {low}."
                ),
            )
        })
    }
}

#[cfg(all(test, feature = "pricat"))]
#[test]
fn the_adjacent_boundary_belongs_to_the_same_article_and_group() {
    for profile in crate::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.anwendungsfall(27002).is_some())
    {
        for (pid, bgm, id, first, second, unrelated, unit) in [
            (
                27002,
                "Z94",
                "66",
                "9991000002305-02",
                "9991000002305-03",
                "9991000002462-02",
                "H87",
            ),
            (
                27003,
                "Z70",
                "72",
                "1-01-0-00000001-01-1",
                "1-01-0-00000001-01-2",
                "1-01-0-00000002-01-1",
                "KWH",
            ),
        ] {
            let pgi = if pid == 27003 { "Z01" } else { "9" };
            for (predecessor, low, rejected) in [
                (first, "10", false),
                (first, "11", true),
                (unrelated, "10", true),
            ] {
                let wire = format!(
                    "UNH+1+PRICAT:D:20B:UN:{}'BGM+{bgm}'RFF+Z13:{pid}'PGI+{pgi}'LIN+1++{predecessor}:Z09'PRI+CAL:3'RNG+10+{unit}:0:10'LIN+2++{second}:Z09'PRI+CAL:2'RNG+10+{unit}:{low}'UNT+11+1'",
                    profile.release().as_str()
                );
                let segments = super::tests::message(&wire);
                let issues = super::validate(profile, &segments, Some(pid));
                assert_eq!(
                    issues
                        .iter()
                        .any(|issue| issue.context_get("condition") == Some(id)),
                    rejected,
                    "{id} {wire}: {issues:?}"
                );
            }
        }
    }
}
