//! Runs both servers and stops them together.

use super::App;
use anyhow::{anyhow, Context, Result};
use pod_core::{RequestLayer, TransportKind};
use std::{
    future::{pending, Future},
    net::SocketAddr,
    sync::Mutex,
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tonic::transport::{server::TcpIncoming, Server};
use tonic_health::ServingStatus;

/// Both sockets. Binding them together means that neither server starts if one address is taken.
pub struct Listeners {
    http: TcpListener,
    grpc: TcpListener,
}

impl Listeners {
    pub async fn bind(http: SocketAddr, grpc: SocketAddr) -> Result<Self> {
        let bind = |name, address| async move {
            TcpListener::bind(address)
                .await
                .with_context(|| format!("binding {name} {address}"))
        };
        Ok(Self {
            http: bind("HTTP_ADDR", http).await?,
            grpc: bind("GRPC_ADDR", grpc).await?,
        })
    }

    pub fn http_addr(&self) -> std::io::Result<SocketAddr> {
        self.http.local_addr()
    }

    pub fn grpc_addr(&self) -> std::io::Result<SocketAddr> {
        self.grpc.local_addr()
    }
}

impl App {
    /// Serve until `shutdown` is cancelled or a server fails, then let requests in flight continue
    /// for at most `drain_timeout`.
    /// Connections still open at the deadline close when the runtime shuts down; callers must end
    /// the runtime after this method returns, as the binary does.
    pub async fn serve(self, listeners: Listeners, drain_timeout: Duration) -> Result<()> {
        let Self {
            http,
            grpc,
            shutdown,
            not_ready,
            readiness,
            health_interval,
            grpc_health,
            grpc_services,
            service_name,
            request_timeout,
        } = self;
        // The empty name stands for the whole server.
        let set_health = |status| {
            let names = grpc_services.iter().chain([&""]);
            let grpc_health = &grpc_health;
            async move {
                for name in names {
                    grpc_health.set_service_status(name, status).await;
                }
            }
        };
        // With checks, not serving until they first pass.
        set_health(if readiness.has_checks() {
            ServingStatus::NotServing
        } else {
            ServingStatus::Serving
        })
        .await;
        let follow_readiness = async {
            if !readiness.has_checks() {
                pending::<()>().await;
            }
            let mut previous = ServingStatus::NotServing;
            loop {
                let status = match readiness.check().await {
                    Ok(()) => ServingStatus::Serving,
                    Err(_) => ServingStatus::NotServing,
                };
                if status != previous {
                    set_health(status).await;
                    previous = status;
                }
                tokio::time::sleep(health_interval).await;
            }
        };

        let http = axum::serve(listeners.http, http)
            .with_graceful_shutdown(shutdown.clone().cancelled_owned());
        let grpc = Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, service_name))
            .layer(super::deadline::DeadlineLayer::new(
                TransportKind::Grpc,
                request_timeout,
            ))
            .add_routes(grpc)
            .serve_with_incoming_shutdown(
                TcpIncoming::from(listeners.grpc).with_nodelay(Some(true)),
                shutdown.clone().cancelled_owned(),
            );
        let drain_deadline = async {
            // Prioritize cancellation so an in-progress check cannot publish Serving after the
            // service becomes unready. End checks before publishing the final status.
            tokio::select! {
                biased;
                () = not_ready.cancelled() => {}
                () = shutdown.cancelled() => {}
                () = follow_readiness => {}
            }
            set_health(ServingStatus::NotServing).await;
            shutdown.cancelled().await;
            tokio::time::sleep(drain_timeout).await;
        };
        supervise(async { http.await }, grpc, &shutdown, drain_deadline).await
    }
}

/// Run both servers until they stop or `drain_deadline` passes. When one stops, for whatever reason,
/// the other is told to stop too. Fails if a server failed or stopped without being told to.
async fn supervise<H, G>(
    http: impl Future<Output = Result<(), H>>,
    grpc: impl Future<Output = Result<(), G>>,
    shutdown: &CancellationToken,
    drain_deadline: impl Future<Output = ()>,
) -> Result<()>
where
    Result<(), H>: Context<(), H>,
    Result<(), G>: Context<(), G>,
{
    // Kept outside the server futures, so that a failure is not lost if the other server is still
    // draining at the deadline.
    let failure = Mutex::new(None);
    let stopped = |name: &str, result: Result<()>| {
        let result = match result {
            Ok(()) if !shutdown.is_cancelled() => Err(anyhow!("stopped unexpectedly")),
            result => result,
        };
        if let Err(error) = result {
            let error = error.context(format!("{name} server"));
            tracing::error!(error = format!("{error:#}"), "server failed");
            failure.lock().unwrap().get_or_insert(error);
        }
        shutdown.cancel();
    };
    let servers = async {
        tokio::join!(
            async { stopped("HTTP", http.await.context("serving")) },
            async { stopped("gRPC", grpc.await.context("serving")) },
        )
    };
    tokio::select! {
        _ = servers => {}
        () = drain_deadline => {
            tracing::warn!("connections were still open at the drain deadline; closing them");
        }
    }
    failure.into_inner().unwrap().map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    async fn fails() -> io::Result<()> {
        Err(io::Error::other("broken"))
    }

    async fn stops_when_told(shutdown: &CancellationToken) -> io::Result<()> {
        shutdown.cancelled().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_failing_server_stops_the_other() {
        let shutdown = CancellationToken::new();
        let other = || stops_when_told(&shutdown);
        let error = supervise(fails(), other(), &shutdown, pending()).await;
        assert_eq!(
            format!("{:#}", error.unwrap_err()),
            "HTTP server: serving: broken"
        );

        let shutdown = CancellationToken::new();
        let other = || stops_when_told(&shutdown);
        let error = supervise(other(), fails(), &shutdown, pending()).await;
        assert_eq!(
            format!("{:#}", error.unwrap_err()),
            "gRPC server: serving: broken"
        );
    }

    #[tokio::test]
    async fn a_failure_is_reported_even_if_the_other_server_never_drains() {
        let shutdown = CancellationToken::new();
        let result = supervise(fails(), pending::<io::Result<()>>(), &shutdown, async {
            shutdown.cancelled().await;
        });
        assert!(result.await.is_err());
    }

    #[tokio::test]
    async fn stopping_without_being_told_is_a_failure() {
        let shutdown = CancellationToken::new();
        let result = supervise(
            async { io::Result::Ok(()) },
            stops_when_told(&shutdown),
            &shutdown,
            pending(),
        );
        assert!(result.await.is_err());
    }
}
