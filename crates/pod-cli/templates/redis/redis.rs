//! Redis: the shared connection and readiness check.
//!
//! Implement the port traits of `domain` in sibling modules, on types that hold a `Redis`.

use pod_core::{AppError, ErrorKind, HealthCheck};
use redis::{
    aio::{ConnectionManager, ConnectionManagerConfig},
    Client, RedisResult,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

/// Limit for each connection attempt, including the TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Limit for the answer to each command. Raise it before using blocking commands such as `BLPOP`.
const RESPONSE_TIMEOUT: Duration = Duration::from_millis(500);

/// The value of `REDIS_URL`. Not `Debug`, because it carries credentials.
pub struct RedisUrl(Client);

impl RedisUrl {
    pub const EXPECTED: &str =
        "a redis:// or rediss:// (TLS) URL with a host and, optionally, a database number";

    pub fn parse(value: &str) -> Option<Self> {
        let url = Url::parse(value).ok()?;
        let valid = matches!(url.scheme(), "redis" | "rediss")
            && url.host_str().is_some_and(|host| !host.is_empty())
            // `#insecure` would turn off certificate checks.
            && url.fragment().is_none();
        if !valid {
            return None;
        }
        // Does not connect.
        Client::open(url).ok().map(Self)
    }
}

/// Cheap to clone. Clones share one connection.
#[derive(Clone)]
pub struct Redis {
    client: Client,
    state: Arc<Mutex<State>>,
}

struct State {
    connection: ConnectionManager,
    generation: u64,
    last_reset: Option<Instant>,
}

fn manager(client: Client) -> RedisResult<ConnectionManager> {
    let config = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(RESPONSE_TIMEOUT))
        // During an outage, commands would otherwise wait for the retries. Without them, a command
        // fails at once and the next one tries to connect again.
        .set_number_of_retries(0);
    ConnectionManager::new_lazy_with_config(client, config)
}

impl Redis {
    /// Connects on first use. Must be called within a Tokio runtime.
    ///
    /// An unreachable Redis fails readiness, not startup: there is nothing to prepare in it, and the
    /// connection recovers while the service runs, so exiting would only add restarts to the outage.
    pub fn new(url: &RedisUrl) -> RedisResult<Self> {
        let client = url.0.clone();
        let connection = manager(client.clone())?;
        Ok(Self {
            client,
            state: Arc::new(Mutex::new(State {
                connection,
                generation: 0,
                last_reset: None,
            })),
        })
    }

    /// The connection to run commands on, such as those of `redis::AsyncCommands`.
    ///
    /// Call this for each use and do not store the result: after a failed login, the readiness check
    /// replaces the connection, and a stored one would keep failing.
    pub fn connection(&self) -> ConnectionManager {
        self.state.lock().unwrap().connection.clone()
    }
}

#[async_trait::async_trait]
impl HealthCheck for Redis {
    fn name(&self) -> &str {
        "redis"
    }

    /// Also repairs the connection. A `ConnectionManager` reconnects by itself after an I/O error, but
    /// remembers a rejected login forever, so this replaces it. Until then, every command fails, even
    /// if the login would succeed again. The service runs the check every 2 seconds, so commands
    /// recover within a few seconds.
    async fn check(&self) -> Result<(), AppError> {
        let (mut connection, generation) = {
            let state = self.state.lock().unwrap();
            (state.connection.clone(), state.generation)
        };
        let result = redis::cmd("PING").exec_async(&mut connection).await;
        if let Err(error) = &result {
            if !error.is_io_error() {
                let mut state = self.state.lock().unwrap();
                // Only one caller replaces a failed generation, with a cooldown to bound retries.
                if state.generation == generation
                    && state
                        .last_reset
                        .is_none_or(|at| at.elapsed() >= CONNECT_TIMEOUT)
                {
                    if let Ok(connection) = manager(self.client.clone()) {
                        state.connection = connection;
                        state.generation += 1;
                        state.last_reset = Some(Instant::now());
                    }
                }
            }
        }
        result.map_err(|error| AppError::new(ErrorKind::UpstreamUnavailable, "").with_source(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{error::Error, net::TcpListener};

    #[test]
    fn only_redis_urls_with_a_host_are_accepted() {
        for value in [
            "redis://127.0.0.1",
            "redis://:pw@cache.example.com:6380/1",
            "rediss://user:pw@[::1]",
        ] {
            assert!(RedisUrl::parse(value).is_some(), "{value}");
        }
        for value in [
            "",
            "cache.example.com:6379",
            "http://host",
            "redis://",
            "redis:///1",
            "redis://host:port",
            "redis://host/first",
            "unix:///tmp/redis.sock",
            "rediss://host/#insecure",
        ] {
            assert!(RedisUrl::parse(value).is_none(), "{value}");
        }
    }

    #[tokio::test]
    async fn the_check_of_a_silent_server_fails_in_time() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = silent.local_addr().unwrap();
        for scheme in ["redis", "rediss"] {
            let url = RedisUrl::parse(&format!("{scheme}://:hunter2@{address}")).unwrap();
            let redis = Redis::new(&url).unwrap();
            // Without its timeout, the check would wait forever for the silent server.
            let error = tokio::time::timeout(Duration::from_secs(20), redis.check())
                .await
                .expect("check timed out")
                .unwrap_err();
            let cause = error.source().unwrap().to_string();
            assert!(!cause.contains("hunter2"), "{cause}");
        }
    }

    #[tokio::test]
    async fn recovers_after_authentication_is_fixed() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicBool::new(false));
        let allow = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let allow = allow.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let count: usize = line.trim().trim_start_matches('*').parse().unwrap();
                        let mut parts = Vec::new();
                        for _ in 0..count {
                            line.clear();
                            reader.read_line(&mut line).unwrap();
                            let len: usize = line.trim().trim_start_matches('$').parse().unwrap();
                            let mut bytes = vec![0; len + 2];
                            reader.read_exact(&mut bytes).unwrap();
                            parts.push(String::from_utf8_lossy(&bytes[..len]).to_uppercase());
                        }
                        let response = if parts[0] == "AUTH" && !allow.load(Ordering::SeqCst) {
                            "-WRONGPASS invalid credentials\r\n"
                        } else if parts[0] == "PING" {
                            "+PONG\r\n"
                        } else {
                            "+OK\r\n"
                        };
                        if reader.get_mut().write_all(response.as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let url = RedisUrl::parse(&format!("redis://:password@{address}")).unwrap();
        let redis = Redis::new(&url).unwrap();
        assert!(redis.check().await.is_err());
        accepted.store(true, Ordering::SeqCst);
        assert!(redis.check().await.is_ok());
    }
}
