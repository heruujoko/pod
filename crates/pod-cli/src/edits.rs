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
    /// `None` for a file to delete.
    contents: Option<String>,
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
                    contents: Some(contents),
                });
                self.files.len() - 1
            }
        };
        let contents = self.files[index].contents.as_mut();
        contents.with_context(|| format!("{path} is to be deleted"))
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
            contents: Some(contents.into()),
        });
        Ok(())
    }

    /// Delete an existing file.
    pub fn delete(&mut self, path: &str) -> Result<()> {
        self.contents(path)?;
        let file = self.files.iter_mut().find(|file| file.path == path);
        file.expect("it was just read").contents = None;
        Ok(())
    }

    /// Insert whole lines next to the only comment line that consists of `anchor`.
    pub fn insert(&mut self, path: &str, anchor: &str, side: Side, text: &str) -> Result<()> {
        let contents = self.contents(path)?;
        let mut offset = 0;
        let mut found = Vec::new();
        for line in contents.split_inclusive('\n') {
            if comment(line) == anchor {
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

    /// Remove the lines between each pair of comment lines that consist of `start` and `end`, together
    /// with these two, and each line that contains `single`. Where that leaves a blank line above
    /// another one, a closing brace, or the end of the file, remove it. Return the number of places.
    pub fn remove_marked(&mut self, path: &str, [start, end, single]: [&str; 3]) -> Result<usize> {
        let contents = self.contents(path)?;
        let is_blank = |line: &&str| line.trim().is_empty();
        let mut kept: Vec<&str> = Vec::new();
        let mut places = 0;
        let mut in_block = false;
        let mut after_removal = false;
        for line in contents.split_inclusive('\n') {
            let comment = comment(line);
            if comment == start || comment == end {
                ensure!(
                    in_block == (comment == end),
                    "{path}: the comments `{start}` and `{end}` do not form pairs"
                );
                in_block = !in_block;
                places += usize::from(in_block);
                after_removal = true;
            } else if in_block {
            } else if line.contains(single) {
                places += 1;
                after_removal = true;
            } else {
                let closes = is_blank(&line) || line.trim_start().starts_with('}');
                if after_removal && closes && kept.last().is_some_and(is_blank) {
                    kept.pop();
                }
                kept.push(line);
                after_removal = false;
            }
        }
        ensure!(!in_block, "{path}: the comment `{end}` is missing");
        if after_removal && kept.last().is_some_and(is_blank) {
            kept.pop();
        }
        *contents = kept.concat();
        Ok(places)
    }

    /// The paths of the files that `apply` would write or delete.
    pub fn changed_paths(&self) -> impl Iterator<Item = &str> {
        self.changed().map(|file| file.path.as_str())
    }

    fn changed(&self) -> impl Iterator<Item = &File> {
        self.files
            .iter()
            .filter(|file| file.original != file.contents)
    }

    /// Write or delete the changed files in the order in which they were first used, and return what
    /// was done. If one cannot be changed, restore those before it.
    pub fn apply(self) -> Result<Vec<String>> {
        let changed: Vec<_> = self.changed().collect();
        for (index, file) in changed.iter().enumerate() {
            if let Err(error) = self.write(file) {
                for file in &changed[..=index] {
                    self.restore(file);
                }
                return Err(error).with_context(|| format!("cannot write {}", file.path));
            }
        }
        let report = |file: &&File| match file.contents {
            Some(_) => format!("wrote {}", file.path),
            None => format!("removed {}", file.path),
        };
        Ok(changed.iter().map(report).collect())
    }

    fn write(&self, file: &File) -> io::Result<()> {
        let path = self.root.join(&file.path);
        let Some(contents) = &file.contents else {
            return fs::remove_file(path);
        };
        if file.original.is_none() {
            fs::create_dir_all(path.parent().expect("a file has a parent"))?;
        }
        fs::write(path, contents)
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

/// The text of a line that is only a comment in Rust, shell, YAML, or Markdown.
fn comment(line: &str) -> &str {
    line.trim()
        .trim_start_matches(['/', '#'])
        .trim_start_matches("<!--")
        .trim_end_matches("-->")
        .trim()
}

fn ensure_once(path: &str, what: &str, count: usize) -> Result<()> {
    ensure!(count != 0, "{path}: {what} is missing");
    ensure!(
        count == 1,
        "{path}: {what} occurs {count} times instead of once"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remove(contents: &str) -> Result<(String, usize)> {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f"), contents).unwrap();
        let mut edits = Edits::new(dir.path());
        let places = edits.remove_marked("f", ["start", "end", "single"])?;
        Ok((edits.contents("f")?.clone(), places))
    }

    #[test]
    fn marked_lines_are_removed_with_the_blank_line_that_they_leave() {
        for (contents, expected, places) in [
            ("a\n// start\nb\n// end\nc\n", "a\nc\n", 1),
            ("a\n\n  # start\nb\n\n  # end\n\nc\n", "a\n\nc\n", 1),
            ("a\n\n<!-- start -->\nb\n<!-- end -->\n", "a\n", 1),
            ("a\n\nb // single\nc\nd # single\n", "a\n\nc\n", 2),
            ("a\n\nb // single\nc // single\n", "a\n", 2),
            ("{\n  a\n\n  b // single\n}\n", "{\n  a\n}\n", 1),
            ("a\n\n\nb // the start\n\n", "a\n\n\nb // the start\n\n", 0),
        ] {
            let result = remove(contents).unwrap();
            assert_eq!(result, (expected.to_owned(), places), "{contents}");
        }
    }

    #[test]
    fn unpaired_comments_are_refused() {
        for contents in [
            "// start\n",
            "// end\n",
            "// start\n// start\n// end\n",
            "// start\n// end\n// end\n",
        ] {
            assert!(remove(contents).is_err(), "{contents}");
        }
    }
}
