//! Task 3.2: GET/HEAD with Range, PUT through the upload use cases, DELETE to the trash,
//! MKCOL, COPY and MOVE, and refused writes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use axum::http::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use common::{Dav, empty, pattern, put, req, transfer};
use rustdrive_application::content::MIN_PART_SIZE;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::ports::Clock;
use rustdrive_application::usecases::legal_holds::{HoldOn, PlaceHold, place_hold};
use rustdrive_domain::{
    DavLock, EventKind, LockDepth, LockScope, LockToken, SubjectId, UploadState,
};
use uuid::Uuid;

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;
const READ_ONLY: CredentialScope = CredentialScope {
    read_only: true,
    root: None,
};

async fn alice() -> (Dav, String) {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    let auth = dav.login("alice", ALL);
    (dav, auth)
}

#[tokio::test]
async fn put_over_an_existing_file_adds_a_version_and_keeps_its_id() {
    let (dav, alice) = alice().await;
    let res = dav
        .send(put("/dav/personal/notes.md", &alice, b"one"))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let first = dav.node("notes.md").await;
    let created = dav.events(EventKind::VersionCreated).await;

    let res = dav
        .send(put("/dav/personal/notes.md", &alice, b"two!"))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let after = dav.get_node(first.id).await;
    assert_eq!(dav.nodes("notes.md").await.len(), 1, "no second file");
    assert_eq!(after.size, 4);
    assert_ne!(after.current_version, first.current_version);
    assert_eq!(dav.version_count(first.id).await, 2);
    assert_eq!(dav.events(EventKind::VersionCreated).await, created + 1);

    let res = dav
        .send(empty("GET", "/dav/personal/notes.md", &alice))
        .await;
    assert_eq!(res.body.as_ref(), b"two!");
}

/// Phase 7 (S12): PUT bodies and GET content count in the `dav` throughput series.
#[tokio::test]
async fn transfers_count_in_the_dav_throughput_series() {
    let (dav, alice) = alice().await;
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the bodies stream into this recorder.
    let _guard = metrics::set_default_local_recorder(&recorder);
    let res = dav
        .send(put("/dav/personal/notes.md", &alice, b"twelve bytes"))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let res = dav
        .send(empty("GET", "/dav/personal/notes.md", &alice))
        .await;
    assert_eq!(res.body.as_ref(), b"twelve bytes");
    let text = handle.render();
    for line in [
        r#"rustdrive_upload_bytes_total{interface="dav"} 12"#,
        r#"rustdrive_download_bytes_total{interface="dav"} 12"#,
    ] {
        assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
    }
}

#[tokio::test]
async fn put_stores_the_requests_media_type() {
    let (dav, alice) = alice().await;
    let req = req("PUT", "/dav/personal/a.md", &alice)
        .header(CONTENT_LENGTH, 1)
        .header("content-type", "text/markdown")
        .body(Body::from("#"))
        .unwrap();
    assert_eq!(dav.send(req).await.status, StatusCode::CREATED);
    assert_eq!(
        dav.node("a.md").await.mime_type.as_deref(),
        Some("text/markdown")
    );
}

#[tokio::test]
async fn ranged_gets_return_the_exact_plaintext_across_segments() {
    let (dav, alice) = alice().await;
    let data = pattern(300 * 1024, 3);
    assert_eq!(
        dav.send(put("/dav/personal/big.bin", &alice, &data))
            .await
            .status,
        StatusCode::CREATED
    );
    for (start, end) in [
        (0, 9),
        (65_530, 65_545),
        (131_000, 200_000),
        (307_000, 307_199),
    ] {
        let ranged = req("GET", "/dav/personal/big.bin", &alice)
            .header(RANGE, format!("bytes={start}-{end}"))
            .body(Body::empty())
            .unwrap();
        let res = dav.send(ranged).await;
        assert_eq!(res.status, StatusCode::PARTIAL_CONTENT, "{start}-{end}");
        assert_eq!(res.body.as_ref(), &data[start..=end], "{start}-{end}");
        let range = format!("bytes {start}-{end}/{}", data.len());
        assert_eq!(res.headers[CONTENT_RANGE], range.as_str());
    }
    let res = dav
        .send(empty("GET", "/dav/personal/big.bin", &alice))
        .await;
    assert_eq!(res.body.as_ref(), data.as_slice());
    let res = dav
        .send(empty("HEAD", "/dav/personal/big.bin", &alice))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.headers[CONTENT_LENGTH], data.len().to_string().as_str());
    assert!(res.body.is_empty());
}

#[tokio::test]
async fn a_large_put_streams_through_a_resumable_upload() {
    let dav = Dav::with(rustdrive_application::fakes::FakeWorld::new(), |s| {
        s.simple_upload_max_bytes = 1000;
    })
    .await;
    dav.world.personal_drive("alice").await;
    let alice = dav.login("alice", ALL);
    let data = pattern(MIN_PART_SIZE + 4321, 9);

    let res = dav
        .send(put("/dav/personal/video.bin", &alice, &data))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let res = dav
        .send(empty("GET", "/dav/personal/video.bin", &alice))
        .await;
    assert_eq!(res.body.len(), data.len());
    assert!(res.body.as_ref() == data.as_slice());
    let state = dav.world.uow.state().await;
    let sessions: Vec<_> = state.uploads.uploads.values().map(|u| u.state).collect();
    assert_eq!(sessions, [UploadState::Completed], "one session, committed");
    drop(state);

    let unknown = req("PUT", "/dav/personal/stream.bin", &alice)
        .body(Body::from(pattern(2000, 1)))
        .unwrap();
    let res = dav.send(unknown).await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(dav.nodes("stream.bin").await.len(), 0);
}

#[tokio::test]
async fn a_body_shorter_than_announced_commits_nothing() {
    let (dav, alice) = alice().await;
    let short = req("PUT", "/dav/personal/cut.txt", &alice)
        .header(CONTENT_LENGTH, 100)
        .body(Body::from("only this"))
        .unwrap();
    let res = dav.send(short).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(dav.nodes("cut.txt").await.len(), 0);
}

#[tokio::test]
async fn delete_trashes_a_folder_with_its_subtree_in_one_step() {
    let (dav, alice) = alice().await;
    assert_eq!(
        dav.send(empty("MKCOL", "/dav/personal/old", &alice))
            .await
            .status,
        StatusCode::CREATED
    );
    dav.send(put("/dav/personal/old/a.txt", &alice, b"a")).await;
    let folder = dav.node("old").await;
    let file = dav.node("a.txt").await;

    let res = dav.send(empty("DELETE", "/dav/personal/old", &alice)).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.text());
    assert_eq!(
        dav.events(EventKind::FileTrashed).await,
        1,
        "one trash entry"
    );
    let trashed = dav.get_node(file.id).await;
    assert_eq!(trashed.trash.map(|t| t.root), Some(folder.id));
    let res = dav
        .send(empty("GET", "/dav/personal/old/a.txt", &alice))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

/// Retention R8: a held file, alone or in a deleted folder, goes to the trash as any other.
#[tokio::test]
async fn delete_trashes_held_content_with_its_versions() {
    for deleted in ["/dav/personal/docs/held.txt", "/dav/personal/docs"] {
        let (dav, alice) = alice().await;
        dav.send(empty("MKCOL", "/dav/personal/docs", &alice)).await;
        for data in [&b"one"[..], b"two"] {
            dav.send(put("/dav/personal/docs/held.txt", &alice, data))
                .await;
        }
        let file = dav.node("held.txt").await;
        let hold = PlaceHold {
            name: "Case 7".into(),
            reason: "litigation".into(),
            targets: vec![HoldOn::Node(file.id)],
        };
        let counsel = dav.world.admin_ctx("counsel");
        let placed = place_hold(&dav.world.services, &counsel, hold).await;
        placed.unwrap();

        let res = dav.send(empty("DELETE", deleted, &alice)).await;
        assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.text());
        assert_eq!(res.text(), "");
        assert!(dav.get_node(file.id).await.is_trashed(), "{deleted}");
        assert_eq!(dav.version_count(file.id).await, 2, "{deleted}");
        assert_eq!(dav.events(EventKind::FileDeleted).await, 0);
    }
}

#[tokio::test]
async fn mkcol_creates_folders_only_inside_a_drive() {
    let (dav, alice) = alice().await;
    let res = dav.send(empty("MKCOL", "/dav/personal/docs", &alice)).await;
    assert_eq!(res.status, StatusCode::CREATED);
    assert_eq!(dav.events(EventKind::FileCreated).await, 1);
    let res = dav.send(empty("MKCOL", "/dav/personal/docs", &alice)).await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "it exists");
    let res = dav
        .send(empty("MKCOL", "/dav/personal/no/such", &alice))
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT, "missing parent");
    let res = dav.send(empty("MKCOL", "/dav/new-drive", &alice)).await;
    assert_eq!(
        res.status,
        StatusCode::FORBIDDEN,
        "drives are not made here"
    );
}

#[tokio::test]
async fn move_keeps_the_node_its_children_and_their_versions() {
    let (dav, alice) = alice().await;
    dav.send(empty("MKCOL", "/dav/personal/src", &alice)).await;
    dav.send(empty("MKCOL", "/dav/personal/dst", &alice)).await;
    dav.send(put("/dav/personal/src/a.txt", &alice, b"1")).await;
    dav.send(put("/dav/personal/src/a.txt", &alice, b"2")).await;
    let folder = dav.node("src").await;
    let file = dav.node("a.txt").await;

    let res = dav
        .send(transfer(
            "MOVE",
            "/dav/personal/src",
            "/dav/personal/dst/moved",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let moved = dav.get_node(folder.id).await;
    assert_eq!(moved.name.as_str(), "moved");
    assert_eq!(moved.parent, Some(dav.node("dst").await.id));
    assert_eq!(dav.get_node(file.id).await.parent, Some(folder.id));
    assert_eq!(dav.version_count(file.id).await, 2);
    assert_eq!(dav.events(EventKind::FileMoved).await, 1);
    let res = dav
        .send(empty("GET", "/dav/personal/dst/moved/a.txt", &alice))
        .await;
    assert_eq!(res.body.as_ref(), b"2");
}

#[tokio::test]
async fn copy_shares_the_blob() {
    let (dav, alice) = alice().await;
    dav.send(put("/dav/personal/a.txt", &alice, b"same")).await;
    let res = dav
        .send(transfer(
            "COPY",
            "/dav/personal/a.txt",
            "/dav/personal/b.txt",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let state = dav.world.uow.state().await;
    assert_eq!(state.blobs.blobs.len(), 1, "no new blob");
    drop(state);
    let res = dav.send(empty("GET", "/dav/personal/b.txt", &alice)).await;
    assert_eq!(res.body.as_ref(), b"same");
}

#[tokio::test]
async fn read_only_writes_are_403_and_change_nothing() {
    let (dav, alice) = alice().await;
    dav.send(empty("MKCOL", "/dav/personal/docs", &alice)).await;
    dav.send(put("/dav/personal/a.txt", &alice, b"keep")).await;
    let reader = dav.login_with_key("alice", READ_ONLY, 42);
    let before = dav.world.uow.state().await.tree.nodes.clone();

    let attempts = [
        put("/dav/personal/a.txt", &reader, b"new"),
        put("/dav/personal/b.txt", &reader, b"new"),
        empty("DELETE", "/dav/personal/a.txt", &reader),
        empty("MKCOL", "/dav/personal/more", &reader),
        transfer(
            "MOVE",
            "/dav/personal/a.txt",
            "/dav/personal/docs/a.txt",
            &reader,
        ),
        transfer(
            "COPY",
            "/dav/personal/a.txt",
            "/dav/personal/c.txt",
            &reader,
        ),
    ];
    for attempt in attempts {
        let what = format!("{} {}", attempt.method(), attempt.uri());
        let res = dav.send(attempt).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{what}: {}", res.text());
    }
    assert_eq!(dav.world.uow.state().await.tree.nodes, before);
    let res = dav.send(empty("GET", "/dav/personal/a.txt", &reader)).await;
    assert_eq!(res.body.as_ref(), b"keep", "reading still works");
}

#[tokio::test]
async fn a_lock_held_by_another_user_is_423() {
    let (dav, alice) = alice().await;
    dav.send(put("/dav/personal/a.txt", &alice, b"v1")).await;
    let file = dav.node("a.txt").await;
    let lock = DavLock {
        tenant: dav.world.tenant(),
        token: LockToken::new(Uuid::from_u128(77)),
        node: file.id,
        owner: SubjectId::new("bob"),
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        expires_at: dav.world.clock.now() + time::Duration::hours(1),
    };
    let key = (lock.tenant, lock.token.clone());
    dav.world
        .uow
        .shared_state()
        .lock()
        .await
        .dav_locks
        .locks
        .insert(key, lock);

    let res = dav.send(put("/dav/personal/a.txt", &alice, b"v2")).await;
    assert_eq!(res.status, StatusCode::LOCKED, "{}", res.text());
    let res = dav
        .send(empty("DELETE", "/dav/personal/a.txt", &alice))
        .await;
    assert_eq!(res.status, StatusCode::LOCKED);
    assert_eq!(dav.version_count(file.id).await, 1);
}

#[tokio::test]
async fn a_failed_commit_is_503() {
    let (dav, alice) = alice().await;
    dav.world.uow.fail_next_commit();
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"x")).await;
    assert_eq!(
        res.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        res.text()
    );
    assert_eq!(dav.nodes("a.txt").await.len(), 0);
}
