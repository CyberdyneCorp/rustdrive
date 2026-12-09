//! GET and HEAD: the current version, decrypted as it streams, from wherever dav-server seeks
//! (`Range`).

use std::fmt;
use std::io::SeekFrom;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use dav_server::davpath::DavPath;
use dav_server::fs::{DavFile, DavMetaData, FsError, FsFuture};
use futures::StreamExt;
use rustdrive_application::content::{PlainStream, RangeSpec};
use rustdrive_application::credentials::Principal;
use rustdrive_application::metrics::{Interface, record_download};
use rustdrive_application::usecases::download::{self, FileContent};
use rustdrive_application::{AppError, Services};
use rustdrive_domain::{Access, NodeKind};

use super::exchange::Exchange;
use super::locate::node_at;
use super::meta::NodeMeta;

/// Opens the file at `path` for reading, once the caller may read it.
pub(crate) async fn open(
    services: Arc<Services>,
    exchange: Exchange,
    principal: &Principal,
    path: &DavPath,
) -> Result<Box<dyn DavFile>, AppError> {
    let node = node_at(&services, principal, path, Access::Read, "dav.get").await?;
    if node.kind != NodeKind::File {
        return Err(AppError::forbidden("only files have content"));
    }
    let content = download::locate(&services, &principal.ctx, node.id, None).await?;
    Ok(Box::new(Reader {
        services,
        exchange,
        meta: NodeMeta::of(&content.node),
        content,
        pos: 0,
        body: Mutex::new(None),
        buffered: Bytes::new(),
    }))
}

/// A file being read. The plaintext stream starts at the current position on the first read
/// after a seek, so a ranged GET fetches only the segments it needs.
struct Reader {
    services: Arc<Services>,
    exchange: Exchange,
    content: FileContent,
    meta: NodeMeta,
    /// Where the next byte handed out comes from.
    pos: u64,
    /// The open stream (behind a lock only because `DavFile` must be `Sync`).
    body: Mutex<Option<PlainStream>>,
    /// Read from `body` but not handed out yet.
    buffered: Bytes,
}

impl fmt::Debug for Reader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("node", &self.content.node.id)
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl Reader {
    /// Up to `count` bytes from the current position; empty only at the end.
    async fn read(&mut self, count: usize) -> Result<Bytes, AppError> {
        if self.buffered.is_empty() && self.pos < self.content.size() {
            self.buffered = self.next_chunk().await?;
        }
        let n = count.min(self.buffered.len());
        self.pos += n as u64;
        record_download(Interface::Dav, n);
        Ok(self.buffered.split_to(n))
    }

    async fn next_chunk(&mut self) -> Result<Bytes, AppError> {
        let body = self.body.get_mut().unwrap_or_else(PoisonError::into_inner);
        if body.is_none() {
            let range = RangeSpec::From { start: self.pos };
            let opened = download::open(&self.services, &self.content, Some(range)).await?;
            *body = Some(opened.body);
        }
        match body.as_mut() {
            Some(stream) => match stream.next().await {
                Some(chunk) => chunk,
                None => Err(AppError::internal("the content ended before its size")),
            },
            None => Err(AppError::internal("no content stream")),
        }
    }

    fn seek_to(&mut self, pos: SeekFrom) -> Result<u64, FsError> {
        let size = self.content.size();
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => size.checked_add_signed(d),
        };
        let target = target
            .filter(|t| *t <= size)
            .ok_or(FsError::GeneralFailure)?;
        if target != self.pos {
            self.pos = target;
            self.buffered = Bytes::new();
            *self.body.get_mut().unwrap_or_else(PoisonError::into_inner) = None;
        }
        Ok(target)
    }
}

impl DavFile for Reader {
    fn metadata(&mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta: Box<dyn DavMetaData> = Box::new(self.meta.clone());
        Box::pin(std::future::ready(Ok(meta)))
    }

    fn write_buf(&mut self, _buf: Box<dyn bytes::Buf + Send>) -> FsFuture<'_, ()> {
        Box::pin(std::future::ready(Err(FsError::Forbidden)))
    }

    fn write_bytes(&mut self, _buf: Bytes) -> FsFuture<'_, ()> {
        Box::pin(std::future::ready(Err(FsError::Forbidden)))
    }

    fn read_bytes(&mut self, count: usize) -> FsFuture<'_, Bytes> {
        Box::pin(async move {
            let exchange = self.exchange.clone();
            self.read(count).await.map_err(|err| exchange.fail(&err))
        })
    }

    fn seek(&mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        Box::pin(std::future::ready(self.seek_to(pos)))
    }

    fn flush(&mut self) -> FsFuture<'_, ()> {
        Box::pin(std::future::ready(Ok(())))
    }
}
