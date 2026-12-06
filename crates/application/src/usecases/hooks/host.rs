//! The host calls a pre-commit run makes back into the uploading node, and the loader of a
//! stored component's bytes.
//!
//! W1-CORE serves `read-chunk` from memory only; W2-HOOK-PIPELINE decrypts staged and stored
//! content (`HookContent::Staged`, `HookContent::Blob`), enforces `hooks.max_read_bytes` and
//! serves `get-metadata`.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{HookComponentId, TenantId};

use super::content::HookContent;
use crate::error::AppError;
use crate::ports::{ComponentSource, HookHost};
use crate::uow::UnitOfWork;

/// The [`HookHost`] of a run over one upload's content.
#[derive(Debug)]
pub(crate) struct UploadHost<'a> {
    content: &'a HookContent,
}

impl<'a> UploadHost<'a> {
    pub(crate) fn new(content: &'a HookContent) -> Self {
        Self { content }
    }
}

#[async_trait]
impl HookHost for UploadHost<'_> {
    async fn read_chunk(&self, offset: u64, len: u32) -> Result<Bytes, String> {
        match self.content {
            HookContent::Memory(data) => Ok(slice(data, offset, len)),
            HookContent::Staged { .. } | HookContent::Blob(_) => {
                Err("reading this upload's content is not supported yet".to_owned())
            }
        }
    }

    async fn get_metadata(&self, _namespace: &str) -> Result<Option<String>, String> {
        // A file before its commit has no metadata yet.
        Ok(None)
    }
}

/// Up to `len` bytes of `data` from `offset`; empty past the end.
fn slice(data: &Bytes, offset: u64, len: u32) -> Bytes {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(data.len());
    let end = start.saturating_add(len as usize).min(data.len());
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

    #[tokio::test]
    async fn memory_reads_stop_at_the_end_of_the_file() {
        let content = HookContent::Memory(Bytes::from_static(b"hello world"));
        let host = UploadHost::new(&content);
        assert_eq!(host.read_chunk(0, 5).await.unwrap(), "hello");
        assert_eq!(host.read_chunk(6, 100).await.unwrap(), "world");
        assert_eq!(host.read_chunk(50, 10).await.unwrap(), "");
        assert_eq!(host.read_chunk(u64::MAX, u32::MAX).await.unwrap(), "");
        assert_eq!(host.get_metadata("hook.x").await.unwrap(), None);
    }
}
