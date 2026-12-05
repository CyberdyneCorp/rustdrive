//! `ShareIndex`: the shared-with-me projection (`share_index`, migration 0301, design D-2.5).
//!
//! The listing reads the rows of several subjects (the caller, their groups, their
//! organization) newest first, keyset-paginated on `(shared_at, node_id, subject_kind,
//! subject_id)` descending; each subject's rows come from the `share_index_listing` index.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{ShareEntry, ShareIndex};
use rustdrive_domain::{NodeId, Subject, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::permissions::{role_from, subject_from};
use crate::tx::PgTx;

struct EntryRow {
    tenant_id: Uuid,
    subject_kind: String,
    subject_id: String,
    node_id: Uuid,
    role: String,
    shared_by: String,
    shared_at: Timestamp,
}

impl EntryRow {
    fn into_entry(self) -> Result<ShareEntry, AppError> {
        Ok(ShareEntry {
            tenant: TenantId::from_uuid(self.tenant_id),
            subject: subject_from(&self.subject_kind, self.subject_id)?,
            node: NodeId::from_uuid(self.node_id),
            role: role_from(&self.role)?,
            shared_by: SubjectId::new(self.shared_by),
            shared_at: self.shared_at,
        })
    }

    /// `<micros>|<node>|<kind>|<subject>`: the subject id is last, as it may hold `|`.
    fn cursor(&self) -> PageCursor {
        let at = time_cursor(self.shared_at, self.node_id);
        PageCursor(format!("{at}|{}|{}", self.subject_kind, self.subject_id))
    }
}

/// The position after which a page starts.
struct After {
    at: Timestamp,
    node: Uuid,
    kind: String,
    subject: String,
}

fn parse_cursor(cursor: &PageCursor) -> Result<After, AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let mut parts = cursor.0.splitn(4, '|');
    let (Some(micros), Some(node), Some(kind), Some(subject)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let (at, node) = parse_time_cursor(&PageCursor(format!("{micros}|{node}")))?;
    Ok(After {
        at,
        node,
        kind: kind.to_owned(),
        subject: subject.to_owned(),
    })
}

#[async_trait]
impl ShareIndex for PgTx {
    async fn upsert(&mut self, entry: &ShareEntry) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO share_index
                 (tenant_id, subject_kind, subject_id, node_id, role, shared_by, shared_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (tenant_id, subject_kind, subject_id, node_id)
               DO UPDATE SET role = EXCLUDED.role, shared_by = EXCLUDED.shared_by,
                             shared_at = EXCLUDED.shared_at"#,
            entry.tenant.as_uuid(),
            entry.subject.kind().as_str(),
            entry.subject.id_text(),
            entry.node.as_uuid(),
            entry.role.as_str(),
            entry.shared_by.as_str(),
            entry.shared_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn remove(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
        node: NodeId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM share_index
               WHERE tenant_id = $1 AND subject_kind = $2 AND subject_id = $3 AND node_id = $4"#,
            tenant.as_uuid(),
            subject.kind().as_str(),
            subject.id_text(),
            node.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn list_for(
        &mut self,
        tenant: TenantId,
        subjects: &[Subject],
        page: &PageRequest,
    ) -> Result<Page<ShareEntry>, AppError> {
        let kinds: Vec<&str> = subjects.iter().map(|s| s.kind().as_str()).collect();
        let ids: Vec<String> = subjects.iter().map(Subject::id_text).collect();
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let (at, node, kind, subject) = match &after {
            Some(a) => (
                Some(a.at),
                Some(a.node),
                Some(a.kind.as_str()),
                Some(a.subject.as_str()),
            ),
            None => (None, None, None, None),
        };
        let mut rows = sqlx::query_as!(
            EntryRow,
            r#"SELECT e.tenant_id, e.subject_kind, e.subject_id, e.node_id, e.role, e.shared_by,
                      e.shared_at
               FROM share_index e
               JOIN unnest($2::text[], $3::text[]) AS wanted (kind, id)
                 ON wanted.kind = e.subject_kind AND wanted.id = e.subject_id
               WHERE e.tenant_id = $1
                 AND ($4::timestamptz IS NULL
                      OR (e.shared_at, e.node_id, e.subject_kind, e.subject_id COLLATE "C")
                         < ($4, $5::uuid, $6::text, $7::text COLLATE "C"))
               ORDER BY e.shared_at DESC, e.node_id DESC, e.subject_kind DESC,
                        e.subject_id COLLATE "C" DESC
               LIMIT $8"#,
            tenant.as_uuid(),
            &kinds as &[&str],
            &ids,
            at,
            node,
            kind,
            subject,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = more.then(|| rows.last().map(EntryRow::cursor)).flatten();
        let items = rows
            .into_iter()
            .map(EntryRow::into_entry)
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }
}
