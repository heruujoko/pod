//! `remove-example`: delete the Echo example of the template at the `pod:example:*` comments.
//!
//! In files that the example shares with the rest, it stands between the comments `pod:example:start`
//! and `pod:example:end`, or on single lines with the comment `pod:example:line`.

use crate::{edits::Edits, init::documents, proto};
use anyhow::{ensure, Context, Result};
use std::{fs, path::Path, process::Command};

const MARKERS: [&str; 3] = ["pod:example:start", "pod:example:end", "pod:example:line"];

/// Below `proto/`. The code generated from them is removed too.
const CONTRACTS: [&str; 2] = ["api/echo.proto", "external/upstream.proto"];

/// Other files that belong only to the example.
const FILES: [&str; 13] = [
    "crates/service/src/controllers/echo.rs",
    "crates/service/src/domain/echo.rs",
    "crates/service/src/externals/upstream.rs",
    "crates/service/src/mock_upstream.rs",
    "crates/service/src/service/echo.rs",
    "crates/service/tests/binary/example.rs",
    "crates/service/tests/example_request_logs.rs",
    "crates/service/tests/example_telemetry.rs",
    "crates/service/tests/generated_code.rs",
    "crates/service/tests/service/example_http.rs",
    "crates/service/tests/service/example_propagation.rs",
    "crates/service/tests/service/example_reflection.rs",
    "crates/service/tests/service/support.rs",
];

/// Shared files, and the number of marked places in each.
const SHARED: [(&str, usize); 16] = [
    (".agi/verification/docker-compose.yml", 3),
    (".agi/verification/scripts/run-local.sh", 2),
    (".agi/verification/scripts/stack.sh", 2),
    (".agi/verification/scripts/test-run-local.sh", 1),
    (".agi/verification/scripts/test-stack.sh", 2),
    (".agi/verification/scripts/verify-e2e.sh", 6),
    ("Dockerfile", 1),
    ("crates/service/src/config.rs", 5),
    ("crates/service/src/controllers/mod.rs", 1),
    ("crates/service/src/domain/mod.rs", 1),
    ("crates/service/src/externals/mod.rs", 1),
    ("crates/service/src/lib.rs", 3),
    ("crates/service/src/main.rs", 3),
    ("crates/service/src/service/mod.rs", 1),
    ("crates/service/tests/binary.rs", 2),
    ("crates/service/tests/service/main.rs", 4),
];

/// Also has marked places, but like the documentation, a service may have rewritten it.
const WORKFLOW: &str = ".github/workflows/test.yml";

pub fn remove(root: &Path) -> Result<()> {
    if is_removed(root) {
        println!("the example is already removed");
        return Ok(());
    }

    let mut edits = Edits::new(root);
    for path in CONTRACTS {
        edits.delete(&format!("proto/{path}"))?;
    }
    for path in FILES {
        edits.delete(path)?;
    }
    for (path, expected) in SHARED {
        let found = edits.remove_marked(path, MARKERS)?;
        ensure!(
            found == expected,
            "{path}: found {found} places with `pod:example:` comments instead of {expected}; \
             restore them, or remove the example by hand"
        );
        let contents = edits.contents(path)?;
        for name in ["mock-upstream", "mock_upstream", "EXTERNAL_UPSTREAM"] {
            ensure!(
                !contents.contains(name),
                "{path}: `{name}` is used outside of the example, with which it would be removed; \
                 replace it there first"
            );
        }
    }
    let mut documents = documents(root)?;
    if root.join(WORKFLOW).exists() {
        documents.push(WORKFLOW.into());
    }
    for path in &documents {
        edits.remove_marked(path, MARKERS)?;
    }
    edit_generated(root, &mut edits)?;
    ensure_restorable(root, &edits.changed_paths().collect::<Vec<_>>())?;

    for line in edits.apply()? {
        println!("{line}");
    }
    println!("Run scripts/check.sh to verify the service without the example.");
    Ok(())
}

fn is_removed(root: &Path) -> bool {
    let is_marked = |path: &str| {
        let contents = fs::read_to_string(root.join(path)).unwrap_or_default();
        MARKERS.iter().any(|marker| contents.contains(marker))
    };
    !root.join("proto").join(CONTRACTS[0]).exists()
        && !SHARED.iter().any(|(path, _)| is_marked(path))
}

/// Generate the code from the contracts that remain.
fn edit_generated(root: &Path, edits: &mut Edits) -> Result<()> {
    // Then every difference below comes from the example.
    proto::check(root)?;
    let files = proto::render_without(&root.join("proto"), &CONTRACTS)
        .context("the other contracts must be valid without the example")?;
    for (path, drift) in proto::compare(&files, &root.join(proto::GENERATED))? {
        let shown = format!("{}/{}", proto::GENERATED, path.display());
        match drift {
            proto::Drift::Extra => edits.delete(&shown)?,
            _ => *edits.contents(&shown)? = files[&path].clone(),
        }
    }
    Ok(())
}

/// Fail unless Git can restore the files as they are now.
fn ensure_restorable(root: &Path, paths: &[&str]) -> Result<()> {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(["--no-optional-locks", "--literal-pathspecs"])
            .args(args)
            .arg("--")
            .args(paths)
            .current_dir(root)
            .output()
            .context("cannot run git")
    };
    let output = git(&["status", "--porcelain", "--untracked-files=all"])?;
    ensure!(
        output.status.success(),
        "`git status` failed, so the removed files could not be restored: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    ensure!(
        output.stdout.is_empty(),
        "commit or stash the changes in these files first, because they would be lost:\n{}",
        String::from_utf8_lossy(&output.stdout).trim_end()
    );
    // The status leaves out ignored files.
    let output = git(&["ls-files", "--error-unmatch"])?;
    ensure!(
        output.status.success(),
        "Git does not track every file that would change; commit these, or move them elsewhere:\n{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}
