//! Request authentication: Pyloros token verification (`AuthPort`, `rustdrive-auth-pyloros`)
//! plus tenant resolution (the tenancy use case's `Provisioner`, built in [`super::app_state`]).
//!
//! Without `identity.issuer` or `identity.roles_client_id` every authenticated request gets
//! 503, because roles could not be mapped.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::auth::{
    AuthRequest, Authenticator, RequestAuthenticator, TenantResolver,
};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_auth_pyloros::{IntrospectionCredentials, PylorosAuth, PylorosConfig};

use super::unavailable_in_build;
use crate::config::{Config, IdentityConfig};

/// The api role's authenticator. With `operator.enabled` it grants `drive.operator.read` to
/// the members of `operator.org_id` holding it there (tui-console K11.3).
pub fn authenticator(
    config: &Config,
    tenants: Arc<dyn TenantResolver>,
) -> Arc<dyn RequestAuthenticator> {
    let audience = &config.identity.audience;
    match token_verifier(&config.identity, audience) {
        Ok(tokens) => {
            let mut auth = Authenticator::new(Arc::new(tokens), tenants);
            if let Some(org) = config.operator.operator_org() {
                auth = auth.with_operator_org(org);
            }
            Arc::new(auth)
        }
        Err(reason) => {
            tracing::error!(reason, "token verification is disabled");
            Arc::new(PendingAuthenticator { reason })
        }
    }
}

/// Like [`authenticator`], for tokens whose `aud` must be `audience`: the mcp role's second
/// authenticator takes `mcp.audience` (phase 4b C3), so an api token is refused there. It
/// never grants an install permission: the mcp role serves no operator route.
pub fn authenticator_for_audience(
    identity: &IdentityConfig,
    audience: &str,
    tenants: Arc<dyn TenantResolver>,
) -> Arc<dyn RequestAuthenticator> {
    match token_verifier(identity, audience) {
        Ok(tokens) => Arc::new(Authenticator::new(Arc::new(tokens), tenants)),
        Err(reason) => {
            tracing::error!(reason, "token verification is disabled");
            Arc::new(PendingAuthenticator { reason })
        }
    }
}

/// The Pyloros verifier for the `identity` section and `audience`, or why it cannot be built.
fn token_verifier(identity: &IdentityConfig, audience: &str) -> Result<PylorosAuth, &'static str> {
    let issuer = identity
        .issuer
        .as_deref()
        .ok_or("identity.issuer is not set")?;
    let roles_client = identity
        .roles_client_id
        .as_deref()
        .ok_or("identity.roles_client_id is not set")?;
    let mut config = PylorosConfig::new(issuer, audience, roles_client);
    config.jwks_cache = Duration::from_secs(identity.jwks_cache_seconds);
    config.clock_skew = Duration::from_secs(identity.clock_skew_seconds);
    config.introspection = introspection(identity);
    PylorosAuth::new(config).map_err(|_| "the HTTP client for the issuer could not be built")
}

/// Introspection credentials, when both the client ID and its secret are configured.
fn introspection(identity: &IdentityConfig) -> Option<IntrospectionCredentials> {
    let id = identity.introspection_client_id.clone();
    let secret = identity.introspection_client_secret.clone();
    match (id, secret) {
        (Some(client_id), Some(client_secret)) => Some(IntrospectionCredentials {
            client_id,
            client_secret,
        }),
        (None, None) => None,
        _ => {
            tracing::warn!(
                "introspection needs both identity.introspection_client_id and its secret; \
                 introspection is disabled"
            );
            None
        }
    }
}

/// Answers 401 without a token and 503 with one, naming the missing setting in the log.
#[derive(Debug)]
struct PendingAuthenticator {
    reason: &'static str,
}

#[async_trait]
impl RequestAuthenticator for PendingAuthenticator {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError> {
        if request.bearer.is_none() {
            return Err(AppError::new(
                ErrorCode::Unauthenticated,
                "a bearer token is required",
            ));
        }
        tracing::debug!(reason = self.reason, "token verification is disabled");
        Err(unavailable_in_build("token verification"))
    }
}

/// The integration tests' stand-in issuer, for the audience tests below.
#[cfg(test)]
#[path = "../../tests/support/issuer.rs"]
#[allow(dead_code, reason = "the audience tests mint member tokens only")]
mod test_issuer;

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use rustdrive_application::auth::Caller;
    use rustdrive_domain::TenantId;
    use uuid::Uuid;

    use super::test_issuer::{AUDIENCE, ROLES_CLIENT, TestIssuer};

    use super::*;

    /// Never reached: these tests fail before tenant resolution.
    #[derive(Debug)]
    struct NoTenants;

    #[async_trait]
    impl TenantResolver for NoTenants {
        async fn resolve(&self, _caller: &Caller) -> Result<TenantId, AppError> {
            unreachable!("tenant resolution after a failed authentication")
        }
    }

    /// Every verified caller belongs to one tenant.
    #[derive(Debug)]
    struct OneTenant;

    #[async_trait]
    impl TenantResolver for OneTenant {
        async fn resolve(&self, _caller: &Caller) -> Result<TenantId, AppError> {
            Ok(TenantId::from_uuid(Uuid::from_u128(1)))
        }
    }

    fn authenticator(config: &Config) -> Arc<dyn RequestAuthenticator> {
        super::authenticator(config, Arc::new(NoTenants))
    }

    fn identity() -> IdentityConfig {
        IdentityConfig {
            issuer: Some("http://127.0.0.1:1".into()),
            roles_client_id: Some("cyb_roles".into()),
            ..IdentityConfig::default()
        }
    }

    #[test]
    fn the_verifier_needs_issuer_and_roles_client() {
        assert!(token_verifier(&identity(), "aud").is_ok());
        let mut id = identity();
        id.roles_client_id = None;
        assert_eq!(
            token_verifier(&id, "aud").unwrap_err(),
            "identity.roles_client_id is not set"
        );
        id.issuer = None;
        assert_eq!(
            token_verifier(&id, "aud").unwrap_err(),
            "identity.issuer is not set"
        );
    }

    #[test]
    fn introspection_needs_both_id_and_secret() {
        let mut id = identity();
        assert!(introspection(&id).is_none());
        id.introspection_client_id = Some("svc".into());
        assert!(introspection(&id).is_none());
        id.introspection_client_secret = Some("s".into());
        assert_eq!(introspection(&id).unwrap().client_id, "svc");
    }

    #[tokio::test]
    async fn without_a_roles_client_tokens_get_503_and_no_token_401() {
        let mut config = Config::default();
        config.identity.issuer = Some("http://127.0.0.1:1".into());
        let auth = authenticator(&config);
        let err = auth
            .authenticate(&AuthRequest::default())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unauthenticated);
        let request = AuthRequest {
            bearer: Some("t".into()),
            ..AuthRequest::default()
        };
        let err = auth.authenticate(&request).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn a_garbage_token_is_401_once_the_verifier_is_wired() {
        let config = Config {
            identity: identity(),
            ..Config::default()
        };
        let request = AuthRequest {
            bearer: Some("not-a-jwt".into()),
            ..AuthRequest::default()
        };
        let err = authenticator(&config)
            .authenticate(&request)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unauthenticated);
    }

    fn bearer(token: String) -> AuthRequest {
        AuthRequest {
            bearer: Some(token),
            ..AuthRequest::default()
        }
    }

    /// The mcp role's verifier (C3) refuses a valid token issued for the REST API, and the
    /// api's refuses a valid `/mcp` token: each audience is accepted only where it belongs.
    #[tokio::test]
    async fn each_verifier_accepts_only_its_own_audience() {
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let identity = IdentityConfig {
            issuer: Some(issuer.url.clone()),
            audience: AUDIENCE.into(),
            roles_client_id: Some(ROLES_CLIENT.into()),
            ..IdentityConfig::default()
        };
        let scope = "rustdrive:read";
        let api_token = issuer.member_token_for(AUDIENCE, "u", "org", scope);
        let mcp_token = issuer.member_token_for("rustdrive-mcp", "u", "org", scope);
        let mcp = authenticator_for_audience(&identity, "rustdrive-mcp", Arc::new(OneTenant));
        let api = authenticator_for_audience(&identity, AUDIENCE, Arc::new(OneTenant));

        let err = mcp.authenticate(&bearer(api_token.clone())).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Unauthenticated);
        let err = api.authenticate(&bearer(mcp_token.clone())).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Unauthenticated);
        mcp.authenticate(&bearer(mcp_token)).await.unwrap();
        api.authenticate(&bearer(api_token)).await.unwrap();
    }
}
