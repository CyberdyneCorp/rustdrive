//! The ID source. Deterministic in tests.

use std::fmt;

use uuid::Uuid;

pub trait IdGen: Send + Sync + fmt::Debug {
    /// A new, globally unique ID. Callers wrap it in the typed ID they need
    /// (`NodeId::from_uuid(ids.next())`).
    fn next(&self) -> Uuid;
}

/// `UUIDv7`: unique and time-ordered, so new rows land at the end of B-tree indexes.
#[derive(Debug, Clone, Copy, Default)]
pub struct UuidV7Ids;

impl IdGen for UuidV7Ids {
    fn next(&self) -> Uuid {
        Uuid::now_v7()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v7_ids_are_unique_and_ordered() {
        let ids = UuidV7Ids;
        let (a, b) = (ids.next(), ids.next());
        assert_ne!(a, b);
        assert!(a < b);
    }
}
