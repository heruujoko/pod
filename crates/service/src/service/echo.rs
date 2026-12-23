use crate::domain::echo::{Echo, Message, ObservedMeta, Upstream};
use pod_core::{RequestMeta, Result};
use std::sync::Arc;

pub struct EchoService {
    upstream: Arc<dyn Upstream>,
}

impl EchoService {
    pub fn new(upstream: Arc<dyn Upstream>) -> Self {
        Self { upstream }
    }

    /// Return the message with the metadata observed by the upstream or, unless forwarded, by us.
    pub async fn echo(
        &self,
        meta: &RequestMeta,
        message: Message,
        forward_upstream: bool,
    ) -> Result<Echo> {
        let observed = if forward_upstream {
            self.upstream.inspect(meta).await?
        } else {
            ObservedMeta::from(meta)
        };
        Ok(Echo { message, observed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pod_core::{AppError, ErrorKind, TransportKind};
    use std::{collections::BTreeMap, sync::Mutex};

    /// Answers with a fixed result and records the request ID of each call.
    struct FakeUpstream {
        result: std::result::Result<ObservedMeta, ErrorKind>,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl Upstream for FakeUpstream {
        async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta> {
            self.calls.lock().unwrap().push(meta.request_id.clone());
            self.result.clone().map_err(|kind| AppError::new(kind, ""))
        }
    }

    fn observed(caller_service: &str) -> ObservedMeta {
        ObservedMeta {
            request_id: "r-1".into(),
            trace_id: "t-1".into(),
            caller_service: Some(caller_service.into()),
        }
    }

    /// Echo `hi` for `tester`, returning the result and the calls that the upstream received.
    async fn echo(
        upstream: std::result::Result<ObservedMeta, ErrorKind>,
        forward_upstream: bool,
    ) -> (Result<Echo>, Vec<String>) {
        let upstream = Arc::new(FakeUpstream {
            result: upstream,
            calls: Mutex::default(),
        });
        let meta = RequestMeta {
            request_id: "r-1".into(),
            trace_id: "t-1".into(),
            traceparent: None,
            caller_service: Some("tester".into()),
            actor: None,
            baggage: BTreeMap::new(),
            transport: TransportKind::Http,
        };
        let result = EchoService::new(upstream.clone())
            .echo(&meta, Message::new("hi").unwrap(), forward_upstream)
            .await;
        let calls = upstream.calls.lock().unwrap().clone();
        (result, calls)
    }

    #[tokio::test]
    async fn answers_with_its_own_view_without_calling_the_upstream() {
        let (result, calls) = echo(Err(ErrorKind::Internal), false).await;
        let echo = result.unwrap();
        assert_eq!(echo.message, Message::new("hi").unwrap());
        assert_eq!(echo.observed, observed("tester"));
        assert!(calls.is_empty());
    }

    #[tokio::test]
    async fn answers_with_the_view_of_the_upstream_when_forwarding() {
        let (result, calls) = echo(Ok(observed("echo")), true).await;
        assert_eq!(result.unwrap().observed, observed("echo"));
        assert_eq!(calls, ["r-1"]);
    }

    #[tokio::test]
    async fn returns_upstream_errors() {
        let (result, _) = echo(Err(ErrorKind::Timeout), true).await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Timeout);
    }
}
