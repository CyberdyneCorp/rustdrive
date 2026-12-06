//! Arbitrary host-call arguments (task 4.5): the checks the hooks role applies to what a
//! component passes (`set-metadata`, `add-label`, `add-annotation`, `log`, stdout, `read-chunk`
//! lengths, `http-fetch` requests) and to the caller's answers never panic, and the run's
//! report stays within its bounds whatever the sequence of calls.
//!
//! The input is a sequence of calls: an operation byte, a two-byte big-endian length, then that
//! many bytes of argument.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_hooks_protocol::{CallerMessage, MAX_CHUNK_BYTES};
use rustdrive_hooks_wasmtime::bindings::rustdrive::hooks::types::{Header, Method, Request};
use rustdrive_hooks_wasmtime::host::{
    MAX_ANNOTATIONS, MAX_LABELS, ReadBudget, Writes, fetch_request,
};
use rustdrive_hooks_wasmtime::logs::{LogBuffer, MAX_LOG_BYTES, Stdio, TRUNCATED};

/// The read cap of the fuzzed run.
const READ_CAP: u64 = 1024 * 1024;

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

fn call(run: &mut Run, op: u8, arg: &[u8]) {
    let text = String::from_utf8_lossy(arg);
    match op % 8 {
        0 => drop(run.writes.set_metadata(&text)),
        1 => drop(run.writes.add_label(&text)),
        2 => {
            let (anchor, body) = text.split_once('\0').unwrap_or((&text, "{}"));
            drop(run.writes.add_annotation(anchor, body));
        }
        3 => run.logs.push(arg.first().copied().unwrap_or(0), &text),
        4 => run.logs.write(Stdio::Stdout, arg),
        5 => read(run, arg),
        6 => drop(serde_json::from_slice::<CallerMessage>(arg)),
        _ => fetch(arg, &text),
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

/// An `http-fetch` request built from `arg`.
fn fetch(arg: &[u8], text: &str) {
    let method = match arg.first().copied().unwrap_or(0) % 6 {
        0 => Method::Get,
        1 => Method::Head,
        2 => Method::Post,
        3 => Method::Put,
        4 => Method::Patch,
        _ => Method::Delete,
    };
    let (url, header) = text.split_once('\n').unwrap_or((text, ""));
    let request = Request {
        method,
        url: url.to_owned(),
        headers: vec![Header {
            name: header.to_owned(),
            value: header.to_owned(),
        }],
        body: Some(arg.repeat(16)),
    };
    if let Ok(request) = fetch_request(request) {
        assert_eq!(request.url, url);
    }
}

/// The report's bounds.
fn check(run: Run) {
    if let Some(doc) = &run.writes.metadata {
        let size = serde_json::to_vec(doc).map_or(usize::MAX, |b| b.len());
        assert!(size <= MAX_DOC_BYTES, "a {size}-byte document was kept");
    }
    assert!(run.writes.labels.len() <= MAX_LABELS);
    assert!(run.writes.annotations.len() <= MAX_ANNOTATIONS);
    let logs = run.logs.finish();
    let bytes: usize = logs.iter().map(|l| l.message.len()).sum();
    assert!(bytes <= MAX_LOG_BYTES + TRUNCATED.len(), "{bytes} bytes of logs");
    assert!(logs.iter().all(|l| l.level <= 4));
}
