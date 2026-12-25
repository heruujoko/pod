//! Assembles the HTTP and gRPC servers around the controllers, and runs them.

mod deadline;
mod http;
mod readiness;
mod server;

pub use server::Listeners;

use crate::generated::FILE_DESCRIPTOR_SET;
use axum::{response::IntoResponse, Router};
use pod_core::{telemetry::RUNTIME_GRPC_SERVICES, HealthCheck, RequestLayer, TransportKind};
use prost::Message;
use prost_types::FileDescriptorSet;
use readiness::Readiness;
use std::{
    collections::HashSet,
    convert::Infallible,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tonic::{server::NamedService, service::Routes};
use tonic_health::server::{health_reporter, HealthReporter};
use tower_service::Service;

/// How often the checks run to update gRPC health, which, unlike `/readyz`, is pushed to watchers and
/// so cannot run them on request.
const HEALTH_INTERVAL: Duration = Duration::from_secs(2);

/// Both servers, ready to be bound to addresses.
pub struct App {
    /// The complete HTTP application, which tests can call without a network.
    pub http: Router,
    /// The gRPC services. `serve` adds the request and deadline layers.
    pub grpc: Routes,
    /// Cancelling this stops both servers gracefully.
    pub shutdown: CancellationToken,
    /// Cancelling this marks the app not ready without stopping the servers.
    pub not_ready: CancellationToken,
    /// Time between two runs of the health checks. Tests shorten it.
    pub health_interval: Duration,
    readiness: Readiness,
    grpc_health: HealthReporter,
    grpc_services: Vec<&'static str>,
    grpc_layer: RequestLayer,
    request_timeout: Arc<AtomicU64>,
}

impl App {
    /// Set the maximum time until a response starts, for both transports.
    pub fn set_request_timeout(&mut self, timeout: Duration) {
        self.request_timeout.store(
            timeout.as_millis().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }

    pub fn builder(service_name: &str) -> AppBuilder {
        AppBuilder {
            service_name: service_name.into(),
            http: Router::new(),
            grpc: Routes::default(),
            grpc_services: Vec::new(),
            checks: Vec::new(),
        }
    }
}

pub struct AppBuilder {
    service_name: String,
    http: Router,
    grpc: Routes,
    grpc_services: Vec<&'static str>,
    checks: Vec<Arc<dyn HealthCheck>>,
}

impl AppBuilder {
    /// Add the routes of a generated HTTP router.
    pub fn http(mut self, routes: Router) -> Self {
        self.http = self.http.merge(routes);
        self
    }

    /// Add a generated gRPC service.
    pub fn grpc<S>(mut self, service: S) -> Self
    where
        S: NamedService
            + Service<axum::http::Request<tonic::body::Body>, Error = Infallible>
            + Clone
            + Send
            + Sync
            + 'static,
        S::Response: IntoResponse,
        S::Future: Send + 'static,
    {
        self.grpc_services.push(S::NAME);
        self.grpc = self.grpc.add_service(service);
        self
    }

    /// Set the checks that must pass for `/readyz` to succeed and gRPC health to report `SERVING`.
    pub fn health_checks(mut self, checks: Vec<Arc<dyn HealthCheck>>) -> Self {
        self.checks = checks;
        self
    }

    /// Add the probes, gRPC health and reflection, fallbacks, and request layer.
    pub fn build(self) -> App {
        let shutdown = CancellationToken::new();
        let not_ready = CancellationToken::new();
        let readiness = Readiness::new(self.checks, shutdown.clone(), not_ready.clone());
        let layer = |transport| RequestLayer::new(transport, self.service_name.clone());
        let request_timeout = Arc::new(AtomicU64::new(30_000));

        let (grpc_health, health_service) = health_reporter();
        let mut served = self.grpc_services.clone();
        served.extend(RUNTIME_GRPC_SERVICES);
        let mut reflection = tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(FILE_DESCRIPTOR_SET)
            .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET);
        // The descriptors also contain the contracts of upstreams, which are not served here.
        for name in &served {
            reflection = reflection.with_service_name(*name);
        }
        let reflection_service = reflection
            .build_v1()
            .expect("generated descriptors are valid");
        let grpc = self
            .grpc
            .add_service(health_service)
            .add_service(reflection_service)
            .into_axum_router();

        App {
            http: http::complete(self.http, readiness.clone())
                .layer(deadline::DeadlineLayer::new(
                    TransportKind::Http,
                    request_timeout.clone(),
                ))
                .layer(layer(TransportKind::Http)),
            grpc: Routes::from(grpc),
            shutdown,
            not_ready,
            health_interval: HEALTH_INTERVAL,
            readiness,
            grpc_health,
            grpc_layer: layer(TransportKind::Grpc).with_grpc_methods(grpc_methods(&served)),
            grpc_services: self.grpc_services,
            request_timeout,
        }
    }
}

/// The methods of these services, as in a gRPC path.
fn grpc_methods(services: &[&str]) -> HashSet<String> {
    let mut methods = HashSet::new();
    for descriptors in [
        FILE_DESCRIPTOR_SET,
        tonic_health::pb::FILE_DESCRIPTOR_SET,
        tonic_reflection::pb::v1::FILE_DESCRIPTOR_SET,
    ] {
        let descriptors =
            FileDescriptorSet::decode(descriptors).expect("generated descriptors are valid");
        for file in descriptors.file {
            for service in &file.service {
                let name = format!("{}.{}", file.package(), service.name());
                // The generated descriptors also contain the contracts of upstreams.
                if services.contains(&name.as_str()) {
                    let paths = service.method.iter();
                    methods.extend(paths.map(|method| format!("{name}/{}", method.name())));
                }
            }
        }
    }
    methods
}
