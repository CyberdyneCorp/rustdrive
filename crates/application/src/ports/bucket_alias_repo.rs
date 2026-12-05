//! S3 bucket aliases (`bucket_aliases`). Reached through [`crate::uow::Tx::bucket_aliases`]
//! (design D-4a.2, decision C6 of D-4a.6).

use async_trait::async_trait;
use rustdrive_domain::{BucketAlias, DriveSlug, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait BucketAliasRepo: Send {
    /// Inserts the alias; returns `false` and inserts nothing when the name is taken. A clash
    /// with a drive slug is the use case's check.
    async fn insert(&mut self, alias: &BucketAlias) -> Result<bool, AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        name: &DriveSlug,
    ) -> Result<Option<BucketAlias>, AppError>;

    /// The tenant's aliases by name.
    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<BucketAlias>, AppError>;

    /// Returns whether an alias was deleted.
    async fn delete(&mut self, tenant: TenantId, name: &DriveSlug) -> Result<bool, AppError>;
}
