//! The AHB: one Prüfschablone per Anwendungsfall.
//!
//! Every AHB table has the same shape (Allgemeine Festlegungen 6.1d Kap. 6):
//! a title line `EDIFACT Struktur … Beschreibung … <one column per
//! Anwendungsfall> … Bedingung`, a `Prüfidentifikator` line naming the
//! columns, then one row per segment group, segment, data element and code.
//! A status (`Muss`, `Soll`, `Kann`, an operand `X`/`M`/`S`/`K`) belongs to
//! the column it is printed under; the rightmost column holds the Bedingungen
//! the statuses cite by number.
//!
//! The parser reads the grid reconstructed from PDF word coordinates. A column keeps its
//! character offset across rows, which assigns each token to its column. It needs the MIG for one decision only: whether the
//! token after a data-element number is a code (`137`) or the start of a
//! description (`ID der Marktlokation`), which the AHB typesets identically.

use std::collections::BTreeMap;

use regex::Regex;
use serde::Serialize;

use super::mig::{MigDoc, SegmentNode};
use super::{
    Line, Metric, char_pos, collapse, looks_like_code, metric_of, rendered_centre, rendered_end,
    tokens,
};

/// One Anwendungsfall — a column of the AHB.
#[derive(Debug, Clone, Serialize)]
pub struct Anwendungsfall {
    /// Absent for message types BDEW publishes without Prüfidentifikatoren
    /// (APERAK, CONTRL); their columns are told apart by `BGM` DE 1001.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub communication: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<String>,
    pub rows: Vec<Row>,
    pub elements: Vec<ElementRule>,
}

/// The AHB status of one segment (`nr`) or one segment group (`group`,
/// positioned before the trigger segment `before`).
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// `Muss`, `Muss [10]`, `Soll [3]` … — several when the AHB states several.
    pub status: Vec<String>,
}

/// The operands of one data element of one segment: which codes are admitted
/// (with their operand text) or, for a value element, the operand alone.
#[derive(Debug, Clone, Serialize)]
pub struct ElementRule {
    pub nr: String,
    pub de: String,
    /// Which occurrence of `de` inside the segment layout — `STS` repeats
    /// `C556`/DE 9013 three times.
    #[serde(skip_serializing_if = "is_zero")]
    pub occurrence: u8,
    pub operands: Vec<Operand>,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize)]
pub struct Operand {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub operand: String,
}

/// The whole document.
#[derive(Debug, Clone)]
pub struct AhbDoc {
    pub anwendungsfaelle: Vec<Anwendungsfall>,
    /// Bedingungen by number (`10`, `931`, `2061`, `UB1`), text as printed.
    pub conditions: BTreeMap<String, String>,
    /// Pakete by id (`1P`) with their Paketvoraussetzung expression.
    pub packages: BTreeMap<String, String>,
}

struct Column {
    x: usize,
    pid: Option<u32>,
    name: String,
    communication: String,
}

struct Table {
    columns: Vec<Column>,
    desc_x: usize,
    /// Left edge of the Bedingung column: the header word, lowered to the
    /// leftmost `[n]` followed by prose the rows show (the texts start a
    /// cell or two left of the centred header word).
    bedingung_x: usize,
    tol: usize,
    /// Index into `AhbDoc::anwendungsfaelle` per column, once the header is
    /// complete.
    targets: Vec<usize>,
    header_done: bool,
    /// Header lines seen before the first segment row fixes the columns:
    /// the title's column names, their wrapped continuations and the
    /// `Kommunikation von` line.
    pending: Vec<String>,
    /// The `Prüfidentifikator` line, when the table has one.
    pid_line: Option<String>,
    /// This header repeats one a page break interrupted, so the running
    /// segment / data-element context survives it.
    page_break: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Last {
    None,
    Row,
    Element,
}

/// Parse an AHB. `mig` decides which tokens are codes.
///
/// # Errors
///
/// When no Anwendungsfall table is found.
pub fn parse(lines: &[Line], mig: &MigDoc) -> Result<AhbDoc, String> {
    let by_nr: BTreeMap<&str, &SegmentNode> = mig
        .segments()
        .into_iter()
        .chain(mig.envelope.iter())
        .map(|s| (s.nr.as_str(), s))
        .collect();

    // A section heading closes whatever table precedes it. Both shapes occur:
    // „4.2.1 Something" and the top-level „3 Ausprägungen von REMADV-Nachrichten".
    // The bare form needs two spaces and a non-zero first digit, or it would
    // swallow a `Nr` cell (`00001 …`) and a format note (`1 bis n`).
    let heading = Regex::new(r"^\s*(?:(\d+(?:\.\d+)+)\s+|([1-9]\d?)\s{2,})(\S.*?)\s*$").unwrap();
    let group_row = Regex::new(r"^\s*(SG\d+)(?:\s+(.*))?$").unwrap();
    let seg_row = Regex::new(r"^\s*(?:(SG\d+)\s+)?([A-Z]{3})\s+(\d{5})\b(.*)$").unwrap();
    let de_row = Regex::new(r"^\s*(?:(SG\d+)\s+)?([A-Z]{3})\s+(\d{4})\b(.*)$").unwrap();
    let cond_id = Regex::new(r"^\[(\d+P?|UB\d)\]$").unwrap();
    let package_id = Regex::new(r"^\[(\d+P)\]$").unwrap();

    let mut doc = AhbDoc {
        anwendungsfaelle: Vec::new(),
        conditions: BTreeMap::new(),
        packages: BTreeMap::new(),
    };
    let mut by_key: BTreeMap<String, usize> = BTreeMap::new();
    let mut table: Option<Table> = None;
    let mut chapter: Option<String> = None;
    // The condition whose text is being read, with the text so far; committed
    // (longest reading wins) when the next one opens or the table ends.
    let mut cur_cond: Option<(String, String)> = None;
    let mut last = Last::None;
    // Per column: the last (row | element) appended, to attach continuation
    // statuses to.
    let mut last_row: Vec<Option<usize>> = Vec::new();
    let mut last_el: Vec<Option<usize>> = Vec::new();
    // The segment the running DE rows belong to, with per-DE occurrence
    // counters.
    let mut cur_nr: Option<String> = None;
    let mut cur_group: Option<String> = None;
    let mut de_occ: BTreeMap<String, u8> = BTreeMap::new();
    let mut cur_de: Option<(String, u8)> = None;
    // The code entry the running status cells belong to.
    let mut cur_code: Option<String> = None;
    let mut in_packages = false;
    // The Paket table's column starts, and the Paket the running lines belong
    // to.
    let mut packages: Option<PackageTable> = None;
    let mut cur_package: Option<String> = None;
    let mut prev_targets: Vec<usize> = Vec::new();
    // The previous table's column positions: a table published without
    // Prüfidentifikatoren continues across pages with the same columns, and
    // a page's first row may fill only some of them.
    let mut prev_columns: Vec<usize> = Vec::new();
    // Status-only lines waiting for the row they belong to: a group or segment
    // label centred over a two-line status cell lands between its two lines.
    let mut pending_status: Vec<Pending> = Vec::new();

    // `X[28]` is printed without the space now and then.
    let glued = Regex::new(r"\b(Muss|Soll|Kann|X|M|S|K)\[").unwrap();
    let spaced_reference = Regex::new(r"(\[[0-9]+)( {1,3})\]([⊻∨∧])").unwrap();
    for (line_index, source) in lines.iter().enumerate() {
        // Ungluing shifts every offset right of the insertion, so the line's
        // measurements no longer describe its tokens; the reader falls back on
        // the character grid for those lines.
        let unglued;
        let (line, metrics): (&str, &[Metric]) = if glued.is_match(&source.text) {
            unglued = glued.replace_all(&source.text, "$1 [").into_owned();
            (&unglued, &[])
        } else {
            (&source.text, &source.metrics)
        };
        // REMADV AHB 1.0a ch. 3.1.2 p. 17 prints “[92 ]⊻” in the 33003 column.
        // Moving the gap past the bracket keeps the next operator and column at their printed positions.
        let mut repaired;
        let (line, metrics) = if line.contains(" ]")
            && let Some(tb) = table.as_ref().filter(|t| t.header_done)
            && let Some(cells) = line.get(byte_end(line, tb.desc_x)..byte_end(line, tb.bedingung_x))
            && spaced_reference.is_match(cells)
        {
            repaired = line.to_owned();
            repaired.replace_range(
                byte_end(line, tb.desc_x)..byte_end(line, tb.bedingung_x),
                &spaced_reference.replace_all(cells, "$1]$2$3"),
            );
            (repaired.as_str(), &[][..])
        } else {
            (line, metrics)
        };
        let collapsed = collapse(line);
        let t = collapsed.as_str();
        if t.contains("....") {
            continue;
        }
        // ── Übersicht der Pakete ─────────────────────────────────────────
        // Three columns: the Paket, its Paketvoraussetzung(en) — a Bedingung
        // expression that can run over several lines — and the texts of the
        // Bedingungen it cites. The header fixes where each starts.
        if t.starts_with("Paket") && t.contains("Paketvoraussetzung") {
            in_packages = true;
            packages = char_pos(line, "Paketvoraussetzung")
                .zip(char_pos(line, "Bedingungen"))
                .map(|(pv, bed)| PackageTable { pv, bed });
            continue;
        }
        if in_packages && t.starts_with("EDIFACT Struktur") && t.contains("Beschreibung") {
            in_packages = false;
            cur_package = None;
        }
        if in_packages && let Some(pt) = packages {
            if heading.is_match(line) {
                // Body prose follows. The Bedingungen column ends with the
                // table, and an entry left open would keep collecting every
                // wrapped line that reaches its x.
                commit_condition(&mut cur_cond, &mut doc.conditions);
                cur_cond = None;
                in_packages = false;
                cur_package = None;
            } else {
                // The Paket column: `[3P]` opens a row, and the rows of a
                // page-broken table resume under the repeated header.
                if let Some(k) = tokens(line)
                    .into_iter()
                    .find(|k| k.x + 2 < pt.pv && package_id.is_match(k.text))
                {
                    cur_package = package_id.captures(k.text).map(|c| c[1].to_owned());
                }
                // The Paketvoraussetzung column, joined across its lines. It
                // holds a Bedingung expression and nothing else, so prose
                // there — the Hinweis under `--`, or a paragraph the table
                // runs into — is not part of it.
                if let Some(id) = &cur_package {
                    let mut cell = tokens(line)
                        .into_iter()
                        .filter(|k| {
                            k.x >= pt.pv.saturating_sub(2) && k.x < pt.bed.saturating_sub(2)
                        })
                        .map(|k| k.text)
                        .collect::<Vec<_>>();
                    if !cell.is_empty() && cell.iter().all(|t| is_status_token(t)) {
                        let entry = doc.packages.entry(id.clone()).or_default();
                        // A Paketvoraussetzung is a Bedingung expression and
                        // nothing else — Allgemeine Festlegungen 6.1d Kap.
                        // 6.9.1 prints the column as `[4P]  [59] ∧ [321]`. A
                        // status word in front of one (UTILTS 1.1 `[9P]  X
                        // [50] ∧ [528]`) is a column operand left in the cell.
                        if entry.is_empty() && cell.first().is_some_and(|t| is_status_word(t)) {
                            cell.remove(0);
                        }
                        for t in cell {
                            if !entry.is_empty() {
                                entry.push(' ');
                            }
                            entry.push_str(t);
                        }
                    } else {
                        doc.packages.entry(id.clone()).or_default();
                    }
                }
                collect_condition(
                    line,
                    source.reaches_right_edge,
                    pt.bed.saturating_sub(2),
                    &cond_id,
                    &mut cur_cond,
                    &mut doc.conditions,
                );
                continue;
            }
        }

        // ── The Änderungshistorie closes the document ─────────────────────
        // Its rows quote table fragments (`SG1 … Muss [52]`, `PID 27003`).
        if t.starts_with("Änd-ID") {
            commit_condition(&mut cur_cond, &mut doc.conditions);
            flush_pending(&mut pending_status, &mut doc);
            break;
        }

        // ── A new table ───────────────────────────────────────────────────
        if t.starts_with("EDIFACT Struktur") && t.contains("Beschreibung") {
            let desc_x = char_pos(line, "Beschreibung").unwrap_or(30);
            // `Bedingung` is centred over a multi-line column header and can
            // land on a later line; until seen, the boundary is provisional.
            let bedingung_x = char_pos(line, "Bedingung").unwrap_or(usize::MAX);
            // A page break repeats the header of the table it interrupts, at
            // the same geometry. The Bedingung column runs on across it, so
            // the entry the previous page left open keeps collecting; a
            // header at a different geometry opens a different table.
            let page_break = table.as_ref().is_some_and(|t| t.desc_x == desc_x);
            flush_pending(&mut pending_status, &mut doc);
            if !page_break {
                commit_condition(&mut cur_cond, &mut doc.conditions);
                cur_cond = None;
                last_row = Vec::new();
                last_el = Vec::new();
                last = Last::None;
            }
            table = Some(Table {
                columns: Vec::new(),
                desc_x,
                bedingung_x,
                tol: 6,
                targets: Vec::new(),
                header_done: false,
                pending: vec![line.to_owned()],
                pid_line: None,
                page_break,
            });
            continue;
        }
        if let Some(c) = heading.captures(line)
            && let Some(num) = c.get(1).or_else(|| c.get(2))
            // A chapter heading starts at the margin; a Bedingung wrapping onto
            // a line that opens with a date (`01.08.2025 für …`) does not.
            && table
                .as_ref()
                .is_none_or(|t| line[..num.start()].chars().count() + 4 < t.desc_x)
        {
            if table.as_ref().is_none_or(|t| t.header_done) {
                let mut title = format!("{} {}", num.as_str(), collapse(&c[3]));
                let margin = line[..num.start()].chars().count();
                let title_x = line[..c.get(3).unwrap().start()].chars().count();
                let following = &lines[line_index + 1..];
                let indent = |line: &Line| line.chars().take_while(|c| c.is_whitespace()).count();
                let wrapped = following
                    .iter()
                    .take_while(|line| {
                        let x = indent(line);
                        !line.trim().is_empty()
                            && x > margin
                            && x <= title_x
                            && !line.split_whitespace().take(2).eq(["EDIFACT", "Struktur"])
                    })
                    .count();
                // A long section number can extend past the title’s hanging indent.
                // Left-margin prose or the table header closes the block.
                if following.get(wrapped).is_some_and(|next| {
                    let header = collapse(next);
                    (header.starts_with("EDIFACT Struktur") && header.contains("Beschreibung"))
                        || (!header.is_empty() && indent(next) == margin)
                }) {
                    for continuation in &following[..wrapped] {
                        join_name(&mut title, &collapse(continuation));
                    }
                }
                chapter = Some(title);
            }
            if table.as_ref().is_some_and(|t| t.header_done) {
                // Prose between tables.
                flush_pending(&mut pending_status, &mut doc);
                table = None;
            }
            // The Bedingungen column ends with the table it belongs to.
            commit_condition(&mut cur_cond, &mut doc.conditions);
            cur_cond = None;
            continue;
        }
        let Some(tb) = table.as_mut() else { continue };

        // ── Table header: names, roles, Prüfidentifikatoren ──────────────
        if !tb.header_done {
            if t == "Bedingung" || t.ends_with(" Bedingung") {
                if let Some(x) = char_pos(line, "Bedingung") {
                    tb.bedingung_x = x;
                }
                if t == "Bedingung" {
                    continue;
                }
            }
            if t.starts_with("Prüfidentifikator") {
                collect_condition(
                    line,
                    source.reaches_right_edge,
                    tb.bedingung_x,
                    &cond_id,
                    &mut cur_cond,
                    &mut doc.conditions,
                );
                // The header line — a segment-group name that happens to read
                // „Prüfidentifikator" carries no five-digit codes.
                if tokens(line)
                    .iter()
                    .any(|k| k.text.len() == 5 && k.text.chars().all(|c| c.is_ascii_digit()))
                {
                    tb.pid_line = Some(line.to_owned());
                }
                continue;
            }
            // The first row — a segment row (UNH) carrying a status in every
            // column, or after a page break a group or data-element row —
            // ends the header; a Prüfidentifikator line fixes the columns,
            // otherwise the row's own status tokens do.
            let first_row_end = seg_row
                .captures(line)
                .map(|c| c.get(3).map_or(0, |m| m.end()))
                .or_else(|| {
                    de_row
                        .captures(line)
                        .map(|c| c.get(3).map_or(0, |m| m.end()))
                })
                .or_else(|| {
                    group_row
                        .captures(line)
                        .filter(|c| {
                            c.get(1).map_or(0, |m| line[..m.start()].chars().count()) + 4
                                < tb.desc_x
                        })
                        .map(|c| c.get(1).map_or(0, |m| m.end()))
                })
                // The `Prüfidentifikator` line is the last of the header and
                // names every column, so the next line is already the body,
                // whatever kind of line it is. A page break repeats the
                // header in the middle of a segment: the page after it opens
                // with a code row, or with the second half of a status cell
                // the break cut in two, and waiting for a segment row would
                // read both as more header.
                .or_else(|| tb.pid_line.is_some().then_some(0))
                // A message type published without Prüfidentifikatoren has no
                // such line, and a page break can fall inside a *code list* —
                // the codes of one data element printed over two pages, with
                // no segment, group or DE row before the next one. None of the
                // shapes above matches a code row, so those codes were read as
                // header text and dropped: APERAK AHB 1.0 breaks `SG4 ERC` DE
                // 9321 between `Z14` and `Z15` and lost eleven of the
                // Fehlermeldung's twenty-seven codes that way, `Z29` „Erforder-
                // liche Angabe für diesen Anwendungsfall fehlt" among them —
                // the one every AHB rejection mako sends carries.
                .or_else(|| {
                    if !tb.page_break {
                        return None;
                    }
                    let toks = tokens(line);
                    let first = toks.first()?;
                    if first.x + 8 < tb.desc_x || first.x >= tb.desc_x + 8 {
                        return None;
                    }
                    let nr = cur_nr.as_deref()?;
                    let (de, occ) = cur_de.as_ref()?;
                    let seg = by_nr.get(nr)?;
                    admits_code(seg, de, *occ, first.text)
                        .then(|| byte_end(line, first.x + first.text.chars().count()))
                });
            if let Some(rest) = first_row_end {
                let base = line[..rest].chars().count();
                let mut xs: Vec<usize> = tokens(&line[rest..])
                    .into_iter()
                    .filter(|k| {
                        base + k.x + 1 < tb.bedingung_x
                            && matches!(k.text, "Muss" | "Soll" | "Kann" | "X" | "M" | "S" | "K")
                    })
                    .map(|k| rendered_centre(base + k.x, k.text))
                    .collect();
                if let Some(pl) = &tb.pid_line {
                    let pids: Vec<_> = tokens(pl)
                        .into_iter()
                        .filter(|k| k.text.len() == 5 && k.text.chars().all(|c| c.is_ascii_digit()))
                        .collect();
                    if !pids.is_empty() {
                        xs = pids.iter().map(|k| rendered_centre(k.x, k.text)).collect();
                    }
                    tb.columns = xs
                        .iter()
                        .map(|&x| Column {
                            x,
                            pid: None,
                            name: String::new(),
                            communication: String::new(),
                        })
                        .collect();
                    tb.tol = column_tolerance(&tb.columns, tb.bedingung_x);
                    for k in pids {
                        if let Some(ci) = nearest(tb, rendered_centre(k.x, k.text)) {
                            tb.columns[ci].pid = k.text.parse().ok();
                        }
                    }
                } else {
                    if !prev_columns.is_empty() && xs.len() < prev_columns.len() {
                        xs = prev_columns.clone();
                    }
                    tb.columns = xs
                        .iter()
                        .map(|&x| Column {
                            x,
                            pid: None,
                            name: String::new(),
                            communication: String::new(),
                        })
                        .collect();
                    tb.tol = column_tolerance(&tb.columns, tb.bedingung_x);
                }
                prev_columns = tb.columns.iter().map(|c| c.x).collect();
                if tb.columns.is_empty() {
                    table = None;
                    continue;
                }
                if tb.bedingung_x == usize::MAX {
                    tb.bedingung_x = tb
                        .columns
                        .last()
                        .map_or(usize::MAX, |c| c.x + 2 * tb.tol + 6);
                }
                let pending = std::mem::take(&mut tb.pending);
                let mut reading_parties = false;
                for h in &pending {
                    let header = collapse(h);
                    let from = if header.starts_with("Kommunikation von") {
                        reading_parties = true;
                        tokens(h)
                            .iter()
                            .find(|k| k.text == "von")
                            .map_or(0, |k| k.x + 3)
                    } else if header.starts_with("EDIFACT Struktur") {
                        reading_parties = false;
                        tb.desc_x + "Beschreibung".len()
                    } else {
                        tb.desc_x + 8
                    };
                    if header.starts_with("Kommunikation von")
                        && assign_complete_role_pairs(tb, h, from)
                    {
                        continue;
                    }
                    assign_header_text(tb, h, from, |column, fragment| {
                        if fragment != "Bedingung" {
                            if reading_parties {
                                join_roles(&mut column.communication, fragment);
                            } else {
                                join_name(&mut column.name, fragment);
                            }
                        }
                    });
                }
                let n = tb.columns.len();
                let previous = std::mem::take(&mut prev_targets);
                finish_header(tb, &chapter, &mut doc, &mut by_key);
                prev_targets = tb.targets.clone();
                // A page break inside a table keeps the segment the next DE
                // rows belong to and the row its wrapped status cells attach
                // to; a different set of columns is a new table.
                if previous == tb.targets {
                    last_row.resize(n, None);
                    last_el.resize(n, None);
                } else {
                    last_row = vec![None; n];
                    last_el = vec![None; n];
                    cur_nr = None;
                    cur_group = None;
                    cur_de = None;
                    de_occ.clear();
                }
                // fall through: the row itself is parsed below
            } else {
                collect_condition(
                    line,
                    source.reaches_right_edge,
                    tb.bedingung_x,
                    &cond_id,
                    &mut cur_cond,
                    &mut doc.conditions,
                );
                // Column names sit under their columns; a line that starts in
                // the description area is a segment-group caption, not a name.
                let starts_right = tokens(line).first().is_some_and(|k| k.x >= tb.desc_x + 10);
                if !t.is_empty() && (starts_right || t.starts_with("Kommunikation von")) {
                    tb.pending.push(line.to_owned());
                }
                continue;
            }
        }

        // ── Condition column ─────────────────────────────────────────────
        // Collected per row kind below, after the status expression that may
        // overflow into it has been read.

        // ── Rows ─────────────────────────────────────────────────────────
        if let Some(c) = seg_row.captures(line)
            // The tag sits in the Struktur column; `PID 27002` in a Bedingung
            // text does not.
            && c.get(2).map_or(0, |m| line[..m.start()].chars().count()) + 4 < tb.desc_x
        {
            let group = c.get(1).map(|m| m.as_str().to_owned());
            let nr = c[3].to_owned();
            cur_nr = Some(nr.clone());
            cur_group = group;
            de_occ.clear();
            cur_de = None;
            cur_code = None;
            let (cells, expr_end) =
                column_cells(tb, line, metrics, c.get(3).map_or(0, |m| m.end()));
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1).max(expr_end),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            let cells = take_pending(&mut pending_status, &mut doc, cells);
            if std::env::var_os("BDEW_DEBUG").is_some() {
                eprintln!(
                    "row {nr} cols={:?} tol={} cells={cells:?} | {}",
                    tb.columns.iter().map(|c| (c.x, c.pid)).collect::<Vec<_>>(),
                    tb.tol,
                    line.trim()
                );
            }
            for (ci, cell) in cells.into_iter().enumerate() {
                let target = tb.targets[ci];
                let af = &mut doc.anwendungsfaelle[target];
                // INVOIC AHB 1.0a ch. 3.1.1 pp. 18–19 prints the SG27 trigger without a segment status.
                if let Some(row) = af.rows.last_mut()
                    && row.group.is_some()
                    && row.group == cur_group
                    && row.before.is_none()
                {
                    row.before = Some(nr.clone());
                }
                if let Some(status) = cell {
                    af.rows.push(Row {
                        nr: Some(nr.clone()),
                        group: None,
                        before: None,
                        status: vec![status],
                    });
                    last_row[ci] = Some(af.rows.len() - 1);
                } else {
                    last_row[ci] = None;
                }
                last_el[ci] = None;
            }
            last = Last::Row;
            continue;
        }
        // The tag of a data-element row sits in the EDIFACT-Struktur column,
        // left of the Beschreibung. A description that wraps onto a line
        // opening with three capitals and four digits (`EEG 2014 §38`) is not
        // one.
        if let Some(c) = de_row.captures(line)
            && c.get(2).map_or(0, |m| line[..m.start()].chars().count()) + 4 < tb.desc_x
        {
            let Some(nr) = cur_nr.clone() else { continue };
            let de = c[3].to_owned();
            let occ = *de_occ
                .entry(de.clone())
                .and_modify(|n| *n += 1)
                .or_insert(0);
            cur_de = Some((de.clone(), occ));
            let rest_start = c.get(3).map_or(0, |m| m.end());
            let seg = by_nr.get(nr.as_str()).copied();
            let (code, cell_start) = leading_code(
                line,
                rest_start,
                tb.desc_x,
                seg,
                &de,
                occ,
                &lines[line_index + 1..],
            );
            cur_code = code.clone();
            let (cells, expr_end) = column_cells(tb, line, metrics, cell_start);
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1).max(expr_end),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            let cells = take_pending(&mut pending_status, &mut doc, cells);
            for (ci, cell) in cells.into_iter().enumerate() {
                let target = tb.targets[ci];
                let af = &mut doc.anwendungsfaelle[target];
                if let Some(op) = cell {
                    let idx = element_rule_index(af, &nr, &de, occ);
                    af.elements[idx].operands.push(Operand {
                        code: code.clone(),
                        operand: op,
                    });
                    last_el[ci] = Some(idx);
                } else {
                    last_el[ci] = None;
                }
            }
            last = Last::Element;
            continue;
        }
        if let Some(c) = group_row.captures(line)
            && c.get(1).map_or(0, |m| line[..m.start()].chars().count()) + 4 < tb.desc_x
        {
            let group = c[1].to_owned();
            let (cells, expr_end) =
                column_cells(tb, line, metrics, c.get(1).map_or(0, |m| m.end()));
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1).max(expr_end),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            let cells = take_pending(&mut pending_status, &mut doc, cells);
            for (ci, cell) in cells.into_iter().enumerate() {
                let target = tb.targets[ci];
                let af = &mut doc.anwendungsfaelle[target];
                if let Some(status) = cell {
                    af.rows.push(Row {
                        nr: None,
                        group: Some(group.clone()),
                        before: None,
                        status: vec![status],
                    });
                    last_row[ci] = Some(af.rows.len() - 1);
                } else {
                    last_row[ci] = None;
                }
                last_el[ci] = None;
            }
            // A wrapped group status belongs to this group even across a page break.
            cur_nr = None;
            cur_de = None;
            cur_code = None;
            cur_group = Some(group);
            last = Last::Row;
            continue;
        }

        // ── Continuations: code rows and wrapped status cells ────────────
        let toks = tokens(line);
        let Some(first) = toks.first() else { continue };
        if first.x >= tb.bedingung_x.saturating_sub(1) {
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            continue;
        }
        // Left-margin prose below UNT can reach the Bedingung column
        // (ORDERS AHB 1.1a ch. 4.2.1 p. 27 and 1.1b ch. 4.2 p. 24, after the 17110 table).
        if first.x + 8 < tb.desc_x
            && cur_nr
                .as_deref()
                .and_then(|nr| by_nr.get(nr))
                .is_some_and(|s| s.tag == "UNT")
        {
            commit_condition(&mut cur_cond, &mut doc.conditions);
            continue;
        }
        // A code of the current data element on its own row sits in the code
        // column, at the start of the Beschreibung column.
        let in_code_column = first.x + 8 >= tb.desc_x && first.x < tb.desc_x + 8;
        if let (true, Some(nr), Some((de, occ))) = (in_code_column, cur_nr.clone(), cur_de.clone())
            && let Some(seg) = by_nr.get(nr.as_str())
            && let Some(code) = read_code(seg, &de, occ, *first, &lines[line_index + 1..])
        {
            cur_code = Some(code.clone());
            let (cells, expr_end) = column_cells(
                tb,
                line,
                metrics,
                byte_end(line, first.x + first.text.chars().count()),
            );
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1).max(expr_end),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            // A code row of its own opens a new operand: what is buffered
            // under another code is the tail of *that* one, whatever this
            // row's cells look like (ORDRSP 1.1a prints `X [24] ∧` under
            // `E_0470` with `[492]` on the line before `E_0488`).
            if pending_status
                .iter()
                .any(|p| p.code.as_deref().is_some_and(|c| c != code))
            {
                flush_pending(&mut pending_status, &mut doc);
            }
            let cells = take_pending(&mut pending_status, &mut doc, cells);
            for (ci, cell) in cells.into_iter().enumerate() {
                let target = tb.targets[ci];
                let af = &mut doc.anwendungsfaelle[target];
                if let Some(op) = cell {
                    let idx = element_rule_index(af, &nr, &de, occ);
                    af.elements[idx].operands.push(Operand {
                        code: Some(code.clone()),
                        operand: op,
                    });
                    last_el[ci] = Some(idx);
                } else {
                    // The code's operands may follow on the next line
                    // (`E_0257` / `EBD Nr. E_0257  X  X`).
                    last_el[ci] = None;
                }
            }
            last = Last::Element;
            continue;
        }
        // Wrapped status / operand cells: only status-shaped tokens in the
        // column region. They are buffered: the label of a two-line cell can
        // sit on the line after its first half.
        //
        // The region starts where the leftmost column can reach, not at a
        // fixed offset into the Beschreibung column: a description wraps
        // inside its own column (`Realer Zählerüberlauf` / `geprüft`), and
        // counting that word as part of the region makes the whole line fail
        // the status-token test and drops the tail of every expression on it.
        let region_x = tb
            .columns
            .first()
            .map_or(0, |c| c.x.saturating_sub(tb.tol + 6))
            .max(tb.desc_x + 10);
        if tb.columns.len() == 1
            && first.x < region_x
            && matches!(last, Last::Row)
            && let Some(index) = last_row[0]
            && let row = &mut doc.anwendungsfaelle[tb.targets[0]].rows[index]
        {
            let tail: Vec<_> = toks
                .iter()
                .take_while(|t| t.x + 1 < tb.bedingung_x)
                .map(|t| t.text)
                .collect();
            // In a single-case table the publisher can left-align the second status at
            // Beschreibung (INVOIC AHB 1.0b, PID 31004, p. 27).
            let continued = row.group.is_some()
                && row.status.last().is_some_and(|s| is_open(s))
                && tail.iter().all(|t| !is_status_word(t));
            let clause = tail.join(" ");
            let alternative = first.x.abs_diff(tb.desc_x) <= 3
                && matches!(first.text, "Muss" | "Soll" | "Kann")
                && tail.len() > 1
                && edi_energy::profile::conditions::Status::parse(&clause).is_some();
            if !tail.is_empty()
                && (continued || alternative)
                && tail.iter().all(|t| is_status_token(t))
            {
                append_status(&mut row.status, &clause);
                collect_condition(
                    line,
                    source.reaches_right_edge,
                    tb.bedingung_x.saturating_sub(1),
                    &cond_id,
                    &mut cur_cond,
                    &mut doc.conditions,
                );
                continue;
            }
        }
        let region: Vec<_> = toks
            .iter()
            .filter(|k| k.x + 1 >= region_x && k.x + 1 < tb.bedingung_x)
            .collect();
        if region.is_empty()
            || !region.iter().all(|k| {
                is_status_token(k.text)
                    || is_disjunction_typo(k.text)
                    || strip_stray_bracket(k.text).is_some()
            })
        {
            collect_condition(
                line,
                source.reaches_right_edge,
                tb.bedingung_x.saturating_sub(1),
                &cond_id,
                &mut cur_cond,
                &mut doc.conditions,
            );
            if first.x < tb.desc_x + 10 {
                // A caption in the description column separates rows.
                flush_pending(&mut pending_status, &mut doc);
            }
            continue;
        }
        let (cells, expr_end) = column_cells(tb, line, metrics, 0);
        collect_condition(
            line,
            source.reaches_right_edge,
            tb.bedingung_x.saturating_sub(1).max(expr_end),
            &cond_id,
            &mut cur_cond,
            &mut doc.conditions,
        );
        let entries = cells
            .iter()
            .enumerate()
            .filter_map(|(ci, cell)| cell.as_ref().map(|c| (ci, c.clone())))
            .map(|(ci, cell)| PendingEntry {
                target: tb.targets[ci],
                row: last_row[ci],
                element: last_el[ci],
                cell,
            })
            .collect();
        pending_status.push(Pending {
            entries,
            kind: last,
            cells,
            nr: cur_nr.clone(),
            group: if matches!(last, Last::Row) && cur_nr.is_none() {
                cur_group.clone()
            } else {
                None
            },
            de: cur_de.clone(),
            code: cur_code.clone(),
        });
    }
    flush_pending(&mut pending_status, &mut doc);

    commit_condition(&mut cur_cond, &mut doc.conditions);
    if doc.anwendungsfaelle.is_empty() {
        return Err("no Anwendungsfall table found".into());
    }
    for af in &mut doc.anwendungsfaelle {
        resolve_group_before(af);
        infer_missing_statuses(af, &by_nr);
    }
    infer_missing_operands(&mut doc);
    rejoin_split_words(&mut doc, lines);
    Ok(doc)
}

/// Rejoin a word the column split across a line break.
///
/// The Bedingungen column is narrow, so a long compound wraps mid-word and the
/// halves arrive as two tokens — „Nachrichtenempfänge r", „Verwendungszeitra
/// um", „Zählpunktbezeichnu ng". A split word still reads as prose, so nothing
/// downstream refuses it; it simply makes the Bedingung unsearchable and its
/// element references harder to resolve.
///
/// No dictionary is needed, because the document is its own evidence: the whole
/// AHB is the vocabulary, and the correct spelling appears in it many times
/// over (`Nachrichtenempfänger` 63×) while the fragment appears only where the
/// wrap put it. A pair is joined when the corpus knows the joined form well and
/// clearly prefers it to the left fragment, which no ordinary word sequence
/// satisfies — joining „Wirkarbeit und" would need the corpus to hold
/// „Wirkarbeitund".
///
/// A hyphen the wrap left behind („über- mittelnde") is tested the same way,
/// against the joined form without it. A real German suspended compound
/// („Markt- bzw. Netzlokation") is safe: no corpus holds „Marktbzw".
fn rejoin_split_words(doc: &mut AhbDoc, lines: &[Line]) {
    let mut vocab: BTreeMap<&str, usize> = BTreeMap::new();
    for line in lines {
        for w in line.text.split_whitespace() {
            let w = w.trim_matches(|c: char| !c.is_alphabetic() && c != '-');
            if w.chars().any(char::is_alphabetic) {
                *vocab.entry(w).or_default() += 1;
            }
        }
    }
    // Preserve EDIFACT punctuation in codes and permanent hyphens in compounds.
    let mut printed = BTreeMap::<&str, usize>::new();
    for word in lines.iter().flat_map(|line| line.split_whitespace()) {
        let word = word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.' | ';' | '"'));
        *printed.entry(word).or_default() += 1;
    }
    let joined_is_the_word = |a: &str, b: &str| -> Option<String> {
        let (a_pre, a_core, a_post) = peel(a);
        let (b_pre, b_core, b_post) = peel(b);
        // Punctuation *between* the halves means the AHB put it there.
        if !a_post.is_empty() || !b_pre.is_empty() {
            return None;
        }
        let stem = a_core.strip_suffix('-').unwrap_or(a_core);
        if stem.chars().count() < 5 || b_core.chars().count() > 5 || b_core.is_empty() {
            return None;
        }
        if !stem.ends_with(|c: char| c.is_lowercase())
            || !b_core.starts_with(|c: char| c.is_lowercase())
        {
            return None;
        }
        if !stem.chars().all(char::is_alphabetic) || !b_core.chars().all(char::is_alphabetic) {
            return None;
        }
        let joined = format!("{stem}{b_core}");
        let seen = vocab.get(joined.as_str()).copied().unwrap_or(0);
        (seen >= 3 && seen > 2 * vocab.get(a_core).copied().unwrap_or(0))
            .then(|| format!("{a_pre}{joined}{b_post}"))
    };
    for text in doc.conditions.values_mut() {
        let mut repaired = String::new();
        for line in text.lines() {
            let left = repaired.rsplit(' ').next().unwrap_or_default();
            let Some(right) = line.split_whitespace().next() else {
                continue;
            };
            let (prefix, stem, tail) = peel(left);
            let right_core = right.trim_end_matches(|c: char| !c.is_alphanumeric());
            let merged = format!("{stem}{right_core}");
            let soft = stem.strip_suffix('-').map(|s| format!("{s}{right_core}"));
            let word = [Some(merged), soft]
                .into_iter()
                .flatten()
                .filter_map(|word| printed.get(word.as_str()).map(|count| (*count, word)))
                .max_by_key(|(count, _)| *count)
                .map(|(_, word)| word)
                .or_else(|| {
                    // A wrapped plural can be the handbook's only plural spelling.
                    (right_core == "e"
                        && stem.ends_with("räum")
                        && printed.contains_key(stem.replace("räum", "raum").as_str()))
                    .then(|| format!("{stem}e"))
                });
            if (stem.chars().count() >= 4 || stem.ends_with('-'))
                && tail.is_empty()
                && !right_core.is_empty()
                && let Some(word) = word
            {
                let keep = repaired.len() - left.len() + prefix.len();
                repaired.truncate(keep);
                repaired.push_str(&word);
                repaired.push_str(&line[right_core.len()..]);
            } else {
                if !repaired.is_empty() {
                    repaired.push(' ');
                }
                repaired.push_str(line);
            }
        }
        let words: Vec<&str> = repaired.split_whitespace().collect();
        let mut out: Vec<String> = Vec::with_capacity(words.len());
        let mut i = 0;
        while i < words.len() {
            if i + 1 < words.len()
                && let Some(joined) = joined_is_the_word(words[i], words[i + 1])
            {
                out.push(joined);
                i += 2;
            } else {
                out.push(words[i].to_owned());
                i += 1;
            }
        }
        *text = out.join(" ");
    }
}

/// A word split into its leading punctuation, its alphabetic core and its
/// trailing punctuation — „(Nachrichtenempfäng" is `("(", "Nachrichtenempfäng", "")`.
fn peel(w: &str) -> (&str, &str, &str) {
    let start = w.find(char::is_alphabetic).unwrap_or(w.len());
    let end = w[start..]
        .rfind(|c: char| c.is_alphabetic() || c == '-')
        .map_or(start, |i| {
            start + i + w[start + i..].chars().next().map_or(0, char::len_utf8)
        });
    (&w[..start], &w[start..end], &w[end..])
}

/// An operand cell printed without its operand letter takes the letter another
/// column prints for the same place.
///
/// An operand is a letter and an optional expression. A cell holding the
/// expression alone states no operand at all, and the validator reads the place
/// as unconditioned — for a code that means admitting it without the
/// precondition the AHB attaches. UTILTS AHB 1.1 does this four times, in the
/// `SG8 DTM` DE 2379 of Anwendungsfälle 25008 and 25009: their `[9P0..1]` and
/// `[10P0..1]` are printed as `X [9P0..1]` / `X [10P0..1]` in 25005, the same
/// data element and the same code.
///
/// The letter is taken from that evidence and never defaulted: a bare
/// expression with no such twin is left as it stands, for
/// `validate-profiles` to keep counting.
fn infer_missing_operands(doc: &mut AhbDoc) {
    // (data element, occurrence, code, expression) → the letter a column prints.
    let mut letters: BTreeMap<(String, u8, Option<String>, String), String> = BTreeMap::new();
    for af in &doc.anwendungsfaelle {
        for el in &af.elements {
            for op in &el.operands {
                let mut parts = op.operand.split_whitespace();
                let Some(letter) = parts.next().filter(|w| is_status_word(w)) else {
                    continue;
                };
                let expr = parts.collect::<Vec<_>>().join(" ");
                if expr.is_empty() {
                    continue;
                }
                letters.insert(
                    (el.de.clone(), el.occurrence, op.code.clone(), expr),
                    letter.to_owned(),
                );
            }
        }
    }
    for af in &mut doc.anwendungsfaelle {
        let named = af.pid.map_or_else(|| af.name.clone(), |p| p.to_string());
        for el in &mut af.elements {
            for op in &mut el.operands {
                if op
                    .operand
                    .split_whitespace()
                    .next()
                    .is_some_and(is_status_word)
                {
                    continue;
                }
                let key = (
                    el.de.clone(),
                    el.occurrence,
                    op.code.clone(),
                    op.operand.trim().to_owned(),
                );
                let Some(letter) = letters.get(&key) else {
                    continue;
                };
                eprintln!(
                    "warn    {named}: {} DE {} operand {:?} carries no operand letter; \
                     {letter} taken from the column that prints one",
                    el.nr, el.de, op.operand
                );
                op.operand = format!("{letter} {}", op.operand.trim());
            }
        }
    }
}

/// A segment row printed without a status in a column that marks the
/// segment's data elements (INVOIC `SG27 MOA` 00041) is in use: the MIG's
/// status stands in for the missing one.
fn infer_missing_statuses(af: &mut Anwendungsfall, by_nr: &BTreeMap<&str, &SegmentNode>) {
    let nrs: Vec<String> = af.elements.iter().map(|e| e.nr.clone()).collect();
    for nr in nrs {
        if af.rows.iter().any(|r| r.nr.as_deref() == Some(nr.as_str())) {
            continue;
        }
        let Some(seg) = by_nr.get(nr.as_str()) else {
            continue;
        };
        let status = if matches!(seg.status.as_str(), "M" | "R") {
            "Muss"
        } else {
            "Kann"
        };
        eprintln!(
            "warn    {}: {} {} has data-element operands but no status; {status} taken from the MIG",
            af.pid.map_or_else(|| af.name.clone(), |p| p.to_string()),
            seg.tag,
            nr
        );
        af.rows.push(Row {
            nr: Some(nr),
            group: None,
            before: None,
            status: vec![status.to_owned()],
        });
    }
}

/// A buffered status-only line.
struct Pending {
    entries: Vec<PendingEntry>,
    kind: Last,
    cells: Vec<Option<String>>,
    /// The row context, for a status whose row has no cell of its own yet.
    nr: Option<String>,
    group: Option<String>,
    de: Option<(String, u8)>,
    code: Option<String>,
}

struct PendingEntry {
    target: usize,
    row: Option<usize>,
    element: Option<usize>,
    cell: String,
}

/// Append buffered status lines to the rows they followed.
fn flush_pending(pending: &mut Vec<Pending>, doc: &mut AhbDoc) {
    // Rows this flush created, so the *second* buffered line of one wrapped
    // cell extends the row the first opened instead of opening another.
    //
    // A row printed with its statuses on the following lines has no row index
    // to append to — that is why the `None` arm creates one. UTILMD Strom 2.1
    // PID 55043 `SG10` wraps over two of them (`Muss [386]` / `∧ [387]`), and
    // without this the tail became a row of its own carrying an expression
    // with no status word, which reads as no condition at all.
    let mut opened: BTreeMap<(usize, Option<String>, Option<String>), usize> = BTreeMap::new();
    for p in pending.drain(..) {
        for e in p.entries {
            let af = &mut doc.anwendungsfaelle[e.target];
            match p.kind {
                Last::Row => match e.row {
                    Some(ri) => append_status(&mut af.rows[ri].status, &e.cell),
                    None if p.nr.is_some() || p.group.is_some() => {
                        let key = (e.target, p.nr.clone(), p.group.clone());
                        match opened.get(&key) {
                            Some(&ri) => append_status(&mut af.rows[ri].status, &e.cell),
                            None => {
                                opened.insert(key, af.rows.len());
                                af.rows.push(Row {
                                    nr: p.nr.clone(),
                                    group: p.group.clone(),
                                    before: None,
                                    status: vec![e.cell.clone()],
                                });
                            }
                        }
                    }
                    None => {}
                },
                Last::Element => match (e.element, &p.nr, &p.de) {
                    (Some(ei), _, _) => append_operand(&mut af.elements[ei].operands, &e.cell),
                    // A code entry whose operands sit on the next line.
                    (None, Some(nr), Some((de, occ))) => {
                        let idx = element_rule_index(af, nr, de, *occ);
                        af.elements[idx].operands.push(Operand {
                            code: p.code.clone(),
                            operand: e.cell.clone(),
                        });
                    }
                    _ => {}
                },
                Last::None => {}
            }
        }
    }
}

/// Decide where buffered status lines belong once a labelled row arrives:
/// when that row's own cells are empty or are themselves mid-expression, the
/// buffer is the first half of its cells; otherwise it belonged to the row
/// before.
fn take_pending(
    pending: &mut Vec<Pending>,
    doc: &mut AhbDoc,
    cells: Vec<Option<String>>,
) -> Vec<Option<String>> {
    if pending.is_empty() {
        return cells;
    }
    let fragment = cells.iter().flatten().all(|c| is_expression_tail(c));
    let all_empty = cells.iter().all(Option::is_none);
    if !(fragment || all_empty) {
        flush_pending(pending, doc);
        return cells;
    }
    let mut merged: Vec<Option<String>> = vec![None; cells.len()];
    for p in pending.drain(..) {
        for (ci, cell) in p.cells.into_iter().enumerate() {
            if let Some(c) = cell
                && ci < merged.len()
            {
                match &mut merged[ci] {
                    Some(m) => {
                        m.push(' ');
                        m.push_str(&c);
                    }
                    None => merged[ci] = Some(c),
                }
            }
        }
    }
    for (ci, cell) in cells.into_iter().enumerate() {
        if let Some(c) = cell {
            match &mut merged[ci] {
                Some(m) => {
                    m.push(' ');
                    m.push_str(&c);
                }
                None => merged[ci] = Some(c),
            }
        }
    }
    merged
}

/// Statuses wrap onto continuation lines as either a second AHB status
/// (`Soll [3]` under `Muss [2]`) or the tail of a long condition expression
/// (`[41]` under `Muss [7] ∧`). A tail continues the last status; a new
/// status word starts one.
fn append_status(statuses: &mut Vec<String>, cell: &str) {
    for part in split_statuses(cell) {
        let starts_new =
            part.starts_with("Muss") || part.starts_with("Soll") || part.starts_with("Kann");
        match statuses.last_mut() {
            Some(last) if !starts_new => {
                last.push(' ');
                last.push_str(part);
            }
            _ => statuses.push(part.to_owned()),
        }
    }
}

/// Cut a cell before every status word after the first.
///
/// A wrapped cell can carry the tail of one status and the whole of the next:
/// IFTSTA 2.0h prints `Muss [56] ∧` on the `SG15` row and `[58]  Soll [71]`
/// under it. `Muss`, `Soll` and `Kann` are reserved — no Bedingung expression
/// holds one — so each opens a status of its own.
fn split_statuses(cell: &str) -> Vec<&str> {
    let mut cuts = vec![0];
    let mut at = 0;
    for word in cell.split_whitespace() {
        let start = at + cell[at..].find(word).unwrap_or(0);
        if start > 0 && matches!(word, "Muss" | "Soll" | "Kann") {
            cuts.push(start);
        }
        at = start + word.len();
    }
    cuts.push(cell.len());
    cuts.windows(2)
        .map(|w| cell[w[0]..w[1]].trim())
        .filter(|p| !p.is_empty())
        .collect()
}

/// A further operand of the same element (`S [165]` under `M [212]`) is its
/// own entry; a bare condition tail continues the last one.
fn append_operand(operands: &mut Vec<Operand>, cell: &str) {
    let starts_new = matches!(cell.split_whitespace().next(), Some("X" | "M" | "S" | "K"));
    match operands.last_mut() {
        Some(last) if !starts_new => {
            last.operand.push(' ');
            last.operand.push_str(cell);
        }
        Some(last) => {
            let code = last.code.clone();
            operands.push(Operand {
                code,
                operand: cell.to_owned(),
            });
        }
        None => operands.push(Operand {
            code: None,
            operand: cell.to_owned(),
        }),
    }
}

/// A token an AHB status cell can hold: the status word, or a piece of the
/// Bedingung expression that follows it.
fn is_status_token(t: &str) -> bool {
    is_status_word(t) || is_expression_fragment(t)
}

/// A Latin `V` typed for `∨`.
///
/// The AHBs set the operator as U+2228 throughout — INVOIC 1.0a and 1.0b
/// print it 29 times and slip twice, both inside the one `SG2 LOC` DE 3225
/// expression of the Rechnung Sonstige Leistung. Read as prose the slip
/// disqualifies the whole continuation line, so the expression's middle third
/// never reaches the profile and the place is judged unconditioned. Only the
/// Anwendungsfall columns are read through this, so a `V` of the Beschreibung
/// column stays prose.
fn is_disjunction_typo(t: &str) -> bool {
    t == "V"
}

/// A citation the AHB closes twice — `[2080]]` — with the stray bracket off.
///
/// `]` closes nothing, so a token that reads as an expression only without a
/// trailing one is that token plus a slip of the pen. UTILMD Strom 2.1 prints
/// `[2080]` eleven times and `[2080]]` once, as the last operand of PID 55692's
/// `SG6` `Soll [8] ∧ [301] ∧ [2080]`. Left as it stands the token is prose, the
/// continuation line carrying it is refused whole, and the expression keeps its
/// operator and loses what it applies to.
///
/// Narrow by construction: a token that already reads is returned unchanged, so
/// this can only ever rescue one that does not.
fn strip_stray_bracket(t: &str) -> Option<&str> {
    let trimmed = t.strip_suffix(']')?;
    (!is_expression_fragment(t) && is_expression_fragment(trimmed)).then_some(trimmed)
}

/// The status word or column operand a cell opens with.
fn is_status_word(t: &str) -> bool {
    matches!(t, "Muss" | "Soll" | "Kann" | "X" | "x" | "M" | "S" | "K")
        || t.starts_with("Muss")
        || t.starts_with("Soll")
        || t.starts_with("Kann")
}

/// Whether every character of `t` belongs to a Bedingung expression.
///
/// The AHB sets an expression without spaces around its parentheses, so a
/// word of the Bedingung column is any run of `(`, `)`, the three operators
/// and `[n]` citations — `X`, `(([939]`, `[322]))`, `[4P0..1]`, `⊻`. Reading
/// only the shapes with a bracket at either end drops the rest of the
/// expression on the floor, and the status is then judged unconditioned.
fn is_expression_fragment(t: &str) -> bool {
    let mut rest = t;
    let mut any = false;
    while let Some(c) = rest.chars().next() {
        match c {
            '(' | ')' | '∧' | '∨' | '⊻' => {
                rest = &rest[c.len_utf8()..];
                any = true;
            }
            '[' => {
                let Some(close) = rest.find(']') else {
                    return false;
                };
                if !is_condition_ref(&rest[1..close]) {
                    return false;
                }
                rest = &rest[close + 1..];
                any = true;
            }
            _ => return false,
        }
    }
    any
}

/// What can stand between the brackets of a citation: a Bedingung number
/// (`10`, `2061`), a Zeitpunktangabe (`UB1`), or a Paket with its optional
/// Paketmerkmal (`1P`, `4P0..1`, `2P0..n`) — Allgemeine Festlegungen 6.1d
/// Kap. 6.4 and 6.9.2.
fn is_condition_ref(id: &str) -> bool {
    if let Some(n) = id.strip_prefix("UB") {
        return n.len() == 1 && n.chars().all(|c| c.is_ascii_digit());
    }
    let (number, rest) = match id.find('P') {
        Some(i) => (&id[..i], Some(&id[i + 1..])),
        None => (id, None),
    };
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    match rest {
        None | Some("") => true,
        Some(merkmal) => merkmal.split_once("..").is_some_and(|(low, high)| {
            !low.is_empty()
                && low.chars().all(|c| c.is_ascii_digit())
                && (high == "n" || (!high.is_empty() && high.chars().all(|c| c.is_ascii_digit())))
        }),
    }
}

/// Whether a Bedingung expression so far is syntactically unfinished — it ends
/// on a binary operator, or it has an unclosed `(`.
///
/// What it settles is where a cell ends and the Bedingung column begins. That
/// boundary is read off position, and position alone gets it wrong when the
/// last column's expression runs past its own nominal edge: MSCONS 3.1g prints
/// `X ([32] ∧ ([33] ∨ [36] ∨ [42]` with the Bedingung column's OBIS text after
/// it on the same line, and `[42]` sits where that column is expected. An
/// expression waiting on an operand cannot have ended, so a `[n]` one space
/// behind an open cell is that cell's operand however far right it is printed.
fn is_open(expr: &str) -> bool {
    let trimmed = expr.trim_end();
    if trimmed.ends_with(['∧', '∨', '⊻']) {
        return true;
    }
    let opens = trimmed.matches('(').count();
    let closes = trimmed.matches(')').count();
    opens > closes
}

/// Whether a cell is the middle of an expression rather than one in its own
/// right.
///
/// Asked of a labelled row's own cells, to tell a row whose expression began on
/// the line above from one that opens its own. The first character does not
/// answer it: `[33]) ⊻` and `[9P0..1]` both start with a bracket, and only the
/// first is a tail. What answers it is whether the cell stands alone — balanced
/// parentheses, opening on neither a binary operator nor a closing bracket, and
/// not ending on one.
///
/// UTILTS 1.1 needs the distinction. Its `SG8 DTM 2380` expression wraps over
/// five lines, and the `SG8 DTM 2379` row below it carries `[9P0..1]` — a
/// complete Paket operand, printed without the `X` its two sibling columns
/// carry. Read as a tail it swallowed the whole buffered expression, leaving
/// DE 2380 with its first line and DE 2379 with everything else.
///
/// Three questions in order, because the shapes overlap:
///
/// 1. A cell opening with a status word or an operand letter opens its own
///    statement, however it ends — `X [153] ∧` is a wrapped status, not a tail.
/// 2. A status word *after* the first token means the cell is a tail with the
///    next status behind it — `[138] X ((…))`, which [`split_statuses`] cuts
///    apart once it has been appended.
/// 3. Otherwise it is a tail only if it cannot stand on its own: it opens on a
///    binary operator or a closing bracket, ends on a binary operator, or its
///    parentheses do not balance.
fn is_expression_tail(cell: &str) -> bool {
    let trimmed = cell.trim();
    let mut tokens = trimmed.split_whitespace();
    if tokens.next().is_some_and(is_status_word) {
        return false;
    }
    if tokens.any(is_status_word) {
        return true;
    }
    trimmed.starts_with(['∧', '∨', '⊻', ')'])
        || is_open(trimmed)
        || trimmed.matches(')').count() > trimmed.matches('(').count()
}

/// The byte offset of character `char_idx`.
fn byte_end(line: &str, char_idx: usize) -> usize {
    line.char_indices()
        .nth(char_idx)
        .map_or(line.len(), |(b, _)| b)
}

fn column_tolerance(cols: &[Column], bedingung_x: usize) -> usize {
    let mut xs: Vec<usize> = cols.iter().map(|c| c.x).collect();
    xs.push(bedingung_x);
    let min_gap = xs
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .min()
        .unwrap_or(24);
    (min_gap / 2).clamp(6, 14)
}

fn nearest(tb: &Table, x: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (i, c) in tb.columns.iter().enumerate() {
        let d = c.x.abs_diff(x);
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.filter(|(d, _)| *d <= tb.tol + 4).map(|(_, i)| i)
}

/// Hand each word of a header line to the column whose centre is nearest the
/// word's centre. Header text is centred under its column and adjacent
/// columns' names touch, so words — not phrases — are the unit; a word one
/// space after its predecessor stays with the predecessor's column on a tie.
fn assign_header_text(
    tb: &mut Table,
    line: &str,
    from_x: usize,
    mut f: impl FnMut(&mut Column, &str),
) {
    let mut prev: Option<(usize, usize)> = None; // (end, column)
    let mut parts: Vec<Vec<&str>> = vec![Vec::new(); tb.columns.len()];
    for k in tokens(line) {
        let end = rendered_end(k.x, k.text);
        if k.x < from_x || k.x + 1 >= tb.bedingung_x {
            prev = None;
            continue;
        }
        let centre = rendered_centre(k.x, k.text);
        let mut best: Option<(usize, usize)> = None; // (distance, column)
        for (i, c) in tb.columns.iter().enumerate() {
            let d = c.x.abs_diff(centre);
            let wins = match best {
                None => true,
                Some((bd, bi)) => {
                    d < bd
                        || (d == bd
                            && prev.is_some_and(|(pe, pc)| pc == i && k.x <= pe + 1)
                            && bi != i)
                }
            };
            if wins {
                best = Some((d, i));
            }
        }
        let Some((_, ci)) = best else { continue };
        parts[ci].push(k.text);
        prev = Some((end, ci));
    }
    for (ci, words) in parts.into_iter().enumerate() {
        if !words.is_empty() {
            f(&mut tb.columns[ci], &words.join(" "));
        }
    }
}

/// Adjacent complete role pairs have an explicit separator even when the PDF
/// centres individual words nearer the neighbouring PID.
fn assign_complete_role_pairs(table: &mut Table, line: &str, from: usize) -> bool {
    let words: Vec<_> = tokens(line)
        .into_iter()
        .filter(|t| t.x >= from && t.x < table.bedingung_x)
        .collect();
    if words.len() != 3 * table.columns.len()
        || !words.chunks_exact(3).all(|p| {
            p[1].text == "an"
                && [p[0].text, p[2].text]
                    .iter()
                    .all(|role| role.chars().all(|c| c.is_alphabetic() && c.is_uppercase()))
        })
    {
        return false;
    }
    for (column, pair) in table.columns.iter_mut().zip(words.chunks_exact(3)) {
        column.communication = format!("{} an {}", pair[0].text, pair[2].text);
    }
    true
}

fn join_roles(roles: &mut String, fragment: &str) {
    // PARTIN AHB 1.1 pp. 11 and 31 breaks role lists at a slash and inside ÜNB.
    let first = fragment.split([' ', '/']).next().unwrap_or_default();
    if (roles.ends_with('/') && !roles.ends_with(" /"))
        || (roles.ends_with("/Ü") && first == "NB")
        || (roles.ends_with("/ÜN") && first == "B")
    {
        roles.push_str(fragment);
    } else {
        join_name(roles, fragment);
    }
}

/// Join a wrapped name fragment: `Abschlags-` + `rechnung` → `Abschlagsrechnung`.
fn join_name(name: &mut String, frag: &str) {
    if name.is_empty() {
        name.push_str(frag);
    } else if name.ends_with('-') && frag.chars().next().is_some_and(char::is_lowercase) {
        name.pop();
        name.push_str(frag);
    } else {
        name.push(' ');
        name.push_str(frag);
    }
}

fn finish_header(
    tb: &mut Table,
    chapter: &Option<String>,
    doc: &mut AhbDoc,
    by_key: &mut BTreeMap<String, usize>,
) {
    tb.header_done = true;
    tb.targets = tb
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            // Without Prüfidentifikatoren the columns keep their order from
            // table to table, and only the first table names them.
            let key = c
                .pid
                .map_or_else(|| format!("col:{i}"), |p| format!("pid:{p}"));
            *by_key.entry(key).or_insert_with(|| {
                doc.anwendungsfaelle.push(Anwendungsfall {
                    pid: c.pid,
                    name: c.name.clone(),
                    communication: Some(c.communication.clone()).filter(|s| !s.is_empty()),
                    chapter: chapter.clone(),
                    rows: Vec::new(),
                    elements: Vec::new(),
                });
                doc.anwendungsfaelle.len() - 1
            })
        })
        .collect();
}

/// What one space measures between two words of one cell, in PDF points.
///
/// Over the 32 AHBs the mirror holds, the blank between two words of one
/// Bedingung expression clusters hard at 2.0–2.4 pt. Where two columns meet
/// it settles nothing on its own — 0.24 pt in UTILMD Strom 2.1, whose cells
/// touch, 2.2 pt in IFTSTA 2.0h, 3.5 pt in PARTIN 1.0f — so which column a
/// word belongs to is read off its position; the blank only says whether a
/// word that reaches past the boundary is still the cell's last word.
const SPACE_MIN_PT: f64 = 1.5;
const SPACE_MAX_PT: f64 = 2.6;

/// The widest blank that still joins two words of one cell, in PDF points.
///
/// Beyond it the word is not part of the cell at all — the Beschreibung
/// column's own text.
const CELL_GAP_MAX_PT: f64 = 12.0;

/// Which column's half of the table a word falls in — the column nearest the
/// middle of its glyphs, the right-hand one when it sits exactly between two.
///
/// The middle, not the left edge: a word of the Bedingung column is set in a
/// narrower face than the Beschreibung column's, so `([940][147]))` is thirteen
/// characters wide on the grid but twenty-two cells long, and starts a whole
/// half-column left of where it belongs.
fn territory(columns: &[Column], centre: usize) -> usize {
    let mut best = 0;
    for (i, c) in columns.iter().enumerate() {
        if c.x.abs_diff(centre) <= columns[best].x.abs_diff(centre) {
            best = i;
        }
    }
    best
}

/// The status text printed under each column on this line, from byte offset
/// `from` on, and the grid column where the last status glyph ends.
///
/// A cell is a status word with the brackets and operators that follow it
/// (or, on a continuation line, a run of brackets and operators). Cells are
/// centred under their column, so each is assigned by its centre — a long
/// expression's first word can start well left of the column it belongs to.
/// An expression may run past the Bedingung column's left edge; it ends at
/// the first `[n]` that is followed by prose rather than by an operator.
///
/// Where one cell ends and the next column's begins is read off two things.
/// A cell that stays in its own half of the table is one cell; a word that
/// reaches into the next column's half still belongs to the cell it follows
/// while it is only a space away from it ([`SPACE_MIN_PT`]…[`SPACE_MAX_PT`]).
/// Neighbouring
/// columns' cells can be printed all but touching — in PARTIN 1.0f the three
/// `Kommunikationsdaten` columns leave 3.5 pt between `([940][7]))` and the
/// next column's `∨` against 2.0 pt for the space inside each of them — so
/// neither test carries it alone.
fn column_cells(
    tb: &mut Table,
    line: &str,
    metrics: &[Metric],
    from: usize,
) -> (Vec<Option<String>>, usize) {
    let mut cells: Vec<Option<String>> = vec![None; tb.columns.len()];
    let base = line[..from].chars().count();
    let toks = tokens(line);
    // (start, end, territory of the first word, text)
    let mut raw: Vec<(usize, usize, usize, String)> = Vec::new();
    // The rightmost grid column a status glyph occupies: the Bedingung
    // column's own text starts at a real grid position, so the boundary
    // between them has to be measured on the grid.
    let mut grid_end = 0;
    for (i, k) in toks.iter().enumerate() {
        let x = k.x;
        if x < base {
            continue;
        }
        // Two slips the AHBs carry: a `V` between two expression tokens is the
        // disjunction, and a citation closed twice is that citation.
        let text = if is_disjunction_typo(k.text)
            && !raw.is_empty()
            && toks.get(i + 1).is_some_and(|n| is_status_token(n.text))
        {
            "∨"
        } else {
            strip_stray_bracket(k.text).unwrap_or(k.text)
        };
        // REQOTE AHB 1.1 p. 30 prints “Mus” for SG14 CTA 00025. Retain the
        // unreadable status so the group keeps its trigger and review is possible.
        if !is_status_token(text) && text != "Mus" {
            if x + 1 >= tb.bedingung_x {
                break;
            }
            continue;
        }
        let is_operator = matches!(text, "∧" | "∨" | "⊻" | ")");
        let metric = metric_of(metrics, i, x);
        // A `[n]` with prose after it, right of the last column, is the
        // Bedingung column's text and says where that column starts — unless
        // the cell it would end is still open and this `[n]` is one space
        // behind it, in which case it is that cell's next operand printed past
        // the column's nominal edge. Both hold in MSCONS 3.1g, where the last
        // column's `… [36] ∨ [42]` is followed on the same line by the
        // Bedingung column's OBIS text.
        let continues_open_cell = raw
            .last()
            .is_some_and(|(_, _, _, cell): &(usize, usize, usize, String)| is_open(cell))
            && metric
                .and_then(|m| m.gap)
                .is_some_and(|gap| gap <= SPACE_MAX_PT);
        if text.starts_with('[')
            && !continues_open_cell
            && toks.get(i + 1).is_some_and(|n| !is_status_token(n.text))
            && x > tb.columns.last().map_or(0, |c| c.x + tb.tol)
        {
            tb.bedingung_x = tb.bedingung_x.min(x);
            break;
        }
        if x + 1 >= tb.bedingung_x {
            let next_continues = toks
                .get(i + 1)
                .is_some_and(|n| matches!(n.text, "∧" | "∨" | "⊻" | ")"));
            let continues =
                !raw.is_empty() && (is_operator || (text.starts_with('[') && next_continues));
            if !continues {
                break;
            }
        }
        let is_word = is_status_word(text);
        // `x` for `X` is a typo the AHBs carry now and then.
        let word = if text == "x" { "X" } else { text };
        let end = metric.map_or_else(|| rendered_end(x, text), |m| m.end);
        let here = territory(&tb.columns, (x + end) / 2);
        grid_end = grid_end.max(x + text.chars().count());
        let joins = match raw.last() {
            None => false,
            Some((first_x, last_end, cell, _)) => {
                if *cell == here {
                    // Inside one column's half of the table, everything is one
                    // cell — as long as it is not a whole column away, which
                    // is what a status-shaped word in the Beschreibung column
                    // would be.
                    metric
                        .and_then(|m| m.gap)
                        .map_or(x <= *last_end + 2, |gap| gap <= CELL_GAP_MAX_PT)
                } else {
                    // A cell is centred, so its last word — nearly always the
                    // operator an expression breaks after — can reach into the
                    // next column's half. It still belongs to the cell it
                    // follows when it is one space behind it and narrow enough
                    // not to be a cell in its own right. A word as wide as a
                    // column is: IFTSTA 2.0h prints `([940][147]))` once per
                    // column, one space apart, each filling its own.
                    //
                    // The blank settles it only where the columns are set
                    // apart. Where they are set flush it does not: on the
                    // continuation line of a wrapped MSCONS row the two columns
                    // print `[93]) ∧ [126]` twice, 2.4 pt apart against 2.0 pt
                    // inside each — a difference no threshold separates, and
                    // each word is as narrow as the last word of one cell. The
                    // table's own geometry does separate them. A cell is set
                    // inside its column, so it cannot be wider than the step
                    // from one column to the next without running into its
                    // neighbour: joined, the MSCONS pair measures 30 cells
                    // against a 22-cell step and is two cells; INVOIC 1.0a's
                    // `X [908] [85]`, whose trailing `[85]` reaches into the
                    // next column's half, measures 18 against 21 and is one.
                    let step = tb.columns[here].x.abs_diff(tb.columns[*cell].x);
                    end - *first_x <= step
                        && metric.and_then(|m| m.gap).is_some_and(|gap| {
                            (SPACE_MIN_PT..=SPACE_MAX_PT).contains(&gap) && end - x <= 2 * tb.tol
                        })
                }
            }
        };
        match raw.last_mut() {
            Some((_, last_end, _, text)) if !is_word && joins => {
                text.push(' ');
                text.push_str(word);
                *last_end = end;
            }
            _ => raw.push((x, end, here, word.to_owned())),
        }
    }
    // ORDERS AHB 1.1a ch. 4.4.3 pp. 40–44 prints long SG29 conditions to the left of the sole PID.
    let sole_group_column = tb.columns.len() == 1
        && line[..from]
            .trim()
            .strip_prefix("SG")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
        && line[from..]
            .split_whitespace()
            .next()
            .is_some_and(is_status_word);
    for (start, end, _, text) in raw {
        let centre = (start + end) / 2;
        // A cell is centred under its column; a `[n]` further off is the
        // Bedingung column's own text.
        let Some((ci, _)) = tb
            .columns
            .iter()
            .enumerate()
            .min_by_key(|(_, c)| c.x.abs_diff(centre))
            .filter(|(_, c)| {
                c.x.abs_diff(centre) <= tb.tol + 6
                    || (sole_group_column
                        && start < c.x
                        && text.split_whitespace().next().is_some_and(is_status_word))
            })
        else {
            continue;
        };
        match &mut cells[ci] {
            Some(s) => {
                s.push(' ');
                s.push_str(&text);
            }
            None => cells[ci] = Some(text),
        }
    }
    (cells, grid_end)
}

/// Whether the token after the data-element number is a code the MIG admits
/// for that element, and where the operand cells start.
fn leading_code(
    line: &str,
    rest_start: usize,
    desc_x: usize,
    seg: Option<&SegmentNode>,
    de: &str,
    occ: u8,
    following: &[Line],
) -> (Option<String>, usize) {
    let rest = &line[rest_start..];
    let base = line[..rest_start].chars().count();
    let Some(first) = tokens(rest).first().copied() else {
        return (None, rest_start);
    };
    let x = base + first.x;
    if x + 1 < desc_x + 12 && (looks_like_code(first.text) || first.text.ends_with('-')) {
        let end = rest_start + byte_end(rest, first.x + first.text.chars().count());
        let token = super::Tok {
            x,
            text: first.text,
        };
        if let Some(code) = seg.and_then(|s| read_code(s, de, occ, token, following)) {
            return (Some(code), end);
        }
    }
    (None, rest_start)
}

/// A wrapped Codeliste keeps its code column on the next line. Its printed digit
/// distinguishes MIG entries with the same prefix (UTILMD AHB Gas 1.2, ch. 6.4, p. 277).
fn read_code(
    seg: &SegmentNode,
    de: &str,
    occ: u8,
    first: super::Tok<'_>,
    following: &[Line],
) -> Option<String> {
    let token = first.text;
    if admits_code(seg, de, occ, token) {
        return Some(token.to_owned());
    }
    // UTILMD AHB Gas 1.2 ch. 5.1 p. 21 prints GABi-RLMNEV on three lines in one code column.
    if token.ends_with('-') {
        let codes = &element(seg, de, occ)?.codes;
        let mut joined = token.to_owned();
        for line in following {
            let suffix = tokens(line).first().copied()?;
            if suffix.x.abs_diff(first.x) > 1 {
                return None;
            }
            joined.push_str(suffix.text);
            if codes.iter().any(|entry| entry.code == joined) {
                return Some(joined);
            }
            if !codes.iter().any(|entry| entry.code.starts_with(&joined)) {
                return None;
            }
        }
        return None;
    }
    let next_line = following.first().map(|line| line.text.as_str());
    // COMDIS AHB 1.0h p. 6 (UNH) and CONTRL AHB 1.0 p. 26 (UCM) wrap DE0065.
    // The aligned printed suffix and the full MIG code establish the message type.
    if matches!(seg.tag.as_str(), "UNH" | "UCM")
        && de == "0065"
        && let Some(suffix) = next_line.and_then(|line| tokens(line).into_iter().next())
        && suffix.x.abs_diff(first.x) <= 1
        && suffix.text.bytes().all(|byte| byte.is_ascii_uppercase())
    {
        let joined = format!("{token}{}", suffix.text);
        if admits_code(seg, de, occ, &joined) {
            return Some(joined);
        }
    }
    let b = token.as_bytes();
    let shape = b.len() == 5
        && b[0].is_ascii_uppercase()
        && b[1] == b'_'
        && b[2..].iter().all(u8::is_ascii_digit);
    if !shape {
        return None;
    }
    if let Some(suffix) = next_line.and_then(|line| tokens(line).into_iter().next())
        && suffix.x.abs_diff(first.x) <= 1
        && suffix.text.len() == 1
        && suffix.text.as_bytes()[0].is_ascii_digit()
    {
        let joined = format!("{token}{}", suffix.text);
        return admits_code(seg, de, occ, &joined).then_some(joined);
    }
    let el = element(seg, de, occ).or_else(|| element(seg, de, 0))?;
    let mut hits = el
        .codes
        .iter()
        .filter(|c| c.code.len() == token.len() + 1 && c.code.starts_with(token));
    let hit = hits.next()?;
    hits.next().is_none().then(|| hit.code.clone())
}

fn element<'a>(seg: &'a SegmentNode, de: &str, occ: u8) -> Option<&'a super::mig::Element> {
    let mut n = 0u8;
    for el in &seg.elements {
        if el.id == de {
            if n == occ {
                return Some(el);
            }
            n += 1;
        }
        for comp in &el.components {
            if comp.id == de {
                if n == occ {
                    return Some(comp);
                }
                n += 1;
            }
        }
    }
    None
}

/// Whether `token` is a code entry of data element `de`: one the MIG lists,
/// or — where the MIG lists none — a Prüfidentifikator, which the AHB
/// enumerates as codes of `RFF+Z13` DE 1154.
fn admits_code(seg: &SegmentNode, de: &str, occ: u8, token: &str) -> bool {
    element(seg, de, occ)
        .or_else(|| element(seg, de, 0))
        .is_some_and(|el| {
            el.codes.iter().any(|c| c.code == token)
                || (el.codes.is_empty()
                    && token.len() == 5
                    && token.chars().all(|c| c.is_ascii_digit()))
        })
}

fn element_rule_index(af: &mut Anwendungsfall, nr: &str, de: &str, occ: u8) -> usize {
    if let Some(i) = af
        .elements
        .iter()
        .position(|e| e.nr == nr && e.de == de && e.occurrence == occ)
    {
        return i;
    }
    af.elements.push(ElementRule {
        nr: nr.to_owned(),
        de: de.to_owned(),
        occurrence: occ,
        operands: Vec::new(),
    });
    af.elements.len() - 1
}

/// Text in the Bedingung column: `[n]` opens a condition, following text
/// continues it. The longest reading of a number wins — the same Bedingung is
/// printed wherever it is cited, and a page break can cut one short.
///
/// A `[n]` right after „Bedingung(en)", an operator or another citation — on
/// the same line or at the end of the one before — is a citation inside
/// another condition's sentence, not a legend entry: „bei der die Bedingungen
/// `[266] ∧ [479]` an der Segmentgruppe erfüllt ist". Reading it as a definition
/// gives `[479]` the rest of that sentence and cuts the citing one short
/// (UTILMD AHB Strom 2.2, `[2010]`).
fn collect_condition(
    line: &str,
    reaches_right_edge: bool,
    from_x: usize,
    cond_id: &Regex,
    cur: &mut Option<(String, String)>,
    conditions: &mut BTreeMap<String, String>,
) {
    let toks: Vec<_> = tokens(line).into_iter().filter(|k| k.x >= from_x).collect();
    if toks.is_empty() {
        return;
    }
    // „Bedingung(en)", an operator joining citations, or another citation.
    let cites = |word: Option<&str>| {
        word.is_some_and(|w| {
            matches!(
                w,
                "Bedingung" | "Bedingungen" | "∧" | "∨" | "⊻" | "und" | "oder"
            ) || cond_id.is_match(w)
        })
    };
    let mut buf = String::new();
    for k in toks {
        // The word before this token: in this line's text so far, or at the
        // end of the condition the previous line left open.
        let before = buf.split_whitespace().next_back().or_else(|| {
            cur.as_ref()
                .and_then(|(_, acc)| acc.split_whitespace().next_back())
        });
        let opens = !cites(before);
        if let Some(c) = cond_id.captures(k.text).filter(|_| opens) {
            if !buf.is_empty() {
                append_condition(buf.trim(), cur);
                buf.clear();
            }
            commit_condition(cur, conditions);
            *cur = Some((c[1].to_owned(), String::new()));
            conditions.entry(c[1].to_owned()).or_default();
            continue;
        }
        buf.push_str(k.text);
        buf.push(' ');
    }
    if !buf.trim().is_empty() {
        append_condition(buf.trim(), cur);
        if reaches_right_edge && let Some((_, text)) = cur {
            text.push('\n');
        }
    }
}

/// Where the Paket table's Paketvoraussetzung and Bedingungen columns start.
#[derive(Debug, Clone, Copy)]
struct PackageTable {
    pv: usize,
    bed: usize,
}

fn append_condition(text: &str, cur: &mut Option<(String, String)>) {
    let Some((_, acc)) = cur else { return };
    if !acc.is_empty() && !acc.ends_with('\n') {
        acc.push(' ');
    }
    acc.push_str(text);
}

/// An adjacent repeat of a 3-to-7 word phrase — „in der Rolle LF in der Rolle
/// LF". The wrap repair fired twice, or two readings of the same sentence were
/// accumulated without a commit between them.
fn stutters(text: &str) -> bool {
    let w: Vec<&str> = text.split_whitespace().collect();
    (3..=7).any(|n| {
        w.len() >= 2 * n && (0..=w.len() - 2 * n).any(|i| w[i..i + n] == w[i + n..i + 2 * n])
    })
}

/// How much of the sentence a reading actually carries: its word count with
/// adjacent duplicated phrases discounted.
///
/// Raw length cannot decide between readings, because a stutter *adds* length —
/// the duplicated rendering is always the longer one. Neither can „prefer the
/// one that does not stutter": the detector fires on grammatical German too
/// („sich der Inhalt **von** LIN DE7140 **von** LIN DE7140 … unterscheidet"),
/// and preferring the clean candidate there picks a truncated fragment over the
/// whole sentence. A fragment is worse than a stutter — it loses the clause.
///
/// Discounting the repeat measures what was read either way, so a stutter wins
/// against a fragment and loses against the same sentence read cleanly.
fn content_words(text: &str) -> usize {
    let w: Vec<&str> = text.split_whitespace().collect();
    let mut discounted = 0;
    let mut i = 0;
    while i < w.len() {
        let repeat = (3..=7).find(|&n| i + 2 * n <= w.len() && w[i..i + n] == w[i + n..i + 2 * n]);
        if let Some(n) = repeat {
            discounted += n;
            i += n;
        } else {
            i += 1;
        }
    }
    w.len() - discounted
}

/// Whether `new` is a better reading of the same Bedingung than `old`.
///
/// An AHB repeats each Bedingung's legend on every page that cites it, and the
/// column wraps it differently each time, so the same sentence is read several
/// times. That redundancy is what decides: the reading that carries the most of
/// the sentence wins, and between two that carry the same, the undamaged
/// rendering wins.
fn better_reading(new: &str, old: &str) -> bool {
    if old.is_empty() {
        return true;
    }
    // Among otherwise identical readings, a wrap can insert a space inside one word.
    if new
        .split_whitespace()
        .flat_map(str::chars)
        .eq(old.split_whitespace().flat_map(str::chars))
    {
        return new.split_whitespace().count() < old.split_whitespace().count();
    }
    let (new_words, old_words) = (content_words(new), content_words(old));
    if new_words != old_words {
        return new_words > old_words;
    }
    // The same sentence, read twice. Prefer the rendering that does not stutter,
    // then the one that closes its brackets.
    let (new_stutter, old_stutter) = (stutters(new), stutters(old));
    if new_stutter != old_stutter {
        return old_stutter;
    }
    let balanced = |t: &str| t.matches('(').count() == t.matches(')').count();
    let (new_balanced, old_balanced) = (balanced(new), balanced(old));
    if new_balanced != old_balanced {
        return new_balanced;
    }
    new.chars().count() > old.chars().count()
}

fn commit_condition(cur: &mut Option<(String, String)>, conditions: &mut BTreeMap<String, String>) {
    let Some((id, text)) = cur.take() else { return };
    let entry = conditions.entry(id).or_default();
    if better_reading(&text, entry) {
        *entry = text;
    }
}

/// A group row carries no `Nr`; it is positioned before the trigger segment
/// that follows it in the same column.
fn resolve_group_before(af: &mut Anwendungsfall) {
    let mut next_nr: Option<String> = None;
    for row in af.rows.iter_mut().rev() {
        match (&row.nr, &row.group) {
            (Some(nr), _) => next_nr = Some(nr.clone()),
            (None, Some(_)) if row.before.is_none() => row.before = next_nr.clone(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::mig;
    use super::*;

    /// A Codeliste number the code column wraps (`G_005` / `5`) is completed
    /// from the one MIG code it begins — and nothing else is guessed.
    #[test]
    fn a_wrapped_codeliste_number_is_completed_from_the_mig() {
        let code = |c: &str| mig::Code {
            code: c.into(),
            name: String::new(),
        };
        let seg = SegmentNode {
            nr: "00019".into(),
            tag: "STS".into(),
            zaehler: String::new(),
            status: "M".into(),
            max: 1,
            name: String::new(),
            elements: vec![mig::Element {
                id: "1131".into(),
                name: String::new(),
                status: "D".into(),
                format: None,
                note: String::new(),
                codes: vec![code("G_0055"), code("S_0057")],
                components: Vec::new(),
            }],
            example: None,
        };
        let token = |text| super::super::Tok { x: 2, text };
        assert_eq!(
            read_code(&seg, "1131", 0, token("G_005"), &[]).as_deref(),
            Some("G_0055")
        );
        assert_eq!(read_code(&seg, "1131", 0, token("G_00"), &[]), None);
        assert_eq!(read_code(&seg, "1131", 0, token("X_005"), &[]), None);
        let mut multiple = seg;
        multiple.elements[0].codes.push(code("G_0057"));
        assert_eq!(read_code(&multiple, "1131", 0, token("G_005"), &[]), None);
        assert_eq!(
            read_code(
                &multiple,
                "1131",
                0,
                token("G_005"),
                &["  7     G_0057".into()]
            )
            .as_deref(),
            Some("G_0057")
        );
        assert_eq!(
            read_code(
                &multiple,
                "1131",
                0,
                token("G_005"),
                &["  8     G_0058".into()]
            ),
            None
        );
    }

    #[test]
    fn a_split_gas_code_needs_every_printed_fragment_in_its_column() {
        let mig = mig_with("00059", "CCI", &[("1131", &["GABi-RLMNEV", "GABi-RLMmT"])]);
        let mig::Node::Segment(segment) = &mig.structure[0] else {
            panic!("expected CCI")
        };
        let first = super::super::Tok {
            x: 2,
            text: "GABi-",
        };
        for (suffix, expected) in [
            (vec!["  RLMNE  description", "  V"], Some("GABi-RLMNEV")),
            (vec!["  RLMmT"], Some("GABi-RLMmT")),
            (vec!["  RLMNE"], None),
            (vec!["  RLMNE", "      V"], None),
        ] {
            let lines = suffix.into_iter().map(Line::from).collect::<Vec<_>>();
            assert_eq!(
                read_code(segment, "1131", 0, first, &lines).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn a_wrapped_message_type_requires_the_printed_mig_suffix() {
        let mig = mig_with("00001", "UNH", &[("0065", &["COMDIS"])]);
        let mig::Node::Segment(segment) = &mig.structure[0] else {
            panic!("expected UNH")
        };
        let first = super::super::Tok {
            x: 2,
            text: "COMDI",
        };
        for (next, expected) in [
            (Some("  S"), Some("COMDIS")),
            (Some("  X"), None),
            (Some("          S"), None),
            (None, None),
        ] {
            assert_eq!(
                read_code(
                    segment,
                    "0065",
                    0,
                    first,
                    &next.into_iter().map(Line::from).collect::<Vec<_>>()
                )
                .as_deref(),
                expected
            );
        }
    }

    fn mig_with(nr: &str, tag: &str, des: &[(&str, &[&str])]) -> MigDoc {
        let elements = des
            .iter()
            .map(|(id, codes)| mig::Element {
                id: (*id).to_owned(),
                name: String::new(),
                status: "M".into(),
                format: None,
                note: String::new(),
                codes: codes
                    .iter()
                    .map(|c| mig::Code {
                        code: (*c).to_owned(),
                        name: String::new(),
                    })
                    .collect(),
                components: Vec::new(),
            })
            .collect();
        MigDoc {
            structure: vec![mig::Node::Segment(SegmentNode {
                nr: nr.to_owned(),
                tag: tag.to_owned(),
                zaehler: String::new(),
                status: "M".into(),
                max: 1,
                name: String::new(),
                elements,
                example: None,
            })],
            envelope: Vec::new(),
        }
    }

    const TABLE: &str = "\
8.2 Anmeldung einer verbrauchenden Marktlokation
 EDIFACT Struktur                 Beschreibung                      Anmeldung Bestätigung Ablehnung Bedingung
                                                                    verb. MaLo Anmeldung Anmeldung
                                                                               verb. MaLo verb. MaLo
                                  Kommunikation von                   LF an NB   NB an LF   NB an LF
                                  Prüfidentifikator                    55001      55002      55003
 Beginn zum
 SG4
 SG4 DTM               00020                                             Muss   Muss [521]              [521] Hinweis: Wenn im
                                                                                                        zweiten DE 9013
 SG4      DTM 2005                92      Datum Vertragsbeginn          X           X
 SG4      DTM 2380                Datum oder Uhrzeit oder            X [UB1]     X [UB1]
                                  Zeitspanne, Wert
 SG4 DTM 2379                     303     CCYYMMDDHHMMZZZ                 X         X
 Ende zum
 SG4
 SG4 DTM               00021                                        Muss [10]   Muss [10]               [10] Wenn SG4
                                                                                                        STS+7++xxx+xxx+E01/E03
 SG4      DTM 2005                93      Datum Vertragsende            X           X
 Kunde des Lieferanten
 SG12                                                                     Muss
 SG12 NAD            00455                                                Muss
 SG12 NAD 3035             Z09           Kunde des LF                      X
 SG12 NAD 3036             Name                                            X
 SG12 NAD 3045             Z01           Struktur von                      X
                                          Personennamen
                           Z02           Struktur der                      X
                                         Firmenbezeichnung
";

    #[test]
    fn prose_after_unt_cannot_extend_the_last_condition() {
        let input = format!(
            "{TABLE} UNT                   00127                                             Muss                         [60] Gas\n UNT 0062                         Reference                              X\nA paragraph that spans the width of the page belongs to the text after the table. It must not reach the last condition.\n"
        );
        let lines: Vec<Line> = input.lines().map(Line::from).collect();
        let doc = parse(&lines, &mig_with("00127", "UNT", &[("0062", &[])])).unwrap();
        assert_eq!(doc.conditions["60"], "Gas");
    }

    #[test]
    fn an_expression_is_read_whole_however_the_line_break_cuts_it() {
        // The AHB sets an expression without spaces around its parentheses,
        // so a wrapped cell leaves pieces with brackets at neither end.
        for ok in [
            "X",
            "Muss",
            "∧",
            "⊻",
            "(",
            ")",
            "[10]",
            "[UB1]",
            "[2061]",
            "[1P]",
            "[4P0..1]",
            "[2P0..n]",
            "(([939]",
            "[322]))",
            "([940][147]))",
            "(([939][6])",
            "[931][494]",
        ] {
            assert!(is_status_token(ok), "{ok:?} is part of a status cell");
        }
        // Everything else in the row is prose, a code or a description.
        for no in [
            "(Positivwert)",
            "Nummer",
            "[abc]",
            "[]",
            "[10",
            "SG4",
            "DE3155",
            "[1P0..x]",
            "[UB12]",
        ] {
            assert!(!is_status_token(no), "{no:?} is not part of a status cell");
        }
    }

    /// A `Line` whose words sit where the caller says, with the point metrics
    /// the character grid rounds away — what a real page hands
    /// [`column_cells`]. A grid cell is 2.2 pt, so neighbouring words one cell
    /// apart read as the 2.2 pt blank that separates two words of one cell.
    fn measured(words: &[(usize, usize, &str)]) -> Line {
        let mut line = Line::default();
        let mut prev_end: Option<usize> = None;
        for (x, end, text) in words {
            while line.text.chars().count() < *x {
                line.text.push(' ');
            }
            line.text.push_str(text);
            line.metrics.push(Metric {
                x: *x,
                end: *end,
                gap: prev_end.map(|p| (*x - p) as f64 * 2.2),
            });
            prev_end = Some(*end);
        }
        line
    }

    fn table_of(columns: &[usize], bedingung_x: usize) -> Table {
        Table {
            columns: columns
                .iter()
                .map(|x| Column {
                    x: *x,
                    pid: None,
                    name: String::new(),
                    communication: String::new(),
                })
                .collect(),
            desc_x: 0,
            bedingung_x,
            tol: 7,
            targets: Vec::new(),
            header_done: true,
            pending: Vec::new(),
            pid_line: None,
            page_break: false,
        }
    }

    #[test]
    fn adjacent_role_pairs_and_wrapped_role_lists_keep_their_recipients() {
        let mut table = table_of(&[10, 25], 100);
        assert!(assign_complete_role_pairs(
            &mut table,
            "MSB an LF MSB an NB",
            0
        ));
        assert_eq!(table.columns[0].communication, "MSB an LF");
        assert_eq!(table.columns[1].communication, "MSB an NB");
        assert!(!assign_complete_role_pairs(&mut table, "LF an NB an", 0));
        let mut roles = "LF an NB/".to_owned();
        join_roles(&mut roles, "BIKO/Ü");
        join_roles(&mut roles, "NB");
        assert_eq!(roles, "LF an NB/BIKO/ÜNB");
    }

    #[test]
    fn an_unreadable_printed_status_keeps_the_segment_in_its_column() {
        let line = measured(&[(64, 67, "Mus")]);
        let mut table = table_of(&[65, 92], 115);
        let (cells, _) = column_cells(&mut table, &line.text, &line.metrics, 0);
        assert_eq!(cells, [Some("Mus".into()), None]);
    }

    #[test]
    fn flush_set_columns_are_split_on_the_table_step() {
        // MSCONS 3.1g wraps `Soll ([92] ⊻ [93]) ∧ [126]` in two columns 22
        // cells apart and prints the continuation of both on one line, 2.4 pt
        // between them against 2.0 pt inside each. Joined the pair measures 30
        // cells, wider than the step, so it is two cells.
        let line = measured(&[
            (134, 142, "[93])"),
            (143, 146, "∧"),
            (147, 155, "[126]"),
            (156, 164, "[93])"),
            (165, 168, "∧"),
            (169, 177, "[126]"),
        ]);
        let mut tb = table_of(&[145, 167], 190);
        let (cells, _) = column_cells(&mut tb, &line.text, &line.metrics, 0);
        assert_eq!(
            cells,
            [
                Some("[93]) ∧ [126]".to_owned()),
                Some("[93]) ∧ [126]".to_owned())
            ]
        );
    }

    #[test]
    fn a_trailing_operand_reaching_into_the_next_column_stays_with_its_cell() {
        // INVOIC 1.0a prints `X [908] [85]` once per column, 21 cells apart.
        // Each cell's `[85]` falls in the next column's half and still belongs
        // to the cell it follows: joined it measures 18, inside the step.
        let line = measured(&[
            (149, 153, "X"),
            (154, 160, "[908]"),
            (161, 167, "[85]"),
            (170, 174, "X"),
            (175, 181, "[908]"),
            (182, 188, "[85]"),
        ]);
        let mut tb = table_of(&[153, 174], 210);
        let (cells, _) = column_cells(&mut tb, &line.text, &line.metrics, 0);
        assert_eq!(
            cells,
            [
                Some("X [908] [85]".to_owned()),
                Some("X [908] [85]".to_owned())
            ]
        );
    }

    #[test]
    fn an_operand_after_an_operator_is_not_the_bedingung_column() {
        // MSCONS 3.1g sets the last column's `… [36] ∨ [42]` past the column's
        // nominal edge, with the Bedingung column's OBIS text on the same
        // line. `[42]` follows an operator one space behind, so it is the
        // cell's next operand and not the Bedingung column's first word.
        let line = measured(&[
            (138, 140, "X"),
            (141, 147, "([32]"),
            (148, 150, "∧"),
            (151, 157, "([33]"),
            (158, 160, "∨"),
            (161, 166, "[36]"),
            (167, 169, "∨"),
            (170, 175, "[42]"),
            (180, 200, "0?:54.0.16/7-"),
        ]);
        let mut tb = table_of(&[150], 210);
        let (cells, _) = column_cells(&mut tb, &line.text, &line.metrics, 0);
        assert_eq!(cells, [Some("X ([32] ∧ ([33] ∨ [36] ∨ [42]".to_owned())]);
    }

    #[test]
    fn an_expression_is_open_while_it_can_still_grow() {
        for open in ["Soll ([92] ⊻", "X ([950] [509] ∧ ([64]", "Muss [7] ∧"] {
            assert!(is_open(open), "{open:?} is unfinished");
        }
        for closed in ["[93]) ∧ [126]", "X [908] [85]", "Muss [7]", "X"] {
            assert!(!is_open(closed), "{closed:?} is finished");
        }
    }

    #[test]
    fn a_cell_that_stands_alone_is_not_a_continuation() {
        // The first character does not answer it: `[33]) ⊻` and `[9P0..1]`
        // both open with a bracket and only the first is a tail.
        for tail in [
            "∧ [32] ∧",
            "[33]) ⊻",
            "(([964] ∧",
            "[965]) [34] ∧",
            "[507])",
            "[138] X ((([97] ⊻ [98]) ∧ [95]))",
        ] {
            assert!(
                is_expression_tail(tail),
                "{tail:?} continues the line above"
            );
        }
        for own in [
            "[9P0..1]",
            "[10P0..1]",
            "X [153] ∧",
            "Muss [315] ∧ [2080]",
            "X ([31] ∧ [32])",
        ] {
            assert!(!is_expression_tail(own), "{own:?} opens its own cell");
        }
    }

    #[test]
    fn a_citation_closed_twice_is_the_citation() {
        assert_eq!(strip_stray_bracket("[2080]]"), Some("[2080]"));
        assert_eq!(strip_stray_bracket("[507])]"), Some("[507])"));
        // A token that already reads is left alone, and one that does not read
        // either way is not rescued into something else.
        for no in ["[2080]", "X", "∧", "Wert]", "[abc]]"] {
            assert_eq!(
                strip_stray_bracket(no),
                None,
                "{no:?} is not a stray bracket"
            );
        }
    }

    #[test]
    fn a_latin_v_between_citations_is_the_disjunction() {
        assert!(is_disjunction_typo("V"));
        for no in ["v", "X", "∨", "[10]"] {
            assert!(!is_disjunction_typo(no), "{no:?} is not the typo");
        }
    }

    #[test]
    fn a_wrapped_cell_can_carry_the_next_status_too() {
        // IFTSTA 2.0h prints `Muss [56] ∧` on the SG15 row and
        // `[58]  Soll [71]` under it: one line, two statuses.
        let mut statuses = vec!["Muss [56] ∧".to_owned()];
        append_status(&mut statuses, "[58] Soll [71]");
        assert_eq!(statuses, ["Muss [56] ∧ [58]", "Soll [71]"]);
        // A tail with no status word in it still continues the last status.
        let mut one = vec!["X [914] ∧".to_owned()];
        append_status(&mut one, "[937]");
        assert_eq!(one, ["X [914] ∧ [937]"]);
    }

    /// A description that wraps onto a line opening with three capitals and
    /// four digits — `EEG 2014 §38`, the text of `ZG6` (UTILMD AHB Strom 2.2
    /// S. 195) — is the description, not a data-element row of a segment
    /// `EEG`: the codes after it stay with DE 9013. Read as a DE row it moved
    /// `ZG9`/`ZH0`/`ZH1` onto a codeless DE `2014` for 55038 and 55611.
    #[test]
    fn a_wrapped_description_is_not_a_data_element_row() {
        const STS: &str = "\
8.11 Zuordnungs-Meldungen
 EDIFACT Struktur                 Beschreibung                      Beendigung Aufhebung  Beendigung Bedingung
                                  Kommunikation von                   NB an LF   NB an LF   NB an MSB
                                  Prüfidentifikator                    55037      55038      55611
 SG4
 SG4 STS               00033                                             Muss       Muss       Muss
 SG4      STS 9013                ZG6     Beendigung der                X
                                          Zuordnung aufgrund
                                          EEG    2014      §38
                                  ZH1     Aufhebung wegen                          X          X
                                          Stilllegung
";
        let m = mig_with("00033", "STS", &[("9013", &["ZG6", "ZH1"])]);
        let lines: Vec<Line> = STS.lines().map(Line::from).collect();
        let doc = parse(&lines, &m).unwrap();
        for af in &doc.anwendungsfaelle {
            assert!(
                af.elements.iter().all(|e| e.de == "9013"),
                "{:?}: {:#?}",
                af.pid,
                af.elements
            );
        }
        let codes = |pid: u32| -> Vec<Option<String>> {
            doc.anwendungsfaelle
                .iter()
                .find(|a| a.pid == Some(pid))
                .unwrap()
                .elements
                .iter()
                .flat_map(|e| e.operands.iter().map(|o| o.code.clone()))
                .collect()
        };
        assert_eq!(codes(55038), [Some("ZH1".to_owned())]);
        assert_eq!(codes(55611), [Some("ZH1".to_owned())]);
    }

    #[test]
    fn a_group_status_above_a_page_break_belongs_to_the_new_group_row() {
        // INVOIC AHB 1.0a, ch. 3.1.1 pp. 23–24: the SG52 status after TAX precedes MOA.
        let header = " EDIFACT Struktur            Beschreibung                  Abschlags- NN-            WiM-     MSB-           Bedingung\n                             Prüfidentifikator             31001         31002       31003       31009";
        let table = format!(
            "{header}\n SG52 TAX         00058                                          Muss          Muss         Muss         Muss\n SG52\n                                                                        Soll [13]\n{header}\n SG52 MOA            00059"
        );
        let doc = parse(
            &table.lines().map(Line::from).collect::<Vec<_>>(),
            &mig_with("00058", "TAX", &[]),
        )
        .unwrap();
        let rows = &doc
            .anwendungsfaelle
            .iter()
            .find(|case| case.pid == Some(31002))
            .unwrap()
            .rows;
        let status = rows
            .iter()
            .find(|row| row.status == ["Soll [13]"])
            .unwrap_or_else(|| panic!("{rows:?}"));
        assert_eq!(status.nr, None);
        assert_eq!(status.group.as_deref(), Some("SG52"));
        assert_eq!(status.before.as_deref(), Some("00059"));
    }

    #[test]
    fn columns_are_read_by_position() {
        let mut m = mig_with(
            "00020",
            "DTM",
            &[("2005", &["92"]), ("2380", &[]), ("2379", &["303"])],
        );
        if let mig::Node::Segment(s) = &mut m.structure[0] {
            let _ = s;
        }
        m.structure.push(mig::Node::Segment(SegmentNode {
            nr: "00021".into(),
            tag: "DTM".into(),
            zaehler: String::new(),
            status: "D".into(),
            max: 1,
            name: String::new(),
            elements: vec![mig::Element {
                id: "2005".into(),
                name: String::new(),
                status: "M".into(),
                format: None,
                note: String::new(),
                codes: vec![mig::Code {
                    code: "93".into(),
                    name: String::new(),
                }],
                components: Vec::new(),
            }],
            example: None,
        }));
        m.structure.push(mig::Node::Segment(SegmentNode {
            nr: "00455".into(),
            tag: "NAD".into(),
            zaehler: String::new(),
            status: "M".into(),
            max: 1,
            name: String::new(),
            elements: vec![
                mig::Element {
                    id: "3035".into(),
                    name: String::new(),
                    status: "M".into(),
                    format: None,
                    note: String::new(),
                    codes: vec![mig::Code {
                        code: "Z09".into(),
                        name: String::new(),
                    }],
                    components: Vec::new(),
                },
                mig::Element {
                    id: "3036".into(),
                    name: String::new(),
                    status: "M".into(),
                    format: None,
                    note: String::new(),
                    codes: Vec::new(),
                    components: Vec::new(),
                },
                mig::Element {
                    id: "3045".into(),
                    name: String::new(),
                    status: "M".into(),
                    format: None,
                    note: String::new(),
                    codes: vec![
                        mig::Code {
                            code: "Z01".into(),
                            name: String::new(),
                        },
                        mig::Code {
                            code: "Z02".into(),
                            name: String::new(),
                        },
                    ],
                    components: Vec::new(),
                },
            ],
            example: None,
        }));
        let split_parties = TABLE.replace(
            "LF an NB   NB an LF   NB an LF",
            "LF an NB   NB an LF   NB an LF\n                                                                      / ÜNB",
        );
        let wrapped: Vec<Line> = split_parties.lines().map(Line::from).collect();
        let actual = parse(&wrapped, &m).unwrap();
        assert_eq!(
            actual.anwendungsfaelle[0].communication.as_deref(),
            Some("LF an NB / ÜNB")
        );
        assert!(!actual.anwendungsfaelle[0].name.contains("ÜNB"));
        let split_title = TABLE.replace(
            "verbrauchenden Marktlokation",
            "verbrauchenden\n    Marktlokation",
        );
        let wrapped: Vec<Line> = split_title.lines().map(Line::from).collect();
        assert_eq!(
            parse(&wrapped, &m).unwrap().anwendungsfaelle[0]
                .chapter
                .as_deref(),
            Some("8.2 Anmeldung einer verbrauchenden Marktlokation")
        );
        let split_word = TABLE.replace(
            "8.2 Anmeldung einer verbrauchenden Marktlokation",
            "13.10 Anmeldung einer verbrauchenden Marktlo-\n    kation\nProse before the table.",
        );
        let wrapped: Vec<Line> = split_word.lines().map(Line::from).collect();
        assert_eq!(
            parse(&wrapped, &m).unwrap().anwendungsfaelle[0]
                .chapter
                .as_deref(),
            Some("13.10 Anmeldung einer verbrauchenden Marktlokation"),
        );
        let lines: Vec<Line> = TABLE.lines().map(Line::from).collect();
        let doc = parse(&lines, &m).unwrap();
        assert_eq!(doc.anwendungsfaelle.len(), 3);
        let a = &doc.anwendungsfaelle[0];
        assert_eq!(a.pid, Some(55001));
        assert_eq!(a.name, "Anmeldung verb. MaLo");
        assert_eq!(a.communication.as_deref(), Some("LF an NB"));
        assert_eq!(
            a.chapter.as_deref(),
            Some("8.2 Anmeldung einer verbrauchenden Marktlokation")
        );
        let rows: Vec<String> = a
            .rows
            .iter()
            .map(|r| {
                format!(
                    "{}{}={}",
                    r.nr.clone().unwrap_or_default(),
                    r.group.clone().unwrap_or_default(),
                    r.status.join("|")
                )
            })
            .collect();
        assert_eq!(
            rows,
            ["00020=Muss", "00021=Muss [10]", "SG12=Muss", "00455=Muss"],
            "{:#?}",
            doc.anwendungsfaelle
        );
        assert_eq!(a.rows[2].before.as_deref(), Some("00455"));
        let b = &doc.anwendungsfaelle[1];
        assert_eq!(b.pid, Some(55002));
        assert_eq!(b.name, "Bestätigung Anmeldung verb. MaLo");
        assert_eq!(b.rows[0].status, ["Muss [521]"]);
        let c = &doc.anwendungsfaelle[2];
        assert!(c.rows.is_empty(), "55003 has no status on any row here");
        // Elements: code operands per column.
        let e2005 = a
            .elements
            .iter()
            .find(|e| e.nr == "00020" && e.de == "2005")
            .unwrap();
        assert_eq!(e2005.operands[0].code.as_deref(), Some("92"));
        assert_eq!(e2005.operands[0].operand, "X");
        let e2380 = a
            .elements
            .iter()
            .find(|e| e.nr == "00020" && e.de == "2380")
            .unwrap();
        assert_eq!(e2380.operands[0].code, None);
        assert_eq!(e2380.operands[0].operand, "X [UB1]");
        let e3045 = a
            .elements
            .iter()
            .find(|e| e.nr == "00455" && e.de == "3045")
            .unwrap();
        let codes: Vec<_> = e3045
            .operands
            .iter()
            .map(|o| o.code.clone().unwrap())
            .collect();
        assert_eq!(codes, ["Z01", "Z02"]);
        assert_eq!(doc.conditions["10"], "Wenn SG4 STS+7++xxx+xxx+E01/E03");
        assert_eq!(doc.conditions["521"], "Hinweis: Wenn im zweiten DE 9013");
    }

    /// The AHB reprints a Bedingung on every page that cites it, so the reader
    /// chooses between several readings of one sentence. These are the two ways
    /// that choice goes wrong.
    #[test]
    fn a_stutter_loses_to_the_same_sentence_read_cleanly() {
        let clean = "Wenn MP-ID in SG1 NAD+MR in der Rolle LF";
        let stuttered = "Wenn MP-ID in SG1 NAD+MR in der Rolle LF in der Rolle LF";
        assert!(
            super::better_reading(clean, stuttered),
            "the clean reading carries the whole sentence; the stutter only \
             repeats part of it, and raw length would wrongly prefer the stutter"
        );
        assert!(!super::better_reading(stuttered, clean));
    }

    #[test]
    fn a_fragment_loses_to_a_stutter() {
        // „sich der Inhalt von A von B unterscheidet" is grammatical German, so
        // the stutter test fires on an undamaged sentence. Rejecting it here
        // would take the fragment and lose the clause.
        let whole = "Wenn eine weitere SG36 vorhanden ist, bei der sich der Inhalt \
                     von LIN DE7140 von LIN DE7140 dieser SG36 nur in der Ziffer \
                     nach dem letzten \"-\" unterscheidet";
        let fragment = "Wenn eine weitere SG36";
        assert!(
            super::better_reading(whole, fragment),
            "a truncated fragment must never beat the whole clause, however \
             clean the fragment looks"
        );
        assert!(!super::better_reading(fragment, whole));
    }

    #[test]
    fn an_open_bracket_loses_to_a_closed_one() {
        let closed = "Wenn DTM+137 (Nachrichtendatum) vorhanden";
        let open = "Wenn DTM+137 (Nachrichtendatum vorhanden";
        assert!(super::better_reading(closed, open));
        assert!(!super::better_reading(open, closed));
    }

    #[test]
    fn a_cited_condition_is_not_read_as_its_definition() {
        // UTILMD AHB Strom 2.2: `[2006]`'s sentence wraps so that the line
        // after „Bedingung" starts with the citation „[479]".
        let cond_id = Regex::new(r"^\[(\d+P?|UB\d)\]$").unwrap();
        let mut cur = None;
        let mut conditions = BTreeMap::new();
        for line in [
            "[479] Wenn SG4 STS+7++xxx+ZW3 (Transaktionsgrundergänzung Erzeugende Marktlokation) vorhanden",
            "[2006] Segmentgruppe ist genau einmal anzugeben, bei der die Bedingung",
            "[479] an der Segmentgruppe erfüllt ist. Dabei ist die selbe Zeitraum-ID anzugeben",
            "[2010] Segmentgruppe ist anzugeben, bei der die Bedingungen [266] ∧",
            "[479] an der Segmentgruppe erfüllt ist",
            "[480] Wenn SG4 STS+7++xxx+ZW4 vorhanden, wie Bedingung [479] es sagt",
        ] {
            super::collect_condition(line, false, 0, &cond_id, &mut cur, &mut conditions);
        }
        super::commit_condition(&mut cur, &mut conditions);
        assert!(
            conditions["479"].starts_with("Wenn SG4 STS+7++xxx+ZW3"),
            "{:?}",
            conditions["479"]
        );
        assert!(
            conditions["2006"].ends_with("Bedingung [479] an der Segmentgruppe erfüllt ist. Dabei ist die selbe Zeitraum-ID anzugeben"),
            "{:?}",
            conditions["2006"]
        );
        assert!(
            conditions["2010"]
                .ends_with("Bedingungen [266] ∧ [479] an der Segmentgruppe erfüllt ist")
        );
        assert!(conditions["480"].ends_with("wie Bedingung [479] es sagt"));
    }

    #[test]
    fn the_first_reading_is_always_taken() {
        assert!(super::better_reading("anything", ""));
    }

    #[test]
    fn a_code_joins_only_at_a_verified_wrap_with_a_printed_spelling() {
        let mut doc = super::AhbDoc {
            anwendungsfaelle: Vec::new(),
            conditions: BTreeMap::new(),
            packages: BTreeMap::new(),
        };
        let cond_id = Regex::new(r"^\[(\d+)\]$").unwrap();
        for (key, edge, continuation, expected) in [
            ("1", true, "W vorhanden", "CAV+MIW/MPW/MUW vorhanden"),
            ("2", false, "W vorhanden", "CAV+MIW/MPW/MU W vorhanden"),
            ("3", true, "X vorhanden", "CAV+MIW/MPW/MU X vorhanden"),
        ] {
            let mut cur = None;
            super::collect_condition(
                &format!("[{key}] CAV+MIW/MPW/MU"),
                edge,
                0,
                &cond_id,
                &mut cur,
                &mut doc.conditions,
            );
            super::collect_condition(
                continuation,
                false,
                0,
                &cond_id,
                &mut cur,
                &mut doc.conditions,
            );
            super::commit_condition(&mut cur, &mut doc.conditions);
            super::rejoin_split_words(&mut doc, &[super::Line::from("CAV+MIW/MPW/MUW")]);
            assert_eq!(doc.conditions[key], expected);
        }
    }

    /// The corpus decides, so both directions need pinning: a real split is
    /// joined and an ordinary word sequence is left alone.
    #[test]
    fn a_wrapped_word_is_rejoined_and_a_word_pair_is_not() {
        let lines: Vec<super::Line> = [
            // The AHB says the word plainly, many times over.
            "Nachrichtenempfänger ist der Nachrichtenempfänger",
            "Nachrichtenempfänger und Wirkarbeit und Wirkarbeit und",
        ]
        .iter()
        .map(|t| super::Line {
            text: (*t).to_string(),
            ..super::Line::default()
        })
        .collect();
        let mut doc = super::AhbDoc {
            anwendungsfaelle: Vec::new(),
            conditions: std::collections::BTreeMap::new(),
            packages: std::collections::BTreeMap::new(),
        };
        doc.conditions.insert(
            "1".to_owned(),
            "Wenn MP-ID in NAD+MR (Nachrichtenempfäng er) vorhanden".to_owned(),
        );
        doc.conditions
            .insert("2".to_owned(), "Wenn Wirkarbeit und vorhanden".to_owned());
        super::rejoin_split_words(&mut doc, &lines);
        assert_eq!(
            doc.conditions["1"], "Wenn MP-ID in NAD+MR (Nachrichtenempfänger) vorhanden",
            "the split halves rejoin and the AHB's own brackets survive"
        );
        assert_eq!(
            doc.conditions["2"], "Wenn Wirkarbeit und vorhanden",
            "an ordinary word sequence must never be glued: the corpus holds no \
             `Wirkarbeitund`"
        );
    }
}
