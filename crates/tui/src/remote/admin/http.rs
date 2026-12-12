//! The tenant-admin area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the answer to the view models of `types.rs`. Tested against the
//! real `/v1` router over the application's fakes (`crate::remote::http::test_server`).

use async_trait::async_trait;
use rustdrive_client::types::admin::{
    JobState, KeyRotation, KeyStatus, ListJobsQuery, RotationState as ApiRotationState,
};
use time::OffsetDateTime;

use super::AdminRemote;
use super::types::{JobsHealth, KeysHealth, Rotation, RotationState};
use crate::remote::RemoteResult;
use crate::remote::http::HttpRemote;

/// One page of dead jobs: past it the tile says "100+".
const DEAD_PAGE: u16 = 100;
/// The queued jobs counted; the backlog shows "500+" past it.
const QUEUED_PAGE: u16 = 500;

#[async_trait]
impl AdminRemote for HttpRemote {
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        let client = self.client().await?;
        let page = |state, page_size| ListJobsQuery {
            state: Some(state),
            page_size: Some(page_size),
            ..ListJobsQuery::default()
        };
        let dead = client.list_jobs(&page(JobState::Dead, DEAD_PAGE)).await?;
        let queued = client
            .list_jobs(&page(JobState::Queued, QUEUED_PAGE))
            .await?;
        let now = OffsetDateTime::now_utc();
        let oldest = queued.jobs.iter().map(|job| job.run_at).min();
        Ok(JobsHealth {
            dead: dead.jobs.len() as u64,
            dead_more: dead.next_page_token.is_some(),
            queued: queued.jobs.len() as u64,
            oldest_queued: oldest.and_then(|at| (now - at).try_into().ok()),
        })
    }

    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        Ok(keys_of(self.client().await?.key_status().await?))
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

    #[tokio::test]
    async fn an_admin_reads_the_jobs_backlog() {
        let (remote, _dir) = serve_as(ADMIN).await;
        let jobs = remote.jobs_health().await.unwrap();
        assert_eq!(jobs.dead, 0);
        assert!(!jobs.dead_more);
        assert_eq!(jobs.oldest_queued, None);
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
