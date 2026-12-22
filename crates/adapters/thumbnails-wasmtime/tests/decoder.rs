//! The embedded decoder module in the sandbox. A build without the module skips these, unless
//! `RUSTDRIVE_REQUIRE_THUMBNAIL_MODULE` is set (CI sets it), when they fail instead.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::OnceLock;
use std::time::Duration;

use bytes::Bytes;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, Frame, ImageEncoder, Rgb, RgbImage};
use rustdrive_application::ports::blob_store::{BlobError, ByteStream};
use rustdrive_application::ports::{
    MAX_THUMBNAIL_BYTES, MODEL_PICTURE_SIZE, RenderedThumbnail, Rendering, ThumbnailRenderer,
};
use rustdrive_domain::{ThumbnailReason, ThumbnailSize};
use rustdrive_thumbnails_wasmtime::{ThumbnailLimits, WasmThumbnailRenderer, embedded_module};

const REQUIRE: &str = "RUSTDRIVE_REQUIRE_THUMBNAIL_MODULE";

/// The embedded module under the default limits, compiled once for the whole file.
fn decoder() -> Option<&'static WasmThumbnailRenderer> {
    static DECODER: OnceLock<Option<WasmThumbnailRenderer>> = OnceLock::new();
    DECODER
        .get_or_init(|| {
            let renderer = WasmThumbnailRenderer::embedded(ThumbnailLimits::default()).unwrap();
            if renderer.is_none() {
                assert!(
                    std::env::var_os(REQUIRE).is_none(),
                    "{REQUIRE} is set but this build embeds no thumbnail module"
                );
                eprintln!(
                    "skipped: no thumbnail module (set RUSTDRIVE_THUMBNAIL_MODULE at build time)"
                );
            }
            renderer
        })
        .as_ref()
}

fn with(limits: ThumbnailLimits) -> Option<WasmThumbnailRenderer> {
    decoder().map(|d| d.with_limits(limits).unwrap())
}

/// `input` in chunks of 1000 bytes, as blob storage delivers it.
fn stream(input: &[u8]) -> ByteStream {
    let chunks: Vec<Result<Bytes, BlobError>> = input
        .chunks(1000)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(chunks))
}

async fn render(renderer: &WasmThumbnailRenderer, input: &[u8]) -> Rendering {
    let len = u64::try_from(input.len()).unwrap();
    renderer
        .render(stream(input), len, ThumbnailSize::DEFAULT)
        .await
        .unwrap()
}

fn picture(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([
            u8::try_from(x * 255 / width).unwrap(),
            u8::try_from(y * 255 / height).unwrap(),
            if (x / 8 + y / 8) % 2 == 0 { 40 } else { 200 },
        ])
    })
}

fn jpeg(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .write_image(
            image,
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn png(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            image,
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn webp(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(
            image,
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn gif(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    let rgba = image::DynamicImage::ImageRgb8(image.clone()).into_rgba8();
    GifEncoder::new(&mut out)
        .encode_frame(Frame::new(rgba))
        .unwrap();
    out
}

fn assert_ready(rendered: &Rendering, size: (u32, u32)) {
    let Rendering::Ready(thumbnail) = rendered else {
        panic!("expected a thumbnail, got {rendered:?}")
    };
    assert_eq!(
        (u32::from(thumbnail.width), u32::from(thumbnail.height)),
        size
    );
    let decoded = image::load_from_memory_with_format(&thumbnail.jpeg, image::ImageFormat::Jpeg)
        .expect("a JPEG");
    assert_eq!((decoded.width(), decoded.height()), size);
}

#[test]
fn the_module_imports_nothing() {
    let Some(wasm) = embedded_module() else {
        assert!(
            std::env::var_os(REQUIRE).is_none(),
            "{REQUIRE} is set but no module is embedded"
        );
        return;
    };
    let module = wasmtime::Module::new(&wasmtime::Engine::default(), wasm).unwrap();
    let imports: Vec<String> = module
        .imports()
        .map(|i| format!("{}::{}", i.module(), i.name()))
        .collect();
    assert!(imports.is_empty(), "{imports:?}");
    let exports: Vec<&str> = module.exports().map(|e| e.name()).collect();
    for name in [
        "memory",
        "thumb_version",
        "thumb_alloc",
        "thumb_render",
        "thumb_output_ptr",
        "thumb_output_len",
    ] {
        assert!(exports.contains(&name), "{name} missing from {exports:?}");
    }
}

#[tokio::test]
async fn each_format_becomes_a_thumbnail_in_the_sandbox() {
    let Some(decoder) = decoder() else { return };
    assert!(decoder.decoder_version() >= 1);
    let image = picture(800, 600);
    for input in [
        jpeg(&image),
        png(&image),
        webp(&image),
        gif(&picture(80, 60)),
    ] {
        let rendered = render(decoder, &input).await;
        let size = if input.starts_with(b"GIF") {
            (80, 60)
        } else {
            (512, 384)
        };
        assert_ready(&rendered, size);
    }
}

#[tokio::test]
async fn an_unknown_format_is_unsupported() {
    let Some(decoder) = decoder() else { return };
    for input in [
        &b"PK\x03\x04\x14\x00"[..],
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        b"",
    ] {
        assert_eq!(
            render(decoder, input).await,
            Rendering::Refused(ThumbnailReason::Unsupported)
        );
    }
}

#[tokio::test]
async fn the_size_limit_refuses_before_reading() {
    let input = png(&picture(64, 64));
    let len = u64::try_from(input.len()).unwrap();
    let Some(small) = with(ThumbnailLimits {
        max_source_bytes: len - 1,
        ..ThumbnailLimits::default()
    }) else {
        return;
    };
    assert_eq!(
        render(&small, &input).await,
        Rendering::Refused(ThumbnailReason::TooLarge)
    );
}

#[tokio::test]
async fn the_pixel_limit_refuses_from_the_header() {
    let Some(strict) = with(ThumbnailLimits {
        max_pixels: 64 * 64 - 1,
        ..ThumbnailLimits::default()
    }) else {
        return;
    };
    let input = png(&picture(64, 64));
    assert_eq!(
        render(&strict, &input).await,
        Rendering::Refused(ThumbnailReason::TooLarge)
    );
    let lenient = strict
        .with_limits(ThumbnailLimits {
            max_pixels: 64 * 64,
            ..ThumbnailLimits::default()
        })
        .unwrap();
    assert_ready(&render(&lenient, &input).await, (64, 64));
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

/// The design's decompression bomb: 30,000 x 30,000 pixels declared in a 1 MB PNG.
#[tokio::test]
async fn a_decompression_bomb_is_refused_without_allocating_its_pixels() {
    let Some(decoder) = decoder() else { return };
    let mut bomb = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(&mut bomb, *b"IHDR", &ihdr);
    chunk(&mut bomb, *b"IDAT", &vec![0; 1 << 20]);
    chunk(&mut bomb, *b"IEND", &[]);
    let started = std::time::Instant::now();
    assert_eq!(
        render(decoder, &bomb).await,
        Rendering::Refused(ThumbnailReason::TooLarge)
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn the_memory_limit_stops_a_large_decode() {
    let Some(tight) = with(ThumbnailLimits {
        memory_bytes: 8 << 20,
        ..ThumbnailLimits::default()
    }) else {
        return;
    };
    // 2000 x 2000 RGB is 12 MB of pixels.
    let input = png(&picture(2000, 2000));
    assert_eq!(
        render(&tight, &input).await,
        Rendering::Refused(ThumbnailReason::Memory)
    );
}

#[tokio::test]
async fn the_time_limit_stops_a_slow_decode() {
    let input = jpeg(&picture(3000, 2000));
    let Some(hasty) = with(ThumbnailLimits {
        timeout: Duration::from_millis(1),
        ..ThumbnailLimits::default()
    }) else {
        return;
    };
    assert_eq!(
        render(&hasty, &input).await,
        Rendering::Refused(ThumbnailReason::Timeout)
    );
    let metered = hasty
        .with_limits(ThumbnailLimits {
            fuel: Some(1_000_000),
            ..ThumbnailLimits::default()
        })
        .unwrap();
    assert_eq!(
        render(&metered, &input).await,
        Rendering::Refused(ThumbnailReason::Timeout)
    );
}

/// A small deterministic generator, so a failing sample can be found again by its number.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// Sample `n`: a picture of one of the four formats, truncated, with bytes flipped,
/// overwritten or inserted.
fn mutated(bases: &[Vec<u8>], n: usize, rng: &mut XorShift) -> Vec<u8> {
    let mut sample = bases[n % bases.len()].clone();
    match (n / bases.len()) % 5 {
        0 => sample.truncate(rng.below(sample.len())),
        1 => {
            for _ in 0..=rng.below(16) {
                let at = rng.below(sample.len());
                sample[at] ^= 1 << rng.below(8);
            }
        }
        2 => {
            let at = rng.below(sample.len());
            let end = (at + 1 + rng.below(64)).min(sample.len());
            sample[at..end].iter_mut().for_each(|b| *b = 0xFF);
        }
        3 => {
            let at = rng.below(sample.len());
            let junk: Vec<u8> = (0..=rng.below(32)).map(|_| rng.byte()).collect();
            sample.splice(at..at, junk);
        }
        _ => {
            let at = rng.below(sample.len());
            sample[at] = rng.byte();
            sample.truncate(rng.below(sample.len()) + 1);
        }
    }
    sample
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_hundred_mutated_and_truncated_samples_each_end_in_a_picture_or_a_reason() {
    let Some(decoder) = decoder() else { return };
    let image = picture(96, 64);
    let bases = [jpeg(&image), png(&image), webp(&image), gif(&image)];
    let mut rng = XorShift(0x5EED_1234_ABCD_0001);
    let (mut ready, mut refused) = (0, std::collections::BTreeMap::<&str, usize>::new());
    for n in 0..500 {
        let sample = mutated(&bases, n, &mut rng);
        let len = u64::try_from(sample.len()).unwrap();
        let rendered = decoder
            .render(stream(&sample), len, ThumbnailSize::DEFAULT)
            .await
            .unwrap_or_else(|err| panic!("sample {n}: an error, not an outcome: {err}"));
        match rendered {
            Rendering::Ready(thumbnail) => {
                assert!(
                    thumbnail.width <= 512 && thumbnail.height <= 512,
                    "sample {n}"
                );
                image::load_from_memory_with_format(&thumbnail.jpeg, image::ImageFormat::Jpeg)
                    .unwrap_or_else(|err| panic!("sample {n}: {err}"));
                ready += 1;
            }
            Rendering::Refused(reason) => *refused.entry(reason.as_str()).or_default() += 1,
        }
    }
    eprintln!("500 samples: {ready} ready, refused {refused:?}");
    assert_eq!(ready + refused.values().sum::<usize>(), 500);
    assert!(ready > 0 && !refused.is_empty());
}

/// A little-endian EXIF block: turned a quarter (orientation 6), at a GPS position.
fn exif_with_position() -> Vec<u8> {
    let entry = |tag: u16, kind: u16, count: u32, value: u32| {
        let mut bytes = Vec::new();
        bytes.extend(tag.to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        bytes.extend(count.to_le_bytes());
        bytes.extend(value.to_le_bytes());
        bytes
    };
    let gps = 8 + 2 + 2 * 12 + 4;
    let mut exif = b"II\x2a\x00\x08\x00\x00\x00\x02\x00".to_vec();
    exif.extend(entry(0x0112, 3, 1, 6));
    exif.extend(entry(0x8825, 4, 1, gps));
    exif.extend(0u32.to_le_bytes());
    exif.extend(2u16.to_le_bytes());
    exif.extend(entry(0x0001, 2, 2, u32::from(b'N')));
    exif.extend(entry(0x0002, 5, 3, gps + 2 + 2 * 12 + 4));
    exif.extend(0u32.to_le_bytes());
    for (numerator, denominator) in [(38u32, 1u32), (43, 1), (2210, 100)] {
        exif.extend(numerator.to_le_bytes());
        exif.extend(denominator.to_le_bytes());
    }
    exif
}

/// The markers of the segments before the first scan.
fn markers(jpeg: &[u8]) -> Vec<u8> {
    let mut found = Vec::new();
    let mut at = 2;
    while jpeg[at + 1] != 0xDA {
        assert_eq!(jpeg[at], 0xFF, "a marker at {at}");
        found.push(jpeg[at + 1]);
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
    found
}

async fn model_picture(decoder: &WasmThumbnailRenderer, input: &[u8]) -> RenderedThumbnail {
    let len = u64::try_from(input.len()).unwrap();
    let rendered = decoder
        .render(stream(input), len, MODEL_PICTURE_SIZE)
        .await
        .unwrap();
    match rendered {
        Rendering::Ready(picture) => picture,
        Rendering::Refused(reason) => panic!("refused: {reason}"),
    }
}

/// The picture a model gateway is sent (AI pipeline AI6).
#[tokio::test]
async fn the_larger_picture_has_2048_pixels_at_most_and_no_exif_or_position() {
    let Some(decoder) = decoder() else { return };
    let photo = picture(2600, 1300);
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 90);
    encoder.set_exif_metadata(exif_with_position()).unwrap();
    encoder
        .write_image(&photo, 2600, 1300, ExtendedColorType::Rgb8)
        .unwrap();
    let mut png = Vec::new();
    let mut encoder = PngEncoder::new(&mut png);
    encoder.set_exif_metadata(exif_with_position()).unwrap();
    encoder
        .write_image(&photo, 2600, 1300, ExtendedColorType::Rgb8)
        .unwrap();
    for input in [jpeg, png] {
        let position = exif_with_position();
        assert!(input.windows(position.len()).any(|w| w == position));
        let sent = model_picture(decoder, &input).await;
        assert_eq!((sent.width, sent.height), (1024, 2048), "upright");
        assert_ready(&Rendering::Ready(sent.clone()), (1024, 2048));
        // JFIF, tables and the frame: no application segment for EXIF, XMP or ICC, no comment.
        let markers = markers(&sent.jpeg);
        assert!(
            markers
                .iter()
                .all(|m| matches!(m, 0xE0 | 0xDB | 0xC0 | 0xC4)),
            "{markers:02X?}"
        );
        assert!(!sent.jpeg.windows(4).any(|w| w == b"Exif"));
    }
    let small = model_picture(decoder, &self::png(&picture(300, 200))).await;
    assert_eq!((small.width, small.height), (300, 200), "never enlarged");
}

#[tokio::test]
async fn thumbnails_keep_their_own_limits_beside_the_larger_picture() {
    let Some(decoder) = decoder() else { return };
    let photo = jpeg(&picture(2400, 1600));
    let before = render(decoder, &photo).await;
    let larger = model_picture(decoder, &photo).await;
    assert_eq!((larger.width, larger.height), (2048, 1365));
    assert_eq!(render(decoder, &photo).await, before);
    assert_ready(&before, (512, 341));
    // Noise does not compress: the same 512 x 512 pixels are too much for a thumbnail only.
    let mut rng = XorShift(0x5EED_1234_ABCD_0002);
    let noise = png(&RgbImage::from_fn(512, 512, |_, _| {
        Rgb([rng.byte(), rng.byte(), rng.byte()])
    }));
    assert_eq!(
        render(decoder, &noise).await,
        Rendering::Refused(ThumbnailReason::Crashed)
    );
    assert!(model_picture(decoder, &noise).await.jpeg.len() > MAX_THUMBNAIL_BYTES);
}
