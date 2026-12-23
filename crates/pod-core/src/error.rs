use http::{Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};
use tonic::Code;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidArgument,
    Unauthenticated,
    PermissionDenied,
    NotFound,
    AlreadyExists,
    Conflict,
    RateLimited,
    UpstreamUnavailable,
    Timeout,
    Internal,
}

#[derive(Debug)]
pub struct AppError {
    pub kind: ErrorKind,
    message: String,
    details: Vec<FieldDetail>,
    source: Option<Box<dyn Error + Send + Sync>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDetail {
    pub field: String,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    pub request_id: String,
    pub details: Vec<FieldDetail>,
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            details: vec![],
            source: None,
        }
    }
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidArgument, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }
    pub fn internal(source: impl Error + Send + Sync + 'static) -> Self {
        Self::new(ErrorKind::Internal, "").with_source(source)
    }
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
    pub fn with_detail(mut self, field: impl Into<String>, message: impl Into<String>) -> Self {
        if self.kind == ErrorKind::InvalidArgument {
            self.details.push(FieldDetail {
                field: field.into(),
                message: message.into(),
            });
        }
        self
    }
    pub fn http_status(&self) -> StatusCode {
        match self.kind {
            ErrorKind::InvalidArgument => StatusCode::BAD_REQUEST,
            ErrorKind::Unauthenticated => StatusCode::UNAUTHORIZED,
            ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
            ErrorKind::NotFound => StatusCode::NOT_FOUND,
            ErrorKind::AlreadyExists | ErrorKind::Conflict => StatusCode::CONFLICT,
            ErrorKind::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            ErrorKind::UpstreamUnavailable => StatusCode::BAD_GATEWAY,
            ErrorKind::Timeout => StatusCode::GATEWAY_TIMEOUT,
            ErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
    pub fn grpc_code(&self) -> Code {
        match self.kind {
            ErrorKind::InvalidArgument => Code::InvalidArgument,
            ErrorKind::Unauthenticated => Code::Unauthenticated,
            ErrorKind::PermissionDenied => Code::PermissionDenied,
            ErrorKind::NotFound => Code::NotFound,
            ErrorKind::AlreadyExists => Code::AlreadyExists,
            ErrorKind::Conflict => Code::Aborted,
            ErrorKind::RateLimited => Code::ResourceExhausted,
            ErrorKind::UpstreamUnavailable => Code::Unavailable,
            ErrorKind::Timeout => Code::DeadlineExceeded,
            ErrorKind::Internal => Code::Internal,
        }
    }
    pub fn code(&self) -> &'static str {
        match self.kind {
            ErrorKind::InvalidArgument => "INVALID_ARGUMENT",
            ErrorKind::Unauthenticated => "UNAUTHENTICATED",
            ErrorKind::PermissionDenied => "PERMISSION_DENIED",
            ErrorKind::NotFound => "NOT_FOUND",
            ErrorKind::AlreadyExists => "ALREADY_EXISTS",
            ErrorKind::Conflict => "CONFLICT",
            ErrorKind::RateLimited => "RATE_LIMITED",
            ErrorKind::UpstreamUnavailable => "UPSTREAM_UNAVAILABLE",
            ErrorKind::Timeout => "TIMEOUT",
            ErrorKind::Internal => "INTERNAL",
        }
    }
    pub fn envelope(&self, request_id: &str) -> ErrorEnvelope {
        ErrorEnvelope {
            error: ErrorBody {
                code: self.code().into(),
                message: self.to_string(),
                request_id: request_id.into(),
                details: self.details.clone(),
            },
        }
    }
    pub fn into_http_response(self, request_id: &str) -> Response<String> {
        let status = self.http_status();
        let body =
            serde_json::to_string(&self.envelope(request_id)).expect("serializing error envelope");
        Response::builder()
            .status(status)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(body)
            .expect("valid response")
    }
    pub fn from_http(status: StatusCode, envelope: Option<ErrorEnvelope>) -> Self {
        let body = envelope.map(|e| e.error);
        let kind = match status {
            StatusCode::BAD_REQUEST => ErrorKind::InvalidArgument,
            StatusCode::NOT_FOUND => ErrorKind::NotFound,
            StatusCode::CONFLICT => {
                if body.as_ref().is_some_and(|b| b.code == "CONFLICT") {
                    ErrorKind::Conflict
                } else {
                    ErrorKind::AlreadyExists
                }
            }
            StatusCode::TOO_MANY_REQUESTS => ErrorKind::RateLimited,
            StatusCode::GATEWAY_TIMEOUT => ErrorKind::Timeout,
            _ => ErrorKind::UpstreamUnavailable,
        };
        let mut result = Self::new(
            kind,
            body.as_ref()
                .map_or("upstream error", |b| b.message.as_str()),
        );
        if kind == ErrorKind::InvalidArgument {
            result.details = body.map_or_else(Vec::new, |b| b.details);
        }
        result.with_source(std::io::Error::other(format!(
            "upstream HTTP status {status}"
        )))
    }
}
impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            ErrorKind::Internal => "internal server error",
            ErrorKind::UpstreamUnavailable => "upstream unavailable",
            ErrorKind::Timeout => "request timed out",
            _ => &self.message,
        })
    }
}
impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|e| e as &(dyn Error + 'static))
    }
}
impl From<AppError> for tonic::Status {
    fn from(e: AppError) -> Self {
        Self::new(e.grpc_code(), e.to_string())
    }
}
impl From<tonic::Status> for AppError {
    fn from(status: tonic::Status) -> Self {
        let kind = match status.code() {
            Code::InvalidArgument => ErrorKind::InvalidArgument,
            Code::NotFound => ErrorKind::NotFound,
            Code::AlreadyExists => ErrorKind::AlreadyExists,
            Code::Aborted => ErrorKind::Conflict,
            Code::ResourceExhausted => ErrorKind::RateLimited,
            Code::DeadlineExceeded => ErrorKind::Timeout,
            _ => ErrorKind::UpstreamUnavailable,
        };
        Self::new(kind, status.message().to_owned()).with_source(status)
    }
}
