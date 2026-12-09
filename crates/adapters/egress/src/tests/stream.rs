//! `send_stream` (phase 6, C9): the phase-5 rules on the streaming path, the per-call limits,
//! and a 300 MiB body sent in constant memory. Refusal tests are named `ssrf_arweave_*`, so
//! `ssrf.yml` runs them with the rest of the suite.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, stream};
use rustdrive_application::ports::blob_store::{BlobError, ByteStream};
use rustdrive_application::ports::{
    EgressClient, EgressError, EgressLimits, EgressMethod, EgressStreamRequest,
};
use rustdrive_domain::{BlockClass, EgressAllowlist, HostPattern};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::server::{self, Reply};
use super::{Scripted, reaching_loopback, settings, strict};
use crate::client::{EgressGuard, EgressSettings};

const MIB: u64 = 1024 * 1024;
const PRIVATE: EgressError = EgressError::Blocked(BlockClass::PrivateAddress);

fn limits(timeout: Duration, max_response_bytes: u64) -> EgressLimits {
    EgressLimits {
        timeout,
        max_response_bytes,
    }
}

fn body(parts: Vec<&'static [u8]>) -> (ByteStream, u64) {
    let len = parts.iter().map(|p| p.len() as u64).sum();
    let parts: Vec<Result<Bytes, BlobError>> = parts
        .into_iter()
        .map(|p| Ok(Bytes::from_static(p)))
        .collect();
    (stream::iter(parts).boxed(), len)
}

fn post(url: &str, parts: Vec<&'static [u8]>) -> EgressStreamRequest {
    let (body, len) = body(parts);
    EgressStreamRequest {
        allowlist: EgressAllowlist::any(),
        method: EgressMethod::Post,
        url: url.to_owned(),
        headers: vec![("content-type".into(), "application/octet-stream".into())],
        body,
        content_length: Some(len),
        limits: limits(Duration::from_secs(10), MIB),
    }
}

fn url(seen: &server::Seen, path: &str) -> String {
    format!("https://egress.test:{}{path}", seen.addr.port())
}

fn guard() -> EgressGuard {
    reaching_loopback(Scripted::new(vec![vec!["127.0.0.1"]]), settings())
}

#[tokio::test]
async fn a_streamed_body_reaches_the_pinned_address_with_its_length() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let request = post(&url(&target, "/tx"), vec![b"data-", b"item-", b"bytes"]);
    let response = guard().send_stream(request).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(target.sni(), [Some("egress.test".to_owned())]);
    let sent = target.requests()[0].to_ascii_lowercase();
    assert!(sent.starts_with("post /tx http/1.1\r\n"), "{sent}");
    assert!(sent.contains("content-length: 15\r\n"), "{sent}");
    assert!(sent.contains("content-type: application/octet-stream"));
    assert!(sent.ends_with("data-item-bytes"), "{sent}");
}

#[tokio::test]
async fn a_body_that_differs_from_its_declared_length_fails() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let mut request = post(&url(&target, "/tx"), vec![b"short"]);
    request.content_length = Some(10);
    let err = guard().send_stream(request).await.unwrap_err();
    assert_eq!(err, EgressError::Network);
}

/// A gateway name that resolves to loopback is refused before connecting, and one that
/// rebinds to loopback after a public answer never reaches the loopback server.
#[tokio::test]
async fn ssrf_arweave_gateway_rebinding_to_loopback_is_refused() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let loopback = strict(Scripted::new(vec![vec!["127.0.0.1"]]));
    let request = post(&url(&target, "/tx"), vec![b"x"]);
    assert_eq!(loopback.send_stream(request).await.unwrap_err(), PRIVATE);

    let resolver = Scripted::new(vec![vec!["203.0.113.1"], vec!["127.0.0.1"]]);
    let rebinding = reaching_loopback(resolver.clone(), settings());
    let mut request = post(&url(&target, "/tx"), vec![b"x"]);
    request.limits = limits(Duration::from_secs(1), MIB);
    let err = rebinding.send_stream(request).await.unwrap_err();
    assert!(
        matches!(err, EgressError::Network | EgressError::Timeout),
        "{err:?}"
    );
    assert_eq!(resolver.calls(), 1, "resolved exactly once");
    assert_eq!(target.connections(), 0);
}

#[tokio::test]
async fn ssrf_arweave_redirects_are_not_followed_on_the_streaming_path() {
    let next = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let reply = Reply::Status(302, vec![("location", url(&next, "/next"))]);
    let first = server::tls("egress.test", reply).await;
    let response = guard()
        .send_stream(post(&url(&first, "/tx"), vec![b"x"]))
        .await
        .unwrap();
    assert_eq!(response.status, 302);
    assert_eq!(first.requests().len(), 1);
    assert_eq!(next.connections(), 0);
}

/// The answer cap is the call's, not `egress.max_response_bytes`: smaller and larger caps both
/// hold, declared or not.
#[tokio::test]
async fn ssrf_arweave_streaming_answers_are_capped_per_call() {
    for declared in [true, false] {
        let big = server::tls(
            "egress.test",
            Reply::Body {
                len: 2048,
                declared,
            },
        )
        .await;
        let mut request = post(&url(&big, "/"), vec![b"x"]);
        request.limits = limits(Duration::from_secs(10), 1024);
        let err = guard().send_stream(request).await.unwrap_err();
        assert_eq!(err, EgressError::TooLarge, "declared: {declared}");

        let len = usize::try_from(2 * MIB).unwrap();
        let over_default = server::tls("egress.test", Reply::Body { len, declared }).await;
        let mut request = post(&url(&over_default, "/"), vec![b"x"]);
        request.limits = limits(Duration::from_secs(10), 4 * MIB);
        let response = guard().send_stream(request).await.unwrap();
        assert_eq!(response.body.len(), len, "declared: {declared}");
    }
}

#[tokio::test]
async fn ssrf_arweave_streaming_requests_check_the_allowlist_and_scheme_before_dns() {
    let resolver = Scripted::new(vec![vec!["203.0.113.7"]]);
    let guard = strict(resolver.clone());
    let only = EgressAllowlist::only(vec![HostPattern::parse("arweave.net").unwrap()]).unwrap();
    let mut request = post("https://bundler.example.org/tx", vec![b"x"]);
    request.allowlist = only;
    let refused = guard.send_stream(request).await.unwrap_err();
    assert_eq!(refused, EgressError::Blocked(BlockClass::NotAllowlisted));
    let http = guard
        .send_stream(post("http://arweave.net/tx", vec![b"x"]))
        .await;
    assert_eq!(http.unwrap_err(), EgressError::Blocked(BlockClass::Scheme));
    assert_eq!(resolver.calls(), 0);
}

#[tokio::test]
async fn ssrf_arweave_a_stalled_upload_times_out_at_its_own_limit() {
    let stalled = server::tls("egress.test", Reply::Stall).await;
    let mut request = post(&url(&stalled, "/tx"), vec![b"x"]);
    request.limits = limits(Duration::from_millis(300), MIB);
    let started = std::time::Instant::now();
    let err = guard().send_stream(request).await.unwrap_err();
    assert_eq!(err, EgressError::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A plain-HTTP listener that reads the declared body, counting bytes as they arrive, and
/// answers 200.
async fn draining_server() -> (u16, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(AtomicU64::new(0));
    let counter = received.clone();
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tcp.read_exact(&mut byte).await.unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let len: u64 = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap();
        let mut buf = vec![0u8; 256 * 1024];
        let mut left = len;
        while left > 0 {
            let n = tcp.read(&mut buf).await.unwrap();
            assert!(n > 0, "the body ended early");
            left -= n as u64;
            counter.fetch_add(n as u64, Ordering::SeqCst);
        }
        let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
        tcp.write_all(answer).await.unwrap();
    });
    (port, received)
}

/// 300 MiB go out while at most a few MiB are ever produced ahead of what the server has
/// read: the body is pulled as the socket drains, never buffered whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_300_mib_body_streams_in_constant_memory() {
    const CHUNK: u64 = 64 * 1024;
    const TOTAL: u64 = 300 * MIB;
    let (port, received) = draining_server().await;
    let produced = Arc::new(AtomicU64::new(0));
    let ahead = Arc::new(AtomicU64::new(0));
    let piece = Bytes::from(vec![0u8; usize::try_from(CHUNK).unwrap()]);
    let (produced_in, ahead_in, received_in) = (produced.clone(), ahead.clone(), received.clone());
    let body: ByteStream = stream::iter(0..TOTAL / CHUNK)
        .map(move |_| {
            let total = produced_in.fetch_add(CHUNK, Ordering::SeqCst) + CHUNK;
            let lag = total.saturating_sub(received_in.load(Ordering::SeqCst));
            ahead_in.fetch_max(lag, Ordering::SeqCst);
            Ok::<_, BlobError>(piece.clone())
        })
        .boxed();
    let relaxed = EgressSettings {
        allow_http: true,
        ..EgressSettings::default()
    };
    let guard = reaching_loopback(Scripted::new(vec![vec!["127.0.0.1"]]), relaxed);
    let request = EgressStreamRequest {
        allowlist: EgressAllowlist::any(),
        method: EgressMethod::Post,
        url: format!("http://egress.test:{port}/tx"),
        headers: Vec::new(),
        body,
        content_length: Some(TOTAL),
        limits: limits(Duration::from_secs(300), MIB),
    };
    let response = guard.send_stream(request).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(received.load(Ordering::SeqCst), TOTAL);
    assert_eq!(produced.load(Ordering::SeqCst), TOTAL);
    let ahead = ahead.load(Ordering::SeqCst);
    assert!(
        ahead < 16 * MIB,
        "{} MiB produced ahead of the reader",
        ahead / MIB
    );
}
