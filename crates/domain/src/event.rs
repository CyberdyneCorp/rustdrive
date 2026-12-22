//! Events: one row per state change, written in the same transaction as the change (D9).
//!
//! The change feed, audit log, webhooks and cache invalidation all read them. Events carry IDs
//! and changed fields, never file content.

use std::fmt;

use serde_json::{Map, Value};

use crate::Timestamp;
use crate::ids::{DriveId, NodeId, SubjectId, TenantId};
use crate::node::Node;

/// Position of an event in the global log (`events.seq`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventSeq(pub i64);

impl fmt::Display for EventSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Who may see an event in the change feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedVisibility {
    /// Callers who can read the event's node (or drive) at read time.
    Readers,
    /// Only the actor: stars are private per user.
    Actor,
    /// Never in the feed (denials, keys, admin actions); audit only.
    Hidden,
    /// Storage-quota levels (Q14): principals of the tenant holding `drive.admin.quotas`, and
    /// the user a user-scope event names. They belong to no node.
    Quota,
}

macro_rules! event_kinds {
    ($($variant:ident => $name:literal, $visibility:ident, $audited:literal;)*) => {
        /// Every event kind phases 1 to 8 write. The wire name is stable.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum EventKind {
            $($variant,)*
        }

        impl EventKind {
            pub const ALL: &'static [EventKind] = &[$(EventKind::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(EventKind::$variant => $name,)*
                }
            }

            pub fn feed_visibility(self) -> FeedVisibility {
                match self {
                    $(EventKind::$variant => FeedVisibility::$visibility,)*
                }
            }

            /// Kinds that always produce an audit entry. Other events are audited when the use
            /// case flags them (for example a confidential-flag change on `file.updated`).
            pub fn always_audited(self) -> bool {
                match self {
                    $(EventKind::$variant => $audited,)*
                }
            }

            pub fn parse(name: &str) -> Option<EventKind> {
                Self::ALL.iter().copied().find(|k| k.as_str() == name)
            }
        }
    };
}

event_kinds! {
    FileCreated => "file.created", Readers, false;
    FileUpdated => "file.updated", Readers, false;
    FileMoved => "file.moved", Readers, false;
    FileRenamed => "file.renamed", Readers, false;
    FileTrashed => "file.trashed", Readers, false;
    FileRestored => "file.restored", Readers, false;
    FileDeleted => "file.deleted", Readers, true;
    FileStarred => "file.starred", Actor, false;
    FileUnstarred => "file.unstarred", Actor, false;
    VersionCreated => "version.created", Readers, false;
    VersionUpdated => "version.updated", Readers, false;
    VersionDeleted => "version.deleted", Readers, true;
    TrashEmptied => "trash.emptied", Readers, true;
    DriveCreated => "drive.created", Readers, false;
    DriveUpdated => "drive.updated", Readers, false;
    DriveMemberAdded => "drive.member_added", Readers, true;
    DriveMemberRemoved => "drive.member_removed", Readers, true;
    TenantCreated => "tenant.created", Hidden, true;
    KeyRotationStarted => "key.rotation_started", Hidden, true;
    KeyRotated => "key.rotated", Hidden, true;
    KeyDekShredded => "key.dek_shredded", Hidden, true;
    KeyKekShredded => "key.kek_shredded", Hidden, true;
    JobRequeued => "admin.job_requeued", Hidden, true;
    AuditVerified => "admin.audit_verified", Hidden, true;
    AuditExported => "admin.audit_exported", Hidden, true;
    AuthzDenied => "authz.denied", Hidden, true;
    PermissionAdded => "permission.added", Readers, true;
    PermissionRemoved => "permission.removed", Readers, true;
    // Groups (decision B5): administered by tenant admins, never in the change feed.
    GroupCreated => "group.created", Hidden, true;
    GroupDeleted => "group.deleted", Hidden, true;
    GroupMemberAdded => "group.member_added", Hidden, true;
    GroupMemberRemoved => "group.member_removed", Hidden, true;
    LinkCreated => "link.created", Readers, true;
    LinkRevoked => "link.revoked", Readers, true;
    // A file served through a share link: the per-download audit entry (link, node, client IP).
    LinkDownloaded => "link.downloaded", Hidden, true;
    FileRequestCreated => "file_request.created", Readers, true;
    FileRequestUpdated => "file_request.updated", Readers, true;
    FileRequestClosed => "file_request.closed", Readers, true;
    FileRequestDeleted => "file_request.deleted", Readers, true;
    FileRequestUploadReceived => "file_request.upload_received", Readers, false;
    // Relationship batches reached the ReBAC graph after the domain change's own event, so
    // other nodes drop their cached decisions again (decision B7).
    RelationshipsDelivered => "relationships.delivered", Hidden, false;
    // A quarantined upload the virus scan flagged, deleted before anyone could see it.
    FileInfected => "file.infected", Hidden, true;
    // A quarantined upload never scanned in time (scanner down, unscannable content), deleted
    // by the quarantine sweep before anyone could see it.
    FileQuarantineExpired => "file.quarantine_expired", Hidden, true;
    // Phase 3 (decision C6). Events name nodes, namespaces, keys and users, never bodies or
    // metadata values. Label attach, detach and deletion are `metadata.updated` of the virtual
    // namespace `system.labels`.
    MetadataUpdated => "metadata.updated", Readers, false;
    AnnotationCreated => "annotation.created", Readers, false;
    AnnotationUpdated => "annotation.updated", Readers, false;
    AnnotationResolved => "annotation.resolved", Readers, false;
    AnnotationReopened => "annotation.reopened", Readers, false;
    AnnotationDeleted => "annotation.deleted", Readers, true;
    CommentCreated => "comment.created", Readers, false;
    CommentUpdated => "comment.updated", Readers, false;
    CommentDeleted => "comment.deleted", Readers, true;
    CommentResolved => "comment.resolved", Readers, false;
    CommentReopened => "comment.reopened", Readers, false;
    MetadataSchemaRegistered => "metadata_schema.registered", Hidden, true;
    LabelCreated => "label.created", Hidden, true;
    LabelUpdated => "label.updated", Hidden, true;
    LabelDeleted => "label.deleted", Hidden, true;
    // Phase 4a (decision C15 of D-4a.6): credential and bucket-alias changes are audited and
    // never in the change feed.
    AccessKeyCreated => "access_key.created", Hidden, true;
    AccessKeyRevoked => "access_key.revoked", Hidden, true;
    BucketAliasCreated => "bucket_alias.created", Hidden, true;
    BucketAliasDeleted => "bucket_alias.deleted", Hidden, true;
    // Phase 4b (C5): an MCP tool call outside the token's scopes. Names the tool, the scope it
    // needs and the reason; nothing else ran.
    McpToolDenied => "mcp.tool_denied", Hidden, true;
    // Phase 5 (C12): webhook, egress and hook administration is audited and never in the
    // feed; an update carries `changes` of what it changed. Hook runs are in the feed for
    // readers of the file (or, for a rejected new file, of its target folder, with `name`)
    // and name binding, component, version, trigger, outcome and reason, never hook output.
    WebhookCreated => "webhook.created", Hidden, true;
    WebhookUpdated => "webhook.updated", Hidden, true;
    WebhookDeleted => "webhook.deleted", Hidden, true;
    WebhookDisabled => "webhook.disabled", Hidden, true;
    WebhookReplayed => "webhook.replayed", Hidden, true;
    TenantEgressUpdated => "tenant.egress_updated", Hidden, true;
    HookUploaded => "hook.uploaded", Hidden, true;
    HookBindingCreated => "hook_binding.created", Hidden, true;
    HookBindingUpdated => "hook_binding.updated", Hidden, true;
    HookBindingDeleted => "hook_binding.deleted", Hidden, true;
    HookCompleted => "hook.completed", Readers, false;
    HookFailed => "hook.failed", Readers, false;
    // Phase 6 (C4): pins and archives are in the feed for readers of the file, site changes for
    // readers of the folder; settings and credit grants are audited and hidden. Events never
    // carry file content, plaintext hashes or wallet data. Checkpoint anchors write no event.
    IpfsPinRequested => "ipfs.pin_requested", Readers, true;
    IpfsPinned => "ipfs.pinned", Readers, true;
    IpfsPinFailed => "ipfs.pin_failed", Readers, false;
    IpfsUnpinned => "ipfs.unpinned", Readers, true;
    ArweaveArchiveRequested => "arweave.archive_requested", Readers, true;
    ArweaveConfirmed => "arweave.confirmed", Readers, true;
    ArweaveFailed => "arweave.failed", Readers, true;
    SitePublished => "site.published", Readers, true;
    SiteUnpublished => "site.unpublished", Readers, true;
    SitePublishFailed => "site.publish_failed", Readers, true;
    TenantRemotePinningUpdated => "tenant.remote_pinning_updated", Hidden, true;
    AuditAnchoringUpdated => "audit.anchoring_updated", Hidden, true;
    CreditsGranted => "credits.granted", Hidden, true;
    // Phase 7 (S14): the periodic `audit.verify` singleton found a tenant's chain broken. Names
    // the tenant's failing sequence and the reason; never in the feed.
    AuditVerifyFailed => "audit.verify_failed", Hidden, true;
    // Phase 8 (T16): a tenant's move to another shard was cut over. Appended to the tenant's
    // chain on the destination with the source and destination shards and the new placement
    // epoch; never in the feed (no tenant-facing answer names a shard).
    TenantMoved => "tenant.moved", Hidden, true;
    // Quotas and usage metering (Q13, Q14): level changes name the scope, the user of a
    // user-scope event, the levels and the figures, never a file. Plan, override and cap
    // changes are audited and hidden; a reconcile correction is hidden and records counters,
    // not decisions.
    QuotaWarning => "quota.warning", Quota, false;
    QuotaExceeded => "quota.exceeded", Quota, false;
    QuotaCleared => "quota.cleared", Quota, false;
    QuotaPlanChanged => "quota.plan_changed", Hidden, true;
    QuotaOverrideSet => "quota.override_set", Hidden, true;
    QuotaCapSet => "quota.cap_set", Hidden, true;
    UsageCorrected => "usage.corrected", Hidden, false;
    // Retention and legal hold (R3, R6, R9): audited and never in the feed or webhooks, since a
    // hold's existence is confidential. A refusal names the operation and what it was on.
    RetentionPolicyChanged => "retention.policy_changed", Hidden, true;
    RetentionRefused => "retention.refused", Hidden, true;
    LegalHoldPlaced => "legal_hold.placed", Hidden, true;
    LegalHoldChanged => "legal_hold.changed", Hidden, true;
    LegalHoldReleased => "legal_hold.released", Hidden, true;
    // Thumbnails (TH12): an operator's purge, audited and never in the feed or webhooks, which
    // say nothing about thumbnails.
    ThumbnailsPurged => "thumbnails.purged", Hidden, true;
    // AI insights (AI16): a file about to be sent to the model gateway, consent given or
    // withdrawn, insights deleted by a person or an operator. Audited and never in the feed or
    // webhooks, which say nothing about insights.
    AiContentSent => "ai.content_sent", Hidden, true;
    AiConsentChanged => "ai.consent_changed", Hidden, true;
    AiPurged => "ai.purged", Hidden, true;
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An event about to be written. Built with the chained helpers:
/// `NewEvent::new(tenant, EventKind::FileRenamed, Some(actor)).node(&n).change("name", old, new)`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub tenant: TenantId,
    pub drive: Option<DriveId>,
    pub node: Option<NodeId>,
    /// `None` for system actions (jobs, singletons).
    pub actor: Option<SubjectId>,
    pub kind: EventKind,
    /// Changed fields and identifiers; never file content.
    pub payload: Map<String, Value>,
    /// Picked up by the audit writer (decision A3).
    pub audited: bool,
}

impl NewEvent {
    pub fn new(tenant: TenantId, kind: EventKind, actor: Option<SubjectId>) -> Self {
        Self {
            tenant,
            drive: None,
            node: None,
            actor,
            kind,
            payload: Map::new(),
            audited: kind.always_audited(),
        }
    }

    /// Sets the drive and node from `node`.
    #[must_use]
    pub fn node(mut self, node: &Node) -> Self {
        self.drive = Some(node.drive);
        self.node = Some(node.id);
        self
    }

    #[must_use]
    pub fn drive(mut self, drive: DriveId) -> Self {
        self.drive = Some(drive);
        self
    }

    #[must_use]
    pub fn node_id(mut self, node: NodeId) -> Self {
        self.node = Some(node);
        self
    }

    /// Adds `field` to the payload.
    #[must_use]
    pub fn field(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.payload.insert(field.to_owned(), value.into());
        self
    }

    /// Records a changed field as `{"old": .., "new": ..}`.
    #[must_use]
    pub fn change(self, field: &str, old: impl Into<Value>, new: impl Into<Value>) -> Self {
        let mut pair = Map::new();
        pair.insert("old".into(), old.into());
        pair.insert("new".into(), new.into());
        self.field(field, Value::Object(pair))
    }

    /// Flags the event for the audit log even if its kind is not always audited.
    #[must_use]
    pub fn audited(mut self) -> Self {
        self.audited = true;
        self
    }
}

/// A stored event.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub seq: EventSeq,
    pub at: Timestamp,
    pub tenant: TenantId,
    pub drive: Option<DriveId>,
    pub node: Option<NodeId>,
    pub actor: Option<SubjectId>,
    pub kind: EventKind,
    pub payload: Map<String, Value>,
    pub audited: bool,
}

impl Event {
    pub fn stored(seq: EventSeq, at: Timestamp, new: NewEvent) -> Self {
        Self {
            seq,
            at,
            tenant: new.tenant,
            drive: new.drive,
            node: new.node,
            actor: new.actor,
            kind: new.kind,
            payload: new.payload,
            audited: new.audited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::tests::root;

    #[test]
    fn kind_names_are_unique_and_parse_back() {
        let mut names: Vec<_> = EventKind::ALL.iter().map(|k| k.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), EventKind::ALL.len());
        for k in EventKind::ALL {
            assert_eq!(EventKind::parse(k.as_str()), Some(*k));
        }
    }

    #[test]
    fn phase_one_kinds_exist() {
        for name in [
            "file.created",
            "file.updated",
            "file.moved",
            "file.renamed",
            "file.trashed",
            "file.restored",
            "file.deleted",
            "version.created",
        ] {
            assert!(EventKind::parse(name).is_some(), "{name}");
        }
    }

    #[test]
    fn phase_two_kinds_are_in_the_feed_and_sharing_changes_are_audited() {
        for name in [
            "permission.added",
            "permission.removed",
            "link.created",
            "link.revoked",
            "file_request.created",
            "file_request.updated",
            "file_request.closed",
            "file_request.deleted",
            "file_request.upload_received",
        ] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Readers, "{name}");
        }
        assert!(EventKind::PermissionAdded.always_audited());
        assert!(EventKind::LinkRevoked.always_audited());
        assert!(!EventKind::FileRequestUploadReceived.always_audited());
        assert!(EventKind::FileRequestUpdated.always_audited());
        assert!(EventKind::FileRequestDeleted.always_audited());
    }

    #[test]
    fn denials_are_audited_and_never_in_the_feed() {
        let k = EventKind::AuthzDenied;
        assert!(k.always_audited());
        assert_eq!(k.feed_visibility(), FeedVisibility::Hidden);
        assert_eq!(
            EventKind::FileStarred.feed_visibility(),
            FeedVisibility::Actor
        );
    }

    #[test]
    fn link_downloads_are_audited_and_never_in_the_feed() {
        let k = EventKind::LinkDownloaded;
        assert_eq!(EventKind::parse("link.downloaded"), Some(k));
        assert!(k.always_audited());
        assert_eq!(k.feed_visibility(), FeedVisibility::Hidden);
    }

    #[test]
    fn deleted_quarantined_uploads_are_audited_and_never_in_the_feed() {
        for (k, name) in [
            (EventKind::FileInfected, "file.infected"),
            (EventKind::FileQuarantineExpired, "file.quarantine_expired"),
        ] {
            assert_eq!(EventKind::parse(name), Some(k));
            assert!(k.always_audited());
            assert_eq!(k.feed_visibility(), FeedVisibility::Hidden);
        }
    }

    #[test]
    fn phase_three_kinds_follow_decision_c6() {
        let feed = [
            ("metadata.updated", false),
            ("annotation.created", false),
            ("annotation.updated", false),
            ("annotation.resolved", false),
            ("annotation.reopened", false),
            ("annotation.deleted", true),
            ("comment.created", false),
            ("comment.updated", false),
            ("comment.deleted", true),
            ("comment.resolved", false),
            ("comment.reopened", false),
        ];
        for (name, audited) in feed {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Readers, "{name}");
            assert_eq!(kind.always_audited(), audited, "{name}");
        }
        for name in [
            "metadata_schema.registered",
            "label.created",
            "label.updated",
            "label.deleted",
        ] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn phase_four_a_kinds_are_audited_and_hidden() {
        for name in [
            "access_key.created",
            "access_key.revoked",
            "bucket_alias.created",
            "bucket_alias.deleted",
        ] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn mcp_denials_are_audited_and_never_in_the_feed() {
        let k = EventKind::McpToolDenied;
        assert_eq!(EventKind::parse("mcp.tool_denied"), Some(k));
        assert!(k.always_audited());
        assert_eq!(k.feed_visibility(), FeedVisibility::Hidden);
    }

    #[test]
    fn phase_five_kinds_follow_decision_c12() {
        for name in [
            "webhook.created",
            "webhook.updated",
            "webhook.deleted",
            "webhook.disabled",
            "webhook.replayed",
            "tenant.egress_updated",
            "hook.uploaded",
            "hook_binding.created",
            "hook_binding.updated",
            "hook_binding.deleted",
        ] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
        for name in ["hook.completed", "hook.failed"] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Readers, "{name}");
            assert!(!kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn phase_six_kinds_follow_decision_c4() {
        let feed = [
            ("ipfs.pin_requested", true),
            ("ipfs.pinned", true),
            ("ipfs.pin_failed", false),
            ("ipfs.unpinned", true),
            ("arweave.archive_requested", true),
            ("arweave.confirmed", true),
            ("arweave.failed", true),
            ("site.published", true),
            ("site.unpublished", true),
            ("site.publish_failed", true),
        ];
        for (name, audited) in feed {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Readers, "{name}");
            assert_eq!(kind.always_audited(), audited, "{name}");
        }
        for name in [
            "tenant.remote_pinning_updated",
            "audit.anchoring_updated",
            "credits.granted",
        ] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn builder_records_node_and_changes() {
        let n = root();
        let e = NewEvent::new(n.tenant, EventKind::FileRenamed, Some(SubjectId::new("a")))
            .node(&n)
            .change("name", "old", "new");
        assert_eq!((e.drive, e.node), (Some(n.drive), Some(n.id)));
        assert_eq!(e.payload["name"]["new"], "new");
        assert!(!e.audited);
        assert!(e.audited().audited);
    }

    #[test]
    fn tenant_moves_are_audited_and_never_in_the_feed() {
        let kind = EventKind::parse("tenant.moved").unwrap();
        assert_eq!(kind, EventKind::TenantMoved);
        assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden);
        assert!(kind.always_audited());
    }

    #[test]
    fn quota_kinds_follow_decisions_q13_and_q14() {
        for name in ["quota.warning", "quota.exceeded", "quota.cleared"] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.feed_visibility(), FeedVisibility::Quota, "{name}");
            assert!(!kind.always_audited(), "{name}");
        }
        for name in ["quota.plan_changed", "quota.override_set", "quota.cap_set"] {
            let kind = EventKind::parse(name).unwrap();
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
        let corrected = EventKind::parse("usage.corrected").unwrap();
        assert_eq!(corrected, EventKind::UsageCorrected);
        assert_eq!(corrected.feed_visibility(), FeedVisibility::Hidden);
        assert!(!corrected.always_audited());
    }

    #[test]
    fn retention_and_hold_kinds_are_audited_and_never_in_the_feed() {
        for (kind, name) in [
            (
                EventKind::RetentionPolicyChanged,
                "retention.policy_changed",
            ),
            (EventKind::RetentionRefused, "retention.refused"),
            (EventKind::LegalHoldPlaced, "legal_hold.placed"),
            (EventKind::LegalHoldChanged, "legal_hold.changed"),
            (EventKind::LegalHoldReleased, "legal_hold.released"),
        ] {
            assert_eq!(EventKind::parse(name), Some(kind));
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn a_thumbnail_purge_is_audited_and_never_in_the_feed() {
        let kind = EventKind::parse("thumbnails.purged").unwrap();
        assert_eq!(kind, EventKind::ThumbnailsPurged);
        assert_eq!(kind.as_str(), "thumbnails.purged");
        assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden);
        assert!(kind.always_audited());
    }

    #[test]
    fn ai_kinds_are_audited_and_never_in_the_feed() {
        let cases = [
            (EventKind::AiContentSent, "ai.content_sent"),
            (EventKind::AiConsentChanged, "ai.consent_changed"),
            (EventKind::AiPurged, "ai.purged"),
        ];
        let known = EventKind::ALL
            .iter()
            .filter(|k| k.as_str().starts_with("ai."));
        assert_eq!(known.count(), cases.len());
        for (kind, name) in cases {
            assert_eq!(EventKind::parse(name), Some(kind));
            assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden, "{name}");
            assert!(kind.always_audited(), "{name}");
        }
    }

    #[test]
    fn audit_verify_failures_are_audited_and_never_in_the_feed() {
        let kind = EventKind::parse("audit.verify_failed").unwrap();
        assert_eq!(kind, EventKind::AuditVerifyFailed);
        assert_eq!(kind.feed_visibility(), FeedVisibility::Hidden);
        assert!(kind.always_audited());
    }
}
