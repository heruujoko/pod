//! HTTP and gRPC callers get equivalent answers, and gRPC tooling can discover the service.

use crate::support::{app, grpc_request, within, NoUpstream, Running};
use pod_core::{AppError, ErrorEnvelope, ErrorKind, RequestMeta, Result};
use serde_json::{json, Value};
use service::domain::echo::{ObservedMeta, Upstream};
use tokio_stream::StreamExt;
use tonic::Code;
use tonic_health::pb::{
    health_check_response::ServingStatus, health_client::HealthClient, HealthCheckRequest,
};
use tonic_reflection::pb::v1::{
    server_reflection_client::ServerReflectionClient, server_reflection_request::MessageRequest,
    server_reflection_response::MessageResponse, ServerReflectionRequest,
};

const HEADERS: [(&str, &str); 3] = [
    ("x-request-id", "r-1"),
    ("x-caller-service", "tester"),
    (
        "traceparent",
        "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
    ),
];

/// Fails with the kind the test asks for through baggage.
struct FailingUpstream;

#[async_trait::async_trait]
impl Upstream for FailingUpstream {
    async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta> {
        let kind = match meta.baggage["kind"].as_str() {
            "unavailable" => ErrorKind::UpstreamUnavailable,
            "timeout" => ErrorKind::Timeout,
            "not-found" => ErrorKind::NotFound,
            _ => ErrorKind::Internal,
        };
        Err(AppError::new(kind, "safe message").with_source(std::io::Error::other("secret cause")))
    }
}

async fn http(
    server: &Running,
    message: &str,
    forward_upstream: bool,
    headers: &[(&str, &str)],
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(format!("{}/v1/echo", server.http))
        .json(&json!({ "message": message, "forwardUpstream": forward_upstream }));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn successes_are_equivalent() {
    let server = Running::start(app(NoUpstream)).await;
    let response = http(&server, "hi é", false, &HEADERS).await;
    assert_eq!(response.headers()["x-request-id"], "r-1");
    let over_http: Value = response.json().await.unwrap();

    let response = server
        .echo_client()
        .echo(grpc_request("hi é", false, &HEADERS))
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
    let server = Running::start(app(FailingUpstream)).await;
    let mut client = server.echo_client();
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
            .echo(grpc_request(message, true, &headers))
            .await
            .unwrap_err();
        assert_eq!(status.code(), code);
        assert_eq!(status.message(), envelope.error.message);
        assert_eq!(status.metadata().get("x-request-id").unwrap(), "r-2");
    }
}

#[tokio::test]
async fn grpc_health_covers_the_server_and_each_service() {
    let server = Running::start(app(NoUpstream)).await;
    let mut client = HealthClient::new(server.channel());
    for service in ["", "pod.api.echo.v1.EchoService"] {
        let request = HealthCheckRequest {
            service: service.into(),
        };
        let response = client.check(request).await.unwrap().into_inner();
        assert_eq!(response.status(), ServingStatus::Serving, "{service}");
    }
}

#[tokio::test]
async fn reflection_describes_the_served_contracts() {
    let server = Running::start(app(NoUpstream)).await;
    let ask = |request| {
        let mut client = ServerReflectionClient::new(server.channel());
        async move {
            let request = ServerReflectionRequest {
                host: String::new(),
                message_request: Some(request),
            };
            let mut answers = client
                .server_reflection_info(tokio_stream::once(request))
                .await
                .unwrap()
                .into_inner();
            let answer = within("a reflection answer", answers.next()).await;
            answer.unwrap().unwrap().message_response.unwrap()
        }
    };

    let MessageResponse::ListServicesResponse(list) =
        ask(MessageRequest::ListServices(String::new())).await
    else {
        panic!("expected a list of services");
    };
    let mut services: Vec<_> = list.service.into_iter().map(|s| s.name).collect();
    services.sort();
    // The upstream's contract is known to the service, but it is not served here.
    assert_eq!(
        services,
        [
            "grpc.health.v1.Health",
            "grpc.reflection.v1.ServerReflection",
            "pod.api.echo.v1.EchoService",
        ]
    );
    for request in services
        .into_iter()
        .map(MessageRequest::FileContainingSymbol)
        .chain([MessageRequest::FileByFilename(
            "google/api/annotations.proto".into(),
        )])
    {
        let answer = ask(request).await;
        assert!(matches!(answer, MessageResponse::FileDescriptorResponse(_)));
    }
}
