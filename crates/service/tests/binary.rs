//! The real process: configuration, both modes, and signals.

use serde_json::{json, Value};
use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const BINARY: &str = env!("CARGO_BIN_EXE_pod-service");
const PATIENCE: Duration = Duration::from_secs(20);

fn command(mode: &str, env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(BINARY);
    command
        .args(["--mode", mode])
        .env_clear()
        .env("HTTP_ADDR", "127.0.0.1:0")
        .env("GRPC_ADDR", "127.0.0.1:0")
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    command
}

struct Process {
    child: Child,
    logs: Lines<BufReader<ChildStdout>>,
    http: String,
    grpc: String,
}

impl Process {
    /// Start the binary and wait until it logs the addresses it listens on.
    async fn start(mode: &str, env: &[(&str, &str)]) -> Self {
        let mut child = command(mode, env).spawn().unwrap();
        let mut logs = BufReader::new(child.stdout.take().unwrap()).lines();
        let fields = loop {
            let line = timeout(PATIENCE, logs.next_line()).await.unwrap().unwrap();
            let line: Value = serde_json::from_str(&line.expect("exited early")).unwrap();
            if line["fields"]["message"] == "listening" {
                break line["fields"].clone();
            }
        };
        let endpoint = |name: &str| format!("http://{}", fields[name].as_str().unwrap());
        Self {
            http: endpoint("http_addr"),
            grpc: endpoint("grpc_addr"),
            child,
            logs,
        }
    }

    /// Signal the process, and return its exit status and remaining logs.
    async fn stop(mut self, signal: &str) -> (ExitStatus, String) {
        let pid = self.child.id().unwrap().to_string();
        let sent = Command::new("kill").args([signal, &pid]).status().await;
        assert!(sent.unwrap().success());
        let status = timeout(PATIENCE, self.child.wait()).await.unwrap().unwrap();
        let mut logs = String::new();
        let mut rest = self.logs.into_inner();
        rest.read_to_string(&mut logs).await.unwrap();
        (status, logs)
    }
}

#[tokio::test]
async fn the_mock_upstream_stops_on_either_signal() {
    for signal in ["-TERM", "-INT"] {
        let mock = Process::start("mock-upstream", &[]).await;
        let response = reqwest::get(format!("{}/readyz", mock.http)).await;
        assert_eq!(response.unwrap().status(), 200);
        let (status, logs) = mock.stop(signal).await;
        assert!(status.success(), "{status}: {logs}");
    }
}

// pod:attach:binary-test-needs
#[tokio::test]
async fn both_modes_serve_and_stop_on_signals() {
    // The mock needs no EXTERNAL_* settings.
    let mock = Process::start("mock-upstream", &[("SERVICE_NAME", "mock")]).await;
    for (transport, endpoint, signal) in
        [("http", &mock.http, "-TERM"), ("grpc", &mock.grpc, "-INT")]
    {
        let service = Process::start(
            "service",
            &[
                ("SERVICE_NAME", "echo"),
                ("EXTERNAL_UPSTREAM_TRANSPORT", transport),
                ("EXTERNAL_UPSTREAM_ENDPOINT", endpoint),
                // pod:attach:binary-test-env
            ],
        )
        .await;
        let response = reqwest::Client::new()
            .post(format!("{}/v1/echo", service.http))
            .header("x-request-id", "r-1")
            .json(&json!({ "message": "hi", "forwardUpstream": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["requestId"], "r-1");
        assert_eq!(body["callerService"], "echo");

        let (status, logs) = service.stop(signal).await;
        assert!(status.success(), "{status}: {logs}");
        assert!(logs.contains(r#""request_id":"r-1""#), "{logs}");
    }
    let (status, logs) = mock.stop("-TERM").await;
    assert!(status.success(), "{status}: {logs}");
    assert!(logs.contains(r#""request_id":"r-1""#), "{logs}");
}

async fn fails_to_start(mode: &str, env: &[(&str, &str)]) -> String {
    let output = command(mode, env).output();
    let output = timeout(PATIENCE, output).await.unwrap().unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn invalid_configuration_is_reported_without_values() {
    let logs = fails_to_start(
        "service",
        &[
            ("HTTP_ADDR", "nowhere"),
            ("EXTERNAL_UPSTREAM_TRANSPORT", "carrier-pigeon"),
            ("EXTERNAL_UPSTREAM_ENDPOINT", "ftp://user:hunter2@host"),
        ],
    )
    .await;
    for name in [
        "HTTP_ADDR",
        "EXTERNAL_UPSTREAM_TRANSPORT",
        "EXTERNAL_UPSTREAM_ENDPOINT",
    ] {
        assert!(logs.contains(name), "missing {name} in: {logs}");
    }
    assert!(!logs.contains("hunter2"), "{logs}");
}

#[tokio::test]
async fn an_address_in_use_stops_the_process() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    // The mock, because the service would first connect to an attached database.
    let logs = fails_to_start("mock-upstream", &[("GRPC_ADDR", &address)]).await;
    assert!(logs.contains("GRPC_ADDR"), "{logs}");
    assert!(!logs.contains("listening"), "{logs}");
}
