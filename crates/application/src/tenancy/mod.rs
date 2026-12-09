//! Tenant sharding (phase 8): where tenants live and how requests reach their shard.
//!
//! - [`DirectoryCache`]: the placement cache in front of the catalog (T6).
//! - `directory_contract` (feature `fakes`): the contract every
//!   [`TenantDirectory`](crate::ports::tenant_directory::TenantDirectory) adapter passes.

mod directory_cache;
#[cfg(any(test, feature = "fakes"))]
pub mod directory_contract;

pub use directory_cache::{DirectoryCache, TTL};
