//! `InsightRepo`: `ai_insights`, one row per source blob. Its keys to `blobs` do not cascade,
//! so whoever deletes either blob deletes the row first.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::InsightRepo;
use rustdrive_domain::{
    AiProvider, BlobId, Insight, InsightOutcome, InsightReason, InsightRequest, InsightState,
    KekVersion, NodeId, SubjectId, TenantId, Timestamp, TokenUsage, VersionId,
};
use uuid::Uuid;

use super::{from_db, provider_id, to_db};
use crate::error::db_err;
use crate::thumbnails::lock_derived_source;
use crate::tx::PgTx;

/// A row as stored.
struct Row {
    tenant_id: Uuid,
    source_blob_id: Uuid,
    state: String,
    reason: Option<String>,
    blob_id: Option<Uuid>,
    pipeline_version: i32,
    provider_id: String,
    models: Vec<String>,
    truncated: bool,
    input_tokens: i64,
    output_tokens: i64,
    retry_at: Option<Timestamp>,
    node_id: Option<Uuid>,
    version_id: Option<Uuid>,
    requested_by: Option<String>,
    created_at: Timestamp,
}

fn corrupt(what: &str) -> AppError {
    AppError::internal(format!("ai_insights: invalid {what} in a stored row"))
}

fn request(row: &Row) -> Result<InsightRequest, AppError> {
    let missing = || corrupt("request");
    Ok(InsightRequest {
        node: NodeId::from_uuid(row.node_id.ok_or_else(missing)?),
        version: VersionId::from_uuid(row.version_id.ok_or_else(missing)?),
        by: SubjectId::new(row.requested_by.clone().ok_or_else(missing)?),
    })
}

fn outcome(row: &Row) -> Result<InsightOutcome, AppError> {
    let state = InsightState::parse(&row.state).ok_or_else(|| corrupt("state"))?;
    let reason = || {
        let reason = row.reason.as_deref().and_then(InsightReason::parse);
        reason.ok_or_else(|| corrupt("reason"))
    };
    let retry_at = || row.retry_at.ok_or_else(|| corrupt("retry time"));
    Ok(match state {
        InsightState::Ready => InsightOutcome::Ready {
            document: BlobId::from_uuid(row.blob_id.ok_or_else(|| corrupt("document"))?),
            truncated: row.truncated,
        },
        InsightState::Refused => InsightOutcome::Refused { reason: reason()? },
        InsightState::Failed => InsightOutcome::Failed {
            reason: reason()?,
            retry_at: retry_at()?,
        },
        InsightState::Waiting => InsightOutcome::Waiting {
            reason: reason()?,
            retry_at: retry_at()?,
            request: request(row)?,
        },
    })
}

fn to_insight(row: Row) -> Result<Insight, AppError> {
    Ok(Insight {
        tenant: TenantId::from_uuid(row.tenant_id),
        source: BlobId::from_uuid(row.source_blob_id),
        outcome: outcome(&row)?,
        pipeline_version: u32::try_from(row.pipeline_version).map_err(|_| corrupt("version"))?,
        provider: provider_id(&row.provider_id)?,
        tokens: TokenUsage {
            input: from_db(row.input_tokens),
            output: from_db(row.output_tokens),
        },
        created_at: row.created_at,
        models: row.models,
    })
}

/// The columns an outcome fills besides its state and reason.
#[derive(Default)]
struct Columns<'a> {
    document: Option<Uuid>,
    truncated: bool,
    retry_at: Option<Timestamp>,
    request: Option<&'a InsightRequest>,
}

fn columns(outcome: &InsightOutcome) -> Columns<'_> {
    match outcome {
        InsightOutcome::Ready {
            document,
            truncated,
        } => Columns {
            document: Some(document.as_uuid()),
            truncated: *truncated,
            ..Columns::default()
        },
        InsightOutcome::Refused { .. } => Columns::default(),
        InsightOutcome::Failed { retry_at, .. } => Columns {
            retry_at: Some(*retry_at),
            ..Columns::default()
        },
        InsightOutcome::Waiting {
            retry_at, request, ..
        } => Columns {
            retry_at: Some(*retry_at),
            request: Some(request),
            ..Columns::default()
        },
    }
}

#[async_trait]
impl InsightRepo for PgTx {
    async fn find(
        &mut self,
        tenant: TenantId,
        source: BlobId,
    ) -> Result<Option<Insight>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, source_blob_id, state, reason, blob_id, pipeline_version,
                    provider_id, models, truncated, input_tokens, output_tokens, retry_at,
                    node_id, version_id, requested_by, created_at
             FROM ai_insights
             WHERE tenant_id = $1 AND source_blob_id = $2",
            tenant.as_uuid(),
            source.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(to_insight).transpose()
    }

    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError> {
        lock_derived_source(self.conn(), tenant, source, kek).await
    }

    /// `FOR NO KEY UPDATE` conflicts with the `FOR SHARE` of [`lock_derived_source`], and not with
    /// the key locks of the rows that reference the blob.
    async fn lock_source_for_deletion(
        &mut self,
        tenant: TenantId,
        source: BlobId,
    ) -> Result<(), AppError> {
        sqlx::query_scalar!(
            r#"SELECT 1 AS "locked!" FROM blobs WHERE tenant_id = $1 AND id = $2
               FOR NO KEY UPDATE"#,
            tenant.as_uuid(),
            source.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn record(&mut self, insight: &Insight) -> Result<bool, AppError> {
        let columns = columns(&insight.outcome);
        let request = columns.request;
        let version = i32::try_from(insight.pipeline_version)
            .map_err(|_| AppError::internal("ai_insights: pipeline version out of range"))?;
        let done = sqlx::query!(
            "INSERT INTO ai_insights (tenant_id, source_blob_id, state, reason, blob_id,
                                      pipeline_version, provider_id, models, truncated,
                                      input_tokens, output_tokens, retry_at, node_id,
                                      version_id, requested_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
             ON CONFLICT (tenant_id, source_blob_id) DO UPDATE
             SET state = EXCLUDED.state, reason = EXCLUDED.reason, blob_id = EXCLUDED.blob_id,
                 pipeline_version = EXCLUDED.pipeline_version,
                 provider_id = EXCLUDED.provider_id, models = EXCLUDED.models,
                 truncated = EXCLUDED.truncated, input_tokens = EXCLUDED.input_tokens,
                 output_tokens = EXCLUDED.output_tokens, retry_at = EXCLUDED.retry_at,
                 node_id = EXCLUDED.node_id, version_id = EXCLUDED.version_id,
                 requested_by = EXCLUDED.requested_by, created_at = EXCLUDED.created_at
             WHERE ai_insights.state <> 'ready'",
            insight.tenant.as_uuid(),
            insight.source.as_uuid(),
            insight.outcome.state().as_str(),
            insight.outcome.reason().map(InsightReason::as_str),
            columns.document,
            version,
            insight.provider.as_str(),
            &insight.models,
            columns.truncated,
            to_db(insight.tokens.input)?,
            to_db(insight.tokens.output)?,
            columns.retry_at,
            request.map(|r| r.node.as_uuid()),
            request.map(|r| r.version.as_uuid()),
            request.map(|r| r.by.as_str()),
            insight.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Insight>, AppError> {
        let ids: Vec<Uuid> = sources.iter().map(BlobId::as_uuid).collect();
        let rows = sqlx::query_as!(
            Row,
            "DELETE FROM ai_insights
             WHERE tenant_id = $1 AND source_blob_id = ANY($2)
             RETURNING tenant_id, source_blob_id, state, reason, blob_id, pipeline_version,
                       provider_id, models, truncated, input_tokens, output_tokens, retry_at,
                       node_id, version_id, requested_by, created_at",
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(to_insight).collect()
    }

    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError> {
        let ids = sqlx::query_scalar!(
            "SELECT source_blob_id FROM ai_insights
             WHERE tenant_id = $1 AND ($2::uuid IS NULL OR source_blob_id > $2)
             ORDER BY source_blob_id
             LIMIT $3",
            tenant.as_uuid(),
            after.map(|a| a.as_uuid()),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(BlobId::from_uuid).collect())
    }

    async fn waiting_due(
        &mut self,
        provider: &AiProvider,
        now: Timestamp,
        limit: u16,
    ) -> Result<Vec<Insight>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, source_blob_id, state, reason, blob_id, pipeline_version,
                    provider_id, models, truncated, input_tokens, output_tokens, retry_at,
                    node_id, version_id, requested_by, created_at
             FROM ai_insights
             WHERE state = 'waiting' AND retry_at <= $1
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               AND tenant_id IN (SELECT tenant_id FROM tenant_ai
                                 WHERE provider_id = $3 AND notice_sha256 = $4
                                   AND withdrawn_at IS NULL)
             ORDER BY retry_at, tenant_id, source_blob_id
             LIMIT $2",
            now,
            i64::from(limit),
            provider.id.as_str(),
            provider.notice.as_bytes().as_slice(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(to_insight).collect()
    }

    async fn count_waiting(&mut self) -> Result<u64, AppError> {
        let waiting = sqlx::query_scalar!(
            r#"SELECT count(*) AS "waiting!" FROM ai_insights
               WHERE state = 'waiting'
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                   WHERE state = 'active')"#,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(from_db(waiting))
    }

    /// `path @>` finds the confidential folders above a file, itself included (only a folder can
    /// be confidential).
    async fn without_eligible_file(
        &mut self,
        after: Option<(TenantId, BlobId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, BlobId)>, AppError> {
        let (tenant, source) = after.unzip();
        let rows = sqlx::query!(
            "SELECT i.tenant_id, i.source_blob_id
             FROM ai_insights i
             WHERE ($1::uuid IS NULL OR (i.tenant_id, i.source_blob_id) > ($1, $2::uuid))
               AND i.tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               AND NOT EXISTS (
                   SELECT 1 FROM versions v
                   JOIN nodes n ON n.tenant_id = v.tenant_id AND n.id = v.node_id
                   WHERE v.tenant_id = i.tenant_id AND v.blob_id = i.source_blob_id
                     AND NOT n.quarantined
                     AND NOT EXISTS (
                         SELECT 1 FROM nodes a
                         WHERE a.tenant_id = n.tenant_id AND a.confidential AND a.path @> n.path))
             ORDER BY i.tenant_id, i.source_blob_id
             LIMIT $3",
            tenant.map(|t| t.as_uuid()),
            source.map(|s| s.as_uuid()),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let found = rows.into_iter().map(|row| {
            let tenant = TenantId::from_uuid(row.tenant_id);
            (tenant, BlobId::from_uuid(row.source_blob_id))
        });
        Ok(found.collect())
    }
}
