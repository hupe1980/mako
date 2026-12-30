//! Guards the hand-written SQL `CHECK` lists against the enums they mirror.
//!
//! A `CHECK` list is opaque text to the compiler, so nothing otherwise ties it to
//! the BO4E enum it reproduces. §42c Energy-Sharing eligibility reads
//! `zaehler_typ`, and a value the enum does not know deserialises to `UNKNOWN`
//! rather than failing, so drift here degrades a delivery point silently.
//!
//! These guards are **structural**: every enum exposes `VARIANTS` / `COUNT` /
//! `from_wire` / `as_wire`, so the CHECK list is proved against the enum itself
//! rather than a hand-maintained magic number.
//!
//! `UNKNOWN` is not admitted. It is BO4E's forward-compatibility catch-all, not
//! a schema variant, and the device `PUT` handlers run
//! `Bo4eStrict::ensure_known_enums` before deriving the column — an
//! unrecognised Zählertyp is a 422 naming the field, so the column never needs
//! to hold one.

use std::collections::BTreeSet;
use std::path::PathBuf;

use rubo4e::current::Zaehlertyp;

fn migration_sql() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations/0001_initial.sql");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Extract the quoted values of the `CHECK (<column> ... IN (...))` list.
///
/// Both spellings the migrations use are accepted: the nullable form
/// `CHECK (col IS NULL OR col IN (…))` and the bare `CHECK (col IN (…))`. A
/// parser that knew only one silently reported "no CHECK list" for every column
/// written the other way, which is a guard that passes by not looking.
fn check_values(sql: &str, column: &str) -> Vec<String> {
    // Collapse whitespace first. The migrations align columns with runs of
    // spaces and wrap long lists over several lines, so an anchor written with
    // single spaces misses `CHECK (von_typ  IN (` by one character — and a
    // missed anchor reads as "no CHECK list", which is a guard that passes by
    // not looking.
    let sql: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let sql = sql.as_str();
    let anchors = [
        format!("CHECK ({column} IS NULL OR {column} IN ("),
        format!("CHECK ({column} IN ("),
    ];
    let (anchor, at) = anchors
        .iter()
        .find_map(|a| sql.find(a.as_str()).map(|i| (a, i)))
        .unwrap_or_else(|| panic!("no CHECK list found for column `{column}`"));
    let start = at + anchor.len();
    let end = start
        + sql[start..]
            .find("))")
            .unwrap_or_else(|| panic!("unterminated CHECK list for `{column}`"));

    sql[start..end]
        .split(',')
        .filter_map(|tok| {
            let t = tok.trim();
            t.strip_prefix('\'')
                .and_then(|t| t.strip_suffix('\''))
                .map(str::to_owned)
        })
        .collect()
}

/// Every `CHECK` list written for `column`, in file order.
///
/// A column name is not unique across tables — `netzebene` constrains `malo`,
/// `nelo` and `melo`'s measurement level — and [`check_values`] returns only the
/// first. Proving one and calling the column guarded would leave the others free
/// to drift, so every occurrence is returned and every occurrence is asserted.
fn all_check_lists(sql: &str, column: &str) -> Vec<Vec<String>> {
    let sql: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let anchors = [
        format!("CHECK ({column} IS NULL OR {column} IN ("),
        format!("CHECK ({column} IN ("),
    ];
    let mut out = Vec::new();
    let mut from = 0usize;
    while from < sql.len() {
        let Some((anchor, at)) = anchors
            .iter()
            .filter_map(|a| sql[from..].find(a.as_str()).map(|i| (a, from + i)))
            .min_by_key(|(_, i)| *i)
        else {
            break;
        };
        let start = at + anchor.len();
        let end = start
            + sql[start..]
                .find("))")
                .unwrap_or_else(|| panic!("unterminated CHECK list for `{column}`"));
        out.push(
            sql[start..end]
                .split(',')
                .filter_map(|tok| {
                    let t = tok.trim();
                    t.strip_prefix('\'')
                        .and_then(|t| t.strip_suffix('\''))
                        .map(str::to_owned)
                })
                .collect(),
        );
        from = end;
    }
    out
}

/// Every value in the `zaehler_typ` CHECK list must be a real BO4E `Zaehlertyp`.
///
/// `from_wire` is the strict parse: it returns `Err` for typos, legacy codes and
/// the literal `"UNKNOWN"`.
#[test]
fn zaehler_typ_check_values_are_real_bo4e_values() {
    let sql = migration_sql();
    let values = check_values(&sql, "zaehler_typ");
    assert!(!values.is_empty(), "CHECK list parsed as empty");

    for v in &values {
        assert!(
            Zaehlertyp::from_wire(v).is_ok(),
            "`{v}` in the zaehler_typ CHECK list is not a real BO4E Zaehlertyp wire value"
        );
    }
}

/// The CHECK list must cover **exactly** the enum — every variant, and nothing
/// stale.
///
/// Proved by set-equality against `Zaehlertyp::VARIANTS` (via `as_wire()`), which
/// is stable for the schema version. When a BO4E
/// release adds or removes a Zaehlertyp this fails with the precise delta — the
/// list needs a deliberate decision, not silent divergence.
#[test]
fn zaehler_typ_check_covers_every_bo4e_variant() {
    let sql = migration_sql();
    let list: BTreeSet<String> = check_values(&sql, "zaehler_typ").into_iter().collect();

    let enum_wire: BTreeSet<String> = Zaehlertyp::VARIANTS
        .iter()
        .map(|v| v.as_wire().to_owned())
        .collect();

    assert_eq!(
        list.len(),
        Zaehlertyp::COUNT,
        "unexpected duplicate(s) in CHECK list"
    );
    let missing: Vec<&String> = enum_wire.difference(&list).collect();
    let extra: Vec<&String> = list.difference(&enum_wire).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "zaehler_typ CHECK list is out of sync with BO4E Zaehlertyp — \
         missing {missing:?}, stale {extra:?}. Reconcile the migration with rubo4e."
    );
}

/// `Zaehlertyp` and `Geraetetyp` disagree on how many `s` belong in
/// "Messsystem" (an upstream BO4E divergence, documented on both enums since
/// rubo4e 0.8); this pins the `Zaehlertyp` spelling to the enum's own `as_wire()`.
#[test]
fn imsys_spelling_is_the_zaehlertyp_one() {
    let sql = migration_sql();
    let values = check_values(&sql, "zaehler_typ");

    // The authoritative spelling comes from the enum itself, not a string literal.
    let canonical = Zaehlertyp::IntelligentesMesssystem.as_wire();
    assert_eq!(
        canonical, "INTELLIGENTES_MESSSYSTEM",
        "Zaehlertyp uses three s"
    );

    assert!(
        values.iter().any(|v| v == canonical),
        "zaehler_typ CHECK list must carry the Zaehlertyp spelling {canonical}"
    );
    assert!(
        !values.iter().any(|v| v == "INTELLIGENTES_MESSYSTEM"),
        "INTELLIGENTES_MESSYSTEM (two s) is the Geraetetyp spelling, not Zaehlertyp"
    );
    assert!(
        !sql.contains("INTELLIGENTESMESSYSTEM"),
        "the underscore-less spelling exists in no BO4E enum"
    );
}

// ── Every BO4E-enum-backed column, not just `zaehler_typ` ────────────────────

/// Prove every `CHECK` list written for `column` is exactly `expected`.
fn assert_check_matches(sql: &str, column: &str, expected: &[&str]) {
    let want: BTreeSet<String> = expected.iter().map(|v| (*v).to_owned()).collect();
    let lists = all_check_lists(sql, column);
    assert!(
        !lists.is_empty(),
        "no CHECK list found for column `{column}` — the guard would pass by not looking"
    );
    for (n, values) in lists.iter().enumerate() {
        let list: BTreeSet<String> = values.iter().cloned().collect();
        assert_eq!(
            list.len(),
            values.len(),
            "`{column}` CHECK list #{n} repeats a value"
        );
        let missing: Vec<&String> = want.difference(&list).collect();
        let extra: Vec<&String> = list.difference(&want).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "`{column}` CHECK list #{n} is out of sync with its BO4E enum — \
             missing {missing:?}, stale {extra:?}. Reconcile the migration with rubo4e."
        );
    }
}

/// Every column whose domain **is** a BO4E enum is proved against that enum.
///
/// The column→enum mapping is **not** restated here. `mako-markt` publishes it
/// (`malo_enum_check_lists` and its melo/nelo/partner siblings) precisely so a
/// migration generator or an operator script renders the same list instead of
/// re-typing it — and a guard that re-typed it was the one consumer that could
/// have caught drift and did not. Driving the test off those functions is what
/// makes them load-bearing.
///
/// It also closes a real gap: the previous hand-written list asserted four
/// columns and excused `netzebene` and `fallgruppe` as "mako's own vocabulary
/// with no upstream to drift from". Both are BO4E enums — `Netzebene` and
/// `Fallgruppenzuordnung` — so they had an upstream all along and nothing was
/// watching it.
///
/// BO4E changes enum membership *inside* a series (v202607.0.0 → v202607.1.0
/// removed `Messgroesse::PREISE` and two whole enums), so an unguarded list goes
/// stale on a patch release and a value the enum no longer knows deserialises to
/// `Unknown` rather than failing.
#[test]
fn every_bo4e_backed_check_matches_its_enum() {
    let sql = migration_sql();

    let mut checked = 0usize;
    for (column, expected) in mako_markt::bo4e::malo_enum_check_lists()
        .into_iter()
        .chain(mako_markt::bo4e::melo_enum_check_lists())
        .chain(mako_markt::bo4e::nelo_enum_check_lists())
        .chain(mako_markt::bo4e::partner_enum_check_lists())
    {
        assert_check_matches(&sql, column, &expected);
        checked += 1;
    }
    assert!(
        checked >= 9,
        "only {checked} column(s) resolved — did a list empty out?"
    );

    // `zaehler_typ` is not in those lists (it is a `Zaehler` column, not a
    // location one) and keeps its own line.
    assert_check_matches(
        &sql,
        "zaehler_typ",
        &Zaehlertyp::VARIANTS
            .iter()
            .map(rubo4e::Bo4eEnum::as_wire)
            .collect::<Vec<_>>(),
    );
}

/// The enums BO4E **removed** in v202607.1.0 must not reappear as a column
/// domain.
///
/// `Lokationstyp` and `Mengenoperator` are gone from the schema, and
/// `Messgroesse::PREISE` with them. `Lokationstyp` still backs mako's
/// Lokationszuordnung graph — but as [`mako_markt::domain::Lokationstyp`], a
/// mako-owned enum with the same five wire values, precisely so a future schema
/// release cannot delete a column's domain out from under it again.
#[test]
fn the_removed_bo4e_enums_are_not_a_column_domain() {
    let sql = migration_sql();
    assert!(
        !sql.contains("'PREISE'"),
        "Messgroesse::PREISE was removed in BO4E v202607.1.0"
    );

    // The graph columns keep the five values; they are mako's now.
    let von = check_values(&sql, "von_typ");
    let expected: BTreeSet<&str> = mako_markt::domain::Lokationstyp::VARIANTS
        .iter()
        .copied()
        .collect();
    let actual: BTreeSet<&str> = von.iter().map(String::as_str).collect();
    assert_eq!(
        actual, expected,
        "von_typ must carry exactly mako's own Lokationstyp values"
    );
}

/// The UTILMD Stammdaten enums `mako-markt` owns — the facts BO4E has no type
/// for — against the `CHECK` lists of the columns that store them, in both
/// directions: a variant the column refuses is a 422 on every write naming
/// it, and a value the column admits that the enum does not read is dropped
/// to `None` on the read, which the Anmeldung EoG then refuses as missing.
/// Each value must also be the enum's own serde spelling, which is what the
/// REST body carries.
#[test]
fn utilmd_stammdaten_enums_match_their_check_lists() {
    use mako_markt::utilmd_stammdaten::{
        Abrechnungsvariante, Betriebszustand, MsbGrundlage, MsbRolle, NetznutzungZahler,
        Netznutzungsvertrag,
    };
    fn reads<T: serde::de::DeserializeOwned>(v: &str, wire: impl Fn(&T) -> &'static str) -> bool {
        serde_json::from_value::<T>(serde_json::Value::String(v.to_owned()))
            .is_ok_and(|e| wire(&e) == v)
    }
    let sql = migration_sql();
    type Case = (&'static str, &'static [&'static str], fn(&str) -> bool);
    let cases: [Case; 6] = [
        ("betriebszustand", Betriebszustand::VARIANTS, |v| {
            Betriebszustand::from_wire(v).is_some() && reads::<Betriebszustand>(v, |e| e.as_str())
        }),
        ("abrechnungsvariante", Abrechnungsvariante::VARIANTS, |v| {
            Abrechnungsvariante::from_wire(v).is_some()
                && reads::<Abrechnungsvariante>(v, |e| e.as_str())
        }),
        ("msb_rolle", MsbRolle::VARIANTS, |v| {
            MsbRolle::from_wire(v).is_some() && reads::<MsbRolle>(v, |e| e.as_str())
        }),
        ("grundlage", MsbGrundlage::VARIANTS, |v| {
            MsbGrundlage::from_wire(v).is_some() && reads::<MsbGrundlage>(v, |e| e.as_str())
        }),
        ("netznutzungsvertrag", Netznutzungsvertrag::VARIANTS, |v| {
            Netznutzungsvertrag::from_wire(v).is_some()
                && reads::<Netznutzungsvertrag>(v, |e| e.as_str())
        }),
        ("netznutzung_zahler", NetznutzungZahler::VARIANTS, |v| {
            NetznutzungZahler::from_wire(v).is_some()
                && reads::<NetznutzungZahler>(v, |e| e.as_str())
        }),
    ];
    for (column, variants, reads_back) in cases {
        let lists = all_check_lists(&sql, column);
        assert_eq!(lists.len(), 1, "`{column}` has exactly one CHECK list");
        let check: BTreeSet<&str> = lists[0].iter().map(String::as_str).collect();
        let enum_set: BTreeSet<&str> = variants.iter().copied().collect();
        assert_eq!(check, enum_set, "`{column}` CHECK list vs the enum");
        for v in variants {
            assert!(reads_back(v), "`{column}`: {v} must read back as itself");
        }
    }
}

/// `msb_rahmenvertraege.status` and `MsbRvStatus` name the same four states,
/// in both directions: a variant the CHECK refuses fails the write that uses
/// it, and a CHECK value the enum lacks fails every read of the row — and the
/// lookup `processd` escalates on would then answer `500` instead of a Befund.
#[test]
fn msb_rahmenvertrag_status_matches_its_check_list() {
    use marktd::pg::msb_rahmenvertrag::MsbRvStatus;

    let sql = migration_sql();
    let start = sql
        .find("CREATE TABLE msb_rahmenvertraege (")
        .expect("msb_rahmenvertraege is declared");
    let table = &sql[start..start + sql[start..].find("\n);").expect("table is closed")];
    let check: BTreeSet<String> = check_values(table, "status").into_iter().collect();
    let enum_set: BTreeSet<String> = MsbRvStatus::VARIANTS
        .iter()
        .map(|v| v.as_str().to_owned())
        .collect();
    assert_eq!(
        check, enum_set,
        "`msb_rahmenvertraege.status` CHECK vs MsbRvStatus"
    );
    for v in MsbRvStatus::VARIANTS {
        let back: MsbRvStatus =
            serde_json::from_value(serde_json::Value::String(v.as_str().to_owned()))
                .expect("reads back");
        assert_eq!(back, v);
    }
}

/// `referenzwerte.reihe` and `.status` are exactly the catalogue's series and
/// statuses, both ways: a series the CHECK omits cannot be imported, and a key
/// it lists that the catalogue lacks is a value no reader can name.
#[test]
fn referenzwerte_check_lists_match_the_catalogue() {
    use mako_markt::referenzreihen::{Reihe, WertStatus};

    let sql = migration_sql();
    let start = sql
        .find("CREATE TABLE referenzwerte (")
        .expect("referenzwerte is declared");
    let table = &sql[start..start + sql[start..].find("\n);").expect("table is closed")];
    let reihen: BTreeSet<String> = check_values(table, "reihe").into_iter().collect();
    let katalog: BTreeSet<String> = Reihe::ALL
        .iter()
        .map(|r| r.schluessel().to_owned())
        .collect();
    assert_eq!(reihen, katalog, "`referenzwerte.reihe` CHECK vs Reihe::ALL");
    let status: BTreeSet<String> = check_values(table, "status").into_iter().collect();
    let want: BTreeSet<String> = [WertStatus::Vorlaeufig, WertStatus::Endgueltig]
        .iter()
        .map(|s| s.as_str().to_owned())
        .collect();
    assert_eq!(status, want, "`referenzwerte.status` CHECK vs WertStatus");
}

/// The Netzanschluss register: a class or duty the leaf crate gains must reach
/// the `CHECK` lists, or recording it fails at runtime.
#[test]
fn the_netzanschluss_lists_mirror_their_enums() {
    use mako_fristen::netzanschluss::PflichtArt;
    use marktd::netzanschluss::{Anlagenart, klassen};
    let sql = migration_sql();
    assert_check_matches(
        &sql,
        "anlagenart",
        &Anlagenart::VARIANTS.map(Anlagenart::as_str),
    );
    assert_check_matches(&sql, "anschluss_klasse", &klassen());
    assert_check_matches(&sql, "pflicht", &PflichtArt::ALL.map(PflichtArt::as_str));
}

/// The MaBiS-Zählpunkt table takes exactly the Zeitreihentypen mako files.
#[test]
fn the_zeitreihentyp_list_is_the_mabis_enum() {
    let in_sql: BTreeSet<String> = check_values(&migration_sql(), "zeitreihentyp")
        .into_iter()
        .collect();
    let in_code: BTreeSet<String> = mako_mabis::MaloZeitreihentyp::ALL
        .into_iter()
        .map(|z| z.as_str().to_owned())
        .collect();
    assert_eq!(in_sql, in_code);
}
