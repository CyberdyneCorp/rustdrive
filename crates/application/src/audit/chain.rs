//! The hash chain: canonical entry JSON, entry hashes and checkpoint messages.
//!
//! `entry_hash = SHA-256(prev_hash ‖ JCS(entry))`, where `JCS` is RFC 8785 canonical JSON of
//! every entry field except the two hashes. The first entry of a tenant chains to
//! [`GENESIS_HASH`].

use rustdrive_domain::{TenantId, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::UtcOffset;
use time::format_description::well_known::Rfc3339;

use crate::error::AppError;
use crate::ports::audit_log::{AuditEntry, ChainHead, PendingEvent};

/// What the first entry of every tenant chains to: 32 zero bytes.
pub const GENESIS_HASH: [u8; 32] = [0; 32];

/// Domain separation for checkpoint signatures, so a signature over anything else never
/// verifies as a checkpoint.
const CHECKPOINT_CONTEXT: &[u8] = b"rustdrive-audit-checkpoint-v1";

/// The canonical (RFC 8785) JSON of `entry` without its hashes.
pub fn canonical_json(entry: &AuditEntry) -> Result<Vec<u8>, AppError> {
    let doc = json!({
        "tenant": entry.tenant.to_string(),
        "seq": entry.seq,
        "eventSeq": entry.event_seq.0,
        "actor": entry.actor.as_ref().map(|a| a.as_str().to_owned()),
        "action": entry.action,
        "target": entry.target,
        "payload": Value::Object(entry.payload.clone()),
        "at": rfc3339(entry.at)?,
    });
    serde_json_canonicalizer::to_vec(&doc).map_err(AppError::internal)
}

/// `SHA-256(prev_hash ‖ JCS(entry))`.
pub fn compute_hash(entry: &AuditEntry) -> Result<Vec<u8>, AppError> {
    let canonical = canonical_json(entry)?;
    let mut hasher = Sha256::new();
    hasher.update(&entry.prev_hash);
    hasher.update(&canonical);
    Ok(hasher.finalize().to_vec())
}

/// The entry that follows `head` (or starts the chain), derived from `event`, with both
/// hashes filled in.
pub fn next_entry(head: Option<&ChainHead>, event: &PendingEvent) -> Result<AuditEntry, AppError> {
    let (seq, prev_hash) = match head {
        Some(h) => (h.seq + 1, h.hash.clone()),
        None => (1, GENESIS_HASH.to_vec()),
    };
    let mut entry = AuditEntry {
        tenant: event.tenant,
        seq,
        event_seq: event.seq,
        prev_hash,
        entry_hash: Vec::new(),
        actor: event.actor.clone(),
        action: event.kind.clone(),
        target: target_of(event),
        payload: event.payload.clone(),
        at: event.at,
    };
    entry.entry_hash = compute_hash(&entry)?;
    Ok(entry)
}

/// The bytes a checkpoint signs: a context string, the tenant, the sequence and the hash.
pub fn checkpoint_message(tenant: TenantId, seq: i64, entry_hash: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(CHECKPOINT_CONTEXT.len() + 16 + 8 + entry_hash.len());
    message.extend_from_slice(CHECKPOINT_CONTEXT);
    message.extend_from_slice(tenant.as_uuid().as_bytes());
    message.extend_from_slice(&seq.to_be_bytes());
    message.extend_from_slice(entry_hash);
    message
}

/// What the event acted on: its node, else its drive, else the `target_kind`/`target`
/// payload fields that denials carry.
fn target_of(event: &PendingEvent) -> Option<String> {
    if let Some(node) = event.node {
        return Some(format!("node:{node}"));
    }
    if let Some(drive) = event.drive {
        return Some(format!("drive:{drive}"));
    }
    let field = |name: &str| event.payload.get(name).and_then(Value::as_str);
    Some(format!("{}:{}", field("target_kind")?, field("target")?))
}

fn rfc3339(at: Timestamp) -> Result<String, AppError> {
    at.to_offset(UtcOffset::UTC)
        .format(&Rfc3339)
        .map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{DriveId, Event, EventKind, EventSeq, NewEvent, NodeId, SubjectId};
    use uuid::Uuid;

    use super::*;

    fn tenant() -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(0xA))
    }

    fn event(seq: i64, new: NewEvent) -> PendingEvent {
        PendingEvent::from(&Event::stored(
            EventSeq(seq),
            time::macros::datetime!(2026-12-04 12:00:00.123456 UTC),
            new,
        ))
    }

    fn denial() -> NewEvent {
        NewEvent::new(
            tenant(),
            EventKind::AuthzDenied,
            Some(SubjectId::new("mallory")),
        )
        .field("target_kind", "node")
        .field("target", "n-1")
        .field("needed", "read")
    }

    #[test]
    fn canonical_json_sorts_keys_and_has_no_whitespace() {
        let entry = next_entry(None, &event(7, denial())).unwrap();
        let text = String::from_utf8(canonical_json(&entry).unwrap()).unwrap();
        assert_eq!(
            text,
            concat!(
                r#"{"action":"authz.denied","actor":"mallory","at":"2026-12-04T12:00:00.123456Z","#,
                r#""eventSeq":7,"payload":{"needed":"read","target":"n-1","target_kind":"node"},"#,
                r#""seq":1,"target":"node:n-1","tenant":"00000000-0000-0000-0000-00000000000a"}"#
            )
        );
    }

    #[test]
    fn entries_chain_from_genesis() {
        let first = next_entry(None, &event(1, denial())).unwrap();
        assert_eq!(first.seq, 1);
        assert_eq!(first.prev_hash, GENESIS_HASH);
        let head = ChainHead {
            seq: first.seq,
            hash: first.entry_hash.clone(),
        };
        let second = next_entry(Some(&head), &event(2, denial())).unwrap();
        assert_eq!(second.seq, 2);
        assert_eq!(second.prev_hash, first.entry_hash);
        assert_ne!(second.entry_hash, first.entry_hash);
        assert_eq!(compute_hash(&second).unwrap(), second.entry_hash);
    }

    #[test]
    fn the_hash_covers_every_field() {
        let entry = next_entry(None, &event(1, denial())).unwrap();
        let mut edited = entry.clone();
        edited.payload.insert("needed".into(), "manage".into());
        assert_ne!(compute_hash(&edited).unwrap(), entry.entry_hash);
        let mut edited = entry.clone();
        edited.prev_hash = vec![1; 32];
        assert_ne!(compute_hash(&edited).unwrap(), entry.entry_hash);
        let mut edited = entry.clone();
        edited.at += time::Duration::microseconds(1);
        assert_ne!(compute_hash(&edited).unwrap(), entry.entry_hash);
    }

    #[test]
    fn target_prefers_node_then_drive_then_payload() {
        let node = NodeId::from_uuid(Uuid::from_u128(1));
        let drive = DriveId::from_uuid(Uuid::from_u128(2));
        let new = NewEvent::new(tenant(), EventKind::FileDeleted, None);
        let on_node = event(1, new.clone().drive(drive).node_id(node));
        assert_eq!(target_of(&on_node), Some(format!("node:{node}")));
        let on_drive = event(1, new.clone().drive(drive));
        assert_eq!(target_of(&on_drive), Some(format!("drive:{drive}")));
        assert_eq!(target_of(&event(1, new)), None);
    }

    #[test]
    fn an_unknown_kind_is_chained_as_stored() {
        let mut pending = event(1, denial());
        pending.kind = "kind.from_a_newer_node".into();
        let entry = next_entry(None, &pending).unwrap();
        assert_eq!(entry.action, "kind.from_a_newer_node");
        assert_eq!(compute_hash(&entry).unwrap(), entry.entry_hash);
    }

    #[test]
    fn checkpoint_messages_differ_per_tenant_seq_and_hash() {
        let other = TenantId::from_uuid(Uuid::from_u128(0xB));
        let base = checkpoint_message(tenant(), 5, &[1; 32]);
        assert!(base.starts_with(CHECKPOINT_CONTEXT));
        assert_ne!(base, checkpoint_message(other, 5, &[1; 32]));
        assert_ne!(base, checkpoint_message(tenant(), 6, &[1; 32]));
        assert_ne!(base, checkpoint_message(tenant(), 5, &[2; 32]));
    }
}
