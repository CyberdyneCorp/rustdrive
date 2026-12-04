//! KEK rotation: start (or resume) a rotation, and the `keys.rotate` job that re-wraps DEKs.

use async_trait::async_trait;
use rustdrive_domain::{
    Blob, EventKind, JobId, KekState, KekVersion, KeyRotation, NewEvent, RotationState, SubjectId,
    Tenant, TenantId, TenantKek,
};
use serde_json::json;
use uuid::Uuid;

use super::{KeyManager, active_kek, running_rotation, tenant_row};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, NewJob};
use crate::uow::Tx;

/// The job kind that re-wraps a rotation's DEKs.
pub const ROTATE_KIND: &str = "keys.rotate";
/// DEKs re-wrapped per transaction.
pub const DEFAULT_BATCH: u16 = 500;

/// What a rotation step left to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Another batch may be waiting.
    More,
    /// The rotation is finished (completed, failed or aborted), or is not the tenant's running
    /// one.
    Done,
}

/// What [`KeyManager::start_rotation`] found.
enum Resume {
    Resumed(KeyRotation),
    NotRunning { row: Tenant, current: KekVersion },
}

impl KeyManager {
    /// Starts a rotation: the next KEK version becomes active, the current one is retired, and
    /// a `keys.rotate` job is queued in the same transaction. When a rotation is already
    /// running, its job is queued again (unless it is still queued or running) and the running
    /// rotation is returned: this is how an operator resumes one whose job died.
    pub async fn start_rotation(
        &self,
        tenant: TenantId,
        actor: &SubjectId,
    ) -> Result<KeyRotation, AppError> {
        let (row, current) = match self.resume_running(tenant).await? {
            Resume::Resumed(running) => return Ok(running),
            Resume::NotRunning { row, current } => (row, current),
        };
        let next = self.new_kek(&row, current.next()).await?;
        let rotation = KeyRotation {
            id: self.ids.next(),
            tenant,
            from: current,
            to: next.version,
            state: RotationState::Running,
            resume_after: None,
            rewrapped: 0,
            started_by: actor.clone(),
            started_at: self.clock.now(),
            finished_at: None,
            error: None,
        };
        self.commit_start(&next, &rotation).await?;
        self.keys.invalidate(tenant);
        Ok(rotation)
    }

    /// Queues the running rotation's job again, or reads what a new rotation starts from.
    async fn resume_running(&self, tenant: TenantId) -> Result<Resume, AppError> {
        let mut tx = self.uow.begin().await?;
        if let Some(running) = running_rotation(tx.tenants(), tenant).await? {
            tx.jobs().enqueue(&self.rotation_job(&running)).await?;
            tx.commit().await?;
            return Ok(Resume::Resumed(running));
        }
        let row = tenant_row(tx.tenants(), tenant).await?;
        let current = active_kek(tx.tenants(), tenant).await?.version;
        Ok(Resume::NotRunning { row, current })
    }

    /// Retires the current KEK, activates `next`, records `rotation` and queues its job, in one
    /// transaction with an audited `key.rotation_started` event.
    async fn commit_start(&self, next: &TenantKek, rotation: &KeyRotation) -> Result<(), AppError> {
        let (tenant, current) = (rotation.tenant, rotation.from);
        let actor = Some(rotation.started_by.clone());
        let event = NewEvent::new(tenant, EventKind::KeyRotationStarted, actor)
            .field("rotation", rotation.id.to_string())
            .field("from_version", current.0)
            .field("to_version", rotation.to.0);
        let mut tx = self.uow.begin().await?;
        if active_kek(tx.tenants(), tenant).await?.version != current {
            return Err(AppError::conflict("the tenant's KEK changed; try again"));
        }
        tx.tenants()
            .set_kek_state(tenant, current, KekState::Retired)
            .await?;
        // A concurrent rotation inserted this version first: `conflict`.
        tx.tenants().insert_kek(next).await?;
        tx.tenants().insert_rotation(rotation).await?;
        tx.jobs().enqueue(&self.rotation_job(rotation)).await?;
        tx.events().append(&event).await?;
        tx.commit().await
    }

    /// The `keys.rotate` job of `rotation`; one per rotation is queued or running at a time.
    /// It works only on the rotation its payload names, so a job left over from an earlier
    /// rotation (failed by a shred, or finished but not yet acknowledged) never absorbs or
    /// serves a later one.
    fn rotation_job(&self, rotation: &KeyRotation) -> NewJob {
        NewJob {
            id: JobId::from_uuid(self.ids.next()),
            tenant: rotation.tenant,
            kind: ROTATE_KIND.to_owned(),
            payload: json!({ "rotation": rotation.id }),
            run_at: self.clock.now(),
            // The kind's limit (`jobs.max_attempts`) alone bounds the attempts.
            max_attempts: u32::MAX,
            dedup_key: Some(format!("{ROTATE_KIND}:{}", rotation.id)),
        }
    }

    /// Re-wraps one batch of rotation `id` of `tenant` in one transaction and records the
    /// progress; [`Step::Done`] when that rotation is not the tenant's running one.
    ///
    /// Batches walk the tenant's blobs in ID order after `resume_after`. When a pass finds no
    /// more, one more pass starts from the beginning to catch blobs committed behind the cursor
    /// (an upload that began before the rotation wraps its DEK under the old KEK); the
    /// rotation completes when a pass from the beginning finds nothing. A rotation whose target
    /// KEK is no longer active (a KEK shred replaced it) is marked failed.
    pub async fn rotation_step(
        &self,
        tenant: TenantId,
        id: Uuid,
        batch_size: u16,
    ) -> Result<Step, AppError> {
        let mut tx = self.uow.begin().await?;
        let running = running_rotation(tx.tenants(), tenant).await?;
        let Some(mut rotation) = running.filter(|r| r.id == id) else {
            return Ok(Step::Done);
        };
        let target = tx.tenants().kek(tenant, rotation.to).await?;
        if target.is_none_or(|k| k.state != KekState::Active) {
            rotation.error = Some("the target KEK is no longer active (it was shredded)".into());
            return self.finish(tx, rotation, RotationState::Failed).await;
        }
        let batch = tx
            .blobs()
            .needing_rewrap(tenant, rotation.to, rotation.resume_after, batch_size)
            .await?;
        let Some(last) = batch.last().map(|b| b.id) else {
            return self.end_of_pass(tx, rotation).await;
        };
        for blob in &batch {
            if self.rewrap_one(&mut *tx, blob, rotation.to).await? {
                rotation.rewrapped += 1;
            }
        }
        rotation.resume_after = Some(last);
        tx.tenants().update_rotation(&rotation).await?;
        tx.commit().await?;
        Ok(Step::More)
    }

    /// Re-wraps `blob`'s DEK under KEK `to`; `false` if it had nothing to re-wrap. A blob whose
    /// own KEK was shredded is unreadable already: it is marked destroyed instead. Any other
    /// failure names the blob, so the operator can find it in the job's last error.
    async fn rewrap_one(
        &self,
        tx: &mut dyn Tx,
        blob: &Blob,
        to: KekVersion,
    ) -> Result<bool, AppError> {
        let Some(wrapped) = &blob.wrapped_dek else {
            return Ok(false);
        };
        let rewrapped = self
            .keys
            .rewrap_dek(tx.tenants(), blob.tenant, wrapped, blob.kek_version, to)
            .await;
        match rewrapped {
            Ok(dek) => {
                tx.blobs().rewrap(blob.tenant, blob.id, &dek, to).await?;
                Ok(true)
            }
            Err(err) if err.is(ErrorCode::ContentDestroyed) && kek_destroyed(tx, blob).await? => {
                tx.blobs().destroy(blob.tenant, blob.id).await?;
                Ok(false)
            }
            Err(err) => {
                let detail = format!("blob {}: {}", blob.id, err.detail());
                Err(AppError::new(err.code(), detail).with_source(err))
            }
        }
    }

    /// A pass ended: start the final pass from the beginning, or complete.
    async fn end_of_pass(
        &self,
        mut tx: Box<dyn Tx>,
        mut rotation: KeyRotation,
    ) -> Result<Step, AppError> {
        if rotation.resume_after.take().is_some() {
            tx.tenants().update_rotation(&rotation).await?;
            tx.commit().await?;
            return Ok(Step::More);
        }
        self.finish(tx, rotation, RotationState::Completed).await
    }

    /// Records the rotation's end, by the job, with an audited `key.rotated` event (system
    /// actor).
    async fn finish(
        &self,
        tx: Box<dyn Tx>,
        mut rotation: KeyRotation,
        state: RotationState,
    ) -> Result<Step, AppError> {
        rotation.state = state;
        self.record_end(tx, &mut rotation, None).await?;
        Ok(Step::Done)
    }

    /// Marks the tenant's running rotation failed so that another can start; 404 when none is
    /// running. The way out of a rotation whose job keeps failing (a blob whose DEK cannot be
    /// re-wrapped): the keys stay as they are, since the target KEK is already active and the
    /// retired KEKs still unwrap the DEKs not yet re-wrapped. A job still queued for the
    /// rotation then does nothing.
    pub async fn abort_rotation(
        &self,
        tenant: TenantId,
        actor: &SubjectId,
    ) -> Result<KeyRotation, AppError> {
        let mut tx = self.uow.begin().await?;
        let running = running_rotation(tx.tenants(), tenant).await?;
        let mut rotation = running.ok_or_else(AppError::not_found)?;
        rotation.state = RotationState::Failed;
        rotation.error = Some(format!("aborted by {}", actor.as_str()));
        self.record_end(tx, &mut rotation, Some(actor.clone()))
            .await?;
        Ok(rotation)
    }

    /// Stores `rotation`'s end state with an audited `key.rotated` event.
    async fn record_end(
        &self,
        mut tx: Box<dyn Tx>,
        rotation: &mut KeyRotation,
        actor: Option<SubjectId>,
    ) -> Result<(), AppError> {
        rotation.finished_at = Some(self.clock.now());
        tx.tenants().update_rotation(rotation).await?;
        let event = NewEvent::new(rotation.tenant, EventKind::KeyRotated, actor)
            .field("rotation", rotation.id.to_string())
            .field("state", rotation.state.as_str())
            .field("from_version", rotation.from.0)
            .field("to_version", rotation.to.0)
            .field("rewrapped", rotation.rewrapped);
        tx.events().append(&event).await?;
        tx.commit().await?;
        self.keys.invalidate(rotation.tenant);
        Ok(())
    }
}

async fn kek_destroyed(tx: &mut dyn Tx, blob: &Blob) -> Result<bool, AppError> {
    let kek = tx.tenants().kek(blob.tenant, blob.kek_version).await?;
    Ok(kek.is_none_or(|k| k.state == KekState::Destroyed))
}

/// Runs `keys.rotate` jobs: re-wraps batches of the rotation named by the job's payload until it
/// finishes. Idempotent: a rerun (after a crash or a lost lease) continues from the recorded
/// progress, and a run for a rotation that is no longer running does nothing.
#[derive(Debug, Clone)]
pub struct RotationJob {
    keys: KeyManager,
    batch_size: u16,
}

impl RotationJob {
    pub fn new(keys: KeyManager) -> Self {
        Self {
            keys,
            batch_size: DEFAULT_BATCH,
        }
    }

    /// The same job with another batch size (at least 1).
    #[must_use]
    pub fn with_batch_size(mut self, batch_size: u16) -> Self {
        self.batch_size = batch_size.max(1);
        self
    }
}

#[async_trait]
impl JobHandler for RotationJob {
    fn kind(&self) -> &str {
        ROTATE_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let id = job.payload["rotation"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or_else(|| JobError::permanent("the payload names no rotation"))?;
        let (keys, batch) = (&self.keys, self.batch_size);
        while keys.rotation_step(job.tenant, id, batch).await? == Step::More {}
        Ok(())
    }
}
