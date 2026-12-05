//! `GroupRepo`: groups and their members (`groups`, `group_members`, migration 0300).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::GroupRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{Group, GroupId, GroupMember, GroupSummary, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tenants::unique_is_conflict;
use crate::tx::PgTx;

struct GroupRow {
    tenant_id: Uuid,
    id: Uuid,
    name: String,
    created_by: String,
    created_at: Timestamp,
}

impl GroupRow {
    fn into_group(self) -> Group {
        Group {
            id: GroupId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            name: self.name,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        }
    }
}

struct SummaryRow {
    tenant_id: Uuid,
    id: Uuid,
    name: String,
    created_by: String,
    created_at: Timestamp,
    members: i64,
    /// `lower(name)` as Postgres computes it: the sort key, so the cursor compares like it.
    sort_key: String,
}

impl SummaryRow {
    /// `<id>|<sort key>`: the key is last, as it may hold `|`.
    fn cursor(&self) -> PageCursor {
        PageCursor(format!("{}|{}", self.id, self.sort_key))
    }

    fn into_summary(self) -> GroupSummary {
        GroupSummary {
            members: u32::try_from(self.members).unwrap_or(u32::MAX),
            group: GroupRow {
                tenant_id: self.tenant_id,
                id: self.id,
                name: self.name,
                created_by: self.created_by,
                created_at: self.created_at,
            }
            .into_group(),
        }
    }
}

fn parse_group_cursor(cursor: &PageCursor) -> Result<(Uuid, String), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (id, name) = cursor.0.split_once('|').ok_or_else(bad)?;
    Ok((Uuid::parse_str(id).map_err(|_| bad())?, name.to_owned()))
}

struct MemberRow {
    tenant_id: Uuid,
    group_id: Uuid,
    subject_id: String,
    added_by: String,
    added_at: Timestamp,
}

impl MemberRow {
    fn into_member(self) -> GroupMember {
        GroupMember {
            tenant: TenantId::from_uuid(self.tenant_id),
            group: GroupId::from_uuid(self.group_id),
            subject: SubjectId::new(self.subject_id),
            added_by: SubjectId::new(self.added_by),
            added_at: self.added_at,
        }
    }
}

#[async_trait]
impl GroupRepo for PgTx {
    async fn insert(&mut self, group: &Group) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO groups (tenant_id, id, name, created_by, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
            group.tenant.as_uuid(),
            group.id.as_uuid(),
            group.name.as_str(),
            group.created_by.as_str(),
            group.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "a group with this name exists"))?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: GroupId) -> Result<Option<Group>, AppError> {
        let row = sqlx::query_as!(
            GroupRow,
            r#"SELECT tenant_id, id, name, created_by, created_at
               FROM groups WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(GroupRow::into_group))
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: GroupId,
    ) -> Result<Option<Group>, AppError> {
        let row = sqlx::query_as!(
            GroupRow,
            r#"SELECT tenant_id, id, name, created_by, created_at
               FROM groups WHERE tenant_id = $1 AND id = $2
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(GroupRow::into_group))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<GroupSummary>, AppError> {
        let after = page.after.as_ref().map(parse_group_cursor).transpose()?;
        let (after_id, after_name) =
            after.map_or((None, None), |(id, name)| (Some(id), Some(name)));
        let mut rows = sqlx::query_as!(
            SummaryRow,
            r#"SELECT g.tenant_id, g.id, g.name, g.created_by, g.created_at,
                      (SELECT count(*) FROM group_members m
                        WHERE m.tenant_id = g.tenant_id AND m.group_id = g.id) AS "members!",
                      lower(g.name) AS "sort_key!"
               FROM groups g
               WHERE g.tenant_id = $1
                 AND ($2::text IS NULL
                      OR (lower(g.name) COLLATE "C", g.id) > ($2::text COLLATE "C", $3::uuid))
               ORDER BY lower(g.name) COLLATE "C", g.id
               LIMIT $4"#,
            tenant.as_uuid(),
            after_name,
            after_id,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = more.then(|| rows.last().map(SummaryRow::cursor)).flatten();
        Ok(Page {
            items: rows.into_iter().map(SummaryRow::into_summary).collect(),
            next,
        })
    }

    async fn delete(&mut self, tenant: TenantId, id: GroupId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM groups WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<Option<GroupMember>, AppError> {
        let row = sqlx::query_as!(
            MemberRow,
            r#"SELECT tenant_id, group_id, subject_id, added_by, added_at
               FROM group_members
               WHERE tenant_id = $1 AND group_id = $2 AND subject_id = $3"#,
            tenant.as_uuid(),
            group.as_uuid(),
            subject.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(MemberRow::into_member))
    }

    async fn members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        page: &PageRequest,
    ) -> Result<Page<GroupMember>, AppError> {
        // Keyset pagination on the subject ID; the cursor is the last subject returned.
        let after = page.after.as_ref().map(|c| c.0.as_str());
        let mut rows = sqlx::query_as!(
            MemberRow,
            r#"SELECT tenant_id, group_id, subject_id, added_by, added_at
               FROM group_members
               WHERE tenant_id = $1 AND group_id = $2
                 AND ($3::text IS NULL OR subject_id COLLATE "C" > $3)
               ORDER BY subject_id COLLATE "C"
               LIMIT $4"#,
            tenant.as_uuid(),
            group.as_uuid(),
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = more
            .then(|| rows.last().map(|r| PageCursor(r.subject_id.clone())))
            .flatten();
        Ok(Page {
            items: rows.into_iter().map(MemberRow::into_member).collect(),
            next,
        })
    }

    async fn all_members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
    ) -> Result<Vec<GroupMember>, AppError> {
        let rows = sqlx::query_as!(
            MemberRow,
            r#"SELECT tenant_id, group_id, subject_id, added_by, added_at
               FROM group_members
               WHERE tenant_id = $1 AND group_id = $2
               ORDER BY subject_id COLLATE "C""#,
            tenant.as_uuid(),
            group.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(MemberRow::into_member).collect())
    }

    async fn insert_member(&mut self, member: &GroupMember) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO group_members (tenant_id, group_id, subject_id, added_by, added_at)
               VALUES ($1, $2, $3, $4, $5)"#,
            member.tenant.as_uuid(),
            member.group.as_uuid(),
            member.subject.as_str(),
            member.added_by.as_str(),
            member.added_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "the subject is a member of the group"))?;
        Ok(())
    }

    async fn remove_member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM group_members
               WHERE tenant_id = $1 AND group_id = $2 AND subject_id = $3"#,
            tenant.as_uuid(),
            group.as_uuid(),
            subject.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn groups_of(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Vec<GroupId>, AppError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT group_id FROM group_members
               WHERE tenant_id = $1 AND subject_id = $2
               ORDER BY group_id"#,
            tenant.as_uuid(),
            subject.as_str(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(GroupId::from_uuid).collect())
    }
}
