//! The host calls a run makes back into the calling node, and the loader of a stored
//! component's bytes.
//!
//! `read-chunk` serves the upload's plaintext wherever it is held (decision C17): from memory
//! for a simple upload, decrypted from the staged object of a resumable upload, or decrypted
//! from a stored blob (a copy, a file-request upload, a post-commit run). The DEK is unwrapped
//! on the first read only, in a short transaction, so a hook that reads nothing costs no key
//! lookup. Every run reads at most `hooks.max_read_bytes` in total; the hooks role enforces the
//! same cap on its side. `get-metadata` serves the documents of a file that exists: the file of
//! a new version or of a post-commit run; a new file has none yet.

use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures::TryStreamExt;
use rustdrive_domain::{Blob, HookComponentId, Namespace, NodeId, TenantId};
use tokio::sync::OnceCell;

use super::content::HookContent;
use crate::content::{Dek, read_range, staged_blob};
use crate::error::AppError;
use crate::ports::{ComponentSource, HookHost};
use crate::uow::UnitOfWork;
use crate::usecases::Services;

/// The [`HookHost`] of a run over one upload's content.
pub(crate) struct UploadHost<'a> {
    s: &'a Services,
    tenant: TenantId,
    content: &'a HookContent,
    /// The existing file whose metadata `get-metadata` reads; `None` for a new file.
    file: Option<NodeId>,
    budget: ReadBudget,
    /// The content as a readable blob and its DEK, once the first encrypted read needs them.
    source: OnceCell<(Blob, Dek)>,
}

impl<'a> UploadHost<'a> {
    pub(crate) fn new(
        s: &'a Services,
        tenant: TenantId,
        content: &'a HookContent,
        file: Option<NodeId>,
    ) -> Self {
        Self {
            s,
            tenant,
            content,
            file,
            budget: ReadBudget::new(s.settings.hooks.max_read_bytes),
            source: OnceCell::new(),
        }
    }

    /// Decrypts `range` of stored or staged content.
    async fn decrypt(&self, range: Range<u64>) -> Result<Bytes, AppError> {
        let (blob, dek) = self.source.get_or_try_init(|| self.open()).await?;
        let plain = read_range(&*self.s.blobs, blob, dek, range).await?;
        let chunks: Vec<Bytes> = plain.try_collect().await?;
        let mut out = BytesMut::new();
        for chunk in chunks {
            out.extend_from_slice(&chunk);
        }
        Ok(out.freeze())
    }

    /// The content as a blob to read, and its DEK unwrapped in a short transaction.
    async fn open(&self) -> Result<(Blob, Dek), AppError> {
        let keys = &self.s.keys;
        match self.content {
            HookContent::Memory(_) => Err(AppError::internal("in-memory content is not stored")),
            HookContent::Staged {
                staged,
                wrapped_dek,
                kek_version,
            } => {
                let blob = staged_blob(&*self.s.blobs, self.tenant, staged, *kek_version).await?;
                let mut tx = self.s.uow.begin().await?;
                let dek = keys
                    .unwrap_dek(tx.tenants(), self.tenant, *kek_version, wrapped_dek)
                    .await;
                tx.rollback().await?;
                Ok((blob, dek?))
            }
            HookContent::Blob(blob) => {
                let mut tx = self.s.uow.begin().await?;
                let dek = keys.dek_for_blob(tx.tenants(), blob).await;
                tx.rollback().await?;
                Ok((blob.clone(), dek?))
            }
        }
    }

    async fn read_metadata(&self, file: NodeId, namespace: &str) -> Result<Option<String>, String> {
        let namespace = Namespace::parse(namespace).map_err(|e| e.to_string())?;
        if namespace.is_virtual() {
            return Ok(None);
        }
        let unavailable = |_| "the file's metadata is unavailable".to_owned();
        let mut tx = self.s.uow.begin().await.map_err(unavailable)?;
        let entry = tx.metadata().get(self.tenant, file, &namespace).await;
        drop(tx);
        let entry = entry.map_err(unavailable)?;
        Ok(entry.map(|e| serde_json::Value::Object(e.doc.as_map().clone()).to_string()))
    }
}

#[async_trait]
impl HookHost for UploadHost<'_> {
    async fn read_chunk(&self, offset: u64, len: u32) -> Result<Bytes, String> {
        let size = self.content.size();
        let wanted = u64::from(len).min(size.saturating_sub(offset));
        if wanted == 0 {
            return Ok(Bytes::new());
        }
        let n = self.budget.take(wanted)?;
        match self.content {
            HookContent::Memory(data) => Ok(slice(data, offset, n)),
            HookContent::Staged { .. } | HookContent::Blob(_) => self
                .decrypt(offset..offset + n)
                .await
                .map_err(|e| e.detail().to_owned()),
        }
    }

    async fn get_metadata(&self, namespace: &str) -> Result<Option<String>, String> {
        match self.file {
            Some(file) => self.read_metadata(file, namespace).await,
            // A file before its first commit has no metadata.
            None => Ok(None),
        }
    }
}

/// The decrypted bytes a run may still read.
#[derive(Debug)]
struct ReadBudget {
    max: u64,
    remaining: Mutex<u64>,
}

impl ReadBudget {
    fn new(max: u64) -> Self {
        Self {
            max,
            remaining: Mutex::new(max),
        }
    }

    /// Takes up to `wanted` bytes; an error once nothing is left.
    fn take(&self, wanted: u64) -> Result<u64, String> {
        let mut left = self
            .remaining
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *left == 0 {
            return Err(format!("the run read its limit of {} bytes", self.max));
        }
        let taken = wanted.min(*left);
        *left -= taken;
        Ok(taken)
    }
}

/// `n` bytes of `data` from `offset`, both within the data.
fn slice(data: &Bytes, offset: u64, n: u64) -> Bytes {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(data.len());
    let end = start
        .saturating_add(usize::try_from(n).unwrap_or(usize::MAX))
        .min(data.len());
    data.slice(start..end)
}

/// Loads a stored component's bytes in a short transaction, when the hooks role asks.
#[derive(Debug)]
pub(crate) struct StoredComponent {
    pub uow: Arc<dyn UnitOfWork>,
    pub tenant: TenantId,
    pub id: HookComponentId,
}

#[async_trait]
impl ComponentSource for StoredComponent {
    async fn wasm(&self) -> Result<Bytes, AppError> {
        let mut tx = self.uow.begin().await?;
        let wasm = tx.hook_components().wasm(self.tenant, self.id).await?;
        drop(tx);
        wasm.ok_or_else(|| AppError::internal("a bound hook component has no bytes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;

    #[tokio::test]
    async fn memory_reads_stop_at_the_end_of_the_file() {
        let world = FakeWorld::new();
        let content = HookContent::Memory(Bytes::from_static(b"hello world"));
        let host = UploadHost::new(&world.services, world.tenant(), &content, None);
        assert_eq!(host.read_chunk(0, 5).await.unwrap(), "hello");
        assert_eq!(host.read_chunk(6, 100).await.unwrap(), "world");
        assert_eq!(host.read_chunk(50, 10).await.unwrap(), "");
        assert_eq!(host.read_chunk(u64::MAX, u32::MAX).await.unwrap(), "");
        assert_eq!(host.get_metadata("hook.x").await.unwrap(), None);
    }

    #[tokio::test]
    async fn reads_stop_at_the_run_limit() {
        let mut world = FakeWorld::new();
        world.services.settings.hooks.max_read_bytes = 7;
        let content = HookContent::Memory(Bytes::from_static(b"hello world"));
        let host = UploadHost::new(&world.services, world.tenant(), &content, None);
        assert_eq!(host.read_chunk(0, 5).await.unwrap(), "hello");
        assert_eq!(
            host.read_chunk(5, 5).await.unwrap(),
            " w",
            "cut at the limit"
        );
        let err = host.read_chunk(7, 1).await.unwrap_err();
        assert!(err.contains("limit of 7 bytes"), "{err}");
        assert_eq!(
            host.read_chunk(11, 1).await.unwrap(),
            "",
            "past the end costs nothing"
        );
    }

    #[test]
    fn the_budget_is_shared_by_every_read() {
        let budget = ReadBudget::new(10);
        assert_eq!(budget.take(4), Ok(4));
        assert_eq!(budget.take(8), Ok(6));
        assert!(budget.take(1).is_err());
        assert!(ReadBudget::new(0).take(1).is_err());
    }
}
