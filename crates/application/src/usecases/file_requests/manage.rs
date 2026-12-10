//! Creating, listing, changing, closing and deleting file requests (task 6.1).
//!
//! With a catalog (phase 8, T7) a request's token hash is reserved there before the request is
//! stored, and released once it is closed or deleted: its token then answers as an unknown
//! one.

use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, EventKind, FileRequest, FileRequestId, NewEvent, NodeId, Scope, Timestamp, UploadLimits,
};

use super::token::{self, CreatedRequest};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::tenancy::token_key;
use crate::usecases::{Services, access};

const MAX_TITLE_CHARS: usize = 255;
const MAX_INSTRUCTIONS_CHARS: usize = 4000;
const MAX_MIME_TYPES: usize = 50;
const MAX_MIME_TYPE_LEN: usize = 127;

/// What a new request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFileRequest {
    pub folder: NodeId,
    pub title: String,
    pub instructions: Option<String>,
    pub limits: UploadLimits,
    pub require_sign_in: bool,
    pub expires_at: Option<Timestamp>,
}

/// A change to a request; `None` keeps a field as it is. `closed: Some(true)` closes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestChanges {
    pub title: Option<String>,
    pub instructions: Option<String>,
    pub max_file_bytes: Option<u64>,
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
    pub allowed_mime_types: Option<Vec<String>>,
    pub require_sign_in: Option<bool>,
    pub expires_at: Option<Timestamp>,
    pub closed: Option<bool>,
}

/// Creates a request on a folder the caller can write, with a fresh token that only this
/// answer carries.
///
/// Fails with `not_found` when the caller cannot read the folder, `forbidden` without write
/// access, `invalid_request` for a file, a trashed folder or invalid settings.
pub async fn create_request(
    s: &Services,
    ctx: &RequestContext,
    cmd: NewFileRequest,
) -> Result<CreatedRequest, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.folder, Access::Write).await?;
    let now = s.clock.now();
    future(cmd.expires_at, now)?;
    let secret = token::generate()?;
    let token_hash = token::hash(&secret);
    let key = token_key(&token_hash);
    let store = async {
        let mut tx = s.uow.begin().await?;
        let folder = tx
            .tree()
            .get_for_update(ctx.tenant, cmd.folder)
            .await?
            .ok_or_else(AppError::not_found)?;
        folder.ensure_live_folder()?;
        let request = FileRequest {
            id: FileRequestId::from_uuid(s.ids.next()),
            tenant: ctx.tenant,
            drive: folder.drive,
            folder: folder.id,
            title: cmd.title.trim().to_owned(),
            instructions: cmd.instructions,
            limits: normalized(cmd.limits),
            require_sign_in: cmd.require_sign_in,
            token_hash,
            expires_at: cmd.expires_at,
            closed_at: None,
            uploads: 0,
            bytes: 0,
            created_by: ctx.subject.clone(),
            created_at: now,
        };
        validate(s, &request)?;
        tx.file_requests().insert(&request).await?;
        let event =
            event(ctx, EventKind::FileRequestCreated, &request).field("title", &*request.title);
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(request)
    };
    let request = s
        .routes
        .reserved(RoutingKeyKind::FileRequest, &key, ctx.tenant, store)
        .await?;

    let token = token::encode(&secret);
    let base = s.settings.file_requests.public_base_url.as_deref();
    Ok(CreatedRequest {
        url: token::url(base, &token),
        token,
        request,
    })
}

/// The folder's requests, newest first: all of them for a caller with `manage` on it, the
/// caller's own for one with `write` (403 for readers, 404 for anyone else).
pub async fn list_requests(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
    page: &PageRequest,
) -> Result<Page<FileRequest>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let level = access::authorize_node(s, ctx, folder, Access::Write).await?;
    let only = (!level.allows(Access::Manage)).then_some(&ctx.subject);
    let mut tx = s.uow.begin().await?;
    let found = tx
        .file_requests()
        .list_for_folder(ctx.tenant, folder, only, page)
        .await?;
    tx.rollback().await?;
    Ok(found)
}

/// Changes a request's settings, or closes it. Closing keeps the files already uploaded; a
/// closed request cannot be reopened.
pub async fn update_request(
    s: &Services,
    ctx: &RequestContext,
    id: FileRequestId,
    changes: RequestChanges,
) -> Result<FileRequest, AppError> {
    ctx.require_scope(Scope::Write)?;
    authorize_manager(s, ctx, id).await?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let before = locked(tx.file_requests(), ctx, id).await?;
    let mut request = before.clone();
    future(changes.expires_at, now)?;
    let close = apply(&mut request, &changes)?;
    validate(s, &request)?;
    if request != before {
        tx.file_requests().update(&request).await?;
        let event = event(ctx, EventKind::FileRequestUpdated, &request);
        tx.events().append(&event).await?;
    }
    if close {
        tx.file_requests().close(ctx.tenant, id, now).await?;
        request.closed_at = Some(now);
        let event = event(ctx, EventKind::FileRequestClosed, &request);
        tx.events().append(&event).await?;
    }
    tx.commit().await?;
    if close {
        release(s, &request).await;
    }
    Ok(request)
}

/// Deletes a request; the files it received stay in the folder.
pub async fn delete_request(
    s: &Services,
    ctx: &RequestContext,
    id: FileRequestId,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    authorize_manager(s, ctx, id).await?;
    let mut tx = s.uow.begin().await?;
    let request = locked(tx.file_requests(), ctx, id).await?;
    tx.file_requests().delete(ctx.tenant, id).await?;
    let event = event(ctx, EventKind::FileRequestDeleted, &request);
    tx.events().append(&event).await?;
    tx.commit().await?;
    release(s, &request).await;
    Ok(())
}

/// Gives the routing key of a closed or deleted request back (T7).
async fn release(s: &Services, request: &FileRequest) {
    let key = token_key(&request.token_hash);
    s.routes
        .release(RoutingKeyKind::FileRequest, &key, request.tenant)
        .await;
}

/// Fails unless the caller may manage request `id`: its creator while they can write the
/// folder, or anyone with `manage` on it. 404 for a request of another tenant or a caller who
/// cannot read the folder, 403 for one who can.
async fn authorize_manager(
    s: &Services,
    ctx: &RequestContext,
    id: FileRequestId,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let request = tx.file_requests().get(ctx.tenant, id).await?;
    tx.rollback().await?;
    let request = request.ok_or_else(AppError::not_found)?;
    let needed = if request.created_by == ctx.subject {
        Access::Write
    } else {
        Access::Manage
    };
    access::authorize_node(s, ctx, request.folder, needed).await?;
    Ok(())
}

async fn locked(
    repo: &mut dyn crate::ports::FileRequestRepo,
    ctx: &RequestContext,
    id: FileRequestId,
) -> Result<FileRequest, AppError> {
    repo.get_for_update(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// Applies `changes`; returns whether they close the request.
fn apply(request: &mut FileRequest, changes: &RequestChanges) -> Result<bool, AppError> {
    if changes.closed == Some(false) && request.closed_at.is_some() {
        return Err(AppError::invalid(
            "a closed file request cannot be reopened",
        ));
    }
    if let Some(title) = &changes.title {
        title.trim().clone_into(&mut request.title);
    }
    if let Some(instructions) = &changes.instructions {
        request.instructions = Some(instructions.clone());
    }
    let limits = &mut request.limits;
    limits.max_file_bytes = changes.max_file_bytes.or(limits.max_file_bytes);
    limits.max_files = changes.max_files.or(limits.max_files);
    limits.max_total_bytes = changes.max_total_bytes.or(limits.max_total_bytes);
    if let Some(types) = &changes.allowed_mime_types {
        limits.allowed_mime_types = normalized_types(types);
    }
    request.require_sign_in = changes.require_sign_in.unwrap_or(request.require_sign_in);
    if changes.expires_at.is_some() {
        request.expires_at = changes.expires_at;
    }
    Ok(changes.closed == Some(true) && request.closed_at.is_none())
}

fn normalized(mut limits: UploadLimits) -> UploadLimits {
    limits.allowed_mime_types = normalized_types(&limits.allowed_mime_types);
    limits
}

fn normalized_types(types: &[String]) -> Vec<String> {
    let mut out: Vec<String> = types
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Fails unless a new expiry lies ahead.
fn future(expires_at: Option<Timestamp>, now: Timestamp) -> Result<(), AppError> {
    if expires_at.is_some_and(|at| at <= now) {
        return Err(AppError::invalid("expiresAt must be in the future"));
    }
    Ok(())
}

/// Checks a request's settings against the schema and the deployment's caps.
fn validate(s: &Services, request: &FileRequest) -> Result<(), AppError> {
    let title = request.title.chars().count();
    if title == 0 || title > MAX_TITLE_CHARS {
        return Err(AppError::invalid("title must be 1 to 255 characters"));
    }
    if request
        .instructions
        .as_ref()
        .is_some_and(|i| i.chars().count() > MAX_INSTRUCTIONS_CHARS)
    {
        return Err(AppError::invalid(
            "instructions must be at most 4000 characters",
        ));
    }
    validate_limits(&request.limits, s.settings.file_requests.max_file_bytes)
}

fn validate_limits(limits: &UploadLimits, cap: u64) -> Result<(), AppError> {
    if limits.max_file_bytes == Some(0)
        || limits.max_files == Some(0)
        || limits.max_total_bytes == Some(0)
    {
        return Err(AppError::invalid("limits must be greater than zero"));
    }
    if limits.max_file_bytes.is_some_and(|max| max > cap) {
        return Err(AppError::invalid(format!(
            "maxFileBytes may be at most {cap} in this deployment"
        )));
    }
    if limits.allowed_mime_types.len() > MAX_MIME_TYPES {
        return Err(AppError::invalid("at most 50 allowed MIME types"));
    }
    match limits
        .allowed_mime_types
        .iter()
        .find(|t| !is_mime_pattern(t))
    {
        Some(bad) => Err(AppError::invalid(format!(
            "{bad:?} is not a MIME type such as application/pdf or image/*"
        ))),
        None => Ok(()),
    }
}

/// `type/subtype` or `type/*`, without spaces or parameters.
fn is_mime_pattern(value: &str) -> bool {
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    value.len() <= MAX_MIME_TYPE_LEN
        && value
            .split_once('/')
            .is_some_and(|(major, minor)| token(major) && (minor == "*" || token(minor)))
}

/// An event about `request`, on its folder.
fn event(ctx: &RequestContext, kind: EventKind, request: &FileRequest) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .drive(request.drive)
        .node_id(request.folder)
        .field("request", request.id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_patterns_are_type_slash_subtype_or_a_wildcard() {
        for good in [
            "application/pdf",
            "image/*",
            "application/vnd.ms-excel",
            "text/x-c++",
        ] {
            assert!(is_mime_pattern(good), "{good}");
        }
        for bad in [
            "pdf",
            "*/*x",
            "image/",
            "/png",
            "text/plain; charset=utf-8",
            "a b/c",
        ] {
            assert!(!is_mime_pattern(bad), "{bad}");
        }
    }

    #[test]
    fn limits_must_be_positive_and_within_the_deployment_cap() {
        let ok = UploadLimits {
            max_file_bytes: Some(10),
            ..UploadLimits::default()
        };
        assert!(validate_limits(&ok, 10).is_ok());
        assert!(validate_limits(&ok, 9).is_err());
        let zero = UploadLimits {
            max_files: Some(0),
            ..UploadLimits::default()
        };
        assert!(validate_limits(&zero, 10).is_err());
    }
}
