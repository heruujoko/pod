use crate::{
    config::ExternalConfig,
    domain::echo::{ObservedMeta, Upstream},
    generated::external::upstream::{
        InspectRequest, UpstreamServiceClient, UpstreamServiceTransportClient,
    },
};
use pod_core::{client::ClientConfig, RequestMeta, Result};

pub struct UpstreamAdapter {
    client: UpstreamServiceTransportClient,
}

impl UpstreamAdapter {
    /// Connects on first use. Must be called within a Tokio runtime.
    pub fn new(service_name: &str, config: &ExternalConfig) -> Result<Self> {
        let client = UpstreamServiceTransportClient::new(
            config.transport,
            ClientConfig {
                endpoint: config.endpoint.clone(),
                timeout: config.timeout,
                service_name: service_name.into(),
            },
        )?;
        Ok(Self { client })
    }
}

#[async_trait::async_trait]
impl Upstream for UpstreamAdapter {
    async fn inspect(&self, meta: &RequestMeta) -> Result<ObservedMeta> {
        let response = self.client.inspect(meta, InspectRequest {}).await?;
        Ok(ObservedMeta {
            request_id: response.request_id,
            trace_id: response.trace_id,
            // Protobuf has no unset strings, so an absent caller arrives as an empty one.
            caller_service: Some(response.caller_service).filter(|name| !name.is_empty()),
        })
    }
}
