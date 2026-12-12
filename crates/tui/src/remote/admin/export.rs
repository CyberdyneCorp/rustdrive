//! A local file written whole or not at all, for audit exports: the bytes go to a sibling
//! `<name>.partial` first, and the file appears under its own name only once every byte is
//! written. A failure (or a drop before [`NewFile::finish`]) removes the partial file, so a
//! retry under the same name works and nothing half-written looks like a real export. An
//! existing file is never replaced. On unix the file is owner-only (0600): an audit log names
//! subjects and nodes.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::local;
use crate::remote::RemoteResult;

#[derive(Debug)]
pub struct NewFile {
    path: PathBuf,
    partial: PathBuf,
    /// `None` once finished.
    file: Option<File>,
}

impl NewFile {
    /// Starts the file at `path`; an existing file there is an error.
    pub fn create(path: &Path) -> RemoteResult<Self> {
        if path.exists() {
            let exists = std::io::Error::from(std::io::ErrorKind::AlreadyExists);
            return Err(local(path, &exists));
        }
        let partial = partial_of(path);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(&partial)
            .map_err(|error| local(&partial, &error))?;
        Ok(Self {
            path: path.to_owned(),
            partial,
            file: Some(file),
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> RemoteResult<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        file.write_all(bytes).map_err(|e| local(&self.path, &e))
    }

    /// Every byte is written: the file takes its name, unless one appeared there meanwhile
    /// (never replaced: linking refuses an existing name).
    pub fn finish(mut self) -> RemoteResult<()> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        let flushed = file.flush().and_then(|()| file.sync_all());
        drop(file);
        let linked = flushed.and_then(|()| std::fs::hard_link(&self.partial, &self.path));
        let _ = std::fs::remove_file(&self.partial);
        linked.map_err(|e| local(&self.path, &e))
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.partial);
        }
    }
}

/// `<path>.partial`.
fn partial_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().map_or_else(OsString::new, OsString::from);
    name.push(".partial");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_appears_only_when_finished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut file = NewFile::create(&path).unwrap();
        file.write(b"{\"seq\":1}\n").unwrap();
        assert!(!path.exists(), "not under its name while written");
        assert!(dir.path().join("audit.jsonl.partial").exists());
        file.finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"seq\":1}\n");
        assert!(!dir.path().join("audit.jsonl.partial").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_export_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut file = NewFile::create(&path).unwrap();
        file.write(b"{\"seq\":1}\n").unwrap();
        file.finish().unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_failure_midway_leaves_nothing_and_the_name_free() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        {
            let mut file = NewFile::create(&path).unwrap();
            file.write(b"{\"seq\":1}\n").unwrap();
            // The stream failed here: the export returns its error and drops the file.
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let retry = NewFile::create(&path).unwrap();
        retry.finish().unwrap();
        assert!(path.exists());
    }

    #[test]
    fn an_existing_file_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        std::fs::write(&path, b"keep").unwrap();
        assert!(NewFile::create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        // One that appears while the export runs is not replaced either.
        let other = dir.path().join("late.jsonl");
        let mut file = NewFile::create(&other).unwrap();
        file.write(b"new").unwrap();
        std::fs::write(&other, b"late").unwrap();
        assert!(file.finish().is_err());
        assert_eq!(std::fs::read(&other).unwrap(), b"late");
        assert!(!dir.path().join("late.jsonl.partial").exists());
    }
}
