use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response};
use http_body::Frame;
use http_body_util::{BodyExt, Full, StreamBody};
use pod_core::{AppError, RequestLayer, RequestMeta, TransportKind};
use std::{
    convert::Infallible,
    io::{self, Write},
    sync::{Arc, Mutex},
};
use tower::{service_fn, Layer, ServiceExt};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn logs_context_causes_and_all_completion_modes() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let run_http = RequestLayer::new(TransportKind::Http, "test").layer(service_fn(
        |req: Request<()>| async move {
            assert_eq!(
                req.extensions().get::<RequestMeta>().unwrap().request_id,
                "req-123"
            );
            tracing::info!("nested event");
            pod_core::logging::log_error(&AppError::internal(io::Error::other("root cause")));
            Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
        },
    ));
    let response = run_http
        .oneshot(
            Request::builder()
                .uri("/v1/secret?password=hidden")
                .header("x-request-id", "req-123")
                .header("authorization", "top-secret-token")
                .body(())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["x-request-id"], "req-123");
    response.into_body().collect().await.unwrap();
    for mode in ["success", "header", "trailer", "drop"] {
        let service = RequestLayer::new(TransportKind::Grpc, "test").layer(service_fn(
            move |_req: Request<()>| async move {
                let mut trailers = HeaderMap::new();
                trailers.insert(
                    "grpc-status",
                    HeaderValue::from_static(if mode == "trailer" { "7" } else { "0" }),
                );
                let frames = futures_util::stream::iter(vec![Ok::<_, Infallible>(
                    Frame::<Bytes>::trailers(trailers),
                )]);
                let mut response = Response::new(StreamBody::new(frames));
                if mode == "header" {
                    response
                        .headers_mut()
                        .insert("grpc-status", HeaderValue::from_static("13"));
                }
                Ok::<_, Infallible>(response)
            },
        ));
        let response = service
            .oneshot(
                Request::builder()
                    .uri("/api.Service/Method")
                    .body(())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.headers().contains_key("x-request-id"));
        if mode == "drop" {
            drop(response);
        } else {
            response.into_body().collect().await.unwrap();
        }
    }
    let output = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!output.contains("top-secret-token"));
    assert!(!output.contains("password=hidden"));
    let logs: Vec<serde_json::Value> = output
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let nested = logs
        .iter()
        .find(|v| v["fields"]["message"] == "nested event")
        .unwrap();
    assert_eq!(nested["span"]["request_id"], "req-123");
    assert!(nested["span"]["trace_id"].as_str().unwrap().len() == 32);
    assert!(output.contains("root cause"));
    let statuses: Vec<_> = logs
        .iter()
        .filter(|v| v["fields"]["message"] == "request completed")
        .map(|v| v["fields"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["200", "0", "13", "7", "cancelled"]);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_pending_handler_logs_one_cancellation() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = RequestLayer::new(TransportKind::Http, "test").layer(service_fn(
        |_req: Request<()>| async move {
            std::future::pending::<Result<Response<Full<Bytes>>, Infallible>>().await
        },
    ));
    let mut future = Box::pin(service.oneshot(Request::new(())));
    assert!(futures_util::poll!(future.as_mut()).is_pending());
    drop(future);
    let output = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let events: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let completions: Vec<_> = events
        .iter()
        .filter(|event| event["fields"]["message"] == "request completed")
        .collect();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0]["fields"]["status"], "cancelled");
}

#[tokio::test(flavor = "current_thread")]
async fn handler_records_route_template_on_json_request_span() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = RequestLayer::new(TransportKind::Http, "test").layer(service_fn(
        |_req: Request<()>| async move {
            pod_core::record_http_operation("GET /v1/greetings/{name}");
            Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
        },
    ));
    service
        .oneshot(
            Request::builder()
                .uri("/v1/greetings/private?secret=value")
                .body(())
                .unwrap(),
        )
        .await
        .unwrap();
    let output = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let event: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(event["span"]["operation"], "GET /v1/greetings/{name}");
    assert!(!output.contains("private"));
    assert!(!output.contains("secret=value"));
}
