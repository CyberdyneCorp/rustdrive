//! The operator area of [`FakeRemote`]: its data lives in [`FakeOperator`] (the fake's
//! `operator` field), and each call is recorded as `Call::Operator(OperatorCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and check that no operator request was
//! sent.

use std::time::Duration;

use async_trait::async_trait;

use super::OperatorRemote;
use super::types::{JobCounts, Overview, ShardCounts, ShardFailed, TenantCounts, Usage};
use crate::remote::fake::{Call, FakeRemote};
use crate::remote::{RemoteError, RemoteResult};

/// The operator data the fake serves.
#[derive(Debug, Default)]
pub struct FakeOperator {
    /// `None`: the operator API is off (404).
    overview: Option<Overview>,
}

/// One operator call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OperatorCall {
    Overview,
}

impl FakeRemote {
    /// Serves `overview` from `GET /v1/operator/overview`.
    pub fn set_overview(&self, overview: Overview) {
        self.lock().operator.overview = Some(overview);
    }
}

/// The demo install's overview: three shards (one draining, one unready), 40 tenants, an online
/// move under way, and one shard the usage fan-out could not reach.
pub fn demo_overview() -> Overview {
    Overview {
        shards: ShardCounts {
            active: 2,
            draining: 1,
            retired: 0,
            ready: 2,
            unready: 1,
        },
        tenants: TenantCounts {
            provisioning: 1,
            active: 38,
            moving: 1,
        },
        unfinished_moves: 1,
        jobs: JobCounts {
            queued: 14,
            running: 3,
            dead: 2,
            oldest_due: Some(Duration::from_secs(95)),
        },
        usage: Usage {
            bytes: 412_316_860_416,
            blobs: 1_204_311,
            quota_bytes: Some(1_099_511_627_776),
        },
        node_version: "0.9.0".into(),
        shards_failed: vec![ShardFailed {
            shard: "s3".into(),
            reason: "timeout".into(),
        }],
    }
}

/// Fills `fake` with the demo install (`rustdrive tui --demo`).
pub(crate) fn demo(fake: &FakeRemote) {
    fake.set_overview(demo_overview());
}

#[async_trait]
impl OperatorRemote for FakeRemote {
    async fn overview(&self) -> RemoteResult<Overview> {
        let inner = self.begin(Call::Operator(OperatorCall::Overview))?;
        inner.operator.overview.clone().ok_or(RemoteError::NotFound)
    }
}
