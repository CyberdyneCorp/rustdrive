//! Issuing, listing and revoking access keys and app passwords (task 1.4; design D-4a.1,
//! decisions C2, C15 and C16 of D-4a.6).
//!
//! - Creating needs the `rustdrive:write` scope and the admin or member role (guests 403, with
//!   an `authz.denied` entry). A scope root must be a node the caller can read (else 404, as
//!   for any unreadable node, whether it exists or not) and a folder outside the trash (else
//!   400). The secret is returned once: S3 secrets are stored sealed, app passwords hashed
//!   (`credentials::secrets`). Writes the audited `access_key.created`.
//! - Listing shows the caller's own credentials in the tenant, newest first, never a secret.
//! - Revoking is for the owner, or a tenant admin holding the `rustdrive:admin` scope; anyone
//!   else, and a key of another tenant, gets 404. The row is deleted and the audited
//!   `access_key.revoked` written in the same transaction; every node's credential cache
//!   follows it (`credentials::revocation`).
//! - With a catalog (phase 8, T7) the key ID is reserved there before the credential is
//!   stored, so the S3 and WebDAV gateways can route it, and released once it is revoked.

use rustdrive_domain::credential::valid_label;
use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, Credential, CredentialKind, CredentialSecret, EventKind, KeyId, NewEvent, NodeId, Role,
    Scope, Timestamp,
};
use time::format_description::well_known::Rfc3339;

use crate::context::RequestContext;
use crate::credentials::secrets;
use crate::error::{AppError, ErrorCode};
use crate::ports::StoredCredential;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

#[cfg(test)]
mod tests;

/// Who may create credentials: everyone but guests.
const CREATORS: [Role; 2] = [Role::Admin, Role::Member];
/// Fresh key IDs tried before giving up on collisions (85 random bits: never needed twice).
const KEY_ID_ATTEMPTS: usize = 3;

/// A credential to create, as the caller asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccessKey {
    pub kind: CredentialKind,
    pub label: String,
    pub read_only: bool,
    /// Limits the credential to this folder's subtree.
    pub root: Option<NodeId>,
    /// Must be in the future.
    pub expires_at: Option<Timestamp>,
}

/// A created credential with the only copy of its secret.
#[derive(Debug, Clone)]
pub struct CreatedAccessKey {
    pub credential: Credential,
    pub secret: CredentialSecret,
}

/// Creates a credential for the caller and writes `access_key.created`.
pub async fn create_access_key(
    s: &Services,
    ctx: &RequestContext,
    cmd: NewAccessKey,
) -> Result<CreatedAccessKey, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::require_role_for(s, ctx, &CREATORS, "access_keys.create").await?;
    valid_label(&cmd.label)?;
    let now = s.clock.now();
    if cmd.expires_at.is_some_and(|at| at <= now) {
        return Err(AppError::invalid("expiresAt must be in the future"));
    }
    if let Some(root) = cmd.root {
        check_root(s, ctx, root).await?;
    }
    let secret = secrets::new_secret(cmd.kind)?;
    for _ in 0..KEY_ID_ATTEMPTS {
        let credential = Credential {
            key_id: secrets::new_key_id()?,
            tenant: ctx.tenant,
            subject: ctx.subject.clone(),
            kind: cmd.kind,
            label: cmd.label.clone(),
            read_only: cmd.read_only,
            root: cmd.root,
            expires_at: cmd.expires_at,
            created_at: now,
            last_used_at: None,
        };
        let key = credential.key_id.as_str();
        let stored = s.routes.reserved(
            RoutingKeyKind::AccessKey,
            key,
            ctx.tenant,
            insert(s, ctx, &credential, &secret),
        );
        match stored.await {
            Err(e) if e.is(ErrorCode::Conflict) => {}
            Err(e) => return Err(e),
            Ok(()) => return Ok(CreatedAccessKey { credential, secret }),
        }
    }
    Err(AppError::internal("no free key ID after several attempts"))
}

/// Stores `credential` with what is kept of `secret`, and its event, in one transaction.
async fn insert(
    s: &Services,
    ctx: &RequestContext,
    credential: &Credential,
    secret: &CredentialSecret,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let what = (credential.tenant, &credential.key_id, credential.kind);
    let checks = &s.settings.links.password_checks;
    let stored = StoredCredential {
        credential: credential.clone(),
        secret: secrets::protect(&s.keys, checks, tx.tenants(), what, secret).await?,
    };
    tx.credentials().insert(&stored).await?;
    tx.events().append(&created_event(ctx, credential)).await?;
    tx.commit().await
}

/// A scope root must be readable (else 404) and a live folder (else 400).
async fn check_root(s: &Services, ctx: &RequestContext, root: NodeId) -> Result<(), AppError> {
    access::authorize_node(s, ctx, root, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(ctx.tenant, root).await?;
    tx.rollback().await?;
    let node = node.ok_or_else(AppError::not_found)?;
    if !node.is_folder() || node.is_trashed() {
        return Err(AppError::invalid(
            "a scope root is a folder that is not in the trash",
        ));
    }
    Ok(())
}

/// One page of the caller's own credentials, newest first.
pub async fn list_access_keys(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<Credential>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    let keys = tx
        .credentials()
        .list(ctx.tenant, &ctx.subject, page)
        .await?;
    tx.rollback().await?;
    Ok(keys)
}

/// Revokes credential `id` and writes `access_key.revoked`. A malformed ID is 400.
pub async fn revoke_access_key(
    s: &Services,
    ctx: &RequestContext,
    id: &str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    let key = KeyId::parse(id)?;
    let mut tx = s.uow.begin().await?;
    let credential = tx
        .credentials()
        .get(ctx.tenant, &key)
        .await?
        .filter(|c| may_revoke(ctx, c))
        .ok_or_else(AppError::not_found)?;
    if !tx.credentials().delete(ctx.tenant, &key).await? {
        return Err(AppError::not_found());
    }
    tx.events().append(&revoked_event(ctx, &credential)).await?;
    tx.commit().await?;
    s.routes
        .release(RoutingKeyKind::AccessKey, key.as_str(), ctx.tenant)
        .await;
    Ok(())
}

/// The owner, or a tenant admin acting with the admin scope.
fn may_revoke(ctx: &RequestContext, credential: &Credential) -> bool {
    credential.subject == ctx.subject
        || (ctx.roles.contains(&Role::Admin) && ctx.has_scope(Scope::Admin))
}

fn created_event(ctx: &RequestContext, credential: &Credential) -> NewEvent {
    let mut event = key_event(ctx, EventKind::AccessKeyCreated, credential)
        .field("label", credential.label.as_str())
        .field("read_only", credential.read_only);
    if let Some(root) = credential.root {
        event = event.field("root_id", root.to_string());
    }
    if let Some(at) = credential
        .expires_at
        .and_then(|at| at.format(&Rfc3339).ok())
    {
        event = event.field("expires_at", at);
    }
    event
}

fn revoked_event(ctx: &RequestContext, credential: &Credential) -> NewEvent {
    key_event(ctx, EventKind::AccessKeyRevoked, credential)
}

/// The fields both events carry: never the secret.
fn key_event(ctx: &RequestContext, kind: EventKind, credential: &Credential) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .field("key_id", credential.key_id.as_str())
        .field("kind", credential.kind.as_str())
        .field("owner", credential.subject.as_str())
}
