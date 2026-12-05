//! Domain model: entities, value objects and policies. No I/O.
//!
//! This crate must not depend on any other workspace crate. Every entity carries the
//! [`TenantId`] it belongs to, and every policy is a pure function, so use cases and tests call
//! it without any port.

pub mod access;
pub mod blob;
pub mod drive;
pub mod error;
pub mod event;
pub mod file_request;
pub mod group;
pub mod ids;
pub mod link;
pub mod name;
pub mod node;
pub mod rate;
pub mod rebac;
pub mod sharing;
pub mod tenant;
pub mod tree;
pub mod upload;
pub mod version;

pub use access::{Access, Permission, Role, Scope};
pub use blob::{Blob, BlobState, Locator};
pub use drive::{Drive, DriveKind, DriveMember, DriveRole};
pub use error::DomainError;
pub use event::{Event, EventKind, EventSeq, FeedVisibility, NewEvent};
pub use file_request::{FileRequest, RequestGone, RequestUpload, UploadLimits, UploadRefused};
pub use group::{Group, GroupMember, GroupSummary, valid_group_name};
pub use ids::{
    BlobId, DriveId, FileRequestId, GroupId, JobId, LinkId, NodeId, OrgId, PermissionId, ReceiptId,
    SubjectId, TenantId, UploadId, VersionId,
};
pub use link::{LinkGone, LinkGrant, LinkRole, ShareLink, TokenHash, within_subtree};
pub use name::NodeName;
pub use node::{NewNode, Node, NodeKind, Trash};
pub use rate::{Rate, TokenBucket};
pub use rebac::{
    BulkCheck, Check, Lookup, ObjectRef, ObjectType, RelSubject, Relation, Relationship,
    RelationshipBatch, RelationshipOp,
};
pub use sharing::{
    Grant, ScopedSubject, ShareRole, Subject, SubjectKind, SubjectRecord, ensure_owner_remains,
};
pub use tenant::{Cipher, KekState, KekVersion, KeyRotation, RotationState, Tenant, TenantKek};
pub use tree::{DepthLimit, Placement};
pub use upload::{CHUNK_MULTIPLE, Upload, UploadPart, UploadState, UploadTarget};
pub use version::Version;

/// A point in time, always UTC.
pub type Timestamp = time::OffsetDateTime;
