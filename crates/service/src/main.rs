use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use service::{
    config::{Config, ServerConfig},
    mock_upstream,
    transport::Listeners,
};
use std::{process::ExitCode, time::Duration};
use tokio::signal::unix::{signal, SignalKind};

/// With the default delay, draining has time to finish before the 10-second Docker stop limit.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"))]
struct Args {
    #[arg(long, value_enum, default_value_t = Mode::Service)]
    mode: Mode,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    /// Serve this service's API.
    Service,
    /// Serve the reference upstream, for local verification.
    MockUpstream,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(error) = pod_core::logging::init() {
        eprintln!("cannot initialize logging: {error}");
        return ExitCode::FAILURE;
    }
    let result = tokio::runtime::Runtime::new()
        .context("starting the runtime")
        .and_then(|runtime| {
            let result = runtime.block_on(run(args.mode));
            // Dropping the runtime would wait for blocking work, such as a slow DNS lookup.
            runtime.shutdown_background();
            result
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "exiting");
            ExitCode::FAILURE
        }
    }
}

async fn run(mode: Mode) -> Result<()> {
    let mut stop = StopSignals::new().context("installing signal handlers")?;
    let env = |name: &str| std::env::var_os(name);
    let (server, mut app) = match mode {
        Mode::Service => {
            let config = Config::from_lookup(env)?;
            // Connecting to a database may take a while, and must not delay a stop signal.
            let app = tokio::select! {
                app = service::app(&config) => app.context("building the service")?,
                () = stop.recv() => return Ok(()),
            };
            (config.server, app)
        }
        Mode::MockUpstream => {
            let server = ServerConfig::from_lookup(env)?;
            let app = mock_upstream::app(&server.service_name);
            (server, app)
        }
    };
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
    tracing::info!(
        service = server.service_name,
        http_addr = %listeners.http_addr()?,
        grpc_addr = %listeners.grpc_addr()?,
        "listening"
    );
    app.serve(listeners, DRAIN_TIMEOUT).await?;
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
