//! Checkpoint anchors on arlocal (tasks 4.3 and 7.2): the scan queues the anchor of a signed
//! checkpoint, `audit.anchor` uploads and confirms it, and verification through the real
//! adapter finds it by tags and owner. Verification passes, still finds the anchor once the
//! local `audit_anchors` rows are gone, fails naming the sequence of a rewritten checkpoint,
//! and is `unchecked` when the gateway is down.
//!
//! The tenant is new per run: arlocal keeps every anchor, and verification compares all of a
//! tenant's anchors with its checkpoints.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::UnitOfWork as _;
use rustdrive_application::audit::anchors::{AnchorReport, AnchorStatus};
use rustdrive_application::fakes::{FakeAuditLog, FakeSingletonLock, FakeWorld, test_tenant};
use rustdrive_application::jobs::SingletonTask as _;
use rustdrive_application::ports::audit_log::Checkpoint;
use rustdrive_application::ports::{ArweavePort, AuditLog as _, Clock as _, SingletonLock as _};
use rustdrive_application::usecases::anchoring::verify::anchor_step;
use rustdrive_application::usecases::anchoring::{
    AnchorJob, AnchorPorts, AnchorScan, AnchorSettings, SCAN_NAME,
};
use rustdrive_domain::{AnchorState, AnchoringSettings, SubjectId, TenantId, Winston};
use uuid::Uuid;

use crate::nodes;

#[tokio::test(flavor = "multi_thread")]
async fn arlocal_anchor_verifies_and_catches_rewritten_checkpoints_and_deleted_rows() {
    let Some(url) = nodes::arlocal_url() else {
        eprintln!("RUSTDRIVE_ARLOCAL_URL is not set: skipping");
        return;
    };
    let arweave: Arc<dyn ArweavePort> = nodes::arweave(&url).await;
    let world = nodes::world();
    let tenant = tenant(&world).await;
    let checkpoint = checkpoint(&world, tenant, 1);
    world.audit.add_checkpoint(&checkpoint).await.unwrap();
    newest_checkpoint(&world, tenant, 1).await;

    let ports = AnchorPorts {
        uow: world.uow.clone(),
        audit: world.audit.clone(),
        arweave: Some(arweave.clone()),
        clock: world.clock.clone(),
        ids: world.ids.clone(),
        settings: AnchorSettings {
            confirmations: 1,
            ..AnchorSettings::default()
        },
    };
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(SCAN_NAME).await.unwrap().unwrap();
    AnchorScan::new(ports.clone())
        .tick(guard.as_mut())
        .await
        .unwrap();
    let runner = nodes::runner(&world, vec![Arc::new(AnchorJob::new(ports))]);
    let confirmed = || async { anchor_state(&world, tenant).await == Some(AnchorState::Confirmed) };
    nodes::mine_until(&world, &runner, &url, confirmed).await;

    let report = eventually(&world, &*world.audit, &*arweave, tenant, |r| r.checked == 1).await;
    assert_eq!(report.status(), AnchorStatus::Ok, "{report:?}");

    // Deleting the local rows hides nothing: anchors are found on the gateway.
    {
        let state = world.uow.shared_state();
        state.lock().await.audit_anchors.anchors.clear();
    }
    let report = verify(&world, &*world.audit, &*arweave, tenant).await;
    assert_eq!((report.checked, report.status()), (1, AnchorStatus::Ok));

    // The same checkpoint, rewritten in the database: its anchor no longer matches.
    let rewritten = FakeAuditLog::default();
    let mut forged = checkpoint.clone();
    forged.entry_hash = nodes::random_bytes(32);
    rewritten.add_checkpoint(&forged).await.unwrap();
    let report = verify(&world, &rewritten, &*arweave, tenant).await;
    assert_eq!(report.status(), AnchorStatus::Failed);
    assert_eq!(report.mismatched, [1]);

    // A gateway that does not answer checks nothing.
    let down = nodes::arweave_with("http://127.0.0.1:9", Some(nodes::wallet()));
    let report = verify(&world, &*world.audit, &*down, tenant).await;
    assert_eq!(report.status(), AnchorStatus::Unchecked);
}

/// A tenant of its own with anchoring on and credits.
async fn tenant(world: &FakeWorld) -> TenantId {
    let id = TenantId::from_uuid(Uuid::from_u64_pair(nodes::run_nonce(), nodes::run_nonce()));
    let now = world.clock.now();
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        state.tenants.tenants.insert(id, test_tenant(id, now));
    }
    let mut tx = world.uow.begin().await.unwrap();
    let settings = AnchoringSettings {
        tenant: id,
        enabled: true,
        interval_minutes: 60,
        updated_by: None,
        updated_at: Some(now),
    };
    tx.anchoring_settings().put(&settings).await.unwrap();
    let operator = SubjectId::new("operator:cli");
    let credits = Winston::new(1_000_000_000_000);
    tx.credits()
        .grant(id, credits, &operator, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

fn checkpoint(world: &FakeWorld, tenant: TenantId, seq: i64) -> Checkpoint {
    Checkpoint {
        tenant,
        seq,
        entry_hash: nodes::random_bytes(32),
        signature: nodes::random_bytes(64),
        kms_key_id: "rustdrive-audit".into(),
        at: world.clock.now(),
    }
}

/// What the Postgres adapter reads from `audit_checkpoints`; the fake keeps it apart.
async fn newest_checkpoint(world: &FakeWorld, tenant: TenantId, seq: i64) {
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    state.audit_anchors.newest_checkpoints.insert(tenant, seq);
}

async fn anchor_state(world: &FakeWorld, tenant: TenantId) -> Option<AnchorState> {
    let state = world.uow.state().await;
    state
        .audit_anchors
        .anchors
        .get(&(tenant, 1))
        .map(|a| a.state)
}

async fn verify(
    world: &FakeWorld,
    log: &dyn rustdrive_application::ports::AuditLog,
    arweave: &dyn ArweavePort,
    tenant: TenantId,
) -> AnchorReport {
    let step = anchor_step(&*world.uow, log, Some(arweave), tenant, Some(true));
    step.await.unwrap().unwrap()
}

/// arlocal indexes a mined bundle's items shortly after mining: verification is retried until
/// `done`.
async fn eventually(
    world: &FakeWorld,
    log: &dyn rustdrive_application::ports::AuditLog,
    arweave: &dyn ArweavePort,
    tenant: TenantId,
    done: impl Fn(&AnchorReport) -> bool,
) -> AnchorReport {
    for _ in 0..50 {
        let report = verify(world, log, arweave, tenant).await;
        if done(&report) {
            return report;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("verification never found the anchor");
}
