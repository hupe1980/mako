use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use testcontainers::runners::AsyncRunner as _;
use testcontainers::{ContainerAsync, ImageExt as _};
use testcontainers_modules::postgres::Postgres;

/// A connection pool and the container that owns its database.
pub type Database = (PgPool, ContainerAsync<Postgres>);

/// The test owns the container for as long as it uses the pool.
pub async fn postgres(max_connections: u32) -> Database {
    let database = format!("test_{}", uuid::Uuid::new_v4().simple());
    'container: for attempt in 1..=2 {
        let container = Postgres::default()
            .with_db_name(&database)
            .with_tag("17-alpine")
            // Request a dynamic binding for PostgreSQL explicitly. PublishAllPorts
            // can leave a running server without a host mapping.
            .with_mapped_port(0, 5432.into())
            .start()
            .await
            .expect("start PostgreSQL");
        let host = container.get_host().await.expect("Docker host");
        // Match the IPv4 port below even when localhost resolves to ::1 first.
        let host = host.to_string();
        let host = if host == "localhost" {
            "127.0.0.1"
        } else {
            &host
        };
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
                Err(error @ testcontainers::TestcontainersError::PortNotExposed { .. })
                    if attempt == 1 =>
                {
                    eprintln!("Replacing PostgreSQL container without a published port: {error}");
                    continue 'container;
                }
                Err(error) => panic!("PostgreSQL port on {host}: {error}"),
            }
        };
        // The disposable server has no TLS. Every pooled connection must use
        // the same transport as clients built from the pool's URL.
        let url = format!("postgres://postgres:postgres@{host}:{port}/{database}?sslmode=disable");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match PgPoolOptions::new()
                .max_connections(max_connections)
                .acquire_timeout(Duration::from_secs(10))
                .connect(&url)
                .await
            {
                Ok(pool) => return (pool, container),
                Err(sqlx::Error::Io(ref io))
                    if io.kind() != std::io::ErrorKind::UnexpectedEof
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                // This container owns both the credentials and the uniquely named database.
                Err(error)
                    if attempt == 1
                        && (matches!(
                            error,
                            sqlx::Error::Protocol(_)
                                | sqlx::Error::Io(_)
                                | sqlx::Error::PoolTimedOut
                        ) || error.as_database_error().is_some_and(|db| {
                            matches!(db.code().as_deref(), Some("28P01" | "3D000"))
                        })) =>
                {
                    eprintln!(
                        "Replacing Docker port {port} after unexpected PostgreSQL response: {error}"
                    );
                    break;
                }
                Err(error) => panic!("connect to PostgreSQL on {host}:{port}: {error}"),
            }
        }
    }
    unreachable!("the second attempt either connects or reports the database error")
}

/// Reconnect to the same isolated database for code paths that require a URL.
#[must_use]
pub fn database_url(pool: &PgPool) -> String {
    use sqlx::ConnectOptions as _;
    pool.connect_options().to_url_lossy().into()
}
