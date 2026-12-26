//! A peer can close an HTTP/2 connection with a text of its own, the debug data of GOAWAY. It must reach
//! neither the log line of the failed call nor, through a plain `LOG_LEVEL`, the logs of libraries.

use pod_core::{client::ClientConfig, logging, AppError, RequestMeta, TransportKind};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    time::Duration,
};
use tower::{Service, ServiceExt};

const CHILD: &str = "POD_GOAWAY_LOGS_CHILD";
const SECRET: &str = "hunter2";

/// When the upstream sends GOAWAY.
#[derive(Clone, Copy)]
enum Goaway {
    OnConnect,
    AfterRequest,
    AfterResponseHeaders,
}

fn frame(kind: u8, flags: u8, stream: u8, payload: &[u8]) -> Vec<u8> {
    let length = payload.len() as u8;
    [&[0, 0, length, kind, flags, 0, 0, 0, stream], payload].concat()
}

fn serve(mut stream: TcpStream, goaway: Goaway) -> std::io::Result<()> {
    const HEADERS: u8 = 1;
    const SETTINGS: u8 = 4;
    const GOAWAY: u8 = 7;
    stream.write_all(&frame(SETTINGS, 0, 0, &[]))?;
    if !matches!(goaway, Goaway::OnConnect) {
        stream.read_exact(&mut [0; 24])?; // The connection preface.
        let mut head = [0; 9];
        while head[3] != HEADERS {
            stream.read_exact(&mut head)?;
            let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
            stream.read_exact(&mut vec![0; length as usize])?;
        }
    }
    if let Goaway::AfterResponseHeaders = goaway {
        // END_HEADERS, and the index of `:status: 200`.
        stream.write_all(&frame(HEADERS, 4, 1, &[0x88]))?;
    }
    // The last stream is 0, and the error is ENHANCE_YOUR_CALM.
    let payload = [&[0, 0, 0, 0, 0, 0, 0, 11], SECRET.as_bytes()].concat();
    stream.write_all(&frame(GOAWAY, 0, 0, &payload))?;
    // Until the client hangs up, so that nothing but GOAWAY ends the call.
    stream.read_to_end(&mut Vec::new()).map(|_| ())
}

/// Start an upstream, and return its endpoint.
fn upstream(goaway: Goaway) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = serve(stream.unwrap(), goaway);
        }
    });
    endpoint
}

fn config(endpoint: String) -> ClientConfig {
    ClientConfig {
        endpoint,
        timeout: Duration::from_secs(10),
        service_name: "test".into(),
    }
}

async fn call(endpoint: String) -> AppError {
    let config = config(endpoint);
    let meta = RequestMeta::from_headers(&http::HeaderMap::new(), TransportKind::Grpc);
    let mut client = tonic::client::Grpc::new(config.grpc_channel().unwrap());
    client.ready().await.unwrap();
    let call = client.unary(
        config.grpc_request(&meta, ()),
        http::uri::PathAndQuery::from_static("/a.B/C"),
        tonic_prost::ProstCodec::<(), ()>::default(),
    );
    config.grpc_call(call).await.unwrap_err()
}

async fn call_upstreams() {
    for goaway in [
        Goaway::OnConnect,
        Goaway::AfterRequest,
        Goaway::AfterResponseHeaders,
    ] {
        logging::log_error(&call(upstream(goaway)).await);
    }
    // Nothing listens on the client's port of an open connection, and no other program is given it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connection = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let endpoint = format!("http://{}", connection.local_addr().unwrap());
    logging::log_error(&call(endpoint).await);
}

#[tokio::test]
async fn debug_of_an_error_hides_the_text_of_goaway() {
    let config = config(upstream(Goaway::AfterRequest));
    let mut channel = config.grpc_channel().unwrap();
    let request = http::Request::new(tonic::body::Body::empty());
    let call = channel.ready().await.unwrap().call(request);
    let error = format!("{:?}", AppError::internal(call.await.unwrap_err()));
    assert!(error.contains("HTTP/2 error: ENHANCE_YOUR_CALM"), "{error}");
    assert!(!error.contains(SECRET), "{error}");
}

#[test]
fn the_text_of_goaway_is_not_logged() {
    if std::env::var_os(CHILD).is_some() {
        logging::init("test").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        return runtime.block_on(call_upstreams());
    }
    // Naming the library shows that it has the text to log.
    for (level, logged) in [
        ("info", false),
        ("debug", false),
        ("trace", false),
        ("info,h2=debug", true),
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_text_of_goaway_is_not_logged", "--nocapture"])
            .env(CHILD, "1")
            .env("LOG_FORMAT", "json")
            .env("LOG_LEVEL", level)
            .output()
            .unwrap();
        let logs = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{level}: {logs}{stderr}");
        assert_eq!(logs.contains(SECRET), logged, "{level}: {logs}");
        let errors: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("request error"))
            .collect();
        assert_eq!(errors.len(), 4, "{level}: {logs}");
        let reason = "HTTP/2 error: ENHANCE_YOUR_CALM";
        // On connect, the connection may close before it takes the request, which hides the reason.
        let causes = ["upstream gRPC status", reason, reason, "Connection refused"];
        for (line, cause) in errors.iter().zip(causes) {
            assert!(line.contains(cause), "{level}: {line}");
            assert!(!line.contains(SECRET), "{level}: {line}");
        }
    }
}
