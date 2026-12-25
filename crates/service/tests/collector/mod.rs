//! A telemetry collector on a loopback port that keeps what it receives.
#![allow(dead_code)]

use opentelemetry_proto::tonic::{
    collector::{
        metrics::v1::{
            metrics_service_server::{MetricsService, MetricsServiceServer},
            ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        },
        trace::v1::{
            trace_service_server::{TraceService, TraceServiceServer},
            ExportTraceServiceRequest, ExportTraceServiceResponse,
        },
    },
    common::v1::{any_value::Value, KeyValue},
    metrics::v1::metric::Data,
    trace::v1::Span,
};
use std::sync::{Arc, Mutex};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

#[derive(Clone, Default)]
pub struct Collector {
    pub endpoint: String,
    traces: Arc<Mutex<Vec<ExportTraceServiceRequest>>>,
    metrics: Arc<Mutex<Vec<ExportMetricsServiceRequest>>>,
}

/// The attributes as sorted text, such as `http.route=/healthz`.
pub fn attributes(attributes: &[KeyValue]) -> Vec<String> {
    let text = |attribute: &KeyValue| {
        let value = attribute.value.as_ref().and_then(|v| v.value.as_ref());
        let value = match value.unwrap() {
            Value::StringValue(text) => text.clone(),
            Value::IntValue(number) => number.to_string(),
            other => panic!("unexpected {other:?}"),
        };
        format!("{}={value}", attribute.key)
    };
    let mut texts: Vec<_> = attributes.iter().map(text).collect();
    texts.sort();
    texts
}

impl Collector {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let collector = Self {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            ..Default::default()
        };
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(TraceServiceServer::new(collector.clone()))
                .add_service(MetricsServiceServer::new(collector.clone()))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        collector
    }

    pub fn spans(&self) -> Vec<Span> {
        let traces = self.traces.lock().unwrap();
        let resources = traces.iter().flat_map(|request| &request.resource_spans);
        let scopes = resources.flat_map(|resource| &resource.scope_spans);
        scopes.flat_map(|scope| scope.spans.clone()).collect()
    }

    /// The name, attributes, and count of each point of each histogram.
    pub fn points(&self) -> Vec<(String, Vec<String>, u64)> {
        let metrics = self.metrics.lock().unwrap();
        let resources = metrics.iter().flat_map(|request| &request.resource_metrics);
        let scopes = resources.flat_map(|resource| &resource.scope_metrics);
        let mut points = Vec::new();
        for metric in scopes.flat_map(|scope| &scope.metrics) {
            assert_eq!(metric.unit, "s");
            let Some(Data::Histogram(histogram)) = &metric.data else {
                panic!("not a histogram: {metric:?}");
            };
            for point in &histogram.data_points {
                let attributes = attributes(&point.attributes);
                points.push((metric.name.clone(), attributes, point.count));
            }
        }
        points
    }

    /// The `service.name` of everything received.
    pub fn service_names(&self) -> Vec<String> {
        let traces = self.traces.lock().unwrap();
        let traces = traces.iter().flat_map(|request| &request.resource_spans);
        let metrics = self.metrics.lock().unwrap();
        let metrics = metrics.iter().flat_map(|request| &request.resource_metrics);
        let resources = traces.map(|spans| spans.resource.as_ref().unwrap());
        resources
            .chain(metrics.map(|metrics| metrics.resource.as_ref().unwrap()))
            .flat_map(|resource| attributes(&resource.attributes))
            .filter_map(|text| Some(text.strip_prefix("service.name=")?.to_owned()))
            .collect()
    }

    /// Everything received, to search for what must not be there.
    pub fn text(&self) -> String {
        let traces = self.traces.lock().unwrap();
        format!("{traces:?}{:?}", self.metrics.lock().unwrap())
    }
}

#[tonic::async_trait]
impl TraceService for Collector {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.traces.lock().unwrap().push(request.into_inner());
        Ok(Response::new(Default::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Collector {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.metrics.lock().unwrap().push(request.into_inner());
        Ok(Response::new(Default::default()))
    }
}
