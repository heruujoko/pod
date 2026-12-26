//! Typed settings read from the environment.
//!
//! | Variable | Default |
//! |---|---|
//! | `SERVICE_NAME` | the name of the binary |
//! | `HTTP_ADDR` | `0.0.0.0:8080` |
//! | `GRPC_ADDR` | `0.0.0.0:50051` |
//! | `REQUEST_TIMEOUT_MS` | `30000` |
//! | `SHUTDOWN_DELAY_MS` | `2000` |
//! | `OTEL_EXPORTER_OTLP_ENDPOINT` | no telemetry is exported |
//! | `EXTERNAL_<NAME>_TRANSPORT` | required: `grpc` or `http` |
//! | `EXTERNAL_<NAME>_ENDPOINT` | required |
//! | `EXTERNAL_<NAME>_TIMEOUT_MS` | `3000` |
// pod:attach:config-docs

// pod:attach:config-imports
use axum::http::Uri;
use pod_core::TransportKind;
use std::{ffi::OsString, fmt, net::SocketAddr, num::NonZeroU32, time::Duration};
use url::Url;

/// `pod-cli init` changes this together with the name of the binary.
const DEFAULT_SERVICE_NAME: &str = "pod-service";

pub struct Config {
    pub server: ServerConfig,
    // pod:example:start
    pub upstream: ExternalConfig,
    // pod:example:end
    // pod:attach:config-fields
}

/// Settings that every service has. Not `Debug`, because the endpoint may carry credentials.
pub struct ServerConfig {
    /// Identifies this service in logs, and to upstreams as `x-caller-service`.
    pub service_name: String,
    pub http_addr: SocketAddr,
    pub grpc_addr: SocketAddr,
    pub request_timeout: Duration,
    pub shutdown_delay: Duration,
    /// The collector of metrics and traces, which receives OTLP over gRPC.
    pub otlp_endpoint: Option<String>,
}

/// Settings of one outgoing dependency. Not `Debug`, because the endpoint may carry credentials.
pub struct ExternalConfig {
    pub transport: TransportKind,
    pub endpoint: String,
    pub timeout: Duration,
}

impl Config {
    /// Read the settings through `lookup`, which returns the value of an environment variable.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, ConfigError> {
        let mut reader = Reader::new(&lookup);
        // Read everything before giving up on anything, so that all problems are reported at once.
        let server = ServerConfig::read(&mut reader);
        // pod:example:start
        let upstream = ExternalConfig::read(&mut reader, "UPSTREAM");
        // pod:example:end
        // pod:attach:config-read
        reader.finish(|| {
            Some(Self {
                server: server?,
                // pod:example:start
                upstream: upstream?,
                // pod:example:end
                // pod:attach:config-values
            })
        })
    }
}

impl ServerConfig {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, ConfigError> {
        let mut reader = Reader::new(&lookup);
        let server = Self::read(&mut reader);
        reader.finish(|| server)
    }

    fn read(reader: &mut Reader) -> Option<Self> {
        let service_name = read_service_name(reader);
        let address = "an IP address and port, such as 127.0.0.1:8080";
        let parse = |value: &str| value.parse().ok();
        let http_addr = reader.read("HTTP_ADDR", Some("0.0.0.0:8080"), address, parse);
        let grpc_addr = reader.read("GRPC_ADDR", Some("0.0.0.0:50051"), address, parse);
        let timeout = reader.read(
            "REQUEST_TIMEOUT_MS",
            Some("30000"),
            "a whole number of milliseconds from 1 to 4294967295",
            |value| value.parse::<NonZeroU32>().ok(),
        );
        let shutdown_delay = reader.read(
            "SHUTDOWN_DELAY_MS",
            Some("2000"),
            "a whole number of milliseconds from 0 to 4294967295",
            |value| value.parse::<u32>().ok(),
        );
        // OpenTelemetry defines that an empty value means unset.
        let otlp_endpoint = "OTEL_EXPORTER_OTLP_ENDPOINT";
        let otlp_endpoint = if (reader.lookup)(otlp_endpoint).is_none_or(|v| v.is_empty()) {
            Some(None)
        } else {
            reader.read(otlp_endpoint, None, ENDPOINT, |value| {
                is_endpoint(value).then(|| Some(value.to_owned()))
            })
        };
        Some(Self {
            otlp_endpoint: otlp_endpoint?,
            shutdown_delay: Duration::from_millis(shutdown_delay?.into()),
            request_timeout: Duration::from_millis(timeout?.get().into()),
            service_name: service_name?,
            http_addr: http_addr?,
            grpc_addr: grpc_addr?,
        })
    }
}

/// The name for logging, which starts before the other settings are read. If it is invalid, this is the
/// default, and `ServerConfig` reports the problem.
pub fn service_name(lookup: impl Fn(&str) -> Option<OsString>) -> String {
    read_service_name(&mut Reader::new(&lookup)).unwrap_or_else(|| DEFAULT_SERVICE_NAME.into())
}

fn read_service_name(reader: &mut Reader) -> Option<String> {
    reader.read(
        "SERVICE_NAME",
        Some(DEFAULT_SERVICE_NAME),
        "non-empty printable ASCII without spaces",
        // It is sent as a header value.
        |value| {
            let valid = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic());
            valid.then(|| value.to_owned())
        },
    )
}

impl ExternalConfig {
    /// Read only the settings of the dependency called `name`, in upper case.
    pub fn from_lookup(
        name: &str,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, ConfigError> {
        let mut reader = Reader::new(&lookup);
        let external = Self::read(&mut reader, name);
        reader.finish(|| external)
    }

    /// Read the `EXTERNAL_<name>_*` variables.
    fn read(reader: &mut Reader, name: &str) -> Option<Self> {
        let transport = reader.read(
            &format!("EXTERNAL_{name}_TRANSPORT"),
            None,
            "`grpc` or `http`",
            |value| match value {
                "grpc" => Some(TransportKind::Grpc),
                "http" => Some(TransportKind::Http),
                _ => None,
            },
        );
        let endpoint = reader.read(
            &format!("EXTERNAL_{name}_ENDPOINT"),
            None,
            ENDPOINT,
            |value| is_endpoint(value).then(|| value.to_owned()),
        );
        let timeout = reader.read(
            &format!("EXTERNAL_{name}_TIMEOUT_MS"),
            Some("3000"),
            "a whole number of milliseconds from 1 to 4294967295",
            |value| value.parse::<NonZeroU32>().ok(),
        );
        Some(Self {
            transport: transport?,
            endpoint: endpoint?,
            timeout: Duration::from_millis(timeout?.get().into()),
        })
    }
}

/// What `is_endpoint` accepts.
const ENDPOINT: &str = "an http or https URL without a query or fragment";

fn is_endpoint(value: &str) -> bool {
    // The HTTP client parses endpoints as `Url` and the gRPC client as `Uri`. Each accepts values
    // that the other rejects.
    value
        .parse::<Uri>()
        .is_ok_and(|uri| uri.scheme().is_some() && uri.host().is_some_and(|host| !host.is_empty()))
        && Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

/// Lists every missing or invalid variable. Values are left out, because they may be secret.
#[derive(Debug)]
pub struct ConfigError {
    problems: Vec<String>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid configuration: {}", self.problems.join("; "))
    }
}

impl std::error::Error for ConfigError {}

/// Reads variables and collects the problems found on the way.
struct Reader<'a> {
    lookup: &'a dyn Fn(&str) -> Option<OsString>,
    problems: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(lookup: &'a dyn Fn(&str) -> Option<OsString>) -> Self {
        Self {
            lookup,
            problems: Vec::new(),
        }
    }

    /// Read one variable. `expected` completes the sentence "`name` must be ...".
    fn read<T>(
        &mut self,
        name: &str,
        default: Option<&str>,
        expected: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        let value = (self.lookup)(name).or_else(|| default.map(OsString::from));
        let parsed = value.as_ref().and_then(|value| parse(value.to_str()?));
        if parsed.is_none() {
            let state = if value.is_some() {
                ""
            } else {
                "is not set and "
            };
            self.problems
                .push(format!("{name} {state}must be {expected}"));
        }
        parsed
    }

    /// `config` returns `None` only if a variable it needs was reported as a problem.
    fn finish<T>(self, config: impl FnOnce() -> Option<T>) -> Result<T, ConfigError> {
        config().ok_or(ConfigError {
            problems: self.problems,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Every variable without a default.
    const VALID: &[(&str, &str)] = &[
        // pod:example:start
        ("EXTERNAL_UPSTREAM_TRANSPORT", "grpc"),
        ("EXTERNAL_UPSTREAM_ENDPOINT", "http://127.0.0.1:50052"),
        // pod:example:end
        // pod:attach:config-test-env
    ];

    /// Parse the valid settings with `overrides` applied.
    fn config(overrides: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let env: HashMap<_, _> = VALID.iter().chain(overrides).copied().collect();
        Config::from_lookup(|name| env.get(name).map(OsString::from))
    }

    /// The same for the settings of one dependency.
    fn external(overrides: &[(&str, &str)]) -> Result<ExternalConfig, ConfigError> {
        let valid = [
            ("EXTERNAL_BILLING_TRANSPORT", "grpc"),
            ("EXTERNAL_BILLING_ENDPOINT", "http://127.0.0.1:50052"),
        ];
        let env: HashMap<_, _> = valid.iter().chain(overrides).copied().collect();
        ExternalConfig::from_lookup("BILLING", |name| env.get(name).map(OsString::from))
    }

    #[track_caller]
    fn problems<T>(result: Result<T, ConfigError>) -> Vec<String> {
        result.err().expect("must be rejected").problems
    }

    #[test]
    fn shutdown_delay_is_validated() {
        for value in ["", "-1", "1.5", "4294967296"] {
            assert!(config(&[("SHUTDOWN_DELAY_MS", value)]).is_err(), "{value}");
        }
        assert_eq!(
            config(&[]).unwrap().server.shutdown_delay,
            Duration::from_secs(2)
        );
        for (value, millis) in [("0", 0), ("4294967295", u32::MAX)] {
            assert_eq!(
                config(&[("SHUTDOWN_DELAY_MS", value)])
                    .unwrap()
                    .server
                    .shutdown_delay,
                Duration::from_millis(millis.into())
            );
        }
    }

    #[test]
    fn request_timeout_is_validated() {
        assert_eq!(
            config(&[]).unwrap().server.request_timeout,
            Duration::from_secs(30)
        );
        for value in ["0", "-1", "1.5", "4294967296"] {
            assert!(config(&[("REQUEST_TIMEOUT_MS", value)]).is_err(), "{value}");
        }
        assert_eq!(
            config(&[("REQUEST_TIMEOUT_MS", "1")])
                .unwrap()
                .server
                .request_timeout,
            Duration::from_millis(1)
        );
    }

    #[test]
    fn defaults_apply() {
        let config = config(&[]).ok().unwrap();
        assert_eq!(config.server.service_name, DEFAULT_SERVICE_NAME);
        assert_eq!(config.server.http_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(config.server.grpc_addr.to_string(), "0.0.0.0:50051");
        assert_eq!(config.server.otlp_endpoint, None);

        let external = external(&[]).ok().unwrap();
        assert_eq!(external.transport, TransportKind::Grpc);
        assert_eq!(external.endpoint, "http://127.0.0.1:50052");
        assert_eq!(external.timeout, Duration::from_secs(3));
    }

    #[test]
    fn every_setting_can_be_changed() {
        let config = config(&[
            ("SERVICE_NAME", "billing"),
            ("HTTP_ADDR", "127.0.0.1:1"),
            ("GRPC_ADDR", "[::1]:2"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://user:pw@host"),
        ])
        .ok()
        .unwrap();
        assert_eq!(config.server.service_name, "billing");
        assert_eq!(config.server.http_addr.to_string(), "127.0.0.1:1");
        assert_eq!(config.server.grpc_addr.to_string(), "[::1]:2");
        let otlp_endpoint = config.server.otlp_endpoint.as_deref();
        assert_eq!(otlp_endpoint, Some("https://user:pw@host"));

        let external = external(&[
            ("EXTERNAL_BILLING_TRANSPORT", "http"),
            ("EXTERNAL_BILLING_ENDPOINT", "https://user:pw@host/base"),
            ("EXTERNAL_BILLING_TIMEOUT_MS", "250"),
        ])
        .ok()
        .unwrap();
        assert_eq!(external.transport, TransportKind::Http);
        assert_eq!(external.endpoint, "https://user:pw@host/base");
        assert_eq!(external.timeout, Duration::from_millis(250));
    }

    #[test]
    fn the_name_for_logging_is_valid_or_the_default() {
        for (value, name) in [
            (None, DEFAULT_SERVICE_NAME),
            (Some("billing"), "billing"),
            (Some(""), DEFAULT_SERVICE_NAME),
            (Some("two words"), DEFAULT_SERVICE_NAME),
        ] {
            assert_eq!(service_name(|_| value.map(OsString::from)), name);
        }
    }

    #[test]
    fn each_invalid_value_is_rejected() {
        #[track_caller]
        fn rejected<T>(name: &str, value: &str, result: Result<T, ConfigError>) {
            let problems = problems(result);
            assert_eq!(problems.len(), 1, "{name}={value}: {problems:?}");
            let expected = format!("{name} must be ");
            assert!(problems[0].starts_with(&expected), "{problems:?}");
        }
        for (name, values) in [
            ("SERVICE_NAME", &["", "two words", "é", "a\nb"][..]),
            ("HTTP_ADDR", &["", "8080", "localhost:8080"]),
            ("GRPC_ADDR", &["127.0.0.1", "127.0.0.1:99999"]),
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                &["host:4317", "ftp://host", "http://host/?q=1"],
            ),
        ] {
            for value in values {
                rejected(name, value, config(&[(name, value)]));
            }
        }
        for (name, values) in [
            ("EXTERNAL_BILLING_TRANSPORT", &["", "GRPC", "tcp"][..]),
            (
                "EXTERNAL_BILLING_ENDPOINT",
                &[
                    "",
                    "host:80",
                    "ftp://host",
                    "http://",
                    "http:127.0.0.1",
                    "http:/host",
                    "http:///host",
                    "http://host/?q=1",
                    "http://host/#f",
                    "http://ho st",
                ],
            ),
            (
                "EXTERNAL_BILLING_TIMEOUT_MS",
                &["", "0", "-1", "1.5", "3s", "4294967296"],
            ),
        ] {
            for value in values {
                rejected(name, value, external(&[(name, value)]));
            }
        }
    }

    #[test]
    fn all_problems_are_reported_at_once_without_values() {
        #[track_caller]
        fn reports_all<T>(
            env: &[(&str, &str)],
            read: impl Fn(&dyn Fn(&str) -> Option<OsString>) -> Result<T, ConfigError>,
        ) -> String {
            let vars: HashMap<_, _> = env.iter().copied().collect();
            let result = read(&|name| vars.get(name).map(OsString::from));
            let message = result.err().unwrap().to_string();
            for (name, _) in env {
                assert!(message.contains(name), "missing {name} in: {message}");
            }
            assert!(!message.contains("hunter2"), "{message}");
            message
        }
        let server = [
            ("SERVICE_NAME", ""),
            ("HTTP_ADDR", "hunter2"),
            ("GRPC_ADDR", "hunter2"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "ftp://user:hunter2@host"),
        ];
        reports_all(&server, |lookup| Config::from_lookup(lookup));
        let external = [
            ("EXTERNAL_BILLING_ENDPOINT", "ftp://user:hunter2@host"),
            ("EXTERNAL_BILLING_TIMEOUT_MS", "hunter2"),
        ];
        let message = reports_all(&external, |lookup| {
            ExternalConfig::from_lookup("BILLING", lookup)
        });
        assert!(message.contains("EXTERNAL_BILLING_TRANSPORT is not set"));
    }

    #[cfg(unix)]
    #[test]
    fn values_that_are_not_utf8_are_rejected() {
        use std::os::unix::ffi::OsStringExt;
        let result = ServerConfig::from_lookup(|name| {
            (name == "SERVICE_NAME").then(|| OsString::from_vec(vec![0xff]))
        });
        let error = result.err().unwrap().to_string();
        assert!(error.contains("SERVICE_NAME must be"), "{error}");
    }

    #[test]
    fn the_server_alone_needs_no_dependencies() {
        assert!(ServerConfig::from_lookup(|_| None).is_ok());
        let problems = match Config::from_lookup(|_| None) {
            Ok(_) => Vec::new(),
            Err(error) => error.problems,
        };
        assert_eq!(problems.len(), VALID.len(), "{problems:?}");
    }

    // pod:example:start
    #[test]
    fn the_upstream_is_read_and_reported_with_the_rest() {
        let upstream = config(&[]).ok().unwrap().upstream;
        assert_eq!(upstream.endpoint, "http://127.0.0.1:50052");
        let message = config(&[
            ("SERVICE_NAME", ""),
            ("EXTERNAL_UPSTREAM_ENDPOINT", "ftp://user:hunter2@host"),
            ("EXTERNAL_UPSTREAM_TIMEOUT_MS", "hunter2"),
        ]);
        let message = message.err().unwrap().to_string();
        for name in ["SERVICE_NAME", "UPSTREAM_ENDPOINT", "UPSTREAM_TIMEOUT_MS"] {
            assert!(message.contains(name), "missing {name} in: {message}");
        }
        assert!(!message.contains("hunter2"), "{message}");
    }
    // pod:example:end
}
