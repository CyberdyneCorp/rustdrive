//! The upload pipeline end to end over the hooks protocol (tasks 5.3 and 5.4), with a scripted
//! hooks role standing in for `rustdrive-hooks-wasmtime`: the use cases (over the fakes) call
//! `HooksClient`, which serves the run's reads from the upload itself.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::usecases::hooks::post_commit::PostCommitJob;
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_application::usecases::upload::{
    Chunk, CreateUpload, SimpleUpload, append_chunk, create_upload, simple_upload, target_from,
};
use rustdrive_application::{ErrorCode, ProblemExtra, Services};
use rustdrive_domain::{EventKind, HookTrigger, Namespace, RunOutcome};
use rustdrive_hooks_protocol::{CallerMessage, WireOutcome, WireReport, WorkerMessage};
use support::{client, hello, recv, scripted, send};

/// A hooks role running `reject_executables`: reads the first two bytes, rejects `MZ`.
async fn reject_executables(mut conn: support::Conn) {
    hello(&mut conn).await;
    send(&mut conn, WorkerMessage::ReadChunk { offset: 0, len: 2 }).await;
    let CallerMessage::Chunk { data } = recv(&mut conn).await else {
        panic!("expected a chunk");
    };
    let report = if data.as_ref() == b"MZ" {
        WireReport {
            reason: Some("executables are not allowed".into()),
            ..WireReport::ended(WireOutcome::Rejected)
        }
    } else {
        WireReport::ended(WireOutcome::Accepted)
    };
    send(&mut conn, WorkerMessage::Done { report }).await;
}

/// A hooks role running `exif_extractor`: reads the JPEG marker and reports one field.
async fn exif_extractor(mut conn: support::Conn) {
    let CallerMessage::Run { file, .. } = hello(&mut conn).await else {
        panic!("expected a run");
    };
    send(&mut conn, WorkerMessage::ReadChunk { offset: 0, len: 3 }).await;
    let CallerMessage::Chunk { data } = recv(&mut conn).await else {
        panic!("expected a chunk");
    };
    assert_eq!(data.as_ref(), b"\xFF\xD8\xFF", "a JPEG");
    let metadata = serde_json::json!({ "Make": "Canon", "file": file.name });
    let report = WireReport {
        metadata: metadata.as_object().cloned(),
        fuel: 10,
        ..WireReport::ended(WireOutcome::Completed)
    };
    send(&mut conn, WorkerMessage::Done { report }).await;
}

async fn world() -> (FakeWorld, rustdrive_domain::Node) {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    (world, root)
}

fn with_client(world: &FakeWorld, addr: std::net::SocketAddr) -> Services {
    let mut services = world.services.clone();
    services.hooks = Arc::new(client(addr, Arc::default()));
    services
}

#[tokio::test]
async fn an_executable_is_rejected_with_the_hooks_reason_and_a_text_file_passes() {
    let (world, root) = world().await;
    world
        .bind_hook("reject_executables", HookTrigger::PreCommit)
        .await;
    let (addr, server) = scripted(reject_executables).await;
    let services = with_client(&world, addr);
    let ctx = world.ctx("alice");
    let put = |name: &str, data: &'static [u8]| SimpleUpload {
        target: target_from(Some(root.id), Some(name.into()), None).unwrap(),
        mime_type: "application/octet-stream".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
    };

    let err = simple_upload(&services, &ctx, put("setup.exe", b"MZ\x90\x00"))
        .await
        .unwrap_err();
    simple_upload(&services, &ctx, put("notes.txt", b"plain text"))
        .await
        .unwrap();

    server.abort();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(
        err.extra(),
        Some(&ProblemExtra::Reason("executables are not allowed".into()))
    );
    let state = world.uow.state().await;
    let names: Vec<&str> = state.tree.nodes.values().map(|n| n.name.as_str()).collect();
    assert!(!names.contains(&"setup.exe") && names.contains(&"notes.txt"));
    let outcomes: Vec<RunOutcome> = state.hook_runs.runs.iter().map(|r| r.outcome).collect();
    assert_eq!(outcomes, [RunOutcome::Rejected, RunOutcome::Accepted]);
    drop(state);
    assert_eq!(world.uow.events_of(EventKind::HookFailed).await.len(), 1);
}

#[tokio::test]
async fn a_resumable_executable_is_read_from_its_staging_and_rejected() {
    let (world, root) = world().await;
    world
        .bind_hook("reject_executables", HookTrigger::PreCommit)
        .await;
    let (addr, server) = scripted(reject_executables).await;
    let services = with_client(&world, addr);
    let ctx = world.ctx("alice");
    let data = b"MZ resumable";
    let cmd = CreateUpload {
        target: target_from(Some(root.id), Some("tool.exe".into()), None).unwrap(),
        length: data.len() as u64,
        mime_type: "application/octet-stream".into(),
    };
    let up = create_upload(&services, &ctx, cmd).await.unwrap();
    let chunk = Chunk {
        upload: up.id,
        offset: 0,
        len: data.len() as u64,
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
    };

    let err = append_chunk(&services, &ctx, chunk).await.unwrap_err();

    server.abort();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert!(world.blobs.keys().is_empty(), "the staging is deleted");
}

#[tokio::test]
async fn exif_metadata_is_written_after_a_jpeg_upload() {
    let (world, root) = world().await;
    world
        .bind_hook("exif_extractor", HookTrigger::PostCommit)
        .await;
    let (addr, server) = scripted(exif_extractor).await;
    let services = with_client(&world, addr);
    let ctx = world.ctx("alice");
    let cmd = SimpleUpload {
        target: target_from(Some(root.id), Some("photo.jpg".into()), None).unwrap(),
        mime_type: "image/jpeg".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(
            b"\xFF\xD8\xFF\xE0 jpeg",
        ))])),
    };
    let photo = simple_upload(&services, &ctx, cmd).await.unwrap();
    let job = world
        .uow
        .state()
        .await
        .jobs
        .jobs
        .into_values()
        .find(|j| j.kind == PostCommitJob::KIND)
        .unwrap();

    PostCommitJob::new(services.clone())
        .run(&job)
        .await
        .unwrap();
    // A retry of the same job writes nothing more and asks the hooks role nothing.
    server.abort();
    PostCommitJob::new(services).run(&job).await.unwrap();

    let state = world.uow.state().await;
    let namespace = Namespace::parse("hook.exif_extractor").unwrap();
    let doc = &state.metadata.docs[&(world.tenant(), photo.node.id, namespace)];
    assert_eq!(doc.doc.as_map()["Make"], "Canon");
    assert_eq!(doc.doc.as_map()["file"], "photo.jpg");
    assert_eq!(state.hook_runs.runs.len(), 1);
    drop(state);
    assert_eq!(world.uow.events_of(EventKind::HookCompleted).await.len(), 1);
}
