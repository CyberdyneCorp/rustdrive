use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{MetadataEntry, Namespace, NodeId, SubjectId, TenantId, Timestamp};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::MetadataRepo;

#[derive(Debug, Clone, Default)]
pub struct MetadataTable {
    pub docs: BTreeMap<(TenantId, NodeId, Namespace), MetadataEntry>,
}

impl MetadataTable {
    /// The node's document of `namespace` (the search fake's metadata terms).
    pub(crate) fn doc(
        &self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Option<&MetadataEntry> {
        self.docs.get(&(tenant, node, namespace.clone()))
    }
}

#[async_trait]
impl MetadataRepo for FakeTx {
    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        Ok(self.state().metadata.doc(tenant, node, namespace).cloned())
    }

    /// The fake's transactions are serialized, so reading is locking.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        MetadataRepo::get(self, tenant, node, namespace).await
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<MetadataEntry>, AppError> {
        Ok(self
            .state()
            .metadata
            .docs
            .values()
            .filter(|e| e.tenant == tenant && e.node == node)
            .cloned()
            .collect())
    }

    async fn put(&mut self, entry: &MetadataEntry) -> Result<(), AppError> {
        if entry.namespace.is_virtual() {
            return Err(AppError::internal("system.labels is never stored"));
        }
        let key = (entry.tenant, entry.node, entry.namespace.clone());
        self.state().metadata.docs.insert(key, entry.clone());
        Ok(())
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<bool, AppError> {
        let key = (tenant, node, namespace.clone());
        Ok(self.state().metadata.docs.remove(&key).is_some())
    }

    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let copies: Vec<MetadataEntry> = MetadataRepo::list(self, tenant, source)
            .await?
            .into_iter()
            .map(|entry| MetadataEntry {
                node: copy,
                revision: 1,
                updated_by: by.clone(),
                updated_at: at,
                ..entry
            })
            .collect();
        for entry in copies {
            MetadataRepo::put(self, &entry).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::MetadataDoc;
    use rustdrive_domain::metadata::MAX_DOC_BYTES;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    fn entry(world: &FakeWorld, node: NodeId, ns: &str, doc: serde_json::Value) -> MetadataEntry {
        MetadataEntry {
            tenant: world.tenant(),
            node,
            namespace: Namespace::parse(ns).unwrap(),
            doc: MetadataDoc::parse(doc, MAX_DOC_BYTES).unwrap(),
            schema_version: Some(2),
            revision: 3,
            updated_by: SubjectId::new("alice"),
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[tokio::test]
    async fn documents_are_put_read_listed_deleted_and_copied() {
        let world = FakeWorld::new();
        let a = NodeId::from_uuid(Uuid::from_u128(1));
        let b = NodeId::from_uuid(Uuid::from_u128(2));
        let contract = entry(&world, a, "legal.contract", json!({"status": "draft"}));
        let summary = entry(&world, a, "ai.summary", json!({"text": "x"}));
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.metadata();
        repo.put(&contract).await.unwrap();
        repo.put(&summary).await.unwrap();
        let ns = &contract.namespace;
        assert_eq!(
            repo.get(world.tenant(), a, ns).await.unwrap().as_ref(),
            Some(&contract)
        );
        assert_eq!(repo.get(world.other_tenant(), a, ns).await.unwrap(), None);
        let listed = repo.list(world.tenant(), a).await.unwrap();
        assert_eq!(listed, [summary.clone(), contract.clone()], "by namespace");

        let at = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
        let bob = SubjectId::new("bob");
        repo.copy_node(world.tenant(), a, b, &bob, at)
            .await
            .unwrap();
        let copied = repo.get(world.tenant(), b, ns).await.unwrap().unwrap();
        assert_eq!(copied.doc, contract.doc);
        assert_eq!(copied.schema_version, Some(2));
        assert_eq!((copied.revision, &copied.updated_by), (1, &bob));

        assert!(repo.delete(world.tenant(), a, ns).await.unwrap());
        assert!(!repo.delete(world.tenant(), a, ns).await.unwrap());
        let labels = MetadataEntry {
            namespace: Namespace::system_labels(),
            ..summary
        };
        assert!(repo.put(&labels).await.is_err(), "never stored");
    }
}
