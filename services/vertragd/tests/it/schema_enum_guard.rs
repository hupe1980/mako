//! Guards `vertragd`'s SQL `CHECK` lists against the Rust enums that write them.
//!
//! A `CHECK` list is opaque text to the compiler, so nothing otherwise ties it
//! to the enum on the other side of the column. Drift is silent in both
//! directions and the two directions fail differently:
//!
//! - A variant the `CHECK` does not list is a **write** that Postgres refuses.
//!   Loud, but at the customer rather than in CI.
//! - A value the `CHECK` allows and the enum does not know is a **read** that
//!   decodes to whatever the fallback says. `Vertragsart::from_db` answers
//!   `Sondervertrag` for anything it does not recognise — deliberately, so a
//!   typo cannot grant Grundversorgungs-Fristen — which means a drifted column
//!   value silently reclassifies a contract's statutory regime instead of
//!   failing. `Kuendigungsgrund::from_db` has the same shape.
//!
//! So the enum is the authority and the list is proved against it, both ways:
//! every variant appears, and every listed value decodes back to the variant
//! that wrote it.

use std::path::PathBuf;

use mako_markt::utilmd_stammdaten::{NetznutzungZahler, Netznutzungsvertrag};
use mako_service::schema_check::{check_values, check_values_in};
use vertragd::bestellung::{DokumentArt, Kanal};
use vertragd::domain::{Kuendigungsgrund, Lieferbeginnanlass, Vertragsart};
use vertragd::handlers::bestellungen::WiderrufKanal;

fn migration_sql() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations/0001_schema.sql");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Hold one enum against one column, in both directions.
fn assert_pinned<T: Copy + PartialEq + std::fmt::Debug>(
    column: &str,
    all: &[T],
    as_db: fn(T) -> &'static str,
    from_db: fn(&str) -> Option<T>,
) {
    assert_listed(
        column,
        &check_values(&migration_sql(), column),
        all,
        as_db,
        from_db,
    );
}

/// [`assert_pinned`] for a column whose name repeats across tables (`kanal`),
/// read from one table's `CREATE TABLE` block.
fn assert_pinned_in<T: Copy + PartialEq + std::fmt::Debug>(
    table: &str,
    column: &str,
    all: &[T],
    as_db: fn(T) -> &'static str,
    from_db: fn(&str) -> Option<T>,
) {
    let listed = check_values_in(&migration_sql(), table, column);
    assert_listed(&format!("{table}.{column}"), &listed, all, as_db, from_db);
}

fn assert_listed<T: Copy + PartialEq + std::fmt::Debug>(
    column: &str,
    listed: &[String],
    all: &[T],
    as_db: fn(T) -> &'static str,
    from_db: fn(&str) -> Option<T>,
) {
    for v in all {
        assert!(
            listed.iter().any(|l| l == as_db(*v)),
            "`{column}` CHECK does not list {:?} (`{}`) — writing it would be refused by \
             Postgres. Listed: {listed:?}",
            v,
            as_db(*v)
        );
    }

    for value in listed {
        let decoded = from_db(value).unwrap_or_else(|| {
            panic!(
                "`{column}` CHECK allows `{value}`, which no variant of this enum writes — a \
                 row holding it decodes to the fallback rather than failing"
            )
        });
        assert_eq!(
            as_db(decoded),
            value.as_str(),
            "`{column}` value `{value}` decodes to {decoded:?}, which writes back as \
             `{}` — the round trip does not close",
            as_db(decoded)
        );
    }

    assert_eq!(
        listed.len(),
        all.len(),
        "`{column}` CHECK lists {} value(s) against {} enum variant(s): {listed:?}",
        listed.len(),
        all.len()
    );
}

/// `Vertragsart` decides every statutory deadline, and its fallback hides drift.
#[test]
fn vertragsart_matches_its_check_list() {
    assert_pinned(
        "vertragsart",
        Vertragsart::ALL,
        Vertragsart::as_db,
        // `from_db` answers `Sondervertrag` for anything, so it cannot report an
        // unknown. Round-tripping through `as_db` is what detects one.
        |s| {
            let v = Vertragsart::from_db(s);
            (v.as_db() == s).then_some(v)
        },
    );
}

/// The Kündigungsgrund, not the contract, decides the notice period.
#[test]
fn kuendigungsgrund_matches_its_check_list() {
    assert_pinned(
        "kuendigung_grund",
        Kuendigungsgrund::ALL,
        Kuendigungsgrund::as_db,
        |s| {
            let v = Kuendigungsgrund::from_db(s);
            (v.as_db() == s).then_some(v)
        },
    );
}

/// The Anlass is the GeLi Gas Anmeldung's Transaktionsgrund; an unlisted one
/// cannot be stored, an unknown stored one would be no Anmeldung at all.
#[test]
fn lieferbeginnanlass_matches_its_check_list() {
    assert_pinned(
        "lieferbeginn_anlass",
        Lieferbeginnanlass::ALL,
        Lieferbeginnanlass::as_db,
        Lieferbeginnanlass::from_db,
    );
}

/// The Netznutzung pair is `mako_markt`'s wire vocabulary, which the 44001 body
/// carries as it is stored.
#[test]
fn netznutzung_matches_its_check_lists() {
    const VERTRAEGE: &[Netznutzungsvertrag] = &[
        Netznutzungsvertrag::KundeNb,
        Netznutzungsvertrag::LieferantNb,
    ];
    const ZAHLER: &[NetznutzungZahler] = &[NetznutzungZahler::Kunde, NetznutzungZahler::Lieferant];
    assert_pinned(
        "netznutzungsvertrag",
        VERTRAEGE,
        Netznutzungsvertrag::as_str,
        Netznutzungsvertrag::from_wire,
    );
    assert_pinned(
        "netznutzung_zahler",
        ZAHLER,
        NetznutzungZahler::as_str,
        NetznutzungZahler::from_wire,
    );
    assert_eq!(Netznutzungsvertrag::VARIANTS.len(), VERTRAEGE.len());
    assert_eq!(NetznutzungZahler::VARIANTS.len(), ZAHLER.len());
}

/// A characteristic value identifies each CHECK column independently of its length.
#[test]
fn the_guard_reads_the_lists_it_names() {
    let sql = migration_sql();
    assert!(
        check_values(&sql, "kuendigung_grund")
            .iter()
            .any(|value| value == "SUPPLIER_ORDINARY")
    );
    assert!(
        check_values(&sql, "vertragsart")
            .iter()
            .any(|value| value == "ERSATZVERSORGUNG")
    );
}

/// The Grundlage and the Grund der Privilegierung nach EnFG are `mako_markt`'s
/// code lists, which the 55001 body carries as they are stored (UTILMD AHB
/// Strom 2.2 Kap. 8.2, S. 85).
#[test]
fn enfg_matches_its_check_lists() {
    for (column, codes) in [
        (
            "enfg_grundlage",
            mako_markt::commands::ENFG_GRUNDLAGEN
                .iter()
                .map(|(c, _)| *c)
                .collect::<Vec<_>>(),
        ),
        (
            "enfg_grund",
            mako_markt::commands::ENFG_PRIVILEGIERUNGEN
                .iter()
                .map(|(c, _)| *c)
                .collect(),
        ),
    ] {
        let listed = check_values(&migration_sql(), column);
        assert_eq!(listed, codes, "`{column}` CHECK and its code list disagree");
    }
}

/// An order cites its documents by art; an art `rechtsdokumente` cannot store
/// is a document no hash can resolve to. `PREISBLATT` lives in `productd` and
/// is deliberately not listed.
#[test]
fn rechtsdokument_art_matches_its_check_list() {
    assert_pinned_in(
        "rechtsdokumente",
        "art",
        &DokumentArt::RECHTSDOKUMENTE,
        DokumentArt::as_db,
        DokumentArt::from_db,
    );
}

/// The channel an order came by is part of its Bestellnachweis.
#[test]
fn bestellkanal_matches_its_check_list() {
    assert_pinned_in(
        "bestellnachweise",
        "kanal",
        &Kanal::ALL,
        Kanal::as_db,
        Kanal::from_db,
    );
}

/// The channel a Widerruf came by is part of the § 356a Abs. 2 BGB record.
#[test]
fn widerrufkanal_matches_its_check_list() {
    assert_pinned_in(
        "widerrufe",
        "kanal",
        &WiderrufKanal::ALL,
        WiderrufKanal::as_db,
        WiderrufKanal::from_db,
    );
}

/// The Kündigung beim Vorversorger's state decides whether the Anmeldung is
/// held, so an unlisted state cannot be stored and an unknown one is no state.
#[test]
fn kuendigung_status_matches_its_check_list() {
    use vertragd::kuendigung_vorversorger::KuendigungStatus;
    assert_pinned(
        "kuendigung_status",
        KuendigungStatus::ALL,
        KuendigungStatus::as_db,
        KuendigungStatus::from_db,
    );
}

/// Every statement that writes or compares a mark on a component the
/// contract ended binds it from `StornoMarktprozess::as_db`, so each mark's
/// CHECK must list each stand the enum writes — an unlisted one is refused by
/// Postgres inside the Stornierung — and no stand the enum does not write,
/// which no transition would ever move.
#[test]
fn the_storno_marks_match_their_check_lists() {
    use vertragd::events::StornoMarktprozess;
    for column in STORNO_MARKEN {
        assert_pinned(
            column,
            StornoMarktprozess::ALL,
            StornoMarktprozess::as_db,
            StornoMarktprozess::from_db,
        );
    }
}

/// The mark columns: one per market process a component can have with its
/// receiver when its contract ends it.
const STORNO_MARKEN: [&str; 2] = ["storno_anmeldung", "storno_kuendigung"];

/// Every string literal of a Rust source, comments skipped: plain, byte and
/// raw strings, each whole — a statement's continuation lines included.
fn string_literals(src: &str) -> Vec<String> {
    let c: Vec<char> = src.chars().collect();
    let at = |i: usize| c.get(i).copied();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '/' if at(i + 1) == Some('/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == Some('*') => {
                let mut depth = 1;
                i += 2;
                while i < c.len() && depth > 0 {
                    if c[i] == '/' && at(i + 1) == Some('*') {
                        depth += 1;
                        i += 2;
                    } else if c[i] == '*' && at(i + 1) == Some('/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            'r' if matches!(at(i + 1), Some('"' | '#'))
                && !(i > 0 && (c[i - 1].is_alphanumeric() || c[i - 1] == '_')) =>
            {
                let mut hashes = 0;
                let mut j = i + 1;
                while at(j) == Some('#') {
                    hashes += 1;
                    j += 1;
                }
                if at(j) != Some('"') {
                    // `r#ident`, a raw identifier.
                    i = j;
                    continue;
                }
                j += 1;
                let start = j;
                let closes = |j: usize| c[j] == '"' && (1..=hashes).all(|n| at(j + n) == Some('#'));
                while j < c.len() && !closes(j) {
                    j += 1;
                }
                out.push(c[start..j.min(c.len())].iter().collect());
                i = j + 1 + hashes;
            }
            '"' => {
                let mut literal = String::new();
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' {
                        literal.push(c[i]);
                        i += 1;
                    }
                    if let Some(ch) = at(i) {
                        literal.push(ch);
                    }
                    i += 1;
                }
                out.push(literal);
                i += 1;
            }
            // A char literal — `'"'`, `'\''` — or a lifetime.
            '\'' if at(i + 1) == Some('\\') => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if at(i + 2) == Some('\'') => i += 3,
            _ => i += 1,
        }
    }
    out
}

/// The string literals of `src` that name a mark column and spell one of its
/// stands as an SQL literal.
fn literal_stands(src: &str) -> Vec<String> {
    string_literals(src)
        .into_iter()
        .filter(|sql| STORNO_MARKEN.iter().any(|column| sql.contains(column)))
        .filter(|sql| {
            vertragd::events::StornoMarktprozess::ALL
                .iter()
                .any(|stand| sql.contains(&format!("'{}'", stand.as_db())))
        })
        .collect()
}

/// The statements that read or move a mark must take its values from the
/// enum the CHECKs are held against: a literal beside them is a second list,
/// and one that drifts decides a transition the guard above cannot see. Held
/// over every whole string literal of the service's sources that names a
/// mark column, so a stand on a statement's continuation line is found too.
#[test]
fn the_storno_mark_statements_bind_the_enum() {
    fn walk(dir: &std::path::Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut statements = 0;
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read source");
        statements += string_literals(&src)
            .iter()
            .filter(|sql| STORNO_MARKEN.iter().any(|column| sql.contains(column)))
            .count();
        let found = literal_stands(&src);
        assert!(
            found.is_empty(),
            "{} spells a stand of a Stornierung mark as an SQL literal — bind \
             StornoMarktprozess::as_db(): {found:#?}",
            file.display()
        );
    }
    for must in ["pg/vertraege.rs", "handlers/market.rs", "outbound.rs"] {
        assert!(
            files.iter().any(|f| f.ends_with(must)),
            "{must} not scanned"
        );
    }
    assert!(statements >= 6, "only {statements} mark statements found");
}

/// The guard reads whole literals: a stand on a continuation line, in a raw
/// string or after a comment that holds a quote is refused, and a bound
/// statement, a comment and another column's literal are not.
#[test]
fn the_storno_mark_guard_reads_whole_literals() {
    let planted = [
        "sqlx::query(\n    \"UPDATE vertragskomponenten\n        SET storno_kuendigung = $2\n      WHERE id = $1\n        AND storno_anmeldung = 'OFFEN'\",\n)",
        "sqlx::query(r#\"UPDATE k SET storno_anmeldung =\n 'BEENDET'\"#)",
        "// it's \"quoted\"\nlet c = '\"';\nq(\"SELECT 1 FROM k WHERE storno_kuendigung\n   IN ('BESTAETIGT')\")",
    ];
    for src in planted {
        assert_eq!(literal_stands(src).len(), 1, "not refused: {src}");
    }
    let clean = [
        "sqlx::query(\"UPDATE k SET storno_anmeldung = $2\n WHERE id = $1 AND status = 'STORNIERT'\")",
        "// storno_anmeldung = 'OFFEN'\nlet x = 1;",
        "/* \"storno_kuendigung = 'OFFEN'\" */",
        "q(\"SELECT 1 FROM k WHERE kuendigung_status = 'BESTAETIGT'\")",
        "q(\"storno_anmeldung\"); q(\"'OFFEN'\")",
    ];
    for src in clean {
        assert!(literal_stands(src).is_empty(), "refused: {src}");
    }
}
