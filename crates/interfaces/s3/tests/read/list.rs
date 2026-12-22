//! `ListObjectsV2` (task 2.2).

use axum::http::StatusCode;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_application::usecases::thumbnails::testing::{make_thumbnail, seed_photo};
use rustdrive_application::usecases::tree::trash_node;
use rustdrive_domain::{Node, NodeKind};

use super::{Harness, Reply, Signed};

/// `a.txt`, `a/b`, `a/c/d`, `a-z`, `empty/` in Alice's drive; returns `a/`.
async fn sample(h: &Harness) -> Node {
    seed_file(&h.world, &h.root, "a.txt", &[b"x"], 1024).await;
    let a = h.add(&h.root, "a", NodeKind::Folder).await;
    seed_file(&h.world, &a, "b", &[b"bb"], 1024).await;
    let c = h.add(&a, "c", NodeKind::Folder).await;
    seed_file(&h.world, &c, "d", &[b"ddd"], 1024).await;
    seed_file(&h.world, &h.root, "a-z", &[b"z"], 1024).await;
    h.add(&h.root, "empty", NodeKind::Folder).await;
    a
}

async fn list(h: &Harness, key: &Signed, bucket: &str, params: &[(&str, &str)]) -> Reply {
    let mut query = vec![("list-type", "2")];
    query.extend_from_slice(params);
    let reply = h.get(key, &format!("/{bucket}"), &query).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply
}

/// The keys and the common prefixes of a listing.
fn keys(reply: &Reply) -> (Vec<String>, Vec<String>) {
    let prefixes = reply
        .text()
        .split("<CommonPrefixes>")
        .skip(1)
        .filter_map(|p| p.split_once("<Prefix>")?.1.split_once("</Prefix>"))
        .map(|(p, _)| p.to_owned())
        .collect();
    (reply.all("Key"), prefixes)
}

#[tokio::test]
async fn a_flat_listing_is_in_key_order_with_sizes_and_etags() {
    let h = Harness::new().await;
    sample(&h).await;
    let reply = list(&h, &h.alice, "personal", &[]).await;
    assert_eq!(keys(&reply).0, ["a-z", "a.txt", "a/b", "a/c/d"]);
    assert_eq!(reply.all("Size"), ["1", "1", "2", "3"]);
    assert_eq!(reply.one("KeyCount").as_deref(), Some("4"));
    assert_eq!(reply.one("IsTruncated").as_deref(), Some("false"));
    let etags = reply.all("ETag");
    assert_eq!(etags.len(), 4);
    assert!(
        etags.iter().all(|e| e.len() == 66 && e.starts_with('"')),
        "{etags:?}"
    );
}

#[tokio::test]
async fn a_delimiter_gives_direct_files_and_common_prefixes() {
    let h = Harness::new().await;
    sample(&h).await;
    let top = list(&h, &h.alice, "personal", &[("delimiter", "/")]).await;
    assert_eq!(
        keys(&top),
        (
            vec!["a-z".into(), "a.txt".into()],
            vec!["a/".into(), "empty/".into()]
        )
    );
    let below = list(
        &h,
        &h.alice,
        "personal",
        &[("delimiter", "/"), ("prefix", "a/")],
    )
    .await;
    assert_eq!(keys(&below), (vec!["a/b".into()], vec!["a/c/".into()]));
    let reply = h
        .get(
            &h.alice,
            "/personal",
            &[("list-type", "2"), ("delimiter", "-")],
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
}

#[tokio::test]
async fn continuation_tokens_walk_every_key_once() {
    let h = Harness::new().await;
    sample(&h).await;
    let mut seen = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..10 {
        let mut params = vec![("max-keys", "1")];
        if let Some(t) = token.as_deref() {
            params.push(("continuation-token", t));
        }
        let reply = list(&h, &h.alice, "personal", &params).await;
        seen.extend(keys(&reply).0);
        token = reply.one("NextContinuationToken");
        let truncated = reply.one("IsTruncated");
        assert_eq!(truncated.as_deref() == Some("true"), token.is_some());
        if token.is_none() {
            break;
        }
    }
    assert_eq!(seen, ["a-z", "a.txt", "a/b", "a/c/d"]);
    let after = list(&h, &h.alice, "personal", &[("start-after", "a.txt")]).await;
    assert_eq!(keys(&after).0, ["a/b", "a/c/d"]);
}

/// `ListObjects` version 1 (no `list-type`), which s3-tests and rclone send: it answered
/// `NotImplemented` before the exit gate.
#[tokio::test]
async fn version_one_listings_page_by_marker() {
    let h = Harness::new().await;
    sample(&h).await;
    let v1 = |params: Vec<(&'static str, String)>| {
        let h = &h;
        async move {
            let query: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let reply = h.get(&h.alice, "/personal", &query).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            reply
        }
    };
    let mut seen = Vec::new();
    let mut marker = String::new();
    for _ in 0..10 {
        let reply = v1(vec![("max-keys", "1".into()), ("marker", marker.clone())]).await;
        assert_eq!(reply.one("Marker").as_deref(), Some(marker.as_str()));
        seen.extend(keys(&reply).0);
        match reply.one("NextMarker") {
            Some(next) => {
                assert_eq!(reply.one("IsTruncated").as_deref(), Some("true"));
                marker = next;
            }
            None => break,
        }
    }
    assert_eq!(seen, ["a-z", "a.txt", "a/b", "a/c/d"]);
    let top = v1(vec![("delimiter", "/".into())]).await;
    assert_eq!(
        keys(&top),
        (
            vec!["a-z".into(), "a.txt".into()],
            vec!["a/".into(), "empty/".into()]
        )
    );
    let after_prefix = v1(vec![("delimiter", "/".into()), ("marker", "a/".into())]).await;
    assert_eq!(keys(&after_prefix), (vec![], vec!["empty/".into()]));
}

#[tokio::test]
async fn a_forged_or_foreign_continuation_token_is_refused() {
    let h = Harness::new().await;
    sample(&h).await;
    let first = list(&h, &h.alice, "personal", &[("max-keys", "1")]).await;
    let token = first.one("NextContinuationToken").unwrap();
    let other_prefix = h
        .get(
            &h.alice,
            "/personal",
            &[
                ("list-type", "2"),
                ("prefix", "a/"),
                ("continuation-token", &token),
            ],
        )
        .await;
    assert_eq!(other_prefix.status, StatusCode::BAD_REQUEST);
    let forged = h
        .get(
            &h.alice,
            "/personal",
            &[("list-type", "2"), ("continuation-token", "6162.00")],
        )
        .await;
    assert_eq!(forged.status, StatusCode::BAD_REQUEST);
    assert_eq!(forged.one("Code").as_deref(), Some("InvalidArgument"));
}

#[tokio::test]
async fn trashed_files_are_not_listed() {
    let h = Harness::new().await;
    let a = sample(&h).await;
    trash_node(&h.world.services, &h.alice_ctx(), a.id)
        .await
        .unwrap();
    let reply = list(&h, &h.alice, "personal", &[]).await;
    assert_eq!(keys(&reply).0, ["a-z", "a.txt"]);
}

#[tokio::test]
async fn an_alias_lists_its_folder_and_unreadable_buckets_are_404() {
    let h = Harness::new().await;
    let a = sample(&h).await;
    h.alias("letters", &a).await;
    let reply = list(&h, &h.alice, "letters", &[]).await;
    assert_eq!(keys(&reply).0, ["b", "c/d"]);
    assert_eq!(reply.one("Name").as_deref(), Some("letters"));
    h.world.shared_drive("Finance", "bob").await;
    let reply = h.get(&h.alice, "/finance", &[("list-type", "2")]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.one("Code").as_deref(), Some("NoSuchBucket"));
}

#[tokio::test]
async fn a_folder_scoped_key_lists_only_its_folder() {
    let h = Harness::new().await;
    let a = sample(&h).await;
    let scope = rustdrive_application::credentials::CredentialScope {
        read_only: true,
        root: Some(a.id),
    };
    let scoped = h.key("alice", scope, 31);
    let flat = list(&h, &scoped, "personal", &[]).await;
    assert_eq!(keys(&flat).0, ["a/b", "a/c/d"]);
    let top = list(&h, &scoped, "personal", &[("delimiter", "/")]).await;
    assert_eq!(keys(&top), (vec![], vec!["a/".into()]));
}

#[tokio::test]
async fn url_encoding_is_applied_when_asked() {
    let h = Harness::new().await;
    seed_file(&h.world, &h.root, "a b+c.txt", &[b"x"], 1024).await;
    let plain = list(&h, &h.alice, "personal", &[]).await;
    assert_eq!(keys(&plain).0, ["a b+c.txt"]);
    let encoded = list(&h, &h.alice, "personal", &[("encoding-type", "url")]).await;
    assert_eq!(keys(&encoded).0, ["a%20b%2Bc.txt"]);
    assert_eq!(encoded.one("EncodingType").as_deref(), Some("url"));
}

/// s3-tests `test_bucket_list_delimiter_empty`, `test_bucket_listv2_continuationtoken_empty`
/// and `test_bucket_list_prefix_unreadable`: an empty delimiter is not echoed, an empty
/// continuation token starts from the beginning, and a version-1 answer echoes `Prefix` as sent
/// even with `encoding-type=url` (botocore does not decode it there).
#[tokio::test]
async fn empty_parameters_and_version_one_prefixes_answer_like_s3() {
    let h = Harness::new().await;
    sample(&h).await;
    let v2 = list(
        &h,
        &h.alice,
        "personal",
        &[("delimiter", ""), ("continuation-token", "")],
    )
    .await;
    assert_eq!(keys(&v2).0, ["a-z", "a.txt", "a/b", "a/c/d"]);
    assert_eq!(v2.one("Delimiter"), None);
    assert_eq!(v2.one("ContinuationToken").as_deref(), Some(""));

    let query = [
        ("delimiter", ""),
        ("prefix", "a "),
        ("encoding-type", "url"),
    ];
    let v1 = h.get(&h.alice, "/personal", &query).await;
    assert_eq!(v1.status, StatusCode::OK, "{}", v1.text());
    assert_eq!(v1.one("Delimiter"), None);
    assert_eq!(v1.one("Prefix").as_deref(), Some("a "));
}

#[tokio::test]
async fn max_keys_zero_lists_nothing_and_negative_is_refused() {
    let h = Harness::new().await;
    sample(&h).await;
    let reply = list(&h, &h.alice, "personal", &[("max-keys", "0")]).await;
    assert_eq!(reply.one("KeyCount").as_deref(), Some("0"));
    assert_eq!(reply.one("IsTruncated").as_deref(), Some("false"));
    let reply = h
        .get(
            &h.alice,
            "/personal",
            &[("list-type", "2"), ("max-keys", "-1")],
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

/// Thumbnails are not objects (thumbnails TH14, task 4.3): making one leaves every listing as
/// it was.
#[tokio::test]
async fn thumbnails_leave_listings_unchanged() {
    let h = Harness::new().await;
    sample(&h).await;
    let photo = seed_photo(&h.world, &h.root, "photo.png").await;
    let flat: &[(&str, &str)] = &[];
    let nested: &[(&str, &str)] = &[("delimiter", "/")];
    let mut before = Vec::new();
    for params in [flat, nested] {
        before.push(list(&h, &h.alice, "personal", params).await.text());
    }
    assert!(before[0].contains("<Key>photo.png</Key>"), "{}", before[0]);

    make_thumbnail(&h.world, &h.alice_ctx(), photo.node.id).await;
    for (params, before) in [flat, nested].into_iter().zip(before) {
        let after = list(&h, &h.alice, "personal", params).await.text();
        assert_eq!(after, before);
    }
}

/// Insights are no part of the S3 interface (AI18, task 4.2): listings, the object and its
/// headers are the same before and after they are made.
#[tokio::test]
async fn insights_show_nowhere() {
    let mut world = FakeWorld::new();
    ai::turn_on(&mut world.services.settings);
    ai::consent(&world.services, &world.admin_ctx("admin")).await;
    let h = Harness::over(world, |g| g).await;
    let letter = seed_file(&h.world, &h.root, "letter.txt", &[b"Dear Ann"], 1024).await;
    let mut answers = Vec::new();
    for made in [false, true] {
        if made {
            let (s, ctx) = (&h.world.services, h.alice_ctx());
            ai::make_insights(s, &ctx, letter.node.id, "A SUMMARY").await;
        }
        let listed = list(&h, &h.alice, "personal", &[]).await.text();
        let object = h.get(&h.alice, "/personal/letter.txt", &[]).await;
        assert_eq!(object.status, StatusCode::OK, "{}", object.text());
        let mut headers = format!("{:?}", object.headers);
        if let Some(id) = object.header("x-amz-request-id") {
            headers = headers.replace(id, "");
        }
        answers.push((listed, object.text(), headers));
    }
    assert_eq!(answers[0], answers[1]);
    let all = format!("{answers:?}").to_lowercase();
    for leak in ["summary", "insight", "describe"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
}
