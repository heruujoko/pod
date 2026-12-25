//! gRPC health agrees with `/readyz`.

use crate::fixture::{self, within, Running};
use pod_core::{AppError, ErrorKind, HealthCheck};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_stream::StreamExt;
use tonic_health::pb::{
    health_check_response::ServingStatus, health_client::HealthClient, HealthCheckRequest,
};

const INTERVAL: Duration = Duration::from_millis(20);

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
    let mut app = fixture::app_checks(
        |meta, probe| async move { Ok(fixture::reply(meta, probe)) },
        checks,
    );
    app.health_interval = INTERVAL;
    let server = Running::start(app).await;
    let readyz = || async {
        let response = reqwest::get(format!("{}/readyz", server.http)).await;
        response.unwrap().status()
    };

    let mut client = HealthClient::new(server.channel());
    let mut watches = Vec::new();
    for service in ["", fixture::SERVICE] {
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

    // Further checks with the same result must not emit another status.
    for statuses in &mut watches {
        assert!(tokio::time::timeout(5 * INTERVAL, statuses.next())
            .await
            .is_err());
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
