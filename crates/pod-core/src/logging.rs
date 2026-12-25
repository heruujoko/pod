use std::error::Error;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{
    filter::{filter_fn, EnvFilter, FilterExt, LevelFilter},
    util::SubscriberInitExt,
    Layer,
};

pub fn init() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = request_filter(&env_or_default("LOG_LEVEL", "info")?)?;
    let format = env_or_default("LOG_FORMAT", "json")?;
    match format.as_str() {
        "json" => tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().json().with_filter(filter))
            .try_init()?,
        "pretty" => tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .pretty()
                    .with_filter(filter),
            )
            .try_init()?,
        _ => return Err(format!("invalid LOG_FORMAT: {format}").into()),
    }
    install_panic_hook();
    Ok(())
}

/// Log panic locations without exposing panic payloads.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let (file, line) = info.location().map_or(("unknown", 0), |location| {
            (location.file(), location.line())
        });
        if !tracing::enabled!(tracing::Level::ERROR) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "panic at {file}:{line}");
        } else if tracing::Span::current().is_disabled() {
            tracing::error!(file, line, "panic");
        } else {
            tracing::error!(file, line, error = "panic", "request error");
        }
    }));
}

fn request_filter<S>(
    value: &str,
) -> Result<impl tracing_subscriber::layer::Filter<S> + Clone, String>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    Ok(parse_filter(value)?.or(filter_fn(|metadata| {
        metadata.is_span() && metadata.name() == "request" && metadata.target() == "pod_core::layer"
    })
    .with_max_level_hint(LevelFilter::INFO)))
}

pub fn log_error(error: &crate::AppError) {
    let mut chain = Vec::new();
    let mut cause = std::error::Error::source(error);
    while let Some(e) = cause {
        chain.push(e.to_string());
        cause = e.source();
    }
    // An unset upstream leaves out the field.
    tracing::error!(error = %error, upstream = error.upstream(), causes = ?chain, "request error");
}

/// Parse a comma-separated list of levels and `<module>=<level>` directives.
fn parse_filter(value: &str) -> Result<EnvFilter, String> {
    // `EnvFilter` ignores empty directives, and logs everything from a module without a level. It would
    // thus accept a misspelled level as the name of a module.
    let has_level = |directive: &str| {
        let level = directive.rsplit('=').next().unwrap_or_default();
        !level.is_empty() && level.parse::<LevelFilter>().is_ok()
    };
    value
        .split(',')
        .all(has_level)
        .then(|| EnvFilter::try_new(value).ok())
        .flatten()
        .ok_or_else(|| {
            format!(
                "invalid LOG_LEVEL: {value:?} (use, for example, `info` or `info,service=debug`)"
            )
        })
}

fn env_or_default(key: &str, default: &str) -> Result<String, std::env::VarError> {
    match std::env::var(key) {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(default.into()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn levels_and_directives_are_validated() {
        for valid in ["off", "info", "DEBUG", "info,service=debug", "a::b=off"] {
            assert!(parse_filter(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "",
            ",",
            "info,",
            "inof",
            "not-a-level",
            "service",
            "info,service",
            "service=",
            "service=dbug",
            "info, service=debug",
        ] {
            assert!(parse_filter(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_directive_applies_only_to_its_module() {
        let capture = Capture::default();
        let writer = capture.clone();
        let layer = tracing_subscriber::fmt::layer()
            .with_writer(move || writer.clone())
            .with_filter(parse_filter("info,service=debug").unwrap());
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            tracing::debug!(target: "service::service::greeting", "debug in the module");
            tracing::trace!(target: "service::service::greeting", "trace in the module");
            tracing::info!(target: "pod_core::layer", "info elsewhere");
            tracing::debug!(target: "pod_core::layer", "debug elsewhere");
        });
        let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        for (message, logged) in [
            ("debug in the module", true),
            ("trace in the module", false),
            ("info elsewhere", true),
            ("debug elsewhere", false),
        ] {
            assert_eq!(logs.contains(message), logged, "{message}: {logs}");
        }
    }

    #[test]
    fn request_span_is_retained_without_enabling_extra_events() {
        for (level, logged) in [
            ("error", true),
            ("warn", true),
            ("info", true),
            ("off", false),
            ("off,service=debug", true),
            ("error,service=debug", true),
        ] {
            let capture = Capture::default();
            let writer = capture.clone();
            let layer = tracing_subscriber::fmt::layer()
                .json()
                .with_writer(move || writer.clone())
                .with_filter(request_filter(level).unwrap());
            tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
                let span = tracing::info_span!(target: "pod_core::layer", "request", request_id = "request-1", trace_id = "trace-1", operation = "GET /test");
                let _entered = span.enter();
                tracing::error!(target: "service", "failed");
                tracing::info!(target: "pod_core::layer", "request completed");
            });
            let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert_eq!(logs.contains("failed"), logged, "{level}: {logs}");
            if logged {
                for value in ["request-1", "trace-1", "GET /test"] {
                    assert!(logs.contains(value), "{level}: {logs}");
                }
            }
            assert_eq!(
                logs.contains("request completed"),
                level == "info",
                "{level}: {logs}"
            );
        }
    }
}
