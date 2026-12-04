//! Size and range arithmetic between plaintext and ciphertext offsets.
//!
//! A blob of `n` plaintext bytes has `n / S + 1` segments: every full segment is a non-final
//! segment, and the final segment carries the remaining `n % S` bytes (possibly zero). Each
//! segment adds a 16-byte tag, so a full segment is `S + 16` ciphertext bytes and the final
//! one is shorter. This makes the final segment recognizable by its length alone.

use std::ops::Range;

use crate::cipher::TAG_LEN;
use crate::error::CryptoError;
use crate::header::Header;

const TAG: u64 = TAG_LEN as u64;

/// Ciphertext layout of a blob, derived from its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    header_len: u64,
    segment_size: u64,
}

/// The segments and ciphertext bytes needed to serve a plaintext range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentSpan {
    /// Indexes of the segments to decrypt.
    pub segments: Range<u64>,
    /// Ciphertext bytes to fetch, as absolute blob offsets (header included).
    pub ciphertext: Range<u64>,
    /// Plaintext bytes to drop from the start of the first decrypted segment.
    pub skip: u64,
    /// Plaintext bytes to return in total.
    pub len: u64,
}

impl Layout {
    /// Layout of blobs written with `header`.
    pub fn of(header: &Header) -> Self {
        Self {
            header_len: header.encoded_len() as u64,
            segment_size: u64::from(header.segment_size()),
        }
    }

    /// Encoded header length; segment 0 starts here.
    pub const fn header_len(&self) -> u64 {
        self.header_len
    }

    /// Plaintext bytes per full segment.
    pub const fn segment_size(&self) -> u64 {
        self.segment_size
    }

    /// Number of segments, the empty final one included.
    pub const fn segment_count(&self, plain_len: u64) -> u64 {
        plain_len / self.segment_size + 1
    }

    /// Whether segment `index` is the final segment of a `plain_len`-byte blob.
    pub const fn is_last(&self, index: u64, plain_len: u64) -> bool {
        index + 1 == self.segment_count(plain_len)
    }

    /// Total blob size for `plain_len` bytes of plaintext.
    pub const fn ciphertext_len(&self, plain_len: u64) -> u64 {
        self.header_len + plain_len + TAG * self.segment_count(plain_len)
    }

    /// Plaintext size of a blob of `ciphertext_len` bytes, or `Integrity` if no plaintext
    /// size encodes to that length.
    pub const fn plaintext_len(&self, ciphertext_len: u64) -> Result<u64, CryptoError> {
        let Some(body) = ciphertext_len.checked_sub(self.header_len) else {
            return Err(CryptoError::Integrity);
        };
        let full = body / (self.segment_size + TAG);
        let rest = body % (self.segment_size + TAG);
        if rest < TAG {
            return Err(CryptoError::Integrity);
        }
        Ok(full * self.segment_size + rest - TAG)
    }

    /// Absolute ciphertext range of segment `index` in a `plain_len`-byte blob, or
    /// [`CryptoError::RangeNotSatisfiable`] if the blob has no such segment.
    pub const fn segment_range(
        &self,
        index: u64,
        plain_len: u64,
    ) -> Result<Range<u64>, CryptoError> {
        if index >= self.segment_count(plain_len) {
            return Err(CryptoError::RangeNotSatisfiable);
        }
        Ok(self.segment_range_unchecked(index, plain_len))
    }

    /// [`Layout::segment_range`] for an index known to be in range.
    const fn segment_range_unchecked(&self, index: u64, plain_len: u64) -> Range<u64> {
        let start = self.header_len + index * (self.segment_size + TAG);
        let plain = if self.is_last(index, plain_len) {
            plain_len % self.segment_size
        } else {
            self.segment_size
        };
        start..start + plain + TAG
    }

    /// Maps the plaintext byte range `range` of a `plain_len`-byte blob to segments.
    ///
    /// `range.end` is clamped to `plain_len`, as HTTP does for a last-byte position past the
    /// end. A range starting at or past `plain_len` is [`CryptoError::RangeNotSatisfiable`].
    pub fn ciphertext_range_for(
        &self,
        range: Range<u64>,
        plain_len: u64,
    ) -> Result<SegmentSpan, CryptoError> {
        if range.start >= range.end {
            return Err(CryptoError::EmptyRange);
        }
        if range.start >= plain_len {
            return Err(CryptoError::RangeNotSatisfiable);
        }
        let end = range.end.min(plain_len);
        let first = range.start / self.segment_size;
        let last = (end - 1) / self.segment_size;
        Ok(SegmentSpan {
            segments: first..last + 1,
            ciphertext: self.segment_range_unchecked(first, plain_len).start
                ..self.segment_range_unchecked(last, plain_len).end,
            skip: range.start - first * self.segment_size,
            len: end - range.start,
        })
    }

    /// The plaintext range of an HTTP suffix range (`bytes=-n`): the last `n` bytes.
    pub fn suffix(n: u64, plain_len: u64) -> Range<u64> {
        plain_len.saturating_sub(n)..plain_len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cipher::CipherKind;

    /// 16-byte segments with a 21-byte (AES-256-GCM) header keep the arithmetic readable.
    fn layout() -> Layout {
        let header = Header::generate(CipherKind::Aes256Gcm, 1)
            .unwrap()
            .with_segment_size(16)
            .unwrap();
        Layout::of(&header)
    }

    #[test]
    fn sizes_round_trip() {
        let layout = layout();
        for plain in 0..200 {
            let ct = layout.ciphertext_len(plain);
            assert_eq!(layout.plaintext_len(ct), Ok(plain), "plain {plain}");
        }
        assert_eq!(layout.ciphertext_len(0), 21 + 16);
        assert_eq!(layout.ciphertext_len(16), 21 + 32 + 16);
    }

    #[test]
    fn impossible_ciphertext_lengths_are_integrity_errors() {
        let layout = layout();
        assert_eq!(layout.plaintext_len(20), Err(CryptoError::Integrity));
        assert_eq!(layout.plaintext_len(21), Err(CryptoError::Integrity));
        assert_eq!(layout.plaintext_len(21 + 15), Err(CryptoError::Integrity));
        // A full segment with no final segment after it was truncated.
        assert_eq!(layout.plaintext_len(21 + 32), Err(CryptoError::Integrity));
    }

    #[test]
    fn segment_ranges_tile_the_blob() {
        let layout = layout();
        let plain = 40;
        let mut offset = layout.header_len();
        for i in 0..layout.segment_count(plain) {
            let r = layout.segment_range(i, plain).unwrap();
            assert_eq!(r.start, offset);
            offset = r.end;
        }
        assert_eq!(offset, layout.ciphertext_len(plain));
        assert!(layout.is_last(2, plain));
        assert_eq!(
            layout.segment_range(layout.segment_count(plain), plain),
            Err(CryptoError::RangeNotSatisfiable)
        );
        assert_eq!(
            layout.segment_range(10, plain),
            Err(CryptoError::RangeNotSatisfiable)
        );
        assert!(!layout.is_last(1, plain));
    }

    #[test]
    fn range_within_one_segment() {
        let span = layout().ciphertext_range_for(18..20, 40).unwrap();
        assert_eq!(span.segments, 1..2);
        assert_eq!(span.ciphertext, 21 + 32..21 + 64);
        assert_eq!((span.skip, span.len), (2, 2));
    }

    #[test]
    fn range_across_segments() {
        let span = layout().ciphertext_range_for(10..35, 40).unwrap();
        assert_eq!(span.segments, 0..3);
        assert_eq!(span.ciphertext, 21..21 + 64 + 8 + 16);
        assert_eq!((span.skip, span.len), (10, 25));
    }

    #[test]
    fn range_end_is_clamped() {
        let span = layout().ciphertext_range_for(30..1000, 40).unwrap();
        assert_eq!(span.segments, 1..3);
        assert_eq!(span.len, 10);
    }

    #[test]
    fn range_ending_on_a_segment_boundary_needs_no_extra_segment() {
        let span = layout().ciphertext_range_for(0..32, 32).unwrap();
        assert_eq!(span.segments, 0..2);
        assert_eq!(span.ciphertext.end, 21 + 64);
    }

    #[test]
    fn suffix_range() {
        let layout = layout();
        let range = Layout::suffix(5, 40);
        assert_eq!(range, 35..40);
        let span = layout.ciphertext_range_for(range, 40).unwrap();
        assert_eq!(span.segments, 2..3);
        assert_eq!(span.ciphertext, 21 + 64..21 + 64 + 8 + 16);
        assert_eq!((span.skip, span.len), (3, 5));
        assert_eq!(Layout::suffix(100, 40), 0..40);
    }

    #[test]
    fn empty_and_unsatisfiable_ranges() {
        let layout = layout();
        assert_eq!(
            layout.ciphertext_range_for(5..5, 40),
            Err(CryptoError::EmptyRange)
        );
        assert_eq!(
            layout.ciphertext_range_for(40..41, 40),
            Err(CryptoError::RangeNotSatisfiable)
        );
        assert_eq!(
            layout.ciphertext_range_for(0..1, 0),
            Err(CryptoError::RangeNotSatisfiable)
        );
        assert_eq!(
            layout.ciphertext_range_for(Layout::suffix(5, 0), 0),
            Err(CryptoError::EmptyRange)
        );
    }
}
