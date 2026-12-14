use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use mako_service::http::Upstream;
use serde_json::{Value, json};
use vertragd::{konto, pg};

use super::{make_kunde, test_pool, vertrag_input};

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn public_sites_bind_the_exact_account_and_resume_only_its_uncommissioned_item() {
    let (pool, _db) = test_pool("konto_site_orders").await.expect("PostgreSQL");
    let tenant = "stadtwerk";
    let customer = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("online-suspension");
    let mut second = vertrag_input("second").komponenten.remove(0);
    second.malo_id = Some("51238696020".into());
    input.komponenten.push(second);
    let created = pg::insert_versorgungsvertrag(&pool, customer, tenant, "9900357000004", &input)
        .await
        .unwrap();
    let product = created.id;
    let a = created.komponenten[0].id;
    let b = created.komponenten[1].id;
    let contract = format!("mako:vertrag/{}", created.vertrags_nr);
    sqlx::query("UPDATE vertragskomponenten SET status='AKTIV' WHERE tenant=$1 AND vertrag_id=$2")
        .bind(tenant)
        .bind(product)
        .execute(&pool)
        .await
        .unwrap();

    let page = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bindings = Arc::new(Mutex::new(BTreeMap::new()));
    for (component, account, malo) in [(a, "unpaid", "51238696012"), (b, "paid", "51238696020")] {
        bindings.lock().unwrap().insert(component.to_string(),json!({"site":{"id":format!("binding-{component}"),"engine":"mako","component":component,"contract":contract,"product":product,"account":account,"extensions":{"energy":{"marktlokation":malo}},"active":true,"purpose":"supply"}}));
    }
    let publish = |order: Value| {
        *page.lock().unwrap() = vec![order];
    };
    let checked = |headers: &HeaderMap| {
        headers.get("authorization").and_then(|h| h.to_str().ok())
            == Some("Bearer only-this-creditor")
    };
    let orders = Arc::clone(&page);
    let sites = Arc::clone(&bindings);
    let claim_contract = contract.clone();
    let api = Router::new()
        .route(
            "/v1/orders",
            get(
                move |headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| {
                    let payload = json!({"orders":*orders.lock().unwrap()});
                    async move {
                        if checked(&headers) && q.get("engine").is_some_and(|s| s == "mako") {
                            Ok(Json(payload))
                        } else {
                            Err(StatusCode::UNAUTHORIZED)
                        }
                    }
                },
            ),
        )
        .route(
            "/v1/orders/claims",
            get(move |headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| {
                let reference = q.get("client_reference").cloned().unwrap_or_default();
                let contract = claim_contract.clone();
                async move {
                    if !checked(&headers) { return Err(StatusCode::UNAUTHORIZED); }
                    let claims: Vec<_> = (0..501).map(|i| json!({
                        "claim": format!("R-{i}#0"), "bill": format!("R-{i}"),
                        "sources": [contract], "matched": true, "open": if i==0 { "-1.00" } else { "1.00" }, "due":"2026-09-10"
                    })).collect();
                    let mut snapshot = json!({
                        "client_reference": reference, "account": "unpaid", "contract": contract,
                        "evidence": format!("sha256:{}", "1".repeat(64)), "decided_on": "2026-10-01",
                        "total": 501, "claims": claims
                    });
                    match reference.as_str() {
                        "incomplete" => { snapshot["claims"].as_array_mut().unwrap().pop(); }
                        "foreign-claim" => snapshot["claims"][500]["sources"] = json!(["mako:vertrag/other"]),
                        "duplicate" => snapshot["claims"][500]["claim"] = snapshot["claims"][0]["claim"].clone(),
                        "wrong-bill" => snapshot["claims"][500]["bill"] = json!("other"),
                        "contract-as-posting" => snapshot["claims"][500]["claim"] = json!(format!("R-500#{contract}")),
                        "alias-posting" => snapshot["claims"][500]["claim"] = json!("R-500#01"),
                        "overflow-posting" => snapshot["claims"][500]["claim"] = json!("R-500#65536"),
                        "empty-bill" => snapshot["claims"][500]["bill"] = json!(""),
                        "missing-open" => snapshot["claims"][500]["open"] = json!(null),
                        "invalid-open" => snapshot["claims"][500]["open"] = json!("1.0001"),
                        "cleared" => snapshot["claims"][500]["open"] = json!("0.00"),
                        "invalid-due" => snapshot["claims"][500]["due"] = json!("2026-02-29"),
                        "missing-due" => snapshot["claims"][500]["due"] = json!(null),
                        "untyped-amount" => snapshot["claims"][500]["open"] = json!(123),
                        "untyped-date" => snapshot["claims"][500]["due"] = json!([]),
                        "untyped-bill" => snapshot["claims"][500]["bill"] = json!(false),
                        "untyped-posting" => snapshot["claims"][500]["claim"] = json!(42),
                        "unmatched" => snapshot["claims"][500]["matched"] = json!(false),
                        "no-source" => snapshot["claims"][500]["sources"] = json!([]),
                        "inconsistent-posting" => snapshot["claims"][500]["claim"] = json!("S-500#0"),
                        "bad-separator" => snapshot["claims"][500]["claim"] = json!("R-500#1#0"),
                        "alias-amount" => snapshot["claims"][500]["open"] = json!("1_0.00"),
                        "overflow-amount" => snapshot["claims"][500]["open"] = json!("92233720368547758.08"),
                        "repeated-bill" => {
                            snapshot["claims"][500]["claim"] = json!("R-0#1");
                            snapshot["claims"][500]["bill"] = json!("R-0");
                        }
                        "duplicate-source" => snapshot["claims"][500]["sources"] = json!([contract, contract]),
                        "wrong-order" => snapshot["client_reference"] = json!("another-order"),
                        "wrong-account" => snapshot["account"] = json!("another-account"),
                        "wrong-digest" => snapshot["evidence"] = json!(format!("sha256:{}", "2".repeat(64))),
                        "wrong-date" => snapshot["decided_on"] = json!("2026-10-02"),
                        _ => {}
                    }
                    Ok(Json(snapshot))
                }
            }),
        )
        .route(
            "/v1/sites",
            get(
                move |headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| {
                    assert_eq!(q.get("engine").map(String::as_str), Some("mako"));
                    let site = q
                        .get("component")
                        .and_then(|c| sites.lock().unwrap().get(c).cloned());
                    async move {
                        if !checked(&headers) {
                            return Err(StatusCode::UNAUTHORIZED);
                        }
                        site.map(Json).ok_or(StatusCode::NOT_FOUND)
                    }
                },
            ),
        );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
    let client = |key: &str| {
        Upstream::new(
            "kontod",
            &base,
            Some(key.to_owned().into()),
            mako_service::http::default_client(),
        )
    };
    let up = client("only-this-creditor");
    let order = |r: &str, items: Vec<Value>| json!({"profile":"order@1","client_reference":r,"creditor":tenant,"account":"unpaid","items":items});
    let mut first = json!({"id":"first","action":"suspend","product":{"id":product},"site":{"component":a,"contract":contract},
        "suspension":{"earliest":{"date":"2026-10-01","zone":"Europe/Berlin"},"decided_on":"2026-10-01","reviewer":"person-1","evidence_digest":format!("sha256:{}","1".repeat(64))}});
    first["extensions"] = json!({"de.konto":{"component":b,"contract":"mako:vertrag/wrong"}});
    let mut foreign = first.clone();
    foreign["id"] = json!("foreign");
    foreign["site"]["component"] = json!(b);
    let mut legacy = first.clone();
    legacy["id"] = json!("legacy");
    legacy.as_object_mut().unwrap().remove("site");
    legacy["extensions"] = json!({"de.konto":{"component":a,"contract":contract}});
    let mut original = order("konto:suspend/1", vec![first.clone(), foreign, legacy]);
    // Same-major additions at any depth must leave the verified decision and its echo intact.
    for path in [
        "",
        "/items/0",
        "/items/0/product",
        "/items/0/site",
        "/items/0/suspension",
        "/items/0/suspension/earliest",
    ] {
        original.pointer_mut(path).unwrap()["additional_detail"] = json!("ignored");
    }
    publish(original.clone());
    assert!(konto::pull(&pool, tenant, &client("other")).await.is_err());
    assert!(konto::pull(&pool, "other-creditor", &up).await.is_err());
    let (one, two) = tokio::join!(
        konto::pull(&pool, tenant, &up),
        konto::pull(&pool, tenant, &up)
    );
    one.unwrap();
    two.unwrap();
    let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT item_id,state,malo_id,reason FROM konto_order_items ORDER BY item_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "first".into(),
                "held".into(),
                Some("51238696012".into()),
                Some("local_claim_match_required".into())
            ),
            (
                "foreign".into(),
                "rejected".into(),
                None,
                Some("order.invalid".into())
            ),
            (
                "legacy".into(),
                "held".into(),
                None,
                Some("site_required".into())
            )
        ]
    );
    let published: Value =
        sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox WHERE ce_type=$1")
            .bind(mako_events::vertrag::SUSPENSION_ORDER_CHANGED)
            .fetch_one(&pool)
            .await
            .unwrap();
    let accepted_site = published["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "first")
        .unwrap();
    assert_eq!(accepted_site["suspension"], first["suspension"]);
    assert_eq!(accepted_site["product"], first["product"]);
    assert!(accepted_site.get("additional_detail").is_none());

    let event_count = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_outbox WHERE ce_type=$1")
            .bind(mako_events::vertrag::SUSPENSION_ORDER_CHANGED)
            .fetch_one(&pool)
    };
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(event_count().await.unwrap(), 1);
    let mut tampered = original;
    tampered["additional_detail"] = json!("changed on replay");
    publish(tampered);
    assert!(konto::pull(&pool, tenant, &up).await.is_err());
    assert_eq!(event_count().await.unwrap(), 1);

    let mut resume =
        json!({"id":"lift","action":"resume","product":{"id":product},"site":{"component":a}});
    let mut private = resume.clone();
    private["extensions"] =
        json!({"de.konto":{"lifts":{"client_reference":"konto:suspend/1","item":"first"}}});
    publish(order("untargeted", vec![private]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    publish(order("konto:suspend/concurrent", vec![first.clone()]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    let original_binding = bindings.lock().unwrap().remove(&a.to_string()).unwrap();
    resume["lifts"] = json!({"client_reference":"konto:suspend/1","item":"first"});
    publish(order("konto:resume/1", vec![resume.clone()]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(event_count().await.unwrap(), 5);
    let read = |r: &'static str| {
        sqlx::query_scalar::<_,String>("SELECT state FROM konto_order_items WHERE reference=$1 AND item_id IN ('first','lift')").bind(r).fetch_one(&pool)
    };
    assert_eq!(read("untargeted").await.unwrap(), "held");
    assert_eq!(read("konto:suspend/concurrent").await.unwrap(), "held");
    assert_eq!(read("konto:suspend/1").await.unwrap(), "cancelled");
    assert_eq!(read("konto:resume/1").await.unwrap(), "completed");
    let origin: (String,String) = sqlx::query_as("SELECT original_reference,original_item_id FROM konto_order_items WHERE tenant=$1 AND reference='konto:resume/1'").bind(tenant).fetch_one(&pool).await.unwrap();
    assert_eq!(origin, ("konto:suspend/1".into(), "first".into()));
    let payload:Value=sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox WHERE ce_type=$1 AND envelope->'data'->>'client_reference'='konto:resume/1'").bind(mako_events::vertrag::SUSPENSION_ORDER_CHANGED).fetch_one(&pool).await.unwrap();
    assert_eq!(
        payload["items"][0],
        json!({"id":"lift","action":"resume","product":{"id":product},"state":"completed"})
    );

    bindings
        .lock()
        .unwrap()
        .insert(a.to_string(), original_binding);
    for reference in [
        "incomplete",
        "foreign-claim",
        "duplicate",
        "wrong-bill",
        "contract-as-posting",
        "alias-posting",
        "overflow-posting",
        "empty-bill",
        "missing-open",
        "invalid-open",
        "cleared",
        "invalid-due",
        "missing-due",
        "untyped-amount",
        "untyped-date",
        "untyped-bill",
        "untyped-posting",
        "unmatched",
        "no-source",
        "inconsistent-posting",
        "bad-separator",
        "alias-amount",
        "overflow-amount",
        "repeated-bill",
        "duplicate-source",
        "wrong-order",
        "wrong-account",
        "wrong-digest",
        "wrong-date",
    ] {
        publish(order(reference, vec![first.clone()]));
        konto::pull(&pool, tenant, &up).await.unwrap();
        let held: (String, String) = sqlx::query_as(
            "SELECT state,reason FROM konto_order_items WHERE tenant=$1 AND reference=$2",
        )
        .bind(tenant)
        .bind(reference)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            held,
            ("held".into(), "case_ownership_unverified".into()),
            "{reference}"
        );
    }

    bindings.lock().unwrap().insert(a.to_string(),json!({"site":{"id":"rebound","engine":"mako","component":a,"contract":format!("mako:vertrag/{product}"),"product":product,"account":"unpaid","extensions":{"energy":{"marktlokation":"51238696012"}},"active":true,"purpose":"supply"}}));
    bindings.lock().unwrap().get_mut(&a.to_string()).unwrap()["site"]["purpose"] = json!("feed-in");
    publish(order("konto:suspend/generator", vec![first.clone()]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(read("konto:suspend/generator").await.unwrap(), "rejected");
    bindings.lock().unwrap().get_mut(&a.to_string()).unwrap()["site"]["purpose"] = json!("supply");
    first["site"].as_object_mut().unwrap().remove("contract");
    publish(order("konto:suspend/2", vec![first.clone()]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    resume["lifts"]["item"] = json!("unknown");
    resume["site"]["contract"] = json!(format!("mako:vertrag/{product}"));
    publish(order("konto:resume/late", vec![resume]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(read("konto:resume/late").await.unwrap(), "held");
    assert_eq!(read("konto:suspend/2").await.unwrap(), "held");
    bindings.lock().unwrap().remove(&b.to_string());
    let mut pending = first.clone();
    pending["id"] = json!("waiting");
    pending["site"] = json!({"component":b,"contract":contract});
    let mut waiting = order("suspend-binding-absent", vec![pending]);
    waiting["account"] = json!("paid");
    waiting["extensions"] = json!({"de.example":{"routing":"optional"}});
    publish(waiting);
    konto::pull(&pool, tenant, &up).await.unwrap();
    let pending = || {
        sqlx::query_as::<_,(String,Option<String>,String)>(
        "SELECT state,binding_id,component FROM konto_order_items WHERE tenant=$1 AND reference='suspend-binding-absent'",
    ).bind(tenant).fetch_one(&pool)
    };
    assert_eq!(
        pending().await.unwrap(),
        ("held".into(), None, b.to_string())
    );
    let lift_b = json!({"id":"lift","action":"resume","lifts":{"client_reference":"suspend-binding-absent","item":"waiting"},"product":{"id":product},"site":{"component":b,"contract":contract}});
    publish(order("miss-other-debtor", vec![lift_b.clone()]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(read("miss-other-debtor").await.unwrap(), "held");
    assert_eq!(pending().await.unwrap().0, "held");
    let mut alias = lift_b;
    alias["site"]["contract"] = json!(format!("mako:vertrag/{product}"));
    let mut paid_lift = order("paid-withdrawal", vec![alias]);
    paid_lift["account"] = json!("paid");
    publish(paid_lift);
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(read("paid-withdrawal").await.unwrap(), "completed");
    assert_eq!(
        pending().await.unwrap(),
        ("cancelled".into(), None, b.to_string())
    );
    let mut claimed_site = first.clone();
    claimed_site["site"]["contract"] = json!(format!("mako:vertrag/{product}"));
    claimed_site["extensions"] = json!({"energy":{"marktlokation":"51238696012"}});
    for (reference, extensions) in [
        (
            "other-site",
            json!({"energy":{"marktlokation":"51238696020"}}),
        ),
        ("missing-malo", json!({})),
        (
            "numeric-malo",
            json!({"energy":{"marktlokation":51238696012_u64}}),
        ),
    ] {
        bindings.lock().unwrap().get_mut(&a.to_string()).unwrap()["site"]["extensions"] =
            extensions;
        publish(order(reference, vec![claimed_site.clone()]));
        konto::pull(&pool, tenant, &up).await.unwrap();
        let decision: (String, String, Option<String>) = sqlx::query_as(
            "SELECT state,reason,binding_id FROM konto_order_items WHERE tenant=$1 AND reference=$2",
        )
        .bind(tenant)
        .bind(reference)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(decision, ("rejected".into(), "order.invalid".into(), None));
    }
    sqlx::query("UPDATE vertragskomponenten SET malo_id='unknown' WHERE tenant=$1 AND id=$2")
        .bind(tenant)
        .bind(a)
        .execute(&pool)
        .await
        .unwrap();
    bindings.lock().unwrap().get_mut(&a.to_string()).unwrap()["site"]["extensions"] =
        json!({"energy":{"marktlokation":"unknown"}});
    publish(order("invalid-local-malo", vec![claimed_site]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(read("invalid-local-malo").await.unwrap(), "rejected");
    let invalid = json!({"id":"invalid-resume","action":"resume","product":{"id":product},"site":{"component":a},"lifts":{"client_reference":"konto:suspend/1","item":""}});
    let mut invalid_suspend = first;
    invalid_suspend["id"] = json!("invalid-suspend");
    invalid_suspend["lifts"] = json!({"client_reference":"konto:suspend/1","item":"first"});
    publish(order("invalid-targets", vec![invalid, invalid_suspend]));
    konto::pull(&pool, tenant, &up).await.unwrap();
    let rejected: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM konto_order_items WHERE tenant=$1 AND reference='invalid-targets' AND state='rejected' AND reason='order.invalid'")
        .bind(tenant).fetch_one(&pool).await.unwrap();
    assert_eq!(rejected, 2);
    let count = event_count().await.unwrap();
    konto::pull(&pool, tenant, &up).await.unwrap();
    assert_eq!(event_count().await.unwrap(), count);
    server.abort();
}
