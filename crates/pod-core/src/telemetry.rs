//! Metrics and traces of requests and outgoing calls, exported with OTLP over gRPC.
//!
//! Without [`init`], nothing is measured and nothing runs in the background. Names follow the OpenTelemetry
//! semantic conventions. Attributes hold only fixed names and status codes, never values of a request or
//! texts of errors.

use crate::{
    client::grpc_endpoint, meta::caller_traceparent, AppError, RequestMeta, Result, TransportKind,
};
use axum::extract::MatchedPath;
use http::{Method, Request};
use opentelemetry::{
    metrics::{Histogram, MeterProvider},
    trace::{
        Span as _, SpanContext, SpanId, SpanKind, Status, TraceContextExt, TraceFlags, TraceId,
        TraceState, Tracer, TracerProvider,
    },
    Context, KeyValue,
};
use opentelemetry_otlp::{MetricExporter, SpanExporter, WithTonicConfig};
use opentelemetry_sdk::{
    error::OTelSdkResult,
    metrics::{data::ResourceMetrics, exporter::PushMetricExporter, SdkMeterProvider, Temporality},
    trace::{Sampler, SdkTracer, SdkTracerProvider, Span, SpanData},
    Resource,
};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};
use tonic::Code;

/// Limit for exporting what is left when the process stops.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
/// Limits for connecting to the collector and for its answer, equal to the default of OTLP.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// Stands for every path without a handler, because callers can send any path.
const UNMATCHED: &str = "unmatched";

/// The gRPC services of the runtime itself, which are measured but not traced.
pub const RUNTIME_GRPC_SERVICES: [&str; 2] = [
    "grpc.health.v1.Health",
    "grpc.reflection.v1.ServerReflection",
];

const HTTP_BUCKETS: [f64; 14] = [
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];
const RPC_BUCKETS: [f64; 18] = [
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0, 30.0, 60.0,
];

static TELEMETRY: OnceLock<Telemetry> = OnceLock::new();

struct Telemetry {
    tracer: SdkTracer,
    http_requests: Histogram<f64>,
    grpc_requests: Histogram<f64>,
    calls: Histogram<f64>,
}

/// Exports in the background until it is shut down.
pub struct Exporter {
    traces: SdkTracerProvider,
    metrics: SdkMeterProvider,
}

/// Start to export to the collector at `endpoint`, to which it connects in the background. Must be called
/// within a Tokio runtime, and only once.
pub fn init(endpoint: &str, service_name: &str) -> Result<Exporter> {
    let channel = grpc_endpoint(endpoint)?
        .connect_timeout(EXPORT_TIMEOUT)
        .timeout(EXPORT_TIMEOUT)
        .connect_lazy();
    let spans = SpanExporter::builder()
        .with_tonic()
        .with_channel(channel.clone())
        .build()
        .map_err(AppError::internal)?;
    let metrics = MetricExporter::builder()
        .with_tonic()
        .with_channel(channel)
        .build()
        .map_err(AppError::internal)?;
    let resource = Resource::builder()
        .with_service_name(service_name.to_owned())
        .build();
    let traces = SdkTracerProvider::builder()
        .with_resource(resource.clone())
        .with_sampler(Sampler::ParentBased(Box::new(Sampler::AlwaysOn)))
        .with_batch_exporter(Logged::new(spans, "traces"))
        .build();
    let metrics = SdkMeterProvider::builder()
        .with_resource(resource)
        .with_periodic_exporter(Logged::new(metrics, "metrics"))
        .build();
    let meter = metrics.meter("pod-core");
    let histogram = |name, buckets: &[f64]| {
        let histogram = meter.f64_histogram(name).with_unit("s");
        histogram.with_boundaries(buckets.to_vec()).build()
    };
    let telemetry = Telemetry {
        tracer: traces.tracer("pod-core"),
        http_requests: histogram("http.server.request.duration", &HTTP_BUCKETS),
        grpc_requests: histogram("rpc.server.call.duration", &RPC_BUCKETS),
        calls: histogram("rpc.client.call.duration", &RPC_BUCKETS),
    };
    TELEMETRY.set(telemetry).map_err(|_| {
        AppError::internal(std::io::Error::other("telemetry is already initialized"))
    })?;
    Ok(Exporter { traces, metrics })
}

impl Exporter {
    /// Export what is left, for at most one second.
    pub async fn shutdown(self) {
        let Self { traces, metrics } = self;
        // Both block, and the metrics ignore the timeout.
        let both = async {
            tokio::join!(
                tokio::task::spawn_blocking(move || traces.shutdown_with_timeout(SHUTDOWN_TIMEOUT)),
                tokio::task::spawn_blocking(move || metrics.shutdown()),
            )
        };
        let result = tokio::time::timeout(SHUTDOWN_TIMEOUT, both).await;
        if !matches!(result, Ok((Ok(Ok(())), Ok(Ok(()))))) {
            tracing::warn!("some telemetry was not exported before the process stopped");
        }
    }
}

/// Logs when exports start to fail, and when they work again. Leaves out the cause, which may contain
/// text from the collector.
#[derive(Debug)]
struct Logged<E> {
    exporter: E,
    signal: &'static str,
    failing: AtomicBool,
}

impl<E> Logged<E> {
    fn new(exporter: E, signal: &'static str) -> Self {
        Self {
            exporter,
            signal,
            failing: AtomicBool::new(false),
        }
    }

    fn log(&self, result: OTelSdkResult) -> OTelSdkResult {
        let signal = self.signal;
        let failed = result.is_err();
        match (self.failing.swap(failed, Ordering::Relaxed), failed) {
            (false, true) => tracing::warn!(signal, "cannot export telemetry"),
            (true, false) => tracing::info!(signal, "exporting telemetry works again"),
            _ => {}
        }
        result
    }
}

impl opentelemetry_sdk::trace::SpanExporter for Logged<SpanExporter> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        self.log(self.exporter.export(batch).await)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.exporter.set_resource(resource);
    }
}

impl PushMetricExporter for Logged<MetricExporter> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        self.log(self.exporter.export(metrics).await)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.exporter.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.exporter.temporality()
    }
}

/// One request or outgoing call. Counts as cancelled if it is dropped before it is finished.
pub(crate) struct Measurement {
    started: Instant,
    histogram: &'static Histogram<f64>,
    span: Option<Span>,
    /// Taken when it is finished.
    attributes: Option<Vec<KeyValue>>,
}

/// Start to measure a request. Its span becomes the trace context in `meta`.
pub(crate) fn incoming<B>(
    request: &Request<B>,
    grpc_methods: &HashSet<String>,
    meta: &mut RequestMeta,
) -> Option<Measurement> {
    let telemetry = TELEMETRY.get()?;
    let (histogram, name, attributes, traced) = match meta.transport {
        TransportKind::Http => {
            let route = request.extensions().get::<MatchedPath>();
            let route = route.map_or(UNMATCHED, MatchedPath::as_str);
            let method = known_method(request.method());
            (
                &telemetry.http_requests,
                format!("{method} {route}"),
                vec![
                    KeyValue::new("http.request.method", method),
                    KeyValue::new("http.route", route.to_owned()),
                ],
                !matches!(route, "/healthz" | "/readyz"),
            )
        }
        TransportKind::Grpc => {
            let method = request.uri().path();
            let method = method.strip_prefix('/').unwrap_or(method);
            let method = grpc_methods.get(method).map_or(UNMATCHED, String::as_str);
            (
                &telemetry.grpc_requests,
                method.to_owned(),
                vec![KeyValue::new("rpc.method", method.to_owned())],
                !method
                    .split_once('/')
                    .is_some_and(|(service, _)| RUNTIME_GRPC_SERVICES.contains(&service)),
            )
        }
    };
    let caller = caller_traceparent(request.headers());
    let parent = parent(caller.as_deref(), true);
    let span =
        traced.then(|| telemetry.start_span(SpanKind::Server, name, &attributes, &parent, meta));
    Some(Measurement::start(histogram, span, attributes))
}

/// Start to measure a call to the upstream method. Its span becomes the trace context in `meta`.
pub(crate) fn outgoing(method: &'static str, meta: &mut RequestMeta) -> Option<Measurement> {
    let telemetry = TELEMETRY.get()?;
    let attributes = vec![KeyValue::new("rpc.method", method)];
    let parent = parent(meta.traceparent.as_deref(), false);
    let span = telemetry.start_span(SpanKind::Client, method.into(), &attributes, &parent, meta);
    Some(Measurement::start(&telemetry.calls, Some(span), attributes))
}

impl Telemetry {
    fn start_span(
        &self,
        kind: SpanKind,
        name: String,
        attributes: &[KeyValue],
        parent: &Context,
        meta: &mut RequestMeta,
    ) -> Span {
        let builder = self.tracer.span_builder(name).with_kind(kind);
        let builder = builder.with_attributes(attributes.to_vec());
        let span = self.tracer.build_with_context(builder, parent);
        let context = span.span_context();
        // Invalid after the shutdown.
        if context.is_valid() {
            meta.trace_id = context.trace_id().to_string();
            meta.traceparent = Some(format!(
                "00-{}-{}-{:02x}",
                context.trace_id(),
                context.span_id(),
                context.trace_flags()
            ));
        }
        span
    }
}

impl Measurement {
    fn start(
        histogram: &'static Histogram<f64>,
        span: Option<Span>,
        attributes: Vec<KeyValue>,
    ) -> Self {
        Self {
            started: Instant::now(),
            histogram,
            span,
            attributes: Some(attributes),
        }
    }

    /// `status` is the one that is logged: a code, or a word if the request ended without one.
    pub(crate) fn finish_request(mut self, transport: TransportKind, status: &str) {
        match (transport, status) {
            (_, "cancelled") => self.finish(None, Some("cancelled".into())),
            (_, "error") => self.finish(None, Some("error".into())),
            (TransportKind::Http, _) => {
                let code: u16 = status.parse().unwrap_or_default();
                let error = (code >= 500).then(|| code.to_string());
                let status = KeyValue::new("http.response.status_code", i64::from(code));
                self.finish(Some(status), error);
            }
            (TransportKind::Grpc, _) => {
                let code = Code::from_bytes(status.as_bytes());
                // The other codes blame the caller.
                let failed = matches!(
                    code,
                    Code::Unknown
                        | Code::DeadlineExceeded
                        | Code::Unimplemented
                        | Code::Internal
                        | Code::Unavailable
                        | Code::DataLoss
                );
                self.finish_rpc(code, failed);
            }
        }
    }

    /// Reports the outcome as this service sees it, in the same way for both transports.
    pub(crate) fn finish_call(mut self, error: Option<&AppError>) {
        self.finish_rpc(error.map_or(Code::Ok, AppError::grpc_code), error.is_some());
    }

    fn finish_rpc(&mut self, code: Code, failed: bool) {
        let code = code_name(code);
        let status = KeyValue::new("rpc.status_code", code);
        self.finish(Some(status), failed.then(|| code.to_owned()));
    }

    fn finish(&mut self, status: Option<KeyValue>, error: Option<String>) {
        let Some(mut attributes) = self.attributes.take() else {
            return;
        };
        let failed = error.is_some();
        let error = error.map(|error| KeyValue::new("error.type", error));
        let outcome: Vec<_> = status.into_iter().chain(error).collect();
        attributes.extend_from_slice(&outcome);
        self.histogram
            .record(self.started.elapsed().as_secs_f64(), &attributes);
        if let Some(span) = &mut self.span {
            span.set_attributes(outcome);
            if failed {
                span.set_status(Status::error(""));
            }
            span.end();
        }
    }
}

impl Drop for Measurement {
    fn drop(&mut self) {
        self.finish(None, Some("cancelled".into()));
    }
}

/// `traceparent` must be valid, as it always is in `RequestMeta`.
fn parent(traceparent: Option<&str>, is_remote: bool) -> Context {
    let context = traceparent.and_then(|text| {
        Some(SpanContext::new(
            TraceId::from_hex(text.get(3..35)?).ok()?,
            SpanId::from_hex(text.get(36..52)?).ok()?,
            TraceFlags::new(u8::from_str_radix(text.get(53..)?, 16).ok()?),
            is_remote,
            TraceState::NONE,
        ))
    });
    match context {
        Some(context) => Context::new().with_remote_span_context(context),
        None => Context::new(),
    }
}

/// Callers can send any method, too.
fn known_method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::CONNECT => "CONNECT",
        Method::TRACE => "TRACE",
        _ => "_OTHER",
    }
}

fn code_name(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "CANCELLED",
        Code::Unknown => "UNKNOWN",
        Code::InvalidArgument => "INVALID_ARGUMENT",
        Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
        Code::NotFound => "NOT_FOUND",
        Code::AlreadyExists => "ALREADY_EXISTS",
        Code::PermissionDenied => "PERMISSION_DENIED",
        Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
        Code::FailedPrecondition => "FAILED_PRECONDITION",
        Code::Aborted => "ABORTED",
        Code::OutOfRange => "OUT_OF_RANGE",
        Code::Unimplemented => "UNIMPLEMENTED",
        Code::Internal => "INTERNAL",
        Code::Unavailable => "UNAVAILABLE",
        Code::DataLoss => "DATA_LOSS",
        Code::Unauthenticated => "UNAUTHENTICATED",
    }
}
