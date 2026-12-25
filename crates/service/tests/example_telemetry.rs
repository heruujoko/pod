//! The generated clients and descriptors give telemetry the names of the methods.

mod collector;
mod support;

use collector::{attributes, Collector};
use pod_core::{telemetry, TransportKind};
use service::{
    config::ExternalConfig,
    externals::upstream::UpstreamAdapter,
    generated::api::echo::{echo_service_client::EchoServiceClient, EchoRequest},
    mock_upstream,
    transport::App,
};
use std::{sync::Arc, time::Duration};
use support::Running;

#[tokio::test(flavor = "multi_thread")]
async fn spans_name_the_methods_over_every_transport_pair() {
    let collector = Collector::start().await;
    let exporter = telemetry::init(&collector.endpoint, "echo").unwrap();
    let upstream = Running::start(mock_upstream::app("mock-upstream")).await;
    for (transport, endpoint) in [
        (TransportKind::Http, &upstream.http),
        (TransportKind::Grpc, &upstream.grpc),
    ] {
        let config = ExternalConfig {
            transport,
            endpoint: endpoint.clone(),
            timeout: Duration::from_secs(5),
        };
        let adapter = Arc::new(UpstreamAdapter::new("echo", &config).unwrap());
        let server = Running::start(service::add_echo(App::builder("echo"), adapter).build()).await;
        let url = format!("{}/v1/echo/SENTINEL?forwardUpstream=true", server.http);
        assert_eq!(reqwest::get(url).await.unwrap().status(), 200);
        let request = EchoRequest {
            message: "SENTINEL".into(),
            forward_upstream: true,
        };
        let mut client = EchoServiceClient::new(server.channel());
        client.echo(request).await.unwrap();
    }
    exporter.shutdown().await;
    assert!(!collector.text().contains("SENTINEL"));

    let spans = collector.spans();
    let mut chains = Vec::new();
    for call in spans.iter().filter(|span| span.name.contains("/Inspect")) {
        let server = spans.iter().find(|s| s.span_id == call.parent_span_id);
        let upstream = spans.iter().find(|s| s.parent_span_id == call.span_id);
        // The mock upstream also has a server span with this name over gRPC, which has no child.
        if let (Some(server), Some(upstream)) = (server, upstream) {
            assert_eq!(server.trace_id, upstream.trace_id);
            let names = [server, call, upstream].map(|span| span.name.as_str());
            chains.push(names);
        }
    }
    chains.sort();
    let inspect = "pod.external.upstream.v1.UpstreamService/Inspect";
    let echo = "pod.api.echo.v1.EchoService/Echo";
    let (get, post) = ("GET /v1/echo/{message}", "POST /v1/upstream/inspect");
    assert_eq!(
        chains,
        [
            [get, inspect, post],
            [get, inspect, inspect],
            [echo, inspect, post],
            [echo, inspect, inspect],
        ]
    );
    let echo = spans.iter().find(|span| span.name == echo).unwrap();
    assert_eq!(
        attributes(&echo.attributes),
        [
            "rpc.method=pod.api.echo.v1.EchoService/Echo",
            "rpc.status_code=OK"
        ]
    );
}
