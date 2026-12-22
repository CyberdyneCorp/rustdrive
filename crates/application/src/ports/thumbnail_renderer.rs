//! Makes thumbnails (change `thumbnails-previews`, TH3 to TH5): a file's bytes in, a JPEG or the
//! reason there is none out. The production adapter (`rustdrive-thumbnails-wasmtime`) decodes in
//! a WebAssembly sandbox with no imports, a fresh instance per file, under the memory and time
//! limits it was built with; this port leaves room to move it to a process of its own.
//!
//! The adapter decides the format from the content, never from a name or a declared type, and
//! treats its own output as untrusted: at most [`max_picture_bytes`], a JPEG signature and
//! sane dimensions, or the file is refused as [`ThumbnailReason::Crashed`].
//!
//! The same decoder makes the larger picture a model gateway is sent ([`MODEL_PICTURE_SIZE`],
//! change `ai-metadata-pipeline`, AI6), with an output limit of its own.

use std::fmt;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{ThumbnailReason, ThumbnailSize};

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;

/// The largest thumbnail a renderer returns (TH4).
pub const MAX_THUMBNAIL_BYTES: usize = 256 * 1024;

/// The longer side of the picture sent to a model gateway (AI6): enough to read a scanned page.
pub const MODEL_PICTURE_SIZE: ThumbnailSize = match ThumbnailSize::new(2048) {
    Some(size) => size,
    None => panic!("a size within the bounds"),
};

/// The largest picture a renderer returns for a size above a thumbnail's (AI6).
pub const MAX_MODEL_PICTURE_BYTES: usize = 4 * 1024 * 1024;

/// The most bytes a renderer returns for a picture of `size`. Thumbnails keep their own limit
/// whatever a larger picture may take.
pub fn max_picture_bytes(size: ThumbnailSize) -> usize {
    if size <= ThumbnailSize::DEFAULT {
        MAX_THUMBNAIL_BYTES
    } else {
        MAX_MODEL_PICTURE_BYTES
    }
}

/// A picture: a JPEG whose longer side is at most the size asked for, never enlarged, upright,
/// without the original's metadata.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderedThumbnail {
    pub jpeg: Bytes,
    pub width: u16,
    pub height: u16,
}

impl fmt::Debug for RenderedThumbnail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderedThumbnail")
            .field("bytes", &self.jpeg.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// How a decode ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rendering {
    Ready(RenderedThumbnail),
    /// No picture, for `reason` (never [`ThumbnailReason::Error`]: that is an `Err`).
    Refused(ThumbnailReason),
}

#[async_trait]
pub trait ThumbnailRenderer: Send + Sync + fmt::Debug {
    /// The decoder's version, recorded with each outcome: a refusal by an older one is tried
    /// again.
    fn decoder_version(&self) -> u32;

    /// The thumbnail of the `len` bytes of `source`, whose longer side is at most `size`. An
    /// `Err` is not the file's fault (the stream failed, the sandbox could not start).
    async fn render(
        &self,
        source: ByteStream,
        len: u64,
        size: ThumbnailSize,
    ) -> Result<Rendering, AppError>;
}
