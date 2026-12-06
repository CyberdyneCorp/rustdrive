//! Reads and replaces the tenant's allowlist (admins only; audited as
//! `tenant.egress_updated`).
//!
//! W2-EGRESS writes this module. [`authorize`] is fixed by W1-CORE so that the contract stubs
//! already refuse callers without the admin role.

use rustdrive_domain::{Role, Scope};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// `rustdrive:admin` and the tenant admin role: 403 `insufficient_scope` or `forbidden` (and
/// `authz.denied`) otherwise.
pub async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_role_for(s, ctx, &[Role::Admin], operation).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

    #[tokio::test]
    async fn only_admins_with_the_admin_scope_pass() {
        let world = FakeWorld::new();
        let s = &world.services;
        let admin = world.admin_ctx("root");
        assert!(authorize(s, &admin, "egress.get").await.is_ok());

        let mut member = world.ctx("ada");
        member.scopes.insert(Scope::Admin);
        let err = authorize(s, &member, "egress.get").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);

        let mut reader = world.admin_ctx("root");
        reader.scopes.remove(&Scope::Admin);
        let err = authorize(s, &reader, "egress.get").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InsufficientScope);
    }
}
