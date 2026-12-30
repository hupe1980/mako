//! Real-PostgreSQL guards for the MaLo ↔ MeLo single-write-path invariant and
//! the `lokationsbuendelcode` / `lokationsbuendel_objektcode` typed columns.
//!
//! The MeLo PUT is the only writer of the `melo.malo_id` FK; the repository
//! maintains the corresponding `melo → malo` edge in the temporal
//! `lokationszuordnungen` graph in the same transaction, so FK and graph can
//! never contradict.
//!
//! ```bash
//! PostgreSQL is self-managed via testcontainers (only a Docker daemon is
//! required):
//!
//! just test-marktd-db
//! ```

use mako_markt::domain::Lokationstyp;
use mako_markt::{
    domain::{MaloId, MeloId, Sparte},
    repository::{
        MeloStammdatenPatch, NeLoRecord, NeloStammdatenPatch, TrancheRecord, TrancheStammdatenPatch,
    },
};
use marktd::pg::{
    PgLokationszuordnungRepository, PgMaloRepository, PgMeloRepository, PgNeLoRepository,
    PgTrancheRepository,
};
use sqlx::PgPool;

const TENANT: &str = "9900357000004";
const MALO_A: &str = "51238696012";
const MALO_B: &str = "10001234558";
const MELO: &str = "DE0001234567890123456789012345678";

fn malo_id(s: &str) -> MaloId {
    s.parse().expect("valid MaLo-ID")
}

/// Build a typed `Messlokation` from a partial BO4E payload.
fn bo4e_melo(mut body: serde_json::Value) -> rubo4e::current::Messlokation {
    body["_typ"] = serde_json::json!("MESSLOKATION");
    serde_json::from_value(body).expect("valid BO4E Messlokation")
}

/// Build a typed `Marktlokation` from a partial BO4E payload.
fn bo4e_malo(mut body: serde_json::Value) -> rubo4e::current::Marktlokation {
    body["_typ"] = serde_json::json!("MARKTLOKATION");
    serde_json::from_value(body).expect("valid BO4E Marktlokation")
}

fn melo_id(s: &str) -> MeloId {
    s.parse().expect("valid MeLo-ID")
}

/// Seed the two parent MaLos the FK references.
async fn seed_malos(pool: &PgPool) {
    let repo = PgMaloRepository::new(pool.clone());
    for id in [MALO_A, MALO_B] {
        repo.upsert(
            &malo_id(id),
            Sparte::Strom,
            &bo4e_malo(serde_json::json!({ "marktlokationsId": id })),
            vec![],
            None,
            "v202607.0.0",
        )
        .await
        .expect("seed malo");
    }
}

/// Open (valid_to IS NULL) melo→malo edges from the MeLo, as (nach_id, valid_from).
async fn open_parent_edges(
    lz: &PgLokationszuordnungRepository,
) -> Vec<(String, Option<time::Date>)> {
    lz.list_edges_from(TENANT, MELO, None)
        .await
        .expect("list edges")
        .into_iter()
        .filter(|e| {
            e.nach_typ == Lokationstyp::Malo
                && e.von_typ == Lokationstyp::Melo
                && e.valid_to.is_none()
        })
        .map(|e| (e.nach_id, e.valid_from))
        .collect()
}

/// PUT + reparent + unparent: `melo.malo_id` (FK) and the temporal graph agree
/// after every write, the previous edge is closed on reparenting, and repeated
/// PUTs with the same parent do not duplicate edges.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn melo_put_keeps_fk_and_graph_in_agreement() {
    let (pool, _pg) = crate::test_pool().await;
    seed_malos(&pool).await;
    let melo_repo = PgMeloRepository::new(pool.clone(), TENANT);
    let lz = PgLokationszuordnungRepository::new(pool.clone());
    let today = mako_fristen::heute();
    let data = bo4e_melo(serde_json::json!({ "messlokationsId": MELO }));

    // 1. Initial PUT with parent A.
    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_A)),
            &data,
            None,
            "v202607.0.0",
        )
        .await
        .expect("initial PUT");
    let rec = melo_repo
        .find(&melo_id(MELO))
        .await
        .unwrap()
        .expect("melo stored");
    assert_eq!(
        rec.malo_id.as_ref().map(ToString::to_string),
        Some(MALO_A.to_owned())
    );
    assert_eq!(
        open_parent_edges(&lz).await,
        vec![(MALO_A.to_owned(), Some(today))],
        "graph must carry exactly one open edge to the FK parent"
    );

    // 2. Idempotent re-PUT with the same parent: no duplicate edge.
    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_A)),
            &data,
            None,
            "v202607.0.0",
        )
        .await
        .expect("re-PUT");
    assert_eq!(
        open_parent_edges(&lz).await.len(),
        1,
        "re-PUT must not duplicate the edge"
    );

    // 3. Reparent A → B: FK moves, edge to A is closed, edge to B opens.
    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_B)),
            &data,
            None,
            "v202607.0.0",
        )
        .await
        .expect("reparent PUT");
    let rec = melo_repo
        .find(&melo_id(MELO))
        .await
        .unwrap()
        .expect("melo stored");
    assert_eq!(
        rec.malo_id.as_ref().map(ToString::to_string),
        Some(MALO_B.to_owned())
    );
    assert_eq!(
        open_parent_edges(&lz).await,
        vec![(MALO_B.to_owned(), Some(today))],
        "after reparenting only the new parent edge is open"
    );
    let all_edges = lz.list_edges_from(TENANT, MELO, None).await.unwrap();
    let closed_a = all_edges
        .iter()
        .find(|e| e.nach_id == MALO_A)
        .expect("history to A survives");
    assert_eq!(
        closed_a.valid_to,
        Some(today),
        "previous edge is closed, not deleted"
    );

    // 4. Same-day reparent back to A reopens the closed edge (dated upsert).
    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_A)),
            &data,
            None,
            "v202607.0.0",
        )
        .await
        .expect("reparent back");
    assert_eq!(
        open_parent_edges(&lz).await,
        vec![(MALO_A.to_owned(), Some(today))]
    );

    // 5. Unparent: FK NULL, no open melo→malo edges remain.
    melo_repo
        .upsert(&melo_id(MELO), None, &data, None, "v202607.0.0")
        .await
        .expect("unparent PUT");
    let rec = melo_repo
        .find(&melo_id(MELO))
        .await
        .unwrap()
        .expect("melo stored");
    assert!(rec.malo_id.is_none(), "FK cleared");
    assert!(
        open_parent_edges(&lz).await.is_empty(),
        "no open parent edge after unparenting"
    );
}

/// The graph write path respects a pre-existing open-ended edge written via the
/// graph API for the same pair — the MeLo PUT does not create a duplicate.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn melo_put_respects_existing_open_ended_edge() {
    let (pool, _pg) = crate::test_pool().await;
    seed_malos(&pool).await;
    let melo_repo = PgMeloRepository::new(pool.clone(), TENANT);
    let lz = PgLokationszuordnungRepository::new(pool.clone());

    // Graph API writes an open-ended (valid_from = NULL) edge first.
    lz.upsert_edge(
        TENANT,
        MELO,
        Lokationstyp::Melo,
        MALO_A,
        Lokationstyp::Malo,
        None,
        None,
        serde_json::json!({ "_typ": "LOKATIONSZUORDNUNG" }),
    )
    .await
    .expect("graph API edge");

    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_A)),
            &bo4e_melo(serde_json::json!({})),
            None,
            "v202607.0.0",
        )
        .await
        .expect("PUT");

    let open = open_parent_edges(&lz).await;
    assert_eq!(
        open.len(),
        1,
        "existing open-ended edge is reused, not duplicated"
    );
    assert_eq!(open[0].0, MALO_A);
    assert_eq!(
        open[0].1, None,
        "the open-ended edge keeps its NULL valid_from"
    );
}

/// Task 5: `lokationsbuendelcode` is extracted from the BO4E edge payload into
/// its typed column and returned by the graph API; the MaLo/MeLo
/// `lokationsbuendelObjektcode` payload fields land in their typed columns.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn lokationsbuendel_codes_are_extracted_into_typed_columns() {
    let (pool, _pg) = crate::test_pool().await;
    let malo_repo = PgMaloRepository::new(pool.clone());
    let melo_repo = PgMeloRepository::new(pool.clone(), TENANT);
    let lz = PgLokationszuordnungRepository::new(pool.clone());

    // MaLo: data.lokationsbuendelObjektcode → typed column.
    malo_repo
        .upsert(
            &malo_id(MALO_A),
            Sparte::Strom,
            &bo4e_malo(serde_json::json!({
                "lokationsbuendelObjektcode": "9992000001016"
            })),
            vec![],
            None,
            "v202607.0.0",
        )
        .await
        .expect("malo upsert");
    let malo = malo_repo
        .find(&malo_id(MALO_A), mako_fristen::heute())
        .await
        .unwrap()
        .expect("malo stored");
    assert_eq!(
        malo.lokationsbuendel_objektcode.as_deref(),
        Some("9992000001016")
    );

    // MeLo: data.lokationsbuendelObjektcode → typed column.
    melo_repo
        .upsert(
            &melo_id(MELO),
            Some(&malo_id(MALO_A)),
            &bo4e_melo(serde_json::json!({
                "lokationsbuendelObjektcode": "9992000001032"
            })),
            None,
            "v202607.0.0",
        )
        .await
        .expect("melo upsert");
    let melo = melo_repo
        .find(&melo_id(MELO))
        .await
        .unwrap()
        .expect("melo stored");
    assert_eq!(
        melo.lokationsbuendel_objektcode.as_deref(),
        Some("9992000001032")
    );

    // Edge: data.lokationsbuendelcode → typed column, returned by the graph API.
    // A *structure* code (Codeliste Kap. 2.2), not an object code: the two are
    // the same shape and name different catalogues.
    lz.upsert_edge(
        TENANT,
        MALO_A,
        Lokationstyp::Malo,
        MELO,
        Lokationstyp::Melo,
        None,
        None,
        serde_json::json!({
            "_typ": "LOKATIONSZUORDNUNG",
            "lokationsbuendelcode": "9992000000125"
        }),
    )
    .await
    .expect("edge upsert");
    let edges = lz.find_graph(TENANT, MALO_A, None).await.expect("graph");
    let edge = edges
        .iter()
        .find(|e| e.von_id == MALO_A && e.nach_id == MELO)
        .expect("edge present");
    assert_eq!(edge.lokationsbuendelcode.as_deref(), Some("9992000000125"));
    // JSONB fidelity: the full payload survives alongside the typed column.
    assert_eq!(
        edge.data
            .get("lokationsbuendelcode")
            .and_then(|v| v.as_str()),
        Some("9992000000125")
    );

    // An edge without the field yields NULL, not an error.
    let melo_edges = lz.list_edges_from(TENANT, MELO, None).await.expect("edges");
    let plain = melo_edges
        .iter()
        .find(|e| e.nach_id == MALO_A)
        .expect("melo-put edge present");
    assert_eq!(plain.lokationsbuendelcode, None);
}

// ── Stammdatenänderung: patch_stammdaten over the typed MaLo columns ──────────

/// A UTILMD Stammdatenänderung (GPKE Teil 4 / GeLi Gas) patches only the typed
/// MaLo columns, leaving the BO4E JSONB payload and the `version` untouched,
/// and no-ops when the MaLo is not yet known.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn patch_stammdaten_updates_typed_columns_only() {
    use mako_markt::repository::MaloStammdatenPatch;

    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMaloRepository::new(pool.clone());
    let m = malo_id(MALO_A);

    // No row yet → the change is a no-op, not an error.
    let applied = repo
        .patch_stammdaten(
            &m,
            &MaloStammdatenPatch {
                netzebene: Some("NSP".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch on absent MaLo");
    assert!(!applied, "no row → no-op");

    // Seed the MaLo with a BO4E payload (version 1).
    repo.upsert(
        &m,
        Sparte::Strom,
        &bo4e_malo(serde_json::json!({
            "marktlokationsId": MALO_A,
            "bilanzierungsmethode": "SLP"
        })),
        vec![],
        None,
        "v202607.0.0",
    )
    .await
    .expect("seed malo");
    let before = repo.find(&m, mako_fristen::heute()).await.unwrap().unwrap();

    // Apply a change to several typed columns, incl. the §14a EnWG
    // Fernsteuerbarkeit (UTILMD CCI+7037 Z97/Z96 → bool).
    let applied = repo
        .patch_stammdaten(
            &m,
            &MaloStammdatenPatch {
                netzebene: Some("MSP".to_owned()),
                bilanzierungsmethode: Some("RLM".to_owned()),
                regelzone: Some("10YDE-EON------1".to_owned()),
                fernsteuerbar: Some(true),
                abwicklungsmodell: Some("MODELL_2".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch existing MaLo");
    assert!(applied, "row present → applied");

    let after = repo.find(&m, mako_fristen::heute()).await.unwrap().unwrap();
    assert_eq!(after.netzebene.as_deref(), Some("MSP"));
    assert_eq!(after.bilanzierungsmethode.as_deref(), Some("RLM"));
    assert_eq!(after.regelzone.as_deref(), Some("10YDE-EON------1"));
    assert_eq!(
        after.fernsteuerbar,
        Some(true),
        "§14a Fernsteuerbarkeit applied"
    );
    assert_eq!(
        after.abwicklungsmodell.as_deref(),
        Some("MODELL_2"),
        "NZR-EMob Abwicklungsmodell applied — the MaLo is balanced in the LPB's \
         Bilanzierungsgebiet, not by the VNB"
    );
    // gasqualitaet was not in the patch → unchanged (COALESCE).
    assert_eq!(after.gasqualitaet, before.gasqualitaet);
    // The CHECK rejects anything outside the BO4E enum, so a typo cannot land.
    assert!(
        repo.patch_stammdaten(
            &m,
            &MaloStammdatenPatch {
                abwicklungsmodell: Some("MODELL_3".to_owned()),
                ..Default::default()
            },
        )
        .await
        .is_err(),
        "an Abwicklungsmodell outside the BO4E enum must be refused by the CHECK"
    );
    // The optimistic version is NOT bumped by a Stammdatenänderung.
    assert_eq!(after.version, before.version, "version untouched");
}

/// A `LOC+Z17` Stammdatenänderung patches the typed MeLo columns
/// (`netzebene_messung`, `regelzone`) via `PgMeloRepository::patch_stammdaten`,
/// leaving the JSONB payload and version untouched, and no-ops when unknown.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn melo_patch_stammdaten_updates_typed_columns_only() {
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMeloRepository::new(pool.clone(), TENANT);
    let m = melo_id(MELO);

    // No row yet → no-op.
    let applied = repo
        .patch_stammdaten(
            &m,
            &MeloStammdatenPatch {
                netzebene_messung: Some("MSP".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch absent MeLo");
    assert!(!applied, "no row → no-op");

    repo.upsert(
        &m,
        None,
        &bo4e_melo(serde_json::json!({ "messlokationsId": MELO })),
        None,
        "v202607.0.0",
    )
    .await
    .expect("seed melo");
    let before = repo.find(&m).await.unwrap().unwrap();

    let applied = repo
        .patch_stammdaten(
            &m,
            &MeloStammdatenPatch {
                netzebene_messung: Some("NSP".to_owned()),
                regelzone: Some("10YDE-EON------1".to_owned()),
            },
        )
        .await
        .expect("patch existing MeLo");
    assert!(applied);

    let after = repo.find(&m).await.unwrap().unwrap();
    assert_eq!(after.netzebene_messung.as_deref(), Some("NSP"));
    assert_eq!(after.regelzone.as_deref(), Some("10YDE-EON------1"));
    assert_eq!(after.version, before.version, "version untouched");
}

/// The NB's work list for the NeLo-ID names exactly the Strom Marktlokation of
/// its own grid whose Netzlokation is missing today.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_marktlokation_without_a_netzlokation_is_listed() {
    let (pool, _pg) = crate::test_pool().await;
    const NB: &str = "9900357000004";
    let am = time::macros::date!(2027 - 01 - 15);
    for (malo, nb, sparte) in [
        ("ohne", NB, "STROM"),
        ("beendet", NB, "STROM"),
        ("mit", NB, "STROM"),
        ("umgekehrt", NB, "STROM"),
        ("gas", NB, "GAS"),
        ("fremd", "9900001000001", "STROM"),
    ] {
        sqlx::query(
            "INSERT INTO malo_grid (malo_id, tenant, nb_mp_id, sparte) VALUES ($1, $2, $3, $4)",
        )
        .bind(malo)
        .bind(TENANT)
        .bind(nb)
        .bind(sparte)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (von, von_typ, nach, nach_typ, bis) in [
        ("mit", "MALO", "E0000000001", "NELO", None),
        ("E0000000001", "NELO", "umgekehrt", "MALO", None),
        ("beendet", "MALO", "E0000000001", "NELO", Some(am)),
    ] {
        sqlx::query(
            "INSERT INTO lokationszuordnungen (tenant, von_id, von_typ, nach_id, nach_typ, valid_to)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(TENANT)
        .bind(von)
        .bind(von_typ)
        .bind(nach)
        .bind(nach_typ)
        .bind(bis)
        .execute(&pool)
        .await
        .unwrap();
    }
    let repo = PgNeLoRepository::new(pool);
    let seite = repo
        .malos_ohne_nelo(NB, TENANT, am, 0, 50)
        .await
        .expect("list");
    let malos: Vec<_> = seite.items.iter().map(|m| m.malo_id.as_str()).collect();
    assert_eq!(malos, ["beendet", "ohne"]);
    assert_eq!(seite.total, 2);
    // A page past the end is empty, whatever its number.
    let weit = repo
        .malos_ohne_nelo(NB, TENANT, am, u32::MAX, u32::MAX)
        .await
        .expect("list");
    assert!(weit.items.is_empty());
}

/// A `LOC+Z18` Stammdatenänderung patches the typed NeLo Netzebene via
/// `PgNeLoRepository::patch_stammdaten`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn nelo_patch_stammdaten_updates_netzebene() {
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgNeLoRepository::new(pool.clone());
    const NELO: &str = "E0000000019";

    // No row yet → no-op.
    let applied = repo
        .patch_stammdaten(
            NELO,
            TENANT,
            &NeloStammdatenPatch {
                netzebene: Some("HSP".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch absent NeLo");
    assert!(!applied, "no row → no-op");

    repo.upsert(
        NeLoRecord {
            nelo_id: NELO.to_owned(),
            tenant: TENANT.to_owned(),
            name: None,
            sparte: Sparte::Strom,
            netzebene: Some("MSP".to_owned()),
            nb_mp_id: TENANT.to_owned(),
            steuerkanal: None,
            eigenschaft_msb_lokation: None,
            grundzustaendiger_msb_codenr: None,
            data: serde_json::json!({}),
            version: 0,
            updated_at: time::OffsetDateTime::now_utc(),
        },
        None,
    )
    .await
    .expect("seed nelo");
    let before = repo.find(NELO, TENANT).await.unwrap().unwrap();

    // Patch Netzebene + the §14a Steuerkanal (UTILMD CCI+7059=Z49 ZF3/ZF2).
    let applied = repo
        .patch_stammdaten(
            NELO,
            TENANT,
            &NeloStammdatenPatch {
                netzebene: Some("HSP".to_owned()),
                steuerkanal: Some(true),
            },
        )
        .await
        .expect("patch existing NeLo");
    assert!(applied);

    let after = repo.find(NELO, TENANT).await.unwrap().unwrap();
    assert_eq!(after.netzebene.as_deref(), Some("HSP"));
    assert_eq!(after.steuerkanal, Some(true), "§14a Steuerkanal applied");
    // patch_stammdaten does not bump the optimistic version.
    assert_eq!(after.version, before.version, "version untouched");
}

/// The MeLo Stammdatenänderung's MSB-Zuordnung lands on the dated
/// `melo_msb_zuordnungen` timeline via `PgMeloMsbRepository::assign_msb_with` — the path
/// the `MESSLOKATION` apply writes to. A later assignment closes the earlier one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn melo_msb_zuordnung_from_stammdatenaenderung() {
    use marktd::pg::PgMeloMsbRepository;

    let (pool, _pg) = crate::test_pool().await;
    // The melo_msb_zuordnungen FK requires the MeLo row to exist (the apply
    // path degrades to a non-fatal warn when it does not).
    PgMeloRepository::new(pool.clone(), TENANT)
        .upsert(
            &melo_id(MELO),
            None,
            &bo4e_melo(serde_json::json!({ "messlokationsId": MELO })),
            None,
            "v202607.0.0",
        )
        .await
        .expect("seed melo");

    let repo = PgMeloMsbRepository::new(pool.clone());
    let d = |s: &str| {
        time::Date::parse(s, &time::macros::format_description!("[year][month][day]")).unwrap()
    };

    // First MSB assignment effective the Änderungsdatum.
    repo.assign_msb_with(
        TENANT,
        MELO,
        "9900111111111",
        d("20260101"),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("assign msb 1");
    assert_eq!(
        repo.find_msb_at(TENANT, MELO, d("20260201"))
            .await
            .unwrap()
            .as_deref(),
        Some("9900111111111")
    );

    // A later Stammdatenänderung switches the serving MSB.
    repo.assign_msb_with(
        TENANT,
        MELO,
        "9900222222222",
        d("20260601"),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("assign msb 2");
    assert_eq!(
        repo.find_msb_at(TENANT, MELO, d("20260701"))
            .await
            .unwrap()
            .as_deref(),
        Some("9900222222222"),
        "current MSB is the latest assignment"
    );
    assert_eq!(
        repo.find_msb_at(TENANT, MELO, d("20260301"))
            .await
            .unwrap()
            .as_deref(),
        Some("9900111111111"),
        "history: the earlier MSB is still resolvable point-in-time"
    );
}

/// A `LOC+Z20` Stammdatenänderung patches the TR Fernschaltbarkeit via
/// `PgTechnischeRessourceRepository::patch_stammdaten` (UTILMD CAV Z58 + Z06/Z07).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn tr_patch_stammdaten_updates_fernschaltbarkeit() {
    use mako_markt::repository::TechnischeRessourceStammdatenPatch;
    use marktd::pg::PgTechnischeRessourceRepository;

    let (pool, _pg) = crate::test_pool().await;
    let repo = PgTechnischeRessourceRepository::new(pool.clone());
    const TR: &str = "TR000000000001";

    // No row yet → no-op.
    let applied = repo
        .patch_stammdaten(
            TR,
            TENANT,
            &TechnischeRessourceStammdatenPatch {
                ist_fernschaltbar: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("patch absent TR");
    assert!(!applied, "no row → no-op");

    repo.upsert_tr(
        TR,
        TENANT,
        Some(MALO_A),
        None,
        Some("STROMERZEUGUNGSART"),
        None,
        Some(false),
        serde_json::json!({ "_typ": "TECHNISCHERESSOURCE" }),
        "v202607.0.0",
    )
    .await
    .expect("seed tr");

    // First patch: only Fernschaltbarkeit — nutzung/verbrauchsart absent → COALESCE keeps them.
    let applied = repo
        .patch_stammdaten(
            TR,
            TENANT,
            &TechnischeRessourceStammdatenPatch {
                ist_fernschaltbar: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("patch existing TR");
    assert!(applied);

    let after = repo.find_tr(TR, TENANT).await.unwrap().unwrap();
    assert_eq!(
        after.ist_fernschaltbar,
        Some(true),
        "Fernschaltbarkeit applied"
    );
    // nutzung was not in the patch → unchanged (COALESCE); verbrauchsart still NULL.
    assert_eq!(after.nutzung.as_deref(), Some("STROMERZEUGUNGSART"));
    assert_eq!(after.verbrauchsart, None);

    // Second patch: apply the BO4E-aligned nutzung + verbrauchsart.
    repo.patch_stammdaten(
        TR,
        TENANT,
        &TechnischeRessourceStammdatenPatch {
            nutzung: Some("STROMVERBRAUCHSART".to_owned()),
            verbrauchsart: Some("E_MOBILITAET".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect("patch nutzung/verbrauchsart");
    let after = repo.find_tr(TR, TENANT).await.unwrap().unwrap();
    assert_eq!(after.nutzung.as_deref(), Some("STROMVERBRAUCHSART"));
    assert_eq!(after.verbrauchsart.as_deref(), Some("E_MOBILITAET"));
    assert_eq!(
        after.ist_fernschaltbar,
        Some(true),
        "Fernschaltbarkeit retained"
    );

    // **The stored document moved with the columns.** All three are fields
    // `TechnischeRessource` declares, so the columns index the document rather
    // than standing beside it. Before, a Stammdatenänderung wrote only the
    // columns: a `GET` returned the superseded document while §14a steering
    // read the current column.
    assert_eq!(
        after.data["technischeRessourceNutzung"], "STROMVERBRAUCHSART",
        "the document states the Nutzung the column does"
    );
    assert_eq!(
        after.data["technischeRessourceVerbrauchsart"],
        "E_MOBILITAET"
    );
    assert_eq!(after.data["istFernschaltbar"], true);
    // …and the keys the patch did not name survived the merge.
    assert_eq!(
        after.data["_typ"], "TECHNISCHERESSOURCE",
        "JSONB concatenation replaces only the keys the patch names"
    );
}

/// A `LOC+Z19` SR Stammdatenänderung replaces the contracted
/// `konfigurationsprodukte` (BO4E `Vec<Konfigurationsprodukt>`) via
/// `PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn sr_konfigurationsprodukte_replace() {
    use marktd::pg::PgSteuerbareRessourceRepository;

    let (pool, _pg) = crate::test_pool().await;
    let repo = PgSteuerbareRessourceRepository::new(pool.clone());
    const SR: &str = "SR000000000001";

    // Unknown SR → no-op (404 signal).
    let mut conn = pool.acquire().await.expect("connection");
    let applied = PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx(
        &mut conn,
        SR,
        TENANT,
        serde_json::json!([]),
    )
    .await
    .expect("replace absent SR");
    assert!(!applied, "no row → no-op");

    // Seed the SR with no products.
    repo.upsert_sr(
        SR,
        TENANT,
        Some(MALO_A),
        None,
        serde_json::json!({ "_typ": "STEUERBARERESSOURCE" }),
        "v202607.0.0",
        None,
    )
    .await
    .expect("seed sr");

    // Apply the extracted per-product array (produktcode + marktpartner).
    let kp = serde_json::json!([
        {
            "_typ": "KONFIGURATIONSPRODUKT",
            "produktcode": "PRODUKT_A",
            "marktpartner": { "_typ": "MARKTTEILNEHMER", "rollencodenummer": "9900123456789" },
            "leistungskurvendefinition": "LK001"
        }
    ]);
    let applied = PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx(
        &mut conn,
        SR,
        TENANT,
        kp.clone(),
    )
    .await
    .expect("replace existing SR");
    assert!(applied);

    let after = repo.find_sr(SR, TENANT).await.unwrap().unwrap();
    let stored = after
        .konfigurationsprodukte
        .expect("konfigurationsprodukte set");
    let arr = stored.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["produktcode"], "PRODUKT_A");
    assert_eq!(arr[0]["marktpartner"]["rollencodenummer"], "9900123456789");

    // **The stored document carries the same list.** `konfigurationsprodukte`
    // is a field `SteuerbareRessource` declares, so the column indexes the
    // document rather than standing beside it — `makod` reads the column before
    // confirming a `wim.steuerungsauftrag`, and a `GET` returns the document.
    // Before, contracting a product here left it absent from the document.
    assert_eq!(
        after.data["konfigurationsprodukte"], kp,
        "the document states the products the column does"
    );
}

/// A `LOC+Z21` Stammdatenänderung patches the typed Tranche columns via
/// `PgTrancheRepository::patch_stammdaten`; the greenfield table round-trips.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn tranche_patch_stammdaten_updates_typed_columns() {
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgTrancheRepository::new(pool.clone());
    let tranche_id = format!("{MALO_A}-T01");

    // No row yet → no-op.
    let applied = repo
        .patch_stammdaten(
            &tranche_id,
            TENANT,
            &TrancheStammdatenPatch {
                netzebene: Some("MSP".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch absent Tranche");
    assert!(!applied, "no row → no-op");

    repo.upsert(
        TrancheRecord {
            tranche_id: tranche_id.clone(),
            tenant: TENANT.to_owned(),
            malo_id: Some(MALO_A.to_owned()),
            bilanzierungsgebiet: None,
            netzebene: None,
            energierichtung: None,
            data: serde_json::json!({ "_typ": "TRANCHE" }),
            version: 0,
            updated_at: time::OffsetDateTime::now_utc(),
        },
        None,
    )
    .await
    .expect("seed tranche");
    let before = repo.find(&tranche_id, TENANT).await.unwrap().unwrap();

    let applied = repo
        .patch_stammdaten(
            &tranche_id,
            TENANT,
            &TrancheStammdatenPatch {
                bilanzierungsgebiet: Some("11YW-EXAMPLE-BGG".to_owned()),
                netzebene: Some("NSP".to_owned()),
                energierichtung: Some("AUSSP".to_owned()),
            },
        )
        .await
        .expect("patch existing Tranche");
    assert!(applied);

    let after = repo.find(&tranche_id, TENANT).await.unwrap().unwrap();
    assert_eq!(
        after.bilanzierungsgebiet.as_deref(),
        Some("11YW-EXAMPLE-BGG")
    );
    assert_eq!(after.netzebene.as_deref(), Some("NSP"));
    assert_eq!(after.energierichtung.as_deref(), Some("AUSSP"));
    // list_by_malo groups Tranchen under their parent MaLo.
    let listed = repo.list_by_malo(MALO_A, TENANT, 0, 10).await.unwrap();
    assert_eq!(listed.total, 1);
    assert_eq!(before.version, 1);
}

/// The MaLo list is a page of the grid area: the total is the filter's, the
/// key reaches the rest, and a role filter narrows which MaLos are listed
/// without hiding a listed MaLo's other assignments.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_malo_list_is_paged_by_key_and_counts_every_match() {
    use mako_markt::repository::{MaloFilter, Rollenzuordnung};
    use time::macros::date;

    const NB: &str = "9900357000004";
    const LF: &str = "9900987654321";
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMaloRepository::new(pool.clone());
    let role = |typ: &str, id: &str| Rollenzuordnung {
        zuordnungstyp: typ.to_owned(),
        rollencodenummer: id.to_owned(),
        valid_from: date!(2026 - 01 - 01),
        valid_to: None,
    };
    for (id, roles) in [
        (MALO_A, vec![role("NB", NB), role("LF", LF)]),
        (MALO_B, vec![role("NB", NB)]),
    ] {
        repo.upsert(
            &malo_id(id),
            Sparte::Strom,
            &bo4e_malo(serde_json::json!({ "marktlokationsId": id })),
            roles,
            None,
            "v202607.0.0",
        )
        .await
        .expect("seed malo");
    }

    let at = date!(2026 - 10 - 01);
    let page = |nach: Option<String>| MaloFilter {
        nach,
        limit: 1,
        ..MaloFilter::default()
    };
    let first = repo.list(page(None), at).await.expect("first page");
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].malo_id, malo_id(MALO_B));
    assert_eq!(first.gesamt, Some(2), "the total is the filter's");
    let second = repo
        .list(page(first.weiter), at)
        .await
        .expect("second page");
    assert_eq!(second.items[0].malo_id, malo_id(MALO_A));
    assert!(second.weiter.is_none(), "the last page names no next one");

    let supplied = repo
        .list(
            MaloFilter {
                zuordnungstyp: Some("LF".to_owned()),
                rollencodenummer: Some(LF.to_owned()),
                limit: 50,
                ..MaloFilter::default()
            },
            at,
        )
        .await
        .expect("filtered");
    assert_eq!(supplied.gesamt, Some(1));
    assert_eq!(supplied.items[0].malo_id, malo_id(MALO_A));
    assert_eq!(
        supplied.items[0].rollenzuordnung.len(),
        2,
        "the filter picks the MaLo, not which of its assignments are shown"
    );
}

/// The MaLo PUT answers `201` exactly once, and the answer comes from the write.
///
/// `put_malo` must not decide `201` vs `200` from a `find(...).ok().flatten()`
/// probe taken *before* the upsert. Such a probe reports "does not exist" in two
/// cases where the row does exist — a storage fault, and a row that no longer
/// deserialises (the schema-drift path the handler logs) — so a PUT over an
/// existing MaLo would answer `201 Created`. It also races: two concurrent
/// first-PUTs both probe "absent" and both answer `201`.
///
/// The version the upsert returns settles it without a probe: the row is
/// inserted with `1` and every conflict does `version + 1`, so `version == 1`
/// is exactly "this call created it". This pins that property of the
/// repository, which is what the handler reads.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_upsert_reports_creation_exactly_once() {
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMaloRepository::new(pool.clone());
    let id = malo_id(MALO_A);
    let body = |n: u32| bo4e_malo(serde_json::json!({ "marktlokationsId": MALO_A, "n": n }));

    let first = repo
        .upsert(&id, Sparte::Strom, &body(1), vec![], None, "v202607.0.0")
        .await
        .expect("first upsert");
    assert_eq!(first, 1, "a fresh MaLo is created at version 1 → 201");

    for n in 2..=4 {
        let again = repo
            .upsert(&id, Sparte::Strom, &body(n), vec![], None, "v202607.0.0")
            .await
            .expect("subsequent upsert");
        assert_eq!(
            again, n as i64,
            "an existing MaLo advances its version and must answer 200, never 201"
        );
    }
}
