//! The `proto gen` and `proto check` commands, run as a user would.

mod common;

use common::{workspace, write};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const GENERATED: &str = "crates/service/src/generated";
const CONTRACT: &str = r#"syntax = "proto3";
package a.v1;
message A { string name = 1; }
"#;

fn run(command: &str, dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pod-cli"))
        .args(["proto", command])
        .current_dir(dir)
        .output()
        .unwrap()
}

#[track_caller]
fn succeeds(command: &str, dir: &Path) {
    let output = run(command, dir);
    assert!(output.status.success(), "{output:?}");
}

#[track_caller]
fn fails(command: &str, dir: &Path) -> String {
    let output = run(command, dir);
    assert!(!output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    files
}

#[test]
fn gen_is_deterministic_and_satisfies_check_from_any_directory() {
    let workspace = workspace(&[("api/a.proto", CONTRACT)]);
    let root = workspace.path();
    succeeds("gen", &root.join("proto/api"));
    let first = snapshot(root);
    assert!(first.contains_key(&root.join(GENERATED).join("api/a.rs")));

    succeeds("gen", root);
    assert_eq!(first, snapshot(root));
    succeeds("check", root);
    succeeds("check", &root.join(GENERATED));
    assert_eq!(first, snapshot(root));
}

#[test]
fn a_service_may_have_no_contracts() {
    let workspace = workspace(&[("api/a.proto", CONTRACT)]);
    let root = workspace.path();
    succeeds("gen", root);
    fs::remove_dir_all(root.join("proto/api")).unwrap();
    assert!(fails("check", root).contains("extra: crates/service/src/generated/api/a.rs"));
    succeeds("gen", root);
    succeeds("check", root);
    let module = fs::read_to_string(root.join(GENERATED).join("mod.rs")).unwrap();
    assert!(module.contains("pub use descriptors::FILE_DESCRIPTOR_SET;"));

    fs::remove_dir_all(root.join("proto")).unwrap();
    assert!(fails("gen", root).contains("proto is missing"));
}

#[test]
fn check_reports_drift_without_changing_the_tree() {
    let workspace = workspace(&[("api/a.proto", CONTRACT)]);
    let root = workspace.path();
    assert!(fails("check", root).contains("missing: crates/service/src/generated/mod.rs"));
    assert!(!root.join("crates").exists());

    succeeds("gen", root);
    write(
        root,
        "proto/api/a.proto",
        &CONTRACT.replace("name", "title"),
    );
    fs::remove_file(root.join(GENERATED).join("mod.rs")).unwrap();
    write(root, &format!("{GENERATED}/api/old.rs"), "// stale\n");

    let before = snapshot(root);
    let report = fails("check", root);
    assert_eq!(before, snapshot(root));
    for line in [
        "changed: crates/service/src/generated/api/a.rs",
        "extra: crates/service/src/generated/api/old.rs",
        "missing: crates/service/src/generated/mod.rs",
    ] {
        assert!(report.contains(line), "missing `{line}` in: {report}");
    }
}

#[test]
fn check_reports_stale_reflection_descriptors() {
    let workspace = workspace(&[("api/a.proto", CONTRACT)]);
    let root = workspace.path();
    succeeds("gen", root);
    let descriptors = root.join(GENERATED).join("descriptors.rs");
    let source = fs::read_to_string(&descriptors).unwrap();
    fs::write(&descriptors, source.replace("a.v1", "b.v1")).unwrap();
    let report = fails("check", root);
    assert!(
        report.contains("changed: crates/service/src/generated/descriptors.rs"),
        "{report}"
    );
}

#[test]
fn gen_removes_only_stale_files_it_generated() {
    let workspace = workspace(&[
        ("api/a.proto", CONTRACT),
        ("api/b.proto", &CONTRACT.replace("a.v1", "b.v1")),
    ]);
    let root = workspace.path();
    succeeds("gen", root);
    let handwritten = format!("{GENERATED}/api/notes.rs");
    write(root, &handwritten, "// mine\n");
    fs::remove_file(root.join("proto/api/b.proto")).unwrap();

    succeeds("gen", root);
    assert!(!root.join(GENERATED).join("api/b.rs").exists());
    assert!(root.join(handwritten).exists());
}

/// A generated workspace in which the next `gen` would both rewrite `mod.rs` and remove `api/b.rs`.
fn workspace_with_pending_changes() -> tempfile::TempDir {
    let workspace = workspace(&[
        ("api/a.proto", CONTRACT),
        ("api/b.proto", &CONTRACT.replace("a.v1", "b.v1")),
    ]);
    succeeds("gen", workspace.path());
    fs::remove_file(workspace.path().join("proto/api/b.proto")).unwrap();
    workspace
}

#[track_caller]
fn refuses_to_generate(root: &Path, expected: &str) {
    let before = snapshot(root);
    let error = fails("gen", root);
    assert!(error.contains(expected), "missing `{expected}` in: {error}");
    assert_eq!(before, snapshot(root));
}

#[test]
fn gen_refuses_to_replace_what_it_did_not_generate() {
    let workspace = workspace_with_pending_changes();
    let root = workspace.path();
    let target = root.join(GENERATED).join("api/a.rs");

    fs::write(&target, "// mine\n").unwrap();
    refuses_to_generate(root, "api/a.rs was not generated by pod-cli");

    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    refuses_to_generate(root, "api/a.rs is not a regular file");

    fs::remove_dir(&target).unwrap();
    succeeds("gen", root);
    succeeds("check", root);
}

#[cfg(unix)]
#[test]
fn gen_refuses_to_write_through_symlinks() {
    use std::os::unix::fs::symlink;

    let workspace = workspace_with_pending_changes();
    let root = workspace.path();
    let api = root.join(GENERATED).join("api");
    let outside = tempfile::tempdir().unwrap();

    // Even a link to the correct contents is not a file that `gen` created.
    let target = api.join("a.rs");
    let linked = outside.path().join("a.rs");
    fs::rename(&target, &linked).unwrap();
    symlink(&linked, &target).unwrap();
    refuses_to_generate(root, "api/a.rs is a symlink");

    fs::remove_file(&target).unwrap();
    symlink(outside.path().join("absent.rs"), &target).unwrap();
    let error = fails("gen", root);
    assert!(error.contains("api/a.rs is a symlink"), "{error}");
    assert!(!outside.path().join("absent.rs").exists());

    fs::remove_file(&target).unwrap();
    let moved = outside.path().join("api");
    fs::rename(&api, &moved).unwrap();
    symlink(&moved, &api).unwrap();
    refuses_to_generate(root, "generated/api is a symlink");

    fs::remove_file(&api).unwrap();
    succeeds("gen", root);
    assert!(moved.join("b.rs").exists());
}

#[cfg(unix)]
#[test]
fn gen_keeps_unexpected_symlinks_and_their_targets() {
    use std::os::unix::fs::symlink;

    let workspace = workspace_with_pending_changes();
    let root = workspace.path();
    let generated = root.join(GENERATED);
    let outside = tempfile::tempdir().unwrap();
    let stale = outside.path().join("stale.rs");
    fs::copy(generated.join("api/b.rs"), &stale).unwrap();
    symlink(outside.path(), generated.join("external")).unwrap();
    symlink(&stale, generated.join("api/link.rs")).unwrap();

    succeeds("gen", root);
    assert!(!generated.join("api/b.rs").exists());
    assert!(generated.join("api/link.rs").is_symlink());
    assert!(generated.join("external").is_symlink());
    assert!(stale.exists());
}

#[test]
fn gen_writes_nothing_when_any_contract_is_invalid() {
    let workspace = workspace(&[("api/a.proto", CONTRACT)]);
    let root = workspace.path();
    succeeds("gen", root);
    write(
        root,
        "proto/api/a.proto",
        &CONTRACT.replace("name", "title"),
    );
    write(
        root,
        "proto/api/z.proto",
        r#"syntax = "proto3"; package z.v1; message Z {}
        service S { rpc Watch(Z) returns (stream Z); }"#,
    );
    let before = snapshot(root);
    assert!(fails("gen", root).contains("proto/api/z.proto: z.v1.S.Watch: streaming"));
    assert_eq!(before, snapshot(root));
}

#[test]
fn commands_fail_outside_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    assert!(fails("check", dir.path()).contains("no Cargo workspace found"));
}
