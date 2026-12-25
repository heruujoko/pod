mod support;

#[tokio::test]
async fn fixture_serves_the_supplied_handler_on_both_transports() {
    let server = support::Running::start(support::app(|meta, probe| async move {
        Ok(support::ProbeReply {
            message: probe.message,
            request_id: meta.request_id,
            ..Default::default()
        })
    }))
    .await;
    let response = reqwest::Client::new()
        .post(format!("{}/probe", server.http))
        .header("x-request-id", "fixture-http")
        .json(&serde_json::json!({"message":"hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: support::ProbeReply = response.json().await.unwrap();
    assert_eq!(body.message, "hello");
    assert_eq!(body.request_id, "fixture-http");
    let response = server
        .client()
        .call(support::request(
            "hello",
            &[("x-request-id", "fixture-grpc")],
        ))
        .await
        .unwrap();
    assert_eq!(response.into_inner().request_id, "fixture-grpc");
    server.shutdown.cancel();
    support::within("shutdown", server.finished)
        .await
        .unwrap()
        .unwrap();
}
