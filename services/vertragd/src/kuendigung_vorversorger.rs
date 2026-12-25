//! The Kündigung beim Vorversorger — the new supplier terminating the
//! customer's old contract on their behalf.
//!
//! GPKE Teil 2 Kap. 1.2 (55016 → 55017/55018) and GeLi Gas Anlage Kap. 3.1
//! (44016 → 44017/44018). GPKE recommends it run first: „empfiehlt es sich, den
//! Use-Case „Kündigung" generell einem Use-Case „Lieferbeginn" vorzuschalten"
//! (Teil 2 Kap. 1.2, S. 8). So the contract's Anmeldung waits for the answer,
//! and the answer's Antwortcode decides what follows ([`klasse`],
//! [`reaktion`]).
//!
//! The Vollmacht is held, never sent: „im Regelfall auf den Versand von
//! Vollmachten zu verzichten und die Existenz der Vollmachten vertraglich
//! zuzusichern" (GPKE Teil 1 Kap. 5, S. 25; GeLi Gas Anlage Kap. 2.4). Its date
//! and the front end's reference are the proof.

use mako_pruefung::codes::{self, Cluster};

use crate::events::StornoMarktprozess;
use serde::{Deserialize, Serialize};
use time::Date;

/// The customer's previous supplier, as the order or the contract states it.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Vorversorger {
    /// The previous supplier's MP-ID — the receiver of the Kündigung.
    pub mp_id: String,
    /// The customer's number there, stored as the front end states it. Only
    /// a 44016 has an element for it (`SG12 RFF+Z01`, Kann, UTILMD AHB Gas 1.2
    /// Kap. 5.3); the 55016 has none: „ist einzig die MaLo-ID der
    /// Marktlokation anzugeben" (GPKE Teil 2 Kap. 1.2.2 Nr. 1, S. 9).
    #[serde(default)]
    pub kundennummer: Option<String>,
    #[serde(default)]
    pub vollmacht: Option<Vollmacht>,
}

/// The customer's authorisation to terminate on their behalf.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Vollmacht {
    pub erteilt_am: Date,
    /// The front end's reference or digest of the signed Vollmacht.
    pub referenz: String,
}

/// The request to terminate the old contract.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KuendigungBeimVorversorger {
    /// The requested end of the old contract — `SG4 DTM+93` „Ende zum": the
    /// day it ends at its Tagesbeginn, one after its last day.
    pub zum: Date,
}

/// The longest free text the target elements take: `RFF` DE 1154 is an..35.
pub const FREITEXT_MAX: usize = 35;

/// Why an intake request is refused, with its stable `code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ablehnung {
    pub code: &'static str,
    pub message: String,
}

fn ablehnung(code: &'static str, message: impl Into<String>) -> Ablehnung {
    Ablehnung {
        code,
        message: message.into(),
    }
}

/// Hold an intake's previous-supplier facts to what the Kündigung needs.
///
/// `vertragsart` is the new contract's; `heute` the Berlin date.
///
/// # Errors
///
/// The first rule that refuses it.
pub fn pruefe(
    vorversorger: Option<&Vorversorger>,
    kuendigung: Option<&KuendigungBeimVorversorger>,
    vertragsart: &str,
    sparte: &str,
    heute: Date,
) -> Result<(), Ablehnung> {
    if let Some(v) = vorversorger {
        if rubo4e::identifiers::MarktpartnerId::new(v.mp_id.trim()).is_err() {
            return Err(ablehnung(
                "vorversorger_mp_id_ungueltig",
                format!("vorversorger.mp_id {:?} is not an MP-ID", v.mp_id),
            ));
        }
        if let Some(nr) = &v.kundennummer {
            freitext("vorversorger.kundennummer", nr, FREITEXT_MAX)?;
        }
        if let Some(vm) = &v.vollmacht {
            freitext("vorversorger.vollmacht.referenz", &vm.referenz, 256)?;
            if vm.erteilt_am > heute {
                return Err(ablehnung(
                    "vollmacht_in_zukunft",
                    format!(
                        "the Vollmacht is dated {} — after today ({heute})",
                        vm.erteilt_am
                    ),
                ));
            }
        }
    }
    let Some(kuendigung) = kuendigung else {
        return Ok(());
    };
    if vertragsart == "ERSATZVERSORGUNG" {
        return Err(ablehnung(
            "kuendigung_bei_ersatzversorgung",
            "an Ersatzversorgung ends without a Kündigung („keine Kündigung erforderlich \
             (vgl. § 38 Abs. 4 EnWG)\", GPKE Teil 2 Kap. 1.2, S. 7)",
        ));
    }
    if !matches!(sparte, "STROM" | "GAS") {
        return Err(ablehnung(
            "kuendigung_nur_strom_gas",
            "a Kündigung beim Vorversorger is a UTILMD 55016/44016: Strom or Gas only",
        ));
    }
    if vorversorger.and_then(|v| v.vollmacht.as_ref()).is_none() {
        return Err(ablehnung(
            "vorversorger_fehlt",
            "a Kündigung on the customer's behalf needs vorversorger.mp_id and the Vollmacht \
             (erteilt_am, referenz) — the LFN „besitzt die Vollmacht des Letztverbrauchers\" \
             (GPKE Teil 2 Kap. 1.2, S. 7)",
        ));
    }
    if kuendigung.zum < heute {
        return Err(ablehnung(
            "kuendigung_zum_vergangen",
            format!(
                "kuendigung_beim_vorversorger.zum {} lies before today ({heute})",
                kuendigung.zum
            ),
        ));
    }
    Ok(())
}

/// A free-text intake field is held to the element it lands in: bounded, and
/// without control characters — an EDIFACT separator is escaped by the
/// builder, a line break is never meant.
fn freitext(feld: &str, wert: &str, max: usize) -> Result<(), Ablehnung> {
    if wert.trim().is_empty() || wert.chars().count() > max || wert.chars().any(char::is_control) {
        return Err(ablehnung(
            "freitext_ungueltig",
            format!("{feld} must be 1 to {max} characters without control characters"),
        ));
    }
    Ok(())
}

/// Where the Kündigung beim Vorversorger stands, as `kuendigung_status`
/// stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KuendigungStatus {
    /// Not answered. While the component is open the Kündigung is sent or
    /// about to be, and the Anmeldung waits; on a component the contract
    /// ended it is parked in the queue or, sent, named by the component's
    /// `storno_kuendigung` mark.
    Ausstehend,
    /// The old supplier confirmed.
    Bestaetigt,
    /// The old supplier refused.
    Abgelehnt,
    /// No answer inside the old supplier's Frist: the Anmeldung is released
    /// and the Kündigung stays with the old supplier, whose late answer
    /// still moves this state.
    FristAbgelaufen,
    /// A held Anmeldung was released by a person.
    Freigegeben,
    /// A held component was withdrawn by a person.
    Zurueckgezogen,
    /// The old supplier confirmed the Stornierung of the Kündigung (UTILMD
    /// 55023 / 44023): no Kündigung is in force, and the Anmeldung stays held
    /// for a person.
    Storniert,
}

impl KuendigungStatus {
    /// Every variant, in the order the schema lists them.
    pub const ALL: &'static [Self] = &[
        Self::Ausstehend,
        Self::Bestaetigt,
        Self::Abgelehnt,
        Self::FristAbgelaufen,
        Self::Freigegeben,
        Self::Zurueckgezogen,
        Self::Storniert,
    ];

    /// The column value.
    #[must_use]
    pub const fn as_db(self) -> &'static str {
        match self {
            Self::Ausstehend => "AUSSTEHEND",
            Self::Bestaetigt => "BESTAETIGT",
            Self::Abgelehnt => "ABGELEHNT",
            Self::FristAbgelaufen => "FRIST_ABGELAUFEN",
            Self::Freigegeben => "FREIGEGEBEN",
            Self::Zurueckgezogen => "ZURUECKGEZOGEN",
            Self::Storniert => "STORNIERT",
        }
    }

    /// Parse the column value.
    #[must_use]
    pub fn from_db(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_db() == s)
    }
}

/// What the market holds of a component at the moment its contract ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marktlage {
    /// The Anmeldung is at `processd` (`mako_process_id`). The component is
    /// still waiting on it: an answered one is not ended by the contract.
    pub anmeldung_gesendet: bool,
    /// `kuendigung_status`, where the component has a Kündigung.
    pub kuendigung: Option<KuendigungStatus>,
    /// The Kündigung is at `processd` (`kuendigung_process_id`).
    pub kuendigung_gesendet: bool,
    /// The old supplier's confirmation stands (`kuendigung_bestaetigt_zum`).
    pub kuendigung_bestaetigt: bool,
}

/// The marks a component carries once its contract ended it: one per market
/// process still with its receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StornoMarken {
    pub anmeldung: Option<StornoMarktprozess>,
    pub kuendigung: Option<StornoMarktprozess>,
}

/// The marks the end of a contract leaves on a component in `lage`.
///
/// Ending a component here withdraws no market process, so each one
/// with its receiver is named: an unanswered Anmeldung `OFFEN`; a Kündigung
/// `OFFEN` while unanswered — its Antwortfrist lapsed or not — and
/// `BESTAETIGT` where the old supplier's confirmation stands, because that
/// confirmation ends the customer's old supply contract with no new one
/// behind it. A refused or storniert Kündigung is in force nowhere, and one
/// that never left is parked in the queue.
#[must_use]
pub const fn storno_marken(lage: Marktlage) -> StornoMarken {
    use KuendigungStatus as K;
    let anmeldung = if lage.anmeldung_gesendet {
        Some(StornoMarktprozess::Offen)
    } else {
        None
    };
    let kuendigung = match lage.kuendigung {
        Some(_) if !lage.kuendigung_gesendet => None,
        Some(K::Ausstehend | K::FristAbgelaufen) => Some(StornoMarktprozess::Offen),
        Some(K::Bestaetigt) => Some(StornoMarktprozess::Bestaetigt),
        // A person's release or withdrawal is recorded over the answer it
        // followed; whether that answer was a confirmation is still held.
        Some(K::Freigegeben | K::Zurueckgezogen) if lage.kuendigung_bestaetigt => {
            Some(StornoMarktprozess::Bestaetigt)
        }
        Some(K::Freigegeben | K::Zurueckgezogen | K::Abgelehnt | K::Storniert) | None => None,
    };
    StornoMarken {
        anmeldung,
        kuendigung,
    }
}

/// Whether an answer to the Kündigung of a component that carries no
/// `storno_kuendigung` mark is recorded: any answer while none is on record
/// — the lapse of the Antwortfrist is no answer — and afterwards only the
/// confirmed Stornierung (`storniert`) of a confirmation that stands. A
/// repeated answer therefore records nothing twice.
#[must_use]
pub const fn antwort_annehmen(status: KuendigungStatus, bestaetigt: bool, storniert: bool) -> bool {
    matches!(
        status,
        KuendigungStatus::Ausstehend | KuendigungStatus::FristAbgelaufen
    ) || (storniert && bestaetigt)
}

/// What an answer to the Kündigung means for the Anmeldung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Klasse {
    /// The old supplier confirmed.
    Zustimmung,
    /// It confirmed for another date — „Zustimmung mit Terminänderung"
    /// (`E_3001` Z01, the date in `DTM+471`). The Anmeldung waits: the
    /// confirmed date is not read from the answer, and a Lieferbeginn
    /// before it would meet a bound contract.
    ZustimmungMitTerminaenderung,
    /// „Zum Kündigungstermin besteht kein Vertragsverhältnis mehr" and its
    /// kin: there is nothing to terminate.
    KeinVertrag,
    /// The old contract is still bound.
    Vertragsbindung,
    /// Date passed, Vollmacht not accepted, or Sonstiges: the Kündigung itself
    /// has to be fixed.
    Sonstige,
}

/// Strom `E_0614` (EBD 4.3 Kap. 6.2.1) refusals by class.
const STROM_KEIN_VERTRAG: &[&str] = &["A04", "A13", "A18"];
const STROM_VERTRAGSBINDUNG: &[&str] = &["A05", "A06", "A14", "A15"];
/// Gas `E_3001` (`G_0005` / `G_0006`) refusals by class.
const GAS_KEIN_VERTRAG: &[&str] = &["Z29"];
const GAS_VERTRAGSBINDUNG: &[&str] = &["Z12"];

/// The class of an answer, from the Codeliste it names and its code.
///
/// `None` when the code is not published for the Kündigung — an answer mako
/// cannot read is never guessed into a class.
#[must_use]
pub fn klasse(codeliste: &str, code: &str) -> Option<Klasse> {
    let gas = matches!(codeliste, "E_3001" | "G_0005" | "G_0006");
    let tree = if gas {
        codes::E_3001_CODES
    } else if codeliste == codes::EBD_KUENDIGUNG {
        codes::E_0614_CODES
    } else {
        return None;
    };
    let c = tree.iter().find(|c| c.code == code)?;
    Some(match c.cluster {
        Cluster::Zustimmung if gas && code == "Z01" => Klasse::ZustimmungMitTerminaenderung,
        Cluster::Zustimmung => Klasse::Zustimmung,
        Cluster::Ablehnung => {
            let (kein, bindung) = if gas {
                (GAS_KEIN_VERTRAG, GAS_VERTRAGSBINDUNG)
            } else {
                (STROM_KEIN_VERTRAG, STROM_VERTRAGSBINDUNG)
            };
            if kein.contains(&code) {
                Klasse::KeinVertrag
            } else if bindung.contains(&code) {
                Klasse::Vertragsbindung
            } else {
                Klasse::Sonstige
            }
        }
        _ => return None,
    })
}

pub use crate::config::NachKuendigungsablehnung;

/// Whether the Anmeldung goes out after the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reaktion {
    /// The Anmeldung goes out with this answer, or already did — on the
    /// lapse of the Antwortfrist or a person's release.
    Angemeldet,
    /// The Anmeldung stays held for a person.
    Gehalten,
    /// The component ended `STORNIERT` before the answer: no Anmeldung is
    /// left to send or to hold.
    Entfallen,
}

/// The reaction to an answer of `klasse` under the tenant's policy.
#[must_use]
pub const fn reaktion(klasse: Klasse, policy: NachKuendigungsablehnung) -> Reaktion {
    match klasse {
        Klasse::Zustimmung | Klasse::KeinVertrag => Reaktion::Angemeldet,
        Klasse::Vertragsbindung => match policy {
            NachKuendigungsablehnung::Anmelden => Reaktion::Angemeldet,
            NachKuendigungsablehnung::Halten => Reaktion::Gehalten,
        },
        Klasse::Sonstige | Klasse::ZustimmungMitTerminaenderung => Reaktion::Gehalten,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    /// Every code either tree publishes has a class: a code the BDEW adds
    /// fails here instead of falling silently into `Sonstige` without review.
    #[test]
    fn every_published_code_has_a_class() {
        for (liste, tree) in [
            ("E_0614", codes::E_0614_CODES),
            ("E_3001", codes::E_3001_CODES),
        ] {
            for c in tree {
                assert!(klasse(liste, c.code).is_some(), "{liste} {}", c.code);
            }
            let named: Vec<&str> = if liste == "E_3001" {
                [GAS_KEIN_VERTRAG, GAS_VERTRAGSBINDUNG].concat()
            } else {
                [STROM_KEIN_VERTRAG, STROM_VERTRAGSBINDUNG].concat()
            };
            for code in named {
                let c = tree.iter().find(|c| c.code == code);
                assert!(
                    c.is_some_and(|c| c.cluster == Cluster::Ablehnung),
                    "{liste} {code} is not a published Ablehnung"
                );
            }
        }
    }

    #[test]
    fn the_classes_follow_the_wording() {
        assert_eq!(klasse("E_0614", "A09"), Some(Klasse::Zustimmung));
        assert_eq!(klasse("E_0614", "A04"), Some(Klasse::KeinVertrag));
        assert_eq!(klasse("E_0614", "A06"), Some(Klasse::Vertragsbindung));
        assert_eq!(klasse("E_0614", "A08"), Some(Klasse::Sonstige));
        assert_eq!(klasse("G_0006", "Z12"), Some(Klasse::Vertragsbindung));
        assert_eq!(
            klasse("E_3001", "Z01"),
            Some(Klasse::ZustimmungMitTerminaenderung)
        );
        assert_eq!(klasse("E_3001", "E15"), Some(Klasse::Zustimmung));
        assert_eq!(klasse("E_0614", "ZZZ"), None);
        assert_eq!(klasse("E_0622", "A04"), None);
    }

    #[test]
    fn only_vertragsbindung_follows_the_policy() {
        use NachKuendigungsablehnung::{Anmelden, Halten};
        assert_eq!(reaktion(Klasse::KeinVertrag, Halten), Reaktion::Angemeldet);
        assert_eq!(
            reaktion(Klasse::Vertragsbindung, Halten),
            Reaktion::Gehalten
        );
        assert_eq!(
            reaktion(Klasse::Vertragsbindung, Anmelden),
            Reaktion::Angemeldet
        );
        assert_eq!(reaktion(Klasse::Sonstige, Anmelden), Reaktion::Gehalten);
    }

    /// The whole table of what a contract's end finds on a component, held
    /// row by row: every Kündigung state, sent or not, with a standing
    /// confirmation or without, beside an Anmeldung that left or did not. A
    /// state missing here is a market process the Stornierung leaves unnamed.
    #[test]
    fn the_marks_follow_what_is_with_the_market() {
        use KuendigungStatus as K;
        use StornoMarktprozess::{Bestaetigt, Offen};
        // (status, the confirmation stands) → the Kündigung's mark once sent.
        let gesendet: &[(K, bool, Option<StornoMarktprozess>)] = &[
            (K::Ausstehend, false, Some(Offen)),
            (K::FristAbgelaufen, false, Some(Offen)),
            (K::Bestaetigt, true, Some(Bestaetigt)),
            (K::Abgelehnt, false, None),
            (K::Storniert, false, None),
            (K::Freigegeben, true, Some(Bestaetigt)),
            (K::Freigegeben, false, None),
            (K::Zurueckgezogen, true, Some(Bestaetigt)),
            (K::Zurueckgezogen, false, None),
        ];
        for status in K::ALL {
            assert!(
                gesendet.iter().any(|(s, _, _)| s == status),
                "{status:?} has no row"
            );
        }
        for &(status, bestaetigt, marke) in gesendet {
            for anmeldung_gesendet in [false, true] {
                for kuendigung_gesendet in [false, true] {
                    let marken = storno_marken(Marktlage {
                        anmeldung_gesendet,
                        kuendigung: Some(status),
                        kuendigung_gesendet,
                        kuendigung_bestaetigt: bestaetigt,
                    });
                    assert_eq!(
                        marken,
                        StornoMarken {
                            anmeldung: anmeldung_gesendet.then_some(Offen),
                            kuendigung: marke.filter(|_| kuendigung_gesendet),
                        },
                        "{status:?} bestaetigt={bestaetigt} anmeldung={anmeldung_gesendet} \
                         kuendigung={kuendigung_gesendet}"
                    );
                }
            }
        }
        // No Kündigung at all: only the Anmeldung counts.
        for anmeldung_gesendet in [false, true] {
            let marken = storno_marken(Marktlage {
                anmeldung_gesendet,
                kuendigung: None,
                kuendigung_gesendet: false,
                kuendigung_bestaetigt: false,
            });
            assert_eq!(marken.anmeldung, anmeldung_gesendet.then_some(Offen));
            assert_eq!(marken.kuendigung, None);
        }
    }

    /// An unanswered Kündigung takes any answer, the lapse of its Frist
    /// included; an answered one only the Stornierung of a confirmation that
    /// stands. Anything else is a redelivery and records nothing.
    #[test]
    fn an_answer_is_recorded_once() {
        use KuendigungStatus as K;
        for status in K::ALL {
            let unbeantwortet = matches!(status, K::Ausstehend | K::FristAbgelaufen);
            for bestaetigt in [false, true] {
                assert_eq!(
                    antwort_annehmen(*status, bestaetigt, false),
                    unbeantwortet,
                    "{status:?} answer"
                );
                assert_eq!(
                    antwort_annehmen(*status, bestaetigt, true),
                    unbeantwortet || bestaetigt,
                    "{status:?} Stornierung"
                );
            }
        }
    }

    /// A record moves forward only: `OFFEN` to either answer, `BESTAETIGT`
    /// on to `BEENDET`, and never back or onto itself.
    #[test]
    fn a_mark_moves_forward_only() {
        use StornoMarktprozess::{Beendet, Bestaetigt, Offen};
        for von in StornoMarktprozess::ALL {
            for nach in StornoMarktprozess::ALL {
                let erwartet = matches!(
                    (von, nach),
                    (Offen, Bestaetigt | Beendet) | (Bestaetigt, Beendet)
                );
                assert_eq!(von.bewegt_sich_nach(*nach), erwartet, "{von:?} → {nach:?}");
            }
        }
    }

    fn vv() -> Vorversorger {
        Vorversorger {
            mp_id: "9900357000004".to_owned(),
            kundennummer: Some("K-4711".to_owned()),
            vollmacht: Some(Vollmacht {
                erteilt_am: date!(2026 - 11 - 20),
                referenz: "sha256:ab".to_owned(),
            }),
        }
    }

    #[test]
    fn a_kuendigung_needs_the_vollmacht() {
        let heute = date!(2026 - 11 - 20);
        let k = KuendigungBeimVorversorger {
            zum: date!(2027 - 01 - 31),
        };
        assert!(pruefe(Some(&vv()), Some(&k), "SONDERVERTRAG", "STROM", heute).is_ok());
        let ohne = Vorversorger {
            vollmacht: None,
            ..vv()
        };
        let e = pruefe(Some(&ohne), Some(&k), "SONDERVERTRAG", "STROM", heute).unwrap_err();
        assert_eq!(e.code, "vorversorger_fehlt");
        let e = pruefe(None, Some(&k), "SONDERVERTRAG", "STROM", heute).unwrap_err();
        assert_eq!(e.code, "vorversorger_fehlt");
    }

    #[test]
    fn intake_refusals_are_named() {
        let heute = date!(2026 - 11 - 20);
        let k = KuendigungBeimVorversorger {
            zum: date!(2027 - 01 - 31),
        };
        let code = |v: &Vorversorger, art: &str| {
            pruefe(Some(v), Some(&k), art, "STROM", heute).map_err(|e| e.code)
        };
        assert_eq!(
            code(&vv(), "ERSATZVERSORGUNG"),
            Err("kuendigung_bei_ersatzversorgung")
        );
        let mut v = vv();
        v.mp_id = "12".to_owned();
        assert_eq!(
            code(&v, "SONDERVERTRAG"),
            Err("vorversorger_mp_id_ungueltig")
        );
        let mut v = vv();
        v.kundennummer = Some("x".repeat(36));
        assert_eq!(code(&v, "SONDERVERTRAG"), Err("freitext_ungueltig"));
        let mut v = vv();
        v.kundennummer = Some("K\n1".to_owned());
        assert_eq!(code(&v, "SONDERVERTRAG"), Err("freitext_ungueltig"));
        let mut v = vv();
        v.vollmacht.as_mut().unwrap().erteilt_am = date!(2026 - 11 - 21);
        assert_eq!(code(&v, "SONDERVERTRAG"), Err("vollmacht_in_zukunft"));
    }
}
