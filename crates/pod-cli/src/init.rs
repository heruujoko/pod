//! `init`: name the service after cloning the template.

use crate::edits::Edits;
use anyhow::{bail, ensure, Context, Result};
use std::{fs, path::Path};

const MANIFEST: &str = "crates/service/Cargo.toml";

/// Every place outside the documentation that contains the name, written as `{}`.
const PLACES: [(&str, &str); 8] = [
    ("Dockerfile", "ARG BIN={}\n"),
    (".agi/verification/docker-compose.yml", "\nname: {}-local\n"),
    (".agi/verification/docker-compose.yml", "${IMAGE:-{}:local}"),
    (".agi/verification/scripts/stack.sh", "project=\"{}-local-"),
    (
        ".agi/verification/scripts/verify-e2e.sh",
        "project=\"{}-e2e-",
    ),
    (
        "crates/service/src/config.rs",
        "const DEFAULT_SERVICE_NAME: &str = \"{}\";",
    ),
    ("crates/service/tests/binary.rs", "CARGO_BIN_EXE_{}\""),
    // Last, because the current name is read from here: an interrupted run can be repeated.
    (MANIFEST, "\nname = \"{}\"\n"),
];

/// Longer names would make rustfmt break lines that contain them.
const MAX_LENGTH: usize = 40;

/// Names of other crates of the workspace, and those that Cargo does not allow for binaries.
const RESERVED: [&str; 8] = [
    "service",
    "pod-cli",
    "pod-core",
    "build",
    "deps",
    "examples",
    "incremental",
    "test",
];

pub fn init(root: &Path, name: &str) -> Result<()> {
    validate(name)?;
    let manifest = fs::read_to_string(root.join(MANIFEST))
        .with_context(|| format!("cannot read {MANIFEST}"))?;
    let current = binary_name(&manifest)?;
    if current == name {
        println!("the service is already named {name}");
        return Ok(());
    }
    let mut edits = Edits::new(root);
    for (path, place) in PLACES {
        edits.replace(
            path,
            &place.replace("{}", &current),
            &place.replace("{}", name),
        )?;
    }
    let mut by_hand = Vec::new();
    for path in documents(root)? {
        let contents = edits.contents(&path)?;
        let renamed = rename_words(contents, &current, name);
        if renamed == *contents {
            continue;
        }
        // A name such as `billing` is also an ordinary word.
        if current.contains('-') {
            *contents = renamed;
        } else {
            by_hand.push(path);
        }
    }
    for line in edits.apply()? {
        println!("{line}");
    }
    for path in by_hand {
        println!("left {path}: rename `{current}` by hand where it means the service");
    }
    println!("renamed {current} to {name}");
    Ok(())
}

fn validate(name: &str) -> Result<()> {
    let characters = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    ensure!(
        name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.chars().all(characters)
            && !name.contains("--")
            && !name.ends_with('-')
            && name.len() <= MAX_LENGTH,
        "invalid name `{name}`: use at most {MAX_LENGTH} lowercase letters, digits, and single \
         hyphens between them, starting with a letter"
    );
    // Only keywords fail to parse as an identifier here.
    let keyword = !name.contains('-') && syn::parse_str::<syn::Ident>(name).is_err();
    ensure!(
        !keyword && !RESERVED.contains(&name),
        "the name `{name}` is reserved; choose another one"
    );
    Ok(())
}

/// The name in the only `[[bin]]` section.
fn binary_name(manifest: &str) -> Result<String> {
    let mut sections = manifest.split("[[bin]]").skip(1);
    let (Some(section), None) = (sections.next(), sections.next()) else {
        bail!("{MANIFEST} must have exactly one [[bin]] section");
    };
    section
        .lines()
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .with_context(|| format!("{MANIFEST}: the [[bin]] section has no line `name = \"...\"`"))
}

/// Markdown files at the root and in the documentation directories, except the plans, which are
/// history.
pub(crate) fn documents(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(dir) = pending.pop() {
        let context = || format!("cannot list {}", root.join(&dir).display());
        for entry in fs::read_dir(root.join(&dir)).with_context(context)? {
            let entry = entry.with_context(context)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = format!("{dir}{name}");
            let kind = entry.file_type().with_context(context)?;
            if kind.is_file() && name.ends_with(".md") {
                found.push(path);
            } else if kind.is_dir()
                && path != "docs/plans"
                && (!dir.is_empty() || ["docs", ".agents", ".agi"].contains(&&*name))
            {
                pending.push(format!("{path}/"));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Replace `old` where it is a whole name, or is followed by a suffix from `PLACES`.
fn rename_words(text: &str, old: &str, new: &str) -> String {
    let in_word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let mut renamed = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, _) in text.match_indices(old) {
        let end = start + old.len();
        let rest = &text[end..];
        let suffixed = rest.starts_with("-local") || rest.starts_with("-e2e");
        if !text[..start].ends_with(in_word) && (suffixed || !rest.starts_with(in_word)) {
            renamed.push_str(&text[copied..start]);
            renamed.push_str(new);
            copied = end;
        }
    }
    renamed.push_str(&text[copied..]);
    renamed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated() {
        let longest = "a".repeat(MAX_LENGTH);
        for name in ["billing", "billing-service", "a1-2b", &longest] {
            assert!(validate(name).is_ok(), "{name}");
        }
        let too_long = "a".repeat(MAX_LENGTH + 1);
        for name in [
            "",
            "Billing",
            "1billing",
            "-billing",
            "billing-",
            "bil--ling",
            "bil_ling",
            "bil ling",
            "bil/ling",
            "bil.ling",
            "\u{e9}t\u{e9}",
            "a\n",
            "service",
            "pod-cli",
            "pod-core",
            "test",
            "build",
            "async",
            "fn",
            "yield",
            &too_long,
        ] {
            assert!(validate(name).is_err(), "{name}");
        }
    }

    #[test]
    fn only_whole_names_are_renamed_in_documents() {
        let text = "a-b (`a-b:local`) a-b-local, a-b-e2e-1; not a-b-c, x-a-b, a-bc. Ends with a-b";
        assert_eq!(
            rename_words(text, "a-b", "new"),
            "new (`new:local`) new-local, new-e2e-1; not a-b-c, x-a-b, a-bc. Ends with new"
        );
    }

    #[test]
    fn the_current_name_comes_from_the_only_binary() {
        let manifest = "[package]\nname = \"service\"\n\n[[bin]]\nname = \"x\"\npath = \"y\"\n";
        assert_eq!(binary_name(manifest).unwrap(), "x");
        for invalid in [
            "[package]\nname = \"service\"\n",
            "[[bin]]\n[dependencies]\nname = \"x\"\n",
            "[[bin]]\nname = \"x\"\n[[bin]]\nname = \"y\"\n",
        ] {
            assert!(binary_name(invalid).is_err(), "{invalid}");
        }
    }
}
