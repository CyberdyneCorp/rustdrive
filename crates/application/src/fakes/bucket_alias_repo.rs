use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{BucketAlias, DriveSlug, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::BucketAliasRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct BucketAliasTable {
    pub aliases: BTreeMap<(TenantId, DriveSlug), BucketAlias>,
}

#[async_trait]
impl BucketAliasRepo for FakeTx {
    async fn insert(&mut self, alias: &BucketAlias) -> Result<bool, AppError> {
        let table = &mut self.state().bucket_aliases.aliases;
        let key = (alias.tenant, alias.name.clone());
        if table.contains_key(&key) {
            return Ok(false);
        }
        table.insert(key, alias.clone());
        Ok(true)
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        name: &DriveSlug,
    ) -> Result<Option<BucketAlias>, AppError> {
        let table = &self.state().bucket_aliases.aliases;
        Ok(table.get(&(tenant, name.clone())).cloned())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<BucketAlias>, AppError> {
        let aliases: Vec<BucketAlias> = self
            .state()
            .bucket_aliases
            .aliases
            .values()
            .filter(|a| a.tenant == tenant)
            .cloned()
            .collect();
        Ok(paginate(aliases, page))
    }

    async fn delete(&mut self, tenant: TenantId, name: &DriveSlug) -> Result<bool, AppError> {
        let table = &mut self.state().bucket_aliases.aliases;
        Ok(table.remove(&(tenant, name.clone())).is_some())
    }
}
