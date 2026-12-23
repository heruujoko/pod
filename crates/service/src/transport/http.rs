//! Probes, and JSON answers for requests that match no route.

use super::readiness::{NotReady, Readiness};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use pod_core::{
    record_http_operation, AppError, ErrorBody, ErrorEnvelope, FieldDetail, RequestMeta,
};
use serde_json::json;

/// Add the probes and fallbacks to the API routes. Call this last, because the fallback for wrong
/// methods covers only routes that already exist.
pub fn complete(api: Router, readiness: Readiness) -> Router {
    let probes = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(readiness);
    api.merge(probes)
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
}

/// Liveness: the process answers. Dependencies are left out, because a restart does not fix them.
async fn healthz() -> Response {
    record_http_operation("GET /healthz");
    Json(json!({ "status": "ok" })).into_response()
}

/// Readiness: this instance should receive traffic.
async fn readyz(
    State(readiness): State<Readiness>,
    Extension(meta): Extension<RequestMeta>,
) -> Response {
    record_http_operation("GET /readyz");
    let (message, failed) = match readiness.check().await {
        Ok(()) => return Json(json!({ "status": "ready" })).into_response(),
        Err(NotReady::ShuttingDown) => ("shutting down", Vec::new()),
        Err(NotReady::Failed(names)) => ("not ready", names),
    };
    let details = failed
        .into_iter()
        .map(|field| FieldDetail {
            field,
            message: "check failed".into(),
        })
        .collect();
    let status = StatusCode::SERVICE_UNAVAILABLE;
    failure(status, "NOT_READY", message, details, meta)
}

async fn not_found(Extension(meta): Extension<RequestMeta>) -> Response {
    AppError::not_found("route not found")
        .into_http_response(&meta.request_id)
        .into_response()
}

/// Axum adds the `Allow` header.
async fn method_not_allowed(Extension(meta): Extension<RequestMeta>) -> Response {
    let status = StatusCode::METHOD_NOT_ALLOWED;
    failure(
        status,
        "METHOD_NOT_ALLOWED",
        "method not allowed",
        Vec::new(),
        meta,
    )
}

/// The error envelope for failures that exist only over HTTP and so are not an `AppError`.
fn failure(
    status: StatusCode,
    code: &str,
    message: &str,
    details: Vec<FieldDetail>,
    meta: RequestMeta,
) -> Response {
    let error = ErrorBody {
        code: code.into(),
        message: message.into(),
        request_id: meta.request_id,
        details,
    };
    (status, Json(ErrorEnvelope { error })).into_response()
}
