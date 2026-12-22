//! Builds the ports from configuration: one file per adapter (streams.md section 1).
//!
//! Ports whose adapter has not landed yet are wired to a placeholder in their file that
//! answers 503 `unavailable`. The stream that delivers the adapter replaces the placeholder in
//! that one file.

pub mod ai;
pub mod audit;
pub mod auth;
pub mod authz;
pub mod blob;
pub mod catalog;
pub mod conventions;
pub mod event_bus;
pub mod jobs;
pub mod kms;
pub mod mcp;
pub mod outbox;
pub mod postgres;
pub mod rate_limiter;
pub mod virus_scan;
// Phase 4a.
pub mod credentials;
// Phase 5.
pub mod egress;
pub mod hooks;
pub mod webhooks;
// Phase 6: each stream fills its own file (streams.md section 2.1).
pub mod anchoring;
pub mod arweave;
pub mod ipfs;
pub mod ipfs_node;
pub mod publishing;
pub mod sites;
// Phase 7: placeholders each wave-2 stream fills in its own file (streams.md section 2.1).
pub mod audit_verify;
pub mod blob_gc;
pub mod replica;
// Phase 8: the router over every served shard (W2-RUNTIME).
pub mod routing;
// Phase 8: each wave-2 stream fills its own file (streams.md section 2.1).
pub mod moves;
// tui-console: the read-only operator API (K13).
pub mod operator;
// Quotas: the plan sync and the reconcile.
pub mod quotas;

pub mod retention;
// Thumbnails: the `thumbnail` job.
pub mod thumbnails;

use std::sync::Arc;

use rustdrive_application::Services;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::outbox::{DeliveryTiming, Relationships};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::{BlobStore, RebacPort};
use rustdrive_application::tenancy::{ShardServices, TenantPorts, TenantRouter};
use rustdrive_http::AppState;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::shard_probe::GuardedBinding;
use rustdrive_postgres::{Database, PgSearchIndex, PgUnitOfWork};

use crate::config::Config;

/// The `/v1` routes' state: the tenant router over this node's shards, and the request
/// authenticator.
pub fn app_state(config: &Config, routing: &routing::NodeRouting) -> AppState {
    AppState {
        auth: auth::authenticator(config, routing.tenants.clone()),
        router: routing.router.clone(),
    }
}

/// `shard`'s services over its database, whose transactions the router binds to each tenant
/// (phase 8, T4) and which are refused while the shard is not usable (T13). The installation-
/// wide state (rate limits) lives in `catalog`, the process's one catalog pool.
pub fn shard_services(
    config: &Config,
    shard: &postgres::ServedShard,
    catalog: &CatalogDb,
    blobs: Arc<dyn BlobStore>,
) -> anyhow::Result<ShardServices> {
    let db = &shard.db;
    let graph = authz::graph(config, db)?;
    let services = services_over(config, db, catalog, blobs, graph.clone());
    let binding = PgUnitOfWork::new(db).with_bus(event_bus::event_bus(db));
    let guarded = GuardedBinding::new(Arc::new(binding), shard.health.clone());
    let ports = GatedPorts {
        graph,
        timing: outbox::timing(config),
    };
    Ok(
        ShardServices::new(shard.id().clone(), services, Arc::new(guarded))
            .with_ports(Arc::new(ports)),
    )
}

/// Rebuilds the ports that read or write the shard's tenant rows over each tenant's gated unit
/// of work (phase 8, T5): the authorization port (its membership, node and drive reads), the
/// search index, and the relationship writes' outbox claims, sharing the shard's graph and
/// decision cache. They then pass the tenant gate and follow a retry like the use case's own
/// transactions.
#[derive(Debug)]
struct GatedPorts {
    graph: Option<Arc<dyn RebacPort>>,
    timing: DeliveryTiming,
}

impl TenantPorts for GatedPorts {
    fn rebind(&self, services: &mut Services) {
        let uow = services.uow.clone();
        services.authz = authz::tenant_authz(uow.clone(), self.graph.clone());
        services.search = Arc::new(PgSearchIndex::over(uow.clone()));
        services.relationships = match &self.graph {
            Some(graph) => Relationships::new(graph.clone(), uow, self.timing),
            None => Relationships::without_graph(uow),
        };
    }
}

/// The tenant router of a node that serves `shards` (the s3, dav and mcp roles).
pub fn router(
    config: &Config,
    shards: &postgres::NodeShards,
    blobs: &Arc<dyn BlobStore>,
) -> anyhow::Result<Arc<TenantRouter>> {
    Ok(routing::routing(config, shards, blobs)?.router)
}

/// Every port the use cases need: the request roles' state, and job handlers that run use
/// cases (`hook.post_commit`). `catalog` is the process's catalog pool
/// (`NodeShards::catalog_db`).
pub fn services(
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
    blobs: Arc<dyn BlobStore>,
) -> anyhow::Result<Services> {
    let graph = authz::graph(config, db)?;
    Ok(services_over(config, db, catalog, blobs, graph))
}

/// [`services`] checking and writing relationships through `graph`.
fn services_over(
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
    blobs: Arc<dyn BlobStore>,
    graph: Option<Arc<dyn RebacPort>>,
) -> Services {
    let kms = kms::kms(config);
    let uow = postgres::unit_of_work(db);
    Services {
        authz: authz::authz(db, uow.clone(), graph.clone()),
        uow,
        blobs,
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: audit::audit_log(db),
        hooks: hooks::hook_runner(config),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: outbox::relationships(config, db, graph),
        rate_limiter: rate_limiter::rate_limiter(catalog),
        search: postgres::search_index(db),
        schemas: Arc::new(JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: crate::thumbnails::with_decoder(config.app_settings(), config),
    }
}

/// The 503 the placeholders answer with when their settings are unusable.
fn unavailable_in_build(port: &'static str) -> rustdrive_application::AppError {
    rustdrive_application::AppError::unavailable(format!("{port} is not available in this build"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::ports::{SearchOrder, SearchScope};
    use rustdrive_application::{AppError, ErrorCode, Tx, UnitOfWork};
    use rustdrive_domain::{DriveId, FilterAst, NodeId};
    use uuid::Uuid;

    use super::*;

    /// A shard that does not hold the tenant, counting the transactions asked of it.
    #[derive(Debug, Default)]
    struct NotHere(AtomicUsize);

    #[async_trait]
    impl UnitOfWork for NotHere {
        async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(AppError::tenant_not_here())
        }
    }

    /// A port left on the shard's pool would read whatever the shard holds and never raise
    /// `tenant_not_here`, so the router could not retry it.
    #[tokio::test]
    async fn authorization_and_search_read_through_the_tenants_unit_of_work() {
        let world = FakeWorld::new();
        let mut services = world.services.clone();
        let uow = Arc::new(NotHere::default());
        services.uow = uow.clone();
        let ports = GatedPorts {
            graph: None,
            timing: outbox::timing(&Config::default()),
        };
        ports.rebind(&mut services);
        let ctx = world.ctx("alice");

        let node = NodeId::from_uuid(Uuid::now_v7());
        let err = services.authz.node_access(&ctx, node).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::TenantNotHere);
        let scope = SearchScope {
            tenant: ctx.tenant,
            caller: ctx.subject.clone(),
            drives: vec![DriveId::from_uuid(Uuid::now_v7())],
            roots: Vec::new(),
        };
        let filter = FilterAst::parse("starred").unwrap();
        let search = services
            .search
            .candidates(&scope, &filter, SearchOrder::default(), None, 10);
        assert_eq!(search.await.unwrap_err().code(), ErrorCode::TenantNotHere);
        assert_eq!(uow.0.load(Ordering::SeqCst), 2);
    }
}
