//! Which Marktrolle sends a Prüfidentifikator, read from the published
//! inventory.
//!
//! BDEW's Anwendungsübersicht der Prüfidentifikatoren 4.0, Tabelle 1, names
//! the „Kommunikation von" and „Kommunikation an" of every Prozessschritt;
//! `cargo xtask import-pid-overview` carries both columns into the tracked
//! `profiles/pid-overview.json`. A sender of a PID no row lets that role send
//! is not a party the counterparty's Entscheidungsbaum can place.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use crate::profile::Sparte;

/// A „Kommunikation von"/„an" cell, folded onto the role it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Partei {
    /// A Marktrolle in the AHB spelling (`NB`, `LF`, `MSB`, `ÜNB`, …).
    Rolle(&'static str),
    /// A cell naming the parties of another message — „Beteiligte wie bei
    /// Ursprungsnachricht", „Sender einer Stornierungsanfrage", a
    /// „Störungsmelder" — which any role may be.
    Jede,
}

/// Fold one cell onto its role: the first word names it, a parenthesis only
/// narrows it (`NB (ANB)`, `MSB (entspricht MSBA am Objekt Messlokation)`).
/// `None` for a cell no rule covers — a new edition's phrasing.
#[must_use]
pub fn partei(zelle: &str) -> Option<Partei> {
    const JEDE: &[&str] = &[
        "Beteiligte wie bei Ursprungsnachricht",
        "Sender einer Stornierungsanfrage",
        "Empfänger einer Stornierungsanfrage",
        "Störungsmelder",
    ];
    let zelle = zelle.trim();
    if JEDE.contains(&zelle) {
        return Some(Partei::Jede);
    }
    let erstes = zelle.split([' ', '(']).next().unwrap_or_default();
    Some(Partei::Rolle(match erstes {
        "NB" | "NBA" | "NBN" => "NB",
        "LF" | "LFN" | "LFA" | "LFZ" => "LF",
        "MSB" | "MSBA" | "MSBN" | "MSBZ" | "gMSB" | "weiterer" => "MSB",
        "ÜNB" => "ÜNB",
        "BIKO" => "BIKO",
        "BKV" => "BKV",
        "ESA" => "ESA",
        "MGV" => "MGV",
        "KN" => "KN",
        "TK" => "TK",
        "RB" => "RB",
        "BTR" => "BTR",
        _ => return None,
    }))
}

#[derive(serde::Deserialize)]
struct Overview {
    /// The AHB each Prüfidentifikator belongs to, by the AHB's title.
    ahbs: BTreeMap<String, BTreeSet<String>>,
    kommunikation: BTreeMap<String, BTreeSet<Zeile>>,
    /// The Sparten each Prüfidentifikator is published for.
    sparten: BTreeMap<String, Sparten>,
}

#[derive(serde::Deserialize)]
struct Sparten {
    strom: bool,
    gas: bool,
}

#[derive(serde::Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Zeile {
    von: String,
}

const OVERVIEW_JSON: &str = include_str!("../profiles/pid-overview.json");

static OVERVIEW: LazyLock<Overview> = LazyLock::new(|| {
    serde_json::from_str(OVERVIEW_JSON).expect("the embedded pid-overview.json parses")
});

/// Every party that sends `pid`, one entry per distinct role; `None` when the
/// overview does not list the PID. A cell no rule folds is left out, so it
/// grants nothing.
#[must_use]
pub fn sendende_parteien(pid: u32) -> Option<BTreeSet<Partei>> {
    let zeilen = OVERVIEW.kommunikation.get(&pid.to_string())?;
    Some(zeilen.iter().filter_map(|z| partei(&z.von)).collect())
}

/// Every Prüfidentifikator the overview publishes, ascending, with the
/// message type its AHB is for — the title's first word (`UTILMD`, `SSQNOT`).
pub fn veroeffentlichte_pids() -> impl Iterator<Item = (u32, &'static str)> {
    let mut pids: Vec<(u32, &'static str)> = OVERVIEW
        .ahbs
        .iter()
        .flat_map(|(ahb, pids)| {
            let typ = ahb.split(' ').next().unwrap_or_default();
            pids.iter()
                .filter_map(move |p| Some((p.parse().ok()?, typ)))
        })
        .collect();
    pids.sort_unstable();
    pids.into_iter()
}

/// Whether `rolle` (AHB spelling) sends `pid` in `sparte`; `None` when the
/// overview does not list the PID.
///
/// A cell's own parenthesis names the sender's Sparte where it is not the
/// PID's: 17104 is published for Strom and sent by „MSB (Gas)" to „NB
/// (Strom)", 17126 is published for Gas and sent by „MSB (Strom /Gas)".
/// Every other cell sends in the Sparten the PID is published for.
#[must_use]
pub fn sendet(pid: u32, rolle: &str, sparte: Sparte) -> Option<bool> {
    let key = pid.to_string();
    let zeilen = OVERVIEW.kommunikation.get(&key)?;
    let pid_sparte = OVERVIEW.sparten.get(&key).is_some_and(|s| match sparte {
        Sparte::Strom => s.strom,
        Sparte::Gas => s.gas,
    });
    Some(zeilen.iter().any(|z| {
        let Some(partei) = partei(&z.von) else {
            return false;
        };
        let rolle_passt = match partei {
            Partei::Jede => true,
            Partei::Rolle(r) => r == rolle,
        };
        let genannt = z
            .von
            .split_once('(')
            .map(|(_, klammer)| (klammer.contains("Strom"), klammer.contains("Gas")))
            .filter(|(strom, gas)| *strom || *gas);
        let sparte_passt = match genannt {
            Some((strom, gas)) => match sparte {
                Sparte::Strom => strom,
                Sparte::Gas => gas,
            },
            None => pid_sparte,
        };
        rolle_passt && sparte_passt
    }))
}

/// Whether `rolle` (AHB spelling) may send `pid`; `None` when the overview
/// does not list the PID.
#[must_use]
pub fn darf_senden(pid: u32, rolle: &str) -> Option<bool> {
    let parteien = sendende_parteien(pid)?;
    Some(
        parteien.contains(&Partei::Jede)
            || parteien
                .iter()
                .any(|p| matches!(p, Partei::Rolle(r) if *r == rolle)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sender's Sparte is the cell's where the cell names one, the PID's
    /// otherwise.
    #[test]
    fn a_cell_names_the_senders_sparte_where_it_is_not_the_pids() {
        // 17104: published for Strom, sent by „MSB (Gas)".
        assert_eq!(sendet(17104, "MSB", Sparte::Gas), Some(true));
        assert_eq!(sendet(17104, "MSB", Sparte::Strom), Some(false));
        // 17126: published for Gas, sent by „MSB (Strom /Gas)".
        assert_eq!(sendet(17126, "MSB", Sparte::Strom), Some(true));
        // 17115: both Sparten, the LF in each.
        assert_eq!(sendet(17115, "LF", Sparte::Gas), Some(true));
        assert_eq!(sendet(17115, "NB", Sparte::Gas), Some(false));
        // 17134: Strom only.
        assert_eq!(sendet(17134, "NB", Sparte::Gas), Some(false));
        assert_eq!(sendet(1, "NB", Sparte::Strom), None);
    }

    /// Every PID of the inventory carries its message type, once, and every
    /// PID with a „Kommunikation von" has one.
    #[test]
    fn every_published_pid_names_its_message_type() {
        let pids: Vec<(u32, &str)> = veroeffentlichte_pids().collect();
        assert_eq!(pids.len(), OVERVIEW.kommunikation.len());
        assert!(
            pids.windows(2).all(|w| w[0].0 < w[1].0),
            "one entry per PID"
        );
        assert!(pids.contains(&(55001, "UTILMD")));
        assert!(pids.contains(&(31009, "INVOIC")));
        assert!(
            pids.iter()
                .all(|(pid, _)| sendende_parteien(*pid).is_some())
        );
    }

    /// Every cell of the tracked inventory folds onto a role: a new edition
    /// that phrases a party differently fails here rather than refusing (or
    /// admitting) its PIDs by accident.
    #[test]
    fn every_published_party_folds_onto_a_role() {
        let overview: serde_json::Value = serde_json::from_str(OVERVIEW_JSON).unwrap();
        let zeilen = overview["kommunikation"]
            .as_object()
            .expect("kommunikation");
        assert!(!zeilen.is_empty(), "the inventory carries no Kommunikation");
        let unbekannt: BTreeSet<&str> = zeilen
            .values()
            .flat_map(|v| v.as_array().into_iter().flatten())
            .flat_map(|k| [&k["von"], &k["an"]])
            .filter_map(serde_json::Value::as_str)
            .filter(|zelle| partei(zelle).is_none())
            .collect();
        assert!(unbekannt.is_empty(), "unfolded parties: {unbekannt:?}");
    }

    /// Lfd. Nr. 25850: the NB sends 37001 to the BKV; the BKV never sends it.
    #[test]
    fn a_partin_flows_from_its_owner_only() {
        assert_eq!(darf_senden(37001, "NB"), Some(true));
        assert_eq!(darf_senden(37001, "BKV"), Some(false));
        assert_eq!(darf_senden(37003, "BKV"), Some(true));
    }

    /// The LF sends the Anmeldung and the NB answers it, never the reverse.
    #[test]
    fn an_anmeldung_and_its_answer_run_opposite_ways() {
        assert_eq!(darf_senden(55001, "LF"), Some(true));
        assert_eq!(darf_senden(55001, "NB"), Some(false));
        assert_eq!(darf_senden(55002, "NB"), Some(true));
        assert_eq!(darf_senden(55002, "LF"), Some(false));
    }

    /// A Stammdatenänderung names one sending role: the NB's 55615, the
    /// MSB's 55643, the LF's 55109.
    #[test]
    fn a_stammdatenaenderung_has_one_sender() {
        for (pid, rolle) in [(55615, "NB"), (55643, "MSB"), (55109, "LF")] {
            assert_eq!(
                sendende_parteien(pid),
                Some(BTreeSet::from([Partei::Rolle(rolle)])),
                "{pid}"
            );
        }
        assert_eq!(sendende_parteien(56001), None, "never assigned");
    }
}
