//! Who an access key or app password acts as (design D-4a.1, decision C2 of D-4a.6).
//!
//! A credential authenticates to a [`Principal`]: the same [`RequestContext`] a token gives
//! (tenant and subject from the credential, roles and permissions from the `RoleDirectory`,
//! scopes from [`CredentialScope::token_scopes`]) plus the credential's scope. Use cases take
//! `principal.ctx`, so `ReBAC` runs unchanged; the S3 and WebDAV interfaces check
//! `principal.scope` first, through `usecases::object_paths`.
//!
//! - [`scope`]: the read-only and folder-root checks.
//! - [`authenticator`]: [`CredentialVerifier`], the production `CredentialAuthenticator`.
//! - [`cache`]: the per-node credential and role caches.
//! - [`secrets`]: key IDs and secrets, S3 secrets sealed with the tenant KEK, app passwords
//!   hashed with Argon2id.
//! - [`revocation`]: evicting revoked credentials on every node.

pub mod authenticator;
pub mod cache;
pub mod revocation;
pub mod scope;
pub mod secrets;

use rustdrive_domain::{Credential, KeyId};

pub use authenticator::{CredentialSettings, CredentialVerifier};
pub use cache::CachedRoleDirectory;
pub use revocation::RevocationFollower;
pub use scope::CredentialScope;

use crate::context::RequestContext;
use crate::ports::role_directory::RoleGrant;

/// An authenticated S3 or WebDAV caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// What every use case takes.
    pub ctx: RequestContext,
    /// Narrows `ctx`'s access; checked before the use case runs.
    pub scope: CredentialScope,
    /// The credential that authenticated the request (logs, `last_used_at`).
    pub key_id: KeyId,
}

impl Principal {
    /// The principal of `credential`, whose user holds `grant` in its tenant.
    pub fn new(credential: &Credential, grant: RoleGrant) -> Self {
        let scope = CredentialScope {
            read_only: credential.read_only,
            root: credential.root,
        };
        Self {
            ctx: RequestContext {
                install_permissions: std::collections::BTreeSet::new(),
                tenant: credential.tenant,
                subject: credential.subject.clone(),
                roles: grant.roles,
                permissions: grant.permissions,
                scopes: scope.token_scopes(),
                request_id: None,
            },
            scope,
            key_id: credential.key_id.clone(),
        }
    }

    /// The same principal for the request with correlation ID `id`.
    #[must_use]
    pub fn for_request(mut self, id: Option<String>) -> Self {
        self.ctx.request_id = id;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rustdrive_domain::{CredentialKind, NodeId, Permission, Role, Scope, SubjectId, TenantId};
    use uuid::Uuid;

    use super::*;

    fn credential(read_only: bool) -> Credential {
        Credential {
            key_id: KeyId::generate(&[3; KeyId::RANDOM_BYTES]),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            subject: SubjectId::new("alice"),
            kind: CredentialKind::S3,
            label: "backup".into(),
            read_only,
            root: Some(NodeId::from_uuid(Uuid::from_u128(9))),
            expires_at: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            last_used_at: None,
        }
    }

    #[test]
    fn tenant_and_subject_come_from_the_credential_and_roles_from_the_directory() {
        let principal = Principal::new(&credential(false), RoleGrant::of_roles([Role::Member]));
        assert_eq!(
            principal.ctx.tenant,
            TenantId::from_uuid(Uuid::from_u128(1))
        );
        assert_eq!(principal.ctx.subject, SubjectId::new("alice"));
        assert_eq!(principal.ctx.roles, BTreeSet::from([Role::Member]));
        assert!(principal.ctx.has_permission(Permission::CreateSharedDrive));
        assert_eq!(
            principal.ctx.scopes,
            BTreeSet::from([Scope::Read, Scope::Write])
        );
        assert_eq!(principal.scope.root, credential(false).root);
        assert_eq!(principal.key_id, credential(false).key_id);
    }

    #[test]
    fn a_read_only_credential_carries_only_the_read_scope() {
        let principal = Principal::new(&credential(true), RoleGrant::default());
        assert_eq!(principal.ctx.scopes, BTreeSet::from([Scope::Read]));
        assert!(principal.ctx.roles.is_empty(), "no roles, no permissions");
        assert!(principal.ctx.require_scope(Scope::Write).is_err());
        assert!(principal.scope.read_only);
    }

    #[test]
    fn the_request_id_is_set_per_request() {
        let principal = Principal::new(&credential(false), RoleGrant::default());
        let principal = principal.for_request(Some("req-1".into()));
        assert_eq!(principal.ctx.request_id.as_deref(), Some("req-1"));
    }
}
