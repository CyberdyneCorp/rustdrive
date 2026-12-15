//! Pyloros identity adapter (decision D5).
//!
//! - [`DiscoveryProbe`]: readiness probe on the issuer's `OpenID` discovery document.
//! - [`PylorosAuth`]: the `AuthPort` that verifies access tokens against the issuer's JWKS,
//!   with introspection as the fallback, and maps Pyloros claims to an `Identity`
//!   (see [`claims`] for the role-claim mapping).
//! - [`PylorosRebac`]: the `RebacPort` over Pyloros' relationship API (design D-2.1).
//! - [`PylorosRoleDirectory`]: the `RoleDirectory` over Pyloros' role read (phase 4a, C2).
//! - [`PylorosEntitlementDirectory`]: the `EntitlementDirectory` over Pyloros' entitlement
//!   listing (quotas Q3).

pub mod claims;
pub mod discovery;
pub mod entitlements;
pub mod introspect;
pub mod jwks;
pub mod rebac;
pub mod roles;
pub mod verify;

pub use claims::ClaimMapper;
pub use discovery::DiscoveryProbe;
pub use entitlements::{PylorosEntitlementDirectory, PylorosEntitlementsConfig};
pub use introspect::IntrospectionCredentials;
pub use rebac::{PylorosRebac, PylorosRebacConfig};
pub use roles::{PylorosRoleDirectory, PylorosRolesConfig};
pub use verify::{PylorosAuth, PylorosConfig};
