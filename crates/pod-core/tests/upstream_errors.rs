//! What an upstream says in its errors must reach neither our callers nor our logs.

use pod_core::{
    client::{ClientConfig, HttpClient, Method},
    logging::log_error,
    AppError, ErrorBody, ErrorEnvelope, ErrorKind, FieldDetail, RequestMeta, TransportKind,
};
use std::{
    io::{self, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};
use tonic::{metadata::MetadataMap, Code, Status};

const SECRET: &str = "hunter2";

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

fn logs_of(action: impl FnOnce()) -> String {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, action);
    let logs = capture.0.lock().unwrap().clone();
    String::from_utf8(logs).unwrap()
}

/// Check everything that is derived from an upstream's error, and return its logged form.
#[track_caller]
fn assert_generic(error: AppError, kind: ErrorKind, message: &str) -> String {
    assert_eq!(error.kind, kind);
    let logs = logs_of(|| log_error(&error));
    let debug = format!("{error:?}");
    let envelope = error.envelope("r-1");
    assert_eq!(envelope.error.message, message);
    assert!(envelope.error.details.is_empty());
    let envelope = serde_json::to_string(&envelope).unwrap();
    let status = Status::from(error);
    assert_eq!(status.message(), message);
    for text in [&logs, &debug, &envelope, &format!("{status:?}")] {
        assert!(!text.contains(SECRET), "{kind:?}: {text}");
    }
    logs
}

#[test]
fn http_errors_are_generic() {
    for (status, code, kind, message) in [
        (400, "", ErrorKind::InvalidArgument, "invalid argument"),
        (
            401,
            "",
            ErrorKind::UpstreamUnavailable,
            "upstream unavailable",
        ),
        (404, "", ErrorKind::NotFound, "not found"),
        (409, "", ErrorKind::AlreadyExists, "already exists"),
        (409, "CONFLICT", ErrorKind::Conflict, "conflict"),
        (429, "", ErrorKind::RateLimited, "rate limited"),
        (
            500,
            "",
            ErrorKind::UpstreamUnavailable,
            "upstream unavailable",
        ),
        (504, "", ErrorKind::Timeout, "request timed out"),
    ] {
        let envelope = ErrorEnvelope {
            error: ErrorBody {
                code: code.into(),
                message: SECRET.into(),
                request_id: SECRET.into(),
                details: vec![FieldDetail {
                    field: SECRET.into(),
                    message: SECRET.into(),
                }],
            },
        };
        let error = AppError::from_http(status.try_into().unwrap(), Some(envelope));
        let logs = assert_generic(error, kind, message);
        assert!(
            logs.contains(&format!("upstream HTTP status {status}")),
            "{logs}"
        );
    }
}

fn status(code: Code) -> Status {
    let mut metadata = MetadataMap::new();
    metadata.insert("x-secret", SECRET.parse().unwrap());
    Status::with_details_and_metadata(code, SECRET, SECRET.into(), metadata)
}

#[test]
fn grpc_errors_are_generic() {
    for (code, kind, message) in [
        (
            Code::InvalidArgument,
            ErrorKind::InvalidArgument,
            "invalid argument",
        ),
        (Code::NotFound, ErrorKind::NotFound, "not found"),
        (
            Code::AlreadyExists,
            ErrorKind::AlreadyExists,
            "already exists",
        ),
        (Code::Aborted, ErrorKind::Conflict, "conflict"),
        (
            Code::ResourceExhausted,
            ErrorKind::RateLimited,
            "rate limited",
        ),
        (
            Code::DeadlineExceeded,
            ErrorKind::Timeout,
            "request timed out",
        ),
        (
            Code::Unauthenticated,
            ErrorKind::UpstreamUnavailable,
            "upstream unavailable",
        ),
        (
            Code::Internal,
            ErrorKind::UpstreamUnavailable,
            "upstream unavailable",
        ),
    ] {
        let logs = assert_generic(status(code).into(), kind, message);
        assert!(
            logs.contains(&format!("upstream gRPC status {code:?}")),
            "{logs}"
        );
    }
}

#[tokio::test]
async fn a_late_cancellation_is_generic() {
    let config = ClientConfig {
        endpoint: "http://127.0.0.1:1".into(),
        timeout: Duration::from_millis(20),
        service_name: "test".into(),
    };
    // Blocking makes the status win the race against our own timer.
    let call = config.grpc_call::<()>(async {
        std::thread::sleep(Duration::from_millis(40));
        Err(status(Code::Cancelled))
    });
    let error = call.await.unwrap_err();
    let logs = assert_generic(error, ErrorKind::Timeout, "request timed out");
    assert!(logs.contains("upstream gRPC status Cancelled"), "{logs}");
}

#[derive(Debug, serde::Deserialize)]
struct Answer {
    #[allow(dead_code)]
    count: u32,
}

#[tokio::test]
async fn an_unusable_http_answer_is_generic() {
    let wrong_type = format!("{{\n  \"count\": \"{SECRET}\"}}");
    let not_json = format!("{{\"count\": {SECRET}}}");
    let truncated = format!("{{\"{SECRET}\": 1");
    for (body, category, line) in [
        (wrong_type, "data", 2),
        (not_json, "syntax", 1),
        (truncated, "eof", 1),
    ] {
        let expected = serde_json::from_str::<Answer>(&body).unwrap_err();
        assert_eq!(expected.line(), line);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {length}\r\n\r\n{body}"
            )
            .unwrap();
        });
        let client = HttpClient::new(&ClientConfig {
            endpoint,
            timeout: Duration::from_secs(10),
            service_name: "test".into(),
        })
        .unwrap();
        let meta = RequestMeta::from_headers(&http::HeaderMap::new(), TransportKind::Http);
        let error = client
            .request(&meta, Method::GET, "/")
            .send::<Answer>()
            .await
            .unwrap_err();
        server.join().unwrap();
        let logs = assert_generic(
            error,
            ErrorKind::UpstreamUnavailable,
            "upstream unavailable",
        );
        let position = format!(
            "{category} error at line {line} column {}",
            expected.column()
        );
        for expected in [position.as_str(), "HTTP status 200"] {
            assert!(logs.contains(expected), "missing `{expected}` in: {logs}");
        }
    }
}
