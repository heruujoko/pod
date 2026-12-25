use super::{collector::Collector, service_env, BINARY};
use serde_json::Value;
use std::{
    process::{ExitStatus, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(20);

/// The binary with only the given settings, and free ports.
pub fn command(env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .env("HTTP_ADDR", "127.0.0.1:0")
        .env("GRPC_ADDR", "127.0.0.1:0")
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// The binary with valid settings, apart from the given ones.
fn service(env: &[(&str, &str)]) -> Command {
    let mut command = command(&[]);
    command.envs(service_env()).envs(env.iter().copied());
    command
}

pub async fn fails_to_start(mut command: Command) -> String {
    let output = timeout(PATIENCE, command.output()).await.unwrap().unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

pub struct Process {
    child: Child,
    logs: Lines<BufReader<ChildStdout>>,
    /// The fields of the log line that reports the addresses.
    listening: Value,
}

impl Process {
    pub async fn start_service(env: &[(&str, &str)]) -> Self {
        Self::start(service(env)).await
    }

    /// Start the binary and wait until it logs the addresses it listens on.
    pub async fn start(mut command: Command) -> Self {
        let mut child = command.spawn().unwrap();
        let logs = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut process = Self {
            child,
            logs,
            listening: Value::Null,
        };
        process.listening = process.wait_for_log("listening").await;
        process
    }

    /// The URL of the address that was logged as `field`.
    pub fn url(&self, field: &str) -> String {
        format!("http://{}", self.listening[field].as_str().unwrap())
    }

    /// Return the fields of the next log line with this message.
    async fn wait_for_log(&mut self, message: &str) -> Value {
        loop {
            let line = timeout(PATIENCE, self.logs.next_line()).await.unwrap();
            let line = line.unwrap().expect("exited early");
            let mut line: Value = serde_json::from_str(&line).unwrap();
            if line["fields"]["message"] == message {
                return line["fields"].take();
            }
        }
    }

    pub async fn signal(&self, signal: &str) {
        let pid = self.child.id().unwrap().to_string();
        let sent = Command::new("kill").args([signal, &pid]).status().await;
        assert!(sent.unwrap().success());
    }

    /// Wait for the process to end, and return its exit status and remaining logs.
    pub async fn finish(mut self) -> (ExitStatus, String) {
        let status = timeout(PATIENCE, self.child.wait()).await.unwrap().unwrap();
        let mut logs = String::new();
        let mut rest = self.logs.into_inner();
        rest.read_to_string(&mut logs).await.unwrap();
        (status, logs)
    }
}

service_test! { the_first_signal_waits_for_the_delay_before_stopping {
    for signal in ["-TERM", "-INT"] {
        let process = Process::start_service(&[("SHUTDOWN_DELAY_MS", "1000")]).await;
        let started = Instant::now();
        process.signal(signal).await;
        let (status, logs) = process.finish().await;
        assert!(status.success(), "{status}: {logs}");
        assert!(started.elapsed() >= Duration::from_secs(1));
    }
}}

service_test! { a_second_signal_skips_the_delay_and_zero_disables_it {
    for delay in ["30000", "0"] {
        let mut process = Process::start_service(&[("SHUTDOWN_DELAY_MS", delay)]).await;
        process.signal("-TERM").await;
        let fields = process.wait_for_log("shutdown delay started").await;
        assert_eq!(fields["delay_ms"], delay.parse::<u64>().unwrap());
        if delay != "0" {
            // Separate clients open new connections while the delay is running.
            for (path, expected) in [("/readyz", 503), ("/healthz", 200)] {
                let response = reqwest::get(process.url("http_addr") + path);
                let response = timeout(PATIENCE, response).await.unwrap().unwrap();
                assert_eq!(response.status(), expected, "{path}");
            }
            process.signal("-INT").await;
        }
        let (status, logs) = process.finish().await;
        assert!(status.success(), "{status}: {logs}");
        assert!(logs.contains("draining started"), "{logs}");
    }
}}

service_test! { an_address_in_use_stops_the_process {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let logs = fails_to_start(service(&[("GRPC_ADDR", &address)])).await;
    assert!(logs.contains("GRPC_ADDR"), "{logs}");
    assert!(!logs.contains("listening"), "{logs}");
}}

#[tokio::test]
async fn invalid_configuration_is_reported_without_values() {
    let env = [("HTTP_ADDR", "hunter2"), ("GRPC_ADDR", "hunter2")];
    let logs = fails_to_start(command(&env)).await;
    for (name, _) in env {
        assert!(logs.contains(name), "missing {name} in: {logs}");
    }
    assert!(!logs.contains("hunter2"), "{logs}");
}

#[tokio::test]
async fn an_invalid_telemetry_endpoint_is_reported_without_its_value() {
    let env = [("OTEL_EXPORTER_OTLP_ENDPOINT", "ftp://user:hunter2@host")];
    let logs = fails_to_start(command(&env)).await;
    assert!(
        logs.contains("OTEL_EXPORTER_OTLP_ENDPOINT must be"),
        "{logs}"
    );
    assert!(!logs.contains("hunter2"), "{logs}");
}

service_test! { telemetry_is_flushed_before_the_process_ends {
    let collector = Collector::start().await;
    let process = Process::start_service(&[
        ("SERVICE_NAME", "named"),
        ("SHUTDOWN_DELAY_MS", "0"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.endpoint),
        ("OTEL_SERVICE_NAME", "other"),
    ])
    .await;
    reqwest::get(process.url("http_addr") + "/missing").await.unwrap();
    process.signal("-TERM").await;
    let (status, logs) = process.finish().await;
    assert!(status.success(), "{status}: {logs}");
    assert_eq!(collector.spans().len(), 1);
    assert_eq!(collector.points().len(), 1);
    assert_eq!(collector.service_names(), ["named", "named"]);
}}

service_test! { nothing_is_exported_without_the_setting {
    let collector = Collector::start().await;
    let process = Process::start_service(&[
        ("SHUTDOWN_DELAY_MS", "0"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", ""),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", &collector.endpoint),
        ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", &collector.endpoint),
    ])
    .await;
    reqwest::get(process.url("http_addr") + "/missing").await.unwrap();
    process.signal("-TERM").await;
    let (status, logs) = process.finish().await;
    assert!(status.success(), "{status}: {logs}");
    assert!(collector.spans().is_empty() && collector.points().is_empty());
}}

service_test! { a_collector_that_does_not_answer_delays_neither_start_nor_stop {
    // It accepts connections, but never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for port in [silent.local_addr().unwrap().port(), 1] {
        let endpoint = format!("http://user:hunter2@127.0.0.1:{port}");
        let started = Instant::now();
        let process = Process::start_service(&[
            ("SHUTDOWN_DELAY_MS", "0"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint),
        ])
        .await;
        // Both limits leave time for a slow machine. Connecting could take 10 seconds.
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        let response = reqwest::get(process.url("http_addr") + "/missing").await;
        assert_eq!(response.unwrap().status(), 404);
        let started = Instant::now();
        process.signal("-TERM").await;
        let (status, logs) = process.finish().await;
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert!(status.success(), "{status}: {logs}");
        assert!(logs.contains("telemetry"), "{logs}");
        assert!(!logs.contains("hunter2") && !logs.contains(&endpoint), "{logs}");
    }
}}
