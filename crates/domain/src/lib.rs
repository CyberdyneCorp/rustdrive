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
pub mod ids;
pub mod name;
pub mod node;
pub mod tenant;
pub mod tree;
pub mod upload;
pub mod version;

pub use access::{Access, Permission, Role, Scope};
pub use blob::{Blob, BlobState, Locator};
pub use drive::{Drive, DriveKind, DriveMember, DriveRole};
pub use error::DomainError;
pub use event::{Event, EventKind, EventSeq, FeedVisibility, NewEvent};
pub use ids::{BlobId, DriveId, JobId, NodeId, OrgId, SubjectId, TenantId, UploadId, VersionId};
pub use name::NodeName;
pub use node::{NewNode, Node, NodeKind, Trash};
pub use tenant::{Cipher, KekState, KekVersion, KeyRotation, RotationState, Tenant, TenantKek};
pub use tree::{DepthLimit, Placement};
pub use upload::{CHUNK_MULTIPLE, Upload, UploadPart, UploadState, UploadTarget};
pub use version::Version;

/// A point in time, always UTC.
pub type Timestamp = time::OffsetDateTime;
