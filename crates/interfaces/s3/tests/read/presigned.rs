//! Presigned URLs (query-string `SigV4`): checked like a signed header on every request, so the
//! key's revocation and scope apply to a URL already handed out, and `X-Amz-Expires` is capped
//! at seven days.

use axum::http::StatusCode;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_domain::{KeyId, NodeKind};
use rustdrive_s3::service::PRESIGNED_URL_MAX_EXPIRES_SECS;
use time::{Duration, OffsetDateTime};

use super::Harness;

const HOUR: u64 = 60 * 60;
const NOTE: &str = "/personal/note.txt";

async fn harness_with_file() -> Harness {
    let h = Harness::new().await;
    seed_file(&h.world, &h.root, "note.txt", &[b"presigned"], 1024).await;
    h
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

#[tokio::test]
async fn a_presigned_get_reads_until_the_key_is_revoked() {
    let h = harness_with_file().await;
    let reply = h.send(h.alice.presigned("GET", NOTE, now(), HOUR)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.body, b"presigned");

    let url = h.alice.presigned("GET", NOTE, now(), HOUR);
    h.authenticator
        .revoke(&KeyId::parse(h.alice.key.as_str()).unwrap());
    let reply = h.send(url).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    assert_eq!(reply.one("Code").as_deref(), Some("InvalidAccessKeyId"));
}

#[tokio::test]
async fn a_presigned_url_keeps_its_keys_scope() {
    let h = harness_with_file().await;
    let docs = h.add(&h.root, "docs", NodeKind::Folder).await;
    let scope = CredentialScope {
        read_only: true,
        root: Some(docs.id),
    };
    seed_file(&h.world, &docs, "in.txt", &[b"inside"], 1024).await;
    let scoped = h.key("alice", scope, 9);
    let inside = scoped.presigned("GET", "/personal/docs/in.txt", now(), HOUR);
    let reply = h.send(inside).await;
    assert_eq!(
        (reply.status, reply.body.as_slice()),
        (StatusCode::OK, &b"inside"[..])
    );
    let reply = h.send(scoped.presigned("GET", NOTE, now(), HOUR)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    assert_eq!(reply.one("Code").as_deref(), Some("AccessDenied"));
    let put = scoped.presigned("PUT", "/personal/docs/new.txt", now(), HOUR);
    let reply = h.send(put).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
}

#[tokio::test]
async fn an_expired_overlong_or_tampered_presigned_url_is_refused() {
    let h = harness_with_file().await;
    let expired = h
        .alice
        .presigned("GET", NOTE, now() - Duration::hours(2), HOUR);
    let max = u64::from(PRESIGNED_URL_MAX_EXPIRES_SECS);
    let overlong = h.alice.presigned("GET", NOTE, now(), max + 1);
    let tampered = h
        .alice
        .with_secret("wrong")
        .presigned("GET", NOTE, now(), HOUR);
    for (case, url) in [
        ("expired", expired),
        ("overlong", overlong),
        ("tampered", tampered),
    ] {
        let reply = h.send(url).await;
        assert!(
            reply.status.is_client_error(),
            "{case}: {} {}",
            reply.status,
            reply.text()
        );
        assert_ne!(reply.body, b"presigned", "{case}");
    }
    let longest = h.alice.presigned("GET", NOTE, now(), max);
    assert_eq!(h.send(longest).await.status, StatusCode::OK);
}
