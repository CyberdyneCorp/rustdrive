//! The organizations' consent to AI processing (change `ai-metadata-pipeline`, AI2, AI10 and
//! AI17): one row per tenant that ever gave it, in `tenant_ai`. Reached through
//! [`crate::uow::Tx::ai_consent`].
//!
//! Whether a consent is in force is decided by
//! [`AiConsent::state`](rustdrive_domain::AiConsent::state) with the configured provider, never
//! here. [`AiConsentRepo::mark_lapses`] and [`AiConsentRepo::expired`] belong to the `ai.sweep`
//! singleton: they act on every tenant that is `active` on the shard.

use async_trait::async_trait;
use rustdrive_domain::{AiConsent, AiProvider, SubjectId, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait AiConsentRepo: Send {
    /// The tenant's consent; `None` when it never gave one.
    async fn find(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError>;

    /// [`Self::find`], and keeps the consent from being withdrawn or given anew until the
    /// transaction ends: a result is stored only under a consent read this way (AI10), so
    /// whichever of the two commits first, the other sees it.
    async fn lock(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError>;

    /// Records that `by` consented to `provider` at `at`, replacing an earlier consent, its
    /// withdrawal and its lapse.
    async fn give(
        &mut self,
        tenant: TenantId,
        provider: &AiProvider,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// Records that `by` withdrew the consent at `at`. `false`, and nothing changes, when there
    /// is none or it is withdrawn already.
    async fn withdraw(
        &mut self,
        tenant: TenantId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Dates the lapses: every consent, not withdrawn, given for something else than `current`
    /// has lapsed since `at` unless it is dated already, and one given for `current` has not
    /// lapsed. Returns how many changed.
    async fn mark_lapses(&mut self, current: &AiProvider, at: Timestamp) -> Result<u64, AppError>;

    /// The tenants that still have insight records although their consent was withdrawn, or had
    /// lapsed by `lapsed_by`; in ID order, at most `limit`.
    async fn expired(
        &mut self,
        lapsed_by: Timestamp,
        limit: u16,
    ) -> Result<Vec<TenantId>, AppError>;
}
