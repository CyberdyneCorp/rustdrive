//! The Pinning Service API client (task 2.1, decision C9b): requests as the API defines them
//! against a scripted service behind `FakeEgress`, failures mapped onto `AppError`, and the
//! `ssrf_remote_pinning_*` rows: through the real egress guard, a private or metadata
//! endpoint is refused before any connection.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::{FakeEgress, FakeIpfs, response};
use rustdrive_application::ports::egress_client::{EgressError, EgressMethod, EgressResponse};
use rustdrive_application::ports::{RemotePinningPort, RemoteService};
use rustdrive_domain::{BlockClass, EgressAllowlist, HostPattern, RemotePinState};
use rustdrive_egress::{EgressGuard, EgressSettings, Resolver};
use rustdrive_ipfs_kubo::RemotePinningClient;

const ENDPOINT: &str = "https://pins.example.com/psa/";

fn service<'a>(endpoint: &'a str, allowlist: &'a EgressAllowlist) -> RemoteService<'a> {
    RemoteService {
        endpoint,
        token: "secret-token",
        allowlist,
    }
}

fn json(status: u16, body: &str) -> EgressResponse {
    EgressResponse {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
        body: Bytes::from(body.to_owned()),
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn a_pin_is_requested_polled_and_removed_as_the_api_defines() {
    let egress = Arc::new(FakeEgress::default());
    let client = RemotePinningClient::new(egress.clone());
    let any = EgressAllowlist::any();
    let service = service(ENDPOINT, &any);
    let cid = FakeIpfs::cid_of(b"ciphertext");

    egress.respond(Ok(json(
        202,
        r#"{"requestid":"req-1","status":"queued","created":"2026-12-06T00:00:00Z",
            "pin":{"cid":"x"},"delegates":[]}"#,
    )));
    let pin = client.add_pin(&service, &cid, "pin-id").await.unwrap();
    assert_eq!(pin.request_id, "req-1");
    assert_eq!(pin.status, RemotePinState::Queued);

    egress.respond(Ok(json(200, r#"{"requestid":"req-1","status":"pinned"}"#)));
    let status = client.pin_status(&service, "req-1").await.unwrap();
    assert_eq!(status.status, RemotePinState::Pinned);

    egress.respond_status(202);
    client.remove_pin(&service, "req-1").await.unwrap();
    // A pin the service no longer knows is gone already.
    egress.respond_status(404);
    client.remove_pin(&service, "req/2").await.unwrap();

    let sent = egress.requests();
    let calls: Vec<_> = sent.iter().map(|r| (r.method, r.url.as_str())).collect();
    assert_eq!(
        calls,
        [
            (EgressMethod::Post, "https://pins.example.com/psa/pins"),
            (EgressMethod::Get, "https://pins.example.com/psa/pins/req-1"),
            (
                EgressMethod::Delete,
                "https://pins.example.com/psa/pins/req-1"
            ),
            (
                EgressMethod::Delete,
                "https://pins.example.com/psa/pins/req%2F2"
            ),
        ]
    );
    for request in &sent {
        assert_eq!(
            header(&request.headers, "authorization"),
            Some("Bearer secret-token")
        );
    }
    let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"cid": cid.as_str(), "name": "pin-id"})
    );
    assert_eq!(
        header(&sent[0].headers, "content-type"),
        Some("application/json")
    );
    assert!(sent[1].body.is_empty());
}

#[tokio::test]
async fn failures_map_onto_app_errors() {
    let egress = Arc::new(FakeEgress::default());
    let client = RemotePinningClient::new(egress.clone());
    let any = EgressAllowlist::any();
    let service = service(ENDPOINT, &any);
    let cid = FakeIpfs::cid_of(b"c");

    // A refused token or a rejected request is not retried; the status is kept for the admin.
    for status in [400, 401, 403] {
        egress.respond(Ok(response(status)));
        let err = client.add_pin(&service, &cid, "p").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{status}");
        assert!(format!("{err:?}").contains(&status.to_string()), "{err:?}");
    }
    egress.respond(Ok(response(404)));
    let err = client.pin_status(&service, "r").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    // Rate limiting and a failing or unreachable service are retried.
    egress.respond(Ok(response(429)));
    let err = client.add_pin(&service, &cid, "p").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    egress.respond(Err(EgressError::Timeout));
    let err = client.pin_status(&service, "r").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    egress.respond(Ok(response(500)));
    let err = client.remove_pin(&service, "r").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    // An answer that is not a PinStatus.
    egress.respond(Ok(json(200, r#"{"requestid":"r","status":"done"}"#)));
    let err = client.pin_status(&service, "r").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
    egress.respond(Ok(json(200, "<html>")));
    let err = client.pin_status(&service, "r").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
}

#[tokio::test]
async fn the_tenant_allowlist_applies_before_any_request() {
    let egress = Arc::new(FakeEgress::default());
    let client = RemotePinningClient::new(egress.clone());
    let only = EgressAllowlist::only(vec![HostPattern::parse("other.example").unwrap()]).unwrap();
    let err = client
        .add_pin(&service(ENDPOINT, &only), &FakeIpfs::cid_of(b"c"), "p")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
    assert_eq!(egress.requests(), Vec::new());
}

/// Resolves every name to one address and counts the lookups.
#[derive(Debug)]
struct FixedResolver {
    ip: IpAddr,
    lookups: AtomicUsize,
}

#[async_trait]
impl Resolver for FixedResolver {
    async fn resolve(&self, _host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(vec![self.ip])
    }
}

/// The production guard: both development overrides off.
fn guard() -> RemotePinningClient {
    let guard = EgressGuard::new(EgressSettings::default()).unwrap();
    RemotePinningClient::new(Arc::new(guard))
}

async fn refused(client: &RemotePinningClient, endpoint: &str) -> rustdrive_application::AppError {
    let any = EgressAllowlist::any();
    client
        .add_pin(&service(endpoint, &any), &FakeIpfs::cid_of(b"c"), "p")
        .await
        .unwrap_err()
}

#[tokio::test]
async fn ssrf_remote_pinning_endpoint_private_http_is_refused() {
    let err = refused(&guard(), "http://10.0.0.5").await;
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
    assert!(
        err.detail().contains(BlockClass::Scheme.as_str()),
        "{err:?}"
    );
}

#[tokio::test]
async fn ssrf_remote_pinning_endpoint_private_https_is_refused() {
    let err = refused(&guard(), "https://10.0.0.5").await;
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
    assert!(
        err.detail().contains(BlockClass::PrivateAddress.as_str()),
        "{err:?}"
    );
}

#[tokio::test]
async fn ssrf_remote_pinning_endpoint_metadata_address_is_refused() {
    let err = refused(&guard(), "https://169.254.169.254").await;
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
    assert!(
        err.detail().contains(BlockClass::PrivateAddress.as_str()),
        "{err:?}"
    );
}

#[tokio::test]
async fn ssrf_remote_pinning_endpoint_resolving_to_loopback_never_connects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let server = tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let resolver = Arc::new(FixedResolver {
        ip: IpAddr::from([127, 0, 0, 1]),
        lookups: AtomicUsize::new(0),
    });
    let guard = EgressGuard::new(EgressSettings::default())
        .unwrap()
        .with_resolver(resolver.clone());
    let client = RemotePinningClient::new(Arc::new(guard));

    let err = refused(&client, &format!("https://pins.example.com:{port}")).await;
    assert_eq!(err.code(), ErrorCode::EgressBlocked);
    assert_eq!(resolver.lookups.load(Ordering::SeqCst), 1);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0, "no connection was made");
    server.abort();
}
