//! The pinned connection: SNI and certificate checks on the host name, the request as sent,
//! no redirects, the response cap, the timeout and proxy variables.

use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::ports::{EgressClient, EgressError, EgressMethod};

use super::server::{self, Reply};
use super::{Scripted, get, reaching_loopback, settings};
use crate::client::{EgressGuard, EgressSettings};

const MIB: usize = 1024 * 1024;

fn url(seen: &server::Seen, path: &str) -> String {
    format!("https://egress.test:{}{path}", seen.addr.port())
}

fn guard() -> EgressGuard {
    reaching_loopback(Scripted::new(vec![vec!["127.0.0.1"]]), settings())
}

#[tokio::test]
async fn a_request_reaches_the_pinned_address_with_the_host_as_sni() {
    let extra = vec![("x-answer", "42".to_owned())];
    let target = server::tls("egress.test", Reply::Status(201, extra)).await;
    let mut request = get(&url(&target, "/hook?a=1"));
    request.method = EgressMethod::Post;
    request.headers = vec![
        ("webhook-id".into(), "msg_1".into()),
        ("Host".into(), "internal.local".into()),
    ];
    request.body = Bytes::from_static(b"{\"type\":\"file.created\"}");
    let response = guard().send(request).await.unwrap();
    assert_eq!(response.status, 201);
    assert!(response.headers.contains(&("x-answer".into(), "42".into())));
    assert_eq!(target.sni(), [Some("egress.test".to_owned())]);
    let sent = target.requests();
    let sent = sent[0].to_ascii_lowercase();
    assert!(sent.starts_with("post /hook?a=1 http/1.1\r\n"), "{sent}");
    assert!(sent.contains("webhook-id: msg_1"), "{sent}");
    assert!(sent.contains(&format!("host: egress.test:{}", target.addr.port())));
    assert!(!sent.contains("internal.local"), "a caller cannot set Host");
    assert!(sent.ends_with("{\"type\":\"file.created\"}"), "{sent}");
}

#[tokio::test]
async fn ssrf_a_certificate_for_another_host_is_refused() {
    let target = server::tls("other.test", Reply::Status(200, Vec::new())).await;
    let err = guard().send(get(&url(&target, "/"))).await.unwrap_err();
    assert_eq!(err, EgressError::Network);
    assert_eq!(
        target.requests().len(),
        0,
        "no request over a bad handshake"
    );
}

#[tokio::test]
async fn ssrf_a_certificate_from_an_untrusted_ca_is_refused() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let platform_roots = EgressSettings::default();
    let guard = reaching_loopback(Scripted::new(vec![vec!["127.0.0.1"]]), platform_roots);
    let err = guard.send(get(&url(&target, "/"))).await.unwrap_err();
    assert_eq!(err, EgressError::Network);
    assert_eq!(target.requests().len(), 0);
}

/// A 3xx is returned as it is (a failed attempt for webhooks); its `Location` is never
/// requested, whatever it points to.
#[tokio::test]
async fn ssrf_redirects_are_not_followed() {
    let next = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let plain = server::listener().await;
    for location in [
        url(&next, "/next"),
        format!("http://127.0.0.1:{}/", plain.addr.port()),
        "https://169.254.169.254/latest/meta-data/".to_owned(),
    ] {
        let reply = Reply::Status(302, vec![("location", location.clone())]);
        let first = server::tls("egress.test", reply).await;
        let response = guard().send(get(&url(&first, "/"))).await.unwrap();
        assert_eq!(response.status, 302, "{location}");
        assert_eq!(first.requests().len(), 1);
    }
    assert_eq!((next.connections(), plain.connections()), (0, 0));
}

#[tokio::test]
async fn ssrf_answers_over_one_mebibyte_are_too_large() {
    for declared in [true, false] {
        let big = server::tls(
            "egress.test",
            Reply::Body {
                len: MIB + 1,
                declared,
            },
        )
        .await;
        let err = guard().send(get(&url(&big, "/"))).await.unwrap_err();
        assert_eq!(err, EgressError::TooLarge, "declared: {declared}");
        let fits = server::tls("egress.test", Reply::Body { len: MIB, declared }).await;
        let response = guard().send(get(&url(&fits, "/"))).await.unwrap();
        assert_eq!(response.body.len(), MIB, "declared: {declared}");
    }
}

/// A HEAD answer declares the resource's length but carries no body, so a large declared
/// length is not refused.
#[tokio::test]
async fn a_head_answer_declaring_a_large_length_is_not_too_large() {
    let big = Reply::Body {
        len: MIB + 1,
        declared: true,
    };
    let target = server::tls("egress.test", big).await;
    let mut request = get(&url(&target, "/"));
    request.method = EgressMethod::Head;
    let response = guard().send(request).await.unwrap();
    assert_eq!(response.status, 200);
    assert!(response.body.is_empty());
}

#[tokio::test]
async fn ssrf_a_stalled_target_times_out() {
    let stalled = server::tls("egress.test", Reply::Stall).await;
    let short = EgressSettings {
        timeout: Duration::from_millis(300),
        ..settings()
    };
    let guard = reaching_loopback(Scripted::new(vec![vec!["127.0.0.1"]]), short);
    let started = std::time::Instant::now();
    let err = guard.send(get(&url(&stalled, "/"))).await.unwrap_err();
    assert_eq!(err, EgressError::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        stalled.requests().len(),
        1,
        "the request was sent, the answer never came"
    );
}

/// The default budget is 10 s for the whole exchange (paused clock). Under the paused clock the
/// budget may run out during the handshake rather than while waiting for the answer; either
/// way the request fails at 10 s.
#[tokio::test(start_paused = true)]
async fn ssrf_the_default_timeout_is_ten_seconds() {
    let stalled = server::tls("egress.test", Reply::Stall).await;
    let started = tokio::time::Instant::now();
    let err = guard().send(get(&url(&stalled, "/"))).await.unwrap_err();
    assert_eq!(err, EgressError::Timeout);
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(10), "{waited:?}");
    assert!(waited < Duration::from_secs(11), "{waited:?}");
}

const CHILD: &str = "tests::transport::child_sends_with_proxy_variables_set";

/// Proxy variables in the environment are ignored: the request goes straight to the target and
/// the "proxy" sees no connection. The environment of a running test cannot be changed safely,
/// so a child process runs [`child_sends_with_proxy_variables_set`] with the variables set.
#[tokio::test]
async fn ssrf_proxy_variables_are_ignored() {
    let proxy = server::listener().await;
    let proxy_url = format!("http://127.0.0.1:{}", proxy.addr.port());
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args([CHILD, "--exact", "--ignored", "--test-threads=1"]);
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        child.env(var, &proxy_url);
    }
    child.env_remove("NO_PROXY").env_remove("no_proxy");
    let output = tokio::task::spawn_blocking(move || child.output().unwrap())
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("1 passed"), "the child test ran: {stdout}");
    assert_eq!(proxy.connections(), 0);
}

#[tokio::test]
#[ignore = "run by ssrf_proxy_variables_are_ignored in a child process"]
async fn child_sends_with_proxy_variables_set() {
    assert!(
        std::env::var_os("HTTPS_PROXY").is_some(),
        "run by the parent test"
    );
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let response = guard().send(get(&url(&target, "/"))).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(target.requests().len(), 1);
}
