//! Changes to several files that are checked in memory first, and then written together.

use anyhow::{ensure, Context, Result};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Where to insert text relative to an anchor, which stays in place.
#[derive(Clone, Copy)]
pub enum Side {
    Above,
    Below,
}

/// Pending changes to files below `root`, with `/`-separated relative paths.
pub struct Edits {
    root: PathBuf,
    files: Vec<File>,
}

struct File {
    path: String,
    /// `None` for a file that does not exist yet.
    original: Option<String>,
    contents: String,
}

impl Edits {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            files: Vec::new(),
        }
    }

    /// The contents of an existing file, including pending changes.
    pub fn contents(&mut self, path: &str) -> Result<&mut String> {
        let index = match self.files.iter().position(|file| file.path == path) {
            Some(index) => index,
            None => {
                let contents = fs::read_to_string(self.root.join(path))
                    .with_context(|| format!("cannot read {path}"))?;
                self.files.push(File {
                    path: path.into(),
                    original: Some(contents.clone()),
                    contents,
                });
                self.files.len() - 1
            }
        };
        Ok(&mut self.files[index].contents)
    }

    /// Add a file. Fails if anything, even a dangling symlink, has that path.
    pub fn create(&mut self, path: &str, contents: &str) -> Result<()> {
        match fs::symlink_metadata(self.root.join(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("cannot inspect {path}")),
            Ok(_) => anyhow::bail!("{path} already exists; move it elsewhere"),
        }
        self.files.push(File {
            path: path.into(),
            original: None,
            contents: contents.into(),
        });
        Ok(())
    }

    /// Insert whole lines next to the only comment line that consists of `anchor`.
    pub fn insert(&mut self, path: &str, anchor: &str, side: Side, text: &str) -> Result<()> {
        let contents = self.contents(path)?;
        let mut offset = 0;
        let mut found = Vec::new();
        for line in contents.split_inclusive('\n') {
            let comment = line.trim().trim_start_matches(['/', '#']).trim_start();
            if comment == anchor {
                found.push(match side {
                    Side::Above => offset,
                    Side::Below => offset + line.len(),
                });
            }
            offset += line.len();
        }
        ensure_once(path, &format!("the comment `{anchor}`"), found.len())?;
        if found[0] > 0 && !contents[..found[0]].ends_with('\n') {
            contents.insert(found[0], '\n');
            found[0] += 1;
        }
        contents.insert_str(found[0], text);
        Ok(())
    }

    /// Replace the only occurrence of `old`.
    pub fn replace(&mut self, path: &str, old: &str, new: &str) -> Result<()> {
        let contents = self.contents(path)?;
        ensure_once(
            path,
            &format!("`{}`", old.trim()),
            contents.matches(old).count(),
        )?;
        *contents = contents.replacen(old, new, 1);
        Ok(())
    }

    /// Write the changed files in the order in which they were first used, and return their paths.
    /// If one cannot be written, restore those before it.
    pub fn apply(self) -> Result<Vec<String>> {
        let changed: Vec<_> = self
            .files
            .iter()
            .filter(|file| file.original.as_ref() != Some(&file.contents))
            .collect();
        for (index, file) in changed.iter().enumerate() {
            if let Err(error) = self.write(file) {
                for file in &changed[..=index] {
                    self.restore(file);
                }
                return Err(error).with_context(|| format!("cannot write {}", file.path));
            }
        }
        Ok(changed.iter().map(|file| file.path.clone()).collect())
    }

    fn write(&self, file: &File) -> io::Result<()> {
        let path = self.root.join(&file.path);
        if file.original.is_none() {
            fs::create_dir_all(path.parent().expect("a file has a parent"))?;
        }
        fs::write(path, &file.contents)
    }

    fn restore(&self, file: &File) {
        let path = self.root.join(&file.path);
        let result = match &file.original {
            Some(original) => fs::write(&path, original),
            None => fs::remove_file(&path),
        };
        match result {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                eprintln!("cannot restore {}: {error}", file.path);
            }
            _ => {}
        }
    }
}

fn ensure_once(path: &str, what: &str, count: usize) -> Result<()> {
    ensure!(count != 0, "{path}: {what} is missing");
    ensure!(
        count == 1,
        "{path}: {what} occurs {count} times instead of once"
    );
    Ok(())
}
