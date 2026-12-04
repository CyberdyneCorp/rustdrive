//! Admin use cases on the caller's tenant's jobs: list them and requeue dead ones. Both need
//! the `drive.admin.jobs` permission; a denial is recorded like any other (decision A5).

use rustdrive_domain::{EventKind, JobId, NewEvent, Permission};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::job_queue::{Job, JobState};
use crate::ports::page::{Page, PageRequest};
use crate::usecases::Services;

/// Lists the caller's tenant's jobs in `state`, optionally of one kind, ordered by ID.
pub async fn list_jobs(
    s: &Services,
    ctx: &RequestContext,
    state: JobState,
    kind: Option<&str>,
    page: &PageRequest,
) -> Result<Page<Job>, AppError> {
    authorize(s, ctx, "jobs.list").await?;
    let mut tx = s.uow.begin().await?;
    let jobs = tx.jobs().list(ctx.tenant, state, kind, page).await?;
    tx.commit().await?;
    Ok(jobs)
}

/// Moves a dead job back to the queue with fresh attempts, recording an audited
/// `admin.job_requeued` event. 404 unless the tenant has a dead job with this ID.
pub async fn requeue_job(s: &Services, ctx: &RequestContext, id: JobId) -> Result<Job, AppError> {
    authorize(s, ctx, "jobs.requeue").await?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let job = tx
        .jobs()
        .requeue(ctx.tenant, id, now)
        .await?
        .ok_or_else(AppError::not_found)?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::JobRequeued,
        Some(ctx.subject.clone()),
    )
    .field("job", id.to_string())
    .field("kind", job.kind.clone())
    .audited();
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(job)
}

/// 403 without `drive.admin.jobs`, recording an `authz.denied` event.
async fn authorize(s: &Services, ctx: &RequestContext, action: &str) -> Result<(), AppError> {
    let Err(denied) = ctx.require_permission(Permission::AdminJobs) else {
        return Ok(());
    };
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", "admin")
    .field("target", action)
    .field("needed", Permission::AdminJobs.as_str());
    let mut tx = s.uow.begin().await?;
    tx.events().append(&event).await?;
    tx.commit().await?;
    Err(denied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::jobs::testing::{dead_job, enqueue};

    #[tokio::test]
    async fn admins_list_and_requeue_dead_jobs_with_an_audited_event() {
        let world = FakeWorld::new();
        let admin = world.admin_ctx("root");
        let id = dead_job(&world, "k").await;
        enqueue(&world, "k", 3).await;

        let page = PageRequest::first(10);
        let dead = list_jobs(&world.services, &admin, JobState::Dead, None, &page)
            .await
            .unwrap();
        assert_eq!(dead.items.iter().map(|j| j.id).collect::<Vec<_>>(), [id]);
        let other_kind = list_jobs(&world.services, &admin, JobState::Dead, Some("x"), &page)
            .await
            .unwrap();
        assert_eq!(other_kind.items.len(), 0);

        let job = requeue_job(&world.services, &admin, id).await.unwrap();
        assert_eq!((job.state, job.attempts), (JobState::Queued, 0));
        let events = world.uow.events_of(EventKind::JobRequeued).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].audited);
        assert_eq!(events[0].payload["job"], id.to_string());

        let again = requeue_job(&world.services, &admin, id).await.unwrap_err();
        assert_eq!(again.code(), ErrorCode::NotFound, "no longer dead");
    }

    #[tokio::test]
    async fn another_tenants_job_is_not_found() {
        let world = FakeWorld::new();
        let id = dead_job(&world, "k").await;
        let mut foreign = world.admin_ctx("root");
        foreign.tenant = world.other_tenant();
        let err = requeue_job(&world.services, &foreign, id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let page = PageRequest::first(10);
        let listed = list_jobs(&world.services, &foreign, JobState::Dead, None, &page)
            .await
            .unwrap();
        assert_eq!(listed.items.len(), 0);
    }

    #[tokio::test]
    async fn callers_without_the_permission_get_403_and_a_denial_event() {
        let world = FakeWorld::new();
        let member = world.ctx("alice");
        let id = dead_job(&world, "k").await;
        let page = PageRequest::first(10);

        let err = list_jobs(&world.services, &member, JobState::Dead, None, &page)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = requeue_job(&world.services, &member, id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);

        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 2);
        assert_eq!(denials[1].payload["needed"], "drive.admin.jobs");
        assert_eq!(world.uow.events_of(EventKind::JobRequeued).await.len(), 0);
    }
}
