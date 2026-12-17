//! Version pruning over the fakes (the file-versions scenarios).

use std::time::Duration;

use rustdrive_domain::retention::{PolicyRules, PolicyScope};
use rustdrive_domain::{EventKind, HoldTarget, Node, NodeId, SubjectId};

use super::{UpdateVersion, VersionPrune, VersionRef, update_version};
use crate::fakes::{FakeResidency, FakeWorld};
use crate::jobs::SingletonTask;
use crate::metrics::testing::recorded;
use crate::retention::RetentionSettings;
use crate::retention::metrics::PRUNED;
use crate::retention::testing::{
    Held, lift_hold, place_hold, put_policy, rules, stopped_switch, switch,
};
use crate::usecases::tree::{self, CreateFolder, create_folder, trash_node};
use crate::usecases::upload::target_from;
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};

const DAY: Duration = Duration::from_hours(24);

/// Alice's drive; every version is uploaded, so the counters follow.
async fn world() -> (FakeWorld, Node) {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    world.join("alice").await;
    let (_, root) = world.personal_drive("alice").await;
    (world, root)
}

/// Uploads file `name` with `count` versions, a day apart; each has its own content.
async fn upload(world: &FakeWorld, parent: NodeId, name: &str, count: u32) -> NodeId {
    let ctx = world.ctx("alice");
    let data = |n: u32| format!("{name} {n:04}").into_bytes();
    let first = upload_bytes(world, &ctx, parent, name, &data(1)).await;
    let file = first.node.id;
    for n in 2..=count {
        world.clock.advance(DAY);
        let target = target_from(None, None, Some(file)).unwrap();
        upload_to(world, &ctx, target, &data(n)).await;
    }
    file
}

async fn folder(world: &FakeWorld, parent: NodeId, name: &str) -> NodeId {
    let cmd = CreateFolder {
        parent,
        name: name.into(),
    };
    let created = create_folder(&world.services, &world.ctx("alice"), cmd).await;
    created.unwrap().id
}

async fn tenant_policy(world: &FakeWorld, rules: PolicyRules) {
    put_policy(world, world.tenant(), PolicyScope::Tenant, rules).await;
}

fn prune(world: &FakeWorld) -> VersionPrune {
    let interval = Duration::from_hours(1);
    VersionPrune::new(world.uow.clone(), world.clock.clone(), interval).with_batch(2)
}

async fn run(world: &FakeWorld) {
    prune(world).tick(&mut Held::always()).await.unwrap();
}

/// The version numbers `file` has.
async fn numbers(world: &FakeWorld, file: NodeId) -> Vec<u32> {
    let state = world.uow.state().await;
    let versions = state.versions.versions.values();
    let mut numbers: Vec<u32> = versions
        .filter(|v| v.node == file)
        .map(|v| v.number)
        .collect();
    numbers.sort_unstable();
    numbers
}

async fn version(world: &FakeWorld, file: NodeId, number: u32) -> VersionRef {
    let state = world.uow.state().await;
    let mut versions = state.versions.versions.values();
    let version = versions.find(|v| v.node == file && v.number == number);
    VersionRef {
        file,
        version: version.unwrap().id,
    }
}

/// The counters equal the sums over the versions left, and each blob's count its versions.
async fn assert_counts(world: &FakeWorld) {
    let state = world.uow.state().await;
    let versions: Vec<_> = state.versions.versions.values().collect();
    let stored: u64 = versions.iter().map(|v| v.size).sum();
    let mut tx = crate::uow::UnitOfWork::begin(&*world.uow).await.unwrap();
    let tenant = tx.usage().tenant(world.tenant()).await.unwrap().unwrap();
    assert_eq!(tenant.counters.logical, stored);
    let alice = SubjectId::new("alice");
    let user = tx.usage().user(world.tenant(), &alice).await.unwrap();
    assert_eq!(user.unwrap().logical, stored);
    for blob in state.blobs.blobs.values() {
        let count = versions.iter().filter(|v| v.blob == blob.id).count();
        assert_eq!(blob.refcount, count as u64);
    }
}

#[tokio::test]
async fn keeps_the_newest_ten_and_a_keep_forever_version() {
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 15).await;
    let keep = UpdateVersion {
        keep_forever: Some(true),
        ..UpdateVersion::default()
    };
    let first = version(&world, file, 1).await;
    update_version(&world.services, &world.ctx("alice"), first, keep)
        .await
        .unwrap();
    tenant_policy(&world, rules(None, Some(10), None)).await;

    let ((), metrics) = recorded(run(&world)).await;

    let kept: Vec<u32> = [1].into_iter().chain(6..=15).collect();
    assert_eq!(numbers(&world, file).await, kept);
    assert_eq!(metrics.value(PRUNED, &[]), Some(4.0));
    assert_counts(&world).await;
    let events = world.uow.events_of(EventKind::VersionDeleted).await;
    let deleted: Vec<_> = events.iter().map(|e| &e.payload["number"]).collect();
    assert_eq!(deleted, [2, 3, 4, 5]);
    for event in events {
        assert!(event.audited && event.actor.is_none());
        assert_eq!(event.payload["reason"], "version_retention");
    }
    run(&world).await;
    assert_eq!(numbers(&world, file).await, kept, "nothing more is due");
}

/// Age counts from the next version: with both rules a version must be past both.
#[tokio::test]
async fn a_version_goes_only_when_every_rule_lets_it() {
    // 15 versions a day apart: version n was replaced 14 - n days before the last upload.
    for (last, days, kept_from) in [
        (Some(10), Some(9), 5),
        (Some(10), Some(30), 1),
        (Some(3), Some(5), 9),
        (None, Some(5), 9),
        (None, Some(1), 13),
        (Some(1), None, 15),
    ] {
        let (world, root) = world().await;
        let file = upload(&world, root.id, "a", 15).await;
        tenant_policy(&world, rules(None, last, days)).await;
        run(&world).await;
        let kept: Vec<u32> = (kept_from..=15).collect();
        assert_eq!(numbers(&world, file).await, kept, "{last:?} {days:?}");
        assert_counts(&world).await;
    }
}

#[tokio::test]
async fn the_current_version_stays_whatever_its_age() {
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 2).await;
    tenant_policy(&world, rules(None, None, Some(1))).await;
    world.clock.advance(1000 * DAY);
    run(&world).await;
    assert_eq!(numbers(&world, file).await, [2]);
}

#[tokio::test]
async fn without_a_version_rule_nothing_is_pruned() {
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 20).await;
    world.clock.advance(1000 * DAY);
    run(&world).await;
    let forever = rules(
        Some(rustdrive_domain::retention::TrashPeriod::Forever),
        None,
        None,
    );
    tenant_policy(&world, forever).await;
    run(&world).await;
    assert_eq!(numbers(&world, file).await.len(), 20);
    assert_eq!(
        world.uow.events_of(EventKind::VersionDeleted).await.len(),
        0
    );
}

#[tokio::test]
async fn a_folder_keeps_more_than_its_tenant() {
    let (world, root) = world().await;
    let contracts = folder(&world, root.id, "contracts").await;
    let inside = upload(&world, contracts, "a", 5).await;
    let outside = upload(&world, root.id, "b", 5).await;
    tenant_policy(&world, rules(None, Some(1), None)).await;
    let scope = PolicyScope::Folder(contracts);
    put_policy(&world, world.tenant(), scope, rules(None, Some(4), None)).await;
    run(&world).await;
    assert_eq!(numbers(&world, inside).await, [2, 3, 4, 5]);
    assert_eq!(numbers(&world, outside).await, [5]);
}

#[tokio::test]
async fn a_held_version_stays_and_the_others_go() {
    let (world, root) = world().await;
    let kept = upload(&world, root.id, "a", 3).await;
    let free = upload(&world, root.id, "b", 3).await;
    tenant_policy(&world, rules(None, Some(1), None)).await;
    let hold = place_hold(&world, &[HoldTarget::File(kept)]).await;
    run(&world).await;
    assert_eq!(numbers(&world, kept).await, [1, 2, 3]);
    assert_eq!(numbers(&world, free).await, [3]);

    lift_hold(&world, hold).await;
    run(&world).await;
    assert_eq!(numbers(&world, kept).await.len(), 3, "in its grace");
    world.clock.advance(8 * DAY);
    run(&world).await;
    assert_eq!(numbers(&world, kept).await, [3]);
}

#[tokio::test]
async fn trashed_files_keep_their_versions() {
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 3).await;
    tenant_policy(&world, rules(None, Some(1), None)).await;
    let ctx = world.ctx("alice");
    trash_node(&world.services, &ctx, file).await.unwrap();
    run(&world).await;
    assert_eq!(numbers(&world, file).await.len(), 3);
    tree::restore_node(&world.services, &ctx, file)
        .await
        .unwrap();
    run(&world).await;
    assert_eq!(numbers(&world, file).await, [3]);
}

/// A tenant the shard does not hold `active` is not listed, and one fenced after the listing is
/// stopped by the gate (phase 8, T5).
#[tokio::test]
async fn a_tenant_not_active_here_is_skipped() {
    for residency in [FakeResidency::Fenced, FakeResidency::NotHere] {
        let (world, root) = world().await;
        let file = upload(&world, root.id, "a", 3).await;
        tenant_policy(&world, rules(None, Some(1), None)).await;
        let tenant = world.tenant();
        world.uow.set_residency(tenant, Some(residency)).await;
        run(&world).await;
        let at = crate::ports::Clock::now(&*world.clock);
        let deleted = prune(&world).prune_batch(tenant, file, at).await.unwrap();
        assert_eq!(deleted, 0, "{residency:?}");
        assert_eq!(numbers(&world, file).await.len(), 3);
        world.uow.set_residency(tenant, None).await;
        run(&world).await;
        assert_eq!(numbers(&world, file).await, [3]);
    }
}

#[tokio::test]
async fn a_lost_lock_stops_the_pass_between_two_batches() {
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 8).await;
    tenant_policy(&world, rules(None, Some(1), None)).await;
    prune(&world).tick(&mut Held(1)).await.unwrap();
    assert_eq!(numbers(&world, file).await, [3, 4, 5, 6, 7, 8]);
    assert_counts(&world).await;
}

/// Paused, a database clock a year ahead, and one that went back (R17, R18).
#[tokio::test]
async fn nothing_is_pruned_while_automatic_deletion_is_stopped() {
    for case in 0..3 {
        let (world, root) = world().await;
        let file = upload(&world, root.id, "a", 3).await;
        tenant_policy(&world, rules(None, Some(1), None)).await;
        world.clock.advance(DAY);
        let stopped = stopped_switch(&world, case).await;
        let pruned = prune(&world).with_automatic(stopped);
        pruned.tick(&mut Held::always()).await.unwrap();
        assert_eq!(numbers(&world, file).await.len(), 3, "case {case}");
    }
    let (world, root) = world().await;
    let file = upload(&world, root.id, "a", 3).await;
    tenant_policy(&world, rules(None, Some(1), None)).await;
    let running = prune(&world).with_automatic(switch(&world, RetentionSettings::default()));
    running.tick(&mut Held::always()).await.unwrap();
    assert_eq!(numbers(&world, file).await, [3]);
}
