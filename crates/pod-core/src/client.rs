//! Runtime used by the generated outgoing clients.

use crate::{error::UpstreamStatus, telemetry, AppError, ErrorKind, RequestMeta, Result};
use http::{header::CONTENT_TYPE, HeaderMap};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::{redirect::Policy, Url};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fmt::Display,
    future::Future,
    time::{Duration, Instant},
};
use tonic::{
    transport::{Channel, ClientTlsConfig, Endpoint},
    Code,
};

pub use http::Method;

/// Everything except RFC 3986 unreserved characters is encoded.
const PATH_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Largest HTTP response body that is accepted, equal to Tonic's default limit for gRPC messages.
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Settings shared by the HTTP and gRPC clients of one upstream. Not `Debug`, because an
/// endpoint may carry credentials.
#[derive(Clone)]
pub struct ClientConfig {
    pub endpoint: String,
    /// Limit for a whole call, from connecting to reading the last byte.
    pub timeout: Duration,
    /// Name of this service, sent as `x-caller-service`.
    pub service_name: String,
}

impl ClientConfig {
    /// Create a channel that connects on first use. Must be called within a Tokio runtime.
    pub fn grpc_channel(&self) -> Result<Channel> {
        Ok(grpc_endpoint(&self.endpoint)?.connect_lazy())
    }

    pub fn grpc_request<T>(&self, meta: &RequestMeta, message: T) -> tonic::Request<T> {
        let mut request = tonic::Request::new(message);
        meta.inject_metadata(request.metadata_mut(), &self.service_name);
        request.set_timeout(self.timeout);
        request
    }

    pub async fn grpc_call<T>(
        &self,
        call: impl Future<Output = std::result::Result<tonic::Response<T>, tonic::Status>>,
    ) -> Result<T> {
        let started = Instant::now();
        match tokio::time::timeout(self.timeout, call).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            // Tonic reports its own expiry of the `grpc-timeout` deadline as `Cancelled`.
            Ok(Err(status))
                if status.code() == Code::Cancelled && started.elapsed() >= self.timeout =>
            {
                Err(AppError::new(ErrorKind::Timeout, "").with_source(UpstreamStatus(status)))
            }
            Ok(Err(status)) => Err(status.into()),
            Err(elapsed) => Err(AppError::new(ErrorKind::Timeout, "").with_source(elapsed)),
        }
    }
}

/// An endpoint that uses TLS if the scheme is `https`.
pub(crate) fn grpc_endpoint(url: &str) -> Result<Endpoint> {
    let endpoint = Endpoint::from_shared(url.to_owned()).map_err(AppError::internal)?;
    if endpoint.uri().scheme_str() != Some("https") {
        return Ok(endpoint);
    }
    endpoint
        .tls_config(ClientTlsConfig::new().with_enabled_roots())
        .map_err(AppError::internal)
}

/// Make one call to an upstream: measure it, and name `method` in its error. `call` must use the metadata
/// that it is given, which has the trace context of this call.
pub async fn call<T, F>(
    meta: &RequestMeta,
    method: &'static str,
    call: impl FnOnce(RequestMeta) -> F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut meta = meta.clone();
    let measurement = telemetry::outgoing(method, &mut meta);
    let result = call(meta)
        .await
        .map_err(|error| error.with_upstream(method));
    if let Some(measurement) = measurement {
        measurement.finish_call(result.as_ref().err());
    }
    result
}

#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    base_url: String,
    service_name: String,
}

impl HttpClient {
    pub fn new(config: &ClientConfig) -> Result<Self> {
        let url = Url::parse(&config.endpoint).map_err(AppError::internal)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(AppError::internal(std::io::Error::other(
                "client endpoint must be an http(s) URL without a query or fragment",
            )));
        }
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            // Following a redirect would forward the actor headers to another host.
            .redirect(Policy::none())
            .build()
            .map_err(AppError::internal)?;
        Ok(Self {
            client,
            base_url: url.as_str().trim_end_matches('/').to_owned(),
            service_name: config.service_name.clone(),
        })
    }

    /// Start a call. `path` must already be encoded; see [`path_value`].
    pub fn request(&self, meta: &RequestMeta, method: Method, path: &str) -> HttpCall {
        let mut headers = HeaderMap::new();
        meta.inject_headers(&mut headers, &self.service_name);
        HttpCall {
            request: self
                .client
                .request(method, format!("{}{path}", self.base_url))
                .headers(headers),
        }
    }
}

pub struct HttpCall {
    request: reqwest::RequestBuilder,
}

impl HttpCall {
    /// Add a query parameter, or nothing when an optional field is unset.
    pub fn query(mut self, name: &str, value: Option<&impl Display>) -> Self {
        if let Some(value) = value {
            self.request = self.request.query(&[(name, value.to_string())]);
        }
        self
    }

    pub fn json(mut self, body: &impl Serialize) -> Result<Self> {
        let body = serde_json::to_vec(body).map_err(AppError::internal)?;
        self.request = self
            .request
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        Ok(self)
    }

    pub async fn send<T: DeserializeOwned>(self) -> Result<T> {
        let mut response = self.request.send().await.map_err(transport_error)?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                let cause = format!(
                    "upstream response body exceeds {MAX_RESPONSE_BYTES} bytes (HTTP status {status})"
                );
                return Err(AppError::new(ErrorKind::UpstreamUnavailable, "")
                    .with_source(std::io::Error::other(cause)));
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(AppError::from_http(
                status,
                serde_json::from_slice(&body).ok(),
            ));
        }
        serde_json::from_slice(&body).map_err(|error| {
            // The error itself may quote values from the body, and causes are logged.
            let category = format!("{:?}", error.classify()).to_lowercase();
            let cause = format!(
                "invalid upstream response body: {category} error at line {} column {} (HTTP status {status})",
                error.line(),
                error.column()
            );
            AppError::new(ErrorKind::UpstreamUnavailable, "")
                .with_source(std::io::Error::other(cause))
        })
    }
}

fn transport_error(error: reqwest::Error) -> AppError {
    let kind = if error.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::UpstreamUnavailable
    };
    // The URL holds request values and possibly credentials, and causes are logged.
    AppError::new(kind, "").with_source(error.without_url())
}

/// Encode a field for use as one path segment.
pub fn path_value(field: &str, value: Option<&impl Display>) -> Result<String> {
    let value = value.map(ToString::to_string).unwrap_or_default();
    // URL parsing resolves dot segments even when encoded, which would change the route.
    if matches!(value.as_str(), "" | "." | "..") {
        return Err(
            AppError::invalid_argument(format!("invalid path parameter `{field}`"))
                .with_detail(field, "must not be empty, `.`, or `..`"),
        );
    }
    Ok(utf8_percent_encode(&value, PATH_VALUE).to_string())
}
