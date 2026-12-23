//! PostgreSQL: the connection pool, migrations, and readiness check.
//!
//! Implement the port traits of `domain` in sibling modules, on types that hold a `Postgres`.

use anyhow::{Context, Result};
use pod_core::{AppError, ErrorKind, HealthCheck};
use sqlx::{
    migrate::MigrateError,
    postgres::{PgConnectOptions, PgPoolOptions},
    Connection, PgConnection, PgPool,
};
use std::{future::Future, time::Duration};
use tokio::time::timeout;
use url::Url;

/// Limit for connecting at startup.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Limit for applying all pending migrations, including the wait for another instance that is
/// applying them. On expiry startup fails and the connection is dropped. An unfinished
/// transactional migration rolls back on disconnect, but one marked `-- no-transaction` can
/// leave changes applied without a migration record; inspect and repair it before retrying.
/// Raise the limit before adding a slow migration.
const MIGRATION_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a query may wait for a connection from the pool.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
/// Per instance. All instances together must stay below `max_connections` of the server.
const MAX_CONNECTIONS: u32 = 10;

/// The value of `DATABASE_URL`. Not `Debug`, because it carries credentials.
pub struct DatabaseUrl(PgConnectOptions);

impl DatabaseUrl {
    pub const EXPECTED: &str = "a postgres:// URL with a host and a database name, and with no \
        parameters except sslmode, sslrootcert, sslcert, sslkey, application_name, and options";

    pub fn parse(value: &str) -> Option<Self> {
        let url = Url::parse(value).ok()?;
        let valid = matches!(url.scheme(), "postgres" | "postgresql")
            // sqlx would silently use defaults instead.
            && url.host_str().is_some_and(|host| !host.is_empty())
            && url.path().len() > 1
            && url.fragment().is_none()
            // sqlx logs the values of parameters that it does not know.
            && url.query_pairs().all(|(name, _)| {
                matches!(
                    &*name,
                    "sslmode" | "sslrootcert" | "sslcert" | "sslkey" | "application_name" | "options"
                )
            });
        if !valid {
            return None;
        }
        value.parse().ok().map(Self)
    }
}

/// Cheap to clone. Clones share one pool.
#[derive(Clone)]
pub struct Postgres {
    pool: PgPool,
}

impl Postgres {
    /// Apply pending migrations and open the pool. Fails if the database cannot be reached: without
    /// its migrations, the service would run against an unknown schema.
    pub async fn connect(url: &DatabaseUrl) -> Result<Self> {
        // Not from the pool, which would retry until its timeout and then hide the cause.
        let connect = PgConnection::connect_with(&url.0);
        let mut connection = within(CONNECT_TIMEOUT, connect)
            .await
            .context("connecting to the database in DATABASE_URL")?;

        let mut migrator = sqlx::migrate!();
        // After a rollback, the database has migrations that this release does not know.
        migrator.set_ignore_missing(true);
        within(MIGRATION_TIMEOUT, async {
            migrator.run(&mut connection).await?;
            Ok::<_, MigrateError>(connection.close().await?)
        })
        .await
        .context("migrating the database in DATABASE_URL")?;

        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_lazy_with(url.0.clone());
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

async fn within<T, E>(limit: Duration, work: impl Future<Output = Result<T, E>>) -> Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let result = timeout(limit, work).await;
    Ok(result.with_context(|| format!("not finished after {limit:?}"))??)
}

#[async_trait::async_trait]
impl HealthCheck for Postgres {
    fn name(&self) -> &str {
        "postgres"
    }

    async fn check(&self) -> Result<(), AppError> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| AppError::new(ErrorKind::UpstreamUnavailable, "").with_source(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn only_explicit_postgres_urls_are_accepted() {
        for value in [
            "postgres://user:pw@db.example.com/orders",
            "postgresql://user@[::1]:5433/orders?sslmode=verify-full&application_name=orders",
        ] {
            assert!(DatabaseUrl::parse(value).is_some(), "{value}");
        }
        for value in [
            "",
            "db.example.com",
            "mysql://user@host/orders",
            "postgres:///orders",
            "postgres://host",
            "postgres://host/",
            "postgres://host:port/orders",
            "postgres://host/orders?sslmode=maybe",
            "postgres://host/orders?pasword=hunter2",
            "postgres://host/orders#fragment",
        ] {
            assert!(DatabaseUrl::parse(value).is_none(), "{value}");
        }
    }

    /// Connect to `server`, which is not a database, and return the error.
    async fn connect_error(server: &TcpListener) -> String {
        let port = server.local_addr().unwrap().port();
        let url = format!("postgres://user:hunter2@127.0.0.1:{port}/orders");
        let result = Postgres::connect(&DatabaseUrl::parse(&url).unwrap()).await;
        let error = format!("{:#}", result.err().unwrap());
        assert!(error.contains("DATABASE_URL"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
        error
    }

    // Time is paused, so the timeout elapses at once.
    #[tokio::test(start_paused = true)]
    async fn a_database_that_does_not_answer_is_an_error() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let error = connect_error(&silent).await;
        assert!(error.contains("not finished after 5s"), "{error}");
    }

    #[tokio::test]
    async fn a_database_that_hangs_up_is_an_error() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let hang_up = server.try_clone().unwrap();
        std::thread::spawn(move || drop(hang_up.accept()));
        let error = connect_error(&server).await;
        assert!(!error.contains("not finished"), "{error}");
    }
}
