//! Chain verification: recompute every hash, check every link and checkpoint signature,
//! require checkpoint coverage, and report the first sequence number that fails.
//!
//! Hashes alone expose an edit only to someone who knows the original hashes: whoever can
//! disable the append-only triggers (the table owner, a superuser) can also rehash the chain
//! from the edited entry onward. Signed checkpoints are what such a rewrite cannot forge, so
//! verification also fails when the newest entries lack one for longer than the writer's
//! checkpoint policy allows; deleting the checkpoints after an edit is then detected too.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use ed25519_dalek::{Signature, VerifyingKey};
use rustdrive_domain::{TenantId, Timestamp};

use crate::audit::chain::{GENESIS_HASH, checkpoint_message, compute_hash};
use crate::audit::checkpoint::CheckpointPolicy;
use crate::audit::writer::DEFAULT_BATCH;
use crate::error::AppError;
use crate::ports::audit_log::{AuditEntry, Checkpoint};
use crate::ports::kms::KmsKeyId;
use crate::ports::page::PageRequest;
use crate::ports::{AuditLog, Kms};

/// Entries read per page while verifying.
const PAGE: u16 = 500;

/// Slack on top of the checkpoint interval before an unsigned entry counts as uncovered: it
/// absorbs the writer's poll interval and a leader handover.
pub const UNSIGNED_AGE_GRACE: Duration = Duration::from_secs(300);

/// The signing key id of the default configuration (`kms.signing_key_id`).
pub const DEFAULT_SIGNING_KEY: &str = "rustdrive-audit";

/// What a chain must satisfy beyond its hashes: checkpoint coverage and trusted keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyPolicy {
    /// Most entries a chain may have after its newest checkpoint.
    pub max_unsigned_entries: u64,
    /// Oldest an entry may be (by its `at`) without a checkpoint at or after it.
    pub max_unsigned_age: Duration,
    /// Key ids whose checkpoints are trusted: the current `kms.signing_key_id` and retired
    /// ones. A checkpoint naming any other key fails, and that key is never looked up.
    pub signing_keys: BTreeSet<String>,
}

impl VerifyPolicy {
    /// The bounds a writer with `checkpoints` and `batch` keeps: it signs due heads after every
    /// batch, so at most `every_entries + batch` entries are ever unsigned.
    pub fn for_writer(
        checkpoints: CheckpointPolicy,
        batch: u16,
        signing_keys: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            max_unsigned_entries: checkpoints.every_entries.max(1) + u64::from(batch.max(1)),
            max_unsigned_age: checkpoints.every + UNSIGNED_AGE_GRACE,
            signing_keys: signing_keys.into_iter().collect(),
        }
    }
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self::for_writer(
            CheckpointPolicy::default(),
            DEFAULT_BATCH,
            [DEFAULT_SIGNING_KEY.to_owned()],
        )
    }
}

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
    /// The anchor step (phase 6, decision C14); `None` when it did not run.
    pub anchors: Option<super::anchors::AnchorReport>,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.first_failed_seq.is_none()
    }
}

/// A failed check: the sequence it names and why.
struct Failure(i64, String);

/// Verifies `tenant`'s chain from sequence `from` (1 for the whole chain) as of `now`. The
/// entry before `from`, if any, anchors the first link, and the newest checkpoint before
/// `from` counts as coverage; earlier entries and checkpoints are not re-checked.
pub async fn verify_chain(
    log: &dyn AuditLog,
    kms: &dyn Kms,
    policy: &VerifyPolicy,
    tenant: TenantId,
    from: i64,
    now: Timestamp,
) -> Result<VerifyReport, AppError> {
    let from = from.max(1);
    let checkpoints = log.checkpoints(tenant, 1).await?;
    let mut verifier = Verifier::new(kms, policy, from, now, checkpoints);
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
    policy: &'a VerifyPolicy,
    now: Timestamp,
    from: i64,
    /// The next sequence expected.
    expected: i64,
    /// Hash the next entry must link to; `None` while no anchor was seen (start mid-chain).
    prev: Option<Vec<u8>>,
    checkpoints: BTreeMap<i64, Checkpoint>,
    /// Sequence of the newest checkpoint seen (0 for none).
    covered_through: i64,
    /// The oldest checked entry after `covered_through`: its sequence and time.
    first_unsigned: Option<(i64, Timestamp)>,
    keys: HashMap<String, VerifyingKey>,
    report: VerifyReport,
}

type Checked = Result<Result<(), Failure>, AppError>;

impl<'a> Verifier<'a> {
    fn new(
        kms: &'a dyn Kms,
        policy: &'a VerifyPolicy,
        from: i64,
        now: Timestamp,
        checkpoints: Vec<Checkpoint>,
    ) -> Self {
        let (earlier, checked): (Vec<_>, Vec<_>) =
            checkpoints.into_iter().partition(|c| c.seq < from);
        Self {
            kms,
            policy,
            now,
            from,
            expected: from,
            prev: (from == 1).then(|| GENESIS_HASH.to_vec()),
            checkpoints: checked.into_iter().map(|c| (c.seq, c)).collect(),
            covered_through: earlier.iter().map(|c| c.seq).max().unwrap_or(0),
            first_unsigned: None,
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
        match self.checkpoints.remove(&entry.seq) {
            Some(checkpoint) => {
                if let Err(failure) = self.check_checkpoint(&checkpoint, entry).await? {
                    return Ok(Err(failure));
                }
                self.report.checkpoints_checked += 1;
                self.covered_through = entry.seq;
                self.first_unsigned = None;
            }
            None => {
                self.first_unsigned.get_or_insert((entry.seq, entry.at));
            }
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
        if !self.policy.signing_keys.contains(&checkpoint.kms_key_id) {
            let reason = format!(
                "checkpoint is signed with key `{}`, which is not an accepted signing key",
                checkpoint.kms_key_id
            );
            return Ok(Err(Failure(seq, reason)));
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

    /// After the last entry: a checkpoint beyond it means entries were removed, and the
    /// newest entries must be covered by a checkpoint as the policy requires.
    fn finish(self) -> VerifyReport {
        let failure = self.orphan_checkpoint().or_else(|| self.uncovered());
        match failure {
            Some(Failure(seq, reason)) => self.failed(seq, reason),
            None => self.report,
        }
    }

    fn orphan_checkpoint(&self) -> Option<Failure> {
        let seq = *self.checkpoints.keys().next()?;
        let missing = self.expected;
        let reason = format!("checkpoint {seq} signs entries that are missing from {missing}");
        Some(Failure(missing, reason))
    }

    /// Too many entries, or too old an entry, after the newest checkpoint: checkpoints were
    /// removed (to hide a rewrite) or the writer stopped signing.
    fn uncovered(&self) -> Option<Failure> {
        let head = self.expected - 1;
        let unsigned = u64::try_from(head - self.covered_through).unwrap_or(0);
        let first = self.covered_through + 1;
        let most = self.policy.max_unsigned_entries;
        if unsigned > most {
            let reason = format!(
                "{unsigned} entries from seq {first} have no signed checkpoint (at most {most} may)"
            );
            return Some(Failure(first, reason));
        }
        let (seq, at) = self.first_unsigned?;
        let limit = self.policy.max_unsigned_age;
        (self.now - at > limit).then(|| {
            let reason = format!(
                "entry {seq} is older than {}s and no signed checkpoint covers it",
                limit.as_secs()
            );
            Failure(seq, reason)
        })
    }
}

fn parse_public_key(bytes: &[u8]) -> Option<VerifyingKey> {
    let bytes: &[u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(bytes).ok()
}

fn signature_valid(key: &VerifyingKey, message: &[u8], signature: &[u8]) -> bool {
    Signature::from_slice(signature).is_ok_and(|s| key.verify_strict(message, &s).is_ok())
}
