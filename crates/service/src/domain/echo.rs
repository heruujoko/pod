use pod_core::{AppError, RequestMeta, Result};

/// A message to echo, which is never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message(String);

impl Message {
    pub fn new(text: impl Into<String>) -> Result<Self> {
        let text = text.into();
        if text.is_empty() {
            return Err(AppError::invalid_argument("message must not be empty")
                .with_detail("message", "must not be empty"));
        }
        Ok(Self(text))
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// Request metadata as seen by the service that received the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedMeta {
    pub request_id: String,
    pub trace_id: String,
    pub caller_service: Option<String>,
}

impl From<&RequestMeta> for ObservedMeta {
    fn from(meta: &RequestMeta) -> Self {
        Self {
            request_id: meta.request_id.clone(),
            trace_id: meta.trace_id.clone(),
            caller_service: meta.caller_service.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Echo {
    pub message: Message,
    pub observed: ObservedMeta,
}

/// The upstream service, implemented by `externals::upstream`.
#[async_trait::async_trait]
pub trait Upstream: Send + Sync + 'static {
    /// Ask the upstream which metadata it received with this call.
    async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pod_core::ErrorKind;

    #[test]
    fn a_message_must_not_be_empty() {
        assert_eq!(Message::new("hi").unwrap().into_string(), "hi");
        let error = Message::new("").unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidArgument);
        assert_eq!(error.envelope("").error.details[0].field, "message");
    }
}
