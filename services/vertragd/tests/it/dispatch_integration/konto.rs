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
    let (pool, _db) = test_pool().await;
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
    let source = contract.clone();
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
                        "posting":0, "trace":"traced", "withheld":0,
                        "charges":[{"charge":format!("charge-{i}"),"evidence":format!("sha256:{i:064x}")}], "open": if i==0 { "-1.00" } else { "1.00" }, "due":"2026-09-10"
                    })).collect();
                    let mut snapshot = json!({
                        "client_reference": reference, "account": "unpaid", "contract": contract,
                        "evidence": format!("sha256:{}", "1".repeat(64)), "decided_on": "2026-10-01",
                        "total": 501, "trace":"traced", "claims": claims
                    });
                    match reference.as_str() {
                        "incomplete" => { snapshot["claims"].as_array_mut().unwrap().pop(); }
                        "foreign-claim" => snapshot["claims"][500]["withheld"] = json!(1),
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
                        "unmatched" => snapshot["claims"][500]["trace"] = json!("untraced"),
                        "no-source" => snapshot["claims"][500]["charges"] = json!([]),
                        "inconsistent-posting" => snapshot["claims"][500]["claim"] = json!("S-500#0"),
                        "bad-separator" => snapshot["claims"][500]["claim"] = json!("R-500#1#0"),
                        "alias-amount" => snapshot["claims"][500]["open"] = json!("1_0.00"),
                        "overflow-amount" => snapshot["claims"][500]["open"] = json!("92233720368547758.08"),
                        "repeated-bill" => {
                            snapshot["claims"][500]["claim"] = json!("R-0#1");
                            snapshot["claims"][500]["bill"] = json!("R-0");
                        }
                        "duplicate-source" => snapshot["claims"][500]["charges"] = snapshot["claims"][0]["charges"].clone(),
                        "partial" => snapshot["trace"] = json!("incomplete"),
                        "claim-incomplete" => snapshot["claims"][500]["trace"] = json!("incomplete"),
                        "wrong-index" => snapshot["claims"][500]["posting"] = json!(1),
                        "wrong-amount-type" => snapshot["claims"][500]["posting"] = json!("0"),
                        "no-charge-digest" => snapshot["claims"][500]["charges"][0]["evidence"] = json!("bad"),
                        "bad-correction" => snapshot["claims"][500]["charges"][0]["kind"] = json!("difference"),
                        "oversize" => {
                            snapshot["claims"][500]["charges"] = Value::Array((0..32_000).map(|i|json!({
                                "charge":format!("sha256:{i:064x}"),
                                "evidence":format!("sha256:{i:064x}"),
                                "kind":"difference", "corrects":format!("sha256:{:064x}", i+1)
                            })).collect());
                        }
                        "wrong-local" => snapshot["claims"][500]["charges"][0]["charge"] = json!("other"),
                        "matched-local" | "negative-report" => {
                            snapshot["claims"][500]["charges"][0]["corrects"] = json!("charge-0");
                            snapshot["claims"][500]["charges"][0]["kind"] = json!("difference");
                        }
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
    let api = api.route(
        "/api/v1/billing/charges/match",
        axum::routing::post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                if headers["authorization"] != "Bearer only-billing" {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                let charge = &body["charges"][500];
                Ok(Json(
                    body["tenant"] == tenant
                        && body["contract"] == source
                        && body["malo_id"] == "51238696012"
                        && body["charges"].as_array().unwrap().len() == 501
                        && charge["charge"] == "charge-500"
                        && charge["corrects"] == "charge-0"
                        && charge["kind"] == "difference"
                        && charge["evidence"] == format!("sha256:{:064x}", 500),
                ))
            },
        ),
    );
    let sector = Arc::new(Mutex::new(Value::Null));
    let proof = sector.clone();
    let api = api.route(
        "/api/v1/dunning/{id}/supplier-execution",
        get(move |headers: HeaderMap| {
            let doc = proof.lock().unwrap().clone();
            async move {
                if headers["authorization"] != "Bearer sector-reader" {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Ok(Json(doc))
            }
        }),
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
    let billing = client("only-billing");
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
    assert!(
        konto::pull(&pool, tenant, &client("other"), &billing)
            .await
            .is_err()
    );
    assert!(
        konto::pull(&pool, "other-creditor", &up, &billing)
            .await
            .is_err()
    );
    let (one, two) = tokio::join!(
        konto::pull(&pool, tenant, &up, &billing),
        konto::pull(&pool, tenant, &up, &billing)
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
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(event_count().await.unwrap(), 1);
    let mut tampered = original;
    tampered["additional_detail"] = json!("changed on replay");
    publish(tampered);
    assert!(konto::pull(&pool, tenant, &up, &billing).await.is_err());
    assert_eq!(event_count().await.unwrap(), 1);

    let mut resume =
        json!({"id":"lift","action":"resume","product":{"id":product},"site":{"component":a}});
    let mut private = resume.clone();
    private["extensions"] =
        json!({"de.konto":{"lifts":{"client_reference":"konto:suspend/1","item":"first"}}});
    publish(order("untargeted", vec![private]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    publish(order("konto:suspend/concurrent", vec![first.clone()]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    let original_binding = bindings.lock().unwrap().remove(&a.to_string()).unwrap();
    resume["lifts"] = json!({"client_reference":"konto:suspend/1","item":"first"});
    publish(order("konto:resume/1", vec![resume.clone()]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
    for (reference, expected) in [
        ("matched-local", "commissioning_required"),
        ("wrong-local", "local_claim_match_required"),
        ("oversize", "local_claim_match_required"),
    ] {
        publish(order(reference, vec![first.clone()]));
        if reference == "oversize" {
            // The producer credential cannot call billingd. A local size refusal
            // must still record a hold without contacting the billing service.
            konto::pull(&pool, tenant, &up, &up).await.unwrap();
        } else {
            assert!(konto::pull(&pool, tenant, &up, &up).await.is_err());
            konto::pull(&pool, tenant, &up, &billing).await.unwrap();
        }
        let held: (String, String) = sqlx::query_as(
            "SELECT state,reason FROM konto_order_items WHERE tenant=$1 AND reference=$2",
        )
        .bind(tenant)
        .bind(reference)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(held, ("held".into(), expected.into()));
    }
    use konto::reconciliation::{Link, link_case};
    let reader = client("sector-reader");
    let case = uuid::Uuid::new_v4();
    let process = uuid::Uuid::new_v4();
    let lf = "9900357000004";
    let link = json!({"case_id":case,"client_reference":"matched-local","account":"unpaid","item":"first",
        "binding_id":format!("binding-{a}"),"evidence_digest":first["suspension"]["evidence_digest"]});
    let mut forged = link.clone();
    forged["executed_at"] = json!(1);
    assert!(serde_json::from_value::<Link>(forged).is_err());
    let reconcile = async |doc: &Value| {
        let request: Link = serde_json::from_value(doc.clone()).unwrap();
        link_case(&pool, tenant, lf, "operator", &request, &reader).await
    };
    let day = mako_fristen::berlin_midnight(time::macros::date!(2026 - 10 - 01)).unix_timestamp();
    let issued = json!({"tenant":tenant,"order_id":case,"process_id":process,"malo_id":"51238696012","lf_mp_id":lf,
        "pid":17115,"issued_at":day,"earliest_start":day+60,"executed_at":null});
    *sector.lock().unwrap() = json!({"suspension":issued});
    let initial = event_count().await.unwrap();
    for (field, wrong) in [
        ("client_reference", "wrong-local"),
        ("binding_id", "other"),
        ("account", "paid"),
        ("item", "other"),
        ("evidence_digest", "bad"),
    ] {
        let mut bad = link.clone();
        bad[field] = wrong.into();
        assert!(reconcile(&bad).await.is_err(), "{field}");
    }
    for (key, value) in [
        ("tenant", json!("other")),
        ("pid", json!(17117)),
        ("order_id", json!(process)),
        ("lf_mp_id", json!("9900257000001")),
        ("malo_id", json!("51238696020")),
        ("issued_at", json!(day - 60)),
        ("earliest_start", json!(day - 1)),
        ("executed_at", json!(day + 59)),
    ] {
        let mut bad = issued.clone();
        bad[key] = value;
        *sector.lock().unwrap() = json!({"suspension":bad});
        assert!(reconcile(&link).await.is_err(), "{key}");
    }
    assert_eq!(event_count().await.unwrap(), initial);
    *sector.lock().unwrap() = json!({"suspension":issued});
    let (left, right) = tokio::join!(reconcile(&link), reconcile(&link));
    left.unwrap();
    right.unwrap();
    assert_eq!(event_count().await.unwrap(), initial + 1);
    assert_eq!(read("matched-local").await.unwrap(), "held");
    let mut targeted = resume.clone();
    targeted["lifts"] = json!({"client_reference":"matched-local","item":"first"});
    publish(order("lift-commissioned", vec![targeted]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(read("lift-commissioned").await.unwrap(), "held");
    assert_eq!(read("matched-local").await.unwrap(), "held");
    sector.lock().unwrap()["suspension"]["executed_at"] = json!(day + 80);
    reconcile(&link).await.unwrap();
    assert_eq!(read("matched-local").await.unwrap(), "completed");
    assert_eq!(read("lift-commissioned").await.unwrap(), "held");
    sector.lock().unwrap()["suspension"]["executed_at"] = Value::Null;
    assert!(reconcile(&link).await.is_err());
    sector.lock().unwrap()["suspension"]["executed_at"] = json!(day + 80);
    sector.lock().unwrap()["restoration"] = json!({"tenant":tenant,"malo_id":"51238696012","lf_mp_id":lf,"pid":17117,
        "issued_at":day+90,"order_id":uuid::Uuid::new_v4(),"process_id":uuid::Uuid::new_v4(),"executed_at":null});
    reconcile(&link).await.unwrap();
    assert_eq!(read("lift-commissioned").await.unwrap(), "held");
    sector.lock().unwrap()["restoration"]["executed_at"] = json!(day + 120);
    reconcile(&link).await.unwrap();
    reconcile(&link).await.unwrap();
    assert_eq!(read("lift-commissioned").await.unwrap(), "completed");
    assert_eq!(event_count().await.unwrap(), initial + 4);
    let states:Vec<String>=sqlx::query_scalar("SELECT envelope->'data'->>'state' FROM event_outbox WHERE ce_type=$1
        AND envelope->'data'->>'client_reference' IN ('matched-local','lift-commissioned') ORDER BY seq")
        .bind(mako_events::vertrag::SUSPENSION_ORDER_CHANGED).fetch_all(&pool).await.unwrap();
    assert_eq!(states, ["held", "held", "held", "completed", "completed"]);
    publish(order("negative-report", vec![first.clone()]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    let mut negative = link.clone();
    negative["client_reference"] = "negative-report".into();
    assert!(
        reconcile(&negative).await.is_err(),
        "a case cannot settle two items"
    );
    let other_case = uuid::Uuid::new_v4();
    negative["case_id"] = json!(other_case);
    let mut failed = issued.clone();
    failed["order_id"] = json!(other_case);
    failed["process_id"] = json!(uuid::Uuid::new_v4());
    failed["unfulfilled"] = "failed".into();
    *sector.lock().unwrap() = json!({"suspension":failed});
    let result = serde_json::to_value(reconcile(&negative).await.unwrap()).unwrap();
    assert!(result["suspended_at"].is_null());
    assert_eq!(read("negative-report").await.unwrap(), "failed");
    sector.lock().unwrap()["suspension"]["unfulfilled"] = Value::Null;
    assert!(reconcile(&negative).await.is_err());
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
        "partial",
        "claim-incomplete",
        "wrong-index",
        "wrong-amount-type",
        "no-charge-digest",
        "bad-correction",
        "wrong-order",
        "wrong-account",
        "wrong-digest",
        "wrong-date",
    ] {
        publish(order(reference, vec![first.clone()]));
        konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(read("konto:suspend/generator").await.unwrap(), "rejected");
    bindings.lock().unwrap().get_mut(&a.to_string()).unwrap()["site"]["purpose"] = json!("supply");
    first["site"].as_object_mut().unwrap().remove("contract");
    publish(order("konto:suspend/2", vec![first.clone()]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    resume["lifts"]["item"] = json!("unknown");
    resume["site"]["contract"] = json!(format!("mako:vertrag/{product}"));
    publish(order("konto:resume/late", vec![resume]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(read("miss-other-debtor").await.unwrap(), "held");
    assert_eq!(pending().await.unwrap().0, "held");
    let mut alias = lift_b;
    alias["site"]["contract"] = json!(format!("mako:vertrag/{product}"));
    let mut paid_lift = order("paid-withdrawal", vec![alias]);
    paid_lift["account"] = json!("paid");
    publish(paid_lift);
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
        konto::pull(&pool, tenant, &up, &billing).await.unwrap();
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
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(read("invalid-local-malo").await.unwrap(), "rejected");
    let invalid = json!({"id":"invalid-resume","action":"resume","product":{"id":product},"site":{"component":a},"lifts":{"client_reference":"konto:suspend/1","item":""}});
    let mut invalid_suspend = first;
    invalid_suspend["id"] = json!("invalid-suspend");
    invalid_suspend["lifts"] = json!({"client_reference":"konto:suspend/1","item":"first"});
    publish(order("invalid-targets", vec![invalid, invalid_suspend]));
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    let rejected: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM konto_order_items WHERE tenant=$1 AND reference='invalid-targets' AND state='rejected' AND reason='order.invalid'")
        .bind(tenant).fetch_one(&pool).await.unwrap();
    assert_eq!(rejected, 2);
    let count = event_count().await.unwrap();
    konto::pull(&pool, tenant, &up, &billing).await.unwrap();
    assert_eq!(event_count().await.unwrap(), count);
    crate::capture_sales_events(&pool).await;
    server.abort();
}

/// konto learns who a customer's bills go to from
/// `account-holder@1`, sent per bound account with `Idempotency-Key` equal to
/// `client_reference`, and again only when the statement's content changes.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_account_holder_is_stated_once_per_change() {
    let (pool, _db) = test_pool().await;
    let tenant = "stadtwerk";
    let customer = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("holder");
    let mut unbound = vertrag_input("holder-unbound").komponenten.remove(0);
    unbound.malo_id = Some("51238696020".into());
    input.komponenten.push(unbound);
    let created = pg::insert_versorgungsvertrag(&pool, customer, tenant, "9900357000004", &input)
        .await
        .unwrap();
    sqlx::query("UPDATE vertragskomponenten SET status='AKTIV' WHERE tenant=$1 AND vertrag_id=$2")
        .bind(tenant)
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
    let bound = created.komponenten[0].id;
    let misbound = created.komponenten[1].id;
    let contract = format!("mako:vertrag/{}", created.vertrags_nr);
    let binding = |component, contract: &str, account| {
        json!({"site":{"id":format!("binding-{component}"),"engine":"mako","component":component,
            "contract":contract,"product":created.id,"account":account,"extensions":{},
            "active":true,"purpose":"supply"}})
    };
    // A binding naming another contract is konto's error; the customer's name
    // and address must not reach that account.
    let sites = BTreeMap::from([
        (bound.to_string(), binding(bound, &contract, "K 100/7")),
        (
            misbound.to_string(),
            binding(misbound, "mako:vertrag/foreign", "foreign"),
        ),
    ]);

    let posted = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let sink = Arc::clone(&posted);
    let api = Router::new()
        .route(
            "/v1/sites",
            get(move |Query(q): Query<BTreeMap<String, String>>| {
                let found = q.get("component").and_then(|c| sites.get(c).cloned());
                async move { found.map(Json).ok_or(StatusCode::NOT_FOUND) }
            }),
        )
        .route(
            "/v1/accounts/{account}/holder",
            axum::routing::post(
                move |axum::extract::Path(account): axum::extract::Path<String>,
                      headers: HeaderMap,
                      Json(doc): Json<Value>| {
                    let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                    sink.lock().unwrap().push((account, key, doc));
                    async { Json(json!({"use":"now"})) }
                },
            ),
        );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
    let up = Upstream::new(
        "kontod",
        &base,
        Some("producer".to_owned().into()),
        mako_service::http::default_client(),
    );

    assert_eq!(
        konto::holder::reconcile(&pool, tenant, &up).await.unwrap(),
        1
    );
    {
        let sent = posted.lock().unwrap();
        assert_eq!(sent.len(), 1, "nothing reaches the misbound account");
        let (account, key, doc) = &sent[0];
        assert_eq!(
            account, "K 100/7",
            "the account path segment is encoded and decoded"
        );
        assert_eq!(key, doc["client_reference"].as_str().unwrap());
        assert_eq!(doc["holder"], format!("mako:holder/{customer}"));
        assert_eq!(
            doc["contracts"],
            json!([contract]),
            "only the bound contract is named"
        );
        assert_eq!(doc["party"]["family_name"], "Mustermann");
        assert_eq!(doc["delivery"]["channel"], "post");
        if let Ok(path) = std::env::var("HOLDER_SAMPLE") {
            std::fs::write(path, serde_json::to_vec_pretty(doc).unwrap()).unwrap();
        }
    }

    assert_eq!(
        konto::holder::reconcile(&pool, tenant, &up).await.unwrap(),
        0,
        "an unchanged statement is not sent again"
    );

    // An update whose transaction began before the last round read the row
    // commits with an updated_at older than that round: it is still a change.
    sqlx::query(
        "UPDATE kunden SET geschaeftspartner = jsonb_set(geschaeftspartner, '{adresse,ort}', '\"Bonn\"'),
                updated_at = '2026-01-01T00:00:00Z' WHERE id = $1",
    )
    .bind(customer)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        konto::holder::reconcile(&pool, tenant, &up).await.unwrap(),
        1
    );
    let sent = posted.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].2["postal_address"]["city"], "Bonn");
    assert_ne!(
        sent[0].1, sent[1].1,
        "a changed statement carries a new reference"
    );
    server.abort();
}
