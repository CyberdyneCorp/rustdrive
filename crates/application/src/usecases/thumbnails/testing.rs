//! Making thumbnails in a [`FakeWorld`] (feature `fakes`), for the interfaces' tests: turn the
//! feature on and run the queued `thumbnail` jobs with the fake decoder.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{Node, NodeId};

use super::{MAX_RUNNING, ThumbnailAnswer, ThumbnailJob, request_thumbnail};
use crate::context::RequestContext;
use crate::fakes::{FakeThumbnailRenderer, FakeWorld};
use crate::jobs::{Backoff, Finished, JobRegistry, JobRunner, WorkerSettings};
use crate::usecases::download::testing::{SeededFile, seed_file};

/// The start of a PNG: the fake decoder makes a picture of it.
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n a small picture";

/// Thumbnails on, with the fake decoder's version: call it before the world's services are
/// cloned into a router.
pub fn turn_on(world: &mut FakeWorld) {
    world.services.settings.thumbnails.enabled = true;
    world.services.settings.thumbnails.decoder = Some(1);
}

/// Seeds `name` under `parent` holding [`PNG`] as `image/png`, so it qualifies for a
/// thumbnail, like [`seed_file`] otherwise.
///
/// # Panics
///
/// On any failure: test code.
pub async fn seed_photo(world: &FakeWorld, parent: &Node, name: &str) -> SeededFile {
    let mut file = seed_file(world, parent, name, &[PNG], 64).await;
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    let node = state.tree.nodes.get_mut(&file.node.id).expect("seeded");
    node.mime_type = Some("image/png".into());
    file.node = node.clone();
    for version in &mut file.versions {
        let stored = state
            .versions
            .versions
            .get_mut(&version.id)
            .expect("seeded");
        stored.mime_type = "image/png".into();
        version.mime_type = stored.mime_type.clone();
    }
    file
}

/// Runs every due `thumbnail` job of `world` once with `renderer`; returns how each ended.
///
/// # Panics
///
/// On a failure of the queue: test code.
pub async fn run_thumbnail_jobs(
    world: &FakeWorld,
    renderer: Arc<FakeThumbnailRenderer>,
) -> Vec<Finished> {
    let s = &world.services;
    let job = ThumbnailJob::new(
        s.uow.clone(),
        s.blobs.clone(),
        s.keys.clone(),
        renderer,
        s.clock.clone(),
        s.ids.clone(),
    );
    let mut registry = JobRegistry::new();
    registry
        .register(Arc::new(job), MAX_RUNNING)
        .expect("one handler");
    let runner = JobRunner::new(
        s.uow.clone(),
        s.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "thumbnails-test".into(),
            lease: Duration::from_secs(60),
            backoff: Backoff::default(),
        },
    );
    let mut finished = Vec::new();
    while let Some(job) = runner.claim().await.expect("claim") {
        finished.push(runner.run_claimed(&job).await.expect("run"));
    }
    finished
}

/// Makes `node`'s thumbnail as `ctx` with the fake decoder, thumbnails on whatever `world`'s
/// settings say, for interfaces that never serve one: asks, runs the job, asks again.
///
/// # Panics
///
/// Unless the picture is made: test code.
pub async fn make_thumbnail(world: &FakeWorld, ctx: &RequestContext, node: NodeId) {
    let mut s = world.services.clone();
    s.settings.thumbnails.enabled = true;
    s.settings.thumbnails.decoder = Some(1);
    let first = request_thumbnail(&s, ctx, node).await.expect("a request");
    assert!(matches!(first, ThumbnailAnswer::Pending), "{first:?}");
    let renderer = Arc::new(FakeThumbnailRenderer::default());
    assert_eq!(
        run_thumbnail_jobs(world, renderer).await,
        [Finished::Succeeded]
    );
    let made = request_thumbnail(&s, ctx, node).await.expect("a request");
    assert!(matches!(made, ThumbnailAnswer::Ready(_)), "{made:?}");
}
