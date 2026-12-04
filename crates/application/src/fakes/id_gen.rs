use std::sync::atomic::{AtomicU64, Ordering};

use uuid::Uuid;

use crate::ports::IdGen;

/// Sequential IDs: `00000000-0000-0000-0000-000000001001`, `...1002`, ...
#[derive(Debug)]
pub struct FakeIds(AtomicU64);

impl Default for FakeIds {
    fn default() -> Self {
        Self(AtomicU64::new(0x1000))
    }
}

impl IdGen for FakeIds {
    fn next(&self) -> Uuid {
        Uuid::from_u128(u128::from(self.0.fetch_add(1, Ordering::SeqCst) + 1))
    }
}
