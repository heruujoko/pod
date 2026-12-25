use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use service::{
    config::{Config, ServerConfig},
    mock_upstream,
    transport::Listeners,
};
use std::{future::Future, process::ExitCode, time::Duration};
use tokio::signal::unix::{signal, SignalKind};

/// How long requests in flight may continue after a stop signal. Shorter than the 10 seconds after
/// which `docker stop` kills the process.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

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
    let mut stop = Box::pin(stop_signal().context("installing signal handlers")?);
    let env = |name: &str| std::env::var_os(name);
    let (server, mut app) = match mode {
        Mode::Service => {
            let config = Config::from_lookup(env)?;
            // Connecting to a database may take a while, and must not delay a stop signal.
            let app = tokio::select! {
                app = service::app(&config) => app.context("building the service")?,
                () = &mut stop => return Ok(()),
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
    tokio::spawn(async move {
        stop.await;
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

/// Handle stop signals from now on. The future completes when the first one arrives.
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("received a stop signal; draining");
    })
}
