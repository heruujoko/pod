//! Exercises the checked-in generated code over real loopback connections.

use axum::http::{header::CONTENT_TYPE, StatusCode};
use pod_core::{
    client::ClientConfig, server::HttpRequest, AppError, ErrorEnvelope, ErrorKind, RequestLayer,
    RequestMeta, Result, TransportKind,
};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use service::generated::{
    api::echo::{echo_service_client::EchoServiceClient, *},
    external::upstream::{upstream_service_server, *},
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{transport::Channel, Code};
use tower::ServiceExt;

const ERRORS: [(ErrorKind, StatusCode, Code, &str); 10] = [
    (
        ErrorKind::InvalidArgument,
        StatusCode::BAD_REQUEST,
        Code::InvalidArgument,
        "INVALID_ARGUMENT",
    ),
    (
        ErrorKind::Unauthenticated,
        StatusCode::UNAUTHORIZED,
        Code::Unauthenticated,
        "UNAUTHENTICATED",
    ),
    (
        ErrorKind::PermissionDenied,
        StatusCode::FORBIDDEN,
        Code::PermissionDenied,
        "PERMISSION_DENIED",
    ),
    (
        ErrorKind::NotFound,
        StatusCode::NOT_FOUND,
        Code::NotFound,
        "NOT_FOUND",
    ),
    (
        ErrorKind::AlreadyExists,
        StatusCode::CONFLICT,
        Code::AlreadyExists,
        "ALREADY_EXISTS",
    ),
    (
        ErrorKind::Conflict,
        StatusCode::CONFLICT,
        Code::Aborted,
        "CONFLICT",
    ),
    (
        ErrorKind::RateLimited,
        StatusCode::TOO_MANY_REQUESTS,
        Code::ResourceExhausted,
        "RATE_LIMITED",
    ),
    (
        ErrorKind::UpstreamUnavailable,
        StatusCode::BAD_GATEWAY,
        Code::Unavailable,
        "UPSTREAM_UNAVAILABLE",
    ),
    (
        ErrorKind::Timeout,
        StatusCode::GATEWAY_TIMEOUT,
        Code::DeadlineExceeded,
        "TIMEOUT",
    ),
    (
        ErrorKind::Internal,
        StatusCode::INTERNAL_SERVER_ERROR,
        Code::Internal,
        "INTERNAL",
    ),
];

/// The error named by `code`, with a cause that must never reach a caller.
fn error_named(code: &str) -> Option<AppError> {
    let (kind, ..) = ERRORS.into_iter().find(|(.., name)| *name == code)?;
    Some(AppError::new(kind, "safe message").with_source(std::io::Error::other("secret cause")))
}

// ---- Incoming: EchoService ----

/// Echoes the request with the metadata it saw, or fails with the error named by the message.
struct Echo;

#[async_trait::async_trait]
impl EchoServiceController for Echo {
    async fn echo(&self, meta: RequestMeta, req: EchoRequest) -> Result<EchoResponse> {
        if let Some(error) = error_named(&req.message) {
            return Err(error);
        }
        Ok(EchoResponse {
            message: format!("{}|{}", req.message, req.forward_upstream),
            request_id: meta.request_id,
            trace_id: meta.trace_id,
            caller_service: meta.caller_service.unwrap_or_default(),
        })
    }
}

async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    (listener, endpoint)
}

async fn serve(app: axum::Router) -> String {
    let (listener, endpoint) = listen().await;
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint
}

async fn echo_http() -> String {
    serve(
        EchoServiceHttpRouter::router(Arc::new(Echo))
            .layer(RequestLayer::new(TransportKind::Http, "echo")),
    )
    .await
}

async fn echo_grpc() -> EchoServiceClient<Channel> {
    let (listener, endpoint) = listen().await;
    tokio::spawn(
        tonic::transport::Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, "echo"))
            .add_service(EchoServiceGrpcServer::new(Arc::new(Echo)).into_service())
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    EchoServiceClient::new(Channel::from_shared(endpoint).unwrap().connect_lazy())
}

#[track_caller]
fn assert_request_id(response: &Response, expected: &str) {
    assert_eq!(response.headers()["x-request-id"], expected);
}

#[tokio::test]
async fn http_post_binding_passes_body_and_metadata() {
    let response = Client::new()
        .post(echo_http().await + "/v1/echo?message=query")
        .header("x-request-id", "r-1")
        .header("x-caller-service", "tester")
        .header(
            "traceparent",
            "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
        )
        .json(&json!({ "message": "hi", "forwardUpstream": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_request_id(&response, "r-1");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "message": "hi|true",
            "requestId": "r-1",
            "traceId": "0123456789abcdef0123456789abcdef",
            "callerService": "tester",
        })
    );
}

#[tokio::test]
async fn http_get_binding_decodes_path_and_query() {
    let endpoint = echo_http().await;
    for (path, expected) in [
        ("plain", "plain|false"),
        ("a%2Fb", "a/b|false"),
        ("a%20b", "a b|false"),
        ("%C3%A9", "é|false"),
        ("path?forwardUpstream=true&message=query", "path|true"),
    ] {
        let response = Client::new()
            .get(format!("{endpoint}/v1/echo/{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["message"], expected);
    }
}

#[tokio::test]
async fn grpc_bridge_passes_message_and_metadata() {
    let mut request = tonic::Request::new(EchoRequest {
        message: "a/b é".into(),
        forward_upstream: true,
    });
    request
        .metadata_mut()
        .insert("x-request-id", "r-2".parse().unwrap());
    request
        .metadata_mut()
        .insert("x-caller-service", "tester".parse().unwrap());
    let response = echo_grpc().await.echo(request).await.unwrap();
    assert_eq!(response.metadata().get("x-request-id").unwrap(), "r-2");
    let body = response.into_inner();
    assert_eq!(body.message, "a/b é|true");
    assert_eq!(body.request_id, "r-2");
    assert_eq!(body.caller_service, "tester");
}

#[tokio::test]
async fn every_error_family_maps_to_http_and_grpc() {
    let endpoint = echo_http().await;
    let mut grpc = echo_grpc().await;
    for (_, status, code, name) in ERRORS {
        let response = Client::new()
            .get(format!("{endpoint}/v1/echo/{name}"))
            .header("x-request-id", "r-3")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_request_id(&response, "r-3");
        let body = response.text().await.unwrap();
        assert!(!body.contains("secret"), "{body}");
        let envelope: ErrorEnvelope = serde_json::from_str(&body).unwrap();
        assert_eq!(envelope.error.code, name);
        assert_eq!(envelope.error.request_id, "r-3");

        let mut request = tonic::Request::new(EchoRequest {
            message: name.into(),
            forward_upstream: false,
        });
        request
            .metadata_mut()
            .insert("x-request-id", "r-3".parse().unwrap());
        let status = grpc.echo(request).await.unwrap_err();
        assert_eq!(status.code(), code);
        assert_eq!(status.message(), envelope.error.message);
        assert_eq!(status.metadata().get("x-request-id").unwrap(), "r-3");
    }
}

#[tokio::test]
async fn http_rejections_use_the_error_envelope() {
    // Called without a connection. Over one, the server may reset it after rejecting a large body
    // that is still being sent, and the client would then sometimes not see the response.
    let app = EchoServiceHttpRouter::router(Arc::new(Echo))
        .layer(RequestLayer::new(TransportKind::Http, "echo"));
    let endpoint = "http://echo";
    let client = Client::new();
    let post = || client.post(format!("{endpoint}/v1/echo"));
    let json = |body: String| post().header(CONTENT_TYPE, "application/json").body(body);
    let get = |path: &str| client.get(format!("{endpoint}/v1/echo/{path}"));
    for (case, request) in [
        ("malformed JSON", json("{".into())),
        ("wrong field type", json(r#"{"message":1}"#.into())),
        ("empty body", json(String::new())),
        (
            "wrong content type",
            post().header(CONTENT_TYPE, "text/plain").body("{}"),
        ),
        ("no content type", post().body("{}")),
        (
            "body too large",
            json(format!(r#"{{"message":"{}"}}"#, "x".repeat(3 << 20))),
        ),
        ("bad query value", get("x?forwardUpstream=maybe")),
        ("bad path encoding", get("%FF")),
    ] {
        let request = request.header("x-request-id", "r-4").build().unwrap();
        let request = axum::http::Request::<reqwest::Body>::try_from(request).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{case}");
        assert_eq!(
            response.headers()[CONTENT_TYPE],
            "application/json",
            "{case}"
        );
        assert_eq!(response.headers()["x-request-id"], "r-4", "{case}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let envelope: ErrorEnvelope = serde_json::from_slice(&body.await.unwrap()).unwrap();
        assert_eq!(envelope.error.code, "INVALID_ARGUMENT", "{case}");
        assert_eq!(envelope.error.request_id, "r-4", "{case}");
        assert!(!envelope.error.message.is_empty(), "{case}");
    }
}

#[tokio::test]
async fn bridges_read_metadata_from_headers_without_the_request_layer() {
    let endpoint = serve(EchoServiceHttpRouter::router(Arc::new(Echo))).await;
    let response = Client::new()
        .get(endpoint + "/v1/echo/x")
        .header("x-request-id", "r-5")
        .send()
        .await
        .unwrap();
    assert_request_id(&response, "r-5");
    assert_eq!(response.json::<Value>().await.unwrap()["requestId"], "r-5");

    let (listener, endpoint) = listen().await;
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(EchoServiceGrpcServer::new(Arc::new(Echo)).into_service())
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let mut client = EchoServiceClient::new(Channel::from_shared(endpoint).unwrap().connect_lazy());
    let mut request = tonic::Request::new(EchoRequest::default());
    request
        .metadata_mut()
        .insert("x-request-id", "r-6".parse().unwrap());
    let response = client.echo(request).await.unwrap();
    assert_eq!(response.metadata().get("x-request-id").unwrap(), "r-6");
    assert_eq!(response.into_inner().request_id, "r-6");
}

// ---- Outgoing: UpstreamService ----

/// The upstream follows the `scenario` baggage entry: an error name, `slow`, or success. Success
/// reports all metadata it received in `caller_service`.
async fn inspect(meta: RequestMeta) -> Result<InspectResponse> {
    let scenario = meta.baggage.get("scenario").map_or("", String::as_str);
    if scenario == "slow" {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    if let Some(error) = error_named(scenario) {
        return Err(error);
    }
    assert!(meta.actor.is_none());
    Ok(InspectResponse {
        request_id: meta.request_id,
        trace_id: meta.trace_id,
        caller_service: format!("{} {}", meta.caller_service.unwrap(), meta.baggage["env"],),
    })
}

struct Upstream;

#[async_trait::async_trait]
impl upstream_service_server::UpstreamService for Upstream {
    async fn inspect(
        &self,
        request: tonic::Request<InspectRequest>,
    ) -> std::result::Result<tonic::Response<InspectResponse>, tonic::Status> {
        let meta = request.extensions().get::<RequestMeta>().unwrap().clone();
        Ok(tonic::Response::new(inspect(meta).await?))
    }
}

async fn inspect_http(request: axum::extract::Request) -> axum::response::Response {
    let mut request = HttpRequest::new(request);
    let result = match request.json::<InspectRequest>().await {
        Ok(_) => inspect(request.meta()).await,
        Err(error) => Err(error),
    };
    request.respond(result)
}

fn client(transport: TransportKind, endpoint: String) -> UpstreamServiceTransportClient {
    let config = ClientConfig {
        endpoint,
        timeout: Duration::from_secs(2),
        service_name: "echo".into(),
    };
    UpstreamServiceTransportClient::new(transport, config).unwrap()
}

/// Clients for a healthy upstream over each transport.
async fn upstream_clients() -> [UpstreamServiceTransportClient; 2] {
    let http = serve(
        axum::Router::new()
            .route("/v1/upstream/inspect", axum::routing::post(inspect_http))
            .layer(RequestLayer::new(TransportKind::Http, "upstream")),
    )
    .await;
    let (listener, grpc) = listen().await;
    tokio::spawn(
        tonic::transport::Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, "upstream"))
            .add_service(upstream_service_server::UpstreamServiceServer::new(
                Upstream,
            ))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let clients = [
        client(TransportKind::Http, http),
        client(TransportKind::Grpc, grpc),
    ];
    assert!(matches!(
        clients,
        [
            UpstreamServiceTransportClient::Http(_),
            UpstreamServiceTransportClient::Grpc(_)
        ]
    ));
    clients
}

fn meta(scenario: &str) -> RequestMeta {
    let headers = [
        ("x-request-id", "r-7"),
        (
            "traceparent",
            "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
        ),
        ("x-caller-service", "someone-else"),
        ("x-actor-id", "u1"),
        ("x-tenant-id", "t1"),
        ("x-actor-roles", "admin,dev"),
        ("x-baggage-env", "local"),
        ("x-baggage-scenario", scenario),
    ];
    let headers = headers
        .into_iter()
        .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
        .collect();
    RequestMeta::from_headers(&headers, TransportKind::Http)
}

#[tokio::test]
async fn clients_deliver_all_metadata_to_the_upstream() {
    for client in upstream_clients().await {
        let response = client
            .inspect(&meta("ok"), InspectRequest {})
            .await
            .unwrap();
        assert_eq!(response.request_id, "r-7");
        assert_eq!(response.trace_id, "0123456789abcdef0123456789abcdef");
        assert_eq!(response.caller_service, "echo local");
    }
}

#[tokio::test]
async fn clients_map_every_upstream_error() {
    for client in upstream_clients().await {
        for (kind, .., name) in ERRORS {
            let error = client
                .inspect(&meta(name), InspectRequest {})
                .await
                .unwrap_err();
            let expected = match kind {
                // These describe our call to the upstream, not the caller's request to us.
                ErrorKind::Unauthenticated | ErrorKind::PermissionDenied | ErrorKind::Internal => {
                    ErrorKind::UpstreamUnavailable
                }
                kind => kind,
            };
            assert_eq!(error.kind, expected, "{name}");
            assert!(std::error::Error::source(&error).is_some(), "{name}");
        }
    }
}

#[tokio::test]
async fn clients_time_out() {
    for client in upstream_clients().await {
        let error = client
            .inspect(&meta("slow"), InspectRequest {})
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Timeout);
    }
}

#[tokio::test]
async fn clients_connect_lazily_and_report_unreachable_upstreams() {
    let (listener, endpoint) = listen().await;
    drop(listener);
    for transport in [TransportKind::Http, TransportKind::Grpc] {
        let client = client(transport, endpoint.clone());
        let error = client
            .inspect(&meta("ok"), InspectRequest {})
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::UpstreamUnavailable);
    }
}

#[tokio::test]
async fn http_client_does_not_follow_redirects() {
    let target =
        serve(axum::Router::new().route("/v1/upstream/inspect", axum::routing::post(inspect_http)))
            .await;
    let location = target + "/v1/upstream/inspect";
    let redirecting = serve(axum::Router::new().fallback(move || {
        let location = location.clone();
        async move { axum::response::Redirect::temporary(&location) }
    }))
    .await;
    let client = client(TransportKind::Http, redirecting);
    let error = client
        .inspect(&meta("ok"), InspectRequest {})
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::UpstreamUnavailable);
}

#[tokio::test]
async fn http_client_reports_undecodable_responses() {
    let endpoint = serve(axum::Router::new().fallback(|| async { "not json" })).await;
    let client = client(TransportKind::Http, endpoint);
    let error = client
        .inspect(&meta("ok"), InspectRequest {})
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::UpstreamUnavailable);
}

#[tokio::test]
async fn http_client_supports_endpoints_with_a_path_prefix() {
    let app = axum::Router::new().route(
        "/base/v1/upstream/inspect",
        axum::routing::post(inspect_http),
    );
    let client = client(TransportKind::Http, serve(app).await + "/base/");
    client
        .inspect(&meta("ok"), InspectRequest {})
        .await
        .unwrap();
}

#[tokio::test]
async fn clients_reject_invalid_endpoints() {
    let new = |transport, endpoint: &str| {
        UpstreamServiceTransportClient::new(
            transport,
            ClientConfig {
                endpoint: endpoint.into(),
                timeout: Duration::from_secs(1),
                service_name: "echo".into(),
            },
        )
    };
    for endpoint in [
        "",
        "not a url",
        "ftp://host",
        "http://host/?q=1",
        "http://host/#f",
    ] {
        assert!(new(TransportKind::Http, endpoint).is_err(), "{endpoint}");
    }
    assert!(new(TransportKind::Grpc, "not a url").is_err());
}

// ---- Freshness ----

#[test]
fn checked_in_code_matches_the_contracts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    pod_cli::proto::check(&root).unwrap();
}

// RequestLayer runs outside this middleware, so it can enrich its RequestMeta before the bridge.
#[tokio::test]
async fn bridges_use_identity_from_internal_middleware_not_headers() {
    use pod_core::Actor;
    use tower::util::MapRequestLayer;

    struct IdentityEcho;
    #[async_trait::async_trait]
    impl EchoServiceController for IdentityEcho {
        async fn echo(&self, meta: RequestMeta, _: EchoRequest) -> Result<EchoResponse> {
            Ok(EchoResponse {
                message: meta.actor.map_or_else(|| "none".into(), |a| a.user_id),
                ..Default::default()
            })
        }
    }
    fn identity(mut request: axum::extract::Request) -> axum::extract::Request {
        let meta = request.extensions_mut().get_mut::<RequestMeta>().unwrap();
        meta.actor = Some(Actor {
            user_id: "authenticated".into(),
            tenant_id: None,
            roles: vec![],
        });
        request
    }
    for with_identity in [false, true] {
        let mut app = EchoServiceHttpRouter::router(Arc::new(IdentityEcho));
        if with_identity {
            app = app.layer(MapRequestLayer::new(identity));
        }
        let endpoint = serve(app.layer(RequestLayer::new(TransportKind::Http, "echo"))).await;
        let body: Value = Client::new()
            .get(endpoint + "/v1/echo/hi")
            .header("x-actor-id", "forged")
            .header("x-tenant-id", "forged")
            .header("x-actor-roles", "forged")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let expected = if with_identity {
            "authenticated"
        } else {
            "none"
        };
        assert_eq!(body["message"], expected);

        let (listener, endpoint) = listen().await;
        let mut routes = tonic::service::Routes::new(
            EchoServiceGrpcServer::new(Arc::new(IdentityEcho)).into_service(),
        )
        .into_axum_router();
        if with_identity {
            routes = routes.layer(MapRequestLayer::new(identity));
        }
        tokio::spawn(
            tonic::transport::Server::builder()
                .layer(RequestLayer::new(TransportKind::Grpc, "echo"))
                .add_routes(tonic::service::Routes::from(routes))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let mut client =
            EchoServiceClient::new(Channel::from_shared(endpoint).unwrap().connect_lazy());
        let mut request = tonic::Request::new(EchoRequest::default());
        for key in ["x-actor-id", "x-tenant-id", "x-actor-roles"] {
            request
                .metadata_mut()
                .insert(key, "forged".parse().unwrap());
        }
        assert_eq!(
            client.echo(request).await.unwrap().into_inner().message,
            expected
        );
    }
}
