//! `GetObject` and `HeadObject` (task 2.3).

use axum::http::StatusCode;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::usecases::download::testing::{SeededFile, seed_file};
use rustdrive_application::usecases::metadata::{Change, WriteMetadata, write_metadata};
use rustdrive_domain::{MetadataWriter, NodeKind, Protocol};
use serde_json::json;

use super::Harness;

const MIB: usize = 1024 * 1024;

/// 2.5 MiB of position-dependent bytes in 1 MiB segments.
fn content() -> Vec<u8> {
    (0..5 * MIB / 2)
        .map(|i| u8::try_from((i * 7 + i / 251) % 256).unwrap())
        .collect()
}

async fn big_file(h: &Harness) -> (SeededFile, Vec<u8>) {
    let data = content();
    let segment = u32::try_from(MIB).unwrap();
    let seeded = seed_file(&h.world, &h.root, "big.bin", &[b"old", &data], segment).await;
    (seeded, data)
}

fn quoted_etag(seeded: &SeededFile) -> String {
    let version = seeded.current();
    let tag = rustdrive_s3::read::etag(version.id, version.blob);
    format!("\"{}\"", tag.value())
}

#[tokio::test]
async fn get_returns_the_current_versions_plaintext_and_head_its_headers() {
    let h = Harness::new().await;
    let (seeded, data) = big_file(&h).await;
    let reply = h.get(&h.alice, "/personal/big.bin", &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body == data, "the whole current version");
    let etag = quoted_etag(&seeded);
    assert_eq!(reply.header("etag"), Some(etag.as_str()));
    assert_eq!(reply.header("accept-ranges"), Some("bytes"));
    assert!(reply.header("last-modified").is_some());

    let head = h
        .send(h.alice.request("HEAD", "/personal/big.bin", &[], &[]))
        .await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.body.len(), 0);
    assert_eq!(
        head.header("content-length"),
        Some(data.len().to_string().as_str())
    );
    assert_eq!(head.header("etag"), Some(etag.as_str()));
    assert_eq!(
        head.header("content-type"),
        Some(seeded.current().mime_type.as_str())
    );
}

#[tokio::test]
async fn ranges_across_segment_boundaries_return_exactly_those_bytes() {
    let h = Harness::new().await;
    let (_, data) = big_file(&h).await;
    let cases = [
        ("bytes=1048570-2097160", MIB - 6..2 * MIB + 9),
        ("bytes=1048576-2097151", MIB..2 * MIB),
        ("bytes=2097000-", 2_097_000..data.len()),
        ("bytes=-10", data.len() - 10..data.len()),
    ];
    for (range, expected) in cases {
        let reply = h
            .send(
                h.alice
                    .request("GET", "/personal/big.bin", &[], &[("range", range)]),
            )
            .await;
        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert!(reply.body == data[expected.clone()], "{range}");
        let content_range = format!(
            "bytes {}-{}/{}",
            expected.start,
            expected.end - 1,
            data.len()
        );
        assert_eq!(reply.header("content-range"), Some(content_range.as_str()));
    }
    let past = h
        .send(h.alice.request(
            "GET",
            "/personal/big.bin",
            &[],
            &[("range", "bytes=9999999-")],
        ))
        .await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(past.one("Code").as_deref(), Some("InvalidRange"));
}

#[tokio::test]
async fn conditional_headers_answer_304_and_412() {
    let h = Harness::new().await;
    let (seeded, _) = big_file(&h).await;
    let etag = quoted_etag(&seeded);
    let future = "Wed, 01 Jan 2100 00:00:00 GMT";
    let past = "Mon, 01 Jan 2001 00:00:00 GMT";
    let cases = [
        ("if-none-match", etag.as_str(), StatusCode::NOT_MODIFIED),
        ("if-none-match", "\"other\"", StatusCode::OK),
        ("if-match", "\"other\"", StatusCode::PRECONDITION_FAILED),
        ("if-match", etag.as_str(), StatusCode::OK),
        ("if-modified-since", future, StatusCode::NOT_MODIFIED),
        ("if-modified-since", past, StatusCode::OK),
        ("if-unmodified-since", past, StatusCode::PRECONDITION_FAILED),
        ("if-unmodified-since", future, StatusCode::OK),
    ];
    for (name, value, status) in cases {
        for method in ["GET", "HEAD"] {
            let req = h
                .alice
                .request(method, "/personal/big.bin", &[], &[(name, value)]);
            let reply = h.send(req).await;
            assert_eq!(reply.status, status, "{method} {name}: {value}");
            // s3-tests `test_get_object_ifnonematch_good`: a 304 without its ETag left caches
            // nothing to refresh.
            if status == StatusCode::NOT_MODIFIED {
                assert_eq!(reply.header("etag"), Some(etag.as_str()), "{method} {name}");
                assert!(reply.header("last-modified").is_some(), "{method} {name}");
            }
        }
    }
}

#[tokio::test]
async fn missing_keys_and_folders_are_no_such_key() {
    let h = Harness::new().await;
    h.add(&h.root, "docs", NodeKind::Folder).await;
    for path in [
        "/personal/nothing.txt",
        "/personal/docs",
        "/personal/docs/x/y",
    ] {
        let reply = h.get(&h.alice, path, &[]).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(reply.one("Code").as_deref(), Some("NoSuchKey"), "{path}");
    }
    assert_eq!(h.denials().await.len(), 0);
}

#[tokio::test]
async fn a_read_without_permission_is_403_and_audited_whether_or_not_the_key_exists() {
    let h = Harness::new().await;
    let projects = h.add(&h.root, "Projects", NodeKind::Folder).await;
    seed_file(&h.world, &projects, "plan.md", &[b"plan"], 1024).await;
    seed_file(&h.world, &h.root, "diary.md", &[b"secret"], 1024).await;
    let scope = CredentialScope {
        read_only: true,
        root: Some(projects.id),
    };
    let scoped = h.key("alice", scope, 41);

    let inside = h.get(&scoped, "/personal/Projects/plan.md", &[]).await;
    assert_eq!(
        (inside.status, inside.body.as_slice()),
        (StatusCode::OK, &b"plan"[..])
    );
    let missing_inside = h.get(&scoped, "/personal/Projects/nope.md", &[]).await;
    assert_eq!(missing_inside.status, StatusCode::NOT_FOUND);
    assert_eq!(h.denials().await.len(), 0);

    // A key below an existing file must not answer differently from one below a missing name.
    let paths = [
        "/personal/diary.md",
        "/personal/nothing.md",
        "/personal/diary.md/x",
        "/personal/nothing.md/x",
    ];
    for path in paths {
        let reply = h.get(&scoped, path, &[]).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(reply.one("Code").as_deref(), Some("AccessDenied"), "{path}");
        assert!(!reply.text().contains("secret"));
    }
    for path in ["/personal/diary.md/x", "/personal/nothing.md/x"] {
        let head = h.send(scoped.request("HEAD", path, &[], &[])).await;
        assert_eq!(head.status, StatusCode::FORBIDDEN, "HEAD {path}");
    }
    let denials = h.denials().await;
    let operations: Vec<_> = denials
        .iter()
        .map(|d| d.payload["operation"].clone())
        .collect();
    let expected = [&["s3.get_object"; 4][..], &["s3.head_object"; 2][..]].concat();
    assert_eq!(operations, expected);
    assert!(denials.iter().all(|d| d.audited));
}

#[tokio::test]
async fn a_key_below_a_readable_file_is_no_such_key() {
    let h = Harness::new().await;
    seed_file(&h.world, &h.root, "diary.md", &[b"secret"], 1024).await;
    let reply = h.get(&h.alice, "/personal/diary.md/x", &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.one("Code").as_deref(), Some("NoSuchKey"));
    assert_eq!(h.denials().await.len(), 0);
}

#[tokio::test]
async fn head_with_a_range_reports_the_whole_object() {
    let h = Harness::new().await;
    let (_, data) = big_file(&h).await;
    let ranged = |range| {
        h.alice
            .request("HEAD", "/personal/big.bin", &[], &[("range", range)])
    };
    let head = h.send(ranged("bytes=0-9")).await;
    assert_eq!(head.status, StatusCode::OK);
    let size = data.len().to_string();
    assert_eq!(head.header("content-length"), Some(size.as_str()));
    assert_eq!(head.header("content-range"), None);
    let past = h.send(ranged("bytes=9999999-")).await;
    assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE);
}

#[tokio::test]
async fn user_metadata_comes_from_the_s3_meta_namespace() {
    let h = Harness::new().await;
    let seeded = seed_file(&h.world, &h.root, "m.txt", &[b"m"], 1024).await;
    let cmd = WriteMetadata {
        node: seeded.node.id,
        namespace: "s3.meta".into(),
        writer: MetadataWriter::Protocol(Protocol::S3),
        change: Change::Replace(json!({"project": "apollo"})),
    };
    write_metadata(&h.world.services, &h.alice_ctx(), cmd, |_| Ok(()))
        .await
        .unwrap();
    let reply = h.get(&h.alice, "/personal/m.txt", &[]).await;
    assert_eq!(reply.header("x-amz-meta-project"), Some("apollo"));
    let head = h
        .send(h.alice.request("HEAD", "/personal/m.txt", &[], &[]))
        .await;
    assert_eq!(head.header("x-amz-meta-project"), Some("apollo"));
}

/// Phase 7 (S12): a `GetObject` counts its plaintext in
/// `rustdrive_download_bytes_total{interface="s3"}`.
#[tokio::test]
async fn get_counts_its_plaintext_in_the_s3_download_series() {
    let h = Harness::new().await;
    let (_, data) = big_file(&h).await;
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the body streams into this recorder.
    let _guard = metrics::set_default_local_recorder(&recorder);
    let reply = h.get(&h.alice, "/personal/big.bin", &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let line = format!(
        r#"rustdrive_download_bytes_total{{interface="s3"}} {}"#,
        data.len()
    );
    let text = handle.render();
    assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
}
