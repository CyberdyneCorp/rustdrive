use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::SingletonLock;
use crate::ports::singleton_lock::SingletonGuard;

/// In-process singleton locks. Share one instance between fake "nodes" to test that a
/// singleton runs once.
#[derive(Debug, Default, Clone)]
pub struct FakeSingletonLock {
    held: Arc<Mutex<HashSet<String>>>,
}

fn lock(m: &Mutex<HashSet<String>>) -> std::sync::MutexGuard<'_, HashSet<String>> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug)]
struct Guard {
    name: String,
    held: Arc<Mutex<HashSet<String>>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        lock(&self.held).remove(&self.name);
    }
}

#[async_trait]
impl SingletonGuard for Guard {
    async fn still_held(&mut self) -> bool {
        lock(&self.held).contains(&self.name)
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

#[async_trait]
impl SingletonLock for FakeSingletonLock {
    async fn try_acquire(&self, name: &str) -> Result<Option<Box<dyn SingletonGuard>>, AppError> {
        if !lock(&self.held).insert(name.to_owned()) {
            return Ok(None);
        }
        Ok(Some(Box::new(Guard {
            name: name.to_owned(),
            held: self.held.clone(),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_holder_at_a_time() {
        let locks = FakeSingletonLock::default();
        let first = locks.try_acquire("purge").await.unwrap();
        assert!(first.is_some());
        assert!(locks.try_acquire("purge").await.unwrap().is_none());
        drop(first);
        assert!(locks.try_acquire("purge").await.unwrap().is_some());
    }
}
