//! Authorization on the `ReBAC` graph (decisions B1 and B7).
//!
//! - [`RebacAuthz`]: the phase-1 [`crate::ports::AuthzPort`] answered by a
//!   [`crate::ports::RebacPort`], so use cases do not change.
//! - [`CachedRebac`]: the decision cache in front of the `ReBAC` port.
//! - [`CacheInvalidator`]: clears it when another node changes the graph.
//! - [`relationships`]: the tuples that express phase-1 access (drives, members, parents).
//!
//! The phase-1 Postgres `AuthzPort` stays as the fallback for `authz.backend = "postgres"`
//! until the phase-2 exit gate.

pub mod cache;
pub mod invalidation;
pub mod rebac_authz;
pub mod relationships;

pub use cache::CachedRebac;
pub use invalidation::{CacheInvalidator, INVALIDATING_KINDS};
pub use rebac_authz::RebacAuthz;
