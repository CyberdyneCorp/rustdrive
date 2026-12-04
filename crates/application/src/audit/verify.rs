//! Chain verification: recompute every hash, check every link and checkpoint signature, and
//! report the first sequence number that fails.

use std::collections::{BTreeMap, HashMap};

use ed25519_dalek::{Signature, VerifyingKey};
use rustdrive_domain::TenantId;

use crate::audit::chain::{GENESIS_HASH, checkpoint_message, compute_hash};
use crate::error::AppError;
use crate::ports::audit_log::{AuditEntry, Checkpoint};
use crate::ports::kms::KmsKeyId;
use crate::ports::page::PageRequest;
use crate::ports::{AuditLog, Kms};

/// Entries read per page while verifying.
const PAGE: u16 = 500;

/// The outcome of a verification run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub entries_checked: u64,
    pub checkpoints_checked: u64,
    /// Last sequence that verified.
    pub checked_through: Option<i64>,
    /// First sequence whose hash, link or checkpoint fails; `None` when the chain is intact.
    pub first_failed_seq: Option<i64>,
    pub reason: Option<String>,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.first_failed_seq.is_none()
    }
}

/// A failed check: the sequence it names and why.
struct Failure(i64, String);

/// Verifies `tenant`'s chain from sequence `from` (1 for the whole chain). The entry before
/// `from`, if any, anchors the first link; earlier entries are not re-checked.
pub async fn verify_chain(
    log: &dyn AuditLog,
    kms: &dyn Kms,
    tenant: TenantId,
    from: i64,
) -> Result<VerifyReport, AppError> {
    let from = from.max(1);
    let checkpoints = log.checkpoints(tenant, from).await?;
    let mut verifier = Verifier::new(kms, from, checkpoints);
    let mut page = PageRequest::first(PAGE);
    loop {
        let batch = log.entries(tenant, from - 1, &page).await?;
        for entry in &batch.items {
            if let Err(Failure(seq, reason)) = verifier.check(tenant, entry).await? {
                return Ok(verifier.failed(seq, reason));
            }
        }
        match batch.next {
            Some(cursor) => page = PageRequest::after(cursor, PAGE),
            None => break,
        }
    }
    Ok(verifier.finish())
}

struct Verifier<'a> {
    kms: &'a dyn Kms,
    from: i64,
    /// The next sequence expected.
    expected: i64,
    /// Hash the next entry must link to; `None` while no anchor was seen (start mid-chain).
    prev: Option<Vec<u8>>,
    checkpoints: BTreeMap<i64, Checkpoint>,
    keys: HashMap<String, VerifyingKey>,
    report: VerifyReport,
}

type Checked = Result<Result<(), Failure>, AppError>;

impl<'a> Verifier<'a> {
    fn new(kms: &'a dyn Kms, from: i64, checkpoints: Vec<Checkpoint>) -> Self {
        Self {
            kms,
            from,
            expected: from,
            prev: (from == 1).then(|| GENESIS_HASH.to_vec()),
            checkpoints: checkpoints.into_iter().map(|c| (c.seq, c)).collect(),
            keys: HashMap::new(),
            report: VerifyReport::default(),
        }
    }

    async fn check(&mut self, tenant: TenantId, entry: &AuditEntry) -> Checked {
        if entry.seq < self.from {
            // The anchor: trusted, not counted.
            self.prev = Some(entry.entry_hash.clone());
            return Ok(Ok(()));
        }
        if let Err(failure) = self.check_entry(tenant, entry) {
            return Ok(Err(failure));
        }
        if let Some(checkpoint) = self.checkpoints.remove(&entry.seq) {
            if let Err(failure) = self.check_checkpoint(&checkpoint, entry).await? {
                return Ok(Err(failure));
            }
            self.report.checkpoints_checked += 1;
        }
        self.prev = Some(entry.entry_hash.clone());
        self.expected = entry.seq + 1;
        self.report.entries_checked += 1;
        self.report.checked_through = Some(entry.seq);
        Ok(Ok(()))
    }

    fn check_entry(&self, tenant: TenantId, entry: &AuditEntry) -> Result<(), Failure> {
        if entry.seq != self.expected {
            let missing = self.expected;
            return Err(Failure(missing, format!("entry {missing} is missing")));
        }
        if entry.tenant != tenant {
            return Err(Failure(entry.seq, "entry belongs to another tenant".into()));
        }
        if self.prev.as_ref().is_some_and(|p| *p != entry.prev_hash) {
            let reason = "prev_hash does not match the previous entry's hash";
            return Err(Failure(entry.seq, reason.into()));
        }
        match compute_hash(entry) {
            Ok(hash) if hash == entry.entry_hash => Ok(()),
            _ => Err(Failure(
                entry.seq,
                "entry hash does not match its content".into(),
            )),
        }
    }

    async fn check_checkpoint(&mut self, checkpoint: &Checkpoint, entry: &AuditEntry) -> Checked {
        let seq = checkpoint.seq;
        if checkpoint.entry_hash != entry.entry_hash {
            let reason = "checkpoint hash does not match the entry";
            return Ok(Err(Failure(seq, reason.into())));
        }
        let key = self.key(&checkpoint.kms_key_id).await?;
        let message = checkpoint_message(entry.tenant, seq, &checkpoint.entry_hash);
        let valid = key.is_some_and(|k| signature_valid(&k, &message, &checkpoint.signature));
        if valid {
            Ok(Ok(()))
        } else {
            let reason = "checkpoint signature does not verify";
            Ok(Err(Failure(seq, reason.into())))
        }
    }

    /// The Ed25519 public key named `id`, from the KMS once per run; `None` if malformed.
    async fn key(&mut self, id: &str) -> Result<Option<VerifyingKey>, AppError> {
        if let Some(key) = self.keys.get(id) {
            return Ok(Some(*key));
        }
        let bytes = self.kms.public_key(&KmsKeyId(id.to_owned())).await?;
        let Some(key) = parse_public_key(&bytes) else {
            return Ok(None);
        };
        self.keys.insert(id.to_owned(), key);
        Ok(Some(key))
    }

    fn failed(mut self, seq: i64, reason: String) -> VerifyReport {
        self.report.first_failed_seq = Some(seq);
        self.report.reason = Some(reason);
        self.report
    }

    /// After the last entry: a checkpoint beyond it means entries were removed.
    fn finish(self) -> VerifyReport {
        let orphan = self.checkpoints.keys().next().copied();
        match orphan {
            Some(seq) => {
                let missing = self.expected;
                self.failed(
                    missing,
                    format!("checkpoint {seq} signs entries that are missing from {missing}"),
                )
            }
            None => self.report,
        }
    }
}

fn parse_public_key(bytes: &[u8]) -> Option<VerifyingKey> {
    let bytes: &[u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(bytes).ok()
}

fn signature_valid(key: &VerifyingKey, message: &[u8], signature: &[u8]) -> bool {
    Signature::from_slice(signature).is_ok_and(|s| key.verify_strict(message, &s).is_ok())
}
