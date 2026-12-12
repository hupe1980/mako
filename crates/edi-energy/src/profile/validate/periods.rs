//! UTILMD Strom AHB 2.2 ch. 8.12–13 pp. 184–185, 207–208 and UTILTS AHB 1.1 ch. 5 p. 12.
use super::super::conditions::PeriodStart;
use super::{
    Anwendungsfall, Ctx, ElementRule, Expr, InstanceId, Segment, SegmentNode, Status, Truth,
    Voraussetzung, formatbedingung,
};
use time::Time;

impl Ctx<'_, '_> {
    fn period(&self, instance: InstanceId) -> Option<(InstanceId, &str, u64)> {
        let group = self.res.enclosing(self.structure, instance, "SG6")?;
        let rff = &self.segments[self.res.instances[group].first];
        if rff.tag != "RFF" {
            return None;
        }
        let qualifier = rff.component_str(0, 0)?;
        let number = rff.component_str(0, 2)?.parse().ok()?;
        Some((group, qualifier, number))
    }

    pub(super) fn period_gate(&self, instance: InstanceId, rule: PeriodStart) -> Option<bool> {
        let (_, qualifier, number) = self.period(instance)?;
        Some(match rule {
            PeriodStart::ByNextMidnight | PeriodStart::AtNextMidnight => number == 1,
            PeriodStart::PreviousEnd(family) => family.contains(&qualifier) && number > 1,
        })
    }

    fn period_failure(
        &self,
        instance: InstanceId,
        rule: PeriodStart,
        value: &str,
    ) -> Option<String> {
        match rule {
            PeriodStart::ByNextMidnight | PeriodStart::AtNextMidnight => {
                let mut header = self.res.instances[0]
                    .segments
                    .iter()
                    .map(|&i| &self.segments[i])
                    .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137"));
                let dtm = header.next()?;
                if header.next().is_some() || dtm.component_str(0, 2) != Some("303") {
                    return None;
                }
                let limit = formatbedingung::berlin_time(dtm.component_str(0, 1)?)?
                    .date()
                    .next_day()?;
                let start = formatbedingung::berlin_time(value)?;
                let valid = start.time() == Time::MIDNIGHT
                    && match rule {
                        PeriodStart::ByNextMidnight => start.date() <= limit,
                        _ => start.date() == limit,
                    };
                (!valid).then(|| format!("The first usage period starts at {start}. Its message-date boundary is midnight on {limit} (Europe/Berlin)."))
            }
            PeriodStart::PreviousEnd(family) => {
                let (group, _, number) = self.period(instance)?;
                let parent = self.res.instances[group].parent?;
                let preceding = self.res.instances[parent]
                    .children
                    .iter()
                    .copied()
                    .filter_map(|sibling| {
                        let (id, qualifier, n) = self.period(sibling)?;
                        (id == sibling && n < number && family.contains(&qualifier))
                            .then_some((n, id))
                    })
                    .collect::<Vec<_>>();
                let previous = preceding.iter().map(|(n, _)| *n).max();
                let matches: Vec<_> = preceding
                    .iter()
                    .filter(|(n, _)| Some(*n) == previous)
                    .collect();
                let [(_, previous_group)] = matches.as_slice() else {
                    return Some(format!(
                        "Usage period {number} requires one preceding period in its transaction."
                    ));
                };
                let mut ends = self.res.instances[*previous_group]
                    .segments
                    .iter()
                    .map(|&i| &self.segments[i])
                    .filter(|s| {
                        s.tag == "DTM"
                            && s.component_str(0, 0) == Some("Z26")
                            && s.component_str(0, 2) == Some("303")
                    });
                let end = ends.next().and_then(|s| s.component_str(0, 1));
                (end != Some(value) || ends.next().is_some()).then(||format!("Usage period {number} requires the unique DTM+Z26 of the preceding period in its transaction to equal its start."))
            }
        }
    }

    fn active_period_rules<'a>(
        &self,
        expr: &'a Expr,
        instance: InstanceId,
        active: &mut Vec<(&'a str, PeriodStart)>,
    ) {
        match expr {
            Expr::Cond(id) => {
                if let Some(Voraussetzung::PeriodStart(rule)) = self
                    .conditions
                    .get(id)
                    .and_then(|text| Voraussetzung::parse(text))
                    && self.period_gate(instance, rule) == Some(true)
                {
                    active.push((id, rule));
                }
            }
            Expr::And(terms) | Expr::Then(terms) => {
                if matches!(
                    self.eval(expr, instance, &mut Vec::new()),
                    Ok(Truth::True | Truth::Neutral)
                ) {
                    for term in terms {
                        self.active_period_rules(term, instance, active);
                    }
                }
            }
            Expr::Xor(terms) | Expr::Or(terms) => {
                for term in terms {
                    self.active_period_rules(term, instance, active);
                }
            }
        }
    }

    pub(super) fn period_findings(
        &self,
        af: &Anwendungsfall,
        layout: &SegmentNode,
        element: &ElementRule,
        instance: InstanceId,
        seg: &Segment<'_>,
    ) -> Vec<(String, String)> {
        if seg.tag == "DTM" && element.de == "2380" && seg.component_str(0, 0) == Some("Z25") {
            return self.period_violations(af, layout, element, instance, seg);
        }
        if seg.tag == "RFF"
            && element.de == "1156"
            && let Some((group, qualifier, number)) = self.period(instance)
            && let Some((id, family)) =
                super::super::conditions::period_number(&self.ahb.message_type, element, qualifier)
            && let Some(parent) = self.res.instances[group].parent
        {
            let count = self.res.instances[parent]
                .children
                .iter()
                .copied()
                .take_while(|&id| id != group)
                .filter(|&id| {
                    let row = &self.res.instances[id];
                    let leader = &self.segments[row.first];
                    row.node.and_then(|n| self.structure.group(n)) == Some("SG6")
                        && leader.tag == "RFF"
                        && leader
                            .component_str(0, 0)
                            .is_some_and(|q| family.contains(&q))
                })
                .count()
                + 1;
            if number != count as u64 {
                return vec![(
                    id.into(),
                    format!("Usage period {number} is occurrence {count} in this transaction."),
                )];
            }
        }
        Vec::new()
    }

    fn period_violations(
        &self,
        af: &Anwendungsfall,
        layout: &SegmentNode,
        element: &ElementRule,
        instance: InstanceId,
        seg: &Segment<'_>,
    ) -> Vec<(String, String)> {
        let mut findings = Vec::new();
        let Some(value) = seg.component_str(0, 1) else {
            return findings;
        };
        if seg.component_str(0, 2) != Some("303")
            || !matches!(self.ahb.message_type.as_str(), "UTILMD" | "UTILTS")
        {
            return findings;
        }
        let statuses = af
            .segment_status(&layout.nr)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(element.operands.iter().map(|o| o.operand.as_str()));
        for expr in statuses.filter_map(|s| Status::parse(s)?.expr) {
            let mut active = Vec::new();
            self.active_period_rules(&expr, instance, &mut active);
            for (id, rule) in active {
                if let Some(reason) = self.period_failure(instance, rule, value) {
                    findings.push((id.to_owned(), reason));
                }
            }
        }
        findings
    }
}

#[cfg(all(test, feature = "utilts"))]
mod tests {
    use crate::{EdiEnergyMessage, ReleaseRegistry};
    const SAMPLE: &str =
        include_str!("../../../tests/fixtures/utilts/valid/beispiel_25001_berechnungsformel.edi");
    fn conditions(wire: &str) -> Vec<String> {
        crate::parse(wire.as_bytes())
            .unwrap()
            .validate()
            .unwrap()
            .errors()
            .iter()
            .filter_map(|issue| issue.context_get("condition").map(str::to_owned))
            .collect()
    }
    #[test]
    fn original_message_date_and_adjacent_periods_select_the_start_deadline() {
        for profile in ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.anwendungsfall(25001).is_some())
        {
            let template = SAMPLE
                .replace("UN:1.1e'", &format!("UN:{}'", profile.release().as_str()))
                .replace("202610010000", "202610012230");
            // 22:30 UTC is already 2 October in Berlin. Its next midnight is 2 October at 22:00 UTC.
            let boundary = template.replace("202609302200", "202610022200");
            assert!(conditions(&boundary).is_empty());
            assert!(
                conditions(&template.replace("202609302200", "202610032200"))
                    .contains(&"56".into())
            );
            let two=template.replace("SEQ+Z36'", "DTM+Z26:202610022200?+00:303'\nRFF+Z53::2'\nDTM+Z25:202610022200?+00:303'\nSEQ+Z36'")
                .replace("UNT+22","UNT+25");
            assert!(conditions(&two).is_empty());
            let wrong = two.replace("Z25:202610022200", "Z25:202610032200");
            assert!(conditions(&wrong).contains(&"57".into()));
            assert!(conditions(&two.replace("Z53::2", "Z53::3")).contains(&"55".into()));
        }
    }
}

#[cfg(all(test, feature = "utilmd"))]
#[test]
fn the_transaction_reason_selects_the_period_one_boundary() {
    for profile in crate::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.anwendungsfall(55613).is_some())
    {
        for (reason, start, condition) in [
            ("ZX3", "202610012200", None),
            ("ZX3", "202609302200", Some("132")),
            ("ZX3", "202610012201", Some("132")),
            ("ZAN", "202609302200", None),
            ("ZAN", "202609302201", Some("131")),
            ("ZAN", "202610022200", Some("131")),
        ] {
            let wire = format!(
                "UNH+1+UTILMD:D:11A:UN:{}'BGM+E03'DTM+137:202610011200?+00:303'IDE+24+ONE'STS+7++{reason}'RFF+Z13:55613'RFF+Z49::1'DTM+Z25:{start}?+00:303'UNT+9+1'",
                profile.release().as_str()
            );
            let segments = super::tests::message(&wire);
            let findings = super::validate(profile, &segments, Some(55613));
            let actual: Vec<_> = findings
                .iter()
                .filter_map(|i| i.context_get("condition"))
                .filter(|id| matches!(*id, "131" | "132"))
                .collect();
            assert_eq!(
                actual,
                condition.into_iter().collect::<Vec<_>>(),
                "{reason} {start}"
            );
        }
    }
}
