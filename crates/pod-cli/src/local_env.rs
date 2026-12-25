//! `check-local-env`: keeps local runs away from shared databases and services.

use anyhow::{ensure, Result};
use std::ffi::OsString;
use url::Url;

/// Fail if any variable that names a dependency points to another machine. The error lists the
/// variables but not their values, which may contain credentials.
pub fn check(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Result<()> {
    let mut refused: Vec<String> = vars
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value)))
        .filter(|(name, value)| is_dependency(name) && !value.to_str().is_some_and(is_loopback))
        .map(|(name, _)| name)
        .collect();
    refused.sort();
    ensure!(
        refused.is_empty(),
        "refusing to run locally: {} must be a URL whose host is localhost, 127.0.0.1, or [::1], \
         without parameters that override the host",
        refused.join(", ")
    );
    Ok(())
}

fn is_dependency(name: &str) -> bool {
    matches!(
        name,
        "DATABASE_URL"
            | "REDIS_URL"
            | "OTEL_EXPORTER_OTLP_ENDPOINT"
            | "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"
            | "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"
    ) || (name.starts_with("EXTERNAL_") && name.ends_with("_ENDPOINT"))
}

/// Whether every client would connect to this machine for `value`.
fn is_loopback(value: &str) -> bool {
    // URL parsers disagree about these, so the client might see a different host than we do.
    let ambiguous = |c: char| c == '\\' || c.is_whitespace() || c.is_control();
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if value.contains(ambiguous) || authority.matches('@').count() > 1 {
        return false;
    }

    let Ok(url) = Url::parse(value) else {
        return false;
    };
    // Postgres clients let these parameters replace the host.
    let overrides_host = url.query_pairs().any(|(key, _)| {
        ["host", "hostaddr", "service"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
    });
    // Inspect the original authority: Url canonicalizes spellings such as 127.1 and
    // expanded IPv6, which are not necessarily matched by every client's NO_PROXY logic.
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let allowed = host_port == "[::1]"
        || host_port.starts_with("[::1]:")
        || host_port
            .split(':')
            .next()
            .is_some_and(|host| host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1");
    !overrides_host && allowed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_one(name: &str, value: &str) -> Result<()> {
        check([(name.into(), value.into())])
    }

    #[test]
    fn loopback_urls_are_accepted() {
        for value in [
            "http://127.0.0.1:50052",
            "http://localhost:8081/base",
            "http://[::1]:8081",
            "postgres://u:p@127.0.0.1:5432/db?sslmode=disable",
            "postgres://u:p@LOCALHOST/db",
            "postgres://[::1]/db",
            "redis://:pw@127.0.0.1:6379/0",
        ] {
            assert!(check_one("DATABASE_URL", value).is_ok(), "{value}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for value in [
            "",
            "127.0.0.1:5432",
            "http:127.0.0.1",
            "host=127.0.0.1 user=u",
            "http://evil.com",
            "http://127.0.0.1.evil.com",
            "http://localhost.evil.com",
            "http://localhost@evil.com",
            "http://127.0.0.1:80@evil.com",
            "http://evil.com/?x=127.0.0.1",
            "http://evil.com#@127.0.0.1",
            "http://evil.com/@127.0.0.1",
            "http://127.0.0.1\\@evil.com",
            "http://evil.com\\@127.0.0.1",
            "http://127.0.0.1\t.evil.com",
            " http://127.0.0.1",
            "http://127.0.0.2",
            "http://127.1",
            "http://0x7f000001",
            "http://[0:0:0:0:0:0:0:1]",
            "http://0.0.0.0",
            "http://10.0.0.1",
            "http://[::ffff:10.0.0.1]",
            "postgres:///db",
            "postgres://127.0.0.1,evil.com/db",
            "postgres://127.0.0.1:5432,evil.com:5432/db",
            "postgres://u@evil.com@127.0.0.1/db",
            "postgres://u@127.0.0.1/db?host=evil.com",
            "postgres://u@127.0.0.1/db?hostaddr=10.0.0.1",
            "postgres://u@127.0.0.1/db?sslmode=disable&%68ost=evil.com",
            "postgres://u@127.0.0.1/db?HOST=evil.com",
            "postgres://u@127.0.0.1/db?service=production",
            "unix:///tmp/redis.sock",
        ] {
            assert!(check_one("DATABASE_URL", value).is_err(), "{value}");
        }
    }

    #[test]
    fn only_dependency_variables_are_checked() {
        for name in [
            "DATABASE_URL",
            "REDIS_URL",
            "EXTERNAL_BILLING_ENDPOINT",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        ] {
            assert!(check_one(name, "http://evil.com").is_err(), "{name}");
        }
        for name in ["HOMEPAGE", "EXTERNAL_BILLING_TRANSPORT", "MY_DATABASE_URL"] {
            assert!(check_one(name, "http://evil.com").is_ok(), "{name}");
        }
    }

    #[test]
    fn refusals_name_every_variable_without_values() {
        let error = check([
            ("REDIS_URL".into(), "redis://:hunter2@cache.corp".into()),
            ("DATABASE_URL".into(), "postgres://u:hunter2@db.corp".into()),
            ("EXTERNAL_A_ENDPOINT".into(), "http://127.0.0.1".into()),
        ])
        .unwrap_err()
        .to_string();
        assert!(error.contains("DATABASE_URL, REDIS_URL must"), "{error}");
        for secret in ["hunter2", "corp", "EXTERNAL_A"] {
            assert!(!error.contains(secret), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn values_that_are_not_utf8_are_refused() {
        use std::os::unix::ffi::OsStringExt;
        let value = OsString::from_vec(b"http://127.0.0.1/\xff".to_vec());
        assert!(check([("REDIS_URL".into(), value)]).is_err());
    }
}
