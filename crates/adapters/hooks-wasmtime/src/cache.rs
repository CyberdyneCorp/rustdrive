//! Compiled components cached by SHA-256 (`hooks.compiled_cache_entries`, 64): a cached
//! component runs without `NeedComponent` and without compiling again. When the cache is full
//! the least recently used entry goes.

use std::collections::HashMap;
use std::sync::Mutex;

/// A bounded least-recently-used map from a component's SHA-256 to its compiled form.
#[derive(Debug)]
pub struct CompiledCache<V> {
    capacity: usize,
    inner: Mutex<Entries<V>>,
}

#[derive(Debug)]
struct Entries<V> {
    by_sha: HashMap<String, (V, u64)>,
    clock: u64,
}

impl<V: Clone> CompiledCache<V> {
    /// A cache of at most `capacity` entries; 0 caches nothing.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            inner: Mutex::new(Entries {
                by_sha: HashMap::new(),
                clock: 0,
            }),
        }
    }

    /// The entry for `sha256`, marked as just used.
    pub fn get(&self, sha256: &str) -> Option<V> {
        let mut entries = self.inner.lock().ok()?;
        entries.clock += 1;
        let now = entries.clock;
        let (value, used) = entries.by_sha.get_mut(sha256)?;
        *used = now;
        Some(value.clone())
    }

    /// Stores `value` for `sha256`, evicting the least recently used entry when full.
    pub fn insert(&self, sha256: &str, value: V) {
        if self.capacity == 0 {
            return;
        }
        let Ok(mut entries) = self.inner.lock() else {
            return;
        };
        entries.clock += 1;
        let now = entries.clock;
        if !entries.by_sha.contains_key(sha256) && entries.by_sha.len() >= self.capacity {
            let oldest = entries
                .by_sha
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(sha, _)| sha.clone());
            if let Some(oldest) = oldest {
                entries.by_sha.remove(&oldest);
            }
        }
        entries.by_sha.insert(sha256.to_owned(), (value, now));
    }

    /// How many entries are cached.
    pub fn len(&self) -> usize {
        self.inner.lock().map_or(0, |e| e.by_sha.len())
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_recently_used_entry_is_evicted() {
        let cache = CompiledCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.get("a"), Some(1));
        cache.insert("c", 3);
        assert_eq!(cache.get("b"), None, "b was used least recently");
        assert_eq!(cache.get("a"), Some(1));
        assert_eq!(cache.get("c"), Some(3));
        cache.insert("c", 4);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get("c"), Some(4));
    }

    #[test]
    fn a_zero_capacity_caches_nothing() {
        let cache = CompiledCache::new(0);
        cache.insert("a", 1);
        assert!(cache.is_empty());
        assert_eq!(cache.get("a"), None);
    }
}
