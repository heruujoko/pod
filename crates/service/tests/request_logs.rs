//! Generated handlers must log the route template and error causes, but no request values.

use pod_core::{
    logging::log_error, AppError, HealthCheck, RequestLayer, RequestMeta, Result, TransportKind,
};
use service::{
    config::ExternalConfig,
    domain::echo::{ObservedMeta, Upstream},
    externals::upstream::UpstreamAdapter,
    generated::api::echo::*,
};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_stream::wrappers::TcpListenerStream;
use tower::ServiceExt;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Failing;

#[tokio::test(flavor = "current_thread")]
async fn invalid_input_never_reaches_logs() {
    let capture = Capture::default();
    let writer = capture.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish(),
    );
    let app = EchoServiceHttpRouter::router(Arc::new(Failing))
        .layer(RequestLayer::new(TransportKind::Http, "echo"));
    for (method, uri, body) in [
        (
            "POST",
            "/v1/echo",
            r#"{"message":"hi","forwardUpstream":"SENTINEL-body"}"#,
        ),
        ("POST", "/v1/echo", r#"{"message":"SENTINEL-malformed",!}"#),
        ("GET", "/v1/echo/hi?forwardUpstream=SENTINEL-query", ""),
    ] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 400);
    }
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("SENTINEL"), "{logs}");
    for expected in ["data", "syntax", "line", "column"] {
        assert!(logs.contains(expected), "{logs}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reader_errors_hide_values_in_debug_and_logs() {
    use axum::{
        routing::{get, post},
        Router,
    };
    use pod_core::server::HttpRequest;
    use serde::Deserialize;
    #[derive(Deserialize)]
    struct Input {
        number: u32,
    }
    async fn body(request: axum::extract::Request) -> axum::response::Response {
        let mut request = HttpRequest::new(request);
        let error = request.json::<Input>().await.err().unwrap();
        assert!(!format!("{error:?}").contains("SENTINEL"));
        request.respond::<()>(Err(error))
    }
    async fn query(request: axum::extract::Request) -> axum::response::Response {
        let mut request = HttpRequest::new(request);
        let error = request.query::<Input>(&["number"]).err().unwrap();
        assert!(!format!("{error:?}").contains("SENTINEL"));
        request.respond::<()>(Err(error))
    }
    async fn path(request: axum::extract::Request) -> axum::response::Response {
        let mut request = HttpRequest::new(request);
        let error = request.path::<u32>(0, "number").await.unwrap_err();
        assert!(!format!("{error:?}").contains("SENTINEL"));
        request.respond::<()>(Err(error))
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish(),
    );
    let app = Router::new()
        .route("/body", post(body))
        .route("/query", get(query))
        .route("/path/{number}", get(path));
    for (method, uri, body) in [
        ("POST", "/body", r#"{"number":"SENTINEL-body"}"#),
        ("POST", "/body", r#"{"number":"SENTINEL-malformed",!}"#),
        ("GET", "/query?number=SENTINEL-query", ""),
        ("GET", "/path/SENTINEL-path", ""),
    ] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 400);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if !uri.eq("/body") || body.contains("SENTINEL-body") {
            assert_eq!(envelope["error"]["details"][0]["field"], "number");
        }
    }
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("SENTINEL"), "{logs}");
    let _ = Input { number: 1 }.number;
}

#[async_trait::async_trait]
impl EchoServiceController for Failing {
    async fn echo(&self, _: RequestMeta, _: EchoRequest) -> Result<EchoResponse> {
        Err(AppError::internal(io::Error::other("root cause")))
    }
}

// A current-thread runtime keeps the server tasks on the thread that has the subscriber.
#[tokio::test(flavor = "current_thread")]
async fn handlers_log_route_template_and_causes() {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_address = http.local_addr().unwrap();
    let app = EchoServiceHttpRouter::router(Arc::new(Failing))
        .layer(RequestLayer::new(TransportKind::Http, "echo"));
    tokio::spawn(async move { axum::serve(http, app).await.unwrap() });
    reqwest::Client::new()
        .get(format!("http://{http_address}/v1/echo/private-value"))
        .header("x-request-id", "http-1")
        .header("authorization", "Bearer private-value")
        .header("x-actor-id", "forged-actor-value")
        .send()
        .await
        .unwrap();

    let grpc = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_address = grpc.local_addr().unwrap();
    tokio::spawn(
        tonic::transport::Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, "echo"))
            .add_service(EchoServiceGrpcServer::new(Arc::new(Failing)).into_service())
            .serve_with_incoming(TcpListenerStream::new(grpc)),
    );
    let channel = tonic::transport::Channel::from_shared(format!("http://{grpc_address}"))
        .unwrap()
        .connect_lazy();
    let mut request = tonic::Request::new(EchoRequest::default());
    request
        .metadata_mut()
        .insert("x-request-id", "grpc-1".parse().unwrap());
    echo_service_client::EchoServiceClient::new(channel)
        .echo(request)
        .await
        .unwrap_err();

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for (request_id, operation) in [
        ("http-1", "GET /v1/echo/{message}"),
        ("grpc-1", "/pod.api.echo.v1.EchoService/Echo"),
    ] {
        let line = logs
            .lines()
            .find(|line| line.contains("root cause") && line.contains(request_id))
            .unwrap_or_else(|| panic!("no error log for {request_id} in: {logs}"));
        assert!(line.contains(operation), "{line}");
    }
    assert!(!logs.contains("private-value"), "{logs}");
    assert!(!logs.contains("forged-actor-value"), "{logs}");
    assert!(!logs.contains("actor_id"), "{logs}");
}

#[async_trait::async_trait]
impl HealthCheck for Failing {
    fn name(&self) -> &str {
        "database"
    }
    async fn check(&self) -> Result<()> {
        Err(AppError::internal(io::Error::other("root cause")))
    }
}

#[async_trait::async_trait]
impl Upstream for Failing {
    async fn inspect(&self, _: &RequestMeta) -> Result<ObservedMeta> {
        unreachable!()
    }
}

struct Hanging;

#[async_trait::async_trait]
impl Upstream for Hanging {
    async fn inspect(&self, _: &RequestMeta) -> Result<ObservedMeta> {
        std::future::pending().await
    }
}

#[tokio::test(flavor = "current_thread")]
async fn grpc_deadline_returns_request_id_and_logs_status() {
    use service::transport::Listeners;
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let app = service::app_with("echo", Arc::new(Hanging), vec![]);
    let shutdown = app.shutdown.clone();
    let address = "127.0.0.1:0".parse().unwrap();
    let listeners = Listeners::bind(address, address).await.unwrap();
    let endpoint = format!("http://{}", listeners.grpc_addr().unwrap());
    let server = tokio::spawn(app.serve(listeners, std::time::Duration::from_secs(1)));
    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    for i in 0..20 {
        let id = format!("deadline-{i}");
        let response = client
            .post(format!("{endpoint}/pod.api.echo.v1.EchoService/Echo"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("grpc-timeout", "5m")
            .header("x-request-id", &id)
            .body(vec![0, 0, 0, 0, 6, 10, 2, b'h', b'i', 16, 1])
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()["grpc-status"], "4");
        assert_eq!(response.headers()["x-request-id"], id.as_str());
        let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.lines().any(|line| line.contains(&id)
                && line.contains("request completed")
                && line.contains("\"status\":\"4\"")),
            "{logs}"
        );
    }
    shutdown.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn failed_readiness_checks_log_their_name_and_cause() {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = service::app_with("echo", Arc::new(Failing), vec![Arc::new(Failing)]);
    let request = axum::http::Request::get("/readyz")
        .header("x-request-id", "ready-1")
        .body(axum::body::Body::empty())
        .unwrap();
    app.http.oneshot(request).await.unwrap();

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let line = logs
        .lines()
        .find(|line| line.contains("root cause"))
        .unwrap_or_else(|| panic!("no cause in: {logs}"));
    for expected in ["database", "ready-1", "GET /readyz"] {
        assert!(line.contains(expected), "missing `{expected}` in: {line}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_grpc_connection_logs_its_cause() {
    // Nothing listens on a port that was just released.
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let config = ExternalConfig {
        transport: TransportKind::Grpc,
        endpoint: format!("http://{address}"),
        timeout: Duration::from_secs(5),
    };
    let upstream = UpstreamAdapter::new("echo", &config).unwrap();
    let meta = RequestMeta::from_headers(&Default::default(), TransportKind::Http);
    let error = upstream.inspect(&meta).await.unwrap_err();
    assert_eq!(error.to_string(), "upstream unavailable");

    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || log_error(&error));
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for expected in ["upstream gRPC status Unavailable", "Connection refused"] {
        assert!(logs.contains(expected), "missing `{expected}` in: {logs}");
    }
}
