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
use rustdrive_application::ports::{Rendering, ThumbnailRenderer};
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
