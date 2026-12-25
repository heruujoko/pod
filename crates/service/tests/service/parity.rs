//! HTTP and gRPC callers get equivalent answers, and gRPC tooling can discover the service.

use crate::fixture::{self, request, Running};
use pod_core::{AppError, ErrorEnvelope, ErrorKind};
use serde_json::{json, Value};
use tonic::Code;
use tonic_health::pb::{
    health_check_response::ServingStatus, health_client::HealthClient, HealthCheckRequest,
};

const HEADERS: [(&str, &str); 3] = [
    ("x-request-id", "r-1"),
    ("x-caller-service", "tester"),
    (
        "traceparent",
        "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
    ),
];

fn app() -> service::transport::App {
    fixture::app(|meta, probe| async move {
        if probe.message.is_empty() {
            return Err(AppError::invalid_argument("message must not be empty")
                .with_detail("message", "must not be empty"));
        }
        if probe.hold {
            let kind = match meta.baggage.get("kind").map(String::as_str) {
                Some("unavailable") => ErrorKind::UpstreamUnavailable,
                Some("timeout") => ErrorKind::Timeout,
                Some("not-found") => ErrorKind::NotFound,
                _ => ErrorKind::Internal,
            };
            return Err(AppError::new(kind, "safe message")
                .with_source(std::io::Error::other("secret cause")));
        }
        Ok(fixture::reply(meta, probe))
    })
}
fn grpc_request(
    message: &str,
    hold: bool,
    headers: &[(&'static str, &str)],
) -> tonic::Request<fixture::Probe> {
    let mut req = request(message, headers);
    req.get_mut().hold = hold;
    req
}

async fn http(
    server: &Running,
    message: &str,
    hold: bool,
    headers: &[(&str, &str)],
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(format!("{}/probe", server.http))
        .json(&json!({ "message": message, "hold": hold }));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn successes_are_equivalent() {
    let server = Running::start(app()).await;
    let response = http(&server, "hi é", false, &HEADERS).await;
    assert_eq!(response.headers()["x-request-id"], "r-1");
    let over_http: Value = response.json().await.unwrap();

    let response = server
        .client()
        .call(grpc_request("hi é", false, &HEADERS))
        .await
        .unwrap();
    assert_eq!(response.metadata().get("x-request-id").unwrap(), "r-1");
    let over_grpc = serde_json::to_value(response.into_inner()).unwrap();

    assert_eq!(over_http, over_grpc);
    assert_eq!(over_http["message"], "hi é");
    assert_eq!(over_http["callerService"], "tester");
}

#[tokio::test]
async fn errors_are_equivalent() {
    let server = Running::start(app()).await;
    let mut client = server.client();
    for (message, kind, http_status, name, code) in [
        ("", "", 400, "INVALID_ARGUMENT", Code::InvalidArgument),
        (
            "x",
            "unavailable",
            502,
            "UPSTREAM_UNAVAILABLE",
            Code::Unavailable,
        ),
        ("x", "timeout", 504, "TIMEOUT", Code::DeadlineExceeded),
        ("x", "not-found", 404, "NOT_FOUND", Code::NotFound),
        ("x", "internal", 500, "INTERNAL", Code::Internal),
    ] {
        let headers = [("x-request-id", "r-2"), ("x-baggage-kind", kind)];
        let response = http(&server, message, true, &headers).await;
        assert_eq!(response.status(), http_status);
        assert_eq!(response.headers()["x-request-id"], "r-2");
        let body = response.text().await.unwrap();
        assert!(!body.contains("secret"), "{body}");
        let envelope: ErrorEnvelope = serde_json::from_str(&body).unwrap();
        assert_eq!(envelope.error.code, name);

        let status = client
            .call(grpc_request(message, true, &headers))
            .await
            .unwrap_err();
        assert_eq!(status.code(), code);
        assert_eq!(status.message(), envelope.error.message);
        assert_eq!(status.metadata().get("x-request-id").unwrap(), "r-2");
    }
}

#[tokio::test]
async fn grpc_health_covers_the_server_and_each_service() {
    let server = Running::start(app()).await;
    let mut client = HealthClient::new(server.channel());
    for service in ["", fixture::SERVICE] {
        let request = HealthCheckRequest {
            service: service.into(),
        };
        let response = client.check(request).await.unwrap().into_inner();
        assert_eq!(response.status(), ServingStatus::Serving, "{service}");
    }
}
