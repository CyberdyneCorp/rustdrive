//! The module's answer is untrusted too (design TH4): at most the bytes its size may take
//! ([`max_picture_bytes`]), a JPEG from its start to its end marker, and a frame no larger than
//! asked for.

use rustdrive_application::ports::thumbnail_renderer::max_picture_bytes;
use rustdrive_domain::ThumbnailSize;

/// The width and height of `jpeg` when it passes the checks for a picture of `size`.
pub fn checked_dimensions(jpeg: &[u8], size: ThumbnailSize) -> Option<(u16, u16)> {
    let framed = jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) && jpeg.ends_with(&[0xFF, 0xD9]);
    if jpeg.len() > max_picture_bytes(size) || !framed {
        return None;
    }
    let (width, height) = frame_size(jpeg)?;
    let sane = |side: u16| (1..=size.get()).contains(&side);
    (sane(width) && sane(height)).then_some((width, height))
}

/// Start-of-frame markers: `C0` to `CF` except DHT (`C4`), JPG (`C8`) and DAC (`CC`).
fn is_frame_header(marker: u8) -> bool {
    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
}

/// The size in the first frame header, walking the segments before the first scan.
fn frame_size(jpeg: &[u8]) -> Option<(u16, u16)> {
    let mut at = 2;
    loop {
        if *jpeg.get(at)? != 0xFF {
            return None;
        }
        let marker = *jpeg.get(at + 1)?;
        if marker == 0xFF {
            at += 1;
            continue;
        }
        if matches!(marker, 0xDA | 0xD9) {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([*jpeg.get(at + 2)?, *jpeg.get(at + 3)?]));
        if len < 2 {
            return None;
        }
        let segment = jpeg.get(at + 4..at + 2 + len)?;
        if is_frame_header(marker) {
            let side =
                |i: usize| Some(u16::from_be_bytes([*segment.get(i)?, *segment.get(i + 1)?]));
            return Some((side(3)?, side(1)?));
        }
        at += 2 + len;
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ports::{
        MAX_MODEL_PICTURE_BYTES, MAX_THUMBNAIL_BYTES, MODEL_PICTURE_SIZE,
    };

    use super::*;

    const THUMBNAIL: ThumbnailSize = ThumbnailSize::DEFAULT;

    /// A JPEG skeleton: SOI, an APP0, a baseline frame header of `width` x `height`, a scan
    /// header and EOI. Enough for the checks, which never decode.
    pub fn skeleton(width: u16, height: u16) -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend([0xFF, 0xE0, 0x00, 0x07, b'J', b'F', b'I', b'F', 0x00]);
        jpeg.extend([0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpeg.extend(height.to_be_bytes());
        jpeg.extend(width.to_be_bytes());
        jpeg.extend([0x01, 0x01, 0x11, 0x00]);
        jpeg.extend([0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        jpeg.extend([0x12, 0x34, 0xFF, 0xD9]);
        jpeg
    }

    #[test]
    fn a_thumbnail_sized_jpeg_passes() {
        assert_eq!(
            checked_dimensions(&skeleton(512, 384), THUMBNAIL),
            Some((512, 384))
        );
        assert_eq!(checked_dimensions(&skeleton(1, 1), THUMBNAIL), Some((1, 1)));
    }

    #[test]
    fn a_frame_too_large_or_empty_is_refused() {
        assert_eq!(checked_dimensions(&skeleton(513, 10), THUMBNAIL), None);
        assert_eq!(checked_dimensions(&skeleton(10, 513), THUMBNAIL), None);
        assert_eq!(checked_dimensions(&skeleton(0, 10), THUMBNAIL), None);
        assert_eq!(checked_dimensions(&skeleton(10, 0), THUMBNAIL), None);
    }

    /// A valid small frame in exactly `len` bytes, filled up with comments.
    fn padded(len: usize) -> Vec<u8> {
        let mut jpeg = skeleton(10, 10);
        let mut missing = len - jpeg.len();
        while missing > 0 {
            // A comment takes 4 to 65,537 bytes, and never leaves fewer than 4 to fill.
            let take = if missing <= 65_537 {
                missing
            } else {
                missing.min(65_537 + 4) - 4
            };
            let mut comment = vec![0; take];
            comment[..2].copy_from_slice(&[0xFF, 0xFE]);
            comment[2..4].copy_from_slice(&u16::try_from(take - 2).unwrap().to_be_bytes());
            jpeg.splice(2..2, comment);
            missing -= take;
        }
        jpeg
    }

    #[test]
    fn each_size_has_its_own_limit_of_bytes() {
        let accepted = |len, size| checked_dimensions(&padded(len), size).is_some();
        assert!(accepted(MAX_THUMBNAIL_BYTES, THUMBNAIL));
        assert!(!accepted(MAX_THUMBNAIL_BYTES + 1, THUMBNAIL));
        assert!(accepted(MAX_THUMBNAIL_BYTES + 1, MODEL_PICTURE_SIZE));
        assert!(accepted(MAX_MODEL_PICTURE_BYTES, MODEL_PICTURE_SIZE));
        assert!(!accepted(MAX_MODEL_PICTURE_BYTES + 1, MODEL_PICTURE_SIZE));
        let side = MODEL_PICTURE_SIZE.get();
        assert!(checked_dimensions(&skeleton(side, 1), MODEL_PICTURE_SIZE).is_some());
        assert!(checked_dimensions(&skeleton(side + 1, 1), MODEL_PICTURE_SIZE).is_none());
    }

    #[test]
    fn junk_is_refused() {
        let long = padded(MAX_THUMBNAIL_BYTES + 1);
        let mut no_end = skeleton(10, 10);
        no_end.truncate(no_end.len() - 2);
        let mut scan_first = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02];
        scan_first.extend(skeleton(10, 10).split_off(2));
        let cases: [&[u8]; 7] = [
            b"",
            b"not a jpeg at all",
            &[0xFF, 0xD8, 0xFF, 0xD9],
            &[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFF, 0xD9],
            &long,
            &no_end,
            &scan_first,
        ];
        for jpeg in cases {
            assert_eq!(
                checked_dimensions(jpeg, THUMBNAIL),
                None,
                "{:?}",
                &jpeg[..jpeg.len().min(16)]
            );
        }
    }

    #[test]
    fn a_segment_length_past_the_end_is_refused() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF, 0x00, 0xFF, 0xD9];
        assert_eq!(checked_dimensions(&jpeg, THUMBNAIL), None);
    }
}
