use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

use crate::ports::blob_store::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};

/// How often each operation ran and how many bytes were written, e.g. to prove that a copy
/// wrote no bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobCalls {
    pub puts: u64,
    pub parts: u64,
    pub bytes_written: u64,
    pub gets: u64,
    pub copies: u64,
    pub deletes: u64,
}

/// An in-memory blob store that counts calls. Buffers whole objects: small data only.
#[derive(Debug, Default)]
pub struct FakeBlobStore {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    objects: BTreeMap<String, Bytes>,
    uploads: HashMap<String, (String, BTreeMap<u16, Bytes>)>,
    next_upload: u64,
    calls: BlobCalls,
}

impl FakeBlobStore {
    pub fn calls(&self) -> BlobCalls {
        self.lock().calls.clone()
    }

    /// The stored bytes of `key`, for asserting they are ciphertext.
    pub fn object(&self, key: &str) -> Option<Bytes> {
        self.lock().objects.get(key).cloned()
    }

    pub fn keys(&self) -> Vec<String> {
        self.lock().objects.keys().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct Once(Option<Bytes>);

impl Stream for Once {
    type Item = Result<Bytes, BlobError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.take().map(Ok))
    }
}

fn once(bytes: Bytes) -> ByteStream {
    Box::pin(Once(Some(bytes)))
}

async fn read_exact(mut body: ByteStream, len: u64) -> Result<Bytes, BlobError> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| body.as_mut().poll_next(cx)).await {
        out.extend_from_slice(&chunk?);
    }
    if out.len() as u64 != len {
        return Err(BlobError::InvalidRequest(format!(
            "declared length {len} but body had {} bytes",
            out.len()
        )));
    }
    Ok(Bytes::from(out))
}

fn slice(data: &Bytes, range: ByteRange) -> Result<Bytes, BlobError> {
    let size = data.len() as u64;
    if range.start >= size {
        return Err(BlobError::RangeNotSatisfiable);
    }
    let end = range.end_inclusive.min(size - 1);
    let (start, end) = (usize::try_from(range.start), usize::try_from(end));
    match (start, end) {
        (Ok(s), Ok(e)) => Ok(data.slice(s..=e)),
        _ => Err(BlobError::RangeNotSatisfiable),
    }
}

#[async_trait]
impl BlobStore for FakeBlobStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        let data = read_exact(body, len).await?;
        let mut inner = self.lock();
        inner.calls.puts += 1;
        inner.calls.bytes_written += len;
        inner.objects.insert(key.to_owned(), data);
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        let mut inner = self.lock();
        inner.calls.gets += 1;
        inner
            .objects
            .get(key)
            .cloned()
            .map(once)
            .ok_or(BlobError::NotFound)
    }

    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        let mut inner = self.lock();
        inner.calls.gets += 1;
        let data = inner.objects.get(key).ok_or(BlobError::NotFound)?;
        slice(data, range).map(once)
    }

    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        let inner = self.lock();
        let data = inner.objects.get(key).ok_or(BlobError::NotFound)?;
        Ok(ObjectInfo {
            key: key.to_owned(),
            size: data.len() as u64,
        })
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        let mut inner = self.lock();
        inner.calls.deletes += 1;
        inner.objects.remove(key);
        Ok(())
    }

    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        let inner = self.lock();
        let mut objects: Vec<ObjectInfo> = inner
            .objects
            .iter()
            .filter(|(k, _)| k.starts_with(prefix) && next.as_ref().is_none_or(|n| *k > n))
            .take(usize::from(limit) + 1)
            .map(|(k, v)| ObjectInfo {
                key: k.clone(),
                size: v.len() as u64,
            })
            .collect();
        let more = objects.len() > usize::from(limit);
        objects.truncate(usize::from(limit));
        let next = more
            .then(|| objects.last().map(|o| o.key.clone()))
            .flatten();
        Ok(ListPage { objects, next })
    }

    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        let mut inner = self.lock();
        inner.calls.copies += 1;
        let data = inner
            .objects
            .get(from)
            .cloned()
            .ok_or(BlobError::NotFound)?;
        inner.objects.insert(to.to_owned(), data);
        Ok(())
    }

    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError> {
        let mut inner = self.lock();
        inner.next_upload += 1;
        let id = format!("upload-{}", inner.next_upload);
        inner
            .uploads
            .insert(id.clone(), (key.to_owned(), BTreeMap::new()));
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
        let data = read_exact(body, len).await?;
        let mut inner = self.lock();
        inner.calls.parts += 1;
        inner.calls.bytes_written += len;
        let (target, parts) = inner
            .uploads
            .get_mut(&upload.0)
            .ok_or(BlobError::UploadNotFound)?;
        if target != key {
            return Err(BlobError::UploadNotFound);
        }
        parts.insert(number, data);
        Ok(CompletedPart {
            number,
            etag: format!("etag-{number}"),
        })
    }

    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        let mut inner = self.lock();
        let (_, stored) = inner
            .uploads
            .remove(&upload.0)
            .ok_or(BlobError::UploadNotFound)?;
        let mut whole = Vec::new();
        for part in parts {
            let data = stored.get(&part.number).ok_or_else(|| {
                BlobError::InvalidRequest(format!("part {} was never uploaded", part.number))
            })?;
            whole.extend_from_slice(data);
        }
        inner.objects.insert(key.to_owned(), Bytes::from(whole));
        Ok(())
    }

    async fn abort_multipart(&self, _key: &str, upload: &UploadId) -> Result<(), BlobError> {
        self.lock().uploads.remove(&upload.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copy_writes_no_bytes() {
        let store = FakeBlobStore::default();
        store
            .put("a", once(Bytes::from_static(b"hello")), 5)
            .await
            .unwrap();
        store.copy("a", "b").await.unwrap();
        let calls = store.calls();
        assert_eq!((calls.bytes_written, calls.copies), (5, 1));
        assert_eq!(store.object("b").unwrap(), Bytes::from_static(b"hello"));
    }

    #[tokio::test]
    async fn ranges_past_the_end_are_unsatisfiable() {
        let store = FakeBlobStore::default();
        store
            .put("a", once(Bytes::from_static(b"hello")), 5)
            .await
            .unwrap();
        let err = store
            .get_range("a", ByteRange::new(5, 9).unwrap())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, BlobError::RangeNotSatisfiable));
    }
}
