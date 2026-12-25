use http::{HeaderMap, HeaderValue};
use pod_core::{Actor, AppError, RequestMeta, TransportKind};

#[test]
fn metadata_round_trips_and_synthesizes_traceparent() {
    let mut headers = HeaderMap::new();
    headers.insert("x-request-id", HeaderValue::from_static("request-123"));
    headers.insert("x-actor-id", HeaderValue::from_static("user-1"));
    headers.insert("x-baggage-region", HeaderValue::from_static("local"));
    headers.insert("authorization", HeaderValue::from_static("secret"));
    let meta = RequestMeta::from_headers(&headers, TransportKind::Http);
    assert_eq!(meta.request_id, "request-123");
    assert!(meta.actor.is_none());
    assert!(meta.traceparent.as_ref().unwrap().contains(&meta.trace_id));
    let mut outgoing = HeaderMap::new();
    meta.inject_headers(&mut outgoing, "test-service");
    assert_eq!(outgoing["x-request-id"], "request-123");
    assert_eq!(outgoing["x-caller-service"], "test-service");
    assert_eq!(outgoing["x-baggage-region"], "local");
    assert!(!outgoing.contains_key("authorization"));
}

#[test]
fn internal_errors_are_not_disclosed() {
    let error = AppError::internal(std::io::Error::other("password in internal cause"));
    let envelope = error.envelope("request-123");
    assert_eq!(error.http_status(), http::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.grpc_code(), tonic::Code::Internal);
    assert_eq!(envelope.error.message, "internal server error");
    assert_eq!(envelope.error.request_id, "request-123");
}

#[test]
fn grpc_metadata_round_trips() {
    let mut incoming = tonic::metadata::MetadataMap::new();
    incoming.insert("x-request-id", "rpc-123".parse().unwrap());
    incoming.insert("x-actor-id", "user-1".parse().unwrap());
    incoming.insert("x-tenant-id", "tenant".parse().unwrap());
    incoming.insert("x-actor-roles", "admin,dev".parse().unwrap());
    let meta = RequestMeta::from_metadata(&incoming);
    let mut outgoing = tonic::metadata::MetadataMap::new();
    meta.inject_metadata(&mut outgoing, "rpc-service");
    assert_eq!(outgoing.get("x-request-id").unwrap(), "rpc-123");
    assert_eq!(outgoing.get("x-caller-service").unwrap(), "rpc-service");
    assert!(meta.actor.is_none());
    for name in ["x-actor-id", "x-tenant-id", "x-actor-roles"] {
        assert!(outgoing.get(name).is_none());
    }
}

#[test]
fn malformed_traceparent_and_request_id_are_replaced() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-request-id",
        HeaderValue::from_str(&"x".repeat(129)).unwrap(),
    );
    headers.insert(
        "traceparent",
        HeaderValue::from_static("00-00000000000000000000000000000000-0000000000000000-01"),
    );
    let meta = RequestMeta::from_headers(&headers, TransportKind::Http);
    assert_ne!(meta.request_id, "x".repeat(129));
    assert_ne!(meta.trace_id, "00000000000000000000000000000000");
    assert!(meta.traceparent.unwrap().contains(&meta.trace_id));
}

#[test]
fn synthesized_span_ids_are_nonzero_and_diverse() {
    let ids: std::collections::HashSet<_> = (0..1000)
        .map(|_| {
            let meta = RequestMeta::from_headers(&HeaderMap::new(), TransportKind::Http);
            meta.traceparent.unwrap()[36..52].to_owned()
        })
        .collect();
    assert_eq!(ids.len(), 1000);
    assert!(!ids.contains("0000000000000000"));
}

#[test]
fn errors_preserve_sources_and_safe_messages() {
    use std::error::Error;
    let err = AppError::internal(std::io::Error::other("secret cause"));
    assert_eq!(err.to_string(), "internal server error");
    assert_eq!(err.source().unwrap().to_string(), "secret cause");
    let status: tonic::Status = err.into();
    assert_eq!(status.message(), "internal server error");
}

#[test]
fn metadata_limits_and_actor_contract() {
    let mut oversized = HeaderMap::new();
    oversized.insert(
        "x-baggage-large",
        HeaderValue::from_str(&"x".repeat(257)).unwrap(),
    );
    oversized.insert("x-baggage-bad_key", HeaderValue::from_static("bad"));
    assert!(RequestMeta::from_headers(&oversized, TransportKind::Http)
        .baggage
        .is_empty());
    let mut h = HeaderMap::new();
    h.insert(
        "x-request-id",
        HeaderValue::from_str(&"a".repeat(128)).unwrap(),
    );
    h.insert("x-tenant-id", HeaderValue::from_static("tenant"));
    h.insert("x-baggage-bad_key", HeaderValue::from_static("bad"));
    h.insert(
        "x-baggage-oversize",
        HeaderValue::from_str(&"x".repeat(257)).unwrap(),
    );
    for i in 0..17 {
        h.insert(
            http::HeaderName::from_bytes(format!("x-baggage-k{i:02}").as_bytes()).unwrap(),
            HeaderValue::from_static("ok"),
        );
    }
    let m = RequestMeta::from_headers(&h, TransportKind::Http);
    assert_eq!(m.request_id.len(), 128);
    assert!(m.actor.is_none());
    assert_eq!(m.baggage.len(), 16);
    assert!(!m.baggage.contains_key("bad_key"));
    assert!(!m.baggage.contains_key("oversize"));
    h.insert("x-actor-id", HeaderValue::from_static("user"));
    h.insert("x-actor-roles", HeaderValue::from_static("admin, viewer"));
    h.insert("x-caller-service", HeaderValue::from_static("upstream"));
    h.insert(
        "traceparent",
        HeaderValue::from_static("00-0123456789abcdef0123456789abcdef-0123456789abcdef-01"),
    );
    let m = RequestMeta::from_headers(&h, TransportKind::Http);
    assert_eq!(m.trace_id, "0123456789abcdef0123456789abcdef");
    assert!(m.actor.is_none());
    assert_eq!(m.caller_service.as_deref(), Some("upstream"));
    let mut out = HeaderMap::new();
    m.inject_headers(&mut out, "self");
    for name in ["x-actor-id", "x-tenant-id", "x-actor-roles"] {
        assert!(!out.contains_key(name));
    }
    assert_eq!(out["x-caller-service"], "self");
}

#[test]
fn all_error_mappings_and_upstream_round_trips() {
    use pod_core::ErrorKind::*;
    let cases = [
        (InvalidArgument, 400, tonic::Code::InvalidArgument, "safe"),
        (Unauthenticated, 401, tonic::Code::Unauthenticated, "safe"),
        (PermissionDenied, 403, tonic::Code::PermissionDenied, "safe"),
        (NotFound, 404, tonic::Code::NotFound, "safe"),
        (AlreadyExists, 409, tonic::Code::AlreadyExists, "safe"),
        (Conflict, 409, tonic::Code::Aborted, "safe"),
        (RateLimited, 429, tonic::Code::ResourceExhausted, "safe"),
        (
            UpstreamUnavailable,
            502,
            tonic::Code::Unavailable,
            "upstream unavailable",
        ),
        (
            Timeout,
            504,
            tonic::Code::DeadlineExceeded,
            "request timed out",
        ),
        (
            Internal,
            500,
            tonic::Code::Internal,
            "internal server error",
        ),
    ];
    for (kind, http, grpc, message) in cases {
        let e = AppError::new(kind, "safe");
        assert_eq!(e.http_status().as_u16(), http);
        assert_eq!(e.grpc_code(), grpc);
        assert_eq!(e.to_string(), message);
        let envelope = e.envelope("req");
        let response = e.into_http_response("req");
        assert_eq!(response.status().as_u16(), http);
        assert_eq!(
            serde_json::from_str::<pod_core::ErrorEnvelope>(response.body())
                .unwrap()
                .error
                .code,
            envelope.error.code
        );
        let mapped = AppError::from_http(response.status(), Some(envelope));
        let expected = match kind {
            Unauthenticated | PermissionDenied | Internal => UpstreamUnavailable,
            _ => kind,
        };
        assert_eq!(mapped.kind, expected);
        let mapped = AppError::from(tonic::Status::new(grpc, "safe"));
        assert_eq!(mapped.kind, expected);
    }
    let upstream = AppError::from_http(http::StatusCode::UNAUTHORIZED, None);
    assert!(std::error::Error::source(&upstream)
        .unwrap()
        .to_string()
        .contains("401"));
    let e = AppError::invalid_argument("invalid").with_detail("field", "required");
    assert_eq!(e.envelope("req").error.details[0].field, "field");
}

#[test]
fn code_set_actor_is_injected_over_both_transports() {
    let mut meta = RequestMeta::from_headers(&HeaderMap::new(), TransportKind::Http);
    meta.actor = Some(Actor {
        user_id: "user".into(),
        tenant_id: Some("tenant".into()),
        roles: vec!["admin".into(), "viewer".into()],
    });
    let mut headers = HeaderMap::new();
    meta.inject_headers(&mut headers, "service");
    let mut metadata = tonic::metadata::MetadataMap::new();
    meta.inject_metadata(&mut metadata, "service");
    for (key, value) in [
        ("x-actor-id", "user"),
        ("x-tenant-id", "tenant"),
        ("x-actor-roles", "admin,viewer"),
    ] {
        assert_eq!(headers[key], value);
        assert_eq!(metadata.get(key).unwrap(), value);
    }
}

#[test]
fn the_span_of_the_caller_is_replaced() {
    for flags in ["00", "01"] {
        let caller = format!("00-0123456789abcdef0123456789abcdef-0123456789abcdef-{flags}");
        let mut headers = HeaderMap::new();
        headers.insert("traceparent", caller.parse().unwrap());
        let meta = RequestMeta::from_headers(&headers, TransportKind::Http);
        let mut outgoing = HeaderMap::new();
        meta.inject_headers(&mut outgoing, "test");
        let sent = outgoing["traceparent"].to_str().unwrap();
        assert_eq!(sent.len(), caller.len());
        assert_eq!(sent[..36], caller[..36]);
        assert_ne!(sent[36..52], caller[36..52]);
        assert_eq!(sent[52..], caller[52..]);
    }
}
