use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{
    BlobId, BlobState, EventKind, JobId, KekState, KekVersion, NodeId, RotationState,
};
use uuid::Uuid;

use super::testing::{add_version, provision_keys, read_blob, store_blob};
use super::*;
use crate::ErrorCode;
use crate::fakes::FakeWorld as World;
use crate::jobs::{Backoff, Finished, JobRegistry, JobRunner, WorkerSettings};
use crate::ports::job_queue::{JobState, NewJob};
use crate::ports::page::PageRequest;

/// A provisioned world with `n` blobs (IDs 1..=n) of distinct content under KEK v1.
async fn world_with_blobs(n: u128) -> (World, Vec<(BlobId, Vec<u8>)>) {
    let world = World::new();
    provision_keys(&world).await;
    let mut blobs = Vec::new();
    for id in 1..=n {
        let data = format!("content of blob {id} ").repeat(50).into_bytes();
        let blob = store(&world, id, &data).await;
        blobs.push((blob, data));
    }
    (world, blobs)
}

async fn store(world: &World, id: u128, data: &[u8]) -> BlobId {
    let s = &world.services;
    store_blob(
        &*s.uow,
        &s.keys,
        world.blobs.clone(),
        world.tenant(),
        id,
        data,
    )
    .await
    .id
}

async fn read(world: &World, keys: &ContentKeys, id: BlobId) -> Result<Vec<u8>, AppError> {
    read_blob(
        &*world.services.uow,
        keys,
        &*world.blobs,
        world.tenant(),
        id,
    )
    .await
}

/// A manager as another process would build it: its own, empty key cache.
fn fresh_manager(world: &World) -> KeyManager {
    let s = &world.services;
    KeyManager::new(
        s.uow.clone(),
        s.kms.clone(),
        ContentKeys::new(s.kms.clone()),
        s.clock.clone(),
        s.ids.clone(),
    )
}

fn runner(world: &World, job: RotationJob) -> JobRunner {
    let mut registry = JobRegistry::new();
    registry.register(Arc::new(job), 1).unwrap();
    JobRunner::new(
        world.uow.clone(),
        world.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        },
    )
}

/// Claims and runs the next due job; `None` if none is due.
async fn run_next(runner: &JobRunner) -> Option<Finished> {
    let job = runner.claim().await.unwrap()?;
    Some(runner.run_claimed(&job).await.unwrap())
}

async fn jobs(world: &World, state: JobState) -> usize {
    let mut tx = world.uow.begin().await.unwrap();
    let page = PageRequest::first(100);
    let found = tx
        .jobs()
        .list(world.tenant(), state, Some(ROTATE_KIND), &page);
    found.await.unwrap().items.len()
}

async fn kek_state(world: &World, version: u32) -> KekState {
    let state = world.uow.state().await;
    state.tenants.keks[&(world.tenant(), KekVersion(version))].state
}

async fn blob_versions(world: &World) -> Vec<u32> {
    let state = world.uow.state().await;
    state
        .blobs
        .blobs
        .values()
        .map(|b| b.kek_version.0)
        .collect()
}

// --- rotation ------------------------------------------------------------------------------

#[tokio::test]
async fn rotation_rewraps_every_dek_and_content_still_reads() {
    let (world, blobs) = world_with_blobs(5).await;
    let admin = world.admin_ctx("root");
    let s = &world.services;
    assert_eq!(
        status(s, &admin).await.unwrap().active_version,
        KekVersion(1)
    );

    let rotation = rotate(s, &admin).await.unwrap();
    assert_eq!((rotation.from, rotation.to), (KekVersion(1), KekVersion(2)));
    assert_eq!(rotation.state, RotationState::Running);
    assert_eq!(kek_state(&world, 1).await, KekState::Retired);
    assert_eq!(kek_state(&world, 2).await, KekState::Active);
    // Old DEKs still read before they are re-wrapped.
    assert_eq!(read(&world, &s.keys, blobs[0].0).await.unwrap(), blobs[0].1);
    let started = world.uow.events_of(EventKind::KeyRotationStarted).await;
    assert!(started[0].audited);
    assert_eq!(started[0].actor.as_ref().unwrap().as_str(), "root");

    let job = RotationJob::new(fresh_manager(&world)).with_batch_size(2);
    assert_eq!(
        run_next(&runner(&world, job)).await,
        Some(Finished::Succeeded)
    );

    assert_eq!(blob_versions(&world).await, [2; 5]);
    let fresh = ContentKeys::new(s.kms.clone());
    for (id, data) in &blobs {
        assert_eq!(&read(&world, &fresh, *id).await.unwrap(), data);
    }
    let done = status(s, &admin).await.unwrap();
    assert_eq!(done.active_version, KekVersion(2));
    let rotation = done.rotation.unwrap();
    assert_eq!(
        (rotation.state, rotation.rewrapped),
        (RotationState::Completed, 5)
    );
    assert!(rotation.finished_at.is_some());
    let rotated = world.uow.events_of(EventKind::KeyRotated).await;
    assert_eq!(rotated.len(), 1);
    assert!(rotated[0].audited && rotated[0].actor.is_none());
    assert_eq!(rotated[0].payload["rewrapped"], 5);
}

#[tokio::test]
async fn a_killed_rotation_resumes_from_its_recorded_progress() {
    let (world, blobs) = world_with_blobs(5).await;
    let s = &world.services;
    let rotation = rotate(s, &world.admin_ctx("root")).await.unwrap();

    // The first worker commits one batch, then dies.
    let first = fresh_manager(&world);
    let step = first.rotation_step(world.tenant(), rotation.id, 2).await;
    assert_eq!(step.unwrap(), Step::More);
    drop(first);
    let progress = status(s, &world.admin_ctx("root")).await.unwrap();
    let progress = progress.rotation.unwrap();
    assert_eq!(progress.rewrapped, 2);
    assert_eq!(progress.resume_after, Some(blobs[1].0));

    // Another process picks the job up and finishes without redoing the first batch.
    let job = RotationJob::new(fresh_manager(&world)).with_batch_size(2);
    assert_eq!(
        run_next(&runner(&world, job)).await,
        Some(Finished::Succeeded)
    );
    let done = status(s, &world.admin_ctx("root")).await.unwrap();
    let done = done.rotation.unwrap();
    assert_eq!((done.state, done.rewrapped), (RotationState::Completed, 5));
    for (id, data) in &blobs {
        assert_eq!(&read(&world, &s.keys, *id).await.unwrap(), data);
    }
}

#[tokio::test]
async fn blobs_committed_behind_the_cursor_are_caught_by_the_final_pass() {
    let (world, _) = world_with_blobs(0).await;
    let s = &world.services;
    let late = b"an upload that began before the rotation".to_vec();
    for id in [10, 11] {
        store(&world, id, b"early").await;
    }
    // Stored under v1 before the rotation starts, as an upload in flight would have its DEK.
    let late_blob = store(&world, 1, &late).await;
    let mut tx = world.uow.begin().await.unwrap();
    let hidden = tx
        .blobs()
        .get(world.tenant(), late_blob)
        .await
        .unwrap()
        .unwrap();
    tx.blobs().destroy(world.tenant(), late_blob).await.unwrap();
    tx.commit().await.unwrap();

    let rotation = rotate(s, &world.admin_ctx("root")).await.unwrap();
    let keys = fresh_manager(&world);
    let step = keys.rotation_step(world.tenant(), rotation.id, 10).await;
    assert_eq!(
        step.unwrap(),
        Step::More,
        "first pass re-wraps blobs 10 and 11"
    );
    // The upload commits now, with an ID before the cursor and its DEK under v1.
    world
        .uow
        .shared_state()
        .lock()
        .await
        .blobs
        .blobs
        .insert(hidden.id, hidden);

    while keys
        .rotation_step(world.tenant(), rotation.id, 10)
        .await
        .unwrap()
        == Step::More
    {}
    assert_eq!(blob_versions(&world).await, [2; 3]);
    assert_eq!(read(&world, &s.keys, late_blob).await.unwrap(), late);
}

#[tokio::test]
async fn rotating_while_a_rotation_runs_resumes_it_with_one_job() {
    let (world, _) = world_with_blobs(1).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let first = rotate(s, &admin).await.unwrap();
    let again = rotate(s, &admin).await.unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(
        jobs(&world, JobState::Queued).await,
        1,
        "the queued job is reused"
    );
    assert_eq!(kek_state(&world, 2).await, KekState::Active);
    assert_eq!(world.uow.state().await.tenants.keks.len(), 2);

    // Its job died: rotating again queues a new one.
    world.uow.shared_state().lock().await.jobs.jobs.clear();
    rotate(s, &admin).await.unwrap();
    assert_eq!(jobs(&world, JobState::Queued).await, 1);
}

#[tokio::test]
async fn a_rotation_after_completion_starts_the_next_version() {
    let (world, blobs) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    for expected in [2, 3] {
        let rotation = rotate(s, &admin).await.unwrap();
        assert_eq!(rotation.to, KekVersion(expected));
        let job = RotationJob::new(KeyManager::from_services(s));
        assert_eq!(
            run_next(&runner(&world, job)).await,
            Some(Finished::Succeeded)
        );
    }
    assert_eq!(blob_versions(&world).await, [3, 3]);
    assert_eq!(kek_state(&world, 1).await, KekState::Retired);
    assert_eq!(read(&world, &s.keys, blobs[1].0).await.unwrap(), blobs[1].1);
}

/// Enqueues a `keys.rotate` job with `payload` and no dedup key.
async fn enqueue_rotate(world: &World, payload: serde_json::Value) {
    let job = NewJob {
        id: JobId::from_uuid(world.ids.next()),
        tenant: world.tenant(),
        kind: ROTATE_KIND.to_owned(),
        payload,
        run_at: world.clock.now(),
        max_attempts: 5,
        dedup_key: None,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.jobs().enqueue(&job).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_job_for_a_rotation_that_is_not_running_does_nothing() {
    let world = World::new();
    let job = RotationJob::new(KeyManager::from_services(&world.services));
    let unknown = Uuid::from_u128(77);
    enqueue_rotate(&world, serde_json::json!({ "rotation": unknown })).await;
    assert_eq!(
        run_next(&runner(&world, job)).await,
        Some(Finished::Succeeded)
    );
}

#[tokio::test]
async fn a_job_whose_payload_names_no_rotation_is_dead_lettered() {
    let world = World::new();
    let job = RotationJob::new(KeyManager::from_services(&world.services));
    enqueue_rotate(&world, serde_json::json!({})).await;
    assert_eq!(run_next(&runner(&world, job)).await, Some(Finished::Dead));
}

/// Regression: every rotation of a tenant shared one dedup key, so a rotation started while the
/// previous rotation's job was still `running` (it had finished the rotation but was not yet
/// acknowledged) deduplicated onto that job, which then exited: the new rotation stayed
/// `running` with no job.
#[tokio::test]
async fn a_rotation_started_while_the_last_job_is_unacknowledged_gets_its_own_job() {
    let (world, _) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let first = rotate(s, &admin).await.unwrap();
    let runner = runner(&world, RotationJob::new(KeyManager::from_services(s)));
    let claimed = runner.claim().await.unwrap().unwrap();
    let keys = KeyManager::from_services(s);
    while keys
        .rotation_step(world.tenant(), first.id, 10)
        .await
        .unwrap()
        == Step::More
    {}

    let next = rotate(s, &admin).await.unwrap();
    assert_ne!(next.id, first.id);
    assert_eq!(jobs(&world, JobState::Running).await, 1);
    assert_eq!(jobs(&world, JobState::Queued).await, 1, "a job of its own");
    assert_eq!(
        runner.run_claimed(&claimed).await.unwrap(),
        Finished::Succeeded
    );
    assert_eq!(run_next(&runner).await, Some(Finished::Succeeded));
    let done = status(s, &admin).await.unwrap().rotation.unwrap();
    assert_eq!((done.id, done.state), (next.id, RotationState::Completed));
    assert_eq!(blob_versions(&world).await, [3, 3]);
}

/// Regression: the job queued for a rotation that a shred failed is still queued when the next
/// rotation starts. It must not absorb the new rotation's job, and it does nothing itself.
#[tokio::test]
async fn a_job_queued_for_a_shredded_rotation_leaves_the_next_one_to_its_own_job() {
    let (world, _) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    rotate(s, &admin).await.unwrap();
    let confirm = ShredTarget::Tenant {
        confirm: world.tenant(),
    };
    shred(s, &admin, confirm).await.unwrap();
    let fresh = store(&world, 50, b"after the shred").await;
    let next = rotate(s, &admin).await.unwrap();
    assert_eq!(jobs(&world, JobState::Queued).await, 2);

    let runner = runner(&world, RotationJob::new(KeyManager::from_services(s)));
    assert_eq!(run_next(&runner).await, Some(Finished::Succeeded));
    let state = world.uow.state().await;
    assert_eq!(state.blobs.blobs[&fresh].kek_version, KekVersion(3));
    drop(state);
    let after_stale = status(s, &admin).await.unwrap().rotation.unwrap();
    assert_eq!(
        after_stale.state,
        RotationState::Running,
        "the stale job did nothing"
    );

    assert_eq!(run_next(&runner).await, Some(Finished::Succeeded));
    let done = status(s, &admin).await.unwrap().rotation.unwrap();
    assert_eq!((done.id, done.state), (next.id, RotationState::Completed));
    let state = world.uow.state().await;
    assert_eq!(state.blobs.blobs[&fresh].kek_version, next.to);
}

/// A blob whose wrapped DEK is corrupt fails every batch, so the job dead-letters and its error
/// names the blob. Aborting frees the tenant to rotate again; the keys stay usable.
#[tokio::test]
async fn a_rotation_stuck_on_a_corrupt_dek_can_be_aborted() {
    let (world, blobs) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let blob = state.blobs.blobs.get_mut(&blobs[0].0).unwrap();
        let wrapped = blob.wrapped_dek.as_mut().unwrap();
        let last = wrapped.len() - 1;
        wrapped[last] ^= 1;
    }
    let rotation = rotate(s, &admin).await.unwrap();
    let keys = KeyManager::from_services(s);
    let err = keys
        .rotation_step(world.tenant(), rotation.id, 10)
        .await
        .unwrap_err();
    assert!(err.detail().contains(&blobs[0].0.to_string()), "{err}");

    let operator = operator();
    let aborted = keys
        .abort_rotation(world.tenant(), &operator)
        .await
        .unwrap();
    assert_eq!(aborted.state, RotationState::Failed);
    assert_eq!(aborted.error.as_deref(), Some("aborted by operator:cli"));
    let event = world.uow.events_of(EventKind::KeyRotated).await;
    assert_eq!(event.len(), 1);
    assert_eq!(event[0].actor, Some(operator.clone()));
    assert_eq!(event[0].payload["state"], "failed");
    let step = keys.rotation_step(world.tenant(), rotation.id, 10).await;
    assert_eq!(step.unwrap(), Step::Done, "its job no longer runs");
    assert_eq!(read(&world, &s.keys, blobs[1].0).await.unwrap(), blobs[1].1);
    assert_eq!(kek_state(&world, 2).await, KekState::Active);

    let again = keys.abort_rotation(world.tenant(), &operator).await;
    assert!(again.unwrap_err().is(ErrorCode::NotFound));
    let next = rotate(s, &admin).await.unwrap();
    assert_eq!(next.to, KekVersion(3));
}

// --- shredding -----------------------------------------------------------------------------

#[tokio::test]
async fn shredding_a_blob_makes_every_version_sharing_it_unreadable() {
    let (world, blobs) = world_with_blobs(2).await;
    let s = &world.services;
    let uow = &*s.uow;
    let state = world.uow.state().await;
    let shared = state.blobs.blobs[&blobs[0].0].clone();
    let node = NodeId::from_uuid(Uuid::from_u128(7));
    let v1 = add_version(uow, &shared, node, 100).await;
    add_version(uow, &shared, NodeId::from_uuid(Uuid::from_u128(8)), 101).await;

    let admin = world.admin_ctx("root");
    shred(s, &admin, ShredTarget::Blob { version: v1 })
        .await
        .unwrap();

    let err = read(&world, &s.keys, shared.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
    let row = world.uow.state().await.blobs.blobs[&shared.id].clone();
    assert_eq!(row.state, BlobState::Destroyed);
    assert!(row.wrapped_dek.is_none() && row.locator.is_none());
    assert!(
        world.blobs.object(&row.object_key).is_some(),
        "shredding deletes no object"
    );
    assert_eq!(read(&world, &s.keys, blobs[1].0).await.unwrap(), blobs[1].1);

    let events = world.uow.events_of(EventKind::KeyDekShredded).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["blob"], shared.id.to_string());
    assert_eq!(events[0].node, Some(node));

    // Again: nothing left to destroy, nothing recorded.
    shred(s, &admin, ShredTarget::Blob { version: v1 })
        .await
        .unwrap();
    assert_eq!(
        world.uow.events_of(EventKind::KeyDekShredded).await.len(),
        1
    );
}

#[tokio::test]
async fn shredding_an_unknown_or_foreign_version_is_not_found() {
    let (world, blobs) = world_with_blobs(1).await;
    let s = &world.services;
    let blob = world.uow.state().await.blobs.blobs[&blobs[0].0].clone();
    let version = add_version(&*s.uow, &blob, NodeId::from_uuid(Uuid::from_u128(7)), 100).await;
    let mut foreign = world.admin_ctx("root");
    foreign.tenant = world.other_tenant();
    let err = shred(s, &foreign, ShredTarget::Blob { version })
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let missing = VersionId::from_uuid(Uuid::from_u128(999));
    let admin = world.admin_ctx("root");
    let err = shred(s, &admin, ShredTarget::Blob { version: missing }).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(read(&world, &s.keys, blob.id).await.unwrap(), blobs[0].1);
}

#[tokio::test]
async fn shredding_the_tenant_destroys_every_kek_and_keeps_writes_working() {
    let (world, blobs) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let rotation = rotate(s, &admin).await.unwrap();

    let wrong = ShredTarget::Tenant {
        confirm: world.other_tenant(),
    };
    let err = shred(s, &admin, wrong).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(kek_state(&world, 2).await, KekState::Active);

    let confirm = ShredTarget::Tenant {
        confirm: world.tenant(),
    };
    shred(s, &admin, confirm).await.unwrap();
    for version in [1, 2] {
        assert_eq!(kek_state(&world, version).await, KekState::Destroyed);
    }
    for (id, _) in &blobs {
        let err = read(&world, &s.keys, *id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ContentDestroyed);
    }
    let after = status(s, &admin).await.unwrap();
    assert_eq!(after.active_version, KekVersion(3));
    let failed = after.rotation.unwrap();
    assert_eq!(
        (failed.id, failed.state),
        (rotation.id, RotationState::Failed)
    );

    // New content is written and read under the fresh KEK.
    let new = store(&world, 50, b"after the shred").await;
    assert_eq!(
        read(&world, &s.keys, new).await.unwrap(),
        b"after the shred"
    );

    let events = world.uow.events_of(EventKind::KeyKekShredded).await;
    assert!(events[0].audited);
    assert_eq!(
        events[0].payload["destroyed_versions"],
        serde_json::json!([1, 2])
    );
    assert_eq!(events[0].payload["new_kek_version"], 3);

    // The shredded rotation's job finds nothing to do.
    let job = RotationJob::new(KeyManager::from_services(s));
    assert_eq!(
        run_next(&runner(&world, job)).await,
        Some(Finished::Succeeded)
    );
    assert_eq!(blob_versions(&world).await, [1, 1, 3]);
}

#[tokio::test]
async fn a_rotation_whose_target_was_shredded_fails_instead_of_running_on() {
    let (world, _) = world_with_blobs(1).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let rotation = rotate(s, &admin).await.unwrap();
    let confirm = ShredTarget::Tenant {
        confirm: world.tenant(),
    };
    shred(s, &admin, confirm).await.unwrap();
    // A batch that was in flight during the shred wrote its stale "running" progress back.
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let row = state.tenants.rotations.last_mut().unwrap();
        row.state = RotationState::Running;
        row.finished_at = None;
    }
    let keys = KeyManager::from_services(s);
    let step = keys.rotation_step(world.tenant(), rotation.id, 10).await;
    assert_eq!(step.unwrap(), Step::Done);
    let failed = status(s, &admin).await.unwrap().rotation.unwrap();
    assert_eq!(failed.state, RotationState::Failed);
    assert!(failed.error.unwrap().contains("no longer active"));
}

#[tokio::test]
async fn rotation_after_a_tenant_shred_marks_unreadable_blobs_destroyed() {
    let (world, blobs) = world_with_blobs(2).await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let confirm = ShredTarget::Tenant {
        confirm: world.tenant(),
    };
    shred(s, &admin, confirm).await.unwrap();
    let new = store(&world, 50, b"fresh").await;

    rotate(s, &admin).await.unwrap();
    let job = RotationJob::new(KeyManager::from_services(s));
    assert_eq!(
        run_next(&runner(&world, job)).await,
        Some(Finished::Succeeded)
    );
    let state = world.uow.state().await;
    for (id, _) in &blobs {
        assert_eq!(state.blobs.blobs[id].state, BlobState::Destroyed);
    }
    let rotation = state.tenants.rotations.last().unwrap();
    assert_eq!(
        (rotation.state, rotation.rewrapped),
        (RotationState::Completed, 1)
    );
    assert_eq!(read(&world, &s.keys, new).await.unwrap(), b"fresh");
}

// --- permissions ---------------------------------------------------------------------------

#[tokio::test]
async fn callers_without_the_permission_get_403_and_an_audited_denial() {
    let (world, blobs) = world_with_blobs(1).await;
    let s = &world.services;
    let member = world.ctx("alice");
    let blob = world.uow.state().await.blobs.blobs[&blobs[0].0].clone();
    let version = add_version(&*s.uow, &blob, NodeId::from_uuid(Uuid::from_u128(7)), 100).await;

    let err = status(s, &member).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = rotate(s, &member).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let targets = [
        ShredTarget::Blob { version },
        ShredTarget::Tenant {
            confirm: world.tenant(),
        },
    ];
    for target in targets {
        let err = shred(s, &member, target).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 4);
    assert!(denials.iter().all(|d| d.audited));
    assert_eq!(denials[0].payload["needed"], "drive.admin.keys");
    assert_eq!(kek_state(&world, 1).await, KekState::Active);
    assert_eq!(read(&world, &s.keys, blob.id).await.unwrap(), blobs[0].1);
    assert_eq!(world.uow.state().await.tenants.rotations, []);
}

#[tokio::test]
async fn the_operator_names_tenants_by_organization() {
    let world = World::new();
    let keys = KeyManager::from_services(&world.services);
    let org = world.uow.state().await.tenants.tenants[&world.tenant()]
        .org
        .clone();
    assert_eq!(keys.tenant_of(&org).await.unwrap(), world.tenant());
    let err = keys.tenant_of(&rustdrive_domain::OrgId::new("nope")).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
}
