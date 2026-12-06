//! Arbitrary host-call arguments (task 4.5): the checks the hooks role applies to what a
//! component passes (`set-metadata`, `add-label`, `add-annotation`, `log`, stdout, `read-chunk`
//! lengths, `http-fetch` requests) and to the caller's framed answers never panic, and the
//! run's `Done` report and every `HttpFetch` request fit one protocol frame whatever the
//! sequence of calls.
//!
//! The input is a sequence of calls: an operation byte, a two-byte big-endian length, then that
//! many bytes of argument. The operation's low three bits choose the call; its high five bits
//! repeat the argument up to 1,024 times (at most 1 MiB), so that the 64 KiB and 512 KiB caps are
//! reached within `-max_len=4096`. A repeated argument is wrapped to stay valid JSON where the
//! call takes JSON.

#![no_main]

use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_hooks_protocol::{
    MAX_CHUNK_BYTES, MAX_FRAME, WireOutcome, WireReport, WorkerCodec, WorkerMessage,
};
use rustdrive_hooks_wasmtime::bindings::rustdrive::hooks::types::{Header, Method, Request};
use rustdrive_hooks_wasmtime::host::{
    MAX_ANNOTATIONS, MAX_ANNOTATIONS_BYTES, MAX_LABELS, ReadBudget, Writes, fetch_request,
};
use rustdrive_hooks_wasmtime::logs::{LogBuffer, MAX_LOG_BYTES, Stdio, TRUNCATED, line_cost};
use rustdrive_hooks_wasmtime::run::MAX_REPORT_TEXT_BYTES;
use tokio_util::codec::Decoder;

/// The read cap of the fuzzed run.
const READ_CAP: u64 = 1024 * 1024;
/// The longest repeated argument.
const MAX_SCALED: usize = 1024 * 1024;

#[derive(Default)]
struct Run {
    writes: Writes,
    logs: LogBuffer,
    reads: Option<ReadBudget>,
    read: u64,
}

fuzz_target!(|data: &[u8]| {
    let mut run = Run::default();
    let mut rest = data;
    while let [op, hi, lo, tail @ ..] = rest {
        let len = usize::from(u16::from_be_bytes([*hi, *lo])).min(tail.len());
        let (arg, next) = tail.split_at(len);
        call(&mut run, *op, arg);
        rest = next;
    }
    check(run);
});

/// How many times operation `op` repeats an argument of `len` bytes.
fn times(op: u8, len: usize) -> usize {
    let wanted = 1usize << (op >> 3).min(10);
    wanted.min(MAX_SCALED / len.max(1)).max(1)
}

fn call(run: &mut Run, op: u8, arg: &[u8]) {
    let n = times(op, arg.len());
    let text = String::from_utf8_lossy(arg).repeat(n);
    match op % 8 {
        0 if n == 1 => drop(run.writes.set_metadata(&text)),
        0 => drop(run.writes.set_metadata(&serde_json::json!({ "k": text }).to_string())),
        1 => drop(run.writes.add_label(&text)),
        2 if n == 1 => {
            let (anchor, body) = text.split_once('\0').unwrap_or((&text, "{}"));
            drop(run.writes.add_annotation(anchor, body));
        }
        // `1e5,` repeated is a list of numbers that print longer than they parse.
        2 => drop(run.writes.add_annotation("{}", &format!("[{text}0]"))),
        3 => run.logs.push(arg.first().copied().unwrap_or(0), &text),
        4 => run.logs.write(Stdio::Stdout, &arg.repeat(n)),
        5 => read(run, arg),
        6 => decode(arg),
        _ => fetch(arg, &text, n),
    }
}

/// A `read-chunk` of the length in `arg`, answered in full.
fn read(run: &mut Run, arg: &[u8]) {
    let budget = run.reads.get_or_insert_with(|| ReadBudget::new(READ_CAP));
    let len = arg.iter().take(4).fold(0u32, |n, b| (n << 8) | u32::from(*b));
    if let Ok(granted) = budget.grant(len) {
        assert!(granted <= len && granted as usize <= MAX_CHUNK_BYTES);
        budget.consume(granted as usize);
        run.read += u64::from(granted);
        assert!(run.read <= READ_CAP, "read {} past the cap", run.read);
    }
}

/// The caller's bytes on the wire, length prefixes included, decoded as the hooks role does.
fn decode(arg: &[u8]) {
    let mut codec = WorkerCodec::default();
    let mut wire = BytesMut::from(arg);
    while let Ok(Some(_)) = codec.decode(&mut wire) {}
}

/// An `http-fetch` request built from `arg`: its first byte is the number of headers.
fn fetch(arg: &[u8], text: &str, n: usize) {
    let method = match arg.first().copied().unwrap_or(0) % 6 {
        0 => Method::Get,
        1 => Method::Head,
        2 => Method::Post,
        3 => Method::Put,
        4 => Method::Patch,
        _ => Method::Delete,
    };
    let (url, header) = text.split_once('\n').unwrap_or((text, ""));
    let count = usize::from(arg.first().copied().unwrap_or(1));
    let request = Request {
        method,
        url: url.to_owned(),
        headers: (0..count)
            .map(|_| Header {
                name: header.to_owned(),
                value: header.to_owned(),
            })
            .collect(),
        body: Some(arg.repeat(n.saturating_mul(16).min(MAX_SCALED / arg.len().max(1)))),
    };
    if let Ok(request) = fetch_request(request) {
        assert_eq!(request.url, url);
        let frame = serde_json::to_vec(&WorkerMessage::HttpFetch { request }).unwrap();
        assert!(frame.len() <= MAX_FRAME, "a {}-byte fetch frame", frame.len());
    }
}

/// The report's bounds: each cap, and the whole `Done` within one frame.
fn check(run: Run) {
    let writes = run.writes;
    if let Some(doc) = &writes.metadata {
        let size = serde_json::to_vec(doc).map_or(usize::MAX, |b| b.len());
        assert!(size <= MAX_DOC_BYTES, "a {size}-byte document was kept");
    }
    assert!(writes.labels.len() <= MAX_LABELS);
    assert!(writes.annotations.len() <= MAX_ANNOTATIONS);
    assert!(writes.annotation_bytes <= MAX_ANNOTATIONS_BYTES);
    let logs = run.logs.finish();
    assert!(logs.len() <= MAX_LOG_BYTES / line_cost("") + 1, "{} lines", logs.len());
    let wire = serde_json::to_vec(&logs).unwrap().len();
    assert!(wire <= MAX_LOG_BYTES + line_cost(TRUNCATED), "{wire} bytes of logs");
    assert!(logs.iter().all(|l| l.level <= 4));
    // The longest texts a report carries: control characters, six bytes each as JSON.
    let text = "\u{1}".repeat(MAX_REPORT_TEXT_BYTES);
    let report = WireReport {
        reason: Some(text.clone()),
        metadata: writes.metadata,
        labels: writes.labels,
        annotations: writes.annotations,
        logs,
        fuel: u64::MAX,
        duration_ms: u64::MAX,
        error: Some(text),
        ..WireReport::ended(WireOutcome::LimitExceeded)
    };
    let frame = serde_json::to_vec(&WorkerMessage::Done { report }).unwrap();
    assert!(frame.len() <= MAX_FRAME, "a {}-byte Done frame", frame.len());
}
