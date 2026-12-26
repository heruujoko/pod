use pod_core::{
    client::{ClientConfig, HttpClient, Method},
    ErrorKind, RequestMeta, Result, TransportKind,
};
use std::{
    error::Error,
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};
use tonic::Status;

#[tokio::test]
async fn cancelled_status_is_a_timeout_only_after_the_deadline() {
    let config = ClientConfig {
        endpoint: "http://127.0.0.1:1".into(),
        timeout: Duration::from_millis(20),
        service_name: "test".into(),
    };
    let early = config.grpc_call::<()>(async { Err(Status::cancelled("by upstream")) });
    assert_eq!(
        early.await.unwrap_err().kind,
        ErrorKind::UpstreamUnavailable
    );

    // Blocking makes Tonic's result win the race against our own timer.
    let late = config.grpc_call::<()>(async {
        std::thread::sleep(Duration::from_millis(40));
        Err(Status::cancelled("Timeout expired"))
    });
    assert_eq!(late.await.unwrap_err().kind, ErrorKind::Timeout);
}

/// Call an upstream that answers with a JSON string whose encoded body is `size` bytes long, and
/// return the length of the decoded string.
async fn fetch(status: &str, size: usize, with_length: bool) -> Result<usize> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let length = if with_length {
        format!("content-length: {size}\r\n")
    } else {
        String::new()
    };
    let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\n{length}\r\n");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        // The client hangs up early when it refuses the body.
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|()| stream.write_all(format!("\"{}\"", "a".repeat(size - 2)).as_bytes()));
    });
    let client = HttpClient::new(&ClientConfig {
        endpoint,
        timeout: Duration::from_secs(10),
        service_name: "test".into(),
    })?;
    let meta = RequestMeta::from_headers(&http::HeaderMap::new(), TransportKind::Http);
    let result = client
        .request(&meta, Method::GET, "/")
        .send::<String>()
        .await;
    server.join().unwrap();
    result.map(|body| body.len())
}

#[tokio::test]
async fn http_response_bodies_are_limited() {
    const LIMIT: usize = 4 * 1024 * 1024;
    for with_length in [true, false] {
        let decoded = fetch("200 OK", LIMIT, with_length).await.unwrap();
        assert_eq!(decoded, LIMIT - 2);

        for status in ["200 OK", "400 Bad Request"] {
            let error = fetch(status, LIMIT + 1, with_length).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::UpstreamUnavailable, "{status}");
            let cause = error.source().unwrap().to_string();
            assert!(cause.contains("exceeds 4194304 bytes"), "{cause}");
        }
    }
}

#[tokio::test]
async fn an_https_endpoint_requires_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut start = [0; 2];
        stream.read_exact(&mut start).unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        // Closing with unread data could reset the connection before the client reads the answer.
        let _ = stream.read_to_end(&mut Vec::new());
        start
    });
    let client = HttpClient::new(&ClientConfig {
        endpoint,
        timeout: Duration::from_secs(10),
        service_name: "test".into(),
    })
    .unwrap();
    let meta = RequestMeta::from_headers(&http::HeaderMap::new(), TransportKind::Http);
    let call = client.request(&meta, Method::GET, "/").send::<String>();
    let error = call.await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::UpstreamUnavailable);
    // The record type and major version of a TLS handshake.
    assert_eq!(server.join().unwrap(), [22, 3]);
}
