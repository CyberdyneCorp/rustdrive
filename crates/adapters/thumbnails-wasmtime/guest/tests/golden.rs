//! Golden tests of the pipeline, run natively: every input is generated here, the output is
//! decoded again and its size and colours compared with what a person would expect to see.

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{Delay, Frame, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};
use rustdrive_thumbnailer::{Output, Refusal, render};

const MAX_PIXELS: u64 = 50_000_000;
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const WHITE: [u8; 3] = [255, 255, 255];

/// A `width` x `height` picture in four coloured quarters: red, green / blue, yellow.
fn quarters(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb(match (x < width / 2, y < height / 2) {
            (true, true) => RED,
            (false, true) => GREEN,
            (true, false) => BLUE,
            (false, false) => YELLOW,
        })
    })
}

struct Extra {
    exif: Option<Vec<u8>>,
    icc: Option<Vec<u8>>,
}

const PLAIN: Extra = Extra {
    exif: None,
    icc: None,
};

fn jpeg(image: &RgbImage, extra: Extra) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
    if let Some(exif) = extra.exif {
        encoder.set_exif_metadata(exif).unwrap();
    }
    if let Some(icc) = extra.icc {
        encoder.set_icc_profile(icc).unwrap();
    }
    encoder
        .write_image(
            image,
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn png_rgba(image: &RgbaImage, extra: Extra) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = PngEncoder::new(&mut out);
    if let Some(exif) = extra.exif {
        encoder.set_exif_metadata(exif).unwrap();
    }
    if let Some(icc) = extra.icc {
        encoder.set_icc_profile(icc).unwrap();
    }
    encoder
        .write_image(
            image,
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    out
}

fn png(image: &RgbImage, extra: Extra) -> Vec<u8> {
    png_rgba(
        &image::DynamicImage::ImageRgb8(image.clone()).into_rgba8(),
        extra,
    )
}

fn webp(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(
            image,
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn gif(frames: Vec<RgbaImage>) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        let frames = frames
            .into_iter()
            .map(|f| Frame::from_parts(f, 0, 0, Delay::from_numer_denom_ms(100, 1)));
        encoder.encode_frames(frames).unwrap();
    }
    out
}

/// A little-endian EXIF (TIFF) block with `orientation` and, with `gps`, a GPS position.
fn exif(orientation: u16, gps: bool) -> Vec<u8> {
    let entries: u16 = if gps { 2 } else { 1 };
    let gps_ifd = 8 + 2 + 12 * u32::from(entries) + 4;
    let mut t = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    t.extend(entries.to_le_bytes());
    entry(&mut t, 0x0112, 3, 1, u32::from(orientation));
    if gps {
        entry(&mut t, 0x8825, 4, 1, gps_ifd);
    }
    t.extend(0u32.to_le_bytes());
    if gps {
        let rationals = gps_ifd + 2 + 12 * 2 + 4;
        t.extend(2u16.to_le_bytes());
        entry(&mut t, 0x0001, 2, 2, u32::from_le_bytes(*b"N\0\0\0"));
        entry(&mut t, 0x0002, 5, 3, rationals);
        t.extend(0u32.to_le_bytes());
        for (numerator, denominator) in [(38, 1), (43, 1), (2_210, 100)] {
            t.extend(u32::to_le_bytes(numerator));
            t.extend(u32::to_le_bytes(denominator));
        }
    }
    t
}

fn entry(t: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32) {
    t.extend(tag.to_le_bytes());
    t.extend(kind.to_le_bytes());
    t.extend(count.to_le_bytes());
    t.extend(value.to_le_bytes());
}

fn ok(input: &[u8]) -> (Output, RgbImage) {
    let output = render(input, 512, MAX_PIXELS).expect("a thumbnail");
    let decoded = image::load_from_memory_with_format(&output.jpeg, image::ImageFormat::Jpeg)
        .expect("the output is a JPEG")
        .into_rgb8();
    assert_eq!(decoded.dimensions(), (output.width, output.height));
    assert_only_pixels(&output.jpeg);
    (output, decoded)
}

/// The JPEG carries no application segment but JFIF's APP0: no EXIF, GPS, ICC or XMP.
fn assert_only_pixels(jpeg: &[u8]) {
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let mut at = 2;
    while at + 4 <= jpeg.len() {
        assert_eq!(jpeg[at], 0xFF, "a marker at {at}");
        let marker = jpeg[at + 1];
        if marker == 0xDA {
            break;
        }
        assert!(
            !(0xE1..=0xEF).contains(&marker),
            "APP{} segment",
            marker - 0xE0
        );
        assert_ne!(marker, 0xFE, "a comment segment");
        let len = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        at += 2 + len;
    }
    for needle in [&b"Exif"[..], b"GPS", b"ICC_PROFILE", b"http://ns.adobe.com"] {
        assert!(
            !jpeg.windows(needle.len()).any(|w| w == needle),
            "{needle:?}"
        );
    }
}

fn close(image: &RgbImage, x: u32, y: u32, expected: [u8; 3], tolerance: i16) {
    let got = image.get_pixel(x, y).0;
    let near = got
        .iter()
        .zip(expected)
        .all(|(&g, e)| (i16::from(g) - i16::from(e)).abs() <= tolerance);
    assert!(
        near,
        "pixel ({x}, {y}) is {got:?}, expected about {expected:?}"
    );
}

/// The colours at the centres of the four quarters, clockwise from top left.
fn assert_quarters(image: &RgbImage, [tl, tr, bl, br]: Quarters) {
    let (w, h) = image.dimensions();
    close(image, w / 4, h / 4, tl, 24);
    close(image, 3 * w / 4, h / 4, tr, 24);
    close(image, w / 4, 3 * h / 4, bl, 24);
    close(image, 3 * w / 4, 3 * h / 4, br, 24);
}

#[test]
fn each_format_gives_the_same_picture() {
    let picture = quarters(96, 64);
    let frame = image::DynamicImage::ImageRgb8(picture.clone()).into_rgba8();
    for (name, input) in [
        ("jpeg", jpeg(&picture, PLAIN)),
        ("png", png(&picture, PLAIN)),
        ("webp", webp(&picture)),
        ("gif", gif(vec![frame.clone()])),
    ] {
        let (output, decoded) = ok(&input);
        assert_eq!((output.width, output.height), (96, 64), "{name}");
        assert_quarters(&decoded, [RED, GREEN, BLUE, YELLOW]);
    }
}

#[test]
fn a_large_picture_is_shrunk_to_512_on_its_longer_side() {
    let picture = quarters(1600, 1200);
    for input in [jpeg(&picture, PLAIN), png(&picture, PLAIN), webp(&picture)] {
        let (output, decoded) = ok(&input);
        assert_eq!((output.width, output.height), (512, 384));
        assert_quarters(&decoded, [RED, GREEN, BLUE, YELLOW]);
    }
    let tall = quarters(300, 2000);
    let (output, _) = ok(&png(&tall, PLAIN));
    assert_eq!((output.width, output.height), (77, 512));
}

#[test]
fn a_small_picture_is_not_enlarged() {
    let (output, decoded) = ok(&png(&quarters(10, 6), PLAIN));
    assert_eq!((output.width, output.height), (10, 6));
    close(&decoded, 1, 1, RED, 40);
    let (output, _) = ok(&png(&RgbImage::from_pixel(1, 1, Rgb(BLUE)), PLAIN));
    assert_eq!((output.width, output.height), (1, 1));
}

/// Stored as `quarters(64, 32)`, each EXIF orientation shows these quarters once upright.
type Quarters = [[u8; 3]; 4];

const UPRIGHT: [(u16, (u32, u32), Quarters); 8] = [
    (1, (64, 32), [RED, GREEN, BLUE, YELLOW]),
    (2, (64, 32), [GREEN, RED, YELLOW, BLUE]),
    (3, (64, 32), [YELLOW, BLUE, GREEN, RED]),
    (4, (64, 32), [BLUE, YELLOW, RED, GREEN]),
    (5, (32, 64), [RED, BLUE, GREEN, YELLOW]),
    (6, (32, 64), [BLUE, RED, YELLOW, GREEN]),
    (7, (32, 64), [YELLOW, GREEN, BLUE, RED]),
    (8, (32, 64), [GREEN, YELLOW, RED, BLUE]),
];

#[test]
fn all_eight_orientations_come_out_upright() {
    let stored = quarters(64, 32);
    for (orientation, size, expected) in UPRIGHT {
        let extra = || Extra {
            exif: Some(exif(orientation, false)),
            icc: None,
        };
        for (name, input) in [
            ("jpeg", jpeg(&stored, extra())),
            ("png", png(&stored, extra())),
        ] {
            let (output, decoded) = ok(&input);
            assert_eq!(
                (output.width, output.height),
                size,
                "{name} orientation {orientation}"
            );
            assert_quarters(&decoded, expected);
        }
    }
}

#[test]
fn a_sideways_photo_with_a_gps_position_comes_out_upright_without_it() {
    let input = jpeg(
        &quarters(4032, 3024),
        Extra {
            exif: Some(exif(6, true)),
            icc: None,
        },
    );
    assert!(input.windows(4).any(|w| w == b"Exif"), "the input has EXIF");
    let (output, decoded) = ok(&input);
    assert_eq!((output.width, output.height), (384, 512));
    assert_quarters(&decoded, [BLUE, RED, YELLOW, GREEN]);
    assert!(output.jpeg.len() < 256 * 1024);
}

/// sRGB red is (234, 51, 35) in Display P3: shown as sRGB it is red again.
#[test]
fn a_display_p3_picture_is_converted_to_srgb() {
    let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let picture = RgbImage::from_pixel(32, 32, Rgb([234, 51, 35]));
    let tagged = || Extra {
        exif: None,
        icc: Some(p3.clone()),
    };
    for input in [jpeg(&picture, tagged()), png(&picture, tagged())] {
        let (_, decoded) = ok(&input);
        close(&decoded, 16, 16, RED, 10);
    }
    // Untagged, the same values are taken as sRGB.
    let (_, decoded) = ok(&png(&picture, PLAIN));
    close(&decoded, 16, 16, [234, 51, 35], 6);
}

#[test]
fn a_cmyk_jpeg_is_shown_in_rgb() {
    // Cyan, magenta, yellow and black quarters, without ink limits or a profile.
    let (width, height) = (64u16, 32u16);
    let mut cmyk = Vec::new();
    for y in 0..height {
        for x in 0..width {
            cmyk.extend(match (x < width / 2, y < height / 2) {
                (true, true) => [255, 0, 0, 0],
                (false, true) => [0, 255, 0, 0],
                (true, false) => [0, 0, 255, 0],
                (false, false) => [0, 0, 0, 255],
            });
        }
    }
    let mut input = Vec::new();
    jpeg_encoder::Encoder::new(&mut input, 95)
        .encode(&cmyk, width, height, jpeg_encoder::ColorType::Cmyk)
        .unwrap();
    let (output, decoded) = ok(&input);
    assert_eq!((output.width, output.height), (64, 32));
    assert_quarters(&decoded, [[0, 255, 255], [255, 0, 255], YELLOW, [0, 0, 0]]);
}

#[test]
fn transparency_is_shown_on_white() {
    let picture = RgbaImage::from_fn(64, 32, |x, _| {
        if x < 32 {
            Rgba([0, 0, 0, 0])
        } else {
            Rgba([0, 0, 255, 255])
        }
    });
    let (_, decoded) = ok(&png_rgba(&picture, PLAIN));
    close(&decoded, 8, 16, WHITE, 4);
    close(&decoded, 56, 16, BLUE, 24);
    let (_, decoded) = ok(&gif(vec![picture]));
    close(&decoded, 8, 16, WHITE, 4);
    close(&decoded, 56, 16, BLUE, 24);
}

#[test]
fn an_animation_shows_its_first_frame() {
    let red = RgbaImage::from_pixel(40, 40, Rgba([255, 0, 0, 255]));
    let blue = RgbaImage::from_pixel(40, 40, Rgba([0, 0, 255, 255]));
    let (_, decoded) = ok(&gif(vec![red, blue]));
    close(&decoded, 20, 20, RED, 24);
}

#[test]
fn the_format_comes_from_the_content_not_the_name() {
    // A PNG and a JPEG, whatever they are called: only bytes reach the decoder.
    assert!(render(&png(&quarters(8, 8), PLAIN), 512, MAX_PIXELS).is_ok());
    for input in [
        &b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
        b"PK\x03\x04\x14\x00\x00\x00",
        b"BM\x36\x00\x00\x00",
        b"",
    ] {
        assert_eq!(render(input, 512, MAX_PIXELS), Err(Refusal::Unsupported));
    }
}

#[test]
fn a_damaged_picture_is_refused() {
    for input in [
        &b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00garbage"[..],
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDRxx",
        b"GIF89a\x01",
        b"RIFF\x10\x00\x00\x00WEBPVP8 \x00",
    ] {
        assert_eq!(
            render(input, 512, MAX_PIXELS),
            Err(Refusal::Damaged),
            "{input:?}"
        );
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn chunk(png: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    png.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

#[test]
fn a_decompression_bomb_is_refused_from_its_header() {
    // 30,000 x 30,000 pixels declared, in a few bytes.
    let mut bomb = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(&mut bomb, *b"IHDR", &ihdr);
    chunk(
        &mut bomb,
        *b"IDAT",
        &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
    );
    chunk(&mut bomb, *b"IEND", &[]);
    assert_eq!(render(&bomb, 512, MAX_PIXELS), Err(Refusal::TooLarge));
    // The limit is the caller's.
    let small = png(&quarters(100, 100), PLAIN);
    assert_eq!(render(&small, 512, 9_999), Err(Refusal::TooLarge));
    assert!(render(&small, 512, 10_000).is_ok());
}

#[test]
fn a_progressive_jpeg_decodes() {
    let picture = quarters(96, 64);
    let mut input = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut input, 95);
    encoder.set_progressive(true);
    encoder
        .encode(&picture, 96, 64, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let (output, decoded) = ok(&input);
    assert_eq!((output.width, output.height), (96, 64));
    assert_quarters(&decoded, [RED, GREEN, BLUE, YELLOW]);
}
