//! `UsageReports` over the fake state: users from the usage table, plan sync state and
//! snapshots from their own table, which tests seed.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use time::Date;

use super::FakeTx;
use crate::error::AppError;
use crate::ports::page::{Page, PageCursor, PageRequest};
use crate::ports::usage_reports::UserUsage;
use crate::ports::{DailyUsage, PlanSyncState, UsageReports, UserSort};

/// What the plan sync and the reconcile would have written, as a test seeds it.
#[derive(Debug, Clone, Default)]
pub struct UsageReportTable {
    pub sync: BTreeMap<TenantId, PlanSyncState>,
    pub snapshots: BTreeMap<(TenantId, Date), DailyUsage>,
}

/// The sort key of `user`: larger first, then by subject.
fn sort_key(sort: UserSort, user: &UserUsage) -> (std::cmp::Reverse<(bool, u64)>, String) {
    let primary = match sort {
        UserSort::Used => (true, user.logical),
        UserSort::Cap => (user.cap.is_some(), user.cap.unwrap_or(0)),
    };
    (std::cmp::Reverse(primary), user.subject.as_str().to_owned())
}

#[async_trait]
impl UsageReports for FakeTx {
    async fn users(
        &mut self,
        tenant: TenantId,
        sort: UserSort,
        page: &PageRequest,
    ) -> Result<Page<UserUsage>, AppError> {
        let mut all: Vec<UserUsage> = self
            .state()
            .usage
            .users
            .iter()
            .filter(|((t, _), _)| *t == tenant)
            .map(|((_, subject), row)| UserUsage {
                subject: subject.clone(),
                logical: row.logical,
                reserved: row.reserved,
                cap: row.cap,
                level: row.level,
            })
            .collect();
        all.sort_by_key(|u| sort_key(sort, u));
        // The cursor is the offset into the sorted list.
        let start = page
            .after
            .as_ref()
            .and_then(|c| c.0.parse::<usize>().ok())
            .unwrap_or(0);
        let end = (start + page.limit_usize()).min(all.len());
        let items = all.get(start..end).unwrap_or_default().to_vec();
        let next = (end < all.len()).then(|| PageCursor(end.to_string()));
        Ok(Page { items, next })
    }

    async fn plan_sync_state(
        &mut self,
        tenant: TenantId,
    ) -> Result<Option<PlanSyncState>, AppError> {
        let state = self.state();
        if !state.usage.tenants.contains_key(&tenant) {
            return Ok(None);
        }
        Ok(Some(
            state
                .usage_reports
                .sync
                .get(&tenant)
                .cloned()
                .unwrap_or_default(),
        ))
    }

    async fn snapshots(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<DailyUsage>, AppError> {
        Ok(self
            .state()
            .usage_reports
            .snapshots
            .range((tenant, from)..=(tenant, to))
            .map(|(_, s)| s.clone())
            .collect())
    }
}
