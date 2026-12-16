//! Violations of domain invariants. The application layer maps each to a stable API code.

use crate::ids::NodeId;
use crate::sharing::ShareRole;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    /// A node name breaks the naming rules (see [`crate::NodeName`]).
    #[error("invalid name: {0}")]
    InvalidName(&'static str),
    /// A non-trashed sibling already has this name.
    #[error("a sibling already has this name")]
    NameConflict,
    /// A folder would become its own ancestor.
    #[error("a folder cannot be moved into itself or one of its descendants")]
    Cycle,
    /// The node would sit deeper than the nesting limit allows.
    #[error("the folder nesting limit of {max} levels would be exceeded")]
    DepthLimit { max: u16 },
    /// Only folders can hold children.
    #[error("node {0} is not a folder")]
    NotAFolder(NodeId),
    /// Phase 1 keeps every move and copy inside one drive.
    #[error("nodes cannot move or be copied across drives")]
    CrossDrive,
    /// The operation needs a node that is not in the trash (or the reverse).
    #[error("the node's trash state does not allow this operation")]
    TrashState,
    /// A drive root cannot be renamed, moved, trashed or deleted.
    #[error("a drive root cannot be changed this way")]
    DriveRoot,
    /// A relationship or check would connect a subject or object of one tenant to an object
    /// of another (task 2.6). Raised before any port call.
    #[error("the subject does not belong to this tenant")]
    CrossTenant,
    /// The role cannot be granted to this kind of subject (groups: viewer or editor;
    /// organizations: viewer).
    #[error("a {subject} can be granted only: {}", role_names(.allowed))]
    InvalidRoleForSubject {
        subject: &'static str,
        allowed: &'static [ShareRole],
    },
    /// The change would leave a personal-drive node without an owner.
    #[error("a node must keep one owner; transfer ownership instead")]
    LastOwner,
    /// A `ReBAC` request is empty, too large, or mixes callers.
    #[error("invalid authorization request: {0}")]
    RebacRequest(&'static str),
    /// A metadata namespace or hook name breaks the naming rules (400).
    #[error("invalid namespace: {0}")]
    InvalidNamespace(&'static str),
    /// The writer may not write this namespace (`hook.*`, `system.*`; 403, decision C3).
    #[error("this namespace is not writable by the caller")]
    NamespaceNotWritable,
    /// A metadata document that is not a JSON object (400).
    #[error("invalid metadata document: {0}")]
    InvalidDocument(&'static str),
    /// A metadata document over the size limit (413).
    #[error("a metadata document is at most {max} bytes")]
    DocumentTooLarge { max: usize },
    /// A label name or color breaks the catalog rules (400).
    #[error("invalid label: {0}")]
    InvalidLabel(&'static str),
    /// An annotation body that is not a JSON object (400).
    #[error("an annotation body is a JSON object")]
    InvalidAnnotationBody,
    /// An annotation body over the size limit (413).
    #[error("an annotation body is at most {max} bytes")]
    AnnotationBodyTooLarge { max: usize },
    /// An invalid annotation or comment anchor (422 `invalid_anchor`).
    #[error("invalid anchor: {0}")]
    InvalidAnchor(#[from] AnchorError),
    /// A malformed access key ID, label or credential request (400, phase 4a).
    #[error("invalid credential: {0}")]
    InvalidCredential(&'static str),
    /// A bucket or drive slug that breaks the slug rules (400, decision C6 of D-4a.6).
    #[error("invalid slug: a slug is 3 to 63 characters of a-z, 0-9 and -")]
    InvalidSlug,
    /// A WebDAV lock token that is not a `urn:uuid:` URN (400).
    #[error("invalid lock token")]
    InvalidLockToken,
    /// An empty or oversized comment body (400).
    #[error("invalid comment: {0}")]
    InvalidComment(&'static str),
    /// A comment mentions too many users (400).
    #[error("a comment mentions at most {max} users")]
    TooManyMentions { max: usize },
    /// Annotations and comments attach to files only (400, decision C7).
    #[error("annotations and comments attach to files only")]
    NotAFile,
    /// A metadata key path in a query breaks `[a-z0-9_]+(\.[a-z0-9_]+)*`.
    #[error("a metadata field is metadata.<namespace>.<key path> with lowercase segments")]
    InvalidKeyPath,
    /// A query names a field the filter language does not have.
    #[error("unknown field")]
    UnknownField,
    /// A webhook target URL or filter breaks its rules (400, phase 5 C8).
    #[error("invalid webhook: {0}")]
    InvalidWebhook(&'static str),
    /// A webhook filter names a kind the change feed does not show to readers (400, C8).
    #[error("webhooks cannot deliver `{0}` events")]
    UndeliverableKind(&'static str),
    /// A hook binding filter or priority breaks its rules (400, phase 5 C19).
    #[error("invalid hook binding: {0}")]
    InvalidHookBinding(&'static str),
    /// An egress allowlist entry that is not a host name or `*.suffix` (400, C6).
    #[error("invalid egress allowlist: {0}")]
    InvalidAllowlist(&'static str),
    /// A CID or IPNS name that is not lower-case base32 CIDv1 (or base36 for IPNS; phase 6).
    #[error("invalid CID")]
    InvalidCid,
    /// An amount of winston that is not a non-negative integer (phase 6).
    #[error("invalid amount of winston")]
    InvalidAmount,
    /// An Arweave transaction or data-item ID that is not 43 base64url characters.
    #[error("invalid Arweave ID")]
    InvalidArweaveId,
    /// A checkpoint-anchoring interval outside its bounds (400, phase 6 C13).
    #[error("the anchoring interval is between {min} and {max} minutes")]
    InvalidAnchoringInterval { min: u32, max: u32 },
    /// A site slug that breaks the slug rules or is reserved (400, phase 6 C15).
    #[error("invalid site slug: {0}")]
    InvalidSiteSlug(&'static str),
    /// A site path that is malformed or would leave the snapshot (400, phase 6 C15).
    #[error("invalid site path: {0}")]
    InvalidSitePath(&'static str),
    /// A retention policy with a rule out of its bounds (400).
    #[error("invalid retention policy: {0}")]
    InvalidRetentionPolicy(&'static str),
    /// A legal hold's name, reason or target that breaks its rules (400).
    #[error("invalid legal hold: {0}")]
    InvalidLegalHold(&'static str),
}

/// Why an anchor is invalid (annotations spec): each is 422 `invalid_anchor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AnchorError {
    #[error("an anchor is a JSON object")]
    NotAnObject,
    #[error("the anchor type must be text_range, bbox or time_range")]
    UnknownType,
    #[error("the anchor lacks `{0}`")]
    MissingField(&'static str),
    #[error("the anchor's `{0}` has the wrong type or range")]
    InvalidField(&'static str),
    #[error("the range ends before it starts")]
    Reversed,
    #[error("the box must be non-empty and inside the unit square")]
    OutsideUnitSquare,
}

fn role_names(roles: &[ShareRole]) -> String {
    let names: Vec<&str> = roles.iter().map(|r| r.as_str()).collect();
    names.join(", ")
}
