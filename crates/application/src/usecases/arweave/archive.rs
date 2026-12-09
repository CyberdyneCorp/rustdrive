//! `POST /v1/files/{fileId}/arweave`: the estimate, then the confirmed archive (task 3.3;
//! decisions C3, C8, C10 and C12).
//!
//! Both calls need `rustdrive:write`, `drive.storage.arweave_upload` and write access to the
//! file (404 when the caller cannot read it, 403 when they can but may not write), then
//! `arweave.mode` on (503 `unavailable` otherwise). Both size the file's current version the
//! same way: the bytes the upload sends (the stored ciphertext for `full`, the proof for
//! `anchor`); an item larger than `arweave.max_item_bytes` is 413.
//!
//! - Without a token the answer is the estimate: the size at the gateway's price plus
//!   `arweave.price_margin_percent`, and a confirmation token bound to the file, its current
//!   version, the mode and the size, which keeps the previewed cost. Nothing is reserved or
//!   uploaded.
//! - With the token, the size is computed again and must match what the token was issued for
//!   (409 `confirmation_invalid` otherwise: a new version needs a new estimate). The price is
//!   not asked again: the gateway's price moves with the network and exchange rates, and the
//!   user accepted the previewed cost, which is what is reserved. One transaction redeems the
//!   token, reserves that cost from the tenant's credits (402 `insufficient_credits` when
//!   short, and then nothing is marked or queued), records the archive `pending`, queues
//!   `arweave.upload` and writes the audited `arweave.archive_requested` event.
//!
//! [`file_archives`] lists a file's archives with their `shredded` flag for the storage state:
//! a full copy is shredded once its blob's DEK or the tenant KEK that wrapped it is destroyed
//! (decision C2). An anchor holds no ciphertext, so shredding does not apply to it: its proof
//! stays public and verifiable, and its flag is always `false`.

use rustdrive_domain::{
    Access, ArchiveId, ArchiveMode, ArchiveState, ArweaveArchive, Blob, BlobState,
    ConfirmationAction, CreditRef, CreditRefKind, EventKind, JobId, KekState, NewEvent, Node,
    NodeId, NodeKind, Permission, Scope, TenantId, Version, Winston,
};
use serde_json::json;

use super::anchor_file::AnchorProof;
use super::upload;
use crate::confirmations::{ConfirmRequest, Confirmations, IssuedToken};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::publishing::{ArweaveSettings, Publishing};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// What the user accepts with a full archive.
pub const FULL_NOTICE: &str = "Arweave storage is permanent: this upload can never be deleted. \
Only the encrypted content is uploaded; destroying its key (crypto-shredding) makes the copy \
unreadable but does not remove it.";

/// What the user accepts with an anchor-only archive.
pub const ANCHOR_NOTICE: &str = "Arweave storage is permanent: this proof can never be deleted. \
It holds the SHA-256 of the file's content, its size, type and the time, and no file bytes; \
anyone who has the same file can confirm that it was anchored.";

/// What the caller asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveInput {
    pub mode: ArchiveMode,
    /// The estimate's token; `None` asks for the estimate.
    pub confirmation_token: Option<String>,
}

/// The estimate and the token that confirms it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    pub mode: ArchiveMode,
    /// Bytes uploaded.
    pub size: u64,
    /// Reserved on confirmation, margin included.
    pub cost: Winston,
    /// The tenant's balance now.
    pub balance: Winston,
    pub notice: &'static str,
    pub token: IssuedToken,
}

/// What [`archive`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveOutcome {
    /// No token: the estimate (200).
    Estimate(Estimate),
    /// A valid token: the archive, `pending` (202).
    Started(ArweaveArchive),
}

/// One archive and whether its copy can still be decrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveView {
    pub archive: ArweaveArchive,
    /// A full archive whose content key was destroyed: the permanent copy can no longer be
    /// decrypted. Always `false` for an anchor, whose public proof shredding does not erase.
    pub shredded: bool,
}

/// The file version an archive is for.
struct Target {
    node: Node,
    version: Version,
    blob: Blob,
}

/// What an archive of a target sends and costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quote {
    mode: ArchiveMode,
    size: u64,
    cost: Winston,
}

/// Estimates or (with the estimate's token) starts an archive of `file`'s current version.
pub async fn archive(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    file: NodeId,
    input: ArchiveInput,
) -> Result<ArchiveOutcome, AppError> {
    ctx.require_scope(Scope::Write)?;
    let operation = Some("arweave.archive");
    access::require_permission_for(s, ctx, Permission::ArweaveUpload, operation).await?;
    access::authorize_node_for(s, ctx, file, Access::Write, operation).await?;
    let arweave = publishing.arweave()?;
    let target = load_target(s, ctx.tenant, file).await?;
    let settings = &publishing.arweave_settings;
    let size = item_size(s, settings, &target, input.mode).await?;
    match input.confirmation_token {
        None => {
            let cost = arweave
                .price(size)
                .await?
                .with_margin(settings.price_margin_percent);
            let quote = Quote {
                mode: input.mode,
                size,
                cost,
            };
            estimate(s, publishing, ctx, &target, quote).await
        }
        Some(token) => confirm(s, ctx, &target, input.mode, size, &token).await,
    }
}

async fn estimate(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    target: &Target,
    quote: Quote,
) -> Result<ArchiveOutcome, AppError> {
    let params = params(target, quote.mode, quote.size);
    let request = confirm_request(target, &params);
    let confirmations = &publishing.confirmations;
    let token = confirmations
        .issue_priced(s, ctx, &request, quote.cost)
        .await?;
    let mut tx = s.uow.begin().await?;
    let balance = tx.credits().balance(ctx.tenant).await?;
    drop(tx);
    let notice = match quote.mode {
        ArchiveMode::Full => FULL_NOTICE,
        ArchiveMode::Anchor => ANCHOR_NOTICE,
    };
    Ok(ArchiveOutcome::Estimate(Estimate {
        mode: quote.mode,
        size: quote.size,
        cost: quote.cost,
        balance,
        notice,
        token,
    }))
}

/// Redeems `token` for an archive of `target` in `mode` sending `size` bytes, and starts it at
/// the cost the token previewed.
async fn confirm(
    s: &Services,
    ctx: &RequestContext,
    target: &Target,
    mode: ArchiveMode,
    size: u64,
    token: &str,
) -> Result<ArchiveOutcome, AppError> {
    let now = s.clock.now();
    let params = params(target, mode, size);
    let request = confirm_request(target, &params);
    let mut tx = s.uow.begin().await?;
    let cost = Confirmations::redeem_priced(&mut *tx, ctx, now, token, &request)
        .await?
        // An archive token always keeps its cost; one without is not an estimate's.
        .ok_or_else(AppError::confirmation_invalid)?;
    let archive = ArweaveArchive {
        id: ArchiveId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        node: target.node.id,
        version: target.version.id,
        blob: target.blob.id,
        mode,
        state: ArchiveState::Pending,
        cost,
        item_id: None,
        bundle_tx: None,
        confirmations: 0,
        requested_by: ctx.subject.clone(),
        failed_reason: None,
        created_at: now,
        submitted_at: None,
        updated_at: now,
    };
    let reference = CreditRef {
        kind: CreditRefKind::Archive,
        id: archive.id.as_uuid(),
    };
    tx.credits()
        .reserve(ctx.tenant, cost, reference, Some(&ctx.subject), now)
        .await?;
    tx.arweave_archives().insert(&archive).await?;
    let job_id = JobId::from_uuid(s.ids.next());
    tx.jobs().enqueue(&upload::job(job_id, &archive)).await?;
    tx.events()
        .append(&requested_event(target, &archive))
        .await?;
    tx.commit().await?;
    Ok(ArchiveOutcome::Started(archive))
}

/// The file, its current version and that version's blob, which must still be readable.
async fn load_target(s: &Services, tenant: TenantId, file: NodeId) -> Result<Target, AppError> {
    let mut tx = s.uow.begin().await?;
    let node = tx
        .tree()
        .get(tenant, file)
        .await?
        .ok_or_else(AppError::not_found)?;
    if node.kind != NodeKind::File {
        return Err(AppError::invalid("only files can be archived"));
    }
    let current = node.current_version.ok_or_else(AppError::not_found)?;
    let version = tx
        .version_history()
        .get(tenant, current)
        .await?
        .ok_or_else(AppError::not_found)?;
    let blob = tx.blobs().get(tenant, version.blob).await?.ok_or_else(|| {
        AppError::internal(format!("blob {} of a version is missing", version.blob))
    })?;
    if is_shredded(&mut *tx, &blob).await? {
        return Err(AppError::new(
            ErrorCode::ContentDestroyed,
            "the content's key was destroyed",
        ));
    }
    Ok(Target {
        node,
        version,
        blob,
    })
}

/// The bytes an archive of `target` in `mode` sends; 413 above `arweave.max_item_bytes`.
async fn item_size(
    s: &Services,
    settings: &ArweaveSettings,
    target: &Target,
    mode: ArchiveMode,
) -> Result<u64, AppError> {
    let size = match mode {
        ArchiveMode::Full => s.blobs.head(&target.blob.object_key).await?.size,
        ArchiveMode::Anchor => {
            AnchorProof::encoded_len(target.version.size, &target.version.mime_type)?
        }
    };
    if size > settings.max_item_bytes {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "the archive would be {size} bytes; at most {} are allowed",
                settings.max_item_bytes
            ),
        ));
    }
    Ok(size)
}

/// What the token binds: the file, its current version, the mode and the size. The cost is
/// kept with the token itself ([`Confirmations::issue_priced`]).
fn params(target: &Target, mode: ArchiveMode, size: u64) -> serde_json::Value {
    json!({
        "fileId": target.node.id.to_string(),
        "versionId": target.version.id.to_string(),
        "mode": mode.as_str(),
        "size": size,
    })
}

fn confirm_request<'a>(target: &Target, params: &'a serde_json::Value) -> ConfirmRequest<'a> {
    ConfirmRequest {
        action: ConfirmationAction::ArweaveArchive,
        target: target.node.id.as_uuid(),
        params,
    }
}

fn requested_event(target: &Target, archive: &ArweaveArchive) -> NewEvent {
    NewEvent::new(
        archive.tenant,
        EventKind::ArweaveArchiveRequested,
        Some(archive.requested_by.clone()),
    )
    .node(&target.node)
    .field("archiveId", archive.id.to_string())
    .field("versionId", archive.version.to_string())
    .field("mode", archive.mode.as_str())
    .field("cost", archive.cost.to_string())
}

/// `file`'s archives, newest first, each with whether its copy is shredded.
pub async fn file_archives(
    tx: &mut dyn Tx,
    tenant: TenantId,
    file: NodeId,
) -> Result<Vec<ArchiveView>, AppError> {
    let archives = tx.arweave_archives().for_file(tenant, file).await?;
    let mut views = Vec::with_capacity(archives.len());
    for archive in archives {
        let shredded = match archive.mode {
            ArchiveMode::Full => match tx.blobs().get(tenant, archive.blob).await? {
                Some(blob) => is_shredded(tx, &blob).await?,
                // No blob row: nothing Rustdrive holds can decrypt the copy any more.
                None => true,
            },
            // An anchor uploaded no ciphertext: its public proof outlives any key.
            ArchiveMode::Anchor => false,
        };
        views.push(ArchiveView { archive, shredded });
    }
    Ok(views)
}

/// Whether `blob`'s DEK, or the tenant KEK that wrapped it, was destroyed.
pub async fn is_shredded(tx: &mut dyn Tx, blob: &Blob) -> Result<bool, AppError> {
    if blob.state == BlobState::Destroyed || blob.wrapped_dek.is_none() {
        return Ok(true);
    }
    let kek = tx.tenants().kek(blob.tenant, blob.kek_version).await?;
    Ok(kek.is_none_or(|k| k.state == KekState::Destroyed))
}
