//! `AiConsentRepo` and `AiUsageRepo` over the fake state. A tenant must exist, as the foreign
//! keys of migration 1600 ask, and the sweep's methods leave out tenants not `active` here.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    AiConsent, AiProvider, SubjectId, TenantId, Timestamp, TokenCount, Withdrawal,
};
use time::Date;

use super::{FakeState, FakeTx};
use crate::error::AppError;
use crate::ports::{AiConsentRepo, AiDailyUsage, AiUsageRepo};

/// The consents (`tenant_ai`).
pub type AiConsentTable = BTreeMap<TenantId, AiConsent>;
/// The daily counts (`ai_usage`).
pub type AiUsageTable = BTreeMap<(TenantId, Date), AiDailyUsage>;

fn ensure_tenant(state: &FakeState, tenant: TenantId) -> Result<(), AppError> {
    if state.tenants.tenants.contains_key(&tenant) {
        Ok(())
    } else {
        Err(AppError::internal("ai: the tenant does not exist"))
    }
}

/// `lapsed_at` of a consent once `current` is configured at `at`.
fn lapse(consent: &AiConsent, current: &AiProvider, at: Timestamp) -> Option<Timestamp> {
    (consent.provider != *current).then(|| consent.lapsed_at.unwrap_or(at))
}

#[async_trait]
impl AiConsentRepo for FakeTx {
    async fn find(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError> {
        Ok(self.state().ai_consent.get(&tenant).cloned())
    }

    /// The fake has no row locks: a transaction holds the whole state.
    async fn lock(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError> {
        AiConsentRepo::find(self, tenant).await
    }

    async fn give(
        &mut self,
        tenant: TenantId,
        provider: &AiProvider,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let state = self.state();
        ensure_tenant(state, tenant)?;
        let consent = AiConsent {
            tenant,
            provider: provider.clone(),
            given_by: by.clone(),
            given_at: at,
            withdrawn: None,
            lapsed_at: None,
        };
        state.ai_consent.insert(tenant, consent);
        Ok(())
    }

    async fn withdraw(
        &mut self,
        tenant: TenantId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let row = self.state().ai_consent.get_mut(&tenant);
        let Some(consent) = row.filter(|c| c.withdrawn.is_none()) else {
            return Ok(false);
        };
        consent.withdrawn = Some(Withdrawal { by: by.clone(), at });
        Ok(true)
    }

    async fn mark_lapses(&mut self, current: &AiProvider, at: Timestamp) -> Result<u64, AppError> {
        let state = self.state();
        let residency = &state.residency;
        let rows = state.ai_consent.values_mut();
        let here = rows.filter(|c| c.withdrawn.is_none() && !residency.contains_key(&c.tenant));
        let mut changed = 0;
        for consent in here {
            let lapsed_at = lapse(consent, current, at);
            changed += u64::from(consent.lapsed_at != lapsed_at);
            consent.lapsed_at = lapsed_at;
        }
        Ok(changed)
    }

    async fn expired(
        &mut self,
        lapsed_by: Timestamp,
        limit: u16,
    ) -> Result<Vec<TenantId>, AppError> {
        let state = self.state();
        let rows = state.ai_consent.values();
        Ok(rows
            .filter(|c| c.withdrawn.is_some() || c.lapsed_at.is_some_and(|at| at <= lapsed_by))
            .map(|c| c.tenant)
            .filter(|t| !state.residency.contains_key(t) && state.insights.any_of(*t))
            .take(usize::from(limit))
            .collect())
    }
}

/// The day's row, created at zero.
fn day_of(state: &mut FakeState, tenant: TenantId, day: Date) -> &mut AiDailyUsage {
    let zero = AiDailyUsage {
        day,
        files: 0,
        tokens: TokenCount::default(),
    };
    state.ai_usage.entry((tenant, day)).or_insert(zero)
}

#[async_trait]
impl AiUsageRepo for FakeTx {
    async fn take_file(
        &mut self,
        tenant: TenantId,
        day: Date,
        limit: u32,
    ) -> Result<bool, AppError> {
        let state = self.state();
        ensure_tenant(state, tenant)?;
        let counted = state.ai_usage.get(&(tenant, day)).map_or(0, |u| u.files);
        if counted >= u64::from(limit) {
            return Ok(false);
        }
        day_of(state, tenant, day).files += 1;
        Ok(true)
    }

    async fn add_tokens(
        &mut self,
        tenant: TenantId,
        day: Date,
        tokens: TokenCount,
    ) -> Result<(), AppError> {
        let state = self.state();
        ensure_tenant(state, tenant)?;
        let counted = &mut day_of(state, tenant, day).tokens;
        counted.input += tokens.input;
        counted.output += tokens.output;
        Ok(())
    }

    async fn days(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<AiDailyUsage>, AppError> {
        let rows = self.state().ai_usage.iter();
        Ok(rows
            .filter(|((t, day), _)| *t == tenant && (from..=to).contains(day))
            .map(|(_, usage)| *usage)
            .collect())
    }
}
