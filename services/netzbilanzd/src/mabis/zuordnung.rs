//! Which BK-SZR a Marktlokation's energy belongs in, day by day.
//!
//! The Netzbetreiber owes the BIKO one BK-SZR (Kategorie A) per
//! Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp (BK6-24-174 Anlage 3
//! Tabelle 1, S. 8), summed over the Marktlokationen it is itself responsible
//! for aggregating. `marktd`'s Bilanzierungen say all four facts, each for a
//! span of time, so a Marktlokation that changes its Bilanzkreis on the 15th
//! contributes to two series.
//!
//! A fact that is missing or ambiguous refuses the Marktlokation by name.
//! Energy filed for the wrong Bilanzkreis is energy its BKV is billed for, and
//! nothing in the message lets the BIKO see it.

use std::collections::BTreeSet;

use mako_mabis::{BilanzierungsgebietId, BilanzkreisId, MaloZeitreihentyp, SzrKombination};
use mako_markt::repository::BilanzierungszuordnungRecord;
use time::OffsetDateTime;

/// A span one Marktlokation contributes to one series, `[von, bis)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anteil {
    /// The series.
    pub kombination: SzrKombination,
    /// Start of the span.
    pub von: OffsetDateTime,
    /// End of the span, exclusive.
    pub bis: OffsetDateTime,
}

/// Where a Marktlokation's month goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaloZuordnung {
    /// The spans the Netzbetreiber aggregates.
    pub anteile: Vec<Anteil>,
    /// Spans no Bilanzierung covers. Energy metered in one has no Bilanzkreis.
    pub ohne_bilanzierung: Vec<(OffsetDateTime, OffsetDateTime)>,
    /// The ÜNB aggregates part or all of the month (Kap. 3.9.1.1).
    pub uenb: bool,
    /// The Aggregationsverantwortung rests for part or all of the month (BDEW
    /// AWH Modell 2 V1.3 Kap. 1.6.2, S. 12).
    pub ruhend: bool,
}

/// What one Bilanzierung says about the series.
enum Stand {
    Netzbetreiber(SzrKombination),
    Uenb,
    Ruhend,
}

fn stand(row: &BilanzierungszuordnungRecord) -> Result<Stand, String> {
    match row.aggregationszustaendigkeit.as_deref() {
        Some("VERTEILNETZBETREIBER") => {}
        Some("UEBERTRAGUNGSNETZBETREIBER") => return Ok(Stand::Uenb),
        Some("RUHEND") => return Ok(Stand::Ruhend),
        other => {
            return Err(format!(
                "marktd does not say who is responsible for the aggregation ({})",
                other.unwrap_or("no value")
            ));
        }
    }
    let gebiet = row
        .bilanzierungsgebiet
        .as_deref()
        .ok_or("marktd names no Bilanzierungsgebiet")?;
    let kreis = row
        .bilanzkreis
        .as_deref()
        .ok_or("marktd names no Bilanzkreis")?;
    let zrt = row
        .zeitreihentyp
        .as_deref()
        .ok_or("marktd names no Zeitreihentyp")?;
    let zeitreihentyp = MaloZeitreihentyp::from_code(zrt)
        .ok_or_else(|| format!("Zeitreihentyp {zrt} does not name one type of BK-SZR"))?;
    // The normalised profile times the Jahresverbrauchsprognose, not the
    // readings: summed from the meter, the Bilanzkreis settles on energy the
    // Mehr-/Mindermengenabrechnung settles a second time.
    if zeitreihentyp.ist_profilbasiert() {
        return Err(format!(
            "Zeitreihentyp {zeitreihentyp} is balanced on its profile, not on readings \
             (BK6-24-174 Anlage 3 Kap. 6.1.1), and mako holds no profile energy to file"
        ));
    }
    Ok(Stand::Netzbetreiber(SzrKombination {
        bilanzierungsgebiet_id: BilanzierungsgebietId::new(gebiet)
            .map_err(|e| format!("Bilanzierungsgebiet {gebiet}: {e}"))?,
        bilanzkreis_id: BilanzkreisId::new(kreis)
            .map_err(|e| format!("Bilanzkreis {kreis}: {e}"))?,
        zeitreihentyp,
    }))
}

/// Split `[von, bis)` over the Bilanzierungen `rows` of one Marktlokation.
///
/// Where two Bilanzierungen cover a span the one that began later applies, as
/// `marktd` answers `GET /api/v1/malos/{malo_id}/bilanzierung?at=`.
///
/// # Errors
///
/// Why the Marktlokation belongs to no series: a fact of the Bilanzierung is
/// missing or unusable, or it changes inside a day, which no quarter-hourly
/// Lastgang can be split on by master data that is stated per day.
pub fn zuordnen(
    rows: &[BilanzierungszuordnungRecord],
    von: OffsetDateTime,
    bis: OffsetDateTime,
) -> Result<MaloZuordnung, String> {
    let mut grenzen = BTreeSet::from([von, bis]);
    for t in rows
        .iter()
        .flat_map(|r| [Some(r.bilanzierungsbeginn), r.bilanzierungsende])
        .flatten()
        .filter(|t| von < *t && *t < bis)
    {
        if mako_fristen::berlin_midnight(mako_fristen::berlin_date(t)) != t {
            return Err(format!(
                "the Bilanzierung changes at {t}, not at the start of a day"
            ));
        }
        grenzen.insert(t);
    }

    let grenzen: Vec<OffsetDateTime> = grenzen.into_iter().collect();
    let mut out = MaloZuordnung::default();
    for span in grenzen.windows(2) {
        let (ab, ende) = (span[0], span[1]);
        let row = rows
            .iter()
            .filter(|r| {
                r.bilanzierungsbeginn <= ab && r.bilanzierungsende.is_none_or(|e| e >= ende)
            })
            .max_by_key(|r| r.bilanzierungsbeginn);
        let Some(row) = row else {
            out.ohne_bilanzierung.push((ab, ende));
            continue;
        };
        match stand(row)? {
            Stand::Uenb => out.uenb = true,
            Stand::Ruhend => out.ruhend = true,
            Stand::Netzbetreiber(kombination) => match out.anteile.last_mut() {
                Some(a) if a.bis == ab && a.kombination == kombination => a.bis = ende,
                _ => out.anteile.push(Anteil {
                    kombination,
                    von: ab,
                    bis: ende,
                }),
            },
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    const BG: &str = "11YMAKO-TEST-01U";
    const BK_A: &str = "11XSUEDWESTSTRO8";
    const BK_B: &str = "11YMAKO-QUALIT-5";

    fn monat() -> (OffsetDateTime, OffsetDateTime) {
        (
            mako_fristen::berlin_midnight(date!(2026 - 03 - 01)),
            mako_fristen::berlin_midnight(date!(2026 - 04 - 01)),
        )
    }

    fn row(bk: &str, zrt: &str, zustaendig: &str) -> BilanzierungszuordnungRecord {
        BilanzierungszuordnungRecord {
            malo_id: "51238696012".to_owned(),
            bilanzierungsgebiet: Some(BG.to_owned()),
            bilanzierungsbeginn: datetime!(2025-01-01 00:00 UTC),
            bilanzierungsende: None,
            bilanzkreis: Some(bk.to_owned()),
            zeitreihentyp: Some(zrt.to_owned()),
            aggregationszustaendigkeit: Some(zustaendig.to_owned()),
        }
    }

    const NB: &str = "VERTEILNETZBETREIBER";

    /// A Bilanzkreis change inside the month puts each day's energy into the
    /// Bilanzkreis in force that day; the whole month in either one bills a
    /// BKV for another's customer.
    #[test]
    fn a_bilanzkreis_change_splits_the_month_at_its_day() {
        let (von, bis) = monat();
        // Over the switch to summer time, so a UTC day would miss the boundary.
        let wechsel = mako_fristen::berlin_midnight(date!(2026 - 03 - 30));
        let mut alt = row(BK_A, "LGS", NB);
        alt.bilanzierungsende = Some(wechsel);
        let mut neu = row(BK_B, "LGS", NB);
        neu.bilanzierungsbeginn = wechsel;

        let z = zuordnen(&[alt, neu], von, bis).expect("assigned");
        let spans: Vec<_> = z
            .anteile
            .iter()
            .map(|a| (a.kombination.bilanzkreis_id.to_string(), a.von, a.bis))
            .collect();
        assert_eq!(
            spans,
            [
                (BK_A.to_owned(), von, wechsel),
                (BK_B.to_owned(), wechsel, bis)
            ]
        );
        assert!(z.ohne_bilanzierung.is_empty());
    }

    /// A Bilanzierung renewed without a change is one span, not two series.
    #[test]
    fn an_unchanged_successor_continues_the_span() {
        let (von, bis) = monat();
        let mitte = mako_fristen::berlin_midnight(date!(2026 - 03 - 15));
        let mut neu = row(BK_A, "LGS", NB);
        neu.bilanzierungsbeginn = mitte;
        let z = zuordnen(&[row(BK_A, "LGS", NB), neu], von, bis).expect("assigned");
        assert_eq!(z.anteile.len(), 1);
        assert_eq!((z.anteile[0].von, z.anteile[0].bis), (von, bis));
    }

    /// Master data that changes inside a day cannot say which quarter-hours
    /// belong to which Bilanzkreis.
    #[test]
    fn a_change_inside_a_day_is_refused() {
        let (von, bis) = monat();
        let mut r = row(BK_A, "LGS", NB);
        r.bilanzierungsende = Some(datetime!(2026-03-15 00:00 UTC));
        assert!(zuordnen(&[r], von, bis).is_err());
    }

    /// The ÜNB's Marktlokationen are its to file. Refusing them stops every
    /// Netzbetreiber that has one, filing them settles the energy twice.
    #[test]
    fn a_malo_under_uenb_aggregationsverantwortung_is_left_out() {
        let (von, bis) = monat();
        // Left out before its Bilanzkreis or Zeitreihentyp is read: neither is
        // the Netzbetreiber's to file under.
        let mut r = row(BK_A, "SLS", "UEBERTRAGUNGSNETZBETREIBER");
        r.bilanzkreis = None;
        let z = zuordnen(&[r], von, bis).expect("not an error");
        assert!(z.uenb && z.anteile.is_empty() && !z.ruhend);

        let z = zuordnen(&[row(BK_A, "LGS", "RUHEND")], von, bis).expect("not an error");
        assert!(z.ruhend && z.anteile.is_empty() && !z.uenb);
    }

    /// A responsibility that passes to the ÜNB on the 15th leaves the first
    /// half with the Netzbetreiber.
    #[test]
    fn a_change_of_the_aggregationsverantwortung_keeps_the_own_days() {
        let (von, bis) = monat();
        let mitte = mako_fristen::berlin_midnight(date!(2026 - 03 - 15));
        let mut neu = row(BK_A, "LGS", "UEBERTRAGUNGSNETZBETREIBER");
        neu.bilanzierungsbeginn = mitte;
        let z = zuordnen(&[row(BK_A, "LGS", NB), neu], von, bis).expect("assigned");
        assert_eq!((z.anteile[0].von, z.anteile[0].bis), (von, mitte));
        assert!(z.uenb);
    }

    /// Every fact that decides the series is required: a default for any of
    /// them bills a Bilanzkreis for energy that is not its own.
    #[test]
    fn an_unknown_fact_is_refused_and_named() {
        let (von, bis) = monat();
        type Defekt = fn(&mut BilanzierungszuordnungRecord);
        let faelle: [(&str, Defekt); 9] = [
            ("Bilanzkreis", |r| r.bilanzkreis = None),
            ("Bilanzkreis", |r| r.bilanzkreis = Some("BK-SUED".into())),
            ("Bilanzierungsgebiet", |r| r.bilanzierungsgebiet = None),
            ("Bilanzierungsgebiet", |r| {
                r.bilanzierungsgebiet = Some(BK_A.into());
            }),
            ("Zeitreihentyp", |r| r.zeitreihentyp = None),
            ("SLS_TLS", |r| r.zeitreihentyp = Some("SLS_TLS".into())),
            ("profile", |r| r.zeitreihentyp = Some("SLS".into())),
            ("aggregation", |r| r.aggregationszustaendigkeit = None),
            ("aggregation", |r| {
                r.aggregationszustaendigkeit = Some("UNBEKANNT".into());
            }),
        ];
        for (nennt, defekt) in faelle {
            let mut r = row(BK_A, "LGS", NB);
            defekt(&mut r);
            let e = zuordnen(std::slice::from_ref(&r), von, bis).expect_err(nennt);
            assert!(e.contains(nennt), "{nennt}: {e}");
        }
    }

    /// Days before the first Bilanzierung are reported, not assigned to the
    /// Bilanzkreis that follows.
    #[test]
    fn days_without_a_bilanzierung_are_reported() {
        let (von, bis) = monat();
        let einzug = mako_fristen::berlin_midnight(date!(2026 - 03 - 10));
        let mut r = row(BK_A, "LGS", NB);
        r.bilanzierungsbeginn = einzug;
        let z = zuordnen(&[r], von, bis).expect("assigned");
        assert_eq!(z.ohne_bilanzierung, [(von, einzug)]);
        assert_eq!(z.anteile[0].von, einzug);
    }
}
