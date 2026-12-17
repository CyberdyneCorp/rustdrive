//! `POST /v1/r/{token}/uploads`: one streamed file into a request (tasks 6.2 to 6.5).

use std::collections::BTreeSet;
use std::net::IpAddr;

use async_trait::async_trait;
use rustdrive_domain::{
    Blob, BlobId, FileRequest, JobId, LinkGone, NewNode, Node, NodeKind, NodeName, Rate, ReceiptId,
    RequestUpload, TenantId, Timestamp, UploadRefused, UploadTarget, Version,
};

use super::TOKEN_BYTES;
use super::naming::Uploader;
use super::public::{creator_ctx, resolve};
use super::sniff::sniff;
use crate::content::gc::keep_new_object;
use crate::content::{
    Charge, StagedBlob, WriteKeys, copy_staged, encrypt_to_staging, reference_version,
};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::outbox::tuples::enqueue_parents;
use crate::outbox::{Compensation, GraphUndo};
use crate::ports::blob_store::ByteStream;
use crate::ports::{OutboxId, RateKey};
use crate::quota::Meter;
use crate::retention::lock_deletions;
use crate::uow::Tx;
use crate::usecases::Services;
use crate::usecases::hooks::apply;
use crate::usecases::hooks::content::HookContent;
use crate::usecases::hooks::pre_commit::{Accepted, PreCommitInput, pre_commit};
use crate::usecases::tree::{self, EnsurePath, delete_subtree_rows};
use crate::usecases::virus_scan::scan_job;

/// Names tried for one file before giving up (each a transaction).
const MAX_NAME_ATTEMPTS: usize = 20;

/// One upload through a request token.
pub struct RequestUploadCmd {
    pub secret: [u8; TOKEN_BYTES],
    /// The client address, for the per-client rate limit.
    pub client_ip: Option<IpAddr>,
    /// The file's name; a name already taken in the uploader's subfolder gets a suffix.
    pub name: String,
    /// Required without sign-in; ignored for a signed-in uploader.
    pub uploader_name: Option<String>,
    /// The client's `Content-Type`: believed only for text without a signature.
    pub declared_type: Option<String>,
    pub body: ByteStream,
    /// The tenant the catalog routed the token to; see [`super::open_request`].
    pub routed_to: Option<TenantId>,
}

impl std::fmt::Debug for RequestUploadCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestUploadCmd")
            .field("client_ip", &self.client_ip)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The file being received: its name, sniffed type and stored content, with the staged object
/// it was copied from (deleted once the commit is over, so the copy can be redone).
struct Incoming {
    name: NodeName,
    mime: String,
    blob: Blob,
    staged: StagedBlob,
}

/// Receives one file: it lands quarantined in the uploader's subfolder and its `virus_scan`
/// job is queued. Returns the receipt, all the uploader learns.
///
/// Fails with 429 `rate_limited` (per client address, then per request), the errors of
/// [`super::open_request`], `invalid_request` for a bad name or a missing uploader name,
/// 413 `payload_too_large` past the size, count or total limits, 415 `unsupported_media_type`
/// for a type the request does not allow, and 503 when the graph cannot be written (nothing is
/// kept then).
pub async fn upload_to_request(
    s: &Services,
    caller: Option<&RequestContext>,
    cmd: RequestUploadCmd,
) -> Result<RequestUpload, AppError> {
    let settings = &s.settings.file_requests;
    require_client_rate(s, cmd.client_ip).await?;
    let request = resolve(s, caller, &cmd.secret, cmd.routed_to).await?;
    let per_request = RateKey::new("request.upload.request", request.id.to_string());
    let rate = Rate::per_minute(settings.request_uploads_per_minute);
    s.rate_limiter.require(&per_request, rate).await?;

    let uploader = Uploader::of(caller, cmd.uploader_name.as_deref())?;
    let name = NodeName::parse(cmd.name)?;
    not_full(&request)?;
    let (mime, body) = sniff(cmd.body, cmd.declared_type.as_deref()).await?;
    if !request.limits.allows_type(&mime) {
        return Err(refused(UploadRefused::TypeNotAllowed));
    }
    let max = request
        .limits
        .max_file_bytes
        .map_or(settings.max_file_bytes, |m| m.min(settings.max_file_bytes));
    let (blob, staged) = store(s, &request, body, max).await?;
    let file = Incoming {
        name,
        mime,
        blob,
        staged,
    };
    let outcome = receive(s, &request, &uploader, &file).await;
    if outcome.is_err() {
        forget(s, &file.blob).await;
    }
    // Best effort: an object left behind is deleted by blob reconciliation.
    let _ = s.blobs.delete(&file.staged.key).await;
    outcome
}

/// The answer to an upload with a token no tenant holds in the catalog (phase 8, T7): the 404
/// of an unknown token, after the per-client limit every upload passes first. `s` may be any
/// shard's services: it reads no tenant's rows.
pub async fn unknown_request_upload(s: &Services, client_ip: Option<IpAddr>) -> AppError {
    match require_client_rate(s, client_ip).await {
        Ok(()) => AppError::not_found(),
        Err(limited) => limited,
    }
}

/// 429 past the per-client upload limit.
async fn require_client_rate(s: &Services, client_ip: Option<IpAddr>) -> Result<(), AppError> {
    let per_client = RateKey::new("request.upload.client", client_key(client_ip));
    let rate = Rate::per_minute(s.settings.file_requests.uploads_per_minute);
    s.rate_limiter.require(&per_client, rate).await
}

/// The per-client rate-limit key: an IPv4 address, or the /64 network of an IPv6 one, since
/// a single IPv6 client usually holds a whole /64 and could rotate through it.
fn client_key(ip: Option<IpAddr>) -> String {
    match ip.map(|ip| ip.to_canonical()) {
        None => "unknown".to_owned(),
        Some(IpAddr::V4(v4)) => v4.to_string(),
        Some(IpAddr::V6(v6)) => {
            let net = u128::from(v6) & !(u128::from(u64::MAX));
            format!("{}/64", std::net::Ipv6Addr::from(net))
        }
    }
}

/// Refuses before reading the body when the request holds all it accepts.
fn not_full(request: &FileRequest) -> Result<(), AppError> {
    let limits = &request.limits;
    if limits.max_files.is_some_and(|max| request.uploads >= max) {
        return Err(refused(UploadRefused::TooManyFiles));
    }
    if limits
        .max_total_bytes
        .is_some_and(|max| request.bytes >= max)
    {
        return Err(refused(UploadRefused::TotalTooLarge));
    }
    Ok(())
}

fn refused(reason: UploadRefused) -> AppError {
    let (code, detail) = match reason {
        UploadRefused::FileTooLarge => (
            ErrorCode::PayloadTooLarge,
            "the file is larger than the request allows",
        ),
        UploadRefused::TooManyFiles => (
            ErrorCode::PayloadTooLarge,
            "the request has received all the files it accepts",
        ),
        UploadRefused::TotalTooLarge => (
            ErrorCode::PayloadTooLarge,
            "the file would exceed the request's total size",
        ),
        UploadRefused::TypeNotAllowed => (
            ErrorCode::UnsupportedMediaType,
            "the request does not accept this type of file",
        ),
    };
    AppError::new(code, detail)
}

/// Encrypts the body under a random key while it streams, failing past `max` bytes, and copies
/// it to a random blob key, keeping the staged object until the commit is over. Returns the
/// blob row to insert and the staged object.
async fn store(
    s: &Services,
    request: &FileRequest,
    body: ByteStream,
    max: u64,
) -> Result<(Blob, StagedBlob), AppError> {
    let mut tx = s.uow.begin().await?;
    let write = s.keys.for_writing(tx.tenants(), request.tenant).await?;
    tx.rollback().await?;
    let dek = WriteKeys::random_dek()?;
    let staging = write.random_staging_key()?;
    let staged = encrypt_to_staging(s.blobs.clone(), staging, &dek, write.header()?, body, max)
        .await
        .map_err(|e| match e.code() {
            ErrorCode::PayloadTooLarge => refused(UploadRefused::FileTooLarge),
            _ => e,
        })?;
    let object_key = write.random_object_key()?;
    if let Err(e) = copy_staged(&*s.blobs, &staged, &object_key).await {
        // The copy's error is what the uploader needs to see.
        let _ = s.blobs.delete(&staged.key).await;
        return Err(e);
    }
    let id = BlobId::from_uuid(s.ids.next());
    let wrapped = write.wrap_dek(&dek)?;
    let blob = write.blob(id, &staged, object_key, wrapped, None, s.clock.now());
    Ok((blob, staged))
}

/// Removes the stored object of an upload whose blob row was never committed. Best effort.
async fn forget(s: &Services, blob: &Blob) {
    let Ok(mut tx) = s.uow.begin().await else {
        return;
    };
    let committed = tx.blobs().get(blob.tenant, blob.id).await;
    drop(tx);
    if matches!(committed, Ok(None)) {
        // The upload's own error is what the uploader needs to see.
        let _ = s.blobs.delete(&blob.object_key).await;
    }
}

/// Runs the pre-commit hooks as the request's creator (anonymous uploads included), then
/// places the stored file in the uploader's subfolder and delivers its `parent` relationship.
/// A rejection creates no subfolder.
async fn receive(
    s: &Services,
    request: &FileRequest,
    uploader: &Uploader,
    file: &Incoming,
) -> Result<RequestUpload, AppError> {
    let accepted = run_hooks(s, request, file).await?;
    let folder = subfolder(s, request, uploader).await?;
    let committed = commit(s, request, &folder, uploader, (file, &accepted)).await?;
    let undo = RemoveUpload {
        node: committed.node,
        upload: committed.upload.clone(),
    };
    s.relationships
        .deliver(request.tenant, &committed.pending, &undo)
        .await?;
    Ok(committed.upload)
}

/// The pre-commit hooks over the stored file, as if it landed in the request's folder (its
/// dated subfolder may not exist yet) under the name the uploader gave.
async fn run_hooks(
    s: &Services,
    request: &FileRequest,
    file: &Incoming,
) -> Result<Accepted, AppError> {
    let target = UploadTarget::NewFile {
        parent: request.folder,
        name: file.name.clone(),
    };
    let input = PreCommitInput {
        target: &target,
        mime_type: &file.mime,
        content: HookContent::Blob(file.blob.clone()),
    };
    pre_commit(s, &creator_ctx(request), input).await
}

/// The uploader's subfolder of today, created by the request's creator if missing. A
/// concurrent upload may create it first; the second try then finds it.
async fn subfolder(
    s: &Services,
    request: &FileRequest,
    uploader: &Uploader,
) -> Result<Node, AppError> {
    let creator = creator_ctx(request);
    let name = uploader.folder_name(s.clock.now())?;
    let path = EnsurePath {
        start: request.folder,
        folders: vec![name.as_str().to_owned()],
        for_file: true,
    };
    match tree::ensure_path(s, &creator, path.clone()).await {
        Err(e) if e.code() == ErrorCode::NameConflict => tree::ensure_path(s, &creator, path).await,
        other => other,
    }
}

/// What the upload's transaction committed.
struct Committed {
    node: Node,
    upload: RequestUpload,
    pending: Vec<OutboxId>,
}

/// Commits the file under the first free name. A quarantined sibling or a concurrent upload
/// can hold a name `find_child` does not see (decision B9); the insert then fails with
/// `name_conflict`, which aborts the transaction, so the next name is tried in a new one.
async fn commit(
    s: &Services,
    request: &FileRequest,
    folder: &Node,
    uploader: &Uploader,
    file: (&Incoming, &Accepted),
) -> Result<Committed, AppError> {
    let mut taken = BTreeSet::new();
    for _ in 0..MAX_NAME_ATTEMPTS {
        match try_commit(s, request, folder, uploader, file, &mut taken).await {
            Err(e) if e.code() == ErrorCode::NameConflict => {}
            other => return other,
        }
    }
    Err(AppError::conflict(
        "no free name for the file; retry the upload",
    ))
}

async fn try_commit(
    s: &Services,
    request: &FileRequest,
    folder: &Node,
    uploader: &Uploader,
    (file, accepted): (&Incoming, &Accepted),
    taken: &mut BTreeSet<NodeName>,
) -> Result<Committed, AppError> {
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    lock_open_request(tx.as_mut(), request, file, now).await?;
    let parent = tx
        .tree()
        .get_for_update(request.tenant, folder.id)
        .await?
        .ok_or_else(|| AppError::link_gone(LinkGone::NodeGone))?;
    let name = free_name(tx.as_mut(), &parent, &file.name, taken).await?;
    let (node, mut version) = new_file(s, request, &parent, name.clone(), (file, accepted), now)?;
    version.blob = store_blob(s, tx.as_mut(), file).await?;
    if let Err(e) = tx.tree().insert(&node).await {
        if e.code() == ErrorCode::NameConflict {
            taken.insert(name);
        }
        return Err(e);
    }
    tx.versions().insert(&version).await?;
    // Counts against the request's creator; an anonymous uploader learns no figure (Q16).
    let meter = Meter::new(&s.settings.quotas.levels, None, now);
    reference_version(tx.as_mut(), meter, &version, Charge::Checked)
        .await
        .map_err(anonymous_refusal)?;
    apply::apply(s, tx.as_mut(), &node, &version, &accepted.writes).await?;
    quarantine(s, tx.as_mut(), &node, now).await?;
    let upload = RequestUpload {
        id: ReceiptId::from_uuid(s.ids.next()),
        tenant: request.tenant,
        request: request.id,
        node: node.id,
        uploader_name: uploader.name.clone(),
        uploader: uploader.subject.clone(),
        size: version.size,
        received_at: now,
    };
    tx.file_requests().record_upload(&upload).await?;
    let pending = enqueue_parents(tx.as_mut(), std::slice::from_ref(&node)).await?;
    tx.commit().await?;
    Ok(Committed {
        node,
        upload,
        pending,
    })
}

/// Inserts the file's blob and keeps its object under the object-key lock (blob GC may have
/// deleted a key it shares with a collected blob). Returns the stored blob's ID; the version
/// adds its reference.
async fn store_blob(s: &Services, tx: &mut dyn Tx, file: &Incoming) -> Result<BlobId, AppError> {
    let stored = tx.blobs().insert_or_get(&file.blob).await?;
    keep_new_object(tx, &*s.blobs, &stored, &file.staged).await?;
    Ok(stored.id)
}

/// A quota refusal as the anonymous uploader sees it: no figures (file-requests spec). It is
/// counted here, on the `share` interface, since the answer no longer carries its scope.
fn anonymous_refusal(err: AppError) -> AppError {
    if err.code() == ErrorCode::QuotaExceeded {
        crate::quota::metrics::count_refusal("share", &err);
        AppError::quota_exceeded_anonymous()
    } else {
        err
    }
}

/// Hides the new file until its scan job clears it.
async fn quarantine(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    now: Timestamp,
) -> Result<(), AppError> {
    tx.tree().quarantine(node.tenant, node.id).await?;
    let job = scan_job(JobId::from_uuid(s.ids.next()), node, now);
    tx.jobs().enqueue(&job).await?;
    Ok(())
}

/// Locks the request and checks it still takes this file: open, and within its count and
/// total with the uploads that committed since the token was resolved.
async fn lock_open_request(
    tx: &mut dyn Tx,
    request: &FileRequest,
    file: &Incoming,
    now: Timestamp,
) -> Result<(), AppError> {
    let current = tx
        .file_requests()
        .get_for_update(request.tenant, request.id)
        .await?
        .ok_or_else(AppError::not_found)?;
    current.open_at(now).map_err(AppError::request_gone)?;
    current.accepts(file.blob.size, &file.mime).map_err(refused)
}

/// The first of `name`, `name (1)`, ... that is neither in `taken` nor a visible child of
/// `parent`.
async fn free_name(
    tx: &mut dyn Tx,
    parent: &Node,
    name: &NodeName,
    taken: &mut BTreeSet<NodeName>,
) -> Result<NodeName, AppError> {
    loop {
        let candidate = name.first_free(true, |n| taken.contains(n));
        let found = tx
            .tree()
            .find_child(parent.tenant, parent.id, &candidate)
            .await?;
        if found.is_none() {
            return Ok(candidate);
        }
        taken.insert(candidate);
    }
}

/// The new file and its first version, created by the request's creator, with the IDs the
/// pre-commit hooks saw.
fn new_file(
    s: &Services,
    request: &FileRequest,
    parent: &Node,
    name: NodeName,
    (file, accepted): (&Incoming, &Accepted),
    at: Timestamp,
) -> Result<(Node, Version), AppError> {
    let new = NewNode {
        id: accepted.node_id,
        kind: NodeKind::File,
        name,
        created_by: request.created_by.clone(),
        at,
    };
    let mut node = Node::child_of(parent, new, s.settings.max_depth)?;
    let version = Version {
        id: accepted.version_id,
        tenant: request.tenant,
        node: node.id,
        number: 1,
        blob: file.blob.id,
        size: file.blob.size,
        mime_type: file.mime.clone(),
        label: None,
        keep_forever: false,
        created_by: request.created_by.clone(),
        created_at: at,
    };
    node.current_version = Some(version.id);
    node.size = version.size;
    node.mime_type = Some(version.mime_type.clone());
    Ok((node, version))
}

/// Undoes an upload whose `parent` relationship could not be delivered: deletes the
/// quarantined file and takes it off the request's totals, unless the scan already settled it.
struct RemoveUpload {
    node: Node,
    upload: RequestUpload,
}

#[async_trait]
impl Compensation for RemoveUpload {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        let (tenant, id) = (self.node.tenant, self.node.id);
        let lock = lock_deletions(tx, tenant).await?;
        let current = tx.tree().get_quarantined_for_update(tenant, id).await?;
        if current.is_none_or(|n| n.revision != self.node.revision) {
            return Ok(GraphUndo::Keep);
        }
        tx.file_requests().remove_upload(&self.upload).await?;
        // Quarantined, so no hold covers it (retention R7, P14).
        delete_subtree_rows(
            tx,
            &lock,
            Meter::counters_only(self.upload.received_at),
            tenant,
            id,
        )
        .await?;
        Ok(GraphUndo::Revert)
    }
}
