//! Background jobs: list and requeue dead jobs (owned by W2-JOBS). Needs `drive.admin.jobs`.

use rustdrive_api_types::admin::{Job, JobList, ListJobsQuery};

use super::prelude::*;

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
    _caller: RequireScope<Admin>,
    ApiQuery(_query): ApiQuery<ListJobsQuery>,
) -> ApiResult<Json<JobList>> {
    Err(ApiError::not_implemented("jobs.list"))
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
    _caller: RequireScope<Admin>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<Job>> {
    Err(ApiError::not_implemented("jobs.requeue"))
}
