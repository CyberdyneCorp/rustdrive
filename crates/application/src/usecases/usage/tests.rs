//! The usage use cases over the fakes.
#![allow(clippy::unwrap_used, reason = "test code")]

use rustdrive_domain::{DriveRole, EventKind, Level, PlanName, Scope, SubjectId};
use time::macros::date;

use super::*;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::ports::page::PageRequest;
use crate::quota::PLAN_SYNC_TENANT_KIND;
use crate::quota::tests::support::{cap, limit};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

/// A shared drive organized by alice where bob is a member; alice stored 6 bytes, bob 4.
async fn world() -> FakeWorld {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    for who in ["alice", "bob", "root"] {
        world.join(who).await;
    }
    upload_bytes(&world, &world.ctx("alice"), root.id, "a", b"123456").await;
    upload_bytes(&world, &world.ctx("bob"), root.id, "b", b"7890").await;
    world
}

fn bob() -> SubjectId {
    SubjectId::new("bob")
}

async fn quota_jobs(world: &FakeWorld) -> usize {
    let state = world.uow.state().await;
    let jobs = state.jobs.jobs.values();
    jobs.filter(|j| j.kind == PLAN_SYNC_TENANT_KIND).count()
}

#[tokio::test]
async fn a_member_reads_the_tenants_figures_and_their_own_only() {
    let world = world().await;
    limit(&world, world.tenant(), 100).await;
    cap(&world, world.tenant(), "bob", 50).await;
    let usage = view(&world.services, &world.ctx("bob")).await.unwrap();
    assert_eq!((usage.tenant.used, usage.tenant.limit), (10, Some(100)));
    assert_eq!((usage.caller.used, usage.caller.limit), (4, Some(50)));
    assert!(usage.enforced);

    let alice = view(&world.services, &world.ctx("alice")).await.unwrap();
    assert_eq!((alice.caller.used, alice.caller.limit), (6, None));
}

#[tokio::test]
async fn without_a_limit_usage_is_metered_and_not_enforced() {
    let world = world().await;
    let usage = view(&world.services, &world.ctx("bob")).await.unwrap();
    assert_eq!((usage.tenant.used, usage.tenant.limit), (10, None));
    assert!(!usage.enforced);
    // A tenant without any counter row reads as empty.
    let mut stranger = world.ctx("bob");
    stranger.tenant = world.other_tenant();
    let empty = view(&world.services, &stranger).await.unwrap();
    assert_eq!(empty.tenant, Figures::default());
}

#[tokio::test]
async fn admin_endpoints_need_the_permission_and_the_admin_scope() {
    let world = world().await;
    let member = world.ctx("bob");
    let err = admin_view(&world.services, &member).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);

    let mut scoped = world.ctx("bob");
    scoped.scopes.insert(Scope::Admin);
    let page = PageRequest::first(10);
    let errors = [
        admin_view(&world.services, &scoped).await.unwrap_err(),
        list_users(&world.services, &scoped, UserSort::Used, &page)
            .await
            .unwrap_err(),
        set_cap(&world.services, &scoped, &bob(), Some(1))
            .await
            .unwrap_err(),
        refresh_plan(&world.services, &scoped).await.unwrap_err(),
        snapshots(&world.services, &scoped, None, None)
            .await
            .unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }
    assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 5);
    assert_eq!(world.uow.events_of(EventKind::QuotaCapSet).await.len(), 0);
    assert_eq!(quota_jobs(&world).await, 0);
}

#[tokio::test]
async fn the_admin_view_adds_the_plans_state() {
    let world = world().await;
    limit(&world, world.tenant(), 100).await;
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let row = state.usage.tenants.get_mut(&world.tenant()).unwrap();
        row.plan = Some(PlanName::parse("pro").unwrap());
        row.plan_status = Some(PlanStatus::Operator);
        row.override_bytes = Some(200);
        row.override_reason = Some("pilot".into());
        state.usage_reports.sync.insert(
            world.tenant(),
            crate::ports::PlanSyncState {
                entitlement_expires_at: None,
                sync_error: Some("pyloros: 503".into()),
            },
        );
    }
    let admin = admin_view(&world.services, &world.admin_ctx("root"))
        .await
        .unwrap();
    assert_eq!(admin.plan_status, PlanStatus::Operator);
    assert_eq!(admin.usage.plan.unwrap().as_str(), "pro");
    assert_eq!(admin.usage.tenant.limit, Some(200), "the override wins");
    assert_eq!(admin.override_reason.as_deref(), Some("pilot"));
    assert_eq!(admin.sync_error.as_deref(), Some("pyloros: 503"));
}

#[tokio::test]
async fn users_are_listed_by_use_or_by_cap_page_by_page() {
    let world = world().await;
    cap(&world, world.tenant(), "bob", 50).await;
    let admin = world.admin_ctx("root");
    let first = list_users(
        &world.services,
        &admin,
        UserSort::Used,
        &PageRequest::first(1),
    )
    .await
    .unwrap();
    assert_eq!(first.items[0].subject.as_str(), "alice");
    let next = PageRequest::after(first.next.unwrap(), 1);
    let second = list_users(&world.services, &admin, UserSort::Used, &next)
        .await
        .unwrap();
    assert_eq!(second.items[0].subject.as_str(), "bob");
    assert_eq!(second.items[0].cap, Some(50));
    assert!(second.next.is_none());

    let by_cap = list_users(
        &world.services,
        &admin,
        UserSort::Cap,
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    let order: Vec<&str> = by_cap.items.iter().map(|u| u.subject.as_str()).collect();
    assert_eq!(order, ["bob", "alice"]);
}

#[tokio::test]
async fn a_cap_below_usage_is_stored_audited_and_raises_the_users_level() {
    let world = world().await;
    limit(&world, world.tenant(), 1000).await;
    let admin = world.admin_ctx("root");
    let user = set_cap(&world.services, &admin, &bob(), Some(3))
        .await
        .unwrap();
    assert_eq!((user.logical, user.cap), (4, Some(3)));
    assert_eq!(user.level, Level::EXCEEDED);
    let set = world.uow.events_of(EventKind::QuotaCapSet).await;
    assert_eq!(set.len(), 1);
    assert!(set[0].audited);
    assert_eq!(set[0].payload["subject"], "bob");
    assert_eq!(set[0].payload["capBytes"], 3);
    let exceeded = world.uow.events_of(EventKind::QuotaExceeded).await;
    assert_eq!(exceeded.len(), 1);
    assert_eq!(exceeded[0].payload["scope"], "user");
    assert_eq!(exceeded[0].payload["subject"], "bob");

    let cleared = set_cap(&world.services, &admin, &bob(), None)
        .await
        .unwrap();
    assert_eq!((cleared.cap, cleared.level), (None, Level::NONE));
    assert_eq!(world.uow.events_of(EventKind::QuotaCapSet).await.len(), 2);
}

#[tokio::test]
async fn a_cap_for_a_stranger_is_invalid_and_stores_nothing() {
    let world = world().await;
    let admin = world.admin_ctx("root");
    let err = set_cap(&world.services, &admin, &SubjectId::new("mallory"), Some(5))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject);
    let state = world.uow.state().await;
    let key = (world.tenant(), SubjectId::new("mallory"));
    assert!(!state.usage.users.contains_key(&key));
    assert_eq!(world.uow.events_of(EventKind::QuotaCapSet).await.len(), 0);
}

#[tokio::test]
async fn a_refresh_enqueues_one_plan_sync_a_minute() {
    let world = world().await;
    let admin = world.admin_ctx("root");
    refresh_plan(&world.services, &admin).await.unwrap();
    assert_eq!(quota_jobs(&world).await, 1);
    refresh_plan(&world.services, &admin).await.unwrap();
    assert_eq!(
        quota_jobs(&world).await,
        1,
        "within the minute: nothing more"
    );
}

#[tokio::test]
async fn snapshots_default_to_the_last_thirty_days_and_refuse_long_ranges() {
    let yesterday = date!(2026 - 12 - 14);
    let (from, to) = snapshot_range(None, None, yesterday).unwrap();
    assert_eq!((from, to), (date!(2026 - 11 - 15), yesterday));
    let year = snapshot_range(Some(date!(2025 - 12 - 15)), None, yesterday).unwrap();
    assert_eq!(year.0, date!(2025 - 12 - 15));
    for (from, to) in [
        (date!(2025 - 11 - 01), yesterday),
        (date!(2026 - 12 - 10), date!(2026 - 12 - 01)),
    ] {
        let err = snapshot_range(Some(from), Some(to), yesterday).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    let world = world().await;
    let day = world.clock.now().date() - Duration::days(1);
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        for (d, used) in [(day - Duration::days(40), 1), (day, 10)] {
            let row = DailyUsage {
                day: d,
                logical: used,
                peak: used,
                reserved: 0,
                physical: 7,
                versions: 2,
                plan: None,
                limit: None,
                taken_at: world.clock.now(),
            };
            state
                .usage_reports
                .snapshots
                .insert((world.tenant(), d), row);
        }
    }
    let rows = snapshots(&world.services, &world.admin_ctx("root"), None, None)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "only the last 30 days");
    assert_eq!(rows[0].logical, 10);
}
