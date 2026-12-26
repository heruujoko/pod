//! `attach`, `init`, and `remove-example`, run as a user would in copies of this workspace.
//!
//! The tests of `attach` need a workspace without adapters, so they do nothing in a service that has
//! one. Those of `remove-example` do nothing once the example is removed. Those that compile the result are slow and need the crates.io index. Run them with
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
/// What `remove-example` changes besides.
const DOCUMENTS: [&str; 3] = [".agents", "AGENTS.md", "README.md"];
/// It must not make rustfmt break lines.
const LONGEST_NAME: &str = "a-name-that-has-the-maximum-length-of-40";
const EXAMPLE_CONTRACT: &str = "proto/api/echo.proto";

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
        if name != ".git" {
            read_tree(root, &name, &mut tree);
        }
    }
    tree
}

/// A copy of this workspace.
fn copy() -> TempDir {
    copy_of(&COPIED)
}

fn copy_of(paths: &[&str]) -> TempDir {
    let mut tree = Tree::new();
    for path in paths {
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

/// A committed copy of this workspace and its documents, unless the example is removed already.
fn with_example() -> Option<TempDir> {
    if !root().join(EXAMPLE_CONTRACT).exists() {
        eprintln!("skipped: this workspace has no example");
        return None;
    }
    let workspace = copy_of(&[&COPIED[..], &DOCUMENTS].concat());
    git(workspace.path(), &["init", "--quiet"]);
    commit(workspace.path());
    Some(workspace)
}

/// Use only the repository in the current directory, even if a Git hook runs these tests.
fn ignore_outer_repository(command: &mut Command) -> &mut Command {
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command
}

#[track_caller]
fn git(root: &Path, args: &[&str]) {
    let status = ignore_outer_repository(&mut Command::new("git"))
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=none"])
        .args(["-c", "core.excludesFile=none"])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn commit(root: &Path) {
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "--allow-empty", "-m", "test"]);
}

/// Run `pod-cli` with `cargo` in place of the real one, which `attach` uses to update Cargo.lock.
fn run_with(cargo: &str, root: &Path, args: &[&str]) -> Output {
    ignore_outer_repository(&mut Command::new(env!("CARGO_BIN_EXE_pod-cli")))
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
    let manifest = fs::read_to_string(one.path().join(MANIFEST)).unwrap();
    assert!(!manifest.contains("chrono"), "chrono is unmaintained");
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

/// Whether the text names a part of the example.
fn names_example(path: &str, text: &str) -> bool {
    let names: &[&str] = if path.ends_with(".sh") {
        // There, `echo` is usually the command.
        &["Echo", "/echo", "_echo"]
    } else {
        &["Echo", "echo"]
    };
    let upstream = ["mock-upstream", "mock_upstream", "mock upstream"];
    let settings = ["EXTERNAL_UPSTREAM", "UPSTREAM_TRANSPORT", "UPSTREAM_HTTP"];
    let mut names = names.iter().chain(&upstream).chain(&settings);
    names.any(|name| text.contains(name))
}

#[test]
fn removing_the_example_leaves_no_trace_and_can_be_repeated() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    let output = run(root, &["remove-example"]);
    for line in [
        "removed proto/api/echo.proto",
        "removed crates/service/src/generated/api/echo.rs",
        "wrote README.md",
        "scripts/check.sh",
    ] {
        assert!(output.contains(line), "missing `{line}` in: {output}");
    }
    run(root, &["proto", "check"]);

    let removed = snapshot(root);
    for (path, contents) in &removed {
        // The tools stay as they are, and the plans are history.
        if path.starts_with("crates/pod-cli/") || path.starts_with("docs/plans/") {
            continue;
        }
        assert!(!names_example(path, path), "{path} is left");
        for line in contents.lines() {
            let left = line.contains("pod:example") || names_example(path, line);
            assert!(!left, "left in {path}: {line}");
        }
    }

    // The changes are not committed, but nothing is left to do.
    let output = run(root, &["remove-example"]);
    assert!(output.contains("already removed"), "{output}");
    assert!(removed == snapshot(root));
}

#[test]
fn removing_the_example_again_keeps_changes() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    run(root, &["remove-example"]);
    commit(root);
    let generated = "crates/service/src/generated";
    git(root, &["checkout", "--quiet", "HEAD^", "--", generated]);
    edit(root, &format!("{generated}/mod.rs"), |code| {
        code + "// mine\n"
    });
    let changed = snapshot(root);
    let output = run(root, &["remove-example"]);
    assert!(output.contains("already removed"), "{output}");
    assert!(changed == snapshot(root), "the change was lost");
}

#[test]
fn the_example_is_not_removed_if_another_contract_uses_it() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    write(
        root,
        "proto/api/own.proto",
        r#"syntax = "proto3";
package own.v1;
import "api/echo.proto";
message Own { pod.api.echo.v1.EchoRequest request = 1; }
"#,
    );
    run(root, &["proto", "gen"]);
    commit(root);
    let error = refuses(root, &["remove-example"]);
    for expected in ["api/own.proto", "api/echo.proto", "without the example"] {
        assert!(error.contains(expected), "missing `{expected}`: {error}");
    }
}

#[test]
fn the_example_is_not_removed_from_files_that_git_ignores() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    write(root, ".gitignore", "NOTES.md\n");
    commit(root);
    // Without a marked place, it would not be changed.
    write(root, "NOTES.md", "mine\n");
    write(root, "docs/NOTES.md", "mine <!-- pod:example:line -->\n");
    let error = refuses(root, &["remove-example"]);
    assert!(error.contains("docs/NOTES.md"), "{error}");
    fs::remove_file(root.join("docs/NOTES.md")).unwrap();
    run(root, &["remove-example"]);
}

#[test]
fn the_example_can_be_removed_at_any_time() {
    let result = |commands: [&[&str]; 4]| {
        let workspace = with_example()?;
        for args in commands {
            run(workspace.path(), args);
            commit(workspace.path());
        }
        Some(snapshot(workspace.path()))
    };
    if unattached().is_none() {
        return;
    }
    let remove: &[&str] = &["remove-example"];
    let init: &[&str] = &["init", "new-name"];
    let (postgres, redis): (&[&str], &[&str]) = (&["attach", "postgres"], &["attach", "redis"]);
    let Some(first) = result([remove, init, postgres, redis]) else {
        return;
    };
    for order in [
        [init, remove, redis, postgres],
        [postgres, remove, init, redis],
        [redis, postgres, init, remove],
    ] {
        let other = result(order).unwrap();
        for (path, contents) in &first {
            assert!(other.get(path) == Some(contents), "{path} in {order:?}");
        }
        assert_eq!(first.len(), other.len());
    }
}

#[test]
fn code_of_the_service_outlives_the_example() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    let contract = "syntax = \"proto3\";\npackage own.v1;\nmessage Own {}\n";
    write(root, "proto/api/own.proto", contract);
    run(root, &["proto", "gen"]);
    for module in ["controllers", "domain", "service"] {
        let path = format!("crates/service/src/{module}/mod.rs");
        edit(root, &path, |code| code + "pub mod own;\n");
    }
    // Rewritten documents have no marked places.
    write(root, "README.md", "# Mine\n");
    fs::remove_dir_all(root.join(".github")).unwrap();
    commit(root);

    run(root, &["remove-example"]);
    let removed = snapshot(root);
    assert_eq!(removed["README.md"], "# Mine\n");
    assert_eq!(removed["proto/api/own.proto"], contract);
    assert!(removed.contains_key("crates/service/src/generated/api/own.rs"));
    assert!(removed["crates/service/src/domain/mod.rs"].ends_with("\n\npub mod own;\n"));
}

#[test]
fn the_example_is_not_removed_if_a_place_was_changed() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    #[track_caller]
    fn refuses_after(
        root: &Path,
        path: &str,
        expected: &str,
        change: impl FnOnce(String) -> String,
    ) {
        edit(root, path, change);
        commit(root);
        let error = refuses(root, &["remove-example"]);
        assert!(error.contains(path), "missing `{path}`: {error}");
        assert!(error.contains(expected), "missing `{expected}`: {error}");
        git(root, &["reset", "--quiet", "--hard", "HEAD^"]);
    }
    let mut places = 0;
    for (path, contents) in snapshot(root) {
        if path.starts_with("crates/pod-cli/")
            || path.starts_with(".github/")
            || path.ends_with(".md")
        {
            continue;
        }
        let marked = contents
            .lines()
            .filter(|line| line.contains("pod:example:"));
        let marked: Vec<_> = marked.collect();
        places += marked.len();
        // The first and the last one of each file.
        for line in marked.first().into_iter().chain(marked.last()) {
            let expected = if line.contains(":line") {
                "restore them"
            } else {
                "the comment"
            };
            refuses_after(root, &path, expected, |text| text.replacen(line, "", 1));
        }
    }
    assert!(places > 40, "{places}");

    refuses_after(root, COMPOSE, "`mock-upstream` is used", |yaml| {
        yaml.replace(
            "      SERVICE_NAME: service\n",
            "      OWN: http://mock-upstream\n",
        )
    });
    let domain = "crates/service/src/domain/echo.rs";
    fs::remove_file(root.join(domain)).unwrap();
    commit(root);
    let error = refuses(root, &["remove-example"]);
    assert!(error.contains(&format!("cannot read {domain}")), "{error}");
}

#[test]
fn the_example_is_not_removed_if_changes_would_be_lost() {
    let Some(workspace) = with_example() else {
        return;
    };
    let root = workspace.path();
    // The tool does not touch this one.
    edit(root, "Cargo.toml", |toml| toml + "# mine\n");
    for path in ["crates/service/src/mock_upstream.rs", "Dockerfile"] {
        edit(root, path, |text| text + "// mine\n");
        let error = refuses(root, &["remove-example"]);
        assert!(error.contains("commit or stash"), "{error}");
        assert!(
            error.contains(path) && !error.contains("Cargo.toml"),
            "{error}"
        );
        git(root, &["checkout", "--", path]);
    }

    let history = root.join(".git");
    fs::rename(&history, root.join("history")).unwrap();
    // Even if the temporary directory is in a repository, that one does not have these files.
    let error = refuses(root, &["remove-example"]);
    assert!(
        error.contains("`git status` failed") || error.contains("commit or stash"),
        "{error}"
    );
    fs::rename(root.join("history"), &history).unwrap();
    run(root, &["remove-example"]);
}

/// Run the commands, and check the result as `scripts/check.sh` does.
fn compiles(commands: &[&[&str]]) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let workspace = if commands.contains(&&["remove-example"][..]) {
        unattached().and_then(|_| with_example())
    } else {
        unattached()
    };
    let Some(workspace) = workspace else {
        return;
    };
    let root = workspace.path();
    let cargo = std::env::var("CARGO").unwrap();
    for args in commands {
        let output = run_with(&cargo, root, args);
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
    compiles(&[&["attach", "postgres"]]);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn redis_compiles() {
    compiles(&[&["attach", "redis"]]);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn both_compile_in_a_renamed_service() {
    compiles(&[
        &["attach", "redis"],
        &["attach", "postgres"],
        &["init", LONGEST_NAME],
    ]);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn a_service_without_the_example_compiles() {
    compiles(&[&["remove-example"]]);
}

#[test]
#[ignore = "slow, and needs the crates.io index"]
fn both_compile_in_a_renamed_service_without_the_example() {
    compiles(&[
        &["remove-example"],
        &["attach", "postgres"],
        &["attach", "redis"],
        &["init", LONGEST_NAME],
    ]);
}
