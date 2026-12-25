//! Compiles and exercises code generated from `fixtures/proto`, which covers contract features the
//! template's own protos do not use.

#[allow(dead_code, unused_imports)] // The template's API is wider than these tests need.
#[path = "fixtures/generated/mod.rs"]
#[rustfmt::skip]
mod generated;

use axum::http::StatusCode;
use generated::{
    api::catalog::{self, item::Source, *},
    api::common::{Kind, Money},
    external::inventory::{self, *},
};
use pod_core::{client::ClientConfig, RequestLayer, RequestMeta, Result, TransportKind};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;

struct Loopback;

macro_rules! loopback {
    ($($method:ident($message:ty)),* $(,)?) => {
        #[async_trait::async_trait]
        impl CatalogServiceController for Loopback {
            $(async fn $method(&self, _: RequestMeta, req: $message) -> Result<$message> {
                Ok(req)
            })*
        }

        #[async_trait::async_trait]
        impl inventory::inventory_service_server::InventoryService for Loopback {
            $(async fn $method(
                &self,
                request: tonic::Request<$message>,
            ) -> std::result::Result<tonic::Response<$message>, tonic::Status> {
                Ok(tonic::Response::new(request.into_inner()))
            })*
        }
    };
}

loopback! {
    get_item(GetItemRequest),
    replace_item(Item),
    update_item(UpdateItemRequest),
    delete_item(DeleteItemRequest),
    r#type(Keywords),
    ping(Nothing),
}

async fn serve_http() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = CatalogServiceHttpRouter::router(Arc::new(Loopback))
        .layer(RequestLayer::new(TransportKind::Http, "catalog"));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint
}

async fn serve_grpc() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        tonic::transport::Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, "inventory"))
            .add_service(inventory::inventory_service_server::InventoryServiceServer::new(Loopback))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    endpoint
}

fn item(id: &str) -> Item {
    Item {
        id: id.into(),
        tags: vec!["a".into(), "b".into()],
        counts: HashMap::from([("x".into(), 1)]),
        price: Some(Money {
            units: i64::MAX,
            currency: "EUR".into(),
        }),
        kind: Kind::Book.into(),
        source: Some(Source::HttpCode(404)),
        url: "https://example.com".into(),
    }
}

#[tokio::test]
async fn clients_round_trip_every_method_over_both_transports() {
    for (transport, endpoint) in [
        (TransportKind::Http, serve_http().await),
        (TransportKind::Grpc, serve_grpc().await),
    ] {
        let client = InventoryServiceTransportClient::new(
            transport,
            ClientConfig {
                endpoint,
                timeout: Duration::from_secs(5),
                service_name: "test".into(),
            },
        )
        .unwrap();
        let meta = RequestMeta::from_headers(&Default::default(), transport);

        for verbose in [None, Some(false), Some(true)] {
            let get = GetItemRequest {
                id: i64::MIN,
                shelf: "a&b=c d/é".into(),
                page_size: -3,
                verbose,
                label: "100%+1".into(),
                ratio: 0.1,
            };
            assert_eq!(client.get_item(&meta, get.clone()).await.unwrap(), get);
        }
        let replace = item("a/b c é?#%");
        assert_eq!(
            client.replace_item(&meta, replace.clone()).await.unwrap(),
            replace
        );
        for item in [Some(item("other")), None] {
            let update = UpdateItemRequest {
                id: Some(7),
                dry_run: true,
                item,
            };
            assert_eq!(
                client.update_item(&meta, update.clone()).await.unwrap(),
                update
            );
        }
        let delete = DeleteItemRequest { self_: "x".into() };
        assert_eq!(
            client.delete_item(&meta, delete.clone()).await.unwrap(),
            delete
        );
        let keywords = Keywords {
            r#type: "t".into(),
            r#match: true,
            r#async: "a".into(),
        };
        assert_eq!(
            client.r#type(&meta, keywords.clone()).await.unwrap(),
            keywords
        );
        client.ping(&meta, Nothing {}).await.unwrap();
    }
}

#[tokio::test]
async fn http_client_rejects_path_values_that_would_change_the_route() {
    let client = InventoryServiceHttpClient::new(&ClientConfig {
        endpoint: serve_http().await,
        timeout: Duration::from_secs(5),
        service_name: "test".into(),
    })
    .unwrap();
    let meta = RequestMeta::from_headers(&Default::default(), TransportKind::Http);
    for value in ["", ".", ".."] {
        let request = DeleteItemRequest {
            self_: value.into(),
        };
        let error = client.delete_item(&meta, request).await.unwrap_err();
        assert_eq!(error.http_status(), StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(
            error.upstream(),
            Some("fixture.inventory.v1.InventoryService/DeleteItem")
        );
    }
    let unset = UpdateItemRequest::default();
    let error = client.update_item(&meta, unset).await.unwrap_err();
    assert_eq!(error.http_status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn client_errors_name_the_method() {
    for transport in [TransportKind::Http, TransportKind::Grpc] {
        let client = InventoryServiceTransportClient::new(
            transport,
            ClientConfig {
                // Nothing can listen on port 0.
                endpoint: "http://127.0.0.1:0".into(),
                timeout: Duration::from_secs(5),
                service_name: "test".into(),
            },
        )
        .unwrap();
        let meta = RequestMeta::from_headers(&Default::default(), transport);
        let replace = client.replace_item(&meta, item("1")).await.unwrap_err();
        let keywords = Keywords {
            r#type: "t".into(),
            ..Default::default()
        };
        let r#type = client.r#type(&meta, keywords).await.unwrap_err();
        let ping = client.ping(&meta, Nothing {}).await.unwrap_err();
        for (error, method) in [(replace, "ReplaceItem"), (r#type, "Type"), (ping, "Ping")] {
            assert_eq!(error.http_status(), StatusCode::BAD_GATEWAY);
            let expected = format!("fixture.inventory.v1.InventoryService/{method}");
            assert_eq!(error.upstream(), Some(expected.as_str()), "{transport:?}");
        }
    }
}

async fn call(method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request =
        reqwest::Client::new().request(method.parse().unwrap(), serve_http().await + path);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

#[tokio::test]
async fn path_fields_override_body_and_query_fields() {
    let (status, body) = call(
        "PUT",
        "/v1/items/path",
        Some(json!({ "id": "body", "text": "ignored", "URL": "u" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], "path");
    assert_eq!(body["URL"], "u");

    let query = "?id=not-a-number&shelf=query&pageSize=2&customLabel=l&verbose=true&unknown=1";
    let (status, body) = call("GET", &format!("/v1/shelves/path/items/5{query}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "id": 5, "shelf": "path", "pageSize": 2, "verbose": true, "customLabel": "l", "ratio": 0.0 })
    );
}

#[tokio::test]
async fn body_field_binding_reads_query_and_ignores_body_name_in_query() {
    let (status, body) = call(
        "PATCH",
        "/v1/items/9?dryRun=true&item=x&id=1",
        Some(json!({ "id": "nested" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], 9);
    assert_eq!(body["dryRun"], true);
    assert_eq!(body["item"]["id"], "nested");
}

#[tokio::test]
async fn invalid_path_and_query_values_name_the_field() {
    for (path, field) in [
        ("/v1/items/abc", "id"),
        ("/v1/items/1?pageSize=abc", "pageSize"),
        ("/v1/items/1?verbose=maybe", "verbose"),
        ("/v1/type/a/maybe", "match"),
    ] {
        let (status, body) = call("GET", path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(body["error"]["code"], "INVALID_ARGUMENT");
        assert_eq!(body["error"]["details"][0]["field"], field, "{body}");
    }
    // The route parameter is called `id` here, but this method calls the field `self`.
    let (status, body) = call("DELETE", "/v1/items/%FF", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["details"][0]["field"], "self");
}

#[test]
fn json_uses_proto_json_names() {
    let json = serde_json::to_value(item("1")).unwrap();
    assert_eq!(json["URL"], "https://example.com");
    assert_eq!(json["source"], json!({ "HTTPCode": 404 }));
    let parsed: catalog::Item = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, item("1"));
}
