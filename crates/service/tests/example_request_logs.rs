//! Generated handlers must log the route template and error causes, but no request values.

use pod_core::{logging::log_error, AppError, RequestLayer, RequestMeta, Result, TransportKind};
use service::{
    config::ExternalConfig, domain::echo::Upstream, externals::upstream::UpstreamAdapter,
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
        .header("x-actor-roles", "forged-roles-value")
        .header("x-tenant-id", "forged-tenant-value")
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
    for (name, value) in [
        ("x-request-id", "grpc-1"),
        ("x-actor-id", "forged-actor-value"),
        ("x-actor-roles", "forged-roles-value"),
        ("x-tenant-id", "forged-tenant-value"),
    ] {
        request.metadata_mut().insert(name, value.parse().unwrap());
    }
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
    assert!(!logs.contains("forged-"), "{logs}");
    assert!(!logs.contains("actor_id"), "{logs}");
}

#[tokio::test(flavor = "current_thread")]
async fn refused_connections_log_their_cause() {
    // Nothing listens on the client's port of an open connection, and no other program is given it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let connection = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let address = connection.local_addr().unwrap();
    for transport in [TransportKind::Http, TransportKind::Grpc] {
        let config = ExternalConfig {
            transport,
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
        assert!(logs.contains("Connection refused"), "{logs}");
        assert!(!logs.contains("http://"), "{logs}");
        assert_eq!(logged_upstream(&logs), UPSTREAM_METHOD);
        if transport == TransportKind::Grpc {
            assert!(logs.contains("upstream gRPC status Unavailable"), "{logs}");
        }
    }
}

const UPSTREAM_SECRET: &str = "SENTINEL-upstream-secret";
// gRPC sends status details as base64 in grpc-status-details-bin.
const UPSTREAM_SECRET_BASE64: &str = "U0VOVElORUwtdXBzdHJlYW0tc2VjcmV0";
const UPSTREAM_METHOD: &str = "pod.external.upstream.v1.UpstreamService/Inspect";
/// What no reply may contain.
const HIDDEN: [&str; 3] = [UPSTREAM_SECRET, UPSTREAM_SECRET_BASE64, UPSTREAM_METHOD];

/// The field `upstream` of a log line.
fn logged_upstream(line: &str) -> serde_json::Value {
    let line: serde_json::Value = serde_json::from_str(line).unwrap();
    line["fields"]["upstream"].clone()
}

#[derive(Clone)]
struct SecretUpstream(Arc<Mutex<Vec<String>>>);

#[tonic::async_trait]
impl service::generated::external::upstream::upstream_service_server::UpstreamService
    for SecretUpstream
{
    async fn inspect(
        &self,
        request: tonic::Request<service::generated::external::upstream::InspectRequest>,
    ) -> std::result::Result<
        tonic::Response<service::generated::external::upstream::InspectResponse>,
        tonic::Status,
    > {
        self.0.lock().unwrap().push(
            request
                .metadata()
                .get("x-request-id")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
        );
        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert("x-upstream-secret", UPSTREAM_SECRET.parse().unwrap());
        Err(tonic::Status::with_details_and_metadata(
            tonic::Code::InvalidArgument,
            UPSTREAM_SECRET,
            UPSTREAM_SECRET.as_bytes().to_vec().into(),
            metadata,
        ))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn upstream_errors_hide_upstream_text_for_all_transport_pairs() {
    use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
    use serde_json::json;
    use service::{
        generated::external::upstream::upstream_service_server::UpstreamServiceServer,
        transport::{App, Listeners},
    };

    let capture = Capture::default();
    let writer = capture.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish(),
    );
    let received = Arc::new(Mutex::new(Vec::<String>::new()));
    let http_handler = |State(received): State<Arc<Mutex<Vec<String>>>>,
                        headers: axum::http::HeaderMap| async move {
        received
            .lock()
            .unwrap()
            .push(headers["x-request-id"].to_str().unwrap().to_owned());
        (
            StatusCode::BAD_REQUEST,
            [("x-upstream-secret", UPSTREAM_SECRET)],
            Json(json!({"error": {
                "code": UPSTREAM_SECRET, "message": UPSTREAM_SECRET, "request_id": UPSTREAM_SECRET,
                "details": [{"field": UPSTREAM_SECRET, "message": UPSTREAM_SECRET}]
            }})),
        )
    };
    let upstream = App::builder("fake-upstream")
        .http(
            Router::new()
                .route("/v1/upstream/inspect", post(http_handler))
                .with_state(received.clone()),
        )
        .grpc(UpstreamServiceServer::new(SecretUpstream(received.clone())))
        .build();
    let listeners = Listeners::bind(
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let http_upstream = format!("http://{}", listeners.http_addr().unwrap());
    let grpc_upstream = format!("http://{}", listeners.grpc_addr().unwrap());
    let upstream_shutdown = upstream.shutdown.clone();
    let upstream_task = tokio::spawn(upstream.serve(listeners, Duration::from_secs(1)));

    for egress in [TransportKind::Http, TransportKind::Grpc] {
        let config = ExternalConfig {
            transport: egress,
            endpoint: if egress == TransportKind::Http {
                http_upstream.clone()
            } else {
                grpc_upstream.clone()
            },
            timeout: Duration::from_secs(5),
        };
        let adapter = UpstreamAdapter::new("echo", &config).unwrap();
        let app = service::add_echo(App::builder("echo"), Arc::new(adapter)).build();
        let listeners = Listeners::bind(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let http = format!("http://{}", listeners.http_addr().unwrap());
        let grpc = format!("http://{}", listeners.grpc_addr().unwrap());
        let shutdown = app.shutdown.clone();
        let task = tokio::spawn(app.serve(listeners, Duration::from_secs(1)));
        for ingress in [TransportKind::Http, TransportKind::Grpc] {
            let id = format!("error-{ingress:?}-{egress:?}");
            match ingress {
                TransportKind::Http => {
                    let response = reqwest::Client::new()
                        .post(format!("{http}/v1/echo"))
                        .header("x-request-id", &id)
                        .json(&json!({"message": "hi", "forwardUpstream": true}))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                    assert_eq!(response.headers()["x-request-id"], id.as_str());
                    for hidden in HIDDEN {
                        assert!(!format!("{:?}", response.headers()).contains(hidden));
                    }
                    let body = response.text().await.unwrap();
                    for hidden in HIDDEN {
                        assert!(!body.contains(hidden));
                    }
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                        json!({"error": {
                            "code": "INVALID_ARGUMENT", "message": "invalid argument", "request_id": id, "details": []
                        }})
                    );
                }
                TransportKind::Grpc => {
                    let channel = tonic::transport::Channel::from_shared(grpc.clone())
                        .unwrap()
                        .connect_lazy();
                    let mut request = tonic::Request::new(EchoRequest {
                        message: "hi".into(),
                        forward_upstream: true,
                    });
                    request
                        .metadata_mut()
                        .insert("x-request-id", id.parse().unwrap());
                    let status = echo_service_client::EchoServiceClient::new(channel)
                        .echo(request)
                        .await
                        .unwrap_err();
                    assert_eq!(status.code(), tonic::Code::InvalidArgument);
                    assert_eq!(status.message(), "invalid argument");
                    assert!(status.details().is_empty());
                    assert_eq!(status.metadata().get("x-request-id").unwrap(), id.as_str());
                    for hidden in HIDDEN {
                        assert!(!format!("{status:?}").contains(hidden));
                    }
                }
            }
            assert_eq!(received.lock().unwrap().pop().as_deref(), Some(id.as_str()));
            let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            let line = logs
                .lines()
                .find(|line| line.contains(&id) && line.contains("request error"))
                .unwrap_or_else(|| panic!("missing request error for {id}: {logs}"));
            let expected = if egress == TransportKind::Http {
                "upstream HTTP status 400"
            } else {
                "upstream gRPC status InvalidArgument"
            };
            assert!(line.contains(expected), "{line}");
            assert_eq!(logged_upstream(line), UPSTREAM_METHOD);
            for secret in [UPSTREAM_SECRET, UPSTREAM_SECRET_BASE64] {
                assert!(!logs.contains(secret), "secret found in logs: {secret}");
            }
        }
        shutdown.cancel();
        task.await.unwrap().unwrap();
    }
    upstream_shutdown.cancel();
    upstream_task.await.unwrap().unwrap();
}
