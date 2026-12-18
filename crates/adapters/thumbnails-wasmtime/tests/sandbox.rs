//! The sandbox against modules that misbehave, written here in WebAssembly text: loops,
//! memory growth, traps, junk answers, imports, and the stream around them. None needs the
//! real decoder.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use bytes::Bytes;
use rustdrive_application::ports::blob_store::{BlobError, ByteStream};
use rustdrive_application::ports::{Rendering, ThumbnailRenderer};
use rustdrive_domain::{ThumbnailReason, ThumbnailSize};
use rustdrive_thumbnails_wasmtime::{LoadError, ThumbnailLimits, WasmThumbnailRenderer};

/// Where the test modules put the file.
const INPUT: u32 = 1024;

/// A module with the decoder's exports; `alloc` and `render` are function bodies, `extra` more
/// fields. `alloc` records the length in `$len` and answers [`INPUT`] unless `alloc` says
/// otherwise; the output is `$out_ptr`/`$out_len`.
fn module(render: &str, extra: &str) -> Vec<u8> {
    module_with_alloc(
        &format!("(global.set $len (local.get 0)) (i32.const {INPUT})"),
        render,
        extra,
    )
}

fn module_with_alloc(alloc: &str, render: &str, extra: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 2)
            (global $len (mut i32) (i32.const 0))
            (global $out_ptr (mut i32) (i32.const 0))
            (global $out_len (mut i32) (i32.const 0))
            {extra}
            (func (export "thumb_version") (result i32) (i32.const 7))
            (func (export "thumb_alloc") (param i32) (result i32) {alloc})
            (func (export "thumb_render") (param i32 i64) (result i32) {render})
            (func (export "thumb_output_ptr") (result i32) (global.get $out_ptr))
            (func (export "thumb_output_len") (result i32) (global.get $out_len)))"#
    ))
    .unwrap()
}

/// A render answering with the `len` bytes at 4096, which `data` fills.
fn answering(data: &[u8]) -> Vec<u8> {
    let escaped: String = data.iter().fold(String::new(), |mut text, b| {
        let _ = write!(text, "\\{b:02x}");
        text
    });
    module(
        &format!(
            "(global.set $out_ptr (i32.const 4096)) (global.set $out_len (i32.const {})) (i32.const 0)",
            data.len()
        ),
        &format!(r#"(data (i32.const 4096) "{escaped}")"#),
    )
}

/// A JPEG skeleton of `width` x `height`: what the host checks, without pixels.
fn skeleton(width: u16, height: u16) -> Vec<u8> {
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
    jpeg.extend([0xFF, 0xC0, 0x00, 0x0B, 0x08]);
    jpeg.extend(height.to_be_bytes());
    jpeg.extend(width.to_be_bytes());
    jpeg.extend([0x01, 0x01, 0x11, 0x00]);
    jpeg.extend([
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x12, 0xFF, 0xD9,
    ]);
    jpeg
}

fn limits() -> ThumbnailLimits {
    ThumbnailLimits {
        timeout: Duration::from_secs(5),
        ..ThumbnailLimits::default()
    }
}

fn renderer(wasm: &[u8], limits: ThumbnailLimits) -> WasmThumbnailRenderer {
    WasmThumbnailRenderer::new(wasm, limits).unwrap()
}

fn stream(chunks: &[&[u8]]) -> ByteStream {
    let chunks: Vec<Result<Bytes, BlobError>> = chunks
        .iter()
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(chunks))
}

async fn render(renderer: &WasmThumbnailRenderer, input: &[u8]) -> Rendering {
    let len = u64::try_from(input.len()).unwrap();
    renderer
        .render(stream(&[input]), len, ThumbnailSize::DEFAULT)
        .await
        .unwrap()
}

fn refused(reason: ThumbnailReason) -> Rendering {
    Rendering::Refused(reason)
}

#[tokio::test]
async fn a_module_that_loops_forever_is_stopped_within_a_second_of_its_deadline() {
    let timeout = Duration::from_millis(300);
    let looping = renderer(
        &module("(loop $spin (br $spin)) (i32.const 0)", ""),
        ThumbnailLimits {
            timeout,
            ..limits()
        },
    );
    let started = Instant::now();
    assert_eq!(
        render(&looping, b"x").await,
        refused(ThumbnailReason::Timeout)
    );
    let took = started.elapsed();
    assert!(
        took >= timeout && took < timeout + Duration::from_secs(1),
        "{took:?}"
    );
}

#[tokio::test]
async fn fuel_stops_a_loop_long_before_the_deadline() {
    let looping = renderer(
        &module("(loop $spin (br $spin)) (i32.const 0)", ""),
        ThumbnailLimits {
            fuel: Some(10_000_000),
            timeout: Duration::from_secs(60),
            ..limits()
        },
    );
    let started = Instant::now();
    assert_eq!(
        render(&looping, b"x").await,
        refused(ThumbnailReason::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn memory_growth_past_the_limit_is_memory() {
    let grow = "(loop $more (br_if $more (i32.ne (memory.grow (i32.const 16)) (i32.const -1)))) (i32.const 0)";
    let greedy = renderer(
        &module(grow, ""),
        ThumbnailLimits {
            memory_bytes: 4 << 20,
            ..limits()
        },
    );
    assert_eq!(
        render(&greedy, b"x").await,
        refused(ThumbnailReason::Memory)
    );
}

#[tokio::test]
async fn a_file_that_does_not_fit_the_memory_is_memory() {
    let alloc = "(drop (memory.grow (i32.add (i32.shr_u (local.get 0) (i32.const 16)) (i32.const 1)))) (i32.const 131072)";
    let small = renderer(
        &module_with_alloc(alloc, "(i32.const 1)", "(global $unused i32 (i32.const 0))"),
        ThumbnailLimits {
            memory_bytes: 1 << 20,
            ..limits()
        },
    );
    let file = vec![0u8; 2 << 20];
    assert_eq!(
        render(&small, &file).await,
        refused(ThumbnailReason::Memory)
    );
    assert_eq!(
        render(&small, b"tiny").await,
        refused(ThumbnailReason::Unsupported)
    );
}

#[tokio::test]
async fn a_file_over_the_size_limit_is_not_read() {
    let any = renderer(
        &module("(i32.const 1)", ""),
        ThumbnailLimits {
            max_source_bytes: 10,
            ..limits()
        },
    );
    let untouchable: ByteStream = Box::pin(futures::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, BlobError>>> { panic!("the stream was read") },
    ));
    let rendered = any
        .render(untouchable, 11, ThumbnailSize::DEFAULT)
        .await
        .unwrap();
    assert_eq!(rendered, refused(ThumbnailReason::TooLarge));
    let rendered = any
        .render(stream(&[b"0123456789"]), 10, ThumbnailSize::DEFAULT)
        .await
        .unwrap();
    assert_eq!(rendered, refused(ThumbnailReason::Unsupported));
}

#[tokio::test]
async fn the_pixel_limit_reaches_the_module() {
    // Answers too_large when the limit it is given is below 1000.
    let checks = "(if (result i32) (i64.lt_u (local.get 1) (i64.const 1000)) (then (i32.const 3)) (else (i32.const 1)))";
    let wasm = module(checks, "");
    let strict = renderer(
        &wasm,
        ThumbnailLimits {
            max_pixels: 999,
            ..limits()
        },
    );
    assert_eq!(
        render(&strict, b"x").await,
        refused(ThumbnailReason::TooLarge)
    );
    let lenient = renderer(
        &wasm,
        ThumbnailLimits {
            max_pixels: 1000,
            ..limits()
        },
    );
    assert_eq!(
        render(&lenient, b"x").await,
        refused(ThumbnailReason::Unsupported)
    );
}

#[tokio::test]
async fn the_file_is_streamed_into_the_instance_in_order() {
    // Answers with the file's last byte as its code.
    let last = "(i32.load8_u (i32.add (i32.const 1023) (global.get $len)))";
    let echo = renderer(&module(last, ""), limits());
    let rendered = echo
        .render(
            stream(&[b"ab", b"", b"c", b"\x02"]),
            4,
            ThumbnailSize::DEFAULT,
        )
        .await
        .unwrap();
    assert_eq!(rendered, refused(ThumbnailReason::Damaged));
    let rendered = echo
        .render(stream(&[b"\x03"]), 1, ThumbnailSize::DEFAULT)
        .await
        .unwrap();
    assert_eq!(rendered, refused(ThumbnailReason::TooLarge));
}

#[tokio::test]
async fn a_stream_of_the_wrong_length_or_failing_is_an_error_not_a_refusal() {
    let any = renderer(&module("(i32.const 1)", ""), limits());
    assert!(
        any.render(stream(&[b"abc"]), 2, ThumbnailSize::DEFAULT)
            .await
            .is_err()
    );
    assert!(
        any.render(stream(&[b"a"]), 2, ThumbnailSize::DEFAULT)
            .await
            .is_err()
    );
    let failing: ByteStream = Box::pin(futures::stream::iter(vec![
        Ok(Bytes::from_static(b"a")),
        Err(BlobError::Transport("connection reset".into())),
    ]));
    assert!(
        any.render(failing, 2, ThumbnailSize::DEFAULT)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn each_file_gets_a_fresh_instance() {
    // The first call in an instance answers unsupported, any later one damaged.
    let counting = "(if (result i32) (i32.eqz (global.get $calls)) (then (global.set $calls (i32.const 1)) (i32.const 1)) (else (i32.const 2)))";
    let once = renderer(
        &module(counting, "(global $calls (mut i32) (i32.const 0))"),
        limits(),
    );
    for _ in 0..3 {
        assert_eq!(
            render(&once, b"x").await,
            refused(ThumbnailReason::Unsupported)
        );
    }
}

#[tokio::test]
async fn refusal_codes_and_traps_map_to_reasons() {
    let cases = [
        ("(i32.const 1)", ThumbnailReason::Unsupported),
        ("(i32.const 2)", ThumbnailReason::Damaged),
        ("(i32.const 3)", ThumbnailReason::TooLarge),
        ("(i32.const 42)", ThumbnailReason::Crashed),
        ("(unreachable)", ThumbnailReason::Crashed),
        ("(i32.load (i32.const -1))", ThumbnailReason::Crashed),
    ];
    for (body, reason) in cases {
        let module = renderer(&module(body, ""), limits());
        assert_eq!(render(&module, b"x").await, refused(reason), "{body}");
    }
}

#[tokio::test]
async fn a_checked_jpeg_is_the_thumbnail() {
    let jpeg = skeleton(100, 80);
    let rendered = render(&renderer(&answering(&jpeg), limits()), b"x").await;
    let Rendering::Ready(thumbnail) = rendered else {
        panic!("{rendered:?}")
    };
    assert_eq!((thumbnail.width, thumbnail.height), (100, 80));
    assert_eq!(&thumbnail.jpeg[..], &jpeg[..]);
}

#[tokio::test]
async fn a_module_that_returns_junk_is_refused() {
    let mut no_end = skeleton(100, 80);
    no_end.truncate(no_end.len() - 2);
    for junk in [
        &b"not a jpeg at all"[..],
        &skeleton(513, 80),
        &skeleton(0, 80),
        &no_end,
        b"",
    ] {
        let module = renderer(&answering(junk), limits());
        assert_eq!(
            render(&module, b"x").await,
            refused(ThumbnailReason::Crashed),
            "{junk:?}"
        );
    }
}

#[tokio::test]
async fn an_answer_too_large_or_outside_memory_is_refused() {
    let cases = [
        // 300 KiB inside a memory grown to hold it: over the 256 KiB cap.
        "(drop (memory.grow (i32.const 8))) (global.set $out_len (i32.const 307200)) (i32.const 0)",
        // Past the end of the memory.
        "(global.set $out_ptr (i32.const 131000)) (global.set $out_len (i32.const 1000)) (i32.const 0)",
        "(global.set $out_ptr (i32.const -1)) (global.set $out_len (i32.const 2)) (i32.const 0)",
    ];
    for body in cases {
        let module = renderer(&module(body, ""), limits());
        assert_eq!(
            render(&module, b"x").await,
            refused(ThumbnailReason::Crashed),
            "{body}"
        );
    }
}

#[tokio::test]
async fn an_input_place_outside_memory_is_refused() {
    let outside = renderer(
        &module_with_alloc("(i32.const -16)", "(i32.const 1)", ""),
        limits(),
    );
    assert_eq!(
        render(&outside, b"some bytes").await,
        refused(ThumbnailReason::Crashed)
    );
}

#[test]
fn a_module_with_an_import_is_refused() {
    let importing =
        wat::parse_str(r#"(module (import "env" "clock" (func)) (memory (export "memory") 1))"#)
            .unwrap();
    let err = WasmThumbnailRenderer::new(&importing, limits()).unwrap_err();
    assert!(
        matches!(&err, LoadError::Import(name) if name == "env::clock"),
        "{err}"
    );
}

#[test]
fn a_module_without_the_exports_or_not_wasm_is_refused() {
    let bare = wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap();
    let err = WasmThumbnailRenderer::new(&bare, limits()).unwrap_err();
    assert!(matches!(err, LoadError::Exports(_)), "{err}");
    let err = WasmThumbnailRenderer::new(b"not wasm", limits()).unwrap_err();
    assert!(matches!(err, LoadError::Compile(_)), "{err}");
}

#[test]
fn the_version_is_the_modules() {
    let module = renderer(&module("(i32.const 1)", ""), limits());
    assert_eq!(module.decoder_version(), 7);
}
