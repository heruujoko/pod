//! A stand-in for the upstream that reports the metadata it receives (`--mode mock-upstream`).
//!
//! Code is generated only for calling upstreams, so the HTTP route is written by hand here.

use crate::{
    generated::external::upstream::{
        upstream_service_server::{UpstreamService, UpstreamServiceServer},
        InspectRequest, InspectResponse,
    },
    transport::App,
};
use axum::{extract::Request, response::Response, routing::post, Router};
use pod_core::{
    record_http_operation,
    server::{grpc_meta, grpc_respond, HttpRequest},
    RequestMeta,
};

pub fn app(service_name: &str) -> App {
    App::builder(service_name)
        .http(Router::new().route("/v1/upstream/inspect", post(inspect_http)))
        .grpc(UpstreamServiceServer::new(MockUpstream))
        .build()
}

fn inspect(meta: RequestMeta) -> InspectResponse {
    InspectResponse {
        request_id: meta.request_id,
        trace_id: meta.trace_id,
        caller_service: meta.caller_service.unwrap_or_default(),
    }
}

async fn inspect_http(request: Request) -> Response {
    record_http_operation("POST /v1/upstream/inspect");
    let mut request = HttpRequest::new(request);
    let result = request.json::<InspectRequest>().await;
    let response = result.map(|_| inspect(request.meta()));
    request.respond(response)
}

struct MockUpstream;

#[tonic::async_trait]
impl UpstreamService for MockUpstream {
    async fn inspect(
        &self,
        request: tonic::Request<InspectRequest>,
    ) -> Result<tonic::Response<InspectResponse>, tonic::Status> {
        let meta = grpc_meta(&request);
        grpc_respond(&meta, Ok(inspect(meta.clone())))
    }
}
