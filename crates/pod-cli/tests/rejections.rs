//! Every unsupported contract fails generation with a message naming the file, service, and method.

mod common;

use common::workspace;

/// A contract with one service whose method `Get` has the given options, plus extra declarations.
fn contract(signature: &str, http: &str, declarations: &str) -> String {
    let option = if http.is_empty() {
        String::new()
    } else {
        format!("option (google.api.http) = {{ {http} }};")
    };
    format!(
        r#"syntax = "proto3";
package test.v1;
import "google/api/annotations.proto";
service Things {{ rpc Get{signature} {{ {option} }} }}
message Request {{
  string id = 1;
  repeated string tags = 2;
  Nested nested = 3;
  Kind kind = 4;
  bytes raw = 5;
  double ratio = 6;
  map<string, Nested> by_name = 7;
  oneof choice {{ string left = 8; Nested right = 9; }}
}}
message Simple {{ string id = 1; string name = 2; }}
message Nested {{ string value = 1; }}
enum Kind {{ KIND_UNSPECIFIED = 0; }}
{declarations}"#
    )
}

fn error(protos: &[(&str, &str)]) -> String {
    let workspace = workspace(protos);
    let error = pod_cli::proto::render(&workspace.path().join("proto"))
        .expect_err("contract must be rejected");
    format!("{error:#}")
}

#[track_caller]
fn rejects(source: &str, expected: &str) {
    let error = error(&[("api/things.proto", source)]);
    let location = "proto/api/things.proto: test.v1.Things.Get: ";
    assert!(error.contains(location), "missing location in: {error}");
    assert!(error.contains(expected), "missing `{expected}` in: {error}");
}

#[track_caller]
fn rejects_http(http: &str, expected: &str) {
    rejects(&contract("(Request) returns (Simple)", http, ""), expected);
}

#[test]
fn accepts_the_baseline_contract() {
    let source = contract(
        "(Request) returns (Simple)",
        r#"post: "/v1/{id}" body: "*""#,
        "",
    );
    let workspace = workspace(&[("api/things.proto", &source)]);
    pod_cli::proto::render(&workspace.path().join("proto")).unwrap();
}

#[test]
fn rejects_client_streaming() {
    let source = contract("(stream Simple) returns (Simple)", "", "");
    rejects(&source, "streaming RPCs are not supported");
}

#[test]
fn rejects_server_streaming() {
    let source = contract("(Simple) returns (stream Simple)", "", "");
    rejects(&source, "streaming RPCs are not supported");
}

#[test]
fn rejects_single_wildcard_path() {
    rejects_http(r#"post: "/v1/*" body: "*""#, "wildcards");
}

#[test]
fn rejects_double_wildcard_path() {
    rejects_http(r#"post: "/v1/{id=**}" body: "*""#, "wildcards");
}

#[test]
fn rejects_nested_path_template() {
    rejects_http(
        r#"post: "/v1/{id=shelves/*}" body: "*""#,
        "nested templates",
    );
}

#[test]
fn rejects_nested_field_path() {
    rejects_http(
        r#"post: "/v1/{nested.value}" body: "*""#,
        "nested templates",
    );
}

#[test]
fn rejects_partial_segment_parameter() {
    rejects_http(
        r#"post: "/v1/{id}:cancel" body: "*""#,
        "must be a whole `{field}` segment",
    );
}

#[test]
fn rejects_malformed_paths() {
    rejects_http(r#"post: "v1" body: "*""#, "must start with `/`");
    rejects_http(r#"post: "/v1/" body: "*""#, "invalid segment ``");
    rejects_http(r#"post: "/v1/../x" body: "*""#, "invalid segment `..`");
    rejects_http(r#"post: "/v1/:x" body: "*""#, "invalid segment `:x`");
    rejects_http(r#"post: "/v1/a?b" body: "*""#, "invalid segment `a?b`");
}

#[test]
fn rejects_missing_path_field() {
    rejects_http(
        r#"post: "/v1/{absent}" body: "*""#,
        "names `absent`, which is not a field",
    );
}

#[test]
fn rejects_non_scalar_path_fields() {
    for field in ["tags", "nested", "kind", "raw", "ratio", "by_name", "left"] {
        rejects_http(
            &format!(r#"post: "/v1/{{{field}}}" body: "*""#),
            &format!("names `{field}`, which is not a singular string, integer, or bool field"),
        );
    }
}

#[test]
fn rejects_repeated_path_field() {
    rejects_http(
        r#"post: "/v1/{id}/{id}" body: "*""#,
        "uses field `id` twice",
    );
}

#[test]
fn rejects_non_message_body_fields() {
    for field in ["id", "tags", "kind", "by_name", "right"] {
        rejects_http(
            &format!(r#"post: "/v1" body: "{field}""#),
            &format!("`body` names `{field}`, which is not a singular message field"),
        );
    }
    rejects_http(
        r#"post: "/v1" body: "absent""#,
        "`body` names `absent`, which is not a field",
    );
}

#[test]
fn rejects_unbound_non_scalar_query_fields() {
    for field in [
        "repeated string bad = 1;",
        "Nested bad = 1;",
        "Kind bad = 1;",
        "bytes bad = 1;",
        "map<string, string> bad = 1;",
        "oneof choice { string bad = 1; }",
    ] {
        let source = contract(
            "(Query) returns (Simple)",
            r#"get: "/v1""#,
            &format!("message Query {{ {field} }}"),
        );
        rejects(&source, "field `bad` is bound to neither path nor body");
    }
}

#[test]
fn rejects_duplicate_routes_that_differ_only_in_parameter_names() {
    let source = contract(
        "(Simple) returns (Simple)",
        r#"get: "/v1/{id}" additional_bindings { get: "/v1/{name}" }"#,
        "",
    );
    rejects(
        &source,
        "duplicate route `GET /v1/{name}`, already bound by test.v1.Things.Get",
    );
}

#[test]
fn rejects_duplicate_routes_across_incoming_files() {
    let source = contract("(Simple) returns (Simple)", r#"get: "/v1/{id}""#, "");
    let other = source.replace("test.v1", "other.v1");
    let error = error(&[("api/other.proto", &other), ("api/things.proto", &source)]);
    assert!(
        error.contains(
            "proto/api/things.proto: test.v1.Things.Get: duplicate route `GET /v1/{id}`, already bound by other.v1.Things.Get"
        ),
        "{error}"
    );
}

#[test]
fn allows_different_upstreams_to_share_routes() {
    let source = contract("(Simple) returns (Simple)", r#"get: "/v1/{id}""#, "");
    let other = source.replace("test.v1", "other.v1");
    let workspace = workspace(&[
        ("external/other.proto", &other),
        ("external/things.proto", &source),
    ]);
    pod_cli::proto::render(&workspace.path().join("proto")).unwrap();
}

#[test]
fn rejects_the_paths_of_the_probes_for_every_verb() {
    for path in ["/healthz", "/readyz"] {
        for verb in ["get", "post", "put", "patch", "delete"] {
            let expected = format!("path `{path}` is reserved for the probes of this service");
            for http in [
                format!(r#"{verb}: "{path}""#),
                format!(r#"post: "/v1" additional_bindings {{ {verb}: "{path}" }}"#),
            ] {
                rejects(&contract("(Simple) returns (Simple)", &http, ""), &expected);
            }
        }
    }
}

#[test]
fn allows_probe_paths_of_upstreams_and_similar_paths() {
    let probes = r#"get: "/healthz" additional_bindings { get: "/readyz" }"#;
    let similar = r#"get: "/{id}" additional_bindings { get: "/v1/healthz" }"#;
    for (file, http) in [
        ("external/things.proto", probes),
        ("api/things.proto", similar),
    ] {
        let source = contract("(Simple) returns (Simple)", http, "");
        let workspace = workspace(&[(file, &source)]);
        pod_cli::proto::render(&workspace.path().join("proto")).unwrap();
    }
}

#[test]
fn rejects_custom_verbs() {
    rejects_http(
        r#"custom { kind: "HEAD" path: "/v1" }"#,
        "`custom` HTTP verbs are not supported",
    );
}

#[test]
fn rejects_response_body() {
    rejects_http(
        r#"post: "/v1" body: "*" response_body: "id""#,
        "`response_body` is not supported",
    );
}

#[test]
fn rejects_binding_without_verb() {
    rejects_http(r#"body: "*""#, "the HTTP binding has no verb");
}

#[test]
fn rejects_unsupported_additional_binding() {
    rejects_http(
        r#"post: "/v1" body: "*" additional_bindings { custom { kind: "HEAD" path: "/v1" } }"#,
        "`custom` HTTP verbs are not supported",
    );
}

#[test]
fn rejects_well_known_types() {
    let import = "import \"google/protobuf/timestamp.proto\";";
    let field = contract(
        "(Outer) returns (Simple)",
        "",
        &format!("{import} message Outer {{ Inner inner = 1; }} message Inner {{ google.protobuf.Timestamp at = 1; }}"),
    );
    rejects(
        &field,
        "field `test.v1.Inner.at` has type `google.protobuf.Timestamp`; google.protobuf well-known types are not supported",
    );
    let response = contract("(Simple) returns (google.protobuf.Timestamp)", "", import);
    rejects(
        &response,
        "response type `google.protobuf.Timestamp`; google.protobuf well-known types are not supported",
    );
}

#[test]
fn rejects_well_known_types_in_unused_messages() {
    let source = contract(
        "(Simple) returns (Simple)",
        "",
        "import \"google/protobuf/any.proto\"; message Unused { google.protobuf.Any value = 1; }",
    );
    let error = error(&[("api/things.proto", &source)]);
    assert!(
        error.contains(
            "proto/api/things.proto: field `test.v1.Unused.value` has type `google.protobuf.Any`"
        ),
        "{error}"
    );
}

#[test]
fn rejects_unsupported_map_values_once() {
    let source = contract(
        "(Simple) returns (Simple)",
        "",
        r#"import "google/protobuf/timestamp.proto";
        import "shared/shared.proto";
        service Others { rpc Use(Used) returns (Simple); }
        message Used { map<string, google.protobuf.Timestamp> used = 1; }
        message Unused {
          map<string, google.protobuf.Timestamp> times = 1;
          map<string, shared.v1.Shared> shared = 2;
          map<string, shared.v1.Color> colors = 3;
          map<string, Nested> fine = 4;
        }"#,
    );
    let shared = r#"syntax = "proto3"; package shared.v1;
        message Shared {} enum Color { COLOR_UNSPECIFIED = 0; }"#;
    let error = error(&[
        ("api/things.proto", &source),
        ("shared/shared.proto", shared),
    ]);
    for expected in [
        "test.v1.Others.Use: field `test.v1.Used.used` has type `google.protobuf.Timestamp`",
        "things.proto: field `test.v1.Unused.times` has type `google.protobuf.Timestamp`",
        "things.proto: field `test.v1.Unused.shared` has type `shared.v1.Shared` from shared/shared.proto, which is outside",
        "things.proto: field `test.v1.Unused.colors` has type `shared.v1.Color` from shared/shared.proto, which is outside",
    ] {
        assert!(error.contains(expected), "missing `{expected}` in: {error}");
    }
    assert_eq!(error.matches("has type").count(), 4, "{error}");
}

#[test]
fn rejects_types_outside_the_contract_directories() {
    let source = contract(
        "(shared.v1.Shared) returns (Simple)",
        "",
        "import \"shared/shared.proto\";",
    );
    let shared = "syntax = \"proto3\"; package shared.v1; message Shared {}";
    let error = error(&[
        ("api/things.proto", &source),
        ("shared/shared.proto", shared),
    ]);
    assert!(
        error.contains("test.v1.Things.Get: request type `shared.v1.Shared` from shared/shared.proto, which is outside"),
        "{error}"
    );
}

#[test]
fn rejects_rpc_names_that_break_the_generated_code() {
    for name in ["New", "Clone"] {
        let source = contract("(Simple) returns (Simple)", r#"post: "/v1" body: "*""#, "")
            .replace("rpc Get", &format!("rpc {name}"));
        for side in ["api", "external"] {
            let error = error(&[(&format!("{side}/things.proto"), &source)]);
            let expected =
                format!("proto/{side}/things.proto: test.v1.Things.{name}: the name conflicts");
            assert!(
                error.contains(&expected),
                "missing `{expected}` in: {error}"
            );
        }
    }
}

#[test]
fn rejects_rpc_names_that_become_the_same_rust_method() {
    for (first, second, rust) in [
        ("GetThing", "Get_Thing", "get_thing"),
        ("HTTPGet", "HttpGet", "http_get"),
        ("Type", "type", "r#type"),
    ] {
        let service = format!(
            "service Others {{ rpc {first}(Simple) returns (Simple); rpc {second}(Simple) returns (Simple); }}"
        );
        let source = contract("(Simple) returns (Simple)", "", &service);
        let error = error(&[("api/things.proto", &source)]);
        let expected = format!(
            "proto/api/things.proto: test.v1.Others.{second}: generates the same Rust method `{rust}` as `{first}`"
        );
        assert!(
            error.contains(&expected),
            "missing `{expected}` in: {error}"
        );
    }
}

#[test]
fn allows_services_to_share_rpc_names() {
    let source = contract(
        "(Simple) returns (Simple)",
        "",
        "service Others { rpc Get(Simple) returns (Simple); }",
    );
    let workspace = workspace(&[("api/things.proto", &source)]);
    pod_cli::proto::render(&workspace.path().join("proto")).unwrap();
}

#[test]
fn rejects_outgoing_methods_without_http_binding() {
    let source = contract("(Simple) returns (Simple)", "", "");
    let error = error(&[("external/things.proto", &source)]);
    assert!(
        error.contains(
            "proto/external/things.proto: test.v1.Things.Get: a google.api.http binding is required"
        ),
        "{error}"
    );
}

#[test]
fn rejects_unsupported_files() {
    let proto2 = "syntax = \"proto2\"; package a.v1; message A {}";
    assert!(error(&[("api/a.proto", proto2)]).contains("proto/api/a.proto: only proto3"));
    let unpackaged = "syntax = \"proto3\"; message A {}";
    assert!(error(&[("api/a.proto", unpackaged)]).contains("a `package` declaration is required"));
    let a = "syntax = \"proto3\"; package a.v1; message A {}";
    assert!(error(&[("api/nested/a.proto", a)]).contains("directly in proto/api"));
    let b = "syntax = \"proto3\"; package a.v1; message B {}";
    assert!(error(&[("api/a.proto", a), ("api/b.proto", b)]).contains("one package per file"));
    assert!(error(&[]).contains("no contracts found"));
    assert!(error(&[("api/a.proto", "nonsense")]).contains("protoc rejected the contracts"));
}

#[test]
fn reports_every_invalid_method_at_once() {
    let source = contract(
        "(Simple) returns (Simple)",
        r#"get: "/v1/*""#,
        "service Others { rpc Watch(Simple) returns (stream Simple); }",
    );
    let error = error(&[("api/things.proto", &source)]);
    assert!(error.contains("test.v1.Things.Get: "), "{error}");
    assert!(error.contains("test.v1.Others.Watch: "), "{error}");
}
