//! Signed checkpoints: the chain head of a tenant, signed with an Ed25519 key held by the KMS.

use std::time::Duration;

use rustdrive_domain::Timestamp;

use crate::audit::chain::checkpoint_message;
use crate::error::AppError;
use crate::ports::audit_log::{Checkpoint, UnsignedHead};
use crate::ports::kms::KmsKeyId;
use crate::ports::{AuditLog, Kms};

/// When a tenant's head gets signed: after `every_entries` new entries, or once the oldest
/// unsigned entry is `every` old, whichever comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointPolicy {
    pub every_entries: u64,
    pub every: Duration,
}

impl Default for CheckpointPolicy {
    fn default() -> Self {
        Self {
            every_entries: 1000,
            every: Duration::from_secs(300),
        }
    }
}

impl CheckpointPolicy {
    pub fn is_due(&self, unsigned: &UnsignedHead, now: Timestamp) -> bool {
        let new_entries = u64::try_from(unsigned.head.seq - unsigned.signed_seq).unwrap_or(0);
        new_entries >= self.every_entries.max(1) || now - unsigned.oldest_unsigned_at >= self.every
    }
}

/// Signs every tenant head that `policy` says is due. Returns how many were signed.
pub async fn sign_due_heads(
    log: &dyn AuditLog,
    kms: &dyn Kms,
    key: &KmsKeyId,
    policy: CheckpointPolicy,
    now: Timestamp,
) -> Result<usize, AppError> {
    let mut signed = 0;
    for unsigned in log.unsigned_heads().await? {
        if policy.is_due(&unsigned, now) {
            sign_head(log, kms, key, &unsigned, now).await?;
            signed += 1;
        }
    }
    Ok(signed)
}

/// Signs and stores one checkpoint of `unsigned.head`.
pub async fn sign_head(
    log: &dyn AuditLog,
    kms: &dyn Kms,
    key: &KmsKeyId,
    unsigned: &UnsignedHead,
    now: Timestamp,
) -> Result<Checkpoint, AppError> {
    let head = &unsigned.head;
    let message = checkpoint_message(unsigned.tenant, head.seq, &head.hash);
    let checkpoint = Checkpoint {
        tenant: unsigned.tenant,
        seq: head.seq,
        entry_hash: head.hash.clone(),
        signature: kms.sign(key, &message).await?,
        kms_key_id: key.0.clone(),
        at: now,
    };
    log.add_checkpoint(&checkpoint).await?;
    Ok(checkpoint)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::TenantId;
    use uuid::Uuid;

    use super::*;
    use crate::ports::audit_log::ChainHead;

    fn unsigned(seq: i64, signed_seq: i64, age: Duration, now: Timestamp) -> UnsignedHead {
        UnsignedHead {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            head: ChainHead {
                seq,
                hash: vec![0; 32],
            },
            signed_seq,
            oldest_unsigned_at: now - age,
        }
    }

    #[test]
    fn due_after_enough_entries_or_enough_time() {
        let now = time::macros::datetime!(2026-12-04 12:00 UTC);
        let policy = CheckpointPolicy {
            every_entries: 10,
            every: Duration::from_secs(60),
        };
        assert!(!policy.is_due(&unsigned(9, 0, Duration::from_secs(59), now), now));
        assert!(policy.is_due(&unsigned(10, 0, Duration::ZERO, now), now));
        assert!(policy.is_due(&unsigned(25, 15, Duration::ZERO, now), now));
        assert!(policy.is_due(&unsigned(1, 0, Duration::from_secs(60), now), now));
    }
}
