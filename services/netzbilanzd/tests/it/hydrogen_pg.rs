use axum::{Extension, extract::Path, response::IntoResponse};
use mako_service::{
    Json,
    cedar::CedarEnforcer,
    oidc::{Claims, JwtClaims},
};
use netzbilanzd::{config::NetzbilanzConfig, hydrogen};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

const SENDER: &str = "9700600000000";
const RECIPIENT: &str = "9700100000000";

fn config(tenant: &str) -> Arc<NetzbilanzConfig> {
    Arc::new(
        serde_json::from_value(json!({
            "database":{"url":"postgres://localhost/balances"}, "tenant":tenant,
            "marktd_url":"http://localhost", "marktd_api_key":"test",
            "makod_url":"http://localhost", "makod_api_key":"test",
            "hydrogen":{"sender":SENDER,"recipient":RECIPIENT}
        }))
        .unwrap(),
    )
}

fn claims(tenant: &str, role: &str) -> Claims {
    Claims(JwtClaims {
        sub: "operator".into(),
        mako_tenant: Some(tenant.into()),
        mako_roles: vec![role.into()],
        mako_sparte: vec![],
    })
}

fn policy() -> Extension<Arc<CedarEnforcer>> {
    Extension(Arc::new(
        CedarEnforcer::from_policy_str(include_str!("../../policies/netzbilanzd.cedar")).unwrap(),
    ))
}

fn doc() -> String {
    json!({
        "message":{"type":"BALANCING","subType":"ContinuousBalancing","version":"0.9","documentNumber":"balance-1","creationDateTime":"2028-06-13T16:24:00Z"},
        "parties":{"sender":{"partnerCode":SENDER,"partnerRole":"HydrogenMarketAreaManager"},"recipient":{"partnerCode":RECIPIENT,"partnerRole":"BalancingGroupResponsibleParty"}},
        "balancingData":{"clusterId":"Cluster1","internalAccount":"group-a","unit":"kWh","asOfDate":"2028-06-13T16:21:00Z","balancingFigures":[
            {"quantityType":"BGBalance","values":[{"periodStart":"2028-06-13T16:00:00Z","periodEnd":"2028-06-13T16:15:00Z","quality":"preliminary","quantity":123456789}]},
            {"quantityType":"BGBalanceCumulative","values":[{"periodStart":"2027-12-31T23:00:00Z","periodEnd":"2028-06-13T16:15:00Z","quality":"preliminary","quantity":123456789,"helperCauser":"Helper"}]}
        ]}
    }).to_string().replace("123456789", "0.12345678901234567890123456789")
}

async fn import(
    pool: &PgPool,
    cfg: Arc<NetzbilanzConfig>,
    caller: Claims,
    document: &str,
) -> Result<Uuid, u16> {
    let file = serde_json::from_value(json!({"document":document})).unwrap();
    let result = hydrogen::import(
        caller,
        policy(),
        Extension(pool.clone()),
        Extension(cfg),
        Json(file),
    )
    .await
    .map_err(|e| e.into_response().status().as_u16())?;
    Ok(serde_json::from_value(serde_json::to_value(result.0).unwrap()["id"].clone()).unwrap())
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn revisions_are_immutable_and_bkv_scoped() {
    let (pool, _db) = mako_test_support::postgres::postgres(4).await;
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    let cfg = config("estate-a");
    macro_rules! submit {
        ($doc:expr) => {
            import(&pool, cfg.clone(), claims("estate-a", "BKV"), $doc)
        };
    }
    let source = doc();
    let zero_causer = source
        .replace("0.12345678901234567890123456789", "-0e5")
        .replace("Helper", "Causer");
    assert_eq!(submit!(&zero_causer).await, Err(422));
    let (a, b) = tokio::join!(submit!(&source), submit!(&source));
    let id = a.unwrap();
    assert_eq!(b, Ok(id));
    assert_eq!(
        submit!(&source.replace("6789,", "67890,").replace("6789}", "67890}")).await,
        Ok(id)
    );
    assert_eq!(
        submit!(&source.replace("0.12345678901234567890123456789", "1e100000")).await,
        Err(422)
    );
    assert_eq!(
        submit!(&source.replace(r#""BGBalance""#, r#""BGBalanceDifference""#)).await,
        Err(422)
    );
    let read = |cfg, caller| {
        hydrogen::get(
            caller,
            policy(),
            Extension(pool.clone()),
            Extension(cfg),
            Path(id),
        )
    };
    let archived = Uuid::new_v4();
    sqlx::query("INSERT INTO hydrogen_balances (tenant,id,sender,recipient,cluster,account,as_of,payload) VALUES ($1,$2,$3,$4,'Cluster1','archived','2028-06-13T16:21:00Z',$5::text::jsonb)")
        .bind("estate-a").bind(archived).bind(SENDER).bind(RECIPIENT)
        .bind(zero_causer.replace("group-a", "archived")).execute(&pool).await.unwrap();
    let recorded = hydrogen::get(
        claims("estate-a", "BKV"),
        policy(),
        Extension(pool.clone()),
        Extension(cfg.clone()),
        Path(archived),
    )
    .await
    .unwrap();
    assert_eq!(
        recorded.0.balancing_data.balancing_figures[1].values[0]
            .helper_causer
            .as_deref(),
        Some("Causer")
    );
    let balance = read(cfg.clone(), claims("estate-a", "BKV"))
        .await
        .unwrap()
        .0;
    let balance = serde_json::to_value(balance).unwrap();
    assert_eq!(
        balance["balancingData"]["balancingFigures"][0]["values"][0]["quantity"],
        "0.12345678901234567890123456789"
    );
    assert_eq!(
        read(cfg.clone(), claims("estate-a", "NB"))
            .await
            .err()
            .unwrap()
            .into_response()
            .status(),
        403
    );
    assert_eq!(
        read(config("estate-b"), claims("estate-b", "BKV"))
            .await
            .err()
            .unwrap()
            .into_response()
            .status(),
        404
    );
    assert_eq!(
        import(&pool, cfg.clone(), claims("estate-b", "BKV"), &source).await,
        Err(403)
    );
    assert_eq!(submit!(&source.replace(RECIPIENT, SENDER)).await, Err(403));
    assert_eq!(
        submit!(&source.replace("preliminary", "closed")).await,
        Err(409)
    );
    assert_eq!(
        submit!(&source.replace("preliminary", "invented")).await,
        Err(422)
    );
    assert_eq!(
        submit!(&source.replace("ContinuousBalancing", "DifferenceQuantities")).await,
        Err(422)
    );
    assert_eq!(
        submit!(&source.replace("16:15:00Z", "16:16:00Z")).await,
        Err(422)
    );
    assert_ne!(
        submit!(&source.replace("16:21:00Z", "16:36:00Z"))
            .await
            .unwrap(),
        id
    );
    let original = read(cfg.clone(), claims("estate-a", "BKV"))
        .await
        .unwrap()
        .0;
    assert_eq!(balance, serde_json::to_value(original).unwrap());

    let expanded = source
        .replace("0.12345678901234567890123456789", "1e128")
        .replace("16:21:00Z", "17:21:00Z");
    let large_id = submit!(&expanded).await.unwrap();
    let large = hydrogen::get(
        claims("estate-a", "BKV"),
        policy(),
        Extension(pool.clone()),
        Extension(cfg.clone()),
        Path(large_id),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(large.0).unwrap()["balancingData"]["balancingFigures"][0]["values"][0]
            ["quantity"],
        format!("1{}", "0".repeat(128))
    );

    if let Some(dir) = std::env::var_os("MAKO_H2_EXAMPLE_DIR") {
        let files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|file| file.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        assert_eq!(files.len(), 5);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let tenant = file.file_stem().unwrap().to_str().unwrap();
            let cfg = config(tenant);
            let id = import(&pool, cfg.clone(), claims(tenant, "BKV"), &text)
                .await
                .unwrap();
            let received = hydrogen::get(
                claims(tenant, "BKV"),
                policy(),
                Extension(pool.clone()),
                Extension(cfg),
                Path(id),
            )
            .await
            .unwrap()
            .0;
            let mut expected: Value = serde_json::from_str(&text).unwrap();
            for figure in expected["balancingData"]["balancingFigures"]
                .as_array_mut()
                .unwrap()
            {
                for period in figure["values"].as_array_mut().unwrap() {
                    period["quantity"] = Value::String(period["quantity"].to_string());
                }
            }
            assert_eq!(serde_json::to_value(received).unwrap(), expected);
        }
    }
}
