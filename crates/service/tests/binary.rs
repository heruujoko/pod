//! The real process: configuration, both modes, and signals.

use std::time::Duration;

const BINARY: &str = env!("CARGO_BIN_EXE_pod-service");
const PATIENCE: Duration = Duration::from_secs(20);

// Centralizes the temporary startup requirements of the example binary.
fn startup() -> (
    &'static str,
    &'static str,
    [(&'static str, &'static str); 2],
) {
    (
        "mock-upstream",
        "service",
        [
            ("EXTERNAL_UPSTREAM_TRANSPORT", "carrier-pigeon"),
            ("EXTERNAL_UPSTREAM_ENDPOINT", "ftp://user:hunter2@host"),
        ],
    )
}
// These markers let attached databases add their setup to the example test.
macro_rules! attached_example_test {
    ($name:ident $body:block) => {
        // pod:attach:binary-test-needs
        #[tokio::test]
        async fn $name() $body
    };
}
macro_rules! example_service {
    ($transport:expr, $endpoint:expr) => {{
        let (_, mode, settings) = startup();
        Process::start(
            mode,
            &[
                ("SERVICE_NAME", "echo"),
                (settings[0].0, $transport),
                (settings[1].0, $endpoint),
                // pod:attach:binary-test-env
            ],
        )
        .await
    }};
}

#[path = "binary/example.rs"]
mod example;
#[path = "binary/runtime.rs"]
mod runtime;
