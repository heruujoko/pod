use pod_core::{RequestMeta, Result};
use service::{
    domain::echo::{ObservedMeta, Upstream},
    generated::api::echo::{echo_service_client::EchoServiceClient, EchoRequest},
    transport::{App, Listeners},
};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;

/// Upper bound for anything a test waits on. Only reached when the test fails.
const PATIENCE: Duration = Duration::from_secs(10);

pub async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

/// For tests that must not reach the upstream.
pub struct NoUpstream;

#[async_trait::async_trait]
impl Upstream for NoUpstream {
    async fn inspect(&self, _: &RequestMeta) -> Result<ObservedMeta> {
        panic!("the upstream must not be called")
    }
}

/// The service named `echo`, with no readiness checks.
pub fn app(upstream: impl Upstream) -> App {
    service::add_echo(App::builder("echo"), Arc::new(upstream)).build()
}

/// An app serving on loopback ports.
pub struct Running {
    pub http: String,
    pub grpc: String,
    pub shutdown: CancellationToken,
    pub finished: JoinHandle<anyhow::Result<()>>,
}

impl Running {
    pub async fn start(app: App) -> Self {
        Self::start_with_drain(app, PATIENCE).await
    }

    pub async fn start_with_drain(app: App, drain: Duration) -> Self {
        let loopback = "127.0.0.1:0".parse().unwrap();
        let listeners = Listeners::bind(loopback, loopback).await.unwrap();
        Self {
            http: format!("http://{}", listeners.http_addr().unwrap()),
            grpc: format!("http://{}", listeners.grpc_addr().unwrap()),
            shutdown: app.shutdown.clone(),
            finished: tokio::spawn(app.serve(listeners, drain)),
        }
    }

    pub fn channel(&self) -> Channel {
        Channel::from_shared(self.grpc.clone())
            .unwrap()
            .connect_lazy()
    }

    pub fn echo_client(&self) -> EchoServiceClient<Channel> {
        EchoServiceClient::new(self.channel())
    }
}

pub fn grpc_request(
    message: &str,
    forward_upstream: bool,
    headers: &[(&'static str, &str)],
) -> tonic::Request<EchoRequest> {
    let mut request = tonic::Request::new(EchoRequest {
        message: message.into(),
        forward_upstream,
    });
    for (name, value) in headers {
        request.metadata_mut().insert(*name, value.parse().unwrap());
    }
    request
}
