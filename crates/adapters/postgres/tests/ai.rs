//! AI insight records, consents and daily counts on PostgreSQL (AI pipeline task 2.4): the
//! contract the fakes pass too, with migration 1600 behind it, and what only a database has:
//! concurrent requests at the daily limit, a withdrawal waiting for a result being stored, and
//! the sweep leaving a moving tenant alone.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::UnitOfWork;
use rustdrive_application::insights::contract::{World, day, provider, without_document};
use rustdrive_domain::{InsightReason, SubjectId, Timestamp};
use rustdrive_postgres::PgUnitOfWork;
use time::macros::datetime;

use moves_support::{TestDb, set_residency, shard_db};

const AT: Timestamp = datetime!(2026-12-22 12:00 UTC);

async fn database() -> Option<(Arc<dyn UnitOfWork>, TestDb)> {
    let db = shard_db().await?;
    Some((Arc::new(PgUnitOfWork::new(&db)), db))
}

mod contract {
    rustdrive_application::ai_contract_tests!(super::database());
}

async fn world() -> Option<(World, TestDb)> {
    let (uow, db) = database().await?;
    Some((World::seed(uow).await, db))
}

/// AI15: the count is taken in the statement that checks it.
#[tokio::test]
async fn concurrent_requests_never_pass_the_daily_limit() {
    let Some((w, _db)) = world().await else {
        return;
    };
    let requests = (0..12).map(|_| w.take_file(w.a, day(22), 5));
    let taken = futures::future::join_all(requests).await;
    assert_eq!(taken.iter().filter(|t| **t).count(), 5);
    assert_eq!(w.days(w.a, 22, 22).await, [(22, 5, 0, 0)]);
}

/// AI10: whoever stores a result holds the consent; a withdrawal waits for it, so it finds the
/// result to delete, and later results find the withdrawal.
#[tokio::test]
async fn a_withdrawal_waits_for_a_result_being_stored() {
    let Some((w, _db)) = world().await else {
        return;
    };
    w.give(w.a, &provider("gateway", "notice"), AT).await;
    let uow = w.files.uow.clone();
    let mut storing = uow.begin().await.unwrap();
    let consent = storing.ai_consent().lock(w.a).await.unwrap().unwrap();
    assert_eq!(consent.withdrawn, None);
    // Another result of the same tenant is not held up.
    let mut other = uow.begin().await.unwrap();
    let shared = tokio::time::timeout(Duration::from_secs(5), other.ai_consent().lock(w.a));
    assert!(shared.await.expect("no wait").unwrap().is_some());
    drop(other);

    let (tenant, withdrawing) = (w.a, uow.clone());
    let withdrawal = tokio::spawn(async move {
        let mut tx = withdrawing.begin().await.unwrap();
        let admin = SubjectId::new("admin");
        let done = tx.ai_consent().withdraw(tenant, &admin, AT).await.unwrap();
        tx.commit().await.unwrap();
        done
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!withdrawal.is_finished(), "waits for the result");
    storing.commit().await.unwrap();
    assert!(withdrawal.await.unwrap());
    let consent = w.consent(w.a).await.unwrap();
    assert!(consent.withdrawn.is_some());
}

#[tokio::test]
async fn the_sweep_leaves_a_moving_tenant_alone() {
    let Some((w, db)) = world().await else { return };
    let (old, new) = (provider("gateway", "old"), provider("gateway", "new"));
    w.give(w.b, &old, AT).await;
    let waiting = without_document(w.b, 0x201, InsightReason::GatewayDown);
    w.record_all(&[waiting]).await;
    let due = AT + Duration::from_hours(1);
    set_residency(&db, w.b, "fenced", Duration::ZERO).await;
    assert_eq!(w.due(due, 10).await, []);
    assert_eq!(w.ineligible(10).await, []);
    assert_eq!(w.mark_lapses(&new, AT).await, 0);
    set_residency(&db, w.b, "active", Duration::ZERO).await;
    assert_eq!(w.due(due, 10).await.len(), 1);
    assert_eq!(w.ineligible(10).await.len(), 1);
    assert_eq!(w.mark_lapses(&new, AT).await, 1);
    assert_eq!(w.expired(AT, 10).await, [w.b]);
    set_residency(&db, w.b, "fenced", Duration::ZERO).await;
    assert_eq!(w.expired(AT, 10).await, []);
}
