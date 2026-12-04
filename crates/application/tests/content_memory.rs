//! Stages a 64 MiB stream through `encrypt_to_staging`, then reads a 64 MiB blob back through
//! `read_range`, and checks that peak heap growth stays far below the content size both ways.
//! Runs in its own test binary because it installs a counting global allocator (which wraps
//! `System` and only updates counters); the two phases share one test so they never measure
//! each other.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_application::content::{Dek, Header, MIN_PART_SIZE, encrypt_to_staging, read_range};
use rustdrive_application::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
use rustdrive_crypto::CipherKind;
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, TenantId};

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
/// A few segments: reading holds one segment and one store chunk at a time.
const READ_LIMIT: usize = 6 << 20;

/// Drains every part and keeps only its size. Serves `object`, if set, in `CHUNK`-sized
/// pieces that share its memory, like a network body.
#[derive(Debug, Default)]
struct Sink {
    parts: Mutex<Vec<u64>>,
    object: Mutex<Option<Bytes>>,
}

#[async_trait]
impl BlobStore for Sink {
    async fn put(&self, _: &str, _: ByteStream, _: u64) -> Result<(), BlobError> {
        Err(BlobError::InvalidRequest("not used".into()))
    }
    async fn get(&self, _: &str) -> Result<ByteStream, BlobError> {
        Err(BlobError::NotFound)
    }
    async fn get_range(&self, _: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        let object = self
            .object
            .lock()
            .unwrap()
            .clone()
            .ok_or(BlobError::NotFound)?;
        let len = object.len() as u64;
        if range.start >= len {
            return Err(BlobError::RangeNotSatisfiable);
        }
        let end = usize::try_from(range.end_inclusive.min(len - 1) + 1).unwrap();
        let start = usize::try_from(range.start).unwrap();
        let pieces = (start..end).step_by(CHUNK).map(move |at| {
            let piece = object.slice(at..(at + CHUNK).min(end));
            Ok(piece)
        });
        Ok(Box::pin(futures::stream::iter(pieces.collect::<Vec<_>>())))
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
async fn staging_and_reading_a_large_stream_keep_memory_bounded() {
    staging_keeps_memory_bounded().await;
    reading_keeps_memory_bounded().await;
}

/// Peak heap growth over the current allocation level while `run` runs.
async fn growth_during<F: std::future::Future>(run: F) -> (F::Output, usize) {
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let out = run.await;
    (out, PEAK.load(Ordering::Relaxed) - baseline)
}

async fn staging_keeps_memory_bounded() {
    let store = Arc::new(Sink::default());
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();

    let (staged, growth) = growth_during(encrypt_to_staging(
        store.clone(),
        "staging/x/big".into(),
        &dek,
        header,
        generated(),
        TOTAL,
    ))
    .await;
    let staged = staged.unwrap();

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

async fn reading_keeps_memory_bounded() {
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();
    let plain = vec![0x5A_u8; usize::try_from(TOTAL).unwrap()];
    let stored = rustdrive_crypto::encrypt(&dek, header.clone(), &plain).unwrap();
    drop(plain);
    let store = Sink::default();
    *store.object.lock().unwrap() = Some(Bytes::from(stored));
    let blob = Blob {
        id: BlobId::from_uuid(uuid::Uuid::from_u128(1)),
        tenant: TenantId::from_uuid(uuid::Uuid::from_u128(2)),
        locator: None,
        object_key: "t/x/big".into(),
        size: TOTAL,
        refcount: 1,
        wrapped_dek: Some(vec![0; 8]),
        kek_version: KekVersion(1),
        cipher: Cipher::XChaCha20Poly1305,
        segment_size: header.segment_size(),
        confidential: true,
        state: BlobState::Active,
        created_at: time::OffsetDateTime::UNIX_EPOCH,
    };

    // Everything but the first and last byte: crosses every segment boundary.
    let (read, growth) = growth_during(async {
        let mut stream = read_range(&store, &blob, &dek, 1..TOTAL - 1).await.unwrap();
        let mut read = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            assert!(chunk.iter().all(|&b| b == 0x5A));
            read += chunk.len() as u64;
        }
        read
    })
    .await;

    assert_eq!(read, TOTAL - 2);
    assert!(
        growth < READ_LIMIT,
        "peak heap growth {growth} bytes reading {TOTAL} bytes of content"
    );
}
