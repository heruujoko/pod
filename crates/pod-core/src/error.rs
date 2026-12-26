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

pub struct AppError {
    pub kind: ErrorKind,
    message: String,
    details: Vec<FieldDetail>,
    source: Option<Box<dyn Error + Send + Sync>>,
    upstream: Option<&'static str>,
}

impl fmt::Debug for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppError")
            .field("kind", &self.kind)
            .field("message", &self.message)
            .field("details", &"[redacted]")
            .field("causes", &crate::logging::error_chain(self.source()))
            .field("upstream", &self.upstream)
            .finish()
    }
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
            upstream: None,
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
    /// Name the upstream method whose call failed, unless the error already names one. Only for the
    /// log: callers never see it.
    pub fn with_upstream(mut self, method: &'static str) -> Self {
        self.upstream = self.upstream().or(Some(method));
        self
    }
    /// The upstream method whose call failed, taken from the sources if this error names none.
    pub fn upstream(&self) -> Option<&'static str> {
        let mut upstream = self.upstream;
        let mut cause = self.source();
        while let (None, Some(error)) = (upstream, cause) {
            upstream = error.downcast_ref::<Self>().and_then(|e| e.upstream);
            cause = error.source();
        }
        upstream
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
    /// Map an upstream's answer. Only the status is logged, because the rest of the answer may contain
    /// secrets.
    pub fn from_http(status: StatusCode, envelope: Option<ErrorEnvelope>) -> Self {
        let kind = match status {
            StatusCode::BAD_REQUEST => ErrorKind::InvalidArgument,
            StatusCode::NOT_FOUND => ErrorKind::NotFound,
            StatusCode::CONFLICT => {
                if envelope.is_some_and(|e| e.error.code == "CONFLICT") {
                    ErrorKind::Conflict
                } else {
                    ErrorKind::AlreadyExists
                }
            }
            StatusCode::TOO_MANY_REQUESTS => ErrorKind::RateLimited,
            StatusCode::GATEWAY_TIMEOUT => ErrorKind::Timeout,
            _ => ErrorKind::UpstreamUnavailable,
        };
        Self::from_upstream(kind).with_source(std::io::Error::other(format!(
            "upstream HTTP status {status}"
        )))
    }
    /// An error reported by an upstream, whose own words must not reach our callers.
    fn from_upstream(kind: ErrorKind) -> Self {
        let message = match kind {
            ErrorKind::InvalidArgument => "invalid argument",
            ErrorKind::NotFound => "not found",
            ErrorKind::AlreadyExists => "already exists",
            ErrorKind::Conflict => "conflict",
            ErrorKind::RateLimited => "rate limited",
            // The others are never mapped from an upstream, or have a fixed message anyway.
            _ => "",
        };
        Self::new(kind, message)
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
        Self::from_upstream(kind).with_source(UpstreamStatus(status))
    }
}

/// Describe a status by its code only, because the message, details, and metadata come from the upstream
/// and may contain secrets.
pub(crate) fn status_text(status: &tonic::Status) -> String {
    format!("upstream gRPC status {:?}", status.code())
}

/// The status of a failed call as the cause of an error, shown as [`status_text`]. A transport error of our
/// own remains visible as the source.
pub(crate) struct UpstreamStatus(pub(crate) tonic::Status);

impl fmt::Display for UpstreamStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&status_text(&self.0))
    }
}
impl fmt::Debug for UpstreamStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl Error for UpstreamStatus {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}
