#![cfg(feature = "utilmd-input")]
//! The structures and Objektcodes are the published „Verbrauch mit einer
//! Messlokation (Standard)" (Codeliste der Lokationsbündelstrukturen 1.0,
//! Kap. 4.2, S. 19).

use mako_markt::domain::Lokationstyp;
use mako_markt::lokationsbuendel::{
    BuendelAenderung, BuendelFehler, BuendelObjekt, BuendelZeitraum, decode_buendel_aenderung,
};
use time::macros::date;

const MALO: &str = "51238696012";
const MELO: &str = "DE0001234567890123456789012345678";
const STANDARD: &str = "RFF+Z31:9992000000026";

/// 01.01.2027, 00:00 Berlin (MEZ), and 01.07.2027, 00:00 Berlin (MESZ).
const JANUAR: &str = "DTM+Z25:202612312300?+00:303";
const JULI: &str = "DTM+Z25:202706302200?+00:303";

/// A 55173 with the skeleton's header and Vorgang, then `body` — its SG5,
/// SG6 and SG8 segments, each without its terminator.
fn aenderung(body: &[&str]) -> String {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| p.anwendungsfall(55_173).is_some())
        .max_by_key(|p| p.valid_from())
        .unwrap();
    let wire = profile
        .skeleton_interchange(
            profile.anwendungsfall(55_173).unwrap(),
            &edi_energy::profile::SkeletonParties {
                sender: "9900357000004".into(),
                receiver: "9900555000005".into(),
            },
        )
        .unwrap();
    let wire = String::from_utf8(wire).unwrap();
    let (head, rest) = wire.split_once("LOC+").unwrap();
    let (_, tail) = rest.split_once("UNT+").unwrap();
    let (_, tail) = tail.split_once('\'').unwrap();
    let mut message = head.to_owned();
    for segment in body {
        message.push_str(segment);
        message.push('\'');
    }
    let (_, unh) = message.split_once("UNH+").unwrap();
    let count = unh.matches('\'').count() + 1;
    format!("{message}UNT+{count}+1'{tail}")
}

/// One Zeitraum from January: the MaLo and MeLo of the bündel, placed in the
/// standard structure.
fn standard() -> Vec<String> {
    [
        format!("LOC+Z16+{MALO}:::1"),
        format!("LOC+Z17+{MELO}:::1"),
        "RFF+Z49::1".into(),
        JANUAR.into(),
        "SEQ+Z78+1".into(),
        STANDARD.into(),
        "SEQ+Z58+1".into(),
        format!("RFF+Z18:{MALO}"),
        "RFF+Z33:9992000001016".into(),
        "SEQ+Z58+1".into(),
        format!("RFF+Z19:{MELO}"),
        "RFF+Z33:9992000001032".into(),
        format!("RFF+Z16:{MALO}"),
    ]
    .into()
}

fn decode(body: &[String]) -> Result<BuendelAenderung, BuendelFehler> {
    let body: Vec<&str> = body.iter().map(String::as_str).collect();
    let wire = aenderung(&body);
    let edi_energy::AnyMessage::Utilmd(message) = edi_energy::parse(wire.as_bytes()).unwrap()
    else {
        panic!("UTILMD")
    };
    decode_buendel_aenderung(&message)
}

/// `body` with every segment equal to `from` replaced by `to`.
fn mit(body: &[String], from: &str, to: &[&str]) -> Vec<String> {
    assert!(body.iter().any(|s| s == from), "{from} is in the body");
    body.iter()
        .flat_map(|s| {
            if s == from {
                to.iter().map(|t| (*t).to_owned()).collect()
            } else {
                vec![s.clone()]
            }
        })
        .collect()
}

fn objekt(typ: Lokationstyp, id: &str, code: Option<&str>) -> BuendelObjekt {
    BuendelObjekt {
        typ,
        id: id.into(),
        objektcode: code.map(str::to_owned),
    }
}

fn verstoss(result: Result<BuendelAenderung, BuendelFehler>) -> String {
    match result {
        Err(BuendelFehler::Verstoss(why)) => why,
        other => panic!("expected a Verstoss, got {other:?}"),
    }
}

#[test]
fn an_aenderung_places_each_object_by_its_objektcode() {
    assert_eq!(
        decode(&standard()).unwrap(),
        BuendelAenderung {
            zeitraeume: vec![BuendelZeitraum {
                ab: date!(2027 - 01 - 01),
                struktur: Some("9992000000026".into()),
                objekte: vec![
                    objekt(Lokationstyp::Malo, MALO, Some("9992000001016")),
                    objekt(Lokationstyp::Melo, MELO, Some("9992000001032")),
                ],
            }],
        }
    );
}

/// Each Zeitraum keeps its own begin, structure and objects: the standard
/// structure from January, none from July — whose objects are the `SG5 LOC`
/// naming Zeitraum 2 in DE3224.
#[test]
fn each_zeitraum_holds_from_its_own_begin() {
    let mut body = standard();
    body.insert(2, format!("LOC+Z16+{MALO}:::2"));
    let body = mit(
        &body,
        JANUAR,
        &[JANUAR, "DTM+Z26:202706302200?+00:303", "RFF+Z49::2", JULI],
    );
    let mut body = body;
    body.extend(["SEQ+Z78+2".into(), "RFF+Z39".into()]);
    let zeitraeume = decode(&body).unwrap().zeitraeume;
    assert_eq!(
        zeitraeume
            .iter()
            .map(|z| (z.ab, z.struktur.as_deref()))
            .collect::<Vec<_>>(),
        [
            (date!(2027 - 01 - 01), Some("9992000000026")),
            (date!(2027 - 07 - 01), None),
        ]
    );
    assert_eq!(
        zeitraeume[1].objekte,
        [objekt(Lokationstyp::Malo, MALO, None)]
    );
}

/// Under `RFF+Z39` nothing is placed: a `SEQ+Z58` there is refused.
#[test]
fn z39_places_no_object() {
    let body = mit(&standard(), STANDARD, &["RFF+Z39"]);
    assert!(verstoss(decode(&body)).contains("outside a structure"));
}

/// Only the Netzlokation's code may repeat its `RFF+Z33` (condition `[2312]`);
/// one repeated keeps one position, two different ones place nothing.
#[test]
fn an_object_has_one_objektcode() {
    let base = standard()[..6].to_vec();
    let mut nelo = base.clone();
    nelo.extend(
        [
            "SEQ+Z58+1",
            "RFF+Z32:E1234567890",
            "RFF+Z33:9992000001256",
            "RFF+Z33:9992000001256",
        ]
        .map(str::to_owned),
    );
    assert_eq!(
        decode(&nelo).unwrap().zeitraeume[0].objekte,
        [objekt(
            Lokationstyp::Nelo,
            "E1234567890",
            Some("9992000001256")
        )]
    );
    let zwei = mit(
        &standard(),
        "RFF+Z33:9992000001016",
        &["RFF+Z33:9992000001016", "RFF+Z33:9992000001032"],
    );
    assert!(verstoss(decode(&zwei)).contains("Z33"));
}

/// A `SEQ+Z58` belongs to the Zeitraum of a `SEQ+Z78` naming a structure
/// (condition `[335]`), and a `SEQ+Z78` to a `RFF+Z49` Zeitraum (`[22]`).
#[test]
fn a_reference_to_another_zeitraum_is_refused() {
    let mut body = standard();
    body[6] = "SEQ+Z58+2".into();
    assert!(verstoss(decode(&body)).contains("outside a structure"));
    let body = mit(&standard(), "SEQ+Z78+1", &["SEQ+Z78+2"]);
    assert!(verstoss(decode(&body)).contains("refers to no RFF+Z49"));
}

#[test]
fn an_object_without_its_objektcode_is_refused_not_placed() {
    let body = mit(&standard(), "RFF+Z33:9992000001016", &[]);
    assert!(verstoss(decode(&body)).contains("Z33"));
}

#[test]
fn a_group_naming_two_objects_is_refused() {
    let body = mit(
        &standard(),
        "RFF+Z33:9992000001016",
        &[&format!("RFF+Z19:{MELO}"), "RFF+Z33:9992000001016"],
    );
    assert!(verstoss(decode(&body)).contains("one object"));
}

#[test]
fn a_zeitraum_without_its_structure_is_refused() {
    let body = mit(&standard(), STANDARD, &[]);
    assert!(verstoss(decode(&body)).contains("RFF+Z31"));
    let body: Vec<String> = standard()[..4].to_vec();
    assert!(verstoss(decode(&body)).contains("SEQ+Z78"));
}

/// A begin is the UTC instant a German day starts; 00:00 UTC starts none.
#[test]
fn a_begin_that_starts_no_day_is_refused() {
    let body = mit(&standard(), JANUAR, &["DTM+Z25:202701010000?+00:303"]);
    assert!(verstoss(decode(&body)).contains("Zeitraum 1"));
}

/// „Keine Daten" and several structures in one Zeitraum are conformant, and
/// marktd has no record for either: they are held, never refused.
#[test]
fn a_shape_marktd_does_not_record_is_not_a_verstoss() {
    let body = mit(
        &standard(),
        JANUAR,
        &[JANUAR, "DTM+Z26:202706302200?+00:303", "RFF+Z53::2", JULI],
    );
    assert!(matches!(
        decode(&body),
        Err(BuendelFehler::NichtAbgebildet(why)) if why.contains("Z53")
    ));
    let mut body = standard();
    body.extend(["SEQ+Z78+1", "RFF+Z31:9992000000034"].map(str::to_owned));
    assert!(matches!(
        decode(&body),
        Err(BuendelFehler::NichtAbgebildet(why)) if why.contains("several structures")
    ));
}
