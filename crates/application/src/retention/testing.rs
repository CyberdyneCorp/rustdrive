//! Helpers of the retention tests: policies and holds stored as their use cases would, and a
//! singleton guard.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::retention::{PolicyRules, PolicyScope, TrashPeriod};
use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{HoldId, HoldTarget, LegalHold, PolicyId, SubjectId, TenantId};

use super::{AutomaticDeletion, RetentionSettings};
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, IdGen, NewPolicyRevision};
use crate::uow::UnitOfWork;

/// A lock that is held for this many checks, then lost.
#[derive(Debug)]
pub(crate) struct Held(pub usize);

impl Held {
    pub(crate) fn always() -> Self {
        Self(usize::MAX)
    }
}

#[async_trait]
impl SingletonGuard for Held {
    async fn still_held(&mut self) -> bool {
        let held = self.0 > 0;
        self.0 = self.0.saturating_sub(1);
        held
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

pub(crate) fn rules(
    trash: Option<TrashPeriod>,
    last: Option<u32>,
    days: Option<u32>,
) -> PolicyRules {
    PolicyRules {
        trash,
        version_keep_last: last,
        version_keep_days: days,
    }
}

/// Stores `rules` for `scope` of `tenant`, in force now.
pub(crate) async fn put_policy(
    world: &FakeWorld,
    tenant: TenantId,
    scope: PolicyScope,
    rules: PolicyRules,
) {
    let now = world.clock.now();
    let new = NewPolicyRevision {
        id: PolicyId::from_uuid(world.ids.next()),
        tenant,
        scope,
        rules,
        effective_at: now,
        created_by: SubjectId::new("admin"),
        created_at: now,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.retention().add_policy(&new).await.unwrap();
    tx.commit().await.unwrap();
}

/// Places a hold on `targets` of the seeded tenant.
pub(crate) async fn place_hold(world: &FakeWorld, targets: &[HoldTarget]) -> HoldId {
    let (now, admin) = (world.clock.now(), SubjectId::new("admin"));
    let hold = LegalHold {
        id: HoldId::from_uuid(world.ids.next()),
        tenant: world.tenant(),
        name: "Case".into(),
        reason: "litigation".into(),
        placed_by: admin.clone(),
        placed_at: now,
        release: None,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.legal_holds().insert(&hold).await.unwrap();
    tx.legal_holds()
        .add_targets(world.tenant(), hold.id, targets, &admin, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    hold.id
}

pub(crate) async fn lift_hold(world: &FakeWorld, hold: HoldId) {
    let mut tx = world.uow.begin().await.unwrap();
    let lifted = tx
        .legal_holds()
        .release(world.tenant(), hold, &SubjectId::new("admin"), "settled")
        .await;
    assert!(lifted.unwrap().is_some());
    tx.commit().await.unwrap();
}

/// The switch of the world's shard, with `settings`.
pub(crate) fn switch(world: &FakeWorld, settings: RetentionSettings) -> Arc<AutomaticDeletion> {
    let (uow, clock) = (world.uow.clone(), world.clock.clone());
    Arc::new(AutomaticDeletion::new(
        uow,
        clock,
        settings,
        ShardId::single(),
    ))
}

/// Puts the database's clock `ahead` of the workers'.
pub(crate) async fn set_database_ahead(world: &FakeWorld, ahead: time::Duration) {
    let state = world.uow.shared_state();
    state.lock().await.retention.database_ahead = ahead;
}

/// The states in which nothing may be deleted, each as `(name, switch)`: paused, the database
/// a year ahead, and its clock an hour behind where it was. Leaves the world's clocks so; the
/// last one steps the world's own clock back.
pub(crate) async fn stopped_switch(world: &FakeWorld, case: usize) -> Arc<AutomaticDeletion> {
    let settings = RetentionSettings {
        paused: case == 0,
        ..RetentionSettings::default()
    };
    let switch = switch(world, settings);
    match case {
        0 => {}
        1 => set_database_ahead(world, time::Duration::days(365)).await,
        _ => {
            assert_eq!(switch.stopped().await.unwrap(), None);
            world
                .clock
                .set(world.clock.now() - time::Duration::hours(1));
        }
    }
    switch
}
