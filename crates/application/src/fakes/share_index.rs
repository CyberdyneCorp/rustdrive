use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use rustdrive_domain::{NodeId, Subject, SubjectId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{ShareEntry, ShareIndex};

#[derive(Debug, Clone, Default)]
pub struct ShareIndexTable {
    pub entries: BTreeMap<(TenantId, Subject, NodeId), ShareEntry>,
}

impl ShareIndexTable {
    /// The nodes with an entry for user `user`, any group or the organization (the candidates
    /// of `TreeRepo::shared_children` and `TreeRepo::shared_drives`).
    pub(crate) fn shared_with(&self, tenant: TenantId, user: &SubjectId) -> BTreeSet<NodeId> {
        self.entries
            .values()
            .filter(|e| e.tenant == tenant)
            .filter(|e| match &e.subject {
                Subject::User(id) => id == user,
                Subject::Group(_) | Subject::Org(_) => true,
            })
            .map(|e| e.node)
            .collect()
    }
}

#[async_trait]
impl ShareIndex for FakeTx {
    async fn upsert(&mut self, entry: &ShareEntry) -> Result<(), AppError> {
        let key = (entry.tenant, entry.subject.clone(), entry.node);
        self.state().share_index.entries.insert(key, entry.clone());
        Ok(())
    }

    async fn remove(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
        node: NodeId,
    ) -> Result<bool, AppError> {
        let key = (tenant, subject.clone(), node);
        Ok(self.state().share_index.entries.remove(&key).is_some())
    }

    async fn list_for(
        &mut self,
        tenant: TenantId,
        subjects: &[Subject],
        page: &PageRequest,
    ) -> Result<Page<ShareEntry>, AppError> {
        let mut mine: Vec<ShareEntry> = self
            .state()
            .share_index
            .entries
            .values()
            .filter(|e| e.tenant == tenant && subjects.contains(&e.subject))
            .cloned()
            .collect();
        mine.sort_by_key(|e| std::cmp::Reverse((e.shared_at, e.node)));
        Ok(paginate(mine, page))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustdrive_domain::{GroupId, NodeId, ShareRole, Subject, SubjectId};
    use uuid::Uuid;

    use crate::fakes::FakeWorld;
    use crate::ports::page::PageRequest;
    use crate::ports::{Clock, ShareEntry};
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn entries_list_newest_first_and_upsert_replaces() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let u = Subject::User(SubjectId::new("u"));
        let entry = |n: u128, role| ShareEntry {
            tenant: t,
            subject: u.clone(),
            node: NodeId::from_uuid(Uuid::from_u128(n)),
            role,
            shared_by: SubjectId::new("o"),
            shared_at: world.clock.now(),
        };
        let mut tx = world.uow.begin().await.unwrap();
        tx.share_index()
            .upsert(&entry(1, ShareRole::Viewer))
            .await
            .unwrap();
        world.clock.advance(Duration::from_secs(1));
        tx.share_index()
            .upsert(&entry(2, ShareRole::Viewer))
            .await
            .unwrap();
        world.clock.advance(Duration::from_secs(1));
        tx.share_index()
            .upsert(&entry(1, ShareRole::Editor))
            .await
            .unwrap();

        let page = tx
            .share_index()
            .list_for(t, std::slice::from_ref(&u), &PageRequest::first(10))
            .await
            .unwrap();
        let nodes: Vec<u128> = page
            .items
            .iter()
            .map(|e| e.node.as_uuid().as_u128())
            .collect();
        assert_eq!(nodes, [1, 2]);
        assert_eq!(page.items[0].role, ShareRole::Editor);
        assert!(
            tx.share_index()
                .remove(t, &u, page.items[0].node)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn the_callers_group_and_org_entries_list_together() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let user = Subject::User(SubjectId::new("u"));
        let group = Subject::Group(GroupId::from_uuid(Uuid::from_u128(7)));
        let stranger = Subject::User(SubjectId::new("x"));
        let mut tx = world.uow.begin().await.unwrap();
        for (n, subject) in [(1, &user), (2, &group), (3, &stranger)] {
            let entry = ShareEntry {
                tenant: t,
                subject: subject.clone(),
                node: NodeId::from_uuid(Uuid::from_u128(n)),
                role: ShareRole::Viewer,
                shared_by: SubjectId::new("o"),
                shared_at: world.clock.now(),
            };
            tx.share_index().upsert(&entry).await.unwrap();
            world.clock.advance(Duration::from_secs(1));
        }
        let page = tx
            .share_index()
            .list_for(t, &[user, group], &PageRequest::first(10))
            .await
            .unwrap();
        let nodes: Vec<u128> = page
            .items
            .iter()
            .map(|e| e.node.as_uuid().as_u128())
            .collect();
        assert_eq!(nodes, [2, 1]);
    }
}
