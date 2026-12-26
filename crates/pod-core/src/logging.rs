use crate::error::status_text;
use std::{error::Error, fmt};
use tracing::{Event, Subscriber};
use tracing_subscriber::prelude::*;
use tracing_subscriber::{
    filter::{filter_fn, EnvFilter, FilterExt, LevelFilter},
    fmt::{
        format::{Format, Json, Pretty, Writer},
        FmtContext, FormatEvent, FormatFields,
    },
    registry::LookupSpan,
    util::SubscriberInitExt,
    Layer,
};

/// The crates that a plain `debug` or `trace` applies to. Libraries log what peers send at these levels.
const OWN_CRATES: [&str; 2] = ["service", "pod_core"];

/// Start logging. Every line names `service`.
pub fn init(service: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = request_filter(&env_or_default("LOG_LEVEL", "info")?)?;
    let format = env_or_default("LOG_FORMAT", "json")?;
    let service = service.to_owned();
    match format.as_str() {
        "json" => tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .map_event_format(|format| Named { service, format })
                    .with_filter(filter),
            )
            .try_init()?,
        "pretty" => tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .pretty()
                    .map_event_format(|format| Named { service, format })
                    .with_filter(filter),
            )
            .try_init()?,
        _ => return Err(format!("invalid LOG_FORMAT: {format}").into()),
    }
    install_panic_hook();
    Ok(())
}

/// Adds the name of the service to each event, also outside of spans and on every thread.
struct Named<F> {
    service: String,
    format: F,
}

impl<S, N> FormatEvent<S, N> for Named<Format<Json>>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut line = String::new();
        self.format
            .format_event(ctx, Writer::new(&mut line), event)?;
        let fields = line.strip_prefix('{').ok_or(fmt::Error)?;
        let service = serde_json::to_string(&self.service).map_err(|_| fmt::Error)?;
        write!(writer, "{{\"service\":{service},{fields}")
    }
}

impl<S, N> FormatEvent<S, N> for Named<Format<Pretty>>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        writer.write_str(&self.service)?;
        self.format.format_event(ctx, writer, event)
    }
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
    let chain = error_chain(error.source());
    // An unset upstream leaves out the field.
    tracing::error!(error = %error, upstream = error.upstream(), causes = ?chain, "request error");
}

/// The texts of an error and its causes, without what a peer sent: a gRPC status shows only its code, and an
/// HTTP/2 error only its reason, because its text includes that of the peer when it closed the connection.
pub fn error_chain(error: Option<&(dyn Error + 'static)>) -> Vec<String> {
    std::iter::successors(error, |&error| error.source())
        .map(|error| {
            if let Some(status) = error.downcast_ref::<tonic::Status>() {
                return status_text(status);
            }
            let http2 = error.downcast_ref::<h2::Error>();
            match http2.and_then(h2::Error::reason) {
                Some(reason) => format!("HTTP/2 error: {reason:?}"),
                None => error.to_string(),
            }
        })
        .collect()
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
        .then(|| EnvFilter::try_new(limit_libraries(value)).ok())
        .flatten()
        .ok_or_else(|| {
            format!(
                "invalid LOG_LEVEL: {value:?} (use, for example, `info` or `info,service=debug`)"
            )
        })
}

/// Limit a plain `debug` or `trace` in a valid list to our own crates.
fn limit_libraries(value: &str) -> String {
    let level = |directive: &str| directive.parse::<LevelFilter>().ok();
    let (plain, named): (Vec<_>, Vec<_>) = value.split(',').partition(|d| level(d).is_some());
    // As in `EnvFilter`, the last one counts.
    let level = plain.last().and_then(|d| level(d));
    let Some(level) = level.filter(|level| *level > LevelFilter::INFO) else {
        return value.into();
    };
    let own = OWN_CRATES.map(|name| format!("{name}={level}"));
    // Later directives replace earlier ones for the same module.
    let mut directives = vec!["info"];
    directives.extend(own.iter().map(String::as_str));
    directives.extend(named);
    directives.join(",")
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
    fn plain_debug_and_trace_do_not_apply_to_libraries() {
        for (value, expected) in [
            ("off", ""),
            ("error", ""),
            ("info", "library info"),
            ("DEBUG", "service debug, pod_core debug, library info"),
            (
                "trace",
                "service trace, service debug, pod_core debug, library info",
            ),
            // The last plain level counts, and a named module keeps its level.
            ("trace,info", "library info"),
            ("service=info,debug", "pod_core debug, library info"),
            ("service=debug", "service debug"),
            ("info,h2=debug", "library info, h2 debug"),
            (
                "h2=debug,debug",
                "service debug, pod_core debug, library info, h2 debug",
            ),
        ] {
            let capture = Capture::default();
            let writer = capture.clone();
            let layer = tracing_subscriber::fmt::layer()
                .without_time()
                .with_level(false)
                .with_target(false)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .with_filter(parse_filter(value).unwrap());
            tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
                tracing::trace!(target: "service::service", "service trace");
                tracing::debug!(target: "service::service", "service debug");
                tracing::debug!(target: "pod_core::layer", "pod_core debug");
                tracing::info!(target: "library", "library info");
                tracing::debug!(target: "library", "library debug");
                tracing::debug!(target: "h2::codec", "h2 debug");
            });
            let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert_eq!(logs.trim_end().replace('\n', ", "), expected, "{value}");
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
