//! UTILTS AHB 1.1 ch. 3 pp. 4–5 and ch. 5.1 pp. 15–19.
use super::super::conditions::FormulaOperators;
use super::{Anwendungsfall, Ctx, ElementRule, InstanceId, Segment};

impl Ctx<'_, '_> {
    fn step_operator(&self, step: InstanceId) -> Option<&str> {
        let row = &self.res.instances[step];
        let characteristic = super::super::unique(
            row.children
                .iter()
                .map(|&id| &self.res.instances[id])
                .filter(|group| {
                    let cci = &self.segments[group.first];
                    cci.tag == "CCI" && cci.component_str(2, 0) == Some("Z86")
                }),
        )?;
        super::super::unique(
            characteristic
                .segments
                .iter()
                .map(|&i| &self.segments[i])
                .filter(|s| s.tag == "CAV"),
        )?
        .component_str(0, 0)
    }

    fn period_id(&self, step: InstanceId) -> Option<&str> {
        let row = &self.res.instances[step];
        let reference = super::super::unique(
            row.segments
                .iter()
                .map(|&i| &self.segments[i])
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("Z46")),
        )?;
        reference.component_str(0, 1).filter(|id| !id.is_empty())
    }

    fn step_key(&self, step: InstanceId) -> Option<(&str, &str)> {
        let seq = &self.segments[self.res.instances[step].first];
        Some((seq.component_str(1, 0)?, self.period_id(step)?))
    }

    pub(super) fn single_metering_step(&self, instance: InstanceId) -> Option<bool> {
        let step = self.res.enclosing(self.structure, instance, "SG8")?;
        let period = self.period_id(step)?;
        let transaction = self.res.enclosing(self.structure, step, "SG5")?;
        let mut count = 0;
        for &peer in &self.res.instances[transaction].children {
            let row = &self.res.instances[peer];
            let seq = &self.segments[row.first];
            if seq.tag == "SEQ"
                && seq.component_str(0, 0) == Some("Z37")
                && row.segments.iter().any(|&i| {
                    let rff = &self.segments[i];
                    rff.tag == "RFF" && rff.component_str(0, 0) == Some("Z19")
                })
                && self.period_id(peer)? == period
            {
                count += 1;
            }
        }
        Some(count == 1)
    }

    pub(super) fn formula_gate(
        &self,
        instance: InstanceId,
        rule: FormulaOperators,
    ) -> Option<bool> {
        let step = self.res.enclosing(self.structure, instance, "SG8")?;
        let operator = self.step_operator(step)?;
        if FormulaOperators::from_code(operator)? != rule {
            return Some(false);
        }
        let key = self.step_key(step)?;
        let transaction = self.res.enclosing(self.structure, step, "SG5")?;
        let mut count = 0;
        let mut divisor = 0;
        for &peer in &self.res.instances[transaction].children {
            let r = &self.res.instances[peer];
            let seq = &self.segments[r.first];
            if seq.tag != "SEQ"
                || seq.component_str(0, 0) != Some("Z37")
                || seq.component_str(1, 0) != Some(key.0)
                || self.step_key(peer)? != key
            {
                continue;
            }
            let code = self.step_operator(peer)?;
            if FormulaOperators::from_code(code)? != rule {
                return Some(false);
            }
            count += 1;
            divisor += usize::from(code == "Z80");
        }
        Some(match rule {
            FormulaOperators::Sum | FormulaOperators::Product => true,
            FormulaOperators::Positive => count == 1,
            FormulaOperators::Division => count == 2 && divisor == 1,
        })
    }

    pub(super) fn formula_finding(
        &self,
        af: &Anwendungsfall,
        rule: &ElementRule,
        instance: InstanceId,
        seg: &Segment<'_>,
    ) -> Option<(String, String)> {
        if seg.tag != "CAV"
            || rule.de != "7111"
            || self.ahb.message_type != "UTILTS"
            || af.pid != Some(25001)
        {
            return None;
        }
        let group = self.res.enclosing(self.structure, instance, "SG9")?;
        let cci = &self.segments[self.res.instances[group].first];
        if cci.component_str(2, 0) != Some("Z86") {
            return None;
        }
        let family = FormulaOperators::from_code(seg.component_str(0, 0)?)?;
        let id = match family {
            FormulaOperators::Sum => "11",
            FormulaOperators::Positive => "12",
            FormulaOperators::Division => "13",
            FormulaOperators::Product => "14",
        };
        if self.formula_gate(instance, family)? {
            return None;
        }
        Some((id.into(), "The operands with this calculation step and period do not form the required operator group.".into()))
    }
}

#[cfg(all(test, feature = "utilts"))]
#[test]
fn the_formula_joins_operators_only_at_the_same_step_and_period() {
    for profile in crate::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.anwendungsfall(25001).is_some())
    {
        for (first, second, key, period, rejected) in [
            ("Z80", "Z81", "1", "1", false),
            ("Z80", "Z80", "1", "1", true),
            ("Z80", "Z81", "2", "1", true),
            ("Z80", "Z81", "1", "2", true),
            ("Z69", "Z70", "1", "1", false),
            ("Z69", "Z82", "1", "1", true),
            ("Z83", "Z83", "1", "1", true),
            ("Z83", "Z83", "2", "1", false),
            ("Z82", "Z82", "1", "1", false),
        ] {
            let wire = format!(
                "UNH+1+UTILTS:D:18A:UN:{}'BGM+Z36'IDE+24+ONE'RFF+Z13:25001'SEQ+Z37+1'RFF+Z46:1'CCI+++Z86'CAV+{first}'SEQ+Z37+{key}'RFF+Z46:{period}'CCI+++Z86'CAV+{second}'UNT+13+1'",
                profile.release().as_str()
            );
            let findings = super::validate(profile, &super::tests::message(&wire), Some(25001));
            assert_eq!(
                findings.iter().any(|issue| matches!(
                    issue.context_get("condition"),
                    Some("11" | "12" | "13" | "14")
                )),
                rejected,
                "{wire}: {findings:?}"
            );
        }
    }
}

#[cfg(all(test, feature = "utilts"))]
#[test]
fn addition_can_repeat_on_separate_metering_operands_of_one_sum() {
    let profiles = crate::ReleaseRegistry::global().all_profiles();
    for date in [
        time::macros::date!(2025 - 04 - 01),
        time::macros::date!(2026 - 10 - 01),
    ] {
        let profile = profiles
            .iter()
            .find(|p| p.valid_from() == Some(date) && p.anwendungsfall(25001).is_some())
            .expect("binding UTILTS profile with PID 25001");
        let wire = format!(
            "UNH+1+UTILTS:D:18A:UN:{}'BGM+Z36'IDE+24+ONE'RFF+Z13:25001'SEQ+Z37+1'RFF+Z46:1'RFF+Z19:DE0000011000000000000000012345678'CCI+++Z86'CAV+Z69'SEQ+Z37+1'RFF+Z46:1'RFF+Z19:DE0000011000000000000000087654321'CCI+++Z86'CAV+Z69'UNT+15+1'",
            profile.release().as_str()
        );
        let findings = super::validate(profile, &super::tests::message(&wire), Some(25001));
        assert!(
            !findings.iter().any(|issue| issue.message.contains("Z69")),
            "{wire}: {findings:?}"
        );
    }
}
