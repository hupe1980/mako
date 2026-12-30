//! What a person may choose from on an order: the codes of the Sparte's
//! Entscheidungsbaum that fit it, in the BDEW's wording.
//!
//! Read off the rules the answer is checked against, so a choice shown is a
//! choice the routes take.

use mako_engine::sperrung_nb::{Ausfuehrung, Baeume, verlangt_kosten};
use mako_pruefung::codes::{AntwortCode, codes_von};
use serde::Serialize;

use super::handlers::{auftragsstand, je_sparte};
use super::model::OrderType;
use super::pg::{AntwortVorschlag, MAX_SPERRVERSUCHE, SperrOrderRow, SperrOrderView};

/// One code an answer may carry, and what the answer then has to name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AntwortOption {
    #[schema(value_type = String)]
    pub antwortcode: &'static str,
    /// The BDEW's wording.
    #[schema(value_type = String)]
    pub bedeutung: &'static str,
    /// `true` confirms, `false` refuses.
    pub zustimmung: bool,
    /// The reason has to be named beside this code.
    pub bemerkung_erforderlich: bool,
    /// The individual costs have to be named beside this code.
    pub kosten_erforderlich: bool,
    /// The missed Vorlauffrist leads to this code. A proposal: the tree asks
    /// other Prüfschritte first.
    pub vorgeschlagen: bool,
}

/// What a field report says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Ergebnis {
    /// Carried out: `PUT …/execute`.
    Executed,
    /// Not carried out: `PUT …/fail`.
    Failed,
    /// The MSB refused, nobody goes: `PUT …/fail` with `msb_refused`.
    MsbRefused,
}

/// One code a field report may carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ErgebnisOption {
    pub ergebnis: Ergebnis,
    #[schema(value_type = String)]
    pub pruefschritt_code: &'static str,
    /// The BDEW's wording.
    #[schema(value_type = String)]
    pub bedeutung: &'static str,
}

/// An order, and what the caller may do about it now. A list is empty where the
/// step is not open.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SperrOrderDetail {
    #[serde(flatten)]
    pub order: SperrOrderView,
    /// The Entscheidungsbaum the order is answered from.
    #[schema(value_type = String)]
    pub antwort_codeliste: &'static str,
    /// Codes for `PUT …/answer`.
    pub antworten: Vec<AntwortOption>,
    /// Codes for `PUT …/cancellation-answer`.
    pub stornierungsantworten: Vec<AntwortOption>,
    /// Codes for `PUT …/execute` and `PUT …/fail`.
    pub ergebnisse: Vec<ErgebnisOption>,
    /// An unsuccessful visit now leaves the order open for another one.
    pub weiterer_versuch_moeglich: bool,
    /// The caller may answer the Lieferant (Cedar `answer-sperr-order`).
    pub darf_antworten: bool,
    /// The caller may report a visit (Cedar `execute-sperr-order`).
    pub darf_berichten: bool,
}

impl SperrOrderDetail {
    /// The detail of `order` for a caller holding the two permissions.
    #[must_use]
    pub fn new(order: SperrOrderView, darf_antworten: bool, darf_berichten: bool) -> Self {
        let row = &order.order;
        let baeume = Baeume::of(row.sparte.engine());
        Self {
            antwort_codeliste: baeume.auftrag(row.order_type.pid()),
            antworten: antworten(row, order.antwort_vorschlag),
            stornierungsantworten: stornierungsantworten(row),
            ergebnisse: ergebnisse(row),
            weiterer_versuch_moeglich: row.im_feld()
                && (row.order_type == OrderType::Entsperrung
                    || row.sperrversuche + 1 < MAX_SPERRVERSUCHE),
            darf_antworten,
            darf_berichten,
            order,
        }
    }
}

fn option(code: &'static AntwortCode, kosten: bool, vorgeschlagen: bool) -> Option<AntwortOption> {
    Some(AntwortOption {
        antwortcode: code.code,
        bedeutung: code.bedeutung,
        zustimmung: code.ist_zustimmung()?,
        bemerkung_erforderlich: code.braucht_bemerkung,
        kosten_erforderlich: kosten,
        vorgeschlagen,
    })
}

fn antworten(row: &SperrOrderRow, vorschlag: Option<AntwortVorschlag>) -> Vec<AntwortOption> {
    if !row.antwort_offen() {
        return Vec::new();
    }
    let pid = row.order_type.pid();
    codes_von(Baeume::of(row.sparte.engine()).auftrag(pid))
        .iter()
        .filter_map(|c| {
            option(
                c,
                verlangt_kosten(pid, c.code),
                vorschlag.is_some_and(|v| v.antwortcode == c.code),
            )
        })
        .collect()
}

fn stornierungsantworten(row: &SperrOrderRow) -> Vec<AntwortOption> {
    if !row.stornierung_offen() {
        return Vec::new();
    }
    let stand = auftragsstand(row.status);
    let bericht_unterwegs = row.bericht_unterwegs();
    codes_von(Baeume::of(row.sparte.engine()).stornierung)
        .iter()
        .filter(|c| {
            je_sparte!(
                row.sparte,
                stornierungsantwort_pruefen(
                    row.order_type.pid(),
                    stand,
                    row.storno_vor_dem_sperrtag(),
                    c.code
                )
            )
            .is_ok_and(|(regel, _)| !(regel.zustimmung && bericht_unterwegs))
        })
        .filter_map(|c| option(c, false, false))
        .collect()
}

fn ergebnisse(row: &SperrOrderRow) -> Vec<ErgebnisOption> {
    if !row.im_feld() {
        return Vec::new();
    }
    let sparte = row.sparte.engine();
    let pid = row.order_type.pid();
    let baeume = Baeume::of(sparte);
    let ausgefuehrt = match row.order_type {
        OrderType::Sperrung => baeume.sperrung,
        OrderType::Entsperrung => baeume.entsperrung,
    };
    // What the 21039 states for a code is the engine's to say; the reason is
    // only there because a failure without one states nothing.
    let probe = |ergebnis, code: &str| match ergebnis {
        Ergebnis::Executed => Ausfuehrung::Executed {
            completed_at: time::OffsetDateTime::UNIX_EPOCH,
            code: code.to_owned(),
            note: None,
        },
        Ergebnis::Failed => Ausfuehrung::Failed {
            code: code.to_owned(),
            reason: "-".to_owned(),
        },
        Ergebnis::MsbRefused => Ausfuehrung::Refused {
            code: code.to_owned(),
            reason: "-".to_owned(),
        },
    };
    [
        (Ergebnis::Executed, ausgefuehrt),
        (Ergebnis::Failed, ausgefuehrt),
        (Ergebnis::MsbRefused, baeume.sperrung_verweigert),
    ]
    .into_iter()
    .flat_map(|(ergebnis, baum)| {
        codes_von(baum)
            .iter()
            .filter(move |c| {
                probe(ergebnis, c.code)
                    .sts(sparte, pid)
                    .is_some_and(|s| s.codeliste == baum)
            })
            .map(move |c| ErgebnisOption {
                ergebnis,
                pruefschritt_code: c.code,
                bedeutung: c.bedeutung,
            })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sperr::model::{OrderStatus, Sparte};
    use time::macros::{date, datetime};

    fn auftrag(sparte: Sparte, order_type: OrderType) -> SperrOrderRow {
        SperrOrderRow {
            process_id: Some("6a3f2d5e-2b1c-4e8a-9a55-0d3c7f1b2e90".to_owned()),
            sparte,
            order_type,
            ..SperrOrderRow::probe()
        }
    }

    fn detail(row: SperrOrderRow) -> SperrOrderDetail {
        let policy = crate::config::ProcessdPolicy::default();
        SperrOrderDetail::new(
            SperrOrderView::new(row, &policy.msb_vorlauf_lesart),
            true,
            true,
        )
    }

    /// Every code offered is one the route's own check takes, and every code
    /// that check takes is offered.
    #[test]
    fn the_choices_are_exactly_what_the_routes_take() {
        let kosten = mako_engine::payload::Einzelkosten {
            beschreibung: "Anfahrt".to_owned(),
            spanne: None,
        };
        let alle = (1..=99).map(|n| format!("A{n:02}")).collect::<Vec<_>>();
        for sparte in [Sparte::Strom, Sparte::Gas] {
            for order_type in [OrderType::Sperrung, OrderType::Entsperrung] {
                let mut row = auftrag(sparte, order_type);
                row.storno_eingegangen_at = Some(datetime!(2026-12-01 8:00 UTC));
                let d = detail(row);
                let pid = order_type.pid();
                assert!(!d.antworten.is_empty() && !d.stornierungsantworten.is_empty());
                for code in &alle {
                    let angeboten = d.antworten.iter().find(|o| o.antwortcode == code);
                    let genommen = [None, Some("Grund")].iter().any(|text| {
                        [None, Some(&kosten)].iter().any(|k| {
                            je_sparte!(sparte, antwort_pruefen(pid, code, *text, *k)).is_ok()
                        })
                    });
                    assert_eq!(angeboten.is_some(), genommen, "{sparte:?} {pid} {code}");
                    if let Some(o) = angeboten {
                        let text = o.bemerkung_erforderlich.then_some("Grund");
                        let k = o.kosten_erforderlich.then_some(&kosten);
                        let (regel, _) =
                            je_sparte!(sparte, antwort_pruefen(pid, code, text, k)).unwrap();
                        assert_eq!(regel.zustimmung, o.zustimmung);
                    }
                    assert_eq!(
                        d.stornierungsantworten
                            .iter()
                            .any(|o| o.antwortcode == code),
                        je_sparte!(
                            sparte,
                            stornierungsantwort_pruefen(
                                pid,
                                auftragsstand(OrderStatus::Pending),
                                None,
                                code
                            )
                        )
                        .is_ok(),
                        "{sparte:?} {pid} Stornierung {code}"
                    );
                }
            }
        }
    }

    fn stornierungscodes(row: SperrOrderRow) -> Vec<&'static str> {
        detail(row)
            .stornierungsantworten
            .into_iter()
            .map(|o| o.antwortcode)
            .collect()
    }

    /// EBD 4.3 Kap. 6.14.1, S. 250–251: the day before the fixed Sperrtermin
    /// parts `A03` from `A04`.
    #[test]
    fn a_fixed_sperrtermin_leaves_one_confirmation() {
        for (eingang, codes) in [
            (datetime!(2026-12-09 22:30 UTC), ["A03", "A05"]),
            (datetime!(2026-12-10 07:00 UTC), ["A04", "A05"]),
        ] {
            let mut row = auftrag(Sparte::Strom, OrderType::Sperrung);
            row.ausfuehrung_am = Some(date!(2026 - 12 - 10));
            row.ausfuehrung_um = Some(datetime!(2026-12-10 09:00 UTC));
            row.storno_eingegangen_at = Some(eingang);
            assert_eq!(stornierungscodes(row), codes);
        }
    }

    /// makod holds the order as confirmed until it has the outcome, and would
    /// withdraw an order whose visit is over.
    #[test]
    fn no_withdrawal_is_offered_while_the_outcome_is_on_its_way() {
        let mut row = auftrag(Sparte::Strom, OrderType::Sperrung);
        row.storno_eingegangen_at = Some(datetime!(2026-12-10 07:00 UTC));
        row.status = OrderStatus::Failed;
        assert_eq!(stornierungscodes(row), ["A05"]);
        let mut row = auftrag(Sparte::Strom, OrderType::Sperrung);
        row.storno_eingegangen_at = Some(datetime!(2026-12-10 07:00 UTC));
        row.status = OrderStatus::Failed;
        row.iftsta_dispatched_at = Some(datetime!(2026-12-10 08:00 UTC));
        assert_eq!(stornierungscodes(row), ["A03", "A04", "A05"]);
    }

    /// The outcome codes of IFTSTA AHB 2.1 Kap. 7.2, S. 46–47.
    #[test]
    fn a_confirmed_order_offers_the_outcomes_of_its_kind() {
        for sparte in [Sparte::Strom, Sparte::Gas] {
            let mut sperrung = auftrag(sparte, OrderType::Sperrung);
            assert!(
                detail(auftrag(sparte, OrderType::Sperrung))
                    .ergebnisse
                    .is_empty(),
                "an unanswered order is no field work"
            );
            sperrung.angenommen = Some(true);
            sperrung.beantwortet_at = Some(datetime!(2026-12-01 8:00 UTC));
            let d = detail(sperrung);
            assert!(d.antworten.is_empty(), "the Lieferant has its answer");
            let codes = |e| {
                d.ergebnisse
                    .iter()
                    .filter(|o| o.ergebnis == e)
                    .map(|o| o.pruefschritt_code)
                    .collect::<Vec<_>>()
            };
            assert_eq!(codes(Ergebnis::Executed), ["A07"]);
            assert_eq!(
                codes(Ergebnis::Failed),
                ["A01", "A08", "A02", "A03", "A04", "A05", "A06"]
            );
            assert_eq!(codes(Ergebnis::MsbRefused), ["A01"]);

            let mut entsperrung = auftrag(sparte, OrderType::Entsperrung);
            entsperrung.angenommen = Some(true);
            entsperrung.beantwortet_at = Some(datetime!(2026-12-01 8:00 UTC));
            let d = detail(entsperrung);
            let codes: Vec<_> = d
                .ergebnisse
                .iter()
                .map(|o| (o.ergebnis, o.pruefschritt_code))
                .collect();
            assert_eq!(
                codes,
                [(Ergebnis::Executed, "A01"), (Ergebnis::Failed, "A02")]
            );
        }
    }

    #[test]
    fn a_missed_vorlauffrist_marks_the_code_it_leads_to() {
        let mut row = auftrag(Sparte::Strom, OrderType::Sperrung);
        row.vorlauffrist_eingehalten = Some(false);
        row.ausfuehrung_am = Some(date!(2026 - 12 - 03));
        let vorgeschlagen: Vec<_> = detail(row)
            .antworten
            .into_iter()
            .filter(|o| o.vorgeschlagen)
            .map(|o| o.antwortcode)
            .collect();
        assert_eq!(vorgeschlagen, ["A06"]);
    }

    /// Kap. 3.5.1.2 Nr. 5 allows two Sperrversuche; an Entsperrung goes on.
    #[test]
    fn the_second_sperrversuch_is_the_last() {
        let mut row = auftrag(Sparte::Strom, OrderType::Sperrung);
        row.angenommen = Some(true);
        assert!(detail(row).weiterer_versuch_moeglich);
        for (order_type, moeglich) in [(OrderType::Sperrung, false), (OrderType::Entsperrung, true)]
        {
            let mut row = auftrag(Sparte::Strom, order_type);
            row.angenommen = Some(true);
            row.sperrversuche = 1;
            assert_eq!(detail(row).weiterer_versuch_moeglich, moeglich);
        }
    }
}
