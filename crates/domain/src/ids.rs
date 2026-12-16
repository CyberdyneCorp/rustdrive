//! Typed identifiers. A `NodeId` can never be passed where a `DriveId` is expected.

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;

macro_rules! uuid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Uuid);

        impl $name {
            pub const fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl From<Uuid> for $name {
            fn from(id: Uuid) -> Self {
                Self(id)
            }
        }

        impl From<$name> for Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self)
            }
        }
    };
}

uuid_id!(
    /// A tenant: one Pyloros organization.
    TenantId
);
uuid_id!(
    /// A personal or shared drive.
    DriveId
);
uuid_id!(
    /// A file, folder or shortcut (a drive root is a folder node).
    NodeId
);
uuid_id!(
    /// One version of a file's content.
    VersionId
);
uuid_id!(
    /// Stored, encrypted content referenced by versions.
    BlobId
);
uuid_id!(
    /// A resumable (tus) upload.
    UploadId
);
uuid_id!(
    /// A background job.
    JobId
);
uuid_id!(
    /// A group of users that can be granted access (a `ReBAC` `group` object, decision B5).
    GroupId
);
uuid_id!(
    /// A direct grant of a role on a node (a row of `permissions`).
    PermissionId
);
uuid_id!(
    /// A share link.
    LinkId
);
uuid_id!(
    /// An upload-only file request.
    FileRequestId
);
uuid_id!(
    /// One upload received through a file request; its ID is the uploader's receipt.
    ReceiptId
);
uuid_id!(
    /// A label of the tenant's catalog.
    LabelId
);
uuid_id!(
    /// An annotation on one version of a file.
    AnnotationId
);
uuid_id!(
    /// A comment on a file; a thread is named by its root comment's ID.
    CommentId
);
uuid_id!(
    /// An S3 multipart upload (its `UploadId`, phase 4a).
    MultipartId
);
uuid_id!(
    /// A webhook subscription (phase 5).
    WebhookId
);
uuid_id!(
    /// One delivery of one event to one subscription, in one generation (phase 5).
    DeliveryId
);
uuid_id!(
    /// One stored version of an upload-hook component (phase 5).
    HookComponentId
);
uuid_id!(
    /// A binding of a hook component to a trigger (phase 5).
    HookBindingId
);
uuid_id!(
    /// One recorded run of a hook (phase 5).
    HookRunId
);
uuid_id!(
    /// A legal hold.
    HoldId
);
uuid_id!(
    /// One revision of a retention policy.
    PolicyId
);
uuid_id!(
    /// One file version's IPFS pin record (phase 6, decision C2).
    PinId
);
uuid_id!(
    /// One file version's Arweave archive record (phase 6, decisions C2 and C10).
    ArchiveId
);
uuid_id!(
    /// A published site: one per folder at a time (phase 6, decision C15).
    SiteId
);
uuid_id!(
    /// One immutable snapshot of a site's folder (phase 6, decision C15).
    SnapshotId
);

macro_rules! text_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), self.0)
            }
        }
    };
}

text_id!(
    /// The identity provider's subject (`sub` claim) of a user or service.
    SubjectId
);
text_id!(
    /// The identity provider's organization ID (`org.id` claim).
    OrgId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_through_text() {
        let id = NodeId::from_uuid(Uuid::from_u128(7));
        let parsed: NodeId = id.to_string().parse().unwrap();
        assert_eq!(parsed, id);
        assert!(format!("{id:?}").starts_with("NodeId("));
    }

    #[test]
    fn text_ids_compare_by_value() {
        assert_eq!(SubjectId::new("u1"), SubjectId::new("u1".to_owned()));
        assert_eq!(OrgId::new("o1").as_str(), "o1");
    }
}
