//! The [`EntitlementDirectory`] over Pyloros' entitlement listing (quotas Q3, task 3.1), used
//! when `quotas.plan_source = "pyloros"`.
//!
//! `GET /api/v1/admin/entitlements?organization_id=<org>&product_key=<key>&page_size=200`,
//! following `page` until `total` grants were read (newest first; one organization's grants
//! are few, so paging by offset does not skip rows in practice). The bearer is the service
//! client's client-credentials token limited to [`ENTITLEMENTS_SCOPE`].
//!
//! At the pinned Pyloros (v0.1.0) the listing accepts only a Pyloros administrator's
//! first-party token: every call with a service client's token answers 401, which the sync
//! records as `unauthorized` and treats like an outage (the cached plan stands). Pyloros
//! needs a change before this mode is useful (ROADMAP follow-up); `operator` mode is the
//! default until then.
//!
//! Failure classes: 401 and 403 (after one retry with a fresh token on 401) and a token
//! request refused for the scope are [`DirectoryError::Unauthorized`]; a connection error,
//! 429, 5xx, any other status and an unreadable body are [`DirectoryError::Unavailable`].
//! An organization that is not a UUID is not a Pyloros organization: it holds no grants.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use rustdrive_application::ports::{DirectoryError, Entitlement, EntitlementDirectory, RebacError};
use rustdrive_domain::{OrgId, PlanStatus};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::rebac::token::TokenSource;

/// The scope the listing needs once Pyloros accepts a service client.
pub const ENTITLEMENTS_SCOPE: &str = "entitlements:read";
/// Pyloros' largest page.
const PAGE_SIZE: u32 = 200;
/// More pages than one organization can hold: a guard against a `total` that never comes.
const MAX_PAGES: u32 = 50;

/// Where Pyloros is and the client that reads entitlements.
#[derive(Debug, Clone)]
pub struct PylorosEntitlementsConfig {
    /// Pyloros' base URL, such as `http://pyloros:8080`.
    pub base_url: String,
    pub client_id: String,
    pub client_secret: SecretString,
    /// Connect timeout; the sync bounds the whole lookup (`quotas.sync_timeout_ms`).
    pub connect_timeout: Duration,
}

impl PylorosEntitlementsConfig {
    pub fn new(base_url: &str, client_id: &str, client_secret: SecretString) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client_id: client_id.to_owned(),
            client_secret,
            connect_timeout: Duration::from_secs(2),
        }
    }
}

/// One page of the listing.
#[derive(Debug, Deserialize)]
struct Page {
    entitlements: Vec<Grant>,
    total: u64,
}

/// One grant as Pyloros lists it (the fields the sync reads).
#[derive(Debug, Deserialize)]
struct Grant {
    id: String,
    product_key: String,
    #[serde(default)]
    plan: Option<String>,
    status: String,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    organization_id: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    revoked_at: Option<OffsetDateTime>,
}

impl From<Grant> for Entitlement {
    fn from(g: Grant) -> Self {
        Entitlement {
            id: g.id,
            product_key: g.product_key,
            plan: g.plan.unwrap_or_default(),
            status: g.status,
            organization_id: g.organization_id,
            user_id: g.user_id,
            expires_at: g.expires_at,
            revoked_at: g.revoked_at,
        }
    }
}

#[derive(Debug)]
pub struct PylorosEntitlementDirectory {
    http: reqwest::Client,
    url: String,
    tokens: TokenSource,
}

impl PylorosEntitlementDirectory {
    pub fn new(config: PylorosEntitlementsConfig) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .build()?;
        let tokens = TokenSource::new(
            http.clone(),
            &config.base_url,
            config.client_id,
            config.client_secret,
        )
        .with_scopes(ENTITLEMENTS_SCOPE);
        Ok(Self {
            url: format!("{}/api/v1/admin/entitlements", config.base_url),
            http,
            tokens,
        })
    }

    /// Page `page` of `org`'s grants of `product`. Retries once with a fresh token after a
    /// 401.
    async fn page(&self, org: Uuid, product: &str, page: u32) -> Result<Page, DirectoryError> {
        let token = self.tokens.get().await.map_err(token_error)?;
        let mut response = self.send(org, product, page, &token).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.tokens.invalidate(&token).await;
            let token = self.tokens.get().await.map_err(token_error)?;
            response = self.send(org, product, page, &token).await?;
        }
        match response.status() {
            status if status.is_success() => response
                .json()
                .await
                .map_err(|e| DirectoryError::Unavailable(format!("unreadable answer: {e}"))),
            status => Err(status_error(status)),
        }
    }

    async fn send(
        &self,
        org: Uuid,
        product: &str,
        page: u32,
        token: &SecretString,
    ) -> Result<reqwest::Response, DirectoryError> {
        let query = [
            ("organization_id", org.to_string()),
            ("product_key", product.to_owned()),
            ("page_size", PAGE_SIZE.to_string()),
            ("page", page.to_string()),
        ];
        let url = reqwest::Url::parse_with_params(&self.url, &query)
            .map_err(|e| DirectoryError::Unavailable(format!("bad Pyloros URL: {e}")))?;
        self.http
            .get(url)
            .bearer_auth(token.expose_secret())
            .send()
            .await
            .map_err(|e| DirectoryError::Unavailable(e.without_url().to_string()))
    }
}

/// The class of a refused listing.
fn status_error(status: StatusCode) -> DirectoryError {
    let text = format!("Pyloros answered {status}");
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => DirectoryError::Unauthorized(text),
        _ => DirectoryError::Unavailable(text),
    }
}

/// A token request that failed: refused (bad client or scope) or unreachable.
fn token_error(err: RebacError) -> DirectoryError {
    match err {
        RebacError::Rejected(reason) => DirectoryError::Unauthorized(reason),
        RebacError::Unavailable(reason) => DirectoryError::Unavailable(reason),
    }
}

#[async_trait]
impl EntitlementDirectory for PylorosEntitlementDirectory {
    fn source(&self) -> PlanStatus {
        PlanStatus::Entitled
    }

    async fn organization_entitlements(
        &self,
        org: &OrgId,
        product_key: &str,
    ) -> Result<Vec<Entitlement>, DirectoryError> {
        let Ok(org) = Uuid::parse_str(org.as_str()) else {
            return Ok(Vec::new());
        };
        let mut grants = Vec::new();
        for page in 1..=MAX_PAGES {
            let read = self.page(org, product_key, page).await?;
            let last = read.entitlements.len() < PAGE_SIZE as usize;
            grants.extend(read.entitlements.into_iter().map(Entitlement::from));
            if last || grants.len() as u64 >= read.total {
                return Ok(grants);
            }
        }
        Err(DirectoryError::Unavailable(format!(
            "more than {MAX_PAGES} pages of entitlements"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_parses_with_a_null_plan_and_rfc3339_times() {
        let page: Page = serde_json::from_str(
            r#"{"entitlements":[{"id":"7","product_key":"rustdrive","plan":null,"token":"rustdrive",
                "source":"admin","status":"active","user_id":null,"organization_id":"o",
                "expires_at":"2027-01-01T00:00:00Z","revoked_at":null,
                "created_at":"2026-01-01T00:00:00.123456Z"}],"page":1,"page_size":200,"total":1}"#,
        )
        .unwrap();
        let grant = Entitlement::from(page.entitlements.into_iter().next().unwrap());
        assert_eq!(grant.plan, "");
        assert_eq!(grant.organization_id.as_deref(), Some("o"));
        assert_eq!(
            grant.expires_at,
            Some(time::macros::datetime!(2027-01-01 00:00 UTC))
        );
    }

    #[test]
    fn statuses_map_to_their_class() {
        for (status, reason) in [
            (StatusCode::UNAUTHORIZED, "unauthorized"),
            (StatusCode::FORBIDDEN, "unauthorized"),
            (StatusCode::TOO_MANY_REQUESTS, "unavailable"),
            (StatusCode::BAD_GATEWAY, "unavailable"),
            (StatusCode::UNPROCESSABLE_ENTITY, "unavailable"),
        ] {
            assert_eq!(status_error(status).reason(), reason, "{status}");
        }
    }
}
