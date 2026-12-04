//! The MCP round trips every mako server is held to, against this service's
//! `/mcp` as the runner mounts it: the declared revisions on `server/discover`,
//! requests on 2026-07-28 and on 2025-11-25 without a session, `Mcp-Name`
//! read, and a revision outside the declared set refused
//! (`mako_service::mcp::conformance::round_trips`). This daemon's `build`
//! opens a store of its own from `[database] url`, so it starts against a
//! real PostgreSQL.

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_mcp_server_passes_the_round_trips() {
    let (pool, url, _pg) = crate::postgres(5).await;
    let mut cfg: toml::Value = toml::from_str(include_str!("../../../../deploy/demo/edmd.toml"))
        .expect("the demo configuration parses");
    cfg["database"]["url"] = toml::Value::String(url);
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    // The demo configuration's `[archive]` names a warehouse inside its
    // container; the suite gives it a throwaway one.
    let warehouse = tempfile::tempdir().expect("warehouse tempdir");
    cfg["archive"]
        .as_table_mut()
        .expect("an [archive] table")
        .insert(
            "storage_uri".to_owned(),
            format!("file://{}", warehouse.path().display()).into(),
        );
    let cfg = cfg
        .try_into()
        .expect("the demo configuration is an edmd one");
    let app = mako_service::build_for_test_on::<edmd::Edmd>(cfg, pool)
        .await
        .expect("the router builds");
    mako_service::mcp::conformance::round_trips(app, "/mcp", "get_policy").await;
}
