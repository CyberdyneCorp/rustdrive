use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{MetadataSchema, Namespace, SubjectId, TenantId, Timestamp};
use serde_json::Value;

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::MetadataSchemaRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct SchemaTable {
    pub schemas: BTreeMap<(TenantId, Namespace, u32), MetadataSchema>,
}

impl SchemaTable {
    fn latest(&self, tenant: TenantId, namespace: &Namespace) -> Option<&MetadataSchema> {
        self.schemas
            .values()
            .filter(|s| s.tenant == tenant && &s.namespace == namespace)
            .max_by_key(|s| s.version)
    }
}

#[async_trait]
impl MetadataSchemaRepo for FakeTx {
    async fn register(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        schema: &Value,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<MetadataSchema, AppError> {
        let table = &mut self.state().metadata_schemas;
        let version = table.latest(tenant, namespace).map_or(1, |s| s.version + 1);
        let stored = MetadataSchema {
            tenant,
            namespace: namespace.clone(),
            version,
            schema: schema.clone(),
            created_by: by.clone(),
            created_at: at,
        };
        let key = (tenant, namespace.clone(), version);
        table.schemas.insert(key, stored.clone());
        Ok(stored)
    }

    async fn latest(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataSchema>, AppError> {
        Ok(self
            .state()
            .metadata_schemas
            .latest(tenant, namespace)
            .cloned())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        version: u32,
    ) -> Result<Option<MetadataSchema>, AppError> {
        let key = (tenant, namespace.clone(), version);
        Ok(self.state().metadata_schemas.schemas.get(&key).cloned())
    }

    async fn list_latest(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<MetadataSchema>, AppError> {
        let mut latest: BTreeMap<Namespace, MetadataSchema> = BTreeMap::new();
        for schema in self.state().metadata_schemas.schemas.values() {
            if schema.tenant == tenant {
                latest.insert(schema.namespace.clone(), schema.clone());
            }
        }
        Ok(paginate(latest.into_values().collect(), page))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn each_registration_is_the_next_version_and_the_latest_wins() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let ns = Namespace::parse("legal.contract").unwrap();
        let other = Namespace::parse("ai.summary").unwrap();
        let by = SubjectId::new("root");
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.metadata_schemas();
        let (s1, s2) = (json!({"type": "object"}), json!({"required": ["status"]}));
        assert_eq!(
            repo.register(t, &ns, &s1, &by, at).await.unwrap().version,
            1
        );
        assert_eq!(
            repo.register(t, &ns, &s2, &by, at).await.unwrap().version,
            2
        );
        repo.register(t, &other, &json!({}), &by, at).await.unwrap();

        assert_eq!(repo.latest(t, &ns).await.unwrap().unwrap().version, 2);
        let first = repo.get(t, &ns, 1).await.unwrap().unwrap();
        assert_eq!(first.schema, json!({"type": "object"}));
        assert_eq!(repo.latest(world.other_tenant(), &ns).await.unwrap(), None);
        let page = repo.list_latest(t, &PageRequest::first(10)).await.unwrap();
        let listed: Vec<(&str, u32)> = page
            .items
            .iter()
            .map(|s| (s.namespace.as_str(), s.version))
            .collect();
        assert_eq!(listed, [("ai.summary", 1), ("legal.contract", 2)]);
    }
}
