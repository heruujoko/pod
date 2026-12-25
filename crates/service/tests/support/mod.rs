#![allow(dead_code)]

use axum::{
    extract::{Request, State},
    response::Response,
    routing::post,
    Router,
};
use pod_core::{
    server::{grpc_meta, grpc_respond, HttpRequest},
    RequestMeta,
};
use service::transport::{App, Listeners};
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::{body::Body, transport::Channel};
use tower_service::Service;

pub const PATIENCE: Duration = Duration::from_secs(10);
pub const SERVICE: &str = "test.Probe";
pub const PATH: &str = "/test.Probe/Call";

#[derive(Clone, PartialEq, prost::Message, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Probe {
    #[prost(string, tag = "1")]
    pub message: String,
    #[prost(bool, tag = "2")]
    pub hold: bool,
}
#[derive(Clone, PartialEq, prost::Message, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProbeReply {
    #[prost(string, tag = "1")]
    pub message: String,
    #[prost(string, tag = "2")]
    pub request_id: String,
    #[prost(string, tag = "3")]
    pub trace_id: String,
    #[prost(string, tag = "4")]
    pub caller_service: String,
}
type Handler = Arc<
    dyn Fn(RequestMeta, Probe) -> Pin<Box<dyn Future<Output = pod_core::Result<ProbeReply>> + Send>>
        + Send
        + Sync,
>;

async fn http(State(handler): State<Handler>, request: Request) -> Response {
    pod_core::record_http_operation("POST /probe");
    let mut input = HttpRequest::new(request);
    let meta = input.meta();
    let result = match input.json().await {
        Ok(probe) => handler(meta, probe).await,
        Err(error) => Err(error),
    };
    input.respond(result)
}
#[derive(Clone)]
struct Grpc(Handler);
impl tonic::server::NamedService for Grpc {
    const NAME: &'static str = SERVICE;
}
impl Service<axum::http::Request<Body>> for Grpc {
    type Response = axum::http::Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, req: axum::http::Request<Body>) -> Self::Future {
        let handler = self.0.clone();
        Box::pin(async move {
            struct Method(Handler);
            impl tonic::server::UnaryService<Probe> for Method {
                type Response = ProbeReply;
                type Future = Pin<
                    Box<
                        dyn Future<Output = Result<tonic::Response<ProbeReply>, tonic::Status>>
                            + Send,
                    >,
                >;
                fn call(&mut self, req: tonic::Request<Probe>) -> Self::Future {
                    let handler = self.0.clone();
                    Box::pin(async move {
                        let meta = grpc_meta(&req);
                        let result = handler(meta.clone(), req.into_inner()).await;
                        grpc_respond(&meta, result)
                    })
                }
            }
            Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                .unary(Method(handler), req)
                .await)
        })
    }
}
pub fn app<F, Fut>(handler: F) -> App
where
    F: Fn(RequestMeta, Probe) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = pod_core::Result<ProbeReply>> + Send + 'static,
{
    app_checks(handler, Vec::new())
}
pub fn app_checks<F, Fut>(handler: F, checks: Vec<Arc<dyn pod_core::HealthCheck>>) -> App
where
    F: Fn(RequestMeta, Probe) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = pod_core::Result<ProbeReply>> + Send + 'static,
{
    let handler: Handler = Arc::new(move |meta, probe| Box::pin(handler(meta, probe)));
    App::builder("test")
        .http(
            Router::new()
                .route("/probe", post(http))
                .with_state(handler.clone()),
        )
        .grpc(Grpc(handler))
        .health_checks(checks)
        .build()
}
pub fn reply(meta: RequestMeta, probe: Probe) -> ProbeReply {
    ProbeReply {
        message: probe.message,
        request_id: meta.request_id,
        trace_id: meta.trace_id,
        caller_service: meta.caller_service.unwrap_or_default(),
    }
}
pub fn request(message: &str, headers: &[(&'static str, &str)]) -> tonic::Request<Probe> {
    let mut request = tonic::Request::new(Probe {
        message: message.into(),
        hold: false,
    });
    for (name, value) in headers {
        request.metadata_mut().insert(*name, value.parse().unwrap());
    }
    request
}
pub async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}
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
    pub fn client(&self) -> Client {
        Client::new(self.channel())
    }
}
pub struct Client(tonic::client::Grpc<Channel>);
impl Client {
    pub fn new(channel: Channel) -> Self {
        Self(tonic::client::Grpc::new(channel))
    }
    pub async fn call(
        &mut self,
        request: tonic::Request<Probe>,
    ) -> Result<tonic::Response<ProbeReply>, tonic::Status> {
        self.0
            .ready()
            .await
            .map_err(|e| tonic::Status::unknown(e.to_string()))?;
        self.0
            .unary(
                request,
                axum::http::uri::PathAndQuery::from_static(PATH),
                tonic_prost::ProstCodec::default(),
            )
            .await
    }
}
