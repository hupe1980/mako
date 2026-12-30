//! The register of Netzanschlussbegehren against real PostgreSQL: which
//! answers a Begehren opens, what closes them, and that a lapse is announced
//! once.

use marktd::netzanschluss::{
    Anlagenart, Begehren, BegehrenAntwort, Blick, Ereignis, EreignisArt, NeuesBegehren,
    PflichtStand, Zustand, ankuendigen, antwort, ereignis, erfassen, lesen, liste,
};
use rust_decimal::Decimal;
use sqlx::PgPool;
use time::{Date, macros::date};
use uuid::Uuid;

const TENANT: &str = "stadtwerke-musterstadt";

fn blick(heute: Date) -> Blick {
    Blick {
        heute,
        vorwarnung: 14,
    }
}

fn solar(referenz: &str, kw: i64, eingang_am: Date) -> NeuesBegehren {
    NeuesBegehren {
        nb_mp_id: "9900357000004".parse().unwrap(),
        referenz: referenz.into(),
        eingang_am,
        anlagenart: Anlagenart::Solar,
        leistung_gesamt_kw: Decimal::from(kw),
        bestehender_anschluss: true,
        kapazitaet_ausreichend: None,
    }
}

async fn stand(pool: &PgPool, id: Uuid, heute: Date) -> Begehren {
    lesen(pool, TENANT, id, blick(heute)).await.expect("read")
}

fn pflicht<'a>(b: &'a Begehren, art: &str, lfd_nr: i32) -> Option<&'a PflichtStand> {
    b.pflichten
        .iter()
        .find(|p| p.pflicht == art && p.lfd_nr == lfd_nr)
}

async fn sende(
    pool: &PgPool,
    id: Uuid,
    art: &str,
    am: Date,
    nummern: &[u8],
) -> Result<(), mako_service::ApiError> {
    let a = BegehrenAntwort {
        pflicht: art.into(),
        uebermittelt_am: am,
        dokument: "dms:4711".into(),
        nummern: nummern.to_vec(),
    };
    antwort(pool, TENANT, id, &a, am).await
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_statusinformation_recurs_until_the_result_is_sent() {
    let (pool, _pg) = super::test_pool().await;
    let eingang = date!(2027 - 01 - 04);
    let id = erfassen(&pool, TENANT, &solar("P-1", 250, eingang), eingang)
        .await
        .unwrap();

    let b = stand(&pool, id, eingang).await;
    assert_eq!(b.klasse, "anlage");
    let erste = pflicht(&b, "statusinformation", 1).unwrap();
    assert_eq!(erste.faellig_am, Some(date!(2027 - 03 - 04)));
    assert_eq!(erste.zustand, Zustand::Offen);
    assert_eq!(
        pflicht(&b, "ergebnis", 1).unwrap().faelligkeit,
        "wartet_auf_informationen"
    );

    let e = Ereignis {
        art: EreignisArt::InformationenVollstaendig,
        am: date!(2027 - 02 - 01),
    };
    ereignis(&pool, TENANT, id, &e, e.am).await.unwrap();
    sende(&pool, id, "statusinformation", date!(2027 - 03 - 01), &[])
        .await
        .unwrap();
    let b = stand(&pool, id, date!(2027 - 03 - 01)).await;
    assert_eq!(
        pflicht(&b, "ergebnis", 1).unwrap().faellig_am,
        Some(date!(2027 - 03 - 29))
    );
    assert_eq!(
        pflicht(&b, "statusinformation", 2).unwrap().faellig_am,
        Some(date!(2027 - 06 - 01))
    );

    // A result without its Kostenvoranschlag leaves the duty open.
    let am = date!(2027 - 03 - 29);
    assert!(
        sende(&pool, id, "ergebnis", am, &[1, 2, 3, 5, 6])
            .await
            .is_err()
    );
    let b = stand(&pool, id, am).await;
    assert_eq!(pflicht(&b, "ergebnis", 1).unwrap().uebermittelt_am, None);

    sende(&pool, id, "ergebnis", am, &[1, 2, 3, 4, 5, 6])
        .await
        .unwrap();
    let b = stand(&pool, id, am).await;
    assert_eq!(
        pflicht(&b, "ergebnis", 1).unwrap().zustand,
        Zustand::Erfuellt
    );
    assert_eq!(
        pflicht(&b, "statusinformation", 2).unwrap().uebermittelt_am,
        Some(am)
    );
    assert!(pflicht(&b, "statusinformation", 3).is_none());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lapse_is_announced_once_with_what_it_allows() {
    let (pool, _pg) = super::test_pool().await;
    let eingang = date!(2026 - 12 - 01);
    let id = erfassen(&pool, TENANT, &solar("P-2", 10, eingang), eingang)
        .await
        .unwrap();
    let zurueck = erfassen(&pool, TENANT, &solar("P-3", 10, eingang), eingang)
        .await
        .unwrap();
    let e = Ereignis {
        art: EreignisArt::Zurueckgezogen,
        am: eingang,
    };
    ereignis(&pool, TENANT, zurueck, &e, eingang).await.unwrap();

    // Due 01.01.2027; the withdrawn one is never announced.
    for (heute, erwartet) in [
        (date!(2026 - 12 - 17), 0),
        (date!(2026 - 12 - 18), 1),
        (date!(2027 - 01 - 01), 0),
        (date!(2027 - 01 - 02), 1),
        (date!(2027 - 01 - 03), 0),
    ] {
        let n = ankuendigen(&pool, TENANT, blick(heute)).await.unwrap();
        assert_eq!(n, erwartet, "{heute}");
    }
    let events: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT envelope->'data' FROM event_outbox \
         WHERE envelope->>'type' = 'de.mako.markt.netzanschluss.frist.faellig' \
         ORDER BY envelope->'data'->>'zustand'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["zustand"], "faellig_bald");
    assert_eq!(events[0]["folgen"], serde_json::json!([]));
    assert_eq!(events[1]["zustand"], "versaeumt");
    assert_eq!(
        events[1]["folgen"],
        serde_json::json!([
            "anschluss_ohne_anwesenheit_des_nb",
            "anschluss_am_bestehenden_verknuepfungspunkt"
        ])
    );

    // Late is late: sending it afterwards keeps the lapse visible.
    sende(&pool, id, "ergebnis", date!(2027 - 01 - 05), &[1, 3, 4, 5])
        .await
        .unwrap();
    let b = stand(&pool, id, date!(2027 - 01 - 05)).await;
    let p = pflicht(&b, "ergebnis", 1).unwrap();
    assert_eq!(p.zustand, Zustand::VerspaetetErfuellt);
    assert_eq!(p.folgen.len(), 2);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_redelivered_begehren_is_refused_and_another_tenant_sees_nothing() {
    let (pool, _pg) = super::test_pool().await;
    let heute = date!(2027 - 01 - 10);
    let id = erfassen(
        &pool,
        TENANT,
        &solar("P-1", 10, date!(2027 - 01 - 04)),
        heute,
    )
    .await
    .unwrap();
    assert!(
        erfassen(
            &pool,
            TENANT,
            &solar("P-1", 10, date!(2027 - 01 - 09)),
            heute
        )
        .await
        .is_err()
    );
    assert!(
        erfassen(
            &pool,
            TENANT,
            &solar("P-9", 10, date!(2027 - 01 - 11)),
            heute
        )
        .await
        .is_err(),
        "an Eingang in the future"
    );
    assert!(lesen(&pool, "other", id, blick(heute)).await.is_err());
    let e = Ereignis {
        art: EreignisArt::Zurueckgezogen,
        am: heute,
    };
    assert!(ereignis(&pool, "other", id, &e, heute).await.is_err());

    let l = liste(&pool, TENANT, true, 0, blick(heute)).await.unwrap();
    assert_eq!((l.gesamt, l.begehren.len()), (1, 1));
    ereignis(&pool, TENANT, id, &e, heute).await.unwrap();
    let l = liste(&pool, TENANT, true, 0, blick(heute)).await.unwrap();
    assert_eq!(l.gesamt, 0, "nothing is owed on a withdrawn Begehren");
    let l = liste(&pool, TENANT, false, 0, blick(heute)).await.unwrap();
    assert_eq!(l.gesamt, 1);
}

/// Missing documents open a Nachforderung; complete ones end it unsent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn complete_documents_end_the_nachforderung() {
    let (pool, _pg) = super::test_pool().await;
    let eingang = date!(2027 - 01 - 04);
    let id = erfassen(&pool, TENANT, &solar("P-1", 250, eingang), eingang)
        .await
        .unwrap();
    for (art, am, offen) in [
        (EreignisArt::UnterlagenFehlen, date!(2027 - 01 - 08), true),
        (
            EreignisArt::InformationenVollstaendig,
            date!(2027 - 01 - 20),
            false,
        ),
    ] {
        ereignis(&pool, TENANT, id, &Ereignis { art, am }, am)
            .await
            .unwrap();
        let b = stand(&pool, id, am).await;
        assert_eq!(pflicht(&b, "nachforderung", 1).is_some(), offen, "{art:?}");
    }
}
