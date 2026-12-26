use anyhow::{Context, Result};
use clap::Parser;
use pod_core::telemetry;
use service::{
    config::{self, Config, ServerConfig},
    transport::{App, Listeners},
};
use std::{process::ExitCode, time::Duration};
use tokio::signal::unix::{signal, SignalKind};

/// With the default delay, draining and the export of the remaining telemetry, which takes at most a second,
/// have time to finish before the 10-second Docker stop limit.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"))]
struct Args {
    // The settings are environment variables; see `service::config`.
    // pod:example:start
    #[arg(long, value_enum, default_value_t = Mode::Service)]
    mode: Mode,
    // pod:example:end
}

// pod:example:start
#[derive(Clone, Copy, clap::ValueEnum)]
enum Mode {
    /// Serve this service's API.
    Service,
    /// Serve the reference upstream, for local verification.
    MockUpstream,
}
// pod:example:end

fn main() -> ExitCode {
    let args = Args::parse();
    let service_name = config::service_name(|name| std::env::var_os(name));
    if let Err(error) = pod_core::logging::init(&service_name) {
        eprintln!("cannot initialize logging: {error}");
        return ExitCode::FAILURE;
    }
    let result = tokio::runtime::Runtime::new()
        .context("starting the runtime")
        .and_then(|runtime| {
            let result = runtime.block_on(args.run());
            // Dropping the runtime would wait for blocking work, such as a slow DNS lookup.
            runtime.shutdown_background();
            result
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let error = pod_core::logging::error_chain(Some(error.as_ref())).join(": ");
            tracing::error!(error, "exiting");
            ExitCode::FAILURE
        }
    }
}

impl Args {
    async fn run(self) -> Result<()> {
        let mut stop = StopSignals::new().context("installing signal handlers")?;
        let env = |name: &str| std::env::var_os(name);
        // pod:example:start
        if let Mode::MockUpstream = self.mode {
            let server = ServerConfig::from_lookup(env)?;
            let app = service::mock_upstream::app();
            return serve(server, app, stop).await;
        }
        // pod:example:end
        let config = Config::from_lookup(env)?;
        // Connecting to a database may take a while, and must not delay a stop signal.
        let app = tokio::select! {
            app = service::app(&config) => app.context("building the service")?,
            () = stop.recv() => return Ok(()),
        };
        serve(config.server, app, stop).await
    }
}

async fn serve(server: ServerConfig, mut app: App, mut stop: StopSignals) -> Result<()> {
    app.set_request_timeout(server.request_timeout);
    let shutdown = app.shutdown.clone();
    let not_ready = app.not_ready.clone();
    let delay = server.shutdown_delay;
    tokio::spawn(async move {
        stop.recv().await;
        not_ready.cancel();
        tracing::info!(
            delay_ms = delay.as_millis() as u64,
            "shutdown delay started"
        );
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = stop.recv() => {}
        }
        tracing::info!("draining started");
        shutdown.cancel();
    });
    let listeners = Listeners::bind(server.http_addr, server.grpc_addr).await?;
    let exporter = server
        .otlp_endpoint
        .map(|endpoint| telemetry::init(&endpoint, &server.service_name))
        .transpose()
        .context("OTEL_EXPORTER_OTLP_ENDPOINT")?;
    tracing::info!(
        http_addr = %listeners.http_addr()?,
        grpc_addr = %listeners.grpc_addr()?,
        "listening"
    );
    let result = app.serve(listeners, DRAIN_TIMEOUT).await;
    if let Some(exporter) = exporter {
        exporter.shutdown().await;
    }
    result?;
    tracing::info!("stopped");
    Ok(())
}

/// Keep both handlers installed so a second signal can shorten the delay.
struct StopSignals {
    terminate: tokio::signal::unix::Signal,
    interrupt: tokio::signal::unix::Signal,
}

impl StopSignals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    async fn recv(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
        }
    }
}
