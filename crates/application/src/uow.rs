//! Unit of work: one database transaction that gives access to every transactional repository.
//!
//! A use case begins a [`Tx`], reads and writes through its repositories, appends its event and
//! enqueues follow-up jobs, then commits. Everything commits together or nothing does: an
//! upload's commit (blob reference, version, node, event, jobs) is one transaction. Dropping a
//! `Tx` without committing rolls it back.
//!
//! ```ignore
//! let mut tx = services.uow.begin().await?;
//! tx.tree().insert(&node).await?;
//! tx.events().append(&event).await?;
//! tx.commit().await?;
//! ```
//!
//! The isolation level is READ COMMITTED; use cases lock what they modify
//! (`get_for_update`) and rely on unique indexes for races between inserts. Do not begin a
//! second transaction while holding one, and do not call service ports that wait on other
//! transactions (e.g. `AuthzPort`) while holding one: check access first, then begin.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::{
    AnchoringSettingsRepo, ArweaveArchiveRepo, AuditAnchorRepo, ConfirmationTokenRepo, CreditsRepo,
    IpfsPinRepo, RemotePinningSettingsRepo, SiteRepo, SiteSnapshotRepo,
};
use crate::ports::{
    AnnotationRepo, BlobRepo, CommentRepo, DriveRepo, EventReader, EventWriter, FileRequestRepo,
    GroupRepo, IdempotencyStore, JobQueue, LabelRepo, MemberDirectory, MetadataRepo,
    MetadataSchemaRepo, PermissionRepo, RebacBackfillRepo, RelationshipOutbox, ShareIndex,
    ShareLinkRepo, StarRepo, TenantRepo, TreeRepo, UploadRepo, VersionHistory, VersionWriter,
};
use crate::ports::{BucketAliasRepo, CredentialStore, DavLockRepo, MultipartRepo, ObjectKeyIndex};
use crate::ports::{
    EgressSettingsRepo, HookBindingRepo, HookComponentRepo, HookRunRepo, WebhookDeliveryRepo,
    WebhookRepo,
};

use crate::not_wired::NotWired;

#[async_trait]
pub trait UnitOfWork: Send + Sync + fmt::Debug {
    /// Begins a transaction.
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError>;
}

/// An open transaction. Each accessor returns a repository bound to it.
#[async_trait]
pub trait Tx: Send {
    fn tenants(&mut self) -> &mut dyn TenantRepo;
    fn drives(&mut self) -> &mut dyn DriveRepo;
    fn tree(&mut self) -> &mut dyn TreeRepo;
    fn stars(&mut self) -> &mut dyn StarRepo;
    fn versions(&mut self) -> &mut dyn VersionWriter;
    fn version_history(&mut self) -> &mut dyn VersionHistory;
    fn blobs(&mut self) -> &mut dyn BlobRepo;
    fn uploads(&mut self) -> &mut dyn UploadRepo;
    fn events(&mut self) -> &mut dyn EventWriter;
    fn event_reader(&mut self) -> &mut dyn EventReader;
    fn jobs(&mut self) -> &mut dyn JobQueue;
    fn idempotency(&mut self) -> &mut dyn IdempotencyStore;
    /// Progress and page reads of the one-off `rebac_backfill` job.
    fn rebac_backfill(&mut self) -> &mut dyn RebacBackfillRepo;
    /// Groups and their members (decision B5).
    fn groups(&mut self) -> &mut dyn GroupRepo;
    /// The users who signed in to each tenant.
    fn members(&mut self) -> &mut dyn MemberDirectory;

    /// Relationship writes waiting for delivery to the `ReBAC` graph.
    fn outbox(&mut self) -> &mut dyn RelationshipOutbox;
    /// Direct grants on nodes.
    fn permissions(&mut self) -> &mut dyn PermissionRepo;
    /// The shared-with-me projection.
    fn share_index(&mut self) -> &mut dyn ShareIndex;
    fn share_links(&mut self) -> &mut dyn ShareLinkRepo;
    fn file_requests(&mut self) -> &mut dyn FileRequestRepo;

    /// Namespaced metadata documents.
    fn metadata(&mut self) -> &mut dyn MetadataRepo;
    /// Registered JSON Schemas.
    fn metadata_schemas(&mut self) -> &mut dyn MetadataSchemaRepo;
    /// The label catalog and the labels on nodes.
    fn labels(&mut self) -> &mut dyn LabelRepo;
    fn annotations(&mut self) -> &mut dyn AnnotationRepo;
    /// Comments and their mentions.
    fn comments(&mut self) -> &mut dyn CommentRepo;

    /// Access keys and app passwords.
    fn credentials(&mut self) -> &mut dyn CredentialStore;
    /// S3 bucket aliases.
    fn bucket_aliases(&mut self) -> &mut dyn BucketAliasRepo;
    /// WebDAV locks.
    fn dav_locks(&mut self) -> &mut dyn DavLockRepo;
    /// S3 multipart uploads and their staged parts.
    fn s3_multipart(&mut self) -> &mut dyn MultipartRepo;
    /// Key-order listing for S3.
    fn object_keys(&mut self) -> &mut dyn ObjectKeyIndex;

    // Phase 5.
    /// Webhook subscriptions.
    fn webhooks(&mut self) -> &mut dyn WebhookRepo;
    /// Webhook deliveries, their attempts and the dispatcher's position.
    fn webhook_deliveries(&mut self) -> &mut dyn WebhookDeliveryRepo;
    /// Uploaded hook components and their WebAssembly.
    fn hook_components(&mut self) -> &mut dyn HookComponentRepo;
    /// Hook bindings.
    fn hook_bindings(&mut self) -> &mut dyn HookBindingRepo;
    /// The record of hook runs.
    fn hook_runs(&mut self) -> &mut dyn HookRunRepo;
    /// Per-tenant egress allowlists.
    fn egress_settings(&mut self) -> &mut dyn EgressSettingsRepo;

    // Phase 6 (decision C22). The defaults answer "nothing" on reads and 501 on writes until
    // the owning wave-2 stream implements the accessor on `PgTx`; task 7.6 removes them.
    /// Confirmation tokens of permanent or public actions (C8).
    fn confirmation_tokens(&mut self) -> &mut dyn ConfirmationTokenRepo;
    /// Per-file-version IPFS pins (C2).
    fn ipfs_pins(&mut self) -> &mut dyn IpfsPinRepo {
        NotWired::get()
    }
    /// A tenant's remote Pinning Service API settings.
    fn remote_pinning_settings(&mut self) -> &mut dyn RemotePinningSettingsRepo {
        NotWired::get()
    }
    /// Per-file-version Arweave archives (C10).
    fn arweave_archives(&mut self) -> &mut dyn ArweaveArchiveRepo {
        NotWired::get()
    }
    /// Tenant credits and their ledger, in winston (C12).
    fn credits(&mut self) -> &mut dyn CreditsRepo {
        NotWired::get()
    }
    /// A tenant's checkpoint-anchoring setting (C13).
    fn anchoring_settings(&mut self) -> &mut dyn AnchoringSettingsRepo {
        NotWired::get()
    }
    /// Anchors of signed audit checkpoints (C13).
    fn audit_anchors(&mut self) -> &mut dyn AuditAnchorRepo {
        NotWired::get()
    }
    /// Published sites (C15).
    fn sites(&mut self) -> &mut dyn SiteRepo {
        NotWired::get()
    }
    /// Immutable site snapshots and their files (C15).
    fn site_snapshots(&mut self) -> &mut dyn SiteSnapshotRepo {
        NotWired::get()
    }

    /// Commits. On error nothing was written.
    async fn commit(self: Box<Self>) -> Result<(), AppError>;

    /// Rolls back explicitly (dropping the transaction does the same).
    async fn rollback(self: Box<Self>) -> Result<(), AppError>;
}
