use crate::{
    domain::echo::Message,
    generated::api::echo::{EchoRequest, EchoResponse, EchoServiceController},
    service::echo::EchoService,
};
use pod_core::{RequestMeta, Result};

pub struct EchoController {
    service: EchoService,
}

impl EchoController {
    pub fn new(service: EchoService) -> Self {
        Self { service }
    }
}

#[async_trait::async_trait]
impl EchoServiceController for EchoController {
    async fn echo(&self, meta: RequestMeta, req: EchoRequest) -> Result<EchoResponse> {
        let message = Message::new(req.message)?;
        let echo = self
            .service
            .echo(&meta, message, req.forward_upstream)
            .await?;
        Ok(EchoResponse {
            message: echo.message.into_string(),
            request_id: echo.observed.request_id,
            trace_id: echo.observed.trace_id,
            caller_service: echo.observed.caller_service.unwrap_or_default(),
        })
    }
}
