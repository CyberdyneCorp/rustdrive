//! `WebhookRepo`: webhook subscriptions (`webhook_subscriptions`, migration 0800; phase 5
//! decision C8).
//!
//! The filter is stored as a JSON object with the API's field names (`driveIds`, `folderIds`,
//! `kinds`, `mimeTypes`), each omitted when empty.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::WebhookRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    DisabledReason, DriveId, EventKind, EventSeq, KekVersion, NodeId, SubjectId, TargetUrl,
    TenantId, Timestamp, Webhook, WebhookFilter, WebhookId, WebhookStatus,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// A `webhook_subscriptions` row as selected below.
struct Row {
    tenant_id: Uuid,
    id: Uuid,
    owner_id: String,
    target_url: String,
    filter: Value,
    secret_sealed: Vec<u8>,
    kek_version: i32,
    status: String,
    disabled_reason: Option<String>,
    failing_since: Option<Timestamp>,
    start_seq: i64,
    generation: i32,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl Row {
    fn into_webhook(self) -> Result<Webhook, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("webhook subscription: bad {what}"));
        let disabled_reason = match self.disabled_reason.as_deref() {
            Some(reason) => Some(DisabledReason::parse(reason).ok_or_else(|| corrupt("reason"))?),
            None => None,
        };
        Ok(Webhook {
            id: WebhookId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            owner: SubjectId::new(self.owner_id),
            target_url: TargetUrl::parse(self.target_url).map_err(|_| corrupt("target URL"))?,
            filter: filter_from_json(&self.filter).ok_or_else(|| corrupt("filter"))?,
            sealed_secret: self.secret_sealed,
            kek_version: KekVersion(
                u32::try_from(self.kek_version).map_err(|_| corrupt("KEK version"))?,
            ),
            status: WebhookStatus::parse(&self.status).ok_or_else(|| corrupt("status"))?,
            disabled_reason,
            failing_since: self.failing_since,
            start_seq: EventSeq(self.start_seq),
            generation: u32::try_from(self.generation).map_err(|_| corrupt("generation"))?,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// `filter` as stored: the API's field names, empty lists left out.
fn filter_to_json(filter: &WebhookFilter) -> Value {
    let mut out = Map::new();
    let mut put = |key: &str, values: Vec<String>| {
        if !values.is_empty() {
            out.insert(key.to_owned(), json!(values));
        }
    };
    put(
        "driveIds",
        filter.drives.iter().map(ToString::to_string).collect(),
    );
    put(
        "folderIds",
        filter.folders.iter().map(ToString::to_string).collect(),
    );
    put(
        "kinds",
        filter.kinds.iter().map(|k| k.as_str().to_owned()).collect(),
    );
    put("mimeTypes", filter.mime_types.clone());
    Value::Object(out)
}

/// The stored filter; `None` when a field is malformed.
fn filter_from_json(value: &Value) -> Option<WebhookFilter> {
    Some(WebhookFilter {
        drives: strings(value, "driveIds", |s| {
            s.parse().ok().map(DriveId::from_uuid)
        })?,
        folders: strings(value, "folderIds", |s| {
            s.parse().ok().map(NodeId::from_uuid)
        })?,
        kinds: strings(value, "kinds", EventKind::parse)?,
        mime_types: strings(value, "mimeTypes", |s| Some(s.to_owned()))?,
    })
}

/// The list under `key` (absent: empty), each string parsed by `parse`.
fn strings<T>(value: &Value, key: &str, parse: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    match value.get(key) {
        None => Some(Vec::new()),
        Some(list) => list
            .as_array()?
            .iter()
            .map(|v| v.as_str().and_then(&parse))
            .collect(),
    }
}

/// `(created_at, id)` of the last row of a page, in microseconds.
fn cursor(webhook: &Webhook) -> PageCursor {
    let micros = webhook.created_at.unix_timestamp_nanos() / 1000;
    PageCursor(format!("{micros}|{}", webhook.id))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(Timestamp, Uuid), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (micros, id) = cursor.0.split_once('|').ok_or_else(bad)?;
    let micros: i128 = micros.parse().map_err(|_| bad())?;
    let at = Timestamp::from_unix_timestamp_nanos(micros * 1000).map_err(|_| bad())?;
    Ok((at, id.parse().map_err(|_| bad())?))
}

fn generation(webhook: &Webhook) -> Result<i32, AppError> {
    i32::try_from(webhook.generation).map_err(|_| AppError::invalid("generation out of range"))
}

fn kek_version(webhook: &Webhook) -> Result<i32, AppError> {
    i32::try_from(webhook.kek_version.0).map_err(|_| AppError::invalid("KEK version out of range"))
}

#[async_trait]
impl WebhookRepo for PgTx {
    async fn insert(&mut self, webhook: &Webhook) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO webhook_subscriptions (tenant_id, id, owner_id, target_url, filter,
                 secret_sealed, kek_version, status, disabled_reason, failing_since, start_seq,
                 generation, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
            webhook.tenant.as_uuid(),
            webhook.id.as_uuid(),
            webhook.owner.as_str(),
            webhook.target_url.as_str(),
            filter_to_json(&webhook.filter),
            webhook.sealed_secret.as_slice(),
            kek_version(webhook)?,
            webhook.status.as_str(),
            webhook.disabled_reason.map(DisabledReason::as_str),
            webhook.failing_since,
            webhook.start_seq.0,
            generation(webhook)?,
            webhook.created_at,
            webhook.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: WebhookId) -> Result<Option<Webhook>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, owner_id, target_url, filter, secret_sealed, kek_version,
                    status, disabled_reason, failing_since, start_seq, generation, created_at,
                    updated_at
             FROM webhook_subscriptions WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Row::into_webhook).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: WebhookId,
    ) -> Result<Option<Webhook>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, owner_id, target_url, filter, secret_sealed, kek_version,
                    status, disabled_reason, failing_since, start_seq, generation, created_at,
                    updated_at
             FROM webhook_subscriptions WHERE tenant_id = $1 AND id = $2
             FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Row::into_webhook).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        owner: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Webhook>, AppError> {
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, owner_id, target_url, filter, secret_sealed, kek_version,
                    status, disabled_reason, failing_since, start_seq, generation, created_at,
                    updated_at
             FROM webhook_subscriptions
             WHERE tenant_id = $1 AND ($2::text IS NULL OR owner_id = $2)
               AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4::uuid))
             ORDER BY created_at DESC, id DESC
             LIMIT $5",
            tenant.as_uuid(),
            owner.map(SubjectId::as_str),
            after.map(|(at, _)| at),
            after.map(|(_, id)| id),
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut webhooks = rows
            .into_iter()
            .map(Row::into_webhook)
            .collect::<Result<Vec<_>, _>>()?;
        let more = webhooks.len() > page.limit_usize();
        webhooks.truncate(page.limit_usize());
        let next = more.then(|| webhooks.last().map(cursor)).flatten();
        Ok(Page {
            items: webhooks,
            next,
        })
    }

    async fn update(&mut self, webhook: &Webhook) -> Result<bool, AppError> {
        let updated = sqlx::query!(
            "UPDATE webhook_subscriptions
             SET target_url = $3, filter = $4, secret_sealed = $5, kek_version = $6,
                 status = $7, disabled_reason = $8, failing_since = $9, generation = $10,
                 updated_at = $11
             WHERE tenant_id = $1 AND id = $2",
            webhook.tenant.as_uuid(),
            webhook.id.as_uuid(),
            webhook.target_url.as_str(),
            filter_to_json(&webhook.filter),
            webhook.sealed_secret.as_slice(),
            kek_version(webhook)?,
            webhook.status.as_str(),
            webhook.disabled_reason.map(DisabledReason::as_str),
            webhook.failing_since,
            generation(webhook)?,
            webhook.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(updated.rows_affected() == 1)
    }

    async fn delete(&mut self, tenant: TenantId, id: WebhookId) -> Result<bool, AppError> {
        let deleted = sqlx::query!(
            "DELETE FROM webhook_subscriptions WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(deleted.rows_affected() == 1)
    }

    async fn active(&mut self, tenant: TenantId) -> Result<Vec<Webhook>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, owner_id, target_url, filter, secret_sealed, kek_version,
                    status, disabled_reason, failing_since, start_seq, generation, created_at,
                    updated_at
             FROM webhook_subscriptions
             WHERE tenant_id = $1 AND status = 'active'
             ORDER BY id",
            tenant.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(Row::into_webhook).collect()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn filters_round_trip_through_json_with_empty_lists_left_out() {
        let filter = WebhookFilter {
            drives: vec![DriveId::from_uuid(Uuid::from_u128(1))],
            folders: vec![NodeId::from_uuid(Uuid::from_u128(2))],
            kinds: vec![EventKind::FileCreated],
            mime_types: vec!["image/*".into()],
        };
        let json = filter_to_json(&filter);
        assert_eq!(json["kinds"], json!(["file.created"]));
        assert_eq!(filter_from_json(&json), Some(filter));
        let empty = filter_to_json(&WebhookFilter::default());
        assert_eq!(empty, json!({}));
        assert_eq!(filter_from_json(&empty), Some(WebhookFilter::default()));
        assert_eq!(filter_from_json(&json!({"kinds": ["no.such"]})), None);
        assert_eq!(filter_from_json(&json!({"driveIds": "x"})), None);
    }
}
