//! Task 4.4: a hooks role that crashes, or is gone, never takes the API down. Uploads run
//! through the real use cases (over the fakes) with `HooksClient` as their runner: a bound
//! fail-closed hook whose run crashes rejects with the generic reason and records `crashed`,
//! while every other request keeps succeeding.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::usecases::tree::{self, CreateFolder, ListChildren};
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_application::{AppError, RequestContext, Services};
use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{HookFilter, HookTrigger, NodeId, RunOutcome};
use rustdrive_hooks_protocol::WorkerMessage;
use support::{client, hello, recv, scripted, send};

async fn put(
    s: &Services,
    ctx: &RequestContext,
    parent: NodeId,
    name: &str,
) -> Result<(), AppError> {
    let cmd = SimpleUpload {
        target: target_from(Some(parent), Some(name.into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"hello"))])),
    };
    simple_upload(s, ctx, cmd).await.map(|_| ())
}

#[tokio::test]
async fn a_crashing_hooks_role_rejects_bound_uploads_and_nothing_else() {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    let guarded = tree::create_folder(
        &world.services,
        &ctx,
        CreateFolder {
            parent: root.id,
            name: "Guarded".into(),
        },
    )
    .await
    .unwrap();
    let mut binding = world.bind_hook("scanner", HookTrigger::PreCommit).await;
    binding.filter = HookFilter {
        folder: Some(guarded.id),
        ..HookFilter::default()
    };
    world.store_binding(binding.clone()).await;
    // The hooks role takes the run, asks for a chunk, then dies.
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        send(&mut conn, WorkerMessage::ReadChunk { offset: 0, len: 5 }).await;
        let _ = recv(&mut conn).await;
        drop(conn);
    })
    .await;
    let mut services = world.services.clone();
    services.hooks = Arc::new(client(addr, Arc::default()));

    let err = put(&services, &ctx, guarded.id, "a.txt").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.detail(), GENERIC_REJECTION);
    let runs = world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, RunOutcome::Crashed);

    // Requests the hook does not cover keep succeeding.
    put(&services, &ctx, root.id, "b.txt").await.unwrap();
    let listed = tree::list_children(
        &services,
        &ctx,
        ListChildren {
            parent: root.id,
            query: rustdrive_application::ports::tree_repo::ChildQuery::default(),
            page: rustdrive_application::ports::page::PageRequest::first(10),
        },
    )
    .await
    .unwrap();
    assert!(listed.items.iter().any(|v| v.node.name.as_str() == "b.txt"));

    // The hooks role is gone for good: bound uploads fail closed, a fail-open binding lets
    // them through, everything else still works.
    server.abort();
    let _ = server.await;
    let err = put(&services, &ctx, guarded.id, "c.txt").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    binding.fail_open = true;
    world.store_binding(binding).await;
    put(&services, &ctx, guarded.id, "d.txt").await.unwrap();
    put(&services, &ctx, root.id, "e.txt").await.unwrap();
    let outcomes: Vec<RunOutcome> = world
        .uow
        .state()
        .await
        .hook_runs
        .runs
        .iter()
        .map(|r| r.outcome)
        .collect();
    assert_eq!(outcomes, [RunOutcome::Crashed; 3]);
}
