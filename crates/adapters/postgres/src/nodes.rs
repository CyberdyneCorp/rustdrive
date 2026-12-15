//! `TreeRepo`: the folder tree in `nodes`.
//!
//! Each node's `path` is an ltree of node IDs from the drive root (hex, no dashes), so subtree
//! reads, moves and trash are one statement over `path <@ root.path` (indexed). `depth` is
//! kept next to it. Live sibling names are unique through the partial index
//! `nodes_live_sibling_name`; a violation surfaces as `name_conflict`.
//!
//! Listings page by keyset: the cursor is the last row's sort key and ID. Names compare byte
//! for byte (`COLLATE "C"`), like `NodeName`.
//!
//! Quarantined nodes (`nodes.quarantined`, decision B9) are filtered out of `get`, `get_many`,
//! `get_for_update`, `find_child`, `list_children`, `shared_children` and `list_subtree`; only
//! `get_quarantined_for_update`, `quarantined_before` and `quarantined_among` read them.
//!
//! A large delete runs in parts (phase 9, L16): `next_delete_part` locks the next part (leaves,
//! or the whole rest deepest first once it fits) and `delete_nodes` deletes exactly it. A
//! trashed node deleted in parts is `nodes.purging` (1290) until its last part.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_application::ports::TreeRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::tree_repo::{
    ChildOrderKey, ChildQuery, DeletedNode, DeletedVersion,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{
    BlobId, DriveId, Node, NodeId, NodeKind, NodeName, SubjectId, TenantId, Timestamp, Trash,
    VersionId,
};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// Every column of `nodes` except `path`, in [`NodeRow`] order.
pub(crate) const COLUMNS: &str = "tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, \
     depth, mime_type, size, current_version_id, description, confidential, revision, \
     trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at";

#[derive(sqlx::FromRow)]
pub(crate) struct NodeRow {
    tenant_id: Uuid,
    id: Uuid,
    drive_id: Uuid,
    parent_id: Option<Uuid>,
    kind: String,
    shortcut_target_id: Option<Uuid>,
    name: String,
    depth: i16,
    mime_type: Option<String>,
    size: i64,
    current_version_id: Option<Uuid>,
    description: Option<String>,
    confidential: bool,
    revision: i64,
    trashed_at: Option<Timestamp>,
    trashed_by: Option<String>,
    trash_root_id: Option<Uuid>,
    created_by: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl NodeRow {
    fn into_node(self) -> Result<Node, AppError> {
        let kind = match (self.kind.as_str(), self.shortcut_target_id) {
            ("folder", None) => NodeKind::Folder,
            ("file", None) => NodeKind::File,
            ("shortcut", Some(target)) => NodeKind::Shortcut {
                target: NodeId::from_uuid(target),
            },
            (other, _) => return Err(AppError::internal(format!("bad node kind `{other}`"))),
        };
        let trash = match (self.trashed_at, self.trashed_by, self.trash_root_id) {
            (Some(at), Some(by), Some(root)) => Some(Trash {
                at,
                by: SubjectId::new(by),
                root: NodeId::from_uuid(root),
            }),
            _ => None,
        };
        Ok(Node {
            id: NodeId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            drive: DriveId::from_uuid(self.drive_id),
            parent: self.parent_id.map(NodeId::from_uuid),
            kind,
            name: NodeName::parse(self.name)
                .map_err(|e| AppError::internal(format!("stored name is invalid: {e}")))?,
            depth: u16::try_from(self.depth).map_err(AppError::internal)?,
            mime_type: self.mime_type,
            size: u64::try_from(self.size).map_err(AppError::internal)?,
            current_version: self.current_version_id.map(VersionId::from_uuid),
            description: self.description,
            confidential: self.confidential,
            revision: u64::try_from(self.revision).map_err(AppError::internal)?,
            trash,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

pub(crate) fn into_nodes(rows: Vec<NodeRow>) -> Result<Vec<Node>, AppError> {
    rows.into_iter().map(NodeRow::into_node).collect()
}

/// Keeps `limit` of the `limit + 1` rows read and the cursor of the last kept one.
fn page_of(
    mut nodes: Vec<Node>,
    page: &PageRequest,
    cursor: impl Fn(&Node) -> String,
) -> Page<Node> {
    let more = nodes.len() > page.limit_usize();
    nodes.truncate(page.limit_usize());
    let next = more.then(|| nodes.last().map(|n| PageCursor(cursor(n))));
    Page {
        items: nodes,
        next: next.flatten(),
    }
}

/// A unique violation on the live-sibling index is a `name_conflict`; another unique
/// violation (an existing ID) a `conflict`.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(write_err)`"
)]
fn write_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(db) = &err
        && db.is_unique_violation()
    {
        return if db.constraint() == Some("nodes_live_sibling_name") {
            AppError::new(ErrorCode::NameConflict, "a sibling already has this name")
        } else {
            AppError::conflict("the node already exists")
        };
    }
    db_err(err)
}

/// A `micros|id` keyset cursor (timestamps are stored with microsecond precision).
pub(crate) fn time_cursor(at: Timestamp, id: Uuid) -> String {
    format!("{}|{id}", at.unix_timestamp_nanos() / 1000)
}

pub(crate) fn parse_time_cursor(cursor: &PageCursor) -> Result<(Timestamp, Uuid), AppError> {
    let (micros, id) = cursor.0.split_once('|').ok_or_else(bad_cursor)?;
    Ok((
        micros_to_time(micros)?,
        Uuid::parse_str(id).map_err(|_| bad_cursor())?,
    ))
}

fn micros_to_time(micros: &str) -> Result<Timestamp, AppError> {
    let micros: i128 = micros.parse().map_err(|_| bad_cursor())?;
    Timestamp::from_unix_timestamp_nanos(micros * 1000).map_err(|_| bad_cursor())
}

fn bad_cursor() -> AppError {
    AppError::invalid("the page cursor is malformed")
}

fn label(id: NodeId) -> String {
    id.as_uuid().simple().to_string()
}

fn int(value: u64) -> Result<i64, AppError> {
    i64::try_from(value).map_err(AppError::internal)
}

fn small(value: u16) -> Result<i16, AppError> {
    i16::try_from(value).map_err(AppError::internal)
}

fn kind_columns(kind: NodeKind) -> (&'static str, Option<Uuid>) {
    match kind {
        NodeKind::Shortcut { target } => ("shortcut", Some(target.as_uuid())),
        other => (other.as_str(), None),
    }
}

/// Re-roots the subtree of `id` under `parent`: new paths and depths for every node in it.
async fn reparent(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
    parent: NodeId,
) -> Result<(), AppError> {
    sqlx::query!(
        r#"UPDATE nodes d
           SET path = np.path || subpath(d.path, nlevel(o.path) - 1),
               depth = d.depth - o.depth + np.depth + 1
           FROM nodes o, nodes np
           WHERE o.tenant_id = $1 AND o.id = $2
             AND np.tenant_id = $1 AND np.id = $3
             AND d.tenant_id = $1 AND d.path <@ o.path"#,
        tenant.as_uuid(),
        id.as_uuid(),
        parent.as_uuid(),
    )
    .execute(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// The keyset of a folder listing.
struct ChildKeyset {
    query: ChildQuery,
}

impl ChildKeyset {
    /// 0 for folders when folders come first, else 0 for everything.
    fn group_sql(&self) -> &'static str {
        if self.query.order.folders_first {
            "(CASE WHEN kind = 'folder' THEN 0 ELSE 1 END)"
        } else {
            // A bare `0` in ORDER BY would name a column position.
            "0::int4"
        }
    }

    fn key_sql(&self) -> &'static str {
        match self.query.order.key {
            ChildOrderKey::Name => "name COLLATE \"C\"",
            ChildOrderKey::Modified => "updated_at",
            ChildOrderKey::Size => "size",
        }
    }

    fn direction(&self) -> &'static str {
        if self.query.order.descending {
            "DESC"
        } else {
            "ASC"
        }
    }

    fn group_of(&self, node: &Node) -> i32 {
        i32::from(self.query.order.folders_first && !node.is_folder())
    }

    /// `group|key|id`; the name may contain `|`, so the ends are split off first.
    fn cursor(&self, node: &Node) -> String {
        let key = match self.query.order.key {
            ChildOrderKey::Name => node.name.as_str().to_owned(),
            ChildOrderKey::Modified => (node.updated_at.unix_timestamp_nanos() / 1000).to_string(),
            ChildOrderKey::Size => node.size.to_string(),
        };
        format!("{}|{key}|{}", self.group_of(node), node.id.as_uuid())
    }

    /// Appends `AND <after the cursor>` to `qb`.
    fn push_after(
        &self,
        qb: &mut QueryBuilder<Postgres>,
        cursor: &PageCursor,
    ) -> Result<(), AppError> {
        let (group, rest) = cursor.0.split_once('|').ok_or_else(bad_cursor)?;
        let (key, id) = rest.rsplit_once('|').ok_or_else(bad_cursor)?;
        let group: i32 = group.parse().map_err(|_| bad_cursor())?;
        let id = Uuid::parse_str(id).map_err(|_| bad_cursor())?;
        let op = if self.query.order.descending {
            "<"
        } else {
            ">"
        };
        qb.push(format!(" AND ({} > ", self.group_sql()));
        qb.push_bind(group);
        qb.push(format!(" OR ({} = ", self.group_sql()));
        qb.push_bind(group);
        qb.push(format!(" AND ({}, id) {op} (", self.key_sql()));
        match self.query.order.key {
            ChildOrderKey::Name => qb.push_bind(key.to_owned()).push(" COLLATE \"C\""),
            ChildOrderKey::Modified => qb.push_bind(micros_to_time(key)?),
            ChildOrderKey::Size => qb.push_bind(key.parse::<i64>().map_err(|_| bad_cursor())?),
        };
        qb.push(", ").push_bind(id).push(")))");
        Ok(())
    }
}

/// Pushes `WITH shared AS (...)`: the nodes carrying a `share_index` row of `user`, of any
/// group or of the organization. Materialized, so a join with it is driven by the grants
/// (`share_index_listing`) and costs the same whatever the size of the folders they are in.
fn push_shared(qb: &mut QueryBuilder<Postgres>, tenant: TenantId, user: &SubjectId) {
    qb.push(
        "WITH shared AS MATERIALIZED (SELECT DISTINCT node_id FROM share_index WHERE tenant_id = ",
    );
    qb.push_bind(tenant.as_uuid());
    qb.push(" AND (subject_kind IN ('group', 'org') OR (subject_kind = 'user' AND subject_id = ");
    qb.push_bind(user.as_str().to_owned());
    qb.push("))) ");
}

/// A folder listing: every child, or only those `shared_with` may read ([`push_shared`]).
struct Listing<'a> {
    tenant: TenantId,
    parent: NodeId,
    query: ChildQuery,
    shared_with: Option<&'a SubjectId>,
}

impl Listing<'_> {
    async fn read(
        &self,
        conn: &mut PgConnection,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let keyset = ChildKeyset { query: self.query };
        let mut qb = QueryBuilder::<Postgres>::new("");
        if let Some(user) = self.shared_with {
            push_shared(&mut qb, self.tenant, user);
        }
        qb.push(format!("SELECT {COLUMNS} FROM nodes WHERE tenant_id = "));
        qb.push_bind(self.tenant.as_uuid());
        if self.shared_with.is_some() {
            qb.push(" AND id IN (SELECT node_id FROM shared)");
        }
        qb.push(" AND parent_id = ")
            .push_bind(self.parent.as_uuid());
        qb.push(" AND NOT quarantined");
        qb.push(if self.query.trashed {
            " AND trashed_at IS NOT NULL"
        } else {
            " AND trashed_at IS NULL"
        });
        if let Some(cursor) = &page.after {
            keyset.push_after(&mut qb, cursor)?;
        }
        let direction = keyset.direction();
        qb.push(format!(
            " ORDER BY {} ASC, {} {direction}, id {direction} LIMIT ",
            keyset.group_sql(),
            keyset.key_sql()
        ));
        qb.push_bind(i64::from(page.limit) + 1);
        let rows: Vec<NodeRow> = qb.build_query_as().fetch_all(conn).await.map_err(db_err)?;
        Ok(page_of(into_nodes(rows)?, page, |n| keyset.cursor(n)))
    }
}

#[async_trait]
impl TreeRepo for PgTx {
    async fn get(&mut self, tenant: TenantId, id: NodeId) -> Result<Option<Node>, AppError> {
        let row = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes WHERE tenant_id = $1 AND id = $2 AND NOT quarantined"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(NodeRow::into_node).transpose()
    }

    async fn get_many(&mut self, tenant: TenantId, ids: &[NodeId]) -> Result<Vec<Node>, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(NodeId::as_uuid).collect();
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes WHERE tenant_id = $1 AND id = ANY($2) AND NOT quarantined"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(NodeRow::into_node).collect()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError> {
        let row = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes WHERE tenant_id = $1 AND id = $2 AND NOT quarantined
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(NodeRow::into_node).transpose()
    }

    async fn find_child(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<Option<Node>, AppError> {
        let row = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes
               WHERE tenant_id = $1 AND parent_id = $2 AND name = $3 AND trashed_at IS NULL
                 AND NOT quarantined"#,
            tenant.as_uuid(),
            parent.as_uuid(),
            name.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(NodeRow::into_node).transpose()
    }

    async fn list_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let listing = Listing {
            tenant,
            parent,
            query: *query,
            shared_with: None,
        };
        listing.read(self.conn(), page).await
    }

    fn child_cursor(&self, query: &ChildQuery, node: &Node) -> PageCursor {
        PageCursor(ChildKeyset { query: *query }.cursor(node))
    }

    async fn shared_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        user: &SubjectId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let listing = Listing {
            tenant,
            parent,
            query: *query,
            shared_with: Some(user),
        };
        listing.read(self.conn(), page).await
    }

    async fn shared_drives(
        &mut self,
        tenant: TenantId,
        user: &SubjectId,
    ) -> Result<Vec<DriveId>, AppError> {
        let mut qb = QueryBuilder::<Postgres>::new("");
        push_shared(&mut qb, tenant, user);
        qb.push("SELECT DISTINCT n.drive_id FROM shared s JOIN nodes n ON n.tenant_id = ");
        qb.push_bind(tenant.as_uuid()).push(" AND n.id = s.node_id");
        let drives: Vec<Uuid> = qb
            .build_query_scalar()
            .fetch_all(self.conn())
            .await
            .map_err(db_err)?;
        Ok(drives.into_iter().map(DriveId::from_uuid).collect())
    }

    async fn quarantined_among(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(NodeId::as_uuid).collect();
        let found: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM nodes WHERE tenant_id = $1 AND id = ANY($2) AND quarantined",
        )
        .bind(tenant.as_uuid())
        .bind(&ids)
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(found.into_iter().map(NodeId::from_uuid).collect())
    }

    async fn ancestors(&mut self, tenant: TenantId, id: NodeId) -> Result<Vec<NodeId>, AppError> {
        let path = sqlx::query_scalar!(
            r#"SELECT path::text AS "path!" FROM nodes WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        let Some(path) = path else {
            return Ok(Vec::new());
        };
        let mut labels: Vec<&str> = path.split('.').collect();
        labels.pop();
        labels
            .into_iter()
            .map(|l| {
                Uuid::parse_str(l)
                    .map(NodeId::from_uuid)
                    .map_err(|e| AppError::internal(format!("bad path label: {e}")))
            })
            .collect()
    }

    async fn subtree_height(&mut self, tenant: TenantId, id: NodeId) -> Result<u16, AppError> {
        let height = sqlx::query_scalar!(
            r#"SELECT (MAX(d.depth) - n.depth)::int4 AS "height!"
               FROM nodes n
               JOIN nodes d ON d.tenant_id = n.tenant_id AND d.path <@ n.path
               WHERE n.tenant_id = $1 AND n.id = $2
               GROUP BY n.depth"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?
        .ok_or_else(AppError::not_found)?;
        u16::try_from(height).map_err(AppError::internal)
    }

    async fn list_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let (depth, after) = match &page.after {
            Some(cursor) => {
                let (depth, id) = cursor.0.split_once('|').ok_or_else(bad_cursor)?;
                let depth: i16 = depth.parse().map_err(|_| bad_cursor())?;
                (
                    Some(depth),
                    Some(Uuid::parse_str(id).map_err(|_| bad_cursor())?),
                )
            }
            None => (None, None),
        };
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT d.tenant_id, d.id, d.drive_id, d.parent_id, d.kind, d.shortcut_target_id,
                      d.name, d.depth, d.mime_type, d.size, d.current_version_id, d.description,
                      d.confidential, d.revision, d.trashed_at, d.trashed_by, d.trash_root_id,
                      d.created_by, d.created_at, d.updated_at
               FROM nodes r
               JOIN nodes d ON d.tenant_id = r.tenant_id AND d.path <@ r.path AND d.id <> r.id
               WHERE r.tenant_id = $1 AND r.id = $2 AND NOT d.quarantined
                 AND ($3::smallint IS NULL OR (d.depth, d.id) > ($3, $4))
               ORDER BY d.depth, d.id
               LIMIT $5"#,
            tenant.as_uuid(),
            id.as_uuid(),
            depth,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(page_of(into_nodes(rows)?, page, |n| {
            format!("{}|{}", n.depth, n.id.as_uuid())
        }))
    }

    async fn insert(&mut self, node: &Node) -> Result<(), AppError> {
        let parent = node
            .parent
            .ok_or_else(|| AppError::internal("drive roots are inserted with their drive"))?;
        let (kind, target) = kind_columns(node.kind);
        let done = sqlx::query!(
            r#"INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, shortcut_target_id,
                                  name, path, depth, mime_type, size, current_version_id,
                                  description, confidential, revision, created_by, created_at,
                                  updated_at)
               SELECT $1, $2, p.drive_id, p.id, $4, $5, $6, p.path || text2ltree($7), $8, $9,
                      $10, $11, $12, $13, $14, $15, $16, $17
               FROM nodes p
               WHERE p.tenant_id = $1 AND p.id = $3 AND p.drive_id = $18"#,
            node.tenant.as_uuid(),
            node.id.as_uuid(),
            parent.as_uuid(),
            kind,
            target,
            node.name.as_str(),
            label(node.id),
            small(node.depth)?,
            node.mime_type.as_deref(),
            int(node.size)?,
            node.current_version.map(|v| v.as_uuid()),
            node.description.as_deref(),
            node.confidential,
            int(node.revision)?,
            node.created_by.as_str(),
            node.created_at,
            node.updated_at,
            node.drive.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn update(&mut self, node: &Node) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE nodes
               SET name = $3, description = $4, confidential = $5, mime_type = $6, size = $7,
                   current_version_id = $8, revision = $9, updated_at = $10
               WHERE tenant_id = $1 AND id = $2"#,
            node.tenant.as_uuid(),
            node.id.as_uuid(),
            node.name.as_str(),
            node.description.as_deref(),
            node.confidential,
            node.mime_type.as_deref(),
            int(node.size)?,
            node.current_version.map(|v| v.as_uuid()),
            int(node.revision)?,
            node.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn move_subtree(&mut self, node: &Node, parent: NodeId) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE nodes SET parent_id = $3, name = $4, revision = $5, updated_at = $6
               WHERE tenant_id = $1 AND id = $2"#,
            node.tenant.as_uuid(),
            node.id.as_uuid(),
            parent.as_uuid(),
            node.name.as_str(),
            int(node.revision)?,
            node.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        reparent(self.conn(), node.tenant, node.id, parent).await
    }

    async fn trash_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        trash: &Trash,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"UPDATE nodes d
               SET trashed_at = $3, trashed_by = $4, trash_root_id = $5
               FROM nodes r
               WHERE r.tenant_id = $1 AND r.id = $2
                 AND d.tenant_id = $1 AND d.path <@ r.path AND d.trashed_at IS NULL"#,
            tenant.as_uuid(),
            id.as_uuid(),
            trash.at,
            trash.by.as_str(),
            trash.root.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn restore_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<(), AppError> {
        // Descendants first: their parents were trashed with them, so no live sibling can
        // clash. The root moves and is renamed in the same statement that revives it.
        sqlx::query!(
            r#"UPDATE nodes SET trashed_at = NULL, trashed_by = NULL, trash_root_id = NULL
               WHERE tenant_id = $1 AND trash_root_id = $2 AND id <> $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        let done = sqlx::query!(
            r#"UPDATE nodes
               SET parent_id = $3, name = $4,
                   trashed_at = NULL, trashed_by = NULL, trash_root_id = NULL
               WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
            parent.as_uuid(),
            name.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        reparent(self.conn(), tenant, id, parent).await
    }

    async fn list_trash(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes
               WHERE tenant_id = $1 AND drive_id = $2 AND trash_root_id = id
                 AND ($3::timestamptz IS NULL OR (trashed_at, id) < ($3, $4))
               ORDER BY trashed_at DESC, id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            drive.as_uuid(),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(page_of(into_nodes(rows)?, page, |n| {
            let at = n.trash.as_ref().map_or(n.updated_at, |t| t.at);
            time_cursor(at, n.id.as_uuid())
        }))
    }

    async fn delete_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<DeletedNode>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT d.id, d.depth, v.blob_id AS "blob_id?", v.size AS "size?",
                      v.created_by AS "created_by?"
               FROM nodes r
               JOIN nodes d ON d.tenant_id = r.tenant_id AND d.path <@ r.path
               LEFT JOIN versions v ON v.tenant_id = d.tenant_id AND v.node_id = d.id
               WHERE r.tenant_id = $1 AND r.id = $2
               ORDER BY d.depth, d.id"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        if rows.is_empty() {
            return Err(AppError::not_found());
        }
        let mut order = Vec::new();
        let mut versions: BTreeMap<Uuid, Vec<DeletedVersion>> = BTreeMap::new();
        for row in rows {
            let entry = versions.entry(row.id).or_insert_with(|| {
                order.push(row.id);
                Vec::new()
            });
            entry.extend(deleted_version(row.blob_id, row.size, row.created_by));
        }
        // One statement, so the parent foreign key is checked once every node is gone.
        // Versions and stars go with their nodes (ON DELETE CASCADE).
        sqlx::query!(
            "DELETE FROM nodes WHERE tenant_id = $1 AND id = ANY($2)",
            tenant.as_uuid(),
            &order,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(order
            .into_iter()
            .map(|node| DeletedNode {
                node: NodeId::from_uuid(node),
                versions: versions.remove(&node).unwrap_or_default(),
            })
            .collect())
    }

    /// No sort of the subtree: the first `limit + 1` nodes of the subtree, which are all of it
    /// when there are at most `limit`; otherwise the first `limit` leaves the scan meets, each
    /// checked with one probe of `nodes_children` (`OFFSET 0` keeps the planner from turning
    /// the `NOT EXISTS` into a hash anti-join over the whole table). Both still walk the
    /// subtree's `nodes_path` entries in a bitmap, about 12 ms per 200,000 nodes on a laptop;
    /// the heap scan stops at the limit. The rows the first read locks are in the subtree
    /// being deleted.
    async fn next_delete_part(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        limit: u16,
    ) -> Result<Vec<Node>, AppError> {
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT d.tenant_id, d.id, d.drive_id, d.parent_id, d.kind, d.shortcut_target_id,
                      d.name, d.depth, d.mime_type, d.size, d.current_version_id, d.description,
                      d.confidential, d.revision, d.trashed_at, d.trashed_by, d.trash_root_id,
                      d.created_by, d.created_at, d.updated_at
               FROM nodes r
               JOIN nodes d ON d.tenant_id = r.tenant_id AND d.path <@ r.path
               WHERE r.tenant_id = $1 AND r.id = $2
               LIMIT $3
               FOR UPDATE OF d"#,
            tenant.as_uuid(),
            id.as_uuid(),
            i64::from(limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        if rows.len() <= usize::from(limit) {
            let mut nodes = into_nodes(rows)?;
            nodes.sort_by(|a, b| b.depth.cmp(&a.depth).then(a.id.cmp(&b.id)));
            return Ok(nodes);
        }
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT d.tenant_id, d.id, d.drive_id, d.parent_id, d.kind, d.shortcut_target_id,
                      d.name, d.depth, d.mime_type, d.size, d.current_version_id, d.description,
                      d.confidential, d.revision, d.trashed_at, d.trashed_by, d.trash_root_id,
                      d.created_by, d.created_at, d.updated_at
               FROM nodes r
               JOIN nodes d ON d.tenant_id = r.tenant_id AND d.path <@ r.path
               WHERE r.tenant_id = $1 AND r.id = $2
                 AND NOT EXISTS (
                     SELECT 1 FROM nodes c WHERE c.tenant_id = d.tenant_id AND c.parent_id = d.id
                     OFFSET 0
                 )
               LIMIT $3
               FOR UPDATE OF d"#,
            tenant.as_uuid(),
            id.as_uuid(),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        into_nodes(rows)
    }

    async fn delete_nodes(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<DeletedNode>, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(NodeId::as_uuid).collect();
        // One statement: the parent key is checked once every listed node is gone, and the
        // versions are read in the statement's snapshot, before their cascade.
        let rows = sqlx::query!(
            r#"WITH gone AS (
                   DELETE FROM nodes WHERE tenant_id = $1 AND id = ANY($2) RETURNING id
               )
               SELECT g.id AS "id!", v.blob_id AS "blob_id?", v.size AS "size?",
                      v.created_by AS "created_by?"
               FROM gone g
               LEFT JOIN versions v ON v.tenant_id = $1 AND v.node_id = g.id"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut deleted: BTreeMap<Uuid, Vec<DeletedVersion>> = BTreeMap::new();
        for row in rows {
            let versions = deleted.entry(row.id).or_default();
            versions.extend(deleted_version(row.blob_id, row.size, row.created_by));
        }
        Ok(deleted
            .into_iter()
            .map(|(node, versions)| DeletedNode {
                node: NodeId::from_uuid(node),
                versions,
            })
            .collect())
    }

    async fn trash_roots_within(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<Node>, AppError> {
        let rows = sqlx::query_as!(
            NodeRow,
            r#"SELECT d.tenant_id, d.id, d.drive_id, d.parent_id, d.kind, d.shortcut_target_id,
                      d.name, d.depth, d.mime_type, d.size, d.current_version_id, d.description,
                      d.confidential, d.revision, d.trashed_at, d.trashed_by, d.trash_root_id,
                      d.created_by, d.created_at, d.updated_at
               FROM nodes r
               JOIN nodes d ON d.tenant_id = r.tenant_id AND d.path <@ r.path AND d.id <> r.id
               WHERE r.tenant_id = $1 AND r.id = $2 AND d.trash_root_id = d.id
               ORDER BY d.depth, d.id"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        into_nodes(rows)
    }

    async fn mark_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        let done = sqlx::query!(
            "UPDATE nodes SET purging = true
             WHERE tenant_id = $1 AND id = $2 AND trashed_at IS NOT NULL",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::internal(
                "only a trashed node is deleted in parts",
            ));
        }
        Ok(())
    }

    async fn is_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<bool, AppError> {
        let purging = sqlx::query_scalar!(
            "SELECT purging FROM nodes WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(purging.unwrap_or(false))
    }

    async fn purging_in_trash_item(
        &mut self,
        tenant: TenantId,
        root: NodeId,
    ) -> Result<bool, AppError> {
        // `nodes_purging` holds the few nodes being deleted in parts.
        let purging = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM nodes
                   WHERE tenant_id = $1 AND purging AND trash_root_id = $2
               ) AS "purging!""#,
            tenant.as_uuid(),
            root.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(purging)
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`). Two reads, each
    /// an index walk: the purging nodes (`nodes_purging`), then the oldest expired trash roots
    /// (`nodes_trash_expiry`) up to the rest of `limit`.
    async fn trash_roots_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let purging = sqlx::query!(
            r#"SELECT tenant_id, id FROM nodes
               WHERE purging
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               LIMIT $1"#,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut due: Vec<(TenantId, NodeId)> = purging
            .into_iter()
            .map(|r| (TenantId::from_uuid(r.tenant_id), NodeId::from_uuid(r.id)))
            .collect();
        let rest = usize::from(limit).saturating_sub(due.len());
        if rest == 0 {
            return Ok(due);
        }
        let expired = sqlx::query!(
            r#"SELECT tenant_id, id FROM nodes
               WHERE trash_root_id = id AND trashed_at < $1 AND NOT purging
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY trashed_at
               LIMIT $2"#,
            cutoff,
            i64::try_from(rest).unwrap_or(i64::MAX),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        due.extend(
            expired
                .into_iter()
                .map(|r| (TenantId::from_uuid(r.tenant_id), NodeId::from_uuid(r.id))),
        );
        Ok(due)
    }

    async fn quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        set_quarantined(self.conn(), tenant, id, true).await
    }

    async fn get_quarantined_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError> {
        let row = sqlx::query_as!(
            NodeRow,
            r#"SELECT tenant_id, id, drive_id, parent_id, kind, shortcut_target_id, name, depth,
                      mime_type, size, current_version_id, description, confidential, revision,
                      trashed_at, trashed_by, trash_root_id, created_by, created_at, updated_at
               FROM nodes WHERE tenant_id = $1 AND id = $2 AND quarantined
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(NodeRow::into_node).transpose()
    }

    async fn release_quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        set_quarantined(self.conn(), tenant, id, false).await
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn quarantined_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT tenant_id, id FROM nodes
               WHERE quarantined AND created_at < $1
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY created_at, id
               LIMIT $2"#,
            cutoff,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| (TenantId::from_uuid(r.tenant_id), NodeId::from_uuid(r.id)))
            .collect())
    }
}

async fn set_quarantined(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
    quarantined: bool,
) -> Result<(), AppError> {
    let done = sqlx::query!(
        "UPDATE nodes SET quarantined = $3 WHERE tenant_id = $1 AND id = $2",
        tenant.as_uuid(),
        id.as_uuid(),
        quarantined,
    )
    .execute(conn)
    .await
    .map_err(db_err)?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    Ok(())
}

/// A deleted version from a `LEFT JOIN versions` row: `None` for a node without versions.
fn deleted_version(
    blob: Option<Uuid>,
    size: Option<i64>,
    created_by: Option<String>,
) -> Option<DeletedVersion> {
    Some(DeletedVersion {
        blob: BlobId::from_uuid(blob?),
        size: u64::try_from(size?).unwrap_or(0),
        created_by: SubjectId::new(created_by?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ports::tree_repo::ChildOrder;

    fn node(name: &str, folder: bool, size: u64) -> Node {
        let at = time::macros::datetime!(2026-12-04 12:00 UTC);
        Node {
            id: NodeId::from_uuid(Uuid::from_u128(7)),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            drive: DriveId::from_uuid(Uuid::from_u128(2)),
            parent: Some(NodeId::from_uuid(Uuid::from_u128(3))),
            kind: if folder {
                NodeKind::Folder
            } else {
                NodeKind::File
            },
            name: NodeName::parse(name).unwrap(),
            depth: 1,
            mime_type: None,
            size,
            current_version: None,
            description: None,
            confidential: false,
            revision: 1,
            trash: None,
            created_by: SubjectId::new("a"),
            created_at: at,
            updated_at: at,
        }
    }

    fn keyset(key: ChildOrderKey, folders_first: bool) -> ChildKeyset {
        ChildKeyset {
            query: ChildQuery {
                order: ChildOrder {
                    key,
                    descending: false,
                    folders_first,
                },
                trashed: false,
            },
        }
    }

    #[test]
    fn cursors_carry_group_key_and_id_and_survive_pipes_in_names() {
        let id = Uuid::from_u128(7);
        let names = keyset(ChildOrderKey::Name, true);
        assert_eq!(names.cursor(&node("a|b", false, 0)), format!("1|a|b|{id}"));
        assert_eq!(names.cursor(&node("x", true, 0)), format!("0|x|{id}"));
        let sizes = keyset(ChildOrderKey::Size, false);
        assert_eq!(sizes.cursor(&node("x", false, 42)), format!("0|42|{id}"));

        let mut qb = QueryBuilder::<Postgres>::new("");
        let cursor = PageCursor(format!("1|a|b|{id}"));
        names.push_after(&mut qb, &cursor).unwrap();
        assert!(qb.sql().as_str().contains("COLLATE"));
    }

    #[test]
    fn time_cursors_round_trip_at_microsecond_precision() {
        let at = time::macros::datetime!(2026-12-04 12:00:00.123456 UTC);
        let id = Uuid::from_u128(9);
        let cursor = PageCursor(time_cursor(at, id));
        assert_eq!(parse_time_cursor(&cursor).unwrap(), (at, id));
        assert!(parse_time_cursor(&PageCursor("x|y".into())).is_err());
    }

    #[test]
    fn malformed_cursors_are_rejected() {
        let names = keyset(ChildOrderKey::Size, true);
        for bad in [
            "",
            "x",
            "0|1",
            "0|notanumber|00000000-0000-0000-0000-000000000001",
        ] {
            let mut qb = QueryBuilder::<Postgres>::new("");
            let err = names
                .push_after(&mut qb, &PageCursor(bad.into()))
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest, "{bad:?}");
        }
    }
}
