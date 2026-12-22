//! Who is calling, in which tenant, with which roles, permissions and scopes.

use std::collections::BTreeSet;

use rustdrive_domain::{InstallPermission, Permission, Role, Scope, SubjectId, TenantId};

use crate::error::{AppError, ErrorCode};

/// The authenticated caller of one request. Built by the HTTP extractor through
/// [`crate::auth::RequestAuthenticator`]; every use case takes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub tenant: TenantId,
    pub subject: SubjectId,
    pub roles: BTreeSet<Role>,
    /// Effective product permissions: role table ∪ `org_permissions` (decision A4).
    pub permissions: BTreeSet<Permission>,
    /// Install permissions held in the operator organization (tui-console K11): empty unless
    /// the operator API is enabled and the caller holds one there, whatever tenant the request
    /// selected.
    pub install_permissions: BTreeSet<InstallPermission>,
    pub scopes: BTreeSet<Scope>,
    /// Correlation ID of the request, for logs.
    pub request_id: Option<String>,
}

impl RequestContext {
    /// `subject` in `tenant` with no roles, permissions or scopes: for asking what somebody
    /// else, or somebody whose token is long gone, may do. The [`crate::ports::AuthzPort`]
    /// adapters decide on tenant and subject alone, so nothing is missing for them.
    pub fn bare(tenant: TenantId, subject: SubjectId) -> Self {
        Self {
            tenant,
            subject,
            roles: BTreeSet::new(),
            permissions: BTreeSet::new(),
            install_permissions: BTreeSet::new(),
            scopes: BTreeSet::new(),
            request_id: None,
        }
    }

    pub fn has_scope(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// 403 `insufficient_scope` unless the token carries `scope`.
    pub fn require_scope(&self, scope: Scope) -> Result<(), AppError> {
        if self.has_scope(scope) {
            Ok(())
        } else {
            Err(AppError::new(
                ErrorCode::InsufficientScope,
                format!("this operation needs the `{}` scope", scope.as_str()),
            ))
        }
    }

    pub fn has_permission(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }

    /// 403 `forbidden` unless the caller holds `permission`.
    pub fn require_permission(&self, permission: Permission) -> Result<(), AppError> {
        if self.has_permission(permission) {
            Ok(())
        } else {
            Err(AppError::forbidden(format!(
                "this operation needs the `{}` permission",
                permission.as_str()
            )))
        }
    }

    /// Guests only: no personal drive (decision A12).
    pub fn is_guest_only(&self) -> bool {
        !self.roles.iter().any(|r| r.has_personal_drive())
    }

    /// Whether the caller holds `permission` in the operator organization (K11).
    pub fn has_install_permission(&self, permission: InstallPermission) -> bool {
        self.install_permissions.contains(&permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn ctx(roles: &[Role], scopes: &[Scope]) -> RequestContext {
        RequestContext {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            subject: SubjectId::new("alice"),
            roles: roles.iter().copied().collect(),
            permissions: BTreeSet::from([Permission::CreateSharedDrive]),
            install_permissions: BTreeSet::new(),
            scopes: scopes.iter().copied().collect(),
            request_id: None,
        }
    }

    #[test]
    fn missing_scope_is_insufficient_scope() {
        let c = ctx(&[Role::Member], &[Scope::Read]);
        assert!(c.require_scope(Scope::Read).is_ok());
        let err = c.require_scope(Scope::Write).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InsufficientScope);
    }

    #[test]
    fn missing_permission_is_forbidden() {
        let c = ctx(&[Role::Member], &[Scope::Read]);
        assert!(c.require_permission(Permission::CreateSharedDrive).is_ok());
        let err = c.require_permission(Permission::AdminAudit).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    #[test]
    fn guest_only_callers_are_recognized() {
        assert!(ctx(&[Role::Guest], &[]).is_guest_only());
        assert!(!ctx(&[Role::Guest, Role::Member], &[]).is_guest_only());
    }
}
