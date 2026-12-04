use std::sync::Mutex;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::HookRunner;
use crate::ports::hook_runner::{PreCommit, Verdict};

/// Accepts by default; [`FakeHooks::reject_with`] makes it reject, and it records every call.
#[derive(Debug, Default)]
pub struct FakeHooks {
    reject: Mutex<Option<String>>,
    seen: Mutex<Vec<PreCommit>>,
}

impl FakeHooks {
    pub fn reject_with(&self, reason: &str) {
        *lock(&self.reject) = Some(reason.to_owned());
    }

    pub fn calls(&self) -> Vec<PreCommit> {
        lock(&self.seen).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait]
impl HookRunner for FakeHooks {
    async fn pre_commit(&self, upload: &PreCommit) -> Result<Verdict, AppError> {
        lock(&self.seen).push(upload.clone());
        Ok(match lock(&self.reject).clone() {
            Some(reason) => Verdict::Reject(reason),
            None => Verdict::Accept,
        })
    }
}
