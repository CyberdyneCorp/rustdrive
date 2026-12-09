//! The primary's current WAL position: the `X-Rustdrive-Consistency` token a write response
//! carries when a read replica is configured (phase 7, decision S7). A read sent with it goes
//! to the replica only once the replica has replayed that far.

use async_trait::async_trait;

use crate::error::AppError;
use crate::uow::WalPosition;

#[async_trait]
pub trait WalPositions: Send + Sync + std::fmt::Debug {
    /// The primary's WAL insert position now. Read after a request's commits, it is at or past
    /// every one of them.
    async fn current(&self) -> Result<WalPosition, AppError>;
}
