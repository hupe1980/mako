//! A read-only heartbeat endpoint backed by a durable startup event.

use std::sync::Arc;

use axum::{Router, extract::State, routing::get};
use mako_service::{
    ApiResult, CloudEvent, Daemon, DatabaseConfig, HttpConfig, ServiceConfig, ServiceContext,
    outbox, source,
};
use secrecy::SecretString;
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    tenant: String,
    http: HttpConfig,
    database: DatabaseConfig,
    delivery: Option<Delivery>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    url: String,
    signing_secret: SecretString,
}

impl ServiceConfig for Config {
    fn database(&self) -> Option<&DatabaseConfig> {
        Some(&self.database)
    }

    fn bind_addr(&self) -> String {
        self.http.addr.clone()
    }
}

struct Heartbeat;

impl Daemon for Heartbeat {
    type Config = Config;
    const NAME: &'static str = "heartbeat";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    async fn migrate(_: &Config, pool: &PgPool) -> anyhow::Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS heartbeat_runs (tenant TEXT NOT NULL, id UUID PRIMARY KEY)",
        )
        .execute(pool)
        .await?;
        outbox::ensure_schema(pool).await?;
        Ok(())
    }

    async fn build(cfg: Arc<Config>, ctx: ServiceContext) -> anyhow::Result<Router> {
        let pool = ctx.pool().clone();
        let id = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO heartbeat_runs (tenant, id) VALUES ($1, $2)")
            .bind(&cfg.tenant)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let mut event = CloudEvent::new(
            source(Self::NAME, &cfg.tenant),
            "org.example.heartbeat.started",
            id.to_string(),
            serde_json::json!({ "run_id": id }),
        )
        .with_dataschema("urn:example:heartbeat:started:1");
        event.dataclassification = Some("internal".to_owned());
        outbox::enqueue(&mut tx, &event).await?;
        tx.commit().await?;

        if let Some(delivery) = &cfg.delivery {
            let worker = outbox::OutboxWorker::new(
                pool.clone(),
                &delivery.url,
                Some(delivery.signing_secret.clone()),
            );
            tokio::spawn(worker.run(ctx.shutdown));
        }

        Ok(Router::new()
            .route("/runs/count", get(count_runs))
            .with_state((pool, cfg.tenant.clone())))
    }
}

async fn count_runs(State((pool, tenant)): State<(PgPool, String)>) -> ApiResult<axum::Json<i64>> {
    let count = sqlx::query_scalar("SELECT count(*) FROM heartbeat_runs WHERE tenant = $1")
        .bind(tenant)
        .fetch_one(&pool)
        .await?;
    Ok(axum::Json(count))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    mako_service::run::<Heartbeat>().await
}
