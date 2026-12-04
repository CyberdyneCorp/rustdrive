//! Streams a large multipart upload (2 GiB by default) and checks that peak heap growth stays
//! below 64 MiB. Runs in its own test binary because it installs a counting global allocator.
//! The allocator is the only `unsafe` code in the workspace; it just wraps `System`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
#![allow(unsafe_code)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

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

const LIMIT: usize = 64 * 1024 * 1024;
const PART: u64 = 8 * 1024 * 1024;

#[tokio::test(flavor = "current_thread")]
async fn large_multipart_stays_within_memory_bound() {
    let Some(store) = rustdrive_blob_conformance::require_store(common::store_from_env().await)
    else {
        return;
    };
    let total = rustdrive_blob_conformance::large_object_bytes();
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    rustdrive_blob_conformance::cases::large_multipart(&*store, total, PART).await;
    let growth = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);
    assert!(
        growth < LIMIT,
        "peak heap growth {growth} bytes for a {total}-byte transfer exceeds {LIMIT}"
    );
    eprintln!("large multipart: {total} bytes, peak heap growth {growth} bytes");
}
