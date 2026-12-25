//! Real-PostgreSQL guards for `GET /api/v1/malos/{id}/lokationsbuendel`'s
//! read: the bündel is every object the Lokationszuordnung graph joins to the
//! Marktlokation on the Stichtag — in either edge direction, half-open
//! `[valid_from, valid_to)` — each with the Objektcode its own row holds, and
//! the NB's Angaben row covering that day. The Geschäftsdatenanfrage answer
//! is built from it, so an object a wrong window leaves out is one the answer
//! silently omits, and one a closed edge lets in is one it falsely states.
//!
//! ```bash
//! cargo test -p marktd --test it -- lokationsbuendel_integration --include-ignored
//! ```

use mako_markt::domain::{Lokationstyp, MaloId, MeloId, Sparte};
use mako_markt::error::MdmError;
use mako_markt::lokationsbuendel::{
    BuendelAngaben, NnaPosition, ObisAngabe, Profilverfahren, RegisterAngabe, Wertegranularitaet,
};
use marktd::pg::{PgLokationsbuendelRepository, PgMaloRepository, PgMeloRepository};
use rubo4e::current::{Energierichtung, ZaehlertypSpezifikation};
use sqlx::PgPool;
use time::macros::date;

const TENANT: &str = "9900357000004";
const OTHER_TENANT: &str = "9900000000003";
const MALO: &str = "51238696012";
const MELO: &str = "DE0000000000000000000000000000043";
const NELO: &str = "E1234567890";
const TR: &str = "D1234567890";
/// Verbrauch mit einer Messlokation (Standard) and its object codes
/// (Codeliste der Lokationsbündelstrukturen 1.0, Kap. 4.2).
const STRUKTUR: &str = "9992000000026";
const MALO_CODE: &str = "9992000001016";
const MELO_CODE: &str = "9992000001032";
const NELO_CODE: &str = "9992000001256";

async fn edge(
    pool: &PgPool,
    tenant: &str,
    (von, von_typ): (&str, &str),
    (nach, nach_typ): (&str, &str),
    valid: (Option<time::Date>, Option<time::Date>),
    code: Option<&str>,
) {
    sqlx::query(
        r"INSERT INTO lokationszuordnungen
              (tenant, von_id, von_typ, nach_id, nach_typ, valid_from, valid_to, lokationsbuendelcode)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(tenant)
    .bind(von)
    .bind(von_typ)
    .bind(nach)
    .bind(nach_typ)
    .bind(valid.0)
    .bind(valid.1)
    .bind(code)
    .execute(pool)
    .await
    .expect("seed edge");
}

/// A verbrauchende Marktlokation, its Messlokation behind a NeLo, and a TR
/// whose edge closes on the Stichtag.
async fn seed(pool: &PgPool) {
    let malo: rubo4e::current::Marktlokation = serde_json::from_value(serde_json::json!({
        "_typ": "MARKTLOKATION", "marktlokationsId": MALO,
        "energierichtung": "AUSSP", "lokationsbuendelObjektcode": MALO_CODE,
    }))
    .expect("valid BO4E Marktlokation");
    let malo_id: MaloId = MALO.parse().expect("valid MaLo-ID");
    PgMaloRepository::new(pool.clone())
        .upsert(&malo_id, Sparte::Strom, &malo, vec![], None, "v202607.0.0")
        .await
        .expect("seed malo");
    let melo: rubo4e::current::Messlokation = serde_json::from_value(serde_json::json!({
        "_typ": "MESSLOKATION", "messlokationsId": MELO,
        "lokationsbuendelObjektcode": MELO_CODE,
    }))
    .expect("valid BO4E Messlokation");
    let melo_id: MeloId = MELO.parse().expect("valid MeLo-ID");
    // No parent here: the edges below carry the dates the test is about.
    PgMeloRepository::new(pool.clone(), TENANT)
        .upsert(&melo_id, None, &melo, None, "v202607.0.0")
        .await
        .expect("seed melo");
    sqlx::query(
        r"INSERT INTO nelo (nelo_id, tenant, sparte, nb_mp_id, data)
          VALUES ($1, $2, 'STROM', $2, $3)",
    )
    .bind(NELO)
    .bind(TENANT)
    .bind(serde_json::json!({ "lokationsbuendelObjektcode": NELO_CODE }))
    .execute(pool)
    .await
    .expect("seed nelo");
    sqlx::query(
        r#"INSERT INTO zaehler (zaehler_id, tenant, melo_id, zaehler_typ, data)
           VALUES ('Z-1', $1, $2, 'MODERNE_MESSEINRICHTUNG',
                   '{"_typ":"ZAEHLER","zaehlertypSpezifikation":"MME_STANDARD"}')"#,
    )
    .bind(TENANT)
    .bind(MELO)
    .execute(pool)
    .await
    .expect("seed zaehler");

    // The MeLo PUT writes MELO → MALO, the graph API NELO → MELO: one bündel.
    edge(
        pool,
        TENANT,
        (MELO, "MELO"),
        (MALO, "MALO"),
        (Some(date!(2026 - 01 - 01)), None),
        Some(STRUKTUR),
    )
    .await;
    edge(
        pool,
        TENANT,
        (NELO, "NELO"),
        (MELO, "MELO"),
        (Some(date!(2026 - 12 - 01)), None),
        None,
    )
    .await;
    // Closes on the Stichtag: `valid_to` is the first day it no longer holds.
    edge(
        pool,
        TENANT,
        (TR, "TR"),
        (MALO, "MALO"),
        (None, Some(date!(2026 - 12 - 01))),
        None,
    )
    .await;
    // Another tenant's graph over the same Marktlokation.
    edge(
        pool,
        OTHER_TENANT,
        ("DE0000000000000000000000000000099", "MELO"),
        (MALO, "MALO"),
        (None, None),
        Some("9992000000034"),
    )
    .await;
}

fn angaben(valid_from: time::Date) -> BuendelAngaben {
    BuendelAngaben {
        valid_from,
        valid_to: None,
        uenb_mp_id: Some("9911845000009".to_owned()),
        technische_einrichtungen: Some(false),
        standardlastprofil: Some("H25".to_owned()),
        profilverfahren: Some(Profilverfahren::Synthetisch),
        nna_positionen: vec![NnaPosition {
            artikel_id: "1-02-0-001".to_owned(),
            zu_abschlag_prozent: rust_decimal::Decimal::ZERO,
        }],
        obis: vec![ObisAngabe {
            obis_kennzahl: "1-1:1.8.0".to_owned(),
            verwendungszweck_nb: Some("V01".to_owned()),
            verwendungszweck_lf: Some("V02".to_owned()),
            verwendungszweck_uenb: Some("V15".to_owned()),
            wertegranularitaet: None,
        }],
        register: vec![RegisterAngabe {
            zaehler_id: "Z-1".to_owned(),
            obis_kennzahl: "1-1:1.8.0".to_owned(),
            wertegranularitaet: Wertegranularitaet::Jaehrlich,
        }],
    }
}

/// The bündel of a Stichtag holds every object the graph joins on that day,
/// whichever way its edge points, with each object's own Objektcode.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_buendel_is_the_graph_of_the_stichtag() {
    let (pool, _pg) = crate::test_pool().await;
    seed(&pool).await;
    let repo = PgLokationsbuendelRepository::new(pool.clone());

    let b = repo
        .find_at(TENANT, MALO, date!(2026 - 12 - 01))
        .await
        .expect("read")
        .expect("the Marktlokation is held");
    assert_eq!(b.energierichtung, Some(Energierichtung::Aussp));
    assert_eq!(b.lokationsbuendelcodes, vec![STRUKTUR.to_owned()]);
    let objekte: Vec<_> = b
        .objekte
        .iter()
        .map(|o| (o.typ, o.id.as_str(), o.objektcode.as_deref()))
        .collect();
    assert_eq!(
        objekte,
        vec![
            (Lokationstyp::Malo, MALO, Some(MALO_CODE)),
            (Lokationstyp::Melo, MELO, Some(MELO_CODE)),
            (Lokationstyp::Nelo, NELO, Some(NELO_CODE)),
        ],
        "the TR's edge closed on the Stichtag; the other tenant's MeLo is not this bündel"
    );
    assert_eq!(b.zuordnungen.len(), 2);
    assert_eq!(b.zaehler.len(), 1);
    assert_eq!(
        b.zaehler[0].zaehlertyp_spezifikation,
        Some(ZaehlertypSpezifikation::MmeStandard)
    );
    assert!(b.angaben.is_none(), "no Angaben row is stored yet");

    // The day before: the NeLo's edge has not opened, the TR's still holds.
    let vortag = repo
        .find_at(TENANT, MALO, date!(2026 - 11 - 30))
        .await
        .expect("read")
        .expect("held");
    let ids: Vec<_> = vortag.objekte.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, vec![MALO, MELO, TR]);

    assert!(
        repo.find_at(TENANT, "41373559241", date!(2026 - 12 - 01))
            .await
            .expect("read")
            .is_none(),
        "an unknown Marktlokation is no bündel"
    );
}

/// The Angaben row covering the Stichtag is the one read; a second row
/// overlapping it is refused, so a Stichtag never has two.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_angaben_of_the_stichtag_are_one_row() {
    let (pool, _pg) = crate::test_pool().await;
    seed(&pool).await;
    let repo = PgLokationsbuendelRepository::new(pool.clone());
    let row = angaben(date!(2026 - 01 - 01));
    repo.upsert_angaben(TENANT, MALO, &row)
        .await
        .expect("angaben stored");

    let b = repo
        .find_at(TENANT, MALO, date!(2026 - 12 - 01))
        .await
        .expect("read")
        .expect("held");
    assert_eq!(b.angaben.as_ref(), Some(&row));
    let before = repo
        .find_at(TENANT, MALO, date!(2025 - 12 - 31))
        .await
        .expect("read")
        .expect("held");
    assert!(
        before.angaben.is_none(),
        "no row covers a day before valid_from"
    );
    let other = repo
        .find_at(OTHER_TENANT, MALO, date!(2026 - 12 - 01))
        .await
        .expect("read")
        .expect("held");
    assert!(
        other.angaben.is_none(),
        "another tenant's Angaben are not this one's"
    );

    let overlapping = repo
        .upsert_angaben(TENANT, MALO, &angaben(date!(2026 - 06 - 01)))
        .await;
    assert!(
        matches!(overlapping, Err(MdmError::Unprocessable { .. })),
        "got {overlapping:?}"
    );

    let mut falsch = angaben(date!(2027 - 01 - 01));
    falsch.uenb_mp_id = Some("ÜNB".to_owned());
    assert!(matches!(
        repo.upsert_angaben(TENANT, MALO, &falsch).await,
        Err(MdmError::Unprocessable { .. })
    ));
}

/// A received Änderung der Lokationsbündelstruktur (UTILMD 55173) over two
/// Zeiträume moves the bündel onto „Erzeugung mit einer Messlokation" from
/// 01.01.2027 and back onto „Verbrauch mit einer Messlokation (Standard)" from
/// 01.07.2027 (Codeliste der Lokationsbündelstrukturen 1.0, Kap. 4.2 and
/// 4.3): each day's read carries its own structure, the day before the first
/// still the old one, and another tenant's graph over the same Marktlokation
/// is untouched. The undated Objektcodes are the last Zeitraum's.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn each_zeitraum_applies_from_its_own_begin() {
    use mako_markt::lokationsbuendel::{BuendelAenderung, BuendelObjekt, BuendelZeitraum};
    let (pool, _pg) = crate::test_pool().await;
    seed(&pool).await;
    let repo = PgLokationsbuendelRepository::new(pool.clone());
    let zeitraum = |ab, struktur: &str, codes: [&str; 2]| BuendelZeitraum {
        ab,
        struktur: Some(struktur.to_owned()),
        objekte: [
            (Lokationstyp::Malo, MALO, codes[0]),
            (Lokationstyp::Melo, MELO, codes[1]),
            (Lokationstyp::Nelo, NELO, NELO_CODE),
        ]
        .into_iter()
        .map(|(typ, id, code)| BuendelObjekt {
            typ,
            id: id.to_owned(),
            objektcode: Some(code.to_owned()),
        })
        .collect(),
    };
    let januar = date!(2027 - 01 - 01);
    let juli = date!(2027 - 07 - 01);
    // Out of order on purpose: the apply orders the Zeiträume by their begin.
    let aenderung = BuendelAenderung {
        zeitraeume: vec![
            zeitraum(juli, "9992000000026", ["9992000001016", "9992000001032"]),
            zeitraum(januar, "9992000000034", ["9992000001066", "9992000001214"]),
        ],
    };
    let mut tx = pool.begin().await.expect("begin");
    let held = PgLokationsbuendelRepository::apply_aenderung_tx(&mut tx, TENANT, &aenderung)
        .await
        .expect("apply");
    tx.commit().await.expect("commit");
    assert!(held);

    for (tag, struktur) in [
        (date!(2026 - 12 - 31), STRUKTUR),
        (januar, "9992000000034"),
        (date!(2027 - 06 - 30), "9992000000034"),
        (juli, "9992000000026"),
    ] {
        let gelesen = repo
            .find_at(TENANT, MALO, tag)
            .await
            .expect("read")
            .expect("held");
        assert_eq!(
            gelesen.lokationsbuendelcodes,
            vec![struktur.to_owned()],
            "{tag}"
        );
    }
    let nachher = repo
        .find_at(TENANT, MALO, juli)
        .await
        .expect("read")
        .expect("held");
    let codes: Vec<_> = nachher
        .objekte
        .iter()
        .map(|o| (o.id.as_str(), o.objektcode.as_deref()))
        .collect();
    for (id, code) in [
        (MALO, "9992000001016"),
        (MELO, "9992000001032"),
        (NELO, NELO_CODE),
    ] {
        assert!(codes.contains(&(id, Some(code))), "{id}: {codes:?}");
    }
    let other: Option<String> = sqlx::query_scalar(
        "SELECT lokationsbuendelcode FROM lokationszuordnungen WHERE tenant = $1",
    )
    .bind(OTHER_TENANT)
    .fetch_one(&pool)
    .await
    .expect("other tenant's edge");
    assert_eq!(
        other.as_deref(),
        Some("9992000000034"),
        "seeded so, untouched"
    );

    // Applying it again changes nothing: the edges already carry the code.
    let edges = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM lokationszuordnungen WHERE tenant = $1")
            .bind(TENANT)
            .fetch_one(&pool)
            .await
            .expect("count")
    };
    let before = edges().await;
    let mut tx = pool.begin().await.expect("begin");
    PgLokationsbuendelRepository::apply_aenderung_tx(&mut tx, TENANT, &aenderung)
        .await
        .expect("reapply");
    tx.commit().await.expect("commit");
    assert_eq!(edges().await, before);
}

/// The sender of a received Stammdatenänderung must hold the PID's sending
/// role for the object on the Änderungsdatum, as marktd records it: the NB in
/// a contract valid that day or the grid record, the LF in a running
/// Zuordnung, the MSB in the Messlokation's dated Zuordnung. A Messlokation
/// reaches its Marktlokation over the graph, a Netzlokation also names its
/// own NB; another party, another day or another tenant holds nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_sender_holds_its_role_where_marktd_records_it() {
    use marktd::pg::zustaendigkeit::ist_zustaendig_tx;
    const NB: &str = "9900555000005";
    const NB_GRID: &str = "9900666000006";
    const LF: &str = "9900888000008";
    const MSB: &str = "9900999000009";
    const FREMD: &str = "9900777000007";
    let (pool, _pg) = crate::test_pool().await;
    seed(&pool).await;
    for (stmt, binds) in [
        (
            r"INSERT INTO nb_contracts (contract_id, malo_id, nb_mp_id, sparte, netzebene,
                  bilanzierungsmethode, billing_schedule, netznutzer_mp_id, valid_from, valid_to,
                  tenant)
              VALUES ('NNV-1', $1, $2, 'STROM', 'NSP', 'SLP', 'MONTHLY', $3,
                      '2026-01-01', '2027-01-01', $4)",
            vec![MALO, NB, LF, TENANT],
        ),
        (
            "INSERT INTO malo_grid (malo_id, tenant, nb_mp_id, sparte) VALUES ($1, $2, $3, 'STROM')",
            vec![MALO, TENANT, NB_GRID],
        ),
        (
            r"INSERT INTO melo_msb_zuordnungen (tenant, melo_id, msb_mp_id, valid_from)
              VALUES ($1, $2, $3, '2026-07-01')",
            vec![TENANT, MELO, MSB],
        ),
    ] {
        binds
            .iter()
            .fold(sqlx::query(stmt), |q, b| q.bind(*b))
            .execute(&pool)
            .await
            .expect("seed");
    }
    let mut conn = pool.acquire().await.expect("connection");
    for (tenant, objekt, id, rolle, sender, day, expected) in [
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "NB",
            NB,
            date!(2026 - 06 - 01),
            true,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "NB",
            NB,
            date!(2027 - 01 - 01),
            false,
        ),
        (
            TENANT,
            "LOKATIONSBUENDEL",
            MALO,
            "NB",
            NB_GRID,
            date!(2027 - 06 - 01),
            true,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "NB",
            FREMD,
            date!(2026 - 06 - 01),
            false,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "LF",
            LF,
            date!(2026 - 06 - 01),
            true,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "LF",
            NB,
            date!(2026 - 06 - 01),
            false,
        ),
        (
            TENANT,
            "MESSLOKATION",
            MELO,
            "MSB",
            MSB,
            date!(2026 - 07 - 01),
            true,
        ),
        (
            TENANT,
            "MESSLOKATION",
            MELO,
            "MSB",
            MSB,
            date!(2026 - 06 - 30),
            false,
        ),
        (
            TENANT,
            "MESSLOKATION",
            MELO,
            "NB",
            NB,
            date!(2026 - 06 - 01),
            true,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "MSB",
            MSB,
            date!(2026 - 07 - 01),
            true,
        ),
        (
            TENANT,
            "NETZLOKATION",
            NELO,
            "NB",
            TENANT,
            date!(2026 - 06 - 01),
            true,
        ),
        (
            TENANT,
            "NETZLOKATION",
            NELO,
            "NB",
            FREMD,
            date!(2026 - 06 - 01),
            false,
        ),
        (
            TENANT,
            "MARKTLOKATION",
            MALO,
            "ÜNB",
            NB,
            date!(2026 - 06 - 01),
            false,
        ),
        (
            OTHER_TENANT,
            "MARKTLOKATION",
            MALO,
            "NB",
            NB,
            date!(2026 - 06 - 01),
            false,
        ),
    ] {
        assert_eq!(
            ist_zustaendig_tx(&mut conn, tenant, objekt, id, rolle, sender, day)
                .await
                .expect("query"),
            expected,
            "{tenant} {objekt} {id} {rolle} {sender} {day}"
        );
    }
}
