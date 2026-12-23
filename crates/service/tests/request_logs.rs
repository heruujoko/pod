//! Generated handlers must log the route template and error causes, but no request values.

use pod_core::{AppError, RequestLayer, RequestMeta, Result, TransportKind};
use service::generated::api::echo::*;
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};
use tokio_stream::wrappers::TcpListenerStream;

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
}
