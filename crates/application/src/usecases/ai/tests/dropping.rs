//! What ends insights (task 3.4): shreds, blob GC, purges; and what does not: a rotation.

use super::*;
use crate::content::gc::{BlobGc, GcDeps, GcMode, GcSettings, NoHolds};
use crate::jobs::{Backoff, JobRegistry, JobRunner, WorkerSettings};
use crate::usecases::keys::RotationJob;
use crate::usecases::thumbnails;
use crate::usecases::tree::delete_node;

/// A photo with a thumbnail and insights.
async fn derived() -> (Env, Node) {
    let mut env = env().await;
    env.world.services.settings.thumbnails.decoder = Some(1);
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    let ctx = env.world.ctx("alice");
    thumbnails::testing::make_thumbnail(&env.world, &ctx, photo.id).await;
    (env, photo)
}

impl Env {
    /// The blobs derived from files: pictures and documents.
    async fn derived_blobs(&self) -> Vec<Blob> {
        let state = self.world.uow.state().await;
        let pictures = state
            .thumbnails
            .rows
            .values()
            .filter_map(rustdrive_domain::Thumbnail::blob);
        let documents = state.insights.rows.values().filter_map(Insight::document);
        let ids = pictures.chain(documents);
        ids.map(|id| state.blobs.blobs[&id].clone()).collect()
    }

    /// Bytes counted against the organization's quota.
    async fn usage(&self) -> u64 {
        let state = self.world.uow.state().await;
        state.usage.tenants[&self.world.tenant()].logical
    }
}

/// Nothing derived is left: no row, no key, no reference.
async fn assert_all_gone(env: &Env, derived: &[Blob]) {
    let state = env.world.uow.state().await;
    assert!(state.insights.rows.is_empty(), "no insights");
    assert!(state.thumbnails.rows.is_empty(), "no thumbnail");
    assert_eq!(derived.len(), 2, "a picture and a document");
    for blob in derived {
        let left = state.blobs.blobs.get(&blob.id);
        assert!(left.is_none_or(|b| b.state == BlobState::Destroyed && b.refcount == 0));
        assert!(!env.is_readable(blob.id).await);
    }
}

#[tokio::test]
async fn a_document_is_its_own_blob_without_locator_and_charged_to_nobody() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    let before = env.usage().await;
    env.make(file.id).await;
    assert_eq!(env.usage().await, before);
    let document = env.blob(env.document().await).await;
    assert_eq!((document.locator, document.refcount), (None, 1));
    assert!(document.confidential && document.size > 0);
}

#[tokio::test]
async fn a_blob_shred_ends_everything_derived_and_leaves_usage_alone() {
    let (env, photo) = derived().await;
    let (blobs, usage) = (env.derived_blobs().await, env.usage().await);
    env.shred_file(&photo).await;
    assert_all_gone(&env, &blobs).await;
    assert_eq!(env.usage().await, usage);
    assert_eq!(code(env.read(photo.id).await), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn a_tenant_shred_makes_the_document_unreadable() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    let confirm = env.world.tenant();
    env.shred(ShredTarget::Tenant { confirm }).await;
    assert!(!env.is_readable(document).await);
    assert_eq!(code(env.read(file.id).await), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn blob_gc_ends_everything_derived_with_the_content_and_then_the_objects() {
    let (env, photo) = derived().await;
    let blobs = env.derived_blobs().await;
    let ctx = env.world.ctx("alice");
    delete_node(env.s(), &ctx, photo.id).await.unwrap();
    let s = env.s();
    let gc = BlobGc::new(GcDeps {
        uow: s.uow.clone(),
        store: s.blobs.clone(),
        clock: s.clock.clone(),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            ..GcSettings::default()
        },
    });
    for _ in 0..3 {
        env.advance(Duration::from_hours(24 * 30));
        gc.run_once().await.unwrap();
    }
    assert_all_gone(&env, &blobs).await;
    assert_eq!(env.world.blobs.keys().len(), 0, "no object is left");
}

#[tokio::test]
async fn a_rotation_re_wraps_the_documents_key() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.make(file.id).await;
    let document = env.document().await;
    let before = env.blob(document).await;
    let manager = KeyManager::from_services(env.s());
    let keys = SubjectId::new("keys");
    manager
        .start_rotation(env.world.tenant(), &keys)
        .await
        .unwrap();
    let mut registry = JobRegistry::new();
    registry
        .register(Arc::new(RotationJob::new(manager)), 1)
        .unwrap();
    let runner = JobRunner::new(
        env.s().uow.clone(),
        env.s().clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(60),
            backoff: Backoff::default(),
        },
    );
    while let Some(job) = runner.claim().await.unwrap() {
        assert_eq!(runner.run_claimed(&job).await.unwrap(), Finished::Succeeded);
    }
    let after = env.blob(document).await;
    assert_eq!(after.kek_version, before.kek_version.next());
    assert_ne!(after.wrapped_dek, before.wrapped_dek);
    assert_eq!(env.view(file.id).await.summary, "A file.");
}

#[tokio::test]
async fn a_purge_drops_insights_in_batches_and_leaves_thumbnails_and_files() {
    let (env, photo) = derived().await;
    for n in 0..4 {
        let file = env
            .upload(&format!("{n}.txt"), format!("text {n}").as_bytes())
            .await;
        env.make(file.id).await;
    }
    let (tenant, operator) = (env.world.tenant(), SubjectId::new("operator"));
    let purge = || purge_insights(&*env.s().uow, tenant, &operator, PurgeCause::Operator, 2);
    // Interrupted after the first batch, and finished by the next run.
    env.world.uow.fail_commit_number(2);
    assert!(purge().await.is_err());
    assert_eq!(env.records().await.len(), 3);
    let report = purge().await.unwrap();
    assert_eq!((report.records, report.documents), (3, 3));
    let events = env.events(EventKind::AiPurged).await;
    let records: Vec<_> = events
        .iter()
        .map(|e| e.payload["records"].as_u64())
        .collect();
    assert_eq!(records, [Some(2), Some(2), Some(1)]);
    assert!(
        events
            .iter()
            .all(|e| e.audited && e.payload["cause"] == "operator")
    );

    let state = env.world.uow.state().await;
    assert_eq!(state.thumbnails.rows.len(), 1, "a purge of insights only");
    let source = state.versions.versions[&photo.current_version.unwrap()].blob;
    assert!(env.is_readable(source).await);
    assert_eq!(purge().await.unwrap(), PurgeReport::default());
    let events = env.events(EventKind::AiPurged).await.len();
    assert_eq!(events, 4, "an empty purge is on record too");
}
