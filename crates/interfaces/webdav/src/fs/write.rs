//! PUT through the upload use cases (decision C8 of D-4a.6), so encryption, dedup, versions,
//! events, audit and lock checks are those of a REST upload.
//!
//! A body of known length up to `upload.simple_max_bytes`, or of unknown length that stays
//! below it, is one simple upload when dav-server flushes. A longer body of known length
//! (`Content-Length`, or Finder's `X-Expected-Entity-Length`) feeds an internal resumable
//! upload in 5 MiB chunks as it arrives, so at most one chunk is held. A longer body of unknown
//! length is `413`: a resumable upload needs its length up front. A body that ends short of its
//! announced length commits nothing (dav-server answers `400`). A known length past the
//! tenant's storage limit or the caller's cap is `507` before any body byte is read (quotas
//! Q11).
//!
//! PUT over an existing file adds a version to it, keeping its ID.

use std::fmt;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use dav_server::davpath::DavPath;
use dav_server::fs::{DavFile, DavMetaData, FsError, FsFuture};
use rustdrive_application::content::MIN_PART_SIZE;
use rustdrive_application::credentials::Principal;
use rustdrive_application::metrics::{Interface, record_upload};
use rustdrive_application::usecases::object_paths;
use rustdrive_application::usecases::upload::{
    self, Chunk, CreateUpload, SimpleUpload, terminate_upload,
};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{Access, NodeKind, UploadId, UploadTarget};

use super::exchange::Exchange;
use super::locate::{Location, locate, new_child};

/// The chunk a session takes at a time: the resumable-upload multiple (decision A7).
const CHUNK: usize = MIN_PART_SIZE;

/// Opens the file at `path` for a PUT: a new version of an existing file, or a new file in an
/// existing folder. The target's write access is checked before any byte is read.
pub(crate) async fn open(
    services: Arc<Services>,
    exchange: Exchange,
    principal: &Principal,
    path: &DavPath,
    options: &dav_server::fs::OpenOptions,
) -> Result<Box<dyn DavFile>, AppError> {
    let target = target(&services, principal, path, options).await?;
    let mime_type = exchange.content_type();
    let sink = match options.size {
        // A known length that does not fit the quota is refused before any body byte; a
        // larger one is refused by the session's reservation.
        Some(size) if size <= services.settings.simple_upload_max_bytes => {
            upload::precheck_write(&services, &principal.ctx, size).await?;
            Sink::Memory
        }
        Some(size) => {
            let cmd = CreateUpload {
                target: target.clone(),
                length: size,
                mime_type: mime_type.clone(),
            };
            let progress = upload::create_upload(&services, &principal.ctx, cmd).await?;
            Sink::Session {
                id: progress.id,
                offset: 0,
            }
        }
        _ => Sink::Memory,
    };
    Ok(Box::new(Writer {
        services,
        exchange,
        principal: principal.clone(),
        target,
        mime_type,
        expected: options.size,
        received: 0,
        pending: BytesMut::new(),
        sink,
    }))
}

/// Where the body goes, checked for write access.
async fn target(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
    options: &dav_server::fs::OpenOptions,
) -> Result<UploadTarget, AppError> {
    if let Location::Node(node) = locate(s, principal, path).await? {
        object_paths::authorize(s, principal, &node, Access::Write, "dav.put").await?;
        if options.create_new {
            return Err(rustdrive_domain::DomainError::NameConflict.into());
        }
        if node.kind != NodeKind::File {
            return Err(AppError::forbidden("only a file takes content"));
        }
        return Ok(UploadTarget::NewVersion { file: node.id });
    }
    if !options.create {
        return Err(AppError::not_found());
    }
    let (parent, name) = new_child(s, principal, path, "dav.put").await?;
    Ok(UploadTarget::NewFile {
        parent: parent.id,
        name,
    })
}

/// What has been sent on so far.
enum Sink {
    /// Everything is in `pending`, for one simple upload at the end.
    Memory,
    /// An internal resumable upload that has taken `offset` bytes.
    Session { id: UploadId, offset: u64 },
}

/// A file being written by one PUT.
struct Writer {
    services: Arc<Services>,
    exchange: Exchange,
    principal: Principal,
    target: UploadTarget,
    mime_type: String,
    /// The announced length, when there is one.
    expected: Option<u64>,
    received: u64,
    /// Received but not sent on: the whole body, or less than a chunk of a session.
    pending: BytesMut,
    sink: Sink,
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer")
            .field("target", &self.target)
            .field("received", &self.received)
            .finish_non_exhaustive()
    }
}

impl Writer {
    async fn write(&mut self, data: Bytes) -> Result<(), AppError> {
        self.received += data.len() as u64;
        record_upload(Interface::Dav, data.len());
        self.pending.extend_from_slice(&data);
        match self.sink {
            Sink::Memory => self.check_memory_limit(),
            Sink::Session { .. } => self.send_full_chunks().await,
        }
    }

    /// A body without a length must fit one simple upload.
    fn check_memory_limit(&self) -> Result<(), AppError> {
        let max = self.services.settings.simple_upload_max_bytes;
        if self.received > max {
            return Err(AppError::new(
                ErrorCode::PayloadTooLarge,
                format!("a PUT without Content-Length takes at most {max} bytes"),
            ));
        }
        Ok(())
    }

    async fn send_full_chunks(&mut self) -> Result<(), AppError> {
        while self.pending.len() >= CHUNK {
            let chunk = self.pending.split_to(CHUNK).freeze();
            self.append(chunk).await?;
        }
        Ok(())
    }

    async fn append(&mut self, data: Bytes) -> Result<(), AppError> {
        let Sink::Session { id, offset } = &mut self.sink else {
            return Ok(());
        };
        let len = data.len() as u64;
        let chunk = Chunk {
            upload: *id,
            offset: *offset,
            len,
            body: Box::pin(futures::stream::iter([Ok(data)])),
        };
        *offset += len;
        upload::append_chunk(&self.services, &self.principal.ctx, chunk).await?;
        Ok(())
    }

    /// The end of the body: commits it, unless it ended short of its announced length.
    async fn finish(&mut self) -> Result<(), AppError> {
        let short = self.expected.is_some_and(|len| self.received < len);
        match (&self.sink, short) {
            (Sink::Memory, true) => Ok(()),
            (Sink::Session { id, .. }, true) => {
                terminate_upload(&self.services, &self.principal.ctx, *id).await
            }
            (Sink::Memory, false) => self.simple().await,
            (Sink::Session { .. }, false) => self.last_chunk().await,
        }
    }

    async fn simple(&mut self) -> Result<(), AppError> {
        let body = std::mem::take(&mut self.pending).freeze();
        let cmd = SimpleUpload {
            target: self.target.clone(),
            mime_type: self.mime_type.clone(),
            body: Box::pin(futures::stream::iter([Ok(body)])),
        };
        upload::simple_upload(&self.services, &self.principal.ctx, cmd).await?;
        Ok(())
    }

    /// The last chunk commits the session; a body of whole chunks committed with its last one.
    async fn last_chunk(&mut self) -> Result<(), AppError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let rest = std::mem::take(&mut self.pending).freeze();
        self.append(rest).await
    }
}

impl DavFile for Writer {
    fn metadata(&mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        Box::pin(std::future::ready(Err(FsError::NotImplemented)))
    }

    fn write_buf(&mut self, mut buf: Box<dyn bytes::Buf + Send>) -> FsFuture<'_, ()> {
        let data = buf.copy_to_bytes(buf.remaining());
        self.write_bytes(data)
    }

    fn write_bytes(&mut self, buf: Bytes) -> FsFuture<'_, ()> {
        Box::pin(async move {
            let exchange = self.exchange.clone();
            self.write(buf).await.map_err(|err| exchange.fail(&err))
        })
    }

    fn read_bytes(&mut self, _count: usize) -> FsFuture<'_, Bytes> {
        Box::pin(std::future::ready(Err(FsError::Forbidden)))
    }

    fn seek(&mut self, _pos: std::io::SeekFrom) -> FsFuture<'_, u64> {
        // Partial PUTs (`Content-Range`, SabreDAV PATCH) would rewrite part of a version;
        // versions are immutable, so they are refused (`416`).
        Box::pin(std::future::ready(Err(FsError::NotImplemented)))
    }

    fn flush(&mut self) -> FsFuture<'_, ()> {
        Box::pin(async move {
            let exchange = self.exchange.clone();
            self.finish().await.map_err(|err| exchange.fail(&err))
        })
    }
}
