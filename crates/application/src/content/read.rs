//! Decrypt a range: plaintext range → ciphertext segments → verified plaintext stream.
//!
//! Only the segments that cover the range are fetched, and each one is authenticated before
//! any of its bytes are released. Any integrity failure ends the stream with an `integrity`
//! error, so the HTTP layer aborts the response instead of completing it.

use std::ops::Range;
use std::pin::Pin;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use rustdrive_crypto::{Dek, Header, Layout, MAX_HEADER_LEN, SegmentCipher, SegmentSpan};
use rustdrive_domain::Blob;

use super::{cipher_kind, crypto_err};
use crate::error::{AppError, ErrorCode};
use crate::ports::BlobStore;
use crate::ports::blob_store::{ByteRange, ByteStream};

/// Verified plaintext, chunk by chunk. An `Err` item means the content failed integrity
/// checks (or storage failed) and nothing more follows.
pub type PlainStream = Pin<Box<dyn Stream<Item = Result<Bytes, AppError>> + Send>>;

/// A byte range as a client asks for it (HTTP `Range: bytes=...`), before it is checked
/// against the content's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    /// `bytes=start-end` (inclusive).
    FromTo { start: u64, end_inclusive: u64 },
    /// `bytes=start-`.
    From { start: u64 },
    /// `bytes=-len`: the last `len` bytes.
    Suffix { len: u64 },
}

fn unsatisfiable() -> AppError {
    AppError::new(ErrorCode::RangeNotSatisfiable, "range not satisfiable")
}

fn integrity(detail: &'static str) -> AppError {
    AppError::new(ErrorCode::Integrity, detail)
}

impl RangeSpec {
    /// The plaintext bytes `start..end` this range selects in content of `size` bytes.
    ///
    /// An end past the content is clamped and a suffix longer than the content selects all of
    /// it (RFC 9110). A range that selects nothing (starting at or past the end, a zero-length
    /// suffix, any range of empty content) is `range_not_satisfiable` (416); an end before the
    /// start is `invalid_request`.
    pub fn resolve(self, size: u64) -> Result<Range<u64>, AppError> {
        let range = match self {
            Self::FromTo {
                start,
                end_inclusive,
            } if end_inclusive < start => {
                return Err(AppError::invalid("the range ends before it starts"));
            }
            Self::FromTo {
                start,
                end_inclusive,
            } => start..end_inclusive.saturating_add(1).min(size),
            Self::From { start } => start..size,
            Self::Suffix { len } => Layout::suffix(len, size),
        };
        if range.start >= range.end {
            return Err(unsatisfiable());
        }
        Ok(range)
    }
}

/// The segments and ciphertext bytes that serve `range` of a `plain_len`-byte blob.
///
/// `range` must be non-empty, except `0..0` for empty content (whose final, empty segment is
/// still read so its tag is checked). Out-of-bounds ranges are `range_not_satisfiable`.
pub fn read_plan(
    layout: &Layout,
    range: Range<u64>,
    plain_len: u64,
) -> Result<SegmentSpan, AppError> {
    if plain_len == 0 && range == (0..0) {
        return Ok(SegmentSpan {
            segments: 0..1,
            ciphertext: layout.segment_range(0, 0).map_err(crypto_err)?,
            skip: 0,
            len: 0,
        });
    }
    layout
        .ciphertext_range_for(range, plain_len)
        .map_err(crypto_err)
}

/// Streams plaintext bytes `range` of `blob` (stored under `blob.object_key`, encrypted with
/// `dek`). Pass `0..blob.size` for the whole content.
///
/// Fails before streaming if the range is not satisfiable or the stored header does not match
/// the blob row; fails during streaming (an `Err` item) on any integrity error.
pub async fn read_range(
    store: &dyn BlobStore,
    blob: &Blob,
    dek: &Dek,
    range: Range<u64>,
) -> Result<PlainStream, AppError> {
    let header = read_header(store, blob).await?;
    let layout = Layout::of(&header);
    let span = read_plan(&layout, range, blob.size)?;
    let fetch = ByteRange::new(span.ciphertext.start, span.ciphertext.end - 1)
        .ok_or_else(|| AppError::internal("empty ciphertext span"))?;
    let body = store.get_range(&blob.object_key, fetch).await?;
    let reader = SegmentReader {
        body,
        buf: Vec::new(),
        cipher: SegmentCipher::new(dek, header),
        layout,
        plain_len: blob.size,
        next: span.segments.start,
        end: span.segments.end,
        skip: span.skip,
        remaining: span.len,
    };
    Ok(Box::pin(futures::stream::try_unfold(
        reader,
        SegmentReader::next_chunk,
    )))
}

/// Reads and checks the blob header against what the database recorded.
async fn read_header(store: &dyn BlobStore, blob: &Blob) -> Result<Header, AppError> {
    let first = ByteRange {
        start: 0,
        end_inclusive: MAX_HEADER_LEN as u64 - 1,
    };
    let mut body = store.get_range(&blob.object_key, first).await?;
    let mut bytes = Vec::with_capacity(MAX_HEADER_LEN);
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    let header = Header::decode(&bytes).map_err(crypto_err)?;
    let matches =
        header.cipher() == cipher_kind(blob.cipher) && header.segment_size() == blob.segment_size;
    if !matches {
        return Err(integrity("the stored header does not match the blob"));
    }
    Ok(header)
}

struct SegmentReader {
    body: ByteStream,
    /// Ciphertext received but not decrypted yet: at most one segment plus one read.
    buf: Vec<u8>,
    cipher: SegmentCipher,
    layout: Layout,
    plain_len: u64,
    next: u64,
    end: u64,
    /// Plaintext bytes to drop from the next decrypted segment.
    skip: u64,
    /// Plaintext bytes still to return.
    remaining: u64,
}

impl SegmentReader {
    /// Decrypts segments until one yields bytes in the range; `None` after the last one.
    async fn next_chunk(mut self) -> Result<Option<(Bytes, Self)>, AppError> {
        while self.next < self.end {
            let plain = self.decrypt_next().await?;
            if !plain.is_empty() {
                return Ok(Some((plain, self)));
            }
        }
        Ok(None)
    }

    async fn decrypt_next(&mut self) -> Result<Bytes, AppError> {
        let index = self.next;
        let range = self
            .layout
            .segment_range(index, self.plain_len)
            .map_err(crypto_err)?;
        let need =
            usize::try_from(range.end - range.start).map_err(|_| integrity("segment too large"))?;
        self.fill(need).await?;
        let rest = self.buf.split_off(need);
        let sealed = std::mem::replace(&mut self.buf, rest);
        let last = self.layout.is_last(index, self.plain_len);
        let plain = self
            .cipher
            .decrypt_segment(index, last, &sealed)
            .map_err(crypto_err)?;
        self.next += 1;
        Ok(self.trim(plain))
    }

    /// Reads until `need` ciphertext bytes are buffered; a short object is an integrity error.
    async fn fill(&mut self, need: usize) -> Result<(), AppError> {
        while self.buf.len() < need {
            match self.body.next().await {
                Some(chunk) => self.buf.extend_from_slice(&chunk?),
                None => return Err(integrity("the stored content is truncated")),
            }
        }
        Ok(())
    }

    /// Keeps only the requested bytes of a decrypted segment.
    fn trim(&mut self, plain: Vec<u8>) -> Bytes {
        let mut plain = Bytes::from(plain);
        let skip = usize::try_from(self.skip).map_or(plain.len(), |s| s.min(plain.len()));
        let _ = plain.split_to(skip);
        self.skip = 0;
        let keep = usize::try_from(self.remaining).map_or(plain.len(), |r| r.min(plain.len()));
        plain.truncate(keep);
        self.remaining -= keep as u64;
        plain
    }
}
