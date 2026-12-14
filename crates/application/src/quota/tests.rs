//! The accounting rules over the fakes: refusals, the unenforced cases, floors, settlement and
//! the level events (Q8–Q13).

use rustdrive_domain::{EventKind, Level, LevelPolicy, QuotaScope, SubjectId, TenantId};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::uow::UnitOfWork;

pub(crate) mod support {
    //! Limits and figures of a [`FakeWorld`] tenant, for the use-case tests.

    use rustdrive_domain::{EventKind, SubjectId, TenantId};

    use crate::fakes::FakeWorld;
    use crate::ports::Clock;

    /// Enforces `limit` bytes on `tenant` (reconciled at the world's clock).
    pub async fn limit(world: &FakeWorld, tenant: TenantId, limit: u64) {
        let now = world.clock.now();
        let state = world.uow.shared_state();
        state
            .lock()
            .await
            .usage
            .limit_tenant(tenant, Some(limit), now);
    }

    /// Caps `subject` of `tenant` at `cap` bytes.
    pub async fn cap(world: &FakeWorld, tenant: TenantId, subject: &str, cap: u64) {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let key = (tenant, SubjectId::new(subject));
        state.usage.users.entry(key).or_default().cap = Some(cap);
    }

    /// The tenant's stored and reserved bytes.
    pub async fn tenant_bytes(world: &FakeWorld, tenant: TenantId) -> (u64, u64) {
        let state = world.uow.state().await;
        state
            .usage
            .tenants
            .get(&tenant)
            .map_or((0, 0), |row| (row.logical, row.reserved))
    }

    /// `subject`'s stored and reserved bytes.
    pub async fn user_bytes(world: &FakeWorld, tenant: TenantId, subject: &str) -> (u64, u64) {
        let state = world.uow.state().await;
        let key = (tenant, SubjectId::new(subject));
        state
            .usage
            .users
            .get(&key)
            .map_or((0, 0), |row| (row.logical, row.reserved))
    }

    /// The sum of the stored versions' sizes of `tenant`: what the counters must equal.
    pub async fn stored_sum(world: &FakeWorld, tenant: TenantId) -> u64 {
        let state = world.uow.state().await;
        state
            .versions
            .versions
            .values()
            .filter(|v| v.tenant == tenant)
            .map(|v| v.size)
            .sum()
    }

    /// The kinds of the quota level events, in order.
    pub async fn level_events(world: &FakeWorld) -> Vec<EventKind> {
        let state = world.uow.state().await;
        state
            .events
            .events
            .iter()
            .map(|e| e.kind)
            .filter(|k| {
                matches!(
                    k,
                    EventKind::QuotaWarning | EventKind::QuotaExceeded | EventKind::QuotaCleared
                )
            })
            .collect()
    }
}

use support::{cap, level_events, limit, tenant_bytes, user_bytes};

fn alice() -> SubjectId {
    SubjectId::new("alice")
}

static LEVELS: std::sync::LazyLock<LevelPolicy> = std::sync::LazyLock::new(LevelPolicy::default);

fn meter(world: &FakeWorld) -> Meter<'static> {
    Meter::new(&LEVELS, None, world.clock.now())
}

async fn charge_alice(world: &FakeWorld, bytes: u64) -> Result<(), AppError> {
    let mut tx = world.uow.begin().await?;
    charge(tx.as_mut(), meter(world), world.tenant(), &alice(), bytes).await?;
    tx.commit().await
}

async fn release_alice(world: &FakeWorld, bytes: u64) -> Result<(), AppError> {
    let mut tx = world.uow.begin().await?;
    let sizes = [(alice(), bytes)];
    release(tx.as_mut(), meter(world), world.tenant(), &sizes).await?;
    tx.commit().await
}

#[tokio::test]
async fn a_charge_counts_against_the_tenant_and_the_creator() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 60).await.unwrap();
    assert_eq!(tenant_bytes(&world, world.tenant()).await, (60, 0));
    assert_eq!(user_bytes(&world, world.tenant(), "alice").await, (60, 0));
}

#[tokio::test]
async fn a_charge_past_the_limit_is_refused_with_its_figures_and_changes_nothing() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 60).await.unwrap();
    let err = charge_alice(&world, 41).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    let refusal = err.quota_refusal().expect("figures");
    assert_eq!(refusal.scope, QuotaScope::Tenant);
    assert_eq!(
        (
            refusal.limit_bytes,
            refusal.used_bytes,
            refusal.required_bytes
        ),
        (100, 60, 41)
    );
    assert_eq!(refusal.free_bytes(), 40);
    assert_eq!(tenant_bytes(&world, world.tenant()).await, (60, 0));
    // Exactly the free space still fits.
    charge_alice(&world, 40).await.unwrap();
}

#[tokio::test]
async fn a_cap_refuses_its_user_only() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 1_000).await;
    cap(&world, tenant, "alice", 10).await;
    let err = charge_alice(&world, 11).await.unwrap_err();
    let refusal = err.quota_refusal().expect("figures");
    assert_eq!(refusal.scope, QuotaScope::User);
    assert_eq!((refusal.limit_bytes, refusal.used_bytes), (10, 0));
    assert_eq!(tenant_bytes(&world, tenant).await, (0, 0));
    {
        let mut tx = world.uow.begin().await.unwrap();
        charge(
            tx.as_mut(),
            meter(&world),
            tenant,
            &SubjectId::new("bob"),
            500,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn a_tenant_not_yet_reconciled_is_never_refused() {
    let world = FakeWorld::new();
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let row = state.usage.tenants.entry(world.tenant()).or_default();
        row.plan_limit_bytes = Some(10);
    }
    charge_alice(&world, 1_000).await.unwrap();
    assert_eq!(tenant_bytes(&world, world.tenant()).await, (1_000, 0));
    assert_eq!(level_events(&world).await, Vec::<EventKind>::new());
}

#[tokio::test]
async fn a_tenant_without_a_row_gets_one_unreconciled() {
    let world = FakeWorld::new();
    charge_alice(&world, 5).await.unwrap();
    let state = world.uow.state().await;
    let row = &state.usage.tenants[&world.tenant()];
    assert_eq!(row.logical, 5);
    assert_eq!(row.reconciled_at, None);
}

#[tokio::test]
async fn no_limit_means_unlimited() {
    let world = FakeWorld::new();
    let now = world.clock.now();
    world
        .uow
        .shared_state()
        .lock()
        .await
        .usage
        .limit_tenant(world.tenant(), None, now);
    charge_alice(&world, u64::from(u32::MAX)).await.unwrap();
}

#[tokio::test]
async fn releases_never_go_below_zero() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 10).await.unwrap();
    release_alice(&world, 25).await.unwrap();
    assert_eq!(tenant_bytes(&world, world.tenant()).await, (0, 0));
    assert_eq!(user_bytes(&world, world.tenant(), "alice").await, (0, 0));
}

#[tokio::test]
async fn a_settlement_is_never_refused_after_the_limit_was_lowered() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 100).await;
    {
        let mut tx = world.uow.begin().await.unwrap();
        reserve(tx.as_mut(), meter(&world), tenant, &alice(), 80)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(tenant_bytes(&world, tenant).await, (0, 80));
    limit(&world, tenant, 10).await;
    {
        let mut tx = world.uow.begin().await.unwrap();
        let alice = alice();
        settle(
            tx.as_mut(),
            meter(&world),
            tenant,
            (&alice, 80),
            (&alice, 80),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(tenant_bytes(&world, tenant).await, (80, 0));
    assert_eq!(user_bytes(&world, tenant, "alice").await, (80, 0));
}

#[tokio::test]
async fn a_reservation_counts_against_new_charges() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 100).await;
    {
        let mut tx = world.uow.begin().await.unwrap();
        reserve(tx.as_mut(), meter(&world), tenant, &alice(), 90)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let err = charge_alice(&world, 11).await.unwrap_err();
    assert_eq!(err.quota_refusal().unwrap().used_bytes, 90);
    {
        let mut tx = world.uow.begin().await.unwrap();
        unreserve(tx.as_mut(), meter(&world), tenant, &alice(), 90)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    charge_alice(&world, 100).await.unwrap();
}

#[tokio::test]
async fn a_precheck_refuses_without_changing_anything() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 100).await;
    let mut tx = world.uow.begin().await.unwrap();
    let err = precheck(tx.as_mut(), tenant, &alice(), 101)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    precheck(tx.as_mut(), tenant, &alice(), 100).await.unwrap();
    drop(tx);
    assert_eq!(tenant_bytes(&world, tenant).await, (0, 0));
}

#[tokio::test]
async fn crossing_80_percent_writes_one_warning() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 79).await.unwrap();
    assert_eq!(level_events(&world).await, Vec::<EventKind>::new());
    charge_alice(&world, 2).await.unwrap();
    assert_eq!(level_events(&world).await, vec![EventKind::QuotaWarning]);
    let state = world.uow.state().await;
    let event = state
        .events
        .events
        .iter()
        .find(|e| e.kind == EventKind::QuotaWarning)
        .unwrap();
    assert_eq!(event.payload["scope"], "tenant");
    assert_eq!(event.payload["level"], 80);
    assert_eq!(event.payload["previousLevel"], 0);
    assert_eq!(event.payload["usedBytes"], 81);
    assert_eq!(event.payload["limitBytes"], 100);
    assert_eq!(
        state.usage.tenants[&world.tenant()].level,
        Level::from_percent(80)
    );
}

#[tokio::test]
async fn hovering_at_80_percent_writes_one_event() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 80).await.unwrap();
    for _ in 0..5 {
        release_alice(&world, 1).await.unwrap();
        charge_alice(&world, 1).await.unwrap();
    }
    assert_eq!(level_events(&world).await, vec![EventKind::QuotaWarning]);
}

#[tokio::test]
async fn freeing_space_from_96_to_60_percent_clears() {
    let world = FakeWorld::new();
    limit(&world, world.tenant(), 100).await;
    charge_alice(&world, 96).await.unwrap();
    release_alice(&world, 36).await.unwrap();
    assert_eq!(
        level_events(&world).await,
        vec![EventKind::QuotaWarning, EventKind::QuotaCleared]
    );
}

#[tokio::test]
async fn a_lower_limit_from_a_sync_writes_exceeded() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 100).await;
    charge_alice(&world, 50).await.unwrap();
    limit(&world, tenant, 40).await;
    {
        let mut tx = world.uow.begin().await.unwrap();
        reevaluate(tx.as_mut(), meter(&world), tenant, None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(level_events(&world).await, vec![EventKind::QuotaExceeded]);
}

#[tokio::test]
async fn user_scope_events_name_the_user() {
    let world = FakeWorld::new();
    let tenant = world.tenant();
    limit(&world, tenant, 1_000).await;
    cap(&world, tenant, "alice", 10).await;
    charge_alice(&world, 9).await.unwrap();
    let state = world.uow.state().await;
    let event = state
        .events
        .events
        .iter()
        .find(|e| e.kind == EventKind::QuotaWarning)
        .expect("a user-scope warning");
    assert_eq!(event.payload["scope"], "user");
    assert_eq!(event.payload["subject"], "alice");
    assert_eq!(event.payload["limitBytes"], 10);
}

#[tokio::test]
async fn counters_only_moves_no_level() {
    let world = FakeWorld::new();
    let tenant: TenantId = world.tenant();
    limit(&world, tenant, 100).await;
    let mut tx = world.uow.begin().await.unwrap();
    let meter = Meter::counters_only(world.clock.now());
    charge(tx.as_mut(), meter, tenant, &alice(), 99)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(level_events(&world).await, Vec::<EventKind>::new());
}
