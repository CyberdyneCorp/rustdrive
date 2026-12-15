//! `cp` (task 3.2): upload local → remote, download remote → local, copy remote → remote on
//! the server.
//!
//! Uploads above one chunk go through tus. Before creating an upload, `cp` asks the client's
//! resume cache (decision C12) whether an earlier run started one for the same file and
//! destination, and continues from the server's offset; the entry is dropped once the upload
//! completes. Smaller files take one simple upload. Downloads stream to `<name>.rustdrive-part`
//! and are renamed into place once complete.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use rustdrive_client::resume::{ResumeError, ResumeKey};
use rustdrive_client::types::files::{CopyFileRequest, File, FileKind};
use rustdrive_client::{ByteStream, DownloadOptions, NewUpload, UploadTarget};
use serde::Serialize;
use uuid::Uuid;

use crate::args::CpArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::paths::{Location, RemotePath};
use crate::pretty::{self, Progress, Span, Tone, human_size};
use crate::remote::{Lookup, NodeView};
use crate::session::{Connection, Context, Environment};

/// The tus chunk size when the server names no multiple (`Rustdrive-Chunk-Multiple`).
const DEFAULT_CHUNK: u64 = 8 * 1024 * 1024;
/// Chunks are the server's multiple times this, or [`DEFAULT_CHUNK`].
const CHUNK_MULTIPLES: u64 = 4;
/// Suffix of a download in progress.
const PART_SUFFIX: &str = ".rustdrive-part";

/// What `cp` prints for a download.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Downloaded {
    path: PathBuf,
    size: u64,
}

pub async fn run(args: CpArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    match (args.source, args.destination) {
        (Location::Local(source), Location::Remote(destination)) => {
            let mut connection = ctx.connect().await?;
            let target = upload_target(&mut connection, &destination, &source).await?;
            let mut progress = ctx.output.progress(io);
            let file = upload(&connection, ctx.env, &source, target, &mut progress).await?;
            drop(progress);
            print_node(ctx, io, &file)
        }
        (Location::Remote(source), Location::Local(destination)) => {
            let mut connection = ctx.connect().await?;
            let done = download(&mut connection, &source, &destination).await?;
            ctx.output
                .show(io, &done, |d| format!("{}", d.path.display()), downloaded)
        }
        (Location::Remote(source), Location::Remote(destination)) => {
            let mut connection = ctx.connect().await?;
            let file = copy(&mut connection, &source, &destination).await?;
            print_node(ctx, io, &file)
        }
        (Location::Local(_), Location::Local(_)) => Err(Failure::new(
            Exit::Usage,
            "one of SOURCE and DESTINATION must be remote (drive:/path)",
        )),
    }
}

fn print_node(ctx: Context<'_>, io: &mut Io<'_>, file: &File) -> Result<(), Failure> {
    ctx.output.show(
        io,
        &NodeView::from(file),
        NodeView::display_name,
        NodeView::styled_name,
    )
}

/// The local path, bold, and its size.
fn downloaded(done: &Downloaded) -> Option<String> {
    pretty::line(vec![
        Span::new(done.path.display().to_string(), Tone::Strong),
        Span::muted(format!("  {}", human_size(done.size))),
    ])
}

/// Where an upload of `local` to `destination` goes: into a folder under the local name, as a
/// new version of an existing file, or as a new file named by the path's last segment.
async fn upload_target(
    connection: &mut Connection,
    destination: &RemotePath,
    local: &Path,
) -> Result<UploadTarget, Failure> {
    let lookup = connection.lookup(destination).await?;
    match lookup {
        Lookup::Found(node) if node.kind == FileKind::Folder => {
            let name = local_name(local)?;
            let existing = connection.children(node.id, false).await?;
            Ok(match existing.into_iter().find(|f| f.name == name) {
                Some(file) => version_of(&file)?,
                None => UploadTarget::NewFile {
                    parent_id: node.id,
                    name,
                },
            })
        }
        _ if destination.folder => Err(not_a_folder(destination)),
        Lookup::Found(file) => version_of(&file),
        Lookup::Missing { parent, name } => Ok(UploadTarget::NewFile {
            parent_id: parent.id,
            name,
        }),
    }
}

/// A destination written as a folder (`drive:/dir/`) that is a file or missing.
fn not_a_folder(destination: &RemotePath) -> Failure {
    Failure::new(
        Exit::Failure,
        format!("{destination}/ is not a folder; create it first or drop the trailing `/`"),
    )
}

fn version_of(file: &File) -> Result<UploadTarget, Failure> {
    if file.kind == FileKind::File {
        Ok(UploadTarget::NewVersion { file_id: file.id })
    } else {
        Err(Failure::new(
            Exit::Failure,
            format!("`{}` exists and is not a file", file.name),
        ))
    }
}

fn local_name(local: &Path) -> Result<String, Failure> {
    local
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            Failure::new(
                Exit::Failure,
                format!("{}: not a file name", local.display()),
            )
        })
}

/// Uploads `local` to `target` and returns the file it created or updated. Used by `cp` and
/// `sync`.
pub(crate) async fn upload(
    connection: &Connection,
    env: &Environment,
    local: &Path,
    target: UploadTarget,
    progress: &mut Progress<'_>,
) -> Result<File, Failure> {
    let size = local_file_size(local)?;
    let mime_type = mime_type(local);
    let client = &connection.client;
    let options = client.upload_options().await?;
    if let Some(max) = options.max_size.filter(|max| size > *max) {
        return Err(Failure::new(
            Exit::Failure,
            format!(
                "{}: {size} bytes is above the server's limit of {max}",
                local.display()
            ),
        ));
    }
    let chunk = options
        .chunk_multiple
        .map_or(DEFAULT_CHUNK, |m| m * CHUNK_MULTIPLES);
    if size <= chunk {
        let bytes = fs::read(local).map_err(|e| local_failure(local, &e))?;
        return send_whole(connection, target, mime_type, bytes).await;
    }
    progress.set_length(size);
    let upload = Resumable::start(connection, env, local, target, size, mime_type).await?;
    let file_id = send_chunks(connection, local, &upload, chunk, progress).await?;
    upload.finish(env)?;
    Ok(client.get_file(file_id).await?)
}

/// One simple upload. A server without room refuses it before reading the body and closes the
/// connection, which can break the send before the refusal is read. So after a broken send the
/// same size is declared to `POST /v1/uploads`, which has no body to break: its quota refusal is
/// the answer; otherwise the declared upload is discarded and the broken send reported.
async fn send_whole(
    connection: &Connection,
    target: UploadTarget,
    mime_type: &str,
    bytes: Vec<u8>,
) -> Result<File, Failure> {
    let client = &connection.client;
    let size = bytes.len() as u64;
    let broken = match client.upload_file(&target, mime_type, bytes).await {
        Err(error @ rustdrive_client::Error::Transport(_)) => error,
        answered => return Ok(answered?),
    };
    match create(connection, target, size, mime_type).await {
        Err(refused) if refused.exit == Exit::QuotaExceeded => return Err(refused),
        // Best effort: an upload left behind expires on the server.
        Ok(probe) => drop(client.terminate_upload(probe).await),
        Err(_) => {}
    }
    Err(broken.into())
}

/// A tus upload: new, or resumed from the cache.
struct Resumable {
    id: Uuid,
    offset: u64,
    size: u64,
    /// The cache entry, when there is a cache.
    key: Option<ResumeKey>,
}

impl Resumable {
    async fn start(
        connection: &Connection,
        env: &Environment,
        local: &Path,
        target: UploadTarget,
        size: u64,
        mime_type: &str,
    ) -> Result<Self, Failure> {
        let Some(cache) = &env.resume else {
            let id = create(connection, target, size, mime_type).await?;
            return Ok(Self::new(id, 0, size, None));
        };
        let key = resume_key(&connection.server, local, &target).await?;
        let point = cache
            .resume_point(&connection.client, &key)
            .await
            .map_err(resume_failure)?;
        if let Some(point) = point {
            return Ok(Self::new(point.upload_id, point.offset, size, Some(key)));
        }
        let id = create(connection, target, size, mime_type).await?;
        cache.insert(&key, id).map_err(|e| cache_failure(&e))?;
        Ok(Self::new(id, 0, size, Some(key)))
    }

    fn new(id: Uuid, offset: u64, size: u64, key: Option<ResumeKey>) -> Self {
        Self {
            id,
            offset,
            size,
            key,
        }
    }

    /// Forgets the completed upload.
    fn finish(&self, env: &Environment) -> Result<(), Failure> {
        match (&env.resume, &self.key) {
            (Some(cache), Some(key)) => cache.remove(key).map_err(|e| cache_failure(&e)),
            _ => Ok(()),
        }
    }
}

async fn create(
    connection: &Connection,
    target: UploadTarget,
    length: u64,
    mime_type: &str,
) -> Result<Uuid, Failure> {
    let upload = NewUpload {
        target,
        length,
        mime_type: Some(mime_type.to_owned()),
    };
    Ok(connection.client.create_upload(&upload).await?)
}

/// The cache key, hashing the file off the runtime thread.
async fn resume_key(
    server: &str,
    local: &Path,
    target: &UploadTarget,
) -> Result<ResumeKey, Failure> {
    let (server, path, target) = (server.to_owned(), local.to_owned(), target.clone());
    tokio::task::spawn_blocking(move || ResumeKey::for_file(&server, &path, &target))
        .await
        .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?
        .map_err(|e| local_failure(local, &e))
}

/// Sends the file from the upload's offset; returns the file ID the last chunk names.
async fn send_chunks(
    connection: &Connection,
    local: &Path,
    upload: &Resumable,
    chunk: u64,
    progress: &mut Progress<'_>,
) -> Result<Uuid, Failure> {
    let mut file = fs::File::open(local).map_err(|e| local_failure(local, &e))?;
    let mut offset = checked_offset(upload.offset, upload.size)?;
    loop {
        progress.set_position(offset);
        let bytes = read_chunk(&mut file, offset, chunk.min(upload.size - offset))
            .map_err(|e| local_failure(local, &e))?;
        let ack = connection
            .client
            .append_chunk(upload.id, offset, bytes)
            .await?;
        if let Some(file_id) = ack.file_id {
            return Ok(file_id);
        }
        if ack.offset <= offset {
            return Err(Failure::new(
                Exit::Failure,
                "the server did not accept the chunk; run the command again to resume",
            ));
        }
        offset = checked_offset(ack.offset, upload.size)?;
    }
}

/// The server's offset, refused when it is past the end of the file.
fn checked_offset(offset: u64, size: u64) -> Result<u64, Failure> {
    if offset > size {
        return Err(Failure::new(
            Exit::Failure,
            format!("the server reported offset {offset} for a {size}-byte upload"),
        ));
    }
    Ok(offset)
}

fn read_chunk(file: &mut fs::File, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; usize::try_from(len).map_err(std::io::Error::other)?];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn local_file_size(local: &Path) -> Result<u64, Failure> {
    let metadata = fs::metadata(local).map_err(|e| local_failure(local, &e))?;
    if metadata.is_dir() {
        return Err(Failure::new(
            Exit::Failure,
            format!(
                "{} is a folder; `rustdrive sync` uploads folders",
                local.display()
            ),
        ));
    }
    Ok(metadata.len())
}

/// The MIME type of a file, by its extension.
pub(crate) fn mime_type(path: &Path) -> &'static str {
    const TYPES: [(&str, &str); 16] = [
        ("txt", "text/plain"),
        ("md", "text/markdown"),
        ("csv", "text/csv"),
        ("html", "text/html"),
        ("htm", "text/html"),
        ("css", "text/css"),
        ("json", "application/json"),
        ("xml", "application/xml"),
        ("yaml", "application/yaml"),
        ("yml", "application/yaml"),
        ("pdf", "application/pdf"),
        ("zip", "application/zip"),
        ("png", "image/png"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("gif", "image/gif"),
    ];
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    extension
        .and_then(|ext| TYPES.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t))
        .unwrap_or("application/octet-stream")
}

/// Downloads the file at `source` to `destination` (a folder keeps the remote name).
async fn download(
    connection: &mut Connection,
    source: &RemotePath,
    destination: &Path,
) -> Result<Downloaded, Failure> {
    let file = connection.resolve(source).await?;
    if file.kind != FileKind::File {
        return Err(Failure::new(
            Exit::Failure,
            format!("{source} is not a file; `cp` downloads files"),
        ));
    }
    let path = if destination.is_dir() {
        destination.join(safe_local_name(&file.name)?)
    } else {
        destination.to_owned()
    };
    let stream = connection
        .client
        .download(file.id, &DownloadOptions::default())
        .await?
        .ok_or_else(|| Failure::new(Exit::Failure, "the server sent no content"))?;
    let size = save(stream, &path).await?;
    Ok(Downloaded { path, size })
}

/// The server's name for a file, if it is one plain path segment on this platform: a name
/// such as `..\\x` (a Windows parent reference) or `C:x` is refused rather than joined, so a
/// download never lands outside the folder the user chose.
pub(crate) fn safe_local_name(name: &str) -> Result<&str, Failure> {
    let mut components = Path::new(name).components();
    let single = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(only)), None) if only == name
    );
    let reserved = name.contains(['\\', ':', '/']);
    if single && !reserved {
        Ok(name)
    } else {
        Err(Failure::new(
            Exit::Failure,
            format!(
                "the remote name `{name}` is not a safe local file name; give a file path as DESTINATION"
            ),
        ))
    }
}

/// Writes the stream to `<path>.rustdrive-part`, then renames it to `path`; a failed
/// download leaves nothing behind.
async fn save(mut stream: ByteStream, path: &Path) -> Result<u64, Failure> {
    let mut part = path.as_os_str().to_owned();
    part.push(PART_SUFFIX);
    let part = PathBuf::from(part);
    let written = async {
        let mut out = fs::File::create(&part).map_err(|e| local_failure(&part, &e))?;
        let mut size = 0;
        while let Some(chunk) = stream.chunk().await? {
            out.write_all(&chunk)
                .map_err(|e| local_failure(&part, &e))?;
            size += chunk.len() as u64;
        }
        out.sync_all().map_err(|e| local_failure(&part, &e))?;
        fs::rename(&part, path).map_err(|e| local_failure(path, &e))?;
        Ok::<_, Failure>(size)
    }
    .await;
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// Copies `source` on the server: into an existing folder under its own name, or to a new
/// path.
async fn copy(
    connection: &mut Connection,
    source: &RemotePath,
    destination: &RemotePath,
) -> Result<File, Failure> {
    let file = connection.resolve(source).await?;
    let request = match connection.lookup(destination).await? {
        Lookup::Found(folder) if folder.kind == FileKind::Folder => CopyFileRequest {
            name: None,
            parent_id: Some(folder.id),
        },
        _ if destination.folder => return Err(not_a_folder(destination)),
        Lookup::Found(_) => {
            return Err(Failure::new(
                Exit::Failure,
                format!("{destination} already exists"),
            ));
        }
        Lookup::Missing { parent, name } => CopyFileRequest {
            name: Some(name),
            parent_id: Some(parent.id),
        },
    };
    Ok(connection.client.copy_file(file.id, &request, None).await?)
}

pub(crate) fn local_failure(path: &Path, err: &std::io::Error) -> Failure {
    Failure::new(Exit::Failure, format!("{}: {err}", path.display()))
}

fn cache_failure(err: &std::io::Error) -> Failure {
    Failure::new(Exit::Failure, format!("upload resume cache: {err}"))
}

fn resume_failure(err: ResumeError) -> Failure {
    match err {
        ResumeError::Api(e) => Failure::from(e),
        ResumeError::Cache(e) => cache_failure(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_names_the_path_and_its_size() {
        let done = Downloaded {
            path: PathBuf::from("./report.pdf"),
            size: 2048,
        };
        assert_eq!(
            crate::pretty::visible(&downloaded(&done).unwrap()),
            "[1]./report.pdf[2]  2.0 KiB[/]"
        );
    }

    #[test]
    fn mime_types_follow_the_extension() {
        assert_eq!(mime_type(Path::new("a/notes.MD")), "text/markdown");
        assert_eq!(mime_type(Path::new("report.pdf")), "application/pdf");
        assert_eq!(mime_type(Path::new("blob")), "application/octet-stream");
        assert_eq!(
            mime_type(Path::new("x.unknown")),
            "application/octet-stream"
        );
    }

    #[test]
    fn chunks_are_read_at_their_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        fs::write(&path, b"0123456789").unwrap();
        let mut file = fs::File::open(&path).unwrap();
        assert_eq!(read_chunk(&mut file, 4, 3).unwrap(), b"456");
        assert_eq!(read_chunk(&mut file, 8, 2).unwrap(), b"89");
        assert!(read_chunk(&mut file, 8, 3).is_err());
    }

    #[test]
    fn remote_names_must_be_one_plain_segment() {
        assert_eq!(safe_local_name("report.pdf").unwrap(), "report.pdf");
        for hostile in [
            "..\\..\\AppData\\x.bat",
            "a\\b",
            "C:x",
            "..",
            ".",
            "a/b",
            "/etc",
            "",
        ] {
            assert!(safe_local_name(hostile).is_err(), "{hostile:?}");
        }
    }

    #[test]
    fn server_offsets_past_the_end_are_refused() {
        assert_eq!(checked_offset(0, 10).unwrap(), 0);
        assert_eq!(checked_offset(10, 10).unwrap(), 10);
        let err = checked_offset(11, 10).unwrap_err();
        assert!(err.message.contains("offset 11"), "{err}");
    }

    #[test]
    fn a_folder_is_not_uploaded_by_cp() {
        let dir = tempfile::tempdir().unwrap();
        let err = local_file_size(dir.path()).unwrap_err();
        assert!(err.message.contains("rustdrive sync"), "{err}");
    }

    #[test]
    fn uploads_into_a_folder_keep_the_local_name() {
        assert_eq!(local_name(Path::new("docs/a.txt")).unwrap(), "a.txt");
        let err = local_name(Path::new("/")).unwrap_err();
        assert!(err.message.contains("not a file name"), "{err}");
    }
}
