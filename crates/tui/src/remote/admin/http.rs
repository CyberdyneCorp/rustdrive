//! The tenant-admin area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the answer to the view models of `types.rs`. Tested against the
//! real `/v1` router over the application's fakes (`crate::remote::http::test_server`).

use async_trait::async_trait;
use rustdrive_client::types::admin::{
    JobList, JobState, KeyRotation, KeyStatus, ListJobsQuery, RotationState as ApiRotationState,
};
use time::OffsetDateTime;

use super::AdminRemote;
use super::types::{JobsHealth, KeysHealth, Rotation, RotationState};
use crate::remote::RemoteResult;
use crate::remote::http::HttpRemote;

/// One page of dead or queued jobs: past it the tile says "100+". K5's `pageSize=1` would only
/// tell whether any exist; a count up to 100 is what the tile shows.
const PAGE: u16 = 100;

#[async_trait]
impl AdminRemote for HttpRemote {
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        let client = self.client().await?;
        let page = |state, page_size| ListJobsQuery {
            state: Some(state),
            page_size: Some(page_size),
            ..ListJobsQuery::default()
        };
        let dead = client.list_jobs(&page(JobState::Dead, PAGE)).await?;
        let queued = client.list_jobs(&page(JobState::Queued, PAGE)).await?;
        Ok(jobs_of(&dead, &queued, OffsetDateTime::now_utc()))
    }

    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        Ok(keys_of(self.client().await?.key_status().await?))
    }
}

/// The Jobs tile from one page of dead and one of queued jobs, at `now`.
fn jobs_of(dead: &JobList, queued: &JobList, now: OffsetDateTime) -> JobsHealth {
    let oldest = queued.jobs.iter().map(|job| job.run_at).min();
    JobsHealth {
        dead: dead.jobs.len() as u64,
        dead_more: dead.next_page_token.is_some(),
        queued: queued.jobs.len() as u64,
        queued_more: queued.next_page_token.is_some(),
        oldest_queued: oldest.and_then(|at| (now - at).try_into().ok()),
    }
}

fn keys_of(status: KeyStatus) -> KeysHealth {
    KeysHealth {
        active_version: status.active_kek_version,
        cipher: status.cipher,
        rotation: status.rotation.as_ref().map(rotation_of),
    }
}

fn rotation_of(rotation: &KeyRotation) -> Rotation {
    Rotation {
        from_version: rotation.from_version,
        to_version: rotation.to_version,
        state: match rotation.state {
            ApiRotationState::Running => RotationState::Running,
            ApiRotationState::Completed => RotationState::Completed,
            ApiRotationState::Failed => RotationState::Failed,
        },
        rewrapped: rotation.rewrapped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::RemoteError;
    use crate::remote::http::test_server::{ADMIN, MEMBER, serve_as};
    use rustdrive_client::types::admin::Job;

    #[tokio::test]
    async fn an_admin_reads_the_jobs_backlog() {
        let (remote, _dir) = serve_as(ADMIN).await;
        let jobs = remote.jobs_health().await.unwrap();
        assert_eq!(jobs.dead, 0);
        assert!(!jobs.dead_more);
        assert_eq!(jobs.queued, 0);
        assert!(!jobs.queued_more);
        assert_eq!(jobs.oldest_queued, None);
    }

    #[test]
    fn a_full_page_of_queued_jobs_says_more_and_ages_the_oldest() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
        let job = |minutes_ago: i64| Job {
            id: uuid::Uuid::nil(),
            kind: "thumbnail".into(),
            state: JobState::Queued,
            attempts: 0,
            max_attempts: 5,
            run_at: now - time::Duration::minutes(minutes_ago),
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        let queued = JobList {
            jobs: vec![job(1), job(7), job(3)],
            next_page_token: Some("next".into()),
        };
        let none = JobList {
            jobs: Vec::new(),
            next_page_token: None,
        };
        let jobs = jobs_of(&none, &queued, now);
        assert_eq!((jobs.queued, jobs.queued_more), (3, true));
        assert_eq!((jobs.dead, jobs.dead_more), (0, false));
        assert_eq!(
            jobs.oldest_queued,
            Some(std::time::Duration::from_secs(420))
        );
    }

    #[test]
    fn a_key_status_maps_its_rotation() {
        let status = KeyStatus {
            active_kek_version: 4,
            cipher: "aes256gcm".into(),
            rotation: Some(KeyRotation {
                id: uuid::Uuid::nil(),
                from_version: 3,
                to_version: 4,
                state: ApiRotationState::Failed,
                rewrapped: 7,
                started_at: OffsetDateTime::UNIX_EPOCH,
                finished_at: None,
            }),
        };
        let keys = keys_of(status);
        assert_eq!(keys.active_version, 4);
        let rotation = keys.rotation.unwrap();
        assert_eq!(
            (rotation.state, rotation.rewrapped),
            (RotationState::Failed, 7)
        );
    }

    #[tokio::test]
    async fn a_member_is_refused() {
        let (remote, _dir) = serve_as(MEMBER).await;
        assert!(matches!(
            remote.jobs_health().await,
            Err(RemoteError::Forbidden { .. })
        ));
        assert!(matches!(
            remote.keys_health().await,
            Err(RemoteError::Forbidden { .. })
        ));
    }
}
