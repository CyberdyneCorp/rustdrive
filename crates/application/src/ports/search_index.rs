//! Search candidates: the nodes a [`FilterAst`] matches inside a [`SearchScope`] (design D-3.4,
//! decision C8). A service port, outside any transaction.
//!
//! The adapter (W2-QUERY, `adapters/postgres/src/search/`) compiles the AST to SQL with bound
//! parameters only; later adapters (pgvector, an external index) implement the same port. The
//! search use case (W3-SEARCH) drives it:
//!
//! 1. build the caller's [`SearchScope`] before reading any candidate;
//! 2. ask [`SearchIndex::candidates`] for a batch (`search.batch_size`, 200) after the cursor;
//! 3. confirm the batch with `AuthzPort::readable_nodes`, so a grant revoked since the scope
//!    was read still hides the node;
//! 4. stop when the page is full or after `search.max_batches` (5) batches, and encode the
//!    last examined candidate ([`SearchCursor`]) in the signed page token.
//!
//! What every adapter guarantees, whatever the filter says:
//!
//! - only nodes of `scope.tenant`, inside the scope: in one of `scope.drives`, or at or below
//!   one of `scope.roots`;
//! - never a drive's root folder (it stands for the drive, which search does not return);
//! - never a quarantined node (decision C15: this port reads nodes itself, not through
//!   `TreeRepo`);
//! - no trashed node unless the filter names `trashed` ([`FilterAst::includes_trashed`]);
//! - the order of [`SearchOrder`], ties broken by node ID in the same direction, strictly after
//!   the cursor, at most `limit` nodes.
//!
//! Term semantics (the fake in `crate::fakes` is the executable reference):
//!
//! - `~` is a case-insensitive substring match, folding Unicode case (`É` matches `é`);
//!   `=`/`!=` compare exactly (names byte for byte). The PostgreSQL adapter folds as its
//!   database collation does, so it needs a UTF-8 collation, not `C`/`POSIX`, to keep this.
//! - A comparison other than `exists` matches only nodes that have the value: a node without a
//!   MIME type matches neither `mime = "x"` nor `mime != "x"`, and a document without the key
//!   matches no comparison of it. `NOT` negates the whole term.
//! - Metadata values compare by JSON type: a number literal matches only JSON numbers
//!   (numerically), a string literal only strings (byte order for `<`, `>`, which orders ISO
//!   8601 dates of one form chronologically), a boolean only booleans (`=`, `!=`). A value of
//!   another type is no match, never an error.
//! - `owner` is the creator (`created_by`); `modified` is the node's last change; `starred` is
//!   the caller's star ([`SearchScope::caller`]); `label:<name>` compares names
//!   case-insensitively.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{DriveId, FilterAst, Node, NodeId, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::AppError;

/// Where a caller's search may look (decision C8): every node of the drives they read, and the
/// subtrees of the nodes shared with them, their groups or their organization outside those
/// drives. The `ReBAC` model has no exclusion, so every scoped node is readable unless a grant
/// changed since the scope was read; the search use case still confirms each batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchScope {
    pub tenant: TenantId,
    /// The caller, for `starred`.
    pub caller: SubjectId,
    /// Drives the caller reads (`AuthzPort::readable_drives`).
    pub drives: Vec<DriveId>,
    /// Share roots outside `drives` (at most `search.max_share_roots`); each covers itself and
    /// its descendants.
    pub roots: Vec<NodeId>,
}

impl SearchScope {
    /// Whether the scope covers nothing: the search answers an empty page without a query.
    pub fn is_empty(&self) -> bool {
        self.drives.is_empty() && self.roots.is_empty()
    }
}

/// What results are sorted by (`orderBy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchOrderKey {
    /// UTF-8 byte order (Postgres `COLLATE "C"`), like the fake.
    Name,
    /// `modifiedTime`: the node's last change.
    Modified,
    /// `createdTime`.
    Created,
    Size,
}

/// The order of search results; `modifiedTime` descending by default (decision C9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchOrder {
    pub key: SearchOrderKey,
    /// Reverses both the key and the node-ID tie-break.
    pub descending: bool,
}

impl Default for SearchOrder {
    fn default() -> Self {
        Self {
            key: SearchOrderKey::Modified,
            descending: true,
        }
    }
}

/// A node's sort value under one [`SearchOrderKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SortValue {
    Name(String),
    Time(Timestamp),
    Size(u64),
}

/// The last candidate a search examined: candidates continue strictly after `(value, id)` in
/// the search's order. It travels inside the signed page token, which also binds `q`, `orderBy`
/// and `descending`, so it is only ever decoded for the order that wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchCursor {
    pub value: SortValue,
    pub id: NodeId,
}

impl SearchCursor {
    /// The cursor just after `node` under `key`.
    pub fn of(node: &Node, key: SearchOrderKey) -> Self {
        let value = match key {
            SearchOrderKey::Name => SortValue::Name(node.name.as_str().to_owned()),
            SearchOrderKey::Modified => SortValue::Time(node.updated_at),
            SearchOrderKey::Created => SortValue::Time(node.created_at),
            SearchOrderKey::Size => SortValue::Size(node.size),
        };
        Self { value, id: node.id }
    }

    /// `<node id>:<n|t|s>:<value>`: a name verbatim, a time in Unix nanoseconds, a size in
    /// bytes.
    pub fn encode(&self) -> String {
        match &self.value {
            SortValue::Name(name) => format!("{}:n:{name}", self.id),
            SortValue::Time(at) => format!("{}:t:{}", self.id, at.unix_timestamp_nanos()),
            SortValue::Size(size) => format!("{}:s:{size}", self.id),
        }
    }

    /// Reads [`Self::encode`]'s form, checking that its value fits `key`.
    pub fn decode(text: &str, key: SearchOrderKey) -> Result<Self, AppError> {
        Self::parse(text, key).ok_or_else(|| AppError::invalid("the page token is invalid"))
    }

    fn parse(text: &str, key: SearchOrderKey) -> Option<Self> {
        let mut parts = text.splitn(3, ':');
        let id = NodeId::from_uuid(Uuid::parse_str(parts.next()?).ok()?);
        let value = match (key, parts.next()?, parts.next()?) {
            (SearchOrderKey::Name, "n", name) => SortValue::Name(name.to_owned()),
            (SearchOrderKey::Modified | SearchOrderKey::Created, "t", nanos) => {
                let nanos: i128 = nanos.parse().ok()?;
                SortValue::Time(Timestamp::from_unix_timestamp_nanos(nanos).ok()?)
            }
            (SearchOrderKey::Size, "s", size) => SortValue::Size(size.parse().ok()?),
            _ => return None,
        };
        Some(Self { value, id })
    }
}

#[async_trait]
pub trait SearchIndex: Send + Sync + fmt::Debug {
    /// Up to `limit` nodes in `scope` that `filter` matches, in `order`, strictly after `after`
    /// (from the start without one). Fewer than `limit` means no more candidates. See the
    /// module documentation for what every adapter guarantees.
    async fn candidates(
        &self,
        scope: &SearchScope,
        filter: &FilterAst,
        order: SearchOrder,
        after: Option<&SearchCursor>,
        limit: usize,
    ) -> Result<Vec<Node>, AppError>;
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{NewNode, NodeKind, NodeName};
    use time::macros::datetime;

    use super::*;
    use crate::error::ErrorCode;

    fn node() -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(7)),
            kind: NodeKind::File,
            name: NodeName::parse("Q4: report.pdf").unwrap(),
            created_by: SubjectId::new("alice"),
            at: datetime!(2026-10-01 12:00:00.123456789 UTC),
        };
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let drive = DriveId::from_uuid(Uuid::from_u128(2));
        let mut node = Node::root(tenant, drive, new);
        node.size = 1234;
        node.created_at = datetime!(2026-10-01 12:00:00.123456789 UTC);
        node.updated_at = datetime!(2026-11-02 08:30:00 UTC);
        node
    }

    #[test]
    fn search_defaults_to_newest_modification_first() {
        let order = SearchOrder::default();
        assert_eq!(order.key, SearchOrderKey::Modified);
        assert!(order.descending);
    }

    #[test]
    fn cursors_round_trip_for_every_order() {
        let node = node();
        for key in [
            SearchOrderKey::Name,
            SearchOrderKey::Modified,
            SearchOrderKey::Created,
            SearchOrderKey::Size,
        ] {
            let cursor = SearchCursor::of(&node, key);
            assert_eq!(cursor.id, node.id);
            let decoded = SearchCursor::decode(&cursor.encode(), key).unwrap();
            assert_eq!(decoded, cursor, "{key:?}");
        }
        let created = SearchCursor::of(&node, SearchOrderKey::Created);
        assert_eq!(created.value, SortValue::Time(node.created_at));
        let name = SearchCursor::of(&node, SearchOrderKey::Name);
        assert_eq!(name.value, SortValue::Name("Q4: report.pdf".into()));
    }

    #[test]
    fn a_cursor_of_another_order_or_garbage_is_invalid() {
        let size = SearchCursor::of(&node(), SearchOrderKey::Size).encode();
        for (text, key) in [
            (size.as_str(), SearchOrderKey::Name),
            ("not-a-uuid:s:1", SearchOrderKey::Size),
            (
                "00000000-0000-0000-0000-000000000001:s:x",
                SearchOrderKey::Size,
            ),
            (
                "00000000-0000-0000-0000-000000000001:t:1e99",
                SearchOrderKey::Modified,
            ),
            ("00000000-0000-0000-0000-000000000001", SearchOrderKey::Name),
        ] {
            let err = SearchCursor::decode(text, key).unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest, "{text}");
        }
    }

    #[test]
    fn an_empty_scope_covers_nothing() {
        let scope = SearchScope {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            caller: SubjectId::new("alice"),
            drives: Vec::new(),
            roots: Vec::new(),
        };
        assert!(scope.is_empty());
        let shared = SearchScope {
            roots: vec![NodeId::from_uuid(Uuid::from_u128(2))],
            ..scope
        };
        assert!(!shared.is_empty());
    }
}
