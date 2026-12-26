//! A request passes through `transport`, `controllers`, and `service`. `domain` holds the business
//! types and the port traits that `externals` and `persistence` implement.

pub mod config;
pub mod controllers;
pub mod domain;
pub mod externals;
/// Output of `pod-cli proto gen`. Skipped by rustfmt so that its version cannot cause drift.
#[rustfmt::skip]
pub mod generated;
pub mod persistence;
pub mod service;
pub mod transport;

use config::Config;
use pod_core::HealthCheck;
use std::sync::Arc;
use transport::App;

// pod:example:start
pub mod mock_upstream;

use controllers::echo::EchoController;
use domain::echo::Upstream;
use externals::upstream::UpstreamAdapter;
use generated::api::echo::{EchoServiceGrpcServer, EchoServiceHttpRouter};
use service::echo::EchoService;
// pod:example:end

/// Build the service with its real dependencies. Must be called within a Tokio runtime. Asynchronous
/// because an attached database is connected to, and may be migrated, here.
pub async fn app(config: &Config) -> anyhow::Result<App> {
    #[allow(unused_variables)] // Only the clients of upstreams need it.
    let service_name = &config.server.service_name;
    // pod:attach:connect
    // Only add checks for dependencies without which no request can be served. An upstream is not
    // one: if it were, its outage would take this service out of rotation too.
    let checks: Vec<Arc<dyn HealthCheck>> = vec![
        // pod:attach:checks
    ];
    let app = App::builder().health_checks(checks);
    // pod:example:start
    let upstream = UpstreamAdapter::new(service_name, &config.upstream)?;
    let app = add_echo(app, Arc::new(upstream));
    // pod:example:end
    Ok(app.build())
}

// pod:example:start
/// Serve the Echo API with the given dependencies, which tests replace with fakes.
pub fn add_echo(app: transport::AppBuilder, upstream: Arc<dyn Upstream>) -> transport::AppBuilder {
    let echo = Arc::new(EchoController::new(EchoService::new(upstream)));
    app.http(EchoServiceHttpRouter::router(echo.clone()))
        .grpc(EchoServiceGrpcServer::new(echo).into_service())
}
// pod:example:end
