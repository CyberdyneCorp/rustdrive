//! Writes file versions. Reached through [`crate::uow::Tx::versions`].

use async_trait::async_trait;
use rustdrive_domain::{NodeId, TenantId, Version, VersionId};

use crate::error::AppError;

#[async_trait]
pub trait VersionWriter: Send {
    /// The number the next version of `node` gets (1 for a new file). Call with the node row
    /// locked so two uploads cannot take the same number.
    async fn next_number(&mut self, tenant: TenantId, node: NodeId) -> Result<u32, AppError>;

    async fn insert(&mut self, version: &Version) -> Result<(), AppError>;

    /// Writes `label` and `keep_forever`; nothing else of a version ever changes.
    async fn update(&mut self, version: &Version) -> Result<(), AppError>;

    /// Deletes a version row. The caller checks it is not current and releases its blob.
    async fn delete(&mut self, tenant: TenantId, id: VersionId) -> Result<(), AppError>;
}
