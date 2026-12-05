//! The tus upload resume cache (decision D-4b.5 C12), shared by the CLI's `cp` and the TUI's
//! transfer queue: a rerun of either finds the upload an interrupted run started and continues
//! from the server's offset.
//!
//! The cache is one JSON file, `$XDG_CACHE_HOME/rustdrive/uploads.json` (else
//! `~/.cache/rustdrive/uploads.json`). An entry is keyed by the server, the local file
//! (canonical path, size, modification time and SHA-256) and the upload target, so a changed
//! file or another destination never resumes an old upload. Writers replace the file whole; when
//! the CLI and the TUI race, one entry may be lost, which only means that upload starts over.
//! The tus offsets on the server make the losing writer of the upload itself fail cleanly.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::content::UploadTarget;
use crate::local_files::{self, BaseDir};
use crate::{Client, Error};

const CACHE_FILE: &str = "uploads.json";
const HASH_BUFFER: usize = 1 << 20;

/// Identifies one local file's upload to one destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeKey {
    /// The server's base URL, without a trailing slash.
    pub server: String,
    /// The canonical path of the local file.
    pub path: PathBuf,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub modified_ns: u64,
    /// Hex SHA-256 of the file's content.
    pub sha256: String,
    /// The destination: `parent/<id>/<name>` or `version/<file id>`.
    pub target: String,
}

impl ResumeKey {
    /// The key of `path` uploaded to `target` on `server`. Reads and hashes the whole file, so
    /// call it off the async runtime's worker threads (`spawn_blocking`) for large files.
    pub fn for_file(server: &str, path: &Path, target: &UploadTarget) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let metadata = std::fs::metadata(&path)?;
        Ok(Self {
            server: server.trim_end_matches('/').to_owned(),
            size: metadata.len(),
            modified_ns: unix_nanos(metadata.modified()?),
            sha256: sha256_file(&path)?,
            target: target_key(target),
            path,
        })
    }
}

/// A started upload to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumePoint {
    pub upload_id: Uuid,
    /// The server's offset: send the file from here.
    pub offset: u64,
}

/// Why the cache could not answer.
#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    #[error("upload resume cache: {0}")]
    Cache(#[from] io::Error),
    #[error(transparent)]
    Api(#[from] Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(flatten)]
    key: ResumeKey,
    upload_id: Uuid,
    /// Seconds since the Unix epoch.
    created_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    uploads: Vec<Entry>,
}

/// The resume cache file.
#[derive(Debug, Clone)]
pub struct ResumeCache {
    path: PathBuf,
}

impl ResumeCache {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `$XDG_CACHE_HOME/rustdrive/uploads.json`, else `~/.cache/rustdrive/uploads.json`.
    pub fn default_location() -> Option<Self> {
        local_files::rustdrive_path(BaseDir::Cache, CACHE_FILE).map(Self::new)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The upload started for `key`, if any.
    pub fn get(&self, key: &ResumeKey) -> io::Result<Option<Uuid>> {
        Ok(self
            .read()?
            .uploads
            .into_iter()
            .find(|e| e.key == *key)
            .map(|e| e.upload_id))
    }

    /// Records the upload just created for `key`, replacing an older one.
    pub fn insert(&self, key: &ResumeKey, upload_id: Uuid) -> io::Result<()> {
        let mut file = self.read()?;
        file.uploads.retain(|e| e.key != *key);
        file.uploads.push(Entry {
            key: key.clone(),
            upload_id,
            created_at: unix_seconds(SystemTime::now()),
        });
        self.write(&file)
    }

    /// Forgets `key`'s upload: after it completed, or when the server no longer has it.
    pub fn remove(&self, key: &ResumeKey) -> io::Result<()> {
        self.retain(|e| e.key != *key).map(drop)
    }

    /// Forgets uploads created more than `max_age` ago (the server expires unfinished uploads
    /// too); returns how many were dropped.
    pub fn prune_older_than(&self, max_age: Duration) -> io::Result<usize> {
        let cutoff = unix_seconds(SystemTime::now()).saturating_sub(max_age.as_secs());
        self.retain(|e| e.created_at >= cutoff)
    }

    /// Where to continue `key`'s upload: its ID and the server's offset. `None` when nothing
    /// was started, or when the server no longer has the upload (404 or 410) or it has another
    /// length; such an entry is removed, and the caller starts a new upload.
    pub async fn resume_point(
        &self,
        client: &Client,
        key: &ResumeKey,
    ) -> Result<Option<ResumePoint>, ResumeError> {
        let Some(upload_id) = self.get(key)? else {
            return Ok(None);
        };
        let offset = match client.upload_offset(upload_id).await {
            Ok(offset) if offset.length.is_none_or(|len| len == key.size) => offset.offset,
            Ok(_) => return self.forget(key),
            Err(e) if matches!(e.status(), Some(404 | 410)) => return self.forget(key),
            Err(e) => return Err(e.into()),
        };
        Ok(Some(ResumePoint { upload_id, offset }))
    }

    fn forget(&self, key: &ResumeKey) -> Result<Option<ResumePoint>, ResumeError> {
        self.remove(key)?;
        Ok(None)
    }

    /// Keeps the entries `keep` accepts; returns how many were dropped.
    fn retain(&self, keep: impl Fn(&Entry) -> bool) -> io::Result<usize> {
        let mut file = self.read()?;
        let before = file.uploads.len();
        file.uploads.retain(keep);
        let dropped = before - file.uploads.len();
        if dropped > 0 {
            self.write(&file)?;
        }
        Ok(dropped)
    }

    /// The cache's entries. A file that is not a cache (truncated by a crash of an older
    /// writer, or edited by hand) reads as empty: losing resume points must never block an
    /// upload, and the next write replaces it.
    fn read(&self) -> io::Result<CacheFile> {
        Ok(local_files::read_optional(&self.path)?
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default())
    }

    fn write(&self, file: &CacheFile) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        local_files::write_private(&self.path, &bytes)
    }
}

fn target_key(target: &UploadTarget) -> String {
    match target {
        UploadTarget::NewFile { parent_id, name } => format!("parent/{parent_id}/{name}"),
        UploadTarget::NewVersion { file_id } => format!("version/{file_id}"),
    }
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_BUFFER];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}

fn unix_nanos(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn unix_seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_part_of_the_key() {
        let parent = Uuid::from_u128(1);
        assert_eq!(
            target_key(&UploadTarget::NewFile {
                parent_id: parent,
                name: "a.txt".into()
            }),
            format!("parent/{parent}/a.txt")
        );
        assert_eq!(
            target_key(&UploadTarget::NewVersion { file_id: parent }),
            format!("version/{parent}")
        );
    }

    #[test]
    fn the_hash_is_the_files_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc.txt");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
