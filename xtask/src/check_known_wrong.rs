//! Guard: no claim the root `AGENTS.md` lists as known-wrong stands in tracked
//! text, and no tracked file points into the untracked planning trees.
//!
//! The *Known-wrong legal claims* table in `AGENTS.md` records statutory and
//! regulatory near-misses that shipped once. A table is a list a reader has to
//! remember; this guard is the check that reads it. A plausible wrong `§` or
//! Frist is indistinguishable from a right one to anyone not holding the
//! document, so the only defence is to refuse the phrase itself.
//!
//! ## Rule 1 — the phrase list
//!
//! [`RULES`] holds one regular expression per table row a phrase can catch,
//! each naming its row by the row's first cell. The expression runs against
//! one line at a time after [`normalise`] strips Markdown emphasis and code
//! ticks and spaces every `§` from its number, so `**§14 GasNEV**` and
//! `§ 14 GasNEV` are one spelling. A claim split across two lines is not
//! caught; the patterns are written for the spellings the tree has carried.
//!
//! A sentence that quotes a wrong claim in order to refute it is admitted by an
//! entry in [`ALLOWED`]: the file, the rule, a fragment of the admitted line and
//! the reason. The fragment pins the entry to that sentence rather than to the
//! whole file, so a second, unrefuted occurrence in the same file still fails.
//!
//! **Scope.** The root `*.md` files and every tracked or not-ignored file under
//! `crates/`, `services/`, `site/`, `tools/` and `makotest/` with a text extension (`.rs`, `.md`,
//! `.sql`, `.cedar`, `.toml`, `.yaml`, `.yml`, `.sh`, `.py`, `.html`, `.txt`).
//! `.json` is excluded: the JSON carrying regulatory text is
//! `crates/edi-energy/profiles/**`, BDEW's own AHB extracted verbatim. The
//! root `AGENTS.md` table states every wrong claim in its first column, so rule
//! 1 skips the table's lines and reads the rest of the file.
//!
//! **Rows no phrase catches.** These are design claims rather than phrases, or
//! claims whose wrong and right forms share every word; they are held by the
//! tests and guards named in their rows, not by this one: see [`UNCOVERED`].
//! A table row in neither list fails the guard, so a new row forces the
//! decision.
//!
//! ## Rule 2 — pointers into the untracked planning trees
//!
//! The roadmap and the feature specifications live in `concepts/` and `specs/`,
//! both gitignored. A tracked file that names `ROADMAP.md`, `concepts/` or
//! `specs/`, or a milestone, task or requirement id (`M66 T016`, `T001`,
//! `(M74)`, `FR-006`, `SC-003`), points a reader at
//! text the checkout does not have. Refused in
//! every tracked or not-ignored file, except [`POINTER_SITES`]: `.gitignore`
//! and the code that opens those paths, each with its reason.

use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;

/// One known-wrong claim a phrase can catch.
struct Rule {
    /// Short identifier, used by [`ALLOWED`].
    id: &'static str,
    /// The `AGENTS.md` table row this enforces — a substring of its first cell.
    row: &'static str,
    /// Regular expression run against one [`normalise`]d line.
    pattern: &'static str,
    /// What holds instead.
    reason: &'static str,
}

/// A BDEW document numbered in Kapitel: the Allgemeine Festlegungen, an AHB,
/// MIG or EBD (named by its message type or bare), and every Anwendungshilfe
/// (`AWH`) — Identifikatoren, Rollenmodell, or one named after the Festlegung
/// it explains („AWH to BK6-20-160"). A bare `AWH` is a document only with a
/// name, edition, „to"/„zu" or Aktenzeichen after it: alone it is also the
/// abrechnungswürdige Handlung, which a statute `§` may follow.
macro_rules! bdew_document {
    () => {
        r"\b(Allgemeine[n]? Festlegungen( zu den EDIFACT- und XML-Nachrichten)?|AF|(APERAK|CONTRL|UTILMD|UTILTS|INVOIC|REMADV|REQOTE|QUOTES|ORDERS|ORDRSP|ORDCHG|PRICAT|MSCONS|IFTSTA|INSRPT|PARTIN|COMDIS)[ -](AHB|MIG)( (Strom|Gas))?|(AHB|MIG) (APERAK|CONTRL|UTILMD|UTILTS|INVOIC|REMADV|REQOTE|QUOTES|ORDERS|ORDRSP|ORDCHG|PRICAT|MSCONS|IFTSTA|INSRPT|PARTIN|COMDIS)|AHB|MIG|EBD|Identifikatoren[- ]AWH|AWH Identifikatoren( in der Marktkommunikation)?|Rollenmodell( für die Marktkommunikation)?|(BDEW[ -])?AS4-Profile?|Regelungen zum Übertragungsweg( für AS4)?|(BDEW[ -])?AWH( ([A-ZÄÖÜ][\p{L}-]*|V?\d+\.\d+[a-z]?|to|zu[rm]?|BK\d-\d{2}-\d{3}(-\d+)?)){1,4}?)"
    };
}

/// The rules whose `§` names a document's chapter: a match is withdrawn when
/// what follows the `§ n` is a statute, so „GPKE Teil 2, § 41 EnWG" and
/// „INVOIC AHB 1.0b, § 14 UStG" pass.
const CHAPTER_RULES: &[&str] = &["bk6-24-174-paragraph", "bdew-document-paragraph"];

/// What a statute citation continues with after `§ n`: the rest of the number,
/// an Absatz, Satz or Nummer, then the statute's abbreviation.
const STATUTE_AFTER: &str = r"^\d*[a-z]?( Abs\. \d+[a-z]?)?( (S\.|Satz) \d+)?( Nr\. \d+[a-z]?)?( und \d+[a-z]?)? (UStG|EnWG|MsbG|EEG|StromNEV|GasNEV|StromNZV|GasNZV|StromGVV|GasGVV|AO|BGB|KWKG|StromStG|EnergieStG|NAV|NDAV|HGB|EnFG|BEHG|ARegV|MessEG|MessEV|DSGVO|GWB|EnSiG|EWSG)\b";

/// Whether `re` matches `line` with at least one match that is not a
/// statute citation (for a [`CHAPTER_RULES`] rule; any match otherwise).
fn rule_hits(rule: &Rule, re: &Regex, line: &str) -> bool {
    if !CHAPTER_RULES.contains(&rule.id) {
        return re.is_match(line);
    }
    static STATUTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(STATUTE_AFTER).expect("STATUTE_AFTER is a valid pattern"));
    re.find_iter(line)
        .any(|m| !statute_follows(&STATUTE, line, m.end()))
}

/// Whether the text from `end` — just past the `§ n` digit a chapter rule
/// matched — reads as a statute citation. A match that does not end in a
/// digit (the „§ n Allgemeine Festlegungen" form) is never one.
fn statute_follows(statute: &Regex, line: &str, end: usize) -> bool {
    line[..end].ends_with(|c: char| c.is_ascii_digit()) && statute.is_match(&line[end..])
}

/// The phrase list. Each `row` must occur in the `AGENTS.md` table.
const RULES: &[Rule] = &[
    Rule {
        id: "sect42c-netzentgelt-reduction",
        row: "§42c Energy Sharing reduces Netzentgelte",
        // A § 42c credit on the energy price is real (`energy-billing`
        // `EnergySharingProvider`); only a Netzentgelt reduction is refused,
        // so the pattern needs the Netzentgelt between § 42c and the cut.
        pattern: r"(?i)(§ ?42c|sect_?42c|(^|[^0-9a-z])42c([^0-9a-z]|$)).{0,80}(netzentgelt|(^|[^a-z])nne([^a-z]|$)|grid[ _-]?fees?|network[ _-]?charges?).{0,40}(reduz|reduc|ermäßig|ermaessig|rabatt|discount|nachlass|minder|befrei|exempt)|(reduz|reduc|ermäßig|ermaessig|rabatt|discount|nachlass|minder|befrei|exempt)[a-z_]*.{0,40}(netzentgelt|(^|[^a-z])nne([^a-z]|$)|grid[ _-]?fees?|network[ _-]?charges?).{0,80}(§ ?42c|sect_?42c|(^|[^0-9a-z])42c([^0-9a-z]|$))|(netzentgelt|(^|[^a-z])nne([^a-z]|$)|grid[ _-]?fees?|network[ _-]?charges?).{0,40}(reduz|reduc|ermäßig|ermaessig|rabatt|discount|nachlass|minder|befrei|exempt).{0,80}(§ ?42c|sect_?42c|(^|[^0-9a-z])42c([^0-9a-z]|$))",
        reason: "current law has no § 42c EnWG Netzentgelt reduction — full Netzentgelte apply \
                 (BK6 Mitteilung Nr. 73, BK6-06-009); a § 42c credit belongs on the energy price",
    },
    Rule {
        id: "lokalitaetskomponente",
        row: "A Netzentgelt component keys on the Lokalitätskomponente",
        pattern: r"(?i)lokalit(ä|ae|a)ts[_ -]?komponente",
        reason: "no published Festlegung or statute names a Lokalitätskomponente; an NNE period \
                 under AgNes (from 01.01.2029) is refused: mako holds no parameters of it",
    },
    Rule {
        id: "aperak-weekday",
        row: "The Strom UTILMD/ORDERS APERAK window is 45 Minuten",
        pattern: r"(?i)45[ -]?(min\b|minuten|minutes|-minute).{0,40}(weekday|mo[–-]fr|montag|on a werktag|am werktag|an werktagen|werktags)|(weekday|mo[–-]fr\b|montag bis freitag).{0,40}45[ -]?(min\b|minuten|minutes)",
        reason: "APERAK AHB 1.1 Kap. 2.4.1 states the 45 Minuten unqualified and carves out \
                 Samstag alone — no weekday or Werktag qualifier; render it from \
                 `mako_fristen::aperak_strom_due_at`",
    },
    Rule {
        id: "aperak-gas-initial-noon",
        row: "The Gas APERAK Initialprozess window is 3 Werktage",
        pattern: r"(?i)\b3\.? ?(werktage?n?|wt)\b[^.;|()]{0,12}12 ?(uhr|:00)",
        reason: "APERAK AHB 1.1 Kap. 2.3.1: „spätestens 3 Werktage nach Eingang\" names no clock \
                 time; the 12 Uhr belongs to the Folgeprozess sentence",
    },
    Rule {
        id: "seventeen-cutoff",
        row: "A Werktage-Antwortfrist expires at a 17:00",
        pattern: r"(?i)17(:00| uhr).{0,40}(cut-?off|end-of-business|geschäftsschluss)|(cut-?off|end-of-business|geschäftsschluss).{0,40}17(:00| uhr)|17:00 europe[/-]berlin",
        reason: "no BDEW or BNetzA document in this domain states a 17:00 cut-off; a Frist \
                 naming a Werktag runs to the end of that day",
    },
    Rule {
        id: "bk6-24-174-paragraph",
        row: "MaBiS § 10.2.1 grants the Zuordnungsermächtigung",
        // The document name, then any of its qualifiers (Sparte, Teil, Anlage,
        // Aktenzeichen, parenthesised or not), then the `§` — nothing else
        // between. A statute `§` later on the line is not attached to the
        // name and passes: `GPKE Teil 3 Kap. 1.3 and §14a EnWG`.
        pattern: r"\b(BK6-24-174|BK7-24-01-009|GPKE|WiM|MaBiS|(AWH )?GeLi Gas( \d+\.\d+)?|Teil [1-4])(,? \(?(Strom|Gas|Teil [1-4]|Anlage [1-4][a-d]?|BK6-2[24]-(174|024)|GPKE|WiM|MaBiS)\)?)*\)?,? ?§§? ?\d",
        reason: "BK6-24-174's Anlagen (GPKE Teil 1–3, WiM Teil 1–2, MaBiS), GPKE Teil 4 \
                 (BK6-22-024 Anlage 1d) and GeLi Gas 3.0 (BK7-24-01-009) are numbered in \
                 Kapitel, not §§ — cite „GPKE Teil 2 Kap. n\", „MaBiS Kap. n\", „GeLi Gas \
                 3.0 Kap. n\"",
    },
    Rule {
        id: "bdew-document-paragraph",
        row: "MaBiS § 10.2.1 grants the Zuordnungsermächtigung",
        // The document name, then its edition, Sparte, FV or EBD qualifiers,
        // then the `§` — or the `§ n` first and the document right after it
        // („§ 2.13 der Allgemeinen Festlegungen"). A statute `§` that follows
        // the name is not a chapter: [`statute_follows`] passes
        // „INVOIC AHB 1.0b, § 14 UStG".
        pattern: concat!(
            bdew_document!(),
            r"( ?\(?(V ?)?\d+\.\d+[a-z]?\)?|,? (Strom|Gas)\b| ?\(?FV ?\d{4}-?\d{2}-?\d{2}\)?| ?\(?fv\d{8}\)?| ?\(?E_\d{4}\)?)*\)?,? ?§§? \d",
            r"|§§? \d+(\.\d+)*,? ((der|des|of the|in the|in|of) )?",
            bdew_document!(),
            // A `§` continuing a list a `Kap.` opened: „Kap. 2.3.1, §2.3.2".
            r"|\bKap\. \d+(\.\d+)*[a-z]?( ?[,;/] ?| (und|and|or|oder) )§§? ?\d+\.\d",
        ),
        reason: "the Allgemeine Festlegungen, every AHB, MIG and EBD document, and the BDEW \
                 Anwendungshilfen Identifikatoren and Rollenmodell, the AS4-Profil and the Regelungen \
                 zum Übertragungsweg are numbered in Kapitel, \
                 not §§ — cite „APERAK AHB 1.1 Kap. 2.4.1\", „Allgemeine Festlegungen 6.1d \
                 Kap. 2.13\"",
    },
    Rule {
        id: "eeg-21-3-eigenverbrauch",
        row: "§38a EEG 2023 = Mieterstromzuschlag",
        pattern: r"§ ?21 Abs\. ?3 EEG( 2023)?\s*[—:-]\s*\**Eigenverbrauch|Eigenverbrauch`?\s*\|[^\n]*\|\s*§ ?21 Abs\. ?3 EEG( 2023)?\s*\|",
        reason: "§ 21 Abs. 3 EEG 2023 is the Mieterstromzuschlag; it is no basis for \
                 Eigenverbrauch, which earns no payment",
    },
    Rule {
        id: "gpke-kap-1-7",
        row: "GPKE Teil 1 Kap. 1.7 defines the Werktag",
        pattern: r"GPKE Teil 1,? Kap(\.|itel)? ?1\.7",
        reason: "GPKE Teil 1 defines the Werktag in Kap. 2 and applies it in Kap. 7 \
                 „Fristenberechnung\"; Kap. 1.7 is the WiM Teil 1 (Anlage 2a) chapter that \
                 defers to it. Narrower than the row: only the spelling „GPKE Teil 1 \
                 Kap. 1.7\" is caught, not the chapter named before the document",
    },
    Rule {
        id: "asx-sign-only",
        row: "`asx` accepts a sign-only override",
        pattern: r"(?i)asx.{0,30}refuses (a|the) (policy )?layer only when|sign-only (override|overlay).{0,30}(passes|is valid|validates)",
        reason: "asx 0.25 has no setting that relaxes signing or encryption: \
                 Profile::bdew() signs and encrypts, build() refuses a client without a \
                 decrypter, and a signed but unencrypted inbound business message is answered EBMS:0103",
    },
    Rule {
        id: "messzv",
        row: "Any \"§… MessZV\" citation",
        pattern: r"MessZV|Messzugangsverordnung",
        reason: "the MessZV was repealed by Art. 12 G. v. 29.08.2016 and folded into the MsbG",
    },
    Rule {
        id: "eeg-20-absatz",
        row: "§20 Abs. 2 + Anlage 1 EEG 2023",
        pattern: r"§ 20 Abs\.[^;|/]{0,30}EEG 2023",
        reason: "§ 20 EEG 2023 (Marktprämie) has Sätze, no Absätze; Anlage 1 Nr. 2 decides \
                 when the Jahresmarktwert applies and Nr. 4 computes it (Nr. 4.3.1 the \
                 energieträgerspezifischen categories). Narrower than the row: an Absatz \
                 is caught only where „EEG 2023\" follows, since earlier EEG editions are \
                 not this row's claim",
    },
    Rule {
        id: "enwg-6b-integrated",
        row: "§6b EnWG = an integrated NB+LF deployment",
        pattern: r"(?i)§ 6b EnWG.{0,40}(deploy|integrat|integriert)|(deploy|integrat|integriert).{0,40}§ 6b EnWG",
        reason: "§ 6b EnWG is Rechnungslegung und Buchführung — the accounts a vertikal \
                 integriertes Unternehmen keeps — not what makes a deployment integrated",
    },
    Rule {
        id: "stromnev-18-blind",
        row: "Blindmehrarbeit rests on StromNEV §18",
        pattern: r"(?i)§ 18 StromNEV.{0,60}blind|blind\w*.{0,60}§ 18 StromNEV",
        reason: "§ 18 StromNEV is the Entgelt für dezentrale Erzeugung; reactive energy is \
                 charged from the Preisblatt formed under § 17 StromNEV. Narrower than the \
                 row: the free-share constant (tan φ) it names is a design claim, not \
                 matched",
    },
    Rule {
        id: "gasnev-14",
        row: "Gas NNE Grundpreis / Arbeitspreis rests on §14 GasNEV",
        pattern: r"§ 14 GasNEV",
        reason: "§ 14 GasNEV is Teilnetze; Netzentgelte are § 15 GasNEV, the Verrechnungspreis \
                 § 15 Abs. 7",
    },
    Rule {
        id: "eeg-42b",
        row: "Gemeinschaftliche Gebäudeversorgung is §42b",
        pattern: r"§ 42b EEG",
        reason: "there is no § 42b EEG 2023; GGV is § 42b EnWG",
    },
    Rule {
        id: "enwg-41-3",
        row: "§41 Abs. 3 EnWG = 6-week price-change notice",
        pattern: r"(?i)§ 41 Abs\. 3 EnWG.{0,60}(woche|week|preisänderung|price)|(woche|week|preisänderung|price).{0,60}§ 41 Abs\. 3 EnWG",
        reason: "§ 41 Abs. 3 EnWG is an advertising-information duty; six weeks is § 5 Abs. 2 \
                 StromGVV/GasGVV, Sonderverträge § 41 Abs. 5 EnWG",
    },
    Rule {
        id: "eeg-38a-mieterstrom",
        row: "§38a EEG 2023 = Mieterstromzuschlag",
        pattern: r"(?i)§ 38a EEG.{0,60}mieterstrom|mieterstrom\w*.{0,60}§ 38a EEG",
        reason: "§ 38a EEG 2023 is Zahlungsberechtigungen; the Mieterstromzuschlag is § 21 \
                 Abs. 3 EEG 2023",
    },
    Rule {
        id: "msbg-29-100kw",
        row: "§29 MsbG mandatory iMSys 7–100 kW band",
        pattern: r"(?i)§ 29 MsbG.{0,80}100 ?kW|\b7 ?[–-] ?100 ?kW",
        reason: "§ 29 Abs. 1 Nr. 2b MsbG has only a lower bound (7 kW until 31.12.2026, 2 kW after); \
                 no 100 kW cap exists",
    },
    Rule {
        id: "enwg-40a-abschlag",
        row: "§40a EnWG = Abschlagszahlungen",
        pattern: r"(?i)§ 40a( Abs\. \d)? EnWG[^·;,|]{0,30}abschlag|abschlag\w*\s*\(§ 40a",
        reason: "§ 40a EnWG is Verbrauchsermittlung; Abschläge are § 13 StromGVV/GasGVV. \
                 Narrower than the row: its § 40c deadline half is not matched",
    },
    Rule {
        id: "enwg-41b-dynamic",
        row: "dynamic-tariff iMSys requirement = §41b EnWG",
        pattern: r"(?i)§ 41b EnWG.{0,40}(dynamisch|dynamic|imsys)|(dynamisch|dynamic)\w*.{0,40}§ 41b EnWG",
        reason: "§ 41b EnWG is Haushaltskunden-Lieferverträge außerhalb der Grundversorgung; \
                 dynamic tariffs are § 41a EnWG",
    },
    Rule {
        id: "eeg-53b-regional",
        row: "§53b EEG = regional Grünstromkennzeichnung",
        pattern: r"(?i)§ 53b.{0,60}(grünstrom|netzgebiet|grid[- ]area|configurable)",
        reason: "§ 53b EEG 2023 is Regionalnachweise: a fixed 0,1 ct/kWh cut to a gesetzlich \
                 bestimmter anzulegender Wert",
    },
    Rule {
        id: "eeg-53c-oversupply",
        row: "§53c EEG = structural-oversupply reduction",
        pattern: r"(?i)§ 53c.{0,60}(oversupply|überangebot|not yet operational|energiestg)",
        reason: "§ 53c EEG 2023 is the Stromsteuerbefreiung reduction under the StromStG, and \
                 is operative law",
    },
    Rule {
        id: "eeg-54-generic",
        row: "§54 EEG = generic BNetzA Ausschreibungsreduzierung",
        pattern: r"(?i)§ 54 EEG.{0,80}(§ 36d|§ 37a)",
        reason: "§ 54 EEG 2023 is Ausschreibungen für Solaranlagen des ersten Segments only. \
                 Narrower than the row: caught only beside the two neighbours the row names \
                 (§ 36d, § 37a); a generic-reduction reading in other words passes",
    },
    Rule {
        id: "eeg-35a-erloeschen",
        row: "Zuschlag-Erlöschen = §35a EEG",
        pattern: r"(?i)§ (35a|33|55)\b( EEG)?.{0,30}(erlösch|erlisch|expir|lapse)|(erlösch|erlisch|expir|lapse)\w*.{0,30}§ (35a|33|55)\b",
        reason: "expiry for want of commissioning is §§ 36e / 37e / 39e EEG 2023; § 35a is \
                 Entwertung von Zuschlägen, § 33 Ausschluss von Geboten, § 55 Pönalen. \
                 Narrower than the row: a § 33 or § 55 is caught only within 30 characters \
                 of an expiry word, so the bare citation of either for something else passes",
    },
    Rule {
        id: "modul-2-3",
        row: "§14a EnWG Modul 2 = zeitvariable/HT-NT Netzentgelte",
        pattern: r"(?i)modul ?2\b[^,;.]{0,25}(zeitvariabl|time[- ]variable|ht/nt|ht-nt|\btou\b)|\btou\b.{0,5}§ ?14a modul ?2\b|modul ?3\b.{0,20}steuerungsentschädigung|modul ?3\b[^,;.]{0,25}spot|spot\w*[^,;.]{0,25}§ ?14a modul ?3\b|BK6-22-300.{0,10}§ ?14a Modul",
        reason: "BK8-22/010-A numbers the modules: Modul 2 is the prozentuale \
                 Arbeitspreis-Reduzierung (40 %), Modul 3 the zeitvariable Netzentgelt in \
                 three Tarifstufen, and none is spot-linked. A „Modul 3\" and a „spot\" are \
                 caught only within one clause of each other",
    },
    Rule {
        id: "invoic-31009-direction",
        row: "INVOIC 31009 (MSB-Rechnung) is NB → MSB",
        pattern: r"31009.{0,60}NB ?(→|->) ?MSB",
        reason: "31009 is MSB → NB / LF / ESA; the MSB is the invoicer. Narrower than the \
                 row: only the arrow spelling „NB → MSB\" after the PID is caught; a \
                 modelled `nb_mp_id` recipient is a design defect no phrase shows",
    },
    Rule {
        id: "pid-13025",
        row: "13025 is not a real PID",
        pattern: r"(?i)13025.{0,40}(is not a|does not exist|nicht vergeben|unassigned)",
        reason: "13025 is published (Lastgang Marktlokation, Tranche); 13024 is the absent one",
    },
    Rule {
        id: "ust-12-3-pv",
        row: "§12 Abs. 3 UStG 0 % applies to PV electricity",
        pattern: r"(?i)§ 12 Abs\. 3 UStG.{0,40}(30 ?kWp|feed-in|einspeis)|kWp[^.;|]{0,20}§ 12 Abs\. 3 UStG|kWp[^.;|]{0,60}§ 19\b|§ 19 (UStG )?(limit|grenze)\b",
        reason: "§ 12 Abs. 3 UStG zero-rates the supply of the PV installation, never \
                 electricity or a feed-in Gutschrift; the Kleinunternehmerregelung (§ 19 \
                 UStG) is an election bounded by turnover, never by plant size. Narrower \
                 than the row: the § 12 half is caught with a kWp figure on either side of it, the \
                 § 19 half beside a kWp figure or as a bare „§ 19 limit/Grenze\"; a „§ 19 turnover/Kleinunternehmer limit\" names the \
                 real Umsatzgrenze and passes",
    },
    Rule {
        id: "fv2027-04-release",
        row: "API-Webdienste 2.0.0 applies from 01.10.2027",
        pattern: r"(?i)RELEASE_2_0_0|Nr\. 57 proposes|API-Webdienste[^.|]{0,40}2\.0\.0[^.|]{0,60}01\.10\.2027|2\.0\.0[^.|]{0,40}ab 01\.10\.2027|UTILTS[^.|]{0,60}(ersetzt|retire|abgelöst)|(ersetzt|retire[sd]?|abgelöst)[^.|]{0,30}UTILTS",
        reason: "BNetzA Mitteilung Nr. 58 (01.10.2026) publishes no EDIFACT and no \
                 API-Webdienste document for 01.04.2027 — only ActivationDocument AWT 1.1g and \
                 the Regelungen zum Übertragungsweg 1.11 bind then — and keeps UTILTS",
    },
    Rule {
        id: "aperak-ahb-1-0",
        row: "APERAK AHB 1.0 states the current APERAK rule",
        pattern: r"APERAK AHB 1\.0",
        reason: "APERAK AHB 1.1 binds from FV2026-10-01 (profiles/sources.json); cite it, or \
                 admit an edition-specific sentence in ALLOWED",
    },
    Rule {
        id: "role-features-6a",
        row: "Compile-time role features enforce § 6a EnWG",
        pattern: r"(?i)(compile[- ]time|cargo[- ]features?|role[- ](builds?|features?|scoped|gated)|build[- ]flags?|binary sha).{0,80}§ 6a|§ 6a.{0,60}(compile[- ]time|cargo[- ]features?|role[- ](builds?|features?|scoped|gated)|build[- ]flags?)",
        reason: "a role build cannot answer as a role it was not built for — that fails a \
                 misconfiguration closed and discharges no unbundling duty; the \
                 confidentiality of § 6a Abs. 1 EnWG is the deployment's access policy (Cedar)",
    },
    Rule {
        id: "enwg-20-bericht",
        row: "§ 20 EnWG requires a Diskriminierungsbericht",
        pattern: r"(?i)diskriminierungsbericht|§ ?20\b[^;|]{0,40}enwg[^;|]{0,60}\b(bericht|report)\b",
        reason: "§ 20 EnWG is Netzzugang and requires no report; the annual report is the \
                 Gleichbehandlungsbericht of § 7a Abs. 5 Satz 3 EnWG, filed by the \
                 Gleichbehandlungsbeauftragte by 31 March and published",
    },
    Rule {
        id: "antwortcode-meaning",
        row: "An Antwortcode has one meaning",
        pattern: r"\bA\d{2} ?= ?[\p{L}„\x22]",
        reason: "a code is defined only by the Entscheidungsbaum or Codeliste that publishes it \
                 — `A02` has four meanings across E_0607, E_0622, E_0249 and E_0250; read the \
                 wording from `mako_pruefung::codes::lookup(tree, code)`",
    },
    Rule {
        id: "eic-nad-agency",
        row: "An EIC party's NAD DE3055 is ZEW",
        pattern: r"(?i)\bZEW\b|\bEIC\b[^.;|]{0,60}\b305\b|\b305\b[^.;|]{0,40}\b(EIC|ETSO|ENTSO)",
        reason: "the MIGs list `9` GS1, `293` BDEW and `332` DVGW on a NAD and nothing else \
                 (UTILMD MIG Strom S2.2 S. 32–33, UTILMD MIG Gas G1.2 S. 17–18); an EIC is not \
                 an MP-ID and travels in CCI DE 7037 / LOC DE 3225 — derive the NAD code from \
                 `edi_energy::AgencyCode::for_mp_id`",
    },
    Rule {
        id: "enwg-41c-supplier",
        row: "§ 41c EnWG obliges suppliers to publish tariff data for Haushaltskunden",
        pattern: r"(?i)§ 41c( Abs\. [1-4])? EnWG[^.;|]{0,40}(oblig|verpflicht|requires? (the )?(supplier|lieferant))|§ 41c Abs\. 2 EnWG[^.;|]{0,30}feed|§ 41c[^;|]{0,120}(haushaltskunden|kleinstunternehmen|100[ .]?000)[^;|]{0,80}(supplier|lieferant)|§ 41c[^;|]{0,40}(supplier|lieferant)\w*[^;|]{0,80}(haushaltskunden|kleinstunternehmen|100[ .]?000)|(supplier|lieferant)\w*[^;|]{0,80}§ 41c[^;|]{0,80}(haushaltskunden|kleinstunternehmen|100[ .]?000)",
        reason: "§ 41c Abs. 1 EnWG is the BNetzA's duty to secure a free comparison instrument for \
                 Haushaltskunden and Kleinstunternehmen below 100 000 kWh; the supplier's duty is \
                 Abs. 5 Satz 2 — Stromlieferanten, no threshold, open data formats",
    },
];

/// Table rows no phrase can catch, by the first cell's text.
const UNCOVERED: &[&str] = &[
    // The refutation and the claim share every word („the 2022 cut never
    // reached heating gas"); the energy-billing rate table holds the rule.
    "2022 heating-gas Energiesteuer = 0",
    "MaBiS vorläufig day 3 / endgültig day 8",
    "invoice content (Kilowattstundenpreis",
    "§24 EEG Anlagenzusammenfassung requires operator identity",
    "A §-based reduction can be subtracted from the settled euro amount",
    "A `None` from a period-rate helper can fall back to a default rate",
    "§40c EnWG's three-week deadline follows from a short billing period",
    "the Modul-2 percentage is the Netzbetreiber's to publish",
    "The ESA Werteanfrage shares REQOTE 35002",
    // A Frist stated beside a source is `check-frist-literals`'s.
    "WiM MSB-Wechsel responses are 5 Werktage",
    "A MIG defines where a data element sits in a segment",
    "Parse-don't-validate applies uniformly",
    "A DB `CHECK` is enough",
    "§13a Abs. 2 EnWG compensation uses one Ausfallarbeit basis",
];

/// A sentence admitted although it matches a rule.
struct Allow {
    /// Workspace-relative path.
    path: &'static str,
    /// The [`Rule::id`] it is admitted under.
    rule: &'static str,
    /// A fragment of the admitted (normalised) line.
    fragment: &'static str,
    /// Why the sentence is right. Read by the tests; for the guard it is the
    /// entry's documentation.
    #[allow(
        dead_code,
        reason = "reached only in some feature or target combinations"
    )]
    reason: &'static str,
}

/// Sentences that quote a known-wrong claim to refute it, or name a superseded
/// edition for what that edition itself states.
const ALLOWED: &[Allow] = &[
    Allow {
        path: "services/makod/tests/it/e2e_mabis_dispatch.rs",
        rule: "antwortcode-meaning",
        fragment: "(Aktivierung, A13 = Zustimmung)",
        reason: "names the cluster of a code within the trees named beside it",
    },
    Allow {
        path: "services/makod/tests/it/e2e_mabis_dispatch.rs",
        rule: "antwortcode-meaning",
        fragment: "(Deaktivierung, A07 = Zustimmung)",
        reason: "names the cluster of a code within the trees named beside it",
    },
    Allow {
        path: "AGENTS.md",
        rule: "aperak-weekday",
        fragment: "the 45 minutes carries no Montag–Freitag qualifier",
        reason: "states that the qualifier does not exist",
    },
    Allow {
        path: "crates/mako-fristen/src/lib.rs",
        rule: "seventeen-cutoff",
        fragment: "Sizing such a Frist at 17:00 expires it seven hours",
        reason: "states why a day-granular Frist does not end at 17:00",
    },
    Allow {
        path: "makotest/tests/test_deadlines.py",
        rule: "seventeen-cutoff",
        fragment: "Sizing it at 17:00 expires it seven hours early",
        reason: "refutes the cut-off",
    },
    Allow {
        path: "crates/energy-billing/tests/it/calculator_tests.rs",
        rule: "ust-12-3-pv",
        fragment: "zero-rates the PV system, not the feed-in",
        reason: "states what § 12 Abs. 3 UStG does and does not reach",
    },
    Allow {
        path: "crates/mako-fristen/src/lib.rs",
        rule: "seventeen-cutoff",
        fragment: "the second was placed at a 17:00",
        reason: "the test doc states that no document names the cut-off",
    },
    Allow {
        path: "makotest/tests/test_deadlines.py",
        rule: "seventeen-cutoff",
        fragment: "placing WiM at a 17:00 cut-off expires it seven hours early",
        reason: "refutes the cut-off",
    },
    Allow {
        path: "makotest/tests/test_deadlines.py",
        rule: "seventeen-cutoff",
        fragment: "End of the Werktag, not a 17:00 cut-off",
        reason: "refutes the cut-off",
    },
    Allow {
        path: "services/agentd/src/plane/beleg.rs",
        rule: "bdew-document-paragraph",
        fragment: "zitiert(\"APERAK AHB 1.1 § 2.4.1 nennt 45 Minuten.\")",
        reason: "the test feeds the wrong spelling to the matcher that tolerates it",
    },
    Allow {
        path: "CHANGELOG.md",
        rule: "bdew-document-paragraph",
        fragment: "(APERAK AHB 1.1 § 2.4.1). mako-engine's",
        reason: "a released version's entry, kept as it shipped",
    },
    Allow {
        path: "crates/edi-energy/src/builders/aperak.rs",
        rule: "aperak-ahb-1-0",
        fragment: "APERAK AHB 1.0 makes Nr 00017",
        reason: "states what the FV2025-10-01 profile (AHB 1.0) requires of a message built \
                 under it",
    },
    Allow {
        path: "crates/mako-engine/src/erc.rs",
        rule: "aperak-ahb-1-0",
        fragment: "APERAK AHB 1.0 / 1.1",
        reason: "names both editions the active profiles carry",
    },
    Allow {
        path: "crates/mako-engine/src/erc.rs",
        rule: "aperak-ahb-1-0",
        fragment: "APERAK AHB 1.0 admits 27 for a Fehlermeldung",
        reason: "states what the FV2025-10-01 profile admits",
    },
    Allow {
        path: "services/makod/tests/it/e2e_aperak_conformance.rs",
        rule: "aperak-ahb-1-0",
        fragment: "APERAK AHB 1.0 admits",
        reason: "states what the FV2025-10-01 profile the test builds under admits",
    },
];

/// Files that may name `ROADMAP.md`, `concepts/`, `specs/` or a task id, and why.
const POINTER_SITES: &[(&str, &str)] = &[
    (".gitignore", "it is what makes the trees untracked"),
    (
        ".dockerignore",
        "it excludes private working files from the build context",
    ),
    (
        "xtask/src/check_known_wrong.rs",
        "this guard names what it refuses",
    ),
    (
        "xtask/src/check_specs.rs",
        "opens specs/ and the roadmap to compare them",
    ),
    (
        "xtask/src/check_citations.rs",
        "scans concepts/ and specs/ when present",
    ),
    (
        "xtask/src/check_tool_grants.rs",
        "checks the counts concepts/ states when present",
    ),
    (
        "xtask/src/check_bo4e_examples.rs",
        "scans concepts/ and specs/ examples when present",
    ),
    ("xtask/src/main.rs", "the help text of check-specs"),
    ("justfile", "the recipe that runs check-specs"),
    (
        "services/makod/tests/it/published_counts.rs",
        "pins counts concepts/ states when present",
    ),
    (
        "services/makod/tests/it/process_coverage.rs",
        "reads the coverage inventory when present",
    ),
    (
        "services/makod/tests/it/occupancy_verdicts.rs",
        "reads the coverage inventory when present",
    ),
    (
        "services/makod/tests/it/startup_smoke.rs",
        "pins counts concepts/ states when present",
    ),
];

/// Trees rule 1 scans.
const PHRASE_TREES: &[&str] = &["crates/", "services/", "site/", "tools/", "makotest/"];

/// Extensions rule 1 reads.
const TEXT_EXTENSIONS: &[&str] = &[
    "rs", "md", "sql", "cedar", "toml", "yaml", "yml", "sh", "py", "html", "txt",
];

/// The strings rule 2 refuses.
const POINTERS: &[&str] = &["ROADMAP.md", "concepts/", "specs/"];

/// A milestone, task or requirement id — `M66 T016`, `T001`, `(M74)`,
/// `spec M74`, `FR-006`, `SC-003` — which names a row of the untracked roadmap
/// or a line of an untracked spec as surely as a path does. A bare `M74` is
/// not one: SVG path data (`M10 3a7`) and units read the same.
const TASK_ID: &str = r"\b(M\d{1,3} )?(T\d{3}|(FR|SC)-\d{3})\b|\(M\d{1,3}\)|\bspec M\d{1,3}\b";

/// One offending line: path, 1-based line, message.
type Finding = (String, usize, String);

/// Scan the workspace. Returns `true` when nothing is refused.
pub fn run(workspace_root: &Path) -> bool {
    let Some(files) = candidate_files(workspace_root) else {
        eprintln!(
            "check-known-wrong: `git ls-files` failed under {} — no file could be listed",
            workspace_root.display()
        );
        return false;
    };
    let compiled = compile();
    let mut findings = table_findings(workspace_root);
    let mut scanned = 0usize;
    for rel in &files {
        let Ok(src) = std::fs::read_to_string(workspace_root.join(rel)) else {
            continue;
        };
        scanned += 1;
        if in_phrase_scope(rel) {
            findings.extend(phrase_findings(&compiled, rel, &src));
        }
        findings.extend(pointer_findings(rel, &src));
    }
    if scanned == 0 {
        eprintln!("check-known-wrong: the scan read no file — the layout has probably changed");
        return false;
    }
    if findings.is_empty() {
        println!(
            "check-known-wrong: {scanned} file(s) carry no known-wrong claim from {} phrase \
             rule(s) and no pointer into the untracked planning trees",
            RULES.len()
        );
        return true;
    }
    eprintln!("check-known-wrong: {} finding(s):", findings.len());
    for (path, line, msg) in &findings {
        eprintln!("  {path}:{line}  {msg}");
    }
    false
}

/// Every known-wrong phrase rule `text` matches, as `(line, message)` — for a
/// string that is about to become a claim elsewhere, such as the source of an
/// operator policy option.
#[must_use]
pub fn findings_in_text(text: &str) -> Vec<(usize, String)> {
    phrase_findings(&compile(), "", text)
        .into_iter()
        .map(|(_, line, msg)| (line, msg))
        .collect()
}

/// Every tracked or not-ignored file, workspace-relative.
fn candidate_files(root: &Path) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let list = String::from_utf8_lossy(&out.stdout);
    let mut files: Vec<String> = list
        .split('\0')
        .filter(|f| !f.is_empty())
        .filter(|f| !f.ends_with(".json") && !f.ends_with(".lock"))
        .filter(|f| root.join(f).is_file())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

fn in_phrase_scope(rel: &str) -> bool {
    let root_markdown = !rel.contains('/') && rel.ends_with(".md");
    root_markdown
        || PHRASE_TREES.iter().any(|t| rel.starts_with(t))
            && Path::new(rel)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| TEXT_EXTENSIONS.contains(&e))
}

fn compile() -> Vec<(&'static Rule, Regex)> {
    RULES
        .iter()
        .map(|r| (r, Regex::new(r.pattern).expect("rule pattern compiles")))
        .collect()
}

/// Emphasis and code ticks stripped, `§` spaced from its number, whitespace
/// collapsed.
fn normalise(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' | '`' => {}
            '\u{a0}' | '\u{202f}' | '\u{2009}' | '\t' => out.push(' '),
            '§' => {
                out.push('§');
                while chars.peek() == Some(&'§') {
                    out.push(chars.next().unwrap_or('§'));
                }
                if chars.peek().is_some_and(char::is_ascii_digit) {
                    out.push(' ');
                }
            }
            _ => out.push(c),
        }
    }
    let mut collapsed = String::with_capacity(out.len());
    let mut space = false;
    for c in out.chars() {
        if c == ' ' {
            if !space {
                collapsed.push(' ');
            }
            space = true;
        } else {
            collapsed.push(c);
            space = false;
        }
    }
    collapsed
}

/// Rule 1 over one file.
fn phrase_findings(compiled: &[(&'static Rule, Regex)], rel: &str, src: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let table = if rel == "AGENTS.md" {
        known_wrong_table_lines(src)
    } else {
        Vec::new()
    };
    for (i, raw) in src.lines().enumerate() {
        if table.contains(&i) {
            continue;
        }
        let line = normalise(raw);
        for (rule, re) in compiled {
            if !rule_hits(rule, re, &line) {
                continue;
            }
            let admitted = ALLOWED
                .iter()
                .any(|a| a.path == rel && a.rule == rule.id && line.contains(a.fragment));
            if !admitted {
                out.push((
                    rel.to_owned(),
                    i + 1,
                    format!(
                        "[{}] AGENTS.md known-wrong row „{}\" — {}",
                        rule.id, rule.row, rule.reason
                    ),
                ));
            }
        }
    }
    out
}

/// The 0-based lines of `AGENTS.md`'s known-wrong table: it states every
/// wrong claim, in its first column, so rule 1 skips it there and nowhere else.
fn known_wrong_table_lines(src: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut in_section = false;
    let mut in_table = false;
    for (i, line) in src.lines().enumerate() {
        if line.starts_with("### Known-wrong legal claims") {
            in_section = true;
            continue;
        }
        if in_section && line.starts_with('|') {
            in_table = true;
            out.push(i);
        } else if in_table {
            break;
        }
    }
    out
}

/// Rule 2 over one file.
fn pointer_findings(rel: &str, src: &str) -> Vec<Finding> {
    if POINTER_SITES.iter().any(|(p, _)| *p == rel) {
        return Vec::new();
    }
    static TASK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(TASK_ID).expect("TASK_ID is a valid pattern"));
    let mut out = Vec::new();
    for (i, line) in src.lines().enumerate() {
        let hit = POINTERS
            .iter()
            .find(|p| line.contains(*p))
            .map(|p| (*p).to_owned())
            .or_else(|| TASK.find(line).map(|m| m.as_str().to_owned()));
        if let Some(p) = hit {
            out.push((
                rel.to_owned(),
                i + 1,
                format!(
                    "names `{p}` — the roadmap and the specifications are untracked, so a \
                     tracked file must not point into them; state the invariant instead"
                ),
            ));
        }
    }
    out
}

/// The table's rows, by their first cell.
fn table_rows(agents: &str) -> Vec<String> {
    let Some(start) = agents.find("### Known-wrong legal claims") else {
        return Vec::new();
    };
    agents[start..]
        .lines()
        .skip_while(|l| !l.starts_with("| Wrong claim"))
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .filter_map(|l| l.split(" | ").next())
        .map(|c| c.trim_start_matches("| ").replace('*', ""))
        .collect()
}

/// Every rule names a row, and every row is a rule's or listed as uncovered.
fn table_findings(root: &Path) -> Vec<Finding> {
    let Ok(agents) = std::fs::read_to_string(root.join("AGENTS.md")) else {
        return vec![(
            "AGENTS.md".into(),
            0,
            "the root AGENTS.md is unreadable, so the rows cannot be checked".into(),
        )];
    };
    table_consistency(&table_rows(&agents))
}

fn table_consistency(rows: &[String]) -> Vec<Finding> {
    let mut out = Vec::new();
    if rows.is_empty() {
        out.push((
            "AGENTS.md".into(),
            0,
            "no Known-wrong legal claims table found — the heading or its header row moved".into(),
        ));
        return out;
    }
    let named = |needle: &str| rows.iter().any(|r| r.contains(&needle.replace('*', "")));
    for rule in RULES {
        if !named(rule.row) {
            out.push((
                "AGENTS.md".into(),
                0,
                format!(
                    "rule [{}] names row „{}\", which the table does not carry",
                    rule.id, rule.row
                ),
            ));
        }
    }
    for row in UNCOVERED {
        if !named(row) {
            out.push((
                "AGENTS.md".into(),
                0,
                format!("UNCOVERED names row „{row}\", which the table does not carry"),
            ));
        }
    }
    for row in rows {
        let covered = RULES
            .iter()
            .map(|r| r.row)
            .chain(UNCOVERED.iter().copied())
            .any(|n| row.contains(&n.replace('*', "")));
        if !covered {
            out.push((
                "AGENTS.md".into(),
                0,
                format!(
                    "known-wrong row „{row}\" is neither a phrase rule nor listed in UNCOVERED"
                ),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(rel: &str, line: &str) -> Vec<String> {
        let compiled = compile();
        phrase_findings(&compiled, rel, line)
            .into_iter()
            .map(|(_, _, m)| m)
            .collect()
    }

    fn hit_ids(line: &str) -> Vec<&'static str> {
        let n = normalise(line);
        compile()
            .into_iter()
            .filter(|(r, re)| rule_hits(r, re, &n))
            .map(|(r, _)| r.id)
            .collect()
    }

    /// One planted phrase per covered row, each caught by its own rule.
    #[test]
    fn a_planted_phrase_fails_per_covered_row() {
        let planted: &[(&str, &str)] = &[
            (
                "sect42c-netzentgelt-reduction",
                "/// §42c Energy Sharing: the Netzentgelt is reduced for shared kWh",
            ),
            (
                "sect42c-netzentgelt-reduction",
                "pub sect42c_nne_reduction_pct: Decimal,",
            ),
            (
                "sect42c-netzentgelt-reduction",
                "| Energy Sharing | Netzentgelt-Rabatt nach § 42c EnWG |",
            ),
            (
                "lokalitaetskomponente",
                "pub lokalitaetskomponente_ct_kwh: Decimal,",
            ),
            ("lokalitaetskomponente", "lokalitaets_komponente = 0.4"),
            (
                "lokalitaetskomponente",
                "/// Die Lokalitätskomponente der AgNes-Netzentgelte",
            ),
            (
                "eeg-21-3-eigenverbrauch",
                "/// §21 Abs. 3 EEG — **Eigenverbrauch**: no grid feed-in payment.",
            ),
            (
                "aperak-weekday",
                "/// APERAK: 45 Minuten on a weekday for a UTILMD",
            ),
            ("aperak-weekday", "// Strom UTILMD (Mo–Fr): 45 min"),
            (
                "aperak-gas-initial-noon",
                "Gas Initialprozess: 3 Werktage, 12 Uhr",
            ),
            (
                "seventeen-cutoff",
                "/// the 17:00 Europe/Berlin MaKo cut-off",
            ),
            (
                "gpke-kap-1-7",
                "Saturday is not a Werktag (GPKE Teil 1 Kap. 1.7).",
            ),
            (
                "bk6-24-174-paragraph",
                "/// MaBiS § 10.2.1 grants the Zuordnungsermächtigung",
            ),
            ("bk6-24-174-paragraph", "// MaBiS (BK6-24-174 § 10.2.1)"),
            (
                "bk6-24-174-paragraph",
                "source: \"BK6-24-174 GPKE Teil 2 §§ 3.5.1.2 / 3.5.2.2\",",
            ),
            ("bk6-24-174-paragraph", "| BK6-24-174 Anlage 3 §3.10 |"),
            (
                "bk6-24-174-paragraph",
                "/// **GPKE Teil 2**, § 2.5.2 SD Lieferende",
            ),
            (
                "bk6-24-174-paragraph",
                "//! GPKE Teil 4 (BK6-22-024 Anlage 1d) §1.4 Stammdatenänderung",
            ),
            (
                "bk6-24-174-paragraph",
                "/// (WiM Strom Teil 2 §4) Werte nach Typ 2",
            ),
            ("bk6-24-174-paragraph", "/// GPKE Teil 1 § 3.2.1.5: Tranche"),
            (
                "bk6-24-174-paragraph",
                "/// 44016 does not go to the grid operator: GeLi Gas 3.0 § 3.1",
            ),
            (
                "bk6-24-174-paragraph",
                "reference: \"GeLi Gas 3.0 (BK7-24-01-009) §5.4\",",
            ),
            (
                "bk6-24-174-paragraph",
                "/// AWH Sperrprozesse (BK7-24-01-009 §5.4)",
            ),
            (
                "bdew-document-paragraph",
                "| Signing | ECDSA | Kap. 2.2.6.2.1, §2.3.4.3 |",
            ),
            (
                "bdew-document-paragraph",
                "/// Allgemeine Festlegungen V6.1d §2.13: UNB and NAD agree",
            ),
            (
                "bdew-document-paragraph",
                "#### §2.12 Filename convention (§ 2.12 der Allgemeinen Festlegungen)",
            ),
            ("bdew-document-paragraph", "// AF 6.1d §3: test indicator"),
            (
                "bdew-document-paragraph",
                "| Strom | UTILMD | 45 Minuten | APERAK AHB 1.1 §2.4.1 |",
            ),
            (
                "bdew-document-paragraph",
                "/// **Muss** on 17007 (ORDERS AHB 1.1b §4.15)",
            ),
            (
                "bdew-document-paragraph",
                "#: Muss on 55001 (UTILMD AHB Strom 2.1 §5.3)",
            ),
            (
                "bdew-document-paragraph",
                "/// INVOIC AHB §3.1.2 Stornorechnung",
            ),
            ("bdew-document-paragraph", "/// MSCONS MIG 2.5 § 4"),
            ("bdew-document-paragraph", "// EBD E_0406 § 31"),
            ("bdew-document-paragraph", "(Identifikatoren AWH V1.2 §2.1)"),
            ("bdew-document-paragraph", "BDEW-AWH Rollenmodell V2.2 §3"),
            (
                "bdew-document-paragraph",
                "-- the e-mobility Modell 2 state (AWH to BK6-20-160 §1.6.2) and is encoded",
            ),
            (
                "asx-sign-only",
                "// a sign-only override is valid AS4 and would send",
            ),
            ("messzv", "/// plausibility per § 22 MessZV"),
            (
                "eeg-20-absatz",
                "/// Jahresmarktwert (§20 Abs. 2 + Anlage 1 EEG 2023)",
            ),
            (
                "enwg-6b-integrated",
                "// (vertically integrated utility — §6b EnWG deployment)",
            ),
            ("stromnev-18-blind", "/// Blindmehrarbeit per §18 StromNEV"),
            (
                "enwg-20-bericht",
                "/// BNetzA §20 EnWG annual Diskriminierungsbericht",
            ),
            ("enwg-20-bericht", "// the § 20 Abs. 1 EnWG parity report"),
            (
                "antwortcode-meaning",
                "(A02 = MaLo not in the NB's grid, A05 = LF not registered)",
            ),
            ("gasnev-14", "/// Grundpreis (§14 GasNEV)"),
            (
                "eeg-42b",
                "/// Gemeinschaftliche Gebäudeversorgung (§42b EEG 2023)",
            ),
            (
                "enwg-41-3",
                "/// six weeks' notice of a price change (§41 Abs. 3 EnWG)",
            ),
            (
                "eeg-38a-mieterstrom",
                "/// §38a EEG 2023 Mieterstromzuschlag",
            ),
            (
                "msbg-29-100kw",
                "/// §29 MsbG: iMSys mandatory between 7 and 100 kW",
            ),
            ("enwg-40a-abschlag", "/// §40a EnWG Abschlagszahlungen"),
            (
                "enwg-41b-dynamic",
                "/// dynamic tariffs need an iMSys (§41b EnWG)",
            ),
            (
                "eeg-53b-regional",
                "/// §53b regional Grünstromkennzeichnung",
            ),
            (
                "eeg-53c-oversupply",
                "/// §53c structural oversupply reduction",
            ),
            ("eeg-54-generic", "/// §54 EEG reduction for §36d deadlines"),
            ("eeg-35a-erloeschen", "/// Zuschlag expires (§35a EEG)"),
            (
                "eeg-35a-erloeschen",
                "/// BNetzA tender award expired (§33 EEG 2023): plant not built",
            ),
            (
                "eeg-35a-erloeschen",
                "/// - A second tender is required when the first award expires (§33 EEG 2023).",
            ),
            (
                "eeg-35a-erloeschen",
                "/// Zuschlag erlischt (§ 55 EEG 2023)",
            ),
            ("modul-2-3", "/// Modul 2 (HT/NT), Modul 3 (spot)"),
            (
                "modul-2-3",
                "\"tarifkalkulationsmethode must be \\\"SPOTPREIS\\\" for §14a Modul 3 NNE\"",
            ),
            (
                "modul-2-3",
                "let label = format!(\"§14a Modul 3 Spotpreis-NNE {from}\");",
            ),
            (
                "modul-2-3",
                "/// §14a Modul 2 time-variable NNE price positions",
            ),
            (
                "invoic-31009-direction",
                "| 31009 | MSB-Rechnung | NB → MSB |",
            ),
            ("pid-13025", "// 13025 is not a real PID"),
            ("ust-12-3-pv", "/// §12 Abs. 3 UStG (Solar ≤ 30 kWp)"),
            (
                "ust-12-3-pv",
                "        // 0% for solar PV ≤30 kWp (§12 Abs. 3 UStG), etc.",
            ),
            (
                "ust-12-3-pv",
                "/// // 50 kWp solar → exceeds the §19 limit, Regelbesteuerung",
            ),
            (
                "ust-12-3-pv",
                "/// // 9.5 kWp solar, commissioned 2024 → Kleinunternehmer (§19)",
            ),
            (
                "ust-12-3-pv",
                "// 50 kWp: exceeds the §19 turnover reality → Regelbesteuerung",
            ),
            (
                "aperak-ahb-1-0",
                "/// APERAK AHB 1.0 Kap. 2.4.1: 45 Minuten",
            ),
            (
                "fv2027-04-release",
                "pub const RELEASE_2_0_0: &str = \"2.0.0\";",
            ),
            (
                "fv2027-04-release",
                "BNetzA Mitteilung Nr. 57 proposes twelve months",
            ),
            (
                "fv2027-04-release",
                "API-Webdienste 2.0.0 applies ab 01.10.2027",
            ),
            (
                "fv2027-04-release",
                "UTILTS wird durch die API-Webdienste ersetzt",
            ),
            ("fv2027-04-release", "the API retires UTILTS"),
            (
                "role-features-6a",
                "//! Entflechtung of § 6a EnWG, enforced at compile time.",
            ),
            (
                "role-features-6a",
                "a role build contains no other role's code, least privilege in support of § 6a EnWG.",
            ),
            (
                "role-features-6a",
                "# processd's role features enforce § 6a EnWG informatorische Entflechtung",
            ),
            ("eic-nad-agency", "        _ => \"ZEW\","),
            (
                "eic-nad-agency",
                "| ENTSO-E **EIC** | 16 alphanumeric | `305` (`AgencyCode::Etso`) |",
            ),
            (
                "eic-nad-agency",
                "/// `\"305\"` — ETSO, the agency for EIC codes",
            ),
            (
                "enwg-41c-supplier",
                "§ 41c EnWG obliges suppliers to let independent comparison tools use",
            ),
            (
                "enwg-41c-supplier",
                "/// The § 41c Abs. 2 EnWG comparison feed for one supplier within one tenant.",
            ),
            (
                "enwg-41c-supplier",
                "/// § 41c: Lieferanten publish their tariffs for Haushaltskunden below 100 000 kWh",
            ),
        ];
        for rule in RULES {
            assert!(
                planted.iter().any(|(id, _)| *id == rule.id),
                "rule [{}] has no planted phrase",
                rule.id
            );
        }
        for (id, line) in planted {
            assert!(
                hit_ids(line).contains(id),
                "[{id}] must catch: {line} (caught by {:?})",
                hit_ids(line)
            );
        }
    }

    /// The right statements pass.
    #[test]
    fn the_right_statements_pass() {
        for line in [
            // `AWH` is also the abrechnungswürdige Handlung, which a statute `§` may follow.
            "| `grid-billing` | StromNEV/GasNEV | NB ↔ LF | network settlement (NNE/KA/MMM/MSB/AWH, §13a Redispatch-Vergütung) |",
            "No Artikelnummer: an Abschlag, Gas AWH positions (`2-01-7-xxx` Artikel-ID), a §19 Abs. 2",
            "the e-mobility Modell 2 state (AWH to BK6-20-160 Kap. 1.6.2)",
            "| APERAK | 45 min Strom on every day but Samstag; Gas next Werktag 12:00 (Folgeprozess) or 3 Werktage (Initialprozess) |",
            "/// APERAK AHB 1.1 Kap. 2.4.1: 45 Minuten for a UTILMD or ORDERS",
            "| 55037 | Fall 2 | 8 | **17:00 Uhr am ÜT** von Nr. 1 |",
            "Saturday is not a Werktag (GPKE Teil 1 Kap. 7 Fristenberechnung)",
            "| Kündigungsbestätigung | § 41 Abs. 8 Nr. 2 EnWG, § 20 Abs. 2 GVV |",
            "§ 40a Abs. 2 EnWG (Verbrauchsschätzung) · § 13 Abs. 1 StromGVV (Abschlagshöhe)",
            "| Sonderkündigung Umzug | § 41b Abs. 5 EnWG | 6 Wochen |",
            "//! §18 StromNEV pays the operator of a decentral generating plant",
            "| 13025 | Lastgang Marktlokation, Tranche | MSB → LF |",
            "Modul 1 pauschal, Modul 2 prozentual, Modul 3 zeitvariabel",
            "/// **Not a §14a module.** BK8-22/010-A defines exactly three, none of which is",
            "/// (zeitvariable Netzentgelte in three Tarifstufen) — and none of them is spot-linked",
            "\"a spot-linked Netzentgelt is the NB's own price model, not §14a Modul 3\"",
            "//! All other operators (large plants exceeding the §19 turnover limit, commercial",
            "/// - Operators whose turnover exceeds the §19 Kleinunternehmer limit",
            "{grenze} Masseprozent — kein Anspruch nach §19 Abs. 1\"",
            "/// Ausschluss von Geboten (§ 33 EEG 2023) before any award exists",
            "/// Zuschlag erlischt (§ 36e EEG 2023) when the plant is not commissioned",
            "/// § 6a EnWG informatorisches Unbundling: in a combined-role (VIU) deployment",
            "| § 6a EnWG informatorisches Unbundling | Cedar on the `ReadProcess` action |",
            "/// - **EIC** (16-char ENTSO-E) — used by TSOs / Regelzonen",
            "/// C082 DE 3055 — `332` (DVGW) or `9` (GS1), NOMINT 4.6 S. 305",
            "/// BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 Nr. 1",
            "| MaBiS (BK6-24-174 Anlage 3) Kap. 10.2.1 |",
            "§ 41c Abs. 5 Satz 2 EnWG: „Stromlieferanten müssen eine kostenlose Nutzung",
            "//! `policies/productd.cedar`, except the two § 41c EnWG comparison-feed routes,",
            "/// deliberate: § 41c Abs. 5 Satz 2 EnWG obliges a Stromlieferant to let",
            "| 73 | Az. BK6-06-009 — Energy Sharing (**§42c EnWG**) läuft über das **Dienstleistungsmodell** innerhalb der bestehenden Lieferanten-/Bilanzkreiszuordnung |",
            "/// §42c EnWG Energy Sharing — community energy allocation credit provider.",
            ".with_legal_basis(\"§42c EnWG\")",
            "Energiegemeinschaft Gutschrift (§42c EnWG): full Netzentgelte apply",
        ] {
            assert!(
                hit_ids(line).is_empty(),
                "must pass: {line} ({:?})",
                hit_ids(line)
            );
        }
    }

    /// A `§` attached to a BK6-24-174 chapter is refused; a statute `§` on the
    /// same line, after a correct chapter citation, is not.
    #[test]
    fn a_statute_beside_a_chapter_citation_passes() {
        for line in [
            "/// GPKE Teil 3 Kap. 1.3 and §14a EnWG",
            "// BK6-24-174 GPKE Teil 2 Kap. 2.1.2; § 41 Abs. 8 EnWG",
            "| WiM Teil 1 Kap. 2.2.2 | § 29 Abs. 1 MsbG |",
            "/// MaBiS (BK6-24-174 Anlage 3) Kap. 3.10 — § 147 AO keeps the record",
            "/// GPKE (§14a EnWG Modul 1)",
            "//! Teil 2 of § 42c EnWG",
        ] {
            assert!(
                !hit_ids(line).contains(&"bk6-24-174-paragraph"),
                "must pass: {line} ({:?})",
                hit_ids(line)
            );
        }
        for line in [
            "// BK6-24-174 GPKE Teil 2 § 2.1.2; § 41 Abs. 8 EnWG",
            "/// **MaBiS** §3.10 and §14a EnWG",
            "| `GPKE Teil 2` § 3.5 |",
        ] {
            assert!(
                hit_ids(line).contains(&"bk6-24-174-paragraph"),
                "must catch: {line} ({:?})",
                hit_ids(line)
            );
        }
    }

    /// Eigenverbrauch cited under the Mieterstromzuschlag paragraph is refused;
    /// the Mieterstromzuschlag itself passes, also beside an Eigenverbrauch.
    #[test]
    fn eigenverbrauch_is_not_cited_under_21_abs_3() {
        assert!(
            hit_ids("/// §21 Abs. 3 EEG — **Eigenverbrauch**: no payment")
                .contains(&"eeg-21-3-eigenverbrauch")
        );
        assert!(
            hit_ids("//! | `Eigenverbrauch` | EUR 0 | §21 Abs. 3 EEG |")
                .contains(&"eeg-21-3-eigenverbrauch")
        );
        assert!(
            !hit_ids("/// §21 Abs. 3 EEG 2023 — **Mieterstrom** surcharge")
                .contains(&"eeg-21-3-eigenverbrauch")
        );
        assert!(
            !hit_ids(
                "/// Solar PV / Eigenverbrauch / §42b EnWG GGV / §21 Abs. 3 EEG Mieterstrom product"
            )
            .contains(&"eeg-21-3-eigenverbrauch")
        );
    }

    /// A chapter of a BDEW document cited with `§` is refused; the same
    /// citation with „Kap." passes, and so does a statute `§` beside it or
    /// right after the document's name.
    #[test]
    fn a_statute_beside_a_bdew_document_chapter_passes() {
        for line in [
            "/// APERAK AHB 1.1 Kap. 2.4.1: 45 Minuten for a UTILMD or ORDERS",
            "/// Allgemeine Festlegungen 6.1d Kap. 2.13; § 20 Abs. 1 EnWG",
            "/// INVOIC AHB 1.0b, § 14 Abs. 4 Nr. 8 UStG makes the rate mandatory",
            "| INVOIC AHB 1.0b Kap. 3.1.1 | § 40 EnWG |",
            "// REMADV AHB 1.0a § 14 UStG",
            "/// MIG and AHB carry it; § 60 Abs. 1 MsbG obliges the MSB",
            "/// Identifikatoren AWH V1.2 Kap. 2.1",
            "/// BDEW AS4-Profil 1.2 Kap. 2.3.4.4 (S. 17)",
            "/// Regelungen zum Übertragungsweg für AS4 2.6 Kap. 7.3",
            "/// GeLi Gas 3.0 Kap. 3.1 and Kap. 4.5, § 41 Abs. 5 EnWG",
            "/// Kap. 2.3.1, § 14 UStG",
        ] {
            assert!(
                !hit_ids(line).contains(&"bdew-document-paragraph"),
                "must pass: {line} ({:?})",
                hit_ids(line)
            );
        }
        for line in [
            "/// INVOIC AHB 1.0b, § 14 UStG and INVOIC AHB 1.0b § 3.1.2",
            "/// § 2.4.1 APERAK AHB: 45 Minuten",
            "/// BDEW AS4-Profil 1.2 §2.3.4.4: three key pairs",
            "// (AS4-Profil §2.3.1.1)",
            "/// Regelungen zum Übertragungsweg für AS4 2.6 § 7.3",
            "| Sender | a signer | Kap. 2.3.2, §2.3.4.4 |",
            "/// (Kap. 2.4.1 and § 2.4.2)",
        ] {
            assert!(
                hit_ids(line).contains(&"bdew-document-paragraph"),
                "must catch: {line} ({:?})",
                hit_ids(line)
            );
        }
    }

    /// Emphasis and an unspaced `§` are the same claim.
    #[test]
    fn emphasis_and_spacing_do_not_hide_a_claim() {
        assert!(hit_ids("**§14 GasNEV**").contains(&"gasnev-14"));
        assert!(hit_ids("`§ 42b EEG`").contains(&"eeg-42b"));
        assert!(hit_ids("**45 Minuten** on a **weekday**").contains(&"aperak-weekday"));
    }

    /// An allowlist entry admits its sentence and no other in the same file.
    #[test]
    fn an_allowance_is_pinned_to_its_sentence() {
        assert!(
            hits(
                "crates/mako-engine/src/erc.rs",
                "APERAK AHB 1.0 admits 27 for a Fehlermeldung"
            )
            .is_empty()
        );
        assert_eq!(
            hits(
                "crates/mako-engine/src/erc.rs",
                "/// APERAK AHB 1.0 Kap. 2.4.1"
            )
            .len(),
            1,
            "a second, unadmitted occurrence in the same file still fails"
        );
        assert_eq!(
            hits(
                "crates/other.rs",
                "APERAK AHB 1.0 admits 27 for a Fehlermeldung"
            )
            .len(),
            1,
            "the allowance is per file"
        );
    }

    /// Every allowance still names a rule that exists.
    #[test]
    fn every_allowance_names_a_rule_and_a_reason() {
        for a in ALLOWED {
            assert!(
                RULES.iter().any(|r| r.id == a.rule),
                "{} names no rule",
                a.rule
            );
            assert!(!a.reason.is_empty() && !a.fragment.is_empty());
        }
    }

    #[test]
    fn a_pointer_into_the_planning_trees_is_refused() {
        assert_eq!(
            pointer_findings("services/x/policy.cedar", "// tracked in ROADMAP.md").len(),
            1
        );
        assert_eq!(
            pointer_findings("crates/x/src/lib.rs", "/// see concepts/FORMAT.md").len(),
            1
        );
        assert_eq!(
            pointer_findings("site/content/x.md", "per specs/026-x/spec.md").len(),
            1
        );
        for path in [".gitignore", ".dockerignore"] {
            assert!(pointer_findings(path, "concepts/\nspecs/").is_empty());
        }
        assert!(pointer_findings("crates/x/src/lib.rs", "/// a roadmap of the rollout").is_empty());
    }

    #[test]
    fn a_milestone_or_task_id_is_refused() {
        assert_eq!(
            pointer_findings("crates/x/src/service.rs", "/// M66 T016: a second listener").len(),
            1
        );
        assert_eq!(
            pointer_findings("crates/x/src/policy.rs", "/// T001: a setting left out").len(),
            1
        );
        assert!(pointer_findings("xtask/src/check_specs.rs", "- [ ] **T001** do it").is_empty());
        assert!(pointer_findings("crates/x/src/lib.rs", "DTM+163:202601010000T001").is_empty());
        for pointer in [
            "/// the ledger read itself (M74).",
            "// enough verdicts for one to mean something (spec M74 FR-006).",
            "/// FR-006: a split that divides evenly is exact.",
            "it(\"offers „Warum?“ on every source (SC-002)\", async () => {",
        ] {
            assert_eq!(
                pointer_findings("crates/x/src/lib.rs", pointer).len(),
                1,
                "{pointer}"
            );
        }
        assert!(pointer_findings("crates/x/src/lib.rs", "/// unit = M3").is_empty());
        assert!(
            pointer_findings("desk/src/design/Icon.tsx", "clock: \"M10 3a7 7 0 1 0\"").is_empty()
        );
    }

    /// The live table: every rule names a row, every row is decided.
    #[test]
    fn the_rules_and_the_table_agree() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let found = table_findings(&root);
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn a_new_row_without_a_decision_fails() {
        let mut rows: Vec<String> = RULES.iter().map(|r| r.row.to_owned()).collect();
        rows.extend(UNCOVERED.iter().map(|s| (*s).to_owned()));
        assert!(table_consistency(&rows).is_empty());
        rows.push("\"A brand-new wrong claim\"".into());
        assert_eq!(table_consistency(&rows).len(), 1);
    }

    #[test]
    fn refuses_a_tree_it_found_nothing_in() {
        assert!(!run(Path::new("/nonexistent/mako/workspace/root")));
    }
}
