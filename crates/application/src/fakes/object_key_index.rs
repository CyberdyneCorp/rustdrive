//! The reference evaluator of key-order listing (decision C7 of D-4a.6): the Postgres adapter
//! returns exactly what this returns.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Node, NodeId, NodeKind, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::{KeyEntry, KeyQuery, ObjectKeyIndex};

impl FakeTx {
    /// Every live, visible node below `root` (excluded) by key: files by their path, folders by
    /// their path and a trailing `/`. Trashed nodes hide their subtree.
    fn keys_below(&mut self, tenant: TenantId, root: NodeId) -> BTreeMap<String, Node> {
        let tree = &self.state().tree;
        let mut keys = BTreeMap::new();
        let mut frontier = vec![(root, String::new())];
        while let Some((parent, base)) = frontier.pop() {
            let children = tree.nodes.values().filter(|n| {
                n.tenant == tenant
                    && n.parent == Some(parent)
                    && !n.is_trashed()
                    && !tree.quarantined.contains(&n.id)
            });
            for child in children {
                let path = format!("{base}{}", child.name.as_str());
                match child.kind {
                    NodeKind::Folder => {
                        let key = format!("{path}/");
                        frontier.push((child.id, key.clone()));
                        keys.insert(key, child.clone());
                    }
                    NodeKind::File => {
                        keys.insert(path, child.clone());
                    }
                    NodeKind::Shortcut { .. } => {}
                }
            }
        }
        keys
    }
}

/// What `key` lists as under `query`: the object itself, its common prefix, or nothing.
fn entry_for(query: &KeyQuery, key: &str, node: &Node) -> Option<KeyEntry> {
    let rest = key.strip_prefix(query.prefix.as_str())?;
    if query.delimiter
        && let Some(slash) = rest.find('/')
    {
        let prefix = &key[..=query.prefix.len() + slash];
        // The folder named exactly by `prefix` is the listed level, not an entry of it.
        return (prefix.len() > query.prefix.len()).then(|| KeyEntry::CommonPrefix(prefix.into()));
    }
    (node.kind == NodeKind::File).then(|| KeyEntry::Object {
        key: key.to_owned(),
        node: node.clone(),
    })
}

#[async_trait]
impl ObjectKeyIndex for FakeTx {
    async fn list(
        &mut self,
        tenant: TenantId,
        query: &KeyQuery,
    ) -> Result<Vec<KeyEntry>, AppError> {
        let mut out: Vec<KeyEntry> = Vec::new();
        for (key, node) in self.keys_below(tenant, query.root) {
            if out.len() >= usize::from(query.limit) {
                break;
            }
            let Some(entry) = entry_for(query, &key, &node) else {
                continue;
            };
            let after = query.after.as_deref().is_none_or(|a| entry.key() > a);
            let repeated = out.last().is_some_and(|last| last.key() == entry.key());
            if after && !repeated {
                out.push(entry);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{NewNode, NodeName, SubjectId};

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::ports::{Clock, IdGen};
    use crate::uow::UnitOfWork;

    struct Tree {
        world: FakeWorld,
        root: Node,
    }

    impl Tree {
        async fn new() -> Self {
            let world = FakeWorld::new();
            let (_, root) = world.personal_drive("alice").await;
            Self { world, root }
        }

        async fn add(&self, parent: &Node, name: &str, kind: NodeKind) -> Node {
            let new = NewNode {
                id: NodeId::from_uuid(self.world.ids.next()),
                kind,
                name: NodeName::parse(name).unwrap(),
                created_by: SubjectId::new("alice"),
                at: self.world.clock.now(),
            };
            let node = Node::child_of(parent, new, self.world.services.settings.max_depth).unwrap();
            let mut tx = self.world.uow.begin().await.unwrap();
            tx.tree().insert(&node).await.unwrap();
            tx.commit().await.unwrap();
            node
        }

        async fn list(&self, prefix: &str, delimiter: bool, after: Option<&str>) -> Vec<String> {
            let query = KeyQuery {
                root: self.root.id,
                prefix: prefix.into(),
                delimiter,
                after: after.map(Into::into),
                limit: 100,
            };
            let mut tx = self.world.uow.begin().await.unwrap();
            let entries = tx.object_keys().list(self.world.tenant(), &query).await;
            entries
                .unwrap()
                .iter()
                .map(|e| match e {
                    KeyEntry::Object { key, .. } => key.clone(),
                    KeyEntry::CommonPrefix(p) => format!("[{p}]"),
                })
                .collect()
        }
    }

    /// `a.txt`, `a/b`, `a/c/d`, `a-z`, `empty/`.
    async fn sample() -> Tree {
        let tree = Tree::new().await;
        let root = tree.root.clone();
        tree.add(&root, "a.txt", NodeKind::File).await;
        let a = tree.add(&root, "a", NodeKind::Folder).await;
        tree.add(&a, "b", NodeKind::File).await;
        let c = tree.add(&a, "c", NodeKind::Folder).await;
        tree.add(&c, "d", NodeKind::File).await;
        tree.add(&root, "a-z", NodeKind::File).await;
        tree.add(&root, "empty", NodeKind::Folder).await;
        tree
    }

    #[tokio::test]
    async fn flat_listings_are_in_byte_order_of_keys() {
        let tree = sample().await;
        // '-' (0x2D) < '.' (0x2E) < '/' (0x2F): folders sort as `name/`.
        assert_eq!(
            tree.list("", false, None).await,
            ["a-z", "a.txt", "a/b", "a/c/d"]
        );
        assert_eq!(tree.list("a/", false, None).await, ["a/b", "a/c/d"]);
        assert_eq!(tree.list("", false, Some("a.txt")).await, ["a/b", "a/c/d"]);
    }

    #[tokio::test]
    async fn delimiter_listings_group_folders_into_common_prefixes() {
        let tree = sample().await;
        assert_eq!(
            tree.list("", true, None).await,
            ["a-z", "a.txt", "[a/]", "[empty/]"]
        );
        assert_eq!(tree.list("a/", true, None).await, ["a/b", "[a/c/]"]);
        assert_eq!(tree.list("a", true, None).await, ["a-z", "a.txt", "[a/]"]);
        assert_eq!(tree.list("empty/", true, None).await, Vec::<String>::new());
        assert_eq!(tree.list("", true, Some("a/")).await, ["[empty/]"]);
    }

    #[tokio::test]
    async fn trashed_nodes_and_their_subtrees_are_not_listed() {
        let tree = sample().await;
        let mut tx = tree.world.uow.begin().await.unwrap();
        let tenant = tree.world.tenant();
        let a = tx
            .tree()
            .find_child(tenant, tree.root.id, &NodeName::parse("a").unwrap())
            .await
            .unwrap()
            .unwrap();
        let trash = rustdrive_domain::Trash {
            at: tree.world.clock.now(),
            by: SubjectId::new("alice"),
            root: a.id,
        };
        tx.tree().trash_subtree(tenant, a.id, &trash).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(tree.list("", false, None).await, ["a-z", "a.txt"]);
    }

    #[tokio::test]
    async fn pages_stop_at_the_limit() {
        let tree = sample().await;
        let query = KeyQuery {
            root: tree.root.id,
            prefix: String::new(),
            delimiter: false,
            after: None,
            limit: 2,
        };
        let mut tx = tree.world.uow.begin().await.unwrap();
        let page = tx.object_keys().list(tree.world.tenant(), &query).await;
        let keys: Vec<String> = page.unwrap().iter().map(|e| e.key().to_owned()).collect();
        assert_eq!(keys, ["a-z", "a.txt"]);
    }
}
