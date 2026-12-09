//! An `IpfsPort` over [`FakeIpfs`] that runs one scripted step just before a named operation,
//! to land a concurrent change (an unpublish, a republish) in the middle of a job.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Cid, IpnsName};

use super::FakeIpfs;
use crate::error::AppError;
use crate::ports::IpfsPort;
use crate::ports::blob_store::{ByteRange, ByteStream};
use crate::ports::ipfs::{AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus};
use crate::ports::kms::KeyMaterial;
use crate::publishing::CiphertextStream;

type Step = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The [`HookedIpfs`] operations a step can precede.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    ImportKey,
    Pin,
    NamePublish,
}

/// [`FakeIpfs`] with one step run before the first call of an operation.
pub struct HookedIpfs {
    inner: Arc<FakeIpfs>,
    step: Mutex<Option<(Before, Step)>>,
}

impl fmt::Debug for HookedIpfs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookedIpfs").finish_non_exhaustive()
    }
}

impl HookedIpfs {
    /// Runs `step` once, before the first `op`.
    pub fn new(
        inner: Arc<FakeIpfs>,
        op: Before,
        step: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self {
            inner,
            step: Mutex::new(Some((op, Box::pin(step)))),
        }
    }

    async fn before(&self, op: Before) {
        let step = {
            let mut slot = self.step.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.take() {
                Some((at, step)) if at == op => Some(step),
                other => {
                    *slot = other;
                    None
                }
            }
        };
        if let Some(step) = step {
            step.await;
        }
    }
}

#[async_trait]
impl IpfsPort for HookedIpfs {
    async fn add(&self, content: CiphertextStream, options: AddOptions) -> Result<Cid, AppError> {
        self.inner.add(content, options).await
    }

    async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        self.inner.add_directory(entries).await
    }

    async fn pin(&self, cid: &Cid) -> Result<(), AppError> {
        self.before(Before::Pin).await;
        self.inner.pin(cid).await
    }

    async fn unpin(&self, cid: &Cid) -> Result<(), AppError> {
        self.inner.unpin(cid).await
    }

    async fn pin_status(&self, cid: &Cid) -> Result<IpfsPinStatus, AppError> {
        self.inner.pin_status(cid).await
    }

    async fn cat_range(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError> {
        self.inner.cat_range(cid, range).await
    }

    async fn import_key(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError> {
        self.before(Before::ImportKey).await;
        self.inner.import_key(name, key).await
    }

    async fn remove_key(&self, name: &str) -> Result<(), AppError> {
        self.inner.remove_key(name).await
    }

    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError> {
        self.inner.list_keys().await
    }

    async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        self.before(Before::NamePublish).await;
        self.inner.name_publish(key, cid, lifetime).await
    }

    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError> {
        self.inner.readiness().await
    }
}
