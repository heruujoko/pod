//! The real process: configuration and signals.

const BINARY: &str = env!("CARGO_BIN_EXE_pod-service");

/// Define a test that starts the service, for which it needs the attached databases.
macro_rules! service_test {
    ($name:ident $body:block) => {
        // pod:attach:binary-test-needs
        #[tokio::test]
        async fn $name() $body
    };
}

/// The settings that the service needs in order to start.
fn service_env() -> Vec<(&'static str, String)> {
    vec![
        // pod:example:start
        // Nothing listens there. The service connects on the first call.
        ("EXTERNAL_UPSTREAM_TRANSPORT", "grpc".into()),
        ("EXTERNAL_UPSTREAM_ENDPOINT", "http://127.0.0.1:1".into()),
        // pod:example:end
        // pod:attach:binary-test-env
    ]
}

#[path = "collector/mod.rs"]
mod collector;
#[path = "binary/runtime.rs"]
mod runtime;

// pod:example:start
#[path = "binary/example.rs"]
mod example;
// pod:example:end
