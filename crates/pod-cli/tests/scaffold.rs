//! `attach` and `init`, run as a user would in copies of this workspace.
//!
//! The tests of `attach` need a workspace without adapters, so they do nothing in a service that has
//! one. Those that compile the result are slow and need the crates.io index. Run them with
//! `cargo test --locked -p pod-cli --test scaffold -- --ignored`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const MANIFEST: &str = "crates/service/Cargo.toml";
const COMPOSE: &str = ".agi/verification/docker-compose.yml";
const ADAPTERS: [&str; 2] = ["postgres", "redis"];
/// Everything that a build, `attach`, or `init` reads.
const COPIED: [&str; 9] = [
    ".agi",
    ".github",
    "Cargo.lock",
    "Cargo.toml",
    "Dockerfile",
    "crates",
    "docs",
    "proto",
    "rust-toolchain.toml",
];

type Tree = BTreeMap<String, String>;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Read the files below `root/path`, keyed by path relative to `root`.
fn read_tree(root: &Path, path: &str, tree: &mut Tree) {
    let absolute = root.join(path);
    if absolute.is_dir() {
        for entry in fs::read_dir(absolute).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            read_tree(root, &format!("{path}/{name}"), tree);
        }
    } else if let Ok(contents) = fs::read_to_string(absolute) {
        tree.insert(path.into(), contents);
    }
}

fn snapshot(root: &Path) -> Tree {
    let mut tree = Tree::new();
    for entry in fs::read_dir(root).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        read_tree(root, &name, &mut tree);
    }
    tree
}

/// A copy of this workspace.
fn copy() -> TempDir {
    let mut tree = Tree::new();
    for path in COPIED {
        read_tree(&root(), path, &mut tree);
    }
    let dir = tempfile::tempdir().unwrap();
    for (path, contents) in &tree {
        write(dir.path(), path, contents);
    }
    dir
}

/// A copy of this workspace, unless it has an adapter already.
fn unattached() -> Option<TempDir> {
    let manifest = fs::read_to_string(root().join(MANIFEST)).unwrap();
    if manifest.contains("# pod:attached:") {
        eprintln!("skipped: this workspace has an adapter");
        return None;
    }
    Some(copy())
}

/// Run `pod-cli` with `cargo` in place of the real one, which `attach` uses to update Cargo.lock.
fn run_with(cargo: &str, root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pod-cli"))
        .args(args)
        .env("CARGO", cargo)
        .current_dir(root)
        .output()
        .unwrap()
}

/// Run `pod-cli` without updating Cargo.lock, which would need the network.
#[track_caller]
fn run(root: &Path, args: &[&str]) -> String {
    let output = run_with("true", root, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Run `pod-cli`, which must fail and change nothing, and return its error.
#[track_caller]
fn refuses(root: &Path, args: &[&str]) -> String {
    let before = snapshot(root);
    let output = run_with("true", root, args);
    assert!(!output.status.success(), "{args:?}: {output:?}");
    assert!(before == snapshot(root), "{args:?} changed files");
    String::from_utf8(output.stderr).unwrap()
}

fn edit(root: &Path, path: &str, change: impl FnOnce(String) -> String) {
    let contents = fs::read_to_string(root.join(path)).unwrap();
    write(root, path, &change(contents));
}

fn current_name() -> String {
    let manifest = fs::read_to_string(root().join(MANIFEST)).unwrap();
    let (_, binary) = manifest.split_once("[[bin]]\nname = \"").unwrap();
    binary.split_once('"').unwrap().0.to_owned()
}

#[test]
fn both_orders_give_equal_results() {
    let Some(one) = unattached() else { return };
    let other = unattached().unwrap();
    let list = |root| run(root, &["attach", "--list"]);
    assert_eq!(
        list(one.path()),
        "postgres  not attached\nredis     not attached\n"
    );

    assert!(run(one.path(), &["attach", "postgres"]).contains("scripts/check.sh"));
    assert_eq!(
        list(one.path()),
        "postgres  attached\nredis     not attached\n"
    );
    run(one.path(), &["attach", "redis"]);
    assert_eq!(list(one.path()), "postgres  attached\nredis     attached\n");

    run(other.path(), &["attach", "redis"]);
    run(other.path(), &["attach", "postgres"]);
    assert!(snapshot(one.path()) == snapshot(other.path()));
}

#[test]
fn attaching_again_keeps_edits() {
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    for adapter in ADAPTERS {
        run(root, &["attach", adapter]);
        let source = format!("crates/service/src/persistence/{adapter}.rs");
        edit(root, &source, |code| code + "// mine\n");
    }
    fs::remove_file(root.join("crates/service/migrations/0001_init.sql")).unwrap();
    edit(root, COMPOSE, |yaml| {
        yaml.replace("postgres:16-alpine", "postgres:17-alpine")
    });
    edit(root, MANIFEST, |toml| {
        toml.replace("\"uuid\",\n", "\"uuid\",\n    \"json\",\n")
    });

    let before = snapshot(root);
    for adapter in ADAPTERS {
        let output = run(root, &["attach", adapter]);
        assert!(output.contains("already attached"), "{output}");
    }
    assert!(before == snapshot(root));
}

#[test]
fn a_missing_or_duplicated_anchor_changes_nothing() {
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    let mut anchors = Vec::new();
    for (path, contents) in snapshot(root) {
        if path.starts_with("crates/pod-cli/") || path.starts_with("docs/") {
            continue;
        }
        for line in contents.lines() {
            if let Some((_, name)) = line.split_once(" pod:attach:") {
                anchors.push((path.clone(), line.to_owned(), format!("pod:attach:{name}")));
            }
        }
    }
    assert!(anchors.len() > 10, "{anchors:?}");

    for (path, line, anchor) in anchors {
        let original = fs::read_to_string(root.join(&path)).unwrap();
        for (replacement, problem) in [
            (String::new(), "is missing"),
            (format!("{line}\n{line}\n"), "occurs 2 times"),
        ] {
            write(
                root,
                &path,
                &original.replacen(&format!("{line}\n"), &replacement, 1),
            );
            for adapter in ADAPTERS {
                if (adapter, anchor.as_str()) == ("redis", "pod:attach:binary-test-needs") {
                    continue;
                }
                let error = refuses(root, &["attach", adapter]);
                let expected = format!("{path}: the comment `{anchor}` {problem}");
                assert!(error.contains(&expected), "missing `{expected}`: {error}");
            }
        }
        write(root, &path, &original);
    }
}

#[test]
fn files_and_dependencies_of_others_are_refused() {
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    for (adapter, path) in [
        ("postgres", "crates/service/src/persistence/postgres.rs"),
        ("postgres", "crates/service/migrations/0001_init.sql"),
        ("postgres", "crates/service/build.rs"),
        ("redis", "crates/service/src/persistence/redis.rs"),
    ] {
        write(root, path, "mine");
        let error = refuses(root, &["attach", adapter]);
        assert!(error.contains(&format!("{path} already exists")), "{error}");
        fs::remove_file(root.join(path)).unwrap();

        std::os::unix::fs::symlink("absent", root.join(path)).unwrap();
        let error = refuses(root, &["attach", adapter]);
        assert!(error.contains(&format!("{path} already exists")), "{error}");
        fs::remove_file(root.join(path)).unwrap();
    }

    let manifest = fs::read_to_string(root.join(MANIFEST)).unwrap();
    for (adapter, dependency) in [("postgres", "sqlx"), ("redis", "redis")] {
        for line in [
            format!("[dependencies]\n{dependency} = \"0\""),
            format!("[dependencies]\n\"{dependency}\" = \"0\""),
            format!("[dependencies.\"{dependency}\"]\nversion = \"0\"\n\n[dependencies]"),
            format!("[target.\'cfg(unix)\'.dependencies]\nalias = {{ package = \"{dependency}\", version = \"0\" }}\n\n[dependencies]"),
            format!("[dependencies]\n{dependency}.workspace = true"),
            format!("[dependencies.{dependency}]\nversion = \"0\"\n\n[dependencies]"),
        ] {
            write(
                root,
                MANIFEST,
                &manifest.replacen("[dependencies]", &line, 1),
            );
            let error = refuses(root, &["attach", adapter]);
            let expected = format!("already depends on {dependency}");
            assert!(error.contains(&expected), "{error}");
        }
    }
}

#[test]
fn invalid_edited_manifest_changes_nothing() {
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    edit(root, MANIFEST, |manifest| {
        let manifest = manifest.replace("# pod:attach:deps", "# moved");
        format!("{manifest}\n[package.metadata]\n# pod:attach:deps\nredis = \"1\"\n")
    });
    let error = refuses(root, &["attach", "redis"]);
    assert!(error.contains("invalid"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_failed_write_restores_every_file() {
    use std::os::unix::fs::PermissionsExt;

    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    // Written last.
    let manifest = root.join(MANIFEST);
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o444)).unwrap();
    if fs::OpenOptions::new().write(true).open(&manifest).is_ok() {
        eprintln!("skipped: root ignores permissions");
        return;
    }
    let error = refuses(root, &["attach", "postgres"]);
    assert!(
        error.contains(&format!("cannot write {MANIFEST}")),
        "{error}"
    );
}

#[test]
fn a_failed_lock_update_is_explained_and_can_be_repeated() {
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    let output = run_with("false", root, &["attach", "redis"]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("run `cargo run -p pod-cli -- attach redis`"),
        "{error}"
    );

    let output = run(root, &["attach", "redis"]);
    assert!(output.contains("already attached"), "{output}");
    assert!(output.contains("updated Cargo.lock"), "{output}");
}

#[test]
fn init_renames_every_place_and_can_be_repeated() {
    let workspace = copy();
    let root = workspace.path();
    let original_name = current_name();
    let docs = format!("# {original_name}\n\n`docker run {original_name}:local`\n");
    write(root, "README.md", &docs);
    write(root, ".agents/skills/verify/SKILL.md", &docs);
    write(root, "docs/plans/plan.md", &docs);
    let original = snapshot(root);

    run(root, &["init", "first-name"]);
    run(root, &["init", "second-name"]);
    let renamed = snapshot(root);
    for (path, expected) in [
        (MANIFEST, "[[bin]]\nname = \"second-name\"\n"),
        ("Dockerfile", "ARG BIN=second-name\n"),
        (COMPOSE, "\nname: second-name-local\n"),
        (COMPOSE, "${IMAGE:-second-name:local}"),
        (
            ".agi/verification/scripts/stack.sh",
            "project=\"second-name-local-",
        ),
        (
            ".agi/verification/scripts/verify-e2e.sh",
            "project=\"second-name-e2e-",
        ),
        (
            "crates/service/src/config.rs",
            "DEFAULT_SERVICE_NAME: &str = \"second-name\"",
        ),
        (
            "crates/service/tests/binary.rs",
            "CARGO_BIN_EXE_second-name",
        ),
    ] {
        assert!(renamed[path].contains(expected), "{path}: {expected}");
    }
    for (path, contents) in &renamed {
        assert!(!contents.contains("first-name") || path.starts_with("crates/pod-cli/"));
        let kept = ["crates/pod-", "docs/plans/", "Cargo", "proto/"];
        if kept.iter().any(|prefix| path.starts_with(prefix)) {
            assert!(original[path] == *contents, "{path} changed");
        } else if original_name == "pod-service" {
            assert!(!contents.contains(&original_name), "left in {path}");
        }
    }

    let output = run(root, &["init", "second-name"]);
    assert!(output.contains("already named second-name"), "{output}");
    assert!(renamed == snapshot(root));

    run(root, &["init", &original_name]);
    for (path, contents) in snapshot(root) {
        // Documents are left alone if the name could be an ordinary word.
        if original_name.contains('-') || !path.ends_with(".md") {
            assert!(original[&path] == contents, "{path} was not restored");
        }
    }
}

#[test]
fn init_leaves_ambiguous_names_in_documents() {
    let workspace = copy();
    let root = workspace.path();
    run(root, &["init", "echo"]);
    write(root, "README.md", "Run `echo hi`.\n");
    let output = run(root, &["init", "other"]);
    assert!(output.contains("left README.md"), "{output}");
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    assert_eq!(readme, "Run `echo hi`.\n");
}

#[test]
fn init_changes_nothing_if_it_fails() {
    let workspace = copy();
    let root = workspace.path();
    let error = refuses(root, &["init", "service"]);
    assert!(error.contains("`service` is reserved"), "{error}");
    let error = refuses(root, &["init", "Not_Valid"]);
    assert!(error.contains("invalid name"), "{error}");

    let dockerfile = fs::read_to_string(root.join("Dockerfile")).unwrap();
    let line = format!("ARG BIN={}", current_name());
    for (replacement, problem) in [
        ("ARG BIN".to_owned(), "is missing"),
        (format!("{line}\n{line}"), "occurs 2 times"),
    ] {
        write(root, "Dockerfile", &dockerfile.replace(&line, &replacement));
        let error = refuses(root, &["init", "new-name"]);
        let expected = format!("Dockerfile: `{line}` {problem}");
        assert!(error.contains(&expected), "missing `{expected}`: {error}");
    }
}

#[test]
fn attach_and_init_can_run_in_either_order() {
    let Some(one) = unattached() else { return };
    let other = unattached().unwrap();
    let (init, attach) = (["init", "new-name"], ["attach", "postgres"]);
    run(one.path(), &init);
    run(one.path(), &attach);
    run(other.path(), &attach);
    run(other.path(), &init);
    assert!(snapshot(one.path()) == snapshot(other.path()));
}

/// Attach the adapters, rename the service, and check the result as `scripts/check.sh` does.
fn compiles(adapters: &[&str], name: Option<&str>) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(workspace) = unattached() else {
        return;
    };
    let root = workspace.path();
    let cargo = std::env::var("CARGO").unwrap();
    let commands = adapters
        .iter()
        .map(|adapter| ["attach", adapter])
        .chain(name.map(|name| ["init", name]));
    for args in commands {
        let output = run_with(&cargo, root, &args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    for args in [
        "fmt --all --check",
        "clippy --workspace --all-targets --locked -- -D warnings",
        "test --locked -p service",
    ] {
        let status = Command::new(&cargo)
            .args(args.split(' '))
            // Shared, so that the dependencies are compiled only once.
            .env("CARGO_TARGET_DIR", self::root().join("target/scaffold"))
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "cargo {args}");
    }
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn postgres_compiles() {
    compiles(&["postgres"], None);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn redis_compiles() {
    compiles(&["redis"], None);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn both_compile_in_a_renamed_service() {
    // The longest name, because it must not make rustfmt break lines.
    compiles(
        &["redis", "postgres"],
        Some("a-name-that-has-the-maximum-length-of-40"),
    );
}
