use crate::support::{app, NoUpstream};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn an_empty_message_names_the_field() {
    let response = app(NoUpstream)
        .http
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/echo")
                .header("content-type", "application/json")
                .header("x-request-id", "r-1")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["x-request-id"], "r-1");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "INVALID_ARGUMENT");
    assert_eq!(body["error"]["request_id"], "r-1");
    assert!(!body["error"]["message"].as_str().unwrap().is_empty());
    assert_eq!(
        body["error"]["details"],
        json!([{ "field": "message", "message": "must not be empty" }])
    );
}
#[tokio::test]
async fn generated_path_and_query_rejections_use_the_error_envelope() {
    let app = app(NoUpstream);
    for uri in ["/v1/echo/x?forwardUpstream=maybe", "/v1/echo/%FF"] {
        let response = app
            .http
            .clone()
            .oneshot(
                Request::get(uri)
                    .header("x-request-id", "r-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(response.headers()["x-request-id"], "r-1");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["error"]["code"], "INVALID_ARGUMENT");
        assert_eq!(body["error"]["request_id"], "r-1");
        assert!(!body["error"]["message"].as_str().unwrap().is_empty());
        assert!(body["error"]["details"].is_array());
    }
}
