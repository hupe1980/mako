//! Boundary witnesses for the registered value checks. The catalogue drives the coverage check.

use edi_energy::profile::formatbedingung::{self, FormatVerdict};
use proptest::prelude::*;

pub(super) fn witnesses(id: &str, digit: u8, year: u16, mark: char) -> (String, String) {
    let digits = |n: usize| char::from(b'0' + digit).to_string().repeat(n);
    let fractions = |n| {
        let whole = digits(1);
        let at = if n == 0 {
            whole.clone()
        } else {
            format!("{whole}{mark}{}", digits(n))
        };
        (at, format!("{whole}{mark}{}", digits(n + 1)))
    };
    let shape = |parts: &[usize]| {
        let good = parts
            .iter()
            .map(|n| digits(*n))
            .collect::<Vec<_>>()
            .join("-");
        (good.clone(), format!("{good}0"))
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    let dtm = |month_day: &str, time: &str| {
        (
            format!("{year}{month_day}{time}+00"),
            format!("{year}{month_day}1200+00"),
        )
    };
    match id {
        "902" | "909" => pair("0", "-1"),
        "903" => pair("1", "2"),
        "908" => pair("1", "0"),
        "910" => (digits(2), format!("{}x", digits(2))),
        "913" => {
            if digit.is_multiple_of(2) {
                pair("99999", "100000")
            } else {
                pair("1", "0")
            }
        }
        "914" => (format!("0{mark}{}", digits(1)), "0".into()),
        "915" => (format!("1{mark}{}", digits(1)), "1".into()),
        "926" => pair("0", "-1"),
        "927" => pair("-1", "0"),
        "929" => pair("1000", "999"),
        "938" => pair("10", "11"),
        "955" => pair("99", "100"),
        "963" => pair("100", "101"),
        "968" => pair("0", "1"),
        "969" => pair("1", "2"),
        "906" => fractions(3),
        "907" => fractions(4),
        "912" => fractions(6),
        "925" => fractions(5),
        "930" => fractions(2),
        "937" => fractions(0),
        "946" => fractions(11),
        "917" => (digits(4), digits(5)),
        "962" => (digits(6), digits(7)),
        "942" => shape(&[1, 2, 1, 3]),
        "943" => shape(&[1, 2, 1]),
        "948" => shape(&[1, 2, 1, 8, 2]),
        "949" => shape(&[1, 2, 1, 8, 2, 1]),
        "957" => shape(&[1, 2, 1, 8]),
        "959" => shape(&[13, 2]),
        "904" => (digits(16), digits(15)),
        "905" => (digits(3), digits(4)),
        "970" => (digits(17), digits(18)),
        "932" => dtm("0701", "2200"),
        "933" => dtm("0101", "2300"),
        "934" => dtm("0701", "0400"),
        "935" => dtm("0101", "0500"),
        "947" => dtm("1231", "2300"),
        "UB1" | "UB3" if digit.is_multiple_of(2) => dtm("0701", "2200"),
        "UB1" | "UB3" => dtm("0101", "2300"),
        "UB2" if digit.is_multiple_of(2) => dtm("0701", "0400"),
        "UB2" => dtm("0101", "0500"),
        "931" => (format!("{year}12312300+00"), format!("{year}12312300+01")),
        "964" => (format!("0{digit}00"), format!("{digit}00")),
        "965" => pair("2359", "2360"),
        "918" => (format!("A{digit}"), format!("a{digit}")),
        "939" => (format!("a{digit}@b.de"), format!("a{digit}@bde")),
        "940" => (format!("+49{digit}"), format!("49{digit}")),
        "952" => (
            format!("7ELS96{}", digits(8)),
            format!("7ELSFF{}", digits(8)),
        ),
        "922" | "950" | "951" | "953" | "960" | "961" => {
            let good = formatbedingung::example(id).unwrap();
            (good.to_owned(), format!("{good}{digit}"))
        }
        other => panic!("missing boundary strategy for [{other}]"),
    }
}

proptest! {
    #[test]
    fn every_registered_format_checks_its_boundary(digit in 1u8..=9, year in 2020u16..=2040, comma in any::<bool>()) {
        let mark = if comma { ',' } else { '.' };
        for &id in formatbedingung::REGISTERED {
            if matches!(id, "911" | "941") {
                prop_assert_eq!(formatbedingung::evaluate(id, &year.to_string(), mark), FormatVerdict::ContextRequired);
                continue;
            }
            let (good,bad) = witnesses(id, digit, year, mark);
            prop_assert_eq!(formatbedingung::evaluate(id, &good, mark), FormatVerdict::Holds, "[{}] {}", id, good);
            prop_assert!(matches!(formatbedingung::evaluate(id, &bad, mark), FormatVerdict::Violated(_)), "[{}] {}", id, bad);
        }
    }
}

/// `[209]` reads the DE 2379 of the DTM it stands on: a Kündigungstermin is
/// `MMDD` under `106` and a day boundary under `303` (UTILMD AHB Strom 2.2
/// Kap. 10.1, S. 672, `X [UB1] ∧ [209]`; UTILMD MIG Strom S2.2 S. 54), so the
/// zone is asked of the second alone.
#[cfg(feature = "utilmd")]
#[test]
fn a_kuendigungstermin_is_checked_in_the_format_it_states() {
    use edi_energy::EdiEnergyMessage as _;
    let refusals = |termin: &str| {
        let wire =
            include_str!("../fixtures/utilmd/valid/beispiel_55041_ablehnung_kuendigung_msb.edi")
                .replace("S2.1", "S2.2")
                .replace(
                    "STS+7++E03'",
                    &format!(
                        "DTM+157:202704292200?+00:303'DTM+Z01:03MT:Z01'DTM+Z10:{termin}'STS+7++E03'"
                    ),
                )
                .replace("STS+E01++E11:S_0054'", "STS+E01++Z12:S_0054'")
                .replace("UNT+12+", "UNT+15+");
        let report = edi_energy::parse(wire.as_bytes())
            .unwrap()
            .validate_on_date(time::macros::date!(2026 - 10 - 02))
            .unwrap();
        report
            .sending_refusals()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(refusals("0501:106"), Vec::<String>::new());
    assert_eq!(refusals("202704302200?+00:303"), Vec::<String>::new());
    let wrong = refusals("202704301200?+00:303");
    assert!(wrong.iter().any(|r| r.contains("UB1")), "{wrong:?}");
}
