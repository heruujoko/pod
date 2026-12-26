use super::runtime::{command, fails_to_start, lines_of, Process};
use serde_json::{json, Value};

async fn start_mock() -> Process {
    // It needs no EXTERNAL_* settings.
    let mut command = command(&[("SERVICE_NAME", "mock")]);
    command.args(["--mode", "mock-upstream"]);
    Process::start(command).await
}

/// The number of completed requests with the ID `r-1` in the logs of this service.
fn completed(service: &str, logs: &str) -> usize {
    let lines = lines_of(service, logs).into_iter();
    let completed = lines.filter(|line| line["fields"]["message"] == "request completed");
    completed
        .filter(|line| line["span"]["request_id"] == "r-1")
        .count()
}

#[tokio::test]
async fn the_mock_upstream_stops_on_either_signal() {
    for signal in ["-TERM", "-INT"] {
        let mock = start_mock().await;
        let response = reqwest::get(mock.url("http_addr") + "/readyz").await;
        assert_eq!(response.unwrap().status(), 200);
        mock.signal(signal).await;
        let (status, logs) = mock.finish().await;
        assert!(status.success(), "{status}: {logs}");
    }
}

#[tokio::test]
async fn invalid_upstream_settings_are_reported_without_values() {
    let logs = fails_to_start(command(&[
        ("HTTP_ADDR", "nowhere"),
        ("EXTERNAL_UPSTREAM_TRANSPORT", "carrier-pigeon"),
        ("EXTERNAL_UPSTREAM_ENDPOINT", "ftp://user:hunter2@host"),
    ]))
    .await;
    for name in ["HTTP_ADDR", "UPSTREAM_TRANSPORT", "UPSTREAM_ENDPOINT"] {
        assert!(logs.contains(name), "missing {name} in: {logs}");
    }
    assert!(!logs.contains("hunter2"), "{logs}");
}

service_test! { both_modes_serve_and_stop_on_signals {
    let mock = start_mock().await;
    for (transport, address, signal) in [("http", "http_addr", "-TERM"), ("grpc", "grpc_addr", "-INT")] {
        let service = Process::start_service(&[
            ("SERVICE_NAME", "echo"),
            ("EXTERNAL_UPSTREAM_TRANSPORT", transport),
            ("EXTERNAL_UPSTREAM_ENDPOINT", &mock.url(address)),
        ])
        .await;
        let response = reqwest::Client::new()
            .post(service.url("http_addr") + "/v1/echo")
            .header("x-request-id", "r-1")
            .json(&json!({ "message": "hi", "forwardUpstream": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["requestId"], "r-1");
        assert_eq!(body["callerService"], "echo");

        service.signal(signal).await;
        let (status, logs) = service.finish().await;
        assert!(status.success(), "{status}: {logs}");
        assert_eq!(completed("echo", &logs), 1, "{logs}");
    }
    mock.signal("-TERM").await;
    let (status, logs) = mock.finish().await;
    assert!(status.success(), "{status}: {logs}");
    // The same request ID, under the name of the other service, from both transports.
    assert_eq!(completed("mock", &logs), 2, "{logs}");
}}
