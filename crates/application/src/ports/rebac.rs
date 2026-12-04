//! The `ReBAC` graph: permission checks, lookups and relationship writes (design D-2.1, B1).
//!
//! A lower-level port than [`super::AuthzPort`]: use cases keep asking `AuthzPort`, and
//! [`crate::authz::RebacAuthz`] answers it on top of this port. Adapters: Pyloros
//! (`crates/adapters/auth-pyloros`, only the endpoints of its `openapi/rebac.yaml`) and the
//! in-memory model evaluator in `crate::fakes`. Both pass the same contract suite.
//!
//! Every request is a domain value ([`Check`], [`BulkCheck`], [`Lookup`],
//! [`RelationshipBatch`]) whose constructor already rejected cross-tenant input and requests
//! over Pyloros' limits, so an adapter never sees one (task 2.6).
//!
//! Failing closed: a check the graph cannot decide (Pyloros' 16-hop or work limit, storage
//! failure) is [`Decision::Undetermined`] or [`RebacError::Unavailable`], never a denial and
//! never an allow. Use cases surface both as 503 `unavailable` (decision B7).

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::rebac::MAX_LOOKUP_PAGE;
use rustdrive_domain::{BulkCheck, Check, Lookup, ObjectRef, RelationshipBatch};

use crate::error::AppError;

/// The answer to one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    Allowed,
    Denied,
    /// The graph could not decide (hop or work limit, storage failure). Not a denial.
    Undetermined,
}

impl Decision {
    /// `true` for an explicit allow; an undetermined answer is an error, never a denial.
    pub fn allowed(self) -> Result<bool, RebacError> {
        match self {
            Decision::Allowed => Ok(true),
            Decision::Denied => Ok(false),
            Decision::Undetermined => Err(RebacError::Unavailable(
                "the authorization decision is undetermined".into(),
            )),
        }
    }
}

/// Why a `ReBAC` call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RebacError {
    /// Pyloros is unreachable, timed out or answered 5xx. Maps to 503 `unavailable`.
    #[error("authorization service unavailable: {0}")]
    Unavailable(String),
    /// Pyloros rejected the request (unknown type or relation, invalid assignment). A bug or a
    /// model mismatch, never the caller's fault.
    #[error("authorization request rejected: {0}")]
    Rejected(String),
}

impl From<RebacError> for AppError {
    fn from(err: RebacError) -> Self {
        match err {
            RebacError::Unavailable(_) => {
                AppError::unavailable("the authorization service is unavailable").with_source(err)
            }
            RebacError::Rejected(_) => AppError::internal(err),
        }
    }
}

/// Which page of a lookup to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupPage {
    /// The last object ID of the previous page; `None` for the first page.
    pub after: Option<String>,
    /// 1 to [`MAX_LOOKUP_PAGE`].
    pub limit: u32,
}

impl LookupPage {
    pub fn first(limit: u32) -> Self {
        Self {
            after: None,
            limit: limit.clamp(1, MAX_LOOKUP_PAGE),
        }
    }

    pub fn after(cursor: String, limit: u32) -> Self {
        Self {
            after: Some(cursor),
            ..Self::first(limit)
        }
    }
}

/// One page of a lookup: objects in ascending ID order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourcePage {
    pub objects: Vec<ObjectRef>,
    /// Pass to [`LookupPage::after`] for the next page; `None` on the last.
    pub next: Option<String>,
}

#[async_trait]
pub trait RebacPort: Send + Sync + fmt::Debug {
    /// One check.
    async fn check(&self, check: &Check) -> Result<Decision, RebacError>;

    /// Up to 100 checks for one user in one request, answered in input order. One item can be
    /// undetermined while the others are decided.
    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError>;

    /// The objects of one type the user holds the permission on, in ascending ID order, in
    /// pages of at most 1,000. Pyloros answers [`RebacError::Unavailable`], never a partial
    /// list, once its walk from the user's relationships passes 10,000 objects or 20,000
    /// relationship rows; one membership of a large drive does. Listings therefore take
    /// candidates from Postgres and confirm them with [`Self::check_bulk`] (design D-2.5).
    ///
    /// The ids are not tenant-scoped: one Pyloros graph holds every tenant's objects, and the
    /// result labels each id with the lookup's tenant. Re-scope ids against Postgres before
    /// using them; never trust a lookup result for tenancy.
    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError>;

    /// Writes and deletes up to 100 relationships atomically. Writing an existing
    /// relationship or deleting a missing one succeeds, so a retried delivery is harmless.
    ///
    /// [`RebacError::Unavailable`] means the outcome is unknown, not that nothing was
    /// applied: after a timeout the backend may still commit the batch. A compensating
    /// (inverse) batch sent at once can arrive first and be overtaken by the original.
    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn undetermined_is_an_error_not_a_denial() {
        assert_eq!(Decision::Allowed.allowed(), Ok(true));
        assert_eq!(Decision::Denied.allowed(), Ok(false));
        let err: AppError = Decision::Undetermined.allowed().unwrap_err().into();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    #[test]
    fn a_rejected_request_is_internal() {
        let err: AppError = RebacError::Rejected("unknown relation".into()).into();
        assert_eq!(err.code(), ErrorCode::Internal);
    }

    #[test]
    fn lookup_pages_are_clamped_to_pyloros_limits() {
        assert_eq!(LookupPage::first(0).limit, 1);
        assert_eq!(LookupPage::first(5000).limit, MAX_LOOKUP_PAGE);
        assert_eq!(
            LookupPage::after("x".into(), 10).after.as_deref(),
            Some("x")
        );
    }
}
