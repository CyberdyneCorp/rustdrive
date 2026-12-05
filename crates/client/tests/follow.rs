//! The change-feed follower: against the real `/v1` router over fakes for cursor persistence
//! (a restart continues with no gap and no duplicate), and against a scripted server for the
//! backoff, `410 cursor_expired` and resync. Backoff tests run on a paused clock.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod scripted;
#[allow(
    dead_code,
    reason = "this binary serves the router only; the document helpers are unused"
)]
mod support;

use std::collections::BTreeSet;

use axum::body::Body;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_client::Client;
use rustdrive_client::follow::{CursorFile, FollowError, Follower};
use rustdrive_client::types::changes::Change;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use crate::scripted::{Script, answer, json_answer};

const MEMBER: &str = "member-token";

/// A member's client and the root folder of their personal drive.
async fn member_client() -> (Client, Uuid) {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let base = support::serve(world.services, auth).await;
    let client = Client::new(&base).unwrap().with_token(MEMBER);
    (client, root.id.as_uuid())
}

async fn create_folders(client: &Client, parent_id: Uuid, names: &[&str]) -> BTreeSet<Uuid> {
    let mut ids = BTreeSet::new();
    for name in names {
        let request = CreateFileRequest {
            name: (*name).into(),
            parent_id,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        ids.insert(client.create_file(&request, None).await.unwrap().id);
    }
    ids
}

fn file_ids(changes: &[Change]) -> Vec<Uuid> {
    changes.iter().filter_map(|c| c.file_id).collect()
}

/// Every change up to the end of the feed, committing each batch.
async fn drain(follower: &mut Follower, wanted: usize) -> Vec<Uuid> {
    let mut seen = Vec::new();
    while seen.len() < wanted {
        seen.extend(file_ids(&follower.next_batch().await.unwrap()));
        follower.commit().unwrap();
    }
    seen
}

#[tokio::test]
async fn a_restart_continues_after_the_last_committed_change() {
    let (client, root) = member_client().await;
    let dir = tempfile::tempdir().unwrap();
    let cursor_file = CursorFile::new(dir.path().join("cursor-t"));

    // A first start begins at the end of the feed and saves that cursor at once.
    let first = Follower::start(client.clone(), cursor_file.clone(), None)
        .await
        .unwrap();
    assert_eq!(cursor_file.load().unwrap().as_deref(), Some(first.cursor()));
    drop(first);

    let before = create_folders(&client, root, &["a", "b", "c"]).await;
    let mut follower = Follower::start(client.clone(), cursor_file.clone(), None)
        .await
        .unwrap()
        .with_page_size(1);
    let seen = drain(&mut follower, before.len()).await;
    assert_eq!(seen.iter().copied().collect::<BTreeSet<_>>(), before);
    assert_eq!(seen.len(), before.len(), "no duplicates across pages");
    drop(follower);

    // Restarted: only what happened since, once.
    let after = create_folders(&client, root, &["d", "e"]).await;
    let mut restarted = Follower::start(client.clone(), cursor_file.clone(), None)
        .await
        .unwrap();
    let seen = drain(&mut restarted, after.len()).await;
    assert_eq!(seen.iter().copied().collect::<BTreeSet<_>>(), after);
    assert_eq!(seen.len(), after.len());
}

#[tokio::test]
async fn an_uncommitted_batch_is_delivered_again() {
    let (client, root) = member_client().await;
    let dir = tempfile::tempdir().unwrap();
    let cursor_file = CursorFile::new(dir.path().join("cursor-t"));
    let mut follower = Follower::start(client.clone(), cursor_file.clone(), None)
        .await
        .unwrap();
    let created = create_folders(&client, root, &["a"]).await;

    let batch = file_ids(&follower.next_batch().await.unwrap());
    assert_eq!(batch, created.iter().copied().collect::<Vec<_>>());
    // A crash before the commit: the next run gets the same changes.
    drop(follower);
    let mut restarted = Follower::start(client, cursor_file, None).await.unwrap();
    assert_eq!(file_ids(&restarted.next_batch().await.unwrap()), batch);
    // Calling again without a commit also hands the batch out again.
    assert_eq!(file_ids(&restarted.next_batch().await.unwrap()), batch);
}

// --- scripted server: backoff, expiry, resync ---------------------------------------------------

fn page(changes: &[&str], next: &str, up_to_date: bool) -> axum::response::Response {
    let changes: Vec<_> = changes
        .iter()
        .map(|kind| json!({"kind": kind, "fileId": null, "driveId": null, "actor": null, "at": "2026-12-05T10:00:00Z", "fields": {}}))
        .collect();
    json_answer(
        200,
        &json!({"changes": changes, "nextCursor": next, "upToDate": up_to_date}),
    )
}

fn expired() -> axum::response::Response {
    let problem = json!({
        "type": "about:blank", "title": "Gone", "status": 410, "code": "cursor_expired",
        "detail": "the cursor is older than the retention window"
    });
    answer(
        410,
        &[("content-type", "application/problem+json")],
        Body::from(problem.to_string()),
    )
}

/// A follower on a scripted server, starting from `cursor`. The HTTP client keeps no idle
/// connections: an idle pooled connection arms a 90 s timer the paused clock would jump to.
async fn scripted_follower(cursor: &str) -> (Script, tempfile::TempDir, CursorFile, Follower) {
    let (script, base) = scripted::serve().await;
    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let client = Client::with_http(http, &base).unwrap().with_token("tok");
    let dir = tempfile::tempdir().unwrap();
    let cursor_file = CursorFile::new(dir.path().join("cursor-t"));
    cursor_file.save(cursor).unwrap();
    let follower = Follower::start(client, cursor_file.clone(), None)
        .await
        .unwrap();
    (script, dir, cursor_file, follower)
}

fn cursors_asked(script: &Script) -> Vec<String> {
    script
        .seen()
        .iter()
        .map(|seen| {
            let query = seen.uri.split_once('?').map_or("", |(_, q)| q);
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("cursor="))
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn quiet_polls_back_off_from_one_to_ten_seconds() {
    let (script, _dir, cursor_file, mut follower) = scripted_follower("c0").await;
    for n in 1..=6 {
        script.answer(page(&[], &format!("c{n}"), true));
    }
    script.answer(page(&["file.created"], "c7", true));

    let started = Instant::now();
    let batch = follower.next_batch().await.unwrap();

    assert_eq!(batch.len(), 1);
    assert_eq!(
        started.elapsed().as_secs(),
        1 + 2 + 4 + 8 + 10 + 10,
        "waits double from 1 s and stop at 10 s"
    );
    assert_eq!(
        cursors_asked(&script),
        ["c0", "c1", "c2", "c3", "c4", "c5", "c6"]
    );
    assert_eq!(
        cursor_file.load().unwrap().as_deref(),
        Some("c6"),
        "empty pages move the saved cursor; the batch waits for its commit"
    );
    follower.commit().unwrap();
    assert_eq!(cursor_file.load().unwrap().as_deref(), Some("c7"));
}

#[tokio::test(start_paused = true)]
async fn a_feed_with_more_waiting_is_read_without_pausing_and_resets_the_backoff() {
    let (script, _dir, _cursor_file, mut follower) = scripted_follower("c0").await;
    script
        .answer(page(&[], "c1", true))
        .answer(page(&[], "c2", true))
        .answer(page(&[], "c3", false))
        .answer(page(&["file.created"], "c4", true));
    let started = Instant::now();
    follower.next_batch().await.unwrap();
    assert_eq!(
        started.elapsed().as_secs(),
        1 + 2,
        "no wait after an empty page that is not up to date"
    );
    follower.commit().unwrap();

    script
        .answer(page(&[], "c5", true))
        .answer(page(&["file.renamed"], "c6", true));
    let restarted = Instant::now();
    follower.next_batch().await.unwrap();
    assert_eq!(
        restarted.elapsed().as_secs(),
        1,
        "changes reset the backoff"
    );
}

#[tokio::test]
async fn an_expired_cursor_needs_a_resync() {
    let (script, _dir, cursor_file, mut follower) = scripted_follower("old").await;
    script.answer(expired());

    let error = follower.next_batch().await.unwrap_err();
    assert!(matches!(error, FollowError::CursorExpired), "{error}");
    assert_eq!(
        cursor_file.load().unwrap().as_deref(),
        Some("old"),
        "kept for inspection"
    );

    script
        .answer(json_answer(200, &json!({"cursor": "fresh"})))
        .answer(page(&["file.created"], "fresh-1", true));
    follower.resync().await.unwrap();
    assert_eq!(cursor_file.load().unwrap().as_deref(), Some("fresh"));
    assert_eq!(follower.next_batch().await.unwrap().len(), 1);
    assert_eq!(
        cursors_asked(&script).last().map(String::as_str),
        Some("fresh")
    );
}

#[tokio::test]
async fn other_errors_are_not_mistaken_for_expiry() {
    let (script, _dir, _cursor_file, mut follower) = scripted_follower("c0").await;
    script.answer(answer(
        503,
        &[("content-type", "text/plain")],
        Body::from("maintenance"),
    ));
    let error = follower.next_batch().await.unwrap_err();
    assert!(
        matches!(&error, FollowError::Api(e) if e.status() == Some(503)),
        "{error}"
    );
}

#[tokio::test]
async fn a_first_start_saves_the_feed_end_and_filters_by_drive() {
    let drive = Uuid::from_u128(5);
    let (script, url) = scripted::serve().await;
    let client = Client::new(&url).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cursor_file = CursorFile::new(dir.path().join("c"));
    script
        .answer(json_answer(200, &json!({"cursor": "s"})))
        .answer(page(&["file.created"], "s1", true));
    let mut follower = Follower::start(client, cursor_file.clone(), Some(drive))
        .await
        .unwrap();
    follower.next_batch().await.unwrap();
    let seen = script.seen();
    assert_eq!(seen[0].uri, "/v1/changes/start-cursor");
    assert!(
        seen[1].uri.contains(&format!("driveId={drive}")),
        "{}",
        seen[1].uri
    );
    assert_eq!(cursor_file.load().unwrap().as_deref(), Some("s"));
}
