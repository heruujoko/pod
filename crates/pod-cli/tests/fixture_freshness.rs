//! Keeps `fixtures/generated` in step with the generator. Separate from `generated_contracts`, which
//! may not compile while its generated code is stale.
//!
//! After an intended generator change, refresh the checked-in output with
//! `UPDATE_FIXTURES=1 cargo test -p pod-cli --test fixture_freshness`.

mod common;

use std::fs;

#[path = "fixtures/generated/descriptors.rs"]
#[rustfmt::skip]
mod descriptors;

#[test]
fn fixture_output_is_fresh() {
    let fixtures = common::manifest_dir().join("tests/fixtures");
    let protos = [
        "api/common.proto",
        "api/catalog.proto",
        "external/inventory.proto",
    ]
    .map(|path| {
        (
            path,
            fs::read_to_string(fixtures.join("proto").join(path)).unwrap(),
        )
    });
    let protos: Vec<_> = protos
        .iter()
        .map(|(path, source)| (*path, source.as_str()))
        .collect();
    let workspace = common::workspace(&protos);
    let files = pod_cli::proto::render(&workspace.path().join("proto")).unwrap();

    let output = fixtures.join("generated");
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        for (path, source) in &files {
            common::write(&output, path.to_str().unwrap(), source);
        }
    }
    let drift = pod_cli::proto::compare(&files, &output).unwrap();
    assert!(drift.is_empty(), "{drift:?}");
}

/// Reflection clients ask for a service's file and then for everything it imports.
#[test]
fn descriptor_set_contains_the_contracts_and_all_imports() {
    let pool = prost_reflect::DescriptorPool::decode(descriptors::FILE_DESCRIPTOR_SET).unwrap();
    let files: Vec<_> = pool.files().map(|file| file.name().to_owned()).collect();
    assert_eq!(
        files,
        [
            "api/common.proto",
            "google/api/http.proto",
            "google/protobuf/descriptor.proto",
            "google/api/annotations.proto",
            "api/catalog.proto",
            "external/inventory.proto",
        ]
    );
    // Taken from a locked crate, because every protoc release bundles a different version.
    let bundled = prost_reflect::DescriptorPool::global();
    let name = "google/protobuf/descriptor.proto";
    assert_eq!(
        pool.get_file_by_name(name).unwrap().encode_to_vec(),
        bundled.get_file_by_name(name).unwrap().encode_to_vec(),
    );
}
