//! `ObjectKeyIndex`: S3 key-order listing (decision C7 of D-4a.6) over `nodes`.
//!
//! Within one folder, key order is the order of each live child's *entry* (its name, plus `/`
//! for a folder) in bytes; the `nodes_key_order` index (migration 0725) serves those pages.
//!
//! - With a delimiter, one page of the folder named by the prefix's directory part is the answer.
//! - Without one, the subtree is walked depth-first, each folder's children in entry order,
//!   which is exactly the byte order of full keys. The walk resumes from `after` by descending
//!   along its path, so a page reads only what it returns plus one query per folder it enters
//!   or leaves; it never reads the whole subtree.
//!
//! The fake (`fakes/object_key_index.rs`) is the reference: this returns exactly what it does.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{KeyEntry, KeyQuery, ObjectKeyIndex, TreeRepo};
use rustdrive_domain::{Node, NodeId, NodeKind, NodeName, TenantId};
use sqlx::FromRow;

use crate::error::db_err;
use crate::nodes::{NodeRow, into_nodes};
use crate::tx::PgTx;

/// One folder's live files and folders by entry, from `$3` (an entry prefix) and after `$4`.
const LEVEL: &str = r#"
    SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth, mime_type,
           size, current_version_id, description, confidential, revision, trashed_at,
           trashed_by, trash_root_id, created_by, created_at, updated_at,
           (name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END) AS entry
    FROM nodes
    WHERE tenant_id = $1 AND parent_id = $2
      AND trashed_at IS NULL AND NOT quarantined AND kind IN ('file', 'folder')
      AND (name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END) COLLATE "C" >= $3
      AND starts_with(name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END, $3)
      AND ($4::text IS NULL
           OR (name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END) COLLATE "C" > $4)
    ORDER BY (name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END) COLLATE "C"
    LIMIT $5"#;

#[derive(FromRow)]
struct EntryRow {
    #[sqlx(flatten)]
    node: NodeRow,
    entry: String,
}

/// A page of one folder: `(entry, node)` in entry order.
struct LevelQuery<'a> {
    tenant: TenantId,
    folder: NodeId,
    /// Entries start with this (the part of the prefix after the folder's own key).
    starts_with: &'a str,
    /// Entries after this one.
    after: Option<&'a str>,
    limit: usize,
}

impl PgTx {
    async fn level(&mut self, q: LevelQuery<'_>) -> Result<Vec<(String, Node)>, AppError> {
        let limit = i64::try_from(q.limit).unwrap_or(i64::MAX);
        let rows: Vec<EntryRow> = sqlx::query_as(LEVEL)
            .bind(q.tenant.as_uuid())
            .bind(q.folder.as_uuid())
            .bind(q.starts_with)
            .bind(q.after)
            .bind(limit)
            .fetch_all(self.conn())
            .await
            .map_err(db_err)?;
        let (entries, nodes): (Vec<String>, Vec<NodeRow>) =
            rows.into_iter().map(|r| (r.entry, r.node)).unzip();
        Ok(entries.into_iter().zip(into_nodes(nodes)?).collect())
    }

    /// The live folder at `dir` (`a/b/`, or empty for the root itself) below `root`, if any.
    async fn folder_at(
        &mut self,
        tenant: TenantId,
        root: NodeId,
        dir: &str,
    ) -> Result<Option<NodeId>, AppError> {
        let mut current = root;
        for segment in dir.split_terminator('/') {
            match self.live_child_folder(tenant, current, segment).await? {
                Some(id) => current = id,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    async fn live_child_folder(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        segment: &str,
    ) -> Result<Option<NodeId>, AppError> {
        let Ok(name) = NodeName::parse(segment) else {
            return Ok(None);
        };
        let child = self.find_child(tenant, parent, &name).await?;
        Ok(child.filter(|n| n.kind == NodeKind::Folder).map(|n| n.id))
    }
}

/// `after` relative to `dir`: `Ok(None)` when every key below `dir` is after it, `Err(())` when
/// none is.
fn relative_after<'a>(dir: &str, after: Option<&'a str>) -> Result<Option<&'a str>, ()> {
    let Some(after) = after else {
        return Ok(None);
    };
    match after.strip_prefix(dir) {
        Some(rest) => Ok(Some(rest)),
        None if after < dir => Ok(None),
        None => Err(()),
    }
}

/// One folder being walked: its key (`a/b/`) and the last entry already taken from it.
struct Frame {
    folder: NodeId,
    dir: String,
    after: Option<String>,
}

/// The depth-first walk of a flat listing.
struct Walk {
    tenant: TenantId,
    /// The entry prefix of the first level only (deeper levels all match the prefix).
    first_level_prefix: String,
    stack: Vec<Frame>,
    out: Vec<KeyEntry>,
    limit: usize,
}

impl Walk {
    /// Pushes the frames that resume the walk of `folder` (at `dir`) after `after`, relative to
    /// `dir`: the folder itself, then the subfolder `after` lies in, recursively. On the first
    /// level that subfolder is entered only if it matches the prefix: otherwise its keys are
    /// not listed at all.
    async fn seed(
        &mut self,
        tx: &mut PgTx,
        mut folder: NodeId,
        mut dir: String,
        mut after: Option<&str>,
    ) -> Result<(), AppError> {
        loop {
            let Some((segment, rest)) = after.and_then(|a| a.split_once('/')) else {
                self.stack.push(Frame {
                    folder,
                    dir,
                    after: after.map(str::to_owned),
                });
                return Ok(());
            };
            let entry = format!("{segment}/");
            let matches = !self.stack.is_empty() || entry.starts_with(&self.first_level_prefix);
            let child = if matches {
                tx.live_child_folder(self.tenant, folder, segment).await?
            } else {
                None
            };
            let child_dir = format!("{dir}{entry}");
            self.stack.push(Frame {
                folder,
                dir,
                after: Some(entry),
            });
            let Some(child) = child else {
                return Ok(());
            };
            (folder, dir, after) = (child, child_dir, Some(rest));
        }
    }

    async fn run(mut self, tx: &mut PgTx) -> Result<Vec<KeyEntry>, AppError> {
        while self.out.len() < self.limit {
            let Some(frame) = self.stack.last() else {
                break;
            };
            let prefix = if self.stack.len() == 1 {
                self.first_level_prefix.as_str()
            } else {
                ""
            };
            let page = tx
                .level(LevelQuery {
                    tenant: self.tenant,
                    folder: frame.folder,
                    starts_with: prefix,
                    after: frame.after.as_deref(),
                    limit: self.limit - self.out.len(),
                })
                .await?;
            if page.is_empty() {
                self.stack.pop();
                continue;
            }
            self.take(page);
        }
        Ok(self.out)
    }

    /// Takes the page's files until its first folder, which is entered next.
    fn take(&mut self, page: Vec<(String, Node)>) {
        let Some(frame) = self.stack.last_mut() else {
            return;
        };
        let dir = frame.dir.clone();
        for (entry, node) in page {
            frame.after = Some(entry.clone());
            let key = format!("{dir}{entry}");
            if node.kind == NodeKind::Folder {
                self.stack.push(Frame {
                    folder: node.id,
                    dir: key,
                    after: None,
                });
                return;
            }
            self.out.push(KeyEntry::Object { key, node });
        }
    }
}

#[async_trait]
impl ObjectKeyIndex for PgTx {
    async fn list(
        &mut self,
        tenant: TenantId,
        query: &KeyQuery,
    ) -> Result<Vec<KeyEntry>, AppError> {
        let limit = usize::from(query.limit);
        let split = query.prefix.rfind('/').map_or(0, |i| i + 1);
        let (dir, first_level_prefix) = query.prefix.split_at(split);
        let Ok(after) = relative_after(dir, query.after.as_deref()) else {
            return Ok(Vec::new());
        };
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(folder) = self.folder_at(tenant, query.root, dir).await? else {
            return Ok(Vec::new());
        };
        if query.delimiter {
            let page = self
                .level(LevelQuery {
                    tenant,
                    folder,
                    starts_with: first_level_prefix,
                    after,
                    limit,
                })
                .await?;
            return Ok(page
                .into_iter()
                .map(|(entry, node)| level_entry(dir, &entry, node))
                .collect());
        }
        let mut walk = Walk {
            tenant,
            first_level_prefix: first_level_prefix.to_owned(),
            stack: Vec::new(),
            out: Vec::new(),
            limit,
        };
        walk.seed(self, folder, dir.to_owned(), after).await?;
        walk.run(self).await
    }
}

/// A delimiter listing's entry: a file is an object, a folder a common prefix.
fn level_entry(dir: &str, entry: &str, node: Node) -> KeyEntry {
    let key = format!("{dir}{entry}");
    if node.kind == NodeKind::Folder {
        KeyEntry::CommonPrefix(key)
    } else {
        KeyEntry::Object { key, node }
    }
}

#[cfg(test)]
mod tests {
    use super::relative_after;

    #[test]
    fn after_is_made_relative_to_the_listed_folder() {
        assert_eq!(relative_after("a/", None), Ok(None));
        assert_eq!(relative_after("a/", Some("a/b")), Ok(Some("b")));
        assert_eq!(relative_after("a/", Some("a/")), Ok(Some("")));
        assert_eq!(relative_after("a/", Some("a-z")), Ok(None), "before a/");
        assert_eq!(relative_after("a/", Some("b")), Err(()), "after all of a/");
        assert_eq!(relative_after("", Some("x")), Ok(Some("x")));
    }
}
