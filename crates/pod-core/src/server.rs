//! Runtime used by the generated HTTP handlers and gRPC bridges.

use crate::{logging::log_error, AppError, RequestMeta, Result, TransportKind};
use axum::{
    body::Body,
    extract::{FromRequest, FromRequestParts, RawPathParams, Request},
    response::{IntoResponse, Response},
    Json,
};
use http::{request::Parts, HeaderValue};
use serde::{de::DeserializeOwned, Serialize};
use std::{fmt::Display, str::FromStr};

/// An incoming HTTP request. Every method that reads input reports failure as an `AppError`, so
/// Axum's plain-text rejections never reach the caller.
pub struct HttpRequest {
    parts: Parts,
    body: Body,
    meta: RequestMeta,
}

impl HttpRequest {
    pub fn new(request: Request) -> Self {
        let (parts, body) = request.into_parts();
        let meta = parts
            .extensions
            .get::<RequestMeta>()
            .cloned()
            .unwrap_or_else(|| RequestMeta::from_headers(&parts.headers, TransportKind::Http));
        Self { parts, body, meta }
    }

    pub fn meta(&self) -> RequestMeta {
        self.meta.clone()
    }

    /// Read the JSON body, enforcing the content type and Axum's body size limit.
    pub async fn json<T: DeserializeOwned>(&mut self) -> Result<T> {
        let mut request = Request::new(std::mem::take(&mut self.body));
        *request.headers_mut() = self.parts.headers.clone();
        // The body size limit is configured through the extensions.
        *request.extensions_mut() = self.parts.extensions.clone();
        match Json::from_request(request, &()).await {
            Ok(Json(value)) => Ok(value),
            Err(rejection) => {
                Err(AppError::invalid_argument(rejection.body_text()).with_source(rejection))
            }
        }
    }

    /// Read the listed query parameters into a message, ignoring all others.
    ///
    /// Takes `&mut self` like the other readers: the body is not `Sync`, so a handler future that
    /// held `&self` would not be `Send`.
    pub fn query<T: DeserializeOwned>(&mut self, fields: &[&str]) -> Result<T> {
        let query = self
            .parts
            .uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|pair| {
                form_urlencoded::parse(pair.as_bytes())
                    .next()
                    .is_some_and(|(name, _)| fields.contains(&name.as_ref()))
            })
            .collect::<Vec<_>>()
            .join("&");
        let input = serde_urlencoded::Deserializer::new(form_urlencoded::parse(query.as_bytes()));
        serde_path_to_error::deserialize(input).map_err(|error| {
            let reason = error.inner().to_string();
            AppError::invalid_argument(format!("invalid query parameters: {reason}"))
                .with_detail(error.path().to_string(), reason)
        })
    }

    /// Read the path parameter at `index`, percent-decoded, as the value of `field`.
    pub async fn path<T>(&mut self, index: usize, field: &str) -> Result<T>
    where
        T: FromStr,
        T::Err: Display,
    {
        let invalid = |reason: String| {
            AppError::invalid_argument(format!("invalid path parameter `{field}`"))
                .with_detail(field, reason)
        };
        let params = RawPathParams::from_request_parts(&mut self.parts, &())
            .await
            .map_err(|rejection| invalid(rejection.body_text()))?;
        let (_, value) = params
            .iter()
            .nth(index)
            .ok_or_else(|| invalid("missing".into()))?;
        value
            .parse()
            .map_err(|error: T::Err| invalid(error.to_string()))
    }

    pub fn respond<T: Serialize>(self, result: Result<T>) -> Response {
        let request_id = &self.meta.request_id;
        let mut response = match result {
            Ok(message) => Json(message).into_response(),
            Err(error) => {
                log_error(&error);
                error.into_http_response(request_id).into_response()
            }
        };
        if let Ok(value) = HeaderValue::from_str(request_id) {
            response.headers_mut().insert("x-request-id", value);
        }
        response
    }
}

pub fn grpc_meta<T>(request: &tonic::Request<T>) -> RequestMeta {
    request
        .extensions()
        .get::<RequestMeta>()
        .cloned()
        .unwrap_or_else(|| RequestMeta::from_metadata(request.metadata()))
}

pub fn grpc_respond<T>(
    meta: &RequestMeta,
    result: Result<T>,
) -> std::result::Result<tonic::Response<T>, tonic::Status> {
    let request_id = meta.request_id.parse();
    match result {
        Ok(message) => {
            let mut response = tonic::Response::new(message);
            if let Ok(value) = request_id {
                response.metadata_mut().insert("x-request-id", value);
            }
            Ok(response)
        }
        Err(error) => {
            log_error(&error);
            let mut status = tonic::Status::from(error);
            if let Ok(value) = request_id {
                status.metadata_mut().insert("x-request-id", value);
            }
            Err(status)
        }
    }
}
