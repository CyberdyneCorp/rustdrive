//! Checkpoint anchors on Arweave (phase 6, decisions C13 and C14): what an anchor holds and how
//! verification checks it.
//!
//! An anchor is a small JSON data item, `{tenant, seq, headHash, signature, kmsKeyId, at}` of
//! one signed checkpoint, tagged `App-Name: Rustdrive`, `Type: audit-checkpoint`, `Tenant` and
//! `Seq` and signed by the installation wallet. It carries no entry content: no actor, target
//! or payload.
//!
//! Verification discovers anchors on the gateway by GraphQL (those tags and the installation
//! wallet as owner), never from `audit_anchors`, so deleting local rows cannot hide them. Each
//! anchor found must equal the anchor of the local checkpoint of its `Seq`: a rewritten or
//! deleted checkpoint is `mismatched`. A checkpoint anchored and confirmed locally that the
//! gateway does not return is `missing`. A gateway that cannot be reached, or an installation
//! without a wallet address, makes the report `unchecked`: nothing passed and nothing failed,
//! which the CLI turns into exit status 3. A gateway that fails part-way still fails the report
//! when an anchor compared before the error mismatched.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use rustdrive_domain::{TenantId, Timestamp};
use serde_json::{Value, json};
use time::UtcOffset;
use time::format_description::well_known::Rfc3339;

use crate::error::AppError;
use crate::ports::arweave::{ItemQuery, ItemRef, Tag};
use crate::ports::audit_log::Checkpoint;
use crate::ports::{ArweavePort, AuditLog};

/// `App-Name` of every Rustdrive item.
pub const APP_NAME: &str = "Rustdrive";
/// `Type` of a checkpoint anchor.
pub const ANCHOR_TYPE: &str = "audit-checkpoint";
/// The sequence reported for an anchor whose `Seq` tag is not a sequence number.
pub const UNKNOWN_SEQ: i64 = 0;

/// What the anchor step of `audit verify` found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnchorReport {
    /// Anchors found on the gateway and compared with their local checkpoint.
    pub checked: u64,
    /// Checkpoint sequence numbers whose anchor does not match the local checkpoint.
    pub mismatched: Vec<i64>,
    /// Checkpoints anchored locally (confirmed) that the gateway does not return.
    pub missing: Vec<i64>,
    /// The gateway could not be reached: nothing was checked, and nothing passed.
    pub unchecked: bool,
}

/// The status `POST /v1/admin/audit/verify` reports for the anchor step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorStatus {
    Ok,
    Failed,
    Unchecked,
}

impl AnchorStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AnchorStatus::Ok => "ok",
            AnchorStatus::Failed => "failed",
            AnchorStatus::Unchecked => "unchecked",
        }
    }
}

impl AnchorReport {
    /// Nothing could be checked.
    pub fn unreachable() -> Self {
        Self {
            unchecked: true,
            ..Self::default()
        }
    }

    /// `unchecked` wins: an unreachable gateway is never reported as a pass or a failure.
    pub fn status(&self) -> AnchorStatus {
        if self.unchecked {
            AnchorStatus::Unchecked
        } else if self.mismatched.is_empty() && self.missing.is_empty() {
            AnchorStatus::Ok
        } else {
            AnchorStatus::Failed
        }
    }
}

/// The tags verification finds `tenant`'s anchors by (with the installation wallet as owner).
pub fn discovery_tags(tenant: TenantId) -> Vec<Tag> {
    vec![
        Tag::new("App-Name", APP_NAME),
        Tag::new("Type", ANCHOR_TYPE),
        Tag::new("Tenant", tenant.to_string()),
    ]
}

/// The tags of the anchor of `tenant`'s checkpoint `seq`.
pub fn anchor_tags(tenant: TenantId, seq: i64) -> Vec<Tag> {
    let mut tags = vec![Tag::new("Content-Type", "application/json")];
    tags.extend(discovery_tags(tenant));
    tags.push(Tag::new("Seq", seq.to_string()));
    tags
}

/// The data of `checkpoint`'s anchor: its head hash and signature (hex), key, sequence, tenant
/// and time; nothing from the entries.
pub fn anchor_body(checkpoint: &Checkpoint) -> Result<Bytes, AppError> {
    Ok(Bytes::from(anchor_value(checkpoint)?.to_string()))
}

fn anchor_value(checkpoint: &Checkpoint) -> Result<Value, AppError> {
    let at = rfc3339(checkpoint.at)?;
    Ok(json!({
        "tenant": checkpoint.tenant.to_string(),
        "seq": checkpoint.seq,
        "headHash": hex(&checkpoint.entry_hash),
        "signature": hex(&checkpoint.signature),
        "kmsKeyId": checkpoint.kms_key_id,
        "at": at,
    }))
}

/// Whether `body`, an anchor fetched from the gateway, is the anchor of `checkpoint`.
fn matches(body: &[u8], checkpoint: &Checkpoint) -> bool {
    let Ok(found) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    anchor_value(checkpoint).is_ok_and(|expected| found == expected)
}

/// Checks `tenant`'s anchors on the gateway against its local checkpoints. `confirmed` lists
/// the checkpoints `audit_anchors` records as confirmed: the gateway must return each of them.
pub async fn verify_anchors(
    arweave: &dyn ArweavePort,
    log: &dyn AuditLog,
    tenant: TenantId,
    confirmed: &[i64],
) -> Result<AnchorReport, AppError> {
    let Some(owner) = arweave.wallet_address() else {
        return Ok(AnchorReport::unreachable());
    };
    let checkpoints: BTreeMap<i64, Checkpoint> = log
        .checkpoints(tenant, 1)
        .await?
        .into_iter()
        .map(|c| (c.seq, c))
        .collect();
    let query = ItemQuery {
        tags: discovery_tags(tenant),
        owner,
        after: None,
    };
    let mut found = Found::default();
    if compare(arweave, query, &checkpoints, &mut found)
        .await
        .is_err()
    {
        return Ok(interrupted(found));
    }
    Ok(AnchorReport {
        checked: found.checked,
        mismatched: found.mismatched.into_iter().collect(),
        missing: confirmed
            .iter()
            .filter(|seq| !found.seen.contains(seq))
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        unchecked: false,
    })
}

/// The report of a comparison the gateway cut short. Mismatches found before are definitive
/// evidence and fail the step; nothing else is concluded (an anchor not seen yet is not
/// `missing`), so without mismatches the step is `unchecked`.
fn interrupted(found: Found) -> AnchorReport {
    if found.mismatched.is_empty() {
        return AnchorReport::unreachable();
    }
    AnchorReport {
        checked: found.checked,
        mismatched: found.mismatched.into_iter().collect(),
        missing: Vec::new(),
        unchecked: false,
    }
}

/// The anchors the gateway returned, compared one by one.
#[derive(Debug, Default)]
struct Found {
    checked: u64,
    mismatched: BTreeSet<i64>,
    seen: BTreeSet<i64>,
}

/// Compares every anchor the gateway returns into `found`; on a gateway error, `found` keeps
/// what was compared before it.
async fn compare(
    arweave: &dyn ArweavePort,
    mut query: ItemQuery,
    checkpoints: &BTreeMap<i64, Checkpoint>,
    found: &mut Found,
) -> Result<(), AppError> {
    loop {
        let page = arweave.query(&query).await?;
        for item in &page.items {
            let seq = seq_of(item);
            let body = arweave.fetch_item(&item.id).await?;
            let matched = seq
                .and_then(|s| checkpoints.get(&s))
                .is_some_and(|c| matches(&body, c));
            let seq = seq.unwrap_or(UNKNOWN_SEQ);
            found.checked += 1;
            found.seen.insert(seq);
            if !matched {
                found.mismatched.insert(seq);
            }
        }
        // A cursor that does not move would loop forever.
        match page.next {
            Some(next) if query.after.as_ref() != Some(&next) => query.after = Some(next),
            _ => return Ok(()),
        }
    }
}

/// The checkpoint sequence an anchor names in its `Seq` tag.
fn seq_of(item: &ItemRef) -> Option<i64> {
    let tag = item.tags.iter().find(|t| t.name == "Seq")?;
    tag.value.parse().ok().filter(|seq| *seq >= 1)
}

fn rfc3339(at: Timestamp) -> Result<String, AppError> {
    at.to_offset(UtcOffset::UTC)
        .format(&Rfc3339)
        .map_err(AppError::internal)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(test)]
mod tests;
