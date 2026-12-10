//! The departed purge (phase 8, decision T18, task 6.7): a moved tenant's rows stay on its old
//! shard for the retention, then `tenants.departed_purge` deletes every one of them in batches
//! without a single blob-store call, and no role can delete the audit chain of a tenant the
//! shard still serves (`rustdrive_purge_departed_audit`, migration 1122), not even by
//! rewriting its residency (migration 1121) or passing a zero retention.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise. Each test runs in its
//! own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::content::gc::{BlobGc, GcDeps, GcMode, GcSettings, NoHolds};
use rustdrive_application::fakes::{FakeBlobStore, FakeClock, FakeSingletonLock};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::{BlobStore, ErrorCode};
use rustdrive_domain::TenantId;
use rustdrive_postgres::moves::PgTenantMover;
use rustdrive_postgres::{Database, PgUnitOfWork};
use sqlx::Executor;
use sqlx::types::time::OffsetDateTime;

use moves_support::{
    api_conn, count, mover, seed, set_residency, shard, shard_db, sqlstate, tables_with_rows,
    tenant,
};

const RETENTION: Duration = Duration::from_hours(24);
const WITHIN: Duration = Duration::from_hours(1);
const PAST: Duration = Duration::from_hours(25);

async fn tick(task: &DepartedPurge) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

/// The objects of `tenants`' blobs, as the shard they moved to still reads them.
async fn store_with_objects(db: &Database, tenants: &[TenantId]) -> Arc<FakeBlobStore> {
    let store = Arc::new(FakeBlobStore::default());
    for t in tenants {
        let key: String = sqlx::query_scalar("SELECT object_key FROM blobs WHERE tenant_id = $1")
            .bind(t.as_uuid())
            .fetch_one(db.pool())
            .await
            .unwrap();
        let body: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"cipher"))]));
        store.put(&key, body, 6).await.unwrap();
    }
    store
}

/// One enforcing `blob.gc` pass over `db`, with a clock a week and a day ahead.
async fn gc_pass(db: &Database, store: Arc<FakeBlobStore>) {
    let clock = FakeClock::default();
    clock.set(OffsetDateTime::now_utc() + Duration::from_hours(8 * 24));
    let gc = BlobGc::new(GcDeps {
        uow: Arc::new(PgUnitOfWork::new(db)),
        store,
        clock: Arc::new(clock),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            batch: NonZeroU16::new(100).unwrap(),
            ..GcSettings::default()
        },
    });
    gc.run_once().await.unwrap();
}

#[tokio::test]
async fn rows_are_kept_for_the_retention_then_purged_without_blob_store_calls() {
    let Some(s0) = shard_db().await else { return };
    seed(&s0, tenant(1), 7).await;
    seed(&s0, tenant(2), 7).await;
    let store = store_with_objects(&s0, &[tenant(1), tenant(2)]).await;
    let puts = store.calls();
    let mover: Arc<PgTenantMover> = Arc::new(mover(&[("s0", &s0)], RETENTION).await);
    let task = DepartedPurge::new(mover.clone(), shard("s0"), 7);
    let (departing, neighbour) = (
        tables_with_rows(&s0, tenant(1)).await,
        tables_with_rows(&s0, tenant(2)).await,
    );

    // Departed an hour ago: everything stays.
    set_residency(&s0, tenant(1), "departed", WITHIN).await;
    assert_eq!(
        mover.departed(&shard("s0")).await.unwrap(),
        Vec::<TenantId>::new()
    );
    let early = mover.purge_departed(&shard("s0"), tenant(1), 10).await;
    assert_eq!(early.unwrap_err().code(), ErrorCode::Conflict);
    tick(&task).await;
    assert_eq!(tables_with_rows(&s0, tenant(1)).await, departing);

    // Past the retention: the singleton deletes every row, batch by batch.
    set_residency(&s0, tenant(1), "departed", PAST).await;
    assert_eq!(mover.departed(&shard("s0")).await.unwrap(), [tenant(1)]);
    tick(&task).await;

    assert_eq!(tables_with_rows(&s0, tenant(1)).await, Vec::<&str>::new());
    assert_eq!(
        count(&s0, "tenant_residency", tenant(1)).await,
        1,
        "departed stays"
    );
    assert_eq!(
        mover.departed(&shard("s0")).await.unwrap(),
        Vec::<TenantId>::new()
    );
    assert_eq!(
        tables_with_rows(&s0, tenant(2)).await,
        neighbour,
        "the neighbour stays"
    );
    assert_eq!(count(&s0, "s3_multipart_orphans", tenant(2)).await, 1);

    // Nothing was handed to the blob store, and no GC pass finds anything to delete.
    gc_pass(&s0, store.clone()).await;
    assert_eq!(store.calls(), puts, "no blob-store call after the seed");
    assert_eq!(store.keys().len(), 2);
}

#[tokio::test]
async fn a_tenant_the_shard_serves_keeps_its_audit_chain() {
    let Some(s0) = shard_db().await else { return };
    seed(&s0, tenant(1), 7).await;
    seed(&s0, tenant(2), 7).await;
    let mover = mover(&[("s0", &s0)], RETENTION).await;
    let (gone, live) = (
        tenant(1).as_uuid().to_string(),
        tenant(2).as_uuid().to_string(),
    );

    let mut api = s0.pool().acquire().await.unwrap();
    api.execute("SET ROLE rustdrive_api").await.unwrap();
    for sql in [
        format!("DELETE FROM audit_log WHERE tenant_id = '{live}'"),
        format!("DELETE FROM audit_checkpoints WHERE tenant_id = '{live}'"),
        format!("SELECT rustdrive_purge_departed_audit('{live}', interval '0', 10)"),
    ] {
        assert_eq!(
            sqlstate(&mut api, &sql).await,
            Some("42501".into()),
            "{sql}"
        );
    }

    // Even the owner gets past the trigger only for a tenant that left.
    let mut owner = s0.pool().acquire().await.unwrap();
    let delete_live = format!("DELETE FROM audit_log WHERE tenant_id = '{live}'");
    assert_eq!(
        sqlstate(&mut owner, &delete_live).await,
        Some("42501".into())
    );
    let flag = format!("SELECT set_config('rustdrive.audit_purge', '{live}', false)");
    assert_eq!(sqlstate(&mut owner, &flag).await, None);
    assert_eq!(
        sqlstate(&mut owner, &delete_live).await,
        Some("42501".into())
    );

    // A departed tenant: refused within the retention, deleted after it, by the API role.
    set_residency(&s0, tenant(1), "departed", WITHIN).await;
    let purge =
        format!("SELECT rustdrive_purge_departed_audit('{gone}', interval '24 hours', 100)");
    assert_eq!(sqlstate(&mut api, &purge).await, Some("42501".into()));
    set_residency(&s0, tenant(1), "departed", PAST).await;
    assert_eq!(sqlstate(&mut api, &purge).await, None);
    assert_eq!(count(&s0, "audit_log", tenant(1)).await, 0);
    assert_eq!(
        count(&s0, "audit_log", tenant(2)).await,
        7,
        "the live chain is whole"
    );

    let refused = mover.purge_departed(&shard("s0"), tenant(2), 10).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn the_api_role_cannot_forge_a_departure() {
    let Some(s0) = shard_db().await else { return };
    seed(&s0, tenant(1), 7).await;
    let mover = mover(&[("s0", &s0)], RETENTION).await;
    let live = tenant(1).as_uuid().to_string();
    let mut api = api_conn(&s0).await;
    let residency =
        |set: &str| format!("UPDATE tenant_residency SET {set} WHERE tenant_id = '{live}'");
    let purge = |retention: &str| {
        format!(
            "SELECT rustdrive_purge_departed_audit('{live}', interval '{retention}', 2147483647)"
        )
    };

    // No shortcut out of `active`, no deleted or invented row.
    for sql in [
        residency("state = 'importing'"),
        residency("state = 'departed'"),
        format!("DELETE FROM tenant_residency WHERE tenant_id = '{live}'"),
        format!(
            "INSERT INTO tenant_residency (tenant_id, state) VALUES ('{}', 'departed')",
            tenant(9).as_uuid()
        ),
    ] {
        assert_eq!(
            sqlstate(&mut api, &sql).await,
            Some("42501".into()),
            "{sql}"
        );
    }

    // The legal way out: fenced, then departed, with every recorded fact forged as well.
    assert_eq!(
        sqlstate(&mut api, &residency("state = 'fenced'")).await,
        None
    );
    let forged = residency(
        "state = 'departed', ever_served = false, changed_at = now() - interval '30 days',          departed_at = now() - interval '30 days'",
    );
    assert_eq!(sqlstate(&mut api, &forged).await, None);
    let facts: (bool, bool) = sqlx::query_as(
        "SELECT ever_served, departed_at > now() - interval '1 minute'
         FROM tenant_residency WHERE tenant_id = $1",
    )
    .bind(tenant(1).as_uuid())
    .fetch_one(s0.pool())
    .await
    .unwrap();
    assert_eq!(
        facts,
        (true, true),
        "the database recorded the departure, not the caller"
    );

    // Neither a zero retention nor a detour through `importing` releases the chain.
    for retention in ["0", "1 second"] {
        assert_eq!(
            sqlstate(&mut api, &purge(retention)).await,
            Some("42501".into())
        );
    }
    assert_eq!(
        sqlstate(&mut api, &residency("state = 'importing'")).await,
        None
    );
    assert_eq!(sqlstate(&mut api, &purge("0")).await, Some("42501".into()));
    let refused = mover.purge_departed(&shard("s0"), tenant(1), 10).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(
        count(&s0, "audit_log", tenant(1)).await,
        7,
        "the chain is whole"
    );
    assert!(count(&s0, "audit_checkpoints", tenant(1)).await > 0);

    // Even a mover configured with no retention waits for the database's one-hour floor.
    let hasty = moves_support::mover(&[("s0", &s0)], Duration::ZERO).await;
    assert_eq!(
        sqlstate(&mut api, &residency("state = 'departed'")).await,
        None
    );
    let early = hasty.purge_departed(&shard("s0"), tenant(1), 10).await;
    assert_eq!(early.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(
        hasty.departed(&shard("s0")).await.unwrap(),
        Vec::<TenantId>::new()
    );
}

#[tokio::test]
async fn the_api_role_advances_only_the_moved_sequences() {
    let Some(s0) = shard_db().await else { return };
    let mut api = api_conn(&s0).await;
    for (sql, code) in [
        (
            "SELECT rustdrive_advance_sequence('audit_log', 'seq', 5)",
            "42501",
        ),
        (
            "SELECT rustdrive_advance_sequence('relationship_outbox', 'id', 5)",
            "42501",
        ),
        (
            "SELECT rustdrive_advance_sequence('events', 'kind', 5)",
            "42501",
        ),
        (
            "SELECT rustdrive_advance_sequence('events', 'seq', 9223372036854775807)",
            "22023",
        ),
    ] {
        assert_eq!(sqlstate(&mut api, sql).await, Some(code.into()), "{sql}");
    }
    let advanced = "SELECT rustdrive_advance_sequence('events', 'seq', 1000)";
    assert_eq!(sqlstate(&mut api, advanced).await, None);
    let last: i64 = sqlx::query_scalar("SELECT pg_sequence_last_value('events_seq_seq')")
        .fetch_one(s0.pool())
        .await
        .unwrap();
    assert_eq!(last, 1000);
}

/// Phase 9 (L11): while the shard records the tenant in an online move (`move_replication`),
/// the purge leaves its rows alone, as the source (the deletes would replicate) and as the
/// destination (the subscription could re-insert rows); once that side is torn down (the
/// record deleted), the purge runs.
#[tokio::test]
async fn a_tenant_recorded_in_an_online_move_is_not_purged_until_torn_down() {
    let Some(s0) = shard_db().await else { return };
    seed(&s0, tenant(1), 3).await;
    let mover: Arc<PgTenantMover> = Arc::new(mover(&[("s0", &s0)], RETENTION).await);
    let task = DepartedPurge::new(mover.clone(), shard("s0"), 7);
    set_residency(&s0, tenant(1), "departed", PAST).await;
    let rows = tables_with_rows(&s0, tenant(1)).await;
    for role in ["source", "destination"] {
        let record = format!(
            "INSERT INTO move_replication (move_id, tenant_id, role)
             VALUES ('00000000-0000-0000-0000-0000000000aa', '{}', '{role}')",
            tenant(1).as_uuid()
        );
        moves_support::execute(&s0, &record).await;
        assert_eq!(
            mover.departed(&shard("s0")).await.unwrap(),
            Vec::<TenantId>::new(),
            "{role}: not listed"
        );
        let refused = mover.purge_departed(&shard("s0"), tenant(1), 10).await;
        let err = refused.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict, "{role}");
        assert!(
            err.detail()
                .contains("online move 00000000-0000-0000-0000-0000000000aa"),
            "{err}"
        );
        tick(&task).await;
        assert_eq!(tables_with_rows(&s0, tenant(1)).await, rows, "{role}: kept");
        moves_support::execute(&s0, "DELETE FROM move_replication").await;
    }

    // The teardown deleted the record: the purge runs.
    assert_eq!(mover.departed(&shard("s0")).await.unwrap(), [tenant(1)]);
    tick(&task).await;
    assert_eq!(tables_with_rows(&s0, tenant(1)).await, Vec::<&str>::new());
}
