//! The HTTP application, called without a network.

use crate::support::{app, NoUpstream};
use axum::{
    body::{to_bytes, Body},
    http::{
        header::{ALLOW, CONTENT_TYPE},
        HeaderMap, Method, Request, StatusCode,
    },
};
use pod_core::{AppError, HealthCheck};
use serde_json::{json, Value};
use service::transport::App;
use std::{future::pending, io, sync::Arc, time::Duration};
use tokio::sync::Barrier;
use tower::ServiceExt;

async fn send(app: &App, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = app.http.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&body)));
    (parts.status, parts.headers, body)
}

fn request(method: Method, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("x-request-id", "r-1")
        .body(Body::empty())
        .unwrap()
}

fn post(content_type: &str, body: impl Into<Body>) -> Request<Body> {
    let mut request = request(Method::POST, "/v1/echo").map(|_| body.into());
    request
        .headers_mut()
        .insert(CONTENT_TYPE, content_type.parse().unwrap());
    request
}

#[tokio::test]
async fn echo_reports_this_services_view_of_the_metadata() {
    let mut request = post("application/json", r#"{"message":"hi"}"#);
    let headers = request.headers_mut();
    headers.insert("x-caller-service", "tester".parse().unwrap());
    headers.insert(
        "traceparent",
        "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01"
            .parse()
            .unwrap(),
    );
    let (status, headers, body) = send(&app(NoUpstream), request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-request-id"], "r-1");
    assert_eq!(
        body,
        json!({
            "message": "hi",
            "requestId": "r-1",
            "traceId": "0123456789abcdef0123456789abcdef",
            "callerService": "tester",
        })
    );
}

#[tokio::test]
async fn every_rejection_uses_the_error_envelope() {
    let app = app(NoUpstream);
    let json = |body: &str| post("application/json", body.to_owned());
    let get = |uri| request(Method::GET, uri);
    let bad = (StatusCode::BAD_REQUEST, "INVALID_ARGUMENT");
    let missing = (StatusCode::NOT_FOUND, "NOT_FOUND");
    let wrong_method = (StatusCode::METHOD_NOT_ALLOWED, "METHOD_NOT_ALLOWED");
    for (case, request, (expected_status, code)) in [
        ("empty message", json("{}"), bad),
        ("malformed JSON", json("{"), bad),
        ("wrong field type", json(r#"{"message":1}"#), bad),
        ("wrong content type", post("text/plain", "{}"), bad),
        ("body too large", json(&" ".repeat(3 << 20)), bad),
        ("bad query", get("/v1/echo/x?forwardUpstream=maybe"), bad),
        ("bad path", get("/v1/echo/%FF"), bad),
        ("unknown route", get("/v1/absent"), missing),
        ("root", get("/"), missing),
        ("wrong method", get("/v1/echo"), wrong_method),
        (
            "wrong method on a probe",
            request(Method::POST, "/healthz"),
            wrong_method,
        ),
    ] {
        let (status, headers, body) = send(&app, request).await;
        assert_eq!(status, expected_status, "{case}");
        assert_eq!(headers[CONTENT_TYPE], "application/json", "{case}");
        assert_eq!(headers["x-request-id"], "r-1", "{case}");
        let error = &body["error"];
        assert_eq!(error["code"], code, "{case}");
        assert_eq!(error["request_id"], "r-1", "{case}");
        assert!(!error["message"].as_str().unwrap().is_empty(), "{case}");
        assert!(error["details"].is_array(), "{case}");
    }
}

#[tokio::test]
async fn an_empty_message_names_the_field() {
    let (_, _, body) = send(&app(NoUpstream), post("application/json", "{}")).await;
    assert_eq!(
        body["error"]["details"],
        json!([{ "field": "message", "message": "must not be empty" }])
    );
}

#[tokio::test]
async fn a_wrong_method_lists_the_allowed_ones() {
    let app = app(NoUpstream);
    let (_, headers, _) = send(&app, request(Method::GET, "/v1/echo")).await;
    assert_eq!(headers[ALLOW], "POST");
    let (_, headers, _) = send(&app, request(Method::POST, "/readyz")).await;
    assert_eq!(headers[ALLOW], "GET,HEAD");
}

#[tokio::test]
async fn a_request_id_is_generated_for_unknown_routes() {
    let request = Request::get("/absent").body(Body::empty()).unwrap();
    let (_, headers, body) = send(&app(NoUpstream), request).await;
    assert!(!headers["x-request-id"].is_empty());
    assert_eq!(
        headers["x-request-id"],
        body["error"]["request_id"].as_str().unwrap()
    );
}

// ---- Probes ----

enum Behavior {
    Pass,
    Fail,
    Hang,
    /// Passes only once every party is checking at the same time.
    Meet(Arc<Barrier>),
}

struct Check(&'static str, Behavior);

#[async_trait::async_trait]
impl HealthCheck for Check {
    fn name(&self) -> &str {
        self.0
    }
    async fn check(&self) -> Result<(), AppError> {
        match &self.1 {
            Behavior::Pass => Ok(()),
            Behavior::Fail => Err(AppError::internal(io::Error::other("secret cause"))),
            Behavior::Hang => pending().await,
            Behavior::Meet(barrier) => {
                barrier.wait().await;
                Ok(())
            }
        }
    }
}

fn app_with_checks(checks: Vec<Check>) -> App {
    let checks = checks
        .into_iter()
        .map(|check| Arc::new(check) as Arc<dyn HealthCheck>)
        .collect();
    service::app_with("echo", Arc::new(NoUpstream), checks)
}

#[tokio::test]
async fn probes_succeed_when_every_check_passes() {
    let app = app_with_checks(vec![Check("database", Behavior::Pass)]);
    for (uri, expected) in [("/healthz", "ok"), ("/readyz", "ready")] {
        let (status, _, body) = send(&app, request(Method::GET, uri)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "status": expected }));
    }
}

// Time is paused, so the timeout of the hanging check elapses at once.
#[tokio::test(start_paused = true)]
async fn readiness_names_failed_checks_without_their_causes() {
    let app = app_with_checks(vec![
        Check("database", Behavior::Fail),
        Check("queue", Behavior::Pass),
        Check("cache", Behavior::Hang),
    ]);
    let (status, headers, body) = send(&app, request(Method::GET, "/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(headers["x-request-id"], "r-1");
    assert_eq!(
        body,
        json!({ "error": {
            "code": "NOT_READY",
            "message": "not ready",
            "request_id": "r-1",
            "details": [
                { "field": "database", "message": "check failed" },
                { "field": "cache", "message": "check failed" },
            ],
        }})
    );

    let (status, ..) = send(&app, request(Method::GET, "/healthz")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn readiness_checks_run_concurrently() {
    let barrier = Arc::new(Barrier::new(2));
    let app = app_with_checks(vec![
        Check("a", Behavior::Meet(barrier.clone())),
        Check("b", Behavior::Meet(barrier)),
    ]);
    let started = tokio::time::Instant::now();
    let (status, ..) = send(&app, request(Method::GET, "/readyz")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test]
async fn shutdown_ends_readiness_but_not_liveness() {
    let app = app(NoUpstream);
    app.shutdown.cancel();
    let (status, _, body) = send(&app, request(Method::GET, "/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["message"], "shutting down");
    let (status, ..) = send(&app, request(Method::GET, "/healthz")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn shutdown_during_readiness_check_returns_unavailable() {
    struct HeldCheck {
        entered: tokio::sync::Semaphore,
        release: tokio::sync::Semaphore,
    }
    #[async_trait::async_trait]
    impl HealthCheck for HeldCheck {
        fn name(&self) -> &str {
            "slow"
        }
        async fn check(&self) -> Result<(), AppError> {
            self.entered.add_permits(1);
            self.release.acquire().await.unwrap().forget();
            Ok(())
        }
    }
    let check = Arc::new(HeldCheck {
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
    });
    let app = service::app_with("echo", Arc::new(NoUpstream), vec![check.clone()]);
    let router = app.http.clone();
    let task = tokio::spawn(async move {
        router
            .oneshot(request(Method::GET, "/readyz"))
            .await
            .unwrap()
    });
    check.entered.acquire().await.unwrap().forget();
    app.shutdown.cancel();
    check.release.add_permits(1);
    assert_eq!(
        task.await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn contracts_cannot_bind_the_paths_of_the_probes() {
    let source = include_str!("../../src/transport/http.rs");
    let mut served: Vec<_> = source
        .split(".route(\"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect();
    served.sort();
    assert_eq!(source.matches(".route(").count(), served.len());
    assert_eq!(served, pod_cli::proto::PROBE_PATHS);

    let app = App::builder("echo").build();
    for path in pod_cli::proto::PROBE_PATHS {
        let (status, ..) = send(&app, request(Method::GET, path)).await;
        assert_eq!(status, 200, "{path}");
    }
}
