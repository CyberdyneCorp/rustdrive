//! Worker IPFS heartbeats and the readiness rule against PostgreSQL (task 2.5, decision C7):
//! one sidecar worker is ready, a second worker seen within 60 s fails readiness naming IPFS
//! Cluster, `cluster` mode passes, beats older than the window and forgotten workers do not
//! count. The heartbeats live in the catalog (phase 8, decision T3): each test migrates only
//! the catalog schema of its database.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::HealthProbe;
use rustdrive_domain::IpfsMode;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{
    DbSettings, IpfsHeartbeat, IpfsTopologyProbe, PgIpfsHeartbeats, SEEN_WINDOW,
};
use sqlx::Connection;

struct TestDb {
    db: CatalogDb,
    admin_url: String,
    name: String,
}

impl TestDb {
    async fn new() -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_ipfs_beat_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_ipfs_beat_` plus digits and underscores, so interpolating it is
        // safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = CatalogDb::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 2,
        })
        .unwrap();
        db.migrate().await.unwrap();
        Some(Self {
            db,
            admin_url,
            name,
        })
    }

    async fn drop(self) {
        self.db.pool().close().await;
        let mut admin = sqlx::PgConnection::connect(&self.admin_url).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

fn beat(node: &str, mode: IpfsMode) -> IpfsHeartbeat {
    IpfsHeartbeat {
        node_id: node.into(),
        mode,
        endpoint: Some("http://127.0.0.1:5001".into()),
    }
}

fn probe(db: &CatalogDb, mode: IpfsMode, own: &str) -> IpfsTopologyProbe {
    IpfsTopologyProbe::new(PgIpfsHeartbeats::on_catalog(db), mode, Some(own.into()))
}

#[tokio::test]
async fn two_sidecar_workers_fail_readiness_naming_the_cluster_and_one_passes() {
    let Some(t) = TestDb::new().await else { return };
    let beats = PgIpfsHeartbeats::on_catalog(&t.db);

    beats.beat(&beat("w1", IpfsMode::Sidecar)).await.unwrap();
    beats.beat(&beat("w1", IpfsMode::Sidecar)).await.unwrap();
    probe(&t.db, IpfsMode::Sidecar, "w1").check().await.unwrap();
    assert_eq!(
        beats.seen_within(SEEN_WINDOW).await.unwrap(),
        [beat("w1", IpfsMode::Sidecar)]
    );

    beats.beat(&beat("w2", IpfsMode::Sidecar)).await.unwrap();
    for own in ["w1", "w2"] {
        let err = probe(&t.db, IpfsMode::Sidecar, own)
            .check()
            .await
            .unwrap_err();
        assert!(err.0.contains("IPFS Cluster"), "{err}");
    }
    // An api node in sidecar mode sees the same two workers.
    let api = IpfsTopologyProbe::new(PgIpfsHeartbeats::on_catalog(&t.db), IpfsMode::Sidecar, None);
    assert_eq!(api.name(), "ipfs");
    assert!(api.check().await.is_err());

    // With a grace, the api fails only once the problem lasted it.
    let patient =
        IpfsTopologyProbe::new(PgIpfsHeartbeats::on_catalog(&t.db), IpfsMode::Sidecar, None)
            .with_grace(std::time::Duration::from_millis(200));
    patient.check().await.unwrap();
    assert!(patient.problem().await.unwrap().is_some(), "found at once");
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(patient.check().await.is_err(), "lasted the grace");

    // The second worker stops cleanly: readiness is back.
    beats.forget("w2").await.unwrap();
    probe(&t.db, IpfsMode::Sidecar, "w1").check().await.unwrap();
    patient.check().await.unwrap();
    // A new overlap starts the grace again.
    beats.beat(&beat("w3", IpfsMode::Sidecar)).await.unwrap();
    patient.check().await.unwrap();
    t.drop().await;
}

#[tokio::test]
async fn cluster_mode_passes_with_several_workers() {
    let Some(t) = TestDb::new().await else { return };
    let beats = PgIpfsHeartbeats::on_catalog(&t.db);
    for node in ["w1", "w2", "w3"] {
        beats.beat(&beat(node, IpfsMode::Cluster)).await.unwrap();
    }
    probe(&t.db, IpfsMode::Cluster, "w1").check().await.unwrap();
    t.drop().await;
}

#[tokio::test]
async fn beats_older_than_the_window_do_not_count_and_long_gone_ones_are_deleted() {
    let Some(t) = TestDb::new().await else { return };
    let beats = PgIpfsHeartbeats::on_catalog(&t.db);
    beats.beat(&beat("old", IpfsMode::Sidecar)).await.unwrap();
    beats.beat(&beat("gone", IpfsMode::Sidecar)).await.unwrap();
    sqlx::query(
        "UPDATE ipfs_worker_heartbeats SET seen_at = now() - interval '2 minutes'
         WHERE node_id = 'old'",
    )
    .execute(t.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE ipfs_worker_heartbeats SET seen_at = now() - interval '2 days'
         WHERE node_id = 'gone'",
    )
    .execute(t.db.pool())
    .await
    .unwrap();
    probe(&t.db, IpfsMode::Sidecar, "w1").check().await.unwrap();

    beats.beat(&beat("w1", IpfsMode::Sidecar)).await.unwrap();
    let nodes: Vec<String> =
        sqlx::query_scalar("SELECT node_id FROM ipfs_worker_heartbeats ORDER BY node_id")
            .fetch_all(t.db.pool())
            .await
            .unwrap();
    assert_eq!(nodes, ["old", "w1"]);
    t.drop().await;
}
