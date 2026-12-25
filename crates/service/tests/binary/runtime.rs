//! The real process: configuration, both modes, and signals.

use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

use super::{startup, BINARY};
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
            child,
            logs,
        }
    }

    async fn signal(&self, signal: &str) {
        let pid = self.child.id().unwrap().to_string();
        let sent = Command::new("kill").args([signal, &pid]).status().await;
        assert!(sent.unwrap().success());
    }

    async fn wait_for_log(&mut self, message: &str) -> Value {
        timeout(PATIENCE, async {
            loop {
                let line = self.logs.next_line().await.unwrap().expect("exited early");
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["fields"]["message"] == message {
                    break value;
                }
            }
        })
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn the_first_signal_waits_for_the_delay_before_stopping() {
    let mut process = Process::start(startup().0, &[("SHUTDOWN_DELAY_MS", "1000")]).await;
    let started = std::time::Instant::now();
    process.signal("-TERM").await;
    let status = timeout(PATIENCE, process.child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    assert!(started.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn a_second_signal_skips_the_delay_and_zero_disables_it() {
    for delay in ["30000", "0"] {
        let mut process = Process::start(startup().0, &[("SHUTDOWN_DELAY_MS", delay)]).await;
        process.signal("-TERM").await;
        let value = process.wait_for_log("shutdown delay started").await;
        assert_eq!(value["fields"]["delay_ms"], delay.parse::<u64>().unwrap());
        if delay != "0" {
            let ready = timeout(PATIENCE, reqwest::get(format!("{}/readyz", process.http)))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ready.status(), 503);
            // A separate client opens a new connection while the delay is running.
            let health = timeout(PATIENCE, reqwest::get(format!("{}/healthz", process.http)))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(health.status(), 200);
            process.signal("-INT").await;
        }
        let status = timeout(PATIENCE, process.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        let mut logs = String::new();
        process
            .logs
            .into_inner()
            .read_to_string(&mut logs)
            .await
            .unwrap();
        assert!(logs.contains("draining started"), "{logs}");
    }
}

async fn fails_to_start(mode: &str, env: &[(&str, &str)]) -> String {
    let output = command(mode, env).output();
    let output = timeout(PATIENCE, output).await.unwrap().unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn invalid_configuration_is_reported_without_values() {
    let (_, mode, external) = startup();
    let logs = fails_to_start(mode, &[("HTTP_ADDR", "nowhere"), external[0], external[1]]).await;
    for name in ["HTTP_ADDR", external[0].0, external[1].0] {
        assert!(logs.contains(name), "missing {name} in: {logs}");
    }
    assert!(!logs.contains("hunter2"), "{logs}");
}

#[tokio::test]
async fn an_address_in_use_stops_the_process() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let logs = fails_to_start(startup().0, &[("GRPC_ADDR", &address)]).await;
    assert!(logs.contains("GRPC_ADDR"), "{logs}");
    assert!(!logs.contains("listening"), "{logs}");
}
