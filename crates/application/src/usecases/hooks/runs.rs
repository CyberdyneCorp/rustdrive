//! The record of a component's runs: `GET /v1/hooks/{id}/runs` (decision C19).
//!
//! Hook admins (`rustdrive:admin`, `drive.admin.hooks`) read every run of a component version,
//! newest first: upload runs with their binding, file and version, and test runs without.

use rustdrive_domain::{HookComponentId, HookRunRecord};

use super::components::{authorize, find};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::Services;

/// The runs of component version `component`, newest first; 404 when the tenant has no such
/// component.
pub async fn list_runs(
    s: &Services,
    ctx: &RequestContext,
    component: HookComponentId,
    page: &PageRequest,
) -> Result<Page<HookRunRecord>, AppError> {
    authorize(s, ctx, "hooks.runs").await?;
    let mut tx = s.uow.begin().await?;
    find(tx.as_mut(), ctx, component).await?;
    tx.hook_runs().list(ctx.tenant, component, page).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustdrive_domain::{HookRunId, HookTrigger, RunOutcome};

    use super::*;
    use crate::error::ErrorCode;
    use crate::ports::Clock;
    use crate::usecases::hooks::components::tests::fixture;

    #[tokio::test]
    async fn runs_list_newest_first_by_component() {
        let f = fixture().await;
        let s = &f.world.services;
        let scan = f.upload("scan").await;
        let other = f.upload("other").await;
        let mut runs = Vec::new();
        for (n, component) in [(1, scan.id), (2, other.id), (3, scan.id), (4, scan.id)] {
            f.world.clock.advance(Duration::from_secs(1));
            let run = HookRunRecord {
                id: HookRunId::from_uuid(uuid::Uuid::from_u128(n)),
                tenant: f.world.tenant(),
                binding: None,
                component,
                trigger: HookTrigger::Test,
                node: None,
                version: None,
                outcome: RunOutcome::Accepted,
                reason: None,
                fuel: u64::try_from(n).unwrap(),
                duration_ms: 1,
                error: None,
                at: f.world.clock.now(),
            };
            let state = f.world.uow.shared_state();
            state.lock().await.hook_runs.runs.push(run.clone());
            runs.push(run);
        }

        let first = list_runs(s, &f.admin, scan.id, &PageRequest::first(2)).await;
        let first = first.unwrap();
        let fuel: Vec<_> = first.items.iter().map(|r| r.fuel).collect();
        assert_eq!(fuel, [4, 3]);
        let rest = PageRequest::after(first.next.unwrap(), 2);
        let rest = list_runs(s, &f.admin, scan.id, &rest).await.unwrap();
        assert_eq!(rest.items, [runs[0].clone()]);

        let unknown = HookComponentId::from_uuid(uuid::Uuid::from_u128(99));
        let missing = list_runs(s, &f.admin, unknown, &PageRequest::first(2)).await;
        assert_eq!(missing.unwrap_err().code(), ErrorCode::NotFound);
        let member = f.scoped_member();
        let denied = list_runs(s, &member, scan.id, &PageRequest::first(2)).await;
        assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
    }
}
