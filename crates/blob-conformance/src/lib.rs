//! Conformance suite for the `BlobStore` port.
//!
//! Every adapter runs these cases against a real backend (see `docs/blob-store.md`). The
//! [`conformance_tests!`] macro expands into one `#[tokio::test]` per case. The in-memory store in
//! [`memory`] passes the suite too, which keeps the suite itself honest.

pub mod cases;
pub mod data;
pub mod memory;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A key prefix unique to one test case, so cases can share a bucket and run in parallel.
pub fn unique_prefix(case: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("conformance/{case}/{nanos}-{n}/")
}

/// Expands into one test per conformance case.
///
/// `$factory` is an async expression returning `Option<Box<dyn BlobStore>>`; `None` skips the
/// suite (backend not configured), unless `RUSTDRIVE_REQUIRE_CONFORMANCE` is set, in which case a
/// missing backend fails every case. Large-object cases read their size from
/// `RUSTDRIVE_CONFORMANCE_LARGE_BYTES` (default 2 GiB).
#[macro_export]
macro_rules! conformance_tests {
    ($factory:expr) => {
        $crate::conformance_tests!(@cases $factory;
            round_trip, missing_object, range_middle, range_past_end, range_truncated_at_end,
            delete_is_idempotent, list_prefix_pages_in_key_order, copy_staging_to_content,
            multipart_round_trip, multipart_incomplete_is_invisible, multipart_abort,
            put_replaces_existing);
    };
    (@cases $factory:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some(store) = $crate::require_store($factory.await) else { return };
                $crate::cases::$case(&*store).await;
            }
        )+
    };
}

/// Applies the skip-or-fail policy for an unconfigured backend. `store` is the store under test,
/// or anything a backend-specific test builds from the same configuration.
pub fn require_store<T>(store: Option<T>) -> Option<T> {
    if store.is_none() {
        assert!(
            std::env::var_os("RUSTDRIVE_REQUIRE_CONFORMANCE").is_none(),
            "RUSTDRIVE_REQUIRE_CONFORMANCE is set but no blob store backend is configured"
        );
        eprintln!("blob store backend not configured: skipping conformance case");
    }
    store
}

/// Size of the large multipart case, from `RUSTDRIVE_CONFORMANCE_LARGE_BYTES` (default 2 GiB).
pub fn large_object_bytes() -> u64 {
    std::env::var("RUSTDRIVE_CONFORMANCE_LARGE_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2 * 1024 * 1024 * 1024)
}
