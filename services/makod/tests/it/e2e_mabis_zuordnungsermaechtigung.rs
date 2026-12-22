//! The BKV's Zuordnungsermächtigung 55071 / 55072 (BK6-24-174 Anlage 3
//! (MaBiS) Kap. 10.2 / 10.3, BKV → NB): `mabis.zuordnungsermaechtigung.uebermitteln`
//! builds it from the (ZRT, BG, BK, LF) key and the day, it renders against
//! its AHB column (UTILMD AHB Strom 2.2 Kap. 13.5), and an NB deployment
//! ingesting the wire bytes records the same Ermächtigung.

use std::sync::Arc;

use mako_engine::outbox::OutboxStore;
use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::commands_api::{CommandsApiState, DispatchError, dispatch_command};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const BKV_MP: &str = "9900000000019";
const NB_MP: &str = "9900357000004";
const LF_MP: &str = "9900357000011";
const COMMAND: &str = "mabis.zuordnungsermaechtigung.uebermitteln";

async fn deployment(own: &str, role: &str) -> CommandsApiState {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let party = makod::config::PartyConfig {
        mp_id: own.to_owned(),
        roles: vec![role.to_owned()],
        primary: true,
        agency: None,
        as4: None,
    };
    CommandsApiState {
        tenant_id: TenantId::from_tenant(own),
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[party]).expect("valid registry"),
        ),
        configured_marktrollen: vec![role.to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
            (*store).clone(),
            TenantId::from_tenant(own),
        )),
        maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((*store).clone()),
        store,
        marktd_client: None,
    }
}

/// The first day of next month — an Aktivierung date MaBiS admits whenever
/// the test runs.
fn naechster_monatserster() -> time::Date {
    let heute = mako_fristen::heute();
    let (y, m) = if heute.month() == time::Month::December {
        (heute.year() + 1, time::Month::January)
    } else {
        (heute.year(), heute.month().next())
    };
    time::Date::from_calendar_date(y, m, 1).expect("a day")
}

fn body(datum: time::Date) -> serde_json::Value {
    serde_json::json!({
        "vorgang": "aktivierung",
        "nb_mp_id": NB_MP,
        "lf_mp_id": LF_MP,
        "bilanzkreis": "11XBK-LF-------9",
        "bilanzierungsgebiet": "11YB-TENNET----U",
        "zeitreihentyp": "SLS",
        "datum": datum.to_string(),
    })
}

/// The BKV's 55071 renders profile-valid, and the NB that ingests it records
/// the BKV, the four parts of the key and the day.
#[tokio::test]
async fn the_bkvs_55071_reaches_the_nb_and_is_recorded_there() {
    use edi_energy::EdiEnergyMessage as _;

    let bkv = deployment(BKV_MP, "BKV").await;
    let datum = naechster_monatserster();
    dispatch_command(
        &bkv,
        mako_engine::envelope::Akteur::System,
        COMMAND,
        &body(datum),
    )
    .await
    .expect("the 55071 is dispatched");
    let out = bkv.store.pending_now(100).await.expect("outbox");
    let [message] = out.as_slice() else {
        panic!("one message, got {out:?}");
    };
    assert_eq!(message.message_type.as_ref(), "UTILMD");
    assert_eq!(message.recipient.as_ref(), NB_MP);

    let party = |mp: &str, role: &str| makod::config::PartyConfig {
        mp_id: mp.to_owned(),
        roles: vec![role.to_owned()],
        primary: mp == BKV_MP,
        agency: None,
        as4: None,
    };
    let registry = makod::party_registry::MpIdRegistry::from_config(&[
        party(BKV_MP, "BKV"),
        party(NB_MP, "NB"),
    ])
    .expect("valid registry");
    let wire = makod::edifact_renderer::render_to_wire_bytes(message, &registry)
        .expect("the 55071 renders");
    let msg = edi_energy::parse(&wire.bytes).expect("parses");
    let report = msg
        .validate_on_date(mako_fristen::heute())
        .expect("the AHB validation runs");
    assert!(
        report.is_sendable(),
        "{:#?}\n{}",
        report
            .sending_refusals()
            .map(|e| &e.message)
            .collect::<Vec<_>>(),
        String::from_utf8_lossy(&wire.bytes)
    );

    let nb = deployment(NB_MP, "NB").await;
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&nb.store),
        nb.store.as_snapshot_store(),
        100,
        nb.tenant_id,
    );
    let outcome = dispatcher
        .dispatch(
            &msg,
            "mabis-zp-lifecycle",
            55071,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("the NB ingests the 55071");
    assert!(
        matches!(outcome, IngestOutcome::Spawned { .. }),
        "{outcome:?}"
    );
    let recorded: Vec<_> = nb
        .store
        .pending_now(100)
        .await
        .expect("outbox")
        .into_iter()
        .filter(|m| m.message_type.as_ref() == "ProcessCompleted")
        .collect();
    let [completed] = recorded.as_slice() else {
        panic!("the NB hands the Ermächtigung to marktd once, got {recorded:?}");
    };
    let p = &completed.payload;
    assert_eq!(p["pid"], 55071);
    assert_eq!(p["bkv_mp_id"], BKV_MP);
    assert_eq!(p["lf_mp_id"], LF_MP);
    assert_eq!(p["bilanzkreis"], "11XBK-LF-------9");
    assert_eq!(p["bilanzierungsgebiet"], "11YB-TENNET----U");
    assert_eq!(p["zeitreihentyp"], "SLS");
    let tag = format!(
        "{:04}{:02}{:02}",
        datum.year(),
        datum.month() as u8,
        datum.day()
    );
    assert_eq!(p["datum"], tag);
}

/// A deployment holding no BKV cannot send one, and a Bilanzkreis that is no
/// EIC or a Deaktivierung off the 1. of a month is refused before anything
/// is written.
#[tokio::test]
async fn an_incomplete_or_foreign_ermaechtigung_is_refused() {
    let datum = naechster_monatserster();
    let nb = deployment(NB_MP, "NB").await;
    let err = dispatch_command(
        &nb,
        mako_engine::envelope::Akteur::System,
        COMMAND,
        &body(datum),
    )
    .await
    .expect_err("an NB is no BKV");
    assert!(
        matches!(&err, DispatchError::InvalidPayload(m) if m.contains("BKV")),
        "{err:?}"
    );

    let bkv = deployment(BKV_MP, "BKV").await;
    let mut kein_bk = body(datum);
    kein_bk["bilanzkreis"] = serde_json::json!("");
    dispatch_command(
        &bkv,
        mako_engine::envelope::Akteur::System,
        COMMAND,
        &kein_bk,
    )
    .await
    .expect_err("a Bilanzkreis is required");

    let mut zur_monatsmitte = body(datum.replace_day(15).expect("a day"));
    zur_monatsmitte["vorgang"] = serde_json::json!("deaktivierung");
    let err = dispatch_command(
        &bkv,
        mako_engine::envelope::Akteur::System,
        COMMAND,
        &zur_monatsmitte,
    )
    .await
    .expect_err("a Deaktivierung ends on a 1.");
    assert!(
        err.refused_payload().is_some_and(|m| m.contains("1.")),
        "{err:?}"
    );
    assert!(
        bkv.store.pending_now(100).await.expect("outbox").is_empty(),
        "a refusal writes nothing"
    );
}
