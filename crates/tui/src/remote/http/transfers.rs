//! Transfers: tus uploads that resume through 4b's resume cache (shared with `rustdrive cp`),
//! ranged downloads of one pinned version into a partial file, and the saved queue.
//!
//! The CLI and the TUI may race on one upload: the cache entry only names the tus upload, and
//! the server's offsets make the loser's `PATCH` fail with 409 `offset_mismatch`, which the
//! queue shows as a failed item to resume.
//!
//! A download never replaces a local file: an existing destination is refused before the first
//! byte and again when the finished partial file moves into place. Its partial file is named
//! after the version it reads (`<name>.<version>.rdpart`), so no file this TUI did not write is
//! ever taken for one, and a new version starts a fresh one.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
        let target = upload_target(folder, name);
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

    /// Terminates the upload on the server (one it no longer has is fine) and forgets it:
    /// `upload` when the queue knows it, else the one the resume cache names for `transfer`.
    pub(super) async fn drop_upload(
        &self,
        transfer: &Transfer,
        upload: Option<Uuid>,
    ) -> RemoteResult<()> {
        let target = upload_target(transfer.remote, &transfer.name);
        // A source deleted since leaves only the upload this run knows.
        let key = ResumeKey::for_file(&self.config.server, &transfer.local, &target).ok();
        let resume = &self.config.resume;
        let cached = match &key {
            Some(key) => resume.get(key).map_err(local(resume.path()))?,
            None => None,
        };
        let Some(id) = upload.or(cached) else {
            return Ok(());
        };
        let client = self.client().await?;
        match client.terminate_upload(id).await {
            Err(e) if !matches!(e.status(), Some(404 | 410)) => return Err(e.into()),
            _ => {}
        }
        self.forget(id)?;
        // The entry for this file names this upload: an entry naming another one (a later
        // `rustdrive cp`) is not ours to drop.
        if let Some(key) = key.filter(|_| cached == Some(id)) {
            resume.remove(&key).map_err(local(resume.path()))?;
        }
        Ok(())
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

fn upload_target(folder: Uuid, name: &str) -> UploadTarget {
    UploadTarget::NewFile {
        parent_id: folder,
        name: name.to_owned(),
    }
}

fn read_chunk(source: &Path, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(source)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `<dest>.<version>.rdpart`, where a download of that version collects its bytes.
fn partial_path(t: &Transfer) -> PathBuf {
    let mut name = t.local.file_name().unwrap_or_default().to_os_string();
    let version = t.version.unwrap_or(t.remote);
    name.push(format!(".{}.rdpart", version.simple()));
    t.local.with_file_name(name)
}

/// Where a download continues: the bytes its partial file already has. A destination that
/// exists is refused.
pub(super) fn start_download(t: &Transfer) -> RemoteResult<u64> {
    refuse_existing(&t.local)?;
    match fs::metadata(partial_path(t)) {
        Ok(metadata) => Ok(metadata.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(local(&t.local)(e)),
    }
}

fn refuse_existing(dest: &Path) -> RemoteResult<()> {
    match fs::symlink_metadata(dest) {
        Ok(_) => Err(already_exists(dest)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(local(dest)(e)),
    }
}

fn already_exists(dest: &Path) -> RemoteError {
    RemoteError::Local {
        message: format!(
            "{}: already exists; a download never replaces a local file",
            dest.display()
        ),
    }
}

/// Fetches bytes `offset..` (one chunk) of the pinned version into the partial file, and moves
/// it to the destination once all `size` bytes are there. A server that ignores the range sends
/// everything, which then replaces the partial file.
pub(super) async fn fetch_chunk(client: &Client, t: &Transfer, offset: u64) -> RemoteResult<Step> {
    let part = partial_path(t);
    let mut written = offset;
    if offset < t.size {
        let last = (offset + DOWNLOAD_CHUNK).min(t.size) - 1;
        let options = DownloadOptions {
            version_id: t.version,
            range: Some(ByteRange::Span {
                first: offset,
                last,
            }),
            ..DownloadOptions::default()
        };
        let stream =
            client
                .download(t.remote, &options)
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
    let complete = written >= t.size;
    if complete {
        move_into_place(&part, &t.local)?;
    }
    Ok(Step {
        offset: written,
        complete,
    })
}

/// Moves the finished partial file to `dest` unless something is there by now: a hard link
/// fails on an existing name, so nothing is ever replaced.
fn move_into_place(part: &Path, dest: &Path) -> RemoteResult<()> {
    match fs::hard_link(part, dest) {
        Ok(()) => fs::remove_file(part).map_err(local(part)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(already_exists(dest)),
        // A file system without hard links: check, then rename.
        Err(_) => {
            refuse_existing(dest)?;
            fs::rename(part, dest).map_err(local(dest))
        }
    }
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

pub(super) fn remove_partial(t: &Transfer) -> RemoteResult<()> {
    let part = partial_path(t);
    match fs::remove_file(&part) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(local(&part)(e)),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<Uuid>,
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
            version: t.version,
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
            version: s.version,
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

/// Replaces this server's entry. The caller serialises saves ([`HttpRemote`]'s queue lock), so
/// no two read-change-write cycles interleave.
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
    write_private(path, &bytes).map_err(local(path))
}

/// Replaces `path` with `bytes` through a temporary file of its own (process ID and a counter,
/// mode 0600) renamed over it, as the resume cache beside it is written: a reader never sees
/// half a file, and concurrent writers never share a temporary file.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temp = path.as_os_str().to_owned();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    temp.push(format!(".{}-{id}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    let written = write_new_private(&temp, bytes).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

fn write_new_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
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
    use std::sync::{Arc, Barrier, Mutex};

    use super::*;

    fn transfer(direction: Direction, name: &str) -> Transfer {
        Transfer {
            direction,
            name: name.into(),
            size: 42,
            local: PathBuf::from("/tmp").join(name),
            remote: Uuid::from_u128(9),
            version: (direction == Direction::Download).then(|| Uuid::from_u128(10)),
        }
    }

    fn download_into(dir: &Path, name: &str, version: u128) -> Transfer {
        Transfer {
            local: dir.join(name),
            version: Some(Uuid::from_u128(version)),
            ..transfer(Direction::Download, name)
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

    #[cfg(unix)]
    #[test]
    fn the_queue_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tui-queue.json");
        fs::write(&path, b"{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        save_queue(
            &path,
            "https://one.example",
            &[transfer(Direction::Upload, "a")],
        )
        .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// Saves from many threads at once, serialised as `HttpRemote::save_queue` serialises
    /// them: none fails on a shared temporary file and the file holds the last one written.
    #[test]
    fn concurrent_saves_neither_fail_nor_mix() {
        let dir = tempfile::tempdir().unwrap();
        let path = Arc::new(dir.path().join("tui-queue.json"));
        let serialise = Arc::new(Mutex::new(Vec::new()));
        let start = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (path, serialise, start) = (path.clone(), serialise.clone(), start.clone());
                std::thread::spawn(move || {
                    let saved = vec![transfer(Direction::Upload, &format!("f{n}")); n + 1];
                    start.wait();
                    let mut order = serialise.lock().unwrap();
                    save_queue(&path, "https://one.example", &saved).unwrap();
                    order.push(n);
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let last = *serialise.lock().unwrap().last().unwrap();
        let loaded = load_queue(&path, "https://one.example");
        assert_eq!(loaded.len(), last + 1);
        assert!(loaded.iter().all(|t| t.name == format!("f{last}")));
        let leftovers = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file is left behind");
    }

    /// Unserialised writers still each use a temporary file of their own.
    #[test]
    fn unserialised_writers_never_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = Arc::new(dir.path().join("q.json"));
        let start = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (path, start) = (path.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    write_private(&path, format!("{n}").as_bytes())
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        let text = fs::read_to_string(&*path).unwrap();
        assert!(text.parse::<u8>().unwrap() < 8);
    }

    #[test]
    fn partial_files_are_per_version_grow_at_their_offset_and_go_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let t = download_into(dir.path(), "movie.mp4", 7);
        assert_eq!(start_download(&t).unwrap(), 0);
        write_at(&partial_path(&t), 0, b"abcdef").unwrap();
        // A stale tail beyond the offset is dropped.
        write_at(&partial_path(&t), 3, b"XY").unwrap();
        assert_eq!(fs::read(partial_path(&t)).unwrap(), b"abcXY");
        assert_eq!(start_download(&t).unwrap(), 5);
        // Another version of the same file starts over in a partial file of its own.
        assert_eq!(
            start_download(&download_into(dir.path(), "movie.mp4", 8)).unwrap(),
            0
        );
        remove_partial(&t).unwrap();
        remove_partial(&t).unwrap();
        assert_eq!(start_download(&t).unwrap(), 0);
    }

    #[test]
    fn a_partial_file_this_tui_did_not_write_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("report.pdf.part"), b"someone else's").unwrap();
        let t = download_into(dir.path(), "report.pdf", 7);
        assert_eq!(start_download(&t).unwrap(), 0);
        remove_partial(&t).unwrap();
        assert!(dir.path().join("report.pdf.part").exists());
    }

    #[test]
    fn downloads_never_replace_a_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let t = download_into(dir.path(), "report.pdf", 7);
        fs::write(&t.local, b"mine").unwrap();
        assert!(matches!(
            start_download(&t),
            Err(RemoteError::Local { message }) if message.contains("already exists")
        ));
        // A file that appears while the download runs survives its last chunk too.
        let part = partial_path(&t);
        fs::write(&part, b"downloaded").unwrap();
        assert!(matches!(
            move_into_place(&part, &t.local),
            Err(RemoteError::Local { .. })
        ));
        assert_eq!(fs::read(&t.local).unwrap(), b"mine");
        assert_eq!(
            fs::read(&part).unwrap(),
            b"downloaded",
            "the bytes are kept"
        );
        fs::remove_file(&t.local).unwrap();
        move_into_place(&part, &t.local).unwrap();
        assert_eq!(fs::read(&t.local).unwrap(), b"downloaded");
        assert!(!part.exists());
    }

    /// A content endpoint holding two versions of one file, `aaa...` and `bbb...`, that serves
    /// byte ranges of the asked version (else the current one, `bbb...` once `new_version`).
    async fn serve_versions(new_version: Arc<std::sync::atomic::AtomicBool>) -> String {
        use std::collections::HashMap;

        use axum::extract::{Query, State};
        use axum::http::{HeaderMap, StatusCode, header};
        use axum::routing::get;

        async fn content(
            State(new_version): State<Arc<std::sync::atomic::AtomicBool>>,
            Query(query): Query<HashMap<String, String>>,
            headers: HeaderMap,
        ) -> (StatusCode, HeaderMap, Vec<u8>) {
            let current = if new_version.load(Ordering::SeqCst) {
                2
            } else {
                1
            };
            let version = query
                .get("versionId")
                .map_or(current, |v| v.parse::<Uuid>().unwrap().as_u128());
            let byte = if version == 1 { b'a' } else { b'b' };
            let body = vec![byte; usize::try_from(SIZE).unwrap()];
            let range = headers[header::RANGE].to_str().unwrap();
            let (first, last) = range["bytes=".len()..].split_once('-').unwrap();
            let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
            let mut answer = HeaderMap::new();
            let content_range = format!("bytes {first}-{last}/{SIZE}");
            answer.insert(header::CONTENT_RANGE, content_range.parse().unwrap());
            (
                StatusCode::PARTIAL_CONTENT,
                answer,
                body[first..=last].to_vec(),
            )
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/v1/files/{id}/content", get(content))
            .with_state(new_version);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    const SIZE: u64 = DOWNLOAD_CHUNK + 10;

    #[tokio::test]
    async fn a_download_resumed_after_a_new_version_still_reads_the_pinned_one() {
        let new_version = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let base = serve_versions(Arc::clone(&new_version)).await;
        let client = Client::new(&base).unwrap().with_token("t");
        let dir = tempfile::tempdir().unwrap();
        let t = Transfer {
            size: SIZE,
            ..download_into(dir.path(), "big.bin", 1)
        };
        let first = fetch_chunk(&client, &t, 0).await.unwrap();
        assert_eq!((first.offset, first.complete), (DOWNLOAD_CHUNK, false));
        // A new version is written before the download resumes.
        new_version.store(true, Ordering::SeqCst);
        let offset = start_download(&t).unwrap();
        let last = fetch_chunk(&client, &t, offset).await.unwrap();
        assert!(last.complete);
        let bytes = fs::read(&t.local).unwrap();
        assert_eq!(bytes.len() as u64, SIZE);
        assert!(
            bytes.iter().all(|b| *b == b'a'),
            "no bytes of the new version"
        );
    }

    /// After a restart the queue knows no upload ID: cancelling finds the upload through the
    /// resume cache, terminates it on the server and drops the entry.
    #[tokio::test]
    async fn cancelling_without_an_upload_id_terminates_the_cached_upload() {
        use axum::extract::{Path as UrlPath, State};
        use axum::http::StatusCode;
        use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
        use rustdrive_client::resume::ResumeCache;

        use crate::remote::http::HttpConfig;

        let terminated = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route(
                "/v1/uploads/{id}",
                axum::routing::delete(
                    |State(seen): State<Arc<Mutex<Vec<Uuid>>>>, UrlPath(id): UrlPath<Uuid>| async move {
                        seen.lock().unwrap().push(id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(Arc::clone(&terminated));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let store = FileTokenStore::new(dir.path().join("tokens.json"));
        store
            .save(&Session {
                server: base.clone(),
                issuer: base.clone(),
                client_id: "rustdrive-cli".into(),
                tokens: TokenSet {
                    access_token: "t".into(),
                    refresh_token: None,
                    expires_at: None,
                    scope: None,
                },
            })
            .unwrap();
        let resume = ResumeCache::new(dir.path().join("uploads.json"));
        let source = dir.path().join("big.bin");
        fs::write(&source, b"0123456789").unwrap();
        let t = Transfer {
            direction: Direction::Upload,
            name: "big.bin".into(),
            size: 10,
            local: source.clone(),
            remote: Uuid::from_u128(9),
            version: None,
        };
        let key = ResumeKey::for_file(&base, &source, &upload_target(t.remote, &t.name)).unwrap();
        let upload = Uuid::from_u128(77);
        resume.insert(&key, upload).unwrap();
        let remote = HttpRemote::new(HttpConfig {
            server: base,
            org: None,
            store: Arc::new(store),
            resume: resume.clone(),
            queue_file: dir.path().join("tui-queue.json"),
            start_dir: dir.path().to_owned(),
            state_dir: Some(dir.path().join("state")),
        })
        .unwrap();

        remote.drop_upload(&t, None).await.unwrap();
        assert_eq!(*terminated.lock().unwrap(), [upload]);
        assert_eq!(resume.get(&key).unwrap(), None);
        // Nothing left: no request at all.
        remote.drop_upload(&t, None).await.unwrap();
        assert_eq!(terminated.lock().unwrap().len(), 1);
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
