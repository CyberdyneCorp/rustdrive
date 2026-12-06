//! S3 `ListObjectsV2` below a resolved bucket (task 2.2, decision C7 of D-4a.6).
//!
//! Keys come from [`crate::ports::ObjectKeyIndex`] in byte order. Each page of objects is
//! confirmed with `AuthzPort::readable_nodes`; with an inheritance-only `ReBAC` model a readable
//! bucket hides almost nothing, so the check stays for revocations the page has not seen.
//! Common prefixes are folders: they carry no node, and a folder in a readable bucket is
//! readable. A folder-scoped credential sees only its folder: the listing is narrowed to the
//! folder's key before anything is read, and a prefix wholly outside the folder is denied (403)
//! and audited, like any other request outside the credential's scope.

use rustdrive_domain::{Access, Node, NodeId, Version};

use super::authorize::ancestry;
use super::buckets::Bucket;
use crate::credentials::Principal;
use crate::error::AppError;
use crate::ports::{KeyEntry, KeyQuery};
use crate::usecases::{Services, access};

/// The most keys one page returns (S3's `max-keys` ceiling).
pub const MAX_KEYS: u16 = 1000;

/// One `ListObjectsV2` page request, after the interface checked its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListObjects {
    pub prefix: String,
    /// `delimiter=/`.
    pub delimiter: bool,
    /// Keys after this one: the continuation token's key, else `start-after`.
    pub after: Option<String>,
    /// At most this many objects and common prefixes together, up to [`MAX_KEYS`].
    pub max_keys: u16,
}

/// A listed file with its current version (`None` for a file without content yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedObject {
    pub key: String,
    pub node: Node,
    pub version: Option<Version>,
}

/// One page of a listing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectListing {
    pub objects: Vec<ListedObject>,
    pub common_prefixes: Vec<String>,
    /// The key to continue after, when more entries follow.
    pub next_after: Option<String>,
}

impl ObjectListing {
    pub fn key_count(&self) -> usize {
        self.objects.len() + self.common_prefixes.len()
    }
}

/// The keys of `bucket` that `req` selects and the principal may read, in byte order.
pub async fn list_objects(
    s: &Services,
    principal: &Principal,
    bucket: &Bucket,
    req: ListObjects,
) -> Result<ObjectListing, AppError> {
    let max_keys = req.max_keys.min(MAX_KEYS);
    if max_keys == 0 {
        return Ok(ObjectListing::default());
    }
    let req = ListObjects { max_keys, ..req };
    let entries = match scope_window(s, principal, bucket).await? {
        Window::Nothing => return Ok(ObjectListing::default()),
        Window::Within(key) => match narrow(&req, &key) {
            Narrowed::Query(req) => readable_entries(s, principal, bucket, &req).await?,
            Narrowed::Prefix(prefix) => vec![KeyEntry::CommonPrefix(prefix)],
            Narrowed::Nothing => Vec::new(),
            Narrowed::Outside => return Err(deny_outside(s, principal, bucket).await),
        },
        Window::All => readable_entries(s, principal, bucket, &req).await?,
    };
    into_listing(s, principal, entries, usize::from(max_keys)).await
}

/// Records and returns the denial of a listing whose prefix lies outside the credential's folder.
async fn deny_outside(s: &Services, principal: &Principal, bucket: &Bucket) -> AppError {
    access::deny_node_operation(
        s,
        &principal.ctx,
        bucket.root.id,
        Access::Read,
        "s3.list_objects_v2",
        "this credential reaches only its folder",
    )
    .await
}

/// What a folder-scoped credential sees of a bucket.
enum Window {
    /// The whole bucket (no folder, or the folder holds the bucket root).
    All,
    /// Only the keys starting with this (the folder's key, ending in `/`).
    Within(String),
    /// Nothing: the folder is in the trash.
    Nothing,
}

/// The part of `bucket` the principal's credential reaches. `resolve_bucket` already refused
/// buckets that do not overlap the credential's folder.
async fn scope_window(
    s: &Services,
    principal: &Principal,
    bucket: &Bucket,
) -> Result<Window, AppError> {
    let Some(scope_root) = principal.scope.root else {
        return Ok(Window::All);
    };
    let tenant = principal.ctx.tenant;
    let mut tx = s.uow.begin().await?;
    let chain = ancestry(tx.as_mut(), tenant, scope_root).await?;
    let Some(at) = chain.iter().position(|id| *id == bucket.root.id) else {
        return Ok(Window::All);
    };
    let below: Vec<NodeId> = chain[at + 1..].to_vec();
    if below.is_empty() {
        return Ok(Window::All);
    }
    let nodes = tx.tree().get_many(tenant, &below).await?;
    let mut key = String::new();
    for id in &below {
        let Some(node) = nodes.iter().find(|n| n.id == *id) else {
            return Ok(Window::Nothing);
        };
        if node.is_trashed() {
            return Ok(Window::Nothing);
        }
        key.push_str(node.name.as_str());
        key.push('/');
    }
    Ok(Window::Within(key))
}

/// A request narrowed to a credential folder's key.
enum Narrowed {
    /// List with this request.
    Query(ListObjects),
    /// The level listed lies above the folder: its only entry is this common prefix.
    Prefix(String),
    /// Past the level's only entry (a continuation after the folder's prefix).
    Nothing,
    /// The prefix lies wholly outside the folder.
    Outside,
}

fn narrow(req: &ListObjects, window: &str) -> Narrowed {
    if req.prefix.starts_with(window) {
        return Narrowed::Query(req.clone());
    }
    if !window.starts_with(req.prefix.as_str()) {
        return Narrowed::Outside;
    }
    if !req.delimiter {
        let prefix = window.to_owned();
        return Narrowed::Query(ListObjects {
            prefix,
            ..req.clone()
        });
    }
    // `window` ends with `/`, so the level below the prefix has a `/` in it.
    let end = window[req.prefix.len()..]
        .find('/')
        .map_or(window.len(), |i| req.prefix.len() + i + 1);
    let prefix = window[..end].to_owned();
    let after = req.after.as_deref().is_none_or(|a| prefix.as_str() > a);
    if after {
        Narrowed::Prefix(prefix)
    } else {
        Narrowed::Nothing
    }
}

/// Up to `max_keys + 1` entries the principal may read (one more than the page, so the caller
/// knows whether more follow), reading further index pages while readability drops some.
async fn readable_entries(
    s: &Services,
    principal: &Principal,
    bucket: &Bucket,
    req: &ListObjects,
) -> Result<Vec<KeyEntry>, AppError> {
    let wanted = usize::from(req.max_keys) + 1;
    let mut out: Vec<KeyEntry> = Vec::with_capacity(wanted);
    let mut after = req.after.clone();
    while out.len() < wanted {
        let limit = u16::try_from(wanted - out.len()).unwrap_or(u16::MAX);
        let query = KeyQuery {
            root: bucket.root.id,
            prefix: req.prefix.clone(),
            delimiter: req.delimiter,
            after: after.clone(),
            limit,
        };
        let mut tx = s.uow.begin().await?;
        let page = tx.object_keys().list(principal.ctx.tenant, &query).await?;
        drop(tx);
        let exhausted = page.len() < usize::from(limit);
        after = page.last().map(|e| e.key().to_owned());
        out.extend(readable(s, principal, page).await?);
        if exhausted {
            break;
        }
    }
    Ok(out)
}

/// The entries of `page` the principal may read: every common prefix, and the objects
/// `readable_nodes` confirms.
async fn readable(
    s: &Services,
    principal: &Principal,
    page: Vec<KeyEntry>,
) -> Result<Vec<KeyEntry>, AppError> {
    let nodes: Vec<Node> = page
        .iter()
        .filter_map(|e| match e {
            KeyEntry::Object { node, .. } => Some(node.clone()),
            KeyEntry::CommonPrefix(_) => None,
        })
        .collect();
    let mut verdicts = s
        .authz
        .readable_nodes(&principal.ctx, &nodes)
        .await?
        .into_iter();
    Ok(page
        .into_iter()
        .filter(|e| match e {
            KeyEntry::Object { .. } => verdicts.next().unwrap_or(false),
            KeyEntry::CommonPrefix(_) => true,
        })
        .collect())
}

/// The page: the first `max_keys` entries, with each object's current version.
async fn into_listing(
    s: &Services,
    principal: &Principal,
    mut entries: Vec<KeyEntry>,
    max_keys: usize,
) -> Result<ObjectListing, AppError> {
    let more = entries.len() > max_keys;
    entries.truncate(max_keys);
    let mut listing = ObjectListing {
        next_after: more
            .then(|| entries.last().map(|e| e.key().to_owned()))
            .flatten(),
        ..ObjectListing::default()
    };
    let mut tx = s.uow.begin().await?;
    for entry in entries {
        match entry {
            KeyEntry::CommonPrefix(prefix) => listing.common_prefixes.push(prefix),
            KeyEntry::Object { key, node } => {
                let version = match node.current_version {
                    Some(id) => tx.version_history().get(principal.ctx.tenant, id).await?,
                    None => None,
                };
                listing.objects.push(ListedObject { key, node, version });
            }
        }
    }
    Ok(listing)
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
