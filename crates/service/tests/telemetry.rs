//! What is exported for requests and outgoing calls. One test, because the process has one exporter.

mod collector;
mod support;

use collector::{attributes, Collector};
use opentelemetry_proto::tonic::trace::v1::{span::SpanKind, status::StatusCode, Span};
use pod_core::{
    client::{call, ClientConfig, HttpClient, Method},
    telemetry, AppError, RequestLayer, RequestMeta, TransportKind,
};
use std::{convert::Infallible, time::Duration};
use support::{app, reply, request, Probe, ProbeReply, Running};
use tonic_health::pb::{health_client::HealthClient, HealthCheckRequest};
use tower::{service_fn, Layer, ServiceExt};

const UPSTREAM: &str = "test.Upstream/Call";

/// Call the probe of the other server, as the generated clients do.
async fn call_probe(
    meta: &RequestMeta,
    transport: TransportKind,
    endpoint: String,
    probe: Probe,
) -> pod_core::Result<ProbeReply> {
    let config = ClientConfig {
        endpoint,
        timeout: Duration::from_secs(5),
        service_name: "test".into(),
    };
    call(meta, UPSTREAM, |meta| async move {
        match transport {
            TransportKind::Http => {
                let client = HttpClient::new(&config)?;
                let request = client.request(&meta, Method::POST, "/probe");
                request.json(&probe)?.send().await
            }
            TransportKind::Grpc => {
                let mut client = support::Client::new(config.grpc_channel()?);
                let request = config.grpc_request(&meta, probe);
                config.grpc_call(client.call(request)).await
            }
        }
    })
    .await
}

/// A server that calls `upstream` over the given transport.
async fn service(transport: TransportKind, upstream: &Running) -> Running {
    let endpoint = match transport {
        TransportKind::Http => upstream.http.clone(),
        TransportKind::Grpc => upstream.grpc.clone(),
    };
    Running::start(app(move |meta, probe| {
        let endpoint = endpoint.clone();
        async move { call_probe(&meta, transport, endpoint, probe).await }
    }))
    .await
}

/// Send a probe and return the trace ID that the upstream saw, unless the call failed.
async fn send(
    server: &Running,
    transport: TransportKind,
    message: &str,
    traceparent: Option<&str>,
) -> Option<String> {
    let mut headers = vec![("x-request-id", "SENTINEL-id")];
    headers.extend(traceparent.map(|value| ("traceparent", value)));
    match transport {
        TransportKind::Http => {
            let mut request = reqwest::Client::new()
                .post(format!("{}/probe?q=SENTINEL-query", server.http))
                .json(&serde_json::json!({ "message": message }));
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.send().await.unwrap();
            let response = response.error_for_status().ok()?;
            Some(response.json::<ProbeReply>().await.unwrap().trace_id)
        }
        TransportKind::Grpc => {
            let response = server.client().call(request(message, &headers)).await;
            Some(response.ok()?.into_inner().trace_id)
        }
    }
}

fn trace_id(span: &Span) -> String {
    span.trace_id.iter().map(|b| format!("{b:02x}")).collect()
}

fn children<'a>(spans: &'a [Span], parent: &'a [u8]) -> Vec<&'a Span> {
    let children = spans.iter().filter(|span| span.parent_span_id == parent);
    children.collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_calls_are_exported_without_their_values() {
    let collector = Collector::start().await;
    let exporter = telemetry::init(&collector.endpoint, "test").unwrap();
    let upstream = Running::start(app(|meta, probe| async move {
        match probe.message.as_str() {
            "SENTINEL-fail" => {
                Err(AppError::invalid_argument("SENTINEL-text").with_detail("SENTINEL-field", "x"))
            }
            "SENTINEL-panic" => panic!("SENTINEL-panic-text"),
            _ => Ok(reply(meta, probe)),
        }
    }))
    .await;

    let transports = [TransportKind::Http, TransportKind::Grpc];
    let mut cases = Vec::new();
    for egress in transports {
        let server = service(egress, &upstream).await;
        for ingress in transports {
            let trace = format!("{:032x}", cases.len() + 1);
            let sampled = format!("00-{trace}-00000000000000aa-01");
            let seen = send(&server, ingress, "SENTINEL-body", Some(&sampled)).await;
            assert_eq!(seen.as_ref(), Some(&trace));
            cases.push((ingress, egress, trace));

            let ignored = format!("00-{:032x}-00000000000000aa-00", 0xdead);
            let seen = send(&server, ingress, "SENTINEL-body", Some(&ignored)).await;
            assert_eq!(seen, Some(format!("{:032x}", 0xdead)));

            let invalid = Some("00-SENTINEL");
            let root = send(&server, ingress, "SENTINEL-body", invalid).await;
            cases.push((ingress, egress, root.unwrap()));

            for message in ["SENTINEL-fail", "SENTINEL-panic"] {
                assert_eq!(send(&server, ingress, message, None).await, None);
            }
        }
    }

    // Unknown paths and methods, and a request whose caller gives up.
    let client = reqwest::Client::new();
    for (method, path) in [("SENTINEL", "/probe"), ("GET", "/SENTINEL-path")] {
        let method = method.parse().unwrap();
        let request = client.request(method, format!("{}{path}", upstream.http));
        request.send().await.unwrap();
    }
    let grpc = reqwest::Client::builder().http2_prior_knowledge();
    let grpc = grpc.build().unwrap();
    for path in ["/SENTINEL.Service/Call", "/grpc.health.v1.Health/SENTINEL"] {
        let request = grpc.post(format!("{}{path}", upstream.grpc));
        let request = request.header("content-type", "application/grpc");
        request.send().await.unwrap();
    }
    let stuck = Running::start(app(|_, _| std::future::pending())).await;
    let request = client.post(format!("{}/probe", stuck.http));
    let request = request.json(&serde_json::json!({ "message": "x" }));
    let request = request.timeout(Duration::from_millis(200));
    request.send().await.unwrap_err();
    // The server notices it a little later.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Requests that take longer than the limit.
    let mut slow = app(|_, _| std::future::pending());
    slow.set_request_timeout(Duration::from_millis(50));
    let slow = Running::start(slow).await;
    for transport in transports {
        assert_eq!(send(&slow, transport, "SENTINEL-slow", None).await, None);
    }

    // An application may have a package that begins like those of health and reflection.
    let paths = [
        "grpc.inventory.v1.Inventory/Get",
        "grpc.health.v1.Health/Check",
        "grpc.reflection.v1.ServerReflection/ServerReflectionInfo",
    ];
    let layer = RequestLayer::new(TransportKind::Grpc, "test");
    let layer = layer.with_grpc_methods(paths.map(String::from).into());
    let ok = layer.layer(service_fn(|_| async {
        Ok::<_, Infallible>(tonic::Status::ok("").into_http::<tonic::body::Body>())
    }));
    for path in paths {
        let request = axum::http::Request::get(format!("/{path}"));
        ok.clone().oneshot(request.body(()).unwrap()).await.unwrap();
    }

    // Probes.
    for path in ["/healthz", "/readyz"] {
        let response = reqwest::get(format!("{}{path}", upstream.http)).await;
        assert_eq!(response.unwrap().status(), 200);
    }
    let mut health = HealthClient::new(upstream.channel());
    health.check(HealthCheckRequest::default()).await.unwrap();

    exporter.shutdown().await;
    let text = collector.text();
    assert!(!text.contains("SENTINEL"), "{text}");

    let spans = collector.spans();
    for (ingress, egress, trace) in cases {
        let case = format!("{ingress:?} to {egress:?} in {trace}");
        let spans = spans.iter().filter(|span| trace_id(span) == trace);
        let spans: Vec<_> = spans.cloned().collect();
        assert_eq!(spans.len(), 3, "{case}");
        let caller: &[u8] = if trace.starts_with("0000") {
            &[0, 0, 0, 0, 0, 0, 0, 0xaa]
        } else {
            &[]
        };
        let [server] = children(&spans, caller)[..] else {
            panic!("{case}: {spans:?}");
        };
        let [call] = children(&spans, &server.span_id)[..] else {
            panic!("{case}: {spans:?}");
        };
        let [upstream] = children(&spans, &call.span_id)[..] else {
            panic!("{case}: {spans:?}");
        };
        assert_eq!(call.kind(), SpanKind::Client);
        assert_eq!(call.name, UPSTREAM);
        for (span, transport) in [(server, ingress), (upstream, egress)] {
            assert_eq!(span.kind(), SpanKind::Server);
            let (name, expected) = match transport {
                TransportKind::Http => (
                    "POST /probe",
                    vec![
                        "http.request.method=POST",
                        "http.response.status_code=200",
                        "http.route=/probe",
                    ],
                ),
                // The fixture is not in the descriptors.
                TransportKind::Grpc => (
                    "unmatched",
                    vec!["rpc.method=unmatched", "rpc.status_code=OK"],
                ),
            };
            assert_eq!(span.name, name, "{case}");
            assert_eq!(attributes(&span.attributes), expected, "{case}");
        }
    }
    assert!(!spans.iter().any(|span| trace_id(span).ends_with("dead")));
    for probe in ["healthz", "readyz", "grpc.health", "grpc.reflection"] {
        assert!(!spans.iter().any(|span| span.name.contains(probe)));
    }
    assert!(spans.iter().any(|span| span.name == paths[0]));
    let failed = |span: &&Span| {
        let status = span.status.as_ref().unwrap();
        assert_eq!(status.message, "");
        status.code() == StatusCode::Error
    };
    assert!(spans.iter().filter(failed).count() > 0);

    let points = collector.points();
    let count = |name: &str, attributes: &[&str]| {
        let point = points
            .iter()
            .find(|(n, a, _)| n == name && a == attributes)
            .unwrap_or_else(|| panic!("no {name} with {attributes:?} in {points:#?}"));
        point.2
    };
    let (http, grpc) = ("http.server.request.duration", "rpc.server.call.duration");
    let calls = "rpc.client.call.duration";
    let method = format!("rpc.method={UPSTREAM}");
    // Three successes and two failures for each of the four pairs, whether sampled or not.
    assert_eq!(count(calls, &[&method, "rpc.status_code=OK"]), 12);
    for code in ["INVALID_ARGUMENT", "UNAVAILABLE"] {
        let (error, status) = (
            format!("error.type={code}"),
            format!("rpc.status_code={code}"),
        );
        assert_eq!(count(calls, &[&error, &method, &status]), 4);
    }
    // As a server and as an upstream.
    let ok = "http.response.status_code=200";
    let post = "http.request.method=POST";
    assert_eq!(count(http, &[post, ok, "http.route=/probe"]), 12);
    for (method, status, route) in [
        ("_OTHER", 405, "/probe"),
        ("GET", 404, "unmatched"),
        ("GET", 200, "/healthz"),
        ("GET", 200, "/readyz"),
    ] {
        let method = format!("http.request.method={method}");
        let status = format!("http.response.status_code={status}");
        let route = format!("http.route={route}");
        assert_eq!(count(http, &[&method, &status, &route]), 1);
    }
    let cancelled = ["error.type=cancelled", post, "http.route=/probe"];
    assert_eq!(count(http, &cancelled), 1);
    let slow = [
        "error.type=504",
        post,
        "http.response.status_code=504",
        "http.route=/probe",
    ];
    assert_eq!(count(http, &slow), 1);
    let slow = [
        "error.type=DEADLINE_EXCEEDED",
        "rpc.method=unmatched",
        "rpc.status_code=DEADLINE_EXCEEDED",
    ];
    assert_eq!(count(grpc, &slow), 1);
    let unknown = [
        "error.type=UNIMPLEMENTED",
        "rpc.method=unmatched",
        "rpc.status_code=UNIMPLEMENTED",
    ];
    assert_eq!(count(grpc, &unknown), 2);
    let health = [
        "rpc.method=grpc.health.v1.Health/Check",
        "rpc.status_code=OK",
    ];
    // One through the server, and one through the layer alone.
    assert_eq!(count(grpc, &health), 2);
}
