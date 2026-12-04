//! An in-memory `BlobStore` for unit tests of code that depends on the port.
//!
//! It buffers whole objects, so it is not for large data. It passes the conformance suite.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};

use crate::data::{collect, once};

#[derive(Debug, Default)]
struct State {
    objects: BTreeMap<String, Bytes>,
    uploads: HashMap<String, Upload>,
}

#[derive(Debug)]
struct Upload {
    key: String,
    parts: BTreeMap<u16, Bytes>,
}

/// In-memory blob store.
#[derive(Debug, Default)]
pub struct MemoryBlobStore {
    state: Mutex<State>,
    next_upload: AtomicU64,
}

impl MemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }
}

async fn read_exact(body: ByteStream, len: u64) -> Result<Bytes, BlobError> {
    let data = collect(body).await?;
    if data.len() as u64 != len {
        return Err(BlobError::InvalidRequest(format!(
            "declared length {len} but body had {} bytes",
            data.len()
        )));
    }
    Ok(Bytes::from(data))
}

#[async_trait]
impl BlobStore for MemoryBlobStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        let data = read_exact(body, len).await?;
        self.with(|s| s.objects.insert(key.to_owned(), data));
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        let data = self.with(|s| s.objects.get(key).cloned());
        data.map(|d| once(d.to_vec())).ok_or(BlobError::NotFound)
    }

    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        let data = self
            .with(|s| s.objects.get(key).cloned())
            .ok_or(BlobError::NotFound)?;
        let size = data.len() as u64;
        if range.start >= size {
            return Err(BlobError::RangeNotSatisfiable);
        }
        let end = range.end_inclusive.min(size - 1);
        let (start, end) = (
            usize::try_from(range.start).map_err(|e| BlobError::InvalidRequest(e.to_string()))?,
            usize::try_from(end).map_err(|e| BlobError::InvalidRequest(e.to_string()))?,
        );
        Ok(once(data.slice(start..=end).to_vec()))
    }

    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        self.with(|s| s.objects.get(key).map(|d| d.len() as u64))
            .map(|size| ObjectInfo {
                key: key.to_owned(),
                size,
            })
            .ok_or(BlobError::NotFound)
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.with(|s| s.objects.remove(key));
        Ok(())
    }

    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        let limit = usize::from(limit.max(1));
        self.with(|s| {
            let mut matching = s
                .objects
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .filter(|(k, _)| next.as_ref().is_none_or(|after| *k > after))
                .map(|(k, v)| ObjectInfo {
                    key: k.clone(),
                    size: v.len() as u64,
                });
            let objects: Vec<_> = matching.by_ref().take(limit).collect();
            let more = matching.next().is_some();
            let next = more
                .then(|| objects.last().map(|o| o.key.clone()))
                .flatten();
            Ok(ListPage { objects, next })
        })
    }

    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.with(|s| {
            let data = s.objects.get(from).cloned().ok_or(BlobError::NotFound)?;
            s.objects.insert(to.to_owned(), data);
            Ok(())
        })
    }

    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError> {
        let id = format!("mem-{}", self.next_upload.fetch_add(1, Ordering::Relaxed));
        self.with(|s| {
            s.uploads.insert(
                id.clone(),
                Upload {
                    key: key.to_owned(),
                    parts: BTreeMap::new(),
                },
            )
        });
        Ok(UploadId(id))
    }

    async fn upload_part(
        &self,
        key: &str,
        upload: &UploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        if number == 0 {
            return Err(BlobError::InvalidRequest("part numbers start at 1".into()));
        }
        let data = read_exact(body, len).await?;
        self.with(|s| {
            let up = s
                .uploads
                .get_mut(&upload.0)
                .filter(|u| u.key == key)
                .ok_or(BlobError::UploadNotFound)?;
            up.parts.insert(number, data);
            Ok(CompletedPart {
                number,
                etag: format!("{}-{number}", upload.0),
            })
        })
    }

    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        self.with(|s| {
            let up = s
                .uploads
                .remove(&upload.0)
                .filter(|u| u.key == key)
                .ok_or(BlobError::UploadNotFound)?;
            let mut out = Vec::new();
            for part in &parts {
                let data = up.parts.get(&part.number).ok_or_else(|| {
                    BlobError::InvalidRequest(format!("part {} was not uploaded", part.number))
                })?;
                out.extend_from_slice(data);
            }
            s.objects.insert(key.to_owned(), Bytes::from(out));
            Ok(())
        })
    }

    async fn abort_multipart(&self, _key: &str, upload: &UploadId) -> Result<(), BlobError> {
        self.with(|s| s.uploads.remove(&upload.0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::MemoryBlobStore;
    use rustdrive_application::BlobStore;

    fn store() -> std::future::Ready<Option<Box<dyn BlobStore>>> {
        std::future::ready(Some(Box::new(MemoryBlobStore::new())))
    }

    crate::conformance_tests!(store());

    #[test]
    fn pattern_is_deterministic() {
        crate::cases::pattern_is_deterministic();
    }

    #[tokio::test]
    async fn large_multipart_small_size() {
        let s = MemoryBlobStore::new();
        crate::cases::large_multipart(&s, 11 * 1024 * 1024, 5 * 1024 * 1024).await;
    }
}
