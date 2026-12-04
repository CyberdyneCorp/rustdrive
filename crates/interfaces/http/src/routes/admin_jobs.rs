//! Background jobs: list jobs and requeue dead ones. Needs scope `rustdrive:admin` and the
//! `drive.admin.jobs` permission (403 otherwise, recorded as an `authz.denied` event).

use rustdrive_api_types::admin::{Job, JobList, JobState, ListJobsQuery};
use rustdrive_application::jobs::admin;
use rustdrive_application::ports::job_queue as port;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_domain::JobId;

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Page size when `pageSize` is absent.
const DEFAULT_PAGE_SIZE: u16 = 100;

/// List the tenant's jobs in one state.
#[utoipa::path(
    get,
    path = "/v1/admin/jobs",
    tag = "admin",
    operation_id = "listJobs",
    params(ListJobsQuery),
    responses(
        (status = 200, description = "One page of jobs", body = JobList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_jobs(
    axum::extract::State(state): axum::extract::State<AppState>,
    caller: RequireScope<Admin, crate::auth::AdminJobs>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListJobsQuery>,
) -> ApiResult<Json<JobList>> {
    let size = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let job_state = port_state(query.state.unwrap_or(JobState::Dead));
    let binding = QueryBinding::new("admin.jobs.list")
        .param("state", job_state.as_str())
        .param("kind", query.kind.as_deref().unwrap_or(""));
    let (tenant, now) = (caller.ctx.tenant, state.services.clock.now());
    let after = tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)?;
    let page = match after {
        Some(cursor) => PageRequest::after(cursor, size),
        None => PageRequest::first(size),
    };
    let found = admin::list_jobs(
        &state.services,
        &caller.ctx,
        job_state,
        query.kind.as_deref(),
        &page,
    )
    .await?;
    Ok(Json(JobList {
        jobs: found.items.into_iter().map(to_dto).collect(),
        next_page_token: found
            .next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
    }))
}

/// Move a dead job back to the queue with fresh attempts.
#[utoipa::path(
    post,
    path = "/v1/admin/jobs/{jobId}/requeue",
    tag = "admin",
    operation_id = "requeueJob",
    params(("jobId" = Uuid, Path)),
    responses(
        (status = 200, description = "The requeued job", body = Job),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn requeue_job(
    axum::extract::State(state): axum::extract::State<AppState>,
    caller: RequireScope<Admin, crate::auth::AdminJobs>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Job>> {
    let job = admin::requeue_job(&state.services, &caller.ctx, JobId::from_uuid(id)).await?;
    Ok(Json(to_dto(job)))
}

fn port_state(state: JobState) -> port::JobState {
    match state {
        JobState::Queued => port::JobState::Queued,
        JobState::Running => port::JobState::Running,
        JobState::Succeeded => port::JobState::Succeeded,
        JobState::Dead => port::JobState::Dead,
    }
}

fn dto_state(state: port::JobState) -> JobState {
    match state {
        port::JobState::Queued => JobState::Queued,
        port::JobState::Running => JobState::Running,
        port::JobState::Succeeded => JobState::Succeeded,
        port::JobState::Dead => JobState::Dead,
    }
}

fn to_dto(job: port::Job) -> Job {
    Job {
        id: job.id.as_uuid(),
        kind: job.kind,
        state: dto_state(job.state),
        attempts: job.attempts,
        max_attempts: job.max_attempts,
        run_at: job.run_at,
        last_error: job.last_error,
        created_at: job.created_at,
        updated_at: job.updated_at,
    }
}
