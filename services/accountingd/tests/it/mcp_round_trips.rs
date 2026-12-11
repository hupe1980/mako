//! MCP conformance against the demo accounting router.

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_mcp_server_passes_the_round_trips() {
    let (app, _pool, _pg) = super::router_builds::dev_app().await;
    mako_service::mcp::conformance::round_trips(app, "/mcp", "get_policy").await;
}
