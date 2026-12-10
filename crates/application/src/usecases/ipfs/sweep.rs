//! The `ipfs.orphan_sweep` singleton (W2-IPFS-PIN, task 2.9; decision C2).
//!
//! Pin rows have no foreign keys, so purging a version (phase 1's purge paths, unchanged)
//! leaves its live pin row behind. Every hour the sweep ends up to [`BATCH`] such rows across
//! tenants the way an unpin request does ([`super::unpin`]): a row with nothing added yet
//! becomes `unpinned` at once, the others `unpinning` with an `ipfs.unpin` job, which releases
//! the node's pin unless another `pinning` or `pinned` row of the tenant names the CID. Live
//! pins of existing versions are untouched. Its events have no actor.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::JobId;

use super::pin::IpfsJobPorts;
use super::unpin::end_pin;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// The singleton that unpins records whose version no longer exists.
pub const NAME: &str = "ipfs.orphan_sweep";

/// Orphans ended per tick. Rows already `unpinning` stay orphans until their job runs, so a
/// tick takes one batch rather than looping until none are left; the repository returns them
/// after the `pinning` and `pinned` orphans, so a backlog of them never hides newer ones.
pub const BATCH: u32 = 500;
/// Pause between two ticks.
const INTERVAL: Duration = Duration::from_hours(1);

/// The `ipfs.orphan_sweep` singleton.
#[derive(Debug, Clone)]
pub struct OrphanSweep {
    ports: IpfsJobPorts,
}

impl OrphanSweep {
    pub fn new(ports: IpfsJobPorts) -> Self {
        Self { ports }
    }
}

#[async_trait]
impl SingletonTask for OrphanSweep {
    fn name(&self) -> &str {
        NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let orphans = tx.ipfs_pins().orphans(BATCH).await?;
        let now = self.ports.clock.now();
        for orphan in orphans {
            // Listed before the tenant's gate lock was taken (phase 8, T5).
            if !tx.gate_tenant(orphan.tenant, false).await? {
                continue;
            }
            let locked = tx
                .ipfs_pins()
                .get_for_update(orphan.tenant, orphan.id)
                .await?;
            if let Some(mut pin) = locked.filter(|p| p.state.is_live()) {
                let job = JobId::from_uuid(self.ports.ids.next());
                end_pin(tx.as_mut(), &mut pin, None, (job, now)).await?;
            }
        }
        tx.commit().await
    }
}
