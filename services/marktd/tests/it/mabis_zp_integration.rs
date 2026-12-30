//! Real-PostgreSQL guards for the MaBiS-Zählpunkt activations.
//!
//! MSCONS 13003 names its series by `SG6 LOC+172` alone, so the Zählpunkt read
//! here decides which Bilanzkreis a filing settles. The BIKO cannot tell a wrong
//! one from a right one; these tests pin the rules that keep one Zählpunkt on
//! one combination.
//!
//! PostgreSQL is self-managed via testcontainers; `just test-marktd-db`.

use mako_markt::error::MdmError;
use mako_markt::repository::MabisZpRecord;
use mako_service::cedar::{CedarEnforcer, CedarPrincipal};
use marktd::pg::PgMabisZpRepository;
use time::Date;
use time::macros::date;

const TENANT: &str = "9900357000004";
const OTHER_TENANT: &str = "9900987654321";
const EIC: &str = "11YAPG4CTRDNZ--P";
const BK: &str = "11XSUEDWESTSTRO8";
const OTHER_BK: &str = "11XSWISSGRIDBGX8";
const ZP: &str = "DE0004030099000000000000000012345";
const OTHER_ZP: &str = "DE0004030099000000000000000099999";

fn record(bilanzkreis: &str, zrt: &str, zp: &str, from: Date, to: Option<Date>) -> MabisZpRecord {
    MabisZpRecord {
        bilanzierungsgebiet: EIC.to_owned(),
        bilanzkreis: bilanzkreis.to_owned(),
        zeitreihentyp: zrt.to_owned(),
        mabis_zp_id: zp.to_owned(),
        aktiviert_ab: from,
        deaktiviert_ab: to,
        source: "manual".to_owned(),
        tenant: TENANT.to_owned(),
    }
}

#[test]
fn cedar_policy_registers_the_mabis_zp_scopes() {
    let enforcer = CedarEnforcer::from_policy_str(include_str!("../../policies/marktd.cedar"))
        .expect("policies/marktd.cedar parses");
    let principal = CedarPrincipal {
        sub: "user-1".to_owned(),
        tenant: TENANT.to_owned(),
        roles: vec!["NB".to_owned()],
    };

    for scope in ["read-mabis-zp", "write-mabis-zp"] {
        assert!(
            enforcer.check(&principal, scope, TENANT).is_ok(),
            "{scope} must be allowed same-tenant"
        );
        assert!(
            enforcer.check(&principal, scope, OTHER_TENANT).is_err(),
            "{scope} must be denied cross-tenant"
        );
    }
}

/// Two Bilanzkreise and two Zeitreihentypen in one Bilanzierungsgebiet each
/// hold their own Zählpunkt: a store keyed on the Bilanzierungsgebiet leaves
/// all but one of the series without the Zählpunkt it is filed under.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn each_combination_has_its_own_zaehlpunkt() {
    let (pool, _c) = crate::test_pool().await;
    let repo = PgMabisZpRepository::new(pool);
    let june = date!(2026 - 06 - 01);
    for (bk, zrt, zp) in [
        (BK, "LGS", ZP),
        (OTHER_BK, "LGS", OTHER_ZP),
        (BK, "EGS", "DE0004030099000000000000000055555"),
    ] {
        repo.upsert(&record(bk, zrt, zp, june, None))
            .await
            .expect("insert");
    }
    let all = repo.list(TENANT, Some(june)).await.expect("list");
    assert_eq!(all.len(), 3);
    assert!(repo.list(OTHER_TENANT, None).await.unwrap().is_empty());

    // The same activation again replaces its entry.
    let corrected = "DE0004030099000000000000000011111";
    repo.upsert(&record(BK, "LGS", corrected, june, None))
        .await
        .expect("correct");
    let all = repo.list(TENANT, None).await.expect("list");
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|r| r.mabis_zp_id == corrected));
    assert!(all.iter().all(|r| r.mabis_zp_id != ZP));
}

/// A Zählpunkt is read for the month it is active in, so a correction of an
/// earlier month still finds the one that month was filed under.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stichtag_answers_with_the_activation_in_force() {
    let (pool, _c) = crate::test_pool().await;
    let repo = PgMabisZpRepository::new(pool);
    let (june, august) = (date!(2026 - 06 - 01), date!(2026 - 08 - 01));
    repo.upsert(&record(BK, "LGS", ZP, june, Some(august)))
        .await
        .expect("insert");

    let on = async |day| repo.list(TENANT, Some(day)).await.expect("list").len();
    assert_eq!(on(date!(2026 - 05 - 31)).await, 0);
    assert_eq!(on(june).await, 1);
    assert_eq!(on(date!(2026 - 07 - 31)).await, 1);
    assert_eq!(on(august).await, 0, "deaktiviert_ab is exclusive");

    // Activated again, under the same Zählpunkt.
    repo.upsert(&record(BK, "LGS", ZP, date!(2026 - 10 - 01), None))
        .await
        .expect("a second activation");
    assert_eq!(on(june).await, 1);
    assert_eq!(on(date!(2026 - 10 - 01)).await, 1);
}

/// One Zählpunkt for two combinations settles one Bilanzkreis with the other's
/// energy; two for one combination leave the filing without an answer.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_zaehlpunkt_and_a_combination_answer_for_each_other() {
    let (pool, _c) = crate::test_pool().await;
    let repo = PgMabisZpRepository::new(pool);
    let june = date!(2026 - 06 - 01);
    repo.upsert(&record(BK, "LGS", ZP, june, None))
        .await
        .expect("insert");

    for (case, rec) in [
        ("other Bilanzkreis", record(OTHER_BK, "LGS", ZP, june, None)),
        ("other Zeitreihentyp", record(BK, "EGS", ZP, june, None)),
        (
            "overlapping window",
            record(BK, "LGS", OTHER_ZP, date!(2026 - 07 - 01), None),
        ),
    ] {
        let err = repo.upsert(&rec).await.expect_err(case);
        assert!(
            matches!(err, MdmError::Unprocessable { .. }),
            "{case}: {err}"
        );
    }
}

/// An EIC in place of the Zählpunkt, an unknown Zeitreihentyp and a date that
/// is not the first of a month are refused by the table itself.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_malformed_entry_is_refused_by_the_schema() {
    let (pool, _c) = crate::test_pool().await;
    let repo = PgMabisZpRepository::new(pool);
    let june = date!(2026 - 06 - 01);
    for (case, rec) in [
        ("the EIC", record(BK, "LGS", EIC, june, None)),
        ("blank", record(BK, "LGS", "   ", june, None)),
        ("combined type", record(BK, "SLS_TLS", ZP, june, None)),
        (
            "mid-month",
            record(BK, "LGS", ZP, date!(2026 - 06 - 15), None),
        ),
        ("empty window", record(BK, "LGS", ZP, june, Some(june))),
    ] {
        assert!(repo.upsert(&rec).await.is_err(), "{case}");
    }
}

/// The list `netzbilanzd` forms its BK-SZR from: Strom only, every Bilanzierung
/// that touches the month, and no MaLo split across pages.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_bilanzierungen_of_a_month_are_listed_with_their_changes() {
    let (pool, _c) = crate::test_pool().await;
    let (strom, gas) = ("51238696012", "51238696020");
    for (malo, sparte) in [(strom, "STROM"), (gas, "GAS")] {
        sqlx::query(
            "INSERT INTO malo (malo_id, sparte, bilanzierungsgebiet, data)
             VALUES ($1, $2, $3, '{}'::jsonb)",
        )
        .bind(malo)
        .bind(sparte)
        .bind(EIC)
        .execute(&pool)
        .await
        .expect("malo");
    }
    let change = time::macros::datetime!(2026-06-14 22:00 UTC);
    let von = time::macros::datetime!(2026-05-31 22:00 UTC);
    let bis = time::macros::datetime!(2026-06-30 22:00 UTC);
    for (malo, beginn, ende, bk) in [
        (strom, von, Some(change), BK),
        (strom, change, None, OTHER_BK),
        (strom, bis, None, BK),
        (gas, von, None, BK),
    ] {
        sqlx::query(
            r#"INSERT INTO bilanzierungen
                 (tenant, malo_id, bilanzierungsbeginn, bilanzierungsende, bilanzkreis,
                  aggregationszustaendigkeit, data)
             VALUES ($1, $2, $3, $4, $5, 'VERTEILNETZBETREIBER',
                     '{"zeitreihentyp": "LGS",
                       "lastprofil": [{"bezeichnung": "H25"}],
                       "jahresverbrauchsprognose": {"wert": 3500, "einheit": "KWH"},
                       "temperaturArbeit": {"wert": "3.123", "einheit": "KWHK"}}'::jsonb)"#,
        )
        .bind(TENANT)
        .bind(malo)
        .bind(beginn)
        .bind(ende)
        .bind(bk)
        .execute(&pool)
        .await
        .expect("bilanzierung");
    }
    sqlx::query(
        "INSERT INTO malo_grid (malo_id, tenant, nb_mp_id, sparte)
         VALUES ($1, $2, '9900000000001', 'STROM')",
    )
    .bind(strom)
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("grid");
    let repo = marktd::pg::PgBilanzierungRepository::new(pool);
    let rows = repo
        .zuordnungen(TENANT, von, bis, None, 1)
        .await
        .expect("list");
    let seen: Vec<_> = rows
        .iter()
        .map(|r| (r.malo_id.as_str(), r.bilanzkreis.as_deref()))
        .collect();
    assert_eq!(seen, [(strom, Some(BK)), (strom, Some(OTHER_BK))]);
    assert_eq!(rows[0].zeitreihentyp.as_deref(), Some("LGS"));
    assert_eq!(rows[0].bilanzierungsgebiet.as_deref(), Some(EIC));
    // What netzbilanzd balances a profile Marktlokation on, and whose it is.
    assert_eq!(rows[0].nb_mp_id.as_deref(), Some("9900000000001"));
    assert_eq!(rows[0].profile, ["H25"]);
    let menge = |m: &Option<mako_markt::repository::Bezugsmenge>| {
        m.as_ref().map(|m| (m.wert.to_string(), m.einheit.clone()))
    };
    assert_eq!(
        menge(&rows[0].jahresverbrauchsprognose),
        Some(("3500".to_owned(), "KWH".to_owned()))
    );
    assert_eq!(
        menge(&rows[0].temperatur_arbeit),
        Some(("3.123".to_owned(), "KWHK".to_owned()))
    );
    assert!(
        repo.zuordnungen(TENANT, von, bis, Some(strom), 1)
            .await
            .unwrap()
            .is_empty()
    );
}
