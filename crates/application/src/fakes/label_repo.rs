use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use rustdrive_domain::{Label, LabelId, LabelName, NodeId, SubjectId, TenantId, Timestamp};

use super::{FakeTx, paginate};
use crate::error::{AppError, ErrorCode};
use crate::ports::page::{Page, PageRequest};
use crate::ports::{DetachedNode, LabelRepo};

#[derive(Debug, Clone, Default)]
pub struct LabelTable {
    pub labels: BTreeMap<(TenantId, LabelId), Label>,
    /// `(tenant, node, label)` of every attached label.
    pub on_nodes: BTreeSet<(TenantId, NodeId, LabelId)>,
    /// Calls of `labels_of`, committed or not (the one-read-per-page tests of `fields=labels`).
    pub reads: Arc<AtomicUsize>,
}

impl LabelTable {
    fn by_name(&self, tenant: TenantId, name: &LabelName) -> Option<&Label> {
        self.labels
            .values()
            .find(|l| l.tenant == tenant && l.name.same_as(name))
    }

    /// Whether `node` carries a label named `name` (the search fake's `label:` term).
    pub(crate) fn has(&self, tenant: TenantId, node: NodeId, name: &LabelName) -> bool {
        self.by_name(tenant, name)
            .is_some_and(|label| self.on_nodes.contains(&(tenant, node, label.id)))
    }

    fn of(&self, tenant: TenantId, node: NodeId) -> Vec<LabelId> {
        self.on_nodes
            .iter()
            .filter(|(t, n, _)| *t == tenant && *n == node)
            .map(|(_, _, label)| *label)
            .collect()
    }

    /// A name taken by a label other than `except`: 409 `name_conflict`.
    fn ensure_free(&self, label: &Label) -> Result<(), AppError> {
        match self.by_name(label.tenant, &label.name) {
            Some(other) if other.id != label.id => Err(AppError::new(
                ErrorCode::NameConflict,
                "a label with this name exists",
            )),
            _ => Ok(()),
        }
    }
}

fn by_key(labels: &mut [Label]) {
    labels.sort_by(|a, b| a.name.key().cmp(&b.name.key()).then(a.id.cmp(&b.id)));
}

#[async_trait]
impl LabelRepo for FakeTx {
    async fn create(&mut self, label: &Label) -> Result<(), AppError> {
        let table = &mut self.state().labels;
        table.ensure_free(label)?;
        table.labels.insert((label.tenant, label.id), label.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: LabelId) -> Result<Option<Label>, AppError> {
        Ok(self.state().labels.labels.get(&(tenant, id)).cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Label>, AppError> {
        self.get(tenant, id).await
    }

    async fn find_by_name(
        &mut self,
        tenant: TenantId,
        name: &LabelName,
    ) -> Result<Option<Label>, AppError> {
        Ok(self.state().labels.by_name(tenant, name).cloned())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<Label>, AppError> {
        let mut labels: Vec<Label> = self
            .state()
            .labels
            .labels
            .values()
            .filter(|l| l.tenant == tenant)
            .cloned()
            .collect();
        by_key(&mut labels);
        Ok(paginate(labels, page))
    }

    async fn most_used(&mut self, tenant: TenantId, limit: u16) -> Result<Vec<Label>, AppError> {
        let table = &self.state().labels;
        let uses = |label: &Label| {
            let attached = table.on_nodes.iter();
            attached
                .filter(|(t, _, id)| (*t, *id) == (tenant, label.id))
                .count()
        };
        let labels = table.labels.values().filter(|l| l.tenant == tenant);
        let mut labels: Vec<Label> = labels.cloned().collect();
        labels.sort_by_key(|l| (std::cmp::Reverse(uses(l)), l.id));
        labels.truncate(usize::from(limit));
        Ok(labels)
    }

    async fn update(&mut self, label: &Label) -> Result<bool, AppError> {
        let table = &mut self.state().labels;
        let key = (label.tenant, label.id);
        if !table.labels.contains_key(&key) {
            return Ok(false);
        }
        table.ensure_free(label)?;
        table.labels.insert(key, label.clone());
        Ok(true)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Vec<DetachedNode>>, AppError> {
        let state = self.state();
        let table = &mut state.labels;
        if table.labels.remove(&(tenant, id)).is_none() {
            return Ok(None);
        }
        // Like the database's foreign keys, a label is only ever on an existing node; the
        // tree lookup includes quarantined and trashed nodes.
        let nodes = table
            .on_nodes
            .iter()
            .filter(|(t, _, label)| *t == tenant && *label == id)
            .filter_map(|(_, node, _)| state.tree.find(tenant, *node))
            .map(|node| DetachedNode {
                node: node.id,
                drive: node.drive,
            })
            .collect();
        table
            .on_nodes
            .retain(|(t, _, label)| !(*t == tenant && *label == id));
        Ok(Some(nodes))
    }

    async fn attach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
        _by: &SubjectId,
        _at: Timestamp,
    ) -> Result<bool, AppError> {
        Ok(self.state().labels.on_nodes.insert((tenant, node, label)))
    }

    async fn detach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
    ) -> Result<bool, AppError> {
        Ok(self.state().labels.on_nodes.remove(&(tenant, node, label)))
    }

    async fn labels_of(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<BTreeMap<NodeId, Vec<Label>>, AppError> {
        let table = &self.state().labels;
        table.reads.fetch_add(1, Ordering::SeqCst);
        let mut out = BTreeMap::new();
        for node in nodes {
            let mut labels: Vec<Label> = table
                .of(tenant, *node)
                .into_iter()
                .filter_map(|id| table.labels.get(&(tenant, id)).cloned())
                .collect();
            if !labels.is_empty() {
                by_key(&mut labels);
                out.insert(*node, labels);
            }
        }
        Ok(out)
    }

    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        _by: &SubjectId,
        _at: Timestamp,
    ) -> Result<(), AppError> {
        let table = &mut self.state().labels;
        for label in table.of(tenant, source) {
            table.on_nodes.insert((tenant, copy, label));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{LabelColor, Node};
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    fn label(world: &FakeWorld, id: u128, name: &str) -> Label {
        Label {
            id: LabelId::from_uuid(Uuid::from_u128(id)),
            tenant: world.tenant(),
            name: LabelName::parse(name).unwrap(),
            color: LabelColor::parse("#2e7d32").unwrap(),
            created_by: SubjectId::new("alice"),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[tokio::test]
    async fn names_are_unique_case_insensitively() {
        let world = FakeWorld::new();
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.labels();
        repo.create(&label(&world, 1, "finance")).await.unwrap();
        let err = repo.create(&label(&world, 2, "Finance")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NameConflict);
        repo.create(&label(&world, 3, "legal")).await.unwrap();
        let rename = label(&world, 3, "FINANCE");
        let err = repo.update(&rename).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NameConflict);
        let recolor = Label {
            color: LabelColor::parse("#000000").unwrap(),
            ..label(&world, 1, "Finance")
        };
        assert!(repo.update(&recolor).await.unwrap(), "its own name is free");
        assert!(!repo.update(&label(&world, 9, "x")).await.unwrap());
        let found = repo
            .find_by_name(world.tenant(), &LabelName::parse("FINANCE").unwrap())
            .await
            .unwrap();
        assert_eq!(found.map(|l| l.id), Some(recolor.id));
        let page = repo
            .list(world.tenant(), &PageRequest::first(10))
            .await
            .unwrap();
        let names: Vec<&str> = page.items.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Finance", "legal"]);
    }

    #[tokio::test]
    async fn attach_detach_copy_read_in_one_batch_and_delete() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let by = SubjectId::new("alice");
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let (finance, legal) = (label(&world, 1, "finance"), label(&world, 2, "legal"));
        let (drive, root) = world.personal_drive("alice").await;
        {
            let state = world.uow.shared_state();
            let tree = &mut state.lock().await.tree;
            for n in 1..=3 {
                let id = node(n);
                tree.nodes.insert(id, Node { id, ..root.clone() });
            }
            tree.quarantined.insert(node(2));
        }
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.labels();
        repo.create(&finance).await.unwrap();
        repo.create(&legal).await.unwrap();
        assert!(repo.attach(t, node(1), legal.id, &by, at).await.unwrap());
        assert!(repo.attach(t, node(1), finance.id, &by, at).await.unwrap());
        assert!(!repo.attach(t, node(1), finance.id, &by, at).await.unwrap());
        repo.attach(t, node(2), finance.id, &by, at).await.unwrap();
        repo.copy_node(t, node(1), node(3), &by, at).await.unwrap();

        let of = repo
            .labels_of(t, &[node(1), node(3), node(4)])
            .await
            .unwrap();
        assert_eq!(of[&node(1)], [finance.clone(), legal.clone()]);
        assert_eq!(of[&node(3)], [finance.clone(), legal.clone()]);
        assert!(!of.contains_key(&node(4)));

        assert!(repo.detach(t, node(1), legal.id).await.unwrap());
        assert!(!repo.detach(t, node(1), legal.id).await.unwrap());
        let detached = repo.delete(t, finance.id).await.unwrap().unwrap();
        let nodes: Vec<NodeId> = detached.iter().map(|d| d.node).collect();
        assert_eq!(
            nodes,
            [node(1), node(2), node(3)],
            "the quarantined one too"
        );
        assert!(detached.iter().all(|d| d.drive == drive.id));
        assert_eq!(repo.delete(t, finance.id).await.unwrap(), None);
        let of = repo.labels_of(t, &[node(1), node(2)]).await.unwrap();
        assert_eq!(of, BTreeMap::new());
    }
}
