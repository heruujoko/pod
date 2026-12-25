//! Enforce caller deadlines inside the request logging layer.
use axum::{
    body::Body,
    http::{Request, Response},
};
use futures_util::FutureExt;
use pod_core::{AppError, ErrorKind, RequestMeta, TransportKind};
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tower_layer::Layer;
use tower_service::Service;

#[derive(Clone)]
pub struct DeadlineLayer {
    transport: TransportKind,
    timeout: Arc<AtomicU64>,
}
impl DeadlineLayer {
    pub fn new(transport: TransportKind, timeout: Arc<AtomicU64>) -> Self {
        Self { transport, timeout }
    }
}
impl<S> Layer<S> for DeadlineLayer {
    type Service = Deadline<S>;
    fn layer(&self, inner: S) -> Self::Service {
        Deadline {
            inner,
            layer: self.clone(),
        }
    }
}
#[derive(Clone)]
pub struct Deadline<S> {
    inner: S,
    layer: DeadlineLayer,
}
impl<S, B, R> Service<Request<B>> for Deadline<S>
where
    S: Service<Request<B>, Response = Response<R>> + Send,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    R: axum::body::HttpBody<Data = axum::body::Bytes> + Send + 'static,
    R::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, S::Error>> + Send>>;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }
    fn call(&mut self, request: Request<B>) -> Self::Future {
        let transport = self.layer.transport;
        let request_id = request
            .extensions()
            .get::<RequestMeta>()
            .map(|meta| meta.request_id.clone())
            .unwrap_or_default();
        let limit = Duration::from_millis(self.layer.timeout.load(Ordering::Relaxed));
        let limit = if transport == TransportKind::Grpc {
            request
                .headers()
                .get("grpc-timeout")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_timeout)
                .map_or(limit, |caller| caller.min(limit))
        } else {
            limit
        };
        // Tonic calls its inner service before creating its own timer, then polls it first.
        let timer = tokio::time::sleep(limit);
        let future = std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.call(request)));
        Box::pin(async move {
            let outcome = match future {
                Ok(future) => tokio::select! {
                    biased;
                    result = AssertUnwindSafe(future).catch_unwind() => Some(result),
                    () = timer => None,
                },
                Err(panic) => Some(Err(panic)),
            };
            let kind = match outcome {
                Some(Ok(result)) => return result.map(|response| response.map(Body::new)),
                Some(Err(_)) => ErrorKind::Internal,
                None => ErrorKind::Timeout,
            };
            let error = AppError::new(kind, "");
            if kind == ErrorKind::Timeout {
                pod_core::logging::log_error(&error);
            }
            if transport == TransportKind::Grpc {
                Ok(tonic::Status::from(error).into_http::<Body>())
            } else {
                Ok(error.into_http_response(&request_id).map(Body::new))
            }
        })
    }
}

fn parse_timeout(value: &str) -> Option<Duration> {
    let (unit, digits) = value.as_bytes().split_last()?;
    if digits.is_empty() || digits.len() > 8 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    match unit {
        b'H' => Some(Duration::from_secs(n * 3600)),
        b'M' => Some(Duration::from_secs(n * 60)),
        b'S' => Some(Duration::from_secs(n)),
        b'm' => Some(Duration::from_millis(n)),
        b'u' => Some(Duration::from_micros(n)),
        b'n' => Some(Duration::from_nanos(n)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn timeout_starts_before_inner_call() {
        let inner = tower::service_fn(|_: Request<()>| {
            std::thread::sleep(Duration::from_millis(50));
            std::future::pending::<Result<Response<Body>, std::convert::Infallible>>()
        });
        let mut service =
            DeadlineLayer::new(TransportKind::Grpc, Arc::new(AtomicU64::new(10))).layer(inner);
        let future = service.call(Request::new(()));
        let response = tokio::time::timeout(Duration::from_millis(5), future)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.headers()["grpc-status"], "4");
    }
    #[test]
    fn timeout_syntax() {
        for (value, duration) in [
            ("1H", Duration::from_secs(3600)),
            ("2M", Duration::from_secs(120)),
            ("3S", Duration::from_secs(3)),
            ("4m", Duration::from_millis(4)),
            ("5u", Duration::from_micros(5)),
            ("6n", Duration::from_nanos(6)),
            ("0n", Duration::ZERO),
            ("99999999S", Duration::from_secs(99999999)),
        ] {
            assert_eq!(parse_timeout(value), Some(duration), "{value}");
        }
        for value in ["", "S", "+1S", "-1S", "1s", "123456789S", "1 S", "éS"] {
            assert_eq!(parse_timeout(value), None, "{value}");
        }
    }
}
