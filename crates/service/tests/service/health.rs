//! gRPC health agrees with `/readyz`.

use crate::support::{within, NoUpstream, Running};
use pod_core::{AppError, ErrorKind, HealthCheck};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio_stream::StreamExt;
use tonic_health::pb::{
    health_check_response::ServingStatus, health_client::HealthClient, HealthCheckRequest,
};

/// Passes while the flag is set.
struct Switch(AtomicBool);

#[async_trait::async_trait]
impl HealthCheck for Switch {
    fn name(&self) -> &str {
        "switch"
    }
    async fn check(&self) -> Result<(), AppError> {
        if self.0.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(AppError::new(ErrorKind::UpstreamUnavailable, ""))
        }
    }
}

#[tokio::test]
async fn grpc_health_follows_the_checks_and_ends_with_shutdown() {
    let check = Arc::new(Switch(AtomicBool::new(false)));
    let checks: Vec<Arc<dyn HealthCheck>> = vec![check.clone()];
    let app = service::app_with("echo", Arc::new(NoUpstream), checks);
    let server = Running::start(app).await;
    let readyz = || async {
        let response = reqwest::get(format!("{}/readyz", server.http)).await;
        response.unwrap().status()
    };

    let mut client = HealthClient::new(server.channel());
    let mut watches = Vec::new();
    for service in ["", "pod.api.echo.v1.EchoService"] {
        let request = HealthCheckRequest {
            service: service.into(),
        };
        watches.push(client.watch(request).await.unwrap().into_inner());
    }
    for (passes, status, ready) in [
        (false, ServingStatus::NotServing, 503),
        (true, ServingStatus::Serving, 200),
        (false, ServingStatus::NotServing, 503),
        (true, ServingStatus::Serving, 200),
    ] {
        check.0.store(passes, Ordering::SeqCst);
        for statuses in &mut watches {
            let next = within("a status", statuses.next()).await.unwrap().unwrap();
            assert_eq!(next.status(), status);
        }
        assert_eq!(readyz().await, ready);
    }

    // One full check interval must not emit another unchanged status.
    for statuses in &mut watches {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(2200), statuses.next())
                .await
                .is_err()
        );
    }

    // The check still passes, so only shutdown explains this.
    server.shutdown.cancel();
    for statuses in &mut watches {
        let next = within("a status", statuses.next()).await.unwrap().unwrap();
        assert_eq!(next.status(), ServingStatus::NotServing);
    }
    drop((watches, client));
    within("shutdown", server.finished).await.unwrap().unwrap();
}
