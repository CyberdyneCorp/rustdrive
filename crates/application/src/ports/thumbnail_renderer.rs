//! Makes a thumbnail out of a file's decrypted bytes (thumbnails design TH3, TH4, TH5).
//!
//! The production adapter (`rustdrive-thumbnails-wasmtime`) decodes in a WebAssembly sandbox
//! with no imports, a fresh instance per file and fixed memory and time limits. The bytes are
//! hostile: whatever they hold, a render ends in a [`Thumbnail`] or a [`RefusalReason`]. `Err`
//! is kept for what is not the file's fault, such as the stream failing.

use std::fmt;

use async_trait::async_trait;
use bytes::Bytes;

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;

/// A JPEG whose longer side is at most the requested size, checked by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumbnail {
    pub jpeg: Bytes,
    pub width: u32,
    pub height: u32,
}

/// Why a file has no thumbnail (the `outcome` label of `rustdrive_thumbnails_made_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalReason {
    /// Not a format the decoder knows, judged from the first bytes.
    Unsupported,
    /// A known format that does not decode.
    Damaged,
    /// Over the size or the pixel limit, judged before any pixel is decoded.
    TooLarge,
    /// The decode needed more than the sandbox's memory.
    Memory,
    /// The decode ran past its time limit.
    Timeout,
    /// The decoder trapped or returned something that is not a valid thumbnail.
    Crashed,
}

impl RefusalReason {
    /// The stable name used in metrics, logs and the `thumbnails` table.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Damaged => "damaged",
            Self::TooLarge => "too_large",
            Self::Memory => "memory",
            Self::Timeout => "timeout",
            Self::Crashed => "crashed",
        }
    }
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a render ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rendered {
    Ready(Thumbnail),
    Refused(RefusalReason),
}

#[async_trait]
pub trait ThumbnailRenderer: Send + Sync + fmt::Debug {
    /// The decoder's version: a refusal recorded under an older version may be tried again.
    fn decoder_version(&self) -> u32;

    /// Renders `source`, which is `len` bytes long, to a JPEG whose longer side is at most
    /// `max_side` pixels. A stream that fails, or that is longer or shorter than `len`, is
    /// `Err`: neither is the file's fault.
    async fn render(
        &self,
        source: ByteStream,
        len: u64,
        max_side: u32,
    ) -> Result<Rendered, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_have_stable_names() {
        let names = [
            (RefusalReason::Unsupported, "unsupported"),
            (RefusalReason::Damaged, "damaged"),
            (RefusalReason::TooLarge, "too_large"),
            (RefusalReason::Memory, "memory"),
            (RefusalReason::Timeout, "timeout"),
            (RefusalReason::Crashed, "crashed"),
        ];
        for (reason, name) in names {
            assert_eq!(reason.as_str(), name);
            assert_eq!(reason.to_string(), name);
        }
    }
}
