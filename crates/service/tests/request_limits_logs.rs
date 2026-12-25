use pod_core::{RequestMeta, Result};
use service::{
    domain::echo::{ObservedMeta, Upstream},
    transport::Listeners,
};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct Failing;
#[async_trait::async_trait]
impl Upstream for Failing {
    async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta> {
        if meta.baggage.get("kind").is_some_and(|kind| kind == "panic") {
            panic!("SENTINEL-private-panic");
        }
        std::future::pending().await
    }
}
#[tokio::test(flavor = "current_thread")]
async fn errors_have_one_safe_log_and_correct_completion() {
    let capture = Capture::default();
    let writer = capture.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish(),
    );
    pod_core::logging::install_panic_hook();
    let mut app = service::app_with("echo", Arc::new(Failing), vec![]);
    app.set_request_timeout(Duration::from_millis(20));
    let shutdown = app.shutdown.clone();
    let address = "127.0.0.1:0".parse().unwrap();
    let listeners = Listeners::bind(address, address).await.unwrap();
    let http = format!("http://{}", listeners.http_addr().unwrap());
    let grpc = format!("http://{}", listeners.grpc_addr().unwrap());
    let server = tokio::spawn(app.serve(listeners, Duration::from_secs(1)));
    let client = reqwest::Client::new();
    let grpc_client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    for (kind, code, grpc_code) in [("panic", 500, "13"), ("timeout", 504, "4")] {
        let id = format!("http-{kind}");
        let response = client
            .post(format!("{http}/v1/echo"))
            .header("x-request-id", &id)
            .header("x-baggage-kind", kind)
            .json(&serde_json::json!({"message":"x", "forwardUpstream":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), code);
        let id = format!("grpc-{kind}");
        let response = grpc_client
            .post(format!("{grpc}/pod.api.echo.v1.EchoService/Echo"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("x-request-id", &id)
            .header("x-baggage-kind", kind)
            .body(vec![0, 0, 0, 0, 5, 10, 1, b'x', 16, 1])
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()["grpc-status"], grpc_code);
    }
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("SENTINEL"), "{logs}");
    for (id, status) in [
        ("http-panic", "500"),
        ("grpc-panic", "13"),
        ("http-timeout", "504"),
        ("grpc-timeout", "4"),
    ] {
        let errors: Vec<_> = logs
            .lines()
            .filter(|line| line.contains(id) && line.contains("request error"))
            .collect();
        assert_eq!(errors.len(), 1, "{id}: {logs}");
        if id.contains("panic") {
            assert!(
                errors[0].contains("request_limits_logs.rs")
                    && errors[0].contains("line")
                    && errors[0].contains("\"error\":\"panic\""),
                "{}",
                errors[0]
            );
        }
        assert!(
            logs.lines().any(|line| line.contains(id)
                && line.contains("request completed")
                && line.contains(&format!("\"status\":\"{status}\""))),
            "{id}: {logs}"
        );
    }
    shutdown.cancel();
    server.await.unwrap().unwrap();
}
