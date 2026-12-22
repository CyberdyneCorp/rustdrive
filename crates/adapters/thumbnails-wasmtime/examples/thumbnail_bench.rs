//! Measures the design's table (thumbnails task 1.4, AI pipeline task 1.4): decode, shrink to
//! 512 px (or to the size given: 2048 for the picture a model is sent) and encode, one thread,
//! in the sandbox with the default limits, on pictures generated here. Prints a Markdown table;
//! docs/ops/reference-runs/ keeps the results.
//!
//! ```text
//! RUSTDRIVE_THUMBNAIL_MODULE=/abs/path/rustdrive_thumbnailer.wasm \
//!   cargo run --release -p rustdrive-thumbnails-wasmtime --example thumbnail_bench [runs] [size]
//! ```
//!
//! Each case is rendered `runs` times (default 3) on a fresh instance; the table shows the
//! median time and the instance's memory, which a WebAssembly memory never gives back.

#![allow(
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a command-line measurement"
)]

use std::time::{Duration, Instant};

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{Delay, ExtendedColorType, Frame, ImageEncoder, Rgb, RgbImage, RgbaImage};
use rustdrive_domain::ThumbnailSize;
use rustdrive_thumbnails_wasmtime::run::{Run, Stop};
use rustdrive_thumbnails_wasmtime::{ThumbnailLimits, embedded_module, engine};

/// A photo-like picture: smooth gradients under fine noise, which JPEG and PNG cannot
/// compress away the way they would a flat colour.
fn photo(width: u32, height: u32) -> RgbImage {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    RgbImage::from_fn(width, height, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let noise = i64::from(seed.to_le_bytes()[0] % 24) - 12;
        let channel =
            |v: u64| u8::try_from((i64::try_from(v).unwrap() + noise).clamp(0, 255)).unwrap();
        Rgb([
            channel(u64::from(x) * 255 / u64::from(width)),
            channel(u64::from(y) * 255 / u64::from(height)),
            channel(u64::from(x + y) * 127 / u64::from(width + height) + 64),
        ])
    })
}

/// A screenshot-like picture: flat panels and thin lines.
fn screenshot(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        if y < 40 {
            Rgb([40, 44, 52])
        } else if x < 240 {
            Rgb([245, 246, 248])
        } else if y % 24 == 0 {
            Rgb([220, 220, 225])
        } else {
            Rgb([255, 255, 255])
        }
    })
}

/// A scanned page: rows of dark marks the size of letters on slightly uneven paper.
fn page(width: u32, height: u32) -> RgbImage {
    let paper = noise(width, height);
    RgbImage::from_fn(width, height, |x, y| {
        let grain = paper.get_pixel(x, y)[0] % 12;
        let margin = x < 250 || x > width - 250 || y < 300 || y > height - 300;
        let mark = !margin && y % 60 < 34 && (x / 5 + (y / 60) * 7) % 5 < 2 && x % 170 > 20;
        Rgb([if mark { 30 + grain } else { 240 + grain }; 3])
    })
}

/// Random pixels: the worst case for the size of the answer.
fn noise(width: u32, height: u32) -> RgbImage {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    RgbImage::from_fn(width, height, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let [r, g, b, ..] = seed.to_le_bytes();
        Rgb([r, g, b])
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

fn progressive_jpeg(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    encoder.set_progressive(true);
    let (width, height) = (
        u16::try_from(image.width()).unwrap(),
        u16::try_from(image.height()).unwrap(),
    );
    encoder
        .encode(image, width, height, jpeg_encoder::ColorType::Rgb)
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

fn animation() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        for n in 0..10u8 {
            let frame = RgbaImage::from_fn(480, 270, |x, _| {
                image::Rgba([n * 20, u8::try_from(x % 256).unwrap(), 128, 255])
            });
            encoder
                .encode_frame(Frame::from_parts(
                    frame,
                    0,
                    0,
                    Delay::from_numer_denom_ms(80, 1),
                ))
                .unwrap();
        }
    }
    out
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

/// 30,000 x 30,000 pixels declared in 0.9 MB.
fn bomb() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: [u8; 4], data: &[u8]| {
        png.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
        let start = png.len();
        png.extend(kind);
        png.extend(data);
        let crc = crc32(&png[start..]);
        png.extend(crc.to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend(30_000u32.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(*b"IHDR", &ihdr);
    chunk(*b"IDAT", &vec![0; 900_000]);
    chunk(*b"IEND", &[]);
    png
}

/// Makes one case's input.
type Case = Box<dyn Fn() -> Vec<u8>>;

struct Measured {
    time: Duration,
    memory: usize,
    outcome: String,
}

fn render_once(
    engine: &wasmtime::Engine,
    module: &wasmtime::Module,
    input: &[u8],
    size: ThumbnailSize,
) -> Measured {
    let limits = ThumbnailLimits::default();
    let started = Instant::now();
    let len = u32::try_from(input.len()).unwrap();
    let mut run = match Run::start(engine, module, limits, len) {
        Ok(run) => run,
        Err(stop) => {
            return Measured {
                time: started.elapsed(),
                memory: 0,
                outcome: outcome(Err(stop)),
            };
        }
    };
    for chunk in input.chunks(1 << 20) {
        run.write(chunk).map_err(|_| "write").unwrap();
    }
    let rendered = run.render(size);
    Measured {
        time: started.elapsed(),
        memory: run.memory_bytes(),
        outcome: outcome(rendered.map(|t| (t.width, t.height, t.jpeg.len()))),
    }
}

fn outcome(rendered: Result<(u16, u16, usize), Stop>) -> String {
    match rendered {
        Ok((w, h, bytes)) => format!("{w} x {h}, {} KB", bytes / 1000),
        Err(Stop::Refused(reason)) => reason.to_string(),
        Err(Stop::Failed(err)) => format!("error: {err}"),
    }
}

fn main() {
    let runs: usize = std::env::args().nth(1).map_or(3, |n| n.parse().unwrap());
    let size = std::env::args()
        .nth(2)
        .map_or(ThumbnailSize::DEFAULT, |px| {
            ThumbnailSize::new(px.parse().unwrap()).expect("16 to 4096 pixels")
        });
    let wasm = embedded_module().expect("build with RUSTDRIVE_THUMBNAIL_MODULE set");
    let engine = engine::engine(false).unwrap();
    engine::start_epoch_ticker(&engine).unwrap();
    let module = wasmtime::Module::new(&engine, wasm).unwrap();
    let cases: Vec<(&str, Case)> = vec![
        (
            "JPEG 12 MP (4000 x 3000)",
            Box::new(|| jpeg(&photo(4000, 3000))),
        ),
        (
            "JPEG 24 MP (6000 x 4000)",
            Box::new(|| jpeg(&photo(6000, 4000))),
        ),
        (
            "JPEG 48 MP (8000 x 6000)",
            Box::new(|| jpeg(&photo(8000, 6000))),
        ),
        (
            "JPEG 48 MP, progressive",
            Box::new(|| progressive_jpeg(&photo(8000, 6000))),
        ),
        (
            "JPEG scan, 300 dpi A4 (2480 x 3508)",
            Box::new(|| jpeg(&page(2480, 3508))),
        ),
        (
            "PNG pure noise (2048 x 2048)",
            Box::new(|| png(&noise(2048, 2048))),
        ),
        ("PNG 12 MP photo", Box::new(|| png(&photo(4000, 3000)))),
        (
            "PNG screenshot (1920 x 1080)",
            Box::new(|| png(&screenshot(1920, 1080))),
        ),
        (
            "WebP 12 MP, lossless",
            Box::new(|| webp(&photo(4000, 3000))),
        ),
        ("GIF animation (480 x 270, 10 frames)", Box::new(animation)),
        ("PNG bomb, 30,000 x 30,000", Box::new(bomb)),
    ];
    println!("Longer side: at most {size} px.\n");
    println!("| Source | File | Time (median of {runs}) | Sandbox memory | Outcome |");
    println!("| --- | --- | --- | --- | --- |");
    for (name, make) in cases {
        let input = make();
        let mut measured: Vec<Measured> = (0..runs)
            .map(|_| render_once(&engine, &module, &input, size))
            .collect();
        measured.sort_by_key(|m| m.time);
        let median = &measured[measured.len() / 2];
        println!(
            "| {name} | {:.1} MB | {:.3} s | {} MiB | {} |",
            mb(input.len()),
            median.time.as_secs_f64(),
            median.memory >> 20,
            median.outcome
        );
    }
}

#[allow(clippy::cast_precision_loss, reason = "a size for people to read")]
fn mb(bytes: usize) -> f64 {
    bytes as f64 / 1e6
}
