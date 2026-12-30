//! Real-PostgreSQL guards for the VersorgungsStatus state machine and the
//! preisblatt read path — the invariants billingd and invoicd trust.
//!
//! Run with `just test-marktd-db` and a working Docker daemon.

use mako_markt::domain::MaloId;
use mako_markt::repository::{
    LfZuordnung, LieferStatus, VersorgungsStatusRecord, ZuordnungsStatus,
};
use marktd::pg::PgVersorgungsStatusRepository;
use rust_decimal::Decimal;
use sqlx::PgPool;
use time::macros::date;

const TENANT: &str = "9900357000004";
const NB: &str = "9900000000001";
const MALO: &str = "51238696012"; // valid checksum

fn malo() -> MaloId {
    MALO.parse().expect("valid MaLo")
}

/// One supply transition in a transaction of its own, as the ingest commits it.
macro_rules! transition {
    ($pool:expr, $method:ident($($arg:expr),* $(,)?)) => {{
        let mut tx = $pool.begin().await.expect("begin");
        PgVersorgungsStatusRepository::$method(&mut tx, $($arg),*)
            .await
            .expect(stringify!($method));
        tx.commit().await.expect("commit");
    }};
}

/// Announce a whole-Marktlokation Anmeldung — the ordinary untranchierte case.
async fn announce(pool: &PgPool, m: &MaloId, lf: &str, beginn: time::Date, origin: uuid::Uuid) {
    transition!(
        pool,
        announce_lf_next_tx(
            m,
            TENANT,
            lf,
            Some(beginn),
            None,
            Decimal::ONE_HUNDRED,
            None,
            NB,
            Some(origin),
        )
    );
}

// ── The 55004/44004 gap: a cancelled Lieferbeginn clears lf_mp_id_next ─────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn cancelled_lieferbeginn_clears_the_announced_future_supplier() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let origin = uuid::Uuid::new_v4();

    // GPKE 55001: NB records the announced future supplier.
    announce(&pool, &m, "9911111111111", date!(2026 - 10 - 01), origin).await;
    let after_announce = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(
        after_announce.lf_mp_id_next(),
        Some("9911111111111"),
        "the future supplier is announced"
    );

    // Ablehnung Anmeldung: the announcement must be reset, or the next
    // supplier's Anmeldung is rejected against a stale marker.
    transition!(pool, clear_lf_next_tx(&m, TENANT, None, Some(origin)));
    let after_clear = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert!(
        after_clear.lf_mp_id_next().is_none() && after_clear.lf_next_lieferbeginn().is_none(),
        "the cancelled future supplier is cleared"
    );

    // Idempotent: a second cancellation is a no-op (no version bump).
    let v = after_clear.version;
    transition!(pool, clear_lf_next_tx(&m, TENANT, None, Some(origin)));
    let again = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(
        again.version, v,
        "no-op cancellation does not bump the version"
    );
}

/// E_0622 checks for a different supplier's Anmeldung after marktd has recorded the incoming one.
/// Both announcements must remain visible to that decision.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_competing_anmeldung_is_recorded_beside_the_pending_one() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let origin = uuid::Uuid::new_v4();

    announce(&pool, &m, "9911111111111", date!(2026 - 10 - 01), origin).await;

    // A different supplier announces while the first is still pending.
    let other_origin = uuid::Uuid::new_v4();
    announce(
        &pool,
        &m,
        "9922222222222",
        date!(2026 - 11 - 01),
        other_origin,
    )
    .await;

    let after = vs.find(&m, TENANT).await.expect("find").expect("row");
    let mut pending: Vec<&str> = after.angekuendigte().map(|z| z.lf_mp_id.as_str()).collect();
    pending.sort_unstable();
    assert_eq!(
        pending,
        ["9911111111111", "9922222222222"],
        "both announcements are held so E_0622 Prüfschritt 70 can be decided"
    );
    assert!(
        after.lf_mp_id_next().is_none(),
        "with two pending there is no single announced supplier"
    );

    // Each sees the other as the „andere Anmeldung in Bearbeitung", and neither
    // sees itself — the comparison A06 turns on.
    assert_eq!(
        after
            .andere_anmeldung_in_bearbeitung("9922222222222")
            .map(|z| z.lf_mp_id.as_str()),
        Some("9911111111111")
    );
    assert_eq!(
        after
            .andere_anmeldung_in_bearbeitung("9911111111111")
            .map(|z| z.lf_mp_id.as_str()),
        Some("9922222222222")
    );

    // The refusal of one leaves the other standing.
    transition!(
        pool,
        clear_lf_next_tx(&m, TENANT, Some("9922222222222"), Some(other_origin))
    );
    let after = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id_next(), Some("9911111111111"));

    // The same supplier re-sending (corrected date, at-least-once redelivery)
    // updates its own announcement rather than adding a second.
    announce(&pool, &m, "9911111111111", date!(2026 - 10 - 15), origin).await;
    let corrected = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(corrected.angekuendigte().count(), 1, "no duplicate");
    assert_eq!(
        corrected.lf_next_lieferbeginn(),
        Some(date!(2026 - 10 - 15)),
        "the holder of the announcement may correct its own date"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn confirmed_switches_keep_the_effective_recipient_roster() {
    let (pool, _pg) = crate::test_pool().await;
    let repo = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let first = "9911111111111";
    let second = "9922222222222";
    let pending = "9933333333333";
    // The supplier returns in April. The intervening February switch is decided last.
    for (lf, start) in [
        (first, date!(2026 - 01 - 01)),
        (first, date!(2026 - 04 - 01)),
        (second, date!(2026 - 02 - 01)),
    ] {
        let origin = uuid::Uuid::new_v4();
        announce(&pool, &m, lf, start, origin).await;
        transition!(
            pool,
            confirm_supply_tx(&m, TENANT, Some(lf), Some(origin), None, &[])
        );
    }
    announce(
        &pool,
        &m,
        pending,
        date!(2026 - 05 - 01),
        uuid::Uuid::new_v4(),
    )
    .await;
    let record = repo.find(&m, TENANT).await.unwrap().unwrap();
    for (day, current) in [
        (date!(2026 - 01 - 31), first),
        (date!(2026 - 02 - 01), second),
        (date!(2026 - 03 - 31), second),
        (date!(2026 - 04 - 01), first),
    ] {
        assert_eq!(record.single_assignment_on(day).unwrap().lf_mp_id, current);
        assert!(record.bestaetigte_ab(day).all(|z| z.lf_mp_id != pending));
    }
    let roster = |day| {
        record
            .bestaetigte_ab(day)
            .map(|z| z.lf_mp_id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(roster(date!(2026 - 03 - 31)), [first, second].into());
    assert_eq!(roster(date!(2026 - 04 - 01)), [first].into());
}

/// A tranchierte Marktlokation is held by several LFA at once, which is the
/// shape `E_0623` Prüfschritte 500–540 decide a Geschäftsvorfall 3 on.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tranchierte_marktlokation_holds_several_suppliers_at_once() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();

    for (i, lf) in ["9911111111111", "9922222222222"].into_iter().enumerate() {
        let tranche = format!("TR-{i}");
        let origin = uuid::Uuid::new_v4();
        transition!(
            pool,
            announce_lf_next_tx(
                &m,
                TENANT,
                lf,
                Some(date!(2026 - 10 - 01)),
                None,
                Decimal::from(25),
                Some(&tranche),
                NB,
                Some(origin),
            )
        );
        transition!(
            pool,
            confirm_supply_tx(&m, TENANT, Some(lf), Some(origin), None, &[])
        );
    }

    let rec = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(rec.aktive().count(), 2, "two Tranchen run at once");
    assert!(rec.ist_tranchiert());
    assert!(
        rec.lf_mp_id().is_none(),
        "a tranchierte Marktlokation has no single supplier, and naming one \
         arbitrarily would be worse than naming none"
    );
    assert_eq!(rec.lieferstatus, LieferStatus::Beliefert);
    let held: Decimal = rec.aktive().map(|z| z.prozent).sum();
    assert_eq!(held, Decimal::from(50), "50 % assigned, 50 % free");

    // One LFA leaving does not make the Marktlokation unsupplied — the §38
    // Ersatzversorgung must not open while the other Tranche still runs.
    transition!(
        pool,
        end_supply_tx(
            &m,
            TENANT,
            "9911111111111",
            NB,
            date!(2026 - 10 - 31),
            uuid::Uuid::new_v4(),
        )
    );
    let rec = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(rec.aktive().count(), 1);
    assert_eq!(
        rec.lieferstatus,
        LieferStatus::Beliefert,
        "one Tranche ending leaves the Marktlokation supplied"
    );

    // The last one does.
    transition!(
        pool,
        end_supply_tx(
            &m,
            TENANT,
            "9922222222222",
            NB,
            date!(2026 - 10 - 31),
            uuid::Uuid::new_v4(),
        )
    );
    let rec = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(rec.aktive().count(), 0);
    assert_eq!(rec.lieferstatus, LieferStatus::Unbeliefert);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_supplier_decision_consumes_only_its_originating_share() {
    use marktd::handlers::event_ingest::derive_supply_state;
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let lf = "9911111111111";
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    let third = uuid::Uuid::new_v4();
    for (tranche, origin) in [("A", first), ("B", second), ("A", third)] {
        transition!(
            pool,
            announce_lf_next_tx(
                &m,
                TENANT,
                lf,
                Some(date!(2026 - 10 - 01)),
                None,
                Decimal::from(25),
                Some(tranche),
                NB,
                Some(origin),
            )
        );
    }
    let before = vs.find(&m, TENANT).await.unwrap().unwrap();
    assert_eq!(before.angekuendigte().count(), 3);
    let mut tx = pool.begin().await.unwrap();
    let decision = serde_json::json!({"malo_id": MALO, "new_supplier": lf, "process_date": "20261001", "lfa_lieferende": "20260915"});
    for origin in [None, Some(uuid::Uuid::new_v4())] {
        let events = derive_supply_state(
            &mut tx,
            TENANT,
            mako_events::mako::PROCESS_COMPLETED,
            Some(55_002),
            &decision,
            origin,
        )
        .await
        .unwrap();
        assert!(
            events.is_empty(),
            "an unmatched confirmation opens no supply gap"
        );
        assert!(
            !PgVersorgungsStatusRepository::clear_lf_next_tx(&mut tx, &m, TENANT, Some(lf), origin)
                .await
                .unwrap()
        );
    }
    let events = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_002),
        &decision,
        Some(first),
    )
    .await
    .unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED)
    );
    let replay = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_002),
        &decision,
        Some(first),
    )
    .await
    .unwrap();
    assert!(replay.is_empty());
    assert!(
        PgVersorgungsStatusRepository::clear_lf_next_tx(&mut tx, &m, TENANT, None, Some(second))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let after = vs.find(&m, TENANT).await.unwrap().unwrap();
    assert_eq!(after.version, before.version + 2);
    assert_eq!(
        after.aktive().map(|z| z.process_id).collect::<Vec<_>>(),
        [Some(first)]
    );
    assert_eq!(
        after
            .angekuendigte()
            .map(|z| z.process_id)
            .collect::<Vec<_>>(),
        [Some(third)]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn concurrent_decisions_transition_the_same_anmeldung_once() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let origin = uuid::Uuid::new_v4();
    transition!(
        pool,
        announce_lf_next_tx(
            &m,
            TENANT,
            "9911111111111",
            Some(date!(2026 - 10 - 01)),
            None,
            Decimal::ONE_HUNDRED,
            None,
            NB,
            Some(origin),
        )
    );
    let before = vs.find(&m, TENANT).await.unwrap().unwrap();
    let decide = |pid| {
        let pool = pool.clone();
        async move {
            project_from(
                &pool,
                vec![(
                    mako_events::mako::PROCESS_COMPLETED,
                    pid,
                    serde_json::json!({"malo_id": MALO}),
                )],
                origin,
            )
            .await
        }
    };
    let (confirmed, refused) = tokio::join!(decide(55_002), decide(55_003));
    assert_eq!(confirmed.len() + refused.len(), 1);
    let after = vs.find(&m, TENANT).await.unwrap().unwrap();
    assert_eq!(after.version, before.version + 1);
    assert_eq!(after.angekuendigte().count(), 0);
    assert_eq!(after.aktive().count(), confirmed.len());
}

/// The erzeugende-Marktlokation Anmeldung (55077 → 55078 / 55080) drives the
/// same projection as the verbrauchende one (55001 → 55002 / 55003).
///
/// A `derive_supply_state` that matched only 55001 would leave an EEG-/KWKG-MaLo's
/// supplier change invisible: no announcement for the NB's duplicate check to
/// see, and nothing for the confirmation to promote.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_erzeugende_malo_anmeldung_drives_the_same_projection() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let origin = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");

    derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_INITIATED,
        Some(55_077),
        &serde_json::json!({
            "malo_id":       m.to_string(),
            "new_supplier":  "9911111111111",
            "grid_operator": "9900000000001",
            "process_date":  "2026-10-01",
            "transaktionsgrund_ergaenzung": "ZW0",
        }),
        Some(origin),
    )
    .await
    .expect("55077 announce");

    derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_078),
        &serde_json::json!({ "malo_id": m.to_string() }),
        Some(origin),
    )
    .await
    .expect("55078 confirm");

    tx.commit().await.expect("commit");

    let after = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(
        after.lf_mp_id(),
        Some("9911111111111"),
        "55078 must promote the announcement 55077 made"
    );
    assert_eq!(
        after.lieferstatus,
        mako_markt::repository::LieferStatus::Beliefert
    );
    assert_eq!(
        after.lieferbeginn(),
        Some(time::macros::date!(2026 - 10 - 01))
    );
}

/// A percentage registration keeps its exact share until the Tranche receives its own ID.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_nb_event_preserves_each_new_percentage_share() {
    use super::write_and_event_commit_together::{Harness, TENANT as SIGNED_TENANT, harness};
    use mako_engine::types::MaLo;
    use mako_gpke::wechselprozesse::ConfirmedTranche;

    async fn deliver(h: &Harness, origin: uuid::Uuid, events: Vec<Delivered>) -> u16 {
        let [(ce_type, pid, data)] = events.as_slice() else {
            panic!("expected one workflow notification: {events:?}")
        };
        h.ingest(&serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": uuid::Uuid::new_v4(), "source": mako_service::cloudevent::engine_source(SIGNED_TENANT),
            "subject": origin, "time": "2026-09-20T08:00:00Z", "type": ce_type,
            "makopid": pid, "data": data
        }))
        .await
        .status()
        .as_u16()
    }

    let h = harness().await;
    let vs = PgVersorgungsStatusRepository::new(h.pool.clone());
    let parent = malo();
    let mut confirmed = vec![];
    for (value, share, id) in [
        ("17,25", Decimal::new(1725, 2), "10001234558"),
        ("32.75", Decimal::new(3275, 2), "10001234566"),
    ] {
        let origin = uuid::Uuid::new_v4();
        let (state, announcement) = nb_receives_anmeldung(55_077, "ZW2", Some(value));
        assert_eq!(deliver(&h, origin, announcement).await, 202);
        assert!(nb_confirms_anmeldung(&state, None, None).is_err());
        let mut record = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
        let pending = record
            .zuordnungen
            .iter_mut()
            .find(|z| z.process_id == Some(origin))
            .unwrap();
        assert_eq!(
            (pending.status, pending.prozent),
            (ZuordnungsStatus::Angekuendigt, share)
        );
        assert!(pending.tranche_id.is_none());
        pending.tranche_id = Some(id.to_owned());
        let version = record.version;
        vs.upsert(record, Some(version)).await.unwrap();
        let assigned = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
        let allocated = assigned
            .assigned_new_tranche(origin, "9911111111111", date!(2026 - 10 - 01), share)
            .expect("allocated on the original dated assignment");
        let answer = nb_confirms_anmeldung(
            &state,
            None,
            Some(ConfirmedTranche {
                parent: MaLo::new(MALO),
                tranche: mako_gpke::NeuanlageTranche {
                    tranche_id: MaLo::new(allocated),
                    basis: "ZD1".into(),
                    prozent: Some(share.to_string()),
                },
            }),
        )
        .unwrap();
        let mut incomplete = answer.clone();
        incomplete[0]
            .2
            .as_object_mut()
            .unwrap()
            .remove("confirmed_tranche");
        assert_eq!(deliver(&h, origin, incomplete).await, 500);
        let pending = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
        assert_eq!(
            pending
                .angekuendigte()
                .filter(|z| z.process_id == Some(origin))
                .count(),
            1
        );
        assert_eq!(deliver(&h, uuid::Uuid::new_v4(), answer.clone()).await, 500);
        assert_eq!(deliver(&h, origin, answer).await, 202);
        confirmed.push((origin, id, share));
    }
    for (kind, percentage) in [
        ("ZW2", None),
        ("ZW2", Some("100")),
        ("ZW2", Some("10.000")),
        ("ZW1", None),
    ] {
        let origin = uuid::Uuid::new_v4();
        let (state, announcement) = nb_receives_anmeldung(55_077, kind, percentage);
        assert_eq!(deliver(&h, origin, announcement).await, 202);
        assert!(nb_confirms_anmeldung(&state, None, None).is_err());
        let row = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
        assert!(row.zuordnungen.iter().all(|z| z.process_id != Some(origin)));
        if kind == "ZW2" {
            assert!(
                row.unmeasured_applications
                    .iter()
                    .any(|a| a.process_id == origin)
            );
        }
    }
    let record = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
    assert_eq!(record.aktive().count(), 2);
    for (origin, id, share) in confirmed {
        assert!(
            record
                .aktive()
                .any(|z| (z.process_id, z.tranche_id.as_deref(), z.prozent)
                    == (Some(origin), Some(id), share))
        );
    }
    let origin = uuid::Uuid::new_v4();
    let (state, whole) = nb_receives_anmeldung(55_077, "ZW0", None);
    assert_eq!(deliver(&h, origin, whole).await, 202);
    assert_eq!(
        deliver(
            &h,
            origin,
            nb_confirms_anmeldung(&state, None, None).unwrap()
        )
        .await,
        202
    );
    let whole = vs.find(&parent, SIGNED_TENANT).await.unwrap().unwrap();
    assert_eq!(
        whole
            .aktive()
            .map(|z| (z.process_id, z.prozent))
            .collect::<Vec<_>>(),
        [(Some(origin), Decimal::ONE_HUNDRED)]
    );
}

/// `versorgung.changed` announces a transition, so a delivery that changed
/// nothing must not emit one — a redelivered Ablehnung would otherwise describe
/// a state that has not moved.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_no_op_derivation_emits_no_versorgung_changed() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let m = malo();
    let mut tx = pool.begin().await.expect("begin");

    // No announcement pending: the Ablehnung has nothing to clear.
    let evts = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_003),
        &serde_json::json!({ "malo_id": m.to_string() }),
        Some(uuid::Uuid::new_v4()),
    )
    .await
    .expect("55003 on a MaLo with no announcement");
    assert!(
        evts.is_empty(),
        "nothing changed, so nothing may be announced; got {evts:?}"
    );

    tx.commit().await.expect("commit");
}

// ── The core supply lifecycle ─────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn announce_confirm_end_walks_the_lieferstatus_and_records_history() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let m = malo();
    let origin = uuid::Uuid::new_v4();

    announce(&pool, &m, "9911111111111", date!(2026 - 10 - 01), origin).await;

    // 55003: confirm → the announced LF becomes active, status Beliefert.
    transition!(
        pool,
        confirm_supply_tx(&m, TENANT, None, Some(origin), None, &[])
    );
    let active = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(active.lieferstatus.to_string(), "Beliefert");
    assert_eq!(active.lf_mp_id(), Some("9911111111111"));
    assert!(
        active.lf_mp_id_next().is_none(),
        "pending promoted to active"
    );

    // 55005 (Bestätigung Lieferende): end → Unbeliefert, active LF cleared.
    transition!(
        pool,
        end_supply_tx(
            &m,
            TENANT,
            "9911111111111",
            NB,
            date!(2026 - 10 - 31),
            uuid::Uuid::new_v4(),
        )
    );
    let ended = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(ended.lieferstatus.to_string(), "Unbeliefert");
    assert!(ended.lf_mp_id().is_none());
    assert!(ended.eog_seit.is_none());

    // 55013 (Anmeldung/Zuordnung EOG completed): the Grundversorger becomes
    // the supplier of record — §38 EnWG Ersatzversorgung, eog_seit anchors
    // the 3-month maximum (may be retroactive).
    transition!(
        pool,
        begin_eog_supply_tx(
            &m,
            TENANT,
            "9922222222222",
            "9900000000001",
            mako_markt::repository::LieferStatus::Ersatzversorgung,
            Some(time::macros::date!(2026 - 11 - 15)),
            Some(uuid::Uuid::new_v4()),
        )
    );
    let eog = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(eog.lieferstatus.to_string(), "Ersatzversorgung");
    assert_eq!(eog.lf_mp_id(), Some("9922222222222"));
    assert_eq!(eog.eog_seit, Some(time::macros::date!(2026 - 11 - 15)));

    // A regular switch confirmation ends the fallback supply and clears
    // the §38 clock.
    let switch = uuid::Uuid::new_v4();
    announce(&pool, &m, "9911111111111", date!(2027 - 01 - 01), switch).await;
    transition!(
        pool,
        confirm_supply_tx(&m, TENANT, None, Some(switch), None, &[])
    );
    let back = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(back.lieferstatus.to_string(), "Beliefert");
    assert!(
        back.eog_seit.is_none(),
        "confirm_supply_tx clears the §38 clock"
    );

    // Every transition left a history row.
    let hist_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM versorgungsstatus_history WHERE malo_id = $1 AND tenant = $2",
    )
    .bind(MALO)
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        hist_count >= 6,
        "announce+confirm+end+eog+announce+confirm each recorded, got {hist_count}"
    );
}

// ── The preisblatt read path (no `tenant` column — matches the fixed query) ────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn preisblatt_is_read_by_nb_mp_id_without_a_tenant_column() {
    let (pool, _pg) = crate::test_pool().await;
    sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, data)
         VALUES ('9900000000001', '2026-01-01', '{\"_typ\":\"PREISBLATTNETZNUTZUNG\"}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("insert preisblatt");

    // An expired sheet and an open-started one for a second NB.
    sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, valid_to, data)
         VALUES ('9900000000002', '2024-01-01', '2025-01-01', '{}'::jsonb),
                ('9900000000003', NULL, NULL, '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("insert more preisblaetter");

    // The corrected get_preisblatt query shape: no `tenant`, column is `data`,
    // half-open validity window, NULL valid_from = open-started.
    let q = r"SELECT id, valid_from, data
              FROM preisblaetter
              WHERE nb_mp_id = $1
                AND (valid_from IS NULL OR valid_from <= $2)
                AND (valid_to   IS NULL OR valid_to   >  $2)
              ORDER BY valid_from DESC NULLS LAST LIMIT 1";
    let at = time::macros::date!(2026 - 06 - 01);
    type Row = Option<(uuid::Uuid, Option<time::Date>, serde_json::Value)>;

    let row: Row = sqlx::query_as(q)
        .bind("9900000000001")
        .bind(at)
        .fetch_optional(&pool)
        .await
        .expect("the query must run — the old `WHERE tenant=$1` referenced a missing column");
    assert!(row.is_some(), "the price sheet is found by nb_mp_id");

    let expired: Row = sqlx::query_as(q)
        .bind("9900000000002")
        .bind(at)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(expired.is_none(), "an expired sheet is not returned");

    let open_started: Row = sqlx::query_as(q)
        .bind("9900000000003")
        .bind(at)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(
        open_started.is_some(),
        "an open-started sheet (valid_from IS NULL) still matches"
    );
}

// ── Ingest is one transaction: marker + projection + outbox ───────────────────

/// A failing derivation must leave nothing behind — no idempotency marker, no
/// projection row, no outbox entry — so makod's redelivery can repair it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_rolled_back_ingest_leaves_neither_marker_nor_projection_nor_outbox() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let event_id = uuid::Uuid::new_v4().to_string();
    let mut tx = pool.begin().await.unwrap();

    sqlx::query("INSERT INTO processed_events (event_id, tenant, sender, source, body_digest) VALUES ($1, $2, 'makod', '/makod/test', sha256('fixture'::bytea))")
        .bind(&event_id)
        .bind(TENANT)
        .execute(&mut *tx)
        .await
        .expect("marker");

    // The handler rolls this transaction back on any derivation / enqueue
    // failure; the rollback below stands in for that failure.
    let evts = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_INITIATED,
        Some(55001),
        &serde_json::json!({
            "malo_id":      MALO,
            "new_supplier": "9911111111111",
            "process_date": "2026-10-01",
            "nb_mp_id":     "9900000000001",
        }),
        Some(uuid::Uuid::new_v4()),
    )
    .await
    .expect("derivation");
    // Every transition announces itself. Until this was wired, the whole
    // EDIFACT-driven lifecycle emitted nothing and only the REST upsert did.
    assert_eq!(evts.len(), 1, "an announce emits versorgung.changed");
    assert_eq!(evts[0].ce_type, mako_events::markt::VERSORGUNG_CHANGED);
    assert_eq!(
        evts[0].extensions.marktsparte.as_deref(),
        Some("STROM"),
        "55001 is a Strom PID, so the sparten subscription filter can match it"
    );
    assert_eq!(
        evts[0].data.get("lf_mp_id_next").and_then(|v| v.as_str()),
        Some("9911111111111"),
        "the announced future Lieferant is carried on the event"
    );
    marktd::outbox::enqueue(
        &mut tx,
        &marktd::events::markt_event(
            TENANT,
            mako_events::mako::PROCESS_INITIATED,
            MALO.to_owned(),
            serde_json::json!({}),
            Default::default(),
        ),
    )
    .await
    .expect("enqueue");
    tx.rollback().await.unwrap();

    let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM processed_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM versorgungsstatus")
        .fetch_one(&pool)
        .await
        .unwrap();
    let log: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (markers, rows, log),
        (0, 0, 0),
        "a rolled-back ingest is invisible in all three tables"
    );
}

/// The EoG derivation resolves the NB's pre-deposited default Bilanzkreis, writes
/// `eog_seit` (which the history snapshot must carry) and returns the
/// `eog-begonnen` event for the caller to enqueue on the same transaction.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn eog_derivation_resolves_the_default_bilanzkreis_and_snapshots_eog_seit() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    sqlx::query(
        "INSERT INTO grundversorger (tenant, nb_mp_id, sparte, gv_mp_id, default_bilanzkreis)
         VALUES ($1, '9900000000001', 'STROM', '9922222222222', 'BK-DEFAULT-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed grundversorger");

    let mut tx = pool.begin().await.unwrap();
    let evts = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55013),
        &serde_json::json!({
            "malo_id":      MALO,
            "new_supplier": "9922222222222",
            "nb_mp_id":     "9900000000001",
            "process_date": "20261115",
        }),
        Some(uuid::Uuid::new_v4()),
    )
    .await
    .expect("derivation");
    tx.commit().await.unwrap();

    assert_eq!(evts.len(), 2, "eog-begonnen plus versorgung.changed");
    let begonnen = &evts[0];
    assert_eq!(
        begonnen.ce_type,
        mako_events::markt::VERSORGUNG_EOG_BEGONNEN
    );
    assert_eq!(
        begonnen.data.get("bilanzkreis").and_then(|v| v.as_str()),
        Some("BK-DEFAULT-1"),
        "the NB's deposited default BK is resolved, not null"
    );
    assert_eq!(
        begonnen.data.get("sparte").and_then(|v| v.as_str()),
        Some("STROM"),
        "processd keys its EoG case log on this; without it every Gas case \
         was recorded as Strom"
    );
    assert_eq!(evts[1].ce_type, mako_events::markt::VERSORGUNG_CHANGED);
    assert_eq!(
        evts[1].data.get("lieferstatus").and_then(|v| v.as_str()),
        Some("Ersatzversorgung"),
        "versorgung.changed reports the state the transition produced"
    );

    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let rec = vs.find(&malo(), TENANT).await.unwrap().expect("row");
    assert_eq!(rec.lieferstatus.to_string(), "Ersatzversorgung");
    assert_eq!(rec.eog_seit, Some(time::macros::date!(2026 - 11 - 15)));

    // The history snapshot carries eog_seit, so ?at= reconstructs the §38 clock.
    let at = vs
        .find_at(&malo(), TENANT, time::macros::date!(2099 - 01 - 01))
        .await
        .unwrap()
        .expect("history row");
    assert_eq!(at.eog_seit, rec.eog_seit);
    assert_eq!(
        at.version, rec.version,
        "history records the actual version"
    );
}

// ── Per-MeLo dated MSB timeline (WiM Teil 2 UC 4.1.1) ─────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn melo_msb_timeline_resolves_the_responsible_msb_at_a_past_date() {
    use marktd::pg::PgMeloMsbRepository;
    use time::macros::date;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900000000002";
    let melo = "DE0001112223334445556667778889990";

    // The FK requires the MeLo to exist.
    sqlx::query("INSERT INTO melo (melo_id, data) VALUES ($1, '{}'::jsonb)")
        .bind(melo)
        .execute(&pool)
        .await
        .expect("seed melo");

    let repo = PgMeloMsbRepository::new(pool.clone());

    // MSB-A from 2024-01-01, then MSB-B from 2025-06-01 (closes A).
    repo.assign_msb_with(
        tenant,
        melo,
        "9900000000010",
        date!(2024 - 01 - 01),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("assign A");
    repo.assign_msb_with(
        tenant,
        melo,
        "9900000000011",
        date!(2025 - 06 - 01),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("assign B");

    // Point-in-time resolution.
    assert_eq!(
        repo.find_msb_at(tenant, melo, date!(2024 - 06 - 01))
            .await
            .unwrap()
            .as_deref(),
        Some("9900000000010"),
        "mid-2024 → MSB-A"
    );
    assert_eq!(
        repo.find_msb_at(tenant, melo, date!(2025 - 07 - 01))
            .await
            .unwrap()
            .as_deref(),
        Some("9900000000011"),
        "mid-2025 → MSB-B"
    );
    assert_eq!(
        repo.find_msb_at(tenant, melo, date!(2025 - 06 - 01))
            .await
            .unwrap()
            .as_deref(),
        Some("9900000000011"),
        "the switch date itself → MSB-B (valid_from inclusive)"
    );
    assert!(
        repo.find_msb_at(tenant, melo, date!(2023 - 01 - 01))
            .await
            .unwrap()
            .is_none(),
        "before any assignment → none"
    );

    // History is newest-first with the older row closed at the switch date.
    let hist = repo.history(tenant, melo).await.unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].msb_mp_id, "9900000000011");
    assert!(
        hist[0].valid_to.is_none(),
        "current assignment is open-ended"
    );
    assert_eq!(hist[1].msb_mp_id, "9900000000010");
    assert_eq!(hist[1].valid_to, Some(date!(2025 - 06 - 01)));
}

// ── BO4E Bilanzierung — first-class temporal resource (BO #3) ─────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn bilanzierung_temporal_resource_resolves_by_point_in_time() {
    use mako_markt::repository::BilanzierungRecord;
    use marktd::pg::PgBilanzierungRepository;
    use time::macros::datetime;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900000000002";
    let malo = "51238696012";

    let mk = |beginn, ende, bk: &str| BilanzierungRecord {
        malo_id: malo.to_owned(),
        bilanzierungsbeginn: beginn,
        bilanzierungsende: ende,
        bilanzkreis: Some(bk.to_owned()),
        aggregationsverantwortung: Some("VNB".to_owned()),
        abwicklungsmodell: Some("MODELL_1".to_owned()),
        aggregationszustaendigkeit: Some("VERTEILNETZBETREIBER".to_owned()),
        prognosegrundlage: Some("SLP".to_owned()),
        fallgruppenzuordnung: None,
        data: serde_json::json!({
            "_typ": "BILANZIERUNG",
            "marktlokationsId": malo,
            "bilanzierungsbeginn": beginn.format(&time::format_description::well_known::Rfc3339).unwrap(),
            "bilanzkreis": bk,
        }),
        bo4e_version: mako_markt::bo4e::schema_version(),
        tenant: tenant.to_owned(),
        updated_at: time::OffsetDateTime::now_utc(),
    };

    let repo = PgBilanzierungRepository::new(pool.clone());
    let mut group = mk(datetime!(2024-01-01 00:00 UTC), None, "THE0BFH000000001");
    assert!(matches!(
        repo.upsert(&group).await,
        Err(mako_markt::error::MdmError::Unprocessable { .. })
    ));
    sqlx::query("INSERT INTO malo (malo_id, sparte, data) VALUES ($1, 'STROM', '{}'::jsonb)")
        .bind(malo)
        .execute(&pool)
        .await
        .unwrap();
    for invalid in ["THE0BFH000000001", "invalid", " "] {
        group.bilanzkreis = Some(invalid.into());
        group.data["bilanzkreis"] = invalid.into();
        assert!(matches!(
            repo.upsert(&group).await,
            Err(mako_markt::error::MdmError::Unprocessable { .. })
        ));
    }
    assert!(repo.history(tenant, malo).await.unwrap().is_empty());
    // BK "A" valid 2024-01-01 .. 2025-06-01, then BK "B" open-ended.
    repo.upsert(&mk(
        datetime!(2024-01-01 00:00 UTC),
        Some(datetime!(2025-06-01 00:00 UTC)),
        "11YN-0000-0001-Q",
    ))
    .await
    .expect("upsert A");
    repo.upsert(&mk(
        datetime!(2025-06-01 00:00 UTC),
        None,
        "11XMAKO-BK-0002F",
    ))
    .await
    .expect("upsert B");

    async fn bk_at(
        repo: &PgBilanzierungRepository,
        tenant: &str,
        malo: &str,
        dt: time::OffsetDateTime,
    ) -> Option<String> {
        repo.find_at(tenant, malo, dt)
            .await
            .unwrap()
            .and_then(|r| r.bilanzkreis)
    }
    assert_eq!(
        bk_at(&repo, tenant, malo, datetime!(2024-06-01 00:00 UTC))
            .await
            .as_deref(),
        Some("11YN-0000-0001-Q")
    );
    assert_eq!(
        bk_at(&repo, tenant, malo, datetime!(2025-07-01 00:00 UTC))
            .await
            .as_deref(),
        Some("11XMAKO-BK-0002F")
    );
    assert_eq!(
        bk_at(&repo, tenant, malo, datetime!(2025-06-01 00:00 UTC))
            .await
            .as_deref(),
        Some("11XMAKO-BK-0002F"),
        "the switch instant resolves to the newer Bilanzierung (beginn inclusive)"
    );
    assert!(
        bk_at(&repo, tenant, malo, datetime!(2023-01-01 00:00 UTC))
            .await
            .is_none(),
        "before any Bilanzierung → none"
    );

    // Re-upsert on the same beginn overwrites (idempotent natural key).
    repo.upsert(&mk(
        datetime!(2025-06-01 00:00 UTC),
        None,
        "11XMAKO-BK-0003D",
    ))
    .await
    .expect("re-upsert B");
    let hist = repo.history(tenant, malo).await.unwrap();
    assert_eq!(hist.len(), 2, "still two rows after same-key re-upsert");
    assert_eq!(hist[0].bilanzkreis.as_deref(), Some("11XMAKO-BK-0003D"));
    assert_eq!(
        hist[1].bilanzierungsende,
        Some(datetime!(2025-06-01 00:00 UTC))
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn bilanzierung_write_derives_the_malo_fallgruppe_column() {
    use mako_markt::repository::BilanzierungRecord;
    use marktd::pg::PgBilanzierungRepository;
    use time::macros::datetime;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900000000002";
    let malo = "51238696012";

    // The MaLo (Marktlokation) must exist for the derive to land.
    sqlx::query("INSERT INTO malo (malo_id, sparte, data) VALUES ($1, 'GAS', '{}'::jsonb)")
        .bind(malo)
        .execute(&pool)
        .await
        .expect("seed malo");

    let repo = PgBilanzierungRepository::new(pool.clone());
    // A currently-effective Bilanzierung carrying the GaBi Fallgruppe.
    repo.upsert(&BilanzierungRecord {
        malo_id: malo.to_owned(),
        bilanzierungsbeginn: datetime!(2024-01-01 00:00 UTC),
        bilanzierungsende: None,
        bilanzkreis: Some("THE0BFH000000001".to_owned()),
        aggregationsverantwortung: Some("VNB".to_owned()),
        abwicklungsmodell: Some("MODELL_1".to_owned()),
        aggregationszustaendigkeit: Some("VERTEILNETZBETREIBER".to_owned()),
        prognosegrundlage: Some("SLP".to_owned()),
        fallgruppenzuordnung: Some("GABI_RLM_MIT_TAGESBAND".to_owned()),
        data: serde_json::json!({"_typ": "BILANZIERUNG", "marktlokationsId": malo}),
        bo4e_version: mako_markt::bo4e::schema_version(),
        tenant: tenant.to_owned(),
        updated_at: time::OffsetDateTime::now_utc(),
    })
    .await
    .expect("upsert");

    // The authoritative Bilanzierung derived the denormalised malo column.
    let fg: Option<String> = sqlx::query_scalar("SELECT fallgruppe FROM malo WHERE malo_id = $1")
        .bind(malo)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        fg.as_deref(),
        Some("GABI_RLM_MIT_TAGESBAND"),
        "writing a currently-effective Bilanzierung derives malo.fallgruppe"
    );

    // A NOT-yet-effective (future) Bilanzierung must NOT overwrite the current value.
    repo.upsert(&BilanzierungRecord {
        malo_id: malo.to_owned(),
        bilanzierungsbeginn: datetime!(2099-01-01 00:00 UTC),
        bilanzierungsende: None,
        bilanzkreis: None,
        aggregationsverantwortung: None,
        abwicklungsmodell: None,
        aggregationszustaendigkeit: None,
        prognosegrundlage: None,
        fallgruppenzuordnung: Some("GABI_RLM_OHNE_TAGESBAND".to_owned()),
        data: serde_json::json!({"_typ": "BILANZIERUNG"}),
        bo4e_version: mako_markt::bo4e::schema_version(),
        tenant: tenant.to_owned(),
        updated_at: time::OffsetDateTime::now_utc(),
    })
    .await
    .expect("upsert future");
    let fg2: Option<String> = sqlx::query_scalar("SELECT fallgruppe FROM malo WHERE malo_id = $1")
        .bind(malo)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        fg2.as_deref(),
        Some("GABI_RLM_MIT_TAGESBAND"),
        "a future-dated Bilanzierung does not touch the current derived value"
    );

    // An OLDER overlapping record is currently-effective by its own window but
    // loses `find_at`'s ordering — it must not clobber the derived cache.
    repo.upsert(&BilanzierungRecord {
        malo_id: malo.to_owned(),
        bilanzierungsbeginn: datetime!(2023-01-01 00:00 UTC),
        bilanzierungsende: None,
        bilanzkreis: None,
        aggregationsverantwortung: None,
        abwicklungsmodell: None,
        aggregationszustaendigkeit: None,
        prognosegrundlage: None,
        fallgruppenzuordnung: Some("GABI_RLM_OHNE_TAGESBAND".to_owned()),
        data: serde_json::json!({"_typ": "BILANZIERUNG"}),
        bo4e_version: mako_markt::bo4e::schema_version(),
        tenant: tenant.to_owned(),
        updated_at: time::OffsetDateTime::now_utc(),
    })
    .await
    .expect("upsert older overlapping");
    let fg3: Option<String> = sqlx::query_scalar("SELECT fallgruppe FROM malo WHERE malo_id = $1")
        .bind(malo)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        fg3.as_deref(),
        Some("GABI_RLM_MIT_TAGESBAND"),
        "the derived cache follows find_at, not the row just written"
    );
}
// ── Optimistic concurrency is enforced in SQL, not read-then-write ────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn two_puts_with_the_same_if_match_cannot_both_win() {
    use mako_markt::domain::Sparte;
    use marktd::pg::PgMaloRepository;

    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMaloRepository::new(pool.clone());
    let m = malo();
    let data: rubo4e::current::Marktlokation =
        serde_json::from_value(serde_json::json!({"_typ": "MARKTLOKATION"}))
            .expect("valid BO4E Marktlokation");

    let v1 = repo
        .upsert(&m, Sparte::Strom, &data, vec![], None, "v202607.0.0")
        .await
        .expect("create");
    assert_eq!(v1, 1);

    let v2 = repo
        .upsert(&m, Sparte::Strom, &data, vec![], Some(v1), "v202607.0.0")
        .await
        .expect("first If-Match write wins");
    assert_eq!(v2, 2, "the returned version is the one actually stored");

    let conflict = repo
        .upsert(&m, Sparte::Strom, &data, vec![], Some(v1), "v202607.0.0")
        .await;
    assert!(
        matches!(
            conflict,
            Err(mako_markt::error::MdmError::VersionConflict { .. })
        ),
        "the second writer with the stale If-Match is rejected, not silently applied"
    );
}

// ── A backdated MSB correction leaves exactly one open assignment ─────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_backdated_msb_assignment_does_not_leave_two_open_rows() {
    use marktd::pg::PgMeloMsbRepository;
    use time::macros::date;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900000000002";
    let melo = "DE0001112223334445556667778889990";
    sqlx::query("INSERT INTO melo (melo_id, data) VALUES ($1, '{}'::jsonb)")
        .bind(melo)
        .execute(&pool)
        .await
        .expect("seed melo");

    let repo = PgMeloMsbRepository::new(pool.clone());
    repo.assign_msb_with(
        tenant,
        melo,
        "9900000000011",
        date!(2025 - 06 - 01),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("current assignment");
    // Backdated correction: an earlier assignment arrives late.
    repo.assign_msb_with(
        tenant,
        melo,
        "9900000000010",
        date!(2024 - 01 - 01),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("backdated assignment");

    let hist = repo.history(tenant, melo).await.unwrap();
    assert_eq!(
        hist.iter().filter(|z| z.valid_to.is_none()).count(),
        1,
        "only the latest assignment stays open"
    );
    assert_eq!(
        hist.iter()
            .find(|z| z.msb_mp_id == "9900000000010")
            .unwrap()
            .valid_to,
        Some(date!(2025 - 06 - 01)),
        "the backdated row ends where the later one starts"
    );
    assert_eq!(
        repo.find_msb_at(tenant, melo, date!(2024 - 06 - 01))
            .await
            .unwrap()
            .as_deref(),
        Some("9900000000010"),
    );
    assert_eq!(
        repo.find_msb_at(tenant, melo, date!(2025 - 07 - 01))
            .await
            .unwrap()
            .as_deref(),
        Some("9900000000011"),
    );
}

// ── WiM: the Zuordnung is constitutive, the Anmeldebestätigung is not ─────────

/// The MSB timeline moves on IFTSTA **21012**, from the date the Gesamtvorgang
/// reported — not on the Anmeldebestätigung 55043, which WiM Strom Teil 1
/// Kap. 2.3.2 Nr. 2 calls *vorläufig*.
///
/// Deriving the assignment from 55043 would move the Messlokation up to nine
/// Werktage early (the Realisierungskorridor), and would move it at all in the
/// case where the Gesamtvorgang later fails — which Kap. 2.3.2 Nr. 7 answers by
/// leaving the MSBA in place.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_msb_zuordnung_follows_the_gesamtvorgang_not_the_anmeldebestaetigung() {
    use marktd::handlers::event_ingest::derive_msb_zuordnung;
    use marktd::pg::PgMeloMsbRepository;

    let (pool, _pg) = crate::test_pool().await;
    let repo = PgMeloMsbRepository::new(pool.clone());
    let melo = "DE0000000001234567890000000000001";
    let msba = "9900000000001";
    let msbn = "4012345000023";

    sqlx::query("INSERT INTO melo (melo_id, data) VALUES ($1, $2)")
        .bind(melo)
        .bind(serde_json::json!({ "messlokationsId": melo }))
        .execute(&pool)
        .await
        .expect("seed MeLo");

    // The MSBA holds the Messlokation.
    repo.assign_msb_with(
        TENANT,
        melo,
        msba,
        time::macros::date!(2024 - 01 - 01),
        marktd::pg::MsbDetails::default(),
    )
    .await
    .expect("initial assignment");

    let mut tx = pool.begin().await.expect("begin");

    // The vorläufige Anmeldebestätigung changes nothing.
    derive_msb_zuordnung(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_043),
        &serde_json::json!({
            "melo_id":   melo,
            "msb_mp_id": msbn,
            "zuordnungsbeginn": "2026-06-01",
        }),
        (
            uuid::Uuid::new_v4(),
            time::macros::datetime!(2026-06-01 08:00 UTC),
        ),
    )
    .await
    .expect("55043 is not a Zuordnung");

    // …and neither does a 21012 that names no date: without one there is no
    // day to assign from, and today would silently disagree with the market.
    derive_msb_zuordnung(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(21_012),
        &serde_json::json!({ "melo_id": melo, "msb_mp_id": msbn }),
        (
            uuid::Uuid::new_v4(),
            time::macros::datetime!(2026-06-01 08:00 UTC),
        ),
    )
    .await
    .expect("a dateless 21012 is recorded, not applied");

    tx.commit().await.expect("commit");
    assert_eq!(
        repo.find_msb_at(TENANT, melo, time::macros::date!(2026 - 06 - 15))
            .await
            .expect("find")
            .as_deref(),
        Some(msba),
        "only IFTSTA 21012 with a Zuordnungsbeginn moves the assignment"
    );

    // The Zuordnung itself.
    let origin = (
        uuid::Uuid::new_v4(),
        time::macros::datetime!(2026-06-01 08:00 UTC),
    );
    let mut tx = pool.begin().await.expect("begin");
    derive_msb_zuordnung(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(21_012),
        &serde_json::json!({
            "melo_id":          melo,
            "msb_mp_id":        msbn,
            "zuordnungsbeginn": "2026-06-10",
        }),
        origin,
    )
    .await
    .expect("21012 assigns");
    tx.commit().await.expect("commit");

    let anchored: (time::OffsetDateTime, time::Date) = sqlx::query_as(
        "SELECT known_at,roster_date FROM formula_origins WHERE tenant=$1 AND origin_id=$2",
    )
    .bind(TENANT)
    .bind(origin.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(anchored, (origin.1, time::macros::date!(2026 - 06 - 10)));

    // „Die Zuordnung des MSBA endet entsprechend zu diesem Zeitpunkt."
    assert_eq!(
        repo.find_msb_at(TENANT, melo, time::macros::date!(2026 - 06 - 09))
            .await
            .expect("find")
            .as_deref(),
        Some(msba),
        "the day before the Zuordnungsbeginn still belongs to the MSBA"
    );
    assert_eq!(
        repo.find_msb_at(TENANT, melo, time::macros::date!(2026 - 06 - 10))
            .await
            .expect("find")
            .as_deref(),
        Some(msbn),
        "the MSBN holds the Messlokation from the reported date, 00:00 Uhr"
    );

    // At-least-once delivery: the same event twice is the same timeline.
    let mut tx = pool.begin().await.expect("begin");
    derive_msb_zuordnung(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(21_012),
        &serde_json::json!({
            "melo_id":          melo,
            "msb_mp_id":        msbn,
            "zuordnungsbeginn": "2026-06-10",
        }),
        (
            uuid::Uuid::new_v4(),
            time::macros::datetime!(2026-06-01 08:00 UTC),
        ),
    )
    .await
    .expect("redelivery");
    tx.commit().await.expect("commit");
    let history = repo.history(TENANT, melo).await.expect("history");
    assert_eq!(
        history.len(),
        2,
        "redelivery must not add a row: {history:?}"
    );
}

/// A Zuordnung for a Messlokation `marktd` does not know must not poison the
/// ingest queue: `melo_msb_zuordnungen.melo_id` is a foreign key, so letting
/// the insert fail would roll the whole transaction back — idempotency marker
/// included — and `makod` would redeliver the same event forever.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_zuordnung_for_an_unknown_melo_is_skipped_not_retried_forever() {
    use marktd::handlers::event_ingest::derive_msb_zuordnung;

    let (pool, _pg) = crate::test_pool().await;
    let mut tx = pool.begin().await.expect("begin");
    derive_msb_zuordnung(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(21_012),
        &serde_json::json!({
            "melo_id":          "DE0000000009999999990000000000009",
            "msb_mp_id":        "4012345000023",
            "zuordnungsbeginn": "2026-06-10",
        }),
        (
            uuid::Uuid::new_v4(),
            time::macros::datetime!(2026-06-01 08:00 UTC),
        ),
    )
    .await
    .expect("an unknown MeLo is logged, not an error");
    tx.commit().await.expect("the transaction is still usable");
}

// ── Fall b: the interval a Bestätigung can leave behind ───────────────────────

/// **Fall b opens a § 38 gap the Bestätigung itself announces.**
///
/// `E_0624` `A34` lets the Altlieferant release the Marktlokation *earlier* than
/// the Zuordnungsbeginn the NB then confirms. Neither message states both dates:
/// the LFA's answer states one end and the Anmeldung the other, and this
/// projection is the only place that holds them together. The days in between
/// are supplied by nobody, which is the same fact a Lieferende with no successor
/// produces — so it must reach `processd`'s EoG case log through the same event.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn fall_b_announces_the_uncovered_interval() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let m = malo();
    let origin = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");

    derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_INITIATED,
        Some(55_001),
        &serde_json::json!({
            "malo_id":       m.to_string(),
            "new_supplier":  "9911111111111",
            "grid_operator": "9900000000001",
            "process_date":  "2026-10-01",
        }),
        Some(origin),
    )
    .await
    .expect("55001 announce");

    // The LFA answered `A34` with 15.09.2026; the NB confirms 01.10.2026.
    let evts = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_002),
        &serde_json::json!({
            "malo_id":        m.to_string(),
            "grid_operator":  "9900000000001",
            "process_date":   "20261001",
            "lfa_lieferende": "20260915",
        }),
        Some(origin),
    )
    .await
    .expect("55002 confirm");
    tx.commit().await.expect("commit");

    let gap = evts
        .iter()
        .find(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED)
        .expect("a Fall-b confirmation must announce the interval it leaves");
    // The LFA ends zum 15.09., so the 14.09. is the last supplied day. Half-open
    // the way the Lieferende route reports it: the first unsupplied day, and
    // the day supply resumes.
    assert_eq!(gap.data["gap_from"], "2026-09-15");
    assert_eq!(gap.data["gap_until"], "2026-10-01");
    assert_eq!(gap.data["malo_id"], m.to_string());

    // …and the switch itself still happened.
    let vs = marktd::pg::PgVersorgungsStatusRepository::new(pool.clone());
    let after = vs.find(&m, TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id(), Some("9911111111111"));
}

/// The events the NB's own workflow queues for an Anmeldung 55001 it answers
/// with a Bestätigung 55002, `lfa_lieferende` the Lieferende the Altlieferant
/// answered its Anfrage zur Beendigung der Zuordnung with — as makod's ERP
/// worker delivers them: `(type, makopid, data)`.
fn nb_answers_an_anmeldung(
    lfa_lieferende: Option<&str>,
) -> Vec<(&'static str, u32, serde_json::Value)> {
    let (state, mut events) = nb_receives_anmeldung(55_001, "ZW4", None);
    events.extend(nb_confirms_anmeldung(&state, lfa_lieferende, None).expect("55002 is queued"));
    events
}

type Delivered = (&'static str, u32, serde_json::Value);

fn nb_receives_anmeldung(
    pid: u32,
    ergaenzung: &str,
    prozent: Option<&str>,
) -> (mako_gpke::SupplierChangeState, Vec<Delivered>) {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::{GpkeSupplierChangeWorkflow as W, SupplierChangeCommand, SupplierChangeState};
    let received = W::handle(
        &SupplierChangeState::default(),
        SupplierChangeCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::new(pid).expect("pid"),
            sender: MarktpartnerCode::new("9911111111111"),
            receiver: MarktpartnerCode::new(NB),
            location_id: MaLo::new(MALO),
            document_date: "20260920".to_owned(),
            fixed_term: None,
            process_date: "20261001".to_owned(),
            bilanzierungsgebiet: None,
            bilanzkreis: None,
            bilanzierungsmethode: None,
            fallgruppe: None,
            transaktionsgrund: Some("E01".to_owned()),
            transaktionsgrund_ergaenzung: Some(ergaenzung.to_owned()),
            veraeusserungsform: None,
            tranchengroesse_prozent: prozent.map(str::to_owned),
            vorgangsnummer: None,
            produktpaket_id: Some("1".to_owned()),
            kunde_name: None,
            kunde_namensformat: None,
            message_ref: MessageRef::new("ANM-FALL-B"),
            validation_passed: true,
            validation_errors: vec![],
        },
    )
    .expect("the Anmeldung is received");
    let state = received
        .events
        .iter()
        .fold(SupplierChangeState::default(), W::apply);
    (state, as_delivered(received.outbox))
}

fn nb_confirms_anmeldung(
    state: &mako_gpke::SupplierChangeState,
    lfa_lieferende: Option<&str>,
    tranche: Option<mako_gpke::wechselprozesse::ConfirmedTranche>,
) -> Result<Vec<Delivered>, mako_engine::error::WorkflowError> {
    use mako_engine::workflow::Workflow as _;
    let mut antwort = mako_gpke::LfAntwort::zustimmung("A51", "E_0623");
    antwort.tranche = tranche.map(Box::new);
    let answered = mako_gpke::GpkeSupplierChangeWorkflow::handle(
        state,
        mako_gpke::SupplierChangeCommand::SendAntwort {
            antwort,
            obligations: vec![],
            displacements: None,
            lfa_lieferende: lfa_lieferende.map(ToOwned::to_owned),
        },
    )?;
    Ok(as_delivered(answered.outbox))
}

/// **Fall b, end to end.** The NB confirms the LFN's Zuordnungsbeginn
/// 01.10.2026 after the LFA released on 15.09.2026 (`E_0624` `A34`, EBD 4.3
/// Kap. 6.6.3, S. 82; GPKE Teil 2 Kap. 2.1.2 Nr. 4, S. 21): the completion the
/// NB's own workflow queues for its 55002 opens the § 38 gap 16.09.–01.10.
/// The date reaches marktd only through that notification — the 55002 has no
/// segment for it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_nbs_55002_in_fall_b_opens_the_gap() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let origin = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");
    let mut gaps = Vec::new();
    let events = nb_answers_an_anmeldung(Some("20260915"));
    assert!(
        events
            .iter()
            .any(|(t, pid, _)| *t == mako_events::mako::PROCESS_COMPLETED && *pid == 55_002),
        "the 55002 queues its completion: {events:#?}"
    );
    for (ce_type, pid, data) in events {
        let evts = derive_supply_state(&mut tx, TENANT, ce_type, Some(pid), &data, Some(origin))
            .await
            .expect("derive");
        gaps.extend(
            evts.into_iter()
                .filter(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED),
        );
    }
    tx.commit().await.expect("commit");
    assert_eq!(gaps.len(), 1, "one interval, announced once");
    assert_eq!(gaps[0].data["gap_from"], "2026-09-15");
    assert_eq!(gaps[0].data["gap_until"], "2026-10-01");

    // The Bestätigung made the LFN the supplier of record.
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let after = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id(), Some("9911111111111"));
}

/// Without a Fall-b date the same answer opens no gap.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_nbs_ordinary_55002_opens_no_gap() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let mut tx = pool.begin().await.expect("begin");
    let origin = uuid::Uuid::new_v4();
    for (ce_type, pid, data) in nb_answers_an_anmeldung(None) {
        let evts = derive_supply_state(&mut tx, TENANT, ce_type, Some(pid), &data, Some(origin))
            .await
            .expect("derive");
        assert!(
            !evts
                .iter()
                .any(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED),
            "{pid}"
        );
    }
    tx.commit().await.expect("commit");
}

/// An ordinary confirmation announces no gap: the LFA released exactly at the
/// Zuordnungsbeginn, so there is no uncovered day to open a § 38 case for.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_ordinary_confirmation_announces_no_gap() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let m = malo();
    let origin = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin");

    derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_INITIATED,
        Some(55_001),
        &serde_json::json!({
            "malo_id":       m.to_string(),
            "new_supplier":  "9911111111111",
            "grid_operator": "9900000000001",
            "process_date":  "2026-10-01",
        }),
        Some(origin),
    )
    .await
    .expect("55001 announce");

    for payload in [
        // No Fall-b date at all.
        serde_json::json!({ "malo_id": m.to_string(), "process_date": "20261001" }),
        // A release on the day before the Zuordnungsbeginn covers every day:
        // the first unsupplied day would be the Zuordnungsbeginn itself.
        serde_json::json!({
            "malo_id":        m.to_string(),
            "process_date":   "20261001",
            "lfa_lieferende": "20260930",
        }),
    ] {
        let evts = derive_supply_state(
            &mut tx,
            TENANT,
            mako_events::mako::PROCESS_COMPLETED,
            Some(55_002),
            &payload,
            Some(origin),
        )
        .await
        .expect("55002 confirm");
        assert!(
            !evts
                .iter()
                .any(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED),
            "no interval is uncovered, so nothing may be announced: {payload}"
        );
    }
    tx.commit().await.expect("commit");
}

// ── Conservation: the Tranchen of a Marktlokation sum to at most the whole ────
//
// `prozent` is bounded per assignment; the *set* is bounded by a constraint
// trigger, because nothing downstream can tell an over-allocated split from a
// real one: `E_0623` Prüfschritt 530 („verbleibt ein Anteil im Bilanzkreis des
// Netzbetreibers?") reads the remainder as a fact about the Marktlokation.

/// One Tranche of a Marktlokation.
fn tranche(lf: &str, prozent: &str, tranche_id: &str, status: ZuordnungsStatus) -> LfZuordnung {
    LfZuordnung {
        lf_mp_id: lf.to_owned(),
        prozent: prozent.parse().expect("valid share"),
        tranche_id: Some(tranche_id.to_owned()),
        status,
        zuordnungsbeginn: Some(date!(2026 - 10 - 01)),
        zuordnungsende: None,
        received_at: None,
        process_id: None,
    }
}

/// A whole-Marktlokation record carrying exactly `zuordnungen`.
fn record(zuordnungen: Vec<LfZuordnung>) -> VersorgungsStatusRecord {
    VersorgungsStatusRecord {
        unmeasured_applications: vec![],
        malo_id: malo(),
        lieferstatus: LieferStatus::Beliefert,
        zuordnungen,
        lieferende: None,
        msb_mp_id: None,
        nb_mp_id: NB.to_owned(),
        eog_seit: None,
        last_process_id: None,
        updated_at: time::OffsetDateTime::now_utc(),
        tenant: TENANT.to_owned(),
        version: 0,
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tranchen_split_beyond_the_whole_is_refused() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());

    let err = vs
        .upsert(
            record(vec![
                tranche("9911111111111", "60", "T1", ZuordnungsStatus::Aktiv),
                tranche("9922222222222", "60", "T2", ZuordnungsStatus::Aktiv),
            ]),
            None,
        )
        .await
        .expect_err("120 % of a Marktlokation cannot be assigned");

    // A bad request, not an outage: the caller has to see which invariant it
    // broke, and a 500 would send an operator looking at the database instead.
    assert!(
        matches!(&err, mako_markt::error::MdmError::Unprocessable { reason }
                 if reason.contains("lf_zuordnung_sums_to_the_whole")),
        "the over-allocation must surface as an unprocessable request: {err:?}"
    );

    // And nothing was written: the refused statement took the whole
    // transaction with it.
    assert!(
        vs.find(&malo(), TENANT).await.expect("find").is_none()
            || vs
                .find(&malo(), TENANT)
                .await
                .expect("find")
                .expect("row")
                .zuordnungen
                .is_empty(),
        "a refused split must leave no assignment behind"
    );
}

/// GPKE Teil 1 Kap. 3.2.1.5: „Der Prozentsatz einer Tranche ist immer größer 0%
/// und kleiner als 100%." A named Tranche holding the whole Marktlokation is
/// Geschäftsvorfall 1 wearing a Tranchen-ID, and it makes `E_0623` Prüfschritt
/// 530 read a remainder of zero on a Marktlokation that was never split.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tranche_holding_the_whole_marktlokation_is_refused() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());

    let err = vs
        .upsert(
            record(vec![tranche(
                "9911111111111",
                "100",
                "T1",
                ZuordnungsStatus::Aktiv,
            )]),
            None,
        )
        .await
        .expect_err("a Tranche is always less than the whole Marktlokation");
    assert!(
        matches!(&err, mako_markt::error::MdmError::Unprocessable { reason }
                 if reason.contains("lf_zuordnung_tranche_unter_100")),
        "the refusal must name the invariant: {err:?}"
    );
}

/// The untranchierte case is the 100 % one, and it stays writable.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_untranchierte_marktlokation_still_holds_the_whole() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());

    vs.upsert(
        record(vec![LfZuordnung {
            lf_mp_id: "9911111111111".to_owned(),
            prozent: "100".parse().expect("valid share"),
            tranche_id: None,
            status: ZuordnungsStatus::Aktiv,
            zuordnungsbeginn: Some(date!(2026 - 10 - 01)),
            zuordnungsende: None,
            received_at: None,
            process_id: None,
        }]),
        None,
    )
    .await
    .expect("an untranchierte Marktlokation is held in full");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn tranchen_up_to_the_whole_are_accepted() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());

    vs.upsert(
        record(vec![
            tranche("9911111111111", "60", "T1", ZuordnungsStatus::Aktiv),
            tranche("9922222222222", "40", "T2", ZuordnungsStatus::Aktiv),
        ]),
        None,
    )
    .await
    .expect("a split that sums to the whole is the ordinary tranchierte case");

    // The partial split is equally ordinary — the remainder is what `E_0623`
    // Prüfschritt 530 leaves in the Bilanzkreis des Netzbetreibers, and it is a
    // fact about the market rather than a missing assignment.
    let v = vs
        .find(&malo(), TENANT)
        .await
        .expect("find")
        .expect("row")
        .version;
    vs.upsert(
        record(vec![
            tranche("9911111111111", "60", "T1", ZuordnungsStatus::Aktiv),
            tranche("9922222222222", "30", "T2", ZuordnungsStatus::Aktiv),
        ]),
        Some(v),
    )
    .await
    .expect("a remainder in the NB's Bilanzkreis is not an over-allocation");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn competing_announcements_are_not_an_over_allocation() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());

    // Two suppliers have each announced the whole Marktlokation. That state is
    // what `E_0622` Prüfschritt 70 refuses with `A06` „Andere Anmeldung in
    // Bearbeitung" and what 55038 / 44038 „Aufhebung einer zukünftigen
    // Zuordnung" addresses — both decisions need the competing announcement to
    // exist, so the constraint must not reach across `status`.
    vs.upsert(
        record(vec![
            LfZuordnung::ganz("9911111111111", ZuordnungsStatus::Angekuendigt),
            LfZuordnung::ganz("9922222222222", ZuordnungsStatus::Angekuendigt),
        ]),
        None,
    )
    .await
    .expect("two competing announcements are a normal state");

    // The incumbent's running 100 % alongside them is normal too: a switch has
    // one Aktiv and one Angekuendigt row throughout its whole window.
    let v = vs
        .find(&malo(), TENANT)
        .await
        .expect("find")
        .expect("row")
        .version;
    vs.upsert(
        record(vec![
            LfZuordnung::ganz("9933333333333", ZuordnungsStatus::Aktiv),
            LfZuordnung::ganz("9911111111111", ZuordnungsStatus::Angekuendigt),
            LfZuordnung::ganz("9922222222222", ZuordnungsStatus::Angekuendigt),
        ]),
        Some(v),
    )
    .await
    .expect("a running assignment beside two announcements is the switch itself");
}

/// The GNB's own GeLi Gas workflow, receiving the LFN's Anmeldung 44001 and
/// answering it `accepted` with `code` — the `(type, makopid, data)` it
/// queues for the ERP worker.
fn gnb_answers_a_gas_anmeldung(
    accepted: bool,
    code: &str,
) -> Vec<(&'static str, u32, serde_json::Value)> {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::lieferbeginn::{
        GasSupplierChangeCommand, GasSupplierChangeState, GeliGasSupplierChangeWorkflow as W,
    };
    let received = W::handle(
        &GasSupplierChangeState::default(),
        GasSupplierChangeCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::new(44_001).expect("pid"),
            sender: MarktpartnerCode::new(GAS_LFN),
            receiver: MarktpartnerCode::new(GAS_GNB),
            malo_id: MaLo::new(MALO),
            document_date: "20260920".to_owned(),
            process_date: "20261001".to_owned(),
            message_ref: MessageRef::new("ANM-GAS"),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::OffsetDateTime::now_utc(),
            bilanzierungsmethode: None,
            vorgang: Box::default(),
            fallgruppe: None,
            gasqualitaet: None,
        },
    )
    .expect("the 44001 is received");
    let state = received
        .events
        .iter()
        .fold(GasSupplierChangeState::default(), W::apply);
    let answered = W::handle(
        &state,
        GasSupplierChangeCommand::SendAntwort {
            bilanzierungsbeginn: None,
            beendigung: None,
            accepted,
            antwort_code: code.to_owned(),
            antwort_ebd: Some("E_3005".to_owned()),
            bemerkung: None,
            obligations: vec![],
            displacements: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
            termin: None,
            kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
            ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
        },
    )
    .expect("the answer is queued");
    as_delivered(received.outbox.into_iter().chain(answered.outbox))
}

/// The LF side of the same deployment receiving the GNB's `response_pid` —
/// what its own workflow queues.
fn lf_receives_the_gas_answer(response_pid: u32) -> Vec<(&'static str, u32, serde_json::Value)> {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::lf_anmeldung::{
        GeliGasLfAnmeldungCommand, GeliGasLfAnmeldungData, GeliGasLfAnmeldungState,
        GeliGasLfAnmeldungWorkflow as W,
    };
    let state = GeliGasLfAnmeldungState::Pending(GeliGasLfAnmeldungData {
        cancellation: None,
        document: mako_geli_gas::lf_anmeldung::GasDocument {
            number: "DOC-1".into(),
            transaction: "TX-1".into(),
        },
        pruefidentifikator: Pruefidentifikator::new(44_001).expect("pid"),
        malo_id: MaLo::new(MALO),
        sender: MarktpartnerCode::new(GAS_LFN),
        receiver: MarktpartnerCode::new(GAS_GNB),
        process_date: "20261001".to_owned(),
    });
    let out = W::handle(
        &state,
        GeliGasLfAnmeldungCommand::HandleAntwort {
            response_pid: Pruefidentifikator::new(response_pid).expect("pid"),
            accepted: true,
            reason: None,
            response_ref: MessageRef::new("GNB-ANTWORT"),
            antwort: None,
        },
    )
    .expect("the LF handles the answer");
    as_delivered(out.outbox)
}

/// The ERP notifications among `outbox`, as makod's ERP worker delivers them.
fn as_delivered(
    outbox: impl IntoIterator<Item = mako_engine::outbox::PendingOutbox>,
) -> Vec<(&'static str, u32, serde_json::Value)> {
    outbox
        .into_iter()
        .filter_map(|o| {
            let ce_type = match o.message_type.as_ref() {
                "ProcessInitiated" => mako_events::mako::PROCESS_INITIATED,
                "ProcessCompleted" => mako_events::mako::PROCESS_COMPLETED,
                _ => return None,
            };
            let pid = o.payload["pid"].as_u64().map(|p| p as u32)?;
            Some((ce_type, pid, o.payload))
        })
        .collect()
}

// DVGW-Codenummern.
const GAS_GNB: &str = "9800357000005";
const GAS_LFN: &str = "9870012345678";

/// Drive `events` through the supply projection on one transaction, returning
/// the `markt` events it derived.
async fn project_all(
    pool: &PgPool,
    events: Vec<(&'static str, u32, serde_json::Value)>,
) -> Vec<marktd::events::MarktEvent> {
    project_from(pool, events, uuid::Uuid::new_v4()).await
}

async fn project_from(
    pool: &PgPool,
    events: Vec<(&'static str, u32, serde_json::Value)>,
    origin: uuid::Uuid,
) -> Vec<marktd::events::MarktEvent> {
    let mut tx = pool.begin().await.expect("begin");
    let mut derived = Vec::new();
    for (ce_type, pid, data) in events {
        derived.extend(
            marktd::handlers::event_ingest::derive_supply_state(
                &mut tx,
                TENANT,
                ce_type,
                Some(pid),
                &data,
                Some(origin),
            )
            .await
            .expect("derive"),
        );
    }
    tx.commit().await.expect("commit");
    derived
}

/// The GNB's own 44002 moves the supplier in its marktd — the answer queues a
/// `ProcessCompleted` as the Strom 55002 does — and in a deployment that is
/// GNB and LF at once the LF side's completion of the same answer moves
/// nothing further: one transition, announced once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gnbs_44002_moves_the_supplier_once() {
    let (pool, _pg) = crate::test_pool().await;
    let gnb = gnb_answers_a_gas_anmeldung(true, "E15");
    assert!(
        gnb.iter()
            .any(|(t, pid, _)| *t == mako_events::mako::PROCESS_COMPLETED && *pid == 44_002),
        "the 44002 queues its completion: {gnb:#?}"
    );
    let (announced, completions): (Vec<_>, Vec<_>) = gnb
        .into_iter()
        .partition(|(t, ..)| *t == mako_events::mako::PROCESS_INITIATED);
    let origin = uuid::Uuid::new_v4();
    project_from(&pool, announced, origin).await;
    let mut derived = project_from(&pool, completions, origin).await;
    derived.extend(project_all(&pool, lf_receives_the_gas_answer(44_002)).await);
    let changed = derived
        .iter()
        .filter(|e| e.ce_type == mako_events::markt::VERSORGUNG_CHANGED)
        .count();
    assert_eq!(changed, 1, "{derived:#?}");
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let after = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id(), Some(GAS_LFN));
}

/// A confirmed withdrawal clears only the Gas order's own pending assignment.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_44023_withdraws_only_the_originating_gas_registration() {
    let (pool, _pg) = crate::test_pool().await;
    let origin = uuid::Uuid::new_v4();
    let initiated = gnb_answers_a_gas_anmeldung(true, "E15")
        .into_iter()
        .filter(|(ty, _, _)| *ty == mako_events::mako::PROCESS_INITIATED)
        .collect();
    assert!(!project_from(&pool, initiated, origin).await.is_empty());
    let cancellation = || {
        vec![(
            mako_events::mako::PROCESS_COMPLETED,
            44_023,
            serde_json::json!({"pid": 44023, "malo_id": MALO, "new_supplier": GAS_LFN,
            "process_date": "20261001", "accepted": true, "outcome": "cancelled"}),
        )]
    };
    assert!(
        project_from(&pool, cancellation(), uuid::Uuid::new_v4())
            .await
            .is_empty()
    );
    assert_eq!(project_from(&pool, cancellation(), origin).await.len(), 1);
    assert!(project_from(&pool, cancellation(), origin).await.is_empty());
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let status = vs.find(&malo(), TENANT).await.expect("read").expect("row");
    assert_eq!(status.lf_mp_id(), None);
}

/// A GNB's Ablehnung 44003 withdraws the announcement and carries its code.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gnbs_44003_withdraws_the_announcement() {
    let (pool, _pg) = crate::test_pool().await;
    let gnb = gnb_answers_a_gas_anmeldung(false, "E14");
    let completed = gnb
        .iter()
        .find(|(t, pid, _)| *t == mako_events::mako::PROCESS_COMPLETED && *pid == 44_003)
        .expect("the 44003 queues its completion");
    assert_eq!(completed.2["accepted"], false);
    assert_eq!(completed.2["antwortcode"], "E14");
    assert_eq!(completed.2["codeliste"], "E_3005");
    project_all(&pool, gnb).await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let after = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id(), None);
}

/// The NB's 55005 ends the Abmeldender's assignment and announces the § 38 gap
/// — once, although a deployment that is NB and LF at once delivers the
/// confirmation from both sides' processes.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_55005_from_both_sides_announces_the_gap_once() {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    let (pool, _pg) = crate::test_pool().await;
    // The LF is the supplier of record.
    project_all(&pool, nb_answers_an_anmeldung(None)).await;

    // The LF's Abmeldung 55004, answered by the NB's workflow.
    let nb = {
        use mako_gpke::{
            GpkeSupplierChangeWorkflow as W, LfAntwort, SupplierChangeCommand, SupplierChangeState,
        };
        let received = W::handle(
            &SupplierChangeState::default(),
            SupplierChangeCommand::ReceiveUtilmd {
                pid: Pruefidentifikator::new(55_004).expect("pid"),
                sender: MarktpartnerCode::new("9911111111111"),
                receiver: MarktpartnerCode::new(NB),
                location_id: MaLo::new(MALO),
                document_date: "20261020".to_owned(),
                fixed_term: None,
                process_date: "20261201".to_owned(),
                bilanzierungsgebiet: None,
                bilanzkreis: None,
                bilanzierungsmethode: None,
                fallgruppe: None,
                transaktionsgrund: Some("Z33".to_owned()),
                transaktionsgrund_ergaenzung: None,
                veraeusserungsform: None,
                tranchengroesse_prozent: None,
                vorgangsnummer: None,
                produktpaket_id: None,
                kunde_name: None,
                kunde_namensformat: None,
                message_ref: MessageRef::new("ABM-55004"),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("the 55004 is received");
        let state = received
            .events
            .iter()
            .fold(SupplierChangeState::default(), W::apply);
        let answered = W::handle(
            &state,
            SupplierChangeCommand::SendAntwort {
                antwort: LfAntwort::zustimmung("A01", "E_0607"),
                obligations: vec![],
                displacements: None,
                lfa_lieferende: None,
            },
        )
        .expect("the 55005 is queued");
        as_delivered(answered.outbox)
    };
    let completed = nb
        .iter()
        .find(|(_, pid, _)| *pid == 55_005)
        .expect("the 55005 queues its completion");
    assert_eq!(completed.2["old_supplier"], "9911111111111");

    // The same deployment's LF side completes its Abmeldung on the 55005.
    let lf = {
        use mako_gpke::lf_anmeldung::{
            GpkeLfAnmeldungWorkflow as W, LfAnmeldungCommand, LfAnmeldungEvent, LfAnmeldungState,
        };
        let pending = W::apply(
            LfAnmeldungState::New,
            &LfAnmeldungEvent::Initiated {
                pruefidentifikator: Pruefidentifikator::new(55_004).expect("pid"),
                vorgangsnummer: "T-1".to_owned(),
                location_id: MaLo::new(MALO),
                sender: MarktpartnerCode::new("9911111111111"),
                receiver: MarktpartnerCode::new(NB),
                process_date: "20261201".to_owned(),
            },
        );
        let out = W::handle(
            &pending,
            LfAnmeldungCommand::HandleAntwort {
                response_pid: Pruefidentifikator::new(55_005).expect("pid"),
                accepted: true,
                reason: None,
                response_ref: MessageRef::new("NB-55005"),
                antwort: None,
            },
        )
        .expect("the LF handles the 55005");
        as_delivered(out.outbox)
    };
    assert!(lf.iter().any(|(_, pid, _)| *pid == 55_005), "{lf:#?}");

    let derived = project_all(&pool, nb.into_iter().chain(lf).collect()).await;
    let gaps = derived
        .iter()
        .filter(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED)
        .count();
    assert_eq!(gaps, 1, "one Lieferende, one § 38 gap: {derived:#?}");
}

/// The NB's own Lieferende (GPKE Teil 2 Kap. 2.5.2.2, S. 60–62), as its
/// workflow queues the completions: the Ankündigung 55007, then either the
/// LF's answer or — on silence — the 05:00 window that sends Nr. 3.
fn nb_ends_the_zuordnung(antwort: Option<u32>) -> Vec<(&'static str, u32, serde_json::Value)> {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::nb_lieferende::LF_ANTWORT_WINDOW_LABEL;
    use mako_gpke::{
        GpkeNbLieferendeWorkflow as W, NbLieferendeAnkuendigung, NbLieferendeCommand,
        NbLieferendeState,
    };
    let frist = time::macros::datetime!(2026-10-21 03:00 UTC);
    let announced = W::handle(
        &NbLieferendeState::New,
        NbLieferendeCommand::Ankuendigen(Box::new(NbLieferendeAnkuendigung {
            sender: MarktpartnerCode::new(NB),
            receiver: MarktpartnerCode::new("9911111111111"),
            location_id: MaLo::new(MALO),
            zuordnungsende: "20261201".to_owned(),
            transaktionsgrund: "ZQ7".to_owned(),
            transaktionsgrund_ergaenzung: "ZW4".to_owned(),
            vorgangsnummer: "VG-1".to_owned(),
            beendigung_vorgangsnummer: "VG-3".to_owned(),
            stilllegung: None,
        })),
    )
    .expect("the 55007 is queued");
    let state = announced
        .events
        .iter()
        .fold(NbLieferendeState::New, W::apply);
    let receipt = W::handle(
        &state,
        NbLieferendeCommand::RecordDelivery {
            reference: MessageRef::new("VG-1"),
            recipient: MarktpartnerCode::new("9911111111111"),
            at: time::macros::datetime!(2026-10-20 09:00 UTC),
        },
    )
    .unwrap();
    let state = receipt.events.iter().fold(state, W::apply);
    let decided = match antwort {
        Some(pid) => W::handle(
            &state,
            NbLieferendeCommand::ReceiveAntwort {
                response_pid: Pruefidentifikator::new(pid).expect("pid"),
                antwort: None,
                reason: None,
                response_ref: MessageRef::new("LF-ANTWORT"),
                received_at: frist,
            },
        ),
        None => W::handle(
            &state,
            NbLieferendeCommand::OhneAntwortBeenden {
                at: frist,
                label: LF_ANTWORT_WINDOW_LABEL.into(),
            },
        ),
    }
    .expect("the process is decided");
    as_delivered(announced.outbox.into_iter().chain(decided.outbox))
}

/// An unanswered 55007 ends the Zuordnung zum Zuordnungsende, and the § 38
/// gap behind it is announced.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unanswered_55007_ends_the_supply_on_the_zuordnungsende() {
    let (pool, _pg) = crate::test_pool().await;
    project_all(&pool, nb_answers_an_anmeldung(None)).await;
    let derived = project_all(&pool, nb_ends_the_zuordnung(None)).await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    let after = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(after.lf_mp_id(), None, "the LF's Zuordnung ended");
    // Ended zum 01.12.: the 30.11. is the last supplied day, so a successor
    // beginning on 01.12. does not overlap it.
    assert_eq!(after.lieferende, Some(date!(2026 - 11 - 30)));
    assert!(
        derived
            .iter()
            .any(|e| e.ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED),
        "{derived:#?}"
    );
}

/// The LF's Zustimmung 55008 ends it on the same day; its Ablehnung 55009
/// leaves the LF zugeordnet.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_answered_55007_ends_the_supply_only_on_a_zustimmung() {
    let (pool, _pg) = crate::test_pool().await;
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    project_all(&pool, nb_answers_an_anmeldung(None)).await;

    project_all(&pool, nb_ends_the_zuordnung(Some(55_009))).await;
    let kept = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(
        kept.lf_mp_id(),
        Some("9911111111111"),
        "a 55009 keeps the LF"
    );

    project_all(&pool, nb_ends_the_zuordnung(Some(55_008))).await;
    let ended = vs.find(&malo(), TENANT).await.expect("find").expect("row");
    assert_eq!(ended.lf_mp_id(), None, "a 55008 ends the Zuordnung");
    assert_eq!(ended.lieferende, Some(date!(2026 - 11 - 30)));
}

/// A supply event that names no Netzbetreiber writes the NB marktd records for
/// the Marktlokation, and nothing when it records none — never the tenant,
/// which `end_supply_tx` would otherwise write over the row's NB.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_supply_event_without_its_nb_never_records_the_tenant() {
    use marktd::handlers::event_ingest::derive_supply_state;

    let (pool, _pg) = crate::test_pool().await;
    let m = malo();
    let lieferende = serde_json::json!({ "pid":55005,"malo_id": m.to_string(), "process_date": "20261101", "old_supplier":"9911111111111","accepted":true,"outcome":"accepted" });

    // No NB anywhere: the Lieferende is skipped, no row is written.
    let mut tx = pool.begin().await.expect("begin");
    let evts = derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_005),
        &lieferende,
        Some(uuid::Uuid::new_v4()),
    )
    .await
    .expect("derive");
    tx.commit().await.expect("commit");
    assert!(evts.is_empty(), "{evts:?}");
    let vs = PgVersorgungsStatusRepository::new(pool.clone());
    assert!(vs.find(&m, TENANT).await.expect("find").is_none());

    // Grid topology alone cannot establish that the named LF supplies this MaLo.
    sqlx::query(
        "INSERT INTO malo_grid (malo_id, tenant, nb_mp_id, sparte) VALUES ($1, $2, $3, 'STROM')",
    )
    .bind(MALO)
    .bind(TENANT)
    .bind(NB)
    .execute(&pool)
    .await
    .expect("malo_grid");
    let mut tx = pool.begin().await.expect("begin");
    derive_supply_state(
        &mut tx,
        TENANT,
        mako_events::mako::PROCESS_COMPLETED,
        Some(55_005),
        &lieferende,
        Some(uuid::Uuid::new_v4()),
    )
    .await
    .expect("derive");
    tx.commit().await.expect("commit");
    assert!(vs.find(&m, TENANT).await.expect("find").is_none());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn signed_lieferende_requires_one_supplier_and_complete_evidence() {
    use super::write_and_event_commit_together::{TENANT as OWNER, harness};
    use serde_json::json;
    let h = harness().await;
    let vs = PgVersorgungsStatusRepository::new(h.pool.clone());
    let m = malo();
    for (lf, tranche) in [("9911111111111", "TR-A"), ("9922222222222", "TR-B")] {
        let process = uuid::Uuid::new_v4();
        transition!(
            h.pool,
            announce_lf_next_tx(
                &m,
                OWNER,
                lf,
                Some(date!(2026 - 10 - 01)),
                None,
                Decimal::from(50),
                Some(tranche),
                NB,
                Some(process),
            )
        );
        transition!(
            h.pool,
            confirm_supply_tx(&m, OWNER, Some(lf), Some(process), None, &[])
        );
    }
    let event = json!({
        "dataclassification":"confidential","datacategory":"standard","dataregulation":"GDPR",
        "specversion":"1.0","id":uuid::Uuid::new_v4(),"subject":uuid::Uuid::new_v4(),
        "source":mako_service::cloudevent::engine_source(OWNER),"type":mako_events::mako::PROCESS_COMPLETED,
        "time":"2026-10-10T08:00:00Z","makopid":55005,
        "data":{"pid":55005,"malo_id":MALO,"old_supplier":"9911111111111","process_date":"20261101","accepted":true,"outcome":"accepted"}
    });
    for (path, value, status) in [
        ("/source", json!(mako_service::source("edmd", OWNER)), 401),
        ("/subject", json!("invalid"), 422),
        ("/makopid", json!(55008), 422),
        ("/data/malo_id", json!("invalid"), 422),
        ("/data/old_supplier", json!(null), 422),
        ("/data/old_supplier", json!("invalid"), 422),
        ("/data/process_date", json!("20260230"), 422),
        ("/data/process_date", json!(null), 422),
        ("/data/accepted", json!(null), 422),
        ("/data/outcome", json!("rejected"), 422),
    ] {
        let mut invalid = event.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        let response = h.ingest(&invalid).await;
        assert_eq!(
            response.status().as_u16(),
            status,
            "{path} {:?}",
            response.text().await
        );
    }
    let before = vs.find(&m, OWNER).await.unwrap().unwrap();
    assert_eq!(before.aktive().count(), 2);
    // A refusal cannot consume the delivery ID needed by a corrected receipt.
    assert_eq!(h.ingest(&event).await.status().as_u16(), 202);
    let after = vs.find(&m, OWNER).await.unwrap().unwrap();
    assert_eq!(after.aktive().count(), 1);
    assert_eq!(after.lieferende, Some(date!(2026 - 10 - 31)));
}
