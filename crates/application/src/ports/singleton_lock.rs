//! Cluster-wide singletons (trash purge, upload expiry, audit writer, checkpoints) through
//! Postgres advisory locks: each runs on exactly one node at a time.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;

/// Held while the singleton runs. Dropping it releases the lock (the adapter's connection goes
/// back to the pool).
#[async_trait]
pub trait SingletonGuard: Send + fmt::Debug {
    /// `false` once the lock was lost (e.g. the database connection dropped); the task must
    /// stop at its next safe point.
    async fn still_held(&mut self) -> bool;

    async fn release(self: Box<Self>) -> Result<(), AppError>;
}

#[async_trait]
pub trait SingletonLock: Send + Sync + fmt::Debug {
    /// Takes the lock named `name` if no node holds it; `None` otherwise. Never waits.
    async fn try_acquire(&self, name: &str) -> Result<Option<Box<dyn SingletonGuard>>, AppError>;
}
