//! Request metadata reaches the upstream for every combination of transports.

use crate::support::{app, grpc_request, Running};
use axum::{extract::Request, http::HeaderMap};
use pod_core::TransportKind;
use serde_json::{json, Value};
use service::{config::ExternalConfig, externals::upstream::UpstreamAdapter, mock_upstream};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tonic::service::Routes;
use tower::util::MapRequestLayer;

const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";
const TRACEPARENT: &str = "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01";

/// Start the real mock upstream and record the headers of each request it receives.
async fn recorded_upstream() -> (Running, Arc<Mutex<Vec<HeaderMap>>>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    let record = MapRequestLayer::new(move |request: Request| {
        sink.lock().unwrap().push(request.headers().clone());
        request
    });
    let mut app = mock_upstream::app("mock-upstream");
    app.http = app.http.layer(record.clone());
    app.grpc = Routes::from(app.grpc.into_axum_router().layer(record));
    (Running::start(app).await, received)
}

/// The same trace and flags, but a span of this service.
#[track_caller]
fn assert_continues(traceparent: &str, caller: &str) {
    assert_eq!(traceparent.len(), caller.len());
    assert_eq!(traceparent[..36], caller[..36]);
    assert_ne!(traceparent[36..52], caller[36..52]);
    assert_eq!(traceparent[52..], caller[52..]);
}

async fn service_calling(transport: TransportKind, upstream: &Running) -> Running {
    let config = ExternalConfig {
        transport,
        endpoint: match transport {
            TransportKind::Http => upstream.http.clone(),
            TransportKind::Grpc => upstream.grpc.clone(),
        },
        timeout: Duration::from_secs(5),
    };
    let adapter = UpstreamAdapter::new("echo", &config).unwrap();
    Running::start(app(adapter)).await
}

#[tokio::test]
async fn metadata_reaches_the_upstream_over_every_transport_pair() {
    let (upstream, received) = recorded_upstream().await;
    for egress in [TransportKind::Http, TransportKind::Grpc] {
        let server = service_calling(egress, &upstream).await;
        for ingress in [TransportKind::Http, TransportKind::Grpc] {
            let case = format!("{ingress:?} to {egress:?}");
            let headers = [
                ("x-request-id", case.replace(' ', "-")),
                ("traceparent", TRACEPARENT.into()),
                ("x-caller-service", "tester".into()),
                ("x-actor-id", "u1".into()),
                ("x-tenant-id", "t1".into()),
                ("x-actor-roles", "admin,dev".into()),
                ("x-baggage-env", "local".into()),
                ("authorization", "Bearer secret".into()),
            ];
            let answer: Value = match ingress {
                TransportKind::Http => {
                    let mut request = reqwest::Client::new()
                        .post(format!("{}/v1/echo", server.http))
                        .json(&json!({ "message": "hi", "forwardUpstream": true }));
                    for (name, value) in &headers {
                        request = request.header(*name, value);
                    }
                    let response = request.send().await.unwrap();
                    assert_eq!(response.status(), 200, "{case}");
                    response.json().await.unwrap()
                }
                TransportKind::Grpc => {
                    let headers: Vec<_> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
                    let request = grpc_request("hi", true, &headers);
                    let response = server.echo_client().echo(request).await.unwrap();
                    serde_json::to_value(response.into_inner()).unwrap()
                }
            };
            assert_eq!(
                answer,
                json!({
                    "message": "hi",
                    "requestId": headers[0].1,
                    "traceId": TRACE_ID,
                    // The upstream was called by this service, not by our caller.
                    "callerService": "echo",
                }),
                "{case}"
            );

            let received = std::mem::take(&mut *received.lock().unwrap());
            assert_eq!(received.len(), 1, "{case}");
            let traceparent = received[0]["traceparent"].to_str().unwrap();
            assert_continues(traceparent, TRACEPARENT);
            for (name, value) in headers.iter().filter(|(name, _)| *name != "traceparent") {
                let actual = received[0].get(*name).map(|value| value.to_str().unwrap());
                let expected = match *name {
                    "x-caller-service" => Some("echo"),
                    "authorization" | "x-actor-id" | "x-tenant-id" | "x-actor-roles" => None,
                    _ => Some(value.as_str()),
                };
                assert_eq!(actual, expected, "{case}: {name}");
            }
            let sent_over_grpc = received[0]["content-type"] == "application/grpc";
            assert_eq!(sent_over_grpc, egress == TransportKind::Grpc, "{case}");
        }
    }
}

#[tokio::test]
async fn an_unreachable_upstream_is_reported_without_details() {
    let (upstream, _) = recorded_upstream().await;
    let http = service_calling(TransportKind::Http, &upstream).await;
    let grpc = service_calling(TransportKind::Grpc, &upstream).await;
    upstream.shutdown.cancel();
    upstream.finished.await.unwrap().unwrap();
    for server in [http, grpc] {
        let response = reqwest::Client::new()
            .get(format!("{}/v1/echo/hi?forwardUpstream=true", server.http))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 502);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["message"], "upstream unavailable");
    }
}
