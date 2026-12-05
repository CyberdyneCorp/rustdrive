//! `MemberDirectory`: the users who signed in to each tenant (`tenant_users`, migration 0400).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::MemberDirectory;
use rustdrive_domain::{Subject, SubjectId, SubjectRecord, TenantId, Timestamp};

use crate::error::db_err;
use crate::tx::PgTx;

#[async_trait]
impl MemberDirectory for PgTx {
    async fn record(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO tenant_users (tenant_id, subject_id, first_seen)
               VALUES ($1, $2, $3)
               ON CONFLICT DO NOTHING"#,
            tenant.as_uuid(),
            subject.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn find(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<SubjectRecord>, AppError> {
        let known = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                 SELECT 1 FROM tenant_users WHERE tenant_id = $1 AND subject_id = $2
               ) AS "exists!""#,
            tenant.as_uuid(),
            subject.as_str(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(known.then(|| SubjectRecord {
            tenant,
            subject: Subject::User(subject.clone()),
        }))
    }
}
