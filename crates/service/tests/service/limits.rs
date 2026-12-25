use crate::support::{app, grpc_request, Running};
use pod_core::{RequestMeta, Result};
use service::domain::echo::{ObservedMeta, Upstream};
use std::time::Duration;
use tokio_stream::StreamExt;
use tonic::Code;
use tonic_health::pb::{health_client::HealthClient, HealthCheckRequest};

struct Slow;
#[async_trait::async_trait]
impl Upstream for Slow {
    async fn inspect(&self, _: &RequestMeta) -> Result<ObservedMeta> {
        std::future::pending().await
    }
}
struct Panics;
#[async_trait::async_trait]
impl Upstream for Panics {
    async fn inspect(&self, _: &RequestMeta) -> Result<ObservedMeta> {
        panic!("SENTINEL-private-panic")
    }
}

#[tokio::test]
async fn timeouts_apply_to_both_transports_and_streams_survive() {
    let mut application = app(Slow);
    application.set_request_timeout(Duration::from_millis(200));
    let server = Running::start(application).await;
    let response = reqwest::Client::new()
        .post(format!("{}/v1/echo", server.http))
        .header("x-request-id", "http-timeout")
        .json(&serde_json::json!({"message":"x", "forwardUpstream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 504);
    assert_eq!(response.headers()["x-request-id"], "http-timeout");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "TIMEOUT");
    assert_eq!(body["error"]["message"], "request timed out");
    assert_eq!(body["error"]["request_id"], "http-timeout");
    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    for (timeout, limit) in [
        ("10m", Duration::from_secs(30)),
        ("30S", Duration::from_millis(200)),
    ] {
        let mut application = app(Slow);
        application.set_request_timeout(limit);
        let grpc_server = Running::start(application).await;
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            client
                .post(format!(
                    "{}/pod.api.echo.v1.EchoService/Echo",
                    grpc_server.grpc
                ))
                .header("content-type", "application/grpc")
                .header("te", "trailers")
                .header("grpc-timeout", timeout)
                .header("x-request-id", "grpc-timeout-test")
                .body(vec![0, 0, 0, 0, 5, 10, 1, b'x', 16, 1])
                .send(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.headers()["grpc-status"], "4");
        assert_eq!(response.headers()["x-request-id"], "grpc-timeout-test");
    }
    let mut client = HealthClient::new(server.channel());
    let mut stream = client
        .watch(HealthCheckRequest { service: "".into() })
        .await
        .unwrap()
        .into_inner();
    assert!(stream.next().await.unwrap().is_ok());
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), stream.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn panic_returns_internal_and_server_keeps_working() {
    let server = Running::start(app(Panics)).await;
    let response = reqwest::Client::new()
        .post(format!("{}/v1/echo", server.http))
        .header("x-request-id", "http-panic")
        .json(&serde_json::json!({"message":"x", "forwardUpstream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 500);
    assert_eq!(response.headers()["x-request-id"], "http-panic");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "INTERNAL");
    assert_eq!(body["error"]["message"], "internal server error");
    assert_eq!(body["error"]["request_id"], "http-panic");
    let status = server
        .echo_client()
        .echo(grpc_request("x", true, &[("x-request-id", "grpc-panic")]))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Internal);
    assert_eq!(status.message(), "internal server error");
    assert_eq!(status.metadata().get("x-request-id").unwrap(), "grpc-panic");
    assert!(server
        .echo_client()
        .echo(grpc_request("x", false, &[]))
        .await
        .is_ok());
}

#[tokio::test]
async fn timeout_includes_reading_http_body() {
    use tower::ServiceExt;
    let mut application = app(Slow);
    application.set_request_timeout(Duration::from_millis(20));
    let body = axum::body::Body::from_stream(futures_util::stream::pending::<
        std::result::Result<axum::body::Bytes, std::io::Error>,
    >());
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/echo")
        .header("content-type", "application/json")
        .header("x-request-id", "body-timeout")
        .body(body)
        .unwrap();
    let response = application.http.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 504);
    assert_eq!(response.headers()["x-request-id"], "body-timeout");
}
