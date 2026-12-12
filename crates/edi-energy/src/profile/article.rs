//! PRICAT LIN DE7140, PRICAT AHB 2.0f Kap. 5.1 S. 11 and 2.1 Kap. 4.1 S. 10.

use edifact::Segment;
use time::PrimitiveDateTime;
use time::macros::{datetime, format_description};

use super::configuration::ConfigurationList;
use super::formatbedingung::{self, FormatVerdict};
use super::model::AhbProfile;
use super::unique;

// Chapter 3.5, pp. 53–56 of the consolidated article catalogue 5.6.
const METERING_ARTICLES: &str = include_str!("../../profiles/pricat-metering-articles-5.6.tsv");
// Chapter 2, pp. 5–9. The seven X⁷ entries in H cover the pre-2024 Z32 branch.
const ARTICLES: &str = include_str!("../../profiles/article-numbers-5.6.tsv");

#[derive(Clone, Copy)]
pub(super) enum PricatLineFormat {
    MaBis,
    HistoricMsb,
    ArticleId { start: PrimitiveDateTime },
    Configuration(ConfigurationList),
    Technology(ConfigurationList),
}

impl PricatLineFormat {
    pub(super) fn select(
        ahb: &AhbProfile,
        pid: Option<u32>,
        segments: &[Segment<'_>],
    ) -> Option<Self> {
        if !formatbedingung::supports_pricat_article(
            &ahb.message_type,
            &ahb.release,
            &ahb.ahb_version,
            pid,
            "LIN",
            "7140",
        ) {
            return None;
        }
        match pid? {
            27001 => Some(Self::MaBis),
            27002 => {
                // PGI opens the catalogue body. A repeated header selector
                // has a MIG finding and cannot choose one of two prices' formats.
                let header = || {
                    segments
                        .iter()
                        .take_while(|s| s.tag != "PGI" && s.tag != "LIN")
                };
                let bgm = unique(header().filter(|s| s.tag == "BGM"))?.component_str(0, 0)?;
                match bgm {
                    "Z32" => {
                        let dtm =
                            unique(header().filter(|s| {
                                s.tag == "DTM" && s.component_str(0, 0) == Some("157")
                            }))?;
                        if dtm.component_str(0, 2)? != "303" {
                            return None;
                        }
                        let start = PrimitiveDateTime::parse(
                            dtm.component_str(0, 1)?,
                            format_description!("[year][month][day][hour][minute]+00"),
                        )
                        .ok()?;
                        Some(if start < datetime!(2023-12-31 23:00) {
                            Self::HistoricMsb
                        } else {
                            Self::ArticleId { start }
                        })
                    }
                    "Z77" | "Z94" => {
                        let edition = match (ahb.release.as_str(), ahb.ahb_version.as_str()) {
                            ("2.0e", "2.0f") => ConfigurationList::V1_3c,
                            ("2.1", "2.1") => ConfigurationList::V1_4,
                            _ => return None,
                        };
                        Some(if bgm == "Z77" {
                            Self::Configuration(edition)
                        } else {
                            Self::Technology(edition)
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn condition(self) -> &'static str {
        match self {
            Self::MaBis | Self::HistoricMsb => "941",
            Self::ArticleId { .. } => "942",
            Self::Configuration(_) | Self::Technology(_) => "959",
        }
    }

    pub(super) fn qualifier(self) -> &'static str {
        match self {
            Self::MaBis | Self::HistoricMsb => "Z01",
            Self::ArticleId { .. } | Self::Configuration(_) | Self::Technology(_) => "Z09",
        }
    }

    pub(super) fn example(self) -> &'static str {
        match self {
            Self::HistoricMsb => "9990001000798",
            // Codeliste 5.6 Kap. 3.5.1 S. 54 (gMSB and wMSB), and
            // Kap. 3.4.2 S. 51; Konfigurationen 1.4 Kap. 2.1.1 S. 7.
            Self::ArticleId { .. } => "4-02-0-015",
            Self::Technology(_) => "9991000003030-01",
            Self::MaBis | Self::Configuration(_) => {
                formatbedingung::example(self.condition()).expect("registered PRICAT sample")
            }
        }
    }

    pub(super) fn metering_membership(
        self,
        value: &str,
        lists: &super::CodeListRegistry,
        partners: &super::PartnerContext,
    ) -> Result<Option<&'static str>, super::validate::UnknownKind> {
        use super::validate::UnknownKind;

        let Self::ArticleId { start } = self else {
            return Ok(None);
        };
        if !matches!(
            formatbedingung::evaluate("942", value, '.'),
            FormatVerdict::Holds
        ) {
            return Ok(None);
        }
        if !lists.contains(super::CodeListEdition::Articles5_6) {
            return Err(UnknownKind::MissingCodeList);
        }
        let Some((role, period, capacity)) = METERING_ARTICLES.lines().find_map(|line| {
            let mut fields = line.split('\t');
            if fields.next()? == value {
                Some((fields.next()?, fields.next()?, fields.next()?))
            } else {
                None
            }
        }) else {
            return Ok(Some("is absent from both recipient tables"));
        };
        // Codeliste 5.6 ch. 3.5, pp. 53–56, footnotes 16 and 17 (Berlin midnight).
        let cutoff = datetime!(2025-12-31 23:00);
        let current = match period {
            "always" => true,
            "before-2026" => start < cutoff,
            "from-2026" => start >= cutoff,
            _ => return Err(UnknownKind::Unreadable),
        };
        if !current {
            return Ok(Some(
                "is outside its validity period at the price sheet start",
            ));
        }
        let receiver = partners
            .receiver
            .role
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if receiver.is_some_and(|r| !r.eq_ignore_ascii_case(role)) {
            return Ok(Some(if role == "NB" {
                "is listed only for a Netzbetreiber"
            } else {
                "is listed only for a Lieferant"
            }));
        }
        let required = match capacity {
            "gMSB" => Some(super::MsbCapacity::Grundzustaendig),
            "wMSB" => Some(super::MsbCapacity::Wettbewerblich),
            "either" => None,
            _ => return Err(UnknownKind::Unreadable),
        };
        if let (Some(expected), Some(actual)) = (required, partners.sender_msb_capacity)
            && expected != actual
        {
            return Ok(Some(if capacity == "gMSB" {
                "requires a grundzuständiger MSB"
            } else {
                "requires a wettbewerblicher MSB"
            }));
        }
        if receiver.is_none() || (required.is_some() && partners.sender_msb_capacity.is_none()) {
            return Err(UnknownKind::MissingContext);
        }
        Ok(None)
    }

    pub(super) fn violation(
        self,
        value: &str,
        lists: &super::CodeListRegistry,
    ) -> Result<Option<(String, String)>, &'static str> {
        let id = self.condition();
        let reason = match self {
            Self::MaBis | Self::HistoricMsb => {
                // Codeliste 5.6 ch. 2, p. 9, footnote 1 specifies the BDEW check digit.
                if !rubo4e::identifiers::MarktpartnerId::new(value)
                    .is_ok_and(|number| number.has_valid_bdew_check_digit())
                {
                    return Ok(Some((
                        id.into(),
                        "requires 13 digits with a BDEW check digit".into(),
                    )));
                }
                let (column, condition) = if matches!(self, Self::MaBis) {
                    ("MaBiS", "39")
                } else {
                    ("H", "40")
                };
                if !lists.contains(super::CodeListEdition::Articles5_6) {
                    return Err(condition);
                }
                let entry = ARTICLES
                    .lines()
                    .filter_map(|row| row.split_once('\t'))
                    .find(|(number, _)| *number == value);
                let source = "BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, chapter 2";
                match entry {
                    Some((_, actual)) if actual == column => return Ok(None),
                    Some(_) => format!("is absent from column {column} of {source}"),
                    None => format!("is absent from {source}"),
                }
            }
            Self::ArticleId { .. } | Self::Configuration(_) | Self::Technology(_) => {
                if let FormatVerdict::Violated(reason) = formatbedingung::evaluate(id, value, '.') {
                    return Ok(Some((id.into(), reason)));
                }
                let (edition, technology) = match self {
                    Self::Configuration(list) => (list, false),
                    Self::Technology(list) => (list, true),
                    _ => return Ok(None),
                };
                // PRICAT AHB 2.1 ch. 4.1 p. 10: [71] is an independent alternative.
                if technology && value == "9991000003030-01" {
                    return Ok(None);
                }
                if !lists.contains(super::CodeListEdition::Articles5_6) {
                    return Err("46");
                }
                let Some((code, suffix)) = value.split_once('-') else {
                    return Ok(None);
                };
                // BDEW article catalogue 5.6 ch. 3.4.1–2, pp. 49–51.
                if suffix == "00" || (!technology && !matches!(suffix, "01" | "02" | "03")) {
                    return Ok(Some((
                        "46".into(),
                        "has an invalid price differentiation for this price sheet".into(),
                    )));
                }
                if !lists.contains(edition.edition()) {
                    return Err(if technology { "70" } else { "46" });
                }
                let products = match edition {
                    ConfigurationList::V1_3c => {
                        include_str!("../../profiles/pricat-products-1.3c.tsv")
                    }
                    ConfigurationList::V1_4 => {
                        include_str!("../../profiles/pricat-products-1.4.tsv")
                    }
                };
                let kind = products
                    .lines()
                    .filter_map(|row| row.split_once('\t'))
                    .find(|(number, _)| *number == code)
                    .map(|(_, kind)| kind);
                if technology && kind != Some("T") {
                    return Ok(Some((
                        "70".into(),
                        "does not name a technology-change product or the fixed failure article"
                            .into(),
                    )));
                }
                if !technology && !matches!(kind, Some("M" | "K")) {
                    return Ok(Some((
                        "46".into(),
                        "does not name a measurement or configuration product".into(),
                    )));
                }
                return Ok(None);
            }
        };
        Ok(Some((id.into(), reason)))
    }
}

/// The one header DTM+157 applies to every item in the price sheet (PRICAT AHB 2.1, p. 8).
pub(super) fn z32_article_shape(segments: &[Segment<'_>], modern: bool) -> Option<bool> {
    let bgm = unique(
        segments
            .iter()
            .take_while(|s| s.tag != "PGI")
            .filter(|s| s.tag == "BGM"),
    )?;
    if bgm.component_str(0, 0)? != "Z32" {
        return Some(false);
    }
    let mut shapes = segments.iter().filter(|s| s.tag == "LIN").map(|s| {
        let value = s.component_str(2, 0)?;
        if value.len() == 13 && value.bytes().all(|b| b.is_ascii_digit()) {
            Some(false)
        } else {
            matches!(
                formatbedingung::evaluate("942", value, '.'),
                FormatVerdict::Holds
            )
            .then_some(true)
        }
    });
    let first = shapes.next()??;
    shapes
        .all(|shape| shape == Some(first))
        .then_some(first == modern)
}

#[cfg(all(test, feature = "pricat"))]
mod tests {
    use crate::profile::validate::bars_sending;
    use crate::profile::{CodeListRegistry, SkeletonParties};
    use crate::{MessageType, Pruefidentifikator, ReleaseRegistry};
    use edifact::Element;

    #[test]
    fn the_published_list_and_the_use_column_are_independent_requirements() {
        use rubo4e::identifiers::MarktpartnerId;
        // Codeliste 5.6 Kap. 2 S. 9, footnote 1.
        let unknown = MarktpartnerId::from_base("999000100001").unwrap();
        assert_eq!(unknown.as_ref(), "9990001000011");
        assert!(
            super::PricatLineFormat::MaBis
                .violation(unknown.as_ref(), CodeListRegistry::published())
                .unwrap()
                .is_some()
        );
        for row in super::ARTICLES.lines() {
            let (number, column) = row.split_once('\t').unwrap();
            assert!(
                MarktpartnerId::new(number)
                    .unwrap()
                    .has_valid_bdew_check_digit(),
                "{number}"
            );
            assert_eq!(
                super::PricatLineFormat::MaBis
                    .violation(number, CodeListRegistry::published())
                    .unwrap()
                    .is_none(),
                column == "MaBiS"
            );
            assert_eq!(
                super::PricatLineFormat::HistoricMsb
                    .violation(number, CodeListRegistry::published())
                    .unwrap()
                    .is_none(),
                column == "H"
            );
        }
    }

    #[test]
    fn only_a_catalogue_dependent_line_requires_the_selected_article_edition() {
        use crate::profile::CodeListEdition;
        use crate::{EdiEnergyMessage, Platform};

        let mabis = include_str!("../../tests/fixtures/pricat/valid/pid_27001_2_1.edi");
        let current = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi");
        let historic = current
            .replace("BGM+Z77", "BGM+Z32")
            .replace("202609302200", "202312312259")
            .replace("9991000000044-01:Z09", "9990001000798:Z01");
        for (wire, release, selector, valid, invalid) in [
            (mabis, "2.1", "39", "9990001000805", "9990001000798"),
            (
                historic.as_str(),
                "2.0e",
                "40",
                "9990001000798",
                "9990001000805",
            ),
            (current, "2.0e", "", "9991000000044-01", "bad"),
        ] {
            for target in ["2.0e", "2.1"] {
                let wire = wire.replace(&format!(":UN:{release}'"), &format!(":UN:{target}'"));
                for available in [true, false] {
                    let registry =
                        ReleaseRegistry::new(ReleaseRegistry::global().all_profiles().to_vec())
                            .with_code_lists(CodeListRegistry::new(
                                available.then_some(CodeListEdition::Articles5_6),
                            ));
                    let platform = Platform::new(registry);
                    for (number, valid_value, malformed) in [
                        (valid, true, false),
                        (invalid, false, false),
                        ("9990001000800", false, true),
                    ] {
                        let message = platform
                            .parse(wire.replace(valid, number).as_bytes())
                            .unwrap();
                        let report = platform
                            .validate_against(&message, message.detect_release().unwrap())
                            .unwrap();
                        let unavailable = !selector.is_empty() && !available && !malformed;
                        assert_eq!(
                            report
                                .iter_issues()
                                .any(|issue| issue.context_get("missing_code_list")
                                    == Some(selector)),
                            unavailable
                        );
                        assert_eq!(
                            report
                                .iter_issues()
                                .any(|issue| issue.rule_id().is_some_and(|id| id
                                    .starts_with("FMT-")
                                    && id.contains("-LIN-7140-"))),
                            !valid_value && !unavailable
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn metering_articles_follow_the_recipient_and_price_sheet_start_in_both_editions() {
        use crate::profile::{CodeListEdition, PartnerContext};
        use crate::{EdiEnergyMessage, Platform};

        let template = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace("BGM+Z77", "BGM+Z32");
        for target in ["2.0e", "2.1"] {
            for available in [true, false] {
                let registry =
                    ReleaseRegistry::new(ReleaseRegistry::global().all_profiles().to_vec())
                        .with_code_lists(CodeListRegistry::new(
                            available.then_some(CodeListEdition::Articles5_6),
                        ));
                let platform = Platform::new(registry);
                for (id, role, start, listed) in [
                    ("4-02-0-015", Some("LF"), "202609302200", true),
                    ("4-02-0-015", Some("NB"), "202609302200", false),
                    ("4-03-0-015", Some("NB"), "202609302200", true),
                    ("4-03-0-015", Some("LF"), "202609302200", false),
                    ("4-02-0-020", None, "202609302200", false),
                    ("4-02-0-015", None, "202609302200", true),
                    ("4-02-0-012", Some("LF"), "202512302300", true),
                    ("4-02-0-013", Some("LF"), "202512302300", true),
                    ("4-03-0-011", Some("NB"), "202512302300", true),
                    ("4-03-0-012", Some("NB"), "202512302300", true),
                    ("4-02-0-012", Some("LF"), "202512312259", true),
                    ("4-02-0-012", None, "202512312300", false),
                    ("4-02-0-013", Some("LF"), "202512312259", true),
                    ("4-02-0-013", Some("LF"), "202512312300", false),
                    ("4-03-0-011", Some("NB"), "202512312259", true),
                    ("4-03-0-011", Some("NB"), "202512312300", false),
                    ("4-02-0-024", Some("LF"), "202512312259", false),
                    ("4-02-0-024", Some("LF"), "202512312300", true),
                    ("4-03-0-012", Some("NB"), "202512312259", true),
                    ("4-03-0-012", Some("NB"), "202512312300", false),
                    ("4-03-0-015", Some("NB"), "202512312259", false),
                    ("4-03-0-015", Some("NB"), "202512312300", true),
                ] {
                    let wire = template
                        .replace(":UN:2.0e'", &format!(":UN:{target}'"))
                        .replace("202609302200", start)
                        .replace("9991000000044-01", id);
                    let message = platform.parse(wire.as_bytes()).unwrap();
                    let mut partners =
                        PartnerContext::from_roles(Some("MSB".into()), role.map(str::to_owned));
                    partners.sender_msb_capacity =
                        Some(crate::profile::MsbCapacity::Grundzustaendig);
                    let report = message
                        .validate_on_date_using(time::Date::MAX, &partners, platform.registry())
                        .unwrap();
                    let fails = report.errors().iter().any(|issue| {
                        issue
                            .rule_id()
                            .is_some_and(|rule| rule.ends_with("-LIN-7140-CODE"))
                    });
                    assert_eq!(
                        fails,
                        available && !listed,
                        "{target} {id} {role:?} {start}"
                    );
                    let off_midnight = start == "202512312259";
                    assert_eq!(
                        report
                            .sending_refusals()
                            .any(|issue| issue.rule_id().is_some_and(|id| id.ends_with("-UB1"))),
                        off_midnight
                    );
                    assert_eq!(report.is_sendable(), !fails && !off_midnight);
                    for (cause, expected) in [
                        ("missing_code_list", !available),
                        ("missing_context", available && listed && role.is_none()),
                    ] {
                        assert_eq!(
                            report
                                .infos()
                                .iter()
                                .any(|i| i.context_get(cause) == Some("45")),
                            expected,
                            "{cause} {id}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn only_a_restricted_lf_row_needs_the_senders_capacity() {
        use crate::EdiEnergyMessage;
        use crate::profile::{
            MsbCapacity::{Grundzustaendig, Wettbewerblich},
            PartnerContext,
        };

        let template = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace("BGM+Z77", "BGM+Z32");
        for release in ["2.0e", "2.1"] {
            for (id, capacity, role, rejected, missing) in [
                ("4-02-0-021", Some(Wettbewerblich), Some("LF"), false, false),
                ("4-02-0-021", Some(Grundzustaendig), None, true, false),
                ("4-02-0-021", None, Some("LF"), false, true),
                (
                    "4-02-0-001",
                    Some(Grundzustaendig),
                    Some("LF"),
                    false,
                    false,
                ),
                ("4-02-0-001", Some(Wettbewerblich), Some("LF"), true, false),
                ("4-02-0-001", None, Some("LF"), false, true),
                ("4-02-0-015", None, Some("LF"), false, false),
                ("4-03-0-001", None, Some("NB"), false, false),
                ("4-02-0-001", None, Some("NB"), true, false),
            ] {
                let wire = template
                    .replace(":UN:2.0e'", &format!(":UN:{release}'"))
                    .replace("9991000000044-01", id);
                let mut facts =
                    PartnerContext::from_roles(Some("MSB".into()), role.map(str::to_owned));
                facts.sender_msb_capacity = capacity;
                let report = crate::parse(wire.as_bytes())
                    .unwrap()
                    .validate_on_date_with_partners(time::Date::MAX, &facts)
                    .unwrap();
                let refusal = report
                    .errors()
                    .iter()
                    .find(|i| i.context_get("condition") == Some("45"));
                assert_eq!(refusal.is_some(), rejected, "{id} {capacity:?}");
                if let Some(issue) = refusal {
                    assert_eq!(issue.segment_tag(), Some("LIN"));
                    assert_eq!(issue.context_get("de"), Some("7140"));
                    assert_eq!(issue.element_index, Some(2));
                }
                assert_eq!(report.is_sendable(), !rejected);
                assert_eq!(
                    report
                        .infos()
                        .iter()
                        .any(|i| i.context_get("missing_context") == Some("45")),
                    missing
                );
            }
        }
    }

    #[test]
    fn membership_is_attributed_to_its_own_line_and_syntax_survives_an_omitted_list() {
        use crate::profile::PartnerContext;
        use crate::{EdiEnergyMessage, Platform};

        let template = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace("BGM+Z77", "BGM+Z32");
        let facts = PartnerContext::from_roles(Some("MSB".into()), Some("LF".into()));
        for release in ["2.0e", "2.1"] {
            let template = template.replace(":UN:2.0e'", &format!(":UN:{release}'"));
            let wire = template
                .replace("9991000000044-01", "4-02-0-015")
                .replace("UNT+12", "LIN+2++4-03-0-001:Z09'\nPRI+CAL:1000'\nUNT+14");
            let report = crate::parse(wire.as_bytes())
                .unwrap()
                .validate_on_date_with_partners(time::Date::MAX, &facts)
                .unwrap();
            let failures: Vec<_> = report
                .errors()
                .iter()
                .filter(|i| i.context_get("condition") == Some("45"))
                .collect();
            assert_eq!(failures.len(), 1);
            assert!(failures[0].message.contains("4-03-0-001"));
            let platform = Platform::new(
                ReleaseRegistry::new(ReleaseRegistry::global().all_profiles().to_vec())
                    .with_code_lists(CodeListRegistry::new([])),
            );
            let malformed = template.replace("9991000000044-01", "4-02-0-15");
            let report = platform
                .validate(&platform.parse(malformed.as_bytes()).unwrap())
                .unwrap();
            assert!(report.sending_refusals().any(|issue| {
                issue
                    .rule_id()
                    .is_some_and(|id| id.ends_with("-LIN-7140-942"))
            }));
            assert!(
                !report
                    .infos()
                    .iter()
                    .any(|i| i.context_get("missing_code_list") == Some("45"))
            );
        }
    }

    #[test]
    fn product_articles_match_the_sheet_edition_and_differentiation() {
        use crate::EdiEnergyMessage;
        let template = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi");
        for release in ["2.0e", "2.1"] {
            for (sheet, article, accepted) in [
                ("Z77", "9991000000044-03", true),
                ("Z77", "9991000000044-04", false),
                ("Z77", "9991000002305-01", false),
                ("Z94", "9991000002305-02", true),
                ("Z94", "9991000002305-00", false),
                ("Z94", "9991000000044-01", false),
                ("Z94", "9991000003030-01", true),
                ("Z94", "9991000003030-02", false),
                ("Z94", "9991000002454-02", release == "2.0e"),
            ] {
                let wire = template
                    .replace("BGM+Z77", &format!("BGM+{sheet}"))
                    .replace(":UN:2.0e'", &format!(":UN:{release}'"))
                    .replace("9991000000044-01", article);
                let wire = if sheet == "Z94" && !article.ends_with("-01") {
                    wire.replace("PRI+CAL:1000'", "PRI+CAL:1000'RNG+10+H87:0'")
                        .replace("UNT+12", "UNT+13")
                } else {
                    wire
                };
                let report = crate::parse(wire.as_bytes()).unwrap().validate().unwrap();
                assert_eq!(
                    report.is_sendable(),
                    accepted,
                    "{release} {sheet} {article}: {:?}",
                    report.errors()
                );
                if !accepted {
                    assert!(
                        report
                            .sending_refusals()
                            .any(|issue| issue.segment_tag() == Some("LIN")
                                && issue.element_index == Some(2))
                    );
                }
            }
        }
        let format = super::PricatLineFormat::Technology(super::ConfigurationList::V1_4);
        let empty = CodeListRegistry::new([]);
        assert_eq!(format.violation("9991000003030-01", &empty), Ok(None));
        assert_eq!(format.violation("9991000002305-01", &empty), Err("46"));
        let articles = CodeListRegistry::new([crate::profile::CodeListEdition::Articles5_6]);
        assert_eq!(format.violation("9991000002305-01", &articles), Err("70"));
    }

    #[test]
    fn release_and_price_sheet_select_the_format_of_each_line() {
        const BEFORE: &str = "202312312259+00";
        const AT: &str = "202312312300+00";
        const AFTER: &str = "202312312301+00";
        let profiles: Vec<_> = ReleaseRegistry::global()
            .profiles_for(MessageType::Pricat)
            .collect();
        assert_eq!(profiles.len(), 2);
        for profile in profiles {
            for (pid, bgm, start, valid, invalid, expected) in [
                (27001, "Z04", "", "9990001000631", "9990001000798", "941"),
                (27001, "Z04", "", "9990001000805", "9990001000011", "941"),
                (
                    27002,
                    "Z32",
                    BEFORE,
                    "9990001000798",
                    "9990001000631",
                    "941",
                ),
                (27002, "Z32", BEFORE, "9990001000863", "4-02-0-015", "941"),
                (27002, "Z32", AT, "4-02-0-015", "9990001000798", "942"),
                (27002, "Z32", AFTER, "4-02-0-015", "9990001000863", "942"),
                (
                    27002,
                    "Z77",
                    "202610010000+00",
                    "9991000000044-01",
                    "9990001000798",
                    "959",
                ),
                (
                    27002,
                    "Z94",
                    BEFORE,
                    "9991000003030-01",
                    "4-02-0-015",
                    "959",
                ),
            ] {
                let af = profile.anwendungsfall(pid).unwrap();
                let mut segs = profile.skeleton(af, &SkeletonParties::default());
                for s in &mut segs {
                    if s.tag == "BGM" {
                        s.elements[0] = Element::of(&[bgm]).into_owned();
                    } else if s.tag == "DTM" && s.component_str(0, 0) == Some("157") {
                        s.elements[0] = Element::of(&["157", start, "303"]).into_owned();
                    }
                }
                let line = segs.iter().position(|s| s.tag == "LIN").unwrap();
                for (value, refused) in [(valid, false), (invalid, true)] {
                    let qualifier = if expected == "941" { "Z01" } else { "Z09" };
                    segs[line].elements[2] = Element::of(&[value, qualifier]).into_owned();
                    let findings: Vec<_> = profile
                        .validate(&segs, Pruefidentifikator::new(pid).ok())
                        .into_iter()
                        .filter(|issue| {
                            issue.rule_id().is_some_and(|id| {
                                id.starts_with("FMT-") && id.contains("-LIN-7140-")
                            })
                        })
                        .collect();
                    assert_eq!(
                        findings.len(),
                        usize::from(refused),
                        "{pid} {bgm} {start} {value}: {findings:?}"
                    );
                    if refused {
                        assert!(findings[0].rule_id().unwrap().ends_with(expected));
                        assert!(bars_sending(&findings[0]));
                    }
                }
                // The selected representation fixes DE7143 as well. A seed that
                // states another qualifier keeps it and receives the finding.
                let wrong = if expected == "941" { "Z09" } else { "Z01" };
                segs[line].elements[2] = Element::of(&[valid, wrong]).into_owned();
                assert!(
                    profile
                        .validate(&segs, Pruefidentifikator::new(pid).ok())
                        .iter()
                        .any(|issue| issue
                            .rule_id()
                            .is_some_and(|id| id.ends_with("-LIN-7143-CODE")))
                );
                segs[line].elements[2] = Element::of::<&str>(&[]).into_owned();
                assert_completed_line(
                    profile,
                    af,
                    &segs,
                    if expected == "941" { "Z01" } else { "Z09" },
                );
            }
        }
    }

    fn assert_completed_line(
        profile: &crate::profile::Profile,
        af: &super::super::model::Anwendungsfall,
        segs: &[edifact::OwnedSegment],
        qualifier: &str,
    ) {
        let completion = profile.completion(segs, af, &SkeletonParties::default());
        let generated_line = completion.segments.iter().find(|s| s.tag == "LIN").unwrap();
        assert_eq!(generated_line.component_str(2, 1), Some(qualifier));
        let generated = generated_line
            .component_str(2, 0)
            .expect("selected Preisblatt requires an article number or Artikel-ID");
        assert!(
            super::PricatLineFormat::select(&profile.ahb, af.pid, segs)
                .unwrap()
                .violation(generated, CodeListRegistry::published())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn parsed_messages_keep_their_registry_until_an_explicit_context_overrides_it() {
        use crate::{AnyMessage, EdiEnergyMessage, Platform};
        let platform = Platform::new(
            ReleaseRegistry::new(ReleaseRegistry::global().all_profiles().to_vec())
                .with_code_lists(CodeListRegistry::new([])),
        );
        let wire = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace("BGM+Z77", "BGM+Z32")
            .replace("9991000000044-01", "4-02-0-020");
        let context =
            Platform::with_all_profiles().process_context(time::macros::date!(2026 - 04 - 01));
        let input = wire.as_bytes();
        for msg in [
            platform.parse(input).unwrap(),
            platform.parse_interchange(input).next().unwrap().unwrap(),
            platform
                .parse_interchange_full(input)
                .unwrap()
                .messages
                .remove(0)
                .message,
        ] {
            let report = msg.validate_on_date(context.date()).unwrap();
            assert!(
                report
                    .infos()
                    .iter()
                    .any(|issue| issue.context_get("missing_code_list") == Some("45"))
            );
            let overridden = msg.validate_with_context(&context).unwrap();
            assert!(
                overridden
                    .errors()
                    .iter()
                    .any(|issue| issue.context_get("condition") == Some("45"))
            );
            let AnyMessage::Pricat(typed) = msg else {
                panic!("expected PRICAT")
            };
            assert!(
                typed
                    .validate()
                    .unwrap()
                    .infos()
                    .iter()
                    .any(|issue| issue.context_get("missing_code_list") == Some("45"))
            );
        }
    }

    #[test]
    fn an_unusable_price_sheet_start_cannot_refuse_the_line_under_condition_45() {
        use crate::EdiEnergyMessage;
        let template = include_str!("../../tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace("BGM+Z77", "BGM+Z32")
            .replace("9991000000044-01", "4-02-0-020");
        for release in ["2.0e", "2.1"] {
            let wire = template.replace(":UN:2.0e'", &format!(":UN:{release}'"));
            for (header, count) in [("", "UNT+11"), ("DTM+157:202602310000?+00:303'", "UNT+12")] {
                let wire = wire
                    .replace("DTM+157:202609302200?+00:303'", header)
                    .replace("UNT+12", count);
                let report = crate::parse(wire.as_bytes()).unwrap().validate().unwrap();
                assert!(
                    !report
                        .iter_issues()
                        .any(|issue| issue.context_get("condition") == Some("45"))
                );
            }
        }
    }

    #[test]
    fn an_ambiguous_header_or_invalid_cutover_date_leaves_the_article_format_undecided() {
        let profile = ReleaseRegistry::global()
            .profiles_for(MessageType::Pricat)
            .next()
            .unwrap();
        let af = profile.anwendungsfall(27002).unwrap();
        let mut segs = profile.skeleton(af, &SkeletonParties::default());
        segs.iter_mut().find(|s| s.tag == "BGM").unwrap().elements[0] =
            Element::of(&["Z32"]).into_owned();
        let dtm = segs
            .iter()
            .position(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("157"))
            .unwrap();
        for pos in [dtm, segs.iter().position(|s| s.tag == "BGM").unwrap()] {
            let mut conflicting = segs[pos].clone();
            conflicting.elements[0] = if pos == dtm {
                Element::of(&["157", "202312312259+00", "303"]).into_owned()
            } else {
                Element::of(&["Z77"]).into_owned()
            };
            segs.insert(pos, conflicting);
            assert!(super::PricatLineFormat::select(&profile.ahb, af.pid, &segs).is_none());
            segs.remove(pos);
        }
        for (value, format) in [
            ("202302312300+00", "303"),
            ("202312312300+01", "303"),
            ("202312312300+00", "102"),
        ] {
            segs[dtm].elements[0] = Element::of(&["157", value, format]).into_owned();
            assert!(super::PricatLineFormat::select(&profile.ahb, af.pid, &segs).is_none());
        }
        segs.remove(dtm);
        assert!(super::PricatLineFormat::select(&profile.ahb, af.pid, &segs).is_none());
    }
}
