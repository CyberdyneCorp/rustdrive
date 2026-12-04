//! Stages a 64 MiB stream through `encrypt_to_staging` and checks that peak heap growth stays
//! far below the content size. Runs in its own test binary because it installs a counting
//! global allocator (which wraps `System` and only updates counters).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_application::content::{Dek, Header, MIN_PART_SIZE, encrypt_to_staging};
use rustdrive_application::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
use rustdrive_crypto::CipherKind;

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: delegates every call to the system allocator and only updates counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same contract as the caller's.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const TOTAL: u64 = 64 << 20;
const CHUNK: usize = 256 << 10;
/// Two parts of ciphertext, one segment, one input chunk and slack for the runtime.
const LIMIT: usize = 24 << 20;

/// Drains every part and keeps only its size.
#[derive(Debug, Default)]
struct Sink {
    parts: Mutex<Vec<u64>>,
}

#[async_trait]
impl BlobStore for Sink {
    async fn put(&self, _: &str, _: ByteStream, _: u64) -> Result<(), BlobError> {
        Err(BlobError::InvalidRequest("not used".into()))
    }
    async fn get(&self, _: &str) -> Result<ByteStream, BlobError> {
        Err(BlobError::NotFound)
    }
    async fn get_range(&self, _: &str, _: ByteRange) -> Result<ByteStream, BlobError> {
        Err(BlobError::NotFound)
    }
    async fn head(&self, _: &str) -> Result<ObjectInfo, BlobError> {
        Err(BlobError::NotFound)
    }
    async fn delete(&self, _: &str) -> Result<(), BlobError> {
        Ok(())
    }
    async fn list_prefix(&self, _: &str, _: Option<String>, _: u16) -> Result<ListPage, BlobError> {
        Ok(ListPage::default())
    }
    async fn copy(&self, _: &str, _: &str) -> Result<(), BlobError> {
        Err(BlobError::NotFound)
    }
    async fn create_multipart(&self, _: &str) -> Result<UploadId, BlobError> {
        Ok(UploadId("sink".into()))
    }
    async fn upload_part(
        &self,
        _: &str,
        _: &UploadId,
        number: u16,
        mut body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        while let Some(chunk) = body.next().await {
            drop(chunk?);
        }
        self.parts.lock().unwrap().push(len);
        Ok(CompletedPart {
            number,
            etag: String::new(),
        })
    }
    async fn complete_multipart(
        &self,
        _: &str,
        _: &UploadId,
        _: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        Ok(())
    }
    async fn abort_multipart(&self, _: &str, _: &UploadId) -> Result<(), BlobError> {
        Ok(())
    }
}

/// `TOTAL` bytes in `CHUNK`-sized pieces, generated as they are pulled.
fn generated() -> ByteStream {
    let chunks = TOTAL / CHUNK as u64;
    Box::pin(futures::stream::iter(0..chunks).map(|i| {
        #[allow(clippy::cast_possible_truncation, reason = "a byte pattern")]
        let fill = i as u8;
        Ok(Bytes::from(vec![fill; CHUNK]))
    }))
}

#[tokio::test(flavor = "current_thread")]
async fn staging_a_large_stream_keeps_memory_bounded() {
    let store = Sink::default();
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);

    let staged = encrypt_to_staging(
        &store,
        "staging/x/big".into(),
        &dek,
        header,
        generated(),
        TOTAL,
    )
    .await
    .unwrap();

    let growth = PEAK.load(Ordering::Relaxed) - baseline;
    assert_eq!(staged.plaintext_len, TOTAL);
    assert!(
        growth < LIMIT,
        "peak heap growth {growth} bytes for {TOTAL} bytes of content"
    );
    let parts = store.parts.lock().unwrap().clone();
    assert!(parts.len() > 2, "{parts:?}");
    let (_, full) = parts.split_last().unwrap();
    assert!(full.iter().all(|&p| p >= MIN_PART_SIZE as u64), "{parts:?}");
    assert_eq!(parts.iter().sum::<u64>(), staged.ciphertext_len);
}
