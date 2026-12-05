//! Transfers: tus uploads that resume through 4b's resume cache (shared with `rustdrive cp`),
//! ranged downloads into `<name>.part`, and the saved queue.
//!
//! The CLI and the TUI may race on one upload: the cache entry only names the tus upload, and
//! the server's offsets make the loser's `PATCH` fail with 409 `offset_mismatch`, which the
//! queue shows as a failed item to resume.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rustdrive_client::resume::{ResumeError, ResumeKey};
use rustdrive_client::{ByteRange, Client, DownloadOptions, NewUpload, UploadTarget};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{HttpRemote, lock};
use crate::remote::{Direction, RemoteError, RemoteResult, Step, Transfer, Upload};

/// Chunk size when the server advertises no multiple (it does: `Rustdrive-Chunk-Multiple`).
const DEFAULT_CHUNK: u64 = 5 * 1024 * 1024;
/// Bytes per download request.
const DOWNLOAD_CHUNK: u64 = 4 * 1024 * 1024;

impl HttpRemote {
    /// Resumes the upload the resume cache names for this file and destination (from the
    /// server's offset), or creates one and records it there.
    pub(super) async fn begin_upload(
        &self,
        source: &Path,
        folder: Uuid,
        name: &str,
    ) -> RemoteResult<Upload> {
        let client = self.client().await?;
        let target = UploadTarget::NewFile {
            parent_id: folder,
            name: name.to_owned(),
        };
        let key =
            ResumeKey::for_file(&self.config.server, source, &target).map_err(local(source))?;
        let resume = &self.config.resume;
        let point = resume.resume_point(&client, &key).await;
        let upload = if let Some(point) = point.map_err(resume_error)? {
            Upload {
                id: point.upload_id,
                offset: point.offset,
            }
        } else {
            let new = NewUpload {
                target,
                length: key.size,
                mime_type: None,
            };
            let id = client.create_upload(&new).await?;
            resume.insert(&key, id).map_err(local(resume.path()))?;
            Upload { id, offset: 0 }
        };
        lock(&self.uploads).insert(upload.id, key);
        Ok(upload)
    }

    /// Sends one chunk of `source` from `offset`; after the last one the cache entry goes.
    pub(super) async fn send_chunk(
        &self,
        source: &Path,
        upload: Uuid,
        offset: u64,
    ) -> RemoteResult<Step> {
        let client = self.client().await?;
        let chunk = self.chunk_size(&client).await;
        let bytes = read_chunk(source, offset, chunk).map_err(local(source))?;
        let ack = client.append_chunk(upload, offset, bytes).await?;
        let complete = ack.file_id.is_some();
        if complete {
            self.forget(upload)?;
        }
        Ok(Step {
            offset: ack.offset,
            complete,
        })
    }

    /// Terminates the upload on the server (one it no longer has is fine) and forgets it.
    pub(super) async fn drop_upload(&self, upload: Uuid) -> RemoteResult<()> {
        let client = self.client().await?;
        match client.terminate_upload(upload).await {
            Err(e) if !matches!(e.status(), Some(404 | 410)) => return Err(e.into()),
            _ => {}
        }
        self.forget(upload)
    }

    fn forget(&self, upload: Uuid) -> RemoteResult<()> {
        let Some(key) = lock(&self.uploads).remove(&upload) else {
            return Ok(());
        };
        let resume = &self.config.resume;
        resume.remove(&key).map_err(local(resume.path()))
    }

    /// The server's chunk multiple, asked once.
    async fn chunk_size(&self, client: &Client) -> u64 {
        *self
            .chunk
            .get_or_init(|| async {
                let advertised = client.upload_options().await.ok();
                advertised
                    .and_then(|c| c.chunk_multiple)
                    .filter(|m| *m > 0)
                    .unwrap_or(DEFAULT_CHUNK)
            })
            .await
    }
}

fn read_chunk(source: &Path, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(source)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `<dest>.part`, where a download collects its bytes.
fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// The bytes an interrupted download already has.
pub(super) fn partial_length(dest: &Path) -> RemoteResult<u64> {
    match fs::metadata(partial_path(dest)) {
        Ok(metadata) => Ok(metadata.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(local(dest)(e)),
    }
}

/// Fetches bytes `offset..` (one chunk) of `file` into `<dest>.part`; renames it to `dest` once
/// all `size` bytes are there. A server that ignores the range sends everything, which then
/// replaces the partial file.
pub(super) async fn fetch_chunk(
    client: &Client,
    file: Uuid,
    dest: &Path,
    offset: u64,
    size: u64,
) -> RemoteResult<Step> {
    let part = partial_path(dest);
    let mut written = offset;
    if offset < size {
        let last = (offset + DOWNLOAD_CHUNK).min(size) - 1;
        let options = DownloadOptions {
            range: Some(ByteRange::Span {
                first: offset,
                last,
            }),
            ..DownloadOptions::default()
        };
        let stream =
            client
                .download(file, &options)
                .await?
                .ok_or_else(|| RemoteError::Protocol {
                    message: "the download answered 304".into(),
                })?;
        let start = if stream.is_partial() { offset } else { 0 };
        let bytes = stream.bytes().await?;
        write_at(&part, start, &bytes).map_err(local(&part))?;
        written = start + bytes.len() as u64;
    } else {
        write_at(&part, 0, &[]).map_err(local(&part))?;
    }
    let complete = written >= size;
    if complete {
        fs::rename(&part, dest).map_err(local(dest))?;
    }
    Ok(Step {
        offset: written,
        complete,
    })
}

/// Writes `bytes` at `offset` of `path`, dropping anything after them.
fn write_at(path: &Path, offset: u64, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.set_len(offset)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(bytes)
}

pub(super) fn remove_partial(dest: &Path) -> RemoteResult<()> {
    match fs::remove_file(partial_path(dest)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(local(dest)(e)),
        _ => Ok(()),
    }
}

/// The saved queue file: each server's unfinished transfers.
#[derive(Debug, Default, Serialize, Deserialize)]
struct QueueFile {
    #[serde(default)]
    servers: BTreeMap<String, Vec<Saved>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    direction: SavedDirection,
    name: String,
    size: u64,
    local: PathBuf,
    remote: Uuid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedDirection {
    Upload,
    Download,
}

impl From<&Transfer> for Saved {
    fn from(t: &Transfer) -> Self {
        Self {
            direction: match t.direction {
                Direction::Upload => SavedDirection::Upload,
                Direction::Download => SavedDirection::Download,
            },
            name: t.name.clone(),
            size: t.size,
            local: t.local.clone(),
            remote: t.remote,
        }
    }
}

impl From<Saved> for Transfer {
    fn from(s: Saved) -> Self {
        Self {
            direction: match s.direction {
                SavedDirection::Upload => Direction::Upload,
                SavedDirection::Download => Direction::Download,
            },
            name: s.name,
            size: s.size,
            local: s.local,
            remote: s.remote,
        }
    }
}

/// A file that is not a queue (from a crash of an older writer) reads as empty: a lost queue
/// only means the user queues again, and uploads still resume through the resume cache.
fn read_queue(path: &Path) -> QueueFile {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn load_queue(path: &Path, server: &str) -> Vec<Transfer> {
    let mut file = read_queue(path);
    let saved = file.servers.remove(&server_key(server)).unwrap_or_default();
    saved.into_iter().map(Transfer::from).collect()
}

/// Replaces this server's entry, through a temporary file renamed over the queue.
pub(super) fn save_queue(path: &Path, server: &str, transfers: &[Transfer]) -> RemoteResult<()> {
    let mut file = read_queue(path);
    let key = server_key(server);
    if transfers.is_empty() {
        file.servers.remove(&key);
    } else {
        file.servers
            .insert(key, transfers.iter().map(Saved::from).collect());
    }
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| RemoteError::Local {
        message: e.to_string(),
    })?;
    write_replacing(path, &bytes).map_err(local(path))
}

fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

fn server_key(server: &str) -> String {
    rustdrive_client::auth::server_key(server)
}

/// A local disk error about `path`.
fn local(path: &Path) -> impl Fn(io::Error) -> RemoteError + '_ {
    move |e| RemoteError::Local {
        message: format!("{}: {e}", path.display()),
    }
}

fn resume_error(error: ResumeError) -> RemoteError {
    match error {
        ResumeError::Cache(e) => RemoteError::Local {
            message: format!("upload resume cache: {e}"),
        },
        ResumeError::Api(e) => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer(direction: Direction, name: &str) -> Transfer {
        Transfer {
            direction,
            name: name.into(),
            size: 42,
            local: PathBuf::from("/tmp").join(name),
            remote: Uuid::from_u128(9),
        }
    }

    #[test]
    fn the_queue_is_saved_per_server_and_survives_a_bad_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/tui-queue.json");
        let a = vec![
            transfer(Direction::Upload, "a.txt"),
            transfer(Direction::Download, "b.txt"),
        ];
        save_queue(&path, "https://one.example/", &a).unwrap();
        save_queue(
            &path,
            "https://two.example",
            &[transfer(Direction::Upload, "c")],
        )
        .unwrap();
        assert_eq!(load_queue(&path, "https://one.example"), a);
        save_queue(&path, "https://one.example", &[]).unwrap();
        assert_eq!(load_queue(&path, "https://one.example"), []);
        assert_eq!(load_queue(&path, "https://two.example").len(), 1);
        fs::write(&path, b"{ truncated").unwrap();
        assert_eq!(load_queue(&path, "https://two.example"), []);
    }

    #[test]
    fn partial_files_grow_at_their_offset_and_go_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("movie.mp4");
        assert_eq!(partial_length(&dest).unwrap(), 0);
        write_at(&partial_path(&dest), 0, b"abcdef").unwrap();
        // A stale tail beyond the offset is dropped.
        write_at(&partial_path(&dest), 3, b"XY").unwrap();
        assert_eq!(fs::read(partial_path(&dest)).unwrap(), b"abcXY");
        assert_eq!(partial_length(&dest).unwrap(), 5);
        remove_partial(&dest).unwrap();
        remove_partial(&dest).unwrap();
        assert_eq!(partial_length(&dest).unwrap(), 0);
    }

    #[test]
    fn chunks_are_read_from_the_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_chunk(&path, 4, 3).unwrap(), b"456");
        assert_eq!(read_chunk(&path, 8, 5).unwrap(), b"89");
    }
}
