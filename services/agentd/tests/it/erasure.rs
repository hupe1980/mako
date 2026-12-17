//! A hold and a key destruction must serialize across agentd replicas.

use agentd::plane::{Activation, EraseError, Plane, PlaneConfig, Stores, policy};
use agentplane::core::{CorrelationKey, LegalHold, Operator, StoreError, TenantId};
use agentplane::keyring::KeyRing as _;
use agentplane::store::PostgresStore;
use agentplane::testkit::MemoryKeyRing;
use mako_test_support::postgres::{database_url, postgres};
use std::sync::Arc;

/// umbrella-handoff/SR-217. A racing hold and erasure cannot both win.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn erasure_and_a_remote_hold_share_one_decision() {
    let (pool, _container) = postgres(4).await;
    let url = database_url(&pool);
    // tokio-postgres does not accept SQLx pool options.
    let url = url.split('?').next().unwrap();
    let tenant = TenantId::new("local").unwrap();
    let local = Stores::postgres(PostgresStore::connect(url).await.unwrap(), &tenant);
    let remote = Stores::postgres(PostgresStore::connect(url).await.unwrap(), &tenant);
    let keyring = Arc::new(MemoryKeyRing::new());
    let plane = Plane::new(
        local,
        PlaneConfig {
            owner: "replica",
            tenant: &tenant,
            activated: &Activation::named(vec!["gabi-gas-agent".into()]),
            providers: Vec::new(),
            tool_servers: Vec::new(),
            policy: policy::engine(policy::DEFAULT_POLICY).unwrap(),
            keyring: Some(keyring.clone()),
            outbox: None,
            signer: None,
            quota: agentplane::quota::TenantQuota::default(),
        },
    )
    .unwrap();
    let cases = remote.cases;
    let hold = LegalHold {
        placed_at: time::OffsetDateTime::now_utc(),
        reason: "preservation order".into(),
        by: Operator::asserted("compliance").unwrap(),
    };
    let case = cases
        .correlate_or_open(
            "matter",
            &[CorrelationKey::new("doc", "local")],
            hold.placed_at,
        )
        .await
        .unwrap()
        .case_id();
    cases.close(case).await.unwrap();
    let scope = agentplane::keyring::scope(&tenant, &case.to_string());
    let (_, wrapped) = keyring.data_key(&scope).await.unwrap();
    assert!(cases.place_hold(case, &hold).await.unwrap());
    assert!(matches!(
        plane.erase_case(case, "blocked").await,
        Err(EraseError::Held)
    ));
    keyring.open(&wrapped).await.unwrap();
    assert!(cases.release_hold(case).await.unwrap());

    let (placed, erased) = tokio::join!(
        cases.place_hold(case, &hold),
        plane.erase_case(case, "request")
    );
    if matches!(placed, Ok(true)) {
        assert!(matches!(erased, Err(EraseError::Held)));
        assert!(cases.erasure(case).await.unwrap().is_none());
        keyring.open(&wrapped).await.unwrap();
        assert!(cases.release_hold(case).await.unwrap());
        plane.erase_case(case, "request").await.unwrap();
    } else {
        assert!(matches!(placed, Err(StoreError::CaseErased { .. })));
        erased.unwrap();
    }
    assert!(cases.erasure(case).await.unwrap().unwrap().complete);
    assert!(matches!(
        cases.place_hold(case, &hold).await,
        Err(StoreError::CaseErased { .. })
    ));
    assert!(keyring.open(&wrapped).await.is_err());
}
