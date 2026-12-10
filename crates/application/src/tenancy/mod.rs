//! Tenant sharding (phase 8): where tenants live and how requests reach their shard.
//!
//! - [`TenantRouter`]: the one router point (T4); [`TenantServices`] are the services of a
//!   tenant's shard, bound to that tenant.
//! - [`DirectoryCache`]: the placement cache in front of the catalog (T6).
//! - [`RoutingKeys`]: the use cases' reservations of tenant-less keys (T7).
//! - `directory_contract` (feature `fakes`): the contract every
//!   [`TenantDirectory`](crate::ports::tenant_directory::TenantDirectory) adapter passes.
//!
//! Every module of the phase is declared here; each wave-2 stream fills its own file
//! (`openspec/changes/phase-8-tenant-sharding/streams.md` section 2): `consistency`
//! (W2-TOKENS), `routes_reconcile` (W2-ROUTES), `reports` (W2-OPS), `departed_purge`
//! (W2-MOVE-COPY) and `moves` (W2-MOVE-CORE).

pub mod consistency;
pub mod departed_purge;
mod directory_cache;
#[cfg(any(test, feature = "fakes"))]
pub mod directory_contract;
pub mod moves;
pub mod replication_janitor;
pub mod reports;
mod router;
pub mod routes_reconcile;
mod routing_keys;
#[cfg(test)]
mod tests;

pub use directory_cache::{DirectoryCache, TTL, UNKNOWN_SLUG_TTL};
pub(crate) use router::describe_metrics;
pub use router::{
    FAILURES_TO_OPEN, OPEN_FOR, ROUTING_CACHE_REQUESTS, ROUTING_RETRIES, ShardServices,
    TenantBinding, TenantPorts, TenantRouter, TenantServices, Unbound,
};
pub use routing_keys::{RoutingKeys, routed_row, token_key};
