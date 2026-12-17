//! The [`RoleDirectory`] over Pyloros' role read (decision C2 of D-4a.6, task 1.5).
//!
//! An access key or app password carries no token, so its user's roles are read from Pyloros:
//! `GET /api/v1/users/{user_id}/roles` with the service client's client-credentials token
//! limited to `roles:read`. At the pinned Pyloros (v0.1.0) a service caller gets its own
//! client's role keys, unprefixed: `roles` for global assignments and `org_roles` (organization
//! ID to keys, omitted when empty) for organization-bound ones; the product's roles live on the
//! service client (`deploy/pyloros/setup.py`). (`/api/v1/clients/me/users/{user_id}/roles`
//! answers the same body but needs `roles:manage`, which Rustdrive is not granted.)
//!
//! A tenant is a Pyloros organization (`tenants.org_id`). The grant is the organization's
//! `org_roles` entry and nothing else. The token path applies global `roles` to the user's
//! primary organization only, and this read cannot tell which organization that is (the body
//! does not carry it, and `roles:read` reads no user record), so global roles never authorize
//! a credential: a user removed from an organization loses its `org_roles` entry, and with it
//! every credential in that tenant, whatever their global roles. Role keys other than `admin`,
//! `member` and `guest` are ignored, and permissions come from the role table
//! (`org_permissions` is not used, see 4b W1-PYLOROS).
//!
//! Failing closed: a user Pyloros does not know (404), or a subject that is not a UUID, has no
//! roles, and the authenticator refuses the credential. A timeout, a connection error and any
//! other answer are `unavailable` (503), never "no roles". Answers are cached by the
//! application's `CachedRoleDirectory`, not here.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use rustdrive_application::ports::{RoleDirectory, RoleGrant};
use rustdrive_application::{AppError, UnitOfWork};
use rustdrive_domain::{Role, SubjectId, TenantId};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use uuid::Uuid;

use crate::rebac::token::TokenSource;

/// The scope the role read needs.
pub const ROLES_SCOPE: &str = "roles:read";

/// Where Pyloros is, the client that reads roles, and how long a read may take.
#[derive(Debug, Clone)]
pub struct PylorosRolesConfig {
    /// Pyloros' base URL, such as `http://pyloros:8080`.
    pub base_url: String,
    /// A confidential client allowed [`ROLES_SCOPE`] whose roles are the product roles.
    pub client_id: String,
    pub client_secret: SecretString,
    /// Upper bound for one read, including a token refresh.
    pub request_timeout: Duration,
}

impl PylorosRolesConfig {
    /// One second per read, like the `ReBAC` checks.
    pub fn new(base_url: &str, client_id: &str, client_secret: SecretString) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client_id: client_id.to_owned(),
            client_secret,
            request_timeout: Duration::from_secs(1),
        }
    }
}

/// The body of the role read.
#[derive(Debug, Deserialize)]
struct UserRoles {
    #[serde(default)]
    org_roles: Option<BTreeMap<String, Vec<String>>>,
}

impl UserRoles {
    /// The grant in organization `org`: its bound roles, none without an entry. The global
    /// `roles` are deliberately not read (see the module docs).
    fn grant_in(self, org: &str) -> RoleGrant {
        let keys = self
            .org_roles
            .and_then(|mut by_org| by_org.remove(org))
            .unwrap_or_default();
        RoleGrant::of_roles(keys.iter().filter_map(|k| Role::from_str(k).ok()))
    }
}

#[derive(Debug)]
pub struct PylorosRoleDirectory {
    http: reqwest::Client,
    users: String,
    tokens: TokenSource,
    timeout: Duration,
    /// Maps a tenant to its organization (`tenants.org_id`).
    tenants: Arc<dyn UnitOfWork>,
}

impl PylorosRoleDirectory {
    pub fn new(
        config: PylorosRolesConfig,
        tenants: Arc<dyn UnitOfWork>,
    ) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(config.request_timeout)
            .build()?;
        let tokens = TokenSource::new(
            http.clone(),
            &config.base_url,
            config.client_id,
            config.client_secret,
        )
        .with_scopes(ROLES_SCOPE);
        Ok(Self {
            users: format!("{}/api/v1/users", config.base_url),
            http,
            tokens,
            timeout: config.request_timeout,
            tenants,
        })
    }

    /// The organization of `tenant`.
    async fn org_of(&self, tenant: TenantId) -> Result<String, AppError> {
        let mut tx = self.tenants.begin().await?;
        let row = tx.tenants().get(tenant).await?;
        tx.rollback().await?;
        let row = row.ok_or_else(|| AppError::internal("a credential's tenant is missing"))?;
        Ok(row.org.as_str().to_owned())
    }

    /// `user`'s roles, `None` when Pyloros does not know the user. Retries once with a fresh
    /// token after a 401.
    async fn read(&self, user: Uuid) -> Result<Option<UserRoles>, AppError> {
        let token = self.tokens.get().await.map_err(unreachable)?;
        let mut response = self.send(user, &token).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.tokens.invalidate(&token).await;
            let token = self.tokens.get().await.map_err(unreachable)?;
            response = self.send(user, &token).await?;
        }
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => response
                .json()
                .await
                .map(Some)
                .map_err(|e| unreachable(format!("unreadable answer: {e}"))),
            status => Err(unreachable(format!("Pyloros answered {status}"))),
        }
    }

    async fn send(&self, user: Uuid, token: &SecretString) -> Result<reqwest::Response, AppError> {
        self.http
            .get(format!("{}/{user}/roles", self.users))
            .bearer_auth(token.expose_secret())
            .send()
            .await
            .map_err(|e| unreachable(e.without_url()))
    }
}

/// 503: the directory could not answer.
fn unreachable(reason: impl std::fmt::Display) -> AppError {
    AppError::unavailable("the role directory is unreachable")
        .with_source(format!("role read: {reason}"))
}

#[async_trait]
impl RoleDirectory for PylorosRoleDirectory {
    async fn roles_of(&self, tenant: TenantId, subject: &SubjectId) -> Result<RoleGrant, AppError> {
        // Pyloros names accounts by UUID: any other subject holds no role there.
        let Ok(user) = Uuid::parse_str(subject.as_str()) else {
            return Ok(RoleGrant::default());
        };
        let org = self.org_of(tenant).await?;
        let read = tokio::time::timeout(self.timeout, self.read(user))
            .await
            .map_err(|_| unreachable(format!("no answer within {:?}", self.timeout)))??;
        Ok(read.map(|r| r.grant_in(&org)).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> UserRoles {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_organizations_roles_win_and_unknown_keys_are_dropped() {
        let roles =
            body(r#"{"user_id":"x","roles":["admin"],"org_roles":{"o1":["member","owner"]}}"#);
        let grant = roles.grant_in("o1");
        assert_eq!(grant.roles.into_iter().collect::<Vec<_>>(), [Role::Member]);
    }

    #[test]
    fn without_an_organization_entry_global_roles_grant_nothing() {
        let grant = body(r#"{"user_id":"x","roles":["admin"]}"#).grant_in("o1");
        assert!(grant.roles.is_empty(), "global roles");
        let none = body(r#"{"user_id":"x","roles":[],"org_roles":{"o2":["admin"]}}"#);
        assert!(none.grant_in("o1").roles.is_empty(), "another org's roles");
    }

    #[test]
    fn permissions_follow_the_role_table() {
        let grant = body(r#"{"org_roles":{"o1":["admin"]}}"#).grant_in("o1");
        assert_eq!(
            grant.permissions,
            rustdrive_application::auth::roles::permissions_for(&[Role::Admin])
        );
        assert!(
            !grant
                .permissions
                .contains(&rustdrive_domain::Permission::AdminLegalHold),
            "a credential never places or lifts holds"
        );
    }
}
