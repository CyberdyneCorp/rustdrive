//! Applies the writes of accepted (pre-commit) or completed (post-commit) runs: metadata in
//! `hook.<name>` as `MetadataWriter::Hook`, existing labels, annotations on the run's version.
//!
//! W1-CORE: no run returns writes yet, so anything to write is 501 `not_implemented`.
//! W2-HOOK-PIPELINE writes the body.

use rustdrive_domain::{Node, Version};

use super::pre_commit::HookWrites;
use crate::error::AppError;
use crate::uow::Tx;

/// Applies `writes` to `node` and `version` in the commit transaction, before its events.
#[expect(
    clippy::unused_async,
    reason = "W2-HOOK-PIPELINE writes through the transaction"
)]
pub(crate) async fn apply(
    _tx: &mut dyn Tx,
    _node: &Node,
    _version: &Version,
    writes: &[HookWrites],
) -> Result<(), AppError> {
    if writes.iter().all(HookWrites::is_empty) {
        return Ok(());
    }
    Err(AppError::not_implemented("applying hook writes"))
}
