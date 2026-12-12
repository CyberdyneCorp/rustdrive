//! The tenant-admin area of [`FakeRemote`]: its data lives in [`FakeAdmin`] (the fake's
//! `admin` field), and each call is recorded as `Call::Admin(AdminCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and read the request log.

use std::time::Duration;

use async_trait::async_trait;

use super::AdminRemote;
use super::types::{JobsHealth, KeysHealth, Rotation, RotationState};
use crate::remote::fake::{Call, FakeRemote};
use crate::remote::{RemoteError, RemoteResult};

/// The admin data the fake serves.
#[derive(Debug, Default)]
pub struct FakeAdmin {
    jobs: Option<JobsHealth>,
    keys: Option<KeysHealth>,
}

/// One admin call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AdminCall {
    JobsHealth,
    KeysHealth,
}

impl FakeRemote {
    /// Serves `jobs` as the jobs backlog.
    pub fn set_jobs_health(&self, jobs: JobsHealth) {
        self.lock().admin.jobs = Some(jobs);
    }

    /// Serves `keys` from `GET /v1/admin/keys`.
    pub fn set_keys_health(&self, keys: KeysHealth) {
        self.lock().admin.keys = Some(keys);
    }
}

/// Fills `fake` with the demo install's admin data (`rustdrive tui --demo`): a few dead jobs
/// and a rotation under way.
pub(crate) fn demo(fake: &FakeRemote) {
    fake.set_jobs_health(JobsHealth {
        dead: 3,
        dead_more: false,
        queued: 12,
        queued_more: false,
        oldest_queued: Some(Duration::from_secs(42)),
    });
    fake.set_keys_health(KeysHealth {
        active_version: 4,
        cipher: "xchacha20poly1305".into(),
        rotation: Some(Rotation {
            from_version: 3,
            to_version: 4,
            state: RotationState::Running,
            rewrapped: 18_204,
        }),
    });
}

#[async_trait]
impl AdminRemote for FakeRemote {
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        let inner = self.begin(Call::Admin(AdminCall::JobsHealth))?;
        inner.admin.jobs.clone().ok_or(RemoteError::NotFound)
    }

    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        let inner = self.begin(Call::Admin(AdminCall::KeysHealth))?;
        inner.admin.keys.clone().ok_or(RemoteError::NotFound)
    }
}
