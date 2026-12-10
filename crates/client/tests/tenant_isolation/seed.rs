//! Tenant-A data no `/v1` operation creates: a dead job and the chained audit log. Written
//! through the ports, so both stacks share it.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::Services;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::FakeSingletonLock;
use rustdrive_application::ports::job_queue::{Claim, KindLimit, NewJob};
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_domain::{JobId, TenantId};
use uuid::Uuid;

/// A kind no other code enqueues, so the claim below takes exactly this job.
const KIND: &str = "isolation.probe";

/// A job of tenant `tenant` in the dead-letter state, after its one attempt failed.
pub(crate) async fn dead_job(s: &Services, tenant: TenantId) -> Uuid {
    let now = s.clock.now();
    let job = NewJob {
        id: JobId::from_uuid(s.ids.next()),
        tenant,
        kind: KIND.to_owned(),
        payload: serde_json::json!({}),
        run_at: now,
        max_attempts: 1,
        dedup_key: None,
    };
    let mut tx = s.uow.begin().await.unwrap();
    let id = tx.jobs().enqueue(&job).await.unwrap();
    tx.commit().await.unwrap();

    let kinds = [KindLimit {
        kind: KIND.to_owned(),
        max_running: 1,
        max_attempts: 1,
    }];
    let claim = Claim {
        worker: "isolation",
        kinds: &kinds,
        now,
        lease_until: now + Duration::from_secs(60),
    };
    let mut tx = s.uow.begin().await.unwrap();
    let claimed = tx.jobs().claim(&claim).await.unwrap().unwrap();
    tx.jobs()
        .fail(claimed.key(), "isolation", "boom", None, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id.as_uuid()
}

/// Entries between two signed checkpoints of A's chain.
const CHECKPOINT_EVERY: u16 = 5;

/// Appends every pending audited event to its tenant's chain, as the singleton writer does,
/// signing a checkpoint every [`CHECKPOINT_EVERY`] entries, so A's chain holds checkpoints.
pub(crate) async fn chain_audit(s: &Services) {
    let writer = AuditWriter::new(
        s.audit.clone(),
        Arc::new(FakeSingletonLock::default()),
        s.kms.clone(),
        s.clock.clone(),
        WriterSettings {
            batch: CHECKPOINT_EVERY,
            checkpoints: CheckpointPolicy {
                every_entries: u64::from(CHECKPOINT_EVERY),
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId("audit".into()),
        },
    );
    let report = writer.tick().await.unwrap();
    assert!(report.appended > 0, "tenant A has audited events");
    while writer.tick().await.unwrap().appended > 0 {}
}
