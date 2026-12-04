use futures::StreamExt;
use rustdrive_domain::{EventKind, KekState, KekVersion, NodeId, VersionId};
use uuid::Uuid;

use super::testing::{SeededFile, corrupt_segment, seed_file};
use super::*;
use crate::content::RangeSpec;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::uow::UnitOfWork;

/// Segment size for the tests: 40 bytes of content span three segments.
const SEGMENT: u32 = 16;

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

async fn seeded(contents: &[&[u8]]) -> (FakeWorld, SeededFile) {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let file = seed_file(&world, &root, "data.bin", contents, SEGMENT).await;
    (world, file)
}

/// Collects the stream; `Err` with the bytes received before the failure.
async fn collect(mut opened: Opened) -> Result<Vec<u8>, (Vec<u8>, AppError)> {
    let mut out = Vec::new();
    while let Some(chunk) = opened.body.next().await {
        match chunk {
            Ok(bytes) => out.extend_from_slice(&bytes),
            Err(e) => return Err((out, e)),
        }
    }
    Ok(out)
}

async fn read(
    world: &FakeWorld,
    file: &SeededFile,
    range: Option<RangeSpec>,
) -> Result<(Opened, FileContent), AppError> {
    let ctx = world.ctx("alice");
    let content = locate(&world.services, &ctx, file.node.id, None).await?;
    let opened = open(&world.services, &content, range).await?;
    Ok((opened, content))
}

async fn read_bytes(world: &FakeWorld, file: &SeededFile, range: Option<RangeSpec>) -> Vec<u8> {
    let (opened, _) = read(world, file, range).await.unwrap();
    collect(opened).await.unwrap()
}

#[tokio::test]
async fn whole_content_round_trips_across_segments() {
    let data = pattern(100);
    let (world, file) = seeded(&[&data]).await;

    let (opened, content) = read(&world, &file, None).await.unwrap();
    assert_eq!(
        (opened.selection.range.clone(), opened.selection.partial),
        (0..100, false)
    );
    assert_eq!(content.size(), 100);
    assert_eq!(content.version.id, file.current().id);
    assert_eq!(collect(opened).await.unwrap(), data);
}

#[tokio::test]
async fn content_is_released_one_segment_at_a_time() {
    let (world, file) = seeded(&[&pattern(100)]).await;
    let (mut opened, _) = read(&world, &file, None).await.unwrap();
    let mut sizes = Vec::new();
    while let Some(chunk) = opened.body.next().await {
        sizes.push(chunk.unwrap().len());
    }
    assert_eq!(sizes, [16, 16, 16, 16, 16, 16, 4]);
}

#[tokio::test]
async fn ranges_select_the_requested_plaintext() {
    let data = pattern(100);
    let (world, file) = seeded(&[&data]).await;
    let cases = [
        // Inside one segment, across segments, open-ended, clamped past the end, suffixes.
        (
            RangeSpec::FromTo {
                start: 3,
                end_inclusive: 9,
            },
            3..10,
        ),
        (
            RangeSpec::FromTo {
                start: 10,
                end_inclusive: 50,
            },
            10..51,
        ),
        (
            RangeSpec::FromTo {
                start: 16,
                end_inclusive: 31,
            },
            16..32,
        ),
        (RangeSpec::From { start: 95 }, 95..100),
        (
            RangeSpec::FromTo {
                start: 90,
                end_inclusive: 1_000,
            },
            90..100,
        ),
        (RangeSpec::Suffix { len: 20 }, 80..100),
        (RangeSpec::Suffix { len: 500 }, 0..100),
        (
            RangeSpec::FromTo {
                start: 99,
                end_inclusive: 99,
            },
            99..100,
        ),
    ];
    for (spec, expected) in cases {
        let (opened, _) = read(&world, &file, Some(spec)).await.unwrap();
        assert!(opened.selection.partial);
        assert_eq!(opened.selection.range, expected, "{spec:?}");
        assert_eq!(opened.selection.size, 100);
        let start = usize::try_from(expected.start).unwrap();
        let end = usize::try_from(expected.end).unwrap();
        assert_eq!(collect(opened).await.unwrap(), data[start..end], "{spec:?}");
    }
}

#[tokio::test]
async fn ranges_that_select_nothing_are_not_satisfiable() {
    let (world, file) = seeded(&[&pattern(100)]).await;
    for spec in [
        RangeSpec::From { start: 100 },
        RangeSpec::FromTo {
            start: 500,
            end_inclusive: 600,
        },
        RangeSpec::Suffix { len: 0 },
    ] {
        let err = read(&world, &file, Some(spec)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable, "{spec:?}");
    }
}

#[tokio::test]
async fn select_resolves_the_range_without_reading_storage() {
    let (world, file) = seeded(&[&pattern(100)]).await;
    let ctx = world.ctx("alice");
    let content = locate(&world.services, &ctx, file.node.id, None)
        .await
        .unwrap();
    let gets = world.blobs.calls().gets;

    let whole = select(&content, None).unwrap();
    assert_eq!(
        (whole.range, whole.partial, whole.size),
        (0..100, false, 100)
    );
    let suffix = select(&content, Some(RangeSpec::Suffix { len: 10 })).unwrap();
    assert_eq!((suffix.range, suffix.partial), (90..100, true));
    let err = select(&content, Some(RangeSpec::From { start: 100 })).unwrap_err();
    assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable);
    assert_eq!(world.blobs.calls().gets, gets, "select reads no blob");
}

#[tokio::test]
async fn empty_content_downloads_whole_and_refuses_ranges() {
    let (world, file) = seeded(&[b""]).await;
    assert_eq!(read_bytes(&world, &file, None).await, b"");
    let err = read(&world, &file, Some(RangeSpec::Suffix { len: 1 }))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable);
}

#[tokio::test]
async fn a_named_version_is_served_and_must_belong_to_the_file() {
    let (world, file) = seeded(&[b"first version", b"second version"]).await;
    let ctx = world.ctx("alice");
    let s = &world.services;

    let old = locate(s, &ctx, file.node.id, Some(file.versions[0].id))
        .await
        .unwrap();
    let opened = open(s, &old, None).await.unwrap();
    assert_eq!(collect(opened).await.unwrap(), b"first version");
    assert_eq!(read_bytes(&world, &file, None).await, b"second version");

    let (_, root) = world.personal_drive("alice").await;
    let other = seed_file(&world, &root, "other.txt", &[b"other"], SEGMENT).await;
    let err = locate(s, &ctx, file.node.id, Some(other.current().id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let missing = VersionId::from_uuid(Uuid::from_u128(0xBAD));
    let err = locate(s, &ctx, file.node.id, Some(missing))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn folders_have_no_content() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let err = locate(&world.services, &world.ctx("alice"), root.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn a_caller_without_access_gets_not_found_and_the_denial_is_recorded() {
    let (world, file) = seeded(&[b"secret"]).await;
    for node in [file.node.id, NodeId::from_uuid(Uuid::from_u128(0xDEAD))] {
        let err = locate(&world.services, &world.ctx("mallory"), node, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 2);
    assert_eq!(denials[0].payload["target"], file.node.id.to_string());
}

/// Task 3.6: a denied download becomes an audit entry naming the actor, the operation, the
/// target and the `denied` outcome, with nothing of the file's content.
#[tokio::test]
async fn a_denied_download_is_audited_without_content() {
    let (world, file) = seeded(&[b"top secret payload"]).await;
    let err = locate(&world.services, &world.ctx("mallory"), file.node.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let denial = world.uow.events_of(EventKind::AuthzDenied).await.remove(0);
    assert!(denial.audited);
    let entry = crate::audit::chain::next_entry(None, &(&denial).into()).unwrap();
    assert_eq!(entry.action, "authz.denied");
    assert_eq!(entry.actor.unwrap().as_str(), "mallory");
    assert_eq!(entry.target.unwrap(), format!("node:{}", file.node.id));
    assert_eq!(entry.payload["operation"], "file.download");
    assert_eq!(entry.payload["outcome"], "denied");
    assert_eq!(entry.payload["needed"], "read");
    let recorded = serde_json::to_string(&entry.payload).unwrap();
    assert!(!recorded.contains("secret"), "no content: {recorded}");
    assert!(
        !recorded.contains("data.bin"),
        "not even the name: {recorded}"
    );
}

#[tokio::test]
async fn a_caller_without_the_read_scope_is_refused() {
    let (world, file) = seeded(&[b"data"]).await;
    let mut ctx = world.ctx("alice");
    ctx.scopes.clear();
    let err = locate(&world.services, &ctx, file.node.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

#[tokio::test]
async fn shredded_content_is_gone() {
    let (world, file) = seeded(&[b"to be shredded"]).await;
    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs()
        .destroy(world.tenant(), file.current().blob)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let err = read(&world, &file, None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn content_under_a_destroyed_kek_is_gone() {
    let (world, file) = seeded(&[b"tenant shredded"]).await;
    let mut tx = world.uow.begin().await.unwrap();
    tx.tenants()
        .set_kek_state(world.tenant(), KekVersion(1), KekState::Destroyed)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world.services.keys.invalidate(world.tenant());

    let err = read(&world, &file, None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn a_corrupted_segment_aborts_the_stream_after_the_verified_bytes() {
    let data = pattern(100);
    let (world, file) = seeded(&[&data]).await;
    corrupt_segment(&world, file.current(), 2).await;

    let (opened, _) = read(&world, &file, None).await.unwrap();
    let (received, err) = collect(opened).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
    assert_eq!(received, data[..32], "only segments 0 and 1 were released");

    // A range that does not touch the damaged segment still reads: only the segments that
    // cover a range are fetched and checked.
    let spec = RangeSpec::FromTo {
        start: 0,
        end_inclusive: 31,
    };
    assert_eq!(read_bytes(&world, &file, Some(spec)).await, data[..32]);
    let spec = RangeSpec::Suffix { len: 10 };
    let (opened, _) = read(&world, &file, Some(spec)).await.unwrap();
    assert_eq!(collect(opened).await.unwrap(), data[90..]);
    let spec = RangeSpec::FromTo {
        start: 40,
        end_inclusive: 41,
    };
    let (opened, _) = read(&world, &file, Some(spec)).await.unwrap();
    let (received, err) = collect(opened).await.unwrap_err();
    assert_eq!(received, b"");
    assert_eq!(err.code(), ErrorCode::Integrity);
}

/// Decision B9 on the content and version reads, under both authorization backends: a
/// quarantined upload is 404 to everyone, its owner included, until the scan releases it.
#[tokio::test]
async fn a_quarantined_file_has_no_content_or_versions_until_released() {
    use crate::fakes::TestAuthz;
    use crate::ports::page::PageRequest;
    use crate::usecases::versions::list_versions;

    for backend in [TestAuthz::Phase1, TestAuthz::Rebac] {
        let world = FakeWorld::with_authz(backend);
        let (_, root) = world.personal_drive("alice").await;
        let file = seed_file(&world, &root, "upload.bin", &[b"scan me"], SEGMENT).await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .quarantine(world.tenant(), file.node.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let alice = world.ctx("alice");

        let err = locate(&world.services, &alice, file.node.id, None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound, "{backend:?}");
        let page = PageRequest::first(10);
        let err = list_versions(&world.services, &alice, file.node.id, &page)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound, "{backend:?}");

        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .release_quarantine(world.tenant(), file.node.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            read_bytes(&world, &file, None).await,
            b"scan me",
            "{backend:?}"
        );
    }
}
