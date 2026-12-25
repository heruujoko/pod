use crate::support::{app, grpc_request, within, NoUpstream, Running};
use pod_core::{RequestMeta, Result};
use service::{
    domain::echo::{ObservedMeta, Upstream},
    transport::Listeners,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, sync::Semaphore};
use tokio_stream::StreamExt;
use tonic_health::pb::{
    health_check_response::ServingStatus, health_client::HealthClient, HealthCheckRequest,
};

/// Holds each call until the test releases it.
#[derive(Clone)]
struct HeldUpstream {
    entered: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl HeldUpstream {
    fn new() -> Self {
        Self {
            entered: Arc::new(Semaphore::new(0)),
            release: Arc::new(Semaphore::new(0)),
        }
    }
}

#[async_trait::async_trait]
impl Upstream for HeldUpstream {
    async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta> {
        self.entered.add_permits(1);
        let _permit = self.release.acquire().await.unwrap();
        Ok(ObservedMeta::from(meta))
    }
}

fn spawn_http_echo(
    server: &Running,
) -> tokio::task::JoinHandle<reqwest::Result<reqwest::Response>> {
    let url = format!("{}/v1/echo/hi?forwardUpstream=true", server.http);
    tokio::spawn(async move { reqwest::get(url).await })
}

async fn refuses_connections(endpoint: &str) {
    let address = endpoint.strip_prefix("http://").unwrap();
    within("the listener to close", async {
        while TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn not_ready_keeps_new_connections_and_requests_open_until_drain() {
    let upstream = HeldUpstream::new();
    let app = app(upstream.clone());
    let not_ready = app.not_ready.clone();
    let server = Running::start(app).await;
    let mut health = HealthClient::new(server.channel());
    let request = HealthCheckRequest {
        service: String::new(),
    };
    let mut watch = health.watch(request.clone()).await.unwrap().into_inner();
    assert_eq!(
        within("initial health", watch.next())
            .await
            .unwrap()
            .unwrap()
            .status(),
        ServingStatus::Serving
    );

    not_ready.cancel();
    assert_eq!(
        within("health change", watch.next())
            .await
            .unwrap()
            .unwrap()
            .status(),
        ServingStatus::NotServing
    );
    assert_eq!(
        reqwest::get(format!("{}/readyz", server.http))
            .await
            .unwrap()
            .status(),
        503
    );
    let mut fresh_health = HealthClient::new(server.channel());
    assert_eq!(
        fresh_health
            .check(request)
            .await
            .unwrap()
            .into_inner()
            .status(),
        ServingStatus::NotServing
    );
    assert_eq!(
        reqwest::get(format!("{}/healthz", server.http))
            .await
            .unwrap()
            .status(),
        200
    );
    let mut fresh_echo = server.echo_client();
    assert_eq!(
        fresh_echo
            .echo(grpc_request("new", false, &[]))
            .await
            .unwrap()
            .into_inner()
            .message,
        "new"
    );
    let http = spawn_http_echo(&server);
    let mut client = server.echo_client();
    let grpc = tokio::spawn(async move { client.echo(grpc_request("hi", true, &[])).await });
    let _ = within("both requests", upstream.entered.acquire_many(2)).await;
    server.shutdown.cancel();
    refuses_connections(&server.http).await;
    refuses_connections(&server.grpc).await;
    upstream.release.add_permits(2);
    assert_eq!(within("HTTP", http).await.unwrap().unwrap().status(), 200);
    assert_eq!(
        within("gRPC", grpc)
            .await
            .unwrap()
            .unwrap()
            .into_inner()
            .message,
        "hi"
    );
    drop((watch, health, fresh_health, fresh_echo));
    within("shutdown", server.finished).await.unwrap().unwrap();
}

#[tokio::test]
async fn requests_in_flight_complete_before_the_servers_stop() {
    let upstream = HeldUpstream::new();
    let server = Running::start(app(upstream.clone())).await;
    let http = spawn_http_echo(&server);
    let mut client = server.echo_client();
    let grpc = tokio::spawn(async move { client.echo(grpc_request("hi", true, &[])).await });
    let _ = within("both requests", upstream.entered.acquire_many(2)).await;

    server.shutdown.cancel();
    refuses_connections(&server.http).await;
    refuses_connections(&server.grpc).await;
    assert!(!server.finished.is_finished());

    upstream.release.add_permits(2);
    assert_eq!(within("HTTP", http).await.unwrap().unwrap().status(), 200);
    let response = within("gRPC", grpc).await.unwrap().unwrap();
    assert_eq!(response.into_inner().message, "hi");
    within("shutdown", server.finished).await.unwrap().unwrap();
}

#[tokio::test]
async fn grpc_health_reports_not_serving_during_shutdown() {
    let server = Running::start(app(NoUpstream)).await;
    let mut client = HealthClient::new(server.channel());
    let mut watches = Vec::new();
    for service in ["", "pod.api.echo.v1.EchoService"] {
        let request = HealthCheckRequest {
            service: service.into(),
        };
        let mut statuses = client.watch(request).await.unwrap().into_inner();
        let first = within("a status", statuses.next()).await.unwrap().unwrap();
        assert_eq!(first.status(), ServingStatus::Serving);
        watches.push(statuses);
    }
    server.shutdown.cancel();
    for statuses in &mut watches {
        let next = within("a status", statuses.next()).await.unwrap().unwrap();
        assert_eq!(next.status(), ServingStatus::NotServing);
    }
    drop((watches, client));
    within("shutdown", server.finished).await.unwrap().unwrap();
}

#[tokio::test]
async fn draining_ends_at_the_deadline() {
    let upstream = HeldUpstream::new();
    let drain = Duration::from_millis(100);
    let server = Running::start_with_drain(app(upstream.clone()), drain).await;
    let _request = spawn_http_echo(&server);
    let _ = within("the request", upstream.entered.acquire()).await;

    let started = Instant::now();
    server.shutdown.cancel();
    within("shutdown", server.finished).await.unwrap().unwrap();
    assert!(started.elapsed() >= drain);
}

#[tokio::test]
async fn binding_fails_when_either_address_is_taken() {
    let any = "127.0.0.1:0".parse().unwrap();
    let taken = tokio::net::TcpListener::bind(any).await.unwrap();
    let taken = taken.local_addr().map(|address| (taken, address)).unwrap();
    for (http, grpc, name) in [(taken.1, any, "HTTP_ADDR"), (any, taken.1, "GRPC_ADDR")] {
        let error = Listeners::bind(http, grpc).await.err().unwrap();
        assert!(error.to_string().contains(name), "{error}");
    }
}
