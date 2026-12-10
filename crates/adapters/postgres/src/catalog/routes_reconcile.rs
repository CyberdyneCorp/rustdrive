//! The two sides of `catalog.routes_reconcile` (decision T7): [`PgCatalogRoutes`] over the
//! catalog's placements and routing keys, [`PgShardRoutes`] over one shard's share links, file
//! requests, access keys and sites.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::tenancy::routes_reconcile::{CatalogRoutes, RouteKey, ShardRoutes};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{RoutingKeyKind, ShardId};
use sqlx::PgPool;
use uuid::Uuid;

use super::{CatalogDb, routing_keys};
use crate::Database;
use crate::error::db_err;

/// The catalog side: active placements and their routing keys.
#[derive(Debug, Clone)]
pub struct PgCatalogRoutes {
    pool: PgPool,
}

impl PgCatalogRoutes {
    pub fn new(catalog: &CatalogDb) -> Self {
        Self {
            pool: catalog.pool().clone(),
        }
    }
}

#[async_trait]
impl CatalogRoutes for PgCatalogRoutes {
    async fn active_tenants(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        let tenants: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM tenant_placements
             WHERE shard_id = $1 AND state = 'active' ORDER BY tenant_id",
        )
        .bind(shard.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
    }

    async fn routes_of(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT kind, key FROM routing_keys WHERE tenant_id = $1")
                .bind(tenant.as_uuid())
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        route_keys(rows)
    }

    async fn remove_stale(
        &self,
        key: &RouteKey,
        tenant: TenantId,
        grace: Duration,
    ) -> Result<bool, AppError> {
        let removed = sqlx::query(
            "DELETE FROM routing_keys
             WHERE kind = $1 AND key = $2 AND tenant_id = $3
               AND created_at < now() - make_interval(secs => $4)",
        )
        .bind(key.0.as_str())
        .bind(&key.1)
        .bind(tenant.as_uuid())
        .bind(grace.as_secs_f64())
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(removed.rows_affected() > 0)
    }

    async fn restore(&self, key: &RouteKey, tenant: TenantId) -> Result<bool, AppError> {
        match routing_keys::reserve(&self.pool, key.0, &key.1, tenant).await {
            Ok(()) => Ok(true),
            Err(e) if e.is(ErrorCode::Conflict) || e.is(ErrorCode::SlugTaken) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// One shard's routable rows: share links not revoked, file requests not closed, every access
/// key (revoking deletes it), sites not unpublished.
#[derive(Debug, Clone)]
pub struct PgShardRoutes {
    pool: PgPool,
}

impl PgShardRoutes {
    pub fn new(shard: &Database) -> Self {
        Self {
            pool: shard.pool().clone(),
        }
    }
}

#[async_trait]
impl ShardRoutes for PgShardRoutes {
    async fn routable(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT 'share_link', encode(token_hash, 'hex') FROM share_links
             WHERE tenant_id = $1 AND revoked_at IS NULL
             UNION ALL
             SELECT 'file_request', encode(token_hash, 'hex') FROM file_requests
             WHERE tenant_id = $1 AND closed_at IS NULL
             UNION ALL
             SELECT 'access_key', key_id FROM access_keys WHERE tenant_id = $1
             UNION ALL
             SELECT 'site_slug', slug FROM sites WHERE tenant_id = $1 AND state <> 'unpublished'",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        route_keys(rows)
    }
}

fn route_keys(rows: Vec<(String, String)>) -> Result<HashSet<RouteKey>, AppError> {
    rows.into_iter()
        .map(|(kind, key)| {
            let kind = RoutingKeyKind::parse(&kind)
                .ok_or_else(|| AppError::internal(format!("unknown routing key kind {kind}")))?;
            Ok((kind, key))
        })
        .collect()
}
