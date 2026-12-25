pub mod attach;
pub mod edits;
pub mod example;
pub mod init;
pub mod local_env;
pub mod proto;
pub mod smoke;

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

/// Find the workspace root at or above `start`.
pub fn workspace_root(start: &Path) -> Result<PathBuf> {
    for dir in start.ancestors() {
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap_or_default();
        if manifest.lines().any(|line| line.trim() == "[workspace]") {
            return Ok(dir.to_owned());
        }
    }
    bail!(
        "no Cargo workspace found at or above {}; run pod-cli from inside the repository",
        start.display()
    )
}
