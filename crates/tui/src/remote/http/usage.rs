//! Storage usage (`GET /v1/usage`): the Files status line and Home's usage tile.

use rustdrive_client::Client;
use rustdrive_client::types::usage::{CallerUsage, TenantUsage, Usage};

use crate::remote::{RemoteResult, StorageUsage, UsageFigure};

/// [`crate::remote::DriveRemote::usage`]: every member may read it.
pub async fn usage(client: &Client) -> RemoteResult<StorageUsage> {
    Ok(storage_usage(&client.get_usage().await?))
}

/// The wire answer as the view model; the admin area maps its usage view through it too.
pub(crate) fn storage_usage(usage: &Usage) -> StorageUsage {
    StorageUsage {
        plan: usage.tenant.plan.clone(),
        tenant: tenant_figure(&usage.tenant),
        caller: caller_figure(&usage.caller),
        enforced: usage.enforced,
    }
}

fn tenant_figure(tenant: &TenantUsage) -> UsageFigure {
    UsageFigure {
        used: tenant.used_bytes,
        pending: tenant.pending_bytes,
        limit: tenant.limit_bytes,
        level: tenant.level,
    }
}

fn caller_figure(caller: &CallerUsage) -> UsageFigure {
    UsageFigure {
        used: caller.used_bytes,
        pending: caller.pending_bytes,
        limit: caller.cap_bytes,
        level: caller.level,
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::ports::Clock as _;
    use rustdrive_domain::SubjectId;

    use super::*;
    use crate::remote::http::test_server::{MEMBER, client, serve, signed_in};
    use crate::remote::{DriveRemote as _, QuotaRefusal, QuotaScope, RemoteError};

    const MIB: u64 = 1 << 20;

    /// Limits the organization to `limit` (reconciled, so enforced) and caps alice at `cap`.
    async fn seed(world: &FakeWorld, limit: u64, cap: u64) {
        let (tenant, now) = (world.tenant(), world.clock.now());
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        state.usage.limit_tenant(tenant, Some(limit), now);
        let alice = (tenant, SubjectId::new("alice"));
        state.usage.users.entry(alice).or_default().cap = Some(cap);
    }

    #[tokio::test]
    async fn a_member_reads_the_organizations_figures_and_their_own() {
        let (world, base) = serve().await;
        seed(&world, 100 * MIB, 10 * MIB).await;
        let usage = usage(&client(&base, MEMBER)).await.unwrap();
        assert_eq!(usage.tenant.limit, Some(100 * MIB));
        assert_eq!(usage.caller.limit, Some(10 * MIB));
        assert_eq!(usage.caller.used, 0);
        assert!(usage.enforced);
        assert_eq!(usage.tighter().0, QuotaScope::User);
    }

    #[tokio::test]
    async fn an_upload_past_the_cap_is_refused_at_creation_with_its_scope() {
        let (world, base) = serve().await;
        seed(&world, 100 * MIB, MIB).await;
        rustdrive_application::usecases::keys::testing::provision_keys(&world).await;
        world.personal_drive("alice").await;
        let (remote, dir) = signed_in(base, MEMBER);
        let source = dir.path().join("big.bin");
        std::fs::write(&source, vec![1_u8; 2 << 20]).unwrap();
        let root = remote.personal_root().await.unwrap();
        let refused = remote.start_upload(&source, root.id, "big.bin").await;
        assert_eq!(
            refused,
            Err(RemoteError::QuotaExceeded(QuotaRefusal {
                scope: Some(QuotaScope::User),
                free: Some(MIB),
            }))
        );
    }
}
