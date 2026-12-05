//! Bucket names to root folders (decision C6 of D-4a.6).
//!
//! A bucket is a drive the caller can read, named by its slug; the caller's own personal drive
//! is `personal`, and other users' personal drives are never buckets. An S3-only alias names a
//! folder. A folder-scoped credential sees only the buckets that hold its folder or lie below
//! it; over WebDAV it sees its folder as `/dav/` itself ([`scope_root`]).

use rustdrive_domain::{
    Access, BucketAlias, Drive, DriveKind, DriveSlug, Node, NodeKind, Protocol,
};

use super::authorize::ancestry;
use crate::credentials::Principal;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// What a bucket name stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketKind {
    Drive(Drive),
    Alias(BucketAlias),
}

/// A resolved bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    /// The name the caller uses: `personal`, a drive slug or an alias.
    pub name: DriveSlug,
    pub kind: BucketKind,
    /// The folder keys are relative to.
    pub root: Node,
}

/// The bucket `name` names for the principal, if any, before any access check.
async fn lookup(
    tx: &mut dyn Tx,
    principal: &Principal,
    name: &DriveSlug,
    protocol: Protocol,
) -> Result<Option<(BucketKind, Node)>, AppError> {
    let tenant = principal.ctx.tenant;
    let kind = if name.is_personal_alias() {
        tx.drives()
            .personal(tenant, &principal.ctx.subject)
            .await?
            .map(BucketKind::Drive)
    } else if let Some(drive) = tx.drives().by_slug(tenant, name).await? {
        (drive.kind == DriveKind::Shared).then_some(BucketKind::Drive(drive))
    } else if protocol == Protocol::S3 {
        tx.bucket_aliases()
            .get(tenant, name)
            .await?
            .map(BucketKind::Alias)
    } else {
        None
    };
    let Some(kind) = kind else {
        return Ok(None);
    };
    let root_id = match &kind {
        BucketKind::Drive(drive) => drive.root,
        BucketKind::Alias(alias) => alias.node,
    };
    let root = tx.tree().get(tenant, root_id).await?;
    Ok(root
        .filter(|n| n.kind == NodeKind::Folder && !n.is_trashed())
        .map(|root| (kind, root)))
}

/// Resolves bucket `name` for `protocol` (aliases are S3 only). A malformed name, an unknown
/// bucket, another user's personal drive, a bucket outside the credential's folder and an
/// unreadable one are all 404 `not_found`; the last two write `authz.denied`.
pub async fn resolve_bucket(
    s: &Services,
    principal: &Principal,
    name: &str,
    protocol: Protocol,
) -> Result<Bucket, AppError> {
    let name = DriveSlug::parse(name).map_err(|_| AppError::not_found())?;
    let mut tx = s.uow.begin().await?;
    let found = lookup(tx.as_mut(), principal, &name, protocol).await?;
    let Some((kind, root)) = found else {
        return Err(AppError::not_found());
    };
    let visible = overlaps_scope(tx.as_mut(), principal, &root).await?;
    drop(tx);
    if !visible {
        return Err(access::deny_node(s, &principal.ctx, root.id, false, Access::Read).await);
    }
    access::authorize_node(s, &principal.ctx, root.id, Access::Read).await?;
    Ok(Bucket { name, kind, root })
}

/// Whether the bucket rooted at `root` holds anything the credential reaches.
async fn overlaps_scope(
    tx: &mut dyn Tx,
    principal: &Principal,
    root: &Node,
) -> Result<bool, AppError> {
    let Some(scope_root) = principal.scope.root else {
        return Ok(true);
    };
    let tenant = principal.ctx.tenant;
    let bucket = ancestry(tx, tenant, root.id).await?;
    let scoped = ancestry(tx, tenant, scope_root).await?;
    Ok(principal.scope.overlaps(&bucket, &scoped))
}

/// The buckets the principal sees, by name: their personal drive as `personal`, the shared
/// drives they can read, and for S3 the aliases they can read. Narrowed to the buckets that
/// overlap a folder-scoped credential's folder.
pub async fn list_buckets(
    s: &Services,
    principal: &Principal,
    protocol: Protocol,
) -> Result<Vec<Bucket>, AppError> {
    let readable = s.authz.readable_drives(&principal.ctx).await?;
    let ids: Vec<_> = readable.iter().map(|(id, _)| *id).collect();
    let mut tx = s.uow.begin().await?;
    let mut candidates = Vec::new();
    for drive in tx.drives().get_many(principal.ctx.tenant, &ids).await? {
        let name = match &drive.kind {
            DriveKind::Personal { owner } if owner == &principal.ctx.subject => {
                DriveSlug::parse(DriveSlug::PERSONAL)?
            }
            DriveKind::Personal { .. } => continue,
            DriveKind::Shared => drive.slug.clone(),
        };
        candidates.push((name, BucketKind::Drive(drive)));
    }
    if protocol == Protocol::S3 {
        candidates.extend(aliases(tx.as_mut(), principal).await?);
    }
    let mut buckets = Vec::new();
    for (name, kind) in candidates {
        if let Some(bucket) = visible_bucket(tx.as_mut(), principal, name, kind).await? {
            buckets.push(bucket);
        }
    }
    drop(tx);
    let buckets = readable_aliases(s, principal, buckets).await?;
    Ok(sorted(buckets))
}

/// Every alias of the tenant, as candidates (their readability is checked afterwards).
async fn aliases(
    tx: &mut dyn Tx,
    principal: &Principal,
) -> Result<Vec<(DriveSlug, BucketKind)>, AppError> {
    let mut out = Vec::new();
    let mut page = crate::ports::PageRequest::first(crate::ports::PageRequest::MAX_LIMIT);
    loop {
        let listed = tx
            .bucket_aliases()
            .list(principal.ctx.tenant, &page)
            .await?;
        out.extend(
            listed
                .items
                .into_iter()
                .map(|a| (a.name.clone(), BucketKind::Alias(a))),
        );
        match listed.next {
            Some(next) => page = crate::ports::PageRequest::after(next, page.limit),
            None => return Ok(out),
        }
    }
}

/// The bucket, when its root is a live folder that overlaps the credential's folder.
async fn visible_bucket(
    tx: &mut dyn Tx,
    principal: &Principal,
    name: DriveSlug,
    kind: BucketKind,
) -> Result<Option<Bucket>, AppError> {
    let root_id = match &kind {
        BucketKind::Drive(drive) => drive.root,
        BucketKind::Alias(alias) => alias.node,
    };
    let root = tx.tree().get(principal.ctx.tenant, root_id).await?;
    let Some(root) = root.filter(|n| n.kind == NodeKind::Folder && !n.is_trashed()) else {
        return Ok(None);
    };
    let visible = overlaps_scope(tx, principal, &root).await?;
    Ok(visible.then_some(Bucket { name, kind, root }))
}

/// Drops the aliases whose folder the caller cannot read (drives were readable already).
async fn readable_aliases(
    s: &Services,
    principal: &Principal,
    buckets: Vec<Bucket>,
) -> Result<Vec<Bucket>, AppError> {
    let (aliases, mut kept): (Vec<Bucket>, Vec<Bucket>) = buckets
        .into_iter()
        .partition(|b| matches!(b.kind, BucketKind::Alias(_)));
    if aliases.is_empty() {
        return Ok(kept);
    }
    let roots: Vec<Node> = aliases.iter().map(|b| b.root.clone()).collect();
    let readable = s.authz.readable_nodes(&principal.ctx, &roots).await?;
    kept.extend(
        aliases
            .into_iter()
            .zip(readable)
            .filter_map(|(bucket, ok)| ok.then_some(bucket)),
    );
    Ok(kept)
}

fn sorted(mut buckets: Vec<Bucket>) -> Vec<Bucket> {
    buckets.sort_by(|a, b| a.name.cmp(&b.name));
    buckets
}

/// The folder a folder-scoped credential sees as its root (WebDAV `/dav/`), or `None` for a
/// credential without one. A folder that is gone, trashed or no longer readable is 404.
pub async fn scope_root(s: &Services, principal: &Principal) -> Result<Option<Node>, AppError> {
    let Some(id) = principal.scope.root else {
        return Ok(None);
    };
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(principal.ctx.tenant, id).await?;
    drop(tx);
    let node = node
        .filter(|n| n.kind == NodeKind::Folder && !n.is_trashed())
        .ok_or_else(AppError::not_found)?;
    access::authorize_node(s, &principal.ctx, node.id, Access::Read).await?;
    Ok(Some(node))
}
