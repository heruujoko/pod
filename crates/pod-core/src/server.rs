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
use std::{error::Error, fmt::Display, str::FromStr};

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
            Err(rejection) => Err(safe_json_error(&rejection)),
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
            let path = error.path().to_string();
            let field = fields
                .iter()
                .copied()
                .find(|field| *field == path)
                .unwrap_or("");
            AppError::invalid_argument("invalid query parameters")
                .with_detail(field, "invalid value")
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
            .map_err(|_| invalid("invalid value".into()))?;
        let (_, value) = params
            .iter()
            .nth(index)
            .ok_or_else(|| invalid("missing".into()))?;
        value
            .parse()
            .map_err(|_: T::Err| invalid("invalid value".into()))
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

fn safe_json_error(rejection: &axum::extract::rejection::JsonRejection) -> AppError {
    let mut source: Option<&(dyn Error + 'static)> = Some(rejection);
    let mut path = None;
    while let Some(error) = source {
        if let Some(error) = error.downcast_ref::<serde_path_to_error::Error<serde_json::Error>>() {
            path = Some(error.path().to_string());
            return json_error(error.inner(), path);
        }
        if let Some(error) = error.downcast_ref::<serde_json::Error>() {
            return json_error(error, path);
        }
        source = error.source();
    }
    use axum::extract::rejection::JsonRejection;
    let message = match rejection {
        JsonRejection::MissingJsonContentType(_) => {
            "Expected request with `Content-Type: application/json`"
        }
        JsonRejection::BytesRejection(_) => "Failed to buffer the request body",
        _ => "invalid JSON body",
    };
    AppError::invalid_argument(message)
}

fn json_error(error: &serde_json::Error, path: Option<String>) -> AppError {
    let category = match error.classify() {
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Eof => "eof",
        serde_json::error::Category::Io => "io",
    };
    let mut result = AppError::invalid_argument(format!(
        "invalid JSON {category} at line {} column {}",
        error.line(),
        error.column()
    ));
    if category == "data" {
        if let Some(path) = path {
            result = result.with_detail(path, "invalid value");
        }
    }
    result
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
