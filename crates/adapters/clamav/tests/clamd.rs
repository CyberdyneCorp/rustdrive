//! The clamd adapter, against a scripted clamd on a local socket and against a real clamd.
//!
//! The real-clamd tests need `RUSTDRIVE_TEST_CLAMD_ADDR` (`host:port`; the compose clamd is
//! `127.0.0.1:23310`) and are skipped otherwise. The stream-limit test also needs
//! `RUSTDRIVE_TEST_CLAMD_STREAM_MAX_BYTES`, clamd's `StreamMaxLength` in bytes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::ports::{ScanVerdict, VirusScanPort};
use rustdrive_application::{BlobError, ByteStream, ErrorCode};
use rustdrive_clamav::{ClamdScanner, ClamdSettings, EICAR, FRAME_BYTES};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MIB: usize = 1024 * 1024;

fn scanner(addr: &str, timeout: Duration, max_stream_bytes: u64) -> ClamdScanner {
    ClamdScanner::new(ClamdSettings {
        addr: addr.to_owned(),
        timeout,
        max_stream_bytes,
    })
}

fn stream(parts: Vec<Bytes>) -> ByteStream {
    Box::pin(futures::stream::iter(
        parts.into_iter().map(Ok::<_, BlobError>),
    ))
}

/// `count` chunks of `size` zero bytes, built one at a time as they are read.
fn zeros(count: usize, size: usize) -> ByteStream {
    let chunk = Bytes::from(vec![0_u8; size]);
    Box::pin(futures::stream::iter(
        (0..count).map(move |_| Ok::<_, BlobError>(chunk.clone())),
    ))
}

/// What the scripted clamd saw of one `INSTREAM`.
#[derive(Debug, Default)]
struct Seen {
    largest_frame: AtomicUsize,
    total: AtomicUsize,
}

/// How the scripted clamd behaves.
#[derive(Debug, Clone, Copy)]
enum Script {
    /// Reads the whole stream, then answers this reply.
    Answer(&'static str),
    /// Reads up to this many content bytes, answers the size-limit error and closes.
    LimitAt(usize),
    /// Reads the whole stream and never answers.
    Silent,
}

async fn scripted_clamd(script: Script) -> (String, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Seen::default());
    let record = seen.clone();
    tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut command = [0_u8; 10];
        conn.read_exact(&mut command).await.unwrap();
        assert_eq!(&command, b"zINSTREAM\0");
        match script {
            Script::Silent => {
                read_frames(&mut conn, &record, usize::MAX).await;
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            Script::Answer(reply) => {
                read_frames(&mut conn, &record, usize::MAX).await;
                conn.write_all(reply.as_bytes()).await.unwrap();
                conn.write_all(b"\0").await.unwrap();
            }
            Script::LimitAt(limit) => {
                read_frames(&mut conn, &record, limit).await;
                let _ = conn
                    .write_all(b"INSTREAM size limit exceeded. ERROR\0")
                    .await;
            }
        }
    });
    (addr, seen)
}

/// Reads frames until the end mark, the end of the connection, or until more than `limit`
/// content bytes arrived.
async fn read_frames(conn: &mut TcpStream, seen: &Seen, limit: usize) {
    let mut frame = vec![0_u8; FRAME_BYTES];
    loop {
        let Ok(len) = conn.read_u32().await else {
            return;
        };
        let len = len as usize;
        if len == 0 {
            return;
        }
        seen.largest_frame.fetch_max(len, Ordering::SeqCst);
        frame.resize(len, 0);
        if conn.read_exact(&mut frame).await.is_err() {
            return;
        }
        if seen.total.fetch_add(len, Ordering::SeqCst) + len > limit {
            return;
        }
    }
}

#[tokio::test]
async fn content_is_streamed_in_bounded_frames() {
    let (addr, seen) = scripted_clamd(Script::Answer("stream: OK")).await;
    let content = stream(vec![
        Bytes::from(vec![1_u8; 3 * MIB]),
        Bytes::from_static(b"tail"),
    ]);
    let verdict = scanner(&addr, Duration::from_secs(10), u64::MAX)
        .scan(content)
        .await
        .unwrap();
    assert_eq!(verdict, ScanVerdict::Clean);
    assert_eq!(seen.total.load(Ordering::SeqCst), 3 * MIB + 4);
    assert_eq!(seen.largest_frame.load(Ordering::SeqCst), FRAME_BYTES);
}

#[tokio::test]
async fn a_found_reply_is_infected_with_its_signature() {
    let (addr, _) = scripted_clamd(Script::Answer("stream: Win.Test.EICAR_HDB-1 FOUND")).await;
    let verdict = scanner(&addr, Duration::from_secs(10), u64::MAX)
        .scan(stream(vec![Bytes::from_static(EICAR)]))
        .await
        .unwrap();
    assert_eq!(
        verdict,
        ScanVerdict::Infected("Win.Test.EICAR_HDB-1".into())
    );
}

#[tokio::test]
async fn an_error_reply_is_unavailable() {
    let (addr, _) = scripted_clamd(Script::Answer("Can't allocate memory ERROR")).await;
    let err = scanner(&addr, Duration::from_secs(10), u64::MAX)
        .scan(stream(vec![Bytes::from_static(b"x")]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn a_silent_clamd_times_out_as_unavailable() {
    let (addr, _) = scripted_clamd(Script::Silent).await;
    let started = std::time::Instant::now();
    let err = scanner(&addr, Duration::from_millis(300), u64::MAX)
        .scan(stream(vec![Bytes::from_static(b"x")]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(err.detail().contains("timed out"), "{}", err.detail());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn an_unreachable_clamd_is_unavailable() {
    // Bind and drop: nothing listens on the port afterwards.
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let err = scanner(&addr, Duration::from_secs(5), u64::MAX)
        .scan(stream(vec![Bytes::from_static(b"x")]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn content_over_the_configured_limit_is_never_sent_whole() {
    let (addr, seen) = scripted_clamd(Script::Silent).await;
    let err = scanner(&addr, Duration::from_secs(10), 2 * MIB as u64)
        .scan(zeros(3, MIB))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert!(seen.total.load(Ordering::SeqCst) <= 2 * MIB);
}

#[tokio::test]
async fn clamds_own_stream_limit_is_payload_too_large() {
    let (addr, _) = scripted_clamd(Script::LimitAt(MIB)).await;
    let err = scanner(&addr, Duration::from_secs(10), u64::MAX)
        .scan(zeros(64, MIB))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
}

#[tokio::test]
async fn a_failing_content_stream_fails_the_scan() {
    let (addr, _) = scripted_clamd(Script::Silent).await;
    let content: ByteStream = Box::pin(futures::stream::iter([
        Ok(Bytes::from_static(b"x")),
        Err(BlobError::Transport("reset".into())),
    ]));
    let err = scanner(&addr, Duration::from_secs(10), u64::MAX)
        .scan(content)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

// --- a real clamd ---

fn real_clamd() -> Option<ClamdScanner> {
    let Ok(addr) = std::env::var("RUSTDRIVE_TEST_CLAMD_ADDR") else {
        eprintln!("skipping: RUSTDRIVE_TEST_CLAMD_ADDR not set");
        return None;
    };
    Some(scanner(&addr, Duration::from_secs(60), u64::MAX))
}

#[tokio::test]
async fn real_clamd_flags_eicar() {
    let Some(clamd) = real_clamd() else { return };
    let verdict = clamd
        .scan(stream(vec![Bytes::from_static(EICAR)]))
        .await
        .unwrap();
    let ScanVerdict::Infected(signature) = verdict else {
        panic!("EICAR passed as clean");
    };
    assert_ne!(signature, "");
}

#[tokio::test]
async fn real_clamd_flags_eicar_split_over_frames() {
    let Some(clamd) = real_clamd() else { return };
    let parts = EICAR
        .chunks(5)
        .map(Bytes::copy_from_slice)
        .collect::<Vec<_>>();
    let verdict = clamd.scan(stream(parts)).await.unwrap();
    assert!(matches!(verdict, ScanVerdict::Infected(_)), "{verdict:?}");
}

#[tokio::test]
async fn real_clamd_passes_a_clean_multi_mib_stream() {
    let Some(clamd) = real_clamd() else { return };
    let verdict = clamd.scan(zeros(24, MIB / 4 + 7)).await.unwrap();
    assert_eq!(verdict, ScanVerdict::Clean);
}

#[tokio::test]
async fn real_clamd_refuses_a_stream_over_its_limit() {
    let Some(clamd) = real_clamd() else { return };
    let Ok(max) = std::env::var("RUSTDRIVE_TEST_CLAMD_STREAM_MAX_BYTES") else {
        eprintln!("skipping: RUSTDRIVE_TEST_CLAMD_STREAM_MAX_BYTES not set");
        return;
    };
    let max: usize = max.parse().unwrap();
    let err = clamd.scan(zeros(max / MIB + 2, MIB)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
}
