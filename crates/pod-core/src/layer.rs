use crate::{
    telemetry::{self, Measurement},
    RequestMeta, TransportKind,
};
use http::{Request, Response};
use http_body::{Body, Frame, SizeHint};
use pin_project_lite::pin_project;
use std::{
    collections::HashSet,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Instant,
};
use tower_layer::Layer;
use tower_service::Service;
use tracing::{Instrument, Span};

/// Record a generated, static HTTP route template on the active request span.
pub fn record_http_operation(operation: &'static str) {
    Span::current().record("operation", operation);
}

#[derive(Clone)]
pub struct RequestLayer {
    transport: TransportKind,
    service: String,
    grpc_methods: Arc<HashSet<String>>,
}
impl RequestLayer {
    pub fn new(transport: TransportKind, service: impl Into<String>) -> Self {
        Self {
            transport,
            service: service.into(),
            grpc_methods: Arc::default(),
        }
    }

    /// Set the gRPC methods, such as `package.Service/Method`, that telemetry may name. It reports
    /// all others as `unmatched`, because callers can send any path.
    pub fn with_grpc_methods(mut self, methods: HashSet<String>) -> Self {
        self.grpc_methods = methods.into();
        self
    }
}
impl<S> Layer<S> for RequestLayer {
    type Service = RequestService<S>;
    fn layer(&self, inner: S) -> Self::Service {
        RequestService {
            inner,
            layer: self.clone(),
        }
    }
}
#[derive(Clone)]
pub struct RequestService<S> {
    inner: S,
    layer: RequestLayer,
}
impl<S, B, R> Service<Request<B>> for RequestService<S>
where
    S: Service<Request<B>, Response = Response<R>> + Send,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    R: Body + Send + 'static,
    B: Send + 'static,
{
    type Response = Response<LoggedBody<R>>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }
    fn call(&mut self, mut request: Request<B>) -> Self::Future {
        let mut meta = RequestMeta::from_headers(request.headers(), self.layer.transport);
        let measurement = telemetry::incoming(&request, &self.layer.grpc_methods, &mut meta);
        let operation = if self.layer.transport == TransportKind::Grpc {
            request.uri().path().to_owned()
        } else {
            request.method().to_string()
        };
        let span = tracing::info_span!("request", service = %self.layer.service, transport = ?self.layer.transport, request_id = %meta.request_id, trace_id = %meta.trace_id, caller_service = meta.caller_service.as_deref().unwrap_or(""), actor_id = tracing::field::Empty, operation = %operation);
        request.extensions_mut().insert(meta.clone());
        let started = Instant::now();
        let future = {
            let _guard = span.enter();
            self.inner.call(request)
        };
        let transport = self.layer.transport;
        let mut state = Completion {
            span: span.clone(),
            started,
            status: None,
            done: false,
            transport,
            measurement,
        };
        Box::pin(async move {
            match future.instrument(span.clone()).await {
                Ok(mut response) => {
                    if let Ok(value) = meta.request_id.parse() {
                        response.headers_mut().insert("x-request-id", value);
                    }
                    let status = if transport == TransportKind::Grpc {
                        response
                            .headers()
                            .get("grpc-status")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned)
                    } else {
                        Some(response.status().as_u16().to_string())
                    };
                    let (parts, body) = response.into_parts();
                    state.status = status;
                    if transport == TransportKind::Http || state.status.is_some() {
                        state.complete(None);
                    }
                    Ok(Response::from_parts(
                        parts,
                        LoggedBody { inner: body, state },
                    ))
                }
                Err(error) => {
                    state.complete(Some("error".into()));
                    Err(error)
                }
            }
        })
    }
}
struct Completion {
    span: Span,
    started: Instant,
    status: Option<String>,
    done: bool,
    transport: TransportKind,
    measurement: Option<Measurement>,
}
impl Completion {
    fn complete(&mut self, status: Option<String>) {
        if !self.done {
            let _guard = self.span.enter();
            let status = status
                .or_else(|| self.status.clone())
                .unwrap_or_else(|| "unknown".into());
            tracing::info!(latency_ms = self.started.elapsed().as_millis() as u64, status = %status, "request completed");
            if let Some(measurement) = self.measurement.take() {
                measurement.finish_request(self.transport, &status);
            }
            self.done = true;
        }
    }
}
impl Drop for Completion {
    fn drop(&mut self) {
        if !self.done {
            self.complete(Some("cancelled".into()));
        }
    }
}
pin_project! { pub struct LoggedBody<B> { #[pin] inner: B, state: Completion } }
impl<B: Body> Body for LoggedBody<B> {
    type Data = B::Data;
    type Error = B::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.project();
        let _guard = this.state.span.clone().entered();
        match this.inner.poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(trailers) = frame.trailers_ref() {
                    let status = trailers
                        .get("grpc-status")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    this.state.complete(status);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(None) => {
                if this.state.transport == TransportKind::Grpc {
                    this.state.complete(None);
                }
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(e))) => {
                this.state.complete(Some("error".into()));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
