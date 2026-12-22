//! Domain model: entities, value objects and policies. No I/O.
//!
//! This crate must not depend on any other workspace crate. Every entity carries the
//! [`TenantId`] it belongs to, and every policy is a pure function, so use cases and tests call
//! it without any port.

pub mod access;
pub mod ai_consent;
pub mod annotation;
pub mod arweave;
pub mod blob;
pub mod comment;
pub mod confirmation;
pub mod credential;
pub mod credits;
pub mod drive;
pub mod egress;
pub mod error;
pub mod event;
pub mod file_request;
pub mod group;
pub mod hook;
pub mod ids;
pub mod insight;
pub mod ipfs;
pub mod label;
pub mod legal_hold;
pub mod link;
pub mod lock;
pub mod metadata;
pub mod model_answer;
pub mod name;
pub mod node;
pub mod quota;
pub mod rate;
pub mod rebac;
pub mod retention;
pub mod search;
pub mod shard;
pub mod sharing;
pub mod site;
pub mod tenant;
pub mod thumbnail;
pub mod tree;
pub mod upload;
pub mod version;
pub mod webhook;

pub use access::{Access, InstallPermission, Permission, Role, Scope};
pub use ai_consent::{
    AiConsent, AiProvider, AiProviderId, ConsentState, LAPSED_CONSENT_GRACE, NoticeHash, Withdrawal,
};
pub use annotation::{Anchor, Annotation, AnnotationBody, Resolution, ensure_annotatable};
pub use blob::{Blob, BlobState, Locator};
pub use comment::{Comment, CommentBody, thread_of};
pub use credential::{Credential, CredentialKind, CredentialSecret, KeyId};
pub use drive::{BucketAlias, Drive, DriveKind, DriveMember, DriveRole, DriveSlug};
pub use egress::{BlockClass, EgressAllowlist, HostPattern};
pub use error::{AnchorError, DomainError};
pub use event::{Event, EventKind, EventSeq, FeedVisibility, NewEvent};
pub use file_request::{FileRequest, RequestGone, RequestUpload, UploadLimits, UploadRefused};
pub use group::{Group, GroupMember, GroupSummary, valid_group_name};
pub use hook::{
    HookBinding, HookComponent, HookFilter, HookRunRecord, HookTrigger, RunOutcome, UploadFacts,
    sanitize_reason,
};
pub use ids::{
    AnnotationId, ArchiveId, BlobId, CommentId, DeliveryId, DriveId, FileRequestId, GroupId,
    HoldId, HookBindingId, HookComponentId, HookRunId, JobId, LabelId, LinkId, MultipartId, NodeId,
    OrgId, PermissionId, PinId, PolicyId, ReceiptId, SiteId, SnapshotId, SubjectId, TenantId,
    UploadId, VersionId, WebhookId,
};
pub use insight::{
    Insight, InsightOutcome, InsightReason, InsightRequest, InsightSource, InsightState,
    RETRY_INSIGHTS_AFTER, TokenUsage,
};
pub use label::{Label, LabelColor, LabelName};
pub use legal_hold::{
    Deletion, HeldTarget, HoldRelease, HoldTarget, HoldTargetKind, LegalHold, MAX_HOLD_TARGETS,
    RELEASE_GRACE,
};
pub use link::{LinkGone, LinkGrant, LinkRole, ShareLink, TokenHash, within_subtree};
pub use lock::{DavLock, LockDepth, LockScope, LockToken};
pub use metadata::{
    HookName, MetadataDoc, MetadataEntry, MetadataSchema, MetadataWriter, Namespace, Protocol,
};
pub use model_answer::{AnswerProblem, Description, LanguageCode, Transcript};
pub use name::NodeName;
pub use node::{NewNode, Node, NodeKind, Trash};
pub use quota::{Level, LevelPolicy, PlanName, PlanStatus, QuotaScope, Refusal};
pub use rate::{Rate, TokenBucket};
pub use rebac::{
    BulkCheck, Check, Lookup, ObjectRef, ObjectType, RelSubject, Relation, Relationship,
    RelationshipBatch, RelationshipOp,
};
pub use search::{FilterAst, QueryError};
pub use sharing::{
    Grant, ScopedSubject, ShareRole, Subject, SubjectKind, SubjectRecord, ensure_owner_remains,
};
pub use tenant::{Cipher, KekState, KekVersion, KeyRotation, RotationState, Tenant, TenantKek};
pub use thumbnail::{
    RETRY_AFTER_FAILURE, Thumbnail, ThumbnailOutcome, ThumbnailReason, ThumbnailSize,
    ThumbnailState,
};
pub use tree::{DepthLimit, Placement};
pub use upload::{CHUNK_MULTIPLE, Upload, UploadPart, UploadState, UploadTarget};
pub use version::Version;
// Phase 6 (decentralized storage and publishing).
pub use arweave::{
    AnchorState, AnchoringSettings, ArchiveMode, ArchiveState, ArweaveArchive, ArweaveId,
    AuditAnchor, Winston,
};
pub use confirmation::{Confirmation, ConfirmationAction, ConfirmationToken};
pub use credits::{CreditRef, CreditRefKind, LedgerEntry, LedgerKind};
pub use ipfs::{
    Cid, IpfsMode, IpfsPin, IpnsName, PinState, RemotePinState, RemotePinning, WorkerHeartbeat,
};
pub use site::{
    Site, SitePath, SiteSlug, SiteSnapshot, SiteState, SiteTarget, SnapshotFile,
    registrable_domain, shares_registrable_domain, url_host,
};
pub use webhook::{
    AttemptStatus, DeliveryState, DisabledReason, EventFacts, TargetUrl, Webhook, WebhookAttempt,
    WebhookDelivery, WebhookFilter, WebhookStatus, retry_delay, webhook_id,
};

/// A point in time, always UTC.
pub type Timestamp = time::OffsetDateTime;
