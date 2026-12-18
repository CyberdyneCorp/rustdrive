//! The module's answer is untrusted too (design TH4): at most [`MAX_OUTPUT_BYTES`], a JPEG
//! from its start to its end marker, and a frame no larger than asked for.

/// The largest thumbnail accepted from the module.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// The width and height of `jpeg` when it passes the checks for a thumbnail of at most
/// `max_side` pixels a side.
pub fn checked_dimensions(jpeg: &[u8], max_side: u32) -> Option<(u32, u32)> {
    let framed = jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) && jpeg.ends_with(&[0xFF, 0xD9]);
    if jpeg.len() > MAX_OUTPUT_BYTES || !framed {
        return None;
    }
    let (width, height) = frame_size(jpeg)?;
    let sane = |side: u32| (1..=max_side).contains(&side);
    (sane(width) && sane(height)).then_some((width, height))
}

/// Start-of-frame markers: `C0` to `CF` except DHT (`C4`), JPG (`C8`) and DAC (`CC`).
fn is_frame_header(marker: u8) -> bool {
    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
}

/// The size in the first frame header, walking the segments before the first scan.
fn frame_size(jpeg: &[u8]) -> Option<(u32, u32)> {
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
            let side = |i: usize| {
                Some(u32::from(u16::from_be_bytes([
                    *segment.get(i)?,
                    *segment.get(i + 1)?,
                ])))
            };
            return Some((side(3)?, side(1)?));
        }
        at += 2 + len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            checked_dimensions(&skeleton(512, 384), 512),
            Some((512, 384))
        );
        assert_eq!(checked_dimensions(&skeleton(1, 1), 512), Some((1, 1)));
    }

    #[test]
    fn a_frame_too_large_or_empty_is_refused() {
        assert_eq!(checked_dimensions(&skeleton(513, 10), 512), None);
        assert_eq!(checked_dimensions(&skeleton(10, 513), 512), None);
        assert_eq!(checked_dimensions(&skeleton(0, 10), 512), None);
        assert_eq!(checked_dimensions(&skeleton(10, 0), 512), None);
    }

    #[test]
    fn junk_is_refused() {
        let mut long = skeleton(10, 10);
        long.splice(2..2, [0xFF, 0xFE, 0xFF, 0xFF].repeat(MAX_OUTPUT_BYTES / 4));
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
                checked_dimensions(jpeg, 512),
                None,
                "{:?}",
                &jpeg[..jpeg.len().min(16)]
            );
        }
    }

    #[test]
    fn a_segment_length_past_the_end_is_refused() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF, 0x00, 0xFF, 0xD9];
        assert_eq!(checked_dimensions(&jpeg, 512), None);
    }
}
