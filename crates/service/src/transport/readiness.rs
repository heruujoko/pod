use futures_util::future::join_all;
use pod_core::{logging::log_error, AppError, ErrorKind, HealthCheck};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Limit for each check. Below the default 1 second timeout of Kubernetes probes, so that the prober
/// receives an answer that names the slow check.
const CHECK_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Clone)]
pub struct Readiness {
    checks: Arc<[Arc<dyn HealthCheck>]>,
    shutdown: CancellationToken,
    not_ready: CancellationToken,
}

pub enum NotReady {
    ShuttingDown,
    /// Names of the failed checks. Their causes are only logged.
    Failed(Vec<String>),
}

impl Readiness {
    pub fn new(
        checks: Vec<Arc<dyn HealthCheck>>,
        shutdown: CancellationToken,
        not_ready: CancellationToken,
    ) -> Self {
        Self {
            checks: checks.into(),
            shutdown,
            not_ready,
        }
    }

    /// Whether readiness depends on anything but shutdown.
    pub fn has_checks(&self) -> bool {
        !self.checks.is_empty()
    }

    pub async fn check(&self) -> Result<(), NotReady> {
        if self.shutdown.is_cancelled() || self.not_ready.is_cancelled() {
            return Err(NotReady::ShuttingDown);
        }
        let results = join_all(self.checks.iter().map(|check| passes(check.as_ref()))).await;
        if self.shutdown.is_cancelled() || self.not_ready.is_cancelled() {
            return Err(NotReady::ShuttingDown);
        }
        let failed: Vec<_> = self
            .checks
            .iter()
            .zip(results)
            .filter(|(_, passed)| !passed)
            .map(|(check, _)| check.name().to_owned())
            .collect();
        if failed.is_empty() {
            Ok(())
        } else {
            Err(NotReady::Failed(failed))
        }
    }
}

async fn passes(check: &dyn HealthCheck) -> bool {
    let result = tokio::time::timeout(CHECK_TIMEOUT, check.check())
        .await
        .unwrap_or_else(|elapsed| Err(AppError::new(ErrorKind::Timeout, "").with_source(elapsed)));
    if let Err(error) = &result {
        tracing::error_span!("health_check", check = check.name()).in_scope(|| log_error(error));
    }
    result.is_ok()
}
