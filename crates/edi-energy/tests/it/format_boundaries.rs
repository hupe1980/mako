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
