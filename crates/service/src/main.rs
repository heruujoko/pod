use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use service::{
    config::{Config, ServerConfig},
    mock_upstream,
    transport::Listeners,
};
use std::{process::ExitCode, time::Duration};
use tokio::signal::unix::{signal, SignalKind};
use tokio_util::sync::CancellationToken;

/// How long requests in flight may continue after a stop signal. Shorter than the 10 seconds after
/// which `docker stop` kills the process.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Parser)]
#[command(name = "pod-service")]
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
    let env = |name: &str| std::env::var_os(name);
    let (server, app) = match mode {
        Mode::Service => {
            let config = Config::from_lookup(env)?;
            let app = service::app(&config).context("building the service")?;
            (config.server, app)
        }
        Mode::MockUpstream => {
            let server = ServerConfig::from_lookup(env)?;
            let app = mock_upstream::app(&server.service_name);
            (server, app)
        }
    };
    cancel_on_signal(app.shutdown.clone()).context("installing signal handlers")?;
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

fn cancel_on_signal(shutdown: CancellationToken) -> std::io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("received a stop signal; draining");
        shutdown.cancel();
    });
    Ok(())
}
