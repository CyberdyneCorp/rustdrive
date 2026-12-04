use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Grant, NodeId, PermissionId, ShareRole, Subject, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::PermissionRepo;

#[derive(Debug, Clone, Default)]
pub struct PermissionTable {
    pub grants: BTreeMap<(TenantId, PermissionId), Grant>,
}

impl PermissionTable {
    fn on_node(&self, tenant: TenantId, node: NodeId) -> impl Iterator<Item = &Grant> {
        self.grants
            .values()
            .filter(move |g| g.tenant == tenant && g.node == node)
    }
}

#[async_trait]
impl PermissionRepo for FakeTx {
    async fn insert(&mut self, grant: &Grant) -> Result<(), AppError> {
        let table = &mut self.state().permissions;
        let exists = table
            .on_node(grant.tenant, grant.node)
            .any(|g| g.subject == grant.subject);
        if exists {
            return Err(AppError::conflict(
                "the subject already has a grant on this node",
            ));
        }
        table.grants.insert((grant.tenant, grant.id), grant.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: PermissionId) -> Result<Option<Grant>, AppError> {
        Ok(self.state().permissions.grants.get(&(tenant, id)).cloned())
    }

    async fn find(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        subject: &Subject,
    ) -> Result<Option<Grant>, AppError> {
        Ok(self
            .state()
            .permissions
            .on_node(tenant, node)
            .find(|g| g.subject == *subject)
            .cloned())
    }

    async fn list_for_nodes(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<Grant>, AppError> {
        let table = &self.state().permissions;
        let mut out = Vec::new();
        for node in nodes {
            let mut on_node: Vec<Grant> = table.on_node(tenant, *node).cloned().collect();
            on_node.sort_by_key(|g| (g.granted_at, g.id));
            out.extend(on_node);
        }
        Ok(out)
    }

    async fn for_subject(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
    ) -> Result<Vec<Grant>, AppError> {
        let mut out: Vec<Grant> = self
            .state()
            .permissions
            .grants
            .values()
            .filter(|g| g.tenant == tenant && g.subject == *subject)
            .cloned()
            .collect();
        out.sort_by_key(|g| (g.granted_at, g.id));
        Ok(out)
    }

    async fn set_role(
        &mut self,
        tenant: TenantId,
        id: PermissionId,
        role: ShareRole,
    ) -> Result<bool, AppError> {
        let grant = self.state().permissions.grants.get_mut(&(tenant, id));
        Ok(grant.map(|g| g.role = role).is_some())
    }

    async fn delete(&mut self, tenant: TenantId, id: PermissionId) -> Result<bool, AppError> {
        Ok(self
            .state()
            .permissions
            .grants
            .remove(&(tenant, id))
            .is_some())
    }

    async fn owners_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<Grant>, AppError> {
        // The fake transaction holds the whole state, so every read is already locked.
        Ok(self
            .state()
            .permissions
            .on_node(tenant, node)
            .filter(|g| g.role == ShareRole::Owner)
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Grant, NodeId, PermissionId, ScopedSubject, ShareRole, SubjectId};
    use uuid::Uuid;

    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::uow::UnitOfWork;

    fn grant(world: &FakeWorld, n: u128, who: &str, role: ShareRole) -> Grant {
        let user = ScopedSubject::caller(world.tenant(), SubjectId::new(who));
        Grant::new(
            PermissionId::from_uuid(Uuid::from_u128(n)),
            (world.tenant(), NodeId::from_uuid(Uuid::from_u128(1))),
            user,
            role,
            (SubjectId::new("owner"), world.clock.now()),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn one_grant_per_subject_and_node_and_owners_are_listed() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let node = NodeId::from_uuid(Uuid::from_u128(1));
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.permissions();
        repo.insert(&grant(&world, 1, "o", ShareRole::Owner))
            .await
            .unwrap();
        repo.insert(&grant(&world, 2, "u", ShareRole::Viewer))
            .await
            .unwrap();
        let dup = repo.insert(&grant(&world, 3, "u", ShareRole::Editor)).await;
        assert_eq!(dup.unwrap_err().code(), ErrorCode::Conflict);

        let id = PermissionId::from_uuid(Uuid::from_u128(2));
        assert!(repo.set_role(t, id, ShareRole::Owner).await.unwrap());
        assert_eq!(repo.owners_for_update(t, node).await.unwrap().len(), 2);
        assert!(repo.delete(t, id).await.unwrap());
        assert_eq!(repo.list_for_nodes(t, &[node]).await.unwrap().len(), 1);
        assert!(repo.get(world.other_tenant(), id).await.unwrap().is_none());
    }
}
