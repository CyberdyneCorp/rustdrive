//! The credential authenticator of the s3 and dav roles (decisions C2, C4 and C5 of D-4a.6):
//! [`CredentialVerifier`] over the `access_keys` store, the tenant keys, the shared rate
//! limiter and the role directory, with a background task that evicts revoked credentials
//! from this node's cache when the event bus reports `access_key.revoked`.
//!
//! Roles come from Pyloros' role read with the service client of `authz.pyloros.{url,
//! client_id, client_secret}` (it holds `roles:read`), cached 60 s per user. Without those
//! settings every credential answers 503 `unavailable`: a credential never authenticates
//! without its user's roles.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::credentials::{
    CachedRoleDirectory, CredentialSettings, CredentialVerifier,
};
use rustdrive_application::ports::{CredentialAuthenticator, RoleDirectory, RoleGrant};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{AppError, Services, UnitOfWork};
use rustdrive_auth_pyloros::{PylorosRoleDirectory, PylorosRolesConfig};
use rustdrive_domain::{Rate, SubjectId, TenantId};
use rustdrive_postgres::Database;

use crate::config::{AccessKeysConfig, Config, PylorosAuthzConfig};

/// The authenticator of one s3 or dav listener. Needs a Tokio runtime (the revocation
/// follower).
///
/// A key ID is routed to its shard through `router` (the catalog's routing keys, phase 8 T7);
/// the revocation follower reads the first shard's events (`db`).
pub fn authenticator(
    config: &Config,
    db: &Database,
    router: &TenantRouter,
) -> anyhow::Result<Arc<dyn CredentialAuthenticator>> {
    let shard = router
        .shards()
        .next()
        .ok_or_else(|| anyhow::anyhow!("the router serves no shard"))?;
    let services: &Services = shard.shard_wide();
    let roles = role_directory(&config.authz.pyloros, services.uow.clone())?;
    let roles = Arc::new(CachedRoleDirectory::new(roles));
    let verifier = CredentialVerifier::new(services, roles, settings(&config.access_keys))
        .routed(Arc::new(router.clone()));
    // One follower per shard bus is W2-RUNTIME's (per-shard buses); until then `db` is the
    // first shard's database.
    let follower = verifier
        .revocation_follower(shard.id())
        .expect("the router serves its first shard");
    let bus = super::event_bus::event_bus(db);
    tokio::spawn(follower.run(bus, |err| {
        tracing::warn!(error = %err, "credential revocation follower failed; cache cleared");
    }));
    Ok(Arc::new(verifier))
}

/// `access_keys.*` as the application's settings.
pub fn settings(config: &AccessKeysConfig) -> CredentialSettings {
    CredentialSettings {
        cache_ttl: Duration::from_secs(config.cache_seconds),
        failed_auth: Rate {
            burst: config.failed_auth_per_window,
            per: Duration::from_secs(config.failed_auth_window_seconds),
        },
    }
}

/// Pyloros' role read when the service client is configured, else a directory answering 503.
pub(super) fn role_directory(
    pyloros: &PylorosAuthzConfig,
    tenants: Arc<dyn UnitOfWork>,
) -> anyhow::Result<Arc<dyn RoleDirectory>> {
    let (Some(url), Some(client_id), Some(secret)) = (
        pyloros.url.as_deref(),
        pyloros.client_id.as_deref(),
        pyloros.client_secret.clone(),
    ) else {
        tracing::warn!(
            "authz.pyloros.url, client_id or client_secret is not set: access keys and app \
             passwords answer 503 until the service client is configured"
        );
        return Ok(Arc::new(NoRoleDirectory));
    };
    let mut adapter = PylorosRolesConfig::new(url, client_id, secret);
    adapter.request_timeout = Duration::from_millis(pyloros.request_timeout_ms);
    Ok(Arc::new(PylorosRoleDirectory::new(adapter, tenants)?))
}

/// No service client: no role can be read, so nothing authenticates.
#[derive(Debug)]
struct NoRoleDirectory;

#[async_trait]
impl RoleDirectory for NoRoleDirectory {
    async fn roles_of(&self, _: TenantId, _: &SubjectId) -> Result<RoleGrant, AppError> {
        Err(super::unavailable_in_build(
            "the role directory (authz.pyloros service client)",
        ))
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;
    use rustdrive_application::fakes::FakeWorld;
    use secrecy::SecretString;

    use super::*;

    #[test]
    fn settings_follow_the_access_keys_section() {
        let config = AccessKeysConfig {
            cache_seconds: 12,
            failed_auth_per_window: 4,
            failed_auth_window_seconds: 60,
        };
        let s = settings(&config);
        assert_eq!(s.cache_ttl, Duration::from_secs(12));
        assert_eq!(s.failed_auth.burst, 4);
        assert_eq!(s.failed_auth.per, Duration::from_mins(1));
    }

    #[tokio::test]
    async fn without_a_service_client_roles_are_unavailable() {
        let world = FakeWorld::new();
        let directory = role_directory(&PylorosAuthzConfig::default(), world.uow.clone()).unwrap();
        let err = directory
            .roles_of(world.tenant(), &SubjectId::new("alice"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn with_a_service_client_roles_come_from_pyloros() {
        let world = FakeWorld::new();
        let pyloros = PylorosAuthzConfig {
            url: Some("http://127.0.0.1:9".into()),
            client_id: Some("rustdrive-service".into()),
            client_secret: Some(SecretString::from("s")),
            request_timeout_ms: 200,
            ..PylorosAuthzConfig::default()
        };
        let directory = role_directory(&pyloros, world.uow.clone()).unwrap();
        assert!(format!("{directory:?}").contains("PylorosRoleDirectory"));
        let user = SubjectId::new(uuid::Uuid::from_u128(1).to_string());
        let err = directory.roles_of(world.tenant(), &user).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable, "nothing listens there");
    }
}
