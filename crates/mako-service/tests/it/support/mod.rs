use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use testcontainers::runners::AsyncRunner as _;
use testcontainers::{ContainerAsync, ImageExt as _};
use testcontainers_modules::postgres::Postgres;

pub type Database = (PgPool, ContainerAsync<Postgres>);

/// The test owns the container for as long as it uses the pool.
pub async fn postgres(max_connections: u32) -> Database {
    let database = format!("test_{}", uuid::Uuid::new_v4().simple());
    for attempt in 1..=2 {
        let container = Postgres::default()
            .with_db_name(&database)
            .with_tag("17-alpine")
            .start()
            .await
            .expect("start PostgreSQL");
        let host = container.get_host().await.expect("Docker host");
        // Docker can report a ready server before its host port is published.
        let port_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let port = loop {
            match container.get_host_port_ipv4(5432).await {
                Ok(port) => break port,
                Err(testcontainers::TestcontainersError::PortNotExposed { .. })
                    if tokio::time::Instant::now() < port_deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => panic!("PostgreSQL port on {host}: {error}"),
            }
        };
        let url = format!("postgres://postgres:postgres@{host}:{port}/{database}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match PgPoolOptions::new()
                .max_connections(max_connections)
                .connect(&url)
                .await
            {
                Ok(pool) => return (pool, container),
                Err(sqlx::Error::Io(_)) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                // Another protocol on the published port cannot become PostgreSQL by reconnecting.
                Err(sqlx::Error::Protocol(error)) if attempt == 1 => {
                    eprintln!(
                        "Replacing Docker port {port} after invalid PostgreSQL response: {error}"
                    );
                    break;
                }
                Err(error) => panic!("connect to PostgreSQL on {host}:{port}: {error}"),
            }
        }
    }
    unreachable!("the second attempt either connects or reports the database error")
}
