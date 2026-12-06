//! A test component for the runtime: what it does depends on the file's name, so one component
//! covers every limit and host function. Pre-commit accepts when the action succeeds and rejects
//! with its error otherwise; post-commit returns the same result.
//!
//! | name          | action                                                              |
//! |---------------|---------------------------------------------------------------------|
//! | `accept`      | logs a line and prints to stdout and stderr                         |
//! | `reject`      | fails with "no thanks"                                              |
//! | `spin`        | loops forever, burning fuel (fuel stops it first)                   |
//! | `slow`        | loops forever reading the clock (the epoch deadline stops it)       |
//! | `grow`        | allocates until memory runs out                                     |
//! | `trap`        | panics (an `unreachable` trap)                                      |
//! | `read-all`    | reads the file in 64 KiB chunks to its end, fails with a read error |
//! | `read-once`   | reads 16 bytes                                                      |
//! | `write`       | sets metadata, adds a label and an annotation                       |
//! | `foreign`     | writes a document naming the reserved `system.labels` namespace     |
//! | `fetch`       | fetches the cloud metadata address                                  |
//! | `metadata`    | fails with its own namespace's document, or "none"                  |
//! | `log-flood`   | logs and prints far more than the per-run log cap                   |
//! | `empty-flood` | prints a million newlines, then logs 20,000 empty lines             |

use std::hint::black_box;

use rustdrive::hooks::host;
use rustdrive::hooks::types::{Method, Request};

wit_bindgen::generate!({
    path: "../../../../../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

struct Probe;

impl Guest for Probe {
    fn pre_commit(file: FileInfo) -> Verdict {
        match act(&file) {
            Ok(()) => Verdict::Accept,
            Err(reason) => Verdict::Reject(reason),
        }
    }

    fn post_commit(file: FileInfo) -> Result<(), String> {
        act(&file)
    }
}

export!(Probe);

fn act(file: &FileInfo) -> Result<(), String> {
    match file.name.as_str() {
        "accept" => greet(),
        "reject" => Err("no thanks".to_owned()),
        "spin" => spin(),
        "slow" => slow(),
        "grow" => grow(),
        "trap" => panic!("the probe traps"),
        "read-all" => read_all(),
        "read-once" => host::read_chunk(0, 16).map(drop),
        "write" => write(),
        "foreign" => host::set_metadata(r#"{"system.labels": {"invoice": true}}"#),
        "fetch" => fetch(),
        "metadata" => Err(host::get_metadata("hook.probe").unwrap_or_else(|| "none".into())),
        "log-flood" => flood(),
        "empty-flood" => empty_flood(),
        other => Err(format!("unknown action {other}")),
    }
}

fn greet() -> Result<(), String> {
    host::log(2, "hello from the probe");
    println!("to stdout");
    eprintln!("to stderr");
    Ok(())
}

fn slow() -> Result<(), String> {
    loop {
        black_box(std::time::Instant::now());
    }
}

fn spin() -> Result<(), String> {
    let mut n = 0u64;
    loop {
        n = black_box(n.wrapping_add(1));
    }
}

fn grow() -> Result<(), String> {
    let mut kept: Vec<Vec<u8>> = Vec::new();
    loop {
        kept.push(black_box(vec![1u8; 1024 * 1024]));
    }
}

fn read_all() -> Result<(), String> {
    let mut offset = 0u64;
    loop {
        let chunk = host::read_chunk(offset, 64 * 1024)?;
        if chunk.is_empty() {
            return Ok(());
        }
        offset += chunk.len() as u64;
    }
}

fn write() -> Result<(), String> {
    host::set_metadata(r#"{"pages": 3}"#)?;
    host::add_label("invoice")?;
    host::add_annotation(r#"{"page": 1}"#, r#"{"text": "total"}"#)
}

fn fetch() -> Result<(), String> {
    let request = Request {
        method: Method::Get,
        url: "http://169.254.169.254/latest/meta-data".to_owned(),
        headers: Vec::new(),
        body: None,
    };
    let response = host::http_fetch(&request)?;
    Err(format!("fetched {}", response.status))
}

fn empty_flood() -> Result<(), String> {
    let newlines = vec![b'\n'; 1_000_000];
    std::io::Write::write_all(&mut std::io::stdout(), &newlines).map_err(|e| e.to_string())?;
    for _ in 0..20_000 {
        host::log(2, "");
    }
    Ok(())
}

fn flood() -> Result<(), String> {
    let line = "x".repeat(1000);
    for _ in 0..100 {
        host::log(2, &line);
        println!("{line}");
    }
    Ok(())
}
