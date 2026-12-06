//! Reads and replaces the tenant's allowlist (admins only; audited as
//! `tenant.egress_updated`).
//!
//! The allowlist narrows which public hosts webhooks and hook `http-fetch` may reach; the
//! egress guard refuses private and internal addresses whatever it says. `None` allows every
//! public host and `Some([])` none. A replacement is validated whole (400 `invalid_request`
//! and nothing stored when an entry is not a host name or `*.suffix`, or there are more than
//! 200) and writes one hidden, audited `tenant.egress_updated` event carrying the old and new
//! lists.

use rustdrive_domain::{EgressAllowlist, EventKind, NewEvent, Role, Scope};
use serde_json::Value;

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

/// The tenant's allowlist.
pub async fn get_allowlist(
    s: &Services,
    ctx: &RequestContext,
) -> Result<EgressAllowlist, AppError> {
    authorize(s, ctx, "egress.get").await?;
    let mut tx = s.uow.begin().await?;
    tx.egress_settings().allowlist(ctx.tenant).await
}

/// Replaces the tenant's allowlist with `hosts` and returns it normalized (lower case, no
/// trailing dot).
pub async fn set_allowlist(
    s: &Services,
    ctx: &RequestContext,
    hosts: Option<&[String]>,
) -> Result<EgressAllowlist, AppError> {
    authorize(s, ctx, "egress.put").await?;
    let allowlist = EgressAllowlist::parse(hosts)?;
    let mut tx = s.uow.begin().await?;
    let old = tx.egress_settings().allowlist(ctx.tenant).await?;
    tx.egress_settings()
        .set_allowlist(ctx.tenant, &allowlist, &ctx.subject, s.clock.now())
        .await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::TenantEgressUpdated,
        Some(ctx.subject.clone()),
    )
    .change("hosts", hosts_value(&old), hosts_value(&allowlist));
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(allowlist)
}

/// The entries as the API shows them: `None` for every public host.
pub fn host_strings(allowlist: &EgressAllowlist) -> Option<Vec<String>> {
    allowlist
        .patterns()
        .map(|list| list.iter().map(|p| p.as_str().to_owned()).collect())
}

fn hosts_value(allowlist: &EgressAllowlist) -> Value {
    host_strings(allowlist).map_or(Value::Null, Value::from)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::BlockClass;

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::{FakeEgress, FakeWorld};
    use crate::ports::{EgressClient, EgressError};

    fn hosts(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|&e| e.to_owned()).collect()
    }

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

    #[tokio::test]
    async fn every_public_host_is_allowed_until_an_admin_narrows_it() {
        let world = FakeWorld::new();
        let s = &world.services;
        let admin = world.admin_ctx("root");
        assert_eq!(
            get_allowlist(s, &admin).await.unwrap(),
            EgressAllowlist::any()
        );

        let list = hosts(&["Hooks.Example.com.", "*.example.org"]);
        let stored = set_allowlist(s, &admin, Some(&list)).await.unwrap();
        let expected = hosts(&["hooks.example.com", "*.example.org"]);
        assert_eq!(host_strings(&stored), Some(expected.clone()));
        let read = get_allowlist(s, &admin).await.unwrap();
        assert_eq!(host_strings(&read), Some(expected));

        let none = set_allowlist(s, &admin, Some(&[])).await.unwrap();
        assert_eq!(host_strings(&none), Some(Vec::new()), "[] is not null");
        let any = set_allowlist(s, &admin, None).await.unwrap();
        assert_eq!(any, EgressAllowlist::any());
    }

    #[tokio::test]
    async fn each_replacement_is_audited_with_the_old_and_new_lists() {
        let world = FakeWorld::new();
        let s = &world.services;
        let admin = world.admin_ctx("root");
        let list = hosts(&["hooks.example.com"]);
        set_allowlist(s, &admin, Some(&list)).await.unwrap();
        set_allowlist(s, &admin, None).await.unwrap();
        let events = world.uow.events_of(EventKind::TenantEgressUpdated).await;
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.audited), "audited");
        assert_eq!(events[0].actor, Some(admin.subject.clone()));
        assert_eq!(events[0].payload["hosts"]["old"], Value::Null);
        assert_eq!(events[0].payload["hosts"]["new"][0], "hooks.example.com");
        assert_eq!(events[1].payload["hosts"]["old"][0], "hooks.example.com");
        assert_eq!(events[1].payload["hosts"]["new"], Value::Null);
    }

    #[tokio::test]
    async fn invalid_entries_are_400_and_change_nothing() {
        let world = FakeWorld::new();
        let s = &world.services;
        let admin = world.admin_ctx("root");
        for bad in [
            hosts(&["10.0.0.0/8"]),
            hosts(&["https://x.com"]),
            hosts(&["*"]),
        ] {
            let err = set_allowlist(s, &admin, Some(&bad)).await.unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest, "{bad:?}");
        }
        let too_many = vec!["a.example.com".to_owned(); 201];
        let err = set_allowlist(s, &admin, Some(&too_many)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        assert_eq!(
            get_allowlist(s, &admin).await.unwrap(),
            EgressAllowlist::any()
        );
        let events = world.uow.events_of(EventKind::TenantEgressUpdated).await;
        assert_eq!(events.len(), 0);
    }

    #[tokio::test]
    async fn members_are_refused_and_the_denial_is_recorded() {
        let world = FakeWorld::new();
        let s = &world.services;
        let mut member = world.ctx("ada");
        member.scopes.insert(Scope::Admin);
        let err = set_allowlist(s, &member, None).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = get_allowlist(s, &member).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let denied = world.uow.events_of(EventKind::AuthzDenied).await;
        let operations: Vec<_> = denied.iter().map(|e| &e.payload["operation"]).collect();
        assert_eq!(operations, ["egress.put", "egress.get"]);
        let updated = world.uow.events_of(EventKind::TenantEgressUpdated).await;
        assert_eq!(updated.len(), 0);
    }

    /// The stored allowlist is what webhooks and hooks hand the egress client, which refuses a
    /// host outside it before any lookup.
    #[tokio::test]
    async fn a_host_outside_the_stored_allowlist_is_blocked() {
        let world = FakeWorld::new();
        let s = &world.services;
        let admin = world.admin_ctx("root");
        let list = hosts(&["*.example.com"]);
        set_allowlist(s, &admin, Some(&list)).await.unwrap();
        let stored = get_allowlist(s, &admin).await.unwrap();
        let egress = FakeEgress::default();
        let refused = egress
            .check_target("https://hooks.example.org/", &stored)
            .await;
        assert_eq!(
            refused,
            Err(EgressError::Blocked(BlockClass::NotAllowlisted))
        );
        let allowed = egress
            .check_target("https://hooks.example.com/", &stored)
            .await;
        assert_eq!(allowed, Ok(()));
    }
}
