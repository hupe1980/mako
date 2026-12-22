use super::*;

const BEREICH: Anwendungsbereich = Anwendungsbereich {
    am_verteilernetz: true,
    bilanzieller_ausgleich_durch_vnb: false,
    vermarktung_durch_uenb: false,
    nur_bahnstromnetz: false,
};

fn q(s: &str) -> QuarterHour {
    s.parse().unwrap()
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn viertelstunde(
    beginn: QuarterHour,
    kwh: Decimal,
    id_aep: Decimal,
    rebap: Decimal,
) -> Viertelstunde {
    Viertelstunde {
        beginn,
        ausfallarbeit_kwh: kwh,
        intraday: Some(IntradayPreis {
            index: IntradayIndex::IdAep,
            eur_mwh: id_aep,
        }),
        rebap_eur_mwh: Some(rebap),
    }
}

fn eine(kwh: Decimal, id_aep: Decimal, rebap: Decimal) -> Viertelstunde {
    viertelstunde(q("2027-07-14T10:00+02:00"), kwh, id_aep, rebap)
}

fn reason<T: std::fmt::Debug>(result: Result<T, BillingError>) -> String {
    result.unwrap_err().to_string()
}

/// October 2027 has 31 × 96 + 4 = 2 980 quarter hours. At 1 MWh each:
///
/// - 2 975 at ID-AEP 80, reBAP 100: 58 + 27,5 + 1,35 = 86,85 → 258 378,75
/// - the repeated hour (4) at −40 / −60: −29 − 16,5 + 1,35 = −44,15 → −176,60
/// - one on ID1 100, reBAP 100: 72,5 + 27,5 + 1,35 = 101,35
///
/// Total 258 303,50.
#[test]
fn a_month_with_a_25_hour_day_reproduces_the_hand_computed_total() {
    let mut month = Vec::new();
    let mut at = q("2027-10-01T00:00+02:00");
    while at < q("2027-11-01T00:00+01:00") {
        month.push(viertelstunde(at, dec!(1000), dec!(80), dec!(100)));
        at = at.next().unwrap();
    }
    assert_eq!(month.len(), 2_980);
    let repeated = q("2027-10-31T02:00+01:00")..q("2027-10-31T03:00+01:00");
    for v in month.iter_mut().filter(|v| repeated.contains(&v.beginn)) {
        *v = viertelstunde(v.beginn, dec!(1000), dec!(-40), dec!(-60));
    }
    month[0].intraday = Some(IntradayPreis {
        index: IntradayIndex::Id1WeilIdAepNichtBestimmbar,
        eur_mwh: dec!(100),
    });
    month.reverse();

    let r = aufwendungsersatz(BEREICH, &month).unwrap();
    assert_eq!(r.ausfallarbeit_mwh, dec!(2980));
    assert_eq!(r.overheadkosten_eur, dec!(4023));
    assert_eq!(r.mischpreis_eur, dec!(254280.50));
    assert_eq!(r.betrag_eur, dec!(258303.50));
    let ersatz: Vec<_> = r
        .viertelstunden
        .iter()
        .filter(|v| v.index == IntradayIndex::Id1WeilIdAepNichtBestimmbar)
        .collect();
    assert_eq!(ersatz.len(), 1);
    assert_eq!(ersatz[0].beginn, q("2027-10-01T00:00+02:00"));
}

/// Tz. 2.4: a negative Mischpreis turns the payment round, and the Pauschale
/// still counts for the operator.
#[test]
fn a_negative_price_makes_the_operator_pay_less_the_pauschale() {
    let r = aufwendungsersatz(BEREICH, &[eine(dec!(2000), dec!(-100), dec!(-20))]).unwrap();
    assert_eq!(r.viertelstunden[0].mischpreis_eur_mwh, dec!(-78));
    assert_eq!(r.betrag_eur, dec!(-153.30));
}

/// Four quarter hours of 1 kWh at 3,65 + 1,35 = 5 EUR/MWh are 0,02 EUR; rounded
/// one by one they would be 4 × 0,01 = 0,04 EUR.
#[test]
fn only_the_total_is_rounded() {
    let mut at = q("2027-07-14T10:00+02:00");
    let hour: Vec<_> = (0..4)
        .map(|_| {
            let v = viertelstunde(at, dec!(1), dec!(3.65), dec!(3.65));
            at = at.next().unwrap();
            v
        })
        .collect();
    let r = aufwendungsersatz(BEREICH, &hour).unwrap();
    assert_eq!(r.betrag_eur, dec!(0.02));
}

#[test]
fn a_plant_outside_the_scope_is_refused_with_its_tenorziffer() {
    let row = [eine(dec!(1), dec!(1), dec!(1))];
    for (bereich, tenor) in [
        (
            Anwendungsbereich {
                am_verteilernetz: false,
                ..BEREICH
            },
            "Tz. 1.1",
        ),
        (
            Anwendungsbereich {
                bilanzieller_ausgleich_durch_vnb: true,
                ..BEREICH
            },
            "Tz. 1.1",
        ),
        (
            Anwendungsbereich {
                vermarktung_durch_uenb: true,
                ..BEREICH
            },
            "Tz. 1.2",
        ),
        (
            Anwendungsbereich {
                nur_bahnstromnetz: true,
                ..BEREICH
            },
            "Rn. 94",
        ),
    ] {
        assert!(reason(aufwendungsersatz(bereich, &row)).contains(tenor));
    }
    assert!(aufwendungsersatz(BEREICH, &row).is_ok());
}

/// The period is counted in Berlin days, not UTC ones.
#[test]
fn the_festlegung_covers_2027_to_2031_in_berlin_time() {
    for (beginn, gilt) in [
        ("2026-12-31T23:45+01:00", false),
        ("2027-01-01T00:00+01:00", true),
        ("2031-12-31T23:45+01:00", true),
        ("2032-01-01T00:00+01:00", false),
    ] {
        let row = viertelstunde(q(beginn), dec!(1), dec!(1), dec!(1));
        assert_eq!(aufwendungsersatz(BEREICH, &[row]).is_ok(), gilt, "{beginn}");
    }
}

#[test]
fn a_missing_price_is_refused_by_name_and_never_zero() {
    let full = eine(dec!(1), dec!(1), dec!(1));
    let no_intraday = Viertelstunde {
        intraday: None,
        ..full
    };
    let no_rebap = Viertelstunde {
        rebap_eur_mwh: None,
        ..full
    };
    assert!(reason(aufwendungsersatz(BEREICH, &[no_intraday])).contains("missing prices: ID-AEP"));
    assert!(reason(aufwendungsersatz(BEREICH, &[no_rebap])).contains("missing prices: reBAP"));
}

#[test]
fn empty_duplicate_and_negative_quarter_hours_are_refused() {
    let row = eine(dec!(1), dec!(1), dec!(1));
    assert!(reason(aufwendungsersatz(BEREICH, &[])).contains("no quarter hours"));
    assert!(reason(aufwendungsersatz(BEREICH, &[row, row])).contains("twice"));
    let mehrarbeit = eine(dec!(-1), dec!(1), dec!(1));
    assert!(reason(aufwendungsersatz(BEREICH, &[mehrarbeit])).contains("positive measure"));
}

// ── Rechtzeitigkeit ──────────────────────────────────────────────────────────

fn anpassung(von: &str, bis: &str, mwh: Decimal, zugaenge: &[&str]) -> Anpassung {
    Anpassung {
        tr_id: "TR-A".to_owned(),
        von: q(von),
        bis: q(bis),
        ausfallarbeit_kwh: mwh * dec!(1000),
        vom_vorgelagerten_nb_angefordert: false,
        vorab_informationen: zugaenge.iter().map(|z| ts(z)).collect(),
    }
}

fn q1() -> Quartal {
    Quartal::new(2027, 1).unwrap()
}

fn timely(anpassungen: &[Anpassung]) -> Decimal {
    quartalswerte(q1(), anpassungen).unwrap().rechtzeitig_mwh
}

#[test]
fn thirty_minutes_before_the_start_is_timely_and_a_second_less_is_not() {
    for (zugang, erwartet) in [
        ("2027-02-01T08:30:00Z", dec!(5)),
        ("2027-02-01T08:30:01Z", dec!(0)),
        ("2027-02-01T09:00:00Z", dec!(0)),
    ] {
        let a = anpassung("2027-02-01T09:00Z", "2027-02-01T10:00Z", dec!(5), &[zugang]);
        assert_eq!(timely(&[a]), erwartet, "{zugang}");
    }
    let silent = anpassung("2027-02-01T09:00Z", "2027-02-01T10:00Z", dec!(5), &[]);
    assert_eq!(timely(&[silent]), dec!(0));
}

/// Rn. 150: an early notice superseded by a late one does not make the measure
/// timely; one after the start does not count at all.
#[test]
fn the_last_notice_before_the_start_decides() {
    let superseded = anpassung(
        "2027-02-01T09:00Z",
        "2027-02-01T10:00Z",
        dec!(5),
        &["2027-02-01T06:00:00Z", "2027-02-01T08:50:00Z"],
    );
    assert_eq!(timely(&[superseded]), dec!(0));
    let changed_while_running = anpassung(
        "2027-02-01T09:00Z",
        "2027-02-01T10:00Z",
        dec!(5),
        &["2027-02-01T06:00:00Z", "2027-02-01T09:20:00Z"],
    );
    assert_eq!(timely(&[changed_while_running]), dec!(5));
}

/// Rn. 149: consecutive adjustments are one measure. The second, announced an
/// hour ahead, shares the first one's late start; after a gap it is its own.
#[test]
fn consecutive_adjustments_are_one_measure() {
    let late = anpassung("2027-02-01T09:00Z", "2027-02-01T10:00Z", dec!(5), &[]);
    let next = anpassung(
        "2027-02-01T10:00Z",
        "2027-02-01T11:00Z",
        dec!(3),
        &["2027-02-01T09:00:00Z"],
    );
    assert_eq!(timely(&[next.clone(), late.clone()]), dec!(0));
    let after_a_gap = Anpassung {
        von: q("2027-02-01T10:15Z"),
        ..next.clone()
    };
    assert_eq!(timely(&[late.clone(), after_a_gap]), dec!(3));
    let other_tr = Anpassung {
        tr_id: "TR-B".to_owned(),
        ..next
    };
    assert_eq!(timely(&[late, other_tr]), dec!(3));
}

/// A measure running into the quarter keeps its start in the previous one, and
/// only the quarter's own energy counts.
#[test]
fn a_measure_across_the_quarter_boundary_is_judged_at_its_start() {
    let december = anpassung("2026-12-31T22:00Z", "2026-12-31T23:00Z", dec!(7), &[]);
    let january = anpassung(
        "2026-12-31T23:00Z",
        "2027-01-01T01:00Z",
        dec!(2),
        &["2026-12-31T22:00:00Z"],
    );
    let werte = quartalswerte(q1(), &[december.clone(), january.clone()]).unwrap();
    assert_eq!(
        (werte.ausfallarbeit_mwh, werte.rechtzeitig_mwh),
        (dec!(2), dec!(0))
    );
    assert_eq!(timely(&[january]), dec!(2));
    let across = anpassung("2026-12-31T22:00Z", "2027-01-01T01:00Z", dec!(9), &[]);
    assert!(reason(quartalswerte(q1(), &[across])).contains("crosses a calendar quarter"));
}

#[test]
fn upstream_requests_do_not_count() {
    let own = anpassung(
        "2027-02-01T09:00Z",
        "2027-02-01T10:00Z",
        dec!(5),
        &["2027-02-01T08:00:00Z"],
    );
    let upstream = Anpassung {
        vom_vorgelagerten_nb_angefordert: true,
        von: q("2027-02-02T09:00Z"),
        bis: q("2027-02-02T10:00Z"),
        ..own.clone()
    };
    let werte = quartalswerte(q1(), &[own, upstream]).unwrap();
    assert_eq!(
        (werte.ausfallarbeit_mwh, werte.rechtzeitig_mwh),
        (dec!(5), dec!(5))
    );
}

#[test]
fn overlapping_reversed_and_negative_adjustments_are_refused() {
    let a = anpassung("2027-02-01T09:00Z", "2027-02-01T10:00Z", dec!(5), &[]);
    let overlap = Anpassung {
        von: q("2027-02-01T09:45Z"),
        bis: q("2027-02-01T10:45Z"),
        ..a.clone()
    };
    assert!(reason(quartalswerte(q1(), &[a.clone(), overlap])).contains("overlap"));
    let empty = Anpassung {
        bis: a.von,
        ..a.clone()
    };
    assert!(reason(quartalswerte(q1(), &[empty])).contains("ends before it starts"));
    let positive = Anpassung {
        ausfallarbeit_kwh: dec!(-1),
        ..a
    };
    assert!(reason(quartalswerte(q1(), &[positive])).contains("negative Ausfallarbeit"));
}

#[test]
fn ten_gwh_are_published_and_less_is_not() {
    let werte = |mwh| Quartalswerte {
        quartal: q1(),
        ausfallarbeit_mwh: mwh,
        rechtzeitig_mwh: dec!(0),
    };
    assert!(werte(dec!(10000)).veroeffentlichungspflichtig());
    assert!(!werte(dec!(9999.999)).veroeffentlichungspflichtig());
}

#[test]
fn figures_are_due_three_months_after_the_quarter() {
    for (nummer, frist) in [
        (1, time::macros::date!(2027 - 06 - 30)),
        (2, time::macros::date!(2027 - 09 - 30)),
        (3, time::macros::date!(2027 - 12 - 31)),
        (4, time::macros::date!(2028 - 03 - 31)),
    ] {
        let quartal = Quartal::new(2027, nummer).unwrap();
        assert_eq!(quartal.veroeffentlichung_bis(), frist);
    }
    assert!(Quartal::new(2027, 5).is_err());
    assert!(Quartal::new(2032, 1).is_err());
}

// ── Kostenanerkennung ────────────────────────────────────────────────────────

/// Four quarters of 1 000 MWh, of which `rechtzeitig` MWh each were timely.
fn jahr(jahr: i16, rechtzeitig: Decimal) -> Vec<Quartalswerte> {
    (1..=4)
        .map(|n| Quartalswerte {
            quartal: Quartal::new(jahr, n).unwrap(),
            ausfallarbeit_mwh: dec!(1000),
            rechtzeitig_mwh: rechtzeitig,
        })
        .collect()
}

/// 4 000 MWh, 1 200 late, 800 tolerated: 400 × 3,90 = 1 560 EUR.
#[test]
fn the_selbstbehalt_falls_on_the_volume_above_the_tolerance_only() {
    let k = kostenanerkennung(2028, &jahr(2028, dec!(700)), dec!(300000)).unwrap();
    assert_eq!(k.verspaetet_mwh, dec!(1200));
    assert_eq!(k.toleranz_mwh, dec!(800));
    assert_eq!(k.uebersteigend_mwh, dec!(400));
    assert_eq!(k.selbstbehalt_eur, dec!(1560));
    assert_eq!(k.anerkennungsfaehig_eur, dec!(298440));

    let at_the_threshold = kostenanerkennung(2028, &jahr(2028, dec!(800)), dec!(1)).unwrap();
    assert_eq!(at_the_threshold.selbstbehalt_eur, dec!(0));
}

/// The threshold is annual: one bad quarter is absorbed by three good ones.
#[test]
fn the_tolerance_is_annual_and_needs_every_quarter() {
    let mut quartale = jahr(2028, dec!(1000));
    quartale[0].rechtzeitig_mwh = dec!(200);
    let k = kostenanerkennung(2028, &quartale, dec!(0)).unwrap();
    assert_eq!((k.verspaetet_mwh, k.selbstbehalt_eur), (dec!(800), dec!(0)));

    quartale.pop();
    assert!(reason(kostenanerkennung(2028, &quartale, dec!(0))).contains("each quarter once"));
}

#[test]
fn there_is_no_selbstbehalt_in_2027() {
    let k = kostenanerkennung(2027, &jahr(2027, dec!(0)), dec!(100)).unwrap();
    assert_eq!(k.uebersteigend_mwh, dec!(3200));
    assert_eq!(k.selbstbehalt_eur, dec!(0));
    assert_eq!(k.anerkennungsfaehig_eur, dec!(100));
}
