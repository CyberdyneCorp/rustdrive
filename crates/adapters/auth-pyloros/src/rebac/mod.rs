//! The Pyloros `ReBAC` adapter: [`RebacPort`] over the endpoints of Pyloros'
//! `openapi/rebac.yaml` at v0.1.0, and nothing else (design D-2.1, task 2.3).
//!
//! | Port call | Endpoint (under `/api/v1/clients/me/rebac`) | Limit, enforced before sending |
//! | --- | --- | --- |
//! | `check` | `POST /check` | — |
//! | `check_bulk` | `POST /check/bulk` | 1 to 100 items, one user |
//! | `lookup_resources` | `POST /lookup-resources` | pages of 1 to 1,000 |
//! | `write` | `POST /relationships/batch` | 1 to 100 operations |
//!
//! Calls carry the service client's client-credentials token, refreshed before it
//! expires and once more after a 401. Failing closed: a timeout, a connection error, a 5xx
//! (including the 503 of a check past Pyloros' hop or work limit) or a 429 is
//! [`RebacError::Unavailable`]; a bulk item Pyloros could not decide is
//! [`Decision::Undetermined`]. Neither is ever a denial or an allow. The timeouts bound the
//! whole call, reading the answer included. A write that fails as Unavailable may still have
//! been committed by Pyloros (a timeout drops the connection, not the write), so whoever
//! compensates it must not assume it was not applied. Any other refusal (400,
//! 403, 409 without a model, 422) is [`RebacError::Rejected`] with Pyloros' reason.

pub(crate) mod token;
pub(crate) mod wire;

use std::ops::RangeInclusive;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use rustdrive_application::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};
use rustdrive_domain::rebac::{MAX_BULK_CHECKS, MAX_LOOKUP_PAGE, MAX_WRITE_OPS};
use rustdrive_domain::{BulkCheck, Check, Lookup, ObjectRef, RelationshipBatch, SubjectId};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

pub use token::SCOPES;
use token::TokenSource;
use wire::{
    Batch, BulkItem, BulkRequest, BulkResponse, CheckRequest, DecisionResponse, LookupRequest,
    ResourcesResponse, WireRef, status_error,
};

const API: &str = "/api/v1/clients/me/rebac";

/// Where Pyloros is and how long a call may take.
#[derive(Debug, Clone)]
pub struct PylorosRebacConfig {
    /// Pyloros' base URL, such as `http://pyloros:8080`.
    pub base_url: String,
    /// A confidential client allowed the [`SCOPES`].
    pub client_id: String,
    pub client_secret: SecretString,
    /// Upper bound for a check, bulk check or lookup, including a token refresh.
    pub request_timeout: Duration,
    /// Upper bound for a relationship write (`authz.pyloros.write_timeout_ms`, design D-2.4).
    pub write_timeout: Duration,
}

impl PylorosRebacConfig {
    /// The defaults of `authz.pyloros`: 1 s per check or lookup, 2 s per write.
    pub fn new(base_url: &str, client_id: &str, client_secret: SecretString) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client_id: client_id.to_owned(),
            client_secret,
            request_timeout: Duration::from_secs(1),
            write_timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Debug)]
pub struct PylorosRebac {
    http: reqwest::Client,
    api: String,
    tokens: TokenSource,
    request_timeout: Duration,
    write_timeout: Duration,
}

impl PylorosRebac {
    pub fn new(config: PylorosRebacConfig) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(config.request_timeout)
            .build()?;
        let tokens = TokenSource::new(
            http.clone(),
            &config.base_url,
            config.client_id,
            config.client_secret,
        );
        Ok(Self {
            api: format!("{}{API}", config.base_url),
            http,
            tokens,
            request_timeout: config.request_timeout,
            write_timeout: config.write_timeout,
        })
    }

    /// Runs `step` (a whole call: token, request and reading the answer) within `timeout`.
    ///
    /// A write that times out is [`RebacError::Unavailable`], yet Pyloros may still commit it
    /// after the connection is dropped: the outcome of such a write is unknown, not "not
    /// applied".
    async fn bounded<T>(
        path: &str,
        timeout: Duration,
        step: impl Future<Output = Result<T, RebacError>>,
    ) -> Result<T, RebacError> {
        tokio::time::timeout(timeout, step)
            .await
            .map_err(|_| RebacError::Unavailable(format!("{path}: no answer within {timeout:?}")))?
    }

    /// Sends with the cached token; after a 401, once more with a fresh one.
    async fn authorized(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<reqwest::Response, RebacError> {
        let token = self.tokens.get().await?;
        let response = self.send(path, body, &token).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return success(path, response).await;
        }
        self.tokens.invalidate(&token).await;
        let token = self.tokens.get().await?;
        let response = self.send(path, body, &token).await?;
        success(path, response).await
    }

    async fn send(
        &self,
        path: &str,
        body: &impl Serialize,
        token: &SecretString,
    ) -> Result<reqwest::Response, RebacError> {
        self.http
            .post(format!("{}/{path}", self.api))
            .bearer_auth(token.expose_secret())
            .json(body)
            .send()
            .await
            .map_err(|e| RebacError::Unavailable(format!("{path}: {}", e.without_url())))
    }

    /// POSTs `body` and reads the answer, both within `authz.pyloros.request_timeout_ms`.
    async fn query<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, RebacError> {
        Self::bounded(path, self.request_timeout, async {
            let response = self.authorized(path, body).await?;
            response
                .json()
                .await
                .map_err(|e| RebacError::Unavailable(format!("{path}: unreadable answer: {e}")))
        })
        .await
    }
}

async fn success(path: &str, response: reqwest::Response) -> Result<reqwest::Response, RebacError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    Err(status_error(path, status, &body))
}

/// Pyloros names accounts by UUID; any other subject cannot hold a relationship there.
fn user_id(user: &SubjectId) -> Result<Uuid, RebacError> {
    Uuid::parse_str(user.as_str())
        .map_err(|_| RebacError::Rejected("a Pyloros user id is a UUID".into()))
}

/// Refuses a request over one of Pyloros' limits before it is sent.
fn within(what: &str, count: usize, limit: RangeInclusive<usize>) -> Result<(), RebacError> {
    if limit.contains(&count) {
        Ok(())
    } else {
        Err(RebacError::Rejected(format!(
            "{what} holds {} to {}, not {count}",
            limit.start(),
            limit.end()
        )))
    }
}

/// The page size as Pyloros' `limit`, or a refusal outside 1 to 1,000.
fn page_limit(page: &LookupPage) -> Result<u32, RebacError> {
    let max = usize::try_from(MAX_LOOKUP_PAGE).unwrap_or(usize::MAX);
    let size = usize::try_from(page.limit).unwrap_or(usize::MAX);
    within("a lookup page", size, 1..=max)?;
    Ok(page.limit)
}

#[async_trait]
impl RebacPort for PylorosRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        let request = CheckRequest {
            user_id: user_id(check.user())?,
            object: WireRef::object(check.object()),
            permission: check.permission().as_str(),
        };
        let answer: DecisionResponse = self.query("check", &request).await?;
        Ok(if answer.allowed {
            Decision::Allowed
        } else {
            Decision::Denied
        })
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        within("a bulk check", checks.items().len(), 1..=MAX_BULK_CHECKS)?;
        let request = BulkRequest {
            user_id: user_id(checks.user())?,
            checks: checks
                .items()
                .iter()
                .map(|(object, permission)| BulkItem {
                    object: WireRef::object(*object),
                    permission: permission.as_str(),
                })
                .collect(),
        };
        let answer: BulkResponse = self.query("check/bulk", &request).await?;
        if answer.results.len() != checks.items().len() {
            return Err(RebacError::Unavailable(
                "check/bulk: the answer does not match the request".into(),
            ));
        }
        Ok(answer.results.into_iter().map(Decision::from).collect())
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        let request = LookupRequest {
            limit: page_limit(page)?,
            user_id: user_id(lookup.user())?,
            ty: lookup.ty().as_str(),
            permission: lookup.permission().as_str(),
            cursor: page.after.as_deref(),
        };
        let answer: ResourcesResponse = self.query("lookup-resources", &request).await?;
        let objects = answer
            .objects
            .iter()
            .filter_map(|id| {
                let parsed = Uuid::parse_str(id).ok();
                if parsed.is_none() {
                    let ty = lookup.ty().as_str();
                    tracing::warn!(object_type = ty, "skipping a non-UUID object id");
                }
                parsed.map(|id| ObjectRef::found_by(lookup, id))
            })
            .collect();
        Ok(ResourcePage {
            objects,
            next: answer.next_cursor,
        })
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        within("a relationship batch", batch.ops().len(), 1..=MAX_WRITE_OPS)?;
        let path = "relationships/batch";
        let body = Batch::from(batch);
        Self::bounded(path, self.write_timeout, self.authorized(path, &body))
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_enforced_before_sending() {
        assert!(within("a bulk check", 100, 1..=MAX_BULK_CHECKS).is_ok());
        assert!(matches!(
            within("a bulk check", 101, 1..=MAX_BULK_CHECKS),
            Err(RebacError::Rejected(_))
        ));
        assert!(within("a relationship batch", 0, 1..=MAX_WRITE_OPS).is_err());
        let page = |limit| LookupPage { after: None, limit };
        assert_eq!(page_limit(&page(1000)), Ok(1000));
        assert!(page_limit(&page(1001)).is_err());
        assert!(page_limit(&page(0)).is_err());
    }

    #[test]
    fn users_are_named_by_uuid() {
        let id = Uuid::from_u128(7);
        assert_eq!(user_id(&SubjectId::new(id.to_string())), Ok(id));
        assert!(matches!(
            user_id(&SubjectId::new("alice")),
            Err(RebacError::Rejected(_))
        ));
    }

    #[test]
    fn the_base_url_loses_its_trailing_slash() {
        let config = PylorosRebacConfig::new("http://p:8080/", "c", SecretString::from("s"));
        assert_eq!(config.base_url, "http://p:8080");
        let rebac = PylorosRebac::new(config).unwrap();
        assert_eq!(rebac.api, "http://p:8080/api/v1/clients/me/rebac");
    }
}
