//! The `smoke` command, run as a user would against a loopback server.

mod common;

#[allow(dead_code, unused_imports)] // The template's API is wider than these tests need.
#[path = "fixtures/generated/mod.rs"]
#[rustfmt::skip]
mod generated;

use generated::{
    api::catalog::*,
    external::inventory::inventory_service_server::{InventoryService, InventoryServiceServer},
};
use pod_core::{RequestLayer, TransportKind};
use serde_json::{json, Value};
use std::process::{Command, Output};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

const GET_ITEM: &str = "fixture.inventory.v1.InventoryService/GetItem";

struct Inventory;

#[tonic::async_trait]
impl InventoryService for Inventory {
    /// Returns the request with the received `x-tag` header as its label.
    async fn get_item(
        &self,
        request: Request<GetItemRequest>,
    ) -> Result<Response<GetItemRequest>, Status> {
        let tag = request.metadata().get("x-tag").cloned();
        let mut item = request.into_inner();
        if item.id == 404 {
            return Err(Status::not_found("no such item"));
        }
        if let Some(tag) = tag {
            item.label = tag.to_str().unwrap().into();
        }
        Ok(Response::new(item))
    }

    async fn replace_item(&self, _: Request<Item>) -> Result<Response<Item>, Status> {
        unimplemented!()
    }
    async fn update_item(
        &self,
        _: Request<UpdateItemRequest>,
    ) -> Result<Response<UpdateItemRequest>, Status> {
        unimplemented!()
    }
    async fn delete_item(
        &self,
        _: Request<DeleteItemRequest>,
    ) -> Result<Response<DeleteItemRequest>, Status> {
        unimplemented!()
    }
    async fn r#type(&self, _: Request<Keywords>) -> Result<Response<Keywords>, Status> {
        unimplemented!()
    }
    async fn ping(&self, _: Request<Nothing>) -> Result<Response<Nothing>, Status> {
        unimplemented!()
    }
}

async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        tonic::transport::Server::builder()
            .layer(RequestLayer::new(TransportKind::Grpc, "inventory"))
            .add_service(InventoryServiceServer::new(Inventory))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    endpoint
}

/// Run `smoke` in a workspace with the fixture contracts and one that has a streaming method.
fn smoke(endpoint: &str, method: &str, args: &[&str]) -> Output {
    let workspace = common::workspace(&[
        (
            "api/common.proto",
            include_str!("fixtures/proto/api/common.proto"),
        ),
        (
            "api/catalog.proto",
            include_str!("fixtures/proto/api/catalog.proto"),
        ),
        (
            "external/inventory.proto",
            include_str!("fixtures/proto/external/inventory.proto"),
        ),
        (
            "api/watch.proto",
            r#"syntax = "proto3"; package watch.v1; message W {}
            service Watcher { rpc Down(W) returns (stream W); rpc Up(stream W) returns (W); }"#,
        ),
    ]);
    Command::new(env!("CARGO_BIN_EXE_pod-cli"))
        .args(["smoke", "--endpoint", endpoint, "--method", method])
        .args(args)
        .current_dir(workspace.path())
        .output()
        .unwrap()
}

/// Run `smoke`, which must fail without printing a result, and return its error.
#[track_caller]
fn fails(endpoint: &str, method: &str, args: &[&str]) -> String {
    let output = smoke(endpoint, method, args);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_the_response_and_its_metadata() {
    let output = smoke(
        &serve().await,
        GET_ITEM,
        &[
            "--json",
            r#"{"id": "7", "pageSize": 2}"#,
            "-H",
            "x-request-id: abc",
            "-H",
            "X-Tag:a: b",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        printed["response"],
        json!({ "id": "7", "shelf": "", "pageSize": 2, "customLabel": "a: b", "ratio": 0.0 })
    );
    assert_eq!(printed["metadata"]["x-request-id"], "abc");
}

#[tokio::test(flavor = "multi_thread")]
async fn grpc_errors_are_reported_with_code_and_message() {
    let error = fails(&serve().await, GET_ITEM, &["--json", r#"{"id": 404}"#]);
    assert!(
        error.contains("gRPC error NotFound: no such item"),
        "{error}"
    );
}

#[test]
fn unreachable_and_silent_servers_are_reported() {
    // Accepts connections, but never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", silent.local_addr().unwrap());
    let error = fails(&endpoint, GET_ITEM, &["--timeout-ms", "300"]);
    assert!(error.contains("no response within 300 ms"), "{error}");

    drop(silent);
    let error = fails(&endpoint, GET_ITEM, &[]);
    assert!(error.contains("cannot connect"), "{error}");
}

#[test]
fn invalid_arguments_are_explained() {
    // Nothing listens here, so an error about the arguments shows that no call was attempted.
    let endpoint = "http://127.0.0.1:1";
    for (method, expected) in [
        ("GetItem", "must have the form package.Service/Method"),
        ("a.v1.Nope/GetItem", "unknown service `a.v1.Nope`"),
        (
            "fixture.inventory.v1.InventoryService/Nope",
            "has no method `Nope`; it has: GetItem,",
        ),
        ("watch.v1.Watcher/Down", "is a streaming method"),
        ("watch.v1.Watcher/Up", "is a streaming method"),
    ] {
        let error = fails(endpoint, method, &[]);
        assert!(error.contains(expected), "missing `{expected}` in: {error}");
    }
    for json in ["{", "[]", "{} {}", r#"{"nope": 1}"#, r#"{"id": true}"#] {
        let error = fails(endpoint, GET_ITEM, &["--json", json]);
        let expected = "--json is not a valid fixture.catalog.v1.GetItemRequest";
        assert!(error.contains(expected), "{json}: {error}");
    }
    let error = fails("not a url", GET_ITEM, &[]);
    assert!(error.contains("invalid --endpoint"), "{error}");
}

#[test]
fn invalid_headers_are_explained_without_values() {
    for (header, expected) in [
        ("hunter2", "header 1 must have the form `name: value`"),
        (": hunter2", "header 1 has an invalid"),
        ("a b: hunter2", "header 1 has an invalid"),
        ("token-bin: hunter2", "header 1 has an invalid or binary"),
        ("x-a: hunter2\u{e9}", "header `x-a` has a value"),
        ("grpc-timeout: hunter2", "header `grpc-timeout` is reserved"),
        ("Content-Type: hunter2", "header `content-type` is reserved"),
    ] {
        let error = fails("http://127.0.0.1:1", GET_ITEM, &["-H", header]);
        assert!(error.contains(expected), "missing `{expected}` in: {error}");
        assert!(!error.contains("hunter2"), "{error}");
    }
}
