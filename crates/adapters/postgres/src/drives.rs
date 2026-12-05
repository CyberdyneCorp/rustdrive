//! `DriveRepo`: drives, their root folders and shared-drive membership.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::DriveRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    Drive, DriveId, DriveKind, DriveMember, DriveRole, DriveSlug, NodeId, NodeName, SubjectId,
    TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tenants::unique_is_conflict;
use crate::tx::PgTx;

struct DriveRow {
    tenant_id: Uuid,
    id: Uuid,
    kind: String,
    owner_id: Option<String>,
    name: String,
    slug: String,
    root_id: Uuid,
    created_by: String,
    created_at: Timestamp,
}

impl DriveRow {
    fn into_drive(self) -> Result<Drive, AppError> {
        let kind = match (self.kind.as_str(), self.owner_id) {
            ("personal", Some(owner)) => DriveKind::Personal {
                owner: SubjectId::new(owner),
            },
            ("shared", None) => DriveKind::Shared,
            (other, _) => return Err(AppError::internal(format!("bad drive kind `{other}`"))),
        };
        Ok(Drive {
            id: DriveId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            kind,
            name: self.name,
            slug: DriveSlug::parse(self.slug)?,
            root: NodeId::from_uuid(self.root_id),
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

struct MemberRow {
    tenant_id: Uuid,
    drive_id: Uuid,
    subject_id: String,
    role: String,
    added_by: String,
    added_at: Timestamp,
}

impl MemberRow {
    fn into_member(self) -> Result<DriveMember, AppError> {
        Ok(DriveMember {
            tenant: TenantId::from_uuid(self.tenant_id),
            drive: DriveId::from_uuid(self.drive_id),
            subject: SubjectId::new(self.subject_id),
            role: role_from(&self.role)?,
            added_by: SubjectId::new(self.added_by),
            added_at: self.added_at,
        })
    }
}

#[async_trait]
impl DriveRepo for PgTx {
    async fn get(&mut self, tenant: TenantId, id: DriveId) -> Result<Option<Drive>, AppError> {
        let row = sqlx::query_as!(
            DriveRow,
            r#"SELECT tenant_id, id, kind, owner_id, name, slug, root_id, created_by, created_at
               FROM drives WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(DriveRow::into_drive).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DriveId,
    ) -> Result<Option<Drive>, AppError> {
        let row = sqlx::query_as!(
            DriveRow,
            r#"SELECT tenant_id, id, kind, owner_id, name, slug, root_id, created_by, created_at
               FROM drives WHERE tenant_id = $1 AND id = $2
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(DriveRow::into_drive).transpose()
    }

    async fn get_many(
        &mut self,
        tenant: TenantId,
        ids: &[DriveId],
    ) -> Result<Vec<Drive>, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(DriveId::as_uuid).collect();
        let rows = sqlx::query_as!(
            DriveRow,
            r#"SELECT tenant_id, id, kind, owner_id, name, slug, root_id, created_by, created_at
               FROM drives WHERE tenant_id = $1 AND id = ANY($2)"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(DriveRow::into_drive).collect()
    }

    async fn personal(
        &mut self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Option<Drive>, AppError> {
        let row = sqlx::query_as!(
            DriveRow,
            r#"SELECT tenant_id, id, kind, owner_id, name, slug, root_id, created_by, created_at
               FROM drives WHERE tenant_id = $1 AND owner_id = $2 AND kind = 'personal'"#,
            tenant.as_uuid(),
            owner.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(DriveRow::into_drive).transpose()
    }

    async fn by_slug(
        &mut self,
        tenant: TenantId,
        slug: &DriveSlug,
    ) -> Result<Option<Drive>, AppError> {
        let row = sqlx::query_as!(
            DriveRow,
            r#"SELECT tenant_id, id, kind, owner_id, name, slug, root_id, created_by, created_at
               FROM drives WHERE tenant_id = $1 AND slug = $2"#,
            tenant.as_uuid(),
            slug.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(DriveRow::into_drive).transpose()
    }

    async fn slugs_like(
        &mut self,
        tenant: TenantId,
        base: &DriveSlug,
    ) -> Result<Vec<DriveSlug>, AppError> {
        // `base` is [a-z0-9-] only, so it holds no LIKE or regex metacharacter.
        let slugs = sqlx::query_scalar!(
            r#"SELECT slug FROM drives
               WHERE tenant_id = $1 AND (slug = $2 OR slug ~ ('^' || $2 || '-[0-9]+$'))"#,
            tenant.as_uuid(),
            base.as_str(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        slugs
            .into_iter()
            .map(|s| Ok(DriveSlug::parse(s)?))
            .collect()
    }

    async fn insert_if_absent(&mut self, drive: &Drive) -> Result<bool, AppError> {
        let root_name = NodeName::parse(drive.name.clone())?;
        let (kind, owner) = match &drive.kind {
            DriveKind::Personal { owner } => ("personal", Some(owner.as_str())),
            DriveKind::Shared => ("shared", None),
        };
        // A concurrent first request of the same owner makes this wait; once it commits,
        // DO NOTHING applies and nothing is returned. `root_id` is checked at commit.
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by,
                                   created_at, slug)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT (tenant_id, owner_id) WHERE kind = 'personal' DO NOTHING
               RETURNING id"#,
            drive.tenant.as_uuid(),
            drive.id.as_uuid(),
            kind,
            owner,
            drive.name,
            drive.root.as_uuid(),
            drive.created_by.as_str(),
            drive.created_at,
            drive.slug.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "another drive has this slug; retry"))?;
        if inserted.is_none() {
            return Ok(false);
        }
        // The root folder: depth 0, no parent; its ltree path is its own ID (hex, no dashes).
        sqlx::query!(
            r#"INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                                  created_by, created_at, updated_at)
               VALUES ($1, $2, $3, NULL, 'folder', $4, text2ltree($7),
                       0, $5, $6, $6)"#,
            drive.tenant.as_uuid(),
            drive.root.as_uuid(),
            drive.id.as_uuid(),
            root_name.as_str(),
            drive.created_by.as_str(),
            drive.created_at,
            drive.root.as_uuid().simple().to_string(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(true)
    }

    async fn rename(&mut self, tenant: TenantId, id: DriveId, name: &str) -> Result<(), AppError> {
        let done = sqlx::query!(
            "UPDATE drives SET name = $3 WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
            name,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn members(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<DriveMember>, AppError> {
        // Keyset pagination on the subject ID; the cursor is the last subject returned.
        let after = page.after.as_ref().map(|c| c.0.as_str());
        let mut rows = sqlx::query_as!(
            MemberRow,
            r#"SELECT tenant_id, drive_id, subject_id, role, added_by, added_at
               FROM drive_members
               WHERE tenant_id = $1 AND drive_id = $2 AND ($3::text IS NULL OR subject_id COLLATE "C" > $3)
               ORDER BY subject_id COLLATE "C"
               LIMIT $4"#,
            tenant.as_uuid(),
            drive.as_uuid(),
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
        let items = rows
            .into_iter()
            .map(MemberRow::into_member)
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }

    async fn member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<Option<DriveMember>, AppError> {
        let row = sqlx::query_as!(
            MemberRow,
            r#"SELECT tenant_id, drive_id, subject_id, role, added_by, added_at
               FROM drive_members WHERE tenant_id = $1 AND drive_id = $2 AND subject_id = $3"#,
            tenant.as_uuid(),
            drive.as_uuid(),
            subject.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(MemberRow::into_member).transpose()
    }

    async fn has_other_organizer(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        except: &SubjectId,
    ) -> Result<bool, AppError> {
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                 SELECT 1 FROM drive_members
                 WHERE tenant_id = $1 AND drive_id = $2 AND role = 'organizer'
                   AND subject_id <> $3
               ) AS "exists!""#,
            tenant.as_uuid(),
            drive.as_uuid(),
            except.as_str(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(exists)
    }

    async fn put_member(&mut self, member: &DriveMember) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO drive_members (tenant_id, drive_id, subject_id, role, added_by, added_at)
               VALUES ($1, $2, $3, $4, $5, $6)
               ON CONFLICT (tenant_id, drive_id, subject_id)
               DO UPDATE SET role = EXCLUDED.role, added_by = EXCLUDED.added_by,
                             added_at = EXCLUDED.added_at"#,
            member.tenant.as_uuid(),
            member.drive.as_uuid(),
            member.subject.as_str(),
            member.role.as_str(),
            member.added_by.as_str(),
            member.added_at,
        )
        .execute(self.conn())
        .await
        .map_err(foreign_key_is_not_found)?;
        Ok(())
    }

    async fn remove_member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM drive_members WHERE tenant_id = $1 AND drive_id = $2 AND subject_id = $3",
            tenant.as_uuid(),
            drive.as_uuid(),
            subject.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }
}

/// A member of a drive that does not exist (in the tenant) is `not_found`.
fn foreign_key_is_not_found(err: sqlx::Error) -> AppError {
    let missing = matches!(&err, sqlx::Error::Database(db) if db.is_foreign_key_violation());
    if missing {
        AppError::not_found()
    } else {
        unique_is_conflict(err, "the member exists")
    }
}

fn role_from(value: &str) -> Result<DriveRole, AppError> {
    [DriveRole::Member, DriveRole::Organizer]
        .into_iter()
        .find(|r| r.as_str() == value)
        .ok_or_else(|| AppError::internal(format!("unknown drive role `{value}`")))
}
