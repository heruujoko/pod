use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

/// A workspace with the vendored Google protos and the given files below `proto/`.
pub fn workspace(protos: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "Cargo.toml", "[workspace]\n");
    for name in ["annotations", "http"] {
        let vendored = format!("proto/vendor/google/api/{name}.proto");
        let source = fs::read_to_string(manifest_dir().join("../..").join(&vendored)).unwrap();
        write(dir.path(), &vendored, &source);
    }
    for (path, source) in protos {
        write(dir.path(), &format!("proto/{path}"), source);
    }
    dir
}

pub fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

pub fn manifest_dir() -> PathBuf {
    env!("CARGO_MANIFEST_DIR").into()
}
