use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{Cid, RemotePinState};

use crate::error::AppError;
use crate::ports::remote_pinning::{RemotePin, RemotePinningPort, RemoteService};

/// A scripted Pinning Service API. `add_pin` answers the next scripted outcome, else a
/// `queued` pin with a fresh request ID; `pin_status` answers the status last set with
/// [`FakeRemotePinning::set_status`]. Records every call's endpoint and CID, never the token.
#[derive(Debug, Default)]
pub struct FakeRemotePinning {
    state: Mutex<RemoteState>,
}

#[derive(Debug, Default)]
struct RemoteState {
    script: VecDeque<Result<RemotePin, AppError>>,
    pins: BTreeMap<String, (Cid, RemotePinState)>,
    calls: Vec<RemoteCall>,
    next_id: u64,
}

/// One call the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCall {
    Add {
        endpoint: String,
        cid: Cid,
        name: String,
    },
    Status {
        endpoint: String,
        request_id: String,
    },
    Remove {
        endpoint: String,
        request_id: String,
    },
}

impl FakeRemotePinning {
    /// The next `add_pin` answers `outcome`.
    pub fn respond(&self, outcome: Result<RemotePin, AppError>) {
        self.lock().script.push_back(outcome);
    }

    /// The remote service now reports `status` for `request_id`.
    pub fn set_status(&self, request_id: &str, status: RemotePinState) {
        if let Some(pin) = self.lock().pins.get_mut(request_id) {
            pin.1 = status;
        }
    }

    /// Every call, in order.
    pub fn calls(&self) -> Vec<RemoteCall> {
        self.lock().calls.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RemoteState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl RemotePinningPort for FakeRemotePinning {
    async fn add_pin(
        &self,
        service: &RemoteService<'_>,
        cid: &Cid,
        name: &str,
    ) -> Result<RemotePin, AppError> {
        let mut state = self.lock();
        state.calls.push(RemoteCall::Add {
            endpoint: service.endpoint.to_owned(),
            cid: cid.clone(),
            name: name.to_owned(),
        });
        if let Some(outcome) = state.script.pop_front() {
            return outcome;
        }
        state.next_id += 1;
        let request_id = format!("req-{}", state.next_id);
        let status = RemotePinState::Queued;
        state.pins.insert(request_id.clone(), (cid.clone(), status));
        Ok(RemotePin { request_id, status })
    }

    async fn pin_status(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<RemotePin, AppError> {
        let mut state = self.lock();
        state.calls.push(RemoteCall::Status {
            endpoint: service.endpoint.to_owned(),
            request_id: request_id.to_owned(),
        });
        let (_, status) = state.pins.get(request_id).ok_or_else(AppError::not_found)?;
        Ok(RemotePin {
            request_id: request_id.to_owned(),
            status: *status,
        })
    }

    async fn remove_pin(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<(), AppError> {
        let mut state = self.lock();
        state.calls.push(RemoteCall::Remove {
            endpoint: service.endpoint.to_owned(),
            request_id: request_id.to_owned(),
        });
        state.pins.remove(request_id);
        Ok(())
    }
}
