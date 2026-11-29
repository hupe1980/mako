//! PRICAT LIN DE7140, PRICAT AHB 2.0f Kap. 5.1 S. 11 and 2.1 Kap. 4.1 S. 10.

use edifact::Segment;
use time::PrimitiveDateTime;
use time::macros::{datetime, format_description};

use super::formatbedingung::{self, FormatVerdict};
use super::model::AhbProfile;

// BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, consolidated 30.09.2025,
// Kap. 2 S. 5–9. Columns are the wire number and its use in MaBiS or H.
// The seven X⁷ entries in H cover the pre-2024 Z32 branch.
const ARTICLES: &str = include_str!("../../profiles/article-numbers-5.6.tsv");

#[derive(Clone, Copy)]
pub(super) enum PricatLineFormat {
    MaBis,
    HistoricMsb,
    ArticleId,
    Configuration,
    Technology,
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
                            Self::ArticleId
                        })
                    }
                    "Z77" => Some(Self::Configuration),
                    "Z94" => Some(Self::Technology),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn condition(self) -> &'static str {
        match self {
            Self::MaBis | Self::HistoricMsb => "941",
            Self::ArticleId => "942",
            Self::Configuration | Self::Technology => "959",
        }
    }

    pub(super) fn qualifier(self) -> &'static str {
        match self {
            Self::MaBis | Self::HistoricMsb => "Z01",
            Self::ArticleId | Self::Configuration | Self::Technology => "Z09",
        }
    }

    pub(super) fn example(self) -> &'static str {
        match self {
            Self::HistoricMsb => "9990001000798",
            // Codeliste 5.6 Kap. 3.5.1 S. 54 (gMSB and wMSB), and
            // Kap. 3.4.2 S. 51; Konfigurationen 1.4 Kap. 2.1.1 S. 7.
            Self::ArticleId => "4-02-0-015",
            Self::Technology => "9991000003030-01",
            Self::MaBis | Self::Configuration => {
                formatbedingung::example(self.condition()).expect("registered PRICAT sample")
            }
        }
    }

    pub(super) fn violation(self, value: &str) -> Option<(String, String)> {
        let id = self.condition();
        let reason = match self {
            Self::MaBis | Self::HistoricMsb => {
                let column = if matches!(self, Self::MaBis) {
                    "MaBiS"
                } else {
                    "H"
                };
                let entry = ARTICLES
                    .lines()
                    .filter_map(|row| row.split_once('\t'))
                    .find(|(number, _)| *number == value);
                let source = "BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, chapter 2";
                match entry {
                    Some((_, actual)) if actual == column => return None,
                    Some(_) => format!("is absent from column {column} of {source}"),
                    None => format!("is absent from {source}"),
                }
            }
            Self::ArticleId | Self::Configuration | Self::Technology => {
                match formatbedingung::evaluate(id, value, '.') {
                    FormatVerdict::Violated(reason) => reason,
                    _ => return None,
                }
            }
        };
        Some((id.into(), reason))
    }
}

fn unique<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

#[cfg(all(test, feature = "pricat"))]
mod tests {
    use crate::profile::SkeletonParties;
    use crate::profile::validate::bars_sending;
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
                .violation(unknown.as_ref())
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
                super::PricatLineFormat::MaBis.violation(number).is_none(),
                column == "MaBiS"
            );
            assert_eq!(
                super::PricatLineFormat::HistoricMsb
                    .violation(number)
                    .is_none(),
                column == "H"
            );
        }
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
                .violation(generated)
                .is_none()
        );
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
